// SPDX-License-Identifier: AGPL-3.0-or-later

//! Editable music ducking from speech intervals.

use crate::{
    Command,
    model::{Clip, KeyEase, KeyProperty, ParamKey},
    speed::source_consumed,
};

/// Ducking strength in positive dB and timing in timeline seconds.
pub struct Settings {
    /// Positive gain reduction in dB.
    pub reduction_db: f64,
    /// Time to ramp down before speech begins.
    pub attack: f64,
    /// Time to restore after speech ends.
    pub release: f64,
    /// Maximum silence to bridge between speech intervals.
    pub merge_gap: f64,
}

/// Source window to pass to the selected audio stream's detector.
pub fn source_window(clip: &Clip) -> (f64, f64) {
    (clip.source_start, source_consumed(clip, clip.duration))
}

/// Map detector-relative source seconds to absolute timeline seconds.
pub fn timeline_spans(clip: &Clip, speech: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let (_, length) = source_window(clip);
    let at = |source: f64| {
        let mut low = 0.0;
        let mut high = clip.duration;
        for _ in 0..40 {
            let mid = (low + high) * 0.5;
            if source_consumed(clip, mid) < source {
                low = mid;
            } else {
                high = mid;
            }
        }
        clip.start + (low + high) * 0.5
    };
    speech
        .iter()
        .filter_map(|&(start, end)| {
            if !start.is_finite() || !end.is_finite() {
                return None;
            }
            let start = start.max(0.0);
            let end = end.min(length);
            (end > start).then(|| (at(start), at(end)))
        })
        .collect()
}

/// Sort, merge short gaps, and provide the spans to display or edit.
pub fn merge_spans(spans: &[(f64, f64)], gap: f64) -> Vec<(f64, f64)> {
    let mut sorted: Vec<_> = spans
        .iter()
        .copied()
        .filter(|(start, end)| start.is_finite() && end.is_finite() && start < end)
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (start, end) in sorted {
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1 + gap) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Compose ducking with the original music curve and return one undoable edit.
/// Pass the music clip from the same snapshot used for preview.
pub fn command(
    music: &Clip,
    spans: &[(f64, f64)],
    settings: &Settings,
) -> Result<Option<Command>, &'static str> {
    let Settings {
        reduction_db,
        attack,
        release,
        merge_gap,
    } = *settings;
    if [reduction_db, attack, release, merge_gap]
        .iter()
        .any(|v| !v.is_finite() || *v < 0.0)
        || music.duration <= 0.0
        || attack == 0.0
        || release == 0.0
    {
        return Err("Invalid ducking settings");
    }
    let spans = merge_spans(spans, merge_gap.max(attack + release));
    if reduction_db == 0.0
        || !spans
            .iter()
            .any(|&(a, b)| a < music.start + music.duration && b > music.start)
    {
        return Ok(None);
    }
    let property = KeyProperty::Volume;
    let original: Vec<_> = music.keys_on(property).collect();
    if original
        .iter()
        .any(|key| key.ease != KeyEase::LINEAR || !key.curve.is_default())
    {
        return Err(
            "This music has eased volume keys that cannot be ducked without changing their curve",
        );
    }
    let fraction = |t: f64| ((t - music.start) / music.duration).clamp(0.0, 1.0);
    let mut times: Vec<_> = original.iter().map(|key| key.at).collect();
    times.extend([0.0, 1.0]);
    for &(a, b) in &spans {
        times.extend([a - attack, a, b, b + release].map(fraction));
    }
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
    let scale = 10_f64.powf(-reduction_db / 20.0);
    let mut keys = Vec::with_capacity(times.len());
    for at in times {
        let t = music.start + at * music.duration;
        let amount = spans
            .iter()
            .map(|&(a, b)| {
                ((t - a + attack) / attack)
                    .min((b + release - t) / release)
                    .clamp(0.0, 1.0)
            })
            .fold(0.0, f64::max);
        keys.push(ParamKey {
            at,
            value: music.value_at(property, at) * (1.0 - amount * (1.0 - scale)),
            ease: KeyEase::LINEAR,
        });
    }
    Ok(Some(Command::UpdateClip {
        clip_id: music.id.clone(),
        patch: crate::commands::ClipPatch {
            volume_keys: Some(keys),
            ..Default::default()
        },
    }))
}
