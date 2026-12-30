//! CLI / environment configuration parsing and strict startup validation for `soc-worker`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use soc_core::{
    validate_api_base, validate_worker_stream_url, IngestCameraRecord, MIN_INGEST_TOKEN_LEN,
};
use thiserror::Error;

use crate::ort_ffi::{ExecutionProvider, OrtSessionConfig};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Invalid(String),
}

/// Raw CLI and environment options for `soc-worker`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "soc-worker",
    about = "Real RTSP/HTTPS (HLS/MJPEG) + YOLO26 ONNX Runtime + ByteTrack vision worker for the YOLO26 Security Platform"
)]
pub struct WorkerCli {
    /// Base URL of the SOC API server (HTTPS required off-loopback).
    #[arg(long, env = "SOC_API_BASE", default_value = "http://127.0.0.1:3000")]
    pub api_base: String,

    /// Machine ingest bearer token (minimum 32 characters).
    #[arg(long, env = "INGEST_TOKEN", default_value = "")]
    pub ingest_token: String,

    /// Path to trusted local YOLO26 ONNX weights file.
    #[arg(long, env = "SOC_MODEL_PATH")]
    pub model_path: PathBuf,

    /// Allow knife-only monitoring without firearm classes (stock COCO weights).
    #[arg(long, env = "SOC_KNIFE_ONLY", default_value_t = false)]
    pub knife_only: bool,

    /// Optional comma-separated subset of registered camera IDs to monitor.
    #[arg(long, env = "SOC_CAMERA_IDS", default_value = "")]
    pub camera_ids: String,

    /// Maximum number of concurrent camera workers (1..=32).
    #[arg(long, env = "SOC_MAX_CAMERAS", default_value_t = 4)]
    pub max_cameras: usize,

    /// Detection confidence threshold (0.4..=1.0).
    #[arg(long, env = "SOC_CONF", default_value_t = 0.4)]
    pub conf: f64,

    /// Sleep interval between processed frames per camera in seconds (0.0..=2.0).
    #[arg(long, env = "SOC_POLL_SECONDS", default_value_t = 0.25)]
    pub poll_seconds: f64,

    /// Target inference execution device (`cpu`, `cuda`, `cuda:<id>`, `tensorrt`, `tensorrt:<id>`).
    #[arg(long, env = "SOC_DEVICE", default_value = "cpu")]
    pub device: String,

    /// ONNX Runtime intra-op thread count per camera session (1..=64, default 1).
    #[arg(long, env = "SOC_INTRA_THREADS", default_value_t = 1)]
    pub intra_threads: usize,

    /// ONNX Runtime inter-op thread count per camera session (1..=16, default 1).
    #[arg(long, env = "SOC_INTER_THREADS", default_value_t = 1)]
    pub inter_threads: usize,

    /// Enable zero-copy pre-allocated I/O tensor binding when supported by the model.
    #[arg(long, env = "SOC_IO_BINDING", default_value_t = false)]
    pub io_binding: bool,

    /// Optional explicit path to `libonnxruntime.so`.
    #[arg(long, env = "ORT_DYLIB_PATH")]
    pub ort_dylib_path: Option<PathBuf>,

    /// Optional fallback JSON class names file when the ONNX model omits `names` metadata.
    #[arg(long = "class-names", env = "SOC_CLASS_NAMES_PATH")]
    pub class_names_path: Option<PathBuf>,

    /// Capture scale width in pixels (default 640).
    #[arg(long, env = "SOC_CAPTURE_WIDTH", default_value_t = 640)]
    pub capture_width: u32,

    /// Capture scale height in pixels (default 480).
    #[arg(long, env = "SOC_CAPTURE_HEIGHT", default_value_t = 480)]
    pub capture_height: u32,

    /// Interval in seconds between periodic live camera thumbnail uploads (default 30).
    #[arg(long, env = "SOC_SNAPSHOT_INTERVAL_SECONDS", default_value_t = 30)]
    pub snapshot_interval_seconds: u64,

    /// Allow private/loopback HTTP(S) camera stream URLs (dev/test ONLY; default false).
    #[arg(long, env = "SOC_ALLOW_PRIVATE_HTTP_STREAMS", default_value_t = false)]
    pub allow_private_http_streams: bool,
}

/// Validated worker runtime configuration.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub api_base: String,
    pub ingest_token: String,
    pub model_path: PathBuf,
    pub knife_only: bool,
    pub selected_camera_ids: HashSet<String>,
    pub max_cameras: usize,
    pub confidence: f64,
    pub poll_interval: Duration,
    pub device: String,
    pub execution_provider: ExecutionProvider,
    pub intra_threads: usize,
    pub inter_threads: usize,
    pub io_binding: bool,
    pub ort_dylib_path: Option<PathBuf>,
    pub class_names_path: Option<PathBuf>,
    pub capture_width: u32,
    pub capture_height: u32,
    pub snapshot_interval: Duration,
    pub allow_private_http_streams: bool,
}

