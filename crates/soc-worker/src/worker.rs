//! Per-camera isolated vision worker loop:
//! real FFmpeg capture -> reusable LetterboxScratch + native ONNX Runtime YOLO26 inference ->
//! real ByteTrack tracking -> SOC `/api/ingest` submission -> non-blocking background JPEG
//! evidence & periodic camera thumbnail uploader -> live pipeline telemetry.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use soc_core::{
    IngestCameraRecord, IngestPayload, WorkerTelemetry, MAX_OBSERVATIONS_PER_FRAME,
    MAX_SAFE_FRAME_ID,
};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::capture::{
    FfmpegCaptureConfig, FfmpegCaptureHandle, FrameSource, RecvStatus, StopSignal,
};
use crate::client::{
    encode_rgb24_to_jpeg, ClientError, IngestClient, IngestPostOutcome, DEFAULT_JPEG_QUALITY,
};
use crate::config::WorkerConfig;
use crate::onnx::{OnnxError, YoloOnnxSession};
use crate::ort_ffi::OrtRuntime;
use crate::tracker::{ByteTracker, TrackerConfig};
use crate::yolo::{LetterboxScratch, DEFAULT_NMS_IOU_THRESHOLD};

/// Maximum age of a captured frame before it is discarded without inference (5 seconds).
pub const MAX_FRAME_AGE_MS: i64 = 5_000;

/// Maximum gap between consecutive processed frames before rotating session & resetting tracker.
pub const MAX_CAPTURE_GAP_MS: i64 = 5_000;

/// Default bounded capacity of the per-worker background JPEG/HTTP upload queue.
pub const DEFAULT_UPLOAD_QUEUE_CAPACITY: usize = 8;

/// Default maximum time to wait for queued evidence/snapshot uploads to drain on shutdown.
pub const DEFAULT_UPLOAD_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// Number of recent raw RGB24 frames retained in the bounded pre-event ring buffer.
pub const PRE_EVENT_RING_CAPACITY: usize = 3;

/// Sliding window duration used to measure live processed-frame FPS.
pub const TELEMETRY_FPS_WINDOW: Duration = Duration::from_secs(5);

/// Maximum number of timestamps retained in the FPS sliding window.
pub const TELEMETRY_FPS_MAX_SAMPLES: usize = 256;

/// Exponential moving average smoothing factor (`alpha`) for inference latency in milliseconds.
pub const TELEMETRY_INFERENCE_EMA_ALPHA: f64 = 0.2;

/// Interval between periodic per-camera telemetry summary logs.
pub const TELEMETRY_LOG_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("ingest authentication rejected (HTTP {0})")]
    AuthRejected(u16),

    #[error("ONNX session error: {0}")]
    Onnx(#[from] OnnxError),
}

/// Runtime parameters for a single isolated camera worker loop.
#[derive(Debug, Clone)]
pub struct CameraWorkerParams {
    pub camera_id: String,
    pub confidence: f64,
    pub nms_iou: f32,
    pub poll_interval: Duration,
    pub snapshot_interval: Duration,
    pub jpeg_quality: u8,
}

impl CameraWorkerParams {
    pub fn from_config(camera_id: impl Into<String>, config: &WorkerConfig) -> Self {
        Self {
            camera_id: camera_id.into(),
            confidence: config.confidence,
            nms_iou: DEFAULT_NMS_IOU_THRESHOLD,
            poll_interval: config.poll_interval,
            snapshot_interval: config.snapshot_interval,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
        }
    }
}

/// Summary counters returned when a camera worker exits cleanly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerStats {
    pub frames_processed: u64,
    pub frames_posted: u64,
    pub frames_skipped_capacity: u64,
    pub frames_skipped_stale: u64,
    pub frames_dropped: u64,
    pub events_evidence_uploaded: u64,
    pub camera_snapshots_uploaded: u64,
    pub thumbnails_dropped: u64,
    pub events_dropped: u64,
}

// ─── Bounded Pre-Event RGB24 Frame Ring Buffer ───────────────────────────────

/// Immutable raw RGB24 frame payload shared with zero pixel-copy between the pre-event ring buffer
/// and the background JPEG encoder/uploader thread.
#[derive(Debug, Clone)]
pub struct RgbFrame {
    pub captured_at: DateTime<Utc>,
    pub width: u32,
    pub height: u32,
    pub rgb24: Vec<u8>,
}

