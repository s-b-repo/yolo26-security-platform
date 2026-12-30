//! Safe dynamic FFI bindings to the native ONNX Runtime C API (`libonnxruntime.so`).
//!
//! Dynamically loads `libonnxruntime` at runtime via [`libloading`] (no build-time linking
//! required), resolves `OrtGetApiBase()->GetApi(...)`, verifies the versioned C vtable,
//! and wraps every native handle in leak-free RAII guards.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fmt;
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use libloading::Library;
use thiserror::Error;
use tracing::warn;

/// Default library search candidates tried when `ORT_DYLIB_PATH` is not explicitly set.
pub const DEFAULT_ORT_CANDIDATES: &[&str] = &[
    "libonnxruntime.so.1.23",
    "libonnxruntime.so.1.23.2",
    "/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23",
    "/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1.23.2",
    "/usr/lib/aarch64-linux-gnu/libonnxruntime.so.1.23",
    "libonnxruntime.so",
];

/// Minimum ONNX Runtime C API version required (v3 includes `SessionGetModelMetadata`
/// and `ModelMetadataLookupCustomMetadataMap` at slots 111..=118).
pub const MIN_REQUIRED_ORT_API_VERSION: u32 = 3;

/// Maximum ONNX Runtime C API version probed against the vtable layout defined here.
pub const MAX_PROBED_ORT_API_VERSION: u32 = 23;

#[derive(Debug, Error)]
pub enum OrtError {
    #[error("failed to load ONNX Runtime shared library (tried: {attempts})")]
    LibraryLoad { attempts: String },

    #[error("required ONNX Runtime symbol '{0}' not found")]
    SymbolNotFound(String),

    #[error("ONNX Runtime library '{version}' does not expose a compatible OrtApi version")]
    ApiVersionUnavailable { version: String },

    #[error("ONNX Runtime error (code {code}): {message}")]
    Status { code: i32, message: String },

    #[error("ONNX Runtime returned unexpected null pointer for {0}")]
    NullPointer(&'static str),

    #[error("invalid tensor shape or element type: {0}")]
    InvalidTensor(String),

    #[error("invalid string passed to ONNX Runtime FFI: {0}")]
    InvalidString(String),
}

// ─── Opaque ONNX Runtime C Handle Marker Types ───────────────────────────────

#[repr(C)]
pub struct OrtEnv {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtStatus {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtMemoryInfo {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtSession {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtValue {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtRunOptions {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtTypeInfo {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtTensorTypeAndShapeInfo {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtSessionOptions {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtModelMetadata {
    _private: [u8; 0],
}

#[repr(C)]
pub struct OrtAllocator {
    _private: [u8; 0],
}

// ─── C Enum Constants ────────────────────────────────────────────────────────

pub type OrtErrorCode = c_int;
pub type OrtLoggingLevel = c_int;
pub type GraphOptimizationLevel = c_int;
pub type OrtAllocatorType = c_int;
pub type OrtMemType = c_int;
pub type OnnxTensorElementDataType = c_int;

pub const ORT_LOGGING_LEVEL_ERROR: OrtLoggingLevel = 3;
pub const ORT_ENABLE_ALL: GraphOptimizationLevel = 99;
pub const ORT_ARENA_ALLOCATOR: OrtAllocatorType = 1;
pub const ORT_MEM_TYPE_DEFAULT: OrtMemType = 0;

pub const ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED: OnnxTensorElementDataType = 0;
pub const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: OnnxTensorElementDataType = 1;
pub const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16: OnnxTensorElementDataType = 10;

// ─── OrtApiBase & Exact Frozen OrtApi C Vtable (Slots 0..=118) ───────────────

#[repr(C)]
pub struct OrtApiBase {
    pub get_api: unsafe extern "C" fn(version: u32) -> *const OrtApi,
    pub get_version_string: unsafe extern "C" fn() -> *const c_char,
}

type FnOrtGetApiBase = unsafe extern "C" fn() -> *const OrtApiBase;

/// Exact C layout of `struct OrtApi` slots `0..=118` from `onnxruntime_c_api.h`.
///
/// ONNX Runtime guarantees append-only ABI stability for `OrtApi` across API versions 1..=23.
/// Every slot offset used here is statically checked in unit tests against `slot * size_of::<*const c_void>()`.
#[repr(C)]
pub struct OrtApi {
    // 0..=2: Status inspection
    pub create_status: unsafe extern "C" fn(code: OrtErrorCode, msg: *const c_char) -> *mut OrtStatus,
    pub get_error_code: unsafe extern "C" fn(status: *const OrtStatus) -> OrtErrorCode,
    pub get_error_message: unsafe extern "C" fn(status: *const OrtStatus) -> *const c_char,

    // 3..=6: Environment
    pub create_env: unsafe extern "C" fn(
        log_severity_level: OrtLoggingLevel,
        logid: *const c_char,
        out: *mut *mut OrtEnv,
    ) -> *mut OrtStatus,
    pub _slot_004_create_env_with_custom_logger: *const c_void,
    pub _slot_005_enable_telemetry_events: *const c_void,
    pub _slot_006_disable_telemetry_events: *const c_void,

    // 7..=10: Session creation & execution
    pub create_session: unsafe extern "C" fn(
        env: *const OrtEnv,
        model_path: *const c_char,
        options: *const OrtSessionOptions,
        out: *mut *mut OrtSession,
    ) -> *mut OrtStatus,
    pub create_session_from_array: unsafe extern "C" fn(
        env: *const OrtEnv,
        model_data: *const c_void,
        model_data_length: usize,
        options: *const OrtSessionOptions,
        out: *mut *mut OrtSession,
    ) -> *mut OrtStatus,
    pub run: unsafe extern "C" fn(
        session: *mut OrtSession,
        run_options: *const OrtRunOptions,
        input_names: *const *const c_char,
        inputs: *const *const OrtValue,
        input_len: usize,
        output_names: *const *const c_char,
        output_names_len: usize,
        outputs: *mut *mut OrtValue,
    ) -> *mut OrtStatus,
    pub create_session_options:
        unsafe extern "C" fn(options: *mut *mut OrtSessionOptions) -> *mut OrtStatus,

    // 11..=22: Session options
    pub _slot_011_set_optimized_model_file_path: *const c_void,
    pub _slot_012_clone_session_options: *const c_void,
    pub _slot_013_set_session_execution_mode: *const c_void,
    pub _slot_014_enable_profiling: *const c_void,
    pub _slot_015_disable_profiling: *const c_void,
    pub enable_mem_pattern:
        unsafe extern "C" fn(options: *mut OrtSessionOptions) -> *mut OrtStatus,
    pub _slot_017_disable_mem_pattern: *const c_void,
    pub enable_cpu_mem_arena:
        unsafe extern "C" fn(options: *mut OrtSessionOptions) -> *mut OrtStatus,
    pub _slot_019_disable_cpu_mem_arena: *const c_void,
    pub _slot_020_set_session_log_id: *const c_void,
    pub _slot_021_set_session_log_verbosity_level: *const c_void,
    pub _slot_022_set_session_log_severity_level: *const c_void,

