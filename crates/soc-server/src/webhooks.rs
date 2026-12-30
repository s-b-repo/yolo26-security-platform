//! SSRF-hardened, HMAC-SHA256-signed outbound alert webhook dispatcher.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use http::header::{HeaderName, HeaderValue, CONTENT_TYPE, USER_AGENT};
use serde::Serialize;
use soc_core::{
    hmac_sha256_hex, is_private_ip, validate_webhook_url, webhook_matches_event, SecurityEvent,
    SocStore, Webhook, WebhookDeliveryPayload,
};

use crate::state::AppState;

const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAY: Duration = Duration::from_millis(500);

const X_SOC_SIGNATURE_HEADER: HeaderName = HeaderName::from_static("x-soc-signature");
const X_SOC_EVENT_HEADER: HeaderName = HeaderName::from_static("x-soc-event");
const X_SOC_DELIVERY_HEADER: HeaderName = HeaderName::from_static("x-soc-delivery");
const WEBHOOK_USER_AGENT: &str = "yolo26-soc-server";

/// Outcome of a single outbound webhook delivery attempt.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryOutcome {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub error: Option<String>,
}

struct ResolvedWebhookTarget {
    url: reqwest::Url,
    pinned_dns: Option<(String, Vec<SocketAddr>)>,
}

/// Validates a webhook URL, resolves DNS via Tokio, rejects all private/loopback/link-local
/// IPs (unless `allow_private` is enabled in non-production), and returns the exact pinned
/// socket addresses to prevent DNS rebinding SSRF.
async fn validate_and_resolve_target(
    raw_url: &str,
    allow_private: bool,
) -> Result<ResolvedWebhookTarget, String> {
    let normalized = validate_webhook_url(raw_url, allow_private).map_err(|err| err.0)?;
    let parsed = reqwest::Url::parse(&normalized).map_err(|_| "invalid webhook url".to_string())?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "webhook url missing port".to_string())?;
    let host_str = parsed
        .host_str()
        .ok_or_else(|| "webhook url missing host".to_string())?;

    // Check literal IPv6 (`[...]`) and IPv4 directly without invoking DNS.
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let v6: Ipv6Addr = inner
            .parse()
            .map_err(|_| "invalid IPv6 literal in webhook url".to_string())?;
        if !allow_private && is_private_ip(IpAddr::V6(v6)) {
            return Err(
                "webhook destination targets a blocked private, loopback, or link-local IP"
                    .to_string(),
            );
        }
        return Ok(ResolvedWebhookTarget {
            url: parsed,
            pinned_dns: None,
        });
    }

    if let Ok(v4) = host_str.parse::<Ipv4Addr>() {
        if !allow_private && is_private_ip(IpAddr::V4(v4)) {
            return Err(
                "webhook destination targets a blocked private, loopback, or link-local IP"
                    .to_string(),
            );
        }
        return Ok(ResolvedWebhookTarget {
            url: parsed,
            pinned_dns: None,
        });
    }

    // Domain host: resolve DNS and reject if ANY resolved IP is private/loopback/link-local.
    let lookup_res = tokio::time::timeout(
        DNS_LOOKUP_TIMEOUT,
        tokio::net::lookup_host((host_str, port)),
    )
    .await
    .map_err(|_| "webhook DNS resolution timed out".to_string())?
    .map_err(|err| format!("webhook DNS resolution failed: {err}"))?;

    let addrs: Vec<SocketAddr> = lookup_res.collect();
    if addrs.is_empty() {
        return Err("webhook host resolved to no addresses".to_string());
    }

    for addr in &addrs {
        if !allow_private && is_private_ip(addr.ip()) {
            return Err(
                "webhook host resolved to a blocked private, loopback, or link-local IP"
                    .to_string(),
            );
        }
    }

    let host_domain = host_str.to_string();
    Ok(ResolvedWebhookTarget {
        url: parsed,
        pinned_dns: Some((host_domain, addrs)),
    })
}

fn build_pinned_client(target: &ResolvedWebhookTarget) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_TOTAL_TIMEOUT);

    if let Some((ref domain, ref addrs)) = target.pinned_dns {
        builder = builder.resolve_to_addrs(domain, addrs);
    }

    builder
        .build()
        .map_err(|err| format!("failed to build webhook HTTP client: {err}"))
}

