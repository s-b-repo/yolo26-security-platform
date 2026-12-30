//! Core domain types, validation, authentication, geometry, temporal verification,
//! and rule engine for the YOLO26 Security Platform.
//!
//! This crate has zero simulation/demo code and zero database or HTTP runtime coupling:
//! persistence is abstracted behind [`store::EngineStore`] and [`store::SocStore`].

pub mod auth;
pub mod classes;
pub mod engine;
pub mod error;
pub mod export;
pub mod geometry;
pub mod store;
pub mod types;
pub mod validation;
pub mod webhooks;

pub use auth::{
    constant_time_eq_sha256, normalize_app_origin, sanitize_actor, verify_basic_auth,
    verify_ingest_auth, verify_operator_mutation, OperatorAuthConfig, MAX_AUTH_HEADER_LEN,
    MIN_INGEST_TOKEN_LEN, MIN_SOC_PASSWORD_LEN,
};
pub use classes::{
    clamp_pixel_bbox_to_normalized, map_class_name, model_sha256_bytes, model_sha256_reader,
    validate_api_base, validate_weapon_classes, WEAPON_CLASS_NAMES,
};
pub use engine::{
    invalidate_rules_cache, rules_cache_version, IngestCoordinator, IngestOutcome,
    ObservationAccumulator, EVENT_TRAIL_POINTS, INGEST_SESSION_GAP_MS, MAX_TRACK_GAP_MS,
    MAX_TRACK_MISSES, MAX_TRAIL_POINTS, MIN_CONFIRM_CONFIDENCE, PERSON_CONFIRM_FRAMES,
    RULES_CACHE_TTL_MS, RULE_COOLDOWN_MS, WEAPON_ASSOCIATE_DIST, WEAPON_CONFIRM_FRAMES,
    WEAPON_DISASSOCIATE_DIST,
};
pub use error::{AuthError, IngestError, StoreError, ValidationError};
pub use export::{csv_escape_field, events_to_csv};
pub use geometry::{
    eval_compiled_condition, eval_condition, evaluate_zone, evaluate_zone_ref, is_after_hours,
    is_after_hours_hour, point_in_polygon, CompiledCondition, CompiledValue, ConditionSubject,
    ZoneMatch, ZoneMatchRef,
};
pub use store::{
    build_dashboard_data, build_dashboard_from_stats, truncate_to_utc_hour, DashboardEventStats,
    EngineStore, InMemoryStore, NewTrack, SocStore, TrackUpdate,
};
pub use types::*;
pub use validation::{
    normalize_upper_id, parse_pagination, validate_bbox, validate_calibration,
    validate_camera_create, validate_camera_create_with_policy, validate_camera_patch,
    validate_event_patch, validate_filter_token, validate_id, validate_ingest_camera_register,
    validate_ingest_camera_register_with_policy, validate_ingest_payload, validate_model_create,
    validate_model_digest, validate_observation, validate_prune_request, validate_resolution,
    validate_rtsp_stream_url, validate_rule_condition, validate_rule_create, validate_rule_patch,
    validate_snapshot_ref, validate_stream_url, validate_worker_stream_url,
    validate_worker_telemetry, validate_zone_polygon, validate_zones, INGEST_STALE_WINDOW_MS,
    MAX_INGEST_BODY_BYTES, MAX_OBSERVATIONS_PER_FRAME, MAX_OBSERVATION_TRACK_ID,
    MAX_RETENTION_DAYS, MAX_SAFE_FRAME_ID, MIN_RETENTION_DAYS,
};
pub use webhooks::{
    hmac_sha256_bytes, hmac_sha256_hex, is_private_ip, severity_meets_min, validate_webhook_create,
    validate_webhook_patch, validate_webhook_url, verify_hmac_sha256_hex, webhook_matches_event,
    MAX_WEBHOOK_EVENT_TYPES, MAX_WEBHOOK_SECRET_LEN, MAX_WEBHOOK_URL_LEN,
};
