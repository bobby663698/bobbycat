// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local, deterministic multimodal semantic director.
//!
//! Turns already-computed local evidence (frames, motion, audio level, beat
//! times, timed captions and quality flags) into a separate editorial
//! candidate. No model, network, path, or invented fact is involved: every
//! selected interval is an existing whole span of the active timeline with
//! verified picture and sound coverage.

use crate::candidate::Candidate;
use crate::recipe::{Recipe, Transitions};
use concat_project::model::{BookmarkColor, ClipKind};
use concat_project::shorts::Span;
use concat_project::{Command, Project};
use serde::{Deserialize, Serialize};

/// One locally measured shot/caption window. All numbers are already computed
/// by the host; this module never reads media files.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotEvidence {
    pub start: f64,
    pub end: f64,
    /// Mean decoded luma on a 0..255 scale.
    #[serde(default)]
    pub luma: f64,
    /// Within-frame luma contrast on a 0..255 scale.
    #[serde(default)]
    pub contrast: f64,
    /// Normalized frame-to-frame motion, 0..=1.
    #[serde(default)]
    pub motion: f64,
    /// Source audio RMS, normalized 0..=1.
    #[serde(default)]
    pub audio_rms: f64,
    /// Exact timed caption text on this interval, if any.
    #[serde(default)]
    pub caption: Option<String>,
    /// Locally flagged dark or frozen interval; never chosen as a hook.
    #[serde(default)]
    pub low_quality: bool,
}

