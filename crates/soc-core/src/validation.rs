use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use url::{Host, Url};
use uuid::Uuid;

use crate::error::{IngestError, ValidationError};
use crate::types::{
    BBox, CameraCreateInput, CameraPatchInput, EventPatchInput, IngestCameraRegisterInput,
    IngestPayload, ModelCreateInput, NullablePatch, Observation, Pagination, PruneRequest,
    RuleCondition, RuleCreateInput, RuleField, RuleOp, RulePatchInput, ValidatedIngestPayload,
    WorkerTelemetry, ZonePolygon,
};
use crate::webhooks::{is_forbidden_private_domain, is_loopback_domain, is_private_ip};

/// Maximum raw JSON body size for `/api/ingest` and `/api/ingest/cameras` (64 KiB).
pub const MAX_INGEST_BODY_BYTES: usize = 65_536;

/// Maximum unique observations accepted in a single ingest frame.
pub const MAX_OBSERVATIONS_PER_FRAME: usize = 64;

/// Maximum allowed clock skew between `capturedAt` and server receipt time (15 seconds).
pub const INGEST_STALE_WINDOW_MS: i64 = 15_000;

/// JavaScript `Number.MAX_SAFE_INTEGER` (`2^53 - 1`), matching `src/app/api/ingest/route.ts`.
pub const MAX_SAFE_FRAME_ID: u64 = 9_007_199_254_740_991;

/// Maximum accepted tracker `trackId` in an observation.
pub const MAX_OBSERVATION_TRACK_ID: i64 = 10_000_000;

/// Minimum allowed retention window for maintenance pruning (days).
pub const MIN_RETENTION_DAYS: u32 = 1;

/// Maximum allowed retention window for maintenance pruning (days).
pub const MAX_RETENTION_DAYS: u32 = 3650;

fn id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,63}$").unwrap())
}

fn filter_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,63}$").unwrap())
}

fn page_int_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{1,6}$").unwrap())
}

fn resolution_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[1-9]\d{1,4}x[1-9]\d{1,4}$").unwrap())
}

fn hex_color_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^#[0-9a-fA-F]{6}$").unwrap())
}

fn model_digest_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^sha256:[a-f0-9]{64}$").unwrap())
}

/// Validates a resource identifier (`1..=64` chars, `[A-Za-z0-9][A-Za-z0-9._:-]{0,63}`), returning the trimmed ID.
pub fn validate_id(raw: &str) -> Result<String, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || !id_regex().is_match(trimmed) {
        return Err(ValidationError::new("invalid id format"));
    }
    Ok(trimmed.to_string())
}

/// Validates a resource ID and normalizes it to uppercase (used for camera IDs and event IDs).
pub fn normalize_upper_id(raw: &str) -> Result<String, ValidationError> {
    Ok(validate_id(raw)?.to_ascii_uppercase())
}

/// Validates a query filter token (`1..=64` chars, `[A-Za-z0-9][A-Za-z0-9_.:-]{0,63}`).
pub fn validate_filter_token(raw: &str) -> Result<String, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || !filter_token_regex().is_match(trimmed) {
        return Err(ValidationError::new("invalid filter format"));
    }
    Ok(trimmed.to_string())
}

/// Parses and validates `limit` (`1..=200`) and `offset` (`0..=100_000`) query parameters.
///
/// Mirrors `paginationSchema` in `src/lib/validation.ts`: non-digit inputs (e.g. `NaN`, `-1`, spaces)
/// are strictly rejected.
pub fn parse_pagination(
    limit: Option<&str>,
    offset: Option<&str>,
    default_limit: u32,
) -> Result<Pagination, ValidationError> {
    let parsed_limit = match limit {
        Some(raw) => {
            if !page_int_regex().is_match(raw) {
                return Err(ValidationError::new("invalid pagination limit"));
            }
            let n: u32 = raw
                .parse()
                .map_err(|_| ValidationError::new("invalid pagination limit"))?;
            if !(1..=200).contains(&n) {
                return Err(ValidationError::new("pagination limit out of range (1..=200)"));
            }
            n
        }
        None => default_limit.clamp(1, 200),
    };

    let parsed_offset = match offset {
        Some(raw) => {
            if !page_int_regex().is_match(raw) {
                return Err(ValidationError::new("invalid pagination offset"));
            }
            let n: u32 = raw
                .parse()
                .map_err(|_| ValidationError::new("invalid pagination offset"))?;
            if n > 100_000 {
                return Err(ValidationError::new(
                    "pagination offset out of range (0..=100000)",
                ));
            }
            n
        }
        None => 0,
    };

    Ok(Pagination {
        limit: parsed_limit,
        offset: parsed_offset,
    })
}

