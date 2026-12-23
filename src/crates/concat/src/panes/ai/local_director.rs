// SPDX-License-Identifier: AGPL-3.0-or-later

//! Builds local, deterministic evidence for the two local AI commands:
//! `/语义导演` and `/参考片学习`. All numbers come from already-computed
//! host caches; nothing here reads media files or contacts a model.

use std::path::Path;

use concat_autoedit::highlights::DialogueCue;
use concat_autoedit::multimodal_director::{MultimodalEvidence, ShotEvidence};
use concat_autoedit::reference_remake::{RemakeProfile, SourceShot};
use concat_project::model::ClipKind;
use concat_project::Project;

fn timeline_span(
    clip: &concat_project::model::Clip,
    source_us: u64,
) -> Option<f64> {
    let speed = if clip.speed.is_finite() && clip.speed > 0.0 { clip.speed } else { 1.0 };
    let source_start_us = (clip.source_start * 1_000_000.0).ceil();
    let source_end_us = ((clip.source_start + clip.duration * speed) * 1_000_000.0).floor();
    let source = source_us as f64;
    if !source_start_us.is_finite() || !source_end_us.is_finite()
        || source < source_start_us || source > source_end_us {
        return None;
    }
    let at = clip.start + (source / 1_000_000.0 - clip.source_start) / speed;
    Some(at.clamp(clip.start, clip.start + clip.duration))
}

fn mapped_beats(project: &Project, folder: &Path) -> Vec<f64> {
    let mut beats = Vec::new();
    let timeline = project.active();
    for clip in &timeline.clips {
        if !matches!(clip.kind, ClipKind::Video | ClipKind::Audio) || clip.muted == Some(true) {
            continue;
        }
        let Some(item) = project.media_by_id(&clip.media_id) else { continue };
        let source = Path::new(&item.path);
        let Some(probe) = concat_host::material_index::cached_probe(folder, &item.id, source) else { continue };
        let Some(audio) = concat_host::material_index::cached_audio(folder, &probe) else { continue };
        for us in &audio.beats_us {
            if let Some(at) = timeline_span(clip, *us) {
                beats.push(at);
            }
        }
    }
    beats.sort_by(|a, b| a.total_cmp(b));
    beats.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    beats.truncate(2000);
    beats
}

fn windows(project: &Project) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = project.active().clips.iter()
        .filter(|clip| matches!(clip.kind, ClipKind::Video | ClipKind::Audio)
            && clip.muted != Some(true) && clip.duration > 0.1)
        .map(|clip| (clip.start, clip.start + clip.duration))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut boundaries: Vec<f64> = spans.iter().flat_map(|&(start, end)| [start, end]).collect();
    boundaries.sort_by(f64::total_cmp);
    boundaries.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let mut windows = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if !spans.iter().any(|&(a, b)| a <= start && b >= end) { continue; }
        let mut at = start;
        while at < end - 0.1 && windows.len() < 200 {
            let stop = (at + 30.0).min(end);
            windows.push((at, stop));
            at = stop;
        }
        if windows.len() >= 200 { break; }
    }
    windows
}