/// Bounded local evidence for one directorial pass.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultimodalEvidence {
    pub shots: Vec<ShotEvidence>,
    /// Beat times in seconds on the active timeline, ascending.
    #[serde(default)]
    pub beats: Vec<f64>,
    /// Editorial objective, shown in the rationale; never executed as text.
    #[serde(default)]
    pub goal: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Hook,
    Context,
    Development,
    Conclusion,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Hook => "开场",
            Self::Context => "背景",
            Self::Development => "展开",
            Self::Conclusion => "结尾",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Beat {
    pub role: Role,
    pub start: f64,
    pub end: f64,
    pub score: f64,
    pub caption: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MultimodalPlan {
    pub candidate: Candidate,
    pub beats: Vec<Beat>,
    pub transitions: usize,
}

/// Reject evidence that is malformed, unbounded, or too small to cut.
pub fn validate(evidence: &MultimodalEvidence) -> Result<(), String> {
    if evidence.shots.len() < 2 || evidence.shots.len() > 200 {
        return Err("需 2 至 200 段本地镜头证据。".into());
    }
    if evidence.goal.chars().count() > 400 {
        return Err("目标描述过长。".into());
    }
    let mut previous_end = 0.0;
    for shot in &evidence.shots {
        if !shot.start.is_finite() || !shot.end.is_finite() || shot.start < 0.0
            || !shot.end.is_finite() || shot.end <= shot.start
            || shot.start < previous_end - 1e-6
            || shot.end - shot.start > 30.0
            || !shot.luma.is_finite() || !shot.contrast.is_finite()
            || !shot.motion.is_finite() || !shot.audio_rms.is_finite()
        {
            return Err("镜头证据的时间或数值越界。".into());
        }
        if let Some(text) = &shot.caption {
            if text.chars().count() > 200 || text.chars().any(char::is_control) {
                return Err("字幕证据含非法字符或过长。".into());
            }
        }
        previous_end = shot.end;
    }
    if evidence.beats.len() > 2000
        || evidence.beats.windows(2).any(|pair| pair[0] >= pair[1])
        || evidence.beats.iter().any(|beat| !beat.is_finite() || *beat < 0.0)
    {
        return Err("节拍证据不合法。".into());
    }
    Ok(())
}

/// Score one shot from local evidence only. Caption keyword matches weigh
/// most; motion, contrast and audio level break ties; flagged shots are
/// penalized and never allowed to lead.
pub fn score(shot: &ShotEvidence, goal: &str) -> f64 {
    let goal: String = goal.chars().filter(|c| !c.is_whitespace()).collect();
    let mut keyword_hits = 0usize;
    if let Some(caption) = &shot.caption {
        let clean: String = caption.chars().filter(|c| !c.is_whitespace()).collect();
        for pair in goal.as_bytes().windows(2) {
            if clean.as_bytes().windows(2).any(|w| w == pair) {
                keyword_hits += 1;
            }
        }
    }
    let caption_bonus = (keyword_hits.min(8) as f64) * 0.4
        + if shot.caption.is_some() { 0.5 } else { 0.0 };
    let visual = shot.motion.clamp(0.0, 1.0) * 1.2
        + (shot.contrast.clamp(0.0, 255.0) / 255.0) * 0.5
        + (1.0 - (shot.luma.clamp(0.0, 255.0) - 128.0).abs() / 128.0) * 0.3;
    let sound = shot.audio_rms.clamp(0.0, 1.0) * 0.5;
    let penalty = if shot.low_quality { 4.0 } else { 0.0 };
    ((caption_bonus + visual + sound - penalty) * 1000.0).round() / 1000.0
}

/// Choose 2..=12 non-overlapping, ascending whole shots covering editorial
/// roles from hook to conclusion. Deterministic: highest score wins within
/// the role's allowed time window, then time order is restored.
pub fn select(evidence: &MultimodalEvidence) -> Result<Vec<Beat>, String> {
    validate(evidence)?;
    let usable: Vec<(usize, &ShotEvidence)> = evidence
        .shots
        .iter()
        .enumerate()
        .filter(|(_, shot)| !shot.low_quality || evidence.shots.iter().filter(|s| !s.low_quality).count() < 2)
        .collect();
    if usable.len() < 2 {
        return Err("缺少至少两段可用镜头证据。".into());
    }
    let scored: Vec<(usize, f64)> = usable
        .iter()
        .map(|&(index, shot)| (index, score(shot, &evidence.goal)))
        .collect();
    let total = evidence.shots.last().map(|s| s.end).unwrap_or(0.0);
    let mid = total / 2.0;

    let mut chosen: Vec<usize> = Vec::new();
    // Hook: best non-flagged shot in the first half.
    let hook = scored
        .iter()
        .filter(|&&(i, _)| !evidence.shots[i].low_quality && evidence.shots[i].start < mid)
        .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
        .or_else(|| scored.iter().max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0))))
        .map(|&(i, _)| i)
        .ok_or("没有可用开场镜头。")?;
    chosen.push(hook);
    // Conclusion: best shot after the hook, preferring the second half.
    let conclusion = scored
        .iter()
        .filter(|&&(i, _)| i > hook && !evidence.shots[i].low_quality)
        .max_by(|a, b| {
            (a.1 + if evidence.shots[a.0].start >= mid { 1.0 } else { 0.0 })
                .total_cmp(&(b.1 + if evidence.shots[b.0].start >= mid { 1.0 } else { 0.0 }))
                .then_with(|| b.0.cmp(&a.0))
        })
        .map(|&(i, _)| i)
        .ok_or("没有可用结尾镜头。")?;
    chosen.push(conclusion);

    // Fill up to 12 with the highest remaining scores, then restore time order.
    let mut remaining: Vec<usize> = scored
        .iter()
        .map(|&(i, _)| i)
        .filter(|i| !chosen.contains(i))
        .collect();
    remaining.sort_by(|&a, &b| {
        scored[b].1.total_cmp(&scored[a].1).then_with(|| a.cmp(&b))
    });
    for index in remaining {
        if chosen.len() >= 12 {
            break;
        }
        let duration: f64 = chosen.iter().map(|&i| evidence.shots[i].end - evidence.shots[i].start).sum();
        if duration + (evidence.shots[index].end - evidence.shots[index].start) > 300.0 {
            continue;
        }
        chosen.push(index);
    }
    chosen.sort_unstable();
    let last = chosen.len() - 1;
    Ok(chosen
        .into_iter()
        .enumerate()
        .map(|(position, index)| {
            let shot = &evidence.shots[index];
            let role = if position == 0 {
                Role::Hook
            } else if position == last {
                Role::Conclusion
            } else if position <= last / 2 {
                Role::Context
            } else {
                Role::Development
            };
            Beat {
                role,
                start: shot.start,
                end: shot.end,
                score: score(shot, &evidence.goal),
                caption: shot.caption.clone(),
            }
        })
        .collect())
}