/// Validates a `WxH` camera resolution string (e.g., `1920x1080`).
pub fn validate_resolution(raw: &str) -> Result<(), ValidationError> {
    if !resolution_regex().is_match(raw) {
        return Err(ValidationError::new("invalid resolution format"));
    }
    Ok(())
}

/// Validates a camera stream URL with strict SSRF defenses for HTTP(S) feeds while preserving
/// LAN/VMS `rtsp://` and `rtsps://` camera support.
///
/// Rules:
/// - Length `1..=2048` bytes (trimmed), no ASCII/Unicode control characters, non-empty host.
/// - `rtsp://` and `rtsps://`: allowed with any non-empty host (LAN/VMS credentials preserved).
/// - `https://`: forbids embedded credentials (`username`/`password`) and `#fragment`; rejects
///   `localhost`, `*.localhost`, `*.local`, `metadata`, `metadata.google.internal`, and any IP
///   literal matching [`is_private_ip`] (IPv4/IPv6 private, loopback, link-local, cloud metadata
///   `169.254.169.254`, CGNAT, IPv4-mapped, NAT64, 6to4) unless `allow_private_http == true`.
/// - `http://`: permitted **only** for explicit loopback hosts (`localhost`, `*.localhost`,
///   `127.0.0.0/8`, `::1`, `::ffff:127.0.0.0/104`) when `allow_private_http == true`, and still
///   forbids embedded credentials and `#fragment`.
/// - All other schemes (including `file://`) are strictly rejected.
pub fn validate_worker_stream_url(
    raw: &str,
    allow_private_http: bool,
) -> Result<String, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(ValidationError::new(
            "streamUrl must be 1..=2048 characters",
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ValidationError::new(
            "streamUrl must not contain control characters",
        ));
    }

    let lower_prefix = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower_prefix.strip_prefix("https:") {
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err(ValidationError::new(
                "HTTPS streamUrl must start with https://<host>",
            ));
        };
        if after_slashes.starts_with('/') || after_slashes.starts_with('\\') {
            return Err(ValidationError::new("HTTP(S) streamUrl is missing host"));
        }
    } else if let Some(rest) = lower_prefix.strip_prefix("http:") {
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return Err(ValidationError::new(
                "HTTP streamUrl must start with http://<host>",
            ));
        };
        if after_slashes.starts_with('/') || after_slashes.starts_with('\\') {
            return Err(ValidationError::new("HTTP(S) streamUrl is missing host"));
        }
    }

    let parsed = Url::parse(trimmed).map_err(|_| ValidationError::new("invalid streamUrl"))?;
    let Some(host) = parsed.host() else {
        return Err(ValidationError::new(
            "unsupported streamUrl protocol or missing host",
        ));
    };

    match parsed.scheme() {
        "rtsp" | "rtsps" => {
            if let Host::Domain(domain) = host {
                if domain.trim_end_matches('.').is_empty() {
                    return Err(ValidationError::new("streamUrl has empty host"));
                }
            }
            Ok(parsed.as_str().to_string())
        }
        "https" | "http" => {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(ValidationError::new(
                    "HTTP(S) streamUrl must not contain embedded credentials",
                ));
            }
            if parsed.fragment().is_some() {
                return Err(ValidationError::new(
                    "HTTP(S) streamUrl must not contain a #fragment",
                ));
            }

            let (is_loopback, is_private) = match host {
                Host::Domain(domain) => {
                    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
                    if lower.is_empty() {
                        return Err(ValidationError::new("streamUrl has empty host"));
                    }
                    (
                        is_loopback_domain(&lower),
                        is_forbidden_private_domain(&lower),
                    )
                }
                Host::Ipv4(v4) => (v4.is_loopback(), is_private_ip(IpAddr::V4(v4))),
                Host::Ipv6(v6) => (
                    v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
                    is_private_ip(IpAddr::V6(v6)),
                ),
            };

            if parsed.scheme() == "https" {
                if !allow_private_http && is_private {
                    return Err(ValidationError::new(
                        "HTTPS streamUrl targets a private, loopback, or link-local address",
                    ));
                }
            } else if !(allow_private_http && is_loopback) {
                return Err(ValidationError::new(
                    "HTTP streamUrl is only allowed for loopback hosts when private HTTP streams are enabled; use https:// or rtsp(s)://",
                ));
            }

            Ok(parsed.as_str().to_string())
        }
        _ => Err(ValidationError::new(
            "streamUrl must use rtsp://, rtsps://, or https:// with a host",
        )),
    }
}

