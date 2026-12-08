// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only suggestions for removing pauses between spoken passages.

use concat_host::AppDirs;

use crate::transcribe::{SAMPLE_RATE, cpu_backend, speech_samples, speech_spans};

const FRAMES_PER_SECOND: f64 = 50.0;
const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
const SEARCH_MARGIN: f64 = 0.15;
const KEEP_AT_EACH_END: f64 = 0.10;
const FLOOR_MULTIPLIER: f64 = 2.2;
const MINIMUM_FLOOR: f64 = 0.0005;

/// Returns suggested removal spans in source seconds relative to the start of
/// the requested audio window. Leading and trailing quiet are left alone.
pub fn detect(
    dirs: &AppDirs,
    path: &str,
    source_start: f64,
    duration: f64,
    audio_stream: Option<u32>,
    minimum_pause: f64,
) -> Result<Vec<(f64, f64)>, String> {
    detect_with_margin(
        dirs,
        path,
        source_start,
        duration,
        audio_stream,
        minimum_pause,
        KEEP_AT_EACH_END,
    )
}

/// Detects removal spans with a custom amount retained at each end, in source seconds.
pub fn detect_with_margin(
    dirs: &AppDirs,
    path: &str,
    source_start: f64,
    duration: f64,
    audio_stream: Option<u32>,
    minimum_pause: f64,
    keep: f64,
) -> Result<Vec<(f64, f64)>, String> {
    if !keep.is_finite() || keep < 0.0 {
        return Err("Retained pause must be non-negative and finite.".to_owned());
    }
    if !source_start.is_finite() || source_start < 0.0 || !duration.is_finite() || duration <= 0.0 {
        return Err("Invalid audio window.".to_owned());
    }
    if !minimum_pause.is_finite() || minimum_pause <= 0.0 {
        return Err("Minimum pause must be positive and finite.".to_owned());
    }
    cpu_backend()?;
    let samples = speech_samples(path, source_start, duration, audio_stream)?;
    if samples.is_empty() {
        return Err("The selected clip has no audio.".to_owned());
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(2).clamp(1, 8));
    let speech = speech_spans(dirs, &samples, threads)
        .ok_or_else(|| "The local speech detector could not run.".to_owned())?;
    Ok(removal_spans(&samples, &speech, minimum_pause, keep))
}

fn removal_spans(
    samples: &[f32],
    speech: &[(f64, f64)],
    minimum_pause: f64,
    keep: f64,
) -> Vec<(f64, f64)> {
    let levels: Vec<f64> = samples
        .chunks_exact(FRAME_SAMPLES)
        .map(|frame| {
            let squares: f64 = frame.iter().map(|&sample| f64::from(sample).powi(2)).sum();
            (squares / FRAME_SAMPLES as f64).sqrt()
        })
        .collect();
    let minimum_frames = (minimum_pause * FRAMES_PER_SECOND).ceil() as usize;
    let mut spans = Vec::new();
    for pair in speech.windows(2) {
        let first =
            (((pair[0].1 - SEARCH_MARGIN) * FRAMES_PER_SECOND).ceil() as usize).min(levels.len());
        let last =
            (((pair[1].0 + SEARCH_MARGIN) * FRAMES_PER_SECOND).floor() as usize).min(levels.len());
        if last.saturating_sub(first) < minimum_frames {
            continue;
        }
        let window = &levels[first..last];
        let mut ranked = window.to_vec();
        let percentile = ranked.len() / 5;
        let (_, floor, _) = ranked.select_nth_unstable_by(percentile, f64::total_cmp);
        let threshold = MINIMUM_FLOOR.max(*floor * FLOOR_MULTIPLIER);
        let mut run = 0;
        let mut longest = 0;
        let mut longest_end = 0;
        for (index, &level) in window.iter().enumerate() {
            if level <= threshold {
                run += 1;
                if run > longest {
                    longest = run;
                    longest_end = index + 1;
                }
            } else {
                run = 0;
            }
        }
        // The minimum describes the detected pause. Apply it before leaving
        // a margin at each end, so a 0.9 s pause can pass a 0.8 s minimum.
        if longest >= minimum_frames {
            let start = (first + longest_end - longest) as f64 / FRAMES_PER_SECOND + keep;
            let end = (first + longest_end) as f64 / FRAMES_PER_SECOND - keep;
            if end > start {
                spans.push((start, end));
            }
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_is_checked_before_the_retained_audio_at_each_end() {
        let mut samples = vec![0.5; 150 * FRAME_SAMPLES];
        samples[50 * FRAME_SAMPLES..95 * FRAME_SAMPLES].fill(0.0);
        let speech = [(0.0, 1.12), (1.9, 3.0)];
        let candidates = removal_spans(&samples, &speech, 0.8, KEEP_AT_EACH_END);
        assert_eq!(candidates.len(), 1);
        assert!((candidates[0].0 - 1.10).abs() < 0.001);
        assert!((candidates[0].1 - 1.80).abs() < 0.001);
        assert!(removal_spans(&samples, &speech, 0.92, KEEP_AT_EACH_END).is_empty());
    }
}
