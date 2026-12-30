//! Real YOLO26 image preprocessing (RGB24 letterbox -> NCHW f32) and output tensor decoding.
//!
//! Supports BOTH:
//! - Ultralytics YOLO26 end-to-end NMS-free outputs: `[1, N, 6]` (`x1, y1, x2, y2, score, class_id`)
//! - Classic YOLO transposed outputs: `[1, 4+C, N]` (`cx, cy, w, h, class_probs...`) + class-aware IoU NMS.

use std::collections::BTreeMap;

use ndarray::ArrayView2;
use soc_core::{clamp_pixel_bbox_to_normalized, map_class_name, BBox, ObjectType};
use thiserror::Error;

/// Ultralytics standard letterbox fill value (`114 / 255.0`).
pub const LETTERBOX_PAD_VALUE: f32 = 114.0 / 255.0;

/// Default IoU threshold for class-aware NMS on `[1, 4+C, N]` outputs.
pub const DEFAULT_NMS_IOU_THRESHOLD: f32 = 0.45;

const INV_255: f32 = 1.0 / 255.0;

#[derive(Debug, Error)]
pub enum YoloError {
    #[error("invalid frame dimensions {width}x{height}")]
    InvalidFrameDimensions { width: u32, height: u32 },

    #[error("invalid model input dimensions {width}x{height}")]
    InvalidInputDimensions { width: usize, height: usize },

    #[error("RGB24 buffer length {actual} does not match expected {expected} ({width}x{height}x3)")]
    InvalidRgbBufferLength {
        actual: usize,
        expected: usize,
        width: u32,
        height: u32,
    },

    #[error("unsupported YOLO output tensor shape {shape:?} (data len {data_len})")]
    UnsupportedOutputShape { shape: Vec<i64>, data_len: usize },
}

/// Exact geometric parameters used to map between original frame pixels and letterboxed model input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LetterboxParams {
    pub frame_w: u32,
    pub frame_h: u32,
    pub input_w: usize,
    pub input_h: usize,
    pub new_w: usize,
    pub new_h: usize,
    pub pad_left: usize,
    pub pad_top: usize,
    pub scale_x: f32,
    pub scale_y: f32,
}

/// Single decoded YOLO detection mapped into canonical SOC object space and normalized `[0, 1]` bbox.
#[derive(Debug, Clone, PartialEq)]
pub struct RawDetection {
    pub class_id: usize,
    pub class_name: String,
    pub object_type: ObjectType,
    pub confidence: f64,
    pub bbox: BBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResampleKey {
    src_w: u32,
    src_h: u32,
    dst_w: usize,
    dst_h: usize,
}

/// Precomputed 2-tap bilinear sampling entry (pixel/row indices and float weights).
#[derive(Debug, Clone, Copy)]
struct BilinearTap {
    idx0: usize,
    idx1: usize,
    w0: f32,
    w1: f32,
}

/// Reusable letterbox preprocessing workspace holding a pre-allocated NCHW `f32` buffer
/// and cached bilinear lookup tables (`x_lut`, `y_lut`) keyed by `(src_w, src_h, dst_w, dst_h)`.
///
/// Reusing one [`LetterboxScratch`] across frames eliminates per-frame multi-megabyte heap
/// allocations, redundant border fills, and per-pixel division/floor resampling calculations.
#[derive(Debug, Default)]
pub struct LetterboxScratch {
    buffer: Vec<f32>,
    cached_key: Option<ResampleKey>,
    cached_params: Option<LetterboxParams>,
    x_lut: Vec<BilinearTap>,
    y_lut: Vec<BilinearTap>,
}

impl LetterboxScratch {
    /// Creates an empty reusable scratch workspace.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scratch workspace with pre-allocated NCHW buffer capacity for `(dst_w, dst_h)`.
    pub fn with_capacity(dst_w: usize, dst_h: usize) -> Self {
        let cap = dst_w
            .checked_mul(dst_h)
            .and_then(|n| n.checked_mul(3))
            .unwrap_or(0);
        Self {
            buffer: Vec::with_capacity(cap),
            cached_key: None,
            cached_params: None,
            x_lut: Vec::with_capacity(dst_w),
            y_lut: Vec::with_capacity(dst_h),
        }
    }

    /// Returns the allocated capacity (in `f32` elements) of the internal NCHW buffer.
    pub fn buffer_capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Returns the stable heap pointer of the internal NCHW buffer.
    pub fn buffer_ptr(&self) -> *const f32 {
        self.buffer.as_ptr()
    }

