//! Real ByteTrack-style two-stage IoU + constant-velocity multi-object tracker.
//!
//! Per camera:
//! - Separates high-confidence (`>= high_conf_thresh`) and low-confidence (`low_conf_thresh..high_conf_thresh`) detections.
//! - Predicts active & lost tracks forward with damped constant velocity.
//! - Stage 1: Optimal Hungarian assignment of high-confidence detections to active tracks (strongly preferring same `ObjectType`, never cross-matching weapon vs non-weapon).
//! - Stage 2: Associates low-confidence detections with remaining unmatched active tracks (same `ObjectType` only) to preserve track continuity through brief dips.
//! - Stage 3: Re-associates remaining high-confidence detections with recently lost tracks before retiring them.
//! - Spawns new persistent monotonically increasing `trackId`s for unmatched high-confidence detections.
//! - Retires lost tracks after `max_age` missed frames and resets on explicit `reset()` or `>5s` gaps.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use soc_core::{BBox, ObjectType, Observation, MAX_OBSERVATION_TRACK_ID};

use crate::yolo::{bbox_iou, RawDetection};

/// Configuration for [`ByteTracker`].
#[derive(Debug, Clone, Copy)]
pub struct TrackerConfig {
    /// Threshold separating high-confidence detections from low-confidence detections.
    pub high_conf_thresh: f64,
    /// Minimum confidence eligible for ByteTrack stage-2 association.
    pub low_conf_thresh: f64,
    /// Minimum IoU for Stage 1 (active) and Stage 3 (lost recovery) high-conf matching.
    pub match_iou_thresh: f64,
    /// Minimum IoU for Stage 2 low-conf matching against unmatched active tracks.
    pub low_conf_iou_thresh: f64,
    /// Maximum consecutive missed frames before retiring a lost track.
    pub max_age: u32,
    /// Maximum elapsed milliseconds between consecutive frames before resetting tracker state.
    pub max_gap_ms: i64,
}

impl TrackerConfig {
    pub fn from_conf(conf: f64) -> Self {
        let high = conf.clamp(0.05, 1.0);
        let low = (high * 0.25).clamp(0.10, high);
        Self {
            high_conf_thresh: high,
            low_conf_thresh: low,
            match_iou_thresh: 0.20,
            low_conf_iou_thresh: 0.30,
            max_age: 30,
            max_gap_ms: 5_000,
        }
    }
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self::from_conf(0.4)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackLifecycle {
    Active,
    Lost,
}

#[derive(Debug, Clone)]
struct TrackState {
    track_id: i64,
    object_type: ObjectType,
    bbox: BBox,
    predicted: BBox,
    /// Smoothed per-frame velocity of center `(cx, cy)` and size `(w, h)`.
    vx: f64,
    vy: f64,
    vw: f64,
    vh: f64,
    confidence: f64,
    state: TrackLifecycle,
    misses: u32,
    hits: u64,
    updated_this_frame: bool,
}

impl TrackState {
    fn new(track_id: i64, det: &RawDetection) -> Self {
        Self {
            track_id,
            object_type: det.object_type,
            bbox: det.bbox,
            predicted: det.bbox,
            vx: 0.0,
            vy: 0.0,
            vw: 0.0,
            vh: 0.0,
            confidence: det.confidence.clamp(0.0, 1.0),
            state: TrackLifecycle::Active,
            misses: 0,
            hits: 1,
            updated_this_frame: true,
        }
    }

