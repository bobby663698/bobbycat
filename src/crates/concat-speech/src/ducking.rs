// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local speech intervals for music ducking.

use crate::transcribe::{cpu_backend, speech_samples, speech_spans};
use concat_host::AppDirs;

/// Detect speech in source seconds relative to the specified audio window.
pub fn detect(
    dirs: &AppDirs,
    path: &str,
    source_start: f64,
    duration: f64,
    audio_stream: Option<u32>,
) -> Result<Vec<(f64, f64)>, String> {
    if !source_start.is_finite() || source_start < 0.0 || !duration.is_finite() || duration <= 0.0 {
        return Err("Invalid audio window.".into());
    }
    cpu_backend()?;
    let samples = speech_samples(path, source_start, duration, audio_stream)?;
    if samples.is_empty() {
        return Err("The selected clip has no audio.".into());
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(2).clamp(1, 8));
    speech_spans(dirs, &samples, threads)
        .ok_or_else(|| "The local speech detector could not run.".to_owned())
}
