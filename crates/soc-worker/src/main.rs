//! Real camera frame ingestion, native ONNX Runtime YOLO26 inference, ByteTrack tracking,
//! and SOC ingest/evidence upload daemon (`soc-worker`).

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use clap::Parser;
use tokio::runtime::Handle;
use tracing::{error, info};

use soc_worker::capture::StopSignal;
use soc_worker::client::IngestClient;
use soc_worker::config::{WorkerCli, WorkerConfig};
use soc_worker::onnx::YoloOnnxSession;
use soc_worker::ort_ffi::OrtRuntime;
use soc_worker::worker::run_camera_worker;

struct WorkerPanicGuard {
    camera_id: String,
    failed: Arc<AtomicBool>,
    stop: StopSignal,
    done_tx: tokio::sync::mpsc::UnboundedSender<(String, bool)>,
    finished_normally: bool,
}

impl Drop for WorkerPanicGuard {
    fn drop(&mut self) {
        if !self.finished_normally {
            error!(
                camera_id = %self.camera_id,
                "camera worker thread panicked; stopping remaining workers"
            );
            self.failed.store(true, Ordering::SeqCst);
            self.stop.trigger();
            let _ = self.done_tx.send((self.camera_id.clone(), true));
        }
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();

    let cli = WorkerCli::parse();
    let config = match WorkerConfig::from_cli(cli) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };

    // Load native ONNX Runtime shared library once for the process.
    let ort_runtime = match OrtRuntime::load(config.ort_dylib_path.as_deref()) {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("ONNX Runtime initialization failed: {err}");
            return ExitCode::from(2);
        }
    };

    // Startup weights & weapon-class validation probe (rejects stock COCO weights for firearms
    // unless SOC_KNIFE_ONLY=true) and SHA-256 provenance verification.
    let (model_digest, input_dims, class_count, active_provider) =
        match YoloOnnxSession::from_file_with_config(
            Arc::clone(&ort_runtime),
            &config.model_path,
            config.class_names_path.as_deref(),
            config.knife_only,
            config.ort_session_config(),
        ) {
            Ok(probe) => (
                probe.model_digest().to_string(),
                probe.input_dimensions(),
                probe.class_names().len(),
                probe.active_provider(),
            ),
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::from(2);
            }
        };

    let client = match IngestClient::new(&config.api_base, &config.ingest_token) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("failed to initialize ingest HTTP client: {err}");
            return ExitCode::from(2);
        }
    };

    let registered = match client.fetch_cameras().await {
        Ok(cams) => cams,
        Err(err) => {
            eprintln!("camera registry fetch failed: {err}");
            return ExitCode::from(2);
        }
    };

    let cameras = match config.select_and_validate_cameras(registered) {
        Ok(cams) => cams,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };

    info!(
        ort_version = ort_runtime.version(),
        ort_api = ort_runtime.api_version(),
        model_digest = %model_digest,
        input_w = input_dims.0,
        input_h = input_dims.1,
        classes = class_count,
        cameras = cameras.len(),
        knife_only = config.knife_only,
        device = %config.device,
        active_provider = %active_provider,
        intra_threads = config.intra_threads,
        inter_threads = config.inter_threads,
        io_binding = config.io_binding,
        allow_private_http_streams = config.allow_private_http_streams,
        "Starting isolated YOLO26 camera workers; four consecutive processed-frame confirmations required"
    );

    let stop = StopSignal::new();
    let failed = Arc::new(AtomicBool::new(false));
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<(String, bool)>();
    let rt_handle = Handle::current();

    let mut handles = Vec::with_capacity(cameras.len());
    for camera in cameras {
        let cam_id = camera.camera_id.clone();
        let cfg = config.clone();
        let ort = Arc::clone(&ort_runtime);
        let cli = client.clone();
        let handle = rt_handle.clone();
        let worker_stop = stop.clone();
        let worker_failed = Arc::clone(&failed);
        let tx = done_tx.clone();

        let join = thread::Builder::new()
            .name(format!("worker-{}", cam_id))
            .spawn(move || {
                let mut panic_guard = WorkerPanicGuard {
                    camera_id: cam_id.clone(),
                    failed: Arc::clone(&worker_failed),
                    stop: worker_stop.clone(),
                    done_tx: tx.clone(),
                    finished_normally: false,
                };
                let res = run_camera_worker(camera, &cfg, ort, cli, handle, worker_stop.clone());
                let is_err = match res {
                    Ok(stats) => {
                        info!(
                            camera_id = %cam_id,
                            frames_processed = stats.frames_processed,
                            frames_posted = stats.frames_posted,
                            frames_dropped = stats.frames_dropped,
                            evidence_uploads = stats.events_evidence_uploaded,
                            snapshots = stats.camera_snapshots_uploaded,
                            thumbnails_dropped = stats.thumbnails_dropped,
                            "camera worker exited cleanly"
                        );
                        false
                    }
                    Err(err) => {
                        error!(camera_id = %cam_id, error = %err, "camera worker terminated with error");
                        worker_failed.store(true, Ordering::SeqCst);
                        worker_stop.trigger();
                        true
                    }
                };
                panic_guard.finished_normally = true;
                let _ = tx.send((cam_id, is_err));
            })
            .expect("failed to spawn camera worker thread");
        handles.push(join);
    }
    drop(done_tx);

    // Wait for graceful shutdown signal (SIGINT / SIGTERM) OR unexpected worker failure.
    let signal_stop = stop.clone();
    tokio::select! {
        _ = wait_for_shutdown_signal() => {
            info!("shutdown signal received; stopping camera workers");
            signal_stop.trigger();
        }
        msg = done_rx.recv() => {
            match msg {
                Some((cam_id, true)) => {
                    error!(camera_id = %cam_id, "stopping remaining workers after fatal worker error");
                    signal_stop.trigger();
                }
                Some((cam_id, false)) if !signal_stop.is_stopped() => {
                    error!(camera_id = %cam_id, "camera worker exited unexpectedly; stopping remaining workers");
                    failed.store(true, Ordering::SeqCst);
                    signal_stop.trigger();
                }
                Some((_, false)) | None => {}
            }
        }
    }

    // Reap all worker OS threads cleanly; propagate any thread panic into the exit code.
    let join_failed = Arc::clone(&failed);
    let _ = tokio::task::spawn_blocking(move || {
        for h in handles {
            if h.join().is_err() {
                join_failed.store(true, Ordering::SeqCst);
            }
        }
    })
    .await;

    if failed.load(Ordering::SeqCst) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
