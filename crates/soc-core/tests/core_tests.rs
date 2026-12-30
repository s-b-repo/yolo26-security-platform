use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::{Duration, TimeZone, Utc};
use serde_json::json;
use soc_core::*;
use uuid::Uuid;

/// Serializes tests that mutate or assert exact reload counts against global `RULES_CACHE_VERSION`.
static RULES_VERSION_LOCK: Mutex<()> = Mutex::new(());

fn sample_digest() -> String {
    format!("sha256:{}", "a".repeat(64))
}

fn restricted_zone(id: &str, name: &str) -> ZonePolygon {
    ZonePolygon {
        id: id.into(),
        name: name.into(),
        zone_type: ZoneType::Restricted,
        color: "#ef4444".into(),
        polygon: vec![[0.1, 0.1], [0.5, 0.1], [0.5, 0.5], [0.1, 0.5]],
    }
}

fn flow_zone(id: &str, name: &str) -> ZonePolygon {
    ZonePolygon {
        id: id.into(),
        name: name.into(),
        zone_type: ZoneType::Flow,
        color: "#f59e0b".into(),
        polygon: vec![[0.0, 0.0], [0.8, 0.0], [0.8, 0.8], [0.0, 0.8]],
    }
}

fn public_zone(id: &str, name: &str) -> ZonePolygon {
    ZonePolygon {
        id: id.into(),
        name: name.into(),
        zone_type: ZoneType::Public,
        color: "#10b981".into(),
        polygon: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
    }
}

// ─── Validation Tests ────────────────────────────────────────────────────────

#[test]
fn validation_ids_tokens_and_pagination() {
    assert_eq!(validate_id("  CAM-001 ").unwrap(), "CAM-001");
    assert_eq!(normalize_upper_id("cam-001").unwrap(), "CAM-001");
    assert!(validate_id("").is_err());
    assert!(validate_id("-bad").is_err());
    assert!(validate_id("bad id").is_err());
    assert!(validate_id(&"a".repeat(65)).is_err());

    assert_eq!(
        validate_filter_token("weapon_person_association").unwrap(),
        "weapon_person_association"
    );
    assert!(validate_filter_token("_leading_underscore").is_err());

    let p = parse_pagination(None, None, 60).unwrap();
    assert_eq!(p, Pagination { limit: 60, offset: 0 });
    let p2 = parse_pagination(Some("200"), Some("100000"), 60).unwrap();
    assert_eq!(
        p2,
        Pagination {
            limit: 200,
            offset: 100_000
        }
    );
    assert!(parse_pagination(Some("NaN"), None, 60).is_err());
    assert!(parse_pagination(Some("0"), None, 60).is_err());
    assert!(parse_pagination(Some("201"), None, 60).is_err());
    assert!(parse_pagination(Some("-1"), None, 60).is_err());
    assert!(parse_pagination(None, Some("100001"), 60).is_err());
    assert!(parse_pagination(None, Some("1000000"), 60).is_err());
    assert!(parse_pagination(Some(" 10 "), None, 60).is_err());
}

#[test]
fn validation_urls_snapshots_polygons_and_model_digest() {
    assert!(validate_stream_url("rtsp://192.168.1.10:554/stream1").is_ok());
    assert!(validate_stream_url("rtsps://cam.internal/live").is_ok());
    assert!(validate_stream_url("https://cam.internal/mjpeg").is_ok());
    assert!(validate_stream_url("file:///etc/passwd").is_err());
    assert!(validate_stream_url("rtsp:///no-host").is_err());

    let ingest_cam = IngestCameraRegisterInput {
        camera_id: "cam-01".into(),
        name: "North Gate".into(),
        location: None,
        stream_url: "http://192.168.1.10/stream".into(),
        resolution: None,
        fps: None,
        model_tier: None,
    };
    assert!(validate_ingest_camera_register(ingest_cam).is_err());

    assert!(validate_snapshot_ref("/api/evidence/evt-1.jpg").is_ok());
    assert!(validate_snapshot_ref("https://cdn.local/snap.jpg").is_ok());
    assert!(validate_snapshot_ref("//evil.example/snap.jpg").is_err());
    assert!(validate_snapshot_ref("/bad path/snap.jpg").is_err());
    assert!(validate_snapshot_ref("/bad\\snap.jpg").is_err());
    assert!(validate_snapshot_ref("javascript:alert(1)").is_err());

    assert!(validate_resolution("1920x1080").is_ok());
    assert!(validate_resolution("0x1080").is_err());
    assert!(validate_resolution("1920x0").is_err());

    let z1 = restricted_zone("z-1", "Vault");
    let z2 = restricted_zone("z-1", "Duplicate ID");
    assert!(validate_zones(std::slice::from_ref(&z1)).is_ok());
    assert!(validate_zones(&[z1, z2]).is_err());

    let mut bad_poly = restricted_zone("z-2", "Too Small");
    bad_poly.polygon = vec![[0.1, 0.1], [0.2, 0.2]];
    assert!(validate_zone_polygon(&bad_poly).is_err());

    let mut bad_coord = restricted_zone("z-3", "OOB");
    bad_coord.polygon[0] = [1.5, 0.1];
    assert!(validate_zone_polygon(&bad_coord).is_err());

    assert!(validate_model_digest(&sample_digest()).is_ok());
    assert!(validate_model_digest(&format!("sha256:{}", "A".repeat(64))).is_err());
    assert!(validate_model_digest(&format!("sha256:{}", "a".repeat(63))).is_err());
    assert!(validate_model_digest("weapon-yolo26-v12").is_err());
}

#[test]
fn validation_rule_conditions_matrix() {
    let valid_cases = vec![
        RuleCondition {
            field: RuleField::ObjectType,
            op: RuleOp::In,
            value: json!(["firearm", "knife"]),
        },
        RuleCondition {
            field: RuleField::Confidence,
            op: RuleOp::Ge,
            value: json!(0.85),
        },
        RuleCondition {
            field: RuleField::FramesConfirmed,
            op: RuleOp::Ge,
            value: json!(4),
        },
        RuleCondition {
            field: RuleField::AssociatedPerson,
            op: RuleOp::Exists,
            value: json!(true),
        },
        RuleCondition {
            field: RuleField::AssociatedPerson,
            op: RuleOp::Missing,
            value: json!(null),
        },
        RuleCondition {
            field: RuleField::ZoneType,
            op: RuleOp::Eq,
            value: json!("restricted"),
        },
        RuleCondition {
            field: RuleField::ZoneDwellSeconds,
            op: RuleOp::Gt,
            value: json!(45),
        },
        RuleCondition {
            field: RuleField::AfterHours,
            op: RuleOp::Eq,
            value: json!(true),
        },
    ];
    for cond in valid_cases {
        assert!(validate_rule_condition(&cond).is_ok(), "expected ok: {cond:?}");
    }

    let invalid_cases = vec![
        // > on non-numeric field
        RuleCondition {
            field: RuleField::ObjectType,
            op: RuleOp::Gt,
            value: json!("person"),
        },
        // confidence > 1.0
        RuleCondition {
            field: RuleField::Confidence,
            op: RuleOp::Ge,
            value: json!(1.1),
        },
        // fractional framesConfirmed
        RuleCondition {
            field: RuleField::FramesConfirmed,
            op: RuleOp::Ge,
            value: json!(4.5),
        },
        // negative dwell seconds
        RuleCondition {
            field: RuleField::ZoneDwellSeconds,
            op: RuleOp::Gt,
            value: json!(-1),
        },
        // invalid zoneType value
        RuleCondition {
            field: RuleField::ZoneType,
            op: RuleOp::Eq,
            value: json!("secret"),
        },
        // non-boolean afterHours
        RuleCondition {
            field: RuleField::AfterHours,
            op: RuleOp::Eq,
            value: json!("true"),
        },
        // empty array for `in`
        RuleCondition {
            field: RuleField::ObjectType,
            op: RuleOp::In,
            value: json!([]),
        },
        // string value for `exists`
        RuleCondition {
            field: RuleField::AssociatedPerson,
            op: RuleOp::Exists,
            value: json!("yes"),
        },
    ];
    for cond in invalid_cases {
        assert!(
            validate_rule_condition(&cond).is_err(),
            "expected err: {cond:?}"
        );
    }
}

#[test]
fn validation_ingest_payload_limits_and_staleness() {
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();
    let make_obs = |track_id: i64| Observation {
        track_id,
        object_type: ObjectType::Person,
        confidence: 0.88,
        bbox: BBox {
            x: 0.1,
            y: 0.2,
            w: 0.2,
            h: 0.4,
        },
    };
    let base = IngestPayload {
        kind: "observations".into(),
        camera_id: "cam-01".into(),
        session_id: Uuid::new_v4().to_string(),
        frame_id: 0,
        captured_at: now.to_rfc3339(),
        model: sample_digest(),
        observations: (0..64).map(make_obs).collect(),
        telemetry: None,
    };

    let valid = validate_ingest_payload(&base, now).unwrap();
    assert_eq!(valid.camera_id, "CAM-01");
    assert_eq!(valid.observations.len(), 64);

    // 65 observations rejected
    let mut too_many = base.clone();
    too_many.observations.push(make_obs(64));
    assert!(matches!(
        validate_ingest_payload(&too_many, now),
        Err(IngestError::InvalidPayload(_))
    ));

    // Duplicate trackId rejected
    let mut dup = base.clone();
    dup.observations = vec![make_obs(5), make_obs(5)];
    assert!(matches!(
        validate_ingest_payload(&dup, now),
        Err(IngestError::InvalidPayload(_))
    ));

    // Stale (>15s old) rejected with 409 StaleFrame
    let mut stale = base.clone();
    stale.captured_at = (now - Duration::milliseconds(15_001)).to_rfc3339();
    assert_eq!(
        validate_ingest_payload(&stale, now),
        Err(IngestError::StaleFrame)
    );

    // Future (>15s ahead) rejected with 409 StaleFrame
    let mut future = base.clone();
    future.captured_at = (now + Duration::milliseconds(15_001)).to_rfc3339();
    assert_eq!(
        validate_ingest_payload(&future, now),
        Err(IngestError::StaleFrame)
    );

    // Strict JSON deserialization rejects unknown fields
    let raw_with_extra = json!({
        "kind": "observations",
        "cameraId": "CAM-01",
        "sessionId": Uuid::new_v4().to_string(),
        "frameId": 0,
        "capturedAt": now.to_rfc3339(),
        "model": sample_digest(),
        "observations": [],
        "extraField": true
    });
    assert!(serde_json::from_value::<IngestPayload>(raw_with_extra).is_err());
}