    fn predict(&mut self) {
        // Damp velocity gradually while a track is lost so predictions do not drift unboundedly.
        let damping = if self.state == TrackLifecycle::Lost {
            0.85_f64.powi(self.misses.min(10) as i32)
        } else {
            1.0
        };

        let (cx, cy) = self.bbox.center();
        let pred_w = (self.bbox.w + self.vw * damping).clamp(1e-4, 1.0);
        let pred_h = (self.bbox.h + self.vh * damping).clamp(1e-4, 1.0);
        let pred_cx = (cx + self.vx * damping).clamp(0.0, 1.0);
        let pred_cy = (cy + self.vy * damping).clamp(0.0, 1.0);

        let x1 = (pred_cx - pred_w * 0.5).clamp(0.0, 1.0);
        let y1 = (pred_cy - pred_h * 0.5).clamp(0.0, 1.0);
        let x2 = (pred_cx + pred_w * 0.5).clamp(0.0, 1.0);
        let y2 = (pred_cy + pred_h * 0.5).clamp(0.0, 1.0);

        let w = (x2 - x1).max(1e-4).min(1.0 - x1);
        let h = (y2 - y1).max(1e-4).min(1.0 - y1);
        self.predicted = BBox { x: x1, y: y1, w, h };
        self.updated_this_frame = false;
    }

    fn update_from_detection(&mut self, det: &RawDetection) {
        const VEL_ALPHA: f64 = 0.5;
        let dt_steps = f64::from(self.misses + 1);
        let (prev_cx, prev_cy) = self.bbox.center();
        let (new_cx, new_cy) = det.bbox.center();

        let meas_vx = (new_cx - prev_cx) / dt_steps;
        let meas_vy = (new_cy - prev_cy) / dt_steps;
        let meas_vw = (det.bbox.w - self.bbox.w) / dt_steps;
        let meas_vh = (det.bbox.h - self.bbox.h) / dt_steps;

        if self.hits == 1 {
            self.vx = meas_vx;
            self.vy = meas_vy;
            self.vw = meas_vw;
            self.vh = meas_vh;
        } else {
            self.vx = VEL_ALPHA * meas_vx + (1.0 - VEL_ALPHA) * self.vx;
            self.vy = VEL_ALPHA * meas_vy + (1.0 - VEL_ALPHA) * self.vy;
            self.vw = VEL_ALPHA * meas_vw + (1.0 - VEL_ALPHA) * self.vw;
            self.vh = VEL_ALPHA * meas_vh + (1.0 - VEL_ALPHA) * self.vh;
        }

        self.object_type = det.object_type;
        self.bbox = det.bbox;
        self.predicted = det.bbox;
        self.confidence = det.confidence.clamp(0.0, 1.0);
        self.state = TrackLifecycle::Active;
        self.misses = 0;
        self.hits += 1;
        self.updated_this_frame = true;
    }
}

/// Per-camera ByteTrack-style multi-object tracker.
pub struct ByteTracker {
    config: TrackerConfig,
    tracks: Vec<TrackState>,
    next_track_id: i64,
    last_timestamp: Option<DateTime<Utc>>,
}

impl ByteTracker {
    pub fn new(config: TrackerConfig) -> Self {
        Self {
            config,
            tracks: Vec::new(),
            next_track_id: 1,
            last_timestamp: None,
        }
    }

    pub fn config(&self) -> TrackerConfig {
        self.config
    }

    /// Clears all active and lost tracks (e.g., on capture reconnect or >5s gap).
    ///
    /// Preserves monotonic `next_track_id` so newly spawned tracks never collide with
    /// retired tracks from the previous session.
    pub fn reset(&mut self) {
        self.tracks.clear();
        self.last_timestamp = None;
    }