    // 23..=25: Graph optimization & threading
    pub set_session_graph_optimization_level: unsafe extern "C" fn(
        options: *mut OrtSessionOptions,
        graph_optimization_level: GraphOptimizationLevel,
    ) -> *mut OrtStatus,
    pub set_intra_op_num_threads: unsafe extern "C" fn(
        options: *mut OrtSessionOptions,
        intra_op_num_threads: c_int,
    ) -> *mut OrtStatus,
    pub set_inter_op_num_threads: unsafe extern "C" fn(
        options: *mut OrtSessionOptions,
        inter_op_num_threads: c_int,
    ) -> *mut OrtStatus,

    // 26..=29: Custom ops (unused here)
    pub _slot_026_create_custom_op_domain: *const c_void,
    pub _slot_027_custom_op_domain_add: *const c_void,
    pub _slot_028_add_custom_op_domain: *const c_void,
    pub _slot_029_register_custom_ops_library: *const c_void,

    // 30..=38: Session I/O inspection
    pub session_get_input_count:
        unsafe extern "C" fn(session: *const OrtSession, out: *mut usize) -> *mut OrtStatus,
    pub session_get_output_count:
        unsafe extern "C" fn(session: *const OrtSession, out: *mut usize) -> *mut OrtStatus,
    pub _slot_032_session_get_overridable_initializer_count: *const c_void,
    pub session_get_input_type_info: unsafe extern "C" fn(
        session: *const OrtSession,
        index: usize,
        type_info: *mut *mut OrtTypeInfo,
    ) -> *mut OrtStatus,
    pub session_get_output_type_info: unsafe extern "C" fn(
        session: *const OrtSession,
        index: usize,
        type_info: *mut *mut OrtTypeInfo,
    ) -> *mut OrtStatus,
    pub _slot_035_session_get_overridable_initializer_type_info: *const c_void,
    pub session_get_input_name: unsafe extern "C" fn(
        session: *const OrtSession,
        index: usize,
        allocator: *mut OrtAllocator,
        value: *mut *mut c_char,
    ) -> *mut OrtStatus,
    pub session_get_output_name: unsafe extern "C" fn(
        session: *const OrtSession,
        index: usize,
        allocator: *mut OrtAllocator,
        value: *mut *mut c_char,
    ) -> *mut OrtStatus,
    pub _slot_038_session_get_overridable_initializer_name: *const c_void,

    // 39..=48: Run options & tensor allocation (unused here)
    pub _slot_039_create_run_options: *const c_void,
    pub _slot_040_run_options_set_log_verbosity: *const c_void,
    pub _slot_041_run_options_set_log_severity: *const c_void,
    pub _slot_042_run_options_set_tag: *const c_void,
    pub _slot_043_run_options_get_log_verbosity: *const c_void,
    pub _slot_044_run_options_get_log_severity: *const c_void,
    pub _slot_045_run_options_get_tag: *const c_void,
    pub _slot_046_run_options_set_terminate: *const c_void,
    pub _slot_047_run_options_unset_terminate: *const c_void,
    pub _slot_048_create_tensor_as_ort_value: *const c_void,

    // 49..=55: Tensor creation & access
    pub create_tensor_with_data_as_ort_value: unsafe extern "C" fn(
        info: *const OrtMemoryInfo,
        p_data: *mut c_void,
        p_data_len: usize,
        shape: *const i64,
        shape_len: usize,
        element_type: OnnxTensorElementDataType,
        out: *mut *mut OrtValue,
    ) -> *mut OrtStatus,
    pub _slot_050_is_tensor: *const c_void,
    pub get_tensor_mutable_data:
        unsafe extern "C" fn(value: *mut OrtValue, out: *mut *mut c_void) -> *mut OrtStatus,
    pub _slot_052_fill_string_tensor: *const c_void,
    pub _slot_053_get_string_tensor_data_length: *const c_void,
    pub _slot_054_get_string_tensor_content: *const c_void,
    pub cast_type_info_to_tensor_info: unsafe extern "C" fn(
        type_info: *const OrtTypeInfo,
        out: *mut *const OrtTensorTypeAndShapeInfo,
    ) -> *mut OrtStatus,

    // 56..=65: Tensor type & shape queries
    pub _slot_056_get_onnx_type_from_type_info: *const c_void,
    pub _slot_057_create_tensor_type_and_shape_info: *const c_void,
    pub _slot_058_set_tensor_element_type: *const c_void,
    pub _slot_059_set_dimensions: *const c_void,
    pub get_tensor_element_type: unsafe extern "C" fn(
        info: *const OrtTensorTypeAndShapeInfo,
        out: *mut OnnxTensorElementDataType,
    ) -> *mut OrtStatus,
    pub get_dimensions_count: unsafe extern "C" fn(
        info: *const OrtTensorTypeAndShapeInfo,
        out: *mut usize,
    ) -> *mut OrtStatus,
    pub get_dimensions: unsafe extern "C" fn(
        info: *const OrtTensorTypeAndShapeInfo,
        dim_values: *mut i64,
        dim_values_length: usize,
    ) -> *mut OrtStatus,
    pub _slot_063_get_symbolic_dimensions: *const c_void,
    pub get_tensor_shape_element_count: unsafe extern "C" fn(
        info: *const OrtTensorTypeAndShapeInfo,
        out: *mut usize,
    ) -> *mut OrtStatus,
    pub get_tensor_type_and_shape: unsafe extern "C" fn(
        value: *const OrtValue,
        out: *mut *mut OrtTensorTypeAndShapeInfo,
    ) -> *mut OrtStatus,

    // 66..=78: Memory info & default allocator
    pub _slot_066_get_type_info: *const c_void,
    pub _slot_067_get_value_type: *const c_void,
    pub _slot_068_create_memory_info: *const c_void,
    pub create_cpu_memory_info: unsafe extern "C" fn(
        alloc_type: OrtAllocatorType,
        mem_type: OrtMemType,
        out: *mut *mut OrtMemoryInfo,
    ) -> *mut OrtStatus,
    pub _slot_070_compare_memory_info: *const c_void,
    pub _slot_071_memory_info_get_name: *const c_void,
    pub _slot_072_memory_info_get_id: *const c_void,
    pub _slot_073_memory_info_get_mem_type: *const c_void,
    pub _slot_074_memory_info_get_type: *const c_void,
    pub _slot_075_allocator_alloc: *const c_void,
    pub allocator_free:
        unsafe extern "C" fn(ort_allocator: *mut OrtAllocator, p: *mut c_void) -> *mut OrtStatus,
    pub _slot_077_allocator_get_info: *const c_void,
    pub get_allocator_with_default_options:
        unsafe extern "C" fn(out: *mut *mut OrtAllocator) -> *mut OrtStatus,