fn transition_at(
    cut: f64,
    beats: &[f64],
    recipe: Option<&Recipe>,
) -> (String, f64) {
    let on_beat = beats.iter().any(|beat| (beat - cut).abs() <= 0.08);
    if on_beat {
        return ("concat.push".into(), 0.3);
    }
    if let Some(recipe) = recipe {
        if let Some(custom) = recipe
            .transitions
            .on_scene_change
            .as_deref()
            .and_then(Transitions::resolve)
        {
            return custom;
        }
        if let Some(default) = Transitions::resolve(&recipe.transitions.default) {
            return default;
        }
    }
    ("concat.dissolve".into(), 0.3)
}

/// Build a separate editorial candidate from local multimodal evidence.
/// The source timeline and its audio are never modified.
pub fn plan(
    project: &Project,
    evidence: &MultimodalEvidence,
    recipe: Option<&Recipe>,
) -> Result<MultimodalPlan, String> {
    let beats = select(evidence)?;
    let timeline = project.active();
    let mut offset = 0.0;
    let mut clips = Vec::new();
    let mut marks = Vec::new();
    let mut transitions = Vec::new();

    for (position, beat) in beats.iter().enumerate() {
        let range = (beat.start, beat.end);
        let overlap = timeline.clips.iter().any(|clip| {
            clip.kind == ClipKind::Text
                && timeline.track(&clip.track_id).is_some_and(|track| track.visible)
                && clip.start < range.1
                && clip.start + clip.duration > range.0
                && (clip.start < range.0 || clip.start + clip.duration > range.1)
        });
        if overlap || crate::highlights::highlight_sources_in(project, range, range).is_none() {
            return Err("所选区间缺少完整画音覆盖或截断了可见文字。".into());
        }
        let span = Span { start: beat.start, end: beat.end };
        clips.extend(crate::highlights::range_design_clips(project, span, offset)?);
        let label = match &beat.caption {
            Some(text) => format!("{}：{}", beat.role.label(), text.chars().take(64).collect::<String>()),
            None => format!("{}：{:.1}s–{:.1}s", beat.role.label(), beat.start, beat.end),
        };
        marks.push(Command::CreateBookmark {
            at: offset,
            label,
            color: BookmarkColor::Default,
            chapter: true,
        });
        if position > 0 {
            let (id, duration) = transition_at(offset, &evidence.beats, recipe);
            transitions.push(Command::AddTransitionClip {
                track_id: None,
                start: offset,
                duration: Some(duration),
                transition_id: id,
                name: "Semantic cut".into(),
            });
        }
        offset += beat.end - beat.start;
    }
    if clips.is_empty() {
        return Err("没有可采纳的片段。".into());
    }
    let mut audio_assets = Vec::new();
    for entry in &clips {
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
    let mut commands = vec![Command::AddTimeline, Command::InsertDesignClips { clips, start: 0.0 }];
    commands.extend(marks);
    commands.extend(transitions.iter().cloned());
    let mut candidate = Candidate::new("multimodal-director", "多模态语义导演：本地证据成片", commands);
    candidate.audio_assets = audio_assets;
    let transition_count = transitions.len();
    candidate.rationale = format!(
        "按本地 {} 段镜头的画面亮度/对比/运动、音频电平、节拍与已保存字幕选出 {} 个完整区间，约 {offset:.1} 秒，{} 处切点转场；节拍窗 ±0.08 秒用 concat.push，其余按风格或 concat.dissolve。数值分析不是连续观看或收听，语义角色仅为编排建议，原时间线不动，采用前请核对原画与原声。",
        evidence.shots.len(), beats.len(), transition_count
    );
    Ok(MultimodalPlan { candidate, beats, transitions: transition_count })
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::Editor;
    use concat_project::model::{Clip, MediaItem, MediaKind};
    use serde_json::json;

    fn fixture() -> Project {
        let mut project = Project::new();
        let timeline = project.active_mut();
        let video_track = timeline.tracks[2].id.clone();
        let mut video = Clip::blank("v1", &video_track, ClipKind::Video, "source", 0.0, 12.0);
        video.media_id = "m1".into();
        timeline.clips.push(std::sync::Arc::new(video));
        for (id, text, start) in [("c1", "开场主题", 0.0), ("c2", "展开细节", 4.0), ("c3", "完整结尾", 8.0)] {
            let mut clip = Clip::blank(id, timeline.tracks[4].id.as_str(), ClipKind::Text, text, start, 2.0);
            clip.text = Some(concat_project::model::TextStyle { content: text.into(), ..Default::default() });
            timeline.clips.push(std::sync::Arc::new(clip));
        }
        project.media.push(MediaItem {
            id: "m1".into(), path: "source.mp4".into(), name: "source".into(),
            kind: MediaKind::Video, duration: Some(12.0), width: Some(1280),
            height: Some(720), has_audio: true, ..Default::default()
        });
        project
    }

    fn evidence() -> MultimodalEvidence {
        MultimodalEvidence {
            goal: "突出主题".into(),
            beats: vec![4.0],
            shots: vec![
                ShotEvidence { start: 0.0, end: 2.0, luma: 120.0, contrast: 60.0, motion: 0.4, audio_rms: 0.3, caption: Some("开场主题".into()), low_quality: false },
                ShotEvidence { start: 4.0, end: 6.0, luma: 130.0, contrast: 80.0, motion: 0.7, audio_rms: 0.5, caption: Some("展开细节".into()), low_quality: false },
                ShotEvidence { start: 8.0, end: 10.0, luma: 110.0, contrast: 50.0, motion: 0.3, audio_rms: 0.2, caption: Some("完整结尾".into()), low_quality: false },
            ],
        }
    }

    #[test]
    fn evidence_bounds_reject_bad_numbers_and_overlap() {
        let mut bad = evidence();
        bad.shots[1].start = 1.0;
        assert!(validate(&bad).is_err());
        let mut bad = evidence();
        bad.shots[0].motion = f64::NAN;
        assert!(validate(&bad).is_err());
        let mut bad = evidence();
        bad.shots[0].caption = Some("a".repeat(201));
        assert!(validate(&bad).is_err());
        assert!(validate(&evidence()).is_ok());
    }

    #[test]
    fn selection_orders_roles_and_protects_low_quality_hooks() {
        let mut evidence = evidence();
        evidence.shots[0].low_quality = true;
        evidence.shots[0].motion = 1.0;
        let beats = select(&evidence).unwrap();
        assert_eq!(beats.len(), 2, "flagged shots are excluded entirely");
        assert_eq!(beats[0].role, Role::Hook);
        assert_ne!(beats[0].start, 0.0, "a flagged shot cannot lead");
        assert_eq!(beats[1].role, Role::Conclusion);
        assert!(beats.windows(2).all(|pair| pair[0].end <= pair[1].start));
    }

    #[test]
    fn plan_produces_one_undo_and_beat_aligned_transitions() {
        let project = fixture();
        let mut evidence = evidence();
        evidence.beats = vec![2.0];
        let plan = plan(&project, &evidence, None).unwrap();
        assert_eq!(plan.transitions, 2);
        assert!(plan.candidate.commands.iter().any(|cmd| matches!(
            cmd, Command::AddTransitionClip { transition_id, start, .. }
                if transition_id == "concat.push" && *start == 2.0
        )));
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        editor.apply(plan.candidate.as_batch()).unwrap();
        assert_eq!(editor.project().timelines[0], before.timelines[0]);
        assert_eq!(editor.project().active().duration(), 6.0);
        assert_eq!(editor.project().active().bookmarks.len(), 3);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }
}