/// Fixed-capacity ring buffer keeping the most recent `N` captured frames (default 3) in O(1)
/// bounded memory so triggering frames can be handed off to the background uploader via `Arc`
/// without holding any capture lock or copying multi-megabyte RGB24 pixel buffers.
#[derive(Debug)]
pub struct PreEventFrameRing {
    capacity: usize,
    frames: VecDeque<Arc<RgbFrame>>,
}

impl PreEventFrameRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            frames: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, frame: Arc<RgbFrame>) {
        if self.frames.len() >= self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    pub fn latest(&self) -> Option<Arc<RgbFrame>> {
        self.frames.back().cloned()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn frames(&self) -> &VecDeque<Arc<RgbFrame>> {
        &self.frames
    }
}

// ─── Live Per-Camera Pipeline Telemetry ──────────────────────────────────────

/// Point-in-time snapshot of live per-camera inference and capture telemetry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TelemetrySnapshot {
    pub inference_ms: f64,
    pub fps: f64,
    pub frames_dropped: u64,
}

impl TelemetrySnapshot {
    /// Converts this telemetry snapshot into the wire [`WorkerTelemetry`] payload sent on `/api/ingest`.
    pub fn to_worker_telemetry(self) -> WorkerTelemetry {
        WorkerTelemetry {
            inference_ms: if self.inference_ms.is_finite() {
                self.inference_ms.clamp(0.0, 600_000.0)
            } else {
                0.0
            },
            fps: if self.fps.is_finite() {
                self.fps.clamp(0.0, 10_000.0)
            } else {
                0.0
            },
            frames_dropped: self.frames_dropped.min(MAX_SAFE_FRAME_ID),
        }
    }
}

/// Tracks real per-camera exponential moving average inference latency (`inference_ms`),
/// sliding-window measured throughput (`fps`), and capture slot drops (`frames_dropped`).
#[derive(Debug)]
pub struct PipelineTelemetry {
    ema_alpha: f64,
    fps_window: Duration,
    max_samples: usize,
    inference_ema_ms: Option<f64>,
    frame_times: VecDeque<Instant>,
    frames_dropped: u64,
}

impl Default for PipelineTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl PipelineTelemetry {
    pub fn new() -> Self {
        Self::with_params(
            TELEMETRY_INFERENCE_EMA_ALPHA,
            TELEMETRY_FPS_WINDOW,
            TELEMETRY_FPS_MAX_SAMPLES,
        )
    }

    pub fn with_params(ema_alpha: f64, fps_window: Duration, max_samples: usize) -> Self {
        let cap = max_samples.max(2);
        Self {
            ema_alpha: ema_alpha.clamp(0.01, 1.0),
            fps_window,
            max_samples: cap,
            inference_ema_ms: None,
            frame_times: VecDeque::with_capacity(cap.min(256)),
            frames_dropped: 0,
        }
    }

    /// Records one completed inference frame at timestamp `now`.
    pub fn record_frame(
        &mut self,
        now: Instant,
        inference_duration: Duration,
        frames_dropped: u64,
    ) {
        let sample_ms = inference_duration.as_secs_f64() * 1000.0;
        if sample_ms.is_finite() && sample_ms >= 0.0 {
            self.inference_ema_ms = Some(match self.inference_ema_ms {
                Some(prev) => self.ema_alpha * sample_ms + (1.0 - self.ema_alpha) * prev,
                None => sample_ms,
            });
        }

        self.frames_dropped = frames_dropped;

        // Enforce monotonic timestamps and keep sliding window bounded.
        if let Some(&last) = self.frame_times.back() {
            if now < last {
                self.frame_times.clear();
            }
        }
        self.frame_times.push_back(now);
        while self.frame_times.len() > self.max_samples {
            self.frame_times.pop_front();
        }
        if !self.fps_window.is_zero() {
            while self.frame_times.len() > 2 {
                if let Some(&oldest) = self.frame_times.front() {
                    if now.saturating_duration_since(oldest) > self.fps_window {
                        self.frame_times.pop_front();
                        continue;
                    }
                }
                break;
            }
        }
    }