    // 79..=91: Values & kernel helpers (unused here)
    pub _slot_079_add_free_dimension_override: *const c_void,
    pub _slot_080_get_value: *const c_void,
    pub _slot_081_get_value_count: *const c_void,
    pub _slot_082_create_value: *const c_void,
    pub _slot_083_create_opaque_value: *const c_void,
    pub _slot_084_get_opaque_value: *const c_void,
    pub _slot_085_kernel_info_get_attribute_float: *const c_void,
    pub _slot_086_kernel_info_get_attribute_int64: *const c_void,
    pub _slot_087_kernel_info_get_attribute_string: *const c_void,
    pub _slot_088_kernel_context_get_input_count: *const c_void,
    pub _slot_089_kernel_context_get_output_count: *const c_void,
    pub _slot_090_kernel_context_get_input: *const c_void,
    pub _slot_091_kernel_context_get_output: *const c_void,

    // 92..=101: Resource release functions
    pub release_env: unsafe extern "C" fn(input: *mut OrtEnv),
    pub release_status: unsafe extern "C" fn(input: *mut OrtStatus),
    pub release_memory_info: unsafe extern "C" fn(input: *mut OrtMemoryInfo),
    pub release_session: unsafe extern "C" fn(input: *mut OrtSession),
    pub release_value: unsafe extern "C" fn(input: *mut OrtValue),
    pub _slot_097_release_run_options: *const c_void,
    pub release_type_info: unsafe extern "C" fn(input: *mut OrtTypeInfo),
    pub release_tensor_type_and_shape_info:
        unsafe extern "C" fn(input: *mut OrtTensorTypeAndShapeInfo),
    pub release_session_options: unsafe extern "C" fn(input: *mut OrtSessionOptions),
    pub _slot_101_release_custom_op_domain: *const c_void,

    // 102..=110: Non-tensor type info & profiling (unused here)
    pub _slot_102_get_denotation_from_type_info: *const c_void,
    pub _slot_103_cast_type_info_to_map_type_info: *const c_void,
    pub _slot_104_cast_type_info_to_sequence_type_info: *const c_void,
    pub _slot_105_get_map_key_type: *const c_void,
    pub _slot_106_get_map_value_type: *const c_void,
    pub _slot_107_get_sequence_element_type: *const c_void,
    pub _slot_108_release_map_type_info: *const c_void,
    pub _slot_109_release_sequence_type_info: *const c_void,
    pub _slot_110_session_end_profiling: *const c_void,

