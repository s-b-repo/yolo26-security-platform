//! High-level YOLO26 ONNX model loading, metadata parsing, class validation, SHA-256 provenance,
//! and real native inference via [`crate::ort_ffi`].

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use prost::Message;
use soc_core::{model_sha256_bytes, model_sha256_reader, validate_weapon_classes};
use thiserror::Error;

use crate::ort_ffi::{
    ActiveExecutionProvider, OrtError, OrtRuntime, OrtSessionConfig, OrtSessionHandle,
};
use crate::yolo::{decode_yolo_output, LetterboxScratch, RawDetection, YoloError};

/// Default YOLO input width/height when the ONNX model declares dynamic spatial dimensions.
pub const DEFAULT_YOLO_INPUT_DIM: usize = 640;

#[derive(Debug, Error)]
pub enum OnnxError {
    #[error("ONNX Runtime error: {0}")]
    Ort(#[from] OrtError),

    #[error("YOLO preprocessing/decoding error: {0}")]
    Yolo(#[from] YoloError),

    #[error("class validation failed: {0}")]
    Validation(String),

    #[error("class names metadata missing or invalid: {0}")]
    ClassNames(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

// ─── Minimal ONNX Protobuf Schema via `prost` ────────────────────────────────

/// Minimal ONNX IR protobuf definitions (strictly matching `onnx.proto3` field numbers).
///
/// Used for both pure-Rust metadata fallback inspection and constructing genuine ONNX
/// computation graphs in integration tests.
pub mod onnx_proto {
    use prost::Message;

    #[derive(Clone, PartialEq, Message)]
    pub struct StringStringEntryProto {
        #[prost(string, tag = "1")]
        pub key: String,
        #[prost(string, tag = "2")]
        pub value: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct OperatorSetIdProto {
        #[prost(string, tag = "1")]
        pub domain: String,
        #[prost(int64, tag = "2")]
        pub version: i64,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TensorShapeDimension {
        #[prost(int64, tag = "1")]
        pub dim_value: i64,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TensorShapeProto {
        #[prost(message, repeated, tag = "1")]
        pub dim: Vec<TensorShapeDimension>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TensorTypeProto {
        /// `1` = FLOAT
        #[prost(int32, tag = "1")]
        pub elem_type: i32,
        #[prost(message, optional, tag = "2")]
        pub shape: Option<TensorShapeProto>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TypeProto {
        #[prost(message, optional, tag = "1")]
        pub tensor_type: Option<TensorTypeProto>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ValueInfoProto {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(message, optional, tag = "2")]
        pub r#type: Option<TypeProto>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TensorProto {
        #[prost(int64, repeated, tag = "1")]
        pub dims: Vec<i64>,
        /// `1` = FLOAT
        #[prost(int32, tag = "2")]
        pub data_type: i32,
        #[prost(float, repeated, tag = "4")]
        pub float_data: Vec<f32>,
        #[prost(string, tag = "8")]
        pub name: String,
        #[prost(bytes = "vec", tag = "9")]
        pub raw_data: Vec<u8>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct AttributeProto {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(int64, tag = "3")]
        pub i: i64,
        #[prost(message, optional, tag = "5")]
        pub t: Option<TensorProto>,
        /// `2` = INT, `4` = TENSOR
        #[prost(int32, tag = "20")]
        pub r#type: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct NodeProto {
        #[prost(string, repeated, tag = "1")]
        pub input: Vec<String>,
        #[prost(string, repeated, tag = "2")]
        pub output: Vec<String>,
        #[prost(string, tag = "3")]
        pub name: String,
        #[prost(string, tag = "4")]
        pub op_type: String,
        #[prost(message, repeated, tag = "5")]
        pub attribute: Vec<AttributeProto>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct GraphProto {
        #[prost(message, repeated, tag = "1")]
        pub node: Vec<NodeProto>,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(message, repeated, tag = "5")]
        pub initializer: Vec<TensorProto>,
        #[prost(message, repeated, tag = "11")]
        pub input: Vec<ValueInfoProto>,
        #[prost(message, repeated, tag = "12")]
        pub output: Vec<ValueInfoProto>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ModelProto {
        #[prost(int64, tag = "1")]
        pub ir_version: i64,
        #[prost(string, tag = "2")]
        pub producer_name: String,
        #[prost(message, optional, tag = "7")]
        pub graph: Option<GraphProto>,
        #[prost(message, repeated, tag = "8")]
        pub opset_import: Vec<OperatorSetIdProto>,
        #[prost(message, repeated, tag = "14")]
        pub metadata_props: Vec<StringStringEntryProto>,
    }
}

/// Extracts custom `metadata_props` from an ONNX protobuf byte buffer using `prost`.
pub fn extract_onnx_metadata_from_bytes(bytes: &[u8]) -> Result<BTreeMap<String, String>, OnnxError> {
    let model = onnx_proto::ModelProto::decode(bytes)
        .map_err(|e| OnnxError::ClassNames(format!("failed to decode ONNX protobuf: {e}")))?;
    let mut map = BTreeMap::new();
    for entry in model.metadata_props {
        map.insert(entry.key, entry.value);
    }
    Ok(map)
}

// ─── Class Name Metadata Parsing (JSON & Ultralytics Python Dict) ────────────

/// Parses class ID -> class name mappings from:
/// - JSON object: `{"0": "person", "43": "knife"}`
/// - JSON array: `["person", "knife", "firearm"]`
/// - Ultralytics Python dict string: `{0: 'person', 43: 'knife', 80: "firearm"}`
pub fn parse_class_names(raw: &str) -> Result<BTreeMap<usize, String>, OnnxError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OnnxError::ClassNames("empty class names metadata".into()));
    }

    // 1. Try standard JSON first (object or array).
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let mut map = BTreeMap::new();
        match json {
            serde_json::Value::Object(obj) => {
                for (k, v) in obj {
                    let idx = k.trim().parse::<usize>().map_err(|_| {
                        OnnxError::ClassNames(format!("non-integer class id '{k}'"))
                    })?;
                    let name = v
                        .as_str()
                        .ok_or_else(|| {
                            OnnxError::ClassNames(format!(
                                "class name for id {idx} must be a string"
                            ))
                        })?
                        .trim()
                        .to_string();
                    if name.is_empty() {
                        return Err(OnnxError::ClassNames(format!(
                            "empty class name for id {idx}"
                        )));
                    }
                    map.insert(idx, name);
                }
            }
            serde_json::Value::Array(arr) => {
                for (idx, v) in arr.into_iter().enumerate() {
                    let name = v
                        .as_str()
                        .ok_or_else(|| {
                            OnnxError::ClassNames(format!(
                                "class name at index {idx} must be a string"
                            ))
                        })?
                        .trim()
                        .to_string();
                    if name.is_empty() {
                        return Err(OnnxError::ClassNames(format!(
                            "empty class name at index {idx}"
                        )));
                    }
                    map.insert(idx, name);
                }
            }
            _ => {
                return Err(OnnxError::ClassNames(
                    "class names JSON must be an object or array".into(),
                ));
            }
        }
        if map.is_empty() {
            return Err(OnnxError::ClassNames("class names map is empty".into()));
        }
        return Ok(map);
    }

    // 2. Parse Ultralytics Python dict literal: `{0: 'person', 43: 'knife', ...}`
    parse_python_dict_names(trimmed)
}

fn parse_python_dict_names(input: &str) -> Result<BTreeMap<usize, String>, OnnxError> {
    let chars: Vec<char> = input.chars().collect();
    let mut pos = 0usize;

    let skip_ws = |pos: &mut usize| {
        while *pos < chars.len() && chars[*pos].is_whitespace() {
            *pos += 1;
        }
    };

    skip_ws(&mut pos);
    if pos >= chars.len() || chars[pos] != '{' {
        return Err(OnnxError::ClassNames(
            "expected JSON or Python dict starting with '{'".into(),
        ));
    }
    pos += 1;

    let mut map = BTreeMap::new();

    loop {
        skip_ws(&mut pos);
        if pos >= chars.len() {
            return Err(OnnxError::ClassNames("unterminated Python dict".into()));
        }
        if chars[pos] == '}' {
            pos += 1;
            break;
        }

        // Parse integer key (either bare `0` or quoted `'0'` / `"0"`).
        let key_str = if chars[pos] == '\'' || chars[pos] == '"' {
            parse_quoted_string(&chars, &mut pos)?
        } else {
            let start = pos;
            while pos < chars.len() && chars[pos].is_ascii_digit() {
                pos += 1;
            }
            if pos == start {
                return Err(OnnxError::ClassNames(format!(
                    "expected integer class id at position {pos}"
                )));
            }
            chars[start..pos].iter().collect()
        };

        let class_id = key_str.trim().parse::<usize>().map_err(|_| {
            OnnxError::ClassNames(format!("invalid integer class id '{key_str}'"))
        })?;

        skip_ws(&mut pos);
        if pos >= chars.len() || chars[pos] != ':' {
            return Err(OnnxError::ClassNames(format!(
                "expected ':' after class id {class_id}"
            )));
        }
        pos += 1;

        skip_ws(&mut pos);
        if pos >= chars.len() || (chars[pos] != '\'' && chars[pos] != '"') {
            return Err(OnnxError::ClassNames(format!(
                "expected quoted class name for id {class_id}"
            )));
        }
        let name = parse_quoted_string(&chars, &mut pos)?;
        let trimmed_name = name.trim().to_string();
        if trimmed_name.is_empty() {
            return Err(OnnxError::ClassNames(format!(
                "empty class name for id {class_id}"
            )));
        }
        map.insert(class_id, trimmed_name);

        skip_ws(&mut pos);
        if pos < chars.len() && chars[pos] == ',' {
            pos += 1;
            continue;
        }
        if pos < chars.len() && chars[pos] == '}' {
            pos += 1;
            break;
        }
        return Err(OnnxError::ClassNames(format!(
            "expected ',' or '}}' at position {pos}"
        )));
    }

    skip_ws(&mut pos);
    if pos != chars.len() {
        return Err(OnnxError::ClassNames(
            "unexpected trailing characters after class names dict".into(),
        ));
    }
    if map.is_empty() {
        return Err(OnnxError::ClassNames("class names dict is empty".into()));
    }
    Ok(map)
}

fn parse_quoted_string(chars: &[char], pos: &mut usize) -> Result<String, OnnxError> {
    let quote = chars[*pos];
    *pos += 1;
    let mut out = String::new();
    while *pos < chars.len() {
        let ch = chars[*pos];
        *pos += 1;
        if ch == '\\' {
            if *pos >= chars.len() {
                return Err(OnnxError::ClassNames("unterminated escape sequence".into()));
            }
            let esc = chars[*pos];
            *pos += 1;
            match esc {
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                other => out.push(other),
            }
        } else if ch == quote {
            return Ok(out);
        } else {
            out.push(ch);
        }
    }
    Err(OnnxError::ClassNames("unterminated quoted string".into()))
}

/// Loads class names from a fallback JSON file (`--class-names` / `SOC_CLASS_NAMES_PATH`).
pub fn load_class_names_file(path: &Path) -> Result<BTreeMap<usize, String>, OnnxError> {
    let content = std::fs::read_to_string(path)?;
    parse_class_names(&content)
}

// ─── High-Level YOLO26 ONNX Session ──────────────────────────────────────────

/// Ready-to-infer YOLO26 ONNX Runtime session with validated weapon classes and SHA-256 digest.
pub struct YoloOnnxSession {
    session: OrtSessionHandle,
    class_names: BTreeMap<usize, String>,
    model_digest: String,
    input_w: usize,
    input_h: usize,
    scratch: LetterboxScratch,
    output_data: Vec<f32>,
    output_shape: Vec<i64>,
}

impl YoloOnnxSession {
    /// Loads a local `.onnx` model file, computes its SHA-256 digest via
    /// [`soc_core::model_sha256_reader`], parses class names metadata (or optional fallback JSON),
    /// and enforces [`soc_core::validate_weapon_classes`].
    pub fn from_file(
        runtime: Arc<OrtRuntime>,
        model_path: &Path,
        class_names_fallback: Option<&Path>,
        knife_only: bool,
        intra_op_threads: i32,
    ) -> Result<Self, OnnxError> {
        Self::from_file_with_config(
            runtime,
            model_path,
            class_names_fallback,
            knife_only,
            OrtSessionConfig {
                intra_op_threads,
                ..OrtSessionConfig::default()
            },
        )
    }

    /// Loads a local `.onnx` model file with full ONNX Runtime threading, execution provider, and
    /// I/O binding configuration.
    pub fn from_file_with_config(
        runtime: Arc<OrtRuntime>,
        model_path: &Path,
        class_names_fallback: Option<&Path>,
        knife_only: bool,
        session_config: OrtSessionConfig,
    ) -> Result<Self, OnnxError> {
        let file = File::open(model_path)?;
        let model_digest = model_sha256_reader(BufReader::new(file))?;

        let session = OrtSessionHandle::from_file_with_config(runtime, model_path, session_config)?;
        let class_names = Self::resolve_class_names(&session, class_names_fallback)?;
        validate_weapon_classes(class_names.values(), knife_only)
            .map_err(|e| OnnxError::Validation(e.to_string()))?;

        let (input_w, input_h) = Self::resolve_input_dims(&session)?;

        Ok(Self {
            session,
            class_names,
            model_digest,
            input_w,
            input_h,
            scratch: LetterboxScratch::new(),
            output_data: Vec::new(),
            output_shape: Vec::new(),
        })
    }

    /// Loads an ONNX model directly from raw bytes (primarily for real ONNX Runtime integration tests).
    pub fn from_bytes(
        runtime: Arc<OrtRuntime>,
        model_bytes: &[u8],
        class_names_override: Option<BTreeMap<usize, String>>,
        knife_only: bool,
        intra_op_threads: i32,
    ) -> Result<Self, OnnxError> {
        Self::from_bytes_with_config(
            runtime,
            model_bytes,
            class_names_override,
            knife_only,
            OrtSessionConfig {
                intra_op_threads,
                ..OrtSessionConfig::default()
            },
        )
    }

    /// Loads an ONNX model from raw bytes with explicit [`OrtSessionConfig`].
    pub fn from_bytes_with_config(
        runtime: Arc<OrtRuntime>,
        model_bytes: &[u8],
        class_names_override: Option<BTreeMap<usize, String>>,
        knife_only: bool,
        session_config: OrtSessionConfig,
    ) -> Result<Self, OnnxError> {
        let model_digest = model_sha256_bytes(model_bytes);
        let session =
            OrtSessionHandle::from_memory_with_config(runtime, model_bytes, session_config)?;

        let class_names = match class_names_override {
            Some(names) => names,
            None => Self::resolve_class_names(&session, None)?,
        };
        validate_weapon_classes(class_names.values(), knife_only)
            .map_err(|e| OnnxError::Validation(e.to_string()))?;

        let (input_w, input_h) = Self::resolve_input_dims(&session)?;

        Ok(Self {
            session,
            class_names,
            model_digest,
            input_w,
            input_h,
            scratch: LetterboxScratch::new(),
            output_data: Vec::new(),
            output_shape: Vec::new(),
        })
    }

    fn resolve_class_names(
        session: &OrtSessionHandle,
        fallback_path: Option<&Path>,
    ) -> Result<BTreeMap<usize, String>, OnnxError> {
        for key in ["names", "class_names", "labels"] {
            if let Some(raw) = session.custom_metadata(key)? {
                if !raw.trim().is_empty() {
                    return parse_class_names(&raw);
                }
            }
        }
        if let Some(path) = fallback_path {
            return load_class_names_file(path);
        }
        Err(OnnxError::ClassNames(
            "ONNX model lacks 'names' custom metadata and no --class-names / SOC_CLASS_NAMES_PATH file was provided".into(),
        ))
    }

    fn resolve_input_dims(session: &OrtSessionHandle) -> Result<(usize, usize), OnnxError> {
        let input = session.inputs().first().ok_or_else(|| {
            OnnxError::Ort(OrtError::InvalidTensor("ONNX model has no inputs".into()))
        })?;

        if input.dims.len() == 4 {
            let channels = input.dims[1];
            if channels > 0 && channels != 3 {
                return Err(OnnxError::Ort(OrtError::InvalidTensor(format!(
                    "expected 3-channel RGB NCHW input, got channels={channels}"
                ))));
            }
            let h = if input.dims[2] > 0 {
                input.dims[2] as usize
            } else {
                DEFAULT_YOLO_INPUT_DIM
            };
            let w = if input.dims[3] > 0 {
                input.dims[3] as usize
            } else {
                DEFAULT_YOLO_INPUT_DIM
            };
            Ok((w, h))
        } else {
            Ok((DEFAULT_YOLO_INPUT_DIM, DEFAULT_YOLO_INPUT_DIM))
        }
    }

    pub fn class_names(&self) -> &BTreeMap<usize, String> {
        &self.class_names
    }

    pub fn model_digest(&self) -> &str {
        &self.model_digest
    }

    pub fn input_dimensions(&self) -> (usize, usize) {
        (self.input_w, self.input_h)
    }

    pub fn session(&self) -> &OrtSessionHandle {
        &self.session
    }

    pub fn active_provider(&self) -> ActiveExecutionProvider {
        self.session.active_provider()
    }

    pub fn io_binding_enabled(&self) -> bool {
        self.session.io_binding_enabled()
    }

    /// Runs full real inference on an RGB24 frame using a caller-owned reusable [`LetterboxScratch`]:
    /// letterbox (zero per-frame alloc) -> NCHW f32 -> ONNX Runtime `Run()` -> YOLO decode.
    pub fn infer_rgb24_with_scratch(
        &mut self,
        scratch: &mut LetterboxScratch,
        rgb: &[u8],
        frame_w: u32,
        frame_h: u32,
        conf_threshold: f32,
        iou_threshold: f32,
    ) -> Result<Vec<RawDetection>, OnnxError> {
        let (nchw, lb) = scratch.process(rgb, frame_w, frame_h, self.input_w, self.input_h)?;
        let input_shape = [1i64, 3, self.input_h as i64, self.input_w as i64];
        self.session.run_f32_into(
            nchw,
            &input_shape,
            &mut self.output_data,
            &mut self.output_shape,
        )?;
        let detections = decode_yolo_output(
            &self.output_data,
            &self.output_shape,
            &self.class_names,
            &lb,
            conf_threshold,
            iou_threshold,
        )?;
        Ok(detections)
    }

    /// Runs full real inference on an RGB24 frame reusing this session's internal [`LetterboxScratch`]
    /// and output tensor buffers:
    /// letterbox -> NCHW f32 -> ONNX Runtime `Run()` -> YOLO26 / classic YOLO decode + un-letterbox.
    pub fn infer_rgb24(
        &mut self,
        rgb: &[u8],
        frame_w: u32,
        frame_h: u32,
        conf_threshold: f32,
        iou_threshold: f32,
    ) -> Result<Vec<RawDetection>, OnnxError> {
        let (nchw, lb) =
            self.scratch
                .process(rgb, frame_w, frame_h, self.input_w, self.input_h)?;
        let input_shape = [1i64, 3, self.input_h as i64, self.input_w as i64];
        self.session.run_f32_into(
            nchw,
            &input_shape,
            &mut self.output_data,
            &mut self.output_shape,
        )?;
        let detections = decode_yolo_output(
            &self.output_data,
            &self.output_shape,
            &self.class_names,
            &lb,
            conf_threshold,
            iou_threshold,
        )?;
        Ok(detections)
    }
}