    /// Computes a current [`TelemetrySnapshot`] from recorded samples.
    pub fn snapshot(&self) -> TelemetrySnapshot {
        let inference_ms = self.inference_ema_ms.unwrap_or(0.0);
        let fps = if self.frame_times.len() >= 2 {
            let first = *self.frame_times.front().unwrap();
            let last = *self.frame_times.back().unwrap();
            let span = last.saturating_duration_since(first).as_secs_f64();
            if span > 1e-6 {
                let raw = (self.frame_times.len() - 1) as f64 / span;
                if raw.is_finite() {
                    raw.clamp(0.0, 10_000.0)
                } else {
                    0.0
                }
            } else {
                0.0
            }
        } else {
            0.0
        };

        TelemetrySnapshot {
            inference_ms: (inference_ms * 100.0).round() / 100.0,
            fps: (fps * 100.0).round() / 100.0,
            frames_dropped: self.frames_dropped,
        }
    }
}

// ─── Non-Blocking Background JPEG Encoder & Uploader ─────────────────────────

/// Queued visual upload task executed off the inference hot path.
#[derive(Debug, Clone)]
pub struct UploadJob {
    pub camera_id: String,
    /// Alert event IDs requiring high-priority evidence JPEG upload.
    pub event_ids: Vec<String>,
    /// Whether to also upload this frame as the live camera thumbnail snapshot.
    pub upload_snapshot: bool,
    pub frame: Arc<RgbFrame>,
    pub jpeg_quality: u8,
}

impl UploadJob {
    /// Returns `true` if this job carries one or more high-priority alert evidence uploads.
    pub fn is_event(&self) -> bool {
        !self.event_ids.is_empty()
    }
}

/// Completion statistics returned when [`BackgroundUploader::finish_and_drain`] completes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UploaderStats {
    pub evidence_uploaded: u64,
    pub snapshots_uploaded: u64,
    pub thumbnails_dropped: u64,
    pub events_dropped: u64,
    pub auth_rejected: Option<u16>,
}

struct UploadQueueState {
    jobs: VecDeque<UploadJob>,
    closed: bool,
    dropped_thumbnails: u64,
    dropped_events: u64,
    evidence_uploaded: u64,
    snapshots_uploaded: u64,
    auth_rejected: Option<u16>,
}

/// Bounded, priority-aware background JPEG encoding and HTTP upload thread for a camera worker.
///
/// Guarantees the inference loop never stalls on JPEG compression or HTTP evidence/snapshot
/// network round trips:
/// - Bounded queue (default capacity 8): when congested, drops the oldest thumbnail first and
///   never evicts an event evidence upload in favor of a thumbnail.
/// - Dequeues event evidence jobs ahead of thumbnail-only jobs.
/// - Propagates HTTP `401`/`403` authentication rejections immediately via [`StopSignal`].
/// - Cleanly drains pending uploads on shutdown up to a bounded drain timeout.
pub struct BackgroundUploader {
    capacity: usize,
    shared: Arc<(Mutex<UploadQueueState>, Condvar)>,
    drain_tx: watch::Sender<Option<Instant>>,
    thread: Option<JoinHandle<()>>,
}

impl BackgroundUploader {
    /// Spawns a dedicated background uploader thread with the given bounded queue `capacity`.
    pub fn spawn(
        camera_id: &str,
        capacity: usize,
        client: IngestClient,
        rt_handle: Handle,
        stop: StopSignal,
    ) -> Self {
        let cap = capacity.max(1);
        let shared = Arc::new((
            Mutex::new(UploadQueueState {
                jobs: VecDeque::with_capacity(cap),
                closed: false,
                dropped_thumbnails: 0,
                dropped_events: 0,
                evidence_uploaded: 0,
                snapshots_uploaded: 0,
                auth_rejected: None,
            }),
            Condvar::new(),
        ));
        let (drain_tx, drain_rx) = watch::channel::<Option<Instant>>(None);

        let bg_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name(format!("upload-{camera_id}"))
            .spawn(move || {
                uploader_thread_loop(bg_shared, client, rt_handle, stop, drain_rx);
            })
            .expect("failed to spawn background evidence uploader thread");

        Self {
            capacity: cap,
            shared,
            drain_tx,
            thread: Some(thread),
        }
    }