    /// Returns the most recently populated NCHW tensor buffer slice.
    pub fn buffer(&self) -> &[f32] {
        &self.buffer
    }

    /// Returns `(x_lut.len(), y_lut.len())` for diagnostic/test inspection of cached bilinear LUTs.
    pub fn cached_lut_lens(&self) -> (usize, usize) {
        (self.x_lut.len(), self.y_lut.len())
    }

    /// Consumes the scratch workspace and returns the owned NCHW `Vec<f32>` buffer without cloning.
    pub fn into_buffer(self) -> Vec<f32> {
        self.buffer
    }

    fn ensure_layout(
        &mut self,
        frame_w: u32,
        frame_h: u32,
        input_w: usize,
        input_h: usize,
    ) -> Result<LetterboxParams, YoloError> {
        let key = ResampleKey {
            src_w: frame_w,
            src_h: frame_h,
            dst_w: input_w,
            dst_h: input_h,
        };
        if self.cached_key == Some(key) {
            if let Some(params) = self.cached_params {
                return Ok(params);
            }
        }

        let plane = input_h
            .checked_mul(input_w)
            .ok_or(YoloError::InvalidInputDimensions {
                width: input_w,
                height: input_h,
            })?;
        let total = plane
            .checked_mul(3)
            .ok_or(YoloError::InvalidInputDimensions {
                width: input_w,
                height: input_h,
            })?;

        let fw = frame_w as usize;
        let fh = frame_h as usize;
        let ratio = (input_w as f32 / frame_w as f32).min(input_h as f32 / frame_h as f32);
        let new_w = ((frame_w as f32 * ratio).round() as usize).clamp(1, input_w);
        let new_h = ((frame_h as f32 * ratio).round() as usize).clamp(1, input_h);
        let pad_left = (input_w - new_w) / 2;
        let pad_top = (input_h - new_h) / 2;
        let scale_x = new_w as f32 / frame_w as f32;
        let scale_y = new_h as f32 / frame_h as f32;

        // Resize and initialize padding borders once per `(src_w, src_h, dst_w, dst_h)` layout.
        // Subsequent frames with the same key overwrite only the interior `[pad_top.., pad_left..]`
        // rectangle, keeping border pixels permanently equal to `LETTERBOX_PAD_VALUE`.
        self.buffer.resize(total, LETTERBOX_PAD_VALUE);
        self.buffer.fill(LETTERBOX_PAD_VALUE);

        if new_w == fw && new_h == fh {
            self.x_lut.clear();
            self.y_lut.clear();
        } else {
            let max_sx = (fw - 1) as f32;
            let max_sy = (fh - 1) as f32;
            let row_stride = fw * 3;

            self.x_lut.clear();
            self.x_lut.reserve(new_w);
            for dx in 0..new_w {
                let sx = (((dx as f32) + 0.5) / scale_x - 0.5).clamp(0.0, max_sx);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(fw - 1);
                let wx1 = sx - x0 as f32;
                let wx0 = 1.0 - wx1;
                self.x_lut.push(BilinearTap {
                    idx0: x0,
                    idx1: x1,
                    w0: wx0,
                    w1: wx1,
                });
            }

            self.y_lut.clear();
            self.y_lut.reserve(new_h);
            for dy in 0..new_h {
                let sy = (((dy as f32) + 0.5) / scale_y - 0.5).clamp(0.0, max_sy);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(fh - 1);
                let wy1 = sy - y0 as f32;
                let wy0 = 1.0 - wy1;
                // Fold `1.0 / 255.0` into vertical weights once per layout to save 3 multiplies/pixel.
                self.y_lut.push(BilinearTap {
                    idx0: y0 * row_stride,
                    idx1: y1 * row_stride,
                    w0: wy0 * INV_255,
                    w1: wy1 * INV_255,
                });
            }
        }

        let params = LetterboxParams {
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
        };
        self.cached_key = Some(key);
        self.cached_params = Some(params);
        Ok(params)
    }

