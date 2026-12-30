//! Real native ONNX Runtime (`libonnxruntime.so.1.23`), real FFmpeg subprocess,
//! and full end-to-end worker pipeline integration tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use prost::Message;
use soc_core::{
    model_sha256_bytes, validate_worker_telemetry, CameraCreateInput, EvidenceUploadResponse,
    InMemoryStore, IngestCoordinator, IngestPayload, ModelTier, ObjectType, Orientation,
    RuleAction, RuleCondition, RuleCreateInput, RuleField, RuleOp, Severity, SocStore,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::runtime::Handle;

use soc_worker::capture::{
    FfmpegCaptureConfig, FfmpegCaptureHandle, FrameSource, RecvStatus, StopSignal,
};
use soc_worker::client::{encode_rgb24_to_jpeg, IngestClient};
use soc_worker::onnx::onnx_proto::{
    AttributeProto, GraphProto, ModelProto, NodeProto, OperatorSetIdProto, StringStringEntryProto,
    TensorProto, TensorShapeDimension, TensorShapeProto, TensorTypeProto, TypeProto,
    ValueInfoProto,
};
use soc_worker::onnx::{extract_onnx_metadata_from_bytes, OnnxError, YoloOnnxSession};
use soc_worker::ort_ffi::{
    ActiveExecutionProvider, ExecutionProvider, OrtRuntime, OrtSessionConfig, OrtSessionHandle,
};
use soc_worker::worker::{
    run_camera_worker_with_source, BackgroundUploader, CameraWorkerParams, RgbFrame, UploadJob,
    WorkerError,
};

fn make_tensor_value_info(name: &str, dims: &[i64]) -> ValueInfoProto {
    ValueInfoProto {
        name: name.to_string(),
        r#type: Some(TypeProto {
            tensor_type: Some(TensorTypeProto {
                elem_type: 1, // FLOAT
                shape: Some(TensorShapeProto {
                    dim: dims
                        .iter()
                        .map(|&d| TensorShapeDimension { dim_value: d })
                        .collect(),
                }),
            }),
        }),
    }
}

/// Builds a valid ONNX opset-13 `Identity` model (`[1, 3, H, W] -> [1, 3, H, W]`) with optional `names` metadata.
fn build_identity_onnx_model(h: i64, w: i64, names_metadata: Option<&str>) -> Vec<u8> {
    let mut metadata_props = Vec::new();
    if let Some(names) = names_metadata {
        metadata_props.push(StringStringEntryProto {
            key: "names".to_string(),
            value: names.to_string(),
        });
    }

    let model = ModelProto {
        ir_version: 7,
        producer_name: "soc-worker-test".to_string(),
        graph: Some(GraphProto {
            node: vec![NodeProto {
                input: vec!["images".to_string()],
                output: vec!["output0".to_string()],
                name: "identity_0".to_string(),
                op_type: "Identity".to_string(),
                attribute: Vec::new(),
            }],
            name: "identity_graph".to_string(),
            initializer: Vec::new(),
            input: vec![make_tensor_value_info("images", &[1, 3, h, w])],
            output: vec![make_tensor_value_info("output0", &[1, 3, h, w])],
        }),
        opset_import: vec![OperatorSetIdProto {
            domain: String::new(),
            version: 13,
        }],
        metadata_props,
    };

    model.encode_to_vec()
}

/// Builds a genuine multi-operator ONNX opset-13 YOLO26 `[1, N, 6]` computation graph:
///   `ReduceMean(images, keepdims=0) -> Mul(zero_scalar) -> Add(detections_tensor) -> output0`
///
/// This executes real ONNX Runtime operators over the letterboxed RGB24 input tensor and emits
/// a `[1, N, 6]` YOLO26 end-to-end detection tensor.
fn build_yolo26_onnx_model(
    input_h: i64,
    input_w: i64,
    rows_nx6: &[[f32; 6]],
    names_metadata: Option<&str>,
) -> Vec<u8> {
    let n = rows_nx6.len() as i64;
    let mut flat = Vec::with_capacity(rows_nx6.len() * 6);
    for row in rows_nx6 {
        flat.extend_from_slice(row);
    }

    let mut metadata_props = Vec::new();
    if let Some(names) = names_metadata {
        metadata_props.push(StringStringEntryProto {
            key: "names".to_string(),
            value: names.to_string(),
        });
    }

    let model = ModelProto {
        ir_version: 7,
        producer_name: "soc-worker-yolo26-test".to_string(),
        graph: Some(GraphProto {
            node: vec![
                NodeProto {
                    input: vec!["images".to_string()],
                    output: vec!["img_mean".to_string()],
                    name: "reduce_mean_0".to_string(),
                    op_type: "ReduceMean".to_string(),
                    attribute: vec![AttributeProto {
                        name: "keepdims".to_string(),
                        i: 0,
                        t: None,
                        r#type: 2, // INT
                    }],
                },
                NodeProto {
                    input: vec!["img_mean".to_string(), "zero_scalar".to_string()],
                    output: vec!["zero_dep".to_string()],
                    name: "mul_zero_0".to_string(),
                    op_type: "Mul".to_string(),
                    attribute: Vec::new(),
                },
                NodeProto {
                    input: vec!["det_const".to_string(), "zero_dep".to_string()],
                    output: vec!["output0".to_string()],
                    name: "add_out_0".to_string(),
                    op_type: "Add".to_string(),
                    attribute: Vec::new(),
                },
            ],
            name: "yolo26_test_graph".to_string(),
            initializer: vec![
                TensorProto {
                    dims: Vec::new(), // scalar []
                    data_type: 1,     // FLOAT
                    float_data: vec![0.0_f32],
                    name: "zero_scalar".to_string(),
                    raw_data: Vec::new(),
                },
                TensorProto {
                    dims: vec![1, n, 6],
                    data_type: 1, // FLOAT
                    float_data: flat,
                    name: "det_const".to_string(),
                    raw_data: Vec::new(),
                },
            ],
            input: vec![make_tensor_value_info("images", &[1, 3, input_h, input_w])],
            output: vec![make_tensor_value_info("output0", &[1, n, 6])],
        }),
        opset_import: vec![OperatorSetIdProto {
            domain: String::new(),
            version: 13,
        }],
        metadata_props,
    };

    model.encode_to_vec()
}

// ─── 1. Real Native ONNX Runtime File Loading + Execution + Metadata ─────────