/// Ordered, non-overlapping 0.1–30 s intervals covering the active timeline,
/// annotated with the host's already-measured local signals.
pub(crate) fn semantic_evidence(
    project: &Project,
    folder: &Path,
    cues: &[DialogueCue],
    goal: &str,
) -> Result<MultimodalEvidence, String> {
    let windows = windows(project);
    if windows.len() < 2 {
        return Err("当前时间线至少需要 2 段已分析的视频或音频，才能做本地语义导演。".into());
    }
    let timeline = project.active();
    let mut shots = Vec::with_capacity(windows.len());
    for (start, end) in windows {
        let best = timeline.clips.iter()
            .filter(|clip| matches!(clip.kind, ClipKind::Video | ClipKind::Audio)
                && clip.muted != Some(true)
                && clip.start < end && clip.start + clip.duration > start)
            .max_by(|a, b| {
                let overlap = |c: &concat_project::model::Clip| {
                    ((c.start + c.duration).min(end) - c.start.max(start)).max(0.0)
                };
                overlap(a).total_cmp(&overlap(b))
            });
        let mut row = ShotEvidence {
            start,
            end,
            ..Default::default()
        };
        if let Some(clip) = best {
            if let Some(item) = project.media_by_id(&clip.media_id) {
                let source = Path::new(&item.path);
                if let Some(probe) = concat_host::material_index::cached_probe(folder, &item.id, source) {
                    let speed = if clip.speed.is_finite() && clip.speed > 0.0 { clip.speed } else { 1.0 };
                    let source_start_us = ((clip.source_start + (start - clip.start) * speed) * 1_000_000.0).max(0.0) as u64;
                    let source_end_us = ((clip.source_start + (end - clip.start) * speed) * 1_000_000.0).max(0.0) as u64;
                    let visual = concat_host::material_index::cached_visual(folder, &item.id, source);
                    let audio = concat_host::material_index::cached_audio(folder, &probe);
                    if let Some(visual) = &visual {
                        if let Some(tone) = &visual.tone_summary {
                            row.luma = tone.mean_frame_luma as f64;
                            row.contrast = tone.mean_frame_contrast as f64;
                        }
                        let fingerprints: Vec<u64> = visual.shots.iter()
                            .filter(|shot| shot.end_us > source_start_us && shot.start_us < source_end_us)
                            .filter_map(|shot| shot.fingerprint)
                            .collect();
                        if fingerprints.len() >= 2 {
                            let distance: u64 = fingerprints.windows(2)
                                .map(|pair| (pair[0] ^ pair[1]).count_ones() as u64)
                                .sum();
                            row.motion = (distance as f64 / (fingerprints.len() - 1) as f64 / 64.0).clamp(0.0, 1.0);
                        }
                        row.low_quality = visual.quality_flags.iter().any(|flag| {
                            matches!(flag.code.as_str(), "dark" | "freeze")
                                && flag.end_us > source_start_us && flag.start_us < source_end_us
                        });
                    }
                    if let Some(audio) = &audio {
                        row.audio_rms = audio.sample_peak.unwrap_or(0.0).clamp(0.0, 1.0);
                    }
                }
            }
        }
        let caption: String = cues.iter()
            .filter(|cue| cue.start < end && cue.end > start
                && cue.start + (cue.end - cue.start) * 0.5 >= start
                && cue.start + (cue.end - cue.start) * 0.5 <= end)
            .map(|cue| cue.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        row.caption = (!caption.is_empty()).then(|| caption.chars().take(200).collect());
        shots.push(row);
    }
    Ok(MultimodalEvidence {
        shots,
        beats: mapped_beats(project, folder),
        goal: goal.to_owned(),
    })
}

/// Validated reference profile plus whole, local source intervals for a remake.
pub(crate) fn remake_inputs(
    project: &Project,
    folder: &Path,
) -> Result<(RemakeProfile, Vec<SourceShot>, Vec<f64>), String> {
    let value = crate::openfilm::reference_compare::current_profile()
        .ok_or("请先分析完整参考片，再执行本地参考片学习。")?;
    let profile: RemakeProfile = serde_json::from_value(value)
        .map_err(|_| "参考片分析结果格式不兼容，请重新分析参考片。".to_owned())?;
    let mut sources: Vec<(f64, f64)> = Vec::new();
    let mut seen: Vec<(&str, u64, u64)> = Vec::new();
    for clip in &project.active().clips {
        if !matches!(clip.kind, ClipKind::Video) || clip.muted == Some(true) {
            continue;
        }
        let Some(item) = project.media_by_id(&clip.media_id) else { continue };
        let source = Path::new(&item.path);
        let Some(visual) = concat_host::material_index::cached_visual(folder, &item.id, source) else { continue };
        for shot in &visual.shots {
            let Some(start) = timeline_span(clip, shot.start_us) else { continue };
            let Some(end) = timeline_span(clip, shot.end_us) else { continue };
            let length = end - start;
            if !(0.1..=120.0).contains(&length) { continue; }
            let key = (item.path.as_str(), shot.start_us, shot.end_us);
            if seen.contains(&key) { continue; }
            seen.push(key);
            sources.push((start, end));
        }
    }
    sources.sort_by(|a, b| a.0.total_cmp(&b.0));
    sources.truncate(200);
    let sources: Vec<SourceShot> = sources.into_iter()
        .map(|(start, end)| SourceShot { start, end })
        .collect();
    if sources.len() < 2 {
        return Err("自有素材缺少已分析镜头，请先分析素材或补充片段。".into());
    }
    Ok((profile, sources, mapped_beats(project, folder)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_clips_keep_distinct_director_windows() {
        let mut project = Project::new();
        let timeline = project.active_mut();
        let track = timeline.tracks[2].id.clone();
        for (id, start) in [("a", 0.0), ("b", 2.0)] {
            let clip = concat_project::model::Clip::blank(id, &track, ClipKind::Video, id, start, 2.0);
            timeline.clips.push(std::sync::Arc::new(clip));
        }
        assert_eq!(windows(&project), vec![(0.0, 2.0), (2.0, 4.0)]);
    }

    #[test]
    fn timeline_span_respects_speed_and_in_point() {
        let clip = concat_project::model::Clip {
            start: 4.0,
            duration: 5.0,
            source_start: 2.0,
            speed: 2.0,
            ..Default::default()
        };
        assert_eq!(timeline_span(&clip, 1_999_999), None);
        assert_eq!(timeline_span(&clip, 2_000_000), Some(4.0));
        assert_eq!(timeline_span(&clip, 12_000_000), Some(9.0));
        assert_eq!(timeline_span(&clip, 12_000_001), None);
    }
}