    /// Enqueues a JPEG encode + HTTP upload job without blocking.
    ///
    /// Returns `true` if queued, or `false` if the uploader is closed, auth-rejected, or the
    /// queue is full of higher-priority event jobs and a thumbnail was shed.
    pub fn enqueue(&self, job: UploadJob) -> bool {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.auth_rejected.is_some() {
            return false;
        }

        if state.jobs.len() >= self.capacity {
            if !job.is_event() {
                // Incoming thumbnail: evict oldest thumbnail to keep the freshest thumbnail,
                // or shed incoming thumbnail if all slots hold high-priority event uploads.
                if let Some(pos) = state.jobs.iter().position(|j| !j.is_event()) {
                    state.jobs.remove(pos);
                    state.dropped_thumbnails = state.dropped_thumbnails.saturating_add(1);
                    state.jobs.push_back(job);
                    cvar.notify_one();
                    return true;
                }
                state.dropped_thumbnails = state.dropped_thumbnails.saturating_add(1);
                return false;
            }

            // Incoming event evidence job: evict oldest thumbnail first; only evict oldest
            // event if every slot is already saturated with event jobs.
            if let Some(pos) = state.jobs.iter().position(|j| !j.is_event()) {
                state.jobs.remove(pos);
                state.dropped_thumbnails = state.dropped_thumbnails.saturating_add(1);
            } else {
                state.jobs.pop_front();
                state.dropped_events = state.dropped_events.saturating_add(1);
                warn!(
                    camera_id = %job.camera_id,
                    capacity = self.capacity,
                    "background evidence queue saturated with events; dropped oldest pending event upload"
                );
            }
        }

        state.jobs.push_back(job);
        cvar.notify_one();
        true
    }

    /// Returns `Some(status_code)` if a background upload received HTTP `401` or `403`.
    pub fn auth_rejected(&self) -> Option<u16> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .auth_rejected
    }

    /// Returns the number of jobs currently waiting in the upload queue.
    pub fn pending_count(&self) -> usize {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .len()
    }

    /// Returns a snapshot of upload statistics so far.
    pub fn stats(&self) -> UploaderStats {
        let (lock, _) = &*self.shared;
        let state = lock.lock().unwrap_or_else(|e| e.into_inner());
        UploaderStats {
            evidence_uploaded: state.evidence_uploaded,
            snapshots_uploaded: state.snapshots_uploaded,
            thumbnails_dropped: state.dropped_thumbnails,
            events_dropped: state.dropped_events,
            auth_rejected: state.auth_rejected,
        }
    }

    /// Closes the queue to new jobs and drains pending uploads cleanly up to `drain_timeout`.
    pub fn finish_and_drain(&mut self, drain_timeout: Duration) -> UploaderStats {
        let deadline = Instant::now() + drain_timeout;
        let _ = self.drain_tx.send(Some(deadline));
        {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.stats()
    }
}

impl Drop for BackgroundUploader {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.finish_and_drain(Duration::from_millis(250));
        }
    }
}

async fn run_with_drain_deadline<F, T>(
    fut: F,
    drain_rx: &mut watch::Receiver<Option<Instant>>,
) -> Option<T>
where
    F: Future<Output = T>,
{
    tokio::pin!(fut);
    loop {
        let maybe_deadline = *drain_rx.borrow();
        if let Some(deadline) = maybe_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            tokio::select! {
                biased;
                res = &mut fut => return Some(res),
                _ = tokio::time::sleep(remaining) => return None,
            }
        } else {
            tokio::select! {
                biased;
                res = &mut fut => return Some(res),
                changed = drain_rx.changed() => {
                    if changed.is_err() {
                        return Some(fut.await);
                    }
                }
            }
        }
    }
}