    // 111..=118: Model metadata inspection (API v2/v3+)
    pub session_get_model_metadata: unsafe extern "C" fn(
        session: *const OrtSession,
        out: *mut *mut OrtModelMetadata,
    ) -> *mut OrtStatus,
    pub _slot_112_model_metadata_get_producer_name: *const c_void,
    pub _slot_113_model_metadata_get_graph_name: *const c_void,
    pub _slot_114_model_metadata_get_domain: *const c_void,
    pub _slot_115_model_metadata_get_description: *const c_void,
    pub model_metadata_lookup_custom_metadata_map: unsafe extern "C" fn(
        model_metadata: *const OrtModelMetadata,
        allocator: *mut OrtAllocator,
        key: *const c_char,
        value: *mut *mut c_char,
    ) -> *mut OrtStatus,
    pub _slot_117_model_metadata_get_version: *const c_void,
    pub release_model_metadata: unsafe extern "C" fn(input: *mut OrtModelMetadata),
}

// ─── Process-Wide Loaded ONNX Runtime Environment ────────────────────────────

/// Loaded ONNX Runtime shared library, resolved [`OrtApi`] vtable, and shared process `OrtEnv`.
///
/// Field ordering guarantees `mem_info` and `env` are released in `Drop` while `_lib` is still
/// mapped in memory.
pub struct OrtRuntime {
    api: *const OrtApi,
    env: *mut OrtEnv,
    mem_info: *mut OrtMemoryInfo,
    allocator: *mut OrtAllocator,
    version: String,
    api_version: u32,
    library_path: String,
    // Must stay last so the shared library is only unloaded after all ORT handles are released.
    _lib: Library,
}

// SAFETY: ONNX Runtime's OrtApi table, OrtEnv, default CPU OrtMemoryInfo, and default
// OrtAllocator are explicitly documented as immutable/thread-safe across threads once created.
unsafe impl Send for OrtRuntime {}
unsafe impl Sync for OrtRuntime {}

impl Drop for OrtRuntime {
    fn drop(&mut self) {
        unsafe {
            let api = &*self.api;
            if !self.mem_info.is_null() {
                (api.release_memory_info)(self.mem_info);
                self.mem_info = ptr::null_mut();
            }
            if !self.env.is_null() {
                (api.release_env)(self.env);
                self.env = ptr::null_mut();
            }
        }
    }
}

fn runtime_cache() -> &'static Mutex<HashMap<String, Arc<OrtRuntime>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<OrtRuntime>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parse_ort_minor_version(version: &str) -> Option<u32> {
    let mut parts = version.split('.');
    let _major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    Some(minor)
}

fn check_status(api: &OrtApi, status: *mut OrtStatus) -> Result<(), OrtError> {
    if status.is_null() {
        return Ok(());
    }
    unsafe {
        let code = (api.get_error_code)(status);
        let msg_ptr = (api.get_error_message)(status);
        let message = if msg_ptr.is_null() {
            "unknown ONNX Runtime error".to_string()
        } else {
            CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
        };
        (api.release_status)(status);
        Err(OrtError::Status { code, message })
    }
}

impl OrtRuntime {
    /// Loads (or retrieves from the process-wide cache) the ONNX Runtime shared library.
    ///
    /// Resolution order:
    /// 1. Explicit `explicit_path` if provided.
    /// 2. `ORT_DYLIB_PATH` environment variable if set and non-empty.
    /// 3. [`DEFAULT_ORT_CANDIDATES`] (`libonnxruntime.so.1.23`, `/usr/lib/x86_64-linux-gnu/...`, etc.).
    pub fn load(explicit_path: Option<&Path>) -> Result<Arc<Self>, OrtError> {
        let env_path = std::env::var("ORT_DYLIB_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let override_path = explicit_path
            .map(Path::to_path_buf)
            .or(env_path);

        let cache_key = match &override_path {
            Some(p) => p.to_string_lossy().into_owned(),
            None => "__default__".to_string(),
        };

        // Hold the process-wide cache lock across `Library::new` and `CreateEnv` so concurrent
        // callers never construct overlapping `OrtEnv` instances or drop a duplicate `OrtEnv`.
        let mut guard = runtime_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.get(&cache_key) {
            return Ok(Arc::clone(existing));
        }

        let candidates: Vec<String> = match &override_path {
            Some(p) => vec![p.to_string_lossy().into_owned()],
            None => DEFAULT_ORT_CANDIDATES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        };

        let mut attempts = Vec::with_capacity(candidates.len());
        let mut loaded: Option<(Library, String)> = None;
        for candidate in &candidates {
            match unsafe { Library::new(candidate) } {
                Ok(lib) => {
                    loaded = Some((lib, candidate.clone()));
                    break;
                }
                Err(err) => {
                    attempts.push(format!("{candidate} ({err})"));
                }
            }
        }

        let Some((lib, library_path)) = loaded else {
            return Err(OrtError::LibraryLoad {
                attempts: attempts.join("; "),
            });
        };

        let runtime = Arc::new(Self::init_from_library(lib, library_path)?);
        guard.insert(cache_key, Arc::clone(&runtime));
        Ok(runtime)
    }

    fn init_from_library(lib: Library, library_path: String) -> Result<Self, OrtError> {
        let (api_ptr, version, api_version) = unsafe {
            let get_api_base: libloading::Symbol<'_, FnOrtGetApiBase> = lib
                .get(b"OrtGetApiBase\0")
                .map_err(|e| OrtError::SymbolNotFound(format!("OrtGetApiBase: {e}")))?;

            let base_ptr = get_api_base();
            if base_ptr.is_null() {
                return Err(OrtError::NullPointer("OrtApiBase"));
            }
            let base = &*base_ptr;

            let ver_ptr = (base.get_version_string)();
            let version = if ver_ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(ver_ptr).to_string_lossy().into_owned()
            };

            let mut probe_versions = Vec::with_capacity(8);
            if let Some(minor) = parse_ort_minor_version(&version) {
                let capped = minor.clamp(MIN_REQUIRED_ORT_API_VERSION, MAX_PROBED_ORT_API_VERSION);
                probe_versions.push(capped);
            }
            for v in [23, 22, 20, 17, 14, 10, 3] {
                if !probe_versions.contains(&v) {
                    probe_versions.push(v);
                }
            }

            let mut resolved = None;
            for v in probe_versions {
                let ptr = (base.get_api)(v);
                if !ptr.is_null() {
                    resolved = Some((ptr, v));
                    break;
                }
            }

            let Some((api_ptr, api_version)) = resolved else {
                return Err(OrtError::ApiVersionUnavailable { version });
            };

            (api_ptr, version, api_version)
        };

        let api = unsafe { &*api_ptr };

        let log_id = CString::new("soc-worker").expect("static string without interior NUL");
        let mut env: *mut OrtEnv = ptr::null_mut();
        check_status(api, unsafe {
            (api.create_env)(ORT_LOGGING_LEVEL_ERROR, log_id.as_ptr(), &mut env)
        })?;
        if env.is_null() {
            return Err(OrtError::NullPointer("OrtEnv"));
        }

        let mut allocator: *mut OrtAllocator = ptr::null_mut();
        if let Err(err) = check_status(api, unsafe {
            (api.get_allocator_with_default_options)(&mut allocator)
        }) {
            unsafe { (api.release_env)(env) };
            return Err(err);
        }
        if allocator.is_null() {
            unsafe { (api.release_env)(env) };
            return Err(OrtError::NullPointer("OrtAllocator"));
        }

        let mut mem_info: *mut OrtMemoryInfo = ptr::null_mut();
        if let Err(err) = check_status(api, unsafe {
            (api.create_cpu_memory_info)(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut mem_info)
        }) {
            unsafe { (api.release_env)(env) };
            return Err(err);
        }
        if mem_info.is_null() {
            unsafe { (api.release_env)(env) };
            return Err(OrtError::NullPointer("OrtMemoryInfo"));
        }

        Ok(Self {
            api: api_ptr,
            env,
            mem_info,
            allocator,
            version,
            api_version,
            library_path,
            _lib: lib,
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn api_version(&self) -> u32 {
        self.api_version
    }

    pub fn library_path(&self) -> &str {
        &self.library_path
    }

    #[inline]
    fn api(&self) -> &OrtApi {
        // SAFETY: `self.api` points to static vtable inside `self._lib`, valid for `&self`.
        unsafe { &*self.api }
    }

    /// Attempts to register an optional hardware execution provider (CUDA or TensorRT) on
    /// `options` by resolving the provider's C factory symbol via `libloading`.
    ///
    /// Never crashes on CPU-only hosts: if the provider symbol is unavailable or initialization
    /// fails, logs a warning and cleanly falls back to CPU execution.
    fn try_append_execution_provider(
        &self,
        options: *mut OrtSessionOptions,
        requested: ExecutionProvider,
    ) -> ActiveExecutionProvider {
        type FnAppendEp = unsafe extern "C" fn(
            options: *mut OrtSessionOptions,
            device_id: c_int,
        ) -> *mut OrtStatus;

        let (symbol_name, symbol_bytes, device_id, provider_label, success_ep) = match requested {
            ExecutionProvider::Cpu => return ActiveExecutionProvider::Cpu,
            ExecutionProvider::Cuda(id) => (
                "OrtSessionOptionsAppendExecutionProvider_CUDA",
                b"OrtSessionOptionsAppendExecutionProvider_CUDA\0".as_slice(),
                id,
                "CUDA",
                ActiveExecutionProvider::Cuda(id),
            ),
            ExecutionProvider::TensorRt(id) => (
                "OrtSessionOptionsAppendExecutionProvider_TensorRT",
                b"OrtSessionOptionsAppendExecutionProvider_TensorRT\0".as_slice(),
                id,
                "TensorRT",
                ActiveExecutionProvider::TensorRt(id),
            ),
        };

        let symbol_res: Result<libloading::Symbol<'_, FnAppendEp>, _> =
            unsafe { self._lib.get(symbol_bytes) };

        match symbol_res {
            Ok(append_ep) => {
                let status = unsafe { append_ep(options, device_id as c_int) };
                match check_status(self.api(), status) {
                    Ok(()) => success_ep,
                    Err(err) => {
                        warn!(
                            provider = provider_label,
                            device_id,
                            error = %err,
                            "optional ONNX Runtime execution provider failed to initialize; falling back to CPU"
                        );
                        ActiveExecutionProvider::Cpu
                    }
                }
            }
            Err(err) => {
                warn!(
                    provider = provider_label,
                    device_id,
                    symbol = symbol_name,
                    library = %self.library_path,
                    error = %err,
                    "optional ONNX Runtime execution provider symbol unavailable on this host; falling back to CPU"
                );
                ActiveExecutionProvider::Cpu
            }
        }
    }
}

// ─── Execution Provider & Session Options Configuration ──────────────────────

/// Requested inference execution provider parsed from `SOC_DEVICE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionProvider {
    #[default]
    Cpu,
    Cuda(i32),
    TensorRt(i32),
}

impl ExecutionProvider {
    /// Parses `cpu`, `cuda`, `cuda:<id>`, `tensorrt`, or `tensorrt:<id>` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("SOC_DEVICE must be cpu, cuda[:id], or tensorrt[:id]".into());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "cpu" {
            return Ok(Self::Cpu);
        }
        if lower == "cuda" {
            return Ok(Self::Cuda(0));
        }
        if let Some(id_str) = lower.strip_prefix("cuda:") {
            let id = parse_device_id(id_str, "cuda")?;
            return Ok(Self::Cuda(id));
        }
        if lower == "tensorrt" {
            return Ok(Self::TensorRt(0));
        }
        if let Some(id_str) = lower.strip_prefix("tensorrt:") {
            let id = parse_device_id(id_str, "tensorrt")?;
            return Ok(Self::TensorRt(id));
        }
        Err(format!(
            "unsupported SOC_DEVICE '{trimmed}' (expected cpu, cuda, cuda:<id>, tensorrt, or tensorrt:<id>)"
        ))
    }
}

fn parse_device_id(raw: &str, provider: &str) -> Result<i32, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid {provider} device id '{raw}' (expected integer 0..=63)"
        ));
    }
    let id: i32 = raw
        .parse()
        .map_err(|_| format!("invalid {provider} device id '{raw}' (expected integer 0..=63)"))?;
    if !(0..=63).contains(&id) {
        return Err(format!(
            "{provider} device id {id} out of range (expected 0..=63)"
        ));
    }
    Ok(id)
}

impl fmt::Display for ExecutionProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu => write!(f, "cpu"),
            Self::Cuda(id) => write!(f, "cuda:{id}"),
            Self::TensorRt(id) => write!(f, "tensorrt:{id}"),
        }
    }
}

/// Execution provider actually active for an [`OrtSessionHandle`] after host probing/fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveExecutionProvider {
    Cpu,
    Cuda(i32),
    TensorRt(i32),
}

impl fmt::Display for ActiveExecutionProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu => write!(f, "cpu"),
            Self::Cuda(id) => write!(f, "cuda:{id}"),
            Self::TensorRt(id) => write!(f, "tensorrt:{id}"),
        }
    }
}

