use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::error::{IngestError, StoreError};
use crate::geometry::{
    eval_compiled_condition, evaluate_zone_ref, is_after_hours, CompiledCondition, ConditionSubject,
};
use crate::store::{EngineStore, NewTrack, TrackUpdate};
use crate::types::{
    BBox, Detection, EventStatus, Evidence, IngestPayload, IngestResponse, ObjectType, Observation,
    Rule, RuleField, SecurityEvent, Severity, TrackStatus, TrailPoint, ZonePolygon, ZoneType,
};
use crate::validation::validate_ingest_payload;

/// Consecutive frames (`confidence >= 0.4`) required before weapon alerts fire.
pub const WEAPON_CONFIRM_FRAMES: u32 = 4;

/// Consecutive frames (`confidence >= 0.4`) required before non-weapon alerts or person association.
pub const PERSON_CONFIRM_FRAMES: u32 = 3;

/// Minimum per-frame detection confidence for temporal confirmation.
pub const MIN_CONFIRM_CONFIDENCE: f64 = 0.4;

/// Maximum missed frames before a track is ended.
pub const MAX_TRACK_MISSES: u32 = 8;

/// Maximum elapsed milliseconds since last detection before a track is ended (5 seconds).
pub const MAX_TRACK_GAP_MS: i64 = 5_000;

/// Maximum normalized centroid distance to associate a weapon with a confirmed person.
pub const WEAPON_ASSOCIATE_DIST: f64 = 0.18;

/// Normalized centroid distance above which an existing weapon↔person association breaks.
pub const WEAPON_DISASSOCIATE_DIST: f64 = 0.30;

/// Per-`(rule_id, track_num)` alert deduplication cooldown (120 seconds).
pub const RULE_COOLDOWN_MS: i64 = 120_000;

/// Rules cache TTL inside [`ObservationAccumulator`] (15 seconds, bypassed immediately on invalidation).
pub const RULES_CACHE_TTL_MS: i64 = 15_000;

/// Maximum trail points persisted per track.
pub const MAX_TRAIL_POINTS: usize = 24;

/// Maximum trail points embedded in event evidence.
pub const EVENT_TRAIL_POINTS: usize = 12;

/// Maximum gap between consecutive frames in an ingest session before resetting the accumulator (5 seconds).
pub const INGEST_SESSION_GAP_MS: i64 = 5_000;

static RULES_CACHE_VERSION: AtomicU64 = AtomicU64::new(0);

/// Immediately invalidates the rules cache across all active [`ObservationAccumulator`] instances.
///
/// Must be called by the HTTP layer after creating, updating, or deleting any rule.
pub fn invalidate_rules_cache() {
    RULES_CACHE_VERSION.fetch_add(1, Ordering::Release);
}

/// Returns the current global rules cache version counter.
pub fn rules_cache_version() -> u64 {
    RULES_CACHE_VERSION.load(Ordering::Acquire)
}

/// Output of pushing one frame of observations into [`ObservationAccumulator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
    pub active_tracks: usize,
    pub events_fired: Vec<String>,
}

#[derive(Debug, Clone)]
struct InternalTrack {
    db_id: String,
    track_num: i64,
    object_type: ObjectType,
    confidence: f64,
    frames_confirmed: u32,
    status: TrackStatus,
    current_zone: Option<String>,
    zone_type: Option<ZoneType>,
    zone_entered_at: DateTime<Utc>,
    bbox: BBox,
    trail: Vec<TrailPoint>,
    associated_person: Option<i64>,
    age_ticks: u64,
    last_seen: DateTime<Utc>,
    misses: u32,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    id: String,
    name: String,
    severity: Severity,
    priority: i32,
    conditions: Vec<CompiledCondition>,
    has_associated_person: bool,
}