/// Validates a camera stream URL with default production SSRF policy (`allow_private_http = false`).
pub fn validate_stream_url(raw: &str) -> Result<(), ValidationError> {
    validate_worker_stream_url(raw, false).map(|_| ())
}

/// Validates an RTSP/RTSPS camera stream URL for machine ingest registration and workers.
pub fn validate_rtsp_stream_url(raw: &str) -> Result<(), ValidationError> {
    if raw.len() > 2048 {
        return Err(ValidationError::new("streamUrl exceeds maximum length"));
    }
    let url = Url::parse(raw).map_err(|_| ValidationError::new("invalid RTSP streamUrl"))?;
    if !matches!(url.scheme(), "rtsp" | "rtsps") || url.host_str().is_none() {
        return Err(ValidationError::new("streamUrl must use rtsp:// or rtsps:// with a host"));
    }
    Ok(())
}

/// Validates a snapshot reference: relative root path `/...` (not `//`, no whitespace or `\`)
/// or an `http://` / `https://` URL, max 512 bytes.
pub fn validate_snapshot_ref(raw: &str) -> Result<(), ValidationError> {
    if raw.is_empty() || raw.len() > 512 {
        return Err(ValidationError::new("invalid snapshot reference length"));
    }
    let is_safe_relative = raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.chars().any(|c| c.is_whitespace() || c == '\\');
    if is_safe_relative {
        return Ok(());
    }
    let url = Url::parse(raw).map_err(|_| ValidationError::new("invalid snapshot reference"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(ValidationError::new("invalid snapshot URL scheme"));
    }
    Ok(())
}

/// Validates a normalized `[0, 1]` bounding box.
pub fn validate_bbox(bbox: &BBox) -> Result<(), ValidationError> {
    for val in [bbox.x, bbox.y, bbox.w, bbox.h] {
        if !val.is_finite() || !(0.0..=1.0).contains(&val) {
            return Err(ValidationError::new("bbox values must be finite numbers in 0..=1"));
        }
    }
    Ok(())
}

/// Validates a single camera zone polygon.
pub fn validate_zone_polygon(zone: &ZonePolygon) -> Result<(), ValidationError> {
    validate_id(&zone.id)?;
    let name = zone.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(ValidationError::new("zone name must be 1..=80 characters"));
    }
    if !hex_color_regex().is_match(&zone.color) {
        return Err(ValidationError::new("zone color must be a #RRGGBB hex string"));
    }
    if zone.polygon.len() < 3 || zone.polygon.len() > 256 {
        return Err(ValidationError::new("zone polygon must have 3..=256 vertices"));
    }
    for [x, y] in &zone.polygon {
        if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(x) || !(0.0..=1.0).contains(y)
        {
            return Err(ValidationError::new(
                "zone polygon coordinates must be finite numbers in 0..=1",
            ));
        }
    }
    Ok(())
}

/// Validates a list of camera zone polygons (max 64, unique IDs).
pub fn validate_zones(zones: &[ZonePolygon]) -> Result<(), ValidationError> {
    if zones.len() > 64 {
        return Err(ValidationError::new("at most 64 zones are permitted per camera"));
    }
    let mut seen = HashSet::with_capacity(zones.len());
    for zone in zones {
        validate_zone_polygon(zone)?;
        if !seen.insert(zone.id.trim().to_string()) {
            return Err(ValidationError::new("duplicate zone id"));
        }
    }
    Ok(())
}

/// Validates a camera calibration JSON object (keys 1..=64 chars, total JSON <= 8192 bytes).
pub fn validate_calibration(cal: &Map<String, Value>) -> Result<(), ValidationError> {
    for key in cal.keys() {
        let len = key.chars().count();
        if len == 0 || len > 64 {
            return Err(ValidationError::new("calibration keys must be 1..=64 characters"));
        }
    }
    let encoded = serde_json::to_string(cal)
        .map_err(|_| ValidationError::new("invalid calibration JSON"))?;
    if encoded.len() > 8192 {
        return Err(ValidationError::new("calibration exceeds 8192 bytes"));
    }
    Ok(())
}

