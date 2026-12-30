//! Real RTSP + native ONNX Runtime YOLO26 + ByteTrack multi-object tracking worker library
//! for the YOLO26 Security Platform.
//!
//! Contains ZERO simulation/demo code and ZERO synthetic detections.

pub mod capture;
pub mod client;
pub mod config;
pub mod onnx;
pub mod ort_ffi;
pub mod tracker;
pub mod worker;
pub mod yolo;
