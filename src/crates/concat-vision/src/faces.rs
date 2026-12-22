// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local YuNet face candidates, without embeddings, names or identity inference.
//! Model-specific contract independently implemented using the OpenCV 4.10.0
//! FaceDetectorYN tensor layout as reference:
//! https://github.com/opencv/opencv/blob/4.10.0/modules/objdetect/src/face_detect.cpp

use crate::runtime::{Input, Model, Output};
use concat_core::frame::{Depth, Frame};

const EDGE: usize = 640;
const STRIDES: [usize; 3] = [8, 16, 32];
const OUTPUTS: [&str; 9] = [
    "cls_8", "cls_16", "cls_32", "obj_8", "obj_16", "obj_32",
    "bbox_8", "bbox_16", "bbox_32",
];
const SCORE_MIN: f32 = 0.60;
const IOU_MAX: f32 = 0.30;
const TOP_K: usize = 50;

/// An apparent face rectangle in the source frame's normalized coordinates.
/// This evidence is a detector suggestion and may include illustrated faces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub score: f32,
}

/// A fixed 640-pixel YuNet session. No face image is stored or transmitted.
pub struct FaceDetector {
    model: Model,
}

impl FaceDetector {
    /// The host must verify the file's pinned model digest before supplying
    /// bytes. CPU-only keeps inference independent of the rendering GPU.
    pub fn from_verified_bytes(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self { model: Model::from_bytes_on_cpu(bytes, 1)? })
    }

    pub fn detect(&mut self, frame: &Frame) -> Result<Vec<FaceBox>, String> {
        let (data, content) = prepare(frame)?;
        let result = self.model.run(vec![Input {
            name: "input", dims: vec![1, 3, EDGE, EDGE], data: data.into(),
        }], &OUTPUTS)?;
        decode(&result, content)
    }
}

/// Aspect-preserving dimensions, including small inputs, with no stretching.
pub fn input_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let long = u64::from(width.max(height));
    if width == 0 || height == 0 { return None; }
    let scaled = |side: u32| ((u64::from(side) * EDGE as u64 + long / 2) / long).max(1) as u32;
    Some((scaled(width), scaled(height)))
}

fn prepare(frame: &Frame) -> Result<(Vec<f32>, (u32, u32)), String> {
    if frame.depth() != Depth::Eight {
        return Err("face detection requires an 8-bit decoded frame".into());
    }
    let content = input_size(frame.width(), frame.height()).ok_or("empty image")?;
    let (width, height) = content;
    let resized = if width <= frame.width() && height <= frame.height() {
        crate::enhance::area_resize(frame, width, height)
    } else {
        crate::enhance::resize(frame, width, height)
    };
    // FaceDetectorYN consumes BGR bytes in planar f32 without normalization.
    // The fixed graph needs black padding to the right and bottom. Pad using
    // zeros rather than stretch the source or send alpha as a color channel.
    let plane = EDGE * EDGE;
    let mut input = vec![0.0; 3 * plane];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let offset = (y * width as usize + x) * 4;
            let pixel = &resized.pixels()[offset..offset+4];
            let alpha = f32::from(pixel[3]) / 255.0;
            let at = y * EDGE + x;
            input[at] = f32::from(pixel[2]) * alpha;
            input[plane + at] = f32::from(pixel[1]) * alpha;
            input[2 * plane + at] = f32::from(pixel[0]) * alpha;
        }
    }
    Ok((input, content))
}

#[derive(Clone, Copy)]
struct Proposal {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    score: f32,
}

impl Proposal {
    fn area(self) -> f32 {
        (self.right - self.left) * (self.bottom - self.top)
    }
    fn overlap(self, other: Self) -> f32 {
        let w = (self.right.min(other.right) - self.left.max(other.left)).max(0.0);
        let h = (self.bottom.min(other.bottom) - self.top.max(other.top)).max(0.0);
        let intersection = w * h;
        let union = self.area() + other.area() - intersection;
        if union > 0.0 { intersection / union } else { 0.0 }
    }
}