/// Validates a model SHA-256 provenance digest (`sha256:[a-f0-9]{64}`).
pub fn validate_model_digest(raw: &str) -> Result<(), ValidationError> {
    if !model_digest_regex().is_match(raw) {
        return Err(ValidationError::new(
            "model digest must match sha256:<64 lowercase hex characters>",
        ));
    }
    Ok(())
}

fn is_valid_rule_string(s: &str) -> bool {
    let trimmed = s.trim();
    let len = trimmed.chars().count();
    (1..=200).contains(&len)
}

fn is_non_neg_i32_json_number(n: &serde_json::Number) -> bool {
    if let Some(u) = n.as_u64() {
        return u <= i32::MAX as u64;
    }
    if let Some(f) = n.as_f64() {
        return f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= i32::MAX as f64;
    }
    false
}

/// Validates a single rule condition against `ruleConditionSchema` in `src/lib/validation.ts`.
pub fn validate_rule_condition(cond: &RuleCondition) -> Result<(), ValidationError> {
    // First validate the base value union (string 1..=200 trimmed | finite number | bool | array<string 1..=200>(1..=50) | null)
    match &cond.value {
        Value::Null | Value::Bool(_) => {}
        Value::Number(n) => {
            if !n.as_f64().is_some_and(f64::is_finite) {
                return Err(ValidationError::new("invalid condition value"));
            }
        }
        Value::String(s) => {
            if !is_valid_rule_string(s) {
                return Err(ValidationError::new("invalid condition value"));
            }
        }
        Value::Array(items) => {
            if items.is_empty() || items.len() > 50 {
                return Err(ValidationError::new("invalid condition value"));
            }
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(ValidationError::new("invalid condition value"));
                };
                if !is_valid_rule_string(s) {
                    return Err(ValidationError::new("invalid condition value"));
                }
            }
        }
        Value::Object(_) => return Err(ValidationError::new("invalid condition value")),
    }

    match cond.op {
        RuleOp::Exists | RuleOp::Missing => {
            if matches!(cond.value, Value::Null | Value::Bool(_)) {
                return Ok(());
            }
            return Err(ValidationError::new("invalid condition value"));
        }
        RuleOp::In => {
            if matches!(cond.value, Value::Array(_)) {
                return Ok(());
            }
            return Err(ValidationError::new("invalid condition value"));
        }
        RuleOp::Gt | RuleOp::Ge | RuleOp::Lt if !cond.field.is_numeric() => {
            return Err(ValidationError::new("invalid condition value"));
        }
        _ => {}
    }

    if cond.field.is_numeric() {
        let Value::Number(n) = &cond.value else {
            return Err(ValidationError::new("invalid condition value"));
        };
        let Some(f) = n.as_f64() else {
            return Err(ValidationError::new("invalid condition value"));
        };
        if !f.is_finite() || f < 0.0 {
            return Err(ValidationError::new("invalid condition value"));
        }
        if cond.field == RuleField::Confidence {
            if f > 1.0 {
                return Err(ValidationError::new("invalid condition value"));
            }
            return Ok(());
        }
        if !is_non_neg_i32_json_number(n) {
            return Err(ValidationError::new("invalid condition value"));
        }
        return Ok(());
    }

    if cond.field == RuleField::AfterHours {
        return if cond.value.is_boolean() {
            Ok(())
        } else {
            Err(ValidationError::new("invalid condition value"))
        };
    }

    if cond.field == RuleField::ZoneType {
        return match cond.value.as_str() {
            Some("public" | "restricted" | "flow") => Ok(()),
            _ => Err(ValidationError::new("invalid condition value")),
        };
    }

    if cond.value.is_string() {
        Ok(())
    } else {
        Err(ValidationError::new("invalid condition value"))
    }
}

/// Validates a single ingest observation.
pub fn validate_observation(obs: &Observation) -> Result<(), ValidationError> {
    if !(0..=MAX_OBSERVATION_TRACK_ID).contains(&obs.track_id) {
        return Err(ValidationError::new("observation trackId out of range"));
    }
    if !obs.confidence.is_finite() || !(0.0..=1.0).contains(&obs.confidence) {
        return Err(ValidationError::new("observation confidence must be in 0..=1"));
    }
    validate_bbox(&obs.bbox)?;
    Ok(())
}