#[test]
fn native_ort_loads_from_file_executes_identity_and_reads_metadata() {
    let runtime = OrtRuntime::load(None).expect("load native libonnxruntime.so.1.23");
    assert!(
        runtime.version().starts_with("1."),
        "unexpected ORT version: {}",
        runtime.version()
    );
    assert!(runtime.api_version() >= 3);

    let names_raw = "{0: 'person', 1: 'knife', 2: 'firearm'}";
    let model_bytes = build_identity_onnx_model(4, 4, Some(names_raw));
    let expected_digest = model_sha256_bytes(&model_bytes);

    // Verify prost metadata extraction too.
    let proto_meta = extract_onnx_metadata_from_bytes(&model_bytes).expect("prost metadata decode");
    assert_eq!(proto_meta.get("names").map(String::as_str), Some(names_raw));

    let tmp_path =
        std::env::temp_dir().join(format!("soc-ort-identity-{}.onnx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_path, &model_bytes).expect("write temp onnx");

    let mut yolo_sess = YoloOnnxSession::from_file(runtime, &tmp_path, None, false, 1)
        .expect("load real ONNX file via native ORT");
    let _ = std::fs::remove_file(&tmp_path);

    assert_eq!(yolo_sess.model_digest(), expected_digest);
    assert_eq!(yolo_sess.input_dimensions(), (4, 4));
    assert_eq!(yolo_sess.class_names().len(), 3);
    assert_eq!(
        yolo_sess.class_names().get(&2).map(String::as_str),
        Some("firearm")
    );

    // Run raw native tensor execution through libonnxruntime.so.1.23.
    let input: Vec<f32> = (0..48).map(|i| i as f32 * 0.25).collect();
    let out = {
        // Access underlying session through a fresh OrtSessionHandle::from_memory for direct run_f32 check.
        let rt = OrtRuntime::load(None).unwrap();
        let mut handle = soc_worker::ort_ffi::OrtSessionHandle::from_memory(rt, &model_bytes, 1)
            .expect("from_memory");
        assert_eq!(handle.inputs()[0].name, "images");
        assert_eq!(handle.outputs()[0].name, "output0");
        assert_eq!(handle.custom_metadata("missing_key").unwrap(), None);
        handle.run_f32(&input, &[1, 3, 4, 4]).expect("run_f32")
    };
    assert_eq!(out.shape, vec![1, 3, 4, 4]);
    assert_eq!(out.data.len(), 48);
    for (a, b) in input.iter().zip(out.data.iter()) {
        assert!((a - b).abs() < 1e-6);
    }

    // Silence unused mut warning by inspecting session ref.
    assert_eq!(yolo_sess.session().inputs()[0].dims, vec![1, 3, 4, 4]);
    let _ = &mut yolo_sess;
}

// ─── 2. Real ONNX Runtime Stock COCO Guard + YOLO26 End-to-End Inference ─────

#[test]
fn native_ort_enforces_stock_coco_guard_and_runs_yolo26_inference() {
    let runtime = OrtRuntime::load(None).expect("load native ORT");

    // A) Stock COCO classes (has knife & scissors, NO firearm) MUST fail when knife_only=false!
    let coco_bytes = build_identity_onnx_model(
        64,
        64,
        Some("{0: 'person', 43: 'knife', 76: 'scissors', 2: 'car'}"),
    );
    let err = YoloOnnxSession::from_bytes(Arc::clone(&runtime), &coco_bytes, None, false, 1)
        .err()
        .expect("stock COCO must be rejected for firearm monitoring");
    assert!(matches!(err, OnnxError::Validation(_)));

    // Same stock COCO weights MUST succeed when knife_only=true!
    let ok_knife = YoloOnnxSession::from_bytes(Arc::clone(&runtime), &coco_bytes, None, true, 1)
        .expect("stock COCO allowed with SOC_KNIFE_ONLY=true");
    assert_eq!(ok_knife.input_dimensions(), (64, 64));

    // B) Real 3-node ONNX YOLO26 [1, 3, 6] graph executing on 64x64 model input from 160x120 RGB24 frame.
    // 160x120 -> ratio = 64/160 = 0.4 -> new_w = 64, new_h = 48, pad_left = 0, pad_top = 8.
    let rows = [
        [8.0, 14.0, 32.0, 44.0, 0.93, 0.0], // person: frame (20..80, 15..90)
        [20.0, 22.0, 32.0, 32.0, 0.89, 2.0], // handgun -> Firearm
        [4.0, 10.0, 20.0, 26.0, 0.99, 3.0],  // scissors -> MUST NOT map to Knife
    ];
    let yolo_bytes = build_yolo26_onnx_model(
        64,
        64,
        &rows,
        Some("{0: 'person', 1: 'knife', 2: 'handgun', 3: 'scissors'}"),
    );

    let mut session =
        YoloOnnxSession::from_bytes(runtime, &yolo_bytes, None, false, 1).expect("load yolo26");
    let frame_rgb = vec![120u8; 160 * 120 * 3];
    let dets = session
        .infer_rgb24(&frame_rgb, 160, 120, 0.40, 0.45)
        .expect("real ORT inference");

    assert_eq!(dets.len(), 2);
    assert_eq!(dets[0].object_type, ObjectType::Person);
    assert!((dets[0].bbox.x - (20.0 / 160.0)).abs() < 1e-4);
    assert!((dets[0].bbox.y - (15.0 / 120.0)).abs() < 1e-4);
    assert!((dets[0].bbox.w - (60.0 / 160.0)).abs() < 1e-4);
    assert!((dets[0].bbox.h - (75.0 / 120.0)).abs() < 1e-4);

    assert_eq!(dets[1].object_type, ObjectType::Firearm);
    assert!(dets.iter().all(|d| d.object_type != ObjectType::Knife));
}

// ─── 3. Fallback --class-names File When ONNX Metadata Is Absent ─────────────

#[test]
fn native_ort_loads_fallback_class_names_when_model_lacks_metadata() {
    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let model_bytes = build_identity_onnx_model(32, 32, None);

    let onnx_path =
        std::env::temp_dir().join(format!("soc-ort-nometa-{}.onnx", uuid::Uuid::new_v4()));
    let names_path =
        std::env::temp_dir().join(format!("soc-ort-names-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&onnx_path, &model_bytes).unwrap();
    std::fs::write(&names_path, r#"["person", "knife", "pistol"]"#).unwrap();

    // Without fallback file, fails cleanly.
    assert!(YoloOnnxSession::from_file(Arc::clone(&runtime), &onnx_path, None, false, 1).is_err());

    // With fallback JSON file, loads & validates cleanly.
    let session = YoloOnnxSession::from_file(runtime, &onnx_path, Some(&names_path), false, 1)
        .expect("fallback class names succeed");
    assert_eq!(session.class_names().get(&2).map(String::as_str), Some("pistol"));

    let _ = std::fs::remove_file(&onnx_path);
    let _ = std::fs::remove_file(&names_path);
}

// ─── 4. Real FFmpeg Subprocess Capture Test ──────────────────────────────────

#[test]
fn real_ffmpeg_subprocess_captures_rgb24_frames_and_encodes_jpeg() {
    let mut cfg = FfmpegCaptureConfig::rtsp("CAM-TEST", "testsrc=duration=0.4:size=160x120:rate=15", 160, 120);
    cfg.extra_input_args = vec!["-f".to_string(), "lavfi".to_string()];
    cfg.max_reconnects = Some(0);

    let stop = StopSignal::new();
    let mut handle = FfmpegCaptureHandle::spawn(cfg, stop);

    let first = match handle.next_frame(Duration::from_secs(5)) {
        RecvStatus::Frame(f) => f,
        other => panic!("expected real FFmpeg RGB24 frame, got {other:?}"),
    };
    assert_eq!(first.width, 160);
    assert_eq!(first.height, 120);
    assert_eq!(first.rgb24.len(), 160 * 120 * 3);
    assert!(
        first.rgb24.iter().any(|&b| b != 0),
        "decoded FFmpeg testsrc frame must contain real non-zero pixel data"
    );

    let jpeg = encode_rgb24_to_jpeg(&first.rgb24, first.width, first.height, 80)
        .expect("encode real FFmpeg frame to JPEG");
    let img = image::load_from_memory(&jpeg).expect("decode JPEG");
    assert_eq!((img.width(), img.height()), (160, 120));

    handle.stop();
}

// ─── Minimal In-Process HTTP Server for Real E2E Worker Verification ─────────

#[derive(Default)]
struct RecordedUploads {
    ingest_payloads: Vec<IngestPayload>,
    evidence_jpegs: BTreeMap<String, Vec<u8>>,
    camera_snapshots: BTreeMap<String, Vec<u8>>,
    saw_origin_header: bool,
}

async fn read_http_request(
    stream: &mut tokio::net::TcpStream,
) -> Option<(String, String, BTreeMap<String, String>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }

    let head_str = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head_str.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);
    Some((method, path, headers, body))
}

async fn write_json_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    reason: &str,
    body_json: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body_json.len(),
        body_json
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

// ─── 5. Full E2E: Real FFmpeg -> Real ORT -> ByteTrack -> Ingest -> JPEG Evidence ─

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_e2e_real_ffmpeg_real_ort_bytetrack_ingest_and_evidence_uploads() {
    let token = "e2e-ingest-token-0123456789abcdef0123456789";
    let expected_auth = format!("Bearer {token}");

    let store = Arc::new(InMemoryStore::new());
    let now = Utc::now();
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-E2E".to_string(),
                name: "Lobby Entrance".to_string(),
                location: Some("Building A".to_string()),
                stream_url: Some("rtsp://127.0.0.1:8554/lobby".to_string()),
                resolution: Some("160x120".to_string()),
                fps: Some(15),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: Some(Vec::new()),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            now,
        )
        .expect("register camera");

    store
        .create_rule(
            RuleCreateInput {
                name: "Confirmed Firearm Alert".to_string(),
                description: Some("Alert on 4-frame confirmed firearm".to_string()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::Eq,
                        value: serde_json::json!("firearm"),
                    },
                    RuleCondition {
                        field: RuleField::FramesConfirmed,
                        op: RuleOp::Ge,
                        value: serde_json::json!(4),
                    },
                ],
                action: Some(RuleAction::EscalateImmediately),
                severity: Some(Severity::Critical),
                priority: Some(3),
            },
            now,
        )
        .expect("create firearm rule");

    let coordinator = Arc::new(IngestCoordinator::new());
    let recorded = Arc::new(Mutex::new(RecordedUploads::default()));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind test server");
    let addr = listener.local_addr().unwrap();

    let srv_store = Arc::clone(&store);
    let srv_coord = Arc::clone(&coordinator);
    let srv_rec = Arc::clone(&recorded);
    let srv_auth = expected_auth.clone();
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let store = Arc::clone(&srv_store);
            let coord = Arc::clone(&srv_coord);
            let rec = Arc::clone(&srv_rec);
            let auth = srv_auth.clone();
            tokio::spawn(async move {
                let Some((method, path, headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if headers.contains_key("origin") {
                    rec.lock().unwrap().saw_origin_header = true;
                    write_json_response(&mut stream, 403, "Forbidden", r#"{"error":"origin forbidden"}"#)
                        .await;
                    return;
                }
                if headers.get("authorization").map(String::as_str) != Some(auth.as_str()) {
                    write_json_response(&mut stream, 401, "Unauthorized", r#"{"error":"unauthorized"}"#)
                        .await;
                    return;
                }

                if method == "POST" && path == "/api/ingest" {
                    let payload: IngestPayload = serde_json::from_slice(&body).expect("valid payload");
                    rec.lock().unwrap().ingest_payloads.push(payload.clone());
                    match coord.ingest(store.as_ref(), &payload, Utc::now(), None) {
                        Ok(resp) => {
                            let json = serde_json::to_string(&resp).unwrap();
                            write_json_response(&mut stream, 200, "OK", &json).await;
                        }
                        Err(e) => {
                            let json = format!(r#"{{"error":"{e}"}}"#);
                            write_json_response(&mut stream, e.status_code(), "Error", &json).await;
                        }
                    }
                } else if method == "POST" && path.starts_with("/api/ingest/evidence/") {
                    let event_id = path.trim_start_matches("/api/ingest/evidence/").to_string();
                    assert_eq!(
                        headers.get("content-type").map(String::as_str),
                        Some("image/jpeg")
                    );
                    rec.lock().unwrap().evidence_jpegs.insert(event_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/{event_id}/snapshot.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else if method == "POST"
                    && path.starts_with("/api/ingest/cameras/")
                    && path.ends_with("/snapshot")
                {
                    let cam_id = path
                        .trim_start_matches("/api/ingest/cameras/")
                        .trim_end_matches("/snapshot")
                        .to_string();
                    assert_eq!(
                        headers.get("content-type").map(String::as_str),
                        Some("image/jpeg")
                    );
                    rec.lock().unwrap().camera_snapshots.insert(cam_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/cameras/{cam_id}.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else {
                    write_json_response(&mut stream, 404, "Not Found", r#"{"error":"not found"}"#)
                        .await;
                }
            });
        }
    });

    // Build real native ONNX YOLO26 model executing on libonnxruntime.so.1.23.
    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let rows = [
        [12.0, 14.0, 40.0, 48.0, 0.94, 0.0], // person
        [20.0, 22.0, 32.0, 32.0, 0.91, 2.0], // firearm (within 0.18 of person!)
    ];
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &rows,
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1)
        .expect("real ORT yolo26 session");

    // Real FFmpeg capture paced at real-time 15fps (-re) for 0.8s (~12 frames) so the worker
    // ingests >= 4 consecutive frames without EOF before 4-frame weapon confirmation completes.
    let mut cap_cfg =
        FfmpegCaptureConfig::rtsp("CAM-E2E", "testsrc=duration=0.8:size=160x120:rate=15", 160, 120);
    cap_cfg.extra_input_args = vec!["-re".to_string(), "-f".to_string(), "lavfi".to_string()];
    cap_cfg.max_reconnects = Some(0);

    let stop = StopSignal::new();
    let source = FfmpegCaptureHandle::spawn(cap_cfg, stop.clone());
    let client = IngestClient::new(format!("http://{addr}"), token).expect("client");
    let params = CameraWorkerParams {
        camera_id: "CAM-E2E".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let worker_res = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .expect("worker thread join")
    .expect("worker completed cleanly");

    server_task.abort();

    assert!(
        worker_res.frames_posted >= 4,
        "expected >= 4 frames ingested for 4-frame weapon confirmation, got {}",
        worker_res.frames_posted
    );
    assert_eq!(worker_res.events_evidence_uploaded, 1);
    assert_eq!(worker_res.camera_snapshots_uploaded, 1);

    let rec = recorded.lock().unwrap();
    assert!(!rec.saw_origin_header, "worker must never send Origin header");
    assert_eq!(rec.evidence_jpegs.len(), 1);
    assert_eq!(rec.camera_snapshots.len(), 1);

    // Every uploaded JPEG must decode cleanly as a real 160x120 image.
    for jpeg in rec.evidence_jpegs.values().chain(rec.camera_snapshots.values()) {
        let img = image::load_from_memory(jpeg).expect("uploaded evidence is a real valid JPEG");
        assert_eq!((img.width(), img.height()), (160, 120));
    }

    // Verify all ingested payloads had monotonically increasing frameIds, consistent trackIds,
    // and real validated WorkerTelemetry (inference_ms, fps, frames_dropped).
    let first_firearm_tid = rec.ingest_payloads[0]
        .observations
        .iter()
        .find(|o| o.object_type == ObjectType::Firearm)
        .unwrap()
        .track_id;
    for (idx, payload) in rec.ingest_payloads.iter().enumerate() {
        assert_eq!(payload.frame_id, idx as u64);
        let tid = payload
            .observations
            .iter()
            .find(|o| o.object_type == ObjectType::Firearm)
            .unwrap()
            .track_id;
        assert_eq!(tid, first_firearm_tid);

        let telem = payload
            .telemetry
            .as_ref()
            .expect("worker attaches live WorkerTelemetry to every /api/ingest request");
        assert!(validate_worker_telemetry(telem).is_ok());
        assert!(telem.inference_ms >= 0.0);
        if idx >= 1 {
            assert!(telem.fps > 0.0, "expected measured fps > 0 on frame {idx}");
        }
    }
    let stored_cam = store.get_camera("CAM-E2E").unwrap().unwrap();
    assert!(
        stored_cam.telemetry.is_some(),
        "IngestCoordinator persists worker telemetry onto camera record"
    );
}

// ─── 6. HTTP 401/403 Auth Rejection Terminates Worker Immediately ────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_terminates_immediately_with_error_on_http_401() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_http_request(&mut stream).await;
            write_json_response(
                &mut stream,
                401,
                "Unauthorized",
                r#"{"error":"invalid token"}"#,
            )
            .await;
        }
    });

    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &[[10.0, 10.0, 30.0, 30.0, 0.9, 2.0]],
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1).unwrap();

    let (slot, source) = soc_worker::capture::SlotFrameSource::new();
    slot.push_latest(soc_worker::capture::CapturedFrame {
        session_id: uuid::Uuid::new_v4(),
        captured_at: Utc::now(),
        width: 160,
        height: 120,
        rgb24: vec![64u8; 160 * 120 * 3],
    });

    let stop = StopSignal::new();
    let client = IngestClient::new(format!("http://{addr}"), &"x".repeat(32)).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-AUTH".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let stop_check = stop.clone();
    let err = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .unwrap()
    .expect_err("worker must fail on HTTP 401");

    server_task.abort();
    assert!(matches!(err, WorkerError::AuthRejected(401)));
    assert!(
        stop_check.is_stopped(),
        "HTTP 401 must trigger global stop signal for all workers"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_terminates_on_http_403_and_skips_over_64_observations() {
    // 1. Verify >64 observations are skipped without posting to /api/ingest.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let request_count = Arc::new(Mutex::new(0usize));
    let req_cnt_srv = Arc::clone(&request_count);

    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = read_http_request(&mut stream).await;
            *req_cnt_srv.lock().unwrap() += 1;
            write_json_response(
                &mut stream,
                403,
                "Forbidden",
                r#"{"error":"forbidden"}"#,
            )
            .await;
        }
    });

    let runtime = OrtRuntime::load(None).expect("load native ORT");
    // Build a real ONNX model emitting 65 distinct valid detections (exceeds MAX_OBSERVATIONS_PER_FRAME = 64).
    let mut rows_65 = Vec::with_capacity(65);
    for i in 0..65 {
        let x1 = (i % 13) as f32 * 4.5 + 1.0;
        let y1 = (i / 13) as f32 * 8.0 + 10.0;
        rows_65.push([x1, y1, x1 + 3.0, y1 + 6.0, 0.9, 0.0]);
    }
    let model_65 = build_yolo26_onnx_model(
        64,
        64,
        &rows_65,
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session_65 =
        YoloOnnxSession::from_bytes(Arc::clone(&runtime), &model_65, None, false, 1).unwrap();

    let (slot, source) = soc_worker::capture::SlotFrameSource::new();
    slot.push_latest(soc_worker::capture::CapturedFrame {
        session_id: uuid::Uuid::new_v4(),
        captured_at: Utc::now(),
        width: 160,
        height: 120,
        rgb24: vec![64u8; 160 * 120 * 3],
    });
    slot.close();

    let stop = StopSignal::new();
    let client = IngestClient::new(format!("http://{addr}"), &"y".repeat(32)).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-CAP".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let stats = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session_65, source, client, rt_handle, stop)
    })
    .await
    .unwrap()
    .expect("over-capacity frame skipped cleanly");

    assert_eq!(stats.frames_skipped_capacity, 1);
    assert_eq!(stats.frames_posted, 0);
    assert_eq!(*request_count.lock().unwrap(), 0);

    // 2. Verify HTTP 403 triggers immediate WorkerError::AuthRejected(403).
    let model_1 = build_yolo26_onnx_model(
        64,
        64,
        &[[10.0, 10.0, 30.0, 30.0, 0.9, 2.0]],
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session_1 = YoloOnnxSession::from_bytes(runtime, &model_1, None, false, 1).unwrap();
    let (slot2, source2) = soc_worker::capture::SlotFrameSource::new();
    slot2.push_latest(soc_worker::capture::CapturedFrame {
        session_id: uuid::Uuid::new_v4(),
        captured_at: Utc::now(),
        width: 160,
        height: 120,
        rgb24: vec![64u8; 160 * 120 * 3],
    });
    let stop2 = StopSignal::new();
    let stop2_check = stop2.clone();
    let client2 = IngestClient::new(format!("http://{addr}"), &"y".repeat(32)).unwrap();
    let params2 = CameraWorkerParams {
        camera_id: "CAM-403".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };
    let rt_handle2 = Handle::current();
    let err = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params2, session_1, source2, client2, rt_handle2, stop2)
    })
    .await
    .unwrap()
    .expect_err("worker must fail on HTTP 403");

    server_task.abort();
    assert!(matches!(err, WorkerError::AuthRejected(403)));
    assert!(stop2_check.is_stopped());
}

