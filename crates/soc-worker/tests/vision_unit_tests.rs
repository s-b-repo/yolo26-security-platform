use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, Utc};
use clap::Parser;
use soc_core::{
    validate_worker_telemetry, BBox, CameraStatus, IngestCameraRecord, ModelTier, ObjectType,
};

use soc_worker::capture::{
    verify_http_stream_ssrf, verify_http_stream_ssrf_with_resolver, FfmpegCaptureConfig,
    FrameSource, LatestFrameSlot, RecvStatus, SlotFrameSource,
};
use soc_worker::client::encode_rgb24_to_jpeg;
use soc_worker::config::{WorkerCli, WorkerConfig};
use soc_worker::onnx::{load_class_names_file, parse_class_names};
use soc_worker::ort_ffi::ExecutionProvider;
use soc_worker::tracker::{ByteTracker, TrackerConfig};
use soc_worker::worker::{PipelineTelemetry, PreEventFrameRing, RgbFrame};
use soc_worker::yolo::{
    bbox_iou, class_aware_nms, decode_yolo_output, letterbox_rgb24_to_nchw, unletterbox_xyxy,
    LetterboxParams, LetterboxScratch, RawDetection, LETTERBOX_PAD_VALUE,
};

// ─── Letterbox / Un-Letterbox Tests ──────────────────────────────────────────

#[test]
fn letterbox_640x480_to_640x640_fast_path_and_unletterbox_roundtrip() {
    let w = 640u32;
    let h = 480u32;
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    // Mark pixel (100, 50) as pure red (255, 0, 0) and (639, 479) as pure blue (0, 0, 255).
    let idx_red = (50 * w as usize + 100) * 3;
    rgb[idx_red] = 255;
    let idx_blue = (479 * w as usize + 639) * 3;
    rgb[idx_blue + 2] = 255;

    let (tensor, lb) = letterbox_rgb24_to_nchw(&rgb, w, h, 640, 640).expect("letterbox succeeds");
    assert_eq!(tensor.len(), 3 * 640 * 640);
    assert_eq!(lb.new_w, 640);
    assert_eq!(lb.new_h, 480);
    assert_eq!(lb.pad_left, 0);
    assert_eq!(lb.pad_top, 80);

    let plane = 640 * 640;
    // Top border row y=0 should be padded with 114/255.0 across all 3 channels.
    assert!((tensor[0] - LETTERBOX_PAD_VALUE).abs() < 1e-6);
    assert!((tensor[plane] - LETTERBOX_PAD_VALUE).abs() < 1e-6);
    assert!((tensor[2 * plane] - LETTERBOX_PAD_VALUE).abs() < 1e-6);

    // Bottom border row y=639 should also be padded.
    let bottom_px = 639 * 640 + 10;
    assert!((tensor[bottom_px] - LETTERBOX_PAD_VALUE).abs() < 1e-6);

    // Pixel (100, 50) maps to (100, 50 + 80 = 130) with R=1.0, G=0.0, B=0.0.
    let p_red = 130 * 640 + 100;
    assert!((tensor[p_red] - 1.0).abs() < 1e-6);
    assert!((tensor[plane + p_red] - 0.0).abs() < 1e-6);
    assert!((tensor[2 * plane + p_red] - 0.0).abs() < 1e-6);

    // Pixel (639, 479) maps to (639, 559) with B=1.0.
    let p_blue = 559 * 640 + 639;
    assert!((tensor[2 * plane + p_blue] - 1.0).abs() < 1e-6);

    // Un-letterbox round-trip maps model box back to exact original frame pixels.
    let (ox1, oy1, ox2, oy2) = unletterbox_xyxy(100.0, 130.0, 300.0, 330.0, &lb);
    assert!((ox1 - 100.0).abs() < 1e-4);
    assert!((oy1 - 50.0).abs() < 1e-4);
    assert!((ox2 - 300.0).abs() < 1e-4);
    assert!((oy2 - 250.0).abs() < 1e-4);
}

#[test]
fn letterbox_1920x1080_and_portrait_480x800_bilinear_scaling() {
    // Landscape 1920x1080 -> 640x360 with top/bottom 140px pad.
    let solid_green = [0u8, 255u8, 0u8].repeat(1920 * 1080);
    let (tensor, lb) =
        letterbox_rgb24_to_nchw(&solid_green, 1920, 1080, 640, 640).expect("landscape letterbox");
    assert_eq!(lb.new_w, 640);
    assert_eq!(lb.new_h, 360);
    assert_eq!(lb.pad_left, 0);
    assert_eq!(lb.pad_top, 140);

    let plane = 640 * 640;
    let center = 320 * 640 + 320;
    assert!((tensor[center] - 0.0).abs() < 1e-5);
    assert!((tensor[plane + center] - 1.0).abs() < 1e-5);
    assert!((tensor[2 * plane + center] - 0.0).abs() < 1e-5);
    // Un-letterbox exactness for 1920x1080 box.
    let (ox1, oy1, ox2, oy2) = unletterbox_xyxy(0.0, 140.0, 640.0, 500.0, &lb);
    assert!((ox1 - 0.0).abs() < 1e-3);
    assert!((oy1 - 0.0).abs() < 1e-3);
    assert!((ox2 - 1920.0).abs() < 1e-3);
    assert!((oy2 - 1080.0).abs() < 1e-3);

    // Portrait 480x800 -> 384x640 with left/right 128px pad.
    let solid_white = vec![255u8; 480 * 800 * 3];
    let (ptensor, plb) =
        letterbox_rgb24_to_nchw(&solid_white, 480, 800, 640, 640).expect("portrait letterbox");
    assert_eq!(plb.new_w, 384);
    assert_eq!(plb.new_h, 640);
    assert_eq!(plb.pad_left, 128);
    assert_eq!(plb.pad_top, 0);
    assert!((ptensor[0] - LETTERBOX_PAD_VALUE).abs() < 1e-6);
    assert!((ptensor[128] - 1.0).abs() < 1e-5);
}

#[test]
fn letterbox_rejects_invalid_dimensions_and_mismatched_buffer() {
    assert!(letterbox_rgb24_to_nchw(&[], 0, 480, 640, 640).is_err());
    assert!(letterbox_rgb24_to_nchw(&[0u8; 10], 64, 64, 64, 64).is_err());
    assert!(letterbox_rgb24_to_nchw(&[0u8; 12], 2, 2, 0, 64).is_err());
}

// ─── YOLO26 [1, N, 6] & Classic [1, 4+C, N] Decoding + NMS Tests ────────────

fn sample_letterbox_640x480() -> LetterboxParams {
    LetterboxParams {
        frame_w: 640,
        frame_h: 480,
        input_w: 640,
        input_h: 640,
        new_w: 640,
        new_h: 480,
        pad_left: 0,
        pad_top: 80,
        scale_x: 1.0,
        scale_y: 1.0,
    }
}

