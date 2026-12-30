use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use parking_lot::RwLock;
use uuid::Uuid;

use crate::auth::sanitize_actor;
use crate::error::StoreError;
use crate::types::{
    ActiveModelSummary, AuditLogEntry, AuditLogFilter, AuditLogsResponse, BBox, Camera,
    CameraCreateInput, CameraDetailResponse, CameraHealthTransition, CameraPatchInput,
    CameraStatus, CameraTelemetry, DashboardCameras, DashboardData, DashboardEvents,
    DashboardTracks, EventCameraSummary, EventDetailResponse, EventFilter, EventPatchInput,
    EventStatus, EventStatusFilter, EventsResponse, HourlyBucket, IngestCameraRegisterInput,
    LogLevel, ModelCreateInput, ModelStatus, ModelTier, ModelVersion, NullablePatch, Orientation,
    PruneReport, RelatedEventSummary, Rule, RuleAction, RuleCreateInput, RulePatchInput,
    SecurityEvent, Severity, SeverityCounts, SystemLog, Track, TrackDetailResponse, TrackFilter,
    TrackStatus, TracksResponse, TrailPoint, Webhook, WebhookCreateInput, WebhookPatchInput,
    ZonePolygon,
};
use crate::validation::{MAX_RETENTION_DAYS, MIN_RETENTION_DAYS};

/// Input for inserting a newly created track into storage.
#[derive(Debug, Clone)]
pub struct NewTrack {
    pub id: String,
    pub camera_id: String,
    pub track_num: i64,
    pub object_type: String,
    pub confidence: f64,
    pub frames_confirmed: u32,
    pub status: TrackStatus,
    pub current_zone: Option<String>,
    pub bbox: BBox,
    pub trail: Vec<TrailPoint>,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
}

/// Mutable fields updated on an active track after each ingested frame.
#[derive(Debug, Clone)]
pub struct TrackUpdate {
    pub db_id: String,
    pub confidence: f64,
    pub frames_confirmed: u32,
    pub bbox: BBox,
    pub trail: Vec<TrailPoint>,
    pub current_zone: Option<String>,
    pub status: TrackStatus,
    pub last_seen: DateTime<Utc>,
}

/// Minimal persistence boundary required by [`crate::engine::ObservationAccumulator`]
/// and [`crate::engine::IngestCoordinator`].
///
/// Keeping this trait synchronous and narrow makes the temporal verification and rule engine
/// 100% unit-testable without a database or async runtime.
pub trait EngineStore: Send + Sync {
    fn camera_exists(&self, camera_id: &str) -> Result<bool, StoreError>;
    fn get_camera_zones(&self, camera_id: &str) -> Result<Vec<ZonePolygon>, StoreError>;
    fn list_enabled_rules(&self) -> Result<Vec<Rule>, StoreError>;
    fn create_track(&self, track: NewTrack) -> Result<Track, StoreError>;
    fn update_track(&self, update: TrackUpdate) -> Result<(), StoreError>;

    /// Flushes a batch of active track updates in a single storage operation/transaction.
    ///
    /// Default implementation loops over [`EngineStore::update_track`] for backward compatibility;
    /// production stores (such as SQLite and `InMemoryStore`) should override for single-lock /
    /// single-transaction efficiency.
    fn batch_update_tracks(&self, updates: &[TrackUpdate]) -> Result<(), StoreError> {
        for update in updates {
            self.update_track(update.clone())?;
        }
        Ok(())
    }

    fn end_track(
        &self,
        db_id: &str,
        confidence: f64,
        frames_confirmed: u32,
        last_seen: DateTime<Utc>,
    ) -> Result<(), StoreError>;
    fn end_camera_active_tracks(&self, camera_id: &str) -> Result<u64, StoreError>;
    fn create_event(&self, event: SecurityEvent) -> Result<SecurityEvent, StoreError>;
    fn record_rule_hit(&self, rule_id: &str, triggered_at: DateTime<Utc>) -> Result<(), StoreError>;
    fn touch_camera_heartbeat(
        &self,
        camera_id: &str,
        captured_at: DateTime<Utc>,
    ) -> Result<(), StoreError>;

    /// Updates live per-camera vision pipeline telemetry (`inferenceMs`, `fps`, `framesDropped`).
    fn update_camera_metrics(
        &self,
        camera_id: &str,
        metrics: &CameraTelemetry,
    ) -> Result<(), StoreError> {
        let _ = (camera_id, metrics);
        Ok(())
    }
}

/// Complete persistence contract implemented by `crates/soc-db` (`SqliteStore`)
/// and consumed by `crates/soc-server`.
pub trait SocStore: EngineStore + Send + Sync {
    // ─── Cameras ─────────────────────────────────────────────────────────
    fn list_cameras(&self) -> Result<Vec<Camera>, StoreError>;
    fn get_camera(&self, id: &str) -> Result<Option<Camera>, StoreError>;
    fn get_camera_detail(&self, id: &str) -> Result<Option<CameraDetailResponse>, StoreError>;
    fn create_camera(
        &self,
        input: CameraCreateInput,
        now: DateTime<Utc>,
    ) -> Result<Camera, StoreError>;
    fn upsert_ingest_camera(
        &self,
        input: IngestCameraRegisterInput,
        now: DateTime<Utc>,
    ) -> Result<Camera, StoreError>;
    fn patch_camera(&self, id: &str, patch: CameraPatchInput) -> Result<Camera, StoreError>;
    fn delete_camera(&self, id: &str) -> Result<(), StoreError>;
    fn update_camera_snapshot(&self, id: &str, snapshot_url: &str) -> Result<(), StoreError>;