/// Sends a single HMAC-signed, SSRF-checked webhook delivery.
///
/// Returns `(outcome, retryable)` where `retryable` is `true` only for transient network
/// errors or HTTP `5xx` responses (never for SSRF blocks, invalid URLs, or `3xx`/`4xx`).
pub async fn deliver_webhook_once(
    webhook: &Webhook,
    event_header: &str,
    payload: &WebhookDeliveryPayload,
    allow_private: bool,
) -> (WebhookDeliveryOutcome, bool) {
    let target = match validate_and_resolve_target(&webhook.url, allow_private).await {
        Ok(t) => t,
        Err(err) => {
            return (
                WebhookDeliveryOutcome {
                    ok: false,
                    status_code: None,
                    error: Some(err),
                },
                false,
            );
        }
    };

    let client = match build_pinned_client(&target) {
        Ok(c) => c,
        Err(err) => {
            return (
                WebhookDeliveryOutcome {
                    ok: false,
                    status_code: None,
                    error: Some(err),
                },
                false,
            );
        }
    };

    let body_bytes = match serde_json::to_vec(payload) {
        Ok(b) => b,
        Err(_) => {
            return (
                WebhookDeliveryOutcome {
                    ok: false,
                    status_code: None,
                    error: Some("failed to serialize webhook payload".to_string()),
                },
                false,
            );
        }
    };

    let mut req = client
        .post(target.url)
        .header(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        )
        .header(USER_AGENT, HeaderValue::from_static(WEBHOOK_USER_AGENT))
        .header(
            X_SOC_EVENT_HEADER,
            HeaderValue::from_str(event_header)
                .unwrap_or_else(|_| HeaderValue::from_static("security_event")),
        )
        .header(
            X_SOC_DELIVERY_HEADER,
            HeaderValue::from_str(&payload.delivery_id)
                .unwrap_or_else(|_| HeaderValue::from_static("whd-unknown")),
        );

    if let Some(ref secret) = webhook.secret {
        if !secret.is_empty() {
            let sig_hex = hmac_sha256_hex(secret.as_bytes(), &body_bytes);
            if let Ok(sig_val) = HeaderValue::from_str(&format!("sha256={sig_hex}")) {
                req = req.header(X_SOC_SIGNATURE_HEADER, sig_val);
            }
        }
    }

    match req.body(body_bytes).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if (200..300).contains(&code) {
                (
                    WebhookDeliveryOutcome {
                        ok: true,
                        status_code: Some(code),
                        error: None,
                    },
                    false,
                )
            } else {
                let retryable = (500..600).contains(&code);
                (
                    WebhookDeliveryOutcome {
                        ok: false,
                        status_code: Some(code),
                        error: Some(format!("HTTP {code}")),
                    },
                    retryable,
                )
            }
        }
        Err(err) => {
            let msg = if err.is_timeout() {
                "webhook delivery timed out".to_string()
            } else if err.is_connect() {
                "webhook connection failed".to_string()
            } else {
                format!("webhook request failed: {err}")
            };
            (
                WebhookDeliveryOutcome {
                    ok: false,
                    status_code: None,
                    error: Some(msg),
                },
                true,
            )
        }
    }
}

/// Spawns bounded-concurrency non-blocking outbound deliveries (with 1 retry on 5xx/network error)
/// for all enabled webhooks matching each newly created [`SecurityEvent`].
pub fn dispatch_event_webhooks<S: SocStore + 'static>(
    state: AppState<S>,
    events: Vec<SecurityEvent>,
) {
    if events.is_empty() {
        return;
    }

    tokio::spawn(async move {
        let webhooks = match state
            .run_blocking(|store, _| match store.list_webhooks() {
                Ok(list) => Ok(list),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to load webhooks for event dispatch");
                    Ok(Vec::new())
                }
            })
            .await
        {
            Ok(list) => list,
            Err(_) => return,
        };

        if webhooks.is_empty() {
            return;
        }

        let allow_private = state.config.effective_allow_private_webhooks();

        for event in events {
            for webhook in &webhooks {
                if !webhook_matches_event(webhook, &event) {
                    continue;
                }

                let wh = webhook.clone();
                let evt = event.clone();
                let st = state.clone();
                let sem = Arc::clone(&state.webhook_semaphore);

                tokio::spawn(async move {
                    let Ok(_permit) = sem.acquire_owned().await else {
                        return;
                    };

                    let event_type = evt.event_type.clone();
                    let payload = WebhookDeliveryPayload::for_event(evt, Utc::now());

                    let (mut outcome, retryable) =
                        deliver_webhook_once(&wh, &event_type, &payload, allow_private).await;

                    if !outcome.ok && retryable {
                        tokio::time::sleep(RETRY_DELAY).await;
                        let (retry_outcome, _) =
                            deliver_webhook_once(&wh, &event_type, &payload, allow_private).await;
                        outcome = retry_outcome;
                    }

                    let wh_id = wh.id.clone();
                    let status_code = outcome.status_code;
                    let error_msg = outcome.error.clone();
                    let _ = st
                        .run_blocking(move |store, _| {
                            if let Err(err) = store.record_webhook_delivery(
                                &wh_id,
                                status_code,
                                error_msg.as_deref(),
                                Utc::now(),
                            ) {
                                tracing::warn!(
                                    webhook_id = %wh_id,
                                    error = %err,
                                    "failed to record webhook delivery outcome"
                                );
                            }
                            Ok(())
                        })
                        .await;
                });
            }
        }
    });
}