    /// Preprocesses an RGB24 frame into the reusable NCHW `f32` buffer normalized to `[0.0, 1.0]`
    /// with `114.0 / 255.0` border padding, returning a borrowed slice into the scratch buffer.
    pub fn process(
        &mut self,
        rgb: &[u8],
        frame_w: u32,
        frame_h: u32,
        input_w: usize,
        input_h: usize,
    ) -> Result<(&[f32], LetterboxParams), YoloError> {
        if frame_w == 0 || frame_h == 0 {
            return Err(YoloError::InvalidFrameDimensions {
                width: frame_w,
                height: frame_h,
            });
        }
        if input_w == 0 || input_h == 0 {
            return Err(YoloError::InvalidInputDimensions {
                width: input_w,
                height: input_h,
            });
        }

        let fw = frame_w as usize;
        let fh = frame_h as usize;
        let expected = fw
            .checked_mul(fh)
            .and_then(|n| n.checked_mul(3))
            .ok_or(YoloError::InvalidFrameDimensions {
                width: frame_w,
                height: frame_h,
            })?;
        if rgb.len() != expected {
            return Err(YoloError::InvalidRgbBufferLength {
                actual: rgb.len(),
                expected,
                width: frame_w,
                height: frame_h,
            });
        }

        let params = self.ensure_layout(frame_w, frame_h, input_w, input_h)?;
        let plane = input_h * input_w;
        let (r_plane, gb_planes) = self.buffer.split_at_mut(plane);
        let (g_plane, b_plane) = gb_planes.split_at_mut(plane);

        if params.new_w == fw && params.new_h == fh {
            // Fast 1:1 copy path (e.g., 640x480 capture -> 640x640 model input).
            let row_bytes = fw * 3;
            for y in 0..fh {
                let dst_start = (params.pad_top + y) * input_w + params.pad_left;
                let src_start = y * row_bytes;
                let src_row = &rgb[src_start..src_start + row_bytes];
                let r_row = &mut r_plane[dst_start..dst_start + fw];
                let g_row = &mut g_plane[dst_start..dst_start + fw];
                let b_row = &mut b_plane[dst_start..dst_start + fw];

                for (((r_dst, g_dst), b_dst), px) in r_row
                    .iter_mut()
                    .zip(g_row.iter_mut())
                    .zip(b_row.iter_mut())
                    .zip(src_row.as_chunks::<3>().0)
                {
                    *r_dst = px[0] as f32 * INV_255;
                    *g_dst = px[1] as f32 * INV_255;
                    *b_dst = px[2] as f32 * INV_255;
                }
            }
        } else {
            // Center-aligned bilinear resampling using cached X/Y LUTs directly into NCHW planes.
            let row_stride = fw * 3;
            let new_w = params.new_w;
            for (dy, y_tap) in self.y_lut.iter().enumerate() {
                let row0 = rgb[y_tap.idx0..y_tap.idx0 + row_stride].as_chunks::<3>().0;
                let row1 = rgb[y_tap.idx1..y_tap.idx1 + row_stride].as_chunks::<3>().0;
                let dst_start = (params.pad_top + dy) * input_w + params.pad_left;
                let r_row = &mut r_plane[dst_start..dst_start + new_w];
                let g_row = &mut g_plane[dst_start..dst_start + new_w];
                let b_row = &mut b_plane[dst_start..dst_start + new_w];
                let wy0 = y_tap.w0;
                let wy1 = y_tap.w1;

                for (((r_dst, g_dst), b_dst), x_tap) in r_row
                    .iter_mut()
                    .zip(g_row.iter_mut())
                    .zip(b_row.iter_mut())
                    .zip(self.x_lut.iter())
                {
                    let x0 = x_tap.idx0;
                    let x1 = x_tap.idx1;
                    let wx0 = x_tap.w0;
                    let wx1 = x_tap.w1;

                    let w00 = wy0 * wx0;
                    let w01 = wy0 * wx1;
                    let w10 = wy1 * wx0;
                    let w11 = wy1 * wx1;

                    let p00 = row0[x0];
                    let p01 = row0[x1];
                    let p10 = row1[x0];
                    let p11 = row1[x1];

                    *r_dst = (p00[0] as f32 * w00
                        + p01[0] as f32 * w01
                        + p10[0] as f32 * w10
                        + p11[0] as f32 * w11)
                        .min(1.0);
                    *g_dst = (p00[1] as f32 * w00
                        + p01[1] as f32 * w01
                        + p10[1] as f32 * w10
                        + p11[1] as f32 * w11)
                        .min(1.0);
                    *b_dst = (p00[2] as f32 * w00
                        + p01[2] as f32 * w01
                        + p10[2] as f32 * w10
                        + p11[2] as f32 * w11)
                        .min(1.0);
                }
            }
        }

        Ok((&self.buffer, params))
    }
}

/// Preprocesses an RGB24 frame into an aspect-ratio-preserving letterboxed NCHW `f32` tensor
/// normalized to `[0.0, 1.0]` with `114.0 / 255.0` border padding.
///
/// Convenience wrapper delegating to [`LetterboxScratch::process`]. Hot loops should reuse a
/// persistent [`LetterboxScratch`] instance across frames to avoid per-frame allocations.
pub fn letterbox_rgb24_to_nchw(
    rgb: &[u8],
    frame_w: u32,
    frame_h: u32,
    input_w: usize,
    input_h: usize,
) -> Result<(Vec<f32>, LetterboxParams), YoloError> {
    let mut scratch = LetterboxScratch::new();
    let (_, params) = scratch.process(rgb, frame_w, frame_h, input_w, input_h)?;
    Ok((scratch.into_buffer(), params))
}

/// Maps model-space `(x1, y1, x2, y2)` pixel coordinates back to original frame pixels.
#[inline]
pub fn unletterbox_xyxy(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    lb: &LetterboxParams,
) -> (f64, f64, f64, f64) {
    let ox1 = ((x1 - lb.pad_left as f32) / lb.scale_x) as f64;
    let oy1 = ((y1 - lb.pad_top as f32) / lb.scale_y) as f64;
    let ox2 = ((x2 - lb.pad_left as f32) / lb.scale_x) as f64;
    let oy2 = ((y2 - lb.pad_top as f32) / lb.scale_y) as f64;
    (ox1, oy1, ox2, oy2)
}

/// Computes Intersection-over-Union (IoU) between two normalized [`BBox`] rectangles.
#[inline]
pub fn bbox_iou(a: &BBox, b: &BBox) -> f64 {
    let ax2 = a.x + a.w;
    let ay2 = a.y + a.h;
    let bx2 = b.x + b.w;
    let by2 = b.y + b.h;

    let ix1 = a.x.max(b.x);
    let iy1 = a.y.max(b.y);
    let ix2 = ax2.min(bx2);
    let iy2 = ay2.min(by2);

    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }

