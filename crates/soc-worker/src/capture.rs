//! Real FFmpeg RTSP/HTTPS (HLS/MJPEG)/video subprocess capture with a bounded 1-frame
//! latest-wins slot, pre-spawn DNS SSRF verification for HTTP(S) feeds, reconnect backoff,
//! per-connection session UUIDs, and clean child kill+reap on stop.

use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use soc_core::{is_private_ip, validate_worker_stream_url};
use tracing::{info, warn};
use url::{Host, Url};
use uuid::Uuid;

/// Responsive multi-thread stop signal backed by a `Mutex<bool>` + `Condvar`.
#[derive(Clone, Default)]
pub struct StopSignal {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl StopSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self) {
        let (lock, cvar) = &*self.inner;
        let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*stopped {
            *stopped = true;
            cvar.notify_all();
        }
    }

    pub fn is_stopped(&self) -> bool {
        let (lock, _) = &*self.inner;
        *lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `duration` for the stop signal to fire.
    ///
    /// Returns `true` if stopped, `false` if the full timeout elapsed without stopping.
    pub fn wait_timeout(&self, duration: Duration) -> bool {
        if duration.is_zero() {
            return self.is_stopped();
        }
        let (lock, cvar) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout_while(guard, duration, |stopped| !*stopped)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// Outcome of receiving from a [`LatestFrameSlot`] or [`FrameSource`].
#[derive(Debug, PartialEq, Eq)]
pub enum RecvStatus<T> {
    Frame(T),
    Timeout,
    Closed,
}

struct SlotInner<T> {
    latest: Option<T>,
    closed: bool,
    pushed: u64,
    dropped: u64,
}

/// Bounded 1-frame latest-wins slot (`Mutex + Condvar`).
///
/// Guarantees constant O(1) memory: when a newer frame arrives before the consumer reads
/// the previous frame, the stale frame is overwritten and counted in `dropped_frames()`.
pub struct LatestFrameSlot<T> {
    state: Mutex<SlotInner<T>>,
    ready: Condvar,
}

impl<T> Default for LatestFrameSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LatestFrameSlot<T> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(SlotInner {
                latest: None,
                closed: false,
                pushed: 0,
                dropped: 0,
            }),
            ready: Condvar::new(),
        }
    }

    /// Stores `item` as the single latest frame, dropping any unread older frame.
    ///
    /// Returns `false` if the slot has already been closed.
    pub fn push_latest(&self, item: T) -> bool {
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return false;
        }
        if inner.latest.replace(item).is_some() {
            inner.dropped = inner.dropped.saturating_add(1);
        }
        inner.pushed = inner.pushed.saturating_add(1);
        self.ready.notify_one();
        true
    }

    /// Blocks up to `timeout` until a frame is available or the slot is closed.
    pub fn recv_timeout(&self, timeout: Duration) -> RecvStatus<T> {
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(frame) = inner.latest.take() {
            return RecvStatus::Frame(frame);
        }
        if inner.closed {
            return RecvStatus::Closed;
        }
        if timeout.is_zero() {
            return RecvStatus::Timeout;
        }

        let deadline = Instant::now() + timeout;
        while inner.latest.is_none() && !inner.closed {
            let now = Instant::now();
            if now >= deadline {
                return RecvStatus::Timeout;
            }
            let remaining = deadline - now;
            let (guard, wait_res) = self
                .ready
                .wait_timeout(inner, remaining)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
            if wait_res.timed_out() && inner.latest.is_none() && !inner.closed {
                return RecvStatus::Timeout;
            }
        }

        if let Some(frame) = inner.latest.take() {
            RecvStatus::Frame(frame)
        } else {
            RecvStatus::Closed
        }
    }

    /// Marks the slot closed and wakes any blocked consumer immediately.
    pub fn close(&self) {
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        inner.closed = true;
        self.ready.notify_all();
    }

    pub fn pushed_frames(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pushed
    }

    pub fn dropped_frames(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).dropped
    }
}

