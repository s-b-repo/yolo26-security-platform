use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::{Host, Url};

use crate::error::ValidationError;
use crate::types::{
    NullablePatch, SecurityEvent, Severity, Webhook, WebhookCreateInput, WebhookPatchInput,
};
use crate::validation::validate_filter_token;

/// Maximum length of a webhook destination URL.
pub const MAX_WEBHOOK_URL_LEN: usize = 2048;

/// Maximum length of a webhook HMAC signing secret.
pub const MAX_WEBHOOK_SECRET_LEN: usize = 256;

/// Maximum number of event type filters permitted on a single webhook.
pub const MAX_WEBHOOK_EVENT_TYPES: usize = 32;

const HMAC_SHA256_BLOCK_SIZE: usize = 64;

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        // 0.0.0.0/8 ("this host on this network" — routes to loopback on Linux)
        || octets[0] == 0
        // 100.64.0.0/10 (RFC 6598 Shared Address Space / CGNAT / internal cloud mesh)
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        // 198.18.0.0/15 (RFC 2544 benchmarking / internal)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        // 240.0.0.0/4 (reserved / future use)
        || octets[0] >= 240
}

fn is_private_v6(v6: Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }

    // IPv4-mapped IPv6 (::ffff:0:0/96), e.g., ::ffff:127.0.0.1 or ::ffff:169.254.169.254
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_private_v4(mapped);
    }

    // Deprecated IPv4-compatible IPv6 (::a.b.c.d)
    if let Some(compat) = v6.to_ipv4() {
        return is_private_v4(compat);
    }

    let segs = v6.segments();

    // NAT64 well-known prefix 64:ff9b::/96 wrapping an IPv4 address in the low 32 bits
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0] {
        let embedded = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_private_v4(embedded);
    }

    // RFC 8215 local-use NAT64 prefix 64:ff9b:1::/48
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return true;
    }

    // 6to4 prefix 2002::/16 embedding an IPv4 address in segs[1..=2]
    if segs[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            (segs[1] & 0xff) as u8,
            (segs[2] >> 8) as u8,
            (segs[2] & 0xff) as u8,
        );
        return is_private_v4(embedded);
    }

    // fc00::/7 Unique Local Addresses (ULA)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return true;
    }

    // fe80::/10 Link-Local Unicast
    if (segs[0] & 0xffc0) == 0xfe80 {
        return true;
    }

    // fec0::/10 Deprecated Site-Local
    if (segs[0] & 0xffc0) == 0xfec0 {
        return true;
    }

    false
}

/// Returns `true` if `ip` belongs to a loopback, private, link-local, metadata, unspecified,
/// multicast, CGNAT, or IPv4-mapped/compatible private range that must be blocked for SSRF defense.
///
/// Designed for both syntactic URL validation and post-DNS-resolution IP validation in `soc-server`.
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

pub(crate) fn is_loopback_domain(lower: &str) -> bool {
    lower == "localhost" || lower.ends_with(".localhost")
}

pub(crate) fn is_forbidden_private_domain(lower: &str) -> bool {
    is_loopback_domain(lower)
        || lower == "metadata.google.internal"
        || lower == "metadata"
        || lower.ends_with(".local")
}

/// Validates an outbound alert webhook URL with strict SSRF defenses.
///
/// Rules:
/// - Must be a valid URL `<= 2048` bytes with a host and NO embedded username or password.
/// - Requires `https://` by default.
/// - Plain `http://` is permitted ONLY for explicit loopback hosts (`localhost`, `127.0.0.0/8`, `::1`)
///   when `allow_private` is `true` (dev/test environments).
/// - When `allow_private` is `false`, rejects loopback, private, link-local, cloud metadata,
///   IPv4-mapped private IPv6 (`::ffff:127.0.0.1`), `localhost`, `*.localhost`, `*.local`, and
///   `metadata.google.internal`.
pub fn validate_webhook_url(raw: &str, allow_private: bool) -> Result<String, ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WEBHOOK_URL_LEN {
        return Err(ValidationError::new(
            "webhook url must be 1..=2048 characters",
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ValidationError::new(
            "webhook url must not contain control characters",
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|_| ValidationError::new("invalid webhook url"))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ValidationError::new(
            "webhook url must not contain embedded credentials",
        ));
    }

    let Some(host) = parsed.host() else {
        return Err(ValidationError::new("webhook url must include a host"));
    };

    let (is_loopback, is_private) = match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty() {
                return Err(ValidationError::new("webhook url has empty host"));
            }
            (
                is_loopback_domain(&lower),
                is_forbidden_private_domain(&lower),
            )
        }
        Host::Ipv4(v4) => (v4.is_loopback(), is_private_v4(v4)),
        Host::Ipv6(v6) => (
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
            is_private_v6(v6),
        ),
    };

    match parsed.scheme() {
        "https" => {
            if !allow_private && is_private {
                return Err(ValidationError::new(
                    "webhook url targets a private, loopback, or link-local address",
                ));
            }
        }
        "http" => {
            if !(allow_private && is_loopback) {
                return Err(ValidationError::new(
                    "webhook url must use https:// (http:// is only allowed for loopback when private webhooks are enabled)",
                ));
            }
        }
        _ => {
            return Err(ValidationError::new("webhook url must use https://"));
        }
    }

    Ok(parsed.as_str().to_string())
}

