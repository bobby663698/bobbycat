// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local, explicit face sampling. The model file is never downloaded here.

use concat_core::time::Rational;
use concat_media::{DecodeOptions, Decoder, FrameSource, HwPolicy, SeekableSource};
use concat_vision::faces::{FaceBox, FaceDetector, input_size};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, sync::atomic::{AtomicBool, Ordering}};

/// OpenCV Zoo YuNet 2023mar, MIT model; pin exactly the known fixed graph.
pub const YUNET_SHA256: &str = "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4";
const YUNET_BYTES: u64 = 232_589;
/// One explicit sampling request covers at most twelve timestamps.
pub const MAX_FACE_SAMPLES: usize = 12;

pub fn load_yunet(path: &Path) -> Result<FaceDetector, String> {
    if std::fs::metadata(path).map_err(|error|format!("YuNet model unavailable: {error}"))?.len()!=YUNET_BYTES {
        return Err("unexpected YuNet model size".into());
    }
    let mut bytes=Vec::with_capacity(YUNET_BYTES as usize);
    std::fs::File::open(path).map_err(|error|error.to_string())?
        .take(YUNET_BYTES+1).read_to_end(&mut bytes).map_err(|error|error.to_string())?;
    if bytes.len() as u64!=YUNET_BYTES || format!("{:x}",Sha256::digest(&bytes))!=YUNET_SHA256 {
        return Err("unexpected YuNet model SHA-256".into());
    }
    FaceDetector::from_verified_bytes(&bytes)
}

#[derive(Debug)]
pub struct FaceSample {
    /// Requested source timestamp, in microseconds.
    pub requested_us: u64,
    /// Timestamp of the actual decoded frame, not the requested time.
    pub observed_us: u64,
    /// Candidate rectangles normalized to source picture coordinates.
    pub boxes: Vec<FaceBox>,
}