/// Raw decoded RGB24 video frame tagged with its capture connection session UUID and UTC timestamp.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub session_id: Uuid,
    pub captured_at: DateTime<Utc>,
    pub width: u32,
    pub height: u32,
    pub rgb24: Vec<u8>,
}

/// Abstraction over a camera frame producer (real FFmpeg RTSP/video capture or test FFmpeg source).
pub trait FrameSource: Send + 'static {
    fn next_frame(&mut self, timeout: Duration) -> RecvStatus<CapturedFrame>;
    fn stop(&mut self);

    /// Total number of frames dropped due to latest-wins slot overwrites before consumption.
    fn dropped_frames(&self) -> u64 {
        0
    }
}

/// Configuration for the real `ffmpeg` capture subprocess.
#[derive(Debug, Clone)]
pub struct FfmpegCaptureConfig {
    pub camera_id: String,
    pub stream_url: String,
    pub width: u32,
    pub height: u32,
    pub rw_timeout_us: u64,
    pub reconnect_backoff: Duration,
    pub ffmpeg_bin: String,
    pub extra_input_args: Vec<String>,
    /// `None` reconnects indefinitely (production RTSP/HLS/MJPEG); `Some(0)` exits after first EOF (finite test video).
    pub max_reconnects: Option<usize>,
    /// Whether private/loopback HTTP(S) stream destinations are permitted (dev/test ONLY; default `false`).
    pub allow_private_http_streams: bool,
}

impl FfmpegCaptureConfig {
    /// Creates an FFmpeg capture configuration for an `rtsp://`, `rtsps://`, or `https://` stream
    /// with strict default HTTP(S) SSRF enforcement (`allow_private_http_streams = false`).
    pub fn rtsp(camera_id: impl Into<String>, stream_url: impl Into<String>, width: u32, height: u32) -> Self {
        Self::stream(camera_id, stream_url, width, height, false)
    }

    /// Creates an FFmpeg capture configuration for an `rtsp://`, `rtsps://`, `https://`, or
    /// (loopback dev/test only) `http://` stream with explicit SSRF policy.
    pub fn stream(
        camera_id: impl Into<String>,
        stream_url: impl Into<String>,
        width: u32,
        height: u32,
        allow_private_http_streams: bool,
    ) -> Self {
        Self {
            camera_id: camera_id.into(),
            stream_url: stream_url.into(),
            width,
            height,
            rw_timeout_us: 5_000_000,
            reconnect_backoff: Duration::from_secs(2),
            ffmpeg_bin: "ffmpeg".to_string(),
            extra_input_args: Vec::new(),
            max_reconnects: None,
            allow_private_http_streams,
        }
    }

    /// Builds exact `ffmpeg` CLI arguments for raw RGB24 frame extraction.
    ///
    /// Verified against `ffmpeg 9.0.2`:
    /// - `rtsp://` / `rtsps://`: `-rtsp_transport tcp -timeout <us>`
    /// - `https://` / `http://` (HLS `.m3u8` and MJPEG `multipart/x-mixed-replace`):
    ///   - `-protocol_whitelist https,tcp,tls,crypto` (or `http,https,tcp,tls,crypto` for dev/test
    ///     HTTP streams) so a malicious `.m3u8` playlist can NEVER open `file://` or local paths.
    ///   - `-rw_timeout <us>` for socket I/O timeouts.
    ///   - `-reconnect_on_network_error 1 -reconnect_delay_max 5` for transient TLS/TCP connect errors
    ///     without breaking MJPEG EOF handling or bypassing pre-spawn DNS SSRF checks on stream restart.
    ///   - `-max_redirects 0` to prevent 3xx HTTP redirect SSRF to private/metadata endpoints.
    pub fn build_ffmpeg_args(&self) -> Vec<String> {
        let mut args = vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
        ];

        let trimmed = self.stream_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let is_rtsp = lower.starts_with("rtsp://") || lower.starts_with("rtsps://");
        let is_https = lower.starts_with("https:");
        let is_http = lower.starts_with("http:");