fn decode(outputs: &[Output], content: (u32, u32)) -> Result<Vec<FaceBox>, String> {
    if outputs.len() != OUTPUTS.len() {
        return Err("unexpected YuNet output count".into());
    }
    let (width, height) = (content.0 as f32, content.1 as f32);
    if width <= 0.0 || height <= 0.0 || width > EDGE as f32 || height > EDGE as f32 {
        return Err("invalid YuNet content dimensions".into());
    }
    let mut proposals = Vec::new();
    for (i, stride) in STRIDES.into_iter().enumerate() {
        let grid = EDGE / stride;
        let count = grid * grid;
        let (cls, obj, bbox) = (&outputs[i], &outputs[i+3], &outputs[i+6]);
        for (tensor, channels) in [(cls,1),(obj,1),(bbox,4)] {
            if tensor.dims != [1,count,channels] || tensor.data.len() != count*channels {
                return Err(format!("unexpected YuNet tensor shape at stride {stride}"));
            }
        }
        let step = stride as f32;
        for anchor in 0..count {
            let class = cls.data[anchor];
            let object = obj.data[anchor];
            if !class.is_finite() || !object.is_finite() { continue; }
            let score = (class.clamp(0.0,1.0) * object.clamp(0.0,1.0)).sqrt();
            if score < SCORE_MIN { continue; }
            let row = (anchor / grid) as f32;
            let column = (anchor % grid) as f32;
            let values = &bbox.data[anchor*4..anchor*4+4];
            if !values.iter().all(|value| value.is_finite()) { continue; }
            let cx = (column + values[0]) * step;
            let cy = (row + values[1]) * step;
            let w = values[2].exp() * step;
            let h = values[3].exp() * step;
            if ![cx,cy,w,h].iter().all(|value| value.is_finite())
                || w <= 0.0 || h <= 0.0 || cx < 0.0 || cy < 0.0 || cx >= width || cy >= height {
                continue;
            }
            // Exclude a box centred in padding and clip visible portions.
            // Landmarks, although returned by YuNet, are not requested or used.
            let proposal = Proposal {
                left: (cx - w / 2.0).clamp(0.0, width),
                top: (cy - h / 2.0).clamp(0.0, height),
                right: (cx + w / 2.0).clamp(0.0, width),
                bottom: (cy + h / 2.0).clamp(0.0, height),
                score,
            };
            if proposal.area() > 0.0 { proposals.push(proposal); }
        }
    }
    proposals.sort_by(|a,b| b.score.total_cmp(&a.score));
    proposals.truncate(TOP_K);
    let mut retained: Vec<Proposal> = Vec::new();
    for candidate in proposals {
        if retained.iter().any(|other| candidate.overlap(*other) > IOU_MAX) { continue; }
        retained.push(candidate);
    }
    Ok(retained.into_iter().map(|p| FaceBox {
        x: p.left / width, y: p.top / height,
        width: (p.right - p.left) / width, height: (p.bottom - p.top) / height,
        score: p.score,
    }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tensors() -> Vec<Output> {
        [1,1,4].into_iter().flat_map(|channels| STRIDES.into_iter().map(move |stride| {
            let count=(EDGE/stride).pow(2);
            Output { dims: vec![1,count,channels], data: vec![0.0;count*channels] }
        })).collect()
    }

    fn prediction(output: &mut [Output], layer: usize, row: usize, column: usize,
        class: f32, object: f32, bbox: [f32;4]) {
        let anchor=row*(EDGE/STRIDES[layer])+column;
        output[layer].data[anchor]=class;
        output[layer+3].data[anchor]=object;
        output[layer+6].data[anchor*4..anchor*4+4].copy_from_slice(&bbox);
    }

    #[test]
    fn yunet_prepares_planar_bgr_and_letterboxes_without_stretching() {
        let frame=Frame::from_rgba(2,1,[10,20,30,255].repeat(2)).unwrap();
        let (blob,content)=prepare(&frame).unwrap();
        let plane=EDGE*EDGE;
        assert_eq!(content,(640,320));
        assert_eq!(blob.len(),3*plane);
        assert_eq!((blob[0],blob[plane],blob[2*plane]),(30.0,20.0,10.0));
        assert_eq!((blob[320*EDGE],blob[plane+320*EDGE],blob[2*plane+320*EDGE]),(0.0,0.0,0.0));
        assert_eq!(input_size(1080,1920),Some((360,640)));
        assert_eq!(input_size(0,1920),None);
    }

    #[test]
    fn yunet_decodes_multiple_strides_filters_padding_and_suppresses_overlap() {
        let mut output=tensors();
        prediction(&mut output,0,20,40,1.0,0.81,[0.5,0.25,10.0_f32.ln(),8.0_f32.ln()]);
        prediction(&mut output,1,10,20,1.0,0.64,[0.25,0.125,5.0_f32.ln(),4.0_f32.ln()]);
        prediction(&mut output,0,70,20,1.0,1.0,[0.0,0.0,3.0,3.0]);
        prediction(&mut output,2,4,4,0.9,0.1,[0.0,0.0,0.0,0.0]);
        prediction(&mut output,2,5,5,f32::NAN,1.0,[0.0,0.0,0.0,0.0]);
        let boxes=decode(&output,(640,360)).unwrap();
        assert_eq!(boxes.len(),1);
        let b=boxes[0];
        assert!((b.x-284.0/640.0).abs()<1e-5);
        assert!((b.y-130.0/360.0).abs()<1e-5);
        assert!((b.width-80.0/640.0).abs()<1e-5);
        assert!((b.height-64.0/360.0).abs()<1e-5);
        assert!((b.score-0.9).abs()<1e-5);
    }

    #[test]
    fn yunet_rejects_bad_tensor_dimensions_and_empty_scores() {
        let mut output=tensors();
        assert!(decode(&output,(640,640)).unwrap().is_empty());
        output[5].dims[1]-=1;
        assert!(decode(&output,(640,640)).is_err());
        output.pop();
        assert!(decode(&output,(640,640)).is_err());
    }
}