fn weapon_class_map() -> BTreeMap<usize, String> {
    BTreeMap::from([
        (0, "person".to_string()),
        (1, "knife".to_string()),
        (2, "handgun".to_string()),
        (3, "scissors".to_string()),
        (4, "truck".to_string()),
    ])
}

#[test]
fn decode_yolo26_end_to_end_nx6_maps_classes_unletterboxes_and_blocks_scissors() {
    let lb = sample_letterbox_640x480();
    let names = weapon_class_map();

    // Shape [1, 5, 6]:
    // row 0: person at model (64, 128, 192, 368) -> frame (64, 48, 192, 288) -> norm (0.1, 0.1, 0.2, 0.5)
    // row 1: handgun (maps to Firearm), slightly outside right/top edge -> clamped to [0, 1]
    // row 2: scissors -> MUST be dropped (never mapped to Knife!)
    // row 3: knife below conf threshold (0.35 < 0.40) -> dropped
    // row 4: truck -> maps to Vehicle
    let data: Vec<f32> = vec![
        64.0, 128.0, 192.0, 368.0, 0.91, 0.0, // person
        512.0, 60.0, 700.0, 200.0, 0.87, 2.0, // handgun -> Firearm (y1=-20 clamped to 0, x2=700 clamped to 640)
        100.0, 100.0, 200.0, 200.0, 0.99, 3.0, // scissors -> ignored
        100.0, 150.0, 180.0, 220.0, 0.35, 1.0, // knife below threshold -> ignored
        0.0, 200.0, 320.0, 440.0, 0.72, 4.0, // truck -> Vehicle
    ];

    let dets = decode_yolo_output(&data, &[1, 5, 6], &names, &lb, 0.40, 0.45)
        .expect("decode [1, N, 6]");
    assert_eq!(dets.len(), 3);

    // Sorted descending by confidence: person (0.91), firearm (0.87), vehicle (0.72).
    assert_eq!(dets[0].object_type, ObjectType::Person);
    assert!((dets[0].bbox.x - 0.1).abs() < 1e-4);
    assert!((dets[0].bbox.y - 0.1).abs() < 1e-4);
    assert!((dets[0].bbox.w - 0.2).abs() < 1e-4);
    assert!((dets[0].bbox.h - 0.5).abs() < 1e-4);

    assert_eq!(dets[1].object_type, ObjectType::Firearm);
    assert!((dets[1].bbox.x - 0.8).abs() < 1e-4);
    assert!((dets[1].bbox.y - 0.0).abs() < 1e-4);
    assert!((dets[1].bbox.w - 0.2).abs() < 1e-4);
    assert!((dets[1].bbox.h - 0.25).abs() < 1e-4);

    assert_eq!(dets[2].object_type, ObjectType::Vehicle);
    assert!(dets.iter().all(|d| d.object_type != ObjectType::Knife));
}

#[test]
fn decode_classic_yolo_transposed_4_plus_c_n_applies_class_aware_nms() {
    let lb = sample_letterbox_640x480();
    let names = weapon_class_map(); // C = 5 -> channels = 9
    let anchors = 4usize;
    let channels = 4 + 5;
    let mut data = vec![0.0_f32; channels * anchors];

    let mut set_anchor = |j: usize, cx: f32, cy: f32, w: f32, h: f32, cls: usize, score: f32| {
        data[j] = cx;
        data[anchors + j] = cy;
        data[2 * anchors + j] = w;
        data[3 * anchors + j] = h;
        data[(4 + cls) * anchors + j] = score;
    };

    // Anchor 0 & 1: two heavily overlapping Person boxes (IoU > 0.8) -> NMS keeps higher score (0.92).
    set_anchor(0, 200.0, 280.0, 100.0, 200.0, 0, 0.92);
    set_anchor(1, 204.0, 282.0, 100.0, 200.0, 0, 0.78);
    // Anchor 2: Handgun overlapping the EXACT same region as the person -> class-aware NMS MUST KEEP BOTH!
    set_anchor(2, 200.0, 280.0, 100.0, 200.0, 2, 0.88);
    // Anchor 3: Scissors high confidence -> MUST be dropped.
    set_anchor(3, 400.0, 300.0, 60.0, 60.0, 3, 0.97);

    let dets = decode_yolo_output(&data, &[1, channels as i64, anchors as i64], &names, &lb, 0.4, 0.45)
        .expect("decode classic [1, 4+C, N]");
    assert_eq!(dets.len(), 2);
    assert_eq!(dets[0].object_type, ObjectType::Person);
    assert!((dets[0].confidence - 0.92).abs() < 1e-4);
    assert_eq!(dets[1].object_type, ObjectType::Firearm);
    assert!((dets[1].confidence - 0.88).abs() < 1e-4);
}

#[test]
fn decode_disambiguates_two_class_classic_1_6_n_from_e2e_1_n_6() {
    let lb = sample_letterbox_640x480();
    let names = BTreeMap::from([(0, "knife".to_string()), (1, "firearm".to_string())]);
    // 2 classes -> 4 + C == 6! Classic shape is [1, 6, 10] (dim2 = 10 != 6).
    let anchors = 10usize;
    let mut data = vec![0.0_f32; 6 * anchors];
    data[3] = 320.0; // cx
    data[anchors + 3] = 320.0; // cy
    data[2 * anchors + 3] = 80.0; // w
    data[3 * anchors + 3] = 80.0; // h
    data[5 * anchors + 3] = 0.85; // class 1 = firearm

    let dets = decode_yolo_output(&data, &[1, 6, anchors as i64], &names, &lb, 0.4, 0.45)
        .expect("decode 2-class classic [1, 6, 10]");
    assert_eq!(dets.len(), 1);
    assert_eq!(dets[0].object_type, ObjectType::Firearm);
}

// ─── Class Names Metadata Parsing Tests ──────────────────────────────────────

