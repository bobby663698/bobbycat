// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read a visible project snapshot. Only the host owning the live editor may
//! submit the resulting batch. Nothing in this module opens or saves a file.

use std::hash::{DefaultHasher, Hash, Hasher};

use concat_project::commands::{CLIP_GROUP_KEY, DesignClip, NewMedia};
use concat_project::editorial::{CaptionMoment, caption_title};
use concat_project::model::{Background, ClipKind, VideoSettings};
use concat_project::shorts::{self, Selection, Span};
use concat_project::{Command, Project, speed, srt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::candidate::ClipCandidate;
use crate::prompts::{Brief, Genre};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Target {
    Vertical,
    Horizontal,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CutRecipe {
    #[serde(default)]
    source: String,
    target: Target,
    genre: Genre,
    soft_min: f64,
    safety_max: f64,
    n_clips: usize,
}

// A JSON socket round trip can change the least significant bit. Only
// comparison keys are rounded. Cuts, quotes and project times stay exact.
fn wire_time(value: f64) -> f64 {
    let key = (value * 1e9).round() / 1e9;
    if key.is_finite() && key != 0.0 {
        key
    } else {
        value
    }
}

fn stamp(mut snapshot: Value) -> String {
    fn normalize(node: &mut Value) {
        match node {
            Value::Array(items) => items.iter_mut().for_each(normalize),
            Value::Object(fields) => fields.values_mut().for_each(normalize),
            Value::Number(n) if n.is_f64() => *node = json!(wire_time(n.as_f64().unwrap())),
            _ => {}
        }
    }
    normalize(&mut snapshot);
    let mut hash = DefaultHasher::new();
    snapshot.to_string().hash(&mut hash);
    format!("{:016x}", hash.finish())
}

fn source_stamp(project: &Project) -> String {
    stamp(json!([project.active(), project.media]))
}

/// Project's tolerant document reader may drop unknown clips. Refuse an
/// incomplete active timeline instead of planning from a partial view.
pub fn from_view(view: Value) -> Result<Project, String> {
    let missing = "当前工程没有完整的活动时间线，请重新读取工程。";
    let id = view["activeTimelineId"].as_str().ok_or(missing)?;
    let active = view["timelines"]
        .as_array()
        .and_then(|tabs| tabs.iter().find(|tab| tab["id"] == id))
        .ok_or(missing)?;
    let expected = stamp(json!([active, view["media"]]));
    let project: Project = serde_json::from_value(view).map_err(|err| err.to_string())?;
    if project.timelines.is_empty() || expected != source_stamp(&project) {
        return Err(missing.into());
    }
    Ok(project)
}

impl CutRecipe {
    // A preview must be possible after reconnecting, without a second,
    // process-local copy of the editor. Recreate the shortlist from this key.
    fn key(&self) -> String {
        format!(
            "{}-{}-{}-{:x}-{:x}-{}",
            self.source,
            json!(self.target).as_str().unwrap(),
            json!(self.genre).as_str().unwrap(),
            wire_time(self.soft_min).to_bits(),
            wire_time(self.safety_max).to_bits(),
            self.n_clips
        )
    }

    fn from_id(id: &str) -> Option<Self> {
        if id.len() > 128 {
            return None;
        }
        let parts: Vec<_> = id.split('-').collect();
        let [source, target, genre, min, max, count, _] = parts.as_slice() else {
            return None;
        };
        Some(Self {
            source: source.to_string(),
            target: serde_json::from_value(json!(target)).ok()?,
            genre: serde_json::from_value(json!(genre)).ok()?,
            soft_min: f64::from_bits(u64::from_str_radix(min, 16).ok()?),
            safety_max: f64::from_bits(u64::from_str_radix(max, 16).ok()?),
            n_clips: count.parse().ok()?,
        })
    }

    fn candidates(&self, project: &Project) -> Result<Vec<ClipCandidate>, String> {
        if !(1..=50).contains(&self.n_clips)
            || !self.soft_min.is_finite()
            || !self.safety_max.is_finite()
            || self.soft_min < 0.0
            || self.safety_max <= 0.0
            || self.soft_min > self.safety_max
        {
            return Err(
                "请指定 1 至 50 个候选，且 0 ≤ soft_min ≤ safety_max，最长时长必须大于零。".into(),
            );
        }
        let timeline = project.active();
        let cues = srt::visible_caption_cues(timeline, |cue| cue.start < cue.end)
            .ok_or("当前时间线没有可引用的字幕。请先转写语音或导入 SRT。")?;
        let pictures: Vec<_> = timeline
            .clips
            .iter()
            .filter(|clip| {
                clip.kind == ClipKind::Video
                    && timeline
                        .tracks
                        .iter()
                        .any(|lane| lane.id == clip.track_id && lane.visible)
            })
            .collect();
        if pictures.is_empty() {
            return Err("请先将视频放到当前时间线的可见轨道上。".into());
        }

        let brief = Brief {
            genre: self.genre,
            soft_min: self.soft_min,
            safety_max: self.safety_max,
            target_seconds: (timeline.duration() / self.n_clips as f64)
                .clamp(self.soft_min, self.safety_max),
        };
        let mut cuts = brief.candidates(&cues);
        cuts.retain(|cut| {
            pictures
                .iter()
                .any(|clip| clip.start < cut.end && clip.start + clip.duration > cut.start)
        });
        cuts.sort_by_key(|cut| std::cmp::Reverse(cut.score));
        cuts.truncate(self.n_clips);
        cuts.sort_by(|a, b| a.start.total_cmp(&b.start));
        let key = self.key();
        for (i, cut) in cuts.iter_mut().enumerate() {
            cut.id = format!("{key}-{i}");
        }
        if cuts.is_empty() {
            return Err(
                "没有找到符合体裁和时长、同时保留完整字幕的片段。请检查字幕或调整选段条件。".into(),
            );
        }
        Ok(cuts)
    }

    fn replay(&self, project: &Project) -> Result<Vec<ClipCandidate>, String> {
        if self.source != source_stamp(project) {
            return Err("时间线或素材已更改，请重新运行 autoedit_plan。".into());
        }
        self.candidates(project)
    }
}

/// An original file range, in source seconds (not timeline seconds).
pub struct HighlightSource<'a> {
    pub clip_id: &'a str,
    pub filename: &'a str,
    pub span: Span,
}

pub struct HighlightEvidence<'a> {
    pub cut: ClipCandidate,
    pub sources: Vec<HighlightSource<'a>>,
}

