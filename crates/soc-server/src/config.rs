use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use soc_core::{validate_prune_request, AuthError, OperatorAuthConfig, PruneRequest};

/// Default bind host when neither `SOC_HOST` nor `HOSTNAME` is set.
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default bind port when neither `SOC_PORT` nor `PORT` is set.
pub const DEFAULT_PORT: u16 = 3000;

/// Default SQLite database path when neither `SOC_DB_PATH` nor `DATABASE_URL` is set.
pub const DEFAULT_DB_PATH: &str = "./data/soc.db";

/// Default evidence directory when `SOC_EVIDENCE_DIR` is not set.
pub const DEFAULT_EVIDENCE_DIR: &str = "./data/evidence";

/// Default seconds without a heartbeat before an online camera transitions to `degraded`.
pub const DEFAULT_CAMERA_DEGRADED_SECS: u64 = 30;

/// Default seconds without a heartbeat before a camera transitions to `offline`.
pub const DEFAULT_CAMERA_OFFLINE_SECS: u64 = 90;

/// Runtime configuration for `soc-server`.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub db_path: PathBuf,
    pub evidence_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub operator_auth: Result<OperatorAuthConfig, AuthError>,
    pub ingest_token: Option<String>,
    pub production: bool,
    pub camera_degraded_secs: u64,
    pub camera_offline_secs: u64,
    pub retention_days: Option<u32>,
    pub allow_private_webhooks: bool,
    pub allow_private_http_streams: bool,
}

impl ServerConfig {
    /// Returns whether private/loopback webhook destinations are allowed.
    ///
    /// Always returns `false` when `production` is `true`, even if `allow_private_webhooks`
    /// was set in memory or via environment variable.
    pub const fn effective_allow_private_webhooks(&self) -> bool {
        !self.production && self.allow_private_webhooks
    }

    /// Returns whether private/loopback HTTP(S) camera stream URLs are allowed.
    ///
    /// Always returns `false` when `production` is `true`, even if `allow_private_http_streams`
    /// was set in memory or via environment variable.
    pub const fn effective_allow_private_http_streams(&self) -> bool {
        !self.production && self.allow_private_http_streams
    }

