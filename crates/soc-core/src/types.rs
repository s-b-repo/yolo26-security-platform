use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// Tri-state field for PATCH payloads so callers can distinguish between:
/// - omitted field (`Absent`: keep existing value),
/// - explicit JSON `null` (`Null`: clear existing value),
/// - explicit value (`Value(T)`: replace existing value).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NullablePatch<T> {
    #[default]
    Absent,
    Null,
    Value(T),
}

impl<T> NullablePatch<T> {
    pub fn is_present(&self) -> bool {
        !matches!(self, Self::Absent)
    }
}

pub fn deserialize_nullable_patch<'de, D, T>(deserializer: D) -> Result<NullablePatch<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(v) => Ok(NullablePatch::Value(v)),
        None => Ok(NullablePatch::Null),
    }
}

// ─── Domain Enums ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Suspicious,
    High,
    Critical,
}

impl Severity {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Suspicious => "suspicious",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "info" => Some(Self::Info),
            "suspicious" => Some(Self::Suspicious),
            "high" => Some(Self::High),
            "critical" => Some(Self::Critical),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventStatus {
    Open,
    Acknowledged,
    Dismissed,
    Escalated,
    Resolved,
}

impl EventStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Acknowledged => "acknowledged",
            Self::Dismissed => "dismissed",
            Self::Escalated => "escalated",
            Self::Resolved => "resolved",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "acknowledged" => Some(Self::Acknowledged),
            "dismissed" => Some(Self::Dismissed),
            "escalated" => Some(Self::Escalated),
            "resolved" => Some(Self::Resolved),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventStatusFilter {
    Actionable,
    Exact(EventStatus),
}

impl EventStatusFilter {
    pub fn parse_str(s: &str) -> Option<Self> {
        if s == "actionable" {
            Some(Self::Actionable)
        } else {
            EventStatus::parse_str(s).map(Self::Exact)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraStatus {
    Online,
    Degraded,
    Offline,
}

impl CameraStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Degraded => "degraded",
            Self::Offline => "offline",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "online" => Some(Self::Online),
            "degraded" => Some(Self::Degraded),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModelTier {
    #[serde(rename = "yolo26n-edge")]
    Yolo26nEdge,
    #[serde(rename = "yolo26s-server")]
    Yolo26sServer,
    #[serde(rename = "yolo26l-central")]
    Yolo26lCentral,
}

impl ModelTier {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Yolo26nEdge => "yolo26n-edge",
            Self::Yolo26sServer => "yolo26s-server",
            Self::Yolo26lCentral => "yolo26l-central",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "yolo26n-edge" => Some(Self::Yolo26nEdge),
            "yolo26s-server" => Some(Self::Yolo26sServer),
            "yolo26l-central" => Some(Self::Yolo26lCentral),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    Active,
    Shadow,
    Archived,
    Training,
}

impl ModelStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Shadow => "shadow",
            Self::Archived => "archived",
            Self::Training => "training",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "shadow" => Some(Self::Shadow),
            "archived" => Some(Self::Archived),
            "training" => Some(Self::Training),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Orientation {
    #[serde(rename = "fixed-dome")]
    FixedDome,
    #[serde(rename = "fixed-bullet")]
    FixedBullet,
    #[serde(rename = "ptz")]
    Ptz,
    #[serde(rename = "fisheye")]
    Fisheye,
}

impl Orientation {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::FixedDome => "fixed-dome",
            Self::FixedBullet => "fixed-bullet",
            Self::Ptz => "ptz",
            Self::Fisheye => "fisheye",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "fixed-dome" => Some(Self::FixedDome),
            "fixed-bullet" => Some(Self::FixedBullet),
            "ptz" => Some(Self::Ptz),
            "fisheye" => Some(Self::Fisheye),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZoneType {
    Public,
    Restricted,
    Flow,
}

impl ZoneType {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Restricted => "restricted",
            Self::Flow => "flow",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "public" => Some(Self::Public),
            "restricted" => Some(Self::Restricted),
            "flow" => Some(Self::Flow),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackStatus {
    Active,
    Ended,
    Escalated,
}

impl TrackStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Ended => "ended",
            Self::Escalated => "escalated",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "ended" => Some(Self::Ended),
            "escalated" => Some(Self::Escalated),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ObjectType {
    Person,
    Firearm,
    Knife,
    Backpack,
    Vehicle,
    Other,
}

impl ObjectType {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Firearm => "firearm",
            Self::Knife => "knife",
            Self::Backpack => "backpack",
            Self::Vehicle => "vehicle",
            Self::Other => "other",
        }
    }

    pub const fn is_weapon(&self) -> bool {
        matches!(self, Self::Firearm | Self::Knife)
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "person" => Some(Self::Person),
            "firearm" => Some(Self::Firearm),
            "knife" => Some(Self::Knife),
            "backpack" => Some(Self::Backpack),
            "vehicle" => Some(Self::Vehicle),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleField {
    #[serde(rename = "objectType")]
    ObjectType,
    #[serde(rename = "confidence")]
    Confidence,
    #[serde(rename = "framesConfirmed")]
    FramesConfirmed,
    #[serde(rename = "associatedPerson")]
    AssociatedPerson,
    #[serde(rename = "zoneType")]
    ZoneType,
    #[serde(rename = "zoneName")]
    ZoneName,
    #[serde(rename = "zoneDwellSeconds")]
    ZoneDwellSeconds,
    #[serde(rename = "afterHours")]
    AfterHours,
}

impl RuleField {
    pub const fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Confidence
                | Self::FramesConfirmed
                | Self::AssociatedPerson
                | Self::ZoneDwellSeconds
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleOp {
    #[serde(rename = "==")]
    Eq,
    #[serde(rename = "!=")]
    Ne,
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Ge,
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "in")]
    In,
    #[serde(rename = "exists")]
    Exists,
    #[serde(rename = "missing")]
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleAction {
    #[serde(rename = "raise_alert")]
    RaiseAlert,
    #[serde(rename = "notify_security")]
    NotifySecurity,
    #[serde(rename = "escalate_immediately")]
    EscalateImmediately,
    #[serde(rename = "lockdown_zone")]
    LockdownZone,
}

impl RuleAction {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::RaiseAlert => "raise_alert",
            Self::NotifySecurity => "notify_security",
            Self::EscalateImmediately => "escalate_immediately",
            Self::LockdownZone => "lockdown_zone",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "raise_alert" => Some(Self::RaiseAlert),
            "notify_security" => Some(Self::NotifySecurity),
            "escalate_immediately" => Some(Self::EscalateImmediately),
            "lockdown_zone" => Some(Self::LockdownZone),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "info" => Some(Self::Info),
            "warn" => Some(Self::Warn),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

// ─── Core Value Objects ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct BBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl BBox {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrailPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZonePolygon {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub zone_type: ZoneType,
    pub color: String,
    pub polygon: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detection {
    pub object: String,
    pub confidence: f64,
    pub bbox: BBox,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub snapshot: Option<String>,
    pub clip: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub detections: Vec<Detection>,
    #[serde(default)]
    pub trail: Vec<TrailPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleCondition {
    pub field: RuleField,
    pub op: RuleOp,
    pub value: serde_json::Value,
}

/// Per-camera vision worker telemetry reported alongside `/api/ingest` frames.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkerTelemetry {
    pub inference_ms: f64,
    pub fps: f64,
    pub frames_dropped: u64,
}

/// Alias for per-camera runtime pipeline metrics stored on [`Camera`].
pub type CameraTelemetry = WorkerTelemetry;

// ─── Domain Entities ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    pub id: String,
    pub name: String,
    pub location: String,
    pub stream_url: String,
    pub resolution: String,
    pub fps: u32,
    pub orientation: Orientation,
    pub status: CameraStatus,
    pub model_tier: ModelTier,
    pub zones: Vec<ZonePolygon>,
    pub calibration: serde_json::Map<String, serde_json::Value>,
    pub edge_device: Option<String>,
    pub snapshot: Option<String>,
    pub last_heartbeat: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<WorkerTelemetry>,
    pub created_at: DateTime<Utc>,
}

impl Camera {
    /// Returns a copy with `stream_url` redacted to `""` for operator-facing routes.
    pub fn redacted(mut self) -> Self {
        self.stream_url.clear();
        self
    }

    pub fn summary(&self) -> CameraSummary {
        CameraSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            location: self.location.clone(),
            status: self.status,
            model_tier: self.model_tier,
            snapshot: self.snapshot.clone(),
            last_heartbeat: self.last_heartbeat,
            telemetry: self.telemetry,
        }
    }

    pub fn to_ingest_record(&self) -> IngestCameraRecord {
        IngestCameraRecord {
            camera_id: self.id.clone(),
            name: self.name.clone(),
            stream_url: self.stream_url.clone(),
            model_tier: self.model_tier,
            status: self.status,
            zones: self.zones.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSummary {
    pub id: String,
    pub name: String,
    pub location: String,
    pub status: CameraStatus,
    pub model_tier: ModelTier,
    pub snapshot: Option<String>,
    pub last_heartbeat: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<WorkerTelemetry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityEvent {
    pub id: String,
    pub camera_id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub severity: Severity,
    pub object: Option<String>,
    pub person_track: Option<i64>,
    pub confidence: f64,
    pub zone: Option<String>,
    pub model: String,
    pub timestamp: DateTime<Utc>,
    pub frames_confirmed: u32,
    pub summary: String,
    pub evidence: Evidence,
    pub status: EventStatus,
    pub acknowledged_by: Option<String>,
    pub acknowledged_at: Option<DateTime<Utc>>,
    pub notes: Option<String>,
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub conditions: Vec<RuleCondition>,
    pub action: RuleAction,
    pub severity: Severity,
    pub priority: i32,
    pub hits: i64,
    pub last_triggered: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelVersion {
    pub id: String,
    pub variant: String,
    pub tier: String,
    pub formats: Vec<String>,
    pub status: ModelStatus,
    pub metrics: BTreeMap<String, f64>,
    pub trained_at: Option<DateTime<Utc>>,
    pub dataset_size: Option<i64>,
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemLog {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub level: LogLevel,
    pub component: String,
    pub message: String,
}

// ─── Ingest Payloads & DTOs ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Observation {
    pub track_id: i64,
    pub object_type: ObjectType,
    pub confidence: f64,
    pub bbox: BBox,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IngestPayload {
    pub kind: String,
    pub camera_id: String,
    pub session_id: String,
    pub frame_id: u64,
    pub captured_at: String,
    pub model: String,
    pub observations: Vec<Observation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<WorkerTelemetry>,
}

/// Validated and normalized representation of an [`IngestPayload`].
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedIngestPayload {
    pub camera_id: String,
    pub session_id: uuid::Uuid,
    pub frame_id: u64,
    pub captured_at: DateTime<Utc>,
    pub model: String,
    pub observations: Vec<Observation>,
    pub telemetry: Option<WorkerTelemetry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestResponse {
    pub ok: bool,
    pub active_tracks: usize,
    pub events_fired: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IngestCameraRegisterInput {
    pub camera_id: String,
    pub name: String,
    #[serde(default)]
    pub location: Option<String>,
    pub stream_url: String,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub model_tier: Option<ModelTier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestCameraRegisterResponse {
    pub camera_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestCameraRecord {
    pub camera_id: String,
    pub name: String,
    pub stream_url: String,
    pub model_tier: ModelTier,
    pub status: CameraStatus,
    pub zones: Vec<ZonePolygon>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestCamerasResponse {
    pub cameras: Vec<IngestCameraRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceUploadResponse {
    pub ok: bool,
    pub snapshot: String,
}

// ─── Operator API Request / Filter / Response DTOs ───────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pagination {
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CameraCreateInput {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub stream_url: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub orientation: Option<Orientation>,
    #[serde(default)]
    pub model_tier: Option<ModelTier>,
    #[serde(default)]
    pub zones: Option<Vec<ZonePolygon>>,
    #[serde(default)]
    pub calibration: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    pub edge_device: Option<String>,
    #[serde(default)]
    pub snapshot: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CameraPatchInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub status: Option<CameraStatus>,
    #[serde(default)]
    pub model_tier: Option<ModelTier>,
    #[serde(default)]
    pub zones: Option<Vec<ZonePolygon>>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub resolution: Option<String>,
}

impl CameraPatchInput {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.location.is_none()
            && self.status.is_none()
            && self.model_tier.is_none()
            && self.zones.is_none()
            && self.fps.is_none()
            && self.resolution.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventPatchInput {
    #[serde(default)]
    pub status: Option<EventStatus>,
    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    pub notes: NullablePatch<String>,
}

impl EventPatchInput {
    pub fn is_empty(&self) -> bool {
        self.status.is_none() && !self.notes.is_present()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleCreateInput {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    pub conditions: Vec<RuleCondition>,
    #[serde(default)]
    pub action: Option<RuleAction>,
    #[serde(default)]
    pub severity: Option<Severity>,
    #[serde(default)]
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RulePatchInput {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub severity: Option<Severity>,
    #[serde(default)]
    pub action: Option<RuleAction>,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub conditions: Option<Vec<RuleCondition>>,
}

impl RulePatchInput {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.name.is_none()
            && self.description.is_none()
            && self.severity.is_none()
            && self.action.is_none()
            && self.priority.is_none()
            && self.conditions.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelCreateInput {
    pub id: String,
    pub variant: String,
    pub tier: String,
    #[serde(default)]
    pub formats: Option<Vec<String>>,
    #[serde(default)]
    pub status: Option<ModelStatus>,
    #[serde(default)]
    pub metrics: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    pub trained_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub dataset_size: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelPatchInput {
    pub status: ModelStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EventFilter {
    pub severity: Option<Severity>,
    pub status: Option<EventStatusFilter>,
    pub camera_id: Option<String>,
    pub event_type: Option<String>,
    pub q: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrackFilter {
    pub status: Option<TrackStatus>,
    pub camera_id: Option<String>,
    pub object_type: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CamerasResponse {
    pub cameras: Vec<Camera>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraResponse {
    pub camera: Camera,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraDetailResponse {
    pub camera: Camera,
    pub active_tracks: Vec<Track>,
    pub recent_events: Vec<SecurityEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventsResponse {
    pub total: u64,
    pub limit: u32,
    pub offset: u32,
    pub status_counts: BTreeMap<String, u64>,
    pub items: Vec<SecurityEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventResponse {
    pub event: SecurityEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventCameraSummary {
    pub id: String,
    pub name: String,
    pub location: String,
    pub snapshot: Option<String>,
    pub zones: Vec<ZonePolygon>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDetailResponse {
    pub event: SecurityEvent,
    pub camera: Option<EventCameraSummary>,
    pub related: Vec<SecurityEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TracksResponse {
    pub total: u64,
    pub items: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedEventSummary {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub severity: Severity,
    pub timestamp: DateTime<Utc>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDetailResponse {
    pub track: Track,
    pub related_events: Vec<RelatedEventSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesResponse {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleResponse {
    pub rule: Rule,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsResponse {
    pub models: Vec<ModelVersion>,
    pub export_pipeline: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelResponse {
    pub model: ModelVersion,
}

pub fn default_export_pipeline() -> Vec<String> {
    vec![
        "Training: YOLO26 .pt".into(),
        "Validation".into(),
        "Export".into(),
        "TensorRT / ONNX".into(),
        "Edge inference".into(),
    ]
}

// ─── Dashboard DTOs ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HourlyBucket {
    pub hour: DateTime<Utc>,
    pub count: u64,
    pub critical: u64,
    pub high: u64,
    pub suspicious: u64,
    pub info: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardCameras {
    pub total: u64,
    pub online: u64,
    pub degraded: u64,
    pub offline: u64,
    pub list: Vec<CameraSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardTracks {
    pub active: u64,
    pub list: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SeverityCounts {
    pub critical: u64,
    pub high: u64,
    pub suspicious: u64,
    pub info: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardEvents {
    pub last24h: u64,
    pub today: u64,
    pub open_by_severity: BTreeMap<String, u64>,
    pub severity24h: SeverityCounts,
    pub status_breakdown: BTreeMap<String, u64>,
    pub avg_confidence: f64,
    pub hourly: Vec<HourlyBucket>,
    pub recent: Vec<SecurityEvent>,
    pub open_high_priority: Vec<SecurityEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveModelSummary {
    pub id: String,
    pub variant: String,
    pub tier: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardData {
    pub cameras: DashboardCameras,
    pub tracks: DashboardTracks,
    pub events: DashboardEvents,
    pub system_logs: Vec<SystemLog>,
    pub active_model: Option<ActiveModelSummary>,
    pub server_time: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OkResponse {
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub error: String,
}

impl ApiErrorBody {
    pub fn new(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
        }
    }
}

// ─── Outbound Alert Webhooks ─────────────────────────────────────────────────

/// Stored outbound alert webhook configuration, including optional HMAC signing secret.
///
/// Operators MUST ONLY receive [`WebhookPublic`] so signing secrets are never leaked.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Webhook {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub min_severity: Severity,
    #[serde(default)]
    pub event_types: Vec<String>,
    pub secret: Option<String>,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
    pub last_triggered: Option<DateTime<Utc>>,
    pub delivery_count: u64,
    pub failure_count: u64,
    pub created_at: DateTime<Utc>,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("enabled", &self.enabled)
            .field("min_severity", &self.min_severity)
            .field("event_types", &self.event_types)
            .field(
                "secret",
                &self.secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("last_status", &self.last_status)
            .field("last_error", &self.last_error)
            .field("last_triggered", &self.last_triggered)
            .field("delivery_count", &self.delivery_count)
            .field("failure_count", &self.failure_count)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl Webhook {
    /// Converts this stored webhook into its operator-safe representation with `secret` redacted
    /// into `hasSecret: bool`.
    pub fn to_public(&self) -> WebhookPublic {
        WebhookPublic {
            id: self.id.clone(),
            name: self.name.clone(),
            url: self.url.clone(),
            enabled: self.enabled,
            min_severity: self.min_severity,
            event_types: self.event_types.clone(),
            has_secret: self.secret.as_deref().is_some_and(|s| !s.is_empty()),
            last_status: self.last_status,
            last_error: self.last_error.clone(),
            last_triggered: self.last_triggered,
            delivery_count: self.delivery_count,
            failure_count: self.failure_count,
            created_at: self.created_at,
        }
    }
}

impl From<Webhook> for WebhookPublic {
    fn from(wh: Webhook) -> Self {
        WebhookPublic {
            id: wh.id,
            name: wh.name,
            url: wh.url,
            enabled: wh.enabled,
            min_severity: wh.min_severity,
            event_types: wh.event_types,
            has_secret: wh.secret.as_deref().is_some_and(|s| !s.is_empty()),
            last_status: wh.last_status,
            last_error: wh.last_error,
            last_triggered: wh.last_triggered,
            delivery_count: wh.delivery_count,
            failure_count: wh.failure_count,
            created_at: wh.created_at,
        }
    }
}

/// Operator-facing webhook representation with `secret` redacted into `hasSecret`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookPublic {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub min_severity: Severity,
    #[serde(default)]
    pub event_types: Vec<String>,
    pub has_secret: bool,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
    pub last_triggered: Option<DateTime<Utc>>,
    pub delivery_count: u64,
    pub failure_count: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookCreateInput {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub min_severity: Option<Severity>,
    #[serde(default)]
    pub event_types: Vec<String>,
    #[serde(default)]
    pub secret: Option<String>,
}

impl fmt::Debug for WebhookCreateInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookCreateInput")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("enabled", &self.enabled)
            .field("min_severity", &self.min_severity)
            .field("event_types", &self.event_types)
            .field(
                "secret",
                &self.secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookPatchInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub min_severity: Option<Severity>,
    #[serde(default)]
    pub event_types: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    pub secret: NullablePatch<String>,
}

impl fmt::Debug for WebhookPatchInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secret_dbg = match &self.secret {
            NullablePatch::Absent => "Absent",
            NullablePatch::Null => "Null",
            NullablePatch::Value(_) => "Value([REDACTED])",
        };
        f.debug_struct("WebhookPatchInput")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("enabled", &self.enabled)
            .field("min_severity", &self.min_severity)
            .field("event_types", &self.event_types)
            .field("secret", &secret_dbg)
            .finish()
    }
}

impl WebhookPatchInput {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.url.is_none()
            && self.enabled.is_none()
            && self.min_severity.is_none()
            && self.event_types.is_none()
            && !self.secret.is_present()
    }
}

/// JSON envelope delivered to outbound alert webhook endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryPayload {
    pub delivery_id: String,
    pub kind: String,
    pub sent_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<SecurityEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl WebhookDeliveryPayload {
    pub fn for_event(event: SecurityEvent, sent_at: DateTime<Utc>) -> Self {
        Self {
            delivery_id: format!("whd-{}", Uuid::new_v4().simple()),
            kind: "security_event".to_string(),
            sent_at,
            event: Some(event),
            message: None,
        }
    }

    pub fn for_test(sent_at: DateTime<Utc>) -> Self {
        Self {
            delivery_id: format!("whd-{}", Uuid::new_v4().simple()),
            kind: "webhook_test".to_string(),
            sent_at,
            event: None,
            message: Some("YOLO26 Security Platform webhook connectivity test".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhooksResponse {
    pub webhooks: Vec<WebhookPublic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookResponse {
    pub webhook: WebhookPublic,
}

// ─── Audit Log DTOs ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub actor: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuditLogFilter {
    pub limit: u32,
    pub offset: u32,
    pub resource_type: Option<String>,
    pub actor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogsResponse {
    pub total: u64,
    pub limit: u32,
    pub offset: u32,
    pub items: Vec<AuditLogEntry>,
}

// ─── Real-Time SSE Events ────────────────────────────────────────────────────

/// Tagged JSON event payload streamed over `GET /api/stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SseMessage {
    EventCreated(Box<SecurityEvent>),
    EventUpdated(Box<SecurityEvent>),
    CameraUpdated(Box<CameraSummary>),
    TrackBatch {
        #[serde(rename = "cameraId")]
        camera_id: String,
        #[serde(rename = "activeTracks")]
        active_tracks: usize,
        #[serde(rename = "eventsFired")]
        events_fired: Vec<String>,
        ts: DateTime<Utc>,
    },
    RuleChanged {
        #[serde(rename = "ruleId")]
        rule_id: String,
        action: String,
    },
    ModelChanged {
        #[serde(rename = "modelId")]
        model_id: String,
        status: ModelStatus,
    },
    AuditRecorded(Box<AuditLogEntry>),
    SystemLogAdded(Box<SystemLog>),
}

impl SseMessage {
    /// Canonical SSE `event:` field name matching the tagged JSON `"type"`.
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::EventCreated(_) => "event_created",
            Self::EventUpdated(_) => "event_updated",
            Self::CameraUpdated(_) => "camera_updated",
            Self::TrackBatch { .. } => "track_batch",
            Self::RuleChanged { .. } => "rule_changed",
            Self::ModelChanged { .. } => "model_changed",
            Self::AuditRecorded(_) => "audit_recorded",
            Self::SystemLogAdded(_) => "system_log_added",
        }
    }
}

// ─── Retention Maintenance & Watchdog DTOs ───────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PruneRequest {
    pub retention_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneReport {
    pub ended_tracks_deleted: u64,
    pub events_deleted: u64,
    pub audit_logs_deleted: u64,
    /// Sorted IDs of all deleted security events so the HTTP server can safely remove
    /// any corresponding `{evidence_dir}/{event_id}/` artifact directories.
    pub evidence_event_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraHealthTransition {
    pub camera_id: String,
    pub from_status: CameraStatus,
    pub to_status: CameraStatus,
}