    // ─── Tracks ──────────────────────────────────────────────────────────
    fn list_tracks(&self, filter: &TrackFilter) -> Result<TracksResponse, StoreError>;
    fn get_track(&self, id: &str) -> Result<Option<Track>, StoreError>;
    fn get_track_detail(&self, id: &str) -> Result<Option<TrackDetailResponse>, StoreError>;

    // ─── Events ──────────────────────────────────────────────────────────
    fn list_events(&self, filter: &EventFilter) -> Result<EventsResponse, StoreError>;
    fn get_event(&self, id: &str) -> Result<Option<SecurityEvent>, StoreError>;
    fn get_event_detail(&self, id: &str) -> Result<Option<EventDetailResponse>, StoreError>;
    fn patch_event(
        &self,
        id: &str,
        patch: EventPatchInput,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<SecurityEvent, StoreError>;
    fn attach_event_snapshot(
        &self,
        event_id: &str,
        snapshot_url: &str,
    ) -> Result<SecurityEvent, StoreError>;

    // ─── Rules ───────────────────────────────────────────────────────────
    fn list_rules(&self) -> Result<Vec<Rule>, StoreError>;
    fn create_rule(&self, input: RuleCreateInput, now: DateTime<Utc>) -> Result<Rule, StoreError>;
    fn patch_rule(&self, id: &str, patch: RulePatchInput) -> Result<Rule, StoreError>;
    fn delete_rule(&self, id: &str) -> Result<(), StoreError>;

    // ─── Models ──────────────────────────────────────────────────────────
    fn list_models(&self) -> Result<Vec<ModelVersion>, StoreError>;
    fn create_model(
        &self,
        input: ModelCreateInput,
        now: DateTime<Utc>,
    ) -> Result<ModelVersion, StoreError>;
    fn patch_model_status(
        &self,
        id: &str,
        status: ModelStatus,
    ) -> Result<ModelVersion, StoreError>;

    // ─── System Logs & Dashboard ─────────────────────────────────────────
    fn append_log(
        &self,
        level: LogLevel,
        component: &str,
        message: &str,
        now: DateTime<Utc>,
    ) -> Result<SystemLog, StoreError>;
    fn list_recent_logs(&self, limit: u32) -> Result<Vec<SystemLog>, StoreError>;
    fn get_dashboard(&self, now: DateTime<Utc>) -> Result<DashboardData, StoreError>;

    // ─── Outbound Alert Webhooks ─────────────────────────────────────────
    fn list_webhooks(&self) -> Result<Vec<Webhook>, StoreError> {
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn get_webhook(&self, id: &str) -> Result<Option<Webhook>, StoreError> {
        let _ = id;
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn create_webhook(
        &self,
        input: WebhookCreateInput,
        now: DateTime<Utc>,
    ) -> Result<Webhook, StoreError> {
        let _ = (input, now);
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn patch_webhook(&self, id: &str, patch: WebhookPatchInput) -> Result<Webhook, StoreError> {
        let _ = (id, patch);
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn delete_webhook(&self, id: &str) -> Result<(), StoreError> {
        let _ = id;
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn record_webhook_delivery(
        &self,
        id: &str,
        status_code: Option<u16>,
        error: Option<&str>,
        delivered_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let _ = (id, status_code, error, delivered_at);
        Err(StoreError::Internal("unimplemented".into()))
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
        let _ = (actor, action, resource_type, resource_id, detail, now);
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn list_audit_logs(&self, filter: &AuditLogFilter) -> Result<AuditLogsResponse, StoreError> {
        let _ = filter;
        Err(StoreError::Internal("unimplemented".into()))
    }

    // ─── Watchdog & Retention Maintenance ────────────────────────────────
    fn mark_stale_cameras(
        &self,
        now: DateTime<Utc>,
        degraded_after_secs: u64,
        offline_after_secs: u64,
    ) -> Result<Vec<CameraHealthTransition>, StoreError> {
        let _ = (now, degraded_after_secs, offline_after_secs);
        Err(StoreError::Internal("unimplemented".into()))
    }
    fn prune_old_data(
        &self,
        retention_days: u32,
        now: DateTime<Utc>,
    ) -> Result<PruneReport, StoreError> {
        let _ = (retention_days, now);
        Err(StoreError::Internal("unimplemented".into()))
    }
}

/// Truncates a UTC timestamp down to the start of its UTC hour (`YYYY-MM-DDTHH:00:00Z`).
pub fn truncate_to_utc_hour(dt: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(dt.year(), dt.month(), dt.day(), dt.hour(), 0, 0)
        .single()
        .unwrap_or(dt)
}

/// Pre-aggregated 24-hour event statistics accepted by [`build_dashboard_from_stats`].
///
/// Enables SQLite (`soc-db`) to compute 24-hour totals, UTC hourly histograms, severity counts,
/// and status breakdowns directly in SQL without hydrating full `SecurityEvent` rows and JSON
/// evidence blobs into Rust memory.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashboardEventStats {
    pub last24h: u64,
    pub today: u64,
    pub severity24h: SeverityCounts,
    pub status_breakdown: BTreeMap<String, u64>,
    /// Optional pre-computed average confidence (`0.0..=1.0`). When `None`, derived from
    /// `recent_events` identically to [`build_dashboard_data`].
    pub avg_confidence: Option<f64>,
    /// Sparse or dense hourly counts keyed by UTC hour start (`YYYY-MM-DDTHH:00:00Z`).
    /// Missing slots within the 24-hour window ending at `now`'s UTC hour are zero-filled.
    pub hourly_buckets: BTreeMap<DateTime<Utc>, HourlyBucket>,
}

impl DashboardEventStats {
    /// Accumulates `count` events for `severity` into the UTC hour bucket containing `hour`.
    pub fn add_hourly_count(&mut self, hour: DateTime<Utc>, severity: Severity, count: u64) {
        let slot = truncate_to_utc_hour(hour);
        let bucket = self
            .hourly_buckets
            .entry(slot)
            .or_insert_with(|| HourlyBucket {
                hour: slot,
                count: 0,
                critical: 0,
                high: 0,
                suspicious: 0,
                info: 0,
            });
        bucket.count += count;
        match severity {
            Severity::Critical => bucket.critical += count,
            Severity::High => bucket.high += count,
            Severity::Suspicious => bucket.suspicious += count,
            Severity::Info => bucket.info += count,
        }
    }

    /// Computes exact [`DashboardEventStats`] in a single O(N) pass over 24-hour event rows.
    pub fn from_events(events_24h: &[SecurityEvent], now: DateTime<Utc>) -> Self {
        let today_start = Utc
            .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
            .single()
            .unwrap_or(now);
        let current_hour = truncate_to_utc_hour(now);
        let window_start = current_hour - Duration::hours(23);
        let window_end = current_hour + Duration::hours(1);

        let mut stats = Self {
            last24h: events_24h.len() as u64,
            ..Self::default()
        };

        for evt in events_24h {
            if evt.timestamp >= today_start {
                stats.today += 1;
            }
            match evt.severity {
                Severity::Critical => stats.severity24h.critical += 1,
                Severity::High => stats.severity24h.high += 1,
                Severity::Suspicious => stats.severity24h.suspicious += 1,
                Severity::Info => stats.severity24h.info += 1,
            }
            *stats
                .status_breakdown
                .entry(evt.status.as_str().to_string())
                .or_insert(0) += 1;

            if evt.timestamp >= window_start && evt.timestamp < window_end {
                stats.add_hourly_count(evt.timestamp, evt.severity, 1);
            }
        }

        stats
    }
}

/// Builds [`DashboardData`] from pre-aggregated [`DashboardEventStats`], guaranteeing identical
/// UTC 24-hour histogram buckets, canonical 5-status breakdown keys, rounded `avgConfidence`,
/// and camera counts to [`build_dashboard_data`].
#[allow(clippy::too_many_arguments)]
pub fn build_dashboard_from_stats(
    cameras: Vec<Camera>,
    active_tracks_count: u64,
    active_tracks: Vec<Track>,
    stats: DashboardEventStats,
    open_by_severity: BTreeMap<String, u64>,
    recent_events: Vec<SecurityEvent>,
    open_high_priority: Vec<SecurityEvent>,
    system_logs: Vec<SystemLog>,
    active_model: Option<ActiveModelSummary>,
    now: DateTime<Utc>,
) -> DashboardData {
    let current_hour = truncate_to_utc_hour(now);

    let mut hourly = Vec::with_capacity(24);
    for i in (0..24).rev() {
        let slot_start = current_hour - Duration::hours(i);
        let bucket = match stats.hourly_buckets.get(&slot_start) {
            Some(b) => HourlyBucket {
                hour: slot_start,
                count: b.count,
                critical: b.critical,
                high: b.high,
                suspicious: b.suspicious,
                info: b.info,
            },
            None => HourlyBucket {
                hour: slot_start,
                count: 0,
                critical: 0,
                high: 0,
                suspicious: 0,
                info: 0,
            },
        };
        hourly.push(bucket);
    }

    let mut status_breakdown = BTreeMap::from([
        ("acknowledged".to_string(), 0u64),
        ("dismissed".to_string(), 0u64),
        ("escalated".to_string(), 0u64),
        ("open".to_string(), 0u64),
        ("resolved".to_string(), 0u64),
    ]);
    for (k, v) in stats.status_breakdown {
        if let Some(slot) = status_breakdown.get_mut(&k) {
            *slot = v;
        }
    }

    let avg_confidence = match stats.avg_confidence {
        Some(avg) if avg.is_finite() => (avg * 1000.0).round() / 1000.0,
        _ => {
            if recent_events.is_empty() {
                0.0
            } else {
                let sum: f64 = recent_events.iter().map(|e| e.confidence).sum();
                ((sum / recent_events.len() as f64) * 1000.0).round() / 1000.0
            }
        }
    };

    let mut online = 0u64;
    let mut degraded = 0u64;
    let mut offline = 0u64;
    for cam in &cameras {
        match cam.status {
            CameraStatus::Online => online += 1,
            CameraStatus::Degraded => degraded += 1,
            CameraStatus::Offline => offline += 1,
        }
    }

    DashboardData {
        cameras: DashboardCameras {
            total: cameras.len() as u64,
            online,
            degraded,
            offline,
            list: cameras.iter().map(Camera::summary).collect(),
        },
        tracks: DashboardTracks {
            active: active_tracks_count,
            list: active_tracks,
        },
        events: DashboardEvents {
            last24h: stats.last24h,
            today: stats.today,
            open_by_severity,
            severity24h: stats.severity24h,
            status_breakdown,
            avg_confidence,
            hourly,
            recent: recent_events,
            open_high_priority,
        },
        system_logs,
        active_model,
        server_time: now,
    }
}

/// Shared aggregation helper so SQLite and in-memory stores produce identical [`DashboardData`]
/// (including UTC hourly histogram buckets, today's UTC count, severity counts, and status breakdown).
#[allow(clippy::too_many_arguments)]
pub fn build_dashboard_data(
    cameras: Vec<Camera>,
    active_tracks_count: u64,
    active_tracks: Vec<Track>,
    events_24h: Vec<SecurityEvent>,
    open_by_severity: BTreeMap<String, u64>,
    recent_events: Vec<SecurityEvent>,
    open_high_priority: Vec<SecurityEvent>,
    system_logs: Vec<SystemLog>,
    active_model: Option<ActiveModelSummary>,
    now: DateTime<Utc>,
) -> DashboardData {
    let stats = DashboardEventStats::from_events(&events_24h, now);
    build_dashboard_from_stats(
        cameras,
        active_tracks_count,
        active_tracks,
        stats,
        open_by_severity,
        recent_events,
        open_high_priority,
        system_logs,
        active_model,
        now,
    )
}

// ─── Reference In-Memory Store (for unit tests & handler testing) ────────────

#[derive(Default)]
struct MemState {
    cameras: HashMap<String, Camera>,
    tracks: HashMap<String, Track>,
    events: HashMap<String, SecurityEvent>,
    rules: HashMap<String, Rule>,
    models: HashMap<String, ModelVersion>,
    logs: Vec<SystemLog>,
    webhooks: HashMap<String, Webhook>,
    audit_logs: Vec<AuditLogEntry>,
}

/// Thread-safe in-memory implementation of [`SocStore`] and [`EngineStore`].
///
/// Intended for unit tests and contract verification. Contains ZERO seeded or demo records.
#[derive(Default)]
pub struct InMemoryStore {
    state: RwLock<MemState>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl EngineStore for InMemoryStore {
    fn camera_exists(&self, camera_id: &str) -> Result<bool, StoreError> {
        Ok(self.state.read().cameras.contains_key(camera_id))
    }

    fn get_camera_zones(&self, camera_id: &str) -> Result<Vec<ZonePolygon>, StoreError> {
        Ok(self
            .state
            .read()
            .cameras
            .get(camera_id)
            .map(|c| c.zones.clone())
            .unwrap_or_default())
    }

    fn list_enabled_rules(&self) -> Result<Vec<Rule>, StoreError> {
        let mut rules: Vec<Rule> = self
            .state
            .read()
            .rules
            .values()
            .filter(|r| r.enabled)
            .cloned()
            .collect();
        rules.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.name.cmp(&b.name)));
        Ok(rules)
    }

    fn create_track(&self, track: NewTrack) -> Result<Track, StoreError> {
        let row = Track {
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
        };
        self.state.write().tracks.insert(row.id.clone(), row.clone());
        Ok(row)
    }

    fn update_track(&self, update: TrackUpdate) -> Result<(), StoreError> {
        if let Some(track) = self.state.write().tracks.get_mut(&update.db_id) {
            track.confidence = update.confidence;
            track.frames_confirmed = update.frames_confirmed;
            track.bbox = update.bbox;
            track.trail = update.trail;
            track.current_zone = update.current_zone;
            track.status = update.status;
            track.last_seen = update.last_seen;
        }
        Ok(())
    }

    fn batch_update_tracks(&self, updates: &[TrackUpdate]) -> Result<(), StoreError> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut guard = self.state.write();
        for update in updates {
            if let Some(track) = guard.tracks.get_mut(&update.db_id) {
                track.confidence = update.confidence;
                track.frames_confirmed = update.frames_confirmed;
                track.bbox = update.bbox;
                track.trail = update.trail.clone();
                track.current_zone = update.current_zone.clone();
                track.status = update.status;
                track.last_seen = update.last_seen;
            }
        }
        Ok(())
    }

    fn end_track(
        &self,
        db_id: &str,
        confidence: f64,
        frames_confirmed: u32,
        last_seen: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        if let Some(track) = self.state.write().tracks.get_mut(db_id) {
            track.status = TrackStatus::Ended;
            track.confidence = confidence;
            track.frames_confirmed = frames_confirmed;
            track.last_seen = last_seen;
        }
        Ok(())
    }

    fn end_camera_active_tracks(&self, camera_id: &str) -> Result<u64, StoreError> {
        let mut count = 0u64;
        for track in self.state.write().tracks.values_mut() {
            if track.camera_id == camera_id
                && matches!(track.status, TrackStatus::Active | TrackStatus::Escalated)
            {
                track.status = TrackStatus::Ended;
                count += 1;
            }
        }
        Ok(count)
    }

    fn create_event(&self, event: SecurityEvent) -> Result<SecurityEvent, StoreError> {
        self.state
            .write()
            .events
            .insert(event.id.clone(), event.clone());
        Ok(event)
    }

    fn record_rule_hit(&self, rule_id: &str, triggered_at: DateTime<Utc>) -> Result<(), StoreError> {
        if let Some(rule) = self.state.write().rules.get_mut(rule_id) {
            rule.hits += 1;
            rule.last_triggered = Some(triggered_at);
        }
        Ok(())
    }

    fn touch_camera_heartbeat(
        &self,
        camera_id: &str,
        captured_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        if let Some(cam) = self.state.write().cameras.get_mut(camera_id) {
            cam.last_heartbeat = Some(captured_at);
            cam.status = CameraStatus::Online;
        }
        Ok(())
    }

    fn update_camera_metrics(
        &self,
        camera_id: &str,
        metrics: &CameraTelemetry,
    ) -> Result<(), StoreError> {
        if let Some(cam) = self.state.write().cameras.get_mut(camera_id) {
            cam.telemetry = Some(*metrics);
        }
        Ok(())
    }
}

impl SocStore for InMemoryStore {
    fn list_cameras(&self) -> Result<Vec<Camera>, StoreError> {
        let mut cams: Vec<Camera> = self.state.read().cameras.values().cloned().collect();
        cams.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(cams)
    }

    fn get_camera(&self, id: &str) -> Result<Option<Camera>, StoreError> {
        Ok(self.state.read().cameras.get(id).cloned())
    }

    fn get_camera_detail(&self, id: &str) -> Result<Option<CameraDetailResponse>, StoreError> {
        let guard = self.state.read();
        let Some(cam) = guard.cameras.get(id).cloned() else {
            return Ok(None);
        };
        let mut active_tracks: Vec<Track> = guard
            .tracks
            .values()
            .filter(|t| {
                t.camera_id == id && matches!(t.status, TrackStatus::Active | TrackStatus::Escalated)
            })
            .cloned()
            .collect();
        active_tracks.sort_by_key(|a| std::cmp::Reverse(a.last_seen));
        active_tracks.truncate(200);

        let mut recent_events: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| e.camera_id == id)
            .cloned()
            .collect();
        recent_events.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        recent_events.truncate(10);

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
        let mut guard = self.state.write();
        let id = input.id.to_ascii_uppercase();
        if guard.cameras.contains_key(&id) {
            return Err(StoreError::Conflict("camera id already exists".into()));
        }
        let has_history = guard.events.values().any(|e| e.camera_id == id)
            || guard.tracks.values().any(|t| t.camera_id == id);
        if has_history {
            return Err(StoreError::Conflict(
                "camera id is reserved by historical evidence".into(),
            ));
        }

        let cam = Camera {
            id: id.clone(),
            name: input.name,
            location: input.location.unwrap_or_else(|| "Unassigned".into()),
            stream_url: input
                .stream_url
                .unwrap_or_else(|| format!("rtsp://localhost:8554/{}", id.to_ascii_lowercase())),
            resolution: input.resolution.unwrap_or_else(|| "1920x1080".into()),
            fps: input.fps.unwrap_or(25),
            orientation: input.orientation.unwrap_or(Orientation::FixedDome),
            status: CameraStatus::Offline,
            model_tier: input.model_tier.unwrap_or(ModelTier::Yolo26nEdge),
            zones: input.zones.unwrap_or_default(),
            calibration: input.calibration.unwrap_or_default(),
            edge_device: input.edge_device,
            snapshot: input.snapshot,
            last_heartbeat: None,
            telemetry: None,
            created_at: now,
        };
        guard.cameras.insert(id, cam.clone());
        Ok(cam)
    }

    fn upsert_ingest_camera(
        &self,
        input: IngestCameraRegisterInput,
        now: DateTime<Utc>,
    ) -> Result<Camera, StoreError> {
        let mut guard = self.state.write();
        let id = input.camera_id.to_ascii_uppercase();
        if let Some(cam) = guard.cameras.get_mut(&id) {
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
            return Ok(cam.clone());
        }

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
            calibration: serde_json::Map::new(),
            edge_device: None,
            snapshot: None,
            last_heartbeat: None,
            telemetry: None,
            created_at: now,
        };
        guard.cameras.insert(id, cam.clone());
        Ok(cam)
    }

    fn patch_camera(&self, id: &str, patch: CameraPatchInput) -> Result<Camera, StoreError> {
        let mut guard = self.state.write();
        let cam = guard
            .cameras
            .get_mut(id)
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
        Ok(cam.clone())
    }

    fn delete_camera(&self, id: &str) -> Result<(), StoreError> {
        let mut guard = self.state.write();
        if guard.cameras.remove(id).is_none() {
            return Err(StoreError::NotFound("camera not found".into()));
        }
        for track in guard.tracks.values_mut() {
            if track.camera_id == id
                && matches!(track.status, TrackStatus::Active | TrackStatus::Escalated)
            {
                track.status = TrackStatus::Ended;
            }
        }
        Ok(())
    }

    fn update_camera_snapshot(&self, id: &str, snapshot_url: &str) -> Result<(), StoreError> {
        let mut guard = self.state.write();
        let cam = guard
            .cameras
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound("camera not found".into()))?;
        cam.snapshot = Some(snapshot_url.to_string());
        Ok(())
    }

    fn list_tracks(&self, filter: &TrackFilter) -> Result<TracksResponse, StoreError> {
        let guard = self.state.read();
        let mut items: Vec<Track> = guard
            .tracks
            .values()
            .filter(|t| {
                filter.status.is_none_or(|s| t.status == s)
                    && filter
                        .camera_id
                        .as_deref()
                        .is_none_or(|cid| t.camera_id == cid)
                    && filter
                        .object_type
                        .as_deref()
                        .is_none_or(|ot| t.object_type == ot)
            })
            .cloned()
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.last_seen));
        let total = items.len() as u64;
        let offset = filter.offset as usize;
        let limit = filter.limit as usize;
        let page = items.into_iter().skip(offset).take(limit).collect();
        Ok(TracksResponse { total, items: page })
    }

    fn get_track(&self, id: &str) -> Result<Option<Track>, StoreError> {
        Ok(self.state.read().tracks.get(id).cloned())
    }

    fn get_track_detail(&self, id: &str) -> Result<Option<TrackDetailResponse>, StoreError> {
        let guard = self.state.read();
        let Some(track) = guard.tracks.get(id).cloned() else {
            return Ok(None);
        };
        let min_ts = track.first_seen - Duration::seconds(60);
        let max_ts = if track.status == TrackStatus::Ended {
            Some(track.last_seen + Duration::seconds(60))
        } else {
            None
        };
        let mut related: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| {
                e.camera_id == track.camera_id
                    && e.timestamp >= min_ts
                    && max_ts.is_none_or(|hi| e.timestamp <= hi)
            })
            .cloned()
            .collect();
        related.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        related.truncate(8);

        Ok(Some(TrackDetailResponse {
            track,
            related_events: related
                .into_iter()
                .map(|e| RelatedEventSummary {
                    id: e.id,
                    event_type: e.event_type,
                    severity: e.severity,
                    timestamp: e.timestamp,
                    summary: e.summary,
                })
                .collect(),
        }))
    }

    fn list_events(&self, filter: &EventFilter) -> Result<EventsResponse, StoreError> {
        let guard = self.state.read();
        let mut status_counts: BTreeMap<String, u64> = BTreeMap::new();
        for evt in guard.events.values() {
            *status_counts
                .entry(evt.status.as_str().to_string())
                .or_insert(0) += 1;
        }

        let q_lower = filter.q.as_deref().map(|q| {
            q.chars()
                .take(200)
                .collect::<String>()
                .to_ascii_lowercase()
        });

        let mut items: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| {
                filter.severity.is_none_or(|s| e.severity == s)
                    && match filter.status {
                        None => true,
                        Some(EventStatusFilter::Actionable) => {
                            matches!(e.status, EventStatus::Open | EventStatus::Escalated)
                        }
                        Some(EventStatusFilter::Exact(st)) => e.status == st,
                    }
                    && filter
                        .camera_id
                        .as_deref()
                        .is_none_or(|cid| e.camera_id == cid)
                    && filter
                        .event_type
                        .as_deref()
                        .is_none_or(|et| e.event_type == et)
                    && q_lower
                        .as_deref()
                        .is_none_or(|q| e.summary.to_ascii_lowercase().contains(q))
            })
            .cloned()
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        let total = items.len() as u64;
        let page = items
            .into_iter()
            .skip(filter.offset as usize)
            .take(filter.limit as usize)
            .collect();

        Ok(EventsResponse {
            total,
            limit: filter.limit,
            offset: filter.offset,
            status_counts,
            items: page,
        })
    }

    fn get_event(&self, id: &str) -> Result<Option<SecurityEvent>, StoreError> {
        Ok(self.state.read().events.get(id).cloned())
    }

    fn get_event_detail(&self, id: &str) -> Result<Option<EventDetailResponse>, StoreError> {
        let guard = self.state.read();
        let Some(evt) = guard.events.get(id).cloned() else {
            return Ok(None);
        };
        let camera = guard.cameras.get(&evt.camera_id).map(|c| EventCameraSummary {
            id: c.id.clone(),
            name: c.name.clone(),
            location: c.location.clone(),
            snapshot: c.snapshot.clone(),
            zones: c.zones.clone(),
        });
        let mut related: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| e.camera_id == evt.camera_id && e.id != evt.id)
            .cloned()
            .collect();
        related.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        related.truncate(6);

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
        let mut guard = self.state.write();
        let evt = guard
            .events
            .get_mut(id)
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
        Ok(evt.clone())
    }

    fn attach_event_snapshot(
        &self,
        event_id: &str,
        snapshot_url: &str,
    ) -> Result<SecurityEvent, StoreError> {
        let mut guard = self.state.write();
        let evt = guard
            .events
            .get_mut(event_id)
            .ok_or_else(|| StoreError::NotFound("event not found".into()))?;
        evt.evidence.snapshot = Some(snapshot_url.to_string());
        if !evt.evidence.artifacts.iter().any(|a| a == snapshot_url) {
            evt.evidence.artifacts.push(snapshot_url.to_string());
        }
        Ok(evt.clone())
    }

    fn list_rules(&self) -> Result<Vec<Rule>, StoreError> {
        let mut rules: Vec<Rule> = self.state.read().rules.values().cloned().collect();
        rules.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.name.cmp(&b.name)));
        Ok(rules)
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
        self.state
            .write()
            .rules
            .insert(rule.id.clone(), rule.clone());
        Ok(rule)
    }

    fn patch_rule(&self, id: &str, patch: RulePatchInput) -> Result<Rule, StoreError> {
        let mut guard = self.state.write();
        let rule = guard
            .rules
            .get_mut(id)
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
        Ok(rule.clone())
    }

    fn delete_rule(&self, id: &str) -> Result<(), StoreError> {
        if self.state.write().rules.remove(id).is_none() {
            return Err(StoreError::NotFound("rule not found".into()));
        }
        Ok(())
    }

    fn list_models(&self) -> Result<Vec<ModelVersion>, StoreError> {
        let mut models: Vec<ModelVersion> = self.state.read().models.values().cloned().collect();
        models.sort_by(|a, b| {
            b.trained_at
                .cmp(&a.trained_at)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        Ok(models)
    }

    fn create_model(
        &self,
        input: ModelCreateInput,
        now: DateTime<Utc>,
    ) -> Result<ModelVersion, StoreError> {
        let mut guard = self.state.write();
        if guard.models.contains_key(&input.id) {
            return Err(StoreError::Conflict("model id already exists".into()));
        }
        let status = input.status.unwrap_or(ModelStatus::Shadow);
        if status == ModelStatus::Active {
            for existing in guard.models.values_mut() {
                if existing.status == ModelStatus::Active {
                    existing.status = ModelStatus::Archived;
                }
            }
        }
        let model = ModelVersion {
            id: input.id.clone(),
            variant: input.variant,
            tier: input.tier,
            formats: input.formats.unwrap_or_else(|| vec!["onnx".into()]),
            status,
            metrics: input.metrics.unwrap_or_default(),
            trained_at: input.trained_at,
            dataset_size: input.dataset_size,
            notes: input.notes,
            created_at: now,
        };
        guard.models.insert(model.id.clone(), model.clone());
        Ok(model)
    }

    fn patch_model_status(
        &self,
        id: &str,
        status: ModelStatus,
    ) -> Result<ModelVersion, StoreError> {
        let mut guard = self.state.write();
        if !guard.models.contains_key(id) {
            return Err(StoreError::NotFound("model not found".into()));
        }
        if status == ModelStatus::Active {
            for existing in guard.models.values_mut() {
                if existing.id != id && existing.status == ModelStatus::Active {
                    existing.status = ModelStatus::Archived;
                }
            }
        }
        let model = guard.models.get_mut(id).unwrap();
        model.status = status;
        Ok(model.clone())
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
        self.state.write().logs.push(entry.clone());
        Ok(entry)
    }

    fn list_recent_logs(&self, limit: u32) -> Result<Vec<SystemLog>, StoreError> {
        let mut logs = self.state.read().logs.clone();
        logs.sort_by_key(|a| std::cmp::Reverse(a.ts));
        logs.truncate(limit as usize);
        Ok(logs)
    }

    fn get_dashboard(&self, now: DateTime<Utc>) -> Result<DashboardData, StoreError> {
        let guard = self.state.read();
        let day_ago = now - Duration::hours(24);

        let mut cameras: Vec<Camera> = guard.cameras.values().cloned().collect();
        cameras.sort_by(|a, b| a.id.cmp(&b.id));

        let mut all_active_tracks: Vec<Track> = guard
            .tracks
            .values()
            .filter(|t| matches!(t.status, TrackStatus::Active | TrackStatus::Escalated))
            .cloned()
            .collect();
        let active_tracks_count = all_active_tracks.len() as u64;
        all_active_tracks.sort_by_key(|a| std::cmp::Reverse(a.last_seen));
        all_active_tracks.truncate(30);

        let mut events_24h: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| e.timestamp >= day_ago)
            .cloned()
            .collect();
        events_24h.sort_by_key(|a| a.timestamp);

        let mut open_by_severity: BTreeMap<String, u64> = BTreeMap::new();
        for evt in guard.events.values().filter(|e| e.status == EventStatus::Open) {
            *open_by_severity
                .entry(evt.severity.as_str().to_string())
                .or_insert(0) += 1;
        }

        let mut recent_events: Vec<SecurityEvent> = guard.events.values().cloned().collect();
        recent_events.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        recent_events.truncate(14);

        let mut open_critical: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| e.status == EventStatus::Open && e.severity == Severity::Critical)
            .cloned()
            .collect();
        open_critical.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        open_critical.truncate(5);

        let mut open_high: Vec<SecurityEvent> = guard
            .events
            .values()
            .filter(|e| e.status == EventStatus::Open && e.severity == Severity::High)
            .cloned()
            .collect();
        open_high.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        open_high.truncate(5);

        let mut open_high_priority = open_critical;
        open_high_priority.extend(open_high);

        let mut logs = guard.logs.clone();
        logs.sort_by_key(|a| std::cmp::Reverse(a.ts));
        logs.truncate(18);

        let active_model = guard
            .models
            .values()
            .find(|m| m.status == ModelStatus::Active)
            .map(|m| ActiveModelSummary {
                id: m.id.clone(),
                variant: m.variant.clone(),
                tier: m.tier.clone(),
            });

        Ok(build_dashboard_data(
            cameras,
            active_tracks_count,
            all_active_tracks,
            events_24h,
            open_by_severity,
            recent_events,
            open_high_priority,
            logs,
            active_model,
            now,
        ))
    }

    fn list_webhooks(&self) -> Result<Vec<Webhook>, StoreError> {
        let mut webhooks: Vec<Webhook> = self.state.read().webhooks.values().cloned().collect();
        webhooks.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(webhooks)
    }

    fn get_webhook(&self, id: &str) -> Result<Option<Webhook>, StoreError> {
        Ok(self.state.read().webhooks.get(id).cloned())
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
        self.state
            .write()
            .webhooks
            .insert(webhook.id.clone(), webhook.clone());
        Ok(webhook)
    }

    fn patch_webhook(&self, id: &str, patch: WebhookPatchInput) -> Result<Webhook, StoreError> {
        let mut guard = self.state.write();
        let wh = guard
            .webhooks
            .get_mut(id)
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
        Ok(wh.clone())
    }

    fn delete_webhook(&self, id: &str) -> Result<(), StoreError> {
        if self.state.write().webhooks.remove(id).is_none() {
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
        if let Some(wh) = self.state.write().webhooks.get_mut(id) {
            wh.last_status = status_code;
            wh.last_error = error.map(|e| e.chars().take(500).collect());
            wh.last_triggered = Some(delivered_at);
            wh.delivery_count += 1;
            let failed = error.is_some()
                || status_code.is_none_or(|code| !(200..300).contains(&code));
            if failed {
                wh.failure_count += 1;
            }
        }
        Ok(())
    }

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
        self.state.write().audit_logs.push(entry.clone());
        Ok(entry)
    }

    fn list_audit_logs(&self, filter: &AuditLogFilter) -> Result<AuditLogsResponse, StoreError> {
        let guard = self.state.read();
        let mut items: Vec<AuditLogEntry> = guard
            .audit_logs
            .iter()
            .rev()
            .filter(|entry| {
                filter
                    .resource_type
                    .as_deref()
                    .is_none_or(|rt| entry.resource_type == rt)
                    && filter
                        .actor
                        .as_deref()
                        .is_none_or(|a| entry.actor == a)
            })
            .cloned()
            .collect();
        items.sort_by_key(|entry| std::cmp::Reverse(entry.ts));
        let total = items.len() as u64;
        let page = items
            .into_iter()
            .skip(filter.offset as usize)
            .take(filter.limit as usize)
            .collect();
        Ok(AuditLogsResponse {
            total,
            limit: filter.limit,
            offset: filter.offset,
            items: page,
        })
    }

    fn mark_stale_cameras(
        &self,
        now: DateTime<Utc>,
        degraded_after_secs: u64,
        offline_after_secs: u64,
    ) -> Result<Vec<CameraHealthTransition>, StoreError> {
        let degraded_ms =
            degraded_after_secs.min(i64::MAX as u64 / 1000) as i64 * 1000;
        let offline_ms =
            offline_after_secs.min(i64::MAX as u64 / 1000) as i64 * 1000;

        let mut guard = self.state.write();
        let mut ids: Vec<String> = guard.cameras.keys().cloned().collect();
        ids.sort();

        let mut transitions = Vec::new();
        for id in ids {
            let Some(cam) = guard.cameras.get_mut(&id) else {
                continue;
            };
            if cam.status == CameraStatus::Offline {
                continue;
            }
            let Some(hb) = cam.last_heartbeat else {
                continue;
            };
            let elapsed_ms = (now - hb).num_milliseconds();
            let next_status = if elapsed_ms >= offline_ms {
                CameraStatus::Offline
            } else if elapsed_ms >= degraded_ms && cam.status == CameraStatus::Online {
                CameraStatus::Degraded
            } else {
                cam.status
            };

            if next_status != cam.status {
                let from_status = cam.status;
                cam.status = next_status;
                transitions.push(CameraHealthTransition {
                    camera_id: id,
                    from_status,
                    to_status: next_status,
                });
            }
        }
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

        let cutoff = now - Duration::days(i64::from(retention_days));
        let mut guard = self.state.write();

        let tracks_before = guard.tracks.len();
        guard
            .tracks
            .retain(|_, t| !(t.status == TrackStatus::Ended && t.last_seen < cutoff));
        let ended_tracks_deleted = (tracks_before - guard.tracks.len()) as u64;

        let mut evidence_event_ids = Vec::new();
        guard.events.retain(|id, evt| {
            let is_closed = matches!(evt.status, EventStatus::Resolved | EventStatus::Dismissed);
            if is_closed && evt.timestamp < cutoff {
                evidence_event_ids.push(id.clone());
                false
            } else {
                true
            }
        });
        evidence_event_ids.sort();
        let events_deleted = evidence_event_ids.len() as u64;

        let audit_before = guard.audit_logs.len();
        guard.audit_logs.retain(|entry| entry.ts >= cutoff);
        let audit_logs_deleted = (audit_before - guard.audit_logs.len()) as u64;

        Ok(PruneReport {
            ended_tracks_deleted,
            events_deleted,
            audit_logs_deleted,
            evidence_event_ids,
        })
    }
}
