use std::collections::BTreeMap;
use std::time::Instant;

use chrono::{Duration, TimeZone, Utc};
use rusqlite::Connection;
use serde_json::json;
use soc_core::*;
use soc_db::SqliteStore;
use uuid::Uuid;

fn assert_send_sync<T: Send + Sync>() {}

fn sample_digest() -> String {
    format!("sha256:{}", "b".repeat(64))
}

fn temp_db_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir()
        .join(format!("soc-db-test-{}-{}", label, Uuid::new_v4().simple()))
        .join("nested")
        .join("soc.db")
}

#[test]
fn fresh_database_is_completely_empty_and_send_sync() {
    assert_send_sync::<SqliteStore>();

    let store = SqliteStore::open_in_memory().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    assert!(store.list_cameras().unwrap().is_empty());
    assert!(store.list_rules().unwrap().is_empty());
    assert!(store.list_models().unwrap().is_empty());
    assert!(store.list_recent_logs(50).unwrap().is_empty());
    assert_eq!(
        store
            .list_tracks(&TrackFilter {
                limit: 50,
                ..Default::default()
            })
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        store
            .list_events(&EventFilter {
                limit: 50,
                ..Default::default()
            })
            .unwrap()
            .total,
        0
    );

    let dash = store.get_dashboard(now).unwrap();
    assert_eq!(dash.cameras.total, 0);
    assert_eq!(dash.tracks.active, 0);
    assert_eq!(dash.events.last24h, 0);
    assert_eq!(dash.events.hourly.len(), 24);
    assert!(dash.active_model.is_none());
}

#[test]
fn on_disk_persistence_survives_close_and_reopen_with_file_uri_prefix() {
    let db_path = temp_db_path("persist");
    let uri = format!("file:{}", db_path.display());
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();

    let zone = ZonePolygon {
        id: "z-vault".into(),
        name: "Vault".into(),
        zone_type: ZoneType::Restricted,
        color: "#ef4444".into(),
        polygon: vec![[0.1, 0.1], [0.5, 0.1], [0.5, 0.5], [0.1, 0.5]],
    };

    {
        let store = SqliteStore::open(&uri).unwrap();
        let cam = store
            .create_camera(
                CameraCreateInput {
                    id: "cam-01".into(),
                    name: "Vault Cam".into(),
                    location: Some("Basement".into()),
                    stream_url: Some("rtsp://secret:pass@10.0.0.10:554/main".into()),
                    resolution: Some("1920x1080".into()),
                    fps: Some(30),
                    orientation: Some(Orientation::FixedDome),
                    model_tier: Some(ModelTier::Yolo26sServer),
                    zones: Some(vec![zone.clone()]),
                    calibration: None,
                    edge_device: Some("jetson-01".into()),
                    snapshot: None,
                },
                t0,
            )
            .unwrap();
        assert_eq!(cam.id, "CAM-01");
        assert_eq!(cam.status, CameraStatus::Offline);
        assert!(cam.last_heartbeat.is_none());

        store
            .create_rule(
                RuleCreateInput {
                    name: "weapon_seen_only".into(),
                    description: Some("Persistent rule".into()),
                    enabled: Some(true),
                    conditions: vec![RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::Eq,
                        value: json!("knife"),
                    }],
                    action: Some(RuleAction::RaiseAlert),
                    severity: Some(Severity::High),
                    priority: Some(2),
                },
                t0,
            )
            .unwrap();

        store
            .create_model(
                ModelCreateInput {
                    id: "weapon-yolo26-v1".into(),
                    variant: "yolo26n".into(),
                    tier: "edge".into(),
                    formats: Some(vec!["onnx".into()]),
                    status: Some(ModelStatus::Active),
                    metrics: Some(BTreeMap::from([("mAP50".into(), 0.93)])),
                    trained_at: Some(t0),
                    dataset_size: Some(15_000),
                    notes: Some("Production weights".into()),
                },
                t0,
            )
            .unwrap();

        store
            .append_log(LogLevel::Info, "storage", "database initialized", t0)
            .unwrap();
    }

    // Reopen fresh handle to verify real SQLite disk persistence
    {
        let reopened = SqliteStore::open(&db_path).unwrap();
        let cam = reopened.get_camera("CAM-01").unwrap().unwrap();
        assert_eq!(cam.name, "Vault Cam");
        assert_eq!(cam.stream_url, "rtsp://secret:pass@10.0.0.10:554/main");
        assert_eq!(cam.zones, vec![zone]);
        assert_eq!(cam.edge_device.as_deref(), Some("jetson-01"));

        let detail = reopened.get_camera_detail("CAM-01").unwrap().unwrap();
        assert_eq!(detail.camera.stream_url, "");

        let rules = reopened.list_rules().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name, "weapon_seen_only");

        let models = reopened.list_models().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].status, ModelStatus::Active);
        assert_eq!(models[0].metrics.get("mAP50"), Some(&0.93));

        let logs = reopened.list_recent_logs(10).unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].message, "database initialized");
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}