/// Validates optional per-camera worker telemetry metrics attached to `/api/ingest`.
pub fn validate_worker_telemetry(telemetry: &WorkerTelemetry) -> Result<(), ValidationError> {
    if !telemetry.inference_ms.is_finite()
        || telemetry.inference_ms < 0.0
        || telemetry.inference_ms > 600_000.0
    {
        return Err(ValidationError::new(
            "telemetry inferenceMs must be a finite number in 0..=600000",
        ));
    }
    if !telemetry.fps.is_finite() || telemetry.fps < 0.0 || telemetry.fps > 10_000.0 {
        return Err(ValidationError::new(
            "telemetry fps must be a finite number in 0..=10000",
        ));
    }
    if telemetry.frames_dropped > MAX_SAFE_FRAME_ID {
        return Err(ValidationError::new(
            "telemetry framesDropped exceeds MAX_SAFE_INTEGER",
        ));
    }
    Ok(())
}

/// Validates a `POST /api/maintenance/prune` retention request (`1..=3650` days).
pub fn validate_prune_request(req: PruneRequest) -> Result<PruneRequest, ValidationError> {
    if !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&req.retention_days) {
        return Err(ValidationError::new(
            "retentionDays must be between 1 and 3650",
        ));
    }
    Ok(req)
}

/// Validates an [`IngestPayload`] against schema constraints and the `±15s` `capturedAt` window.
pub fn validate_ingest_payload(
    payload: &IngestPayload,
    now: DateTime<Utc>,
) -> Result<ValidatedIngestPayload, IngestError> {
    if payload.kind != "observations" {
        return Err(IngestError::InvalidPayload(
            "kind must be 'observations'".into(),
        ));
    }

    let camera_id = normalize_upper_id(&payload.camera_id)
        .map_err(|e| IngestError::InvalidPayload(e.0))?;

    let session_id = Uuid::parse_str(&payload.session_id)
        .map_err(|_| IngestError::InvalidPayload("sessionId must be a valid UUID".into()))?;

    if payload.frame_id > MAX_SAFE_FRAME_ID {
        return Err(IngestError::InvalidPayload(
            "frameId exceeds MAX_SAFE_INTEGER".into(),
        ));
    }

    let captured_at = DateTime::parse_from_rfc3339(&payload.captured_at)
        .map_err(|_| IngestError::InvalidPayload("capturedAt must be an ISO-8601 datetime".into()))?
        .with_timezone(&Utc);

    validate_model_digest(&payload.model).map_err(|e| IngestError::InvalidPayload(e.0))?;

    if let Some(ref telemetry) = payload.telemetry {
        validate_worker_telemetry(telemetry).map_err(|e| IngestError::InvalidPayload(e.0))?;
    }

    if payload.observations.len() > MAX_OBSERVATIONS_PER_FRAME {
        return Err(IngestError::InvalidPayload(
            "at most 64 observations are permitted per frame".into(),
        ));
    }

    let mut seen_tracks = HashSet::with_capacity(payload.observations.len());
    for obs in &payload.observations {
        validate_observation(obs).map_err(|e| IngestError::InvalidPayload(e.0))?;
        if !seen_tracks.insert(obs.track_id) {
            return Err(IngestError::InvalidPayload(
                "duplicate trackId in observations".into(),
            ));
        }
    }

    if (now - captured_at).num_milliseconds().abs() > INGEST_STALE_WINDOW_MS {
        return Err(IngestError::StaleFrame);
    }

    Ok(ValidatedIngestPayload {
        camera_id,
        session_id,
        frame_id: payload.frame_id,
        captured_at,
        model: payload.model.clone(),
        observations: payload.observations.clone(),
        telemetry: payload.telemetry,
    })
}