#[test]
fn parse_class_names_supports_python_dict_json_object_and_json_array() {
    let py = "{0: 'person', 43: 'knife', 76: \"scissors\", 80: 'chef\\'s knife',}";
    let parsed = parse_class_names(py).expect("python dict parses");
    assert_eq!(parsed.get(&0).map(String::as_str), Some("person"));
    assert_eq!(parsed.get(&43).map(String::as_str), Some("knife"));
    assert_eq!(parsed.get(&76).map(String::as_str), Some("scissors"));
    assert_eq!(parsed.get(&80).map(String::as_str), Some("chef's knife"));

    let json_obj = r#"{"0": "person", "1": "knife", "2": "pistol"}"#;
    let parsed_obj = parse_class_names(json_obj).expect("JSON object parses");
    assert_eq!(parsed_obj.len(), 3);
    assert_eq!(parsed_obj.get(&2).map(String::as_str), Some("pistol"));

    let json_arr = r#"["person", "knife", "rifle"]"#;
    let parsed_arr = parse_class_names(json_arr).expect("JSON array parses");
    assert_eq!(parsed_arr.get(&0).map(String::as_str), Some("person"));
    assert_eq!(parsed_arr.get(&2).map(String::as_str), Some("rifle"));

    // Reject empty or malformed strings.
    assert!(parse_class_names("").is_err());
    assert!(parse_class_names("{}").is_err());
    assert!(parse_class_names("not valid metadata").is_err());

    // Fallback JSON file loading.
    let tmp = std::env::temp_dir().join(format!("soc-worker-names-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, json_obj).expect("write fallback json");
    let loaded = load_class_names_file(&tmp).expect("load fallback file");
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(loaded, parsed_obj);
}

// ─── ByteTrack Multi-Object Tracker Tests ────────────────────────────────────

fn det(object_type: ObjectType, confidence: f64, x: f64, y: f64, w: f64, h: f64) -> RawDetection {
    RawDetection {
        class_id: 0,
        class_name: object_type.as_str().to_string(),
        object_type,
        confidence,
        bbox: BBox { x, y, w, h },
    }
}

#[test]
fn bytetrack_maintains_persistent_ids_across_motion_low_conf_dip_and_brief_occlusion() {
    let mut tracker = ByteTracker::new(TrackerConfig {
        high_conf_thresh: 0.4,
        low_conf_thresh: 0.1,
        match_iou_thresh: 0.2,
        low_conf_iou_thresh: 0.25,
        max_age: 3,
        max_gap_ms: 5_000,
    });

    let t0 = Utc::now();
    // Frame 1: person + overlapping firearm spawn distinct track IDs 1 & 2.
    let obs1 = tracker.update(
        &[
            det(ObjectType::Person, 0.90, 0.10, 0.20, 0.20, 0.40),
            det(ObjectType::Firearm, 0.85, 0.15, 0.30, 0.08, 0.06),
            // Unmatched low-conf detection MUST NOT spawn a new track!
            det(ObjectType::Knife, 0.20, 0.80, 0.80, 0.05, 0.05),
        ],
        t0,
    );
    assert_eq!(obs1.len(), 2);
    let person_id = obs1.iter().find(|o| o.object_type == ObjectType::Person).unwrap().track_id;
    let firearm_id = obs1.iter().find(|o| o.object_type == ObjectType::Firearm).unwrap().track_id;
    assert_ne!(person_id, firearm_id);

    // Frame 2: both move right; firearm drops to low-conf (0.22) -> ByteTrack Stage 2 preserves firearm_id!
    let obs2 = tracker.update(
        &[
            det(ObjectType::Person, 0.91, 0.13, 0.20, 0.20, 0.40),
            det(ObjectType::Firearm, 0.22, 0.18, 0.30, 0.08, 0.06),
        ],
        t0 + ChronoDuration::milliseconds(200),
    );
    assert_eq!(obs2.len(), 2);
    assert_eq!(
        obs2.iter().find(|o| o.object_type == ObjectType::Person).unwrap().track_id,
        person_id
    );
    let low_firearm = obs2.iter().find(|o| o.object_type == ObjectType::Firearm).unwrap();
    assert_eq!(low_firearm.track_id, firearm_id);
    assert!((low_firearm.confidence - 0.22).abs() < 1e-6);

    // Frame 3 & 4: firearm temporarily occluded (2 misses <= max_age=3), person keeps moving.
    let obs3 = tracker.update(
        &[det(ObjectType::Person, 0.92, 0.16, 0.20, 0.20, 0.40)],
        t0 + ChronoDuration::milliseconds(400),
    );
    assert_eq!(obs3.len(), 1);
    assert_eq!(obs3[0].track_id, person_id);
    assert_eq!(tracker.lost_count(), 1);

    let obs4 = tracker.update(
        &[det(ObjectType::Person, 0.92, 0.19, 0.20, 0.20, 0.40)],
        t0 + ChronoDuration::milliseconds(600),
    );
    assert_eq!(obs4.len(), 1);

    // Frame 5: firearm re-appears near predicted position -> Stage 3 recovers EXACT same firearm_id!
    let obs5 = tracker.update(
        &[
            det(ObjectType::Person, 0.93, 0.22, 0.20, 0.20, 0.40),
            det(ObjectType::Firearm, 0.89, 0.24, 0.30, 0.08, 0.06),
        ],
        t0 + ChronoDuration::milliseconds(800),
    );
    assert_eq!(obs5.len(), 2);
    assert_eq!(
        obs5.iter().find(|o| o.object_type == ObjectType::Firearm).unwrap().track_id,
        firearm_id
    );

    // Disappear for max_age + 1 = 4 frames -> firearm retires!
    for step in 1..=4 {
        let _ = tracker.update(&[], t0 + ChronoDuration::milliseconds(800 + step * 200));
    }
    assert_eq!(tracker.active_count(), 0);
    assert_eq!(tracker.lost_count(), 0);

    // Re-appearing after retirement spawns strictly greater track ID.
    let obs_new = tracker.update(
        &[det(ObjectType::Firearm, 0.90, 0.24, 0.30, 0.08, 0.06)],
        t0 + ChronoDuration::milliseconds(1800),
    );
    assert_eq!(obs_new.len(), 1);
    assert!(obs_new[0].track_id > firearm_id);
}

#[test]
fn bytetrack_resets_on_explicit_reset_and_5s_gap_and_never_swaps_person_with_weapon() {
    let mut tracker = ByteTracker::new(TrackerConfig::from_conf(0.4));
    let t0 = Utc::now();

    let obs1 = tracker.update(
        &[det(ObjectType::Person, 0.90, 0.20, 0.20, 0.30, 0.50)],
        t0,
    );
    let id1 = obs1[0].track_id;

    // Frame 2: ONLY a Firearm right on top of the exact same bbox as Person -> MUST NOT steal Person's track!
    let obs2 = tracker.update(
        &[det(ObjectType::Firearm, 0.88, 0.20, 0.20, 0.30, 0.50)],
        t0 + ChronoDuration::milliseconds(200),
    );
    assert_eq!(obs2.len(), 1);
    assert_eq!(obs2[0].object_type, ObjectType::Firearm);
    assert_ne!(obs2[0].track_id, id1);
    assert!(obs2[0].track_id > id1);

    // Gap > 5 seconds automatically resets all tracks and issues fresh monotonic track ID.
    let obs3 = tracker.update(
        &[det(ObjectType::Firearm, 0.88, 0.20, 0.20, 0.30, 0.50)],
        t0 + ChronoDuration::milliseconds(6_500),
    );
    assert_eq!(obs3.len(), 1);
    assert!(obs3[0].track_id > obs2[0].track_id);

    // Explicit reset clears active tracks immediately.
    let before_reset_id = obs3[0].track_id;
    tracker.reset();
    assert_eq!(tracker.active_count(), 0);
    assert_eq!(tracker.lost_count(), 0);

    let obs4 = tracker.update(
        &[det(ObjectType::Firearm, 0.88, 0.20, 0.20, 0.30, 0.50)],
        t0 + ChronoDuration::milliseconds(6_700),
    );
    assert!(obs4[0].track_id > before_reset_id);
}

// ─── Bounded 1-Frame Buffer, FFmpeg Args, JPEG & Security Config Tests ───────

#[test]
fn latest_frame_slot_drops_stale_frames_and_unblocks_on_close() {
    let slot = Arc::new(LatestFrameSlot::<u64>::new());
    assert!(slot.push_latest(1));
    assert!(slot.push_latest(2));
    assert!(slot.push_latest(3));

    assert_eq!(slot.pushed_frames(), 3);
    assert_eq!(slot.dropped_frames(), 2);
    assert_eq!(slot.recv_timeout(Duration::from_millis(50)), RecvStatus::Frame(3));
    assert_eq!(slot.recv_timeout(Duration::from_millis(20)), RecvStatus::Timeout);

    let closer = Arc::clone(&slot);
    let handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(30));
        closer.close();
    });
    assert_eq!(slot.recv_timeout(Duration::from_secs(2)), RecvStatus::Closed);
    handle.join().unwrap();
    assert!(!slot.push_latest(4));
}