fn validate_webhook_secret(secret: &str) -> Result<(), ValidationError> {
    if secret.is_empty() || secret.len() > MAX_WEBHOOK_SECRET_LEN {
        return Err(ValidationError::new(
            "webhook secret must be 1..=256 bytes",
        ));
    }
    if secret.chars().any(|c| c.is_control()) {
        return Err(ValidationError::new(
            "webhook secret must not contain control characters",
        ));
    }
    Ok(())
}

fn validate_webhook_event_types(event_types: &[String]) -> Result<Vec<String>, ValidationError> {
    if event_types.len() > MAX_WEBHOOK_EVENT_TYPES {
        return Err(ValidationError::new(
            "at most 32 webhook eventTypes are permitted",
        ));
    }
    let mut seen = HashSet::with_capacity(event_types.len());
    let mut normalized = Vec::with_capacity(event_types.len());
    for raw in event_types {
        let token = validate_filter_token(raw)?;
        if seen.insert(token.clone()) {
            normalized.push(token);
        }
    }
    Ok(normalized)
}

/// Validates and normalizes `POST /api/webhooks` input.
pub fn validate_webhook_create(
    mut input: WebhookCreateInput,
    allow_private: bool,
) -> Result<WebhookCreateInput, ValidationError> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty() || input.name.chars().count() > 120 {
        return Err(ValidationError::new(
            "webhook name must be 1..=120 characters",
        ));
    }
    input.url = validate_webhook_url(&input.url, allow_private)?;
    input.event_types = validate_webhook_event_types(&input.event_types)?;
    if let Some(ref secret) = input.secret {
        validate_webhook_secret(secret)?;
    }
    Ok(input)
}

/// Validates and normalizes `PATCH /api/webhooks/:id` input.
pub fn validate_webhook_patch(
    mut input: WebhookPatchInput,
    allow_private: bool,
) -> Result<WebhookPatchInput, ValidationError> {
    if input.is_empty() {
        return Err(ValidationError::new("at least one field is required"));
    }
    if let Some(ref mut name) = input.name {
        *name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(ValidationError::new(
                "webhook name must be 1..=120 characters",
            ));
        }
    }
    if let Some(ref mut url) = input.url {
        *url = validate_webhook_url(url, allow_private)?;
    }
    if let Some(ref mut event_types) = input.event_types {
        *event_types = validate_webhook_event_types(event_types)?;
    }
    if let NullablePatch::Value(ref secret) = input.secret {
        validate_webhook_secret(secret)?;
    }
    Ok(input)
}

/// Pure-Rust RFC 2104 HMAC-SHA256 returning the raw 32-byte MAC.
pub fn hmac_sha256_bytes(secret: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_SHA256_BLOCK_SIZE];
    if secret.len() > HMAC_SHA256_BLOCK_SIZE {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; HMAC_SHA256_BLOCK_SIZE];
    let mut opad = [0x5cu8; HMAC_SHA256_BLOCK_SIZE];
    for i in 0..HMAC_SHA256_BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(payload);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let final_digest = outer.finalize();

    let mut out = [0u8; 32];
    out.copy_from_slice(&final_digest);
    out
}

/// Pure-Rust RFC 2104 HMAC-SHA256 encoded as 64 lowercase hexadecimal characters.
pub fn hmac_sha256_hex(secret: &[u8], payload: &[u8]) -> String {
    hex::encode(hmac_sha256_bytes(secret, payload))
}

/// Constant-time verification of a lowercase/uppercase hex-encoded HMAC-SHA256 signature.
///
/// Accepts either a raw 64-char hex digest or a `sha256=<64-hex>` header value.
pub fn verify_hmac_sha256_hex(secret: &[u8], payload: &[u8], signature: &str) -> bool {
    let hex_part = signature.strip_prefix("sha256=").unwrap_or(signature);
    let Ok(provided) = hex::decode(hex_part) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let expected = hmac_sha256_bytes(secret, payload);
    bool::from(provided.as_slice().ct_eq(expected.as_slice()))
}

/// Returns `true` when `event_sev` meets or exceeds `min_sev`
/// (`Info < Suspicious < High < Critical`).
pub const fn severity_meets_min(event_sev: Severity, min_sev: Severity) -> bool {
    (event_sev as u8) >= (min_sev as u8)
}

/// Returns `true` when `webhook` is enabled, `event.severity >= webhook.min_severity`,
/// and either `webhook.event_types` is empty (match all) or contains `event.event_type`.
pub fn webhook_matches_event(webhook: &Webhook, event: &SecurityEvent) -> bool {
    webhook.enabled
        && severity_meets_min(event.severity, webhook.min_severity)
        && (webhook.event_types.is_empty()
            || webhook
                .event_types
                .iter()
                .any(|et| et == &event.event_type))
}