    pub fn active_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|t| t.state == TrackLifecycle::Active)
            .count()
    }

    pub fn lost_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|t| t.state == TrackLifecycle::Lost)
            .count()
    }

    fn alloc_track_id(&mut self) -> i64 {
        let id = self.next_track_id;
        self.next_track_id = if self.next_track_id >= MAX_OBSERVATION_TRACK_ID {
            1
        } else {
            self.next_track_id + 1
        };
        id
    }

    /// Updates tracker state for one captured frame and returns deduplicated [`Observation`]s.
    pub fn update(
        &mut self,
        detections: &[RawDetection],
        captured_at: DateTime<Utc>,
    ) -> Vec<Observation> {
        if let Some(prev) = self.last_timestamp {
            let delta_ms = (captured_at - prev).num_milliseconds();
            if delta_ms > self.config.max_gap_ms {
                self.reset();
            }
        }
        self.last_timestamp = Some(captured_at);

        // Predict forward every existing active & lost track.
        for track in &mut self.tracks {
            track.predict();
        }

        // Partition detections into high-confidence and low-confidence tiers.
        let mut high_indices = Vec::new();
        let mut low_indices = Vec::new();
        for (idx, det) in detections.iter().enumerate() {
            if !det.confidence.is_finite() {
                continue;
            }
            if det.confidence >= self.config.high_conf_thresh {
                high_indices.push(idx);
            } else if det.confidence >= self.config.low_conf_thresh {
                low_indices.push(idx);
            }
        }

        // ─── Stage 1: High-confidence detections <-> Active tracks ───────────
        let active_track_indices: Vec<usize> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (t.state == TrackLifecycle::Active).then_some(i))
            .collect();

        let stage1_matches = match_tracks_to_detections(
            &self.tracks,
            &active_track_indices,
            detections,
            &high_indices,
            self.config.match_iou_thresh,
            true, // allow strict high-IoU cross-class only within same weaponness
        );

        let mut matched_tracks = HashSet::new();
        let mut matched_high = HashSet::new();
        for (t_idx, d_idx) in stage1_matches {
            self.tracks[t_idx].update_from_detection(&detections[d_idx]);
            matched_tracks.insert(t_idx);
            matched_high.insert(d_idx);
        }

        // ─── Stage 2: Low-confidence detections <-> Unmatched Active tracks ──
        let unmatched_active: Vec<usize> = active_track_indices
            .iter()
            .copied()
            .filter(|t_idx| !matched_tracks.contains(t_idx))
            .collect();

        let stage2_matches = match_tracks_to_detections(
            &self.tracks,
            &unmatched_active,
            detections,
            &low_indices,
            self.config.low_conf_iou_thresh,
            false, // strict same ObjectType only for low-confidence association
        );

        for (t_idx, d_idx) in stage2_matches {
            self.tracks[t_idx].update_from_detection(&detections[d_idx]);
            matched_tracks.insert(t_idx);
        }

        // ─── Stage 3: Remaining High-confidence detections <-> Lost tracks ───
        let remaining_high: Vec<usize> = high_indices
            .iter()
            .copied()
            .filter(|d_idx| !matched_high.contains(d_idx))
            .collect();

        let lost_track_indices: Vec<usize> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (t.state == TrackLifecycle::Lost).then_some(i))
            .collect();

        let stage3_matches = match_tracks_to_detections(
            &self.tracks,
            &lost_track_indices,
            detections,
            &remaining_high,
            self.config.match_iou_thresh,
            true,
        );

        for (t_idx, d_idx) in stage3_matches {
            self.tracks[t_idx].update_from_detection(&detections[d_idx]);
            matched_tracks.insert(t_idx);
            matched_high.insert(d_idx);
        }

        // ─── Age unmatched tracks & retire expired ones ──────────────────────
        for (idx, track) in self.tracks.iter_mut().enumerate() {
            if matched_tracks.contains(&idx) {
                continue;
            }
            track.state = TrackLifecycle::Lost;
            track.misses = track.misses.saturating_add(1);
        }
        let max_age = self.config.max_age;
        self.tracks
            .retain(|t| t.state == TrackLifecycle::Active || t.misses <= max_age);

        // ─── Spawn new tracks for unmatched high-confidence detections ───────
        for d_idx in high_indices {
            if matched_high.contains(&d_idx) {
                continue;
            }
            let track_id = self.alloc_track_id();
            self.tracks
                .push(TrackState::new(track_id, &detections[d_idx]));
        }

        // ─── Collect deduplicated Observations updated on this frame ─────────
        let mut observations: Vec<Observation> = self
            .tracks
            .iter()
            .filter(|t| t.updated_this_frame)
            .map(|t| Observation {
                track_id: t.track_id,
                object_type: t.object_type,
                confidence: t.confidence,
                bbox: t.bbox,
            })
            .collect();

        observations.sort_by_key(|o| o.track_id);
        observations.dedup_by_key(|o| o.track_id);
        observations
    }
}