#[test]
fn ffmpeg_rtsp_args_match_required_transport_timeout_scale_and_rgb24_pipe() {
    let cfg = FfmpegCaptureConfig::rtsp("CAM-01", "rtsp://10.0.0.5:554/stream1", 640, 480);
    let args = cfg.build_ffmpeg_args();
    assert_eq!(
        args,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-rtsp_transport",
            "tcp",
            "-timeout",
            "5000000",
            "-i",
            "rtsp://10.0.0.5:554/stream1",
            "-vf",
            "scale=640:480",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]
    );
}

#[test]
fn jpeg_encoder_produces_valid_decodable_jpeg() {
    let w = 64u32;
    let h = 48u32;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            rgb.push((x * 4) as u8);
            rgb.push((y * 5) as u8);
            rgb.push(128u8);
        }
    }
    let jpeg = encode_rgb24_to_jpeg(&rgb, w, h, 85).expect("JPEG encoding succeeds");
    assert!(jpeg.len() > 100);
    assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]); // JPEG SOI marker
    let decoded = image::load_from_memory(&jpeg).expect("JPEG decodes cleanly");
    assert_eq!(decoded.width(), w);
    assert_eq!(decoded.height(), h);
}

#[test]
fn worker_config_and_camera_selection_enforce_security_invariants() {
    let tmp_weights =
        std::env::temp_dir().join(format!("soc-worker-cfg-{}.onnx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_weights, b"placeholder-local-file").unwrap();
    let valid_token = "a".repeat(32);

    let parse_cfg = |extra: &[&str]| {
        let mut args = vec![
            "soc-worker",
            "--model-path",
            tmp_weights.to_str().unwrap(),
            "--ingest-token",
            &valid_token,
        ];
        args.extend_from_slice(extra);
        let cli = WorkerCli::try_parse_from(args).expect("clap parse");
        WorkerConfig::from_cli(cli)
    };

    // Valid loopback HTTP works.
    let ok_cfg = parse_cfg(&["--api-base", "http://127.0.0.1:3000", "--max-cameras", "2"])
        .expect("loopback http accepted");
    assert_eq!(ok_cfg.api_base, "http://127.0.0.1:3000");

    // Remote plain HTTP rejected; remote HTTPS accepted.
    assert!(parse_cfg(&["--api-base", "http://soc.example.com"]).is_err());
    assert!(parse_cfg(&["--api-base", "https://user:pass@soc.example.com"]).is_err());
    assert!(parse_cfg(&["--api-base", "https://soc.example.com?foo=bar"]).is_err());
    assert!(parse_cfg(&["--api-base", "https://soc.example.com"]).is_ok());

    // Short token, bad conf, bad max_cameras, bad poll_seconds rejected.
    let bad_tok_cli = WorkerCli::try_parse_from([
        "soc-worker",
        "--model-path",
        tmp_weights.to_str().unwrap(),
        "--ingest-token",
        "too-short",
    ])
    .unwrap();
    assert!(WorkerConfig::from_cli(bad_tok_cli).is_err());
    assert!(parse_cfg(&["--conf", "0.2"]).is_err());
    assert!(parse_cfg(&["--max-cameras", "33"]).is_err());
    assert!(parse_cfg(&["--poll-seconds", "3.0"]).is_err());

    // Missing model file rejected.
    let missing_cli = WorkerCli::try_parse_from([
        "soc-worker",
        "--model-path",
        PathBuf::from("/nonexistent/model.onnx").to_str().unwrap(),
        "--ingest-token",
        &valid_token,
    ])
    .unwrap();
    assert!(WorkerConfig::from_cli(missing_cli).is_err());

    // Camera selection & RTSP URL enforcement.
    let make_cam = |id: &str, url: &str| IngestCameraRecord {
        camera_id: id.to_string(),
        name: id.to_string(),
        stream_url: url.to_string(),
        model_tier: ModelTier::Yolo26nEdge,
        status: CameraStatus::Offline,
        zones: Vec::new(),
    };

    let cams = vec![
        make_cam("CAM-01", "rtsp://10.0.0.10:554/stream"),
        make_cam("CAM-02", "rtsps://10.0.0.11:322/stream"),
        make_cam("CAM-BAD", "http://10.0.0.12/mjpeg"),
    ];

    // Exceeding max_cameras (2) fails when all 3 are unselected.
    assert!(ok_cfg.select_and_validate_cameras(cams.clone()).is_err());

    // Selecting non-RTSP camera fails.
    let bad_sel_cfg = parse_cfg(&["--camera-ids", "CAM-BAD"]).unwrap();
    assert!(bad_sel_cfg.select_and_validate_cameras(cams.clone()).is_err());

    // Selecting unregistered camera fails.
    let missing_sel_cfg = parse_cfg(&["--camera-ids", "CAM-01,CAM-99"]).unwrap();
    assert!(missing_sel_cfg.select_and_validate_cameras(cams.clone()).is_err());

    // Selecting valid RTSP/RTSPS cameras succeeds.
    let good_sel_cfg = parse_cfg(&["--camera-ids", "cam-01,cam-02", "--max-cameras", "2"]).unwrap();
    let chosen = good_sel_cfg
        .select_and_validate_cameras(cams)
        .expect("valid RTSP cameras selected");
    assert_eq!(chosen.len(), 2);

    let _ = std::fs::remove_file(&tmp_weights);
}

#[test]
fn bbox_iou_edge_cases() {
    let a = BBox { x: 0.1, y: 0.1, w: 0.2, h: 0.2 };
    let b = BBox { x: 0.5, y: 0.5, w: 0.2, h: 0.2 };
    assert!((bbox_iou(&a, &a) - 1.0).abs() < 1e-9);
    assert_eq!(bbox_iou(&a, &b), 0.0);
}

// ─── LetterboxScratch Parity, LUT Caching & Zero-Reallocation Tests ──────────

/// Independent reference bilinear letterbox implementation (unoptimized formula) to verify
/// `LetterboxScratch` matches epsilon-exactness across arbitrary resolutions and aspect ratios.
fn reference_letterbox_rgb24_to_nchw(
    rgb: &[u8],
    frame_w: u32,
    frame_h: u32,
    input_w: usize,
    input_h: usize,
) -> (Vec<f32>, LetterboxParams) {
    let fw = frame_w as usize;
    let fh = frame_h as usize;
    let ratio = (input_w as f32 / frame_w as f32).min(input_h as f32 / frame_h as f32);
    let new_w = ((frame_w as f32 * ratio).round() as usize).clamp(1, input_w);
    let new_h = ((frame_h as f32 * ratio).round() as usize).clamp(1, input_h);
    let pad_left = (input_w - new_w) / 2;
    let pad_top = (input_h - new_h) / 2;
    let scale_x = new_w as f32 / frame_w as f32;
    let scale_y = new_h as f32 / frame_h as f32;

    let plane = input_h * input_w;
    let mut tensor = vec![LETTERBOX_PAD_VALUE; 3 * plane];
    let max_sx = (fw - 1) as f32;
    let max_sy = (fh - 1) as f32;

    for dy in 0..new_h {
        let sy = (((dy as f32) + 0.5) / scale_y - 0.5).clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(fh - 1);
        let wy1 = sy - y0 as f32;
        let wy0 = 1.0 - wy1;
        for dx in 0..new_w {
            let sx = (((dx as f32) + 0.5) / scale_x - 0.5).clamp(0.0, max_sx);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(fw - 1);
            let wx1 = sx - x0 as f32;
            let wx0 = 1.0 - wx1;
            let w00 = wy0 * wx0;
            let w01 = wy0 * wx1;
            let w10 = wy1 * wx0;
            let w11 = wy1 * wx1;
            let d = (pad_top + dy) * input_w + pad_left + dx;
            for c in 0..3 {
                let p00 = rgb[(y0 * fw + x0) * 3 + c] as f32;
                let p01 = rgb[(y0 * fw + x1) * 3 + c] as f32;
                let p10 = rgb[(y1 * fw + x0) * 3 + c] as f32;
                let p11 = rgb[(y1 * fw + x1) * 3 + c] as f32;
                let val = ((p00 * w00 + p01 * w01 + p10 * w10 + p11 * w11) / 255.0).clamp(0.0, 1.0);
                tensor[c * plane + d] = val;
            }
        }
    }

    (
        tensor,
        LetterboxParams {
            frame_w,
            frame_h,
            input_w,
            input_h,
            new_w,
            new_h,
            pad_left,
            pad_top,
            scale_x,
            scale_y,
        },
    )
}

#[test]
fn letterbox_scratch_matches_reference_and_wrapper_across_1to1_bilinear_and_res_switches() {
    let make_gradient = |w: u32, h: u32, seed: u8| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                out.push(((x * 7 + y * 3 + u32::from(seed)) % 256) as u8);
                out.push(((x * 5 + y * 11 + u32::from(seed) * 2) % 256) as u8);
                out.push(((x * 13 + y * 2 + u32::from(seed) * 3) % 256) as u8);
            }
        }
        out
    };

    let mut scratch = LetterboxScratch::with_capacity(64, 64);

    // 1. 1:1 path: 64x48 -> 64x64 (exact bit equality with wrapper and reference).
    let rgb_1to1 = make_gradient(64, 48, 1);
    let (expected_1to1, exp_lb_1to1) = letterbox_rgb24_to_nchw(&rgb_1to1, 64, 48, 64, 64).unwrap();
    let (ref_1to1, _) = reference_letterbox_rgb24_to_nchw(&rgb_1to1, 64, 48, 64, 64);
    let (got_1to1, got_lb_1to1) = scratch.process(&rgb_1to1, 64, 48, 64, 64).unwrap();
    assert_eq!(got_lb_1to1, exp_lb_1to1);
    assert_eq!(got_1to1, expected_1to1.as_slice());
    for (a, b) in got_1to1.iter().zip(ref_1to1.iter()) {
        assert!((a - b).abs() < 1e-6);
    }
    assert_eq!(scratch.cached_lut_lens(), (0, 0));

    // 2. Landscape bilinear downsample on the SAME scratch: 160x90 -> 64x64 (new borders refilled!).
    let rgb_land = make_gradient(160, 90, 5);
    let (expected_land, exp_lb_land) = letterbox_rgb24_to_nchw(&rgb_land, 160, 90, 64, 64).unwrap();
    let (ref_land, _) = reference_letterbox_rgb24_to_nchw(&rgb_land, 160, 90, 64, 64);
    let (got_land, got_lb_land) = scratch.process(&rgb_land, 160, 90, 64, 64).unwrap();
    assert_eq!(got_lb_land, exp_lb_land);
    assert_eq!(got_land, expected_land.as_slice());
    for (a, b) in got_land.iter().zip(ref_land.iter()) {
        assert!((a - b).abs() < 1e-6, "mismatch {a} vs {b}");
    }
    assert_eq!(scratch.cached_lut_lens(), (64, 36));

    // 3. Portrait bilinear upsample/downsample on the SAME scratch: 48x80 -> 64x64 (left/right pads!).
    let rgb_port = make_gradient(48, 80, 9);
    let (expected_port, exp_lb_port) = letterbox_rgb24_to_nchw(&rgb_port, 48, 80, 64, 64).unwrap();
    let (ref_port, _) = reference_letterbox_rgb24_to_nchw(&rgb_port, 48, 80, 64, 64);
    let (got_port, got_lb_port) = scratch.process(&rgb_port, 48, 80, 64, 64).unwrap();
    assert_eq!(got_lb_port, exp_lb_port);
    assert_eq!(got_port, expected_port.as_slice());
    for (a, b) in got_port.iter().zip(ref_port.iter()) {
        assert!((a - b).abs() < 1e-6, "mismatch {a} vs {b}");
    }
    assert_eq!(scratch.cached_lut_lens(), (38, 64));

    // 4. Subsequent frame with same portrait key preserves untouched borders cleanly!
    let rgb_port2 = make_gradient(48, 80, 77);
    let (expected_port2, _) = letterbox_rgb24_to_nchw(&rgb_port2, 48, 80, 64, 64).unwrap();
    let (got_port2, _) = scratch.process(&rgb_port2, 48, 80, 64, 64).unwrap();
    assert_eq!(got_port2, expected_port2.as_slice());
}