fn uploader_thread_loop(
    shared: Arc<(Mutex<UploadQueueState>, Condvar)>,
    client: IngestClient,
    rt_handle: Handle,
    stop: StopSignal,
    mut drain_rx: watch::Receiver<Option<Instant>>,
) {
    let (lock, cvar) = &*shared;

    loop {
        // Pop next job, strictly prioritizing event evidence jobs over thumbnail-only jobs.
        let job = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.auth_rejected.is_some() {
                    break None;
                }
                if let Some(deadline) = *drain_rx.borrow() {
                    if Instant::now() >= deadline {
                        break None;
                    }
                }
                if let Some(pos) = state.jobs.iter().position(|j| j.is_event()) {
                    break state.jobs.remove(pos);
                }
                if let Some(front) = state.jobs.pop_front() {
                    break Some(front);
                }
                if state.closed {
                    break None;
                }
                state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };

        let Some(job) = job else {
            break;
        };

        let jpeg = match encode_rgb24_to_jpeg(
            &job.frame.rgb24,
            job.frame.width,
            job.frame.height,
            job.jpeg_quality,
        ) {
            Ok(bytes) => bytes,
            Err(err) => {
                warn!(
                    camera_id = %job.camera_id,
                    error = %err,
                    "failed to encode RGB24 frame to JPEG on background uploader"
                );
                continue;
            }
        };

        let mut jpeg_opt = Some(jpeg);
        let mut auth_failure: Option<u16> = None;
        let mut drain_expired = false;

        if !job.event_ids.is_empty() {
            info!(
                camera_id = %job.camera_id,
                count = job.event_ids.len(),
                "alert(s) fired; uploading triggering JPEG evidence asynchronously"
            );
            let total_events = job.event_ids.len();
            for (idx, event_id) in job.event_ids.iter().enumerate() {
                let bytes = if idx + 1 == total_events && !job.upload_snapshot {
                    jpeg_opt.take().unwrap_or_default()
                } else {
                    jpeg_opt.as_ref().cloned().unwrap_or_default()
                };

                let upload_res = rt_handle.block_on(run_with_drain_deadline(
                    client.upload_event_evidence(event_id, bytes),
                    &mut drain_rx,
                ));
                match upload_res {
                    Some(Ok(_)) => {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        state.evidence_uploaded = state.evidence_uploaded.saturating_add(1);
                    }
                    Some(Err(ClientError::AuthRejected(code))) => {
                        auth_failure = Some(code);
                        break;
                    }
                    Some(Err(err)) => {
                        warn!(
                            camera_id = %job.camera_id,
                            event_id = %event_id,
                            error = %err,
                            "failed to upload event evidence JPEG"
                        );
                    }
                    None => {
                        warn!(
                            camera_id = %job.camera_id,
                            event_id = %event_id,
                            "evidence upload drain timeout reached on shutdown"
                        );
                        drain_expired = true;
                        break;
                    }
                }
            }
        }

        if let Some(code) = auth_failure {
            error!(
                camera_id = %job.camera_id,
                status = code,
                "evidence upload authentication rejected; terminating worker"
            );
            {
                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                state.auth_rejected = Some(code);
                state.jobs.clear();
            }
            stop.trigger();
            break;
        }
        if drain_expired {
            break;
        }

        if job.upload_snapshot {
            let bytes = jpeg_opt.take().unwrap_or_default();
            let snap_res = rt_handle.block_on(run_with_drain_deadline(
                client.upload_camera_snapshot(&job.camera_id, bytes),
                &mut drain_rx,
            ));
            match snap_res {
                Some(Ok(_)) => {
                    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    state.snapshots_uploaded = state.snapshots_uploaded.saturating_add(1);
                }
                Some(Err(ClientError::AuthRejected(code))) => {
                    error!(
                        camera_id = %job.camera_id,
                        status = code,
                        "camera snapshot upload authentication rejected; terminating worker"
                    );
                    {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        state.auth_rejected = Some(code);
                        state.jobs.clear();
                    }
                    stop.trigger();
                    break;
                }
                Some(Err(err)) => {
                    warn!(
                        camera_id = %job.camera_id,
                        error = %err,
                        "failed to upload live camera thumbnail JPEG"
                    );
                }
                None => {
                    warn!(
                        camera_id = %job.camera_id,
                        "camera snapshot upload drain timeout reached on shutdown"
                    );
                    break;
                }
            }
        }
    }
}

// ─── Per-Camera Isolated Worker Loop ─────────────────────────────────────────

/// Runs a production camera worker with its own dedicated ONNX session, FFmpeg capture thread,
/// reusable letterbox scratch buffer, ByteTrack tracker, and non-blocking evidence uploader.
pub fn run_camera_worker(
    camera: IngestCameraRecord,
    config: &WorkerConfig,
    runtime: Arc<OrtRuntime>,
    client: IngestClient,
    rt_handle: Handle,
    stop: StopSignal,
) -> Result<WorkerStats, WorkerError> {
    let session = YoloOnnxSession::from_file_with_config(
        runtime,
        &config.model_path,
        config.class_names_path.as_deref(),
        config.knife_only,
        config.ort_session_config(),
    )?;

    let capture_cfg = FfmpegCaptureConfig::stream(
        camera.camera_id.clone(),
        camera.stream_url.clone(),
        config.capture_width,
        config.capture_height,
        config.allow_private_http_streams,
    );
    let source = FfmpegCaptureHandle::spawn(capture_cfg, stop.clone());
    let params = CameraWorkerParams::from_config(camera.camera_id, config);

    run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
}

