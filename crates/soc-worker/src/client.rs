//! HTTP ingest and real JPEG visual evidence upload client for `soc-server`.
//!
//! Enforces worker security posture:
//! - No HTTP redirects (`Policy::none()`).
//! - Ignores proxy environment variables (`no_proxy()`, mirroring `http.trust_env = False`).
//! - Never sends an `Origin` header on `/api/ingest*`.
//! - Sends `Authorization: Bearer <token>` on every request.
//! - Distinguishes fatal HTTP `401`/`403` authentication rejections from transient failures.

use std::io::Cursor;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::ExtendedColorType;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::Client;
use soc_core::{
    EvidenceUploadResponse, IngestCameraRecord, IngestCamerasResponse, IngestPayload,
    IngestResponse,
};
use thiserror::Error;

/// Default JPEG quality for evidence and live camera thumbnails.
pub const DEFAULT_JPEG_QUALITY: u8 = 82;

/// Maximum evidence JPEG upload payload size (matches `soc-server` 5 MiB cap).
pub const MAX_EVIDENCE_JPEG_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("ingest authentication rejected: HTTP {0}")]
    AuthRejected(u16),

    #[error("unexpected HTTP status {status}: {body}")]
    HttpStatus { status: u16, body: String },

    #[error("HTTP transport error: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("failed to decode server response: {0}")]
    Decode(String),

    #[error("failed to encode JPEG frame: {0}")]
    Encode(String),
}

/// Result of posting one observation frame to `POST /api/ingest`.
#[derive(Debug, Clone)]
pub enum IngestPostOutcome {
    Accepted(IngestResponse),
    Rejected { status: u16, body: String },
}

/// Encodes an RGB24 pixel buffer to a real JPEG byte vector using `image`.
pub fn encode_rgb24_to_jpeg(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>, ClientError> {
    if width == 0 || height == 0 {
        return Err(ClientError::Encode(format!(
            "invalid image dimensions {width}x{height}"
        )));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| ClientError::Encode("image dimension overflow".into()))?;
    if rgb.len() != expected {
        return Err(ClientError::Encode(format!(
            "RGB24 length {} does not match {}x{}x3 ({expected})",
            rgb.len(),
            width,
            height
        )));
    }

    let mut out = Cursor::new(Vec::with_capacity(32 * 1024));
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality.clamp(10, 100));
    encoder
        .encode(rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|e| ClientError::Encode(e.to_string()))?;

    let bytes = out.into_inner();
    if bytes.len() > MAX_EVIDENCE_JPEG_BYTES {
        return Err(ClientError::Encode(format!(
            "encoded JPEG size {} exceeds {} byte limit",
            bytes.len(),
            MAX_EVIDENCE_JPEG_BYTES
        )));
    }
    Ok(bytes)
}

/// Machine-authenticated HTTP client for `soc-server` ingest & evidence endpoints.
#[derive(Clone)]
pub struct IngestClient {
    http: Client,
    api_base: String,
    bearer_header: String,
}

impl IngestClient {
    pub fn new(api_base: impl Into<String>, ingest_token: &str) -> Result<Self, ClientError> {
        let http = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;

        Ok(Self {
            http,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            bearer_header: format!("Bearer {ingest_token}"),
        })
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// Fetches registered cameras (with raw `streamUrl`) from `GET /api/ingest/cameras`.
    pub async fn fetch_cameras(&self) -> Result<Vec<IngestCameraRecord>, ClientError> {
        let url = format!("{}/api/ingest/cameras", self.api_base);
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, &self.bearer_header)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ClientError::AuthRejected(status));
        }
        if status != 200 {
            let body = resp.text().await.unwrap_or_default();
            return Err(ClientError::HttpStatus { status, body });
        }

        let parsed: IngestCamerasResponse = resp
            .json()
            .await
            .map_err(|e| ClientError::Decode(e.to_string()))?;
        Ok(parsed.cameras)
    }

    /// Posts tracked observations for one processed frame to `POST /api/ingest`.
    pub async fn post_ingest(
        &self,
        payload: &IngestPayload,
    ) -> Result<IngestPostOutcome, ClientError> {
        let url = format!("{}/api/ingest", self.api_base);
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, &self.bearer_header)
            .json(payload)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ClientError::AuthRejected(status));
        }
        if status != 200 {
            let body = resp.text().await.unwrap_or_default();
            return Ok(IngestPostOutcome::Rejected { status, body });
        }

        let parsed: IngestResponse = resp
            .json()
            .await
            .map_err(|e| ClientError::Decode(e.to_string()))?;
        Ok(IngestPostOutcome::Accepted(parsed))
    }

    /// Uploads the real triggering JPEG frame to `POST /api/ingest/evidence/{event_id}`.
    pub async fn upload_event_evidence(
        &self,
        event_id: &str,
        jpeg_bytes: Vec<u8>,
    ) -> Result<EvidenceUploadResponse, ClientError> {
        let url = format!("{}/api/ingest/evidence/{}", self.api_base, event_id);
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, &self.bearer_header)
            .header(CONTENT_TYPE, "image/jpeg")
            .body(jpeg_bytes)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ClientError::AuthRejected(status));
        }
        if status != 200 && status != 201 {
            let body = resp.text().await.unwrap_or_default();
            return Err(ClientError::HttpStatus { status, body });
        }

        resp.json()
            .await
            .map_err(|e| ClientError::Decode(e.to_string()))
    }

    /// Uploads a live camera thumbnail JPEG to `POST /api/ingest/cameras/{camera_id}/snapshot`.
    pub async fn upload_camera_snapshot(
        &self,
        camera_id: &str,
        jpeg_bytes: Vec<u8>,
    ) -> Result<EvidenceUploadResponse, ClientError> {
        let url = format!(
            "{}/api/ingest/cameras/{}/snapshot",
            self.api_base, camera_id
        );
        let resp = self
            .http
            .post(&url)
            .header(AUTHORIZATION, &self.bearer_header)
            .header(CONTENT_TYPE, "image/jpeg")
            .body(jpeg_bytes)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ClientError::AuthRejected(status));
        }
        if status != 200 && status != 201 {
            let body = resp.text().await.unwrap_or_default();
            return Err(ClientError::HttpStatus { status, body });
        }

        resp.json()
            .await
            .map_err(|e| ClientError::Decode(e.to_string()))
    }
}