#[test]
fn letterbox_scratch_reuses_buffer_with_zero_reallocation_across_frames() {
    let mut scratch = LetterboxScratch::with_capacity(640, 640);
    let rgb_a = vec![42u8; 640 * 480 * 3];
    let rgb_b = vec![200u8; 640 * 480 * 3];

    let (_, lb0) = scratch.process(&rgb_a, 640, 480, 640, 640).unwrap();
    assert_eq!(lb0.pad_top, 80);
    let cap_after_first = scratch.buffer_capacity();
    let ptr_after_first = scratch.buffer_ptr();
    assert_eq!(cap_after_first, 3 * 640 * 640);

    let start = Instant::now();
    for i in 0..20 {
        let src = if i % 2 == 0 { &rgb_a } else { &rgb_b };
        let (buf, _) = scratch.process(src, 640, 480, 640, 640).unwrap();
        assert_eq!(buf.len(), 3 * 640 * 640);
        // Zero new buffer capacity and identical heap pointer across every frame.
        assert_eq!(scratch.buffer_capacity(), cap_after_first);
        assert_eq!(scratch.buffer_ptr(), ptr_after_first);
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "20 reused 640x480 letterbox frames unexpectedly slow: {elapsed:?}"
    );
}

#[test]
fn decode_classic_handles_nan_inf_exact_threshold_and_inplace_nms() {
    let lb = sample_letterbox_640x480();
    let names = weapon_class_map();
    let anchors = 5usize;
    let channels = 4 + 5;
    let mut data = vec![0.0_f32; channels * anchors];

    let mut set_anchor = |j: usize, cx: f32, cy: f32, w: f32, h: f32, cls: usize, score: f32| {
        data[j] = cx;
        data[anchors + j] = cy;
        data[2 * anchors + j] = w;
        data[3 * anchors + j] = h;
        data[(4 + cls) * anchors + j] = score;
    };

    // Anchor 0: exact conf_threshold (0.40) -> MUST be kept!
    set_anchor(0, 120.0, 200.0, 60.0, 80.0, 0, 0.40);
    // Anchor 1: class 1 has +Inf, class 2 has 0.85 -> finite argmax fallback must pick class 2 (0.85)!
    set_anchor(1, 300.0, 220.0, 50.0, 50.0, 2, 0.85);
    // Anchor 2: NaN score -> skipped cleanly.
    set_anchor(2, 400.0, 220.0, 50.0, 50.0, 0, f32::NAN);
    // Anchor 3: below threshold -> skipped.
    set_anchor(3, 500.0, 220.0, 50.0, 50.0, 1, 0.3999);
    // Anchor 4: scissors (unmapped) at 0.99 beating person at 0.80 -> must NOT emit person!
    set_anchor(4, 200.0, 300.0, 60.0, 60.0, 0, 0.80);

    // Extra class scores written after closure borrow ends.
    data[(4 + 1) * anchors + 1] = f32::INFINITY;
    data[(4 + 3) * anchors + 4] = 0.99;

    let dets = decode_yolo_output(&data, &[1, channels as i64, anchors as i64], &names, &lb, 0.40, 0.45)
        .expect("decode with edge values");
    assert_eq!(dets.len(), 2);
    assert_eq!(dets[0].object_type, ObjectType::Firearm);
    assert!((dets[0].confidence - 0.85).abs() < 1e-4);
    assert_eq!(dets[1].object_type, ObjectType::Person);
    assert!((dets[1].confidence - 0.40).abs() < 1e-4);

    // Direct in-place NMS verification with multiple overlapping boxes.
    let nms_in = vec![
        det(ObjectType::Person, 0.70, 0.10, 0.10, 0.20, 0.40),
        det(ObjectType::Person, 0.95, 0.11, 0.10, 0.20, 0.40),
        det(ObjectType::Firearm, 0.85, 0.11, 0.10, 0.20, 0.40),
        det(ObjectType::Person, 0.80, 0.60, 0.10, 0.20, 0.40),
    ];
    let kept = class_aware_nms(nms_in, 0.45);
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[0].object_type, ObjectType::Person);
    assert!((kept[0].confidence - 0.95).abs() < 1e-6);
    assert_eq!(kept[1].object_type, ObjectType::Firearm);
    assert_eq!(kept[2].object_type, ObjectType::Person);
    assert!((kept[2].confidence - 0.80).abs() < 1e-6);
}

