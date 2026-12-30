pub mod audit;
pub mod cameras;
pub mod events;
pub mod evidence;
pub mod health;
pub mod ingest;
pub mod maintenance;
pub mod models;
pub mod rules;
pub mod stream;
pub mod tracks;
pub mod webhooks;

use axum::body::Body;
use axum::http::{header, HeaderMap};
use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde::de::DeserializeOwned;
use soc_core::{parse_pagination, Pagination};

use crate::error::ApiError;

/// Maximum JSON request body size for operator mutations (1 MiB).
pub const MAX_OPERATOR_BODY_BYTES: usize = 1_048_576;

/// Maximum raw image upload size for evidence snapshots (5 MiB).
pub const MAX_EVIDENCE_BODY_BYTES: usize = 5 * 1024 * 1024;

/// Reads a request body up to `max_bytes`, failing with HTTP `413` if exceeded.
pub async fn read_limited_body(
    headers: &HeaderMap,
    body: Body,
    max_bytes: usize,
) -> Result<Bytes, ApiError> {
    if let Some(len_val) = headers.get(header::CONTENT_LENGTH) {
        if let Ok(s) = len_val.to_str() {
            if let Ok(declared) = s.trim().parse::<u64>() {
                if declared > max_bytes as u64 {
                    return Err(ApiError::payload_too_large("payload too large"));
                }
            }
        }
    }

    let limited = Limited::new(body, max_bytes);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.is::<LengthLimitError>() {
                Err(ApiError::payload_too_large("payload too large"))
            } else {
                Err(ApiError::bad_request("failed to read request body"))
            }
        }
    }
}

/// Parses a JSON slice into `T`, separating syntax errors from schema validation errors.
pub fn parse_json_body<T: DeserializeOwned>(
    bytes: &[u8],
    syntax_msg: &str,
    schema_msg: &str,
) -> Result<T, ApiError> {
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        if err.is_syntax() || err.is_eof() {
            ApiError::bad_request(syntax_msg)
        } else {
            ApiError::bad_request(schema_msg)
        }
    })
}

/// Extracts and validates `limit` and `offset` from raw query pairs, rejecting duplicates.
pub fn extract_pagination(
    params: &[(String, String)],
    default_limit: u32,
) -> Result<Pagination, ApiError> {
    let mut limit: Option<&str> = None;
    let mut offset: Option<&str> = None;
    let mut limit_count = 0usize;
    let mut offset_count = 0usize;

    for (k, v) in params {
        if k == "limit" {
            limit_count += 1;
            limit = Some(v.as_str());
        } else if k == "offset" {
            offset_count += 1;
            offset = Some(v.as_str());
        }
    }

    if limit_count > 1 || offset_count > 1 {
        return Err(ApiError::bad_request("invalid pagination"));
    }

    parse_pagination(limit, offset, default_limit)
        .map_err(|_| ApiError::bad_request("invalid request parameters"))
}

/// Returns the first occurrence of query parameter `key`, if any.
pub fn first_query_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Fallback handler for unregistered routes (including `/api/simulator` which must return `404`).
pub async fn not_found() -> ApiError {
    ApiError::not_found("not found")
}