    /// Loads server configuration from process environment variables.
    ///
    /// Note: missing/invalid operator auth credentials or ingest token are stored
    /// in the config rather than failing process startup so that HTTP requests
    /// return HTTP `503` with standard security headers (matching `src/proxy.ts`
    /// and `src/lib/ingest-auth.ts`).
    pub fn from_env() -> Result<Self> {
        let host = env_non_empty("SOC_HOST")
            .or_else(|| env_non_empty("HOSTNAME"))
            .unwrap_or_else(|| DEFAULT_HOST.to_string());

        let port = match env_non_empty("SOC_PORT").or_else(|| env_non_empty("PORT")) {
            Some(raw) => raw
                .parse::<u16>()
                .with_context(|| format!("invalid port value: {raw}"))?,
            None => DEFAULT_PORT,
        };

        let db_path = env_non_empty("SOC_DB_PATH")
            .or_else(|| env_non_empty("DATABASE_URL"))
            .map(|raw| strip_file_prefix(&raw))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DB_PATH));

        let evidence_dir = env_non_empty("SOC_EVIDENCE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_EVIDENCE_DIR));

        let web_dir = env_non_empty("SOC_WEB_DIR").map(PathBuf::from);

        let soc_env = env_non_empty("SOC_ENV");
        let node_env = env_non_empty("NODE_ENV");
        let production = is_production_env(soc_env.as_deref(), node_env.as_deref());

        let username = std::env::var("SOC_USERNAME").ok();
        let password = std::env::var("SOC_PASSWORD").ok();
        let app_origin = std::env::var("APP_ORIGIN").ok();
        let operator_auth = OperatorAuthConfig::from_parts(
            username.as_deref(),
            password.as_deref(),
            app_origin.as_deref(),
            production,
        );

        let ingest_token = std::env::var("INGEST_TOKEN").ok().filter(|s| !s.is_empty());

        let camera_degraded_secs = match env_non_empty("SOC_CAMERA_DEGRADED_SECS") {
            Some(raw) => {
                let parsed = raw
                    .parse::<u64>()
                    .with_context(|| format!("invalid SOC_CAMERA_DEGRADED_SECS value: {raw}"))?;
                if parsed == 0 {
                    bail!("SOC_CAMERA_DEGRADED_SECS must be >= 1");
                }
                parsed
            }
            None => DEFAULT_CAMERA_DEGRADED_SECS,
        };

        let camera_offline_secs = match env_non_empty("SOC_CAMERA_OFFLINE_SECS") {
            Some(raw) => {
                let parsed = raw
                    .parse::<u64>()
                    .with_context(|| format!("invalid SOC_CAMERA_OFFLINE_SECS value: {raw}"))?;
                if parsed == 0 {
                    bail!("SOC_CAMERA_OFFLINE_SECS must be >= 1");
                }
                parsed
            }
            None => DEFAULT_CAMERA_OFFLINE_SECS,
        };

        if camera_offline_secs < camera_degraded_secs {
            bail!(
                "SOC_CAMERA_OFFLINE_SECS ({camera_offline_secs}) must be >= SOC_CAMERA_DEGRADED_SECS ({camera_degraded_secs})"
            );
        }

        let retention_days = match env_non_empty("SOC_RETENTION_DAYS") {
            Some(raw) => {
                let days = raw
                    .parse::<u32>()
                    .with_context(|| format!("invalid SOC_RETENTION_DAYS value: {raw}"))?;
                validate_prune_request(PruneRequest {
                    retention_days: days,
                })
                .map_err(|err| anyhow::anyhow!("invalid SOC_RETENTION_DAYS: {err}"))?;
                Some(days)
            }
            None => None,
        };

        let requested_private_webhooks = env_non_empty("SOC_ALLOW_PRIVATE_WEBHOOKS")
            .is_some_and(|raw| parse_bool_flag(&raw));
        let allow_private_webhooks = if production {
            if requested_private_webhooks {
                tracing::warn!(
                    "SOC_ALLOW_PRIVATE_WEBHOOKS is ignored and forced false in production mode"
                );
            }
            false
        } else {
            requested_private_webhooks
        };

        let requested_private_http_streams = env_non_empty("SOC_ALLOW_PRIVATE_HTTP_STREAMS")
            .is_some_and(|raw| parse_bool_flag(&raw));
        let allow_private_http_streams = if production {
            if requested_private_http_streams {
                tracing::warn!(
                    "SOC_ALLOW_PRIVATE_HTTP_STREAMS is ignored and forced false in production mode"
                );
            }
            false
        } else {
            requested_private_http_streams
        };

        Ok(Self {
            host,
            port,
            db_path,
            evidence_dir,
            web_dir,
            operator_auth,
            ingest_token,
            production,
            camera_degraded_secs,
            camera_offline_secs,
            retention_days,
            allow_private_webhooks,
            allow_private_http_streams,
        })
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

/// Parses common boolean env values (`1`, `true`, `yes`, `on` case-insensitively).
pub fn parse_bool_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns `true` when either `SOC_ENV` or `NODE_ENV` equals `"production"`.
pub fn is_production_env(soc_env: Option<&str>, node_env: Option<&str>) -> bool {
    soc_env.is_some_and(|v| v.trim().eq_ignore_ascii_case("production"))
        || node_env.is_some_and(|v| v.trim().eq_ignore_ascii_case("production"))
}

/// Strips an optional SQLite `file:` or `file://` URL prefix and query string from a database path.
pub fn strip_file_prefix(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("file://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("file:") {
        rest
    } else {
        trimmed
    };
    let clean = without_scheme
        .split('?')
        .next()
        .unwrap_or(without_scheme)
        .trim();
    PathBuf::from(clean)
}