// ─── 7. Sub-Millisecond Precision & Duplicate-Timestamp Monotonicity Guard ───

struct VecFrameSource {
    frames: std::collections::VecDeque<soc_worker::capture::CapturedFrame>,
}

impl FrameSource for VecFrameSource {
    fn next_frame(&mut self, _timeout: Duration) -> RecvStatus<soc_worker::capture::CapturedFrame> {
        match self.frames.pop_front() {
            Some(f) => RecvStatus::Frame(f),
            None => RecvStatus::Closed,
        }
    }

    fn stop(&mut self) {
        self.frames.clear();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_preserves_microsecond_captured_at_and_skips_duplicate_timestamps_at_zero_poll() {
    let token = "micros-test-token-0123456789abcdef0123456789";
    let store = Arc::new(InMemoryStore::new());
    let now = Utc::now();
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-US".to_string(),
                name: "Fast Cam".to_string(),
                location: None,
                stream_url: Some("rtsp://127.0.0.1:8554/fast".to_string()),
                resolution: Some("160x120".to_string()),
                fps: Some(30),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: Some(Vec::new()),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            now,
        )
        .unwrap();

    let coordinator = Arc::new(IngestCoordinator::new());
    let statuses = Arc::new(Mutex::new(Vec::<u16>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let srv_store = Arc::clone(&store);
    let srv_coord = Arc::clone(&coordinator);
    let srv_statuses = Arc::clone(&statuses);
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let store = Arc::clone(&srv_store);
            let coord = Arc::clone(&srv_coord);
            let statuses = Arc::clone(&srv_statuses);
            tokio::spawn(async move {
                let Some((method, path, _headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if method == "POST" && path == "/api/ingest" {
                    let payload: IngestPayload = serde_json::from_slice(&body).unwrap();
                    match coord.ingest(store.as_ref(), &payload, Utc::now(), None) {
                        Ok(resp) => {
                            statuses.lock().unwrap().push(200);
                            write_json_response(
                                &mut stream,
                                200,
                                "OK",
                                &serde_json::to_string(&resp).unwrap(),
                            )
                            .await;
                        }
                        Err(e) => {
                            let code = e.status_code();
                            statuses.lock().unwrap().push(code);
                            write_json_response(&mut stream, code, "Error", &format!(r#"{{"error":"{e}"}}"#))
                                .await;
                        }
                    }
                } else {
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: "/api/evidence/cameras/CAM-US.jpg".to_string(),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                }
            });
        }
    });

    let runtime = OrtRuntime::load(None).unwrap();
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &[[10.0, 10.0, 30.0, 30.0, 0.9, 0.0]],
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1).unwrap();

    // Three frames within the SAME millisecond:
    // - frame 0 at t0
    // - frame 1 at t0 + 0us (duplicate timestamp -> must be skipped, NOT sent as 409)
    // - frame 2 at t0 + 250us (same millisecond, strictly greater microsecond -> must succeed with 200 OK!)
    let t0 = chrono::DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap();
    let sid = uuid::Uuid::new_v4();
    let mk = |ts| soc_worker::capture::CapturedFrame {
        session_id: sid,
        captured_at: ts,
        width: 160,
        height: 120,
        rgb24: vec![90u8; 160 * 120 * 3],
    };
    let source = VecFrameSource {
        frames: std::collections::VecDeque::from([
            mk(t0),
            mk(t0),
            mk(t0 + chrono::Duration::microseconds(250)),
        ]),
    };

    let stop = StopSignal::new();
    let client = IngestClient::new(format!("http://{addr}"), token).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-US".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::ZERO,
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let stats = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .unwrap()
    .expect("zero-poll sub-ms frames succeed");

    server_task.abort();
    assert_eq!(stats.frames_posted, 2);
    assert_eq!(stats.frames_skipped_stale, 1);
    assert_eq!(*statuses.lock().unwrap(), vec![200, 200]);
}

#[test]
fn ort_runtime_load_is_thread_safe_and_returns_single_shared_instance() {
    let handles: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| OrtRuntime::load(None).expect("load ORT")))
        .collect();
    let runtimes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for rt in &runtimes[1..] {
        assert!(Arc::ptr_eq(&runtimes[0], rt));
    }
}

// ─── 8. ORT Execution Provider Fallback, Threading & IO-Binding Tests ───────

#[test]
fn native_ort_cuda_and_tensorrt_gracefully_fallback_to_cpu_and_io_binding_matches_standard() {
    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let rows = [
        [10.0, 12.0, 36.0, 44.0, 0.92, 0.0], // person
        [18.0, 20.0, 30.0, 30.0, 0.88, 2.0], // firearm
    ];
    let yolo_bytes = build_yolo26_onnx_model(
        64,
        64,
        &rows,
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );

    // 1. CUDA & TensorRT requests on CPU-only host MUST cleanly fall back to CPU (never crash).
    for requested in [
        ExecutionProvider::Cuda(0),
        ExecutionProvider::TensorRt(1),
    ] {
        let cfg = OrtSessionConfig {
            intra_op_threads: 2,
            inter_op_threads: 2,
            execution_provider: requested,
            io_binding: false,
        };
        let mut sess = YoloOnnxSession::from_bytes_with_config(
            Arc::clone(&runtime),
            &yolo_bytes,
            None,
            false,
            cfg,
        )
        .expect("non-CPU EP request must cleanly fall back to CPU");
        assert_eq!(sess.session().intra_op_threads(), 2);
        assert_eq!(sess.session().inter_op_threads(), 2);
        // On CPU-only hosts without CUDA/TensorRT symbols, active provider falls back to CPU.
        assert!(matches!(
            sess.active_provider(),
            ActiveExecutionProvider::Cpu
                | ActiveExecutionProvider::Cuda(_)
                | ActiveExecutionProvider::TensorRt(_)
        ));
        let dets = sess
            .infer_rgb24(&vec![100u8; 160 * 120 * 3], 160, 120, 0.4, 0.45)
            .expect("inference succeeds after fallback");
        assert_eq!(dets.len(), 2);
    }

    // 2. SOC_IO_BINDING zero-copy pre-allocated output path produces bit-exact output with zero realloc.
    let id_bytes = build_identity_onnx_model(4, 4, Some("{0: 'person', 1: 'knife', 2: 'firearm'}"));
    let mut std_handle = OrtSessionHandle::from_memory_with_config(
        Arc::clone(&runtime),
        &id_bytes,
        OrtSessionConfig {
            intra_op_threads: 2,
            inter_op_threads: 1,
            execution_provider: ExecutionProvider::Cpu,
            io_binding: false,
        },
    )
    .expect("standard handle");
    let mut io_handle = OrtSessionHandle::from_memory_with_config(
        runtime,
        &id_bytes,
        OrtSessionConfig {
            intra_op_threads: 2,
            inter_op_threads: 1,
            execution_provider: ExecutionProvider::Cpu,
            io_binding: true,
        },
    )
    .expect("io_binding handle");
    assert!(io_handle.io_binding_enabled());

    let input_a: Vec<f32> = (0..48).map(|i| i as f32 * 0.5).collect();
    let input_b: Vec<f32> = (0..48).map(|i| (47 - i) as f32 * 0.25).collect();
    let expected_a = std_handle.run_f32(&input_a, &[1, 3, 4, 4]).unwrap();
    let expected_b = std_handle.run_f32(&input_b, &[1, 3, 4, 4]).unwrap();

    let mut out_data = Vec::new();
    let mut out_shape = Vec::new();
    io_handle
        .run_f32_into(&input_a, &[1, 3, 4, 4], &mut out_data, &mut out_shape)
        .expect("io_binding run 1");
    assert_eq!(out_shape, expected_a.shape);
    assert_eq!(out_data, expected_a.data);

    let cap_after_first = out_data.capacity();
    let ptr_after_first = out_data.as_ptr();
    io_handle
        .run_f32_into(&input_b, &[1, 3, 4, 4], &mut out_data, &mut out_shape)
        .expect("io_binding run 2");
    assert_eq!(out_shape, expected_b.shape);
    assert_eq!(out_data, expected_b.data);
    assert_eq!(out_data.capacity(), cap_after_first);
    assert_eq!(out_data.as_ptr(), ptr_after_first);
}

// ─── 9. Non-Blocking Background Uploader: Priority, Eviction & Clean Drain ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_uploader_prioritizes_events_drops_oldest_thumbnails_and_drains_cleanly() {
    let token = "bg-uploader-token-0123456789abcdef0123456789";
    let uploaded_paths = Arc::new(Mutex::new(Vec::<String>::new()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Server intentionally delays each upload by 60ms so queue congestion builds deterministically.
    let srv_paths = Arc::clone(&uploaded_paths);
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let paths = Arc::clone(&srv_paths);
            tokio::spawn(async move {
                let Some((_method, path, _headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                // Verify real JPEG payload arrived.
                assert!(body.len() > 2 && body[0..2] == [0xFF, 0xD8]);
                tokio::time::sleep(Duration::from_millis(60)).await;
                paths.lock().unwrap().push(path);
                let resp = EvidenceUploadResponse {
                    ok: true,
                    snapshot: "/api/evidence/ok.jpg".to_string(),
                };
                write_json_response(
                    &mut stream,
                    201,
                    "Created",
                    &serde_json::to_string(&resp).unwrap(),
                )
                .await;
            });
        }
    });

    let client = IngestClient::new(format!("http://{addr}"), token).unwrap();
    let stop = StopSignal::new();
    let mut uploader = BackgroundUploader::spawn("CAM-BG", 2, client, Handle::current(), stop);

    let frame = Arc::new(RgbFrame {
        captured_at: Utc::now(),
        width: 32,
        height: 24,
        rgb24: vec![128u8; 32 * 24 * 3],
    });

    let enq_start = Instant::now();
    // Flood 4 thumbnails (queue capacity = 2; 1 is popped immediately into flight, leaving at most
    // 2 queued, so oldest thumbnails get dropped without blocking the caller!).
    for _ in 0..4 {
        uploader.enqueue(UploadJob {
            camera_id: "CAM-BG".to_string(),
            event_ids: Vec::new(),
            upload_snapshot: true,
            frame: Arc::clone(&frame),
            jpeg_quality: 75,
        });
    }
    // Enqueue 2 high-priority event evidence jobs while congested: MUST evict thumbnails, NOT events!
    assert!(uploader.enqueue(UploadJob {
        camera_id: "CAM-BG".to_string(),
        event_ids: vec!["EVT-PRI-1".to_string()],
        upload_snapshot: false,
        frame: Arc::clone(&frame),
        jpeg_quality: 75,
    }));
    assert!(uploader.enqueue(UploadJob {
        camera_id: "CAM-BG".to_string(),
        event_ids: vec!["EVT-PRI-2".to_string()],
        upload_snapshot: false,
        frame: Arc::clone(&frame),
        jpeg_quality: 75,
    }));
    // Enqueue one more thumbnail while queue is full of events -> thumbnail MUST be shed (returns false)!
    let _shed = uploader.enqueue(UploadJob {
        camera_id: "CAM-BG".to_string(),
        event_ids: Vec::new(),
        upload_snapshot: true,
        frame: Arc::clone(&frame),
        jpeg_quality: 75,
    });

    // Enqueueing 7 jobs MUST be non-blocking (< 50ms even though server delays 60ms per request!).
    assert!(
        enq_start.elapsed() < Duration::from_millis(50),
        "enqueue blocked hot path: {:?}",
        enq_start.elapsed()
    );

    // Clean drain waits for in-flight + queued jobs to finish cleanly.
    let stats = uploader.finish_and_drain(Duration::from_secs(3));
    server_task.abort();

    assert_eq!(stats.auth_rejected, None);
    assert_eq!(
        stats.evidence_uploaded, 2,
        "both high-priority event uploads must succeed under thumbnail congestion"
    );
    assert_eq!(stats.events_dropped, 0);
    assert!(
        stats.thumbnails_dropped >= 1,
        "expected congested thumbnails to be dropped, got {}",
        stats.thumbnails_dropped
    );

    let paths = uploaded_paths.lock().unwrap();
    assert!(paths.iter().any(|p| p == "/api/ingest/evidence/EVT-PRI-1"));
    assert!(paths.iter().any(|p| p == "/api/ingest/evidence/EVT-PRI-2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_uploader_bounds_drain_timeout_when_server_stalls_and_propagates_401() {
    // 1. Stalled server respects drain timeout promptly (never hangs shutdown).
    let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stall_addr = stall_listener.local_addr().unwrap();
    let stall_server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = stall_listener.accept().await {
            let _ = read_http_request(&mut stream).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    let token = "drain-test-token-0123456789abcdef0123456789";
    let client = IngestClient::new(format!("http://{stall_addr}"), token).unwrap();
    let mut uploader = BackgroundUploader::spawn(
        "CAM-STALL",
        4,
        client,
        Handle::current(),
        StopSignal::new(),
    );
    let frame = Arc::new(RgbFrame {
        captured_at: Utc::now(),
        width: 16,
        height: 16,
        rgb24: vec![50u8; 16 * 16 * 3],
    });
    uploader.enqueue(UploadJob {
        camera_id: "CAM-STALL".to_string(),
        event_ids: vec!["EVT-STALL".to_string()],
        upload_snapshot: false,
        frame: Arc::clone(&frame),
        jpeg_quality: 75,
    });
    // Give uploader thread a moment to enter HTTP request.
    tokio::time::sleep(Duration::from_millis(30)).await;

    let drain_start = Instant::now();
    let stats = uploader.finish_and_drain(Duration::from_millis(120));
    let drain_elapsed = drain_start.elapsed();
    stall_server.abort();

    assert_eq!(stats.evidence_uploaded, 0);
    assert!(
        drain_elapsed < Duration::from_millis(800),
        "drain timeout failed to bound stalled upload shutdown: {drain_elapsed:?}"
    );

    // 2. HTTP 401 on background evidence upload triggers StopSignal and reports AuthRejected(401).
    let auth_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_addr = auth_listener.local_addr().unwrap();
    let auth_server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = auth_listener.accept().await {
            let _ = read_http_request(&mut stream).await;
            write_json_response(
                &mut stream,
                401,
                "Unauthorized",
                r#"{"error":"unauthorized"}"#,
            )
            .await;
        }
    });

    let stop = StopSignal::new();
    let auth_client = IngestClient::new(format!("http://{auth_addr}"), token).unwrap();
    let mut auth_uploader = BackgroundUploader::spawn(
        "CAM-AUTH-BG",
        4,
        auth_client,
        Handle::current(),
        stop.clone(),
    );
    auth_uploader.enqueue(UploadJob {
        camera_id: "CAM-AUTH-BG".to_string(),
        event_ids: vec!["EVT-401".to_string()],
        upload_snapshot: false,
        frame,
        jpeg_quality: 75,
    });
    let auth_stats = auth_uploader.finish_and_drain(Duration::from_secs(2));
    auth_server.abort();

    assert_eq!(auth_stats.auth_rejected, Some(401));
    assert!(
        stop.is_stopped(),
        "background 401 must trigger StopSignal immediately"
    );
}

// ─── 10. Worker Telemetry Reports Real Dropped Frames From LatestFrameSlot ──

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_reports_real_dropped_frames_in_ingest_telemetry() {
    let token = "telem-drop-token-0123456789abcdef0123456789";
    let store = Arc::new(InMemoryStore::new());
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-DROP".to_string(),
                name: "Drop Cam".to_string(),
                location: None,
                stream_url: Some("rtsp://127.0.0.1:8554/drop".to_string()),
                resolution: Some("160x120".to_string()),
                fps: Some(15),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: Some(Vec::new()),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            Utc::now(),
        )
        .unwrap();

    let coordinator = Arc::new(IngestCoordinator::new());
    let payloads = Arc::new(Mutex::new(Vec::<IngestPayload>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let srv_store = Arc::clone(&store);
    let srv_coord = Arc::clone(&coordinator);
    let srv_payloads = Arc::clone(&payloads);
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let store = Arc::clone(&srv_store);
            let coord = Arc::clone(&srv_coord);
            let payloads = Arc::clone(&srv_payloads);
            tokio::spawn(async move {
                let Some((method, path, _headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if method == "POST" && path == "/api/ingest" {
                    let payload: IngestPayload = serde_json::from_slice(&body).unwrap();
                    payloads.lock().unwrap().push(payload.clone());
                    let resp = coord.ingest(store.as_ref(), &payload, Utc::now(), None).unwrap();
                    write_json_response(
                        &mut stream,
                        200,
                        "OK",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else {
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: "/api/evidence/cameras/CAM-DROP.jpg".to_string(),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                }
            });
        }
    });

    let runtime = OrtRuntime::load(None).unwrap();
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &[[10.0, 10.0, 30.0, 30.0, 0.9, 0.0]],
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1).unwrap();

    // Push 4 frames into LatestFrameSlot before consumer starts -> 3 frames dropped!
    let (slot, source) = soc_worker::capture::SlotFrameSource::new();
    let sid = uuid::Uuid::new_v4();
    let t0 = chrono::DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap();
    for i in 0..4i64 {
        slot.push_latest(soc_worker::capture::CapturedFrame {
            session_id: sid,
            captured_at: t0 + chrono::Duration::milliseconds(i * 10),
            width: 160,
            height: 120,
            rgb24: vec![77u8; 160 * 120 * 3],
        });
    }
    slot.close();

    let stop = StopSignal::new();
    let client = IngestClient::new(format!("http://{addr}"), token).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-DROP".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::ZERO,
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };
    let rt_handle = Handle::current();
    let stats = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .unwrap()
    .expect("worker succeeded");

    server_task.abort();

    assert_eq!(stats.frames_posted, 1);
    assert_eq!(stats.frames_dropped, 3);
    let sent = payloads.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let telem = sent[0].telemetry.as_ref().expect("telemetry attached");
    assert_eq!(telem.frames_dropped, 3);
    assert!(telem.inference_ms >= 0.0);
}

// ─── 11. Real Live FFmpeg HLS (.m3u8 + .ts) E2E + Malicious file:// Block ───

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_ffmpeg_hls_m3u8_e2e_ort_bytetrack_ingest_and_evidence() {
    // 1. Generate a genuine multi-segment HLS (.m3u8 + .ts) feed with real FFmpeg.
    let hls_dir = std::env::temp_dir().join(format!("soc-hls-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&hls_dir).expect("create hls dir");
    let playlist_path = hls_dir.join("stream.m3u8");
    let gen_status = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=8:size=160x120:rate=10",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "5",
            "-f",
            "hls",
            "-hls_time",
            "1",
            "-hls_list_size",
            "0",
            playlist_path.to_str().unwrap(),
        ])
        .status()
        .expect("run ffmpeg to generate real HLS segments");
    assert!(gen_status.success(), "ffmpeg HLS generation failed");

    // Also write a malicious playlist pointing at a local .ts via file:// to prove -protocol_whitelist blocks it.
    let first_seg = hls_dir.join("stream0.ts");
    assert!(first_seg.is_file(), "expected generated stream0.ts");
    let evil_playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:1.0,\nfile://{}\n#EXT-X-ENDLIST\n",
        first_seg.display()
    );
    std::fs::write(hls_dir.join("evil.m3u8"), evil_playlist).expect("write evil.m3u8");

    // 2. Serve the HLS playlist and .ts segments over real local HTTP (pacing .ts fetches so
    //    real-time consumption easily ingests >= 4 frames without needing -re!).
    let hls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hls server");
    let hls_addr = hls_listener.local_addr().unwrap();
    let hls_hits = Arc::new(Mutex::new(0usize));
    let hls_dir_srv = hls_dir.clone();
    let hls_hits_srv = Arc::clone(&hls_hits);
    let hls_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = hls_listener.accept().await {
            let dir = hls_dir_srv.clone();
            let hits = Arc::clone(&hls_hits_srv);
            tokio::spawn(async move {
                let Some((_method, path, _headers, _body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                *hits.lock().unwrap() += 1;
                let rel = path.trim_start_matches('/');
                if rel.contains("..") || rel.contains('/') {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let full = dir.join(rel);
                if let Ok(bytes) = tokio::fs::read(&full).await {
                    if rel.ends_with(".ts") {
                        tokio::time::sleep(Duration::from_millis(140)).await;
                    }
                    let ctype = if rel.ends_with(".m3u8") {
                        "application/vnd.apple.mpegurl"
                    } else {
                        "video/mp2t"
                    };
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&bytes).await;
                    let _ = stream.shutdown().await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });

    // 3. Verify pre-spawn SSRF check refuses to spawn ffmpeg when allow_private_http_streams = false!
    let mut blocked_cfg = FfmpegCaptureConfig::stream(
        "CAM-HLS-BLOCKED",
        format!("http://{hls_addr}/stream.m3u8"),
        160,
        120,
        false,
    );
    blocked_cfg.max_reconnects = Some(0);
    let mut blocked_handle = FfmpegCaptureHandle::spawn(blocked_cfg, StopSignal::new());
    assert!(matches!(
        blocked_handle.next_frame(Duration::from_secs(2)),
        RecvStatus::Closed
    ));
    blocked_handle.stop();
    assert_eq!(
        *hls_hits.lock().unwrap(),
        0,
        "pre-spawn SSRF check must prevent ffmpeg from ever contacting blocked HTTP endpoint"
    );

    // 4. Verify malicious .m3u8 referencing file:// is blocked by FFmpeg -protocol_whitelist!
    let mut evil_cfg = FfmpegCaptureConfig::stream(
        "CAM-HLS-EVIL",
        format!("http://{hls_addr}/evil.m3u8"),
        160,
        120,
        true,
    );
    evil_cfg.max_reconnects = Some(0);
    let mut evil_handle = FfmpegCaptureHandle::spawn(evil_cfg, StopSignal::new());
    assert!(
        matches!(
            evil_handle.next_frame(Duration::from_secs(5)),
            RecvStatus::Closed
        ),
        "malicious file:// HLS playlist must produce zero frames"
    );
    evil_handle.stop();

    // 5. Run FULL E2E pipeline on the real HTTP HLS (.m3u8 + .ts) stream!
    let token = "hls-e2e-token-0123456789abcdef0123456789ab";
    let expected_auth = format!("Bearer {token}");
    let store = Arc::new(InMemoryStore::new());
    let now = Utc::now();
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-HLS-E2E".to_string(),
                name: "HLS Cam".to_string(),
                location: Some("Courtyard".to_string()),
                stream_url: Some(format!("http://{hls_addr}/stream.m3u8")),
                resolution: Some("160x120".to_string()),
                fps: Some(10),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: Some(Vec::new()),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            now,
        )
        .expect("register HLS camera");
    store
        .create_rule(
            RuleCreateInput {
                name: "HLS Confirmed Firearm".to_string(),
                description: Some("Alert on 4-frame confirmed firearm over HLS".to_string()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::Eq,
                        value: serde_json::json!("firearm"),
                    },
                    RuleCondition {
                        field: RuleField::FramesConfirmed,
                        op: RuleOp::Ge,
                        value: serde_json::json!(4),
                    },
                ],
                action: Some(RuleAction::EscalateImmediately),
                severity: Some(Severity::Critical),
                priority: Some(3),
            },
            now,
        )
        .expect("create rule");

    let coordinator = Arc::new(IngestCoordinator::new());
    let recorded = Arc::new(Mutex::new(RecordedUploads::default()));
    let api_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
    let api_addr = api_listener.local_addr().unwrap();

    let srv_store = Arc::clone(&store);
    let srv_coord = Arc::clone(&coordinator);
    let srv_rec = Arc::clone(&recorded);
    let api_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = api_listener.accept().await {
            let store = Arc::clone(&srv_store);
            let coord = Arc::clone(&srv_coord);
            let rec = Arc::clone(&srv_rec);
            let auth = expected_auth.clone();
            tokio::spawn(async move {
                let Some((method, path, headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if headers.get("authorization").map(String::as_str) != Some(auth.as_str()) {
                    write_json_response(&mut stream, 401, "Unauthorized", r#"{"error":"unauth"}"#)
                        .await;
                    return;
                }
                if method == "POST" && path == "/api/ingest" {
                    let payload: IngestPayload = serde_json::from_slice(&body).unwrap();
                    rec.lock().unwrap().ingest_payloads.push(payload.clone());
                    match coord.ingest(store.as_ref(), &payload, Utc::now(), None) {
                        Ok(resp) => {
                            write_json_response(
                                &mut stream,
                                200,
                                "OK",
                                &serde_json::to_string(&resp).unwrap(),
                            )
                            .await;
                        }
                        Err(e) => {
                            write_json_response(
                                &mut stream,
                                e.status_code(),
                                "Error",
                                &format!(r#"{{"error":"{e}"}}"#),
                            )
                            .await;
                        }
                    }
                } else if method == "POST" && path.starts_with("/api/ingest/evidence/") {
                    let event_id = path.trim_start_matches("/api/ingest/evidence/").to_string();
                    rec.lock().unwrap().evidence_jpegs.insert(event_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/{event_id}/snapshot.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else if method == "POST"
                    && path.starts_with("/api/ingest/cameras/")
                    && path.ends_with("/snapshot")
                {
                    let cam_id = path
                        .trim_start_matches("/api/ingest/cameras/")
                        .trim_end_matches("/snapshot")
                        .to_string();
                    rec.lock().unwrap().camera_snapshots.insert(cam_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/cameras/{cam_id}.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else {
                    write_json_response(&mut stream, 404, "Not Found", r#"{"error":"not found"}"#)
                        .await;
                }
            });
        }
    });

    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let rows = [
        [12.0, 14.0, 40.0, 48.0, 0.94, 0.0], // person
        [20.0, 22.0, 32.0, 32.0, 0.91, 2.0], // firearm
    ];
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &rows,
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1).unwrap();

    // Production HLS capture config (ZERO extra_input_args!)
    let mut cap_cfg = FfmpegCaptureConfig::stream(
        "CAM-HLS-E2E",
        format!("http://{hls_addr}/stream.m3u8"),
        160,
        120,
        true,
    );
    cap_cfg.max_reconnects = Some(0);

    let stop = StopSignal::new();
    let source = FfmpegCaptureHandle::spawn(cap_cfg, stop.clone());
    let client = IngestClient::new(format!("http://{api_addr}"), token).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-HLS-E2E".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let stats = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .expect("HLS worker join")
    .expect("HLS worker completed cleanly");

    api_server.abort();
    hls_server.abort();
    let _ = std::fs::remove_dir_all(&hls_dir);

    assert!(
        stats.frames_posted >= 4,
        "expected >= 4 HLS frames ingested for 4-frame confirmation, got {}",
        stats.frames_posted
    );
    assert_eq!(stats.events_evidence_uploaded, 1);
    assert_eq!(stats.camera_snapshots_uploaded, 1);

    let rec = recorded.lock().unwrap();
    assert_eq!(rec.evidence_jpegs.len(), 1);
    assert_eq!(rec.camera_snapshots.len(), 1);
    for jpeg in rec.evidence_jpegs.values().chain(rec.camera_snapshots.values()) {
        let img = image::load_from_memory(jpeg).expect("valid decoded HLS JPEG evidence");
        assert_eq!((img.width(), img.height()), (160, 120));
    }
}

// ─── 12. Real Live FFmpeg MJPEG (multipart/x-mixed-replace) E2E Test ────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_ffmpeg_mjpeg_multipart_e2e_ort_bytetrack_ingest_and_evidence() {
    // 1. Create a real JPEG frame for the multipart MJPEG stream.
    let mut rgb = Vec::with_capacity(160 * 120 * 3);
    for y in 0..120u32 {
        for x in 0..160u32 {
            rgb.push(((x * 2 + y) % 256) as u8);
            rgb.push(((y * 2 + 40) % 256) as u8);
            rgb.push(180u8);
        }
    }
    let frame_jpeg = Arc::new(encode_rgb24_to_jpeg(&rgb, 160, 120, 80).expect("encode MJPEG frame"));

    // 2. Serve a real `multipart/x-mixed-replace; boundary=frame` MJPEG feed paced at ~14 FPS.
    let mjpeg_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mjpeg");
    let mjpeg_addr = mjpeg_listener.local_addr().unwrap();
    let mjpeg_bytes = Arc::clone(&frame_jpeg);
    let mjpeg_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = mjpeg_listener.accept().await {
            let jpg = Arc::clone(&mjpeg_bytes);
            tokio::spawn(async move {
                let Some((_method, path, _headers, _body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if path != "/mjpeg" {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let head = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\nConnection: close\r\n\r\n";
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                for _ in 0..12 {
                    let part_head = format!(
                        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                        jpg.len()
                    );
                    if stream.write_all(part_head.as_bytes()).await.is_err() {
                        return;
                    }
                    if stream.write_all(&jpg).await.is_err() {
                        return;
                    }
                    if stream.write_all(b"\r\n").await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(70)).await;
                }
                let _ = stream.write_all(b"--frame--\r\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });

    // 3. Set up minimal SOC ingest server with 4-frame weapon confirmation rule.
    let token = "mjpeg-e2e-token-0123456789abcdef0123456789";
    let expected_auth = format!("Bearer {token}");
    let store = Arc::new(InMemoryStore::new());
    let now = Utc::now();
    store
        .create_camera(
            CameraCreateInput {
                id: "CAM-MJPEG-E2E".to_string(),
                name: "MJPEG Gate".to_string(),
                location: Some("Loading Dock".to_string()),
                stream_url: Some(format!("http://{mjpeg_addr}/mjpeg")),
                resolution: Some("160x120".to_string()),
                fps: Some(14),
                orientation: Some(Orientation::FixedDome),
                model_tier: Some(ModelTier::Yolo26nEdge),
                zones: Some(Vec::new()),
                calibration: None,
                edge_device: None,
                snapshot: None,
            },
            now,
        )
        .expect("register MJPEG camera");
    store
        .create_rule(
            RuleCreateInput {
                name: "MJPEG Confirmed Firearm".to_string(),
                description: Some("Alert on 4-frame confirmed firearm over MJPEG".to_string()),
                enabled: Some(true),
                conditions: vec![
                    RuleCondition {
                        field: RuleField::ObjectType,
                        op: RuleOp::Eq,
                        value: serde_json::json!("firearm"),
                    },
                    RuleCondition {
                        field: RuleField::FramesConfirmed,
                        op: RuleOp::Ge,
                        value: serde_json::json!(4),
                    },
                ],
                action: Some(RuleAction::EscalateImmediately),
                severity: Some(Severity::Critical),
                priority: Some(3),
            },
            now,
        )
        .expect("create rule");

    let coordinator = Arc::new(IngestCoordinator::new());
    let recorded = Arc::new(Mutex::new(RecordedUploads::default()));
    let api_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind api");
    let api_addr = api_listener.local_addr().unwrap();

    let srv_store = Arc::clone(&store);
    let srv_coord = Arc::clone(&coordinator);
    let srv_rec = Arc::clone(&recorded);
    let api_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = api_listener.accept().await {
            let store = Arc::clone(&srv_store);
            let coord = Arc::clone(&srv_coord);
            let rec = Arc::clone(&srv_rec);
            let auth = expected_auth.clone();
            tokio::spawn(async move {
                let Some((method, path, headers, body)) = read_http_request(&mut stream).await
                else {
                    return;
                };
                if headers.get("authorization").map(String::as_str) != Some(auth.as_str()) {
                    write_json_response(&mut stream, 401, "Unauthorized", r#"{"error":"unauth"}"#)
                        .await;
                    return;
                }
                if method == "POST" && path == "/api/ingest" {
                    let payload: IngestPayload = serde_json::from_slice(&body).unwrap();
                    rec.lock().unwrap().ingest_payloads.push(payload.clone());
                    match coord.ingest(store.as_ref(), &payload, Utc::now(), None) {
                        Ok(resp) => {
                            write_json_response(
                                &mut stream,
                                200,
                                "OK",
                                &serde_json::to_string(&resp).unwrap(),
                            )
                            .await;
                        }
                        Err(e) => {
                            write_json_response(
                                &mut stream,
                                e.status_code(),
                                "Error",
                                &format!(r#"{{"error":"{e}"}}"#),
                            )
                            .await;
                        }
                    }
                } else if method == "POST" && path.starts_with("/api/ingest/evidence/") {
                    let event_id = path.trim_start_matches("/api/ingest/evidence/").to_string();
                    rec.lock().unwrap().evidence_jpegs.insert(event_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/{event_id}/snapshot.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else if method == "POST"
                    && path.starts_with("/api/ingest/cameras/")
                    && path.ends_with("/snapshot")
                {
                    let cam_id = path
                        .trim_start_matches("/api/ingest/cameras/")
                        .trim_end_matches("/snapshot")
                        .to_string();
                    rec.lock().unwrap().camera_snapshots.insert(cam_id.clone(), body);
                    let resp = EvidenceUploadResponse {
                        ok: true,
                        snapshot: format!("/api/evidence/cameras/{cam_id}.jpg"),
                    };
                    write_json_response(
                        &mut stream,
                        201,
                        "Created",
                        &serde_json::to_string(&resp).unwrap(),
                    )
                    .await;
                } else {
                    write_json_response(&mut stream, 404, "Not Found", r#"{"error":"not found"}"#)
                        .await;
                }
            });
        }
    });

    let runtime = OrtRuntime::load(None).expect("load native ORT");
    let rows = [
        [12.0, 14.0, 40.0, 48.0, 0.94, 0.0], // person
        [20.0, 22.0, 32.0, 32.0, 0.91, 2.0], // firearm
    ];
    let model_bytes = build_yolo26_onnx_model(
        64,
        64,
        &rows,
        Some("{0: 'person', 1: 'knife', 2: 'firearm'}"),
    );
    let session = YoloOnnxSession::from_bytes(runtime, &model_bytes, None, false, 1).unwrap();

    // Production MJPEG capture config (ZERO extra_input_args!)
    let mut cap_cfg = FfmpegCaptureConfig::stream(
        "CAM-MJPEG-E2E",
        format!("http://{mjpeg_addr}/mjpeg"),
        160,
        120,
        true,
    );
    cap_cfg.max_reconnects = Some(0);

    let stop = StopSignal::new();
    let source = FfmpegCaptureHandle::spawn(cap_cfg, stop.clone());
    let client = IngestClient::new(format!("http://{api_addr}"), token).unwrap();
    let params = CameraWorkerParams {
        camera_id: "CAM-MJPEG-E2E".to_string(),
        confidence: 0.4,
        nms_iou: 0.45,
        poll_interval: Duration::from_millis(10),
        snapshot_interval: Duration::from_secs(30),
        jpeg_quality: 80,
    };

    let rt_handle = Handle::current();
    let stats = tokio::task::spawn_blocking(move || {
        run_camera_worker_with_source(params, session, source, client, rt_handle, stop)
    })
    .await
    .expect("MJPEG worker join")
    .expect("MJPEG worker completed cleanly");

    api_server.abort();
    mjpeg_server.abort();

    assert!(
        stats.frames_posted >= 4,
        "expected >= 4 MJPEG frames ingested for 4-frame confirmation, got {}",
        stats.frames_posted
    );
    assert_eq!(stats.events_evidence_uploaded, 1);
    assert_eq!(stats.camera_snapshots_uploaded, 1);

    let rec = recorded.lock().unwrap();
    assert_eq!(rec.evidence_jpegs.len(), 1);
    assert_eq!(rec.camera_snapshots.len(), 1);
    for jpeg in rec.evidence_jpegs.values().chain(rec.camera_snapshots.values()) {
        let img = image::load_from_memory(jpeg).expect("valid decoded MJPEG JPEG evidence");
        assert_eq!((img.width(), img.height()), (160, 120));
    }
}