    let area_a = (a.w * a.h).max(0.0);
    let area_b = (b.w * b.h).max(0.0);
    let union = area_a + area_b - inter;
    if union <= 0.0 {
        0.0
    } else {
        (inter / union).clamp(0.0, 1.0)
    }
}

/// Applies class-aware greedy IoU Non-Maximum Suppression in-place on detections grouped by
/// canonical [`ObjectType`], avoiding redundant heap allocations.
///
/// Detections of different canonical object types (e.g., `Person` overlapping `Firearm`) are NEVER
/// suppressed against each other, preserving weapon↔person association.
pub fn class_aware_nms(mut detections: Vec<RawDetection>, iou_threshold: f32) -> Vec<RawDetection> {
    if detections.len() <= 1 {
        return detections;
    }

    detections.sort_unstable_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then_with(|| a.class_id.cmp(&b.class_id))
    });

    let thresh = f64::from(iou_threshold.clamp(0.0, 1.0));
    let mut write = 0usize;

    for read in 0..detections.len() {
        let cand_type = detections[read].object_type;
        let cand_bbox = detections[read].bbox;
        let suppressed = detections[..write]
            .iter()
            .any(|k| k.object_type == cand_type && bbox_iou(&k.bbox, &cand_bbox) > thresh);
        if !suppressed {
            if write != read {
                detections.swap(write, read);
            }
            write += 1;
        }
    }

    detections.truncate(write);
    detections
}

