// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic local reference remake.
//!
//! Maps the *verifiable numeric* part of a whole-reference profile (shot
//! length quartiles, cut density, third-by-third pacing, measured BPM) onto
//! the project's own footage, then adds transitions at the mapped cuts.
//! Reference pictures, audio, dialogue, captions and exact grades are never
//! copied, and every claim is bounded by the sampling grid's coverage.

use crate::candidate::Candidate;
use crate::recipe::{Recipe, Transitions};
use concat_project::model::{BookmarkColor, ClipKind};
use concat_project::shorts::Span;
use concat_project::{Command, Project};
use serde::Deserialize;

/// The JSON-compatible subset of `concat_host::reference_profile::ReferenceProfile`
/// that a remake may legally use. Deserialize it from `serde_json::to_value(profile)`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemakeProfile {
    pub coverage: String,
    pub overall: Pace,
    pub thirds: Option<[Pace; 3]>,
    pub shot_lengths_us: ShotLengthsUs,
    #[serde(default)]
    pub audio: AudioProfile,
    #[serde(default)]
    pub tone: Option<ToneSummary>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pace {
    pub start_us: u64,
    pub end_us: u64,
    pub sample_count: u64,
    pub cut_count: usize,
    pub cuts_per_minute: f64,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotLengthsUs {
    pub min: u64,
    pub p25: u64,
    pub median: u64,
    pub mean: u64,
    pub p75: u64,
    pub max: u64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AudioProfile {
    NoAudio,
    #[default]
    Unavailable,
    Measured {
        #[serde(default)]
        bpm: Option<f64>,
        #[serde(default)]
        beat_count: usize,
    },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToneSummary {
    pub mean_frame_luma: u16,
    pub mean_frame_contrast: u16,
    pub mean_rgb_spread: u16,
}

/// One whole, locally verified source interval available for the remake.
#[derive(Clone, Debug)]
pub struct SourceShot {
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, Default)]
pub struct RemakeOptions {
    pub target_seconds: f64,
    /// Optional explicit transition package; resolved through `Transitions::resolve`.
    pub transition: Option<String>,
    pub recipe: Option<Recipe>,
    /// Locally detected beats on the target timeline, ascending.
    pub beats: Vec<f64>,
}

#[derive(Clone, Debug)]
pub struct RemakeReport {
    pub candidate: Candidate,
    /// Mapped target durations in seconds, in timeline order.
    pub shot_lengths: Vec<f64>,
    /// 0..=1 agreement with the reference's cut density.
    pub pacing_match: f64,
    pub transition_count: usize,
    pub third_shots: [usize; 3],
    pub limitations: Vec<String>,
}

fn clamp(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

/// Build a separate remake candidate on a new timeline.
pub fn remake(
    profile: &RemakeProfile,
    project: &Project,
    sources: &[SourceShot],
    options: &RemakeOptions,
) -> Result<RemakeReport, String> {
    if profile.coverage != "fullGrid" {
        return Err("参考片采样未覆盖全片，不能做节奏复作，请重新分析。".into());
    }
    let median_s = profile.shot_lengths_us.median as f64 / 1_000_000.0;
    let p25_s = profile.shot_lengths_us.p25 as f64 / 1_000_000.0;
    let p75_s = profile.shot_lengths_us.p75 as f64 / 1_000_000.0;
    if !(0.1..=60.0).contains(&median_s) || p25_s > median_s || median_s > p75_s {
        return Err("参考镜头分位统计不合法。".into());
    }
    if !(1.0..=300.0).contains(&options.target_seconds) || !options.target_seconds.is_finite() {
        return Err("目标时长须在 1 到 300 秒之间。".into());
    }
    if !(2..=200).contains(&sources.len())
        || sources.iter().any(|s| !s.start.is_finite() || !s.end.is_finite()
            || s.start < 0.0 || s.end <= s.start || s.end - s.start > 120.0)
        || sources.windows(2).any(|pair| pair[0].end > pair[1].start + 1e-6)
    {
        return Err("可用自有镜头证据不足或区间越界。".into());
    }
    if options.beats.iter().any(|b| !b.is_finite() || *b < 0.0)
        || options.beats.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err("节拍证据不合法。".into());
    }

    // Number of shots follows the measured median, bounded by source supply.
    let wanted = (options.target_seconds / median_s).round() as usize;
    let count = clamp(wanted as f64, 2.0, sources.len().min(60) as f64) as usize;
    let mut lengths = Vec::with_capacity(count);
    for i in 0..count {
        let progress = (i as f64 + 0.5) / count as f64;
        let third = (progress * 3.0).floor() as usize;
        let third = third.min(2);
        let mut target = median_s;
        if let Some(thirds) = &profile.thirds {
            let pace = thirds[third];
            if pace.sample_count > 0 && pace.end_us > pace.start_us {
                let span = (pace.end_us - pace.start_us) as f64 / 1_000_000.0;
                let expected = pace.cut_count + 1;
                if expected > 0 {
                    target = clamp(span / expected as f64, p25_s, p75_s);
                }
            }
        }
        lengths.push(clamp(target, 0.5, 8.0));
    }
    let sum: f64 = lengths.iter().sum();
    if sum > 0.0 {
        let scale = options.target_seconds / sum;
        for length in &mut lengths {
            *length = clamp(*length * scale, 0.5, 8.0);
        }
    }

    // Pick the closest unused whole source shot for each mapped length.
    let mut used = vec![false; sources.len()];
    let mut chosen: Vec<(SourceShot, f64)> = Vec::with_capacity(count);
    for &desired in &lengths {
        let best = sources
            .iter()
            .enumerate()
            .filter(|&(i, _)| !used[i])
            .min_by(|(a_i, a), (b_i, b)| {
                let a_gap = ((a.end - a.start) - desired).abs()
                    + if (a.end - a.start) < desired * 0.5 { 10.0 } else { 0.0 };
                let b_gap = ((b.end - b.start) - desired).abs()
                    + if (b.end - b.start) < desired * 0.5 { 10.0 } else { 0.0 };
                a_gap.total_cmp(&b_gap).then_with(|| a_i.cmp(b_i))
            });
        let Some((index, shot)) = best else {
            return Err("自有镜头数量不足以完成该节奏复作，请减少目标时长或补充素材。".into());
        };
        used[index] = true;
        chosen.push((shot.clone(), desired));
    }

    let total: f64 = chosen.iter().map(|(shot, _)| shot.end - shot.start).sum();
    let actual_cpm = if total > 0.0 {
        (chosen.len().saturating_sub(1) as f64) / total * 60.0
    } else {
        0.0
    };
    let ref_cpm = profile.overall.cuts_per_minute.max(0.0);
    let pacing_match = clamp(
        1.0 - (actual_cpm - ref_cpm).abs() / ref_cpm.max(actual_cpm).max(1.0),
        0.0,
        1.0,
    );

    build_report(profile, project, options, chosen, pacing_match)
}

fn build_report(
    profile: &RemakeProfile,
    project: &Project,
    options: &RemakeOptions,
    chosen: Vec<(SourceShot, f64)>,
    pacing_match: f64,
) -> Result<RemakeReport, String> {
    let mut offset = 0.0;
    let mut lengths = Vec::with_capacity(chosen.len());
    let mut clips = Vec::new();
    let mut audio_assets = Vec::new();
    let mut marks = Vec::new();
    let mut transitions = Vec::new();
    let mut third_shots = [0usize; 3];

    for (position, (shot, desired)) in chosen.iter().enumerate() {
        let duration = shot.end - shot.start;
        let range = (shot.start, shot.end);
        if crate::highlights::highlight_sources_in(project, range, range).is_none() {
            return Err("映射的源区间缺少完整画音覆盖。".into());
        }
        let entries = crate::highlights::range_design_clips(
            project,
            Span { start: shot.start, end: shot.end },
            offset,
        )?;
        for entry in &entries {
            let clip = &entry.clip;
            if matches!(clip.kind, ClipKind::Video | ClipKind::Audio)
                && clip.muted != Some(true)
                && clip.volume > 0.0
                && project.media_by_id(&clip.media_id).is_some_and(|item| item.has_audio || clip.kind == ClipKind::Audio)
                && !audio_assets.contains(&clip.media_id)
            {
                audio_assets.push(clip.media_id.clone());
            }
        }
        clips.extend(entries);
        lengths.push((duration * 100.0).round() / 100.0);
        let bucket = ((offset / options.target_seconds.max(0.001)) * 3.0).floor() as usize;
        third_shots[bucket.min(2)] += 1;
        marks.push(Command::CreateBookmark {
            at: offset,
            label: format!("复作镜头 {} · 目标 {desired:.2}s", position + 1),
            color: BookmarkColor::Default,
            chapter: false,
        });
        if position > 0 {
            let on_beat = options.beats.iter().any(|beat| (beat - offset).abs() <= 0.08);
            let (id, span) = if on_beat {
                ("concat.push".to_owned(), 0.3)
            } else {
                options
                    .transition
                    .as_deref()
                    .and_then(Transitions::resolve)
                    .or_else(|| {
                        options.recipe.as_ref().and_then(|recipe| {
                            recipe
                                .transitions
                                .on_scene_change
                                .as_deref()
                                .and_then(Transitions::resolve)
                                .or_else(|| Transitions::resolve(&recipe.transitions.default))
                        })
                    })
                    .unwrap_or_else(|| ("concat.dissolve".to_owned(), 0.3))
            };
            transitions.push(Command::AddTransitionClip {
                track_id: None,
                start: offset,
                duration: Some(span),
                transition_id: id,
                name: "Reference remake".into(),
            });
        }
        offset += duration;
    }

    let mut commands = vec![
        Command::AddTimeline,
        Command::InsertDesignClips { clips, start: 0.0 },
    ];
    commands.extend(marks);
    commands.extend(transitions.iter().cloned());

    let transition_count = transitions.len();
    let bpm = match &profile.audio {
        AudioProfile::Measured { bpm: Some(bpm), .. } => Some(*bpm),
        _ => None,
    };
    let mut limitations = vec![
        "仅映射参考片全片采样的镜头中位长度、四分量、切点密度与三等分节奏。".to_owned(),
        "采样网格不代表帧精确剪切，不复制参考画面、声音、字幕、语义或精确调色。".to_owned(),
        "参考音频一律不复用；复作候选独立于原时间线，采用前请预演核对。".to_owned(),
    ];
    if let Some(bpm) = bpm {
        limitations.push(format!(
            "已测得参考节拍 {bpm:.1} BPM；仅在目标时间线已有本地节拍时用于 ±0.08s 转场对齐，不推断音画同步。"
        ));
    }
    let mut candidate = Candidate::new(
        "local-reference-remake",
        "本地参考完整复作 · 节奏与转场",
        commands,
    );
    let extra = if transition_count > 0 {
        format!("切点处按节拍或风格放置 {transition_count} 处转场；")
    } else {
        String::new()
    };
    candidate.rationale = format!(
        "按参考中位镜头 {:.2}s 与 {} 切/分钟映射为 {} 段自有镜头，约 {offset:.1}s，节奏吻合度 {:.0}%。{extra}{}",
        profile.shot_lengths_us.median as f64 / 1_000_000.0,
        profile.overall.cuts_per_minute,
        chosen.len(),
        pacing_match * 100.0,
        limitations.join(" ")
    );
    candidate.audio_assets = audio_assets;

    Ok(RemakeReport {
        candidate,
        shot_lengths: lengths,
        pacing_match,
        transition_count,
        third_shots,
        limitations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::Editor;
    use concat_project::model::{Clip, MediaItem, MediaKind};
    use serde_json::json;

    fn profile() -> RemakeProfile {
        serde_json::from_str(r#"{
            "coverage": "fullGrid",
            "overall": {"startUs":0,"endUs":60000000,"sampleCount":600,"cutCount":15,"cutsPerMinute":15.0},
            "thirds": [
                {"startUs":0,"endUs":20000000,"sampleCount":200,"cutCount":5,"cutsPerMinute":15.0},
                {"startUs":20000000,"endUs":40000000,"sampleCount":200,"cutCount":5,"cutsPerMinute":15.0},
                {"startUs":40000000,"endUs":60000000,"sampleCount":200,"cutCount":5,"cutsPerMinute":15.0}
            ],
            "shotLengthsUs": {"min":1000000,"p25":2000000,"median":3000000,"mean":3000000,"p75":4000000,"max":6000000},
            "audio": {"status":"measured","bpm":120.0,"beatCount":120}
        }"#).unwrap()
    }

    fn fixture() -> Project {
        let mut project = Project::new();
        let timeline = project.active_mut();
        let track = timeline.tracks[2].id.clone();
        let mut video = Clip::blank("v1", &track, ClipKind::Video, "source", 0.0, 30.0);
        video.media_id = "m1".into();
        timeline.clips.push(std::sync::Arc::new(video));
        project.media.push(MediaItem {
            id: "m1".into(), path: "source.mp4".into(), name: "source".into(),
            kind: MediaKind::Video, duration: Some(30.0), width: Some(1280),
            height: Some(720), has_audio: true, ..Default::default()
        });
        project
    }

    fn sources(n: usize, length: f64) -> Vec<SourceShot> {
        (0..n)
            .map(|i| SourceShot { start: i as f64 * (length + 0.2), end: i as f64 * (length + 0.2) + length })
            .collect()
    }

    #[test]
    fn rejects_partial_coverage_and_bad_targets() {
        let project = fixture();
        let mut p = profile();
        p.coverage = "partial".into();
        assert!(remake(&p, &project, &sources(10, 3.0), &RemakeOptions { target_seconds: 12.0, ..Default::default() }).is_err());
        let p = profile();
        for target in [0.5, 301.0, f64::NAN] {
            assert!(remake(&p, &project, &sources(10, 3.0), &RemakeOptions { target_seconds: target, ..Default::default() }).is_err());
        }
    }

    #[test]
    fn maps_median_pace_and_emits_transitions() {
        let project = fixture();
        let p = profile();
        let options = RemakeOptions {
            target_seconds: 12.0,
            transition: Some("a 0.25 s wipe".into()),
            beats: vec![3.0, 6.0],
            ..Default::default()
        };
        let report = remake(&p, &project, &sources(8, 3.0), &options).unwrap();
        assert_eq!(report.shot_lengths.len(), 4);
        assert_eq!(report.transition_count, 3);
        assert_eq!(report.third_shots.iter().sum::<usize>(), 4);
        assert!(report.pacing_match > 0.9);
        assert!(report.candidate.commands.iter().any(|cmd| matches!(
            cmd, Command::AddTransitionClip { transition_id, start, duration, .. }
                if transition_id == "concat.push" && *start == 3.0 && *duration == Some(0.3)
        )));
        assert!(report.candidate.commands.iter().any(|cmd| matches!(
            cmd, Command::AddTransitionClip { transition_id, duration, .. }
                if transition_id == "concat.linear-wipe" && *duration == Some(0.25)
        )));
        assert!(report.limitations.iter().any(|line| line.contains("120.0 BPM")));
        assert!(report.candidate.rationale.contains("不复制参考画面"));

        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        editor.apply(report.candidate.as_batch()).unwrap();
        assert_eq!(editor.project().timelines[0], before.timelines[0]);
        assert_eq!(editor.project().active().duration(), 12.0);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn limited_sources_cap_shot_count_without_padding() {
        let project = fixture();
        let p = profile();
        let report = remake(&p, &project, &sources(2, 3.0), &RemakeOptions {
            target_seconds: 30.0,
            ..Default::default()
        }).unwrap();
        assert_eq!(report.shot_lengths.len(), 2);
        assert_eq!(report.transition_count, 1);
        assert!(report.candidate.rationale.contains("2 段自有镜头"));
    }
}