impl CompiledRule {
    fn from_rule(rule: Rule) -> Self {
        let has_associated_person = rule
            .conditions
            .iter()
            .any(|c| c.field == RuleField::AssociatedPerson);
        let conditions = rule
            .conditions
            .iter()
            .map(CompiledCondition::from_rule_condition)
            .collect();
        Self {
            id: rule.id,
            name: rule.name,
            severity: rule.severity,
            priority: rule.priority,
            conditions,
            has_associated_person,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedRules {
    at: DateTime<Utc>,
    version: u64,
    rules: Arc<[CompiledRule]>,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn hypot(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    (ax - bx).hypot(ay - by)
}

/// Per-camera temporal verification, weapon↔person association, and rule evaluation engine.
///
/// Mirrors `ObservationAccumulator` in `src/lib/ingest.ts`, using explicit timestamps (`now`)
/// and an injected [`EngineStore`] so all behavior is 100% deterministic and unit-testable.
pub struct ObservationAccumulator {
    camera_id: String,
    model: String,
    tracks: BTreeMap<i64, InternalTrack>,
    next_track_num: i64,
    dedupe: HashMap<String, HashMap<i64, DateTime<Utc>>>,
    rules_cache: Option<CachedRules>,
    zones: Vec<ZonePolygon>,
    // Reusable hot-path scratch buffers eliminating per-frame heap allocations
    observed_ids_buf: HashSet<i64>,
    to_remove_buf: Vec<i64>,
    assoc_persons_buf: Vec<(i64, u32, (f64, f64))>,
    weapon_keys_buf: Vec<i64>,
    non_weapon_keys_buf: Vec<i64>,
    persons_by_num_buf: HashMap<i64, i64>,
    escalate_keys_buf: Vec<i64>,
    track_updates_buf: Vec<TrackUpdate>,
}

impl ObservationAccumulator {
    /// Creates a new accumulator for `camera_id` using the verified `model` digest.
    pub fn new(camera_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            camera_id: camera_id.into(),
            model: model.into(),
            tracks: BTreeMap::new(),
            next_track_num: 100,
            dedupe: HashMap::new(),
            rules_cache: None,
            zones: Vec::new(),
            observed_ids_buf: HashSet::new(),
            to_remove_buf: Vec::new(),
            assoc_persons_buf: Vec::new(),
            weapon_keys_buf: Vec::new(),
            non_weapon_keys_buf: Vec::new(),
            persons_by_num_buf: HashMap::new(),
            escalate_keys_buf: Vec::new(),
            track_updates_buf: Vec::new(),
        }
    }

    /// Sets the starting base for assigned per-camera `track_num` values (next track gets `start + 1`).
    pub fn with_start_track_num(mut self, start: i64) -> Self {
        self.next_track_num = start;
        self
    }

    pub fn camera_id(&self) -> &str {
        &self.camera_id
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn active_track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Processes a single frame of observations at timestamp `now` without an attached snapshot.
    pub fn push<S: EngineStore + ?Sized>(
        &mut self,
        store: &S,
        observations: &[Observation],
        now: DateTime<Utc>,
    ) -> Result<IngestOutcome, StoreError> {
        self.push_with_snapshot(store, observations, now, None)
    }

    /// Processes a single frame of observations at timestamp `now`, optionally attaching a
    /// verified snapshot reference to any newly fired security events.
    pub fn push_with_snapshot<S: EngineStore + ?Sized>(
        &mut self,
        store: &S,
        observations: &[Observation],
        now: DateTime<Utc>,
        snapshot_ref: Option<&str>,
    ) -> Result<IngestOutcome, StoreError> {
        self.zones = store.get_camera_zones(&self.camera_id)?;
        let mut fired = Vec::new();
        self.observed_ids_buf.clear();
        self.observed_ids_buf.reserve(observations.len());

        for obs in observations {
            self.observed_ids_buf.insert(obs.track_id);
            if !self.tracks.contains_key(&obs.track_id) {
                let created = self.create_track(store, obs, now)?;
                self.tracks.insert(obs.track_id, created);
            }

            let track = self.tracks.get_mut(&obs.track_id).unwrap();
            track.misses = 0;
            track.confidence = obs.confidence;
            track.bbox = obs.bbox;
            track.frames_confirmed = if obs.confidence >= MIN_CONFIRM_CONFIDENCE
                && track.object_type == obs.object_type
            {
                track.frames_confirmed + 1
            } else {
                0
            };
            track.object_type = obs.object_type;
            track.age_ticks += 1;
            track.last_seen = now;

            let (cx, cy) = obs.bbox.center();
            track.trail.push(TrailPoint {
                x: round3(cx),
                y: round3(cy),
            });
            if track.trail.len() > MAX_TRAIL_POINTS {
                let excess = track.trail.len() - MAX_TRAIL_POINTS;
                track.trail.drain(0..excess);
            }

            let zone = evaluate_zone_ref(&self.zones, cx, cy);
            if zone.name != track.current_zone.as_deref() {
                track.current_zone = zone.name.map(ToString::to_string);
                track.zone_type = zone.zone_type;
                track.zone_entered_at = now;
            }
        }

        self.to_remove_buf.clear();
        for (&obs_id, track) in self.tracks.iter_mut() {
            if self.observed_ids_buf.contains(&obs_id) {
                continue;
            }
            track.misses += 1;
            track.frames_confirmed = 0;
            track.associated_person = None;
            if track.misses > MAX_TRACK_MISSES
                || (now - track.last_seen).num_milliseconds() > MAX_TRACK_GAP_MS
            {
                let _ = store.end_track(
                    &track.db_id,
                    track.confidence,
                    track.frames_confirmed,
                    track.last_seen,
                );
                self.to_remove_buf.push(obs_id);
            }
        }
        for id in self.to_remove_buf.drain(..) {
            if let Some(removed) = self.tracks.remove(&id) {
                for per_rule in self.dedupe.values_mut() {
                    per_rule.remove(&removed.track_num);
                }
            }
        }

        self.associate();
        self.evaluate_rules(store, now, snapshot_ref, &mut fired)?;
        self.persist(store);

        Ok(IngestOutcome {
            active_tracks: self.tracks.len(),
            events_fired: fired,
        })
    }

    fn load_rules<S: EngineStore + ?Sized>(
        &mut self,
        store: &S,
        now: DateTime<Utc>,
    ) -> Result<Arc<[CompiledRule]>, StoreError> {
        let current_version = rules_cache_version();
        if let Some(ref cache) = self.rules_cache {
            let age_ms = (now - cache.at).num_milliseconds();
            if cache.version == current_version && (0..RULES_CACHE_TTL_MS).contains(&age_ms) {
                return Ok(Arc::clone(&cache.rules));
            }
        }
        let mut rules = store.list_enabled_rules()?;
        rules.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.name.cmp(&b.name)));
        let compiled: Arc<[CompiledRule]> = rules
            .into_iter()
            .map(CompiledRule::from_rule)
            .collect::<Vec<_>>()
            .into();
        self.rules_cache = Some(CachedRules {
            at: now,
            version: current_version,
            rules: Arc::clone(&compiled),
        });
        Ok(compiled)
    }

    fn create_track<S: EngineStore + ?Sized>(
        &mut self,
        store: &S,
        obs: &Observation,
        now: DateTime<Utc>,
    ) -> Result<InternalTrack, StoreError> {
        self.next_track_num += 1;
        let track_num = self.next_track_num;
        let (cx, cy) = obs.bbox.center();
        let db_id = format!("trk-{}", Uuid::new_v4().simple());

        let created = store.create_track(NewTrack {
            id: db_id,
            camera_id: self.camera_id.clone(),
            track_num,
            object_type: obs.object_type.as_str().to_string(),
            confidence: obs.confidence,
            frames_confirmed: 1,
            status: TrackStatus::Active,
            current_zone: None,
            bbox: obs.bbox,
            trail: vec![TrailPoint { x: cx, y: cy }],
            first_seen: now,
            last_seen: now,
        })?;

        Ok(InternalTrack {
            db_id: created.id,
            track_num,
            object_type: obs.object_type,
            confidence: obs.confidence,
            frames_confirmed: 0,
            status: TrackStatus::Active,
            current_zone: None,
            zone_type: None,
            zone_entered_at: now,
            bbox: obs.bbox,
            trail: Vec::new(),
            associated_person: None,
            age_ticks: 0,
            last_seen: now,
            misses: 0,
        })
    }

    fn associate(&mut self) {
        self.assoc_persons_buf.clear();
        for t in self.tracks.values() {
            if t.object_type == ObjectType::Person && t.misses == 0 {
                self.assoc_persons_buf
                    .push((t.track_num, t.frames_confirmed, t.bbox.center()));
            }
        }

        for track in self.tracks.values_mut() {
            if !track.object_type.is_weapon() {
                continue;
            }
            let (wx, wy) = track.bbox.center();

            if let Some(current_person) = track.associated_person {
                let current_dist = self
                    .assoc_persons_buf
                    .iter()
                    .find(|(num, _, _)| *num == current_person)
                    .map(|(_, _, (px, py))| hypot(wx, wy, *px, *py));
                match current_dist {
                    Some(dist) if dist <= WEAPON_DISASSOCIATE_DIST => {}
                    _ => track.associated_person = None,
                }
            } else {
                let mut best: Option<(i64, u32, f64)> = None;
                for &(pnum, pframes, (px, py)) in &self.assoc_persons_buf {
                    let dist = hypot(wx, wy, px, py);
                    if best.is_none_or(|(_, _, bdist)| dist < bdist) {
                        best = Some((pnum, pframes, dist));
                    }
                }
                if let Some((pnum, pframes, dist)) = best {
                    if dist < WEAPON_ASSOCIATE_DIST && pframes >= PERSON_CONFIRM_FRAMES {
                        track.associated_person = Some(pnum);
                    }
                }
            }
        }
    }

    fn evaluate_rules<S: EngineStore + ?Sized>(
        &mut self,
        store: &S,
        now: DateTime<Utc>,
        snapshot_ref: Option<&str>,
        fired: &mut Vec<String>,
    ) -> Result<(), StoreError> {
        let rules = self.load_rules(store, now)?;
        if rules.is_empty() {
            return Ok(());
        }
        let after_hours = is_after_hours(now, 6, 22);

        self.weapon_keys_buf.clear();
        self.non_weapon_keys_buf.clear();
        self.persons_by_num_buf.clear();
        self.escalate_keys_buf.clear();

        for (&key, track) in &self.tracks {
            if track.misses != 0 {
                continue;
            }
            if track.object_type.is_weapon() {
                self.weapon_keys_buf.push(key);
            } else {
                self.non_weapon_keys_buf.push(key);
                if track.object_type == ObjectType::Person {
                    self.persons_by_num_buf.insert(track.track_num, key);
                }
            }
        }

        // 1. Evaluate weapon tracks (4 consecutive frames, confidence >= 0.4)
        for &key in &self.weapon_keys_buf {
            let Some(track) = self.tracks.get(&key) else {
                continue;
            };
            if track.frames_confirmed < WEAPON_CONFIRM_FRAMES
                || track.confidence < MIN_CONFIRM_CONFIDENCE
            {
                continue;
            }
            let person = track
                .associated_person
                .and_then(|pnum| self.persons_by_num_buf.get(&pnum))
                .and_then(|pkey| self.tracks.get(pkey));

            for rule in rules.iter() {
                if rule.conditions.is_empty() {
                    continue;
                }
                let inherit_person_restricted = track.zone_type != Some(ZoneType::Restricted)
                    && person.is_some_and(|p| p.zone_type == Some(ZoneType::Restricted));
                let effective_zone_type = if inherit_person_restricted {
                    ZoneType::Restricted
                } else {
                    track.zone_type.unwrap_or(ZoneType::Public)
                };
                let effective_zone_name = if inherit_person_restricted {
                    person
                        .and_then(|p| p.current_zone.as_deref())
                        .or(track.current_zone.as_deref())
                } else {
                    track.current_zone.as_deref()
                };

                let subject = ConditionSubject {
                    object_type: track.object_type.as_str(),
                    confidence: track.confidence,
                    frames_confirmed: track.frames_confirmed,
                    associated_person: track.associated_person,
                    zone_type: Some(effective_zone_type),
                    zone_name: effective_zone_name,
                };
                let dwell = Self::dwell(track, now);

                if rule
                    .conditions
                    .iter()
                    .all(|cond| eval_compiled_condition(&subject, dwell, after_hours, cond))
                {
                    if Self::is_cooled_down_map(&self.dedupe, &rule.id, track.track_num, now) {
                        let event_id = Self::fire_event(
                            &self.camera_id,
                            &self.model,
                            &mut self.dedupe,
                            store,
                            rule,
                            Some(track),
                            person,
                            effective_zone_name,
                            now,
                            snapshot_ref,
                        )?;
                        fired.push(event_id);
                        if rule.priority >= 3 {
                            self.escalate_keys_buf.push(key);
                        }
                    }
                    break;
                }
            }
        }

        // 2. Evaluate non-weapon tracks (3 consecutive frames)
        for &key in &self.non_weapon_keys_buf {
            let Some(track) = self.tracks.get(&key) else {
                continue;
            };
            if track.frames_confirmed < PERSON_CONFIRM_FRAMES {
                continue;
            }

            for rule in rules.iter() {
                if rule.conditions.is_empty() || rule.has_associated_person {
                    continue;
                }

                let subject = ConditionSubject {
                    object_type: track.object_type.as_str(),
                    confidence: track.confidence,
                    frames_confirmed: track.frames_confirmed,
                    associated_person: track.associated_person,
                    zone_type: Some(track.zone_type.unwrap_or(ZoneType::Public)),
                    zone_name: track.current_zone.as_deref(),
                };
                let dwell = Self::dwell(track, now);

                if rule
                    .conditions
                    .iter()
                    .all(|cond| eval_compiled_condition(&subject, dwell, after_hours, cond))
                {
                    if Self::is_cooled_down_map(&self.dedupe, &rule.id, track.track_num, now) {
                        let event_id = Self::fire_event(
                            &self.camera_id,
                            &self.model,
                            &mut self.dedupe,
                            store,
                            rule,
                            None,
                            Some(track),
                            track.current_zone.as_deref(),
                            now,
                            snapshot_ref,
                        )?;
                        fired.push(event_id);
                        if rule.priority >= 3 {
                            self.escalate_keys_buf.push(key);
                        }
                    }
                    break;
                }
            }
        }

        for key in self.escalate_keys_buf.drain(..) {
            if let Some(t) = self.tracks.get_mut(&key) {
                t.status = TrackStatus::Escalated;
            }
        }

        Ok(())
    }

    fn dwell(track: &InternalTrack, now: DateTime<Utc>) -> i64 {
        ((now - track.zone_entered_at).num_milliseconds() as f64 / 1000.0).round() as i64
    }

    fn is_cooled_down_map(
        dedupe: &HashMap<String, HashMap<i64, DateTime<Utc>>>,
        rule_id: &str,
        track_num: i64,
        now: DateTime<Utc>,
    ) -> bool {
        !matches!(
            dedupe.get(rule_id).and_then(|tracks| tracks.get(&track_num)),
            Some(&last) if (now - last).num_milliseconds() < RULE_COOLDOWN_MS
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn fire_event<S: EngineStore + ?Sized>(
        camera_id: &str,
        model: &str,
        dedupe: &mut HashMap<String, HashMap<i64, DateTime<Utc>>>,
        store: &S,
        rule: &CompiledRule,
        weapon: Option<&InternalTrack>,
        subject: Option<&InternalTrack>,
        effective_zone: Option<&str>,
        now: DateTime<Utc>,
        snapshot_ref: Option<&str>,
    ) -> Result<String, StoreError> {
        let primary = weapon
            .or(subject)
            .expect("fire_event() called with neither weapon nor subject");
        let person = subject.filter(|s| s.object_type == ObjectType::Person);

        let id = format!("EVT-{}", Uuid::new_v4().to_string().to_ascii_uppercase());
        let zone = effective_zone
            .or(primary.current_zone.as_deref())
            .unwrap_or("General Area")
            .to_string();

        let raw_conf = match (weapon, person) {
            (Some(w), Some(p)) => w.confidence.min(p.confidence) + 0.02,
            _ => primary.confidence,
        };
        let confidence = round2(raw_conf.min(0.98));

        let default_type = if weapon.is_some() {
            "weapon_detection".to_string()
        } else if primary.object_type == ObjectType::Person {
            "person_detection".to_string()
        } else {
            format!("{}_detection", primary.object_type.as_str())
        };

        let (event_type, summary) = match rule.name.as_str() {
            "weapon_in_restricted_zone" => (
                "weapon_person_association".to_string(),
                format!(
                    "Possible {} detected and associated with tracked person #{} in restricted zone \"{}\" on {} ({} frames confirmed).",
                    weapon.map(|w| w.object_type.as_str()).unwrap_or("weapon"),
                    person.map(|p| p.track_num.to_string()).unwrap_or_else(|| "unknown".into()),
                    zone,
                    camera_id,
                    primary.frames_confirmed
                ),
            ),
            "confidence_escalation" => (
                "weapon_detection".to_string(),
                format!(
                    "High-confidence {} detection ({} frames) associated with {} on {}.",
                    weapon.map(|w| w.object_type.as_str()).unwrap_or("weapon"),
                    primary.frames_confirmed,
                    match person {
                        Some(p) => format!("person #{}", p.track_num),
                        None => "unidentified track".into(),
                    },
                    camera_id
                ),
            ),
            "person_restricted_zone" => (
                "zone_intrusion".to_string(),
                format!(
                    "Tracked person #{} entered restricted zone \"{}\" on {}.",
                    primary.track_num, zone, camera_id
                ),
            ),
            "loitering_detection" => (
                "loitering".to_string(),
                format!(
                    "Person #{} loitering in zone \"{}\" on {} for {}s.",
                    primary.track_num,
                    zone,
                    camera_id,
                    Self::dwell(primary, now)
                ),
            ),
            "perimeter_after_hours" => (
                "perimeter_breach".to_string(),
                format!(
                    "Person #{} detected inside \"{}\" on {} outside business hours.",
                    primary.track_num, zone, camera_id
                ),
            ),
            "weapon_seen_only" => (
                "weapon_detection".to_string(),
                format!(
                    "Weapon-like object temporally confirmed but not yet associated with a person near \"{}\" on {}.",
                    zone, camera_id
                ),
            ),
            _ => (
                default_type,
                format!(
                    "{} detection in zone \"{}\" on {}.",
                    primary.object_type.as_str(),
                    zone,
                    camera_id
                ),
            ),
        };

        let mut detections = vec![Detection {
            object: primary.object_type.as_str().to_string(),
            confidence: round2(primary.confidence),
            bbox: primary.bbox,
        }];
        if weapon.is_some() {
            if let Some(p) = person {
                detections.push(Detection {
                    object: "person".to_string(),
                    confidence: round2(p.confidence),
                    bbox: p.bbox,
                });
            }
        }

        let trail_start = primary.trail.len().saturating_sub(EVENT_TRAIL_POINTS);
        let trail = primary.trail[trail_start..].to_vec();

        let artifacts = snapshot_ref
            .map(|s| vec![s.to_string()])
            .unwrap_or_default();

        let event = SecurityEvent {
            id: id.clone(),
            camera_id: camera_id.to_string(),
            event_type,
            severity: rule.severity,
            object: Some(primary.object_type.as_str().to_string()),
            person_track: person.map(|p| p.track_num),
            confidence,
            zone: Some(zone),
            model: model.to_string(),
            timestamp: now,
            frames_confirmed: primary.frames_confirmed,
            summary,
            evidence: Evidence {
                snapshot: snapshot_ref.map(ToString::to_string),
                clip: None,
                artifacts,
                detections,
                trail,
            },
            status: EventStatus::Open,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: None,
            rule_id: Some(rule.id.clone()),
        };

        store.create_event(event)?;
        dedupe
            .entry(rule.id.clone())
            .or_default()
            .insert(primary.track_num, now);
        let _ = store.record_rule_hit(&rule.id, now);

        Ok(id)
    }

    fn persist<S: EngineStore + ?Sized>(&mut self, store: &S) {
        if self.tracks.is_empty() {
            return;
        }
        self.track_updates_buf.clear();
        self.track_updates_buf.reserve(self.tracks.len());
        for track in self.tracks.values() {
            let trail_start = track.trail.len().saturating_sub(MAX_TRAIL_POINTS);
            self.track_updates_buf.push(TrackUpdate {
                db_id: track.db_id.clone(),
                confidence: track.confidence,
                frames_confirmed: track.frames_confirmed,
                bbox: track.bbox,
                trail: track.trail[trail_start..].to_vec(),
                current_zone: track.current_zone.clone(),
                status: if track.status == TrackStatus::Escalated {
                    TrackStatus::Escalated
                } else {
                    TrackStatus::Active
                },
                last_seen: track.last_seen,
            });
        }
        let _ = store.batch_update_tracks(&self.track_updates_buf);
    }
}

// ─── Multi-Camera Ingest Coordinator ─────────────────────────────────────────

struct CameraIngestState {
    session: Uuid,
    model: String,
    last_frame: u64,
    last_capture: DateTime<Utc>,
    acc: ObservationAccumulator,
}

struct BusyGuard<'a> {
    busy: &'a Mutex<HashSet<String>>,
    camera_id: String,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.busy.lock().remove(&self.camera_id);
    }
}

/// Thread-safe multi-camera coordinator encapsulating the complete `/api/ingest` state machine:
/// - Strict payload & `±15s` staleness validation
/// - Per-camera concurrency guard (`409 camera ingest busy`)
/// - Camera registration check (`404 camera not registered`)
/// - Monotonic `capturedAt` (`409 out of order frame`) and sequential `frameId` (`409 duplicate frame`)
/// - Automatic session/model/gap reset ending active DB tracks cleanly
/// - Camera isolation (per-camera accumulators) and heartbeat updates
#[derive(Default)]
pub struct IngestCoordinator {
    busy: Mutex<HashSet<String>>,
    cameras: Mutex<HashMap<String, Arc<Mutex<Option<CameraIngestState>>>>>,
}

impl IngestCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes any cached accumulator for a camera (e.g., when the camera is deleted).
    pub fn reset_camera(&self, camera_id: &str) {
        let key = camera_id.to_ascii_uppercase();
        self.cameras.lock().remove(&key);
    }

    /// Processes a single machine-ingest observation payload.
    pub fn ingest<S: EngineStore + ?Sized>(
        &self,
        store: &S,
        payload: &IngestPayload,
        received_at: DateTime<Utc>,
        snapshot_ref: Option<&str>,
    ) -> Result<IngestResponse, IngestError> {
        let valid = validate_ingest_payload(payload, received_at)?;
        let camera_id = valid.camera_id;

        {
            let mut busy = self.busy.lock();
            if !busy.insert(camera_id.clone()) {
                return Err(IngestError::CameraBusy);
            }
        }
        let _guard = BusyGuard {
            busy: &self.busy,
            camera_id: camera_id.clone(),
        };

        if !store.camera_exists(&camera_id)? {
            return Err(IngestError::CameraNotRegistered);
        }

        let slot = {
            let mut map = self.cameras.lock();
            map.entry(camera_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(None)))
                .clone()
        };

        let mut slot_guard = slot.lock();

        if let Some(ref state) = *slot_guard {
            if valid.captured_at <= state.last_capture {
                return Err(IngestError::OutOfOrderFrame);
            }
            if state.session == valid.session_id && valid.frame_id <= state.last_frame {
                return Err(IngestError::DuplicateFrame);
            }
        }

        let needs_reset = match *slot_guard {
            None => true,
            Some(ref state) => {
                state.session != valid.session_id
                    || state.model != valid.model
                    || valid.frame_id != state.last_frame.saturating_add(1)
                    || (valid.captured_at - state.last_capture).num_milliseconds()
                        > INGEST_SESSION_GAP_MS
            }
        };

        if needs_reset {
            store.end_camera_active_tracks(&camera_id)?;
            *slot_guard = Some(CameraIngestState {
                session: valid.session_id,
                model: valid.model.clone(),
                last_frame: 0,
                last_capture: valid.captured_at,
                acc: ObservationAccumulator::new(camera_id.clone(), valid.model.clone()),
            });
        }

        let state = slot_guard.as_mut().unwrap();
        let outcome = match state.acc.push_with_snapshot(
            store,
            &valid.observations,
            valid.captured_at,
            snapshot_ref,
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                *slot_guard = None;
                return Err(IngestError::Store(err));
            }
        };

        state.last_frame = valid.frame_id;
        state.last_capture = valid.captured_at;

        if let Err(err) = store.touch_camera_heartbeat(&camera_id, valid.captured_at) {
            *slot_guard = None;
            return Err(IngestError::Store(err));
        }

        if let Some(ref metrics) = valid.telemetry {
            if let Err(err) = store.update_camera_metrics(&camera_id, metrics) {
                *slot_guard = None;
                return Err(IngestError::Store(err));
            }
        }

        Ok(IngestResponse {
            ok: true,
            active_tracks: outcome.active_tracks,
            events_fired: outcome.events_fired,
        })
    }
}