/// Session threading, execution provider, and I/O binding configuration for [`OrtSessionHandle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrtSessionConfig {
    pub intra_op_threads: i32,
    pub inter_op_threads: i32,
    pub execution_provider: ExecutionProvider,
    pub io_binding: bool,
}

impl Default for OrtSessionConfig {
    fn default() -> Self {
        Self {
            intra_op_threads: 1,
            inter_op_threads: 1,
            execution_provider: ExecutionProvider::Cpu,
            io_binding: false,
        }
    }
}

// ─── RAII Guards for Native ORT Handles ──────────────────────────────────────

struct SessionOptionsGuard<'a> {
    api: &'a OrtApi,
    ptr: *mut OrtSessionOptions,
}

impl Drop for SessionOptionsGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_session_options)(self.ptr) };
        }
    }
}

struct TypeInfoGuard<'a> {
    api: &'a OrtApi,
    ptr: *mut OrtTypeInfo,
}

impl Drop for TypeInfoGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_type_info)(self.ptr) };
        }
    }
}

struct TensorInfoGuard<'a> {
    api: &'a OrtApi,
    ptr: *mut OrtTensorTypeAndShapeInfo,
}

impl Drop for TensorInfoGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_tensor_type_and_shape_info)(self.ptr) };
        }
    }
}

struct MetadataGuard<'a> {
    api: &'a OrtApi,
    ptr: *mut OrtModelMetadata,
}

impl Drop for MetadataGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_model_metadata)(self.ptr) };
        }
    }
}

struct ValueGuard<'a> {
    api: &'a OrtApi,
    ptr: *mut OrtValue,
}

impl Drop for ValueGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.release_value)(self.ptr) };
        }
    }
}

struct AllocPtrGuard<'a> {
    api: &'a OrtApi,
    allocator: *mut OrtAllocator,
    ptr: *mut c_void,
}

impl Drop for AllocPtrGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let status = unsafe { (self.api.allocator_free)(self.allocator, self.ptr) };
            if !status.is_null() {
                unsafe { (self.api.release_status)(status) };
            }
        }
    }
}

// ─── Tensor Metadata & Output DTOs ───────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorDescriptor {
    pub name: String,
    pub element_type: OnnxTensorElementDataType,
    pub dims: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct TensorOutput {
    pub name: String,
    pub shape: Vec<i64>,
    pub data: Vec<f32>,
}

// ─── Owned Native ONNX Runtime Session ───────────────────────────────────────

/// Owned native `OrtSession` handle backed by a process-wide [`OrtRuntime`].
pub struct OrtSessionHandle {
    session: *mut OrtSession,
    inputs: Vec<TensorDescriptor>,
    outputs: Vec<TensorDescriptor>,
    input_name_c: Option<CString>,
    output_name_c: Option<CString>,
    static_output_elems: Option<usize>,
    active_provider: ActiveExecutionProvider,
    intra_op_threads: i32,
    inter_op_threads: i32,
    io_binding: bool,
    // Keep runtime Arc last so `session` is always released before `OrtRuntime` can drop.
    runtime: Arc<OrtRuntime>,
}

// SAFETY: `OrtSessionHandle` exclusively owns its `OrtSession` pointer and holds an `Arc<OrtRuntime>`.
// Inference (`run_f32`/`run_f32_into`) requires `&mut self`, ensuring single-owner access per camera worker thread.
unsafe impl Send for OrtSessionHandle {}

impl Drop for OrtSessionHandle {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe {
                (self.runtime.api().release_session)(self.session);
            }
            self.session = ptr::null_mut();
        }
    }
}

impl OrtSessionHandle {
    /// Loads a native ONNX Runtime session from a local `.onnx` file using CPU default options.
    pub fn from_file(
        runtime: Arc<OrtRuntime>,
        model_path: &Path,
        intra_op_threads: i32,
    ) -> Result<Self, OrtError> {
        Self::from_file_with_config(
            runtime,
            model_path,
            OrtSessionConfig {
                intra_op_threads,
                ..OrtSessionConfig::default()
            },
        )
    }

    /// Loads a native ONNX Runtime session from a local `.onnx` file with explicit threading,
    /// execution provider, and I/O binding options.
    pub fn from_file_with_config(
        runtime: Arc<OrtRuntime>,
        model_path: &Path,
        config: OrtSessionConfig,
    ) -> Result<Self, OrtError> {
        let path_str = model_path.to_str().ok_or_else(|| {
            OrtError::InvalidString("model path contains non-UTF-8 characters".into())
        })?;
        let c_path = CString::new(path_str)
            .map_err(|_| OrtError::InvalidString("model path contains NUL byte".into()))?;

        let api = runtime.api();
        let (opts, active_provider) = Self::build_session_options(&runtime, config)?;

        let mut session: *mut OrtSession = ptr::null_mut();
        check_status(api, unsafe {
            (api.create_session)(runtime.env, c_path.as_ptr(), opts.ptr, &mut session)
        })?;
        drop(opts);
        if session.is_null() {
            return Err(OrtError::NullPointer("OrtSession"));
        }

        Self::finalize_session(runtime, session, config, active_provider)
    }

    /// Loads a native ONNX Runtime session directly from an in-memory `.onnx` protobuf byte slice.
    pub fn from_memory(
        runtime: Arc<OrtRuntime>,
        model_bytes: &[u8],
        intra_op_threads: i32,
    ) -> Result<Self, OrtError> {
        Self::from_memory_with_config(
            runtime,
            model_bytes,
            OrtSessionConfig {
                intra_op_threads,
                ..OrtSessionConfig::default()
            },
        )
    }