/// Decodes a YOLO26 or classic YOLO output tensor into filtered, mapped, clamped [`RawDetection`]s.
///
/// Supported layouts:
/// 1. End-to-end NMS-free YOLO26: `[1, N, 6]` or `[N, 6]` -> `(x1, y1, x2, y2, score, class_id)`
/// 2. Classic transposed YOLO: `[1, 4+C, N]` or `[4+C, N]` -> `(cx, cy, w, h, class_probs...)` + class-aware IoU NMS
pub fn decode_yolo_output(
    output_data: &[f32],
    output_shape: &[i64],
    class_names: &BTreeMap<usize, String>,
    lb: &LetterboxParams,
    conf_threshold: f32,
    iou_threshold: f32,
) -> Result<Vec<RawDetection>, YoloError> {
    let (dim1, dim2) = match output_shape {
        [1, a, b] if *a >= 0 && *b >= 0 => (*a as usize, *b as usize),
        [a, b] if *a >= 0 && *b >= 0 => (*a as usize, *b as usize),
        _ => {
            return Err(YoloError::UnsupportedOutputShape {
                shape: output_shape.to_vec(),
                data_len: output_data.len(),
            });
        }
    };

    let expected_len = dim1.checked_mul(dim2).ok_or_else(|| {
        YoloError::UnsupportedOutputShape {
            shape: output_shape.to_vec(),
            data_len: output_data.len(),
        }
    })?;
    if output_data.len() < expected_len {
        return Err(YoloError::UnsupportedOutputShape {
            shape: output_shape.to_vec(),
            data_len: output_data.len(),
        });
    }
    if dim1 == 0 || dim2 == 0 {
        return Ok(Vec::new());
    }

    let max_class_slots = class_names
        .keys()
        .next_back()
        .map(|k| k + 1)
        .unwrap_or(class_names.len());
    let expected_classic_channels = 4 + max_class_slots;

    // Decide between end-to-end [1, N, 6] and classic transposed [1, 4+C, N].
    // Edge case: a 2-class model has 4 + C == 6!
    // - Classic 2-class model has shape [1, 6, 8400]: dim1 == 6, dim2 == 8400 != 6 -> classic.
    // - End-to-end model has shape [1, 300, 6]: dim2 == 6 -> end-to-end.
    // - Square [1, 6, 6] with 2 classes: inspect if column 5 looks like integer class IDs.
    let is_end_to_end = if dim2 == 6 && dim1 != expected_classic_channels {
        true
    } else if dim2 == 6 && dim1 == 6 {
        (0..dim1).all(|r| {
            let score = output_data[r * 6 + 4];
            let cls = output_data[r * 6 + 5];
            score.is_finite()
                && (0.0..=1.0).contains(&score)
                && cls.is_finite()
                && cls >= 0.0
                && (cls - cls.round()).abs() < 1e-3
        })
    } else {
        false
    };

    let matrix = ArrayView2::from_shape((dim1, dim2), &output_data[..expected_len]).map_err(|_| {
        YoloError::UnsupportedOutputShape {
            shape: output_shape.to_vec(),
            data_len: output_data.len(),
        }
    })?;
    let data = matrix.as_slice().unwrap_or(&output_data[..expected_len]);

    if is_end_to_end {
        Ok(decode_end_to_end_nx6(
            data,
            class_names,
            lb,
            conf_threshold,
        ))
    } else if dim1 >= 5 {
        let raw = decode_classic_transposed(
            data,
            dim1,
            dim2,
            class_names,
            lb,
            conf_threshold,
        );
        Ok(class_aware_nms(raw, iou_threshold))
    } else {
        Err(YoloError::UnsupportedOutputShape {
            shape: output_shape.to_vec(),
            data_len: output_data.len(),
        })
    }
}

fn decode_end_to_end_nx6(
    data: &[f32],
    class_names: &BTreeMap<usize, String>,
    lb: &LetterboxParams,
    conf_threshold: f32,
) -> Vec<RawDetection> {
    let mut detections = Vec::new();
    let frame_w = f64::from(lb.frame_w);
    let frame_h = f64::from(lb.frame_h);

    for row in data.as_chunks::<6>().0 {
        // Filter low-confidence rows BEFORE reading box coordinates or running unletterbox math.
        let score = row[4];
        if !score.is_finite() || score < conf_threshold {
            continue;
        }

        let cls_f = row[5];
        if !cls_f.is_finite() || cls_f < 0.0 {
            continue;
        }

        let class_id = cls_f.round() as usize;
        let Some(class_name) = class_names.get(&class_id) else {
            continue;
        };
        let Some(object_type) = map_class_name(class_name) else {
            continue;
        };

        let x1 = row[0];
        let y1 = row[1];
        let x2 = row[2];
        let y2 = row[3];
        if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            continue;
        }

        let (ox1, oy1, ox2, oy2) = unletterbox_xyxy(x1, y1, x2, y2, lb);
        let Some(bbox) = clamp_pixel_bbox_to_normalized(ox1, oy1, ox2, oy2, frame_w, frame_h)
        else {
            continue;
        };

        detections.push(RawDetection {
            class_id,
            class_name: class_name.clone(),
            object_type,
            confidence: f64::from(score).clamp(0.0, 1.0),
            bbox,
        });
    }

    detections.sort_unstable_by(|a, b| b.confidence.total_cmp(&a.confidence));
    detections
}