// A quotation can cross a cut, but must not bridge a hole in the source.
fn covers(mut ranges: Vec<Span>, (mut start, end): (f64, f64)) -> bool {
    if ranges.is_empty() {
        return false;
    }
    ranges.sort_by(|a, b| a.start.total_cmp(&b.start));
    for span in ranges {
        if span.start > start + 1e-7 {
            break;
        }
        start = start.max(span.end);
    }
    start + 1e-7 >= end
}

fn highlight_sources<'a>(
    project: &'a Project,
    cut: &ClipCandidate,
) -> Option<Vec<HighlightSource<'a>>> {
    let timeline = project.active();
    let mut sources = Vec::new();
    let mut pictures = Vec::new();
    let mut audio = Vec::new();
    for clip in &timeline.clips {
        if !matches!(clip.kind, ClipKind::Video | ClipKind::Audio) {
            continue;
        }
        let start = cut.start.max(clip.start);
        let end = cut.end.min(clip.start + clip.duration);
        if start >= end {
            continue;
        }
        let Some(track) = timeline.track(&clip.track_id) else {
            continue;
        };
        let Some(item) = project.media_by_id(&clip.media_id) else {
            continue;
        };
        if item.missing || item.placeholder || item.path.is_empty() {
            continue;
        }
        if !track.muted
            && clip.muted != Some(true)
            && clip.volume > 0.0
            && (item.has_audio || clip.kind == ClipKind::Audio)
        {
            audio.push(Span { start, end });
        }
        if clip.kind == ClipKind::Video && track.visible {
            let at = |time| clip.source_start + speed::source_consumed(clip, time - clip.start);
            pictures.push(Span { start, end });
            sources.push(HighlightSource {
                clip_id: &clip.id,
                filename: item.path.rsplit(['/', '\\']).next()?,
                span: Span {
                    start: at(start),
                    end: at(end),
                },
            });
        }
    }
    (covers(pictures, cut.span) && covers(audio, cut.payoff_span)).then_some(sources)
}

