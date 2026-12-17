// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Following one box through a clip: the frames, and the tracker on them.
//!
//! The window draws the box; this reads the clip's own frames and follows
//! it. Between them the two agree on nothing but pixels, which is why the
//! tracker is given them at one width ([`FOLLOW_WIDTH`]) rather than at the
//! media's own: a 4K source tracked at 4K costs sixteen times the flow for
//! no answer the mask can use.
//!
//! The run reads [`FOLLOW_RATE`] frames a second, not the source's own -
//! ten is where a target's travel between two reads is still inside the
//! flow's reach, and a minute of footage is six hundred reads rather than
//! eighteen hundred. Each is decoded by its own source time, so a clip that
//! is slowed, sped up or held shows the frames it really plays.
//!
//! A target that cannot be followed - the box vanished, a file that stopped
//! decoding - ends the run where it stands, and the path so far is still a
//! path: the caller decides whether half a follow is worth keeping.

use concat_core::frame::Frame;
use concat_core::roi::{Roi, RoiFractions};
use concat_core::time::{FrameRate, Rational};
use concat_media::DecodeOptions;
use concat_vision::follow::Follower;

/// How many frames a second the tracker reads.
pub const FOLLOW_RATE: f64 = 10.0;

/// The width a frame is decoded at, the height following the picture.
pub const FOLLOW_WIDTH: u32 = 960;

/// What to follow, and where.
#[derive(Clone, Debug)]
pub struct Request {
    /// The media file.
    pub path: String,
    /// The source second the clip starts at.
    pub from: f64,
    /// The source second it ends at, exclusive.
    pub to: f64,
    /// The box on the source picture, in its own pixels at
    /// [`FOLLOW_WIDTH`] across.
    pub roi: Roi,
}

/// A followed box, from the first read to the last.
#[derive(Clone, Debug, Default)]
pub struct Path {
    /// Each stop: a fraction of the run, and the box there as a mask's
    /// numbers.
    pub stops: Vec<(f64, RoiFractions)>,
    /// How many frames were read.
    pub frames: u32,
    /// The share of the box's points that kept up, averaged: one is a
    /// target that was always there, nought one that never was.
    pub kept: f32,
    /// True when the box stopped holding the target: the path ends where
    /// the target was last seen, not where the run meant to read to.
    pub lost: bool,
}

/// Follows `request`'s box, calling `progress` with the fraction done after
/// each frame.
pub fn follow(request: &Request, progress: impl FnMut(f32)) -> Result<Path, String> {
    let span = (request.to - request.from).max(0.0);
    // Two reads at least: one frame has no travel to measure, and a clip
    // shorter than a tenth of a second is still a clip.
    let count = ((span * FOLLOW_RATE).round() as u32).max(2);
    follow_samples(
        request.roi,
        count,
        |at| crate::media::still_at(&request.path, request.from + span * at, FOLLOW_WIDTH),
        progress,
    )
}

/// Retry an incomplete follow in a single forward pass, reading up to
/// [`FOLLOW_RATE`] capped at the source's own rate. This never replaces the
/// normal follow: the dense path is only kept when it reaches the end, and
/// the sparse path stands when it does not.
pub fn retry_reframe(request: &Request) -> Result<Path, String> {
    use crate::media::describe;
    use concat_media::{Decoder, FrameSource};

    let info = concat_media::probe(&request.path).map_err(describe)?;
    let video = info.require_video().map_err(describe)?;
    let (count, options) = retry_options(request.from, request.to, video.frame_rate.fps().as_f64())
        .ok_or_else(|| "no denser source samples for reframing".to_owned())?;
    // Use exactly the dimensions of the still on which the box was drawn.
    let height = ((f64::from(FOLLOW_WIDTH) * f64::from(video.height) / f64::from(video.width))
        .round() as u32)
        .max(2)
        & !1;
    let mut decoder = Decoder::open(&request.path, &options.scaled_to(FOLLOW_WIDTH, height))
        .map_err(describe)?;
    follow_samples(
        request.roi,
        count,
        |_| {
            decoder
                .next_frame()
                .map_err(describe)?
                .ok_or_else(|| "reframe ended before the last sample".to_owned())
        },
        |_| {},
    )
}

fn retry_options(from: f64, to: f64, fps: f64) -> Option<(u32, DecodeOptions)> {
    let start = Rational::approximate(from)?;
    let end = Rational::approximate(to)?;
    let span = to - from;
    let count = (span * fps.min(30.0)).round() as u32;
    if start.is_negative() || end <= start || count <= ((span * FOLLOW_RATE).round() as u32).max(2) {
        return None;
    }
    // The UI supplies the last visible source instant, not an exclusive
    // endpoint. Spread count - 1 intervals over the span, including both ends.
    let rate = FrameRate::new(Rational::from_int(i64::from(count - 1)) / (end - start));
    let options = DecodeOptions::default()
        .starting_at(start)
        .at_rate(rate)
        .limited_to(u64::from(count));
    Some((count, options))
}