#[test]
fn nullable_patch_distinguishes_absent_null_and_value() {
    let absent: EventPatchInput = serde_json::from_str(r#"{"status":"acknowledged"}"#).unwrap();
    assert_eq!(absent.status, Some(EventStatus::Acknowledged));
    assert_eq!(absent.notes, NullablePatch::Absent);
    assert!(validate_event_patch(absent).is_ok());

    let clear: EventPatchInput = serde_json::from_str(r#"{"notes":null}"#).unwrap();
    assert_eq!(clear.status, None);
    assert_eq!(clear.notes, NullablePatch::Null);
    assert!(validate_event_patch(clear).is_ok());

    let set: EventPatchInput = serde_json::from_str(r#"{"notes":"verified"}"#).unwrap();
    assert_eq!(set.notes, NullablePatch::Value("verified".into()));
    assert!(validate_event_patch(set).is_ok());

    let empty: EventPatchInput = serde_json::from_str(r#"{}"#).unwrap();
    assert!(validate_event_patch(empty).is_err());
}

// ─── Class Mapping & Worker Validation Tests ─────────────────────────────────

#[test]
fn class_mapping_and_weapon_weight_validation() {
    assert_eq!(map_class_name("person"), Some(ObjectType::Person));
    assert_eq!(map_class_name("PERSON"), Some(ObjectType::Person));
    assert_eq!(map_class_name("knife"), Some(ObjectType::Knife));
    assert_eq!(map_class_name("backpack"), Some(ObjectType::Backpack));
    for v in ["car", "truck", "bus", "motorcycle"] {
        assert_eq!(map_class_name(v), Some(ObjectType::Vehicle));
    }
    for f in ["firearm", "gun", "handgun", "pistol", "rifle", "shotgun"] {
        assert_eq!(map_class_name(f), Some(ObjectType::Firearm));
    }
    // Critical safety invariant: scissors is NEVER relabeled as knife
    assert_eq!(map_class_name("scissors"), None);
    assert_eq!(map_class_name("cell phone"), None);

    // Stock COCO weights (person + knife + scissors) rejected for firearm monitoring
    let stock_coco = ["person", "knife", "scissors", "backpack", "car"];
    assert!(validate_weapon_classes(stock_coco, false).is_err());
    assert!(validate_weapon_classes(stock_coco, true).is_ok());

    // Missing knife always fails
    assert!(validate_weapon_classes(["person", "pistol"], false).is_err());
    assert!(validate_weapon_classes(["person", "pistol"], true).is_err());

    // Weapon-trained weights succeed for full monitoring
    assert!(validate_weapon_classes(["person", "knife", "pistol"], false).is_ok());
    assert!(validate_weapon_classes(["Knife", "SHOTGUN"], false).is_ok());
}

#[test]
fn api_base_sha256_and_bbox_clamping() {
    assert_eq!(
        validate_api_base("http://127.0.0.1:3000/").unwrap(),
        "http://127.0.0.1:3000"
    );
    assert_eq!(
        validate_api_base("http://localhost:8080").unwrap(),
        "http://localhost:8080"
    );
    assert_eq!(
        validate_api_base("http://[::1]:3000").unwrap(),
        "http://[::1]:3000"
    );
    assert_eq!(
        validate_api_base("https://soc.example.com/").unwrap(),
        "https://soc.example.com"
    );
    assert!(validate_api_base("http://192.0.2.1:3000").is_err());
    assert!(validate_api_base("https://user:pass@soc.example.com").is_err());
    assert!(validate_api_base("https://soc.example.com?foo=bar").is_err());
    assert!(validate_api_base("https://soc.example.com#frag").is_err());

    let digest = model_sha256_bytes(b"yolo26-weights");
    assert!(validate_model_digest(&digest).is_ok());
    let reader_digest = model_sha256_reader(&b"yolo26-weights"[..]).unwrap();
    assert_eq!(digest, reader_digest);

    assert_eq!(clamp_pixel_bbox_to_normalized(0.0, 0.0, 10.0, 10.0, 0.0, 100.0), None);
    assert_eq!(clamp_pixel_bbox_to_normalized(0.0, 0.0, 10.0, 10.0, 100.0, 0.0), None);
    let clamped = clamp_pixel_bbox_to_normalized(-10.0, 20.0, 250.0, 120.0, 200.0, 100.0).unwrap();
    assert!((clamped.x - 0.0).abs() < 1e-9);
    assert!((clamped.y - 0.2).abs() < 1e-9);
    assert!((clamped.w - 1.0).abs() < 1e-9);
    assert!((clamped.h - 0.8).abs() < 1e-9);
}

// ─── Geometry & Conditions Tests ─────────────────────────────────────────────

#[test]
fn geometry_zone_priority_and_after_hours() {
    let zones = vec![
        public_zone("z-pub", "Lobby"),
        flow_zone("z-flow", "Corridor"),
        restricted_zone("z-res", "Server Vault"),
    ];
    // Inside all three -> restricted wins
    let m1 = evaluate_zone(&zones, 0.3, 0.3);
    assert_eq!(m1.name.as_deref(), Some("Server Vault"));
    assert_eq!(m1.zone_type, Some(ZoneType::Restricted));

    // Inside flow & public only -> flow wins even if public comes later
    let reordered = vec![
        flow_zone("z-flow", "Corridor"),
        public_zone("z-pub", "Lobby"),
    ];
    let m2 = evaluate_zone(&reordered, 0.6, 0.6);
    assert_eq!(m2.name.as_deref(), Some("Corridor"));
    assert_eq!(m2.zone_type, Some(ZoneType::Flow));

    // Inside public only
    let m3 = evaluate_zone(&reordered, 0.9, 0.9);
    assert_eq!(m3.name.as_deref(), Some("Lobby"));
    assert_eq!(m3.zone_type, Some(ZoneType::Public));

    // After hours boundary checks (default 06:00..22:00 UTC)
    assert!(is_after_hours(
        Utc.with_ymd_and_hms(2026, 6, 15, 5, 59, 0).unwrap(),
        6,
        22
    ));
    assert!(!is_after_hours(
        Utc.with_ymd_and_hms(2026, 6, 15, 6, 0, 0).unwrap(),
        6,
        22
    ));
    assert!(!is_after_hours(
        Utc.with_ymd_and_hms(2026, 6, 15, 21, 59, 0).unwrap(),
        6,
        22
    ));
    assert!(is_after_hours(
        Utc.with_ymd_and_hms(2026, 6, 15, 22, 0, 0).unwrap(),
        6,
        22
    ));
}

// ─── Auth & Origin Tests ─────────────────────────────────────────────────────

#[test]
fn auth_basic_bearer_origin_and_csrf() {
    assert!(constant_time_eq_sha256("secret-value", "secret-value"));
    assert!(!constant_time_eq_sha256("secret-value", "secret-valuX"));
    assert!(!constant_time_eq_sha256("short", "much-longer-secret"));

    // Origin normalization
    assert_eq!(
        normalize_app_origin("https://soc.example.com/").unwrap(),
        Some("https://soc.example.com".into())
    );
    assert_eq!(normalize_app_origin("   ").unwrap(), None);
    assert!(normalize_app_origin("https://soc.example.com/path").is_err());
    assert!(normalize_app_origin("https://soc.example.com:443").is_err());
    assert!(normalize_app_origin("ftp://soc.example.com").is_err());

    // Operator config requires 24+ char password, and HTTPS APP_ORIGIN in production
    assert_eq!(
        OperatorAuthConfig::from_parts(Some("admin"), Some("too-short-23-characters"), None, false),
        Err(AuthError::ServiceNotConfigured)
    );
    let strong_pw = "very-strong-soc-password-24+chars!";
    assert_eq!(
        OperatorAuthConfig::from_parts(Some("admin"), Some(strong_pw), Some("http://localhost:3000"), true),
        Err(AuthError::ServiceNotConfigured)
    );
    let cfg = OperatorAuthConfig::from_parts(
        Some("admin"),
        Some(strong_pw),
        Some("https://soc.example.com/"),
        true,
    )
    .unwrap();

    let header = format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("admin:{strong_pw}"))
    );
    assert_eq!(verify_basic_auth(&cfg, Some(&header)).unwrap(), "admin");
    assert!(matches!(
        verify_basic_auth(&cfg, Some("Basic d3Jvbmc6Y3JlZHM=")),
        Err(AuthError::Unauthorized(_))
    ));
    assert!(matches!(
        verify_basic_auth(&cfg, None),
        Err(AuthError::Unauthorized(_))
    ));

    // Operator mutation checks
    assert!(verify_operator_mutation(&cfg, "GET", None, "https://soc.example.com", None, None).is_ok());
    assert!(verify_operator_mutation(
        &cfg,
        "POST",
        Some("https://soc.example.com"),
        "https://soc.example.com",
        Some("same-origin"),
        Some("application/json; charset=utf-8"),
    )
    .is_ok());
    assert_eq!(
        verify_operator_mutation(
            &cfg,
            "POST",
            Some("https://evil.example"),
            "https://soc.example.com",
            Some("cross-site"),
            Some("application/json"),
        ),
        Err(AuthError::CrossOriginDenied)
    );
    assert_eq!(
        verify_operator_mutation(
            &cfg,
            "PATCH",
            Some("https://soc.example.com"),
            "https://soc.example.com",
            Some("same-origin"),
            Some("text/plain"),
        ),
        Err(AuthError::UnsupportedMediaType)
    );
    assert!(verify_operator_mutation(
        &cfg,
        "DELETE",
        Some("https://soc.example.com"),
        "https://soc.example.com",
        Some("same-origin"),
        None,
    )
    .is_ok());

    // Ingest Bearer auth (32+ char token, rejects Origin)
    let token = "ingest-secret-token-with-at-least-32-chars";
    assert_eq!(
        verify_ingest_auth(Some("too-short"), Some("Bearer too-short"), None),
        Err(AuthError::IngestNotConfigured)
    );
    assert!(verify_ingest_auth(Some(token), Some(&format!("Bearer {token}")), None).is_ok());
    assert!(matches!(
        verify_ingest_auth(Some(token), Some("Bearer wrong"), None),
        Err(AuthError::Unauthorized(_))
    ));
    assert_eq!(
        verify_ingest_auth(
            Some(token),
            Some(&format!("Bearer {token}")),
            Some("https://browser.example")
        ),
        Err(AuthError::MachineEndpointOnly)
    );

    assert_eq!(sanitize_actor(Some("  op.alice  ")), "op.alice");
    assert_eq!(sanitize_actor(Some("bad\nactor")), "op.shift-lead");
    assert_eq!(sanitize_actor(None), "op.shift-lead");
}

// ─── Temporal Verification, Association, Rules & Coordinator Tests ───────────

#[test]
fn engine_weapon_four_frames_miss_reset_and_camera_isolation() {
    let _rules_guard = RULES_VERSION_LOCK.lock().unwrap();
    let store = InMemoryStore::new();
    let coordinator = IngestCoordinator::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    for cam in ["CAM-A", "CAM-B"] {
        store
            .create_camera(
                CameraCreateInput {
                    id: cam.into(),
                    name: cam.into(),
                    location: Some("Test Lab".into()),
                    stream_url: Some(format!("rtsp://127.0.0.1:8554/{}", cam.to_lowercase())),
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

    store
        .create_rule(
            RuleCreateInput {
                name: "weapon_seen_only".into(),
                description: Some("Unassociated weapon alert".into()),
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
    let knife = Observation {
        track_id: 1,
        object_type: ObjectType::Knife,
        confidence: 0.91,
        bbox: BBox {
            x: 0.4,
            y: 0.4,
            w: 0.1,
            h: 0.1,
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
        coordinator.ingest(&store, &payload, clock, Some("/api/evidence/frame.jpg"))
    };

    // Unregistered camera -> 404
    assert_eq!(
        send("CAM-UNKNOWN", 0, vec![knife.clone()]),
        Err(IngestError::CameraNotRegistered)
    );

    // Frames 0, 1, 2 on CAM-A do NOT fire yet
    for frame in 0..3 {
        let res = send("CAM-A", frame, vec![knife.clone()]).unwrap();
        assert!(res.events_fired.is_empty());
        assert_eq!(res.active_tracks, 1);
    }

    // Duplicate frameId -> 409
    assert_eq!(
        send("CAM-A", 2, vec![knife.clone()]),
        Err(IngestError::DuplicateFrame)
    );

    // Camera isolation: frame 0 on CAM-B is independent
    assert!(send("CAM-B", 0, vec![knife.clone()])
        .unwrap()
        .events_fired
        .is_empty());

    // Frame 3 on CAM-A -> 4th consecutive frame fires alert!
    let fourth = send("CAM-A", 3, vec![knife.clone()]).unwrap();
    assert_eq!(fourth.events_fired.len(), 1);
    let evt = store.get_event(&fourth.events_fired[0]).unwrap().unwrap();
    assert_eq!(evt.frames_confirmed, 4);
    assert_eq!(evt.model, sample_digest());
    assert_eq!(evt.evidence.snapshot.as_deref(), Some("/api/evidence/frame.jpg"));
    assert_eq!(evt.evidence.detections.len(), 1);
    assert_eq!(evt.evidence.detections[0].object, "knife");

    // Frame 4 on CAM-A suppressed by 120s per-(rule, track) cooldown
    assert!(send("CAM-A", 4, vec![knife.clone()])
        .unwrap()
        .events_fired
        .is_empty());

    // Single missed frame on CAM-B resets confirmation count: needs 4 MORE consecutive frames!
    assert!(send("CAM-B", 1, vec![]).unwrap().events_fired.is_empty());
    for frame in 2..5 {
        assert!(send("CAM-B", frame, vec![knife.clone()])
            .unwrap()
            .events_fired
            .is_empty());
    }
    let cam_b_fire = send("CAM-B", 5, vec![knife.clone()]).unwrap();
    assert_eq!(cam_b_fire.events_fired.len(), 1);
    assert_ne!(cam_b_fire.events_fired[0], fourth.events_fired[0]);

    // Camera heartbeat & online status updated
    let cam_a = store.get_camera("CAM-A").unwrap().unwrap();
    assert_eq!(cam_a.status, CameraStatus::Online);
    assert!(cam_a.last_heartbeat.is_some());
}

#[test]
fn engine_weapon_person_association_restricted_zone_inheritance_escalation_and_cooldown() {
    let _rules_guard = RULES_VERSION_LOCK.lock().unwrap();
    let store = InMemoryStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 13, 0, 0).unwrap();

    // Restricted zone is [0.1..0.5, 0.1..0.5]
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-01".into(),
                name: "Vault Entry".into(),
                location: Some("Basement".into()),
                stream_url: Some("rtsp://127.0.0.1:8554/vault".into()),
                resolution: None,
                fps: None,
                orientation: None,
                model_tier: None,
                zones: Some(vec![
                    restricted_zone("z-vault", "Vault Perimeter"),
                    public_zone("z-hall", "Hallway"),
                ]),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            t0,
        )
        .unwrap();

    // Priority 3 rule: weapon associated with person in restricted zone -> escalates track!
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

    // Lower-priority rule should NOT fire if p3 rule matches first
    store
        .create_rule(
            RuleCreateInput {
                name: "weapon_seen_only".into(),
                description: Some("Fallback".into()),
                enabled: Some(true),
                conditions: vec![RuleCondition {
                    field: RuleField::ObjectType,
                    op: RuleOp::Eq,
                    value: json!("firearm"),
                }],
                action: Some(RuleAction::RaiseAlert),
                severity: Some(Severity::High),
                priority: Some(1),
            },
            t0,
        )
        .unwrap();
    invalidate_rules_cache();

    let mut acc = ObservationAccumulator::new("CAM-01", sample_digest());

    // Person center = (0.45, 0.30) -> INSIDE restricted zone [0.1..0.5, 0.1..0.5]
    let person = Observation {
        track_id: 10,
        object_type: ObjectType::Person,
        confidence: 0.92,
        bbox: BBox {
            x: 0.40,
            y: 0.20,
            w: 0.10,
            h: 0.20,
        },
    };
    // Firearm center = (0.55, 0.30) -> OUTSIDE restricted zone (in public hallway),
    // distance to person = 0.10 (< 0.18 association threshold!) -> inherits restricted zone!
    let firearm = Observation {
        track_id: 20,
        object_type: ObjectType::Firearm,
        confidence: 0.88,
        bbox: BBox {
            x: 0.52,
            y: 0.27,
            w: 0.06,
            h: 0.06,
        },
    };

    let mut now = t0;
    for i in 0..3 {
        now += Duration::milliseconds(250);
        let res = acc
            .push(&store, &[person.clone(), firearm.clone()], now)
            .unwrap();
        assert!(
            res.events_fired.is_empty(),
            "frame {i} should not fire weapon alert before 4 frames"
        );
    }

    // 4th frame: person confirmed (4 >= 3), associated with weapon (dist 0.10 < 0.18),
    // weapon inherits restricted zone "Vault Perimeter", priority-3 rule fires and escalates track!
    now += Duration::milliseconds(250);
    let fourth = acc
        .push(&store, &[person.clone(), firearm.clone()], now)
        .unwrap();
    assert_eq!(fourth.events_fired.len(), 1);
    let evt = store.get_event(&fourth.events_fired[0]).unwrap().unwrap();
    assert_eq!(evt.event_type, "weapon_person_association");
    assert_eq!(evt.severity, Severity::Critical);
    assert_eq!(evt.zone.as_deref(), Some("Vault Perimeter"));
    assert_eq!(evt.rule_id.as_deref(), Some(p3_rule.id.as_str()));
    assert!(evt.person_track.is_some());
    assert_eq!(evt.evidence.detections.len(), 2);
    assert_eq!(evt.evidence.detections[0].object, "firearm");
    assert_eq!(evt.evidence.detections[1].object, "person");

    // Verify weapon track was escalated in storage
    let escalated_tracks = store
        .list_tracks(&TrackFilter {
            status: Some(TrackStatus::Escalated),
            camera_id: Some("CAM-01".into()),
            object_type: Some("firearm".into()),
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(escalated_tracks.total, 1);

    // Move weapon to distance 0.25 from person (between 0.18 and 0.30 -> hysteresis keeps association!)
    let firearm_mid = Observation {
        bbox: BBox {
            x: 0.67,
            y: 0.27,
            w: 0.06,
            h: 0.06,
        }, // center (0.70, 0.30), dist = 0.25
        ..firearm.clone()
    };
    // Still within 120s cooldown -> does NOT re-fire
    now += Duration::seconds(119);
    // Keep track alive with intermediate ticks before jumping 119s (to avoid 5s gap ending track)
    let mut t_step = t0 + Duration::seconds(1);
    for _ in 0..40 {
        t_step += Duration::seconds(3);
        let res = acc
            .push(&store, &[person.clone(), firearm_mid.clone()], t_step)
            .unwrap();
        // Cooldown expires at +120s after the 4th frame (t0 + 1s + 120s = t0 + 121s).
        if (t_step - (t0 + Duration::seconds(1))).num_milliseconds() < RULE_COOLDOWN_MS {
            assert!(res.events_fired.is_empty());
        } else {
            // Re-fired after 120s cooldown while STILL associated at distance 0.25!
            assert_eq!(res.events_fired.len(), 1);
            let evt2 = store.get_event(&res.events_fired[0]).unwrap().unwrap();
            assert_eq!(evt2.event_type, "weapon_person_association");
            break;
        }
    }

    // Now move weapon to distance 0.35 (> 0.30) -> breaks association!
    let firearm_far = Observation {
        bbox: BBox {
            x: 0.77,
            y: 0.27,
            w: 0.06,
            h: 0.06,
        }, // center (0.80, 0.30), dist = 0.35 > 0.30
        ..firearm
    };
    t_step += Duration::seconds(2);
    let disassoc = acc
        .push(&store, &[person.clone(), firearm_far], t_step)
        .unwrap();
    // Should now fall through to priority-1 `weapon_seen_only` (not associated!)
    assert_eq!(disassoc.events_fired.len(), 1);
    let evt3 = store.get_event(&disassoc.events_fired[0]).unwrap().unwrap();
    assert_eq!(evt3.event_type, "weapon_detection");
    assert_eq!(evt3.person_track, None);
}

#[test]
fn engine_rules_cache_invalidation_and_track_expiry() {
    let _rules_guard = RULES_VERSION_LOCK.lock().unwrap();
    let store = InMemoryStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 10, 0, 0).unwrap();
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-02".into(),
                name: "Gate".into(),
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

    let mut acc = ObservationAccumulator::new("CAM-02", sample_digest());
    let person = Observation {
        track_id: 1,
        object_type: ObjectType::Person,
        confidence: 0.85,
        bbox: BBox {
            x: 0.2,
            y: 0.2,
            w: 0.1,
            h: 0.2,
        },
    };

    // Push 3 frames with NO rules -> caches empty rule list
    let mut now = t0;
    for _ in 0..3 {
        now += Duration::milliseconds(200);
        assert!(acc.push(&store, std::slice::from_ref(&person), now).unwrap().events_fired.is_empty());
    }

    // Add a new person rule and immediately invalidate rules cache
    store
        .create_rule(
            RuleCreateInput {
                name: "custom_person_rule".into(),
                description: None,
                enabled: Some(true),
                conditions: vec![RuleCondition {
                    field: RuleField::ObjectType,
                    op: RuleOp::Eq,
                    value: json!("person"),
                }],
                action: Some(RuleAction::NotifySecurity),
                severity: Some(Severity::Info),
                priority: Some(1),
            },
            now,
        )
        .unwrap();
    invalidate_rules_cache();

    // Very next frame (only +200ms later, well within 15s TTL) fires the new rule immediately!
    now += Duration::milliseconds(200);
    let res = acc.push(&store, &[person], now).unwrap();
    assert_eq!(res.events_fired.len(), 1);

    // 9 consecutive missed frames (> MAX_TRACK_MISSES = 8) end the track
    for _ in 0..8 {
        now += Duration::milliseconds(200);
        assert_eq!(acc.push(&store, &[], now).unwrap().active_tracks, 1);
    }
    now += Duration::milliseconds(200);
    assert_eq!(acc.push(&store, &[], now).unwrap().active_tracks, 0);

    let ended = store
        .list_tracks(&TrackFilter {
            status: Some(TrackStatus::Ended),
            camera_id: Some("CAM-02".into()),
            object_type: None,
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(ended.total, 1);
}

#[test]
fn store_contract_camera_redaction_historical_conflict_model_promotion_and_dashboard() {
    let store = InMemoryStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 15, 30, 0).unwrap();

    let cam = store
        .create_camera(
            CameraCreateInput {
                id: "cam-vault".into(),
                name: "Vault".into(),
                location: Some("Floor 1".into()),
                stream_url: Some("rtsp://secret:pass@10.0.0.5:554/main".into()),
                resolution: Some("1920x1080".into()),
                fps: Some(25),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: None,
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            t0,
        )
        .unwrap();

    // Operator view redacts streamUrl; ingest view keeps it
    assert_eq!(cam.clone().redacted().stream_url, "");
    assert_eq!(
        cam.to_ingest_record().stream_url,
        "rtsp://secret:pass@10.0.0.5:554/main"
    );

    // Record historical track, delete camera, then verify ID cannot be reused
    store
        .create_track(NewTrack {
            id: "trk-hist".into(),
            camera_id: "CAM-VAULT".into(),
            track_num: 1,
            object_type: "person".into(),
            confidence: 0.9,
            frames_confirmed: 3,
            status: TrackStatus::Active,
            current_zone: None,
            bbox: BBox {
                x: 0.1,
                y: 0.1,
                w: 0.2,
                h: 0.2,
            },
            trail: vec![],
            first_seen: t0,
            last_seen: t0,
        })
        .unwrap();
    store.delete_camera("CAM-VAULT").unwrap();
    assert_eq!(
        store.get_track("trk-hist").unwrap().unwrap().status,
        TrackStatus::Ended
    );
    let reuse = store.create_camera(
        CameraCreateInput {
            id: "CAM-VAULT".into(),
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

    // Model creation & active promotion archives previously active model
    store
        .create_model(
            ModelCreateInput {
                id: "weapon-yolo26-v1".into(),
                variant: "yolo26n".into(),
                tier: "edge".into(),
                formats: Some(vec!["onnx".into()]),
                status: Some(ModelStatus::Active),
                metrics: Some(BTreeMap::from([("mAP50".into(), 0.91)])),
                trained_at: Some(t0),
                dataset_size: Some(25_000),
                notes: Some("Initial weights".into()),
            },
            t0,
        )
        .unwrap();
    store
        .create_model(
            ModelCreateInput {
                id: "weapon-yolo26-v2".into(),
                variant: "yolo26s".into(),
                tier: "server".into(),
                formats: Some(vec!["onnx".into(), "tensorrt".into()]),
                status: Some(ModelStatus::Shadow),
                metrics: None,
                trained_at: Some(t0 + Duration::hours(1)),
                dataset_size: Some(40_000),
                notes: None,
            },
            t0 + Duration::hours(1),
        )
        .unwrap();

    store
        .patch_model_status("weapon-yolo26-v2", ModelStatus::Active)
        .unwrap();
    let models = store.list_models().unwrap();
    let v1 = models.iter().find(|m| m.id == "weapon-yolo26-v1").unwrap();
    let v2 = models.iter().find(|m| m.id == "weapon-yolo26-v2").unwrap();
    assert_eq!(v1.status, ModelStatus::Archived);
    assert_eq!(v2.status, ModelStatus::Active);

    // Dashboard has 24 hourly UTC buckets and activeModel
    let dash = store.get_dashboard(t0 + Duration::hours(2)).unwrap();
    assert_eq!(dash.events.hourly.len(), 24);
    assert_eq!(dash.active_model.as_ref().unwrap().id, "weapon-yolo26-v2");
}

#[test]
fn engine_gap_reset_out_of_order_low_conf_and_model_create_validation() {
    let _rules_guard = RULES_VERSION_LOCK.lock().unwrap();
    let store = InMemoryStore::new();
    let coordinator = IngestCoordinator::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 23, 0, 0).unwrap();

    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-GAP".into(),
                name: "Perimeter".into(),
                location: Some("South Fence".into()),
                stream_url: Some("rtsp://127.0.0.1:8554/south".into()),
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

    store
        .create_rule(
            RuleCreateInput {
                name: "perimeter_after_hours".into(),
                description: Some("After-hours person detection".into()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::Eq,
                        value: json!("person"),
                    },
                    RuleCondition {
                        field: RuleField::AfterHours,
                        op: RuleOp::Eq,
                        value: json!(true),
                    },
                ],
                action: Some(RuleAction::NotifySecurity),
                severity: Some(Severity::High),
                priority: Some(2),
            },
            t0,
        )
        .unwrap();
    invalidate_rules_cache();

    let session = Uuid::new_v4().to_string();
    let person_hi = Observation {
        track_id: 5,
        object_type: ObjectType::Person,
        confidence: 0.82,
        bbox: BBox {
            x: 0.3,
            y: 0.3,
            w: 0.1,
            h: 0.2,
        },
    };
    let person_lo = Observation {
        confidence: 0.35, // below 0.4 resets confirmation
        ..person_hi.clone()
    };

    let make = |frame_id: u64, captured: chrono::DateTime<Utc>, obs: Vec<Observation>| IngestPayload {
        kind: "observations".into(),
        camera_id: "CAM-GAP".into(),
        session_id: session.clone(),
        frame_id,
        captured_at: captured.to_rfc3339(),
        model: sample_digest(),
        observations: obs,
        telemetry: None,
    };

    // Frame 0 & 1 high conf -> frames_confirmed = 2
    assert!(coordinator
        .ingest(&store, &make(0, t0, vec![person_hi.clone()]), t0, None)
        .unwrap()
        .events_fired
        .is_empty());
    let t1 = t0 + Duration::milliseconds(500);
    assert!(coordinator
        .ingest(&store, &make(1, t1, vec![person_hi.clone()]), t1, None)
        .unwrap()
        .events_fired
        .is_empty());

    // Out-of-order capturedAt (<= t1) rejected with 409
    assert_eq!(
        coordinator.ingest(&store, &make(2, t1, vec![person_hi.clone()]), t1, None),
        Err(IngestError::OutOfOrderFrame)
    );

    // Frame 2 low confidence (<0.4) resets confirmation so it does NOT fire on frame 2
    let t2 = t1 + Duration::milliseconds(500);
    assert!(coordinator
        .ingest(&store, &make(2, t2, vec![person_lo]), t2, None)
        .unwrap()
        .events_fired
        .is_empty());

    // Gap > 5s (5.5s later) ends previous active track in DB and resets accumulator
    let t3 = t2 + Duration::milliseconds(5500);
    let after_gap = coordinator
        .ingest(&store, &make(3, t3, vec![person_hi.clone()]), t3, None)
        .unwrap();
    assert!(after_gap.events_fired.is_empty());
    let ended = store
        .list_tracks(&TrackFilter {
            status: Some(TrackStatus::Ended),
            camera_id: Some("CAM-GAP".into()),
            object_type: None,
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(ended.total, 1);

    // Need 2 more consecutive high-conf frames (total 3 since gap reset) to fire after-hours person alert
    let t4 = t3 + Duration::milliseconds(500);
    assert!(coordinator
        .ingest(&store, &make(4, t4, vec![person_hi.clone()]), t4, None)
        .unwrap()
        .events_fired
        .is_empty());
    let t5 = t4 + Duration::milliseconds(500);
    let fired = coordinator
        .ingest(&store, &make(5, t5, vec![person_hi]), t5, None)
        .unwrap();
    assert_eq!(fired.events_fired.len(), 1);
    let evt = store.get_event(&fired.events_fired[0]).unwrap().unwrap();
    assert_eq!(evt.event_type, "perimeter_breach");
    assert_eq!(evt.frames_confirmed, 3);

    // ModelCreateInput validation
    assert!(validate_model_create(ModelCreateInput {
        id: "yolo26n-weapon-v1".into(),
        variant: "yolo26n".into(),
        tier: "edge".into(),
        formats: Some(vec!["onnx".into(), "tensorrt".into()]),
        status: None,
        metrics: Some(BTreeMap::from([("mAP50".into(), 0.92)])),
        trained_at: None,
        dataset_size: Some(12_000),
        notes: Some("Verified ONNX build".into()),
    })
    .is_ok());

    assert!(validate_model_create(ModelCreateInput {
        id: "yolo26n-bad".into(),
        variant: "yolo26n".into(),
        tier: "invalid-tier".into(),
        formats: Some(vec!["onnx".into()]),
        status: None,
        metrics: None,
        trained_at: None,
        dataset_size: None,
        notes: None,
    })
    .is_err());

    assert!(validate_model_create(ModelCreateInput {
        id: "yolo26n-badfmt".into(),
        variant: "yolo26n".into(),
        tier: "edge".into(),
        formats: Some(vec!["gguf".into()]),
        status: None,
        metrics: None,
        trained_at: None,
        dataset_size: None,
        notes: None,
    })
    .is_err());
}

// ─── Performance Primitives Tests ────────────────────────────────────────────

struct SpyEngineStore {
    inner: InMemoryStore,
    list_rules_calls: AtomicUsize,
    update_track_calls: AtomicUsize,
    batch_update_calls: AtomicUsize,
    last_batch_len: AtomicUsize,
}

impl SpyEngineStore {
    fn new() -> Self {
        Self {
            inner: InMemoryStore::new(),
            list_rules_calls: AtomicUsize::new(0),
            update_track_calls: AtomicUsize::new(0),
            batch_update_calls: AtomicUsize::new(0),
            last_batch_len: AtomicUsize::new(0),
        }
    }
}

impl EngineStore for SpyEngineStore {
    fn camera_exists(&self, camera_id: &str) -> Result<bool, StoreError> {
        self.inner.camera_exists(camera_id)
    }
    fn get_camera_zones(&self, camera_id: &str) -> Result<Vec<ZonePolygon>, StoreError> {
        self.inner.get_camera_zones(camera_id)
    }
    fn list_enabled_rules(&self) -> Result<Vec<Rule>, StoreError> {
        self.list_rules_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.list_enabled_rules()
    }
    fn create_track(&self, track: NewTrack) -> Result<Track, StoreError> {
        self.inner.create_track(track)
    }
    fn update_track(&self, update: TrackUpdate) -> Result<(), StoreError> {
        self.update_track_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.update_track(update)
    }
    fn batch_update_tracks(&self, updates: &[TrackUpdate]) -> Result<(), StoreError> {
        self.batch_update_calls.fetch_add(1, Ordering::SeqCst);
        self.last_batch_len.store(updates.len(), Ordering::SeqCst);
        self.inner.batch_update_tracks(updates)
    }
    fn end_track(
        &self,
        db_id: &str,
        confidence: f64,
        frames_confirmed: u32,
        last_seen: chrono::DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.inner
            .end_track(db_id, confidence, frames_confirmed, last_seen)
    }
    fn end_camera_active_tracks(&self, camera_id: &str) -> Result<u64, StoreError> {
        self.inner.end_camera_active_tracks(camera_id)
    }
    fn create_event(&self, event: SecurityEvent) -> Result<SecurityEvent, StoreError> {
        self.inner.create_event(event)
    }
    fn record_rule_hit(
        &self,
        rule_id: &str,
        triggered_at: chrono::DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.inner.record_rule_hit(rule_id, triggered_at)
    }
    fn touch_camera_heartbeat(
        &self,
        camera_id: &str,
        captured_at: chrono::DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.inner.touch_camera_heartbeat(camera_id, captured_at)
    }
    fn update_camera_metrics(
        &self,
        camera_id: &str,
        metrics: &CameraTelemetry,
    ) -> Result<(), StoreError> {
        self.inner.update_camera_metrics(camera_id, metrics)
    }
}

#[test]
fn engine_cached_compiled_rules_and_single_batch_track_update_per_frame() {
    let _rules_guard = RULES_VERSION_LOCK.lock().unwrap();
    let spy = SpyEngineStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();

    spy.inner
        .create_camera(
            CameraCreateInput {
                id: "CAM-PERF".into(),
                name: "Perf Gate".into(),
                location: Some("Lab".into()),
                stream_url: Some("rtsp://127.0.0.1:8554/perf".into()),
                resolution: None,
                fps: None,
                orientation: None,
                model_tier: None,
                zones: Some(vec![restricted_zone("z-1", "Vault")]),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            t0,
        )
        .unwrap();

    spy.inner
        .create_rule(
            RuleCreateInput {
                name: "person_restricted_zone".into(),
                description: Some("Restricted zone person alert".into()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::In,
                        value: json!(["person", "vehicle"]),
                    },
                    RuleCondition {
                        field: RuleField::ZoneType,
                        op: RuleOp::Eq,
                        value: json!("restricted"),
                    },
                    RuleCondition {
                        field: RuleField::Confidence,
                        op: RuleOp::Ge,
                        value: json!(0.8),
                    },
                ],
                action: Some(RuleAction::RaiseAlert),
                severity: Some(Severity::High),
                priority: Some(2),
            },
            t0,
        )
        .unwrap();
    invalidate_rules_cache();

    // Verify eval_compiled_condition matches eval_condition identically across all operators
    let subjects = [
        ConditionSubject {
            object_type: "firearm",
            confidence: 0.91,
            frames_confirmed: 4,
            associated_person: Some(101),
            zone_type: Some(ZoneType::Restricted),
            zone_name: Some("Vault"),
        },
        ConditionSubject {
            object_type: "person",
            confidence: 0.55,
            frames_confirmed: 2,
            associated_person: None,
            zone_type: Some(ZoneType::Public),
            zone_name: None,
        },
    ];
    let conditions = [
        RuleCondition {
            field: RuleField::ObjectType,
            op: RuleOp::In,
            value: json!(["firearm", "knife"]),
        },
        RuleCondition {
            field: RuleField::ObjectType,
            op: RuleOp::Ne,
            value: json!("backpack"),
        },
        RuleCondition {
            field: RuleField::Confidence,
            op: RuleOp::Gt,
            value: json!(0.8),
        },
        RuleCondition {
            field: RuleField::Confidence,
            op: RuleOp::Lt,
            value: json!(0.6),
        },
        RuleCondition {
            field: RuleField::FramesConfirmed,
            op: RuleOp::Ge,
            value: json!(4),
        },
        RuleCondition {
            field: RuleField::AssociatedPerson,
            op: RuleOp::Exists,
            value: json!(true),
        },
        RuleCondition {
            field: RuleField::AssociatedPerson,
            op: RuleOp::Missing,
            value: json!(null),
        },
        RuleCondition {
            field: RuleField::ZoneType,
            op: RuleOp::Eq,
            value: json!("restricted"),
        },
        RuleCondition {
            field: RuleField::ZoneDwellSeconds,
            op: RuleOp::Ge,
            value: json!(30),
        },
        RuleCondition {
            field: RuleField::AfterHours,
            op: RuleOp::Eq,
            value: json!(true),
        },
    ];
    for subj in &subjects {
        for cond in &conditions {
            let compiled = CompiledCondition::from_rule_condition(cond);
            for (dwell, ah) in [(10, false), (45, true)] {
                assert_eq!(
                    eval_condition(subj, dwell, ah, cond),
                    eval_compiled_condition(subj, dwell, ah, &compiled),
                    "mismatch on {cond:?} / {subj:?}"
                );
            }
        }
    }

    let mut acc = ObservationAccumulator::new("CAM-PERF", sample_digest());
    let obs: Vec<Observation> = (1..=5)
        .map(|id| Observation {
            track_id: id,
            object_type: ObjectType::Person,
            confidence: 0.9,
            bbox: BBox {
                x: 0.2,
                y: 0.2,
                w: 0.1,
                h: 0.1,
            },
        })
        .collect();

    // Push 5 frames (1 second total, well within 15s rules cache TTL) with 5 concurrent tracks
    for frame in 0..5 {
        let now = t0 + Duration::milliseconds(frame * 200);
        let outcome = acc.push(&spy, &obs, now).unwrap();
        assert_eq!(outcome.active_tracks, 5);
        if frame == 2 {
            assert_eq!(outcome.events_fired.len(), 5);
        }
    }

    // Rules loaded & compiled ONCE across all 5 frames!
    assert_eq!(spy.list_rules_calls.load(Ordering::SeqCst), 1);
    // All 5 active tracks persisted via ONE batch_update_tracks call per frame (5 total), ZERO individual update_track calls!
    assert_eq!(spy.update_track_calls.load(Ordering::SeqCst), 0);
    assert_eq!(spy.batch_update_calls.load(Ordering::SeqCst), 5);
    assert_eq!(spy.last_batch_len.load(Ordering::SeqCst), 5);

    // Invalidating rules cache forces exactly one reload on next frame
    invalidate_rules_cache();
    acc.push(&spy, &obs, t0 + Duration::milliseconds(1200))
        .unwrap();
    assert_eq!(spy.list_rules_calls.load(Ordering::SeqCst), 2);

    // Default EngineStore::batch_update_tracks fallback delegates to update_track per item
    struct FallbackBatchStore {
        inner: InMemoryStore,
        single_updates: AtomicUsize,
    }
    impl EngineStore for FallbackBatchStore {
        fn camera_exists(&self, camera_id: &str) -> Result<bool, StoreError> {
            self.inner.camera_exists(camera_id)
        }
        fn get_camera_zones(&self, camera_id: &str) -> Result<Vec<ZonePolygon>, StoreError> {
            self.inner.get_camera_zones(camera_id)
        }
        fn list_enabled_rules(&self) -> Result<Vec<Rule>, StoreError> {
            self.inner.list_enabled_rules()
        }
        fn create_track(&self, track: NewTrack) -> Result<Track, StoreError> {
            self.inner.create_track(track)
        }
        fn update_track(&self, update: TrackUpdate) -> Result<(), StoreError> {
            self.single_updates.fetch_add(1, Ordering::SeqCst);
            self.inner.update_track(update)
        }
        fn end_track(
            &self,
            db_id: &str,
            confidence: f64,
            frames_confirmed: u32,
            last_seen: chrono::DateTime<Utc>,
        ) -> Result<(), StoreError> {
            self.inner
                .end_track(db_id, confidence, frames_confirmed, last_seen)
        }
        fn end_camera_active_tracks(&self, camera_id: &str) -> Result<u64, StoreError> {
            self.inner.end_camera_active_tracks(camera_id)
        }
        fn create_event(&self, event: SecurityEvent) -> Result<SecurityEvent, StoreError> {
            self.inner.create_event(event)
        }
        fn record_rule_hit(
            &self,
            rule_id: &str,
            triggered_at: chrono::DateTime<Utc>,
        ) -> Result<(), StoreError> {
            self.inner.record_rule_hit(rule_id, triggered_at)
        }
        fn touch_camera_heartbeat(
            &self,
            camera_id: &str,
            captured_at: chrono::DateTime<Utc>,
        ) -> Result<(), StoreError> {
            self.inner.touch_camera_heartbeat(camera_id, captured_at)
        }
    }
    let fallback = FallbackBatchStore {
        inner: InMemoryStore::new(),
        single_updates: AtomicUsize::new(0),
    };
    let updates = vec![
        TrackUpdate {
            db_id: "t1".into(),
            confidence: 0.9,
            frames_confirmed: 3,
            bbox: BBox::default(),
            trail: vec![],
            current_zone: None,
            status: TrackStatus::Active,
            last_seen: t0,
        },
        TrackUpdate {
            db_id: "t2".into(),
            confidence: 0.85,
            frames_confirmed: 2,
            bbox: BBox::default(),
            trail: vec![],
            current_zone: None,
            status: TrackStatus::Active,
            last_seen: t0,
        },
    ];
    fallback.batch_update_tracks(&updates).unwrap();
    assert_eq!(fallback.single_updates.load(Ordering::SeqCst), 2);
}

#[test]
fn worker_telemetry_backward_compatibility_and_metrics_persistence() {
    let store = InMemoryStore::new();
    let coordinator = IngestCoordinator::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();

    let cam = store
        .create_camera(
            CameraCreateInput {
                id: "CAM-TEL".into(),
                name: "Telemetry Cam".into(),
                location: Some("Dock".into()),
                stream_url: Some("rtsp://127.0.0.1:8554/tel".into()),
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

    // Camera & CameraSummary omit "telemetry" when None (wire backward compatibility)
    let cam_json = serde_json::to_value(&cam).unwrap();
    assert!(cam_json.get("telemetry").is_none());
    let sum_json = serde_json::to_value(cam.summary()).unwrap();
    assert!(sum_json.get("telemetry").is_none());

    let session = Uuid::new_v4().to_string();

    // Legacy ingest JSON WITHOUT telemetry field deserializes & ingests cleanly
    let legacy_json = json!({
        "kind": "observations",
        "cameraId": "CAM-TEL",
        "sessionId": session,
        "frameId": 0,
        "capturedAt": t0.to_rfc3339(),
        "model": sample_digest(),
        "observations": []
    });
    let legacy_payload: IngestPayload = serde_json::from_value(legacy_json).unwrap();
    assert!(legacy_payload.telemetry.is_none());
    coordinator
        .ingest(&store, &legacy_payload, t0, None)
        .unwrap();
    assert!(store.get_camera("CAM-TEL").unwrap().unwrap().telemetry.is_none());

    // New ingest JSON WITH telemetry updates camera metrics and serializes into Camera & CameraSummary
    let t1 = t0 + Duration::milliseconds(200);
    let with_tel_json = json!({
        "kind": "observations",
        "cameraId": "CAM-TEL",
        "sessionId": session,
        "frameId": 1,
        "capturedAt": t1.to_rfc3339(),
        "model": sample_digest(),
        "observations": [],
        "telemetry": {
            "inferenceMs": 14.25,
            "fps": 28.5,
            "framesDropped": 3
        }
    });
    let with_tel_payload: IngestPayload = serde_json::from_value(with_tel_json).unwrap();
    assert_eq!(
        with_tel_payload.telemetry,
        Some(WorkerTelemetry {
            inference_ms: 14.25,
            fps: 28.5,
            frames_dropped: 3,
        })
    );
    coordinator
        .ingest(&store, &with_tel_payload, t1, None)
        .unwrap();

    let updated = store.get_camera("CAM-TEL").unwrap().unwrap();
    assert_eq!(
        updated.telemetry,
        Some(WorkerTelemetry {
            inference_ms: 14.25,
            fps: 28.5,
            frames_dropped: 3,
        })
    );
    let updated_json = serde_json::to_value(updated.summary()).unwrap();
    assert_eq!(updated_json["telemetry"]["inferenceMs"], json!(14.25));
    assert_eq!(updated_json["telemetry"]["fps"], json!(28.5));
    assert_eq!(updated_json["telemetry"]["framesDropped"], json!(3));

    // Invalid telemetry rejected
    assert!(validate_worker_telemetry(&WorkerTelemetry {
        inference_ms: -1.0,
        fps: 10.0,
        frames_dropped: 0,
    })
    .is_err());
    assert!(validate_worker_telemetry(&WorkerTelemetry {
        inference_ms: f64::NAN,
        fps: 10.0,
        frames_dropped: 0,
    })
    .is_err());
    assert!(validate_worker_telemetry(&WorkerTelemetry {
        inference_ms: 10.0,
        fps: f64::INFINITY,
        frames_dropped: 0,
    })
    .is_err());
}

// ─── RFC 4231 HMAC-SHA256 & Webhook Security Tests ───────────────────────────

#[test]
fn hmac_sha256_rfc4231_official_test_vectors_and_severity_ordering() {
    // RFC 4231 Section 4.2 Test Case 1
    let key1 = [0x0bu8; 20];
    assert_eq!(
        hmac_sha256_hex(&key1, b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );

    // RFC 4231 Section 4.3 Test Case 2
    assert_eq!(
        hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    // RFC 4231 Section 4.4 Test Case 3
    let key3 = [0xaau8; 20];
    let data3 = [0xddu8; 50];
    assert_eq!(
        hmac_sha256_hex(&key3, &data3),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );

    // RFC 4231 Section 4.5 Test Case 4
    let key4: Vec<u8> = (0x01u8..=0x19u8).collect();
    let data4 = [0xcdu8; 50];
    assert_eq!(
        hmac_sha256_hex(&key4, &data4),
        "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
    );

    // RFC 4231 Section 4.6 Test Case 5 (full 256-bit digest before 128-bit truncation)
    let key5 = [0x0cu8; 20];
    assert!(hmac_sha256_hex(&key5, b"Test With Truncation")
        .starts_with("a3b6167473100ee06e0c796c2955552b"));

    // RFC 4231 Section 4.7 Test Case 6 (key > 64-byte SHA-256 block size: 131 bytes)
    let key6 = [0xaau8; 131];
    assert_eq!(
        hmac_sha256_hex(&key6, b"Test Using Larger Than Block-Size Key - Hash Key First"),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );

    // RFC 4231 Section 4.8 Test Case 7 (131-byte key + 152-byte message)
    let key7 = [0xaau8; 131];
    let data7 = b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.";
    assert_eq!(
        hmac_sha256_hex(&key7, data7),
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
    );

    // Constant-time verification helper accepts raw hex and `sha256=` prefix
    let sig = hmac_sha256_hex(b"whsec_test", b"{\"ok\":true}");
    assert!(verify_hmac_sha256_hex(b"whsec_test", b"{\"ok\":true}", &sig));
    assert!(verify_hmac_sha256_hex(
        b"whsec_test",
        b"{\"ok\":true}",
        &format!("sha256={sig}")
    ));
    assert!(!verify_hmac_sha256_hex(
        b"whsec_wrong",
        b"{\"ok\":true}",
        &sig
    ));
    assert!(!verify_hmac_sha256_hex(
        b"whsec_test",
        b"{\"ok\":true}",
        "not-hex"
    ));

    // Severity ordering matrix
    let ordered = [
        Severity::Info,
        Severity::Suspicious,
        Severity::High,
        Severity::Critical,
    ];
    for (i, &ev) in ordered.iter().enumerate() {
        for (j, &min) in ordered.iter().enumerate() {
            assert_eq!(severity_meets_min(ev, min), i >= j);
        }
    }
}

#[test]
fn webhook_ssrf_url_validation_and_private_ip_defense() {
    let private_ips = [
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.1",
        "10.255.255.254",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.0.1",
        "192.168.255.254",
        "169.254.169.254",
        "169.254.0.1",
        "0.0.0.0",
        "0.1.2.3",
        "100.64.0.1",
        "100.127.255.254",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "fc00::1",
        "fd12:3456:789a::1",
        "fe80::1",
        "ff02::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:172.16.0.1",
        "::ffff:192.168.1.1",
        "::ffff:169.254.169.254",
        "::127.0.0.1",
        "64:ff9b::127.0.0.1",
        "64:ff9b::169.254.169.254",
        "64:ff9b:1::1",
        "64:ff9b:1::8.8.8.8",
        "2002:7f00:0001::1",
        "2002:a9fe:a9fe::1",
        "2002:0a00:0001::1",
    ];
    for raw in private_ips {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(is_private_ip(ip), "expected private/blocked IP: {raw}");
    }

    let public_ips = [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "172.15.255.255",
        "172.32.0.1",
        "198.51.100.10",
        "2001:4860:4860::8888",
        "2606:2800:220:1:248:1893:25c8:1946",
        "::ffff:93.184.216.34",
        "64:ff9b::8.8.8.8",
        "2002:5db8:d822::1",
    ];
    for raw in public_ips {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(!is_private_ip(ip), "expected public/allowed IP: {raw}");
    }

    // Valid public HTTPS webhook
    assert!(validate_webhook_url("https://hooks.example.com/soc?token=abc", false).is_ok());
    assert!(validate_webhook_url("https://93.184.216.34/webhook", false).is_ok());

    // Blocked when allow_private = false
    let blocked_default = [
        "http://hooks.example.com/soc",
        "http://127.0.0.1:9000/hook",
        "http://localhost:9000/hook",
        "http://[::1]:9000/hook",
        "https://localhost/hook",
        "https://api.localhost/hook",
        "https://printer.local/hook",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://127.0.0.1/hook",
        "https://10.0.0.5/hook",
        "https://172.16.5.4/hook",
        "https://192.168.1.50/hook",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::1]/hook",
        "https://[fc00::1]/hook",
        "https://[fe80::1]/hook",
        "https://[::ffff:127.0.0.1]/hook",
        "https://[::ffff:169.254.169.254]/hook",
        // Obfuscated decimal / hex IPv4 loopback canonicalized by WHATWG URL parser
        "https://2130706433/hook",
        "https://0x7f000001/hook",
        // Embedded credentials ALWAYS forbidden
        "https://user:pass@hooks.example.com/soc",
        "https://user@hooks.example.com/soc",
        // Non-HTTP schemes
        "file:///etc/passwd",
        "ftp://hooks.example.com/soc",
    ];
    for url in blocked_default {
        assert!(
            validate_webhook_url(url, false).is_err(),
            "expected SSRF/validation rejection for {url}"
        );
    }

    // With allow_private = true: loopback http:// and private https:// allowed,
    // while non-loopback http:// and embedded credentials remain strictly rejected!
    assert!(validate_webhook_url("http://127.0.0.1:9000/hook", true).is_ok());
    assert!(validate_webhook_url("http://localhost:9000/hook", true).is_ok());
    assert!(validate_webhook_url("http://[::1]:9000/hook", true).is_ok());
    assert!(validate_webhook_url("https://10.0.0.5/hook", true).is_ok());
    assert!(validate_webhook_url("http://10.0.0.5/hook", true).is_err());
    assert!(validate_webhook_url("http://hooks.example.com/hook", true).is_err());
    assert!(validate_webhook_url("https://user:pass@127.0.0.1/hook", true).is_err());
}

#[test]
fn webhooks_audit_logs_and_sse_contracts() {
    let store = InMemoryStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 16, 0, 0).unwrap();

    // Create webhook with signing secret & eventTypes (deduped)
    let input = validate_webhook_create(
        WebhookCreateInput {
            name: "  SIEM Escalations ".into(),
            url: "https://hooks.example.com/soc".into(),
            enabled: Some(true),
            min_severity: Some(Severity::High),
            event_types: vec![
                "weapon_person_association".into(),
                "zone_intrusion".into(),
                "zone_intrusion".into(),
            ],
            secret: Some("super-secret-signing-key".into()),
        },
        false,
    )
    .unwrap();
    let wh = store.create_webhook(input, t0).unwrap();
    assert_eq!(wh.name, "SIEM Escalations");
    assert_eq!(
        wh.event_types,
        vec![
            "weapon_person_association".to_string(),
            "zone_intrusion".to_string()
        ]
    );
    assert_eq!(wh.secret.as_deref(), Some("super-secret-signing-key"));

    // Invalid eventTypes rejected (>32 or bad filter token)
    assert!(validate_webhook_create(
        WebhookCreateInput {
            name: "Bad Token".into(),
            url: "https://hooks.example.com/soc".into(),
            enabled: None,
            min_severity: None,
            event_types: vec!["_bad_leading_underscore".into()],
            secret: None,
        },
        false
    )
    .is_err());
    assert!(validate_webhook_create(
        WebhookCreateInput {
            name: "Too Many".into(),
            url: "https://hooks.example.com/soc".into(),
            enabled: None,
            min_severity: None,
            event_types: (0..33).map(|i| format!("evt_{i}")).collect(),
            secret: None,
        },
        false
    )
    .is_err());

    // Debug output & WebhookPublic NEVER expose raw secret
    let dbg_str = format!("{wh:?}");
    assert!(!dbg_str.contains("super-secret-signing-key"));
    assert!(dbg_str.contains("[REDACTED]"));

    let pub_wh = wh.to_public();
    assert!(pub_wh.has_secret);
    let pub_json = serde_json::to_string(&pub_wh).unwrap();
    assert!(!pub_json.contains("super-secret-signing-key"));
    assert!(pub_json.contains("\"hasSecret\":true"));

    // Delivery recording tracks success and failure counts
    store
        .record_webhook_delivery(&wh.id, Some(200), None, t0 + Duration::seconds(10))
        .unwrap();
    store
        .record_webhook_delivery(
            &wh.id,
            Some(502),
            Some("upstream bad gateway"),
            t0 + Duration::seconds(20),
        )
        .unwrap();
    let after_deliv = store.get_webhook(&wh.id).unwrap().unwrap();
    assert_eq!(after_deliv.delivery_count, 2);
    assert_eq!(after_deliv.failure_count, 1);
    assert_eq!(after_deliv.last_status, Some(502));
    assert_eq!(after_deliv.last_error.as_deref(), Some("upstream bad gateway"));

    // Patching secret with null clears it; omitting keeps existing
    let clear_patch: WebhookPatchInput = serde_json::from_str(r#"{"secret":null}"#).unwrap();
    let patched = store
        .patch_webhook(&wh.id, validate_webhook_patch(clear_patch, false).unwrap())
        .unwrap();
    assert!(!patched.to_public().has_secret);
    assert_eq!(store.list_webhooks().unwrap().len(), 1);
    store.delete_webhook(&wh.id).unwrap();
    assert!(store.list_webhooks().unwrap().is_empty());

    // Delivery payload constructors
    let test_payload = WebhookDeliveryPayload::for_test(t0);
    assert_eq!(test_payload.kind, "webhook_test");
    assert!(test_payload.event.is_none());
    assert!(test_payload.message.is_some());

    // Audit logs CRUD & filtering
    store
        .append_audit_log("op.alice", "create", "camera", "CAM-01", Some("added gate"), t0)
        .unwrap();
    store
        .append_audit_log(
            "op.bob",
            "patch",
            "event",
            "EVT-1",
            Some("status -> resolved"),
            t0 + Duration::seconds(5),
        )
        .unwrap();
    let all_audit = store
        .list_audit_logs(&AuditLogFilter {
            limit: 20,
            offset: 0,
            resource_type: None,
            actor: None,
        })
        .unwrap();
    assert_eq!(all_audit.total, 2);
    assert_eq!(all_audit.items[0].actor, "op.bob"); // newest first

    let filtered = store
        .list_audit_logs(&AuditLogFilter {
            limit: 20,
            offset: 0,
            resource_type: Some("camera".into()),
            actor: Some("op.alice".into()),
        })
        .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.items[0].resource_id, "CAM-01");

    // SSE tagged JSON serialization across ALL 8 variants
    let sample_evt = SecurityEvent {
        id: "EVT-SSE-1".into(),
        camera_id: "CAM-01".into(),
        event_type: "zone_intrusion".into(),
        severity: Severity::High,
        object: Some("person".into()),
        person_track: None,
        confidence: 0.88,
        zone: Some("Vault".into()),
        model: sample_digest(),
        timestamp: t0,
        frames_confirmed: 3,
        summary: "intrusion".into(),
        evidence: Evidence::default(),
        status: EventStatus::Open,
        acknowledged_by: None,
        acknowledged_at: None,
        notes: None,
        rule_id: None,
    };
    let cam_summary = CameraSummary {
        id: "CAM-01".into(),
        name: "North".into(),
        location: "Gate".into(),
        status: CameraStatus::Online,
        model_tier: ModelTier::Yolo26nEdge,
        snapshot: None,
        last_heartbeat: Some(t0),
        telemetry: None,
    };
    let sys_log = SystemLog {
        id: "log-1".into(),
        ts: t0,
        level: LogLevel::Info,
        component: "watchdog".into(),
        message: "ok".into(),
    };
    let all_sse = [
        (
            SseMessage::EventCreated(Box::new(sample_evt.clone())),
            "event_created",
        ),
        (
            SseMessage::EventUpdated(Box::new(sample_evt)),
            "event_updated",
        ),
        (
            SseMessage::CameraUpdated(Box::new(cam_summary)),
            "camera_updated",
        ),
        (
            SseMessage::TrackBatch {
                camera_id: "CAM-01".into(),
                active_tracks: 3,
                events_fired: vec!["EVT-1".into()],
                ts: t0,
            },
            "track_batch",
        ),
        (
            SseMessage::RuleChanged {
                rule_id: "rule-1".into(),
                action: "updated".into(),
            },
            "rule_changed",
        ),
        (
            SseMessage::ModelChanged {
                model_id: "m-1".into(),
                status: ModelStatus::Active,
            },
            "model_changed",
        ),
        (
            SseMessage::AuditRecorded(Box::new(all_audit.items[0].clone())),
            "audit_recorded",
        ),
        (
            SseMessage::SystemLogAdded(Box::new(sys_log)),
            "system_log_added",
        ),
    ];
    for (msg, expected_tag) in all_sse {
        assert_eq!(msg.event_name(), expected_tag);
        let val = serde_json::to_value(&msg).unwrap();
        assert_eq!(val["type"], json!(expected_tag));
        assert!(val.get("data").is_some());
        let roundtrip: SseMessage = serde_json::from_value(val).unwrap();
        assert_eq!(roundtrip, msg);
    }
}

// ─── Safe CSV Export Tests ───────────────────────────────────────────────────

#[test]
fn events_to_csv_rfc4180_quoting_and_formula_injection_neutralization() {
    assert_eq!(csv_escape_field("normal text"), "normal text");
    assert_eq!(csv_escape_field("=SUM(A1:A2)"), "'=SUM(A1:A2)");
    assert_eq!(csv_escape_field("+cmd|' /C calc'!A0"), "'+cmd|' /C calc'!A0");
    assert_eq!(csv_escape_field("-2+3"), "'-2+3");
    assert_eq!(csv_escape_field("@SUM(1+1)"), "'@SUM(1+1)");
    assert_eq!(csv_escape_field("\t=1+1"), "'\t=1+1");
    assert_eq!(csv_escape_field("\r=1+1"), "\"'\r=1+1\"");
    assert_eq!(csv_escape_field("\n=CMD()"), "\"'\n=CMD()\"");
    assert_eq!(csv_escape_field("   =CMD()"), "'   =CMD()");
    assert_eq!(csv_escape_field("  +1+1"), "'  +1+1");
    assert_eq!(
        csv_escape_field("=HYPERLINK(\"http://evil.example\",\"click\")"),
        "\"'=HYPERLINK(\"\"http://evil.example\"\",\"\"click\"\")\""
    );
    assert_eq!(
        csv_escape_field("hello, \"world\"\nline2"),
        "\"hello, \"\"world\"\"\nline2\""
    );

    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let evt = SecurityEvent {
        id: "EVT-CSV-1".into(),
        camera_id: "CAM-01".into(),
        event_type: "weapon_detection".into(),
        severity: Severity::Critical,
        object: Some("knife".into()),
        person_track: Some(101),
        confidence: 0.912,
        zone: Some("=Vault, \"North\"".into()),
        model: sample_digest(),
        timestamp: t0,
        frames_confirmed: 4,
        summary: "+Alert with, comma and \"quotes\"".into(),
        evidence: Evidence::default(),
        status: EventStatus::Acknowledged,
        acknowledged_by: Some("@admin".into()),
        acknowledged_at: Some(t0 + Duration::seconds(30)),
        notes: Some("-review\tneeded".into()),
        rule_id: Some("rule-1".into()),
    };

    let csv = events_to_csv(&[evt]);
    assert!(csv.ends_with("\r\n"));
    let lines: Vec<&str> = csv.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("id,timestamp,cameraId,type,severity,status,"));
    // Verify formula-prefixed cells are neutralized and properly RFC 4180 quoted
    assert!(lines[1].contains("\"'=Vault, \"\"North\"\"\""));
    assert!(lines[1].contains("\"'+Alert with, comma and \"\"quotes\"\"\""));
    assert!(lines[1].contains(",'@admin,"));
    assert!(lines[1].contains(",'-review\tneeded"));
}

// ─── Dashboard Stats Equivalence Tests ───────────────────────────────────────

#[test]
fn build_dashboard_from_stats_matches_build_dashboard_data_exactly() {
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 15, 30, 0).unwrap();
    let cam_online = Camera {
        id: "CAM-1".into(),
        name: "North".into(),
        location: "Lobby".into(),
        stream_url: "".into(),
        resolution: "1920x1080".into(),
        fps: 25,
        orientation: Orientation::FixedDome,
        status: CameraStatus::Online,
        model_tier: ModelTier::Yolo26nEdge,
        zones: vec![],
        calibration: serde_json::Map::new(),
        edge_device: None,
        snapshot: None,
        last_heartbeat: Some(now),
        telemetry: Some(WorkerTelemetry {
            inference_ms: 11.2,
            fps: 25.0,
            frames_dropped: 0,
        }),
        created_at: now - Duration::days(1),
    };
    let mut cam_degraded = cam_online.clone();
    cam_degraded.id = "CAM-2".into();
    cam_degraded.status = CameraStatus::Degraded;
    cam_degraded.telemetry = None;

    let make_evt = |id: &str, ts: chrono::DateTime<Utc>, sev: Severity, status: EventStatus, conf: f64| {
        SecurityEvent {
            id: id.into(),
            camera_id: "CAM-1".into(),
            event_type: "zone_intrusion".into(),
            severity: sev,
            object: Some("person".into()),
            person_track: None,
            confidence: conf,
            zone: Some("Vault".into()),
            model: sample_digest(),
            timestamp: ts,
            frames_confirmed: 3,
            summary: "test".into(),
            evidence: Evidence::default(),
            status,
            acknowledged_by: None,
            acknowledged_at: None,
            notes: None,
            rule_id: None,
        }
    };

    let events_24h = vec![
        // Inside 24h window (now - 23h45m = yesterday 15:45), BEFORE oldest hourly slot (yesterday 16:00)
        make_evt(
            "E-OLD",
            now - Duration::hours(23) - Duration::minutes(45),
            Severity::Info,
            EventStatus::Dismissed,
            0.61,
        ),
        // Yesterday 18:15 (before today UTC midnight, inside hourly bucket)
        make_evt(
            "E-YEST",
            Utc.with_ymd_and_hms(2026, 6, 14, 18, 15, 0).unwrap(),
            Severity::Suspicious,
            EventStatus::Resolved,
            0.73,
        ),
        // Today 00:05 UTC (counts in `today` AND hourly bucket)
        make_evt(
            "E-TODAY1",
            Utc.with_ymd_and_hms(2026, 6, 15, 0, 5, 0).unwrap(),
            Severity::High,
            EventStatus::Acknowledged,
            0.84,
        ),
        // Today 15:10 UTC (current hour bucket)
        make_evt(
            "E-TODAY2",
            Utc.with_ymd_and_hms(2026, 6, 15, 15, 10, 0).unwrap(),
            Severity::Critical,
            EventStatus::Open,
            0.955,
        ),
        // Today 15:25 UTC (same current hour bucket, escalated)
        make_evt(
            "E-TODAY3",
            Utc.with_ymd_and_hms(2026, 6, 15, 15, 25, 0).unwrap(),
            Severity::Critical,
            EventStatus::Escalated,
            0.912,
        ),
    ];

    let recent_events = vec![
        events_24h[4].clone(),
        events_24h[3].clone(),
        events_24h[2].clone(),
    ];
    let open_by_sev = BTreeMap::from([("critical".to_string(), 1u64)]);
    let active_model = Some(ActiveModelSummary {
        id: "yolo26n-v1".into(),
        variant: "yolo26n".into(),
        tier: "edge".into(),
    });

    // Reference output from full event scan
    let via_events = build_dashboard_data(
        vec![cam_online.clone(), cam_degraded.clone()],
        2,
        vec![],
        events_24h.clone(),
        open_by_sev.clone(),
        recent_events.clone(),
        vec![events_24h[3].clone()],
        vec![],
        active_model.clone(),
        now,
    );

    // Simulated SQL-aggregated stats (sparse status map + sparse hourly buckets)
    let mut sql_stats = DashboardEventStats {
        last24h: 5,
        today: 3,
        severity24h: SeverityCounts {
            critical: 2,
            high: 1,
            suspicious: 1,
            info: 1,
        },
        status_breakdown: BTreeMap::from([
            ("open".into(), 1),
            ("escalated".into(), 1),
            ("acknowledged".into(), 1),
            ("resolved".into(), 1),
            ("dismissed".into(), 1),
        ]),
        avg_confidence: None,
        hourly_buckets: BTreeMap::new(),
    };
    sql_stats.add_hourly_count(
        Utc.with_ymd_and_hms(2026, 6, 14, 18, 0, 0).unwrap(),
        Severity::Suspicious,
        1,
    );
    sql_stats.add_hourly_count(
        Utc.with_ymd_and_hms(2026, 6, 15, 0, 0, 0).unwrap(),
        Severity::High,
        1,
    );
    sql_stats.add_hourly_count(
        Utc.with_ymd_and_hms(2026, 6, 15, 15, 0, 0).unwrap(),
        Severity::Critical,
        2,
    );

    let via_stats = build_dashboard_from_stats(
        vec![cam_online, cam_degraded],
        2,
        vec![],
        sql_stats,
        open_by_sev,
        recent_events,
        vec![events_24h[3].clone()],
        vec![],
        active_model,
        now,
    );

    assert_eq!(via_events, via_stats);
    assert_eq!(via_stats.events.last24h, 5);
    assert_eq!(via_stats.events.today, 3);
    assert_eq!(via_stats.events.hourly.len(), 24);
    assert_eq!(via_stats.events.hourly.last().unwrap().critical, 2);
}

// ─── Watchdog & Retention Maintenance Tests ──────────────────────────────────

#[test]
fn watchdog_mark_stale_cameras_and_retention_prune_old_data() {
    let store = InMemoryStore::new();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    for id in ["CAM-FRESH", "CAM-DEGRADE", "CAM-OFFLINE", "CAM-NEVER-HB"] {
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

    // Touch heartbeats at different ages relative to check_time = t0 + 200s
    let check_time = t0 + Duration::seconds(200);
    store
        .touch_camera_heartbeat("CAM-FRESH", check_time - Duration::seconds(10))
        .unwrap();
    store
        .touch_camera_heartbeat("CAM-DEGRADE", check_time - Duration::seconds(45))
        .unwrap();
    store
        .touch_camera_heartbeat("CAM-OFFLINE", check_time - Duration::seconds(150))
        .unwrap();

    // First sweep (degraded=30s, offline=120s)
    let transitions = store.mark_stale_cameras(check_time, 30, 120).unwrap();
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

    // Repeating at the same timestamp is idempotent (no duplicate transitions)
    assert!(store
        .mark_stale_cameras(check_time, 30, 120)
        .unwrap()
        .is_empty());

    // Advancing +90s pushes CAM-DEGRADE (now 135s stale) from Degraded -> Offline
    // and pushes CAM-FRESH (now 100s stale) from Online -> Degraded
    let transitions_2 = store
        .mark_stale_cameras(check_time + Duration::seconds(90), 30, 120)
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

    // Prune request validation
    assert!(validate_prune_request(PruneRequest { retention_days: 0 }).is_err());
    assert!(validate_prune_request(PruneRequest { retention_days: 3651 }).is_err());
    assert!(validate_prune_request(PruneRequest { retention_days: 1 }).is_ok());
    assert!(validate_prune_request(PruneRequest { retention_days: 3650 }).is_ok());

    // Seed old (40 days ago) and recent (5 days ago) tracks, events, and audit logs
    let old_ts = t0 - Duration::days(40);
    let recent_ts = t0 - Duration::days(5);

    // Old ended track -> SHOULD be pruned
    store
        .create_track(NewTrack {
            id: "trk-old-ended".into(),
            camera_id: "CAM-FRESH".into(),
            track_num: 1,
            object_type: "person".into(),
            confidence: 0.9,
            frames_confirmed: 3,
            status: TrackStatus::Ended,
            current_zone: None,
            bbox: BBox::default(),
            trail: vec![],
            first_seen: old_ts,
            last_seen: old_ts,
        })
        .unwrap();
    // Old ACTIVE track -> MUST NOT be pruned
    store
        .create_track(NewTrack {
            id: "trk-old-active".into(),
            camera_id: "CAM-FRESH".into(),
            track_num: 2,
            object_type: "person".into(),
            confidence: 0.9,
            frames_confirmed: 3,
            status: TrackStatus::Active,
            current_zone: None,
            bbox: BBox::default(),
            trail: vec![],
            first_seen: old_ts,
            last_seen: old_ts,
        })
        .unwrap();
    // Recent ended track -> MUST NOT be pruned
    store
        .create_track(NewTrack {
            id: "trk-recent-ended".into(),
            camera_id: "CAM-FRESH".into(),
            track_num: 3,
            object_type: "person".into(),
            confidence: 0.9,
            frames_confirmed: 3,
            status: TrackStatus::Ended,
            current_zone: None,
            bbox: BBox::default(),
            trail: vec![],
            first_seen: recent_ts,
            last_seen: recent_ts,
        })
        .unwrap();

    for (id, ts, status) in [
        ("EVT-OLD-RESOLVED", old_ts, EventStatus::Resolved),
        ("EVT-OLD-DISMISSED", old_ts, EventStatus::Dismissed),
        ("EVT-OLD-OPEN", old_ts, EventStatus::Open),
        ("EVT-OLD-ACK", old_ts, EventStatus::Acknowledged),
        ("EVT-OLD-ESCALATED", old_ts, EventStatus::Escalated),
        ("EVT-RECENT-RESOLVED", recent_ts, EventStatus::Resolved),
    ] {
        store
            .create_event(SecurityEvent {
                id: id.into(),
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
                summary: id.into(),
                evidence: Evidence::default(),
                status,
                acknowledged_by: None,
                acknowledged_at: None,
                notes: None,
                rule_id: None,
            })
            .unwrap();
    }

    store
        .append_audit_log("op.alice", "create", "camera", "CAM-1", None, old_ts)
        .unwrap();
    store
        .append_audit_log("op.alice", "patch", "camera", "CAM-1", None, recent_ts)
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

    // Remaining records intact (open/acknowledged/escalated old events and recent closed event preserved!)
    assert!(store.get_track("trk-old-ended").unwrap().is_none());
    assert!(store.get_track("trk-old-active").unwrap().is_some());
    assert!(store.get_track("trk-recent-ended").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-RESOLVED").unwrap().is_none());
    assert!(store.get_event("EVT-OLD-DISMISSED").unwrap().is_none());
    assert!(store.get_event("EVT-OLD-OPEN").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-ACK").unwrap().is_some());
    assert!(store.get_event("EVT-OLD-ESCALATED").unwrap().is_some());
    assert!(store.get_event("EVT-RECENT-RESOLVED").unwrap().is_some());
    assert_eq!(
        store
            .list_audit_logs(&AuditLogFilter {
                limit: 10,
                offset: 0,
                resource_type: None,
                actor: None,
            })
            .unwrap()
            .total,
        1
    );
}

// ─── Worker Stream URL & HTTP(S) SSRF Validation Tests ───────────────────────

#[test]
fn validation_worker_stream_url_ssrf_and_policy_matrix() {
    // 1. RTSP / RTSPS (including private LAN IPs & credentials) allowed in both policies
    for rtsp in [
        "rtsp://192.168.1.10:554/stream1",
        "rtsp://admin:secret@10.0.0.15:554/h264",
        "rtsps://vms.local:322/cam01",
        "rtsp://127.0.0.1:8554/lobby",
    ] {
        assert!(
            validate_worker_stream_url(rtsp, false).is_ok(),
            "RTSP must be allowed by default: {rtsp}"
        );
        assert!(
            validate_worker_stream_url(rtsp, true).is_ok(),
            "RTSP must be allowed when private HTTP enabled: {rtsp}"
        );
        assert!(validate_rtsp_stream_url(rtsp).is_ok());
    }
    // Existing validate_rtsp_stream_url stays strictly RTSP/RTSPS-only
    assert!(validate_rtsp_stream_url("https://cams.example.com/live.m3u8").is_err());

    // 2. Public HTTPS HLS & MJPEG URLs (including query strings) allowed in both policies
    for public_https in [
        "https://cams.example.com/live/cam1.m3u8",
        "https://cams.example.com:8443/mjpeg?token=abc123&ch=1",
        "https://93.184.216.34/streams/cam.m3u8",
    ] {
        assert!(
            validate_worker_stream_url(public_https, false).is_ok(),
            "public HTTPS stream must succeed: {public_https}"
        );
        assert!(validate_worker_stream_url(public_https, true).is_ok());
    }

    // 3. SSRF-blocked private/loopback/metadata/IPv4-mapped/NAT64/6to4 HTTPS URLs when allow_private_http = false
    for private_https in [
        "https://169.254.169.254/cam.m3u8",
        "https://127.0.0.1/live.m3u8",
        "https://127.0.0.2:8443/live.m3u8",
        "https://[::1]/live.m3u8",
        "https://localhost/live.m3u8",
        "https://cam.localhost/live.m3u8",
        "https://10.0.0.5/mjpeg",
        "https://172.16.0.10/mjpeg",
        "https://192.168.1.50/cam.m3u8",
        "https://[::ffff:127.0.0.1]/cam",
        "https://[::ffff:169.254.169.254]/cam.m3u8",
        "https://[64:ff9b::169.254.169.254]/cam.m3u8",
        "https://[2002:7f00:0001::]/cam.m3u8",
        "https://[fe80::1]/cam.m3u8",
        "https://[fc00::1]/cam.m3u8",
        "https://0.0.0.0/cam.m3u8",
        "https://metadata.google.internal/computeMetadata/v1/",
        "https://printer.local/mjpeg",
    ] {
        assert!(
            validate_worker_stream_url(private_https, false).is_err(),
            "must block private HTTPS stream by default: {private_https}"
        );
        assert!(
            validate_stream_url(private_https).is_err(),
            "validate_stream_url must also block: {private_https}"
        );
        // When allow_private_http == true, private HTTPS IS permitted for dev/test
        assert!(
            validate_worker_stream_url(private_https, true).is_ok(),
            "dev/test private HTTPS should be permitted when allow_private_http=true: {private_https}"
        );
    }

    // 4. Plaintext HTTP: rejected everywhere when allow_private_http = false;
    //    only loopback allowed when allow_private_http = true.
    for loopback_http in [
        "http://127.0.0.1:8080/live.m3u8",
        "http://localhost:8080/mjpeg",
        "http://[::1]:8080/live.m3u8",
    ] {
        assert!(validate_worker_stream_url(loopback_http, false).is_err());
        assert!(validate_worker_stream_url(loopback_http, true).is_ok());
    }
    for non_loopback_http in [
        "http://example.com/cam.m3u8",
        "http://93.184.216.34/cam.m3u8",
        "http://10.0.0.5/mjpeg",
        "http://169.254.169.254/latest/meta-data/",
    ] {
        assert!(validate_worker_stream_url(non_loopback_http, false).is_err());
        assert!(
            validate_worker_stream_url(non_loopback_http, true).is_err(),
            "non-loopback plaintext HTTP must ALWAYS be rejected: {non_loopback_http}"
        );
    }

    // 5. Embedded credentials, #fragment, bad schemes, control chars ALWAYS rejected on HTTP(S)
    for always_bad in [
        "https://u:p@example.com/cam.m3u8",
        "https://user@example.com/cam.m3u8",
        "http://u:p@127.0.0.1:8080/cam.m3u8",
        "https://example.com/cam.m3u8#frag",
        "http://127.0.0.1:8080/cam.m3u8#frag",
        "file:///etc/passwd",
        "ftp://example.com/cam.m3u8",
        "https://example.com/cam\n.m3u8",
        "https:///no-host.m3u8",
        "https://\\example.com/cam.m3u8",
        "https:/rebind.example.com/live.m3u8",
        "https:rebind.example.com/live.m3u8",
        "http:/127.0.0.1:8080/live.m3u8",
        "http:127.0.0.1:8080/live.m3u8",
        "https://",
        "",
    ] {
        assert!(
            validate_worker_stream_url(always_bad, false).is_err(),
            "must reject (allow_private=false): {always_bad}"
        );
        assert!(
            validate_worker_stream_url(always_bad, true).is_err(),
            "must reject (allow_private=true): {always_bad}"
        );
    }

    // 6. CameraCreate & IngestCameraRegister policy helpers
    let make_ingest = |url: &str| IngestCameraRegisterInput {
        camera_id: "cam-hls-1".into(),
        name: "Public HLS".into(),
        location: None,
        stream_url: url.into(),
        resolution: None,
        fps: None,
        model_tier: None,
    };
    assert!(validate_ingest_camera_register(make_ingest("https://cams.example.com/live.m3u8")).is_ok());
    assert!(validate_ingest_camera_register(make_ingest("https://169.254.169.254/cam.m3u8")).is_err());
    assert!(validate_ingest_camera_register(make_ingest("http://127.0.0.1:8080/live.m3u8")).is_err());
    assert!(validate_ingest_camera_register_with_policy(
        make_ingest("http://127.0.0.1:8080/live.m3u8"),
        true
    )
    .is_ok());

    let make_cam = |url: &str| CameraCreateInput {
        id: "cam-op-1".into(),
        name: "Op Cam".into(),
        location: None,
        stream_url: Some(url.into()),
        resolution: None,
        fps: None,
        orientation: None,
        model_tier: None,
        zones: None,
        calibration: None,
        edge_device: None,
        snapshot: None,
    };
    assert!(validate_camera_create(make_cam("https://cams.example.com/mjpeg")).is_ok());
    assert!(validate_camera_create(make_cam("https://127.0.0.1/mjpeg")).is_err());
    assert!(validate_camera_create(make_cam("http://example.com/cam.m3u8")).is_err());
    assert!(validate_camera_create_with_policy(make_cam("http://127.0.0.1:8080/mjpeg"), true).is_ok());
}