/// Run the same five local selection rules against the editor's chosen caption
/// lane. Rebuild on action so a changed or deleted source cannot be adopted.
pub fn genre_drafts<'a>(
    project: &'a Project,
    track_id: &str,
    genre: Genre,
) -> Vec<(CaptionMoment<'a>, HighlightEvidence<'a>)> {
    let timeline = project.active();
    if !timeline.track(track_id).is_some_and(|track| track.visible) {
        return Vec::new();
    }
    let mut cues = srt::title_cues(timeline, Some(track_id));
    cues.retain(|cue| {
        let text = cue.text.trim();
        cue.start >= 0.0
            && cue.start < cue.end
            && cue.end.is_finite()
            && text.chars().any(char::is_alphanumeric)
            && !(text.starts_with(['[', '【', '(', '（']) && text.ends_with([']', '】', ')', '）']))
    });
    let brief = Brief {
        genre,
        soft_min: 0.0,
        safety_max: 60.0,
        target_seconds: 20.0,
    };
    brief
        .candidates(&cues)
        .into_iter()
        .filter_map(|cut| {
            let first = timeline.clips.iter().find(|clip| {
                clip.kind == ClipKind::Text
                    && clip.track_id == track_id
                    && clip.start == cut.start
                    && clip.start + clip.duration <= cut.end
                    && clip
                        .text
                        .as_ref()
                        .is_some_and(|t| t.content == cut.start_quote)
            })?;
            let source = first.text.as_ref()?.content.as_str();
            let section = Span {
                start: cut.start,
                end: cut.end,
            };
            let moment = CaptionMoment {
                source_id: &first.id,
                source,
                source_span: Span {
                    start: first.start,
                    end: first.start + first.duration,
                },
                title: caption_title(source)?,
                section,
                highlight: section,
            };
            let sources = highlight_sources(project, &cut)?;
            Some((moment, HighlightEvidence { cut, sources }))
        })
        .collect()
}

/// Plan against the open session, including any unsaved caption corrections.
pub fn plan(project: &Project, options: Value) -> Result<Value, String> {
    let mut recipe: CutRecipe = serde_json::from_value(options).map_err(|err| err.to_string())?;
    recipe.source = source_stamp(project);
    let candidates = recipe.candidates(project)?;
    Ok(json!({ "recipe": recipe, "candidates": candidates }))
}

/// Translate a zero-based, candidate-relative frame into source timeline seconds.
pub fn preview(project: &Project, id: &str, frame: u64) -> Result<f64, String> {
    let recipe = CutRecipe::from_id(id).ok_or("候选编号无效，请重新选段。")?;
    let cut = recipe
        .replay(project)?
        .into_iter()
        .find(|c| c.id == id)
        .ok_or("找不到此候选片段。")?;
    let time = cut.start + frame as f64 / project.active().video.rate();
    if !time.is_finite() || time >= cut.end {
        return Err("预览帧超出候选片段范围。".into());
    }
    Ok(time)
}

fn output_video(mut video: VideoSettings, target: Target) -> VideoSettings {
    if video.width == video.height {
        video.width = (video.height * 9 / 16).max(1);
    }
    if (video.width < video.height) != matches!(target, Target::Vertical) {
        std::mem::swap(&mut video.width, &mut video.height);
    }
    video
}