        if is_rtsp {
            args.push("-rtsp_transport".to_string());
            args.push("tcp".to_string());
            args.push("-timeout".to_string());
            args.push(self.rw_timeout_us.to_string());
        } else if is_https || is_http {
            let whitelist = if is_https && !self.allow_private_http_streams {
                "https,tcp,tls,crypto"
            } else {
                "http,https,tcp,tls,crypto"
            };
            args.push("-protocol_whitelist".to_string());
            args.push(whitelist.to_string());
            args.push("-rw_timeout".to_string());
            args.push(self.rw_timeout_us.to_string());
            args.push("-reconnect_on_network_error".to_string());
            args.push("1".to_string());
            args.push("-reconnect_delay_max".to_string());
            args.push("5".to_string());
            args.push("-max_redirects".to_string());
            args.push("0".to_string());
        }

        args.extend(self.extra_input_args.iter().cloned());

        args.push("-i".to_string());
        args.push(trimmed.to_string());
        args.push("-vf".to_string());
        args.push(format!("scale={}:{}", self.width, self.height));
        args.push("-f".to_string());
        args.push("rawvideo".to_string());
        args.push("-pix_fmt".to_string());
        args.push("rgb24".to_string());
        args.push("pipe:1".to_string());
        args
    }
}

/// Validates an HTTP(S) camera stream URL and resolves its hostname via `std::net::ToSocketAddrs`
/// right before spawning `ffmpeg`, refusing to launch if ANY resolved IP matches
/// [`soc_core::is_private_ip`] (unless `allow_private_http == true`).
///
/// Non-HTTP(S) inputs (e.g., `rtsp://`, `rtsps://`, or `lavfi` test sources) pass through untouched.
pub fn verify_http_stream_ssrf(stream_url: &str, allow_private_http: bool) -> Result<(), String> {
    verify_http_stream_ssrf_with_resolver(stream_url, allow_private_http, |host, port| {
        (host, port)
            .to_socket_addrs()
            .map(|iter| iter.collect::<Vec<_>>())
            .map_err(|err| format!("DNS resolution failed for stream host '{host}': {err}"))
    })
}