/// Validates and normalizes `POST /api/cameras` input with explicit HTTP(S) SSRF policy.
pub fn validate_camera_create_with_policy(
    mut input: CameraCreateInput,
    allow_private_http: bool,
) -> Result<CameraCreateInput, ValidationError> {
    input.id = normalize_upper_id(&input.id)?;
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.chars().count() > 120 {
        return Err(ValidationError::new("camera name must be 1..=120 characters"));
    }
    if let Some(ref mut loc) = input.location {
        *loc = loc.trim().to_string();
        if loc.is_empty() || loc.chars().count() > 120 {
            return Err(ValidationError::new("camera location must be 1..=120 characters"));
        }
    }
    if let Some(ref mut stream) = input.stream_url {
        *stream = validate_worker_stream_url(stream, allow_private_http)?;
    }
    if let Some(ref res) = input.resolution {
        validate_resolution(res)?;
    }
    if let Some(fps) = input.fps {
        if !(1..=120).contains(&fps) {
            return Err(ValidationError::new("fps must be in 1..=120"));
        }
    }
    if let Some(ref mut zones) = input.zones {
        validate_zones(zones)?;
        for zone in zones.iter_mut() {
            zone.id = zone.id.trim().to_string();
            zone.name = zone.name.trim().to_string();
        }
    }
    if let Some(ref cal) = input.calibration {
        validate_calibration(cal)?;
    }
    if let Some(ref mut edge) = input.edge_device {
        *edge = edge.trim().to_string();
        if edge.chars().count() > 80 {
            return Err(ValidationError::new("edgeDevice exceeds 80 characters"));
        }
    }
    if let Some(ref snap) = input.snapshot {
        validate_snapshot_ref(snap)?;
    }
    Ok(input)
}

/// Validates and normalizes `POST /api/cameras` input with strict default SSRF policy (`allow_private_http = false`).
pub fn validate_camera_create(input: CameraCreateInput) -> Result<CameraCreateInput, ValidationError> {
    validate_camera_create_with_policy(input, false)
}

/// Validates and normalizes `PATCH /api/cameras/:id` input.
pub fn validate_camera_patch(mut input: CameraPatchInput) -> Result<CameraPatchInput, ValidationError> {
    if input.is_empty() {
        return Err(ValidationError::new("at least one field is required"));
    }
    if let Some(ref mut name) = input.name {
        *name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(ValidationError::new("camera name must be 1..=120 characters"));
        }
    }
    if let Some(ref mut loc) = input.location {
        *loc = loc.trim().to_string();
        if loc.is_empty() || loc.chars().count() > 120 {
            return Err(ValidationError::new("camera location must be 1..=120 characters"));
        }
    }
    if let Some(ref mut zones) = input.zones {
        validate_zones(zones)?;
        for zone in zones.iter_mut() {
            zone.id = zone.id.trim().to_string();
            zone.name = zone.name.trim().to_string();
        }
    }
    if let Some(fps) = input.fps {
        if !(1..=120).contains(&fps) {
            return Err(ValidationError::new("fps must be in 1..=120"));
        }
    }
    if let Some(ref res) = input.resolution {
        validate_resolution(res)?;
    }
    Ok(input)
}

/// Validates and normalizes `POST /api/ingest/cameras` input (accepts `rtsp://`, `rtsps://`,
/// and SSRF-checked `https://` HLS/MJPEG streams, plus loopback `http://` when `allow_private_http == true`).
pub fn validate_ingest_camera_register_with_policy(
    mut input: IngestCameraRegisterInput,
    allow_private_http: bool,
) -> Result<IngestCameraRegisterInput, ValidationError> {
    input.camera_id = normalize_upper_id(&input.camera_id)?;
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.chars().count() > 120 {
        return Err(ValidationError::new("camera name must be 1..=120 characters"));
    }
    if let Some(ref mut loc) = input.location {
        *loc = loc.trim().to_string();
        if loc.chars().count() > 120 {
            return Err(ValidationError::new("camera location exceeds 120 characters"));
        }
    }
    input.stream_url = validate_worker_stream_url(&input.stream_url, allow_private_http)?;
    if let Some(ref res) = input.resolution {
        validate_resolution(res)?;
    }
    if let Some(fps) = input.fps {
        if !(1..=120).contains(&fps) {
            return Err(ValidationError::new("fps must be in 1..=120"));
        }
    }
    Ok(input)
}

/// Validates and normalizes `POST /api/ingest/cameras` input with strict default SSRF policy (`allow_private_http = false`).
pub fn validate_ingest_camera_register(
    input: IngestCameraRegisterInput,
) -> Result<IngestCameraRegisterInput, ValidationError> {
    validate_ingest_camera_register_with_policy(input, false)
}