impl WorkerConfig {
    /// Validates all CLI/env parameters before any model loading or network traffic occurs.
    pub fn from_cli(cli: WorkerCli) -> Result<Self, ConfigError> {
        let api_base = validate_api_base(&cli.api_base)
            .map_err(|e| ConfigError::Invalid(e.to_string()))?;

        if cli.ingest_token.len() < MIN_INGEST_TOKEN_LEN || !cli.model_path.is_file() {
            return Err(ConfigError::Invalid(
                "set INGEST_TOKEN (32+ characters) and SOC_MODEL_PATH to trusted local weights"
                    .into(),
            ));
        }

        if !(1..=32).contains(&cli.max_cameras)
            || !cli.conf.is_finite()
            || !(0.4..=1.0).contains(&cli.conf)
            || !cli.poll_seconds.is_finite()
            || !(0.0..=2.0).contains(&cli.poll_seconds)
        {
            return Err(ConfigError::Invalid(
                "invalid camera limit (1..=32), confidence (0.4..=1.0), or polling interval (0..=2)"
                    .into(),
            ));
        }

        if !(64..=3840).contains(&cli.capture_width) || !(64..=2160).contains(&cli.capture_height) {
            return Err(ConfigError::Invalid(
                "invalid capture resolution (width 64..=3840, height 64..=2160)".into(),
            ));
        }

        if !(5..=3600).contains(&cli.snapshot_interval_seconds) {
            return Err(ConfigError::Invalid(
                "snapshot interval must be in 5..=3600 seconds".into(),
            ));
        }

        if !(1..=64).contains(&cli.intra_threads) {
            return Err(ConfigError::Invalid(
                "SOC_INTRA_THREADS must be in 1..=64".into(),
            ));
        }

        if !(1..=16).contains(&cli.inter_threads) {
            return Err(ConfigError::Invalid(
                "SOC_INTER_THREADS must be in 1..=16".into(),
            ));
        }

        let execution_provider =
            ExecutionProvider::parse(&cli.device).map_err(ConfigError::Invalid)?;

        if let Some(ref class_path) = cli.class_names_path {
            if !class_path.is_file() {
                return Err(ConfigError::Invalid(format!(
                    "SOC_CLASS_NAMES_PATH '{}' is not a readable file",
                    class_path.display()
                )));
            }
        }

        let selected_camera_ids: HashSet<String> = cli
            .camera_ids
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .collect();

        Ok(Self {
            api_base,
            ingest_token: cli.ingest_token,
            model_path: cli.model_path,
            knife_only: cli.knife_only,
            selected_camera_ids,
            max_cameras: cli.max_cameras,
            confidence: cli.conf,
            poll_interval: Duration::from_secs_f64(cli.poll_seconds),
            device: execution_provider.to_string(),
            execution_provider,
            intra_threads: cli.intra_threads,
            inter_threads: cli.inter_threads,
            io_binding: cli.io_binding,
            ort_dylib_path: cli.ort_dylib_path,
            class_names_path: cli.class_names_path,
            capture_width: cli.capture_width,
            capture_height: cli.capture_height,
            snapshot_interval: Duration::from_secs(cli.snapshot_interval_seconds),
            allow_private_http_streams: cli.allow_private_http_streams,
        })
    }

    /// Filters registered cameras by `SOC_CAMERA_IDS`, enforces `1..=SOC_MAX_CAMERAS`,
    /// and verifies every selected camera has a valid `rtsp://`, `rtsps://`, or SSRF-checked
    /// `https://` (plus loopback `http://` when `allow_private_http_streams` is enabled) stream URL.
    pub fn select_and_validate_cameras(
        &self,
        mut cameras: Vec<IngestCameraRecord>,
    ) -> Result<Vec<IngestCameraRecord>, ConfigError> {
        if !self.selected_camera_ids.is_empty() {
            cameras.retain(|c| {
                self.selected_camera_ids
                    .contains(&c.camera_id.to_ascii_uppercase())
            });
            let found: HashSet<String> = cameras
                .iter()
                .map(|c| c.camera_id.to_ascii_uppercase())
                .collect();
            if found != self.selected_camera_ids {
                return Err(ConfigError::Invalid(
                    "some selected cameras in SOC_CAMERA_IDS are not registered".into(),
                ));
            }
        }

        if cameras.is_empty() || cameras.len() > self.max_cameras {
            return Err(ConfigError::Invalid(format!(
                "select 1 to SOC_MAX_CAMERAS ({}) registered cameras with SOC_CAMERA_IDS (found {})",
                self.max_cameras,
                cameras.len()
            )));
        }

        for cam in &mut cameras {
            cam.stream_url =
                validate_worker_stream_url(&cam.stream_url, self.allow_private_http_streams)
                    .map_err(|err| {
                        ConfigError::Invalid(format!(
                            "registered camera '{}' has an invalid or disallowed stream URL: {err}",
                            cam.camera_id
                        ))
                    })?;
        }

        Ok(cameras)
    }

    /// Builds the ONNX Runtime session configuration derived from this validated worker config.
    pub fn ort_session_config(&self) -> OrtSessionConfig {
        OrtSessionConfig {
            intra_op_threads: self.intra_threads as i32,
            inter_op_threads: self.inter_threads as i32,
            execution_provider: self.execution_provider,
            io_binding: self.io_binding,
        }
    }
}
