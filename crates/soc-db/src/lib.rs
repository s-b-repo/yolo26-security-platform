//! SQLite persistence implementation of [`soc_core::store::EngineStore`] and
//! [`soc_core::store::SocStore`].
//!
//! Fresh databases start completely empty with zero demo seeding or simulator data.

mod schema;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Duration, SecondsFormat, TimeZone, Utc};
use parking_lot::Mutex;
use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, ErrorCode, OptionalExtension,
    Row, TransactionBehavior,
};
use serde_json::{Map, Value};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

pub use soc_core::store::{EngineStore, SocStore};
use soc_core::store::{
    build_dashboard_from_stats, truncate_to_utc_hour, DashboardEventStats, NewTrack, TrackUpdate,
};
use soc_core::{
    sanitize_actor, ActiveModelSummary, AuditLogEntry, AuditLogFilter, AuditLogsResponse, BBox,
    Camera, CameraCreateInput, CameraDetailResponse, CameraHealthTransition, CameraPatchInput,
    CameraStatus, CameraTelemetry, DashboardData, EventCameraSummary, EventDetailResponse,
    EventFilter, EventPatchInput, EventStatus, EventStatusFilter, EventsResponse, Evidence,
    IngestCameraRegisterInput, LogLevel, ModelCreateInput, ModelStatus, ModelTier, ModelVersion,
    NullablePatch, Orientation, PruneReport, RelatedEventSummary, Rule, RuleAction, RuleCondition,
    RuleCreateInput, RulePatchInput, SecurityEvent, Severity, SeverityCounts, StoreError,
    SystemLog, Track, TrackDetailResponse, TrackFilter, TrackStatus, TracksResponse, TrailPoint,
    Webhook, WebhookCreateInput, WebhookPatchInput, WorkerTelemetry, ZonePolygon,
    MAX_RETENTION_DAYS, MIN_RETENTION_DAYS,
};

const MAX_SYSTEM_LOGS: i64 = 400;
const TRIM_SYSTEM_LOGS_TO: i64 = 350;

const CAMERA_COLUMNS: &str = "id, name, location, stream_url, resolution, fps, orientation, status, model_tier, zones, calibration, edge_device, snapshot, last_heartbeat, telemetry, created_at";
const WEBHOOK_COLUMNS: &str = "id, name, url, enabled, min_severity, event_types, secret, last_status, last_error, last_triggered, delivery_count, failure_count, created_at";

#[derive(Debug, Error)]
enum DbError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("corrupt timestamp '{0}'")]
    Timestamp(String),
}

impl From<DbError> for StoreError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::Sqlite(ref sql_err) => {
                if let rusqlite::Error::SqliteFailure(ffi_err, _) = sql_err {
                    match ffi_err.code {
                        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
                            return StoreError::Unavailable(sql_err.to_string());
                        }
                        ErrorCode::ConstraintViolation => {
                            return StoreError::Conflict(sql_err.to_string());
                        }
                        _ => {}
                    }
                }
                StoreError::Internal(err.to_string())
            }
            DbError::Io(_) | DbError::Json(_) | DbError::Timestamp(_) => {
                StoreError::Internal(err.to_string())
            }
        }
    }
}

/// Thread-safe SQLite-backed implementation of [`EngineStore`] and [`SocStore`].
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    /// Opens (or creates) an on-disk SQLite database, enables WAL + foreign keys + busy timeout,
    /// and runs idempotent schema migrations.
    ///
    /// Accepts an optional `file:` URI prefix (e.g. `DATABASE_URL=file:./data/soc.db`) and
    /// automatically creates missing parent directories.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let raw = path.as_ref().to_string_lossy();
        let stripped = raw.strip_prefix("file:").unwrap_or(&raw);
        let clean = stripped.split('?').next().unwrap_or(stripped).trim();

        if clean.is_empty() {
            return Err(StoreError::Internal("database path must not be empty".into()));
        }

        if clean == ":memory:" {
            return Self::open_in_memory();
        }

        let db_path = PathBuf::from(clean);
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(DbError::from)?;
            }
        }

        let conn = Connection::open(&db_path).map_err(DbError::from)?;
        schema::configure_and_migrate(&conn).map_err(DbError::from)?;
        debug!(path = %db_path.display(), "opened sqlite store");
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Opens an isolated in-memory SQLite database with the full schema migrated.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory().map_err(DbError::from)?;
        schema::configure_and_migrate(&conn).map_err(DbError::from)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

// ─── Codec Helpers ───────────────────────────────────────────────────────────

/// Formats UTC timestamps as fixed-width RFC3339 microseconds (`YYYY-MM-DDTHH:MM:SS.uuuuuuZ`)
/// so SQLite string ordering and range comparisons (`>=`, `<=`, `ORDER BY DESC`) are exact.
fn fmt_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>, DbError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| DbError::Timestamp(raw.to_string()))
}

fn parse_opt_ts(raw: Option<String>) -> Result<Option<DateTime<Utc>>, DbError> {
    match raw {
        Some(s) if !s.is_empty() => Ok(Some(parse_ts(&s)?)),
        _ => Ok(None),
    }
}