/// Validates `PATCH /api/events/:id` input.
pub fn validate_event_patch(input: EventPatchInput) -> Result<EventPatchInput, ValidationError> {
    if input.is_empty() {
        return Err(ValidationError::new("at least one field is required"));
    }
    if let NullablePatch::Value(ref notes) = input.notes {
        if notes.chars().count() > 4000 {
            return Err(ValidationError::new("notes exceeds 4000 characters"));
        }
    }
    Ok(input)
}

/// Validates and normalizes `POST /api/rules` input.
pub fn validate_rule_create(mut input: RuleCreateInput) -> Result<RuleCreateInput, ValidationError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.chars().count() > 120 {
        return Err(ValidationError::new("rule name must be 1..=120 characters"));
    }
    if let Some(ref desc) = input.description {
        if desc.chars().count() > 1000 {
            return Err(ValidationError::new("rule description exceeds 1000 characters"));
        }
    }
    if input.conditions.is_empty() || input.conditions.len() > 32 {
        return Err(ValidationError::new("rule must define 1..=32 conditions"));
    }
    for cond in &input.conditions {
        validate_rule_condition(cond)?;
    }
    if let Some(priority) = input.priority {
        if !(1..=3).contains(&priority) {
            return Err(ValidationError::new("rule priority must be in 1..=3"));
        }
    }
    Ok(input)
}

/// Validates and normalizes `PATCH /api/rules/:id` input.
pub fn validate_rule_patch(mut input: RulePatchInput) -> Result<RulePatchInput, ValidationError> {
    if input.is_empty() {
        return Err(ValidationError::new("at least one field is required"));
    }
    if let Some(ref mut name) = input.name {
        *name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(ValidationError::new("rule name must be 1..=120 characters"));
        }
    }
    if let Some(ref desc) = input.description {
        if desc.chars().count() > 1000 {
            return Err(ValidationError::new("rule description exceeds 1000 characters"));
        }
    }
    if let Some(ref conds) = input.conditions {
        if conds.is_empty() || conds.len() > 32 {
            return Err(ValidationError::new("rule must define 1..=32 conditions"));
        }
        for cond in conds {
            validate_rule_condition(cond)?;
        }
    }
    if let Some(priority) = input.priority {
        if !(1..=3).contains(&priority) {
            return Err(ValidationError::new("rule priority must be in 1..=3"));
        }
    }
    Ok(input)
}

/// Validates and normalizes `POST /api/models` input.
pub fn validate_model_create(mut input: ModelCreateInput) -> Result<ModelCreateInput, ValidationError> {
    input.id = validate_id(&input.id)?;
    input.variant = validate_filter_token(&input.variant)?;
    input.tier = input.tier.trim().to_ascii_lowercase();
    if !matches!(input.tier.as_str(), "edge" | "server" | "central") {
        return Err(ValidationError::new(
            "model tier must be edge, server, or central",
        ));
    }
    if let Some(ref mut formats) = input.formats {
        if formats.is_empty() || formats.len() > 8 {
            return Err(ValidationError::new("model formats must have 1..=8 entries"));
        }
        let mut seen = HashSet::new();
        let mut normalized = Vec::with_capacity(formats.len());
        for fmt in formats.iter() {
            let f = fmt.trim().to_ascii_lowercase();
            if !matches!(f.as_str(), "pytorch" | "onnx" | "tensorrt") {
                return Err(ValidationError::new(
                    "model format must be pytorch, onnx, or tensorrt",
                ));
            }
            if seen.insert(f.clone()) {
                normalized.push(f);
            }
        }
        *formats = normalized;
    }
    if let Some(ref metrics) = input.metrics {
        if metrics.len() > 32 {
            return Err(ValidationError::new("at most 32 model metrics are permitted"));
        }
        for (k, v) in metrics {
            let klen = k.chars().count();
            if klen == 0 || klen > 64 || !v.is_finite() {
                return Err(ValidationError::new("invalid model metric entry"));
            }
        }
    }
    if let Some(ds) = input.dataset_size {
        if ds < 0 {
            return Err(ValidationError::new("datasetSize must be non-negative"));
        }
    }
    if let Some(ref notes) = input.notes {
        if notes.chars().count() > 1000 {
            return Err(ValidationError::new("model notes exceeds 1000 characters"));
        }
    }
    Ok(input)
}