/// Testable core of [`verify_http_stream_ssrf`] accepting a custom DNS resolver function.
pub fn verify_http_stream_ssrf_with_resolver<F>(
    stream_url: &str,
    allow_private_http: bool,
    resolve: F,
) -> Result<(), String>
where
    F: FnOnce(&str, u16) -> Result<Vec<SocketAddr>, String>,
{
    let lower = stream_url.trim().to_ascii_lowercase();
    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        return Ok(());
    }

    let normalized = validate_worker_stream_url(stream_url, allow_private_http)
        .map_err(|err| err.0)?;
    if allow_private_http {
        return Ok(());
    }

    let parsed = Url::parse(&normalized).map_err(|_| "invalid HTTP(S) streamUrl".to_string())?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "HTTP(S) streamUrl missing port".to_string())?;
    let Some(host) = parsed.host() else {
        return Err("HTTP(S) streamUrl missing host".to_string());
    };

    match host {
        Host::Ipv4(v4) => {
            if is_private_ip(IpAddr::V4(v4)) {
                return Err(format!(
                    "SSRF blocked: HTTP(S) stream IP {v4} is private, loopback, or link-local"
                ));
            }
            Ok(())
        }
        Host::Ipv6(v6) => {
            if is_private_ip(IpAddr::V6(v6)) {
                return Err(format!(
                    "SSRF blocked: HTTP(S) stream IP {v6} is private, loopback, or link-local"
                ));
            }
            Ok(())
        }
        Host::Domain(domain) => {
            let addrs = resolve(domain, port)?;
            if addrs.is_empty() {
                return Err(format!("stream host '{domain}' resolved to no addresses"));
            }
            for addr in &addrs {
                if is_private_ip(addr.ip()) {
                    return Err(format!(
                        "SSRF blocked: stream host '{domain}' resolved to private, loopback, or link-local IP {}",
                        addr.ip()
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Active handle to a background real-FFmpeg capture thread feeding a bounded 1-frame slot.
pub struct FfmpegCaptureHandle {
    slot: Arc<LatestFrameSlot<CapturedFrame>>,
    local_stop: StopSignal,
    active_child: Arc<Mutex<Option<Child>>>,
    thread: Option<JoinHandle<()>>,
}

struct ChildReapGuard {
    active_child: Arc<Mutex<Option<Child>>>,
}

impl Drop for ChildReapGuard {
    fn drop(&mut self) {
        let child = self
            .active_child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl FfmpegCaptureHandle {
    /// Spawns a dedicated FFmpeg capture thread feeding a bounded 1-frame latest-wins slot.
    pub fn spawn(config: FfmpegCaptureConfig, global_stop: StopSignal) -> Self {
        let slot = Arc::new(LatestFrameSlot::new());
        let local_stop = StopSignal::new();
        let active_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

        let thread_slot = Arc::clone(&slot);
        let thread_local_stop = local_stop.clone();
        let thread_global_stop = global_stop.clone();
        let thread_child = Arc::clone(&active_child);

        // Watcher thread kills the active ffmpeg process immediately if `global_stop` fires
        // so blocking stdout reads unblock without waiting for network timeout.
        let watcher_global = global_stop;
        let watcher_local = local_stop.clone();
        let watcher_child = Arc::clone(&active_child);
        let watcher_slot = Arc::clone(&slot);
        let _ = thread::Builder::new()
            .name(format!("cap-stop-{}", config.camera_id))
            .spawn(move || {
                while !watcher_local.is_stopped() {
                    if watcher_global.wait_timeout(Duration::from_millis(100)) {
                        watcher_local.trigger();
                        watcher_slot.close();
                        if let Some(ref mut c) = *watcher_child
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                        {
                            let _ = c.kill();
                        }
                        break;
                    }
                }
            });

        let thread_name = format!("cap-{}", config.camera_id);
        let handle = thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                capture_loop(
                    &config,
                    &thread_slot,
                    &thread_local_stop,
                    &thread_global_stop,
                    &thread_child,
                );
                thread_slot.close();
            })
            .expect("failed to spawn FFmpeg capture thread");

        Self {
            slot,
            local_stop,
            active_child,
            thread: Some(handle),
        }
    }

    pub fn dropped_frames(&self) -> u64 {
        self.slot.dropped_frames()
    }

    pub fn pushed_frames(&self) -> u64 {
        self.slot.pushed_frames()
    }
}

impl FrameSource for FfmpegCaptureHandle {
    fn next_frame(&mut self, timeout: Duration) -> RecvStatus<CapturedFrame> {
        self.slot.recv_timeout(timeout)
    }

    fn stop(&mut self) {
        self.local_stop.trigger();
        self.slot.close();
        if let Some(ref mut child) = *self
            .active_child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            let _ = child.kill();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        // Final reap safeguard in case anything remained.
        let leftover = self
            .active_child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut c) = leftover {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn dropped_frames(&self) -> u64 {
        self.slot.dropped_frames()
    }
}

impl Drop for FfmpegCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_loop(
    config: &FfmpegCaptureConfig,
    slot: &LatestFrameSlot<CapturedFrame>,
    local_stop: &StopSignal,
    global_stop: &StopSignal,
    active_child: &Arc<Mutex<Option<Child>>>,
) {
    let frame_bytes = match (config.width as usize)
        .checked_mul(config.height as usize)
        .and_then(|n| n.checked_mul(3))
    {
        Some(n) if n > 0 => n,
        _ => {
            warn!(camera_id = %config.camera_id, "invalid capture dimensions");
            return;
        }
    };

    let args = config.build_ffmpeg_args();
    let is_stopped = || local_stop.is_stopped() || global_stop.is_stopped();
    let mut attempt: usize = 0;

    while !is_stopped() {
        if let Err(err) =
            verify_http_stream_ssrf(&config.stream_url, config.allow_private_http_streams)
        {
            warn!(
                camera_id = %config.camera_id,
                error = %err,
                "refusing to spawn ffmpeg due to HTTP(S) stream SSRF validation"
            );
            if let Some(max_reconn) = config.max_reconnects {
                if attempt >= max_reconn {
                    break;
                }
            }
            attempt = attempt.saturating_add(1);
            let step = Duration::from_millis(100);
            let mut waited = Duration::ZERO;
            while waited < config.reconnect_backoff {
                if is_stopped() {
                    return;
                }
                let chunk = (config.reconnect_backoff - waited).min(step);
                if local_stop.wait_timeout(chunk) || global_stop.is_stopped() {
                    return;
                }
                waited += chunk;
            }
            continue;
        }

        let session_id = Uuid::new_v4();
        let spawn_res = Command::new(&config.ffmpeg_bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();

        match spawn_res {
            Ok(mut child) => {
                let Some(mut stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    let _ = child.wait();
                    warn!(camera_id = %config.camera_id, "ffmpeg stdout pipe unavailable");
                    break;
                };

                {
                    let mut guard = active_child.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(child);
                }
                let _reap_guard = ChildReapGuard {
                    active_child: Arc::clone(active_child),
                };

                let mut frames_in_session: u64 = 0;
                while !is_stopped() {
                    let mut buf = vec![0u8; frame_bytes];
                    match stdout.read_exact(&mut buf) {
                        Ok(()) => {
                            frames_in_session += 1;
                            let frame = CapturedFrame {
                                session_id,
                                captured_at: Utc::now(),
                                width: config.width,
                                height: config.height,
                                rgb24: buf,
                            };
                            if !slot.push_latest(frame) {
                                break;
                            }
                        }
                        Err(_) => {
                            break;
                        }
                    }
                }

                drop(_reap_guard);

                if is_stopped() {
                    break;
                }

                if frames_in_session > 0 {
                    info!(
                        camera_id = %config.camera_id,
                        frames = frames_in_session,
                        "capture stream ended; scheduling reconnect"
                    );
                } else {
                    warn!(
                        camera_id = %config.camera_id,
                        "capture unavailable; reconnecting"
                    );
                }
            }
            Err(err) => {
                warn!(
                    camera_id = %config.camera_id,
                    error = %err,
                    "failed to spawn ffmpeg capture subprocess; reconnecting"
                );
            }
        }

        if let Some(max_reconn) = config.max_reconnects {
            if attempt >= max_reconn {
                break;
            }
        }
        attempt = attempt.saturating_add(1);

        // Responsive reconnect backoff (default 2s): wakes immediately on local or global stop.
        let step = Duration::from_millis(100);
        let mut waited = Duration::ZERO;
        while waited < config.reconnect_backoff {
            if is_stopped() {
                return;
            }
            let chunk = (config.reconnect_backoff - waited).min(step);
            if local_stop.wait_timeout(chunk) || global_stop.is_stopped() {
                return;
            }
            waited += chunk;
        }
    }
}

/// Deterministic in-memory `FrameSource` backed by a bounded `LatestFrameSlot` (for unit/integration tests).
pub struct SlotFrameSource {
    slot: Arc<LatestFrameSlot<CapturedFrame>>,
}

impl SlotFrameSource {
    pub fn new() -> (Arc<LatestFrameSlot<CapturedFrame>>, Self) {
        let slot = Arc::new(LatestFrameSlot::new());
        (Arc::clone(&slot), Self { slot })
    }
}

impl FrameSource for SlotFrameSource {
    fn next_frame(&mut self, timeout: Duration) -> RecvStatus<CapturedFrame> {
        self.slot.recv_timeout(timeout)
    }

    fn stop(&mut self) {
        self.slot.close();
    }

    fn dropped_frames(&self) -> u64 {
        self.slot.dropped_frames()
    }
}