#[test]
fn ingest_coordinator_four_frame_confirmation_miss_reset_and_camera_isolation_in_sqlite() {
    let db_path = temp_db_path("ingest");
    let store = SqliteStore::open(&db_path).unwrap();
    let coordinator = IngestCoordinator::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 13, 0, 0).unwrap();

    for cam_id in ["CAM-A", "CAM-B"] {
        store
            .upsert_ingest_camera(
                IngestCameraRegisterInput {
                    camera_id: cam_id.into(),
                    name: cam_id.into(),
                    location: Some("Lab".into()),
                    stream_url: format!("rtsp://127.0.0.1:8554/{}", cam_id.to_lowercase()),
                    resolution: Some("1280x720".into()),
                    fps: Some(25),
                    model_tier: Some(ModelTier::Yolo26nEdge),
                },
                t0,
            )
            .unwrap();
    }

    // Add restricted zone on CAM-A
    store
        .patch_camera(
            "CAM-A",
            CameraPatchInput {
                zones: Some(vec![ZonePolygon {
                    id: "z-res".into(),
                    name: "Restricted Lab".into(),
                    zone_type: ZoneType::Restricted,
                    color: "#ef4444".into(),
                    polygon: vec![[0.1, 0.1], [0.6, 0.1], [0.6, 0.6], [0.1, 0.6]],
                }]),
                ..Default::default()
            },
        )
        .unwrap();

    let p3_rule = store
        .create_rule(
            RuleCreateInput {
                name: "weapon_in_restricted_zone".into(),
                description: Some("Armed person in restricted zone".into()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::In,
                        value: json!(["firearm", "knife"]),
                    },
                    RuleCondition {
                        field: RuleField::AssociatedPerson,
                        op: RuleOp::Exists,
                        value: json!(true),
                    },
                    RuleCondition {
                        field: RuleField::ZoneType,
                        op: RuleOp::Eq,
                        value: json!("restricted"),
                    },
                ],
                action: Some(RuleAction::EscalateImmediately),
                severity: Some(Severity::Critical),
                priority: Some(3),
            },
            t0,
        )
        .unwrap();

    store
        .create_rule(
            RuleCreateInput {
                name: "weapon_seen_only".into(),
                description: Some("Unassociated weapon".into()),
                enabled: Some(true),
                conditions: vec![RuleCondition {
                    field: RuleField::ObjectType,
                    op: RuleOp::Eq,
                    value: json!("knife"),
                }],
                action: Some(RuleAction::RaiseAlert),
                severity: Some(Severity::Suspicious),
                priority: Some(1),
            },
            t0,
        )
        .unwrap();
    invalidate_rules_cache();

    let session = Uuid::new_v4().to_string();
    let person = Observation {
        track_id: 1,
        object_type: ObjectType::Person,
        confidence: 0.90,
        bbox: BBox {
            x: 0.30,
            y: 0.30,
            w: 0.10,
            h: 0.20,
        },
    };
    let knife = Observation {
        track_id: 2,
        object_type: ObjectType::Knife,
        confidence: 0.87,
        bbox: BBox {
            x: 0.38,
            y: 0.35,
            w: 0.05,
            h: 0.05,
        },
    };

    let mut clock = t0;
    let mut send = |cam: &str, frame_id: u64, obs: Vec<Observation>| {
        clock += Duration::milliseconds(200);
        let payload = IngestPayload {
            kind: "observations".into(),
            camera_id: cam.into(),
            session_id: session.clone(),
            frame_id,
            captured_at: clock.to_rfc3339(),
            model: sample_digest(),
            observations: obs,
            telemetry: None,
        };
        coordinator.ingest(&store, &payload, clock, None)
    };

    // Frames 0, 1, 2 on CAM-A -> no alert yet
    for frame in 0..3 {
        assert!(send("CAM-A", frame, vec![person.clone(), knife.clone()])
            .unwrap()
            .events_fired
            .is_empty());
    }
    // Duplicate frame 2 rejected
    assert_eq!(
        send("CAM-A", 2, vec![person.clone(), knife.clone()]),
        Err(IngestError::DuplicateFrame)
    );
    // Camera B frame 0 is isolated
    assert!(send("CAM-B", 0, vec![knife.clone()])
        .unwrap()
        .events_fired
        .is_empty());

    // Frame 3 on CAM-A -> 4th consecutive frame fires weapon_in_restricted_zone + escalates track!
    let cam_a_fire = send("CAM-A", 3, vec![person.clone(), knife.clone()]).unwrap();
    assert_eq!(cam_a_fire.events_fired.len(), 1);
    let evt_id = cam_a_fire.events_fired[0].clone();

    // Attach real evidence snapshot and camera snapshot
    let updated_evt = store
        .attach_event_snapshot(&evt_id, &format!("/api/evidence/{evt_id}/snapshot.jpg"))
        .unwrap();
    assert_eq!(
        updated_evt.evidence.snapshot.as_deref(),
        Some(format!("/api/evidence/{evt_id}/snapshot.jpg").as_str())
    );
    store
        .update_camera_snapshot("CAM-A", "/api/evidence/cameras/CAM-A.jpg")
        .unwrap();

    // Miss on CAM-B resets confirmation; needs 4 fresh consecutive frames
    assert!(send("CAM-B", 1, vec![]).unwrap().events_fired.is_empty());
    for frame in 2..5 {
        assert!(send("CAM-B", frame, vec![knife.clone()])
            .unwrap()
            .events_fired
            .is_empty());
    }
    let cam_b_fire = send("CAM-B", 5, vec![knife]).unwrap();
    assert_eq!(cam_b_fire.events_fired.len(), 1);

    // Close and reopen SQLite DB and verify all events, tracks, rule hits, and heartbeats persisted
    drop(store);
    let reopened = SqliteStore::open(&db_path).unwrap();

    let evt = reopened.get_event(&evt_id).unwrap().unwrap();
    assert_eq!(evt.event_type, "weapon_person_association");
    assert_eq!(evt.severity, Severity::Critical);
    assert_eq!(evt.frames_confirmed, 4);
    assert_eq!(evt.rule_id.as_deref(), Some(p3_rule.id.as_str()));
    assert!(evt.evidence.snapshot.is_some());

    let rules = reopened.list_rules().unwrap();
    let persisted_p3 = rules.iter().find(|r| r.id == p3_rule.id).unwrap();
    assert_eq!(persisted_p3.hits, 1);
    assert!(persisted_p3.last_triggered.is_some());

    let escalated = reopened
        .list_tracks(&TrackFilter {
            status: Some(TrackStatus::Escalated),
            camera_id: Some("CAM-A".into()),
            object_type: Some("knife".into()),
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(escalated.total, 1);

    let cam_a = reopened.get_camera("CAM-A").unwrap().unwrap();
    assert_eq!(cam_a.status, CameraStatus::Online);
    assert!(cam_a.last_heartbeat.is_some());
    assert_eq!(
        cam_a.snapshot.as_deref(),
        Some("/api/evidence/cameras/CAM-A.jpg")
    );

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}

#[test]
fn camera_delete_historical_conflict_event_patch_models_and_bounded_logs() {
    let store = SqliteStore::open_in_memory().unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 16, 0, 0).unwrap();

    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-99".into(),
                name: "Loading Dock".into(),
                location: Some("East Wing".into()),
                stream_url: Some("rtsp://127.0.0.1:8554/dock".into()),
                resolution: None,
                fps: None,
                orientation: None,
                model_tier: None,
                zones: None,
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            t0,
        )
        .unwrap();

    let trk = store
        .create_track(NewTrack {
            id: "trk-99".into(),
            camera_id: "CAM-99".into(),
            track_num: 1,
            object_type: "person".into(),
            confidence: 0.91,
            frames_confirmed: 4,
            status: TrackStatus::Active,
            current_zone: Some("Dock".into()),
            bbox: BBox {
                x: 0.2,
                y: 0.2,
                w: 0.1,
                h: 0.2,
            },
            trail: vec![TrailPoint { x: 0.25, y: 0.3 }],
            first_seen: t0,
            last_seen: t0,
        })
        .unwrap();

    store
        .create_event(SecurityEvent {
            id: "EVT-1".into(),
            camera_id: "CAM-99".into(),
            event_type: "zone_intrusion".into(),
            severity: Severity::High,
            object: Some("person".into()),
            person_track: Some(1),
            confidence: 0.91,
            zone: Some("Dock".into()),
            model: sample_digest(),
            timestamp: t0,
            frames_confirmed: 4,
            summary: "100% real intrusion at Dock_1".into(),
            evidence: Evidence::default(),
            status: EventStatus::Open,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: None,
            rule_id: None,
        })
        .unwrap();

    // Filter with SQL LIKE wildcards (`100%` and `_1`) escaped properly
    let found = store
        .list_events(&EventFilter {
            status: Some(EventStatusFilter::Actionable),
            q: Some("100% real".into()),
            limit: 20,
            offset: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found.total, 1);

    let not_wildcard = store
        .list_events(&EventFilter {
            q: Some("100X real".into()),
            limit: 20,
            offset: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(not_wildcard.total, 0);

    // Event patch: set notes, preserve notes on Absent, clear notes on Null
    let patched1 = store
        .patch_event(
            "EVT-1",
            EventPatchInput {
                status: Some(EventStatus::Acknowledged),
                notes: NullablePatch::Value("Investigating".into()),
            },
            "op.alice",
            t0 + Duration::seconds(5),
        )
        .unwrap();
    assert_eq!(patched1.status, EventStatus::Acknowledged);
    assert_eq!(patched1.acknowledged_by.as_deref(), Some("op.alice"));
    assert!(patched1.acknowledged_at.is_some());
    assert_eq!(patched1.notes.as_deref(), Some("Investigating"));

    let patched2 = store
        .patch_event(
            "EVT-1",
            EventPatchInput {
                status: Some(EventStatus::Escalated),
                notes: NullablePatch::Absent,
            },
            "op.bob",
            t0 + Duration::seconds(10),
        )
        .unwrap();
    assert_eq!(patched2.notes.as_deref(), Some("Investigating"));

    let patched3 = store
        .patch_event(
            "EVT-1",
            EventPatchInput {
                status: None,
                notes: NullablePatch::Null,
            },
            "op.bob",
            t0 + Duration::seconds(15),
        )
        .unwrap();
    assert_eq!(patched3.notes, None);

    // Track detail includes related event
    let trk_detail = store.get_track_detail(&trk.id).unwrap().unwrap();
    assert_eq!(trk_detail.related_events.len(), 1);
    assert_eq!(trk_detail.related_events[0].id, "EVT-1");

    // Delete camera ends active tracks & reserves ID because of historical evidence
    store.delete_camera("CAM-99").unwrap();
    assert_eq!(
        store.get_track(&trk.id).unwrap().unwrap().status,
        TrackStatus::Ended
    );
    let reuse = store.create_camera(
        CameraCreateInput {
            id: "CAM-99".into(),
            name: "Reused".into(),
            location: None,
            stream_url: None,
            resolution: None,
            fps: None,
            orientation: None,
            model_tier: None,
            zones: None,
            calibration: None,
            edge_device: None,
            snapshot: None,
        },
        t0,
    );
    assert!(matches!(reuse, Err(StoreError::Conflict(_))));

    // Model atomic promotion archives previous active model
    store
        .create_model(
            ModelCreateInput {
                id: "m-1".into(),
                variant: "yolo26n".into(),
                tier: "edge".into(),
                formats: Some(vec!["onnx".into()]),
                status: Some(ModelStatus::Active),
                metrics: None,
                trained_at: Some(t0),
                dataset_size: None,
                notes: None,
            },
            t0,
        )
        .unwrap();
    store
        .create_model(
            ModelCreateInput {
                id: "m-2".into(),
                variant: "yolo26s".into(),
                tier: "server".into(),
                formats: Some(vec!["onnx".into()]),
                status: Some(ModelStatus::Shadow),
                metrics: None,
                trained_at: Some(t0 + Duration::minutes(10)),
                dataset_size: None,
                notes: None,
            },
            t0 + Duration::minutes(10),
        )
        .unwrap();
    store.patch_model_status("m-2", ModelStatus::Active).unwrap();
    let models = store.list_models().unwrap();
    assert_eq!(models[0].id, "m-2");
    assert_eq!(models[0].status, ModelStatus::Active);
    assert_eq!(models[1].id, "m-1");
    assert_eq!(models[1].status, ModelStatus::Archived);

    // System logs bounded at 400 rows trimming down to 350 newest
    for i in 0..405 {
        store
            .append_log(
                LogLevel::Info,
                "ingest",
                &format!("msg-{i}"),
                t0 + Duration::milliseconds(i),
            )
            .unwrap();
    }
    let all_logs = store.list_recent_logs(500).unwrap();
    assert_eq!(all_logs.len(), 354); // trimmed at 401 -> 350, then +4 more (402..405) = 354
    assert_eq!(all_logs[0].message, "msg-404");

    // Dashboard aggregation
    let dash = store.get_dashboard(t0 + Duration::hours(1)).unwrap();
    assert_eq!(dash.events.last24h, 1);
    assert_eq!(dash.events.hourly.len(), 24);
    assert_eq!(dash.active_model.as_ref().unwrap().id, "m-2");
    assert_eq!(dash.system_logs.len(), 18);
}

#[test]
fn upsert_partial_update_rule_crud_event_detail_and_not_found_errors() {
    let db_path = temp_db_path("crud");
    let store = SqliteStore::open(&db_path).unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 18, 0, 0).unwrap();

    // Upsert create then partial upsert update preserves existing zones and omitted fields
    let zone = ZonePolygon {
        id: "z-1".into(),
        name: "Entry".into(),
        zone_type: ZoneType::Flow,
        color: "#f59e0b".into(),
        polygon: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
    };
    store
        .upsert_ingest_camera(
            IngestCameraRegisterInput {
                camera_id: "cam-05".into(),
                name: "Front Entry".into(),
                location: Some("Lobby".into()),
                stream_url: "rtsp://127.0.0.1:8554/front".into(),
                resolution: Some("1920x1080".into()),
                fps: Some(30),
                model_tier: Some(ModelTier::Yolo26sServer),
            },
            t0,
        )
        .unwrap();
    store
        .patch_camera(
            "CAM-05",
            CameraPatchInput {
                status: Some(CameraStatus::Online),
                zones: Some(vec![zone.clone()]),
                ..Default::default()
            },
        )
        .unwrap();
    let updated = store
        .upsert_ingest_camera(
            IngestCameraRegisterInput {
                camera_id: "CAM-05".into(),
                name: "Front Entry HD".into(),
                location: None,
                stream_url: "rtsp://127.0.0.1:8554/front_hd".into(),
                resolution: None,
                fps: None,
                model_tier: None,
            },
            t0 + Duration::seconds(10),
        )
        .unwrap();
    assert_eq!(updated.name, "Front Entry HD");
    assert_eq!(updated.location, "Lobby");
    assert_eq!(updated.resolution, "1920x1080");
    assert_eq!(updated.fps, 30);
    assert_eq!(updated.model_tier, ModelTier::Yolo26sServer);
    assert_eq!(updated.status, CameraStatus::Offline);
    assert_eq!(updated.zones, vec![zone]);

    // Rule create -> patch -> delete -> 404
    let rule = store
        .create_rule(
            RuleCreateInput {
                name: "loitering_detection".into(),
                description: Some("Dwell alert".into()),
                enabled: Some(true),
                conditions: vec![RuleCondition {
                    field: RuleField::ZoneDwellSeconds,
                    op: RuleOp::Gt,
                    value: json!(30),
                }],
                action: Some(RuleAction::NotifySecurity),
                severity: Some(Severity::Suspicious),
                priority: Some(1),
            },
            t0,
        )
        .unwrap();
    let patched_rule = store
        .patch_rule(
            &rule.id,
            RulePatchInput {
                enabled: Some(false),
                priority: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!patched_rule.enabled);
    assert_eq!(patched_rule.priority, 2);
    assert!(store.list_enabled_rules().unwrap().is_empty());
    store.delete_rule(&rule.id).unwrap();
    assert!(matches!(
        store.delete_rule(&rule.id),
        Err(StoreError::NotFound(_))
    ));

    // Event detail includes camera summary and related events excluding self
    for (idx, eid) in ["EVT-A", "EVT-B"].iter().enumerate() {
        store
            .create_event(SecurityEvent {
                id: (*eid).into(),
                camera_id: "CAM-05".into(),
                event_type: "person_detection".into(),
                severity: Severity::Info,
                object: Some("person".into()),
                person_track: Some(1),
                confidence: 0.85,
                zone: Some("Entry".into()),
                model: sample_digest(),
                timestamp: t0 + Duration::seconds(idx as i64),
                frames_confirmed: 3,
                summary: format!("Event {eid}"),
                evidence: Evidence::default(),
                status: EventStatus::Open,
                acknowledged_by: None,
                acknowledged_at: None,
                notes: None,
                rule_id: None,
            })
            .unwrap();
    }
    let detail = store.get_event_detail("EVT-B").unwrap().unwrap();
    assert_eq!(detail.event.id, "EVT-B");
    assert_eq!(detail.camera.as_ref().unwrap().zones.len(), 1);
    assert_eq!(detail.related.len(), 1);
    assert_eq!(detail.related[0].id, "EVT-A");

    // 404 contracts
    assert!(matches!(
        store.patch_camera(
            "NO-SUCH",
            CameraPatchInput {
                fps: Some(15),
                ..Default::default()
            }
        ),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.patch_model_status("no-such-model", ModelStatus::Active),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.attach_event_snapshot("NO-SUCH-EVT", "/api/evidence/x.jpg"),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.update_camera_snapshot("NO-SUCH-CAM", "/api/evidence/cameras/x.jpg"),
        Err(StoreError::NotFound(_))
    ));

    // Verify WAL mode is active on the on-disk database
    let wal_file = std::path::PathBuf::from(format!("{}-wal", db_path.display()));
    assert!(wal_file.exists(), "expected SQLite WAL journal file to exist");

    drop(store);
    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}

// ─── Performance & New Production Feature Integration Tests ──────────────────

#[test]
fn sql_aggregated_dashboard_exact_parity_across_1000_events_and_latency() {
    let db_path = temp_db_path("dash1000");
    let store = SqliteStore::open(&db_path).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 15, 30, 0).unwrap();

    // Create 3 cameras in mixed states + telemetry
    for (id, status, has_tel) in [
        ("CAM-1", CameraStatus::Online, true),
        ("CAM-2", CameraStatus::Degraded, false),
        ("CAM-3", CameraStatus::Offline, false),
    ] {
        store
            .create_camera(
                CameraCreateInput {
                    id: id.into(),
                    name: id.into(),
                    location: Some("Perimeter".into()),
                    stream_url: Some(format!("rtsp://127.0.0.1:8554/{}", id.to_lowercase())),
                    resolution: None,
                    fps: None,
                    orientation: None,
                    model_tier: None,
                    zones: None,
                    calibration: None,
                    edge_device: None,
                    snapshot: None,
                },
                now - Duration::days(2),
            )
            .unwrap();
        store
            .patch_camera(
                id,
                CameraPatchInput {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
        if has_tel {
            store
                .update_camera_metrics(
                    id,
                    &WorkerTelemetry {
                        inference_ms: 9.8,
                        fps: 29.5,
                        frames_dropped: 1,
                    },
                )
                .unwrap();
        }
    }

    // Insert 1,000 events spanning 26 hours (both outside and inside 24h, across UTC midnight,
    // all 4 severities, all 5 statuses, with realistic JSON evidence payloads)
    let severities = [
        Severity::Info,
        Severity::Suspicious,
        Severity::High,
        Severity::Critical,
    ];
    let statuses = [
        EventStatus::Open,
        EventStatus::Acknowledged,
        EventStatus::Dismissed,
        EventStatus::Escalated,
        EventStatus::Resolved,
    ];
    let mut all_events = Vec::with_capacity(1000);
    for i in 0..1000i64 {
        // Spread from now - 26h up to now (93.6s apart, deterministic, strictly increasing)
        let ts = now - Duration::seconds((999 - i) * 94);
        let sev = severities[(i as usize) % severities.len()];
        let status = statuses[(i as usize) % statuses.len()];
        let conf = 0.50 + ((i % 49) as f64) * 0.01;
        let evt = SecurityEvent {
            id: format!("EVT-{i:04}"),
            camera_id: "CAM-1".into(),
            event_type: "zone_intrusion".into(),
            severity: sev,
            object: Some("person".into()),
            person_track: Some(100 + i),
            confidence: conf,
            zone: Some("Vault".into()),
            model: sample_digest(),
            timestamp: ts,
            frames_confirmed: 3,
            summary: format!("Synthetic load test event #{i}"),
            evidence: Evidence {
                snapshot: Some(format!("/api/evidence/EVT-{i:04}/snapshot.jpg")),
                clip: None,
                artifacts: vec![format!("/api/evidence/EVT-{i:04}/snapshot.jpg")],
                detections: vec![Detection {
                    object: "person".into(),
                    confidence: conf,
                    bbox: BBox {
                        x: 0.2,
                        y: 0.2,
                        w: 0.1,
                        h: 0.3,
                    },
                }],
                trail: vec![TrailPoint { x: 0.25, y: 0.35 }; 12],
            },
            status,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: None,
            rule_id: None,
        };
        store.create_event(evt.clone()).unwrap();
        all_events.push(evt);
    }

    // Measure SQL-aggregated get_dashboard latency
    let t_start = Instant::now();
    let sql_dash = store.get_dashboard(now).unwrap();
    let elapsed_ms = t_start.elapsed().as_secs_f64() * 1000.0;
    println!("SQL-aggregated get_dashboard over 1,000 events: {elapsed_ms:.2} ms");
    assert!(
        elapsed_ms < 250.0,
        "expected fast SQL-aggregated dashboard (<250ms), took {elapsed_ms:.2}ms"
    );

    // Build exact reference DashboardData via in-memory `build_dashboard_data`
    let day_ago = now - Duration::hours(24);
    let events_24h: Vec<SecurityEvent> = all_events
        .iter()
        .filter(|e| e.timestamp >= day_ago)
        .cloned()
        .collect();
    let mut open_by_severity = BTreeMap::new();
    for evt in all_events.iter().filter(|e| e.status == EventStatus::Open) {
        *open_by_severity
            .entry(evt.severity.as_str().to_string())
            .or_insert(0) += 1;
    }
    let mut recent = all_events.clone();
    recent.reverse(); // inserted strictly ascending by timestamp
    recent.truncate(14);

    let mut open_crit: Vec<SecurityEvent> = all_events
        .iter()
        .rev()
        .filter(|e| e.status == EventStatus::Open && e.severity == Severity::Critical)
        .take(5)
        .cloned()
        .collect();
    let open_high: Vec<SecurityEvent> = all_events
        .iter()
        .rev()
        .filter(|e| e.status == EventStatus::Open && e.severity == Severity::High)
        .take(5)
        .cloned()
        .collect();
    open_crit.extend(open_high);

    let ref_dash = build_dashboard_data(
        store.list_cameras().unwrap(),
        0,
        vec![],
        events_24h,
        open_by_severity,
        recent,
        open_crit,
        vec![],
        None,
        now,
    );

    assert_eq!(sql_dash, ref_dash);
    assert_eq!(sql_dash.events.hourly.len(), 24);
    assert!(sql_dash.events.last24h > 900);
    assert!(sql_dash.events.last24h < 1000);
    assert!(sql_dash.cameras.list[0].telemetry.is_some());

    drop(store);
    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}

#[test]
fn batch_update_tracks_camera_telemetry_and_legacy_schema_migration() {
    let db_path = temp_db_path("migrate_batch");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();

    // Simulate a legacy DB created before the `cameras.telemetry` column existed
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cameras (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                location TEXT NOT NULL,
                stream_url TEXT NOT NULL,
                resolution TEXT NOT NULL,
                fps INTEGER NOT NULL DEFAULT 25,
                orientation TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'offline',
                model_tier TEXT NOT NULL DEFAULT 'yolo26n-edge',
                zones TEXT NOT NULL DEFAULT '[]',
                calibration TEXT NOT NULL DEFAULT '{}',
                edge_device TEXT,
                snapshot TEXT,
                last_heartbeat TEXT,
                created_at TEXT NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cameras (id, name, location, stream_url, resolution, fps, orientation, status, model_tier, zones, calibration, edge_device, snapshot, last_heartbeat, created_at)
             VALUES ('CAM-LEGACY', 'Legacy Gate', 'West', 'rtsp://127.0.0.1:8554/west', '1920x1080', 25, 'fixed-dome', 'offline', 'yolo26n-edge', '[]', '{}', NULL, NULL, NULL, ?1)",
            rusqlite::params![t0.to_rfc3339()],
        )
        .unwrap();
    }

    // Opening with SqliteStore runs idempotent migration and preserves existing camera
    {
        let store = SqliteStore::open(&db_path).unwrap();
        let legacy = store.get_camera("CAM-LEGACY").unwrap().unwrap();
        assert_eq!(legacy.name, "Legacy Gate");
        assert!(legacy.telemetry.is_none());

        let metrics = WorkerTelemetry {
            inference_ms: 12.75,
            fps: 24.5,
            frames_dropped: 4,
        };
        store.update_camera_metrics("CAM-LEGACY", &metrics).unwrap();

        // Create 5 active tracks and update ALL of them in one batch_update_tracks transaction
        let mut updates = Vec::new();
        for i in 1..=5i64 {
            let id = format!("trk-b-{i}");
            store
                .create_track(NewTrack {
                    id: id.clone(),
                    camera_id: "CAM-LEGACY".into(),
                    track_num: i,
                    object_type: "person".into(),
                    confidence: 0.5,
                    frames_confirmed: 1,
                    status: TrackStatus::Active,
                    current_zone: None,
                    bbox: BBox::default(),
                    trail: vec![],
                    first_seen: t0,
                    last_seen: t0,
                })
                .unwrap();
            updates.push(TrackUpdate {
                db_id: id,
                confidence: 0.90 + (i as f64) * 0.01,
                frames_confirmed: 4,
                bbox: BBox {
                    x: 0.1 * i as f64,
                    y: 0.2,
                    w: 0.1,
                    h: 0.2,
                },
                trail: vec![TrailPoint { x: 0.15, y: 0.3 }],
                current_zone: Some("Vault".into()),
                status: if i == 5 {
                    TrackStatus::Escalated
                } else {
                    TrackStatus::Active
                },
                last_seen: t0 + Duration::seconds(i),
            });
        }
        store.batch_update_tracks(&updates).unwrap();
    }

    // Reopen to confirm persistence across close/reopen
    {
        let reopened = SqliteStore::open(&db_path).unwrap();
        let cam = reopened.get_camera("CAM-LEGACY").unwrap().unwrap();
        assert_eq!(
            cam.telemetry,
            Some(WorkerTelemetry {
                inference_ms: 12.75,
                fps: 24.5,
                frames_dropped: 4,
            })
        );
        let t5 = reopened.get_track("trk-b-5").unwrap().unwrap();
        assert_eq!(t5.status, TrackStatus::Escalated);
        assert_eq!(t5.frames_confirmed, 4);
        assert_eq!(t5.current_zone.as_deref(), Some("Vault"));
        assert!((t5.confidence - 0.95).abs() < 1e-9);
    }

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}

#[test]
fn webhooks_audit_logs_watchdog_and_retention_pruning_in_sqlite() {
    let db_path = temp_db_path("features");
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 16, 0, 0).unwrap();

    // 1. Webhook CRUD + tri-state secret patch + delivery recording across close/reopen
    let wh_id = {
        let store = SqliteStore::open(&db_path).unwrap();
        let created = store
            .create_webhook(
                WebhookCreateInput {
                    name: "SIEM Webhook".into(),
                    url: "https://hooks.example.com/soc".into(),
                    enabled: Some(true),
                    min_severity: Some(Severity::High),
                    event_types: vec!["weapon_person_association".into(), "zone_intrusion".into()],
                    secret: Some("whsec_initial".into()),
                },
                t0,
            )
            .unwrap();
        assert_eq!(created.secret.as_deref(), Some("whsec_initial"));
        assert_eq!(created.event_types.len(), 2);

        // Absent secret preserves existing secret
        let p1 = store
            .patch_webhook(
                &created.id,
                WebhookPatchInput {
                    name: Some("SIEM Primary".into()),
                    event_types: Some(vec!["weapon_person_association".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p1.name, "SIEM Primary");
        assert_eq!(p1.secret.as_deref(), Some("whsec_initial"));
        assert_eq!(p1.event_types, vec!["weapon_person_association".to_string()]);

        // Explicit Null clears secret
        let p2 = store
            .patch_webhook(
                &created.id,
                WebhookPatchInput {
                    secret: NullablePatch::Null,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(p2.secret.is_none());

        // Delivery recording tracks success and failure counts
        store
            .record_webhook_delivery(&created.id, Some(200), None, t0 + Duration::seconds(5))
            .unwrap();
        store
            .record_webhook_delivery(
                &created.id,
                Some(503),
                Some("downstream unavailable"),
                t0 + Duration::seconds(10),
            )
            .unwrap();
        created.id
    };

    let store = SqliteStore::open(&db_path).unwrap();
    let loaded = store.get_webhook(&wh_id).unwrap().unwrap();
    assert_eq!(loaded.name, "SIEM Primary");
    assert!(loaded.secret.is_none());
    assert_eq!(loaded.delivery_count, 2);
    assert_eq!(loaded.failure_count, 1);
    assert_eq!(loaded.last_status, Some(503));
    assert_eq!(loaded.last_error.as_deref(), Some("downstream unavailable"));
    assert_eq!(store.list_webhooks().unwrap().len(), 1);
    store.delete_webhook(&wh_id).unwrap();
    assert!(matches!(
        store.delete_webhook(&wh_id),
        Err(StoreError::NotFound(_))
    ));

    // 2. Audit logs filtering & pagination
    store
        .append_audit_log("op.alice", "create", "camera", "CAM-1", Some("initial"), t0)
        .unwrap();
    store
        .append_audit_log(
            "op.bob",
            "update",
            "event",
            "EVT-1",
            Some("resolved"),
            t0 + Duration::seconds(1),
        )
        .unwrap();
    store
        .append_audit_log(
            "op.alice",
            "delete",
            "webhook",
            &wh_id,
            None,
            t0 + Duration::seconds(2),
        )
        .unwrap();

    let all_audit = store
        .list_audit_logs(&AuditLogFilter {
            limit: 2,
            offset: 0,
            resource_type: None,
            actor: None,
        })
        .unwrap();
    assert_eq!(all_audit.total, 3);
    assert_eq!(all_audit.items.len(), 2);
    assert_eq!(all_audit.items[0].action, "delete"); // newest first

    let filtered_audit = store
        .list_audit_logs(&AuditLogFilter {
            limit: 10,
            offset: 0,
            resource_type: Some("camera".into()),
            actor: Some("op.alice".into()),
        })
        .unwrap();
    assert_eq!(filtered_audit.total, 1);
    assert_eq!(filtered_audit.items[0].resource_id, "CAM-1");

    // 3. Heartbeat watchdog (`mark_stale_cameras`)
    for id in ["CAM-FRESH", "CAM-DEGRADE", "CAM-OFFLINE", "CAM-NO-HB"] {
        store
            .create_camera(
                CameraCreateInput {
                    id: id.into(),
                    name: id.into(),
                    location: None,
                    stream_url: None,
                    resolution: None,
                    fps: None,
                    orientation: None,
                    model_tier: None,
                    zones: None,
                    calibration: None,
                    edge_device: None,
                    snapshot: None,
                },
                t0,
            )
            .unwrap();
    }
    let check_ts = t0 + Duration::seconds(300);
    store
        .touch_camera_heartbeat("CAM-FRESH", check_ts - Duration::seconds(5))
        .unwrap();
    store
        .touch_camera_heartbeat("CAM-DEGRADE", check_ts - Duration::seconds(45))
        .unwrap();
    store
        .touch_camera_heartbeat("CAM-OFFLINE", check_ts - Duration::seconds(120))
        .unwrap();

    let transitions = store.mark_stale_cameras(check_ts, 30, 90).unwrap();
    assert_eq!(
        transitions,
        vec![
            CameraHealthTransition {
                camera_id: "CAM-DEGRADE".into(),
                from_status: CameraStatus::Online,
                to_status: CameraStatus::Degraded,
            },
            CameraHealthTransition {
                camera_id: "CAM-OFFLINE".into(),
                from_status: CameraStatus::Online,
                to_status: CameraStatus::Offline,
            },
        ]
    );
    // Idempotent second run
    assert!(store.mark_stale_cameras(check_ts, 30, 90).unwrap().is_empty());
    // Advancing +60s transitions CAM-DEGRADE -> Offline and CAM-FRESH -> Degraded
    let transitions_2 = store
        .mark_stale_cameras(check_ts + Duration::seconds(60), 30, 90)
        .unwrap();
    assert_eq!(
        transitions_2,
        vec![
            CameraHealthTransition {
                camera_id: "CAM-DEGRADE".into(),
                from_status: CameraStatus::Degraded,
                to_status: CameraStatus::Offline,
            },
            CameraHealthTransition {
                camera_id: "CAM-FRESH".into(),
                from_status: CameraStatus::Online,
                to_status: CameraStatus::Degraded,
            },
        ]
    );

    // 4. Retention pruning (`prune_old_data`) preserves open/ack/escalated events & active tracks
    let old_ts = t0 - Duration::days(45);
    let recent_ts = t0 - Duration::days(3);

    for (tid, st, ts) in [
        ("trk-old-ended", TrackStatus::Ended, old_ts),
        ("trk-old-active", TrackStatus::Active, old_ts),
        ("trk-old-escalated", TrackStatus::Escalated, old_ts),
        ("trk-recent-ended", TrackStatus::Ended, recent_ts),
    ] {
        store
            .create_track(NewTrack {
                id: tid.into(),
                camera_id: "CAM-FRESH".into(),
                track_num: 1,
                object_type: "person".into(),
                confidence: 0.9,
                frames_confirmed: 3,
                status: st,
                current_zone: None,
                bbox: BBox::default(),
                trail: vec![],
                first_seen: ts,
                last_seen: ts,
            })
            .unwrap();
    }

    for (eid, st, ts) in [
        ("EVT-OLD-RESOLVED", EventStatus::Resolved, old_ts),
        ("EVT-OLD-DISMISSED", EventStatus::Dismissed, old_ts),
        ("EVT-OLD-OPEN", EventStatus::Open, old_ts),
        ("EVT-OLD-ACK", EventStatus::Acknowledged, old_ts),
        ("EVT-OLD-ESCALATED", EventStatus::Escalated, old_ts),
        ("EVT-RECENT-RESOLVED", EventStatus::Resolved, recent_ts),
    ] {
        store
            .create_event(SecurityEvent {
                id: eid.into(),
                camera_id: "CAM-FRESH".into(),
                event_type: "zone_intrusion".into(),
                severity: Severity::High,
                object: Some("person".into()),
                person_track: None,
                confidence: 0.9,
                zone: None,
                model: sample_digest(),
                timestamp: ts,
                frames_confirmed: 3,
                summary: eid.into(),
                evidence: Evidence::default(),
                status: st,
                acknowledged_by: None,
                acknowledged_at: None,
                notes: None,
                rule_id: None,
            })
            .unwrap();
    }

    store
        .append_audit_log("op.alice", "old_action", "camera", "CAM-OLD", None, old_ts)
        .unwrap();

    let report = store.prune_old_data(30, t0).unwrap();
    assert_eq!(report.ended_tracks_deleted, 1);
    assert_eq!(report.events_deleted, 2);
    assert_eq!(report.audit_logs_deleted, 1);
    assert_eq!(
        report.evidence_event_ids,
        vec![
            "EVT-OLD-DISMISSED".to_string(),
            "EVT-OLD-RESOLVED".to_string()
        ]
    );

    assert!(store.get_track("trk-old-ended").unwrap().is_none());
    assert!(store.get_track("trk-old-active").unwrap().is_some());
    assert!(store.get_track("trk-old-escalated").unwrap().is_some());
    assert!(store.get_track("trk-recent-ended").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-RESOLVED").unwrap().is_none());
    assert!(store.get_event("EVT-OLD-DISMISSED").unwrap().is_none());
    assert!(store.get_event("EVT-OLD-OPEN").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-ACK").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-ESCALATED").unwrap().is_some());
    assert!(store.get_event("EVT-RECENT-RESOLVED").unwrap().is_some());

    drop(store);
    let _ = std::fs::remove_dir_all(db_path.parent().unwrap().parent().unwrap());
}