fn media(project: &Project, id: &str) -> Result<NewMedia, String> {
    let item = project
        .media_by_id(id)
        .filter(|m| !m.missing && !m.placeholder && !m.path.is_empty())
        .ok_or("选段引用了离线或缺失的素材，请先重新链接。")?;
    // Design placement reuses the existing bin entry by path.
    Ok(NewMedia {
        path: item.path.clone(),
        name: item.name.clone(),
        duration: item.duration,
        kind: item.kind,
        width: item.width,
        height: item.height,
        frame_rate: item.frame_rate,
        frame_rate_fraction: item.frame_rate_fraction.clone(),
        video_codec: item.video_codec.clone(),
        audio_codec: item.audio_codec.clone(),
        has_audio: item.has_audio,
        audio_tracks: item.audio_tracks.clone(),
        origin: item.origin,
        color_space: item.color_space,
    })
}

/// Recompute the offered cuts inside the session. Never accept arbitrary
/// commands, paths, quotes, or clip offsets from the caller's recipe.
pub fn apply(
    project: &Project,
    recipe: Value,
    candidate_ids: Vec<String>,
) -> Result<Command, String> {
    let recipe: CutRecipe = serde_json::from_value(recipe).map_err(|err| err.to_string())?;
    if candidate_ids.is_empty() || candidate_ids.len() > recipe.n_clips {
        return Err("请选择至少一个候选，数量不能超过计划中的片段数。".into());
    }
    let mut candidates = recipe.replay(project)?;
    let source = project.active();
    let mut clips = Vec::new();
    let mut offset = 0.0;
    for id in candidate_ids {
        let index = candidates
            .iter()
            .position(|c| c.id == id)
            .ok_or("候选编号重复或与计划不匹配，请重新选择。")?;
        let cut = candidates.swap_remove(index);
        let span = Span {
            start: cut.start,
            end: cut.end,
        };
        let short = shorts::extract(project, &source.id, Selection::Range(span))
            .map_err(|err| err.to_string())?;
        for original in &short.project.active().clips {
            let (layer, track) = source
                .tracks
                .iter()
                .enumerate()
                .find(|(_, lane)| lane.id == original.track_id)
                .ok_or("片段所在轨道已丢失。")?;
            let mut clip = (**original).clone();
            if !track.visible && !matches!(clip.kind, ClipKind::Audio | ClipKind::SoundLayer) {
                if clip.kind != ClipKind::Video
                    || track.muted
                    || clip.muted == Some(true)
                    || !project
                        .media_by_id(&clip.media_id)
                        .is_some_and(|m| m.has_audio)
                {
                    continue;
                }
                clip.kind = ClipKind::Audio;
            }
            if track.muted {
                clip.muted = Some(true);
            }
            clip.start += offset;
            clip.detached_from = None;
            clip.extra.remove(CLIP_GROUP_KEY);
            clips.push(DesignClip {
                layer,
                role: track.role,
                media: (!clip.media_id.is_empty())
                    .then(|| media(project, &clip.media_id))
                    .transpose()?,
                background: match &clip.background {
                    Some(Background::Image { media_id }) => Some(media(project, media_id)?),
                    _ => None,
                },
                clip,
            });
        }
        offset += span.end - span.start;
    }

    // AddTimeline inherits the active size. Set it on the staged copy only,
    // and restore the source before the atomic batch is made visible.
    Ok(Command::Batch {
        commands: vec![
            Command::SetTimelineVideo {
                timeline_id: source.id.clone(),
                video: output_video(source.video, recipe.target),
            },
            Command::AddTimeline,
            Command::SetTimelineVideo {
                timeline_id: source.id.clone(),
                video: source.video,
            },
            Command::InsertDesignClips { clips, start: 0.0 },
        ],
    })
}