fn parse_json_or<T: serde::de::DeserializeOwned>(raw: &str, fallback: T) -> T {
    match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(err) => {
            warn!(error = %err, "failed to decode persisted JSON column; using fallback");
            fallback
        }
    }
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn decode_camera(row: &Row<'_>) -> rusqlite::Result<Camera> {
    let orientation_raw: String = row.get("orientation")?;
    let status_raw: String = row.get("status")?;
    let tier_raw: String = row.get("model_tier")?;
    let zones_raw: String = row.get("zones")?;
    let cal_raw: String = row.get("calibration")?;
    let hb_raw: Option<String> = row.get("last_heartbeat")?;
    let telemetry_raw: Option<String> = row.get("telemetry")?;
    let created_raw: String = row.get("created_at")?;

    let last_heartbeat = parse_opt_ts(hb_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(13, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let telemetry = telemetry_raw.and_then(|raw| match serde_json::from_str::<WorkerTelemetry>(&raw) {
        Ok(val) => Some(val),
        Err(err) => {
            warn!(error = %err, "failed to decode camera telemetry JSON; ignoring");
            None
        }
    });
    let created_at = parse_ts(&created_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(Camera {
        id: row.get("id")?,
        name: row.get("name")?,
        location: row.get("location")?,
        stream_url: row.get("stream_url")?,
        resolution: row.get("resolution")?,
        fps: row.get::<_, u32>("fps")?,
        orientation: Orientation::parse_str(&orientation_raw).unwrap_or(Orientation::FixedDome),
        status: CameraStatus::parse_str(&status_raw).unwrap_or(CameraStatus::Offline),
        model_tier: ModelTier::parse_str(&tier_raw).unwrap_or(ModelTier::Yolo26nEdge),
        zones: parse_json_or::<Vec<ZonePolygon>>(&zones_raw, Vec::new()),
        calibration: parse_json_or::<Map<String, Value>>(&cal_raw, Map::new()),
        edge_device: row.get("edge_device")?,
        snapshot: row.get("snapshot")?,
        last_heartbeat,
        telemetry,
        created_at,
    })
}

fn decode_track(row: &Row<'_>) -> rusqlite::Result<Track> {
    let status_raw: String = row.get("status")?;
    let bbox_raw: String = row.get("bbox")?;
    let trail_raw: String = row.get("trail")?;
    let first_raw: String = row.get("first_seen")?;
    let last_raw: String = row.get("last_seen")?;

    let first_seen = parse_ts(&first_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let last_seen = parse_ts(&last_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(11, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(Track {
        id: row.get("id")?,
        camera_id: row.get("camera_id")?,
        track_num: row.get("track_num")?,
        object_type: row.get("object_type")?,
        confidence: row.get("confidence")?,
        frames_confirmed: row.get::<_, u32>("frames_confirmed")?,
        status: TrackStatus::parse_str(&status_raw).unwrap_or(TrackStatus::Active),
        current_zone: row.get("current_zone")?,
        bbox: parse_json_or::<BBox>(&bbox_raw, BBox::default()),
        trail: parse_json_or::<Vec<TrailPoint>>(&trail_raw, Vec::new()),
        first_seen,
        last_seen,
    })
}

fn decode_event(row: &Row<'_>) -> rusqlite::Result<SecurityEvent> {
    let severity_raw: String = row.get("severity")?;
    let status_raw: String = row.get("status")?;
    let evidence_raw: String = row.get("evidence")?;
    let ts_raw: String = row.get("timestamp")?;
    let ack_raw: Option<String> = row.get("acknowledged_at")?;

    let timestamp = parse_ts(&ts_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let acknowledged_at = parse_opt_ts(ack_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(SecurityEvent {
        id: row.get("id")?,
        camera_id: row.get("camera_id")?,
        event_type: row.get("type")?,
        severity: Severity::parse_str(&severity_raw).unwrap_or(Severity::Info),
        object: row.get("object")?,
        person_track: row.get("person_track")?,
        confidence: row.get("confidence")?,
        zone: row.get("zone")?,
        model: row.get("model")?,
        timestamp,
        frames_confirmed: row.get::<_, u32>("frames_confirmed")?,
        summary: row.get("summary")?,
        evidence: parse_json_or::<Evidence>(&evidence_raw, Evidence::default()),
        status: EventStatus::parse_str(&status_raw).unwrap_or(EventStatus::Open),
        acknowledged_by: row.get("acknowledged_by")?,
        acknowledged_at,
        notes: row.get("notes")?,
        rule_id: row.get("rule_id")?,
    })
}

fn decode_rule(row: &Row<'_>) -> rusqlite::Result<Rule> {
    let enabled_int: i64 = row.get("enabled")?;
    let conds_raw: String = row.get("conditions")?;
    let action_raw: String = row.get("action")?;
    let severity_raw: String = row.get("severity")?;
    let triggered_raw: Option<String> = row.get("last_triggered")?;
    let created_raw: String = row.get("created_at")?;

    let last_triggered = parse_opt_ts(triggered_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = parse_ts(&created_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(Rule {
        id: row.get("id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        enabled: enabled_int != 0,
        conditions: parse_json_or::<Vec<RuleCondition>>(&conds_raw, Vec::new()),
        action: RuleAction::parse_str(&action_raw).unwrap_or(RuleAction::RaiseAlert),
        severity: Severity::parse_str(&severity_raw).unwrap_or(Severity::Suspicious),
        priority: row.get("priority")?,
        hits: row.get("hits")?,
        last_triggered,
        created_at,
    })
}

fn decode_model(row: &Row<'_>) -> rusqlite::Result<ModelVersion> {
    let formats_raw: String = row.get("formats")?;
    let status_raw: String = row.get("status")?;
    let metrics_raw: String = row.get("metrics")?;
    let trained_raw: Option<String> = row.get("trained_at")?;
    let created_raw: String = row.get("created_at")?;

    let trained_at = parse_opt_ts(trained_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = parse_ts(&created_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(ModelVersion {
        id: row.get("id")?,
        variant: row.get("variant")?,
        tier: row.get("tier")?,
        formats: parse_json_or::<Vec<String>>(&formats_raw, Vec::new()),
        status: ModelStatus::parse_str(&status_raw).unwrap_or(ModelStatus::Shadow),
        metrics: parse_json_or::<BTreeMap<String, f64>>(&metrics_raw, BTreeMap::new()),
        trained_at,
        dataset_size: row.get("dataset_size")?,
        notes: row.get("notes")?,
        created_at,
    })
}

fn decode_log(row: &Row<'_>) -> rusqlite::Result<SystemLog> {
    let ts_raw: String = row.get("ts")?;
    let level_raw: String = row.get("level")?;
    let ts = parse_ts(&ts_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(SystemLog {
        id: row.get("id")?,
        ts,
        level: LogLevel::parse_str(&level_raw).unwrap_or(LogLevel::Info),
        component: row.get("component")?,
        message: row.get("message")?,
    })
}

fn decode_webhook(row: &Row<'_>) -> rusqlite::Result<Webhook> {
    let enabled_int: i64 = row.get("enabled")?;
    let sev_raw: String = row.get("min_severity")?;
    let types_raw: String = row.get("event_types")?;
    let last_status: Option<i64> = row.get("last_status")?;
    let triggered_raw: Option<String> = row.get("last_triggered")?;
    let delivery_count: i64 = row.get("delivery_count")?;
    let failure_count: i64 = row.get("failure_count")?;
    let created_raw: String = row.get("created_at")?;

    let last_triggered = parse_opt_ts(triggered_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let created_at = parse_ts(&created_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(Webhook {
        id: row.get("id")?,
        name: row.get("name")?,
        url: row.get("url")?,
        enabled: enabled_int != 0,
        min_severity: Severity::parse_str(&sev_raw).unwrap_or(Severity::High),
        event_types: parse_json_or::<Vec<String>>(&types_raw, Vec::new()),
        secret: row.get("secret")?,
        last_status: last_status.and_then(|c| u16::try_from(c).ok()),
        last_error: row.get("last_error")?,
        last_triggered,
        delivery_count: delivery_count.max(0) as u64,
        failure_count: failure_count.max(0) as u64,
        created_at,
    })
}

fn decode_audit_log(row: &Row<'_>) -> rusqlite::Result<AuditLogEntry> {
    let ts_raw: String = row.get("ts")?;
    let ts = parse_ts(&ts_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(AuditLogEntry {
        id: row.get("id")?,
        ts,
        actor: row.get("actor")?,
        action: row.get("action")?,
        resource_type: row.get("resource_type")?,
        resource_id: row.get("resource_id")?,
        detail: row.get("detail")?,
    })
}

// ─── EngineStore Implementation ──────────────────────────────────────────────

impl EngineStore for SqliteStore {
    fn camera_exists(&self, camera_id: &str) -> Result<bool, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT 1 FROM cameras WHERE id = ?1 LIMIT 1")
            .map_err(DbError::from)?;
        let exists: Option<i64> = stmt
            .query_row(params![camera_id], |r| r.get(0))
            .optional()
            .map_err(DbError::from)?;
        Ok(exists.is_some())
    }

    fn get_camera_zones(&self, camera_id: &str) -> Result<Vec<ZonePolygon>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT zones FROM cameras WHERE id = ?1")
            .map_err(DbError::from)?;
        let raw: Option<String> = stmt
            .query_row(params![camera_id], |r| r.get(0))
            .optional()
            .map_err(DbError::from)?;
        Ok(raw
            .map(|s| parse_json_or::<Vec<ZonePolygon>>(&s, Vec::new()))
            .unwrap_or_default())
    }

    fn list_enabled_rules(&self) -> Result<Vec<Rule>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, name, description, enabled, conditions, action, severity, priority, hits, last_triggered, created_at
                 FROM rules
                 WHERE enabled = 1
                 ORDER BY priority DESC, name ASC",
            )
            .map_err(DbError::from)?;
        let rows = stmt
            .query_map([], decode_rule)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn create_track(&self, track: NewTrack) -> Result<Track, StoreError> {
        let bbox_json = serde_json::to_string(&track.bbox).map_err(DbError::from)?;
        let trail_json = serde_json::to_string(&track.trail).map_err(DbError::from)?;
        let first_str = fmt_ts(track.first_seen);
        let last_str = fmt_ts(track.last_seen);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO tracks (id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![
            track.id,
            track.camera_id,
            track.track_num,
            track.object_type,
            track.confidence,
            track.frames_confirmed,
            track.status.as_str(),
            track.current_zone,
            bbox_json,
            trail_json,
            first_str,
            last_str,
        ])
        .map_err(DbError::from)?;

        Ok(Track {
            id: track.id,
            camera_id: track.camera_id,
            track_num: track.track_num,
            object_type: track.object_type,
            confidence: track.confidence,
            frames_confirmed: track.frames_confirmed,
            status: track.status,
            current_zone: track.current_zone,
            bbox: track.bbox,
            trail: track.trail,
            first_seen: track.first_seen,
            last_seen: track.last_seen,
        })
    }

    fn update_track(&self, update: TrackUpdate) -> Result<(), StoreError> {
        let bbox_json = serde_json::to_string(&update.bbox).map_err(DbError::from)?;
        let trail_json = serde_json::to_string(&update.trail).map_err(DbError::from)?;
        let last_str = fmt_ts(update.last_seen);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "UPDATE tracks
                 SET confidence = ?1, frames_confirmed = ?2, bbox = ?3, trail = ?4, current_zone = ?5, status = ?6, last_seen = ?7
                 WHERE id = ?8",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![
            update.confidence,
            update.frames_confirmed,
            bbox_json,
            trail_json,
            update.current_zone,
            update.status.as_str(),
            last_str,
            update.db_id,
        ])
        .map_err(DbError::from)?;
        Ok(())
    }

    fn batch_update_tracks(&self, updates: &[TrackUpdate]) -> Result<(), StoreError> {
        if updates.is_empty() {
            return Ok(());
        }

        // Pre-serialize JSON outside the SQLite mutex to minimize lock contention.
        let mut serialized = Vec::with_capacity(updates.len());
        for update in updates {
            let bbox_json = serde_json::to_string(&update.bbox).map_err(DbError::from)?;
            let trail_json = serde_json::to_string(&update.trail).map_err(DbError::from)?;
            let last_str = fmt_ts(update.last_seen);
            serialized.push((update, bbox_json, trail_json, last_str));
        }

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE tracks
                     SET confidence = ?1, frames_confirmed = ?2, bbox = ?3, trail = ?4, current_zone = ?5, status = ?6, last_seen = ?7
                     WHERE id = ?8",
                )
                .map_err(DbError::from)?;
            for (update, bbox_json, trail_json, last_str) in serialized {
                stmt.execute(params![
                    update.confidence,
                    update.frames_confirmed,
                    bbox_json,
                    trail_json,
                    update.current_zone,
                    update.status.as_str(),
                    last_str,
                    update.db_id,
                ])
                .map_err(DbError::from)?;
            }
        }
        tx.commit().map_err(DbError::from)?;
        Ok(())
    }

    fn end_track(
        &self,
        db_id: &str,
        confidence: f64,
        frames_confirmed: u32,
        last_seen: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "UPDATE tracks
                 SET status = 'ended', confidence = ?1, frames_confirmed = ?2, last_seen = ?3
                 WHERE id = ?4",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![confidence, frames_confirmed, fmt_ts(last_seen), db_id])
            .map_err(DbError::from)?;
        Ok(())
    }

    fn end_camera_active_tracks(&self, camera_id: &str) -> Result<u64, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "UPDATE tracks
                 SET status = 'ended'
                 WHERE camera_id = ?1 AND status IN ('active', 'escalated')",
            )
            .map_err(DbError::from)?;
        let changed = stmt.execute(params![camera_id]).map_err(DbError::from)?;
        Ok(changed as u64)
    }

    fn create_event(&self, event: SecurityEvent) -> Result<SecurityEvent, StoreError> {
        let evidence_json = serde_json::to_string(&event.evidence).map_err(DbError::from)?;
        let ts_str = fmt_ts(event.timestamp);
        let ack_str = event.acknowledged_at.map(fmt_ts);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO security_events (id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![
            event.id,
            event.camera_id,
            event.event_type,
            event.severity.as_str(),
            event.object,
            event.person_track,
            event.confidence,
            event.zone,
            event.model,
            ts_str,
            event.frames_confirmed,
            event.summary,
            evidence_json,
            event.status.as_str(),
            event.acknowledged_by,
            ack_str,
            event.notes,
            event.rule_id,
        ])
        .map_err(DbError::from)?;

        Ok(event)
    }

    fn record_rule_hit(&self, rule_id: &str, triggered_at: DateTime<Utc>) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("UPDATE rules SET hits = hits + 1, last_triggered = ?1 WHERE id = ?2")
            .map_err(DbError::from)?;
        stmt.execute(params![fmt_ts(triggered_at), rule_id])
            .map_err(DbError::from)?;
        Ok(())
    }

    fn touch_camera_heartbeat(
        &self,
        camera_id: &str,
        captured_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "UPDATE cameras SET last_heartbeat = ?1, status = 'online' WHERE id = ?2",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![fmt_ts(captured_at), camera_id])
            .map_err(DbError::from)?;
        Ok(())
    }

    fn update_camera_metrics(
        &self,
        camera_id: &str,
        metrics: &CameraTelemetry,
    ) -> Result<(), StoreError> {
        let telemetry_json = serde_json::to_string(metrics).map_err(DbError::from)?;
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("UPDATE cameras SET telemetry = ?1 WHERE id = ?2")
            .map_err(DbError::from)?;
        stmt.execute(params![telemetry_json, camera_id])
            .map_err(DbError::from)?;
        Ok(())
    }
}

// ─── SocStore Implementation ─────────────────────────────────────────────────

impl SocStore for SqliteStore {
    fn list_cameras(&self) -> Result<Vec<Camera>, StoreError> {
        let conn = self.conn.lock();
        let sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras ORDER BY id ASC");
        let mut stmt = conn.prepare_cached(&sql).map_err(DbError::from)?;
        let rows = stmt
            .query_map([], decode_camera)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn get_camera(&self, id: &str) -> Result<Option<Camera>, StoreError> {
        let conn = self.conn.lock();
        let sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras WHERE id = ?1");
        let mut stmt = conn.prepare_cached(&sql).map_err(DbError::from)?;
        stmt.query_row(params![id], decode_camera)
            .optional()
            .map_err(DbError::from)
            .map_err(StoreError::from)
    }

    fn get_camera_detail(&self, id: &str) -> Result<Option<CameraDetailResponse>, StoreError> {
        let conn = self.conn.lock();
        let cam_sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras WHERE id = ?1");
        let cam: Option<Camera> = conn
            .query_row(&cam_sql, params![id], decode_camera)
            .optional()
            .map_err(DbError::from)?;

        let Some(cam) = cam else {
            return Ok(None);
        };

        let mut track_stmt = conn
            .prepare(
                "SELECT id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen
                 FROM tracks
                 WHERE camera_id = ?1 AND status IN ('active', 'escalated')
                 ORDER BY last_seen DESC
                 LIMIT 200",
            )
            .map_err(DbError::from)?;
        let active_tracks = track_stmt
            .query_map(params![id], decode_track)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        let mut evt_stmt = conn
            .prepare(
                "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                 FROM security_events
                 WHERE camera_id = ?1
                 ORDER BY timestamp DESC
                 LIMIT 10",
            )
            .map_err(DbError::from)?;
        let recent_events = evt_stmt
            .query_map(params![id], decode_event)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        Ok(Some(CameraDetailResponse {
            camera: cam.redacted(),
            active_tracks,
            recent_events,
        }))
    }

    fn create_camera(
        &self,
        input: CameraCreateInput,
        now: DateTime<Utc>,
    ) -> Result<Camera, StoreError> {
        let id = input.id.to_ascii_uppercase();
        let location = input.location.unwrap_or_else(|| "Unassigned".into());
        let stream_url = input
            .stream_url
            .unwrap_or_else(|| format!("rtsp://localhost:8554/{}", id.to_ascii_lowercase()));
        let resolution = input.resolution.unwrap_or_else(|| "1920x1080".into());
        let fps = input.fps.unwrap_or(25);
        let orientation = input.orientation.unwrap_or(Orientation::FixedDome);
        let model_tier = input.model_tier.unwrap_or(ModelTier::Yolo26nEdge);
        let zones = input.zones.unwrap_or_default();
        let calibration = input.calibration.unwrap_or_default();
        let zones_json = serde_json::to_string(&zones).map_err(DbError::from)?;
        let cal_json = serde_json::to_string(&calibration).map_err(DbError::from)?;
        let created_str = fmt_ts(now);

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM cameras WHERE id = ?1 LIMIT 1",
                params![&id],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)?;
        if exists.is_some() {
            return Err(StoreError::Conflict("camera id already exists".into()));
        }

        let has_events: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM security_events WHERE camera_id = ?1 LIMIT 1",
                params![&id],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)?;
        let has_tracks: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM tracks WHERE camera_id = ?1 LIMIT 1",
                params![&id],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)?;
        if has_events.is_some() || has_tracks.is_some() {
            return Err(StoreError::Conflict(
                "camera id is reserved by historical evidence".into(),
            ));
        }

        tx.execute(
            "INSERT INTO cameras (id, name, location, stream_url, resolution, fps, orientation, status, model_tier, zones, calibration, edge_device, snapshot, last_heartbeat, telemetry, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'offline', ?8, ?9, ?10, ?11, ?12, NULL, NULL, ?13)",
            params![
                &id,
                &input.name,
                &location,
                &stream_url,
                &resolution,
                fps,
                orientation.as_str(),
                model_tier.as_str(),
                zones_json,
                cal_json,
                &input.edge_device,
                &input.snapshot,
                created_str,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;

        Ok(Camera {
            id,
            name: input.name,
            location,
            stream_url,
            resolution,
            fps,
            orientation,
            status: CameraStatus::Offline,
            model_tier,
            zones,
            calibration,
            edge_device: input.edge_device,
            snapshot: input.snapshot,
            last_heartbeat: None,
            telemetry: None,
            created_at: now,
        })
    }

    fn upsert_ingest_camera(
        &self,
        input: IngestCameraRegisterInput,
        now: DateTime<Utc>,
    ) -> Result<Camera, StoreError> {
        let id = input.camera_id.to_ascii_uppercase();
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let cam_sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras WHERE id = ?1");
        let existing: Option<Camera> = tx
            .query_row(&cam_sql, params![&id], decode_camera)
            .optional()
            .map_err(DbError::from)?;

        let camera = if let Some(mut cam) = existing {
            cam.name = input.name;
            if let Some(loc) = input.location {
                cam.location = loc;
            }
            cam.stream_url = input.stream_url;
            if let Some(res) = input.resolution {
                cam.resolution = res;
            }
            if let Some(fps) = input.fps {
                cam.fps = fps;
            }
            if let Some(tier) = input.model_tier {
                cam.model_tier = tier;
            }
            cam.status = CameraStatus::Offline;

            tx.execute(
                "UPDATE cameras
                 SET name = ?1, location = ?2, stream_url = ?3, resolution = ?4, fps = ?5, model_tier = ?6, status = 'offline'
                 WHERE id = ?7",
                params![
                    &cam.name,
                    &cam.location,
                    &cam.stream_url,
                    &cam.resolution,
                    cam.fps,
                    cam.model_tier.as_str(),
                    &id,
                ],
            )
            .map_err(DbError::from)?;
            cam
        } else {
            let cam = Camera {
                id: id.clone(),
                name: input.name,
                location: input.location.unwrap_or_else(|| "Unassigned".into()),
                stream_url: input.stream_url,
                resolution: input.resolution.unwrap_or_else(|| "1920x1080".into()),
                fps: input.fps.unwrap_or(25),
                orientation: Orientation::FixedBullet,
                status: CameraStatus::Offline,
                model_tier: input.model_tier.unwrap_or(ModelTier::Yolo26nEdge),
                zones: Vec::new(),
                calibration: Map::new(),
                edge_device: None,
                snapshot: None,
                last_heartbeat: None,
                telemetry: None,
                created_at: now,
            };

            tx.execute(
                "INSERT INTO cameras (id, name, location, stream_url, resolution, fps, orientation, status, model_tier, zones, calibration, edge_device, snapshot, last_heartbeat, telemetry, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'offline', ?8, '[]', '{}', NULL, NULL, NULL, NULL, ?9)",
                params![
                    &cam.id,
                    &cam.name,
                    &cam.location,
                    &cam.stream_url,
                    &cam.resolution,
                    cam.fps,
                    cam.orientation.as_str(),
                    cam.model_tier.as_str(),
                    fmt_ts(now),
                ],
            )
            .map_err(DbError::from)?;
            cam
        };

        tx.commit().map_err(DbError::from)?;
        Ok(camera)
    }

    fn patch_camera(&self, id: &str, patch: CameraPatchInput) -> Result<Camera, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let cam_sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras WHERE id = ?1");
        let mut cam: Camera = tx
            .query_row(&cam_sql, params![id], decode_camera)
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("camera not found".into()))?;

        if let Some(name) = patch.name {
            cam.name = name;
        }
        if let Some(location) = patch.location {
            cam.location = location;
        }
        if let Some(status) = patch.status {
            cam.status = status;
        }
        if let Some(tier) = patch.model_tier {
            cam.model_tier = tier;
        }
        if let Some(zones) = patch.zones {
            cam.zones = zones;
        }
        if let Some(fps) = patch.fps {
            cam.fps = fps;
        }
        if let Some(res) = patch.resolution {
            cam.resolution = res;
        }

        let zones_json = serde_json::to_string(&cam.zones).map_err(DbError::from)?;
        tx.execute(
            "UPDATE cameras
             SET name = ?1, location = ?2, status = ?3, model_tier = ?4, zones = ?5, fps = ?6, resolution = ?7
             WHERE id = ?8",
            params![
                &cam.name,
                &cam.location,
                cam.status.as_str(),
                cam.model_tier.as_str(),
                zones_json,
                cam.fps,
                &cam.resolution,
                id,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(cam)
    }

    fn delete_camera(&self, id: &str) -> Result<(), StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let deleted = tx
            .execute("DELETE FROM cameras WHERE id = ?1", params![id])
            .map_err(DbError::from)?;
        if deleted == 0 {
            return Err(StoreError::NotFound("camera not found".into()));
        }

        tx.execute(
            "UPDATE tracks
             SET status = 'ended'
             WHERE camera_id = ?1 AND status IN ('active', 'escalated')",
            params![id],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(())
    }

    fn update_camera_snapshot(&self, id: &str, snapshot_url: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let updated = conn
            .execute(
                "UPDATE cameras SET snapshot = ?1 WHERE id = ?2",
                params![snapshot_url, id],
            )
            .map_err(DbError::from)?;
        if updated == 0 {
            return Err(StoreError::NotFound("camera not found".into()));
        }
        Ok(())
    }

    fn list_tracks(&self, filter: &TrackFilter) -> Result<TracksResponse, StoreError> {
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut bind_values: Vec<SqlValue> = Vec::new();

        if let Some(status) = filter.status {
            clauses.push("status = ?");
            bind_values.push(SqlValue::Text(status.as_str().to_string()));
        }
        if let Some(ref camera_id) = filter.camera_id {
            clauses.push("camera_id = ?");
            bind_values.push(SqlValue::Text(camera_id.clone()));
        }
        if let Some(ref object_type) = filter.object_type {
            clauses.push("object_type = ?");
            bind_values.push(SqlValue::Text(object_type.clone()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let conn = self.conn.lock();
        let count_sql = format!("SELECT COUNT(*) FROM tracks {where_sql}");
        let total: i64 = conn
            .query_row(&count_sql, params_from_iter(bind_values.iter()), |r| {
                r.get(0)
            })
            .map_err(DbError::from)?;

        let mut page_params = bind_values;
        page_params.push(SqlValue::Integer(i64::from(filter.limit)));
        page_params.push(SqlValue::Integer(i64::from(filter.offset)));

        let select_sql = format!(
            "SELECT id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen
             FROM tracks {where_sql}
             ORDER BY last_seen DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&select_sql).map_err(DbError::from)?;
        let items = stmt
            .query_map(params_from_iter(page_params.iter()), decode_track)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        Ok(TracksResponse {
            total: total.max(0) as u64,
            items,
        })
    }

    fn get_track(&self, id: &str) -> Result<Option<Track>, StoreError> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen
             FROM tracks
             WHERE id = ?1",
            params![id],
            decode_track,
        )
        .optional()
        .map_err(DbError::from)
        .map_err(StoreError::from)
    }

    fn get_track_detail(&self, id: &str) -> Result<Option<TrackDetailResponse>, StoreError> {
        let conn = self.conn.lock();
        let track: Option<Track> = conn
            .query_row(
                "SELECT id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen
                 FROM tracks
                 WHERE id = ?1",
                params![id],
                decode_track,
            )
            .optional()
            .map_err(DbError::from)?;

        let Some(track) = track else {
            return Ok(None);
        };

        let min_ts = fmt_ts(track.first_seen - Duration::seconds(60));
        let related_events = if track.status == TrackStatus::Ended {
            let max_ts = fmt_ts(track.last_seen + Duration::seconds(60));
            let mut stmt = conn
                .prepare(
                    "SELECT id, type, severity, timestamp, summary
                     FROM security_events
                     WHERE camera_id = ?1 AND timestamp >= ?2 AND timestamp <= ?3
                     ORDER BY timestamp DESC
                     LIMIT 8",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map(params![&track.camera_id, min_ts, max_ts], decode_related_summary)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id, type, severity, timestamp, summary
                     FROM security_events
                     WHERE camera_id = ?1 AND timestamp >= ?2
                     ORDER BY timestamp DESC
                     LIMIT 8",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map(params![&track.camera_id, min_ts], decode_related_summary)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        Ok(Some(TrackDetailResponse {
            track,
            related_events,
        }))
    }

    fn list_events(&self, filter: &EventFilter) -> Result<EventsResponse, StoreError> {
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut bind_values: Vec<SqlValue> = Vec::new();

        if let Some(severity) = filter.severity {
            clauses.push("severity = ?");
            bind_values.push(SqlValue::Text(severity.as_str().to_string()));
        }
        match filter.status {
            None => {}
            Some(EventStatusFilter::Actionable) => {
                clauses.push("status IN ('open', 'escalated')");
            }
            Some(EventStatusFilter::Exact(st)) => {
                clauses.push("status = ?");
                bind_values.push(SqlValue::Text(st.as_str().to_string()));
            }
        }
        if let Some(ref camera_id) = filter.camera_id {
            clauses.push("camera_id = ?");
            bind_values.push(SqlValue::Text(camera_id.clone()));
        }
        if let Some(ref event_type) = filter.event_type {
            clauses.push("type = ?");
            bind_values.push(SqlValue::Text(event_type.clone()));
        }
        if let Some(ref q) = filter.q {
            let truncated: String = q.chars().take(200).collect();
            let pattern = format!("%{}%", escape_like(&truncated.to_ascii_lowercase()));
            clauses.push("LOWER(summary) LIKE ? ESCAPE '\\'");
            bind_values.push(SqlValue::Text(pattern));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let conn = self.conn.lock();
        let count_sql = format!("SELECT COUNT(*) FROM security_events {where_sql}");
        let total: i64 = conn
            .query_row(&count_sql, params_from_iter(bind_values.iter()), |r| {
                r.get(0)
            })
            .map_err(DbError::from)?;

        let mut page_params = bind_values;
        page_params.push(SqlValue::Integer(i64::from(filter.limit)));
        page_params.push(SqlValue::Integer(i64::from(filter.offset)));

        let select_sql = format!(
            "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
             FROM security_events {where_sql}
             ORDER BY timestamp DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&select_sql).map_err(DbError::from)?;
        let items = stmt
            .query_map(params_from_iter(page_params.iter()), decode_event)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        let mut counts_stmt = conn
            .prepare("SELECT status, COUNT(*) FROM security_events GROUP BY status")
            .map_err(DbError::from)?;
        let mut status_counts = BTreeMap::new();
        let rows = counts_stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(DbError::from)?;
        for entry in rows {
            let (st, cnt) = entry.map_err(DbError::from)?;
            status_counts.insert(st, cnt.max(0) as u64);
        }

        Ok(EventsResponse {
            total: total.max(0) as u64,
            limit: filter.limit,
            offset: filter.offset,
            status_counts,
            items,
        })
    }

    fn get_event(&self, id: &str) -> Result<Option<SecurityEvent>, StoreError> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
             FROM security_events
             WHERE id = ?1",
            params![id],
            decode_event,
        )
        .optional()
        .map_err(DbError::from)
        .map_err(StoreError::from)
    }

    fn get_event_detail(&self, id: &str) -> Result<Option<EventDetailResponse>, StoreError> {
        let conn = self.conn.lock();
        let evt: Option<SecurityEvent> = conn
            .query_row(
                "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                 FROM security_events
                 WHERE id = ?1",
                params![id],
                decode_event,
            )
            .optional()
            .map_err(DbError::from)?;

        let Some(evt) = evt else {
            return Ok(None);
        };

        let camera: Option<EventCameraSummary> = conn
            .query_row(
                "SELECT id, name, location, snapshot, zones FROM cameras WHERE id = ?1",
                params![&evt.camera_id],
                |r| {
                    let zones_raw: String = r.get("zones")?;
                    Ok(EventCameraSummary {
                        id: r.get("id")?,
                        name: r.get("name")?,
                        location: r.get("location")?,
                        snapshot: r.get("snapshot")?,
                        zones: parse_json_or::<Vec<ZonePolygon>>(&zones_raw, Vec::new()),
                    })
                },
            )
            .optional()
            .map_err(DbError::from)?;

        let mut related_stmt = conn
            .prepare(
                "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                 FROM security_events
                 WHERE camera_id = ?1 AND id != ?2
                 ORDER BY timestamp DESC
                 LIMIT 6",
            )
            .map_err(DbError::from)?;
        let related = related_stmt
            .query_map(params![&evt.camera_id, &evt.id], decode_event)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        Ok(Some(EventDetailResponse {
            event: evt,
            camera,
            related,
        }))
    }

    fn patch_event(
        &self,
        id: &str,
        patch: EventPatchInput,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<SecurityEvent, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let mut evt: SecurityEvent = tx
            .query_row(
                "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                 FROM security_events
                 WHERE id = ?1",
                params![id],
                decode_event,
            )
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("event not found".into()))?;

        if let Some(status) = patch.status {
            evt.status = status;
            if matches!(status, EventStatus::Acknowledged | EventStatus::Resolved) {
                evt.acknowledged_at = Some(now);
                evt.acknowledged_by = Some(actor.to_string());
            }
        }
        match patch.notes {
            NullablePatch::Absent => {}
            NullablePatch::Null => evt.notes = None,
            NullablePatch::Value(v) => evt.notes = Some(v),
        }

        let ack_ts = evt.acknowledged_at.map(fmt_ts);
        tx.execute(
            "UPDATE security_events
             SET status = ?1, acknowledged_by = ?2, acknowledged_at = ?3, notes = ?4
             WHERE id = ?5",
            params![
                evt.status.as_str(),
                &evt.acknowledged_by,
                ack_ts,
                &evt.notes,
                id,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(evt)
    }

    fn attach_event_snapshot(
        &self,
        event_id: &str,
        snapshot_url: &str,
    ) -> Result<SecurityEvent, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let mut evt: SecurityEvent = tx
            .query_row(
                "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                 FROM security_events
                 WHERE id = ?1",
                params![event_id],
                decode_event,
            )
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("event not found".into()))?;

        evt.evidence.snapshot = Some(snapshot_url.to_string());
        if !evt.evidence.artifacts.iter().any(|a| a == snapshot_url) {
            evt.evidence.artifacts.push(snapshot_url.to_string());
        }

        let evidence_json = serde_json::to_string(&evt.evidence).map_err(DbError::from)?;
        tx.execute(
            "UPDATE security_events SET evidence = ?1 WHERE id = ?2",
            params![evidence_json, event_id],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(evt)
    }

    fn list_rules(&self) -> Result<Vec<Rule>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, name, description, enabled, conditions, action, severity, priority, hits, last_triggered, created_at
                 FROM rules
                 ORDER BY priority DESC, name ASC",
            )
            .map_err(DbError::from)?;
        let rows = stmt
            .query_map([], decode_rule)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn create_rule(&self, input: RuleCreateInput, now: DateTime<Utc>) -> Result<Rule, StoreError> {
        let rule = Rule {
            id: format!("rule-{}", Uuid::new_v4().simple()),
            name: input.name,
            description: input.description.unwrap_or_default(),
            enabled: input.enabled.unwrap_or(true),
            conditions: input.conditions,
            action: input.action.unwrap_or(RuleAction::RaiseAlert),
            severity: input.severity.unwrap_or(Severity::Suspicious),
            priority: input.priority.unwrap_or(1),
            hits: 0,
            last_triggered: None,
            created_at: now,
        };
        let conds_json = serde_json::to_string(&rule.conditions).map_err(DbError::from)?;

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO rules (id, name, description, enabled, conditions, action, severity, priority, hits, last_triggered, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, NULL, ?9)",
            params![
                &rule.id,
                &rule.name,
                &rule.description,
                i64::from(rule.enabled),
                conds_json,
                rule.action.as_str(),
                rule.severity.as_str(),
                rule.priority,
                fmt_ts(now),
            ],
        )
        .map_err(DbError::from)?;

        Ok(rule)
    }

    fn patch_rule(&self, id: &str, patch: RulePatchInput) -> Result<Rule, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let mut rule: Rule = tx
            .query_row(
                "SELECT id, name, description, enabled, conditions, action, severity, priority, hits, last_triggered, created_at
                 FROM rules
                 WHERE id = ?1",
                params![id],
                decode_rule,
            )
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("rule not found".into()))?;

        if let Some(enabled) = patch.enabled {
            rule.enabled = enabled;
        }
        if let Some(name) = patch.name {
            rule.name = name;
        }
        if let Some(description) = patch.description {
            rule.description = description;
        }
        if let Some(severity) = patch.severity {
            rule.severity = severity;
        }
        if let Some(action) = patch.action {
            rule.action = action;
        }
        if let Some(priority) = patch.priority {
            rule.priority = priority;
        }
        if let Some(conditions) = patch.conditions {
            rule.conditions = conditions;
        }

        let conds_json = serde_json::to_string(&rule.conditions).map_err(DbError::from)?;
        tx.execute(
            "UPDATE rules
             SET name = ?1, description = ?2, enabled = ?3, conditions = ?4, action = ?5, severity = ?6, priority = ?7
             WHERE id = ?8",
            params![
                &rule.name,
                &rule.description,
                i64::from(rule.enabled),
                conds_json,
                rule.action.as_str(),
                rule.severity.as_str(),
                rule.priority,
                id,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(rule)
    }

    fn delete_rule(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let deleted = conn
            .execute("DELETE FROM rules WHERE id = ?1", params![id])
            .map_err(DbError::from)?;
        if deleted == 0 {
            return Err(StoreError::NotFound("rule not found".into()));
        }
        Ok(())
    }

    fn list_models(&self) -> Result<Vec<ModelVersion>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, variant, tier, formats, status, metrics, trained_at, dataset_size, notes, created_at
                 FROM model_versions
                 ORDER BY (trained_at IS NULL) ASC, trained_at DESC, created_at DESC",
            )
            .map_err(DbError::from)?;
        let rows = stmt
            .query_map([], decode_model)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn create_model(
        &self,
        input: ModelCreateInput,
        now: DateTime<Utc>,
    ) -> Result<ModelVersion, StoreError> {
        let status = input.status.unwrap_or(ModelStatus::Shadow);
        let formats = input.formats.unwrap_or_else(|| vec!["onnx".into()]);
        let metrics = input.metrics.unwrap_or_default();
        let formats_json = serde_json::to_string(&formats).map_err(DbError::from)?;
        let metrics_json = serde_json::to_string(&metrics).map_err(DbError::from)?;
        let trained_str = input.trained_at.map(fmt_ts);
        let created_str = fmt_ts(now);

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM model_versions WHERE id = ?1 LIMIT 1",
                params![&input.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)?;
        if exists.is_some() {
            return Err(StoreError::Conflict("model id already exists".into()));
        }

        if status == ModelStatus::Active {
            tx.execute(
                "UPDATE model_versions SET status = 'archived' WHERE status = 'active'",
                [],
            )
            .map_err(DbError::from)?;
        }

        tx.execute(
            "INSERT INTO model_versions (id, variant, tier, formats, status, metrics, trained_at, dataset_size, notes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                &input.id,
                &input.variant,
                &input.tier,
                formats_json,
                status.as_str(),
                metrics_json,
                trained_str,
                input.dataset_size,
                &input.notes,
                created_str,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;

        Ok(ModelVersion {
            id: input.id,
            variant: input.variant,
            tier: input.tier,
            formats,
            status,
            metrics,
            trained_at: input.trained_at,
            dataset_size: input.dataset_size,
            notes: input.notes,
            created_at: now,
        })
    }

    fn patch_model_status(
        &self,
        id: &str,
        status: ModelStatus,
    ) -> Result<ModelVersion, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let mut model: ModelVersion = tx
            .query_row(
                "SELECT id, variant, tier, formats, status, metrics, trained_at, dataset_size, notes, created_at
                 FROM model_versions
                 WHERE id = ?1",
                params![id],
                decode_model,
            )
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("model not found".into()))?;

        if status == ModelStatus::Active {
            tx.execute(
                "UPDATE model_versions SET status = 'archived' WHERE status = 'active' AND id != ?1",
                params![id],
            )
            .map_err(DbError::from)?;
        }

        tx.execute(
            "UPDATE model_versions SET status = ?1 WHERE id = ?2",
            params![status.as_str(), id],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;

        model.status = status;
        Ok(model)
    }

    fn append_log(
        &self,
        level: LogLevel,
        component: &str,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<SystemLog, StoreError> {
        let entry = SystemLog {
            id: format!("log-{}", Uuid::new_v4().simple()),
            ts: now,
            level,
            component: component.to_string(),
            message: message.to_string(),
        };

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        tx.execute(
            "INSERT INTO system_logs (id, ts, level, component, message)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                &entry.id,
                fmt_ts(now),
                entry.level.as_str(),
                &entry.component,
                &entry.message,
            ],
        )
        .map_err(DbError::from)?;

        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM system_logs", [], |r| r.get(0))
            .map_err(DbError::from)?;
        if count > MAX_SYSTEM_LOGS {
            tx.execute(
                "DELETE FROM system_logs
                 WHERE rowid NOT IN (
                     SELECT rowid FROM system_logs ORDER BY ts DESC, rowid DESC LIMIT ?1
                 )",
                params![TRIM_SYSTEM_LOGS_TO],
            )
            .map_err(DbError::from)?;
        }

        tx.commit().map_err(DbError::from)?;
        Ok(entry)
    }

    fn list_recent_logs(&self, limit: u32) -> Result<Vec<SystemLog>, StoreError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, ts, level, component, message
                 FROM system_logs
                 ORDER BY ts DESC, rowid DESC
                 LIMIT ?1",
            )
            .map_err(DbError::from)?;
        let rows = stmt
            .query_map(params![i64::from(limit)], decode_log)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn get_dashboard(&self, now: DateTime<Utc>) -> Result<DashboardData, StoreError> {
        let day_ago_str = fmt_ts(now - Duration::hours(24));
        let today_start = Utc
            .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
            .single()
            .unwrap_or(now);
        let today_start_str = fmt_ts(today_start);
        let current_hour = truncate_to_utc_hour(now);
        let window_start_str = fmt_ts(current_hour - Duration::hours(23));
        let window_end_str = fmt_ts(current_hour + Duration::hours(1));

        let conn = self.conn.lock();

        let cameras = {
            let sql = format!("SELECT {CAMERA_COLUMNS} FROM cameras ORDER BY id ASC");
            let mut stmt = conn.prepare_cached(&sql).map_err(DbError::from)?;
            let rows = stmt
                .query_map([], decode_camera)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        let active_tracks_count: i64 = conn
            .prepare_cached("SELECT COUNT(*) FROM tracks WHERE status IN ('active', 'escalated')")
            .map_err(DbError::from)?
            .query_row([], |r| r.get(0))
            .map_err(DbError::from)?;

        let active_tracks = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, camera_id, track_num, object_type, confidence, frames_confirmed, status, current_zone, bbox, trail, first_seen, last_seen
                     FROM tracks
                     WHERE status IN ('active', 'escalated')
                     ORDER BY last_seen DESC
                     LIMIT 30",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], decode_track)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        // Single SQL aggregate pass over 24h events (zero evidence JSON blob reads!)
        let mut stats: DashboardEventStats = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT
                         COUNT(*) AS last24h,
                         COALESCE(SUM(CASE WHEN timestamp >= ?2 THEN 1 ELSE 0 END), 0) AS today,
                         COALESCE(SUM(CASE WHEN severity = 'critical' THEN 1 ELSE 0 END), 0) AS sev_critical,
                         COALESCE(SUM(CASE WHEN severity = 'high' THEN 1 ELSE 0 END), 0) AS sev_high,
                         COALESCE(SUM(CASE WHEN severity = 'suspicious' THEN 1 ELSE 0 END), 0) AS sev_suspicious,
                         COALESCE(SUM(CASE WHEN severity = 'info' THEN 1 ELSE 0 END), 0) AS sev_info,
                         COALESCE(SUM(CASE WHEN status = 'acknowledged' THEN 1 ELSE 0 END), 0) AS st_ack,
                         COALESCE(SUM(CASE WHEN status = 'dismissed' THEN 1 ELSE 0 END), 0) AS st_dis,
                         COALESCE(SUM(CASE WHEN status = 'escalated' THEN 1 ELSE 0 END), 0) AS st_esc,
                         COALESCE(SUM(CASE WHEN status = 'open' THEN 1 ELSE 0 END), 0) AS st_open,
                         COALESCE(SUM(CASE WHEN status = 'resolved' THEN 1 ELSE 0 END), 0) AS st_res
                     FROM security_events
                     WHERE timestamp >= ?1",
                )
                .map_err(DbError::from)?;
            stmt.query_row(params![&day_ago_str, &today_start_str], |r| {
                let last24h: i64 = r.get(0)?;
                let today: i64 = r.get(1)?;
                let critical: i64 = r.get(2)?;
                let high: i64 = r.get(3)?;
                let suspicious: i64 = r.get(4)?;
                let info: i64 = r.get(5)?;
                let st_ack: i64 = r.get(6)?;
                let st_dis: i64 = r.get(7)?;
                let st_esc: i64 = r.get(8)?;
                let st_open: i64 = r.get(9)?;
                let st_res: i64 = r.get(10)?;
                Ok(DashboardEventStats {
                    last24h: last24h.max(0) as u64,
                    today: today.max(0) as u64,
                    severity24h: SeverityCounts {
                        critical: critical.max(0) as u64,
                        high: high.max(0) as u64,
                        suspicious: suspicious.max(0) as u64,
                        info: info.max(0) as u64,
                    },
                    status_breakdown: BTreeMap::from([
                        ("acknowledged".to_string(), st_ack.max(0) as u64),
                        ("dismissed".to_string(), st_dis.max(0) as u64),
                        ("escalated".to_string(), st_esc.max(0) as u64),
                        ("open".to_string(), st_open.max(0) as u64),
                        ("resolved".to_string(), st_res.max(0) as u64),
                    ]),
                    avg_confidence: None,
                    hourly_buckets: BTreeMap::new(),
                })
            })
            .map_err(DbError::from)?
        };

        // 24-hour UTC hourly histogram computed purely in SQL via fixed-width ISO-8601 prefix
        {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT substr(timestamp, 1, 13) AS hour_prefix, severity, COUNT(*)
                     FROM security_events
                     WHERE timestamp >= ?1 AND timestamp < ?2
                     GROUP BY hour_prefix, severity",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map(params![&window_start_str, &window_end_str], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .map_err(DbError::from)?;
            for entry in rows {
                let (hour_prefix, sev_raw, cnt) = entry.map_err(DbError::from)?;
                if let Ok(slot) = parse_ts(&format!("{hour_prefix}:00:00Z")) {
                    let sev = Severity::parse_str(&sev_raw).unwrap_or(Severity::Info);
                    stats.add_hourly_count(slot, sev, cnt.max(0) as u64);
                }
            }
        }

        // AVG(confidence) over the 14 most recent events computed directly in SQL
        let avg_conf: Option<f64> = conn
            .prepare_cached(
                "SELECT AVG(confidence)
                 FROM (
                     SELECT confidence
                     FROM security_events
                     ORDER BY timestamp DESC, rowid DESC
                     LIMIT 14
                 )",
            )
            .map_err(DbError::from)?
            .query_row([], |r| r.get(0))
            .map_err(DbError::from)?;
        stats.avg_confidence = Some(avg_conf.unwrap_or(0.0));

        let mut open_by_severity = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT severity, COUNT(*) FROM security_events WHERE status = 'open' GROUP BY severity",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(DbError::from)?;
            for entry in rows {
                let (sev, cnt) = entry.map_err(DbError::from)?;
                open_by_severity.insert(sev, cnt.max(0) as u64);
            }
        }

        let recent_events = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                     FROM security_events
                     ORDER BY timestamp DESC, rowid DESC
                     LIMIT 14",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], decode_event)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        let mut open_high_priority = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                     FROM security_events
                     WHERE status = 'open' AND severity = 'critical'
                     ORDER BY timestamp DESC
                     LIMIT 5",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], decode_event)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, camera_id, type, severity, object, person_track, confidence, zone, model, timestamp, frames_confirmed, summary, evidence, status, acknowledged_by, acknowledged_at, notes, rule_id
                     FROM security_events
                     WHERE status = 'open' AND severity = 'high'
                     ORDER BY timestamp DESC
                     LIMIT 5",
                )
                .map_err(DbError::from)?;
            let high_rows = stmt
                .query_map([], decode_event)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            open_high_priority.extend(high_rows);
        }

        let system_logs = {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, ts, level, component, message
                     FROM system_logs
                     ORDER BY ts DESC, rowid DESC
                     LIMIT 18",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], decode_log)
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        let active_model: Option<ActiveModelSummary> = conn
            .prepare_cached("SELECT id, variant, tier FROM model_versions WHERE status = 'active' LIMIT 1")
            .map_err(DbError::from)?
            .query_row([], |r| {
                Ok(ActiveModelSummary {
                    id: r.get("id")?,
                    variant: r.get("variant")?,
                    tier: r.get("tier")?,
                })
            })
            .optional()
            .map_err(DbError::from)?;

        Ok(build_dashboard_from_stats(
            cameras,
            active_tracks_count.max(0) as u64,
            active_tracks,
            stats,
            open_by_severity,
            recent_events,
            open_high_priority,
            system_logs,
            active_model,
            now,
        ))
    }

    // ─── Outbound Alert Webhooks ─────────────────────────────────────────

    fn list_webhooks(&self) -> Result<Vec<Webhook>, StoreError> {
        let conn = self.conn.lock();
        let sql = format!(
            "SELECT {WEBHOOK_COLUMNS} FROM webhooks ORDER BY created_at DESC, name ASC, id ASC"
        );
        let mut stmt = conn.prepare_cached(&sql).map_err(DbError::from)?;
        let rows = stmt
            .query_map([], decode_webhook)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;
        Ok(rows)
    }

    fn get_webhook(&self, id: &str) -> Result<Option<Webhook>, StoreError> {
        let conn = self.conn.lock();
        let sql = format!("SELECT {WEBHOOK_COLUMNS} FROM webhooks WHERE id = ?1");
        let mut stmt = conn.prepare_cached(&sql).map_err(DbError::from)?;
        stmt.query_row(params![id], decode_webhook)
            .optional()
            .map_err(DbError::from)
            .map_err(StoreError::from)
    }

    fn create_webhook(
        &self,
        input: WebhookCreateInput,
        now: DateTime<Utc>,
    ) -> Result<Webhook, StoreError> {
        let webhook = Webhook {
            id: format!("whk-{}", Uuid::new_v4().simple()),
            name: input.name,
            url: input.url,
            enabled: input.enabled.unwrap_or(true),
            min_severity: input.min_severity.unwrap_or(Severity::High),
            event_types: input.event_types,
            secret: input.secret,
            last_status: None,
            last_error: None,
            last_triggered: None,
            delivery_count: 0,
            failure_count: 0,
            created_at: now,
        };
        let types_json = serde_json::to_string(&webhook.event_types).map_err(DbError::from)?;
        let created_str = fmt_ts(now);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO webhooks (id, name, url, enabled, min_severity, event_types, secret, last_status, last_error, last_triggered, delivery_count, failure_count, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, NULL, 0, 0, ?8)",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![
            &webhook.id,
            &webhook.name,
            &webhook.url,
            i64::from(webhook.enabled),
            webhook.min_severity.as_str(),
            types_json,
            &webhook.secret,
            created_str,
        ])
        .map_err(DbError::from)?;

        Ok(webhook)
    }

    fn patch_webhook(&self, id: &str, patch: WebhookPatchInput) -> Result<Webhook, StoreError> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let select_sql = format!("SELECT {WEBHOOK_COLUMNS} FROM webhooks WHERE id = ?1");
        let mut wh: Webhook = tx
            .query_row(&select_sql, params![id], decode_webhook)
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| StoreError::NotFound("webhook not found".into()))?;

        if let Some(name) = patch.name {
            wh.name = name;
        }
        if let Some(url) = patch.url {
            wh.url = url;
        }
        if let Some(enabled) = patch.enabled {
            wh.enabled = enabled;
        }
        if let Some(min_severity) = patch.min_severity {
            wh.min_severity = min_severity;
        }
        if let Some(event_types) = patch.event_types {
            wh.event_types = event_types;
        }
        match patch.secret {
            NullablePatch::Absent => {}
            NullablePatch::Null => wh.secret = None,
            NullablePatch::Value(v) => wh.secret = Some(v),
        }

        let types_json = serde_json::to_string(&wh.event_types).map_err(DbError::from)?;
        tx.execute(
            "UPDATE webhooks
             SET name = ?1, url = ?2, enabled = ?3, min_severity = ?4, event_types = ?5, secret = ?6
             WHERE id = ?7",
            params![
                &wh.name,
                &wh.url,
                i64::from(wh.enabled),
                wh.min_severity.as_str(),
                types_json,
                &wh.secret,
                id,
            ],
        )
        .map_err(DbError::from)?;

        tx.commit().map_err(DbError::from)?;
        Ok(wh)
    }

    fn delete_webhook(&self, id: &str) -> Result<(), StoreError> {
        let conn = self.conn.lock();
        let deleted = conn
            .execute("DELETE FROM webhooks WHERE id = ?1", params![id])
            .map_err(DbError::from)?;
        if deleted == 0 {
            return Err(StoreError::NotFound("webhook not found".into()));
        }
        Ok(())
    }

    fn record_webhook_delivery(
        &self,
        id: &str,
        status_code: Option<u16>,
        error: Option<&str>,
        delivered_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let status_i64 = status_code.map(i64::from);
        let truncated_error: Option<String> = error.map(|e| e.chars().take(500).collect());
        let failed = i64::from(
            error.is_some() || status_code.is_none_or(|code| !(200..300).contains(&code)),
        );
        let ts_str = fmt_ts(delivered_at);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "UPDATE webhooks
                 SET last_status = ?1,
                     last_error = ?2,
                     last_triggered = ?3,
                     delivery_count = delivery_count + 1,
                     failure_count = failure_count + ?4
                 WHERE id = ?5",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![status_i64, truncated_error, ts_str, failed, id])
            .map_err(DbError::from)?;
        Ok(())
    }

    // ─── Audit Logs ──────────────────────────────────────────────────────

    fn append_audit_log(
        &self,
        actor: &str,
        action: &str,
        resource_type: &str,
        resource_id: &str,
        detail: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<AuditLogEntry, StoreError> {
        let entry = AuditLogEntry {
            id: format!("aud-{}", Uuid::new_v4().simple()),
            ts: now,
            actor: sanitize_actor(Some(actor)),
            action: action.to_string(),
            resource_type: resource_type.to_string(),
            resource_id: resource_id.to_string(),
            detail: detail.map(ToString::to_string),
        };
        let ts_str = fmt_ts(now);

        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO audit_logs (id, ts, actor, action, resource_type, resource_id, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(DbError::from)?;
        stmt.execute(params![
            &entry.id,
            ts_str,
            &entry.actor,
            &entry.action,
            &entry.resource_type,
            &entry.resource_id,
            &entry.detail,
        ])
        .map_err(DbError::from)?;
        Ok(entry)
    }

    fn list_audit_logs(&self, filter: &AuditLogFilter) -> Result<AuditLogsResponse, StoreError> {
        let mut clauses: Vec<&'static str> = Vec::new();
        let mut bind_values: Vec<SqlValue> = Vec::new();

        if let Some(ref resource_type) = filter.resource_type {
            clauses.push("resource_type = ?");
            bind_values.push(SqlValue::Text(resource_type.clone()));
        }
        if let Some(ref actor) = filter.actor {
            clauses.push("actor = ?");
            bind_values.push(SqlValue::Text(actor.clone()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let conn = self.conn.lock();
        let count_sql = format!("SELECT COUNT(*) FROM audit_logs {where_sql}");
        let total: i64 = conn
            .query_row(&count_sql, params_from_iter(bind_values.iter()), |r| {
                r.get(0)
            })
            .map_err(DbError::from)?;

        let mut page_params = bind_values;
        page_params.push(SqlValue::Integer(i64::from(filter.limit)));
        page_params.push(SqlValue::Integer(i64::from(filter.offset)));

        let select_sql = format!(
            "SELECT id, ts, actor, action, resource_type, resource_id, detail
             FROM audit_logs {where_sql}
             ORDER BY ts DESC, rowid DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&select_sql).map_err(DbError::from)?;
        let items = stmt
            .query_map(params_from_iter(page_params.iter()), decode_audit_log)
            .map_err(DbError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(DbError::from)?;

        Ok(AuditLogsResponse {
            total: total.max(0) as u64,
            limit: filter.limit,
            offset: filter.offset,
            items,
        })
    }

    // ─── Watchdog & Retention Maintenance ────────────────────────────────

    fn mark_stale_cameras(
        &self,
        now: DateTime<Utc>,
        degraded_after_secs: u64,
        offline_after_secs: u64,
    ) -> Result<Vec<CameraHealthTransition>, StoreError> {
        let degraded_ms = degraded_after_secs.min(i64::MAX as u64 / 1000) as i64 * 1000;
        let offline_ms = offline_after_secs.min(i64::MAX as u64 / 1000) as i64 * 1000;

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let candidates: Vec<(String, String, String)> = {
            let mut stmt = tx
                .prepare_cached(
                    "SELECT id, status, last_heartbeat
                     FROM cameras
                     WHERE status IN ('online', 'degraded') AND last_heartbeat IS NOT NULL
                     ORDER BY id ASC",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        let mut transitions = Vec::new();
        {
            let mut update_stmt = tx
                .prepare_cached("UPDATE cameras SET status = ?1 WHERE id = ?2")
                .map_err(DbError::from)?;
            for (id, status_raw, hb_raw) in candidates {
                let current_status =
                    CameraStatus::parse_str(&status_raw).unwrap_or(CameraStatus::Offline);
                if current_status == CameraStatus::Offline {
                    continue;
                }
                let hb = parse_ts(&hb_raw)?;
                let elapsed_ms = (now - hb).num_milliseconds();
                let next_status = if elapsed_ms >= offline_ms {
                    CameraStatus::Offline
                } else if elapsed_ms >= degraded_ms && current_status == CameraStatus::Online {
                    CameraStatus::Degraded
                } else {
                    current_status
                };

                if next_status != current_status {
                    update_stmt
                        .execute(params![next_status.as_str(), &id])
                        .map_err(DbError::from)?;
                    transitions.push(CameraHealthTransition {
                        camera_id: id,
                        from_status: current_status,
                        to_status: next_status,
                    });
                }
            }
        }

        tx.commit().map_err(DbError::from)?;
        Ok(transitions)
    }

    fn prune_old_data(
        &self,
        retention_days: u32,
        now: DateTime<Utc>,
    ) -> Result<PruneReport, StoreError> {
        if !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&retention_days) {
            return Err(StoreError::Internal(
                "retention_days must be between 1 and 3650".into(),
            ));
        }

        let cutoff_str = fmt_ts(now - Duration::days(i64::from(retention_days)));

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;

        let ended_tracks_deleted = tx
            .execute(
                "DELETE FROM tracks WHERE status = 'ended' AND last_seen < ?1",
                params![&cutoff_str],
            )
            .map_err(DbError::from)? as u64;

        let evidence_event_ids: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM security_events
                     WHERE timestamp < ?1 AND status IN ('resolved', 'dismissed')
                     ORDER BY id ASC",
                )
                .map_err(DbError::from)?;
            let rows = stmt
                .query_map(params![&cutoff_str], |r| r.get::<_, String>(0))
                .map_err(DbError::from)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::from)?;
            rows
        };

        let events_deleted = tx
            .execute(
                "DELETE FROM security_events
                 WHERE timestamp < ?1 AND status IN ('resolved', 'dismissed')",
                params![&cutoff_str],
            )
            .map_err(DbError::from)? as u64;

        let audit_logs_deleted = tx
            .execute(
                "DELETE FROM audit_logs WHERE ts < ?1",
                params![&cutoff_str],
            )
            .map_err(DbError::from)? as u64;

        tx.commit().map_err(DbError::from)?;

        Ok(PruneReport {
            ended_tracks_deleted,
            events_deleted,
            audit_logs_deleted,
            evidence_event_ids,
        })
    }
}

fn decode_related_summary(row: &Row<'_>) -> rusqlite::Result<RelatedEventSummary> {
    let sev_raw: String = row.get("severity")?;
    let ts_raw: String = row.get("timestamp")?;
    let timestamp = parse_ts(&ts_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(RelatedEventSummary {
        id: row.get("id")?,
        event_type: row.get("type")?,
        severity: Severity::parse_str(&sev_raw).unwrap_or(Severity::Info),
        timestamp,
        summary: row.get("summary")?,
    })
}