fn decode_classic_transposed(
    data: &[f32],
    channels: usize,
    anchors: usize,
    class_names: &BTreeMap<usize, String>,
    lb: &LetterboxParams,
    conf_threshold: f32,
) -> Vec<RawDetection> {
    const TILE: usize = 256;

    let num_classes = channels - 4;
    let mut detections = Vec::new();
    let frame_w = f64::from(lb.frame_w);
    let frame_h = f64::from(lb.frame_h);

    let cx_row = &data[0..anchors];
    let cy_row = &data[anchors..2 * anchors];
    let w_row = &data[2 * anchors..3 * anchors];
    let h_row = &data[3 * anchors..4 * anchors];

    let mut best_scores = [f32::NEG_INFINITY; TILE];
    let mut best_classes = [usize::MAX; TILE];

    // Pre-seed tile threshold floor so anchors below `conf_threshold` never trigger branch writes
    // or finite checks. For any finite positive f32, `to_bits() - 1` is the exact IEEE-754
    // predecessor so `s > score_floor` is strictly equivalent to `s >= conf_threshold`.
    let score_floor = if conf_threshold.is_finite() && conf_threshold > 0.0 {
        f32::from_bits(conf_threshold.to_bits() - 1)
    } else {
        f32::NEG_INFINITY
    };

    // Traverse class rows sequentially in L1-resident tiles of 256 anchors instead of strided
    // column-major lookups across `[4+C, N]`, filtering candidates BEFORE reading/unletterboxing coords.
    let mut j_base = 0usize;
    while j_base < anchors {
        let tile_len = (anchors - j_base).min(TILE);
        best_scores[..tile_len].fill(score_floor);
        best_classes[..tile_len].fill(usize::MAX);

        for c in 0..num_classes {
            let row_start = (4 + c) * anchors + j_base;
            let score_slice = &data[row_start..row_start + tile_len];
            for ((best_s, best_c), &s) in best_scores[..tile_len]
                .iter_mut()
                .zip(best_classes[..tile_len].iter_mut())
                .zip(score_slice.iter())
            {
                if s > *best_s {
                    *best_s = s;
                    *best_c = c;
                }
            }
        }

        for k in 0..tile_len {
            let mut best_cls = best_classes[k];
            if best_cls == usize::MAX {
                continue;
            }
            let mut best_score = best_scores[k];
            let j = j_base + k;
            // Slow-path fallback only if a tensor cell contained `+Inf`: recompute finite argmax.
            if !best_score.is_finite() {
                best_score = f32::NEG_INFINITY;
                best_cls = usize::MAX;
                for c in 0..num_classes {
                    let s = data[(4 + c) * anchors + j];
                    if s.is_finite() && s > best_score {
                        best_score = s;
                        best_cls = c;
                    }
                }
                if best_cls == usize::MAX {
                    continue;
                }
            }
            if !best_score.is_finite() || best_score < conf_threshold {
                continue;
            }

            let Some(class_name) = class_names.get(&best_cls) else {
                continue;
            };
            let Some(object_type) = map_class_name(class_name) else {
                continue;
            };

            let cx = cx_row[j];
            let cy = cy_row[j];
            let w = w_row[j];
            let h = h_row[j];
            if !cx.is_finite()
                || !cy.is_finite()
                || !w.is_finite()
                || !h.is_finite()
                || w <= 0.0
                || h <= 0.0
            {
                continue;
            }

            let half_w = w * 0.5;
            let half_h = h * 0.5;
            let (ox1, oy1, ox2, oy2) =
                unletterbox_xyxy(cx - half_w, cy - half_h, cx + half_w, cy + half_h, lb);
            let Some(bbox) = clamp_pixel_bbox_to_normalized(ox1, oy1, ox2, oy2, frame_w, frame_h)
            else {
                continue;
            };

            detections.push(RawDetection {
                class_id: best_cls,
                class_name: class_name.clone(),
                object_type,
                confidence: f64::from(best_score).clamp(0.0, 1.0),
                bbox,
            });
        }

        j_base += tile_len;
    }

    detections
}
