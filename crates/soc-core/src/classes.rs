use std::collections::HashSet;
use std::io::Read;

use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::error::ValidationError;
use crate::types::{BBox, ObjectType};

/// Class labels that represent firearm detections.
pub const WEAPON_CLASS_NAMES: &[&str] = &[
    "firearm", "gun", "handgun", "pistol", "rifle", "shotgun",
];

/// Maps a model class label to a canonical SOC [`ObjectType`].
///
/// Mirrors `mapClassName` (`src/lib/ingest.ts`) and `map_class` (`scripts/camera_workers.py`):
/// - `person` -> `Person`
/// - `knife` -> `Knife` (NEVER `scissors` -> `Knife`)
/// - `backpack` -> `Backpack`
/// - `car`, `truck`, `bus`, `motorcycle` -> `Vehicle`
/// - `firearm`, `gun`, `handgun`, `pistol`, `rifle`, `shotgun` -> `Firearm`
/// - anything else -> `None`
pub fn map_class_name(name: &str) -> Option<ObjectType> {
    match name.to_ascii_lowercase().as_str() {
        "person" => Some(ObjectType::Person),
        "knife" => Some(ObjectType::Knife),
        "backpack" => Some(ObjectType::Backpack),
        "car" | "truck" | "bus" | "motorcycle" => Some(ObjectType::Vehicle),
        "firearm" | "gun" | "handgun" | "pistol" | "rifle" | "shotgun" => {
            Some(ObjectType::Firearm)
        }
        _ => None,
    }
}

/// Validates that the loaded model's class label set supports the configured weapon monitoring mode.
///
/// - Always requires `"knife"` in the class names (case-insensitive).
/// - Unless `knife_only` is `true`, requires at least one firearm label from [`WEAPON_CLASS_NAMES`],
///   rejecting stock COCO weights for firearm monitoring.
pub fn validate_weapon_classes<I, S>(names: I, knife_only: bool) -> Result<(), ValidationError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let available: HashSet<String> = names
        .into_iter()
        .map(|s| s.as_ref().to_ascii_lowercase())
        .collect();

    if !available.contains("knife") {
        return Err(ValidationError::new("weights must include a knife class"));
    }

    if !knife_only
        && !WEAPON_CLASS_NAMES
            .iter()
            .any(|weapon| available.contains(*weapon))
    {
        return Err(ValidationError::new(
            "firearm monitoring requires weapon-trained weights; stock COCO weights are insufficient",
        ));
    }

    Ok(())
}

/// Validates `SOC_API_BASE` for edge camera workers.
///
/// Rules:
/// - Must be a valid URL with a host.
/// - Must NOT contain username, password, query string, or fragment.
/// - Non-loopback endpoints MUST use `https://`.
/// - Plain `http://` is permitted ONLY for loopback hosts (`localhost`, `127.0.0.1`, `::1`).
/// - Returns the normalized URL with trailing `/` stripped.
pub fn validate_api_base(value: &str) -> Result<String, ValidationError> {
    let parsed = Url::parse(value).map_err(|_| ValidationError::new("invalid SOC_API_BASE URL"))?;

    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ValidationError::new(
            "SOC_API_BASE must not contain credentials, query, or fragment",
        ));
    }

    let Some(host) = parsed.host() else {
        return Err(ValidationError::new("SOC_API_BASE must include a host"));
    };

    let is_loopback = match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip == std::net::Ipv4Addr::LOCALHOST,
        Host::Ipv6(ip) => ip == std::net::Ipv6Addr::LOCALHOST,
    };

    let scheme = parsed.scheme();
    if scheme != "https" && !(scheme == "http" && is_loopback) {
        return Err(ValidationError::new(
            "remote SOC_API_BASE must use HTTPS",
        ));
    }

    Ok(value.trim_end_matches('/').to_string())
}

/// Computes the canonical `sha256:<64-lowercase-hex>` model digest from an in-memory buffer.
pub fn model_sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("sha256:{}", hex::encode(digest))
}

/// Streams a reader (e.g., an ONNX weights file) and computes `sha256:<64-lowercase-hex>`.
pub fn model_sha256_reader<R: Read>(mut reader: R) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
}

/// Clamps pixel-space `(x1, y1, x2, y2)` detection coordinates to `[0, width] x [0, height]`
/// and converts them into a normalized `[0, 1]` [`BBox`].
///
/// Returns `None` if dimensions are non-positive or the clamped box is degenerate.
pub fn clamp_pixel_bbox_to_normalized(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    width: f64,
    height: f64,
) -> Option<BBox> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return None;
    }
    let cx1 = x1.clamp(0.0, width);
    let cx2 = x2.clamp(0.0, width);
    let cy1 = y1.clamp(0.0, height);
    let cy2 = y2.clamp(0.0, height);
    if cx2 <= cx1 || cy2 <= cy1 {
        return None;
    }
    Some(BBox {
        x: cx1 / width,
        y: cy1 / height,
        w: (cx2 - cx1) / width,
        h: (cy2 - cy1) / height,
    })
}