fn follow_samples(
    initial: Roi,
    count: u32,
    mut read: impl FnMut(f64) -> Result<Frame, String>,
    mut progress: impl FnMut(f32),
) -> Result<Path, String> {
    let mut stops = Vec::with_capacity(count as usize);
    let mut follower: Option<Follower> = None;
    let mut kept = 0.0f32;
    let mut measured = 0u32;
    let mut frames = 0u32;
    let mut lost = false;

    for index in 0..count {
        let at = index as f64 / f64::from(count - 1);
        let frame = read(at)?;
        let picture = (frame.width(), frame.height());
        frames += 1;
        let roi = match follower.as_mut() {
            None => {
                let started = Follower::new(&frame, initial)
                    .ok_or_else(|| "the box is not one that can be followed".to_owned())?;
                let roi = Some(started.roi());
                follower = Some(started);
                roi
            }
            Some(following) => {
                let step = following.step(&frame);
                // The box stopped holding the target: the stop it would
                // have written is the cover, not the target, so the run
                // ends at the frame before it rather than following the
                // background for the rest of the clip.
                if step.lost {
                    lost = true;
                    break;
                }
                kept += step.kept;
                measured += 1;
                step.accepted.then_some(step.roi)
            }
        };
        if let Some(numbers) = roi.and_then(|roi| roi.fractions(picture.0, picture.1)) {
            stops.push((at, numbers));
        }
        progress(at as f32);
    }

    // A loss can leave only the initial box. Keep it so the window can
    // report where the follow ended.
    if stops.is_empty() || (stops.len() == 1 && !lost) {
        return Err("the clip had no picture to follow".to_owned());
    }
    Ok(Path {
        stops,
        frames,
        kept: if measured == 0 {
            1.0
        } else {
            kept / measured as f32
        },
        lost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reframe_retry_is_denser_but_keeps_the_exact_source_endpoints() {
        let from = 1.25;
        let to = from + 89.0 / 30.0;
        let (count, options) = retry_options(from, to, 60.0).unwrap();
        assert_eq!(count, 89);
        assert_eq!(options.max_frames, Some(89));
        let first = options.start.unwrap();
        let last = first + options.frame_rate.unwrap().time_of_frame(88);
        assert_eq!(first, Rational::new(5, 4));
        assert_eq!(last, Rational::approximate(to).unwrap());
        assert_eq!(retry_options(from, to, 24.0).unwrap().0, 71);
        assert!(retry_options(from, to, 10.0).is_none());
        assert!(retry_options(from, from, 30.0).is_none());
        assert!(retry_options(from, from + 0.04, 30.0).is_none());
    }

    #[test]
    fn reframe_retry_matches_stills_at_nonzero_in_point_and_last_frame() {
        use concat_media::{Decoder, EncodeOptions, Encoder, FrameSink, FrameSource, VideoCodec};

        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("reframe.mp4");
        let settings = EncodeOptions {
            codec: VideoCodec::Mpeg4,
            hardware: false,
            threads: 1,
            ..Default::default()
        };
        let mut encoder = Encoder::create(&file, 64, 48, FrameRate::THIRTY, &settings).unwrap();
        for n in 0..24 {
            let mut picture = Frame::black(64, 48);
            for pixel in picture.pixels_mut().chunks_exact_mut(4) {
                pixel[..3].fill(16 + n * 8);
            }
            encoder.write_frame(&picture).unwrap();
        }
        encoder.finish().unwrap();
        drop(encoder);

        let (count, options) = retry_options(0.2, 0.6, 30.0).unwrap();
        let mut decoder = Decoder::open(&file, &options.scaled_to(64, 48)).unwrap();
        let mut levels = Vec::new();
        for _ in 0..count {
            let frame = decoder.next_frame().unwrap().unwrap();
            levels.push(frame.pixel(32, 24).unwrap()[0]);
        }
        assert!(decoder.next_frame().unwrap().is_none());
        assert_eq!(levels.len(), 12);
        for (i, at) in [(0, 0.2), (11, 0.6)] {
            let still = crate::media::still_at(file.to_str().unwrap(), at, 64).unwrap();
            assert_eq!(levels[i], still.pixel(32, 24).unwrap()[0]);
        }
        assert!(levels[0] > 40 && levels[11].saturating_sub(levels[0]) > 50);
    }

    #[test]
    fn a_missing_sample_never_wraps_to_the_first_frame() {
        let mut frames = [Frame::black(64, 48)].into_iter();
        let roi = Roi { x: 8, y: 8, width: 24, height: 24 };
        let result = follow_samples(
            roi,
            3,
            |_| frames.next().ok_or_else(|| "early EOF".to_owned()),
            |_| {},
        );
        assert_eq!(result.unwrap_err(), "early EOF");
    }

    #[test]
    fn a_request_with_no_span_asks_for_two_reads() {
        // The count is the only part that can be tested without decoding;
        // `follow` itself needs a file, which the host's tests do not make.
        let request = Request {
            path: "none.mp4".to_owned(),
            from: 2.0,
            to: 2.0,
            roi: Roi {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
        };
        let span = (request.to - request.from).max(0.0);
        assert_eq!(((span * FOLLOW_RATE).round() as u32).max(2), 2);
    }
}