/// Runs the full real vision pipeline against any [`FrameSource`] (production FFmpeg RTSP or
/// test FFmpeg stream/file source) with a real [`YoloOnnxSession`], [`LetterboxScratch`],
/// [`ByteTracker`], [`BackgroundUploader`], and live [`PipelineTelemetry`].
pub fn run_camera_worker_with_source<F: FrameSource>(
    params: CameraWorkerParams,
    mut session: YoloOnnxSession,
    mut source: F,
    client: IngestClient,
    rt_handle: Handle,
    stop: StopSignal,
) -> Result<WorkerStats, WorkerError> {
    let tracker_cfg = TrackerConfig::from_conf(params.confidence);
    let decode_conf = tracker_cfg.low_conf_thresh as f32;
    let mut tracker = ByteTracker::new(tracker_cfg);
    let model_digest = session.model_digest().to_string();

    let (input_w, input_h) = session.input_dimensions();
    let mut letterbox_scratch = LetterboxScratch::with_capacity(input_w, input_h);
    let mut pre_event_ring = PreEventFrameRing::new(PRE_EVENT_RING_CAPACITY);
    let mut telemetry = PipelineTelemetry::new();
    let mut uploader = BackgroundUploader::spawn(
        &params.camera_id,
        DEFAULT_UPLOAD_QUEUE_CAPACITY,
        client.clone(),
        rt_handle.clone(),
        stop.clone(),
    );

    let mut ingest_session_id = Uuid::new_v4();
    let mut last_capture_session: Option<Uuid> = None;
    let mut last_capture: Option<DateTime<Utc>> = None;
    let mut frame_id: u64 = 0;
    let mut last_snapshot_at: Option<Instant> = None;
    let mut last_telemetry_log_at = Instant::now();
    let mut stats = WorkerStats::default();

    let loop_result: Result<(), WorkerError> = loop {
        if let Some(code) = uploader.auth_rejected() {
            stop.trigger();
            break Err(WorkerError::AuthRejected(code));
        }
        if stop.is_stopped() {
            break Ok(());
        }

        let frame = match source.next_frame(Duration::from_secs(1)) {
            RecvStatus::Frame(frame) => frame,
            RecvStatus::Timeout => continue,
            RecvStatus::Closed => break Ok(()),
        };

        let now = Utc::now();
        // Normalize to exact microsecond precision (matching wire format & soc-db) so strict
        // monotonic checks match what soc-server parses from `capturedAt`.
        let captured_at = DateTime::from_timestamp_micros(frame.captured_at.timestamp_micros())
            .unwrap_or(frame.captured_at);
        if (now - captured_at).num_milliseconds() > MAX_FRAME_AGE_MS {
            stats.frames_skipped_stale += 1;
            continue;
        }

        // Prevent `409 out of order frame` when SOC_POLL_SECONDS=0 and two frames share the
        // same microsecond timestamp or clock steps backward.
        if last_capture.is_some_and(|prev| captured_at <= prev) {
            stats.frames_skipped_stale += 1;
            continue;
        }

        let session_changed = last_capture_session != Some(frame.session_id);
        let gap_exceeded = last_capture
            .is_some_and(|prev| (captured_at - prev).num_milliseconds() > MAX_CAPTURE_GAP_MS);
        if session_changed || gap_exceeded {
            last_capture_session = Some(frame.session_id);
            ingest_session_id = Uuid::new_v4();
            frame_id = 0;
            tracker.reset();
        }
        last_capture = Some(captured_at);

        let infer_start = Instant::now();
        let detections = match session.infer_rgb24_with_scratch(
            &mut letterbox_scratch,
            &frame.rgb24,
            frame.width,
            frame.height,
            decode_conf,
            params.nms_iou,
        ) {
            Ok(dets) => dets,
            Err(err) => {
                warn!(
                    camera_id = %params.camera_id,
                    error = %err,
                    "ONNX inference error on frame; skipping"
                );
                continue;
            }
        };
        let infer_elapsed = infer_start.elapsed();
        let dropped_now = source.dropped_frames();
        telemetry.record_frame(Instant::now(), infer_elapsed, dropped_now);

        let observations = tracker.update(&detections, captured_at);
        stats.frames_processed += 1;

        // Move RGB24 buffer into bounded pre-event ring with zero pixel-byte copying.
        let shared_frame = Arc::new(RgbFrame {
            captured_at,
            width: frame.width,
            height: frame.height,
            rgb24: frame.rgb24,
        });
        pre_event_ring.push(Arc::clone(&shared_frame));

        let current_frame_id = frame_id;
        frame_id = frame_id.saturating_add(1);

        if observations.len() > MAX_OBSERVATIONS_PER_FRAME {
            stats.frames_skipped_capacity += 1;
            warn!(
                camera_id = %params.camera_id,
                count = observations.len(),
                "detection capacity exceeded (>64); frame skipped"
            );
            continue;
        }

        let telem_snapshot = telemetry.snapshot();
        if last_telemetry_log_at.elapsed() >= TELEMETRY_LOG_INTERVAL {
            last_telemetry_log_at = Instant::now();
            info!(
                camera_id = %params.camera_id,
                fps = telem_snapshot.fps,
                inference_ms = telem_snapshot.inference_ms,
                frames_dropped = telem_snapshot.frames_dropped,
                frames_processed = stats.frames_processed,
                upload_queue_depth = uploader.pending_count(),
                "camera pipeline telemetry"
            );
        }

        let payload = IngestPayload {
            kind: "observations".to_string(),
            camera_id: params.camera_id.clone(),
            session_id: ingest_session_id.to_string(),
            frame_id: current_frame_id,
            captured_at: captured_at.to_rfc3339_opts(SecondsFormat::Micros, true),
            model: model_digest.clone(),
            observations,
            telemetry: Some(telem_snapshot.to_worker_telemetry()),
        };

        let post_result = rt_handle.block_on(client.post_ingest(&payload));
        match post_result {
            Ok(IngestPostOutcome::Accepted(resp)) => {
                stats.frames_posted += 1;

                let need_evidence = !resp.events_fired.is_empty();
                let need_snapshot = last_snapshot_at
                    .is_none_or(|prev| prev.elapsed() >= params.snapshot_interval);

                if need_evidence || need_snapshot {
                    if need_snapshot {
                        last_snapshot_at = Some(Instant::now());
                    }
                    let job = UploadJob {
                        camera_id: params.camera_id.clone(),
                        event_ids: resp.events_fired,
                        upload_snapshot: need_snapshot,
                        frame: shared_frame,
                        jpeg_quality: params.jpeg_quality,
                    };
                    let _ = uploader.enqueue(job);
                }
            }
            Ok(IngestPostOutcome::Rejected { status, body }) => {
                warn!(
                    camera_id = %params.camera_id,
                    status,
                    body = %body,
                    "ingest rejected frame"
                );
            }
            Err(ClientError::AuthRejected(code)) => {
                error!(
                    camera_id = %params.camera_id,
                    status = code,
                    "ingest authentication rejected; terminating worker"
                );
                stop.trigger();
                break Err(WorkerError::AuthRejected(code));
            }
            Err(err) => {
                warn!(
                    camera_id = %params.camera_id,
                    error = %err,
                    "ingest unavailable; frame discarded"
                );
            }
        }

        if stop.wait_timeout(params.poll_interval) {
            break Ok(());
        }
    };

    source.stop();
    stats.frames_dropped = source.dropped_frames();

    // Drain queued evidence & snapshot uploads cleanly within the bounded shutdown timeout
    // (skip waiting if terminating immediately on an auth rejection).
    let drain_timeout = if matches!(loop_result, Err(WorkerError::AuthRejected(_))) {
        Duration::ZERO
    } else {
        DEFAULT_UPLOAD_DRAIN_TIMEOUT
    };
    let upload_stats = uploader.finish_and_drain(drain_timeout);
    stats.events_evidence_uploaded = upload_stats.evidence_uploaded;
    stats.camera_snapshots_uploaded = upload_stats.snapshots_uploaded;
    stats.thumbnails_dropped = upload_stats.thumbnails_dropped;
    stats.events_dropped = upload_stats.events_dropped;

    match loop_result {
        Err(err) => Err(err),
        Ok(()) => {
            if let Some(code) = upload_stats.auth_rejected {
                Err(WorkerError::AuthRejected(code))
            } else {
                Ok(stats)
            }
        }
    }
}