/// Computes optimal bipartite matching between a subset of tracks and detections using
/// the Hungarian linear assignment algorithm.
///
/// Strongly prefers same `ObjectType` (`+1.0` affinity bonus) and NEVER cross-matches a weapon
/// (`Firearm`/`Knife`) with a non-weapon (`Person`/`Backpack`/`Vehicle`).
fn match_tracks_to_detections(
    tracks: &[TrackState],
    track_indices: &[usize],
    detections: &[RawDetection],
    det_indices: &[usize],
    min_iou: f64,
    allow_same_tier_cross_class: bool,
) -> Vec<(usize, usize)> {
    const CROSS_CLASS_MIN_IOU: f64 = 0.70;
    const FORBIDDEN_COST: f64 = 1e6;

    let rows = track_indices.len();
    let cols = det_indices.len();
    if rows == 0 || cols == 0 {
        return Vec::new();
    }

    let mut cost = vec![vec![FORBIDDEN_COST; cols]; rows];
    let mut allowed = vec![vec![false; cols]; rows];

    for (r, &t_idx) in track_indices.iter().enumerate() {
        let track = &tracks[t_idx];
        for (c, &d_idx) in det_indices.iter().enumerate() {
            let det = &detections[d_idx];
            let iou = bbox_iou(&track.predicted, &det.bbox);
            let same_class = track.object_type == det.object_type;

            if same_class && iou >= min_iou {
                // Cost in [0.0, 1.0]: lower is better (1.0 - iou).
                cost[r][c] = 1.0 - iou;
                allowed[r][c] = true;
            } else if allow_same_tier_cross_class
                && !same_class
                && track.object_type.is_weapon() == det.object_type.is_weapon()
                && iou >= CROSS_CLASS_MIN_IOU
            {
                // Always worse than any valid same-class match (cost in [2.0, 3.0]).
                cost[r][c] = 3.0 - iou;
                allowed[r][c] = true;
            }
        }
    }

    let assignment = hungarian_minimize(&cost);
    let mut pairs = Vec::new();
    for (r, opt_c) in assignment.into_iter().enumerate() {
        if let Some(c) = opt_c {
            if c < cols && allowed[r][c] {
                pairs.push((track_indices[r], det_indices[c]));
            }
        }
    }
    pairs
}

/// Classic O(N^3) Hungarian / Jonker-Volgenant shortest-augmenting-path solver for rectangular
/// minimization matrices (`rows x cols`), returning `assigned_col` per row.
fn hungarian_minimize(cost: &[Vec<f64>]) -> Vec<Option<usize>> {
    let n_rows = cost.len();
    let n_cols = cost.first().map_or(0, Vec::len);
    if n_rows == 0 || n_cols == 0 {
        return vec![None; n_rows];
    }

    let transposed = n_rows > n_cols;
    let (n, m) = if transposed {
        (n_cols, n_rows)
    } else {
        (n_rows, n_cols)
    };

    // 1-indexed potentials u[0..=n], v[0..=m], column match p[0..=m], parent way[0..=m].
    let mut u = vec![0.0_f64; n + 1];
    let mut v = vec![0.0_f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];

    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];

        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;

            for j in 1..=m {
                if used[j] {
                    continue;
                }
                let cell = if transposed {
                    cost[j - 1][i0 - 1]
                } else {
                    cost[i0 - 1][j - 1]
                };
                let cur = cell - u[i0] - v[j];
                if cur < minv[j] {
                    minv[j] = cur;
                    way[j] = j0;
                }
                if minv[j] < delta {
                    delta = minv[j];
                    j1 = j;
                }
            }

            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }

        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }

    let mut result = vec![None; n_rows];
    for j in 1..=m {
        if p[j] == 0 {
            continue;
        }
        if transposed {
            // p[j] - 1 is original column, j - 1 is original row
            result[j - 1] = Some(p[j] - 1);
        } else {
            // p[j] - 1 is original row, j - 1 is original column
            result[p[j] - 1] = Some(j - 1);
        }
    }
    result
}