// ─── Thread / Device Config, Dropped-Frame Counter & Telemetry Tests ─────────

#[test]
fn worker_config_validates_threads_device_and_io_binding() {
    let tmp_weights =
        std::env::temp_dir().join(format!("soc-worker-perf-cfg-{}.onnx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_weights, b"placeholder-local-file").unwrap();
    let valid_token = "t".repeat(32);

    let parse_cfg = |extra: &[&str]| {
        let mut args = vec![
            "soc-worker",
            "--model-path",
            tmp_weights.to_str().unwrap(),
            "--ingest-token",
            &valid_token,
        ];
        args.extend_from_slice(extra);
        let cli = WorkerCli::try_parse_from(args).expect("clap parse");
        WorkerConfig::from_cli(cli)
    };

    // Valid defaults
    let def = parse_cfg(&[]).expect("defaults valid");
    assert_eq!(def.intra_threads, 1);
    assert_eq!(def.inter_threads, 1);
    assert_eq!(def.execution_provider, ExecutionProvider::Cpu);
    assert_eq!(def.device, "cpu");
    assert!(!def.io_binding);

    // Valid bounds & providers
    let cuda = parse_cfg(&[
        "--intra-threads",
        "8",
        "--inter-threads",
        "4",
        "--device",
        "CUDA:2",
        "--io-binding",
    ])
    .expect("cuda config valid");
    assert_eq!(cuda.intra_threads, 8);
    assert_eq!(cuda.inter_threads, 4);
    assert_eq!(cuda.execution_provider, ExecutionProvider::Cuda(2));
    assert_eq!(cuda.device, "cuda:2");
    assert!(cuda.io_binding);

    let cuda_default_id = parse_cfg(&["--device", "cuda"]).expect("bare cuda valid");
    assert_eq!(cuda_default_id.execution_provider, ExecutionProvider::Cuda(0));

    let trt = parse_cfg(&["--device", "tensorrt"]).expect("bare tensorrt valid");
    assert_eq!(trt.execution_provider, ExecutionProvider::TensorRt(0));

    let trt1 = parse_cfg(&["--device", "tensorrt:1"]).expect("tensorrt:1 valid");
    assert_eq!(trt1.execution_provider, ExecutionProvider::TensorRt(1));

    // Upper/lower thread limits
    assert!(parse_cfg(&["--intra-threads", "64", "--inter-threads", "16"]).is_ok());
    assert!(parse_cfg(&["--intra-threads", "0"]).is_err());
    assert!(parse_cfg(&["--intra-threads", "65"]).is_err());
    assert!(parse_cfg(&["--inter-threads", "0"]).is_err());
    assert!(parse_cfg(&["--inter-threads", "17"]).is_err());

    // Invalid devices
    assert!(parse_cfg(&["--device", ""]).is_err());
    assert!(parse_cfg(&["--device", "tpu"]).is_err());
    assert!(parse_cfg(&["--device", "cuda:-1"]).is_err());
    assert!(parse_cfg(&["--device", "cuda:64"]).is_err());
    assert!(parse_cfg(&["--device", "tensorrt:abc"]).is_err());

    let _ = std::fs::remove_file(&tmp_weights);
}

#[test]
fn slot_frame_source_accurately_tracks_dropped_frames_across_overwrites() {
    let (slot, mut source) = SlotFrameSource::new();
    let sid = uuid::Uuid::new_v4();
    let mk = |tag: u8| soc_worker::capture::CapturedFrame {
        session_id: sid,
        captured_at: Utc::now(),
        width: 4,
        height: 4,
        rgb24: vec![tag; 4 * 4 * 3],
    };

    assert_eq!(source.dropped_frames(), 0);
    // Push 5 frames before consuming -> 4 overwritten/dropped, latest (5) retained.
    for tag in 1..=5u8 {
        assert!(slot.push_latest(mk(tag)));
    }
    assert_eq!(source.dropped_frames(), 4);

    match source.next_frame(Duration::from_millis(50)) {
        RecvStatus::Frame(f) => assert_eq!(f.rgb24[0], 5),
        other => panic!("expected frame 5, got {other:?}"),
    }
    // Push 1 frame into empty slot -> 0 additional drops.
    assert!(slot.push_latest(mk(6)));
    assert_eq!(source.dropped_frames(), 4);

    // Push 2 more before reading -> 2 additional drops (total 6).
    assert!(slot.push_latest(mk(7)));
    assert!(slot.push_latest(mk(8)));
    assert_eq!(source.dropped_frames(), 6);
    source.stop();
}

#[test]
fn pre_event_frame_ring_enforces_bounded_capacity_and_zero_copy_arc_handoff() {
    let mut ring = PreEventFrameRing::new(3);
    assert_eq!(ring.capacity(), 3);
    assert!(ring.is_empty());

    let mut ptrs = Vec::new();
    for i in 0..5u8 {
        let f = Arc::new(RgbFrame {
            captured_at: Utc::now(),
            width: 8,
            height: 8,
            rgb24: vec![i; 8 * 8 * 3],
        });
        ptrs.push(f.rgb24.as_ptr());
        ring.push(f);
        assert!(ring.len() <= 3);
    }

    assert_eq!(ring.len(), 3);
    let retained_tags: Vec<u8> = ring.frames().iter().map(|f| f.rgb24[0]).collect();
    assert_eq!(retained_tags, vec![2, 3, 4]);
    let latest = ring.latest().expect("latest frame present");
    assert_eq!(latest.rgb24.as_ptr(), ptrs[4]);
}

#[test]
fn pipeline_telemetry_tracks_ema_inference_ms_sliding_fps_and_validates_wire_dto() {
    let mut telem = PipelineTelemetry::with_params(0.2, Duration::from_secs(5), 64);
    let t0 = Instant::now();

    // Frame 1: sets initial EMA = 10.0 ms, fps = 0.0 (only 1 timestamp so far).
    telem.record_frame(t0, Duration::from_millis(10), 2);
    let s1 = telem.snapshot();
    assert!((s1.inference_ms - 10.0).abs() < 1e-6);
    assert_eq!(s1.fps, 0.0);
    assert_eq!(s1.frames_dropped, 2);
    assert!(validate_worker_telemetry(&s1.to_worker_telemetry()).is_ok());

    // Frame 2 (+100ms): EMA = 0.2 * 20.0 + 0.8 * 10.0 = 12.0 ms; FPS = 1 / 0.1 = 10.0 fps.
    telem.record_frame(t0 + Duration::from_millis(100), Duration::from_millis(20), 5);
    let s2 = telem.snapshot();
    assert!((s2.inference_ms - 12.0).abs() < 1e-6);
    assert!((s2.fps - 10.0).abs() < 0.05);
    assert_eq!(s2.frames_dropped, 5);
    assert!(validate_worker_telemetry(&s2.to_worker_telemetry()).is_ok());

    // Frame 3..12 at 20 fps (50ms spacing) after 6s so old t0 timestamp ages out of 5s window.
    let base = t0 + Duration::from_secs(6);
    for i in 0..10u64 {
        telem.record_frame(
            base + Duration::from_millis(i * 50),
            Duration::from_millis(15),
            7,
        );
    }
    let s3 = telem.snapshot();
    assert!((s3.fps - 20.0).abs() < 0.5, "expected ~20 fps, got {}", s3.fps);
    assert_eq!(s3.frames_dropped, 7);
    assert!(validate_worker_telemetry(&s3.to_worker_telemetry()).is_ok());
}

// ─── HTTP(S) HLS/MJPEG FFmpeg Flags, DNS SSRF & Worker Config Tests ─────────

#[test]
fn ffmpeg_http_and_https_args_enforce_safe_protocol_whitelist_timeout_and_no_redirects() {
    let https_cfg = FfmpegCaptureConfig::stream(
        "CAM-HLS",
        "https://streams.example.com/live/cam1.m3u8",
        640,
        480,
        false,
    );
    let https_args = https_cfg.build_ffmpeg_args();
    assert_eq!(
        https_args,
        vec![
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "https,tcp,tls,crypto",
            "-rw_timeout",
            "5000000",
            "-reconnect_on_network_error",
            "1",
            "-reconnect_delay_max",
            "5",
            "-max_redirects",
            "0",
            "-i",
            "https://streams.example.com/live/cam1.m3u8",
            "-vf",
            "scale=640:480",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]
    );
    // Protocol whitelist MUST NEVER include `file` (prevents malicious .m3u8 local file disclosure)
    let wl_idx = https_args
        .iter()
        .position(|a| a == "-protocol_whitelist")
        .unwrap();
    assert!(!https_args[wl_idx + 1].split(',').any(|p| p == "file"));
    assert!(!https_args.iter().any(|a| a == "-rtsp_transport"));

    // Dev/test loopback HTTP stream uses http,https,tcp,tls,crypto (still never `file`)
    let http_cfg = FfmpegCaptureConfig::stream(
        "CAM-LOCAL",
        "http://127.0.0.1:8080/mjpeg",
        320,
        240,
        true,
    );
    let http_args = http_cfg.build_ffmpeg_args();
    let http_wl_idx = http_args
        .iter()
        .position(|a| a == "-protocol_whitelist")
        .unwrap();
    assert_eq!(http_args[http_wl_idx + 1], "http,https,tcp,tls,crypto");
    assert!(!http_args[http_wl_idx + 1].split(',').any(|p| p == "file"));

    // Leading/trailing whitespace is trimmed and STILL receives full HTTPS FFmpeg hardening flags
    let padded_cfg = FfmpegCaptureConfig::stream(
        "CAM-PAD",
        "  https://streams.example.com/live/cam1.m3u8  ",
        640,
        480,
        false,
    );
    assert_eq!(padded_cfg.build_ffmpeg_args(), https_args);
}

#[test]
fn http_stream_dns_ssrf_check_blocks_private_rebinding_and_allows_public() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    // RTSP streams bypass HTTP DNS SSRF check (LAN RTSP cameras stay supported)
    assert!(verify_http_stream_ssrf_with_resolver(
        "rtsp://10.0.0.5:554/stream1",
        false,
        |_, _| panic!("resolver must not be called for RTSP"),
    )
    .is_ok());

    // Public IP resolution succeeds
    let public_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443);
    assert!(verify_http_stream_ssrf_with_resolver(
        "https://cams.example.com/live.m3u8",
        false,
        |host, port| {
            assert_eq!(host, "cams.example.com");
            assert_eq!(port, 443);
            Ok(vec![public_addr])
        },
    )
    .is_ok());

    // DNS rebinding to metadata / loopback / RFC1918 / IPv4-mapped / link-local MUST be blocked
    let private_targets = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 443),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 443),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 443),
        SocketAddr::new(
            IpAddr::V6("::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap()),
            443,
        ),
        SocketAddr::new(IpAddr::V6("fe80::1".parse::<Ipv6Addr>().unwrap()), 443),
    ];
    for priv_addr in private_targets {
        // Single private IP
        assert!(
            verify_http_stream_ssrf_with_resolver(
                "https://rebind.example.com/cam.m3u8",
                false,
                |_, _| Ok(vec![priv_addr]),
            )
            .is_err(),
            "must block DNS resolution to {priv_addr}"
        );
        // Mixed public + private multi-A record (ANY private IP must block!)
        assert!(
            verify_http_stream_ssrf_with_resolver(
                "https://rebind.example.com/cam.m3u8",
                false,
                |_, _| Ok(vec![public_addr, priv_addr]),
            )
            .is_err(),
            "must block mixed public+private resolution containing {priv_addr}"
        );
    }

    // Empty DNS result or resolution failure blocked
    assert!(verify_http_stream_ssrf_with_resolver(
        "https://empty.example.com/cam.m3u8",
        false,
        |_, _| Ok(Vec::new()),
    )
    .is_err());
    assert!(verify_http_stream_ssrf_with_resolver(
        "https://nxdomain.example.com/cam.m3u8",
        false,
        |_, _| Err("NXDOMAIN".into()),
    )
    .is_err());

    // Direct literal SSRF / credentials / plaintext HTTP / non-canonical slash forms blocked before resolver
    for bad in [
        "https://169.254.169.254/cam.m3u8",
        "https://127.0.0.1/live.m3u8",
        " https://127.0.0.1/live.m3u8 ",
        "https://10.0.0.5/mjpeg",
        "https://[::ffff:127.0.0.1]/cam",
        "http://example.com/cam.m3u8",
        "https://u:p@example.com/cam.m3u8",
        "https:/rebind.example.com/live.m3u8",
        "https:rebind.example.com/live.m3u8",
        "http:/127.0.0.1:8080/live.m3u8",
        "http:127.0.0.1:8080/live.m3u8",
    ] {
        assert!(verify_http_stream_ssrf(bad, false).is_err(), "must reject {bad}");
    }

    // Real system resolver check on localhost / loopback
    assert!(verify_http_stream_ssrf("https://localhost/live.m3u8", false).is_err());
    assert!(verify_http_stream_ssrf("http://127.0.0.1:8080/live.m3u8", false).is_err());
    assert!(verify_http_stream_ssrf("http://127.0.0.1:8080/live.m3u8", true).is_ok());
    assert!(verify_http_stream_ssrf("http://example.com/cam.m3u8", true).is_err());
}