    /// Loads a native ONNX Runtime session from an in-memory `.onnx` protobuf byte slice with
    /// explicit threading, execution provider, and I/O binding options.
    pub fn from_memory_with_config(
        runtime: Arc<OrtRuntime>,
        model_bytes: &[u8],
        config: OrtSessionConfig,
    ) -> Result<Self, OrtError> {
        if model_bytes.is_empty() {
            return Err(OrtError::InvalidTensor("model bytes must not be empty".into()));
        }

        let api = runtime.api();
        let (opts, active_provider) = Self::build_session_options(&runtime, config)?;

        let mut session: *mut OrtSession = ptr::null_mut();
        check_status(api, unsafe {
            (api.create_session_from_array)(
                runtime.env,
                model_bytes.as_ptr().cast::<c_void>(),
                model_bytes.len(),
                opts.ptr,
                &mut session,
            )
        })?;
        drop(opts);
        if session.is_null() {
            return Err(OrtError::NullPointer("OrtSession"));
        }

        Self::finalize_session(runtime, session, config, active_provider)
    }

    fn build_session_options<'a>(
        runtime: &'a OrtRuntime,
        config: OrtSessionConfig,
    ) -> Result<(SessionOptionsGuard<'a>, ActiveExecutionProvider), OrtError> {
        let api = runtime.api();
        let mut opts_ptr: *mut OrtSessionOptions = ptr::null_mut();
        check_status(api, unsafe { (api.create_session_options)(&mut opts_ptr) })?;
        if opts_ptr.is_null() {
            return Err(OrtError::NullPointer("OrtSessionOptions"));
        }
        let guard = SessionOptionsGuard { api, ptr: opts_ptr };

        let intra_threads = config.intra_op_threads.clamp(1, 64);
        let inter_threads = config.inter_op_threads.clamp(1, 16);
        check_status(api, unsafe {
            (api.set_intra_op_num_threads)(guard.ptr, intra_threads as c_int)
        })?;
        check_status(api, unsafe {
            (api.set_inter_op_num_threads)(guard.ptr, inter_threads as c_int)
        })?;
        check_status(api, unsafe {
            (api.set_session_graph_optimization_level)(guard.ptr, ORT_ENABLE_ALL)
        })?;
        check_status(api, unsafe { (api.enable_mem_pattern)(guard.ptr) })?;
        check_status(api, unsafe { (api.enable_cpu_mem_arena)(guard.ptr) })?;

        let active_provider =
            runtime.try_append_execution_provider(guard.ptr, config.execution_provider);

        Ok((guard, active_provider))
    }

    fn finalize_session(
        runtime: Arc<OrtRuntime>,
        session: *mut OrtSession,
        config: OrtSessionConfig,
        active_provider: ActiveExecutionProvider,
    ) -> Result<Self, OrtError> {
        let mut handle = Self {
            session,
            inputs: Vec::new(),
            outputs: Vec::new(),
            input_name_c: None,
            output_name_c: None,
            static_output_elems: None,
            active_provider,
            intra_op_threads: config.intra_op_threads.clamp(1, 64),
            inter_op_threads: config.inter_op_threads.clamp(1, 16),
            io_binding: config.io_binding,
            runtime,
        };
        handle.inputs = handle.inspect_tensors(true)?;
        handle.outputs = handle.inspect_tensors(false)?;

        if let Some(in_desc) = handle.inputs.first() {
            handle.input_name_c = Some(
                CString::new(in_desc.name.as_str())
                    .map_err(|_| OrtError::InvalidString("input name contains NUL".into()))?,
            );
        }
        if let Some(out_desc) = handle.outputs.first() {
            handle.output_name_c = Some(
                CString::new(out_desc.name.as_str())
                    .map_err(|_| OrtError::InvalidString("output name contains NUL".into()))?,
            );
            if out_desc.element_type == ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT
                && !out_desc.dims.is_empty()
                && out_desc.dims.iter().all(|&d| d > 0)
            {
                handle.static_output_elems = out_desc
                    .dims
                    .iter()
                    .try_fold(1usize, |acc, &d| acc.checked_mul(d as usize));
            }
        }

        Ok(handle)
    }

    fn inspect_tensors(&self, is_input: bool) -> Result<Vec<TensorDescriptor>, OrtError> {
        let api = self.runtime.api();
        let mut count: usize = 0;
        check_status(api, unsafe {
            if is_input {
                (api.session_get_input_count)(self.session, &mut count)
            } else {
                (api.session_get_output_count)(self.session, &mut count)
            }
        })?;

        let mut descriptors = Vec::with_capacity(count);
        for index in 0..count {
            let mut raw_name: *mut c_char = ptr::null_mut();
            check_status(api, unsafe {
                if is_input {
                    (api.session_get_input_name)(
                        self.session,
                        index,
                        self.runtime.allocator,
                        &mut raw_name,
                    )
                } else {
                    (api.session_get_output_name)(
                        self.session,
                        index,
                        self.runtime.allocator,
                        &mut raw_name,
                    )
                }
            })?;
            if raw_name.is_null() {
                return Err(OrtError::NullPointer("tensor name"));
            }
            let _name_guard = AllocPtrGuard {
                api,
                allocator: self.runtime.allocator,
                ptr: raw_name.cast::<c_void>(),
            };
            let name = unsafe { CStr::from_ptr(raw_name) }
                .to_string_lossy()
                .into_owned();

            let mut type_info_ptr: *mut OrtTypeInfo = ptr::null_mut();
            check_status(api, unsafe {
                if is_input {
                    (api.session_get_input_type_info)(self.session, index, &mut type_info_ptr)
                } else {
                    (api.session_get_output_type_info)(self.session, index, &mut type_info_ptr)
                }
            })?;
            if type_info_ptr.is_null() {
                return Err(OrtError::NullPointer("OrtTypeInfo"));
            }
            let type_info_guard = TypeInfoGuard {
                api,
                ptr: type_info_ptr,
            };

            let mut tensor_info_ptr: *const OrtTensorTypeAndShapeInfo = ptr::null();
            check_status(api, unsafe {
                (api.cast_type_info_to_tensor_info)(type_info_guard.ptr, &mut tensor_info_ptr)
            })?;

            let (element_type, dims) = if tensor_info_ptr.is_null() {
                (ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED, Vec::new())
            } else {
                let mut elem_ty: OnnxTensorElementDataType =
                    ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
                check_status(api, unsafe {
                    (api.get_tensor_element_type)(tensor_info_ptr, &mut elem_ty)
                })?;

                let mut dim_count: usize = 0;
                check_status(api, unsafe {
                    (api.get_dimensions_count)(tensor_info_ptr, &mut dim_count)
                })?;

                let mut dims = vec![0i64; dim_count];
                if dim_count > 0 {
                    check_status(api, unsafe {
                        (api.get_dimensions)(tensor_info_ptr, dims.as_mut_ptr(), dim_count)
                    })?;
                }
                (elem_ty, dims)
            };

            descriptors.push(TensorDescriptor {
                name,
                element_type,
                dims,
            });
        }

        Ok(descriptors)
    }

    pub fn inputs(&self) -> &[TensorDescriptor] {
        &self.inputs
    }

    pub fn outputs(&self) -> &[TensorDescriptor] {
        &self.outputs
    }

    pub fn runtime(&self) -> &OrtRuntime {
        &self.runtime
    }

    pub fn active_provider(&self) -> ActiveExecutionProvider {
        self.active_provider
    }

    pub fn intra_op_threads(&self) -> i32 {
        self.intra_op_threads
    }

    pub fn inter_op_threads(&self) -> i32 {
        self.inter_op_threads
    }

    pub fn io_binding_enabled(&self) -> bool {
        self.io_binding
    }

    /// Reads an entry from the ONNX model's custom metadata map (`metadata_props`),
    /// returning `Ok(None)` if the key is not present.
    pub fn custom_metadata(&self, key: &str) -> Result<Option<String>, OrtError> {
        let c_key = CString::new(key)
            .map_err(|_| OrtError::InvalidString("metadata key contains NUL byte".into()))?;
        let api = self.runtime.api();

        let mut meta_ptr: *mut OrtModelMetadata = ptr::null_mut();
        check_status(api, unsafe {
            (api.session_get_model_metadata)(self.session, &mut meta_ptr)
        })?;
        if meta_ptr.is_null() {
            return Err(OrtError::NullPointer("OrtModelMetadata"));
        }
        let meta_guard = MetadataGuard { api, ptr: meta_ptr };

        let mut val_ptr: *mut c_char = ptr::null_mut();
        check_status(api, unsafe {
            (api.model_metadata_lookup_custom_metadata_map)(
                meta_guard.ptr,
                self.runtime.allocator,
                c_key.as_ptr(),
                &mut val_ptr,
            )
        })?;
        if val_ptr.is_null() {
            return Ok(None);
        }

        let _val_guard = AllocPtrGuard {
            api,
            allocator: self.runtime.allocator,
            ptr: val_ptr.cast::<c_void>(),
        };
        let value = unsafe { CStr::from_ptr(val_ptr) }
            .to_string_lossy()
            .into_owned();
        Ok(Some(value))
    }

    /// Executes real ONNX Runtime inference on input tensor 0 (float32), writing output tensor 0
    /// into caller-provided reusable `out_data` and `out_shape` buffers without copying `input_data`.
    ///
    /// When `SOC_IO_BINDING` is enabled and output 0 has static `FLOAT` dimensions, ONNX Runtime
    /// writes directly into `out_data` via a pre-allocated output `OrtValue` (zero output copy).
    pub fn run_f32_into(
        &mut self,
        input_data: &[f32],
        input_shape: &[i64],
        out_data: &mut Vec<f32>,
        out_shape: &mut Vec<i64>,
    ) -> Result<(), OrtError> {
        let c_in_name = self
            .input_name_c
            .as_ref()
            .ok_or_else(|| OrtError::InvalidTensor("model declares zero inputs".into()))?;
        let c_out_name = self
            .output_name_c
            .as_ref()
            .ok_or_else(|| OrtError::InvalidTensor("model declares zero outputs".into()))?;
        let output_desc = self
            .outputs
            .first()
            .ok_or_else(|| OrtError::InvalidTensor("model declares zero outputs".into()))?;

        let expected_elems: usize = input_shape.iter().try_fold(1usize, |acc, &d| {
            if d <= 0 {
                return Err(OrtError::InvalidTensor(format!(
                    "runtime input shape must have positive dimensions, got {input_shape:?}"
                )));
            }
            acc.checked_mul(d as usize).ok_or_else(|| {
                OrtError::InvalidTensor("input tensor element count overflow".into())
            })
        })?;

        if input_data.len() != expected_elems {
            return Err(OrtError::InvalidTensor(format!(
                "input buffer length {} does not match shape {:?} ({} elements)",
                input_data.len(),
                input_shape,
                expected_elems
            )));
        }

        let api = self.runtime.api();

        // Zero-copy view over the caller's pre-allocated NCHW f32 slice.
        let mut in_val: *mut OrtValue = ptr::null_mut();
        check_status(api, unsafe {
            (api.create_tensor_with_data_as_ort_value)(
                self.runtime.mem_info,
                input_data.as_ptr() as *mut c_void,
                std::mem::size_of_val(input_data),
                input_shape.as_ptr(),
                input_shape.len(),
                ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                &mut in_val,
            )
        })?;
        if in_val.is_null() {
            return Err(OrtError::NullPointer("input OrtValue"));
        }
        let in_guard = ValueGuard { api, ptr: in_val };

        let in_names = [c_in_name.as_ptr()];
        let out_names = [c_out_name.as_ptr()];
        let in_vals = [in_guard.ptr as *const OrtValue];

        // Optional pre-allocated zero-copy output binding for static FLOAT output tensors.
        let prealloc_out = if self.io_binding {
            if let Some(out_elems) = self.static_output_elems {
                out_data.resize(out_elems, 0.0);
                let mut pre_val: *mut OrtValue = ptr::null_mut();
                check_status(api, unsafe {
                    (api.create_tensor_with_data_as_ort_value)(
                        self.runtime.mem_info,
                        out_data.as_mut_ptr().cast::<c_void>(),
                        std::mem::size_of_val(out_data.as_slice()),
                        output_desc.dims.as_ptr(),
                        output_desc.dims.len(),
                        ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                        &mut pre_val,
                    )
                })?;
                if pre_val.is_null() {
                    return Err(OrtError::NullPointer("pre-allocated output OrtValue"));
                }
                Some(ValueGuard { api, ptr: pre_val })
            } else {
                None
            }
        } else {
            None
        };

        let prealloc_ptr = prealloc_out
            .as_ref()
            .map_or(ptr::null_mut(), |g| g.ptr);
        let mut out_vals: [*mut OrtValue; 1] = [prealloc_ptr];

        check_status(api, unsafe {
            (api.run)(
                self.session,
                ptr::null(),
                in_names.as_ptr(),
                in_vals.as_ptr(),
                1,
                out_names.as_ptr(),
                1,
                out_vals.as_mut_ptr(),
            )
        })?;
        if out_vals[0].is_null() {
            return Err(OrtError::NullPointer("output OrtValue"));
        }

        // Fast zero-copy path: ORT wrote directly into `out_data` via our pre-allocated OrtValue.
        if !prealloc_ptr.is_null() && out_vals[0] == prealloc_ptr {
            drop(prealloc_out);
            out_shape.clear();
            out_shape.extend_from_slice(&output_desc.dims);
            return Ok(());
        }
        // Always release the pre-allocated wrapper before `out_data` can be mutated/reallocated.
        drop(prealloc_out);

        // ORT allocated the output tensor; wrap it in an RAII guard and copy into reusable buffers.
        let out_guard = ValueGuard {
            api,
            ptr: out_vals[0],
        };

        let mut out_ti_ptr: *mut OrtTensorTypeAndShapeInfo = ptr::null_mut();
        check_status(api, unsafe {
            (api.get_tensor_type_and_shape)(out_guard.ptr, &mut out_ti_ptr)
        })?;
        if out_ti_ptr.is_null() {
            return Err(OrtError::NullPointer("output OrtTensorTypeAndShapeInfo"));
        }
        let out_ti_guard = TensorInfoGuard {
            api,
            ptr: out_ti_ptr,
        };

        let mut elem_type: OnnxTensorElementDataType = ONNX_TENSOR_ELEMENT_DATA_TYPE_UNDEFINED;
        check_status(api, unsafe {
            (api.get_tensor_element_type)(out_ti_guard.ptr, &mut elem_type)
        })?;

        let mut ndim: usize = 0;
        check_status(api, unsafe {
            (api.get_dimensions_count)(out_ti_guard.ptr, &mut ndim)
        })?;
        out_shape.resize(ndim, 0);
        if ndim > 0 {
            check_status(api, unsafe {
                (api.get_dimensions)(out_ti_guard.ptr, out_shape.as_mut_ptr(), ndim)
            })?;
        }

        let mut elem_count: usize = 0;
        check_status(api, unsafe {
            (api.get_tensor_shape_element_count)(out_ti_guard.ptr, &mut elem_count)
        })?;

        let mut raw_data: *mut c_void = ptr::null_mut();
        check_status(api, unsafe {
            (api.get_tensor_mutable_data)(out_guard.ptr, &mut raw_data)
        })?;

        out_data.clear();
        if elem_count > 0 {
            if raw_data.is_null() {
                return Err(OrtError::NullPointer("output tensor data"));
            }
            match elem_type {
                ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT => {
                    let slice =
                        unsafe { std::slice::from_raw_parts(raw_data.cast::<f32>(), elem_count) };
                    out_data.extend_from_slice(slice);
                }
                ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT16 => {
                    let slice =
                        unsafe { std::slice::from_raw_parts(raw_data.cast::<u16>(), elem_count) };
                    out_data.reserve(elem_count);
                    out_data.extend(slice.iter().copied().map(f16_bits_to_f32));
                }
                other => {
                    return Err(OrtError::InvalidTensor(format!(
                        "unsupported output tensor element type {other} (expected FLOAT or FLOAT16)"
                    )));
                }
            }
        }

        Ok(())
    }

    /// Executes real ONNX Runtime inference on input tensor 0 (float32) and returns output tensor 0.
    pub fn run_f32(
        &mut self,
        input_data: &[f32],
        input_shape: &[i64],
    ) -> Result<TensorOutput, OrtError> {
        let mut data = Vec::new();
        let mut shape = Vec::new();
        self.run_f32_into(input_data, input_shape, &mut data, &mut shape)?;
        let name = self
            .outputs
            .first()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        Ok(TensorOutput { name, shape, data })
    }
}