/// Explicit source-time samples, no full-video semantic inference. No image
/// is persisted. Cancellation is checked between seek/decode/model calls.
pub fn sample_source_faces(
    detector: &mut FaceDetector,
    source: &Path,
    times_us: &[u64],
    cancel: &AtomicBool,
) -> Result<Vec<FaceSample>, String> {
    let cancelled=|| -> Result<(),String> { if cancel.load(Ordering::Relaxed) {Err("face sampling cancelled".into())} else {Ok(())} };
    cancelled()?;
    if times_us.is_empty() || times_us.len()>MAX_FACE_SAMPLES
        || times_us.windows(2).any(|pair|pair[0]>=pair[1]) {
        return Err("provide one to twelve increasing source timestamps".into());
    }
    let identity=crate::material_index::file_identity(source)?;
    let media=concat_media::probe(source).map_err(|error|error.to_string())?;
    let video=media.video.ok_or("source has no video")?;
    let size=input_size(video.width,video.height).ok_or("video dimensions unavailable")?;
    let duration=media.duration.map(|value|value.as_f64()).filter(|d|d.is_finite()&&*d>0.0)
        .ok_or("source duration unavailable")?;
    if times_us.iter().any(|&at|at as f64/1_000_000.0>=duration || at>i64::MAX as u64) {
        return Err("face sampling timestamp outside source".into());
    }
    let mut decoder=Decoder::open(source,&DecodeOptions {
        size: Some(size),hardware:HwPolicy::Software,threads:1,..Default::default()
    }).map_err(|error|error.to_string())?;
    let mut samples=Vec::with_capacity(times_us.len());
    for &requested_us in times_us {
        cancelled()?;
        decoder.seek(Rational::new(requested_us as i64,1_000_000)).map_err(|error|error.to_string())?;
        let frame=decoder.next_frame().map_err(|error|error.to_string())?.ok_or("source frame unavailable")?;
        let observed=decoder.position().map(|value|value.as_f64()).filter(|at|at.is_finite()&&*at>=0.0)
            .ok_or("source frame timestamp unavailable")?;
        cancelled()?;
        let boxes=detector.detect(&frame)?;
        samples.push(FaceSample{requested_us,observed_us:(observed*1_000_000.0).round() as u64,boxes});
    }
    cancelled()?;
    if crate::material_index::file_identity(source)?!=identity {
        return Err("source changed during face sampling".into());
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_core::frame::Frame;
    use std::path::PathBuf;

    #[test]
    fn yunet_refuses_nonmatching_file_before_runtime() {
        let root=tempfile::tempdir().unwrap();
        let bad=root.path().join("bad.onnx");
        std::fs::write(&bad,b"not a model").unwrap();
        assert!(load_yunet(&bad).is_err());
        std::fs::write(&bad,vec![0;YUNET_BYTES as usize]).unwrap();
        assert!(load_yunet(&bad).is_err());
    }

    #[test]
    #[ignore = "requires local pinned YuNet model and linked ONNX Runtime"]
    fn yunet_real_model_has_no_face_on_black_and_checks_shapes() {
        let model=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_MODEL").unwrap());
        let mut detector=load_yunet(&model).unwrap();
        let result=detector.detect(&Frame::black(640,360)).unwrap();
        assert!(result.is_empty(),"black negative fixture produced a face");
    }

    #[test]
    #[ignore = "requires pinned YuNet and approved/licensed positive image"]
    fn yunet_real_model_detects_face_candidates_in_licensed_fixture() {
        let model=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_MODEL").unwrap());
        let image=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_POSITIVE").unwrap());
        let mut detector=load_yunet(&model).unwrap();
        let mut decoder=Decoder::open(image,&DecodeOptions{hardware:HwPolicy::Software,threads:1,..Default::default()}).unwrap();
        let frame=decoder.next_frame().unwrap().unwrap();
        let boxes=detector.detect(&frame).unwrap();
        assert!(!boxes.is_empty(),"no candidate on positive fixture");
        assert!(boxes.iter().all(|b|b.score>=0.60&&b.x>=0.0&&b.y>=0.0
            &&b.width>0.0&&b.height>0.0&&b.x+b.width<=1.00001&&b.y+b.height<=1.00001));
        eprintln!("positive face candidates: {}",boxes.len());
    }

    #[test]
    #[ignore = "requires pinned YuNet and local video generated from approved repository image"]
    fn yunet_real_decoder_samples_four_face_frames_and_honors_precancel() {
        use serde_json::json;
        let model=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_MODEL").unwrap());
        let source=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_POSITIVE_VIDEO").unwrap());
        let evidence=PathBuf::from(std::env::var_os("BOBBYCAT_YUNET_FACE_EVIDENCE").unwrap());
        let before=crate::material_index::file_digest(&source,&AtomicBool::new(false)).unwrap();
        let mut detector=load_yunet(&model).unwrap();
        let timestamps=[500_000,1_500_000,2_500_000,3_500_000];
        let cancel=AtomicBool::new(true);
        let blocked=sample_source_faces(&mut detector,&source,&timestamps,&cancel).unwrap_err();
        assert!(blocked.contains("cancelled"));
        cancel.store(false,Ordering::Relaxed);
        let samples=sample_source_faces(&mut detector,&source,&timestamps,&cancel).unwrap();
        assert_eq!(samples.len(),4);
        let reference=samples[0].boxes.first().expect("positive face candidate on first frame");
        let mut rows=Vec::new();
        for (sample,&requested) in samples.iter().zip(&timestamps) {
            assert_eq!(sample.requested_us,requested);
            assert!(sample.observed_us.abs_diff(requested)<=50_000,
                "frame does not correspond to requested source timestamp: {:?}",sample);
            let best=sample.boxes.first().expect("positive face candidate on each static video frame");
            assert!(best.score>=0.60 && best.score<=1.0);
            assert!(sample.boxes.iter().all(|b|b.x>=0.0&&b.y>=0.0&&b.width>0.0&&b.height>0.0
                &&b.x+b.width<=1.00001&&b.y+b.height<=1.00001&&b.score.is_finite()));
            for (actual,expected) in [(best.x,reference.x),(best.y,reference.y),
                (best.width,reference.width),(best.height,reference.height)] {
                assert!((actual-expected).abs()<=0.02,"static face location drifts");
            }
            rows.push(json!({"requestedUs":sample.requested_us,"observedUs":sample.observed_us,
                "count":sample.boxes.len(),"boxes":sample.boxes.iter().map(|b|json!({
                    "x":b.x,"y":b.y,"width":b.width,"height":b.height,"score":b.score
                })).collect::<Vec<_>>() }));
        }
        assert_eq!(crate::material_index::file_digest(&source,&cancel).unwrap(),before);
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::write(evidence.join("source-face-samples.json"),
            serde_json::to_vec_pretty(&json!({"sourceSha256":before,"samples":rows,
                "preCancelRefused":true,"samplePoints":4,"candidateFrames":4})).unwrap()).unwrap();
    }
}