#[test]
fn worker_config_supports_https_streams_and_allow_private_http_flag() {
    let tmp_weights =
        std::env::temp_dir().join(format!("soc-worker-http-cfg-{}.onnx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_weights, b"placeholder-local-file").unwrap();
    let valid_token = "h".repeat(32);

    let parse_cfg = |extra: &[&str]| {
        let mut args = vec![
            "soc-worker",
            "--model-path",
            tmp_weights.to_str().unwrap(),
            "--ingest-token",
            &valid_token,
        ];
        args.extend_from_slice(extra);
        let cli = WorkerCli::try_parse_from(args).expect("clap parse");
        WorkerConfig::from_cli(cli).expect("valid config")
    };

    let make_cam = |id: &str, url: &str| IngestCameraRecord {
        camera_id: id.to_string(),
        name: id.to_string(),
        stream_url: url.to_string(),
        model_tier: ModelTier::Yolo26nEdge,
        status: CameraStatus::Offline,
        zones: Vec::new(),
    };

    let default_cfg = parse_cfg(&[]);
    assert!(!default_cfg.allow_private_http_streams);

    // Public HTTPS HLS/MJPEG (including whitespace-padded URL normalized in place) + LAN RTSP accepted by default
    let ok_cams = vec![
        make_cam("CAM-RTSP", "rtsp://10.0.0.10:554/stream1"),
        make_cam("CAM-HLS", "  https://streams.example.com/live/cam1.m3u8  "),
        make_cam("CAM-MJPEG", "https://streams.example.com/mjpeg?ch=1"),
    ];
    let selected = default_cfg.select_and_validate_cameras(ok_cams).unwrap();
    assert_eq!(selected.len(), 3);
    assert_eq!(
        selected[1].stream_url,
        "https://streams.example.com/live/cam1.m3u8",
        "select_and_validate_cameras must persist normalized/trimmed stream_url"
    );

    // Private/loopback/SSRF/plaintext/cred/non-canonical HTTP(S) streams rejected by default
    for bad_url in [
        "https://169.254.169.254/cam.m3u8",
        "https://127.0.0.1/live.m3u8",
        "https://10.0.0.5/mjpeg",
        "https://[::ffff:127.0.0.1]/cam",
        "http://example.com/cam.m3u8",
        "http://127.0.0.1:8080/live.m3u8",
        "https://u:p@example.com/cam.m3u8",
        "https:/rebind.example.com/live.m3u8",
        "https:rebind.example.com/live.m3u8",
    ] {
        assert!(
            default_cfg
                .select_and_validate_cameras(vec![make_cam("CAM-BAD", bad_url)])
                .is_err(),
            "default worker config must reject {bad_url}"
        );
    }

    // With --allow-private-http-streams: loopback HTTP & private HTTPS allowed; remote HTTP still rejected
    let dev_cfg = parse_cfg(&["--allow-private-http-streams"]);
    assert!(dev_cfg.allow_private_http_streams);
    assert!(dev_cfg
        .select_and_validate_cameras(vec![
            make_cam("CAM-LOCAL-HLS", "http://127.0.0.1:8080/live.m3u8"),
            make_cam("CAM-LOCAL-MJPEG", "http://localhost:8081/mjpeg"),
        ])
        .is_ok());
    assert!(dev_cfg
        .select_and_validate_cameras(vec![make_cam("CAM-REMOTE-HTTP", "http://example.com/cam.m3u8")])
        .is_err());

    let _ = std::fs::remove_file(&tmp_weights);
}