/// Converts an IEEE-754 binary16 (FP16) bit pattern to `f32`.
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let frac = (bits & 0x03ff) as u32;

    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal half-precision value
            let mut m = frac;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            let mantissa = (m & 0x03ff) << 13;
            let biased_exp = ((e + 127) as u32) << 23;
            sign | biased_exp | mantissa
        }
    } else if exp == 31 {
        // Inf or NaN
        sign | (0xff << 23) | (frac << 13)
    } else {
        let biased_exp = (exp + (127 - 15)) << 23;
        sign | biased_exp | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn ort_api_vtable_slot_offsets_match_c_abi() {
        let p = size_of::<*const c_void>();
        assert_eq!(offset_of!(OrtApi, create_status), 0);
        assert_eq!(offset_of!(OrtApi, get_error_code), p);
        assert_eq!(offset_of!(OrtApi, get_error_message), 2 * p);
        assert_eq!(offset_of!(OrtApi, create_env), 3 * p);
        assert_eq!(offset_of!(OrtApi, create_session), 7 * p);
        assert_eq!(offset_of!(OrtApi, create_session_from_array), 8 * p);
        assert_eq!(offset_of!(OrtApi, run), 9 * p);
        assert_eq!(offset_of!(OrtApi, create_session_options), 10 * p);
        assert_eq!(offset_of!(OrtApi, enable_mem_pattern), 16 * p);
        assert_eq!(offset_of!(OrtApi, enable_cpu_mem_arena), 18 * p);
        assert_eq!(offset_of!(OrtApi, set_session_graph_optimization_level), 23 * p);
        assert_eq!(offset_of!(OrtApi, set_intra_op_num_threads), 24 * p);
        assert_eq!(offset_of!(OrtApi, set_inter_op_num_threads), 25 * p);
        assert_eq!(offset_of!(OrtApi, session_get_input_count), 30 * p);
        assert_eq!(offset_of!(OrtApi, session_get_output_count), 31 * p);
        assert_eq!(offset_of!(OrtApi, session_get_input_type_info), 33 * p);
        assert_eq!(offset_of!(OrtApi, session_get_output_type_info), 34 * p);
        assert_eq!(offset_of!(OrtApi, session_get_input_name), 36 * p);
        assert_eq!(offset_of!(OrtApi, session_get_output_name), 37 * p);
        assert_eq!(offset_of!(OrtApi, create_tensor_with_data_as_ort_value), 49 * p);
        assert_eq!(offset_of!(OrtApi, get_tensor_mutable_data), 51 * p);
        assert_eq!(offset_of!(OrtApi, cast_type_info_to_tensor_info), 55 * p);
        assert_eq!(offset_of!(OrtApi, get_tensor_element_type), 60 * p);
        assert_eq!(offset_of!(OrtApi, get_dimensions_count), 61 * p);
        assert_eq!(offset_of!(OrtApi, get_dimensions), 62 * p);
        assert_eq!(offset_of!(OrtApi, get_tensor_shape_element_count), 64 * p);
        assert_eq!(offset_of!(OrtApi, get_tensor_type_and_shape), 65 * p);
        assert_eq!(offset_of!(OrtApi, create_cpu_memory_info), 69 * p);
        assert_eq!(offset_of!(OrtApi, allocator_free), 76 * p);
        assert_eq!(offset_of!(OrtApi, get_allocator_with_default_options), 78 * p);
        assert_eq!(offset_of!(OrtApi, release_env), 92 * p);
        assert_eq!(offset_of!(OrtApi, release_status), 93 * p);
        assert_eq!(offset_of!(OrtApi, release_memory_info), 94 * p);
        assert_eq!(offset_of!(OrtApi, release_session), 95 * p);
        assert_eq!(offset_of!(OrtApi, release_value), 96 * p);
        assert_eq!(offset_of!(OrtApi, release_type_info), 98 * p);
        assert_eq!(offset_of!(OrtApi, release_tensor_type_and_shape_info), 99 * p);
        assert_eq!(offset_of!(OrtApi, release_session_options), 100 * p);
        assert_eq!(offset_of!(OrtApi, session_get_model_metadata), 111 * p);
        assert_eq!(offset_of!(OrtApi, model_metadata_lookup_custom_metadata_map), 116 * p);
        assert_eq!(offset_of!(OrtApi, release_model_metadata), 118 * p);
    }

    #[test]
    fn f16_conversion_matches_ieee754() {
        assert_eq!(f16_bits_to_f32(0x0000), 0.0);
        assert_eq!(f16_bits_to_f32(0x3c00), 1.0);
        assert_eq!(f16_bits_to_f32(0xbc00), -1.0);
        assert!((f16_bits_to_f32(0x3800) - 0.5).abs() < 1e-6);
        assert!((f16_bits_to_f32(0x4200) - 3.0).abs() < 1e-6);
    }
}
