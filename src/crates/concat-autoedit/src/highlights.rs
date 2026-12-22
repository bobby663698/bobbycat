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
    highlight_sources_in(project, cut.span, cut.payoff_span)
}

pub(crate) fn highlight_sources_in<'a>(
    project: &'a Project,
    span: (f64, f64),
    payoff: (f64, f64),
) -> Option<Vec<HighlightSource<'a>>> {
    let (cut_start, cut_end) = span;
    let timeline = project.active();
    let mut sources = Vec::new();
    let mut pictures = Vec::new();
    let mut audio = Vec::new();
    for clip in &timeline.clips {
        if !matches!(clip.kind, ClipKind::Video | ClipKind::Audio) {
            continue;
        }
        let start = cut_start.max(clip.start);
        let end = cut_end.min(clip.start + clip.duration);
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
    (covers(pictures, span) && covers(audio, payoff)).then_some(sources)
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

/// Read a linked existing media item for a local design placement.
pub fn media(project: &Project, id: &str) -> Result<NewMedia, String> {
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

/// Construct a silent, local visual rough cut on a separate timeline.
/// The user's source timeline and spoken content are left untouched.
pub fn indexed_rough_cut(
    project: &Project,
    evidence: &Value,
    target_seconds: f64,
) -> Result<crate::Candidate, String> {
    indexed_rough_cut_with_cap(project, evidence, target_seconds, 4.0)
}

/// Reuse the ordinary local visual cut without extending a shot or repeating
/// a range. A supplied reference pace only changes the per-shot duration cap.
pub fn indexed_rough_cut_with_cap(
    project: &Project,
    evidence: &Value,
    target_seconds: f64,
    shot_cap_seconds: f64,
) -> Result<crate::Candidate, String> {
    indexed_rough_cut_impl(project, evidence, target_seconds, shot_cap_seconds, None)
}

/// Reproduce measured relative shot durations without padding or repeating source material.
pub fn indexed_rough_cut_with_pattern(
    project: &Project,
    evidence: &Value,
    target_seconds: f64,
    pattern: &[f64],
) -> Result<crate::Candidate, String> {
    if !(2..=60).contains(&pattern.len())
        || pattern.iter().any(|length| !(0.5..=4.0).contains(length))
        || (pattern.iter().sum::<f64>() - target_seconds).abs() > 1e-7
    {
        return Err("逐镜节奏需要 2–60 段、每段 0.5–4 秒的完整参考时长。".into());
    }
    indexed_rough_cut_impl(project, evidence, target_seconds, 4.0, Some(pattern))
}

fn indexed_rough_cut_impl(
    project: &Project,
    evidence: &Value,
    target_seconds: f64,
    shot_cap_seconds: f64,
    pattern: Option<&[f64]>,
) -> Result<crate::Candidate, String> {
    use concat_project::model::{Clip, MediaKind, TrackRole};
    use std::collections::{HashSet, VecDeque};

    if !shot_cap_seconds.is_finite() || !(0.5..=4.0).contains(&shot_cap_seconds) {
        return Err("参考镜头时长超出本地粗剪范围（0.5–4 秒）。".into());
    }
    if !target_seconds.is_finite() || !(1.0..=300.0).contains(&target_seconds) {
        return Err("粗剪目标时长应为 1–300 秒。".into());
    }
    let missing = "没有可用镜头分析。请先在资源库中分析视频素材，再生成画面粗剪。";
    let records = evidence["materialContext"]["indexedSources"]["records"]
        .as_array().ok_or(missing)?;
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    for record in records {
        let Some(id) = record["mediaId"].as_str() else { continue };
        let Some(item) = project.media_by_id(id) else { continue };
        let Some(duration) = item.duration.filter(|d| d.is_finite() && *d > 0.0) else { continue };
        if item.kind != MediaKind::Video || item.missing || item.placeholder || !seen.insert(id) {
            continue;
        }
        let Some(rows) = record["visual"]["shortlist"]["ranges"].as_array() else { continue };
        let mut ranges = VecDeque::new();
        for row in rows {
            if row["possibleSimilarToEarlier"].as_bool() == Some(true) { continue; }
            let (Some(a), Some(b)) = (row["startUs"].as_u64(), row["endUs"].as_u64()) else { continue };
            let start = a as f64 / 1_000_000.0;
            let end = (b as f64 / 1_000_000.0).min(duration);
            if end - start >= 0.5 {
                if pattern.is_some() && ranges.iter().any(|(a,b)| start < *b && *a < end) {
                    continue;
                }
                ranges.push_back((start,end));
            }
        }
        if !ranges.is_empty() { sources.push((item, ranges)); }
    }

    let mut elapsed = 0.0;
    let mut clips = Vec::new();
    // Alternate sources, preserving their own shot order and never repeating a range.
    while pattern.map_or(target_seconds - elapsed >= 0.5, |p| clips.len() < p.len()) {
        let before = clips.len();
        for (item, ranges) in &mut sources {
            let required = match pattern {
                Some(p) => match p.get(clips.len()) {
                    Some(length) => Some(*length),
                    None => break,
                },
                None => None,
            };
            let Some((start,end)) = ranges.pop_front() else { continue };
            let length = if let Some(required) = required {
                if end - start < required { continue; }
                required
            } else {
                (end - start).min(shot_cap_seconds).min(target_seconds - elapsed)
            };
            if length < 0.5 { break; }
            let mut clip = Clip::blank("", "", ClipKind::Video, &item.name, elapsed, length);
            clip.media_id = item.id.clone();
            clip.source_start = start;
            clip.muted = Some(true);
            clips.push(DesignClip {
                clip, layer: 0, role: Some(TrackRole::BRoll),
                media: Some(media(project, &item.id)?), background: None,
            });
            elapsed += length;
        }
        if clips.len() == before && (pattern.is_none() || sources.iter().all(|(_, ranges)| ranges.is_empty())) { break; }
    }
    if pattern.is_some_and(|p| clips.len() != p.len()) {
        return Err("自有素材没有足够完整、互不重叠的候选镜头来复现此节奏。".into());
    }
    if clips.is_empty() { return Err(missing.into()); }
    let count = clips.len();
    let mut candidate = crate::Candidate::new(
        "local-visual-rough-cut",
        "本地画面粗剪",
        vec![Command::AddTimeline, Command::InsertDesignClips { clips, start: 0.0 }],
    );
    candidate.rationale = format!(
        "选出 {count} 段、约 {elapsed:.1} 秒画面（目标 {target_seconds:.1} 秒）。粗剪使用已有镜头分析，静音并建立独立时间线，供预演和采用。"
    );
    Ok(candidate)
}
/// Recognizer word boundary within the unmodified cue text.
#[derive(Clone, Debug)]
pub struct DialogueWord {
    /// Initial Unicode character offset.
    pub first: usize,
    /// Exclusive Unicode character offset.
    pub end_char: usize,
    /// Source time in seconds.
    pub start_seconds: f64,
    /// Exclusive source time in seconds.
    pub end_seconds: f64,
}
/// A whole source-aligned speech segment, kept local by the desktop caller.
#[derive(Clone, Debug)]
pub struct DialogueCue {
    pub media_id: String,
    pub audio_stream: u32,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Verified recognizer word times, when available.
    pub words: Vec<DialogueWord>,
}

/// Break display captions at real word starts without altering the audible cut.
/// A missing or invalid word timing falls back to the complete recognition cue.
fn dialogue_caption_parts(cue: &DialogueCue) -> Vec<(f64,f64,String)> {
    let chars:Vec<_>=cue.text.chars().collect();
    let whole=||vec![(cue.start,cue.end,cue.text.clone())];
    if cue.words.is_empty() {return whole();}
    let mut previous=(0,cue.start);
    for word in &cue.words {
        if word.first<previous.0 || word.end_char<=word.first || word.end_char>chars.len()
            || !word.start_seconds.is_finite() || !word.end_seconds.is_finite()
            || word.start_seconds<previous.1 || word.end_seconds<=word.start_seconds || word.end_seconds>cue.end {
            return whole();
        }
        previous=(word.end_char,word.end_seconds);
    }
    let limit=if chars.iter().filter(|c|!c.is_ascii()).count()>chars.len()/3 {18} else {38};
    let mut parts=Vec::new();
    let mut from=0;
    let mut start=cue.start;
    for word in cue.words.iter().skip(1) {
        let boundary=word.first;
        let at=word.start_seconds;
        if boundary>from && at-start>=0.35 && cue.end-at>=0.35
            && (word.end_char-from>limit || word.end_seconds-start>3.0) {
            parts.push((start,at,chars[from..boundary].iter().collect()));
            from=boundary;
            start=at;
        }
    }
    parts.push((start,cue.end,chars[from..].iter().collect()));
    parts
}
/// Build a local dialogue rough cut with its original sound and editable captions.
/// No inferred speech, partial sentence, or automatically muted voice is added.
pub fn indexed_dialogue_cut(
    project: &Project,
    cues: &[DialogueCue],
    target_seconds: f64,
) -> Result<crate::Candidate, String> {
    indexed_dialogue_cut_impl(project,cues,target_seconds,false)
}

/// Select whole, locally recognized segments whose text contains the literal topic.
/// This is an offline evidence filter, not inferred scene or speaker semantics.
pub fn indexed_topic_dialogue_cut(
    project: &Project, cues: &[DialogueCue], target_seconds: f64, topic: &str,
) -> Result<crate::Candidate, String> {
    use concat_project::model::MediaKind;
    let topic = topic.trim().to_lowercase();
    if topic.is_empty() || topic.chars().count() > 100 || topic.chars().any(char::is_control) {
        return Err("请输入 1–100 字的明确主题关键词。".into());
    }
    if !target_seconds.is_finite() || !(1.0..=300.0).contains(&target_seconds) {
        return Err("粗剪目标时长应为 1–300 秒。".into());
    }
    let mut chosen = Vec::new();
    let mut elapsed = 0.0;
    for media in &project.media {
        if media.kind != MediaKind::Video || !media.has_audio || media.missing || media.placeholder { continue; }
        let Some(duration) = media.duration.filter(|v| v.is_finite() && *v > 0.0) else { continue; };
        let mut matches: Vec<_> = cues.iter().filter(|cue| cue.media_id == media.id
            && cue.start.is_finite() && cue.end.is_finite() && cue.start >= 0.0
            && cue.end <= duration && cue.end - cue.start >= 0.10
            && cue.text.to_lowercase().contains(&topic)).collect();
        matches.sort_by(|a,b| a.start.total_cmp(&b.start));
        let mut previous_end = 0.0;
        for cue in matches {
            let length = cue.end - cue.start;
            if cue.start < previous_end || elapsed + length > target_seconds + 1e-8 { continue; }
            chosen.push(cue.clone());
            elapsed += length;
            previous_end = cue.end;
        }
    }
    if chosen.is_empty() {
        return Err("已分析的语音中没有在目标时长内完整命中主题的片段；请调整关键词或检查转写模型。".into());
    }
    let mut candidate = indexed_dialogue_cut_impl(project, &chosen, target_seconds, true)?;
    candidate.title = "本地主题口播成片".into();
    candidate.rationale = format!("仅依据已验证本地转写中包含主题关键词的 {} 个完整语句，按原顺序选出约 {:.1} 秒；未推断画面、人名或未识别的语义。", chosen.len(), elapsed);
    Ok(candidate)
}

fn indexed_dialogue_cut_impl(
    project: &Project,
    cues: &[DialogueCue],
    target_seconds: f64,
    persist_words: bool,
) -> Result<crate::Candidate, String> {
    use concat_project::model::{Clip, MediaKind, TextStyle, TrackRole};

    if !target_seconds.is_finite() || !(1.0..=300.0).contains(&target_seconds) {
        return Err("粗剪目标时长应为 1–300 秒。".into());
    }
    let mut elapsed = 0.0;
    let mut clips = Vec::new();
    let mut audio_assets = Vec::new();
    'media: for item in &project.media {
        if item.kind != MediaKind::Video || !item.has_audio || item.missing || item.placeholder {
            continue;
        }
        let Some(duration) = item.duration.filter(|d| d.is_finite() && *d > 0.0) else { continue };
        // Whole recognition segments only, preserving order and excluding overlap.
        let mut segments: Vec<_> = cues.iter().filter(|cue| cue.media_id == item.id)
            .filter(|cue| cue.start.is_finite() && cue.end.is_finite() && cue.start >= 0.0
                && cue.end <= duration && cue.end - cue.start >= 0.10 && !cue.text.trim().is_empty())
            .collect();
        segments.sort_by(|a,b| a.start.total_cmp(&b.start));
        let mut previous_end = 0.0;
        for cue in segments {
            if cue.start < previous_end { continue; }
            let length = cue.end - cue.start;
            if elapsed + length > target_seconds + 1e-8 { break 'media; }
            let mut video = Clip::blank("", "", ClipKind::Video, &item.name, elapsed, length);
            video.media_id = item.id.clone();
            video.source_start = cue.start;
            video.audio_stream = Some(cue.audio_stream);
            video.muted = Some(false);
            clips.push(DesignClip { clip: video, layer: 0, role: Some(TrackRole::ARoll),
                media: Some(media(project, &item.id)?), background: None });
            let mut char_offset=0;
            for (start,end,text) in dialogue_caption_parts(cue) {
                let mut caption=Clip::blank("","",ClipKind::Text,"口播字幕",elapsed+start-cue.start,end-start);
                caption.offset_y=0.35;
                let length=text.chars().count();
                let highlight=if persist_words {
                    use concat_project::caption_timing::{CaptionHighlight, CaptionToken, TimingOrigin};
                    let tokens:Vec<_>=cue.words.iter().filter(|word|word.first>=char_offset
                        && word.end_char<=char_offset+length && word.start_seconds>=start
                        && word.end_seconds<=end).map(|word|CaptionToken {
                            first:word.first-char_offset,end:word.end_char-char_offset,
                            start:word.start_seconds-start,stop:word.end_seconds-start,
                            origin:TimingOrigin::Recognizer,
                        }).collect();
                    (!tokens.is_empty()).then(||CaptionHighlight{text:text.clone(),enabled:false,color:"#ffd54f".into(),tokens})
                } else {None};
                char_offset+=length;
                caption.text=Some(TextStyle {content:text,font_size:0.05,max_width:0.90,font_weight:600.0,
                    stroke_width:0.0015,highlight,..TextStyle::default()});
                clips.push(DesignClip {clip:caption,layer:1,role:Some(TrackRole::Caption),media:None,background:None});
            }
            if !audio_assets.contains(&item.id) { audio_assets.push(item.id.clone()); }
            elapsed += length;
            previous_end = cue.end;
        }
    }
    if clips.is_empty() {
        return Err("没有符合目标时长的完整口播段落。请先分析素材语音，或增加目标时长。".into());
    }
    let count=clips.iter().filter(|entry|entry.clip.kind==ClipKind::Video).count();
    let mut candidate = crate::Candidate::new(
        "local-dialogue-rough-cut", "本地口播粗剪",
        vec![Command::AddTimeline,Command::InsertDesignClips { clips, start: 0.0 }],
    );
    candidate.audio_assets = audio_assets;
    candidate.rationale = format!(
        "保留 {count} 个完整识别段落，约 {elapsed:.1} 秒（目标 {target_seconds:.1} 秒），保留原声并附可编辑识别字幕。请预演核对听感与文字再采用。"
    );
    if let Some(pending) = project.extra.get("timing_review_required").or_else(|| project.extra.get("timingReviewRequired")).and_then(Value::as_array) {
        let ids: Vec<_> = pending.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        if crate::guard_pending_asr(&candidate, &ids).is_some() {
            return Err("素材语音时间仍待审核，请先完成审核再生成口播粗剪。".into());
        }
    }
    Ok(candidate)
}
/// Only punctuation and spacing may be absent from the word alignment.
fn complete_dialogue_alignment(cue: &DialogueCue) -> bool {
    let chars: Vec<_> = cue.text.chars().collect();
    let separator = |c: char| c.is_whitespace()
        || matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | '，' | '。' | '！' | '？'
            | '、' | '；' | '：' | '…' | '“' | '”' | '‘' | '’' | '"' | '-' | '—'
            | '(' | ')' | '（' | '）');
    if cue.words.is_empty() { return false; }
    let mut previous = (0, cue.start);
    for word in &cue.words {
        if word.first < previous.0 || word.end_char <= word.first || word.end_char > chars.len()
            || !word.start_seconds.is_finite() || !word.end_seconds.is_finite()
            || word.start_seconds < previous.1 || word.end_seconds <= word.start_seconds
            || word.end_seconds > cue.end
            || chars[previous.0..word.first].iter().any(|&c| !separator(c)) {
            return false;
        }
        previous = (word.end_char, word.end_seconds);
    }
    chars[previous.0..].iter().all(|&c| separator(c))
}

fn confirmed_pause_parts(
    cue: &DialogueCue,
    quiet: &[(f64,f64)],
) -> (Vec<DialogueCue>, usize, f64) {
    const KEEP: f64 = 0.15;
    let chars: Vec<_> = cue.text.chars().collect();
    let mut result = Vec::new();
    let mut text_from = 0;
    let mut word_from = 0;
    let mut time_from = cue.start;
    let mut cuts = 0;
    let mut removed = 0.0;
    let part = |start:f64,end:f64,first:usize,last:usize,from:usize,to:usize| {
        let words = cue.words[from..to].iter().map(|word| DialogueWord {
            first: word.first-first, end_char: word.end_char-first,
            start_seconds:word.start_seconds, end_seconds:word.end_seconds,
        }).collect();
        DialogueCue { media_id:cue.media_id.clone(),audio_stream:cue.audio_stream,start,end,
            text:chars[first..last].iter().collect(),words }
    };
    for (index,pair) in cue.words.windows(2).enumerate() {
        let (left,right) = (&pair[0],&pair[1]);
        if right.start_seconds-left.end_seconds < 1.0 { continue; }
        let safe_start = left.end_seconds+KEEP;
        let safe_end = right.start_seconds-KEEP;
        // The acoustic detector has already required a one-second quiet run.
        // Intersect its actual suggestion with both aligned-word margins.
        let chosen = quiet.iter().filter_map(|&(start,end)| {
            if !start.is_finite() || !end.is_finite() || end<=start {return None;}
            let intersection=(start.max(safe_start),end.min(safe_end));
            (intersection.1-intersection.0>=0.5).then_some(intersection)
        }).max_by(|a,b|(a.1-a.0).total_cmp(&(b.1-b.0)));
        let Some((start,end)) = chosen else {continue;};
        let boundary = right.first;
        result.push(part(time_from,start,text_from,boundary,word_from,index+1));
        time_from=end;
        text_from=boundary;
        word_from=index+1;
        cuts+=1;
        removed+=end-start;
    }
    result.push(part(time_from,cue.end,text_from,chars.len(),word_from,cue.words.len()));
    (result,cuts,removed)
}

/// Explicit opt-in word-gap cleanup. The caller supplies source-time quiet
/// spans measured from the actual selected audio stream by the pause detector.
/// The original cue remains indivisible for target selection even though its
/// validated pauses can split source clips and captions.
pub fn indexed_dialogue_pause_cut(
    project: &Project,
    cues: &[DialogueCue],
    target_seconds: f64,
    mut detect: impl FnMut(&DialogueCue) -> Result<Vec<(f64,f64)>,String>,
) -> Result<crate::Candidate,String> {
    use concat_project::model::MediaKind;
    use std::collections::HashSet;
    if !target_seconds.is_finite() || !(1.0..=300.0).contains(&target_seconds) {
        return Err("粗剪目标时长应为 1–300 秒。".into());
    }
    let mut seen=HashSet::new();
    let mut elapsed=0.0;
    let mut accepted=Vec::new();
    let mut cuts=0;
    let mut removed=0.0;
    'media: for item in &project.media {
        if item.kind!=MediaKind::Video || !item.has_audio || item.missing || item.placeholder
            || item.path.trim().is_empty() || !seen.insert(item.path.as_str()) {continue;}
        let Some(duration)=item.duration.filter(|d|d.is_finite()&&*d>0.0) else {continue;};
        let mut segments:Vec<_>=cues.iter().filter(|cue|cue.media_id==item.id
            && cue.start.is_finite() && cue.end.is_finite() && cue.start>=0.0
            && cue.end<=duration && cue.end-cue.start>=0.10 && !cue.text.trim().is_empty()).collect();
        segments.sort_by(|a,b|a.start.total_cmp(&b.start));
        let mut previous_end=0.0;
        for cue in segments {
            if cue.start<previous_end {continue;}
            if target_seconds-elapsed<0.10 {break 'media;}
            if !complete_dialogue_alignment(cue) {
                return Err("口播词级时间不完整，请先校正对齐，或使用普通口播粗剪。".into());
            }
            let (parts,count,loss)=if cue.words.windows(2)
                .any(|pair|pair[1].start_seconds-pair[0].end_seconds>=1.0) {
                confirmed_pause_parts(cue,&detect(cue)?)
            } else {
                (vec![cue.clone()],0,0.0)
            };
            let length: f64=parts.iter().map(|part|part.end-part.start).sum();
            if elapsed+length>target_seconds+1e-8 {break 'media;}
            elapsed+=length;
            cuts+=count;
            removed+=loss;
            accepted.extend(parts);
            previous_end=cue.end;
        }
    }
    if cuts==0 {
        return Err("目标范围内没有同时通过词级对齐与音频停顿检测的可剪停顿。".into());
    }
    let mut candidate=indexed_dialogue_cut_impl(project,&accepted,target_seconds,true)?;
    candidate.id="local-dialogue-pauses".into();
    candidate.title="本地口播去停顿".into();
    candidate.rationale=format!(
        "仅剪除 {cuts} 个词级对齐与音频检测共同确认的停顿，缩短 {removed:.2} 秒；保留原声、所有所选段落的识别文字和原始词时间。独立时间线约 {elapsed:.2} 秒，请预演核对后采用。");
    Ok(candidate)
}

/// Cover the middle of longer dialogue clips with explicitly selected,
/// independently indexed cutaways. Only picture changes on the overlay lane.
pub fn add_dialogue_b_roll(
    project: &Project,
    evidence: &Value,
    mut candidate: crate::Candidate,
    selected_id: &str,
) -> Result<crate::Candidate, String> {
    use concat_project::model::{Clip, MediaKind, TrackRole};

    let item = project.media_by_id(selected_id)
        .filter(|item| item.kind == MediaKind::Video && !item.missing && !item.placeholder)
        .ok_or("请选择一条可用的独立空镜素材。")?;
    // Design insertion resolves the first existing media item with a matching
    // path. Refuse a selected alias that would place another item instead.
    if item.path.trim().is_empty() || project.media.iter()
        .find(|source| source.path == item.path)
        .is_none_or(|source| source.id != selected_id) {
        return Err("空镜源路径不明确，请重新选择原素材。".into());
    }
    if candidate.audio_assets.iter().any(|id| {
        project.media_by_id(id).is_some_and(|voice| voice.path == item.path)
    }) {
        return Err("请选择与口播原片不同的空镜。".into());
    }
    let duration = item.duration.filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("无法确认空镜时长。")?;
    let records = evidence["materialContext"]["indexedSources"]["records"]
        .as_array().ok_or("请先分析所选空镜。")?;
    let rows = records.iter()
        .find(|record| record["mediaId"].as_str() == Some(selected_id))
        .and_then(|record| record["visual"]["shortlist"]["ranges"].as_array())
        .ok_or("请先分析所选空镜。")?;
    let mut ranges = Vec::new();
    for row in rows {
        if row["possibleSimilarToEarlier"].as_bool() == Some(true) { continue; }
        let (Some(a), Some(b)) = (row["startUs"].as_u64(), row["endUs"].as_u64()) else { continue };
        let start = a as f64 / 1_000_000.0;
        let end = (b as f64 / 1_000_000.0).min(duration);
        if end - start >= 0.5 { ranges.push((start, end)); }
    }
    ranges.sort_by(|a,b| a.0.total_cmp(&b.0));
    let mut ranges = ranges.into_iter();
    let [Command::AddTimeline, Command::InsertDesignClips { clips, start }] =
        candidate.commands.as_mut_slice() else {
        return Err("空镜只能加入尚未采用的口播粗剪。".into());
    };
    if *start != 0.0 || clips.iter().any(|entry|
        !matches!((entry.layer, entry.role), (0, Some(TrackRole::ARoll)) | (1, Some(TrackRole::Caption)))
    ) {
        return Err("空镜只能加入原声和字幕组成的口播粗剪。".into());
    }
    let source = media(project, selected_id)?;
    let mut overlays = Vec::new();
    let mut used_until = 0.0;
    for entry in clips.iter().filter(|entry| entry.role == Some(TrackRole::ARoll)) {
        let talk = &entry.clip;
        if talk.duration < 4.0 { continue; }
        let Some((from,to)) = ranges.find(|(from, to)| *from >= used_until && to - from >= 0.5) else { break; };
        let length = (to - from).min(2.0);
        let at = talk.start + (talk.duration - length) / 2.0;
        let mut clip = Clip::blank("", "", ClipKind::Video, &item.name, at, length);
        clip.media_id = item.id.clone();
        clip.source_start = from;
        clip.muted = Some(true);
        overlays.push(DesignClip {
            clip, layer: 1, role: Some(TrackRole::BRoll),
            media: Some(source.clone()), background: None,
        });
        used_until = to;
    }
    if overlays.is_empty() {
        return Err("没有足够的可用空镜或四秒以上的完整口播段落。".into());
    }
    for entry in clips.iter_mut().filter(|entry| entry.role == Some(TrackRole::Caption)) {
        entry.layer = 2;
    }
    let count = overlays.len();
    clips.extend(overlays);
    candidate.rationale.push_str(&format!(
        " 在较长口播中加入 {count} 段有镜头分析的所选空镜，空镜静音，原声和字幕保持原时轴。"
    ));
    Ok(candidate)
}

/// Partition verified complete speech segments into a bounded set of editable
/// timelines. The source-media order and chronological source times are stable.
pub fn indexed_dialogue_shorts(
    project: &Project,
    cues: &[DialogueCue],
    max_seconds: f64,
) -> Result<crate::Candidate, String> {
    use concat_project::model::MediaKind;
    use std::collections::HashSet;
    const LIMIT: usize = 10;

    if !max_seconds.is_finite() || !(5.0..=300.0).contains(&max_seconds) {
        return Err("每条短片最长时长应为 5–300 秒。".into());
    }
    let mut seen = HashSet::new();
    let mut groups: Vec<Vec<DialogueCue>> = vec![Vec::new()];
    let mut elapsed = 0.0;
    let mut skipped = 0;
    let mut overflow = 0;
    for item in &project.media {
        if item.kind != MediaKind::Video || !item.has_audio || item.missing || item.placeholder
            || item.path.trim().is_empty() || !seen.insert(item.path.as_str()) {
            continue;
        }
        let Some(duration) = item.duration.filter(|d| d.is_finite() && *d > 0.0) else { continue };
        let mut segments = cues.iter().filter(|cue| cue.media_id == item.id &&
            cue.start.is_finite() && cue.end.is_finite() && cue.start >= 0.0 &&
            cue.end <= duration && cue.end - cue.start >= 0.10 && !cue.text.trim().is_empty())
            .collect::<Vec<_>>();
        segments.sort_by(|a,b| a.start.total_cmp(&b.start));
        let mut previous_end = 0.0;
        for cue in segments {
            if cue.start < previous_end {
                skipped += 1;
                continue;
            }
            previous_end = cue.end;
            let length = cue.end - cue.start;
            if length > max_seconds {
                skipped += 1;
                continue;
            }
            if elapsed + length > max_seconds {
                if groups.len() == LIMIT {
                    overflow += 1;
                    continue;
                }
                groups.push(Vec::new());
                elapsed = 0.0;
            }
            if overflow != 0 {
                overflow += 1;
                continue;
            }
            groups.last_mut().unwrap().push(cue.clone());
            elapsed += length;
        }
    }
    if groups.len() < 2 {
        return Err(format!("完整口播段落不足以拆成两条短片（跳过超长或重叠段落 {skipped} 个）。请核对语音分析或调整每条时长。"));
    }
    let count = groups.len();
    let mut candidate = crate::Candidate::new("local-dialogue-shorts", format!("口播拆短（{count} 条）"), Vec::new());
    let mut lengths = Vec::new();
    for group in groups {
        let seconds = group.iter().map(|cue| cue.end - cue.start).sum::<f64>();
        lengths.push(format!("{seconds:.2}"));
        let cut = indexed_dialogue_cut(project, &group, max_seconds)?;
        candidate.commands.extend(cut.commands);
        for id in cut.audio_assets {
            if !candidate.audio_assets.contains(&id) {
                candidate.audio_assets.push(id);
            }
        }
    }
    candidate.rationale = format!(
        "新增 {count} 条独立可编辑短片（秒：{}），每条最长 {max_seconds:.1} 秒。保留完整原声段及对应字幕、不重复使用源区间。跳过超长或重叠段落 {skipped} 个，超过十条上限剩余 {overflow} 个。预演按短片顺序连续播放；采用后在时间线标签逐条编辑或导出。",
        lengths.join(" / ")
    );
    Ok(candidate)
}

/// A temporary montage for reviewing all newly created short timelines. The
/// reviewed project and its real timelines remain separate and unmodified.
pub fn dialogue_shorts_preview(project: &Project, original_count: usize) -> Option<Project> {
    use std::sync::Arc;
    let shorts = project.timelines.get(original_count..)?;
    if shorts.len() < 2 || shorts.len() > 10 { return None; }
    let mut montage = (**shorts.first()?).clone();
    montage.clips.clear();
    let mut elapsed = 0.0;
    for timeline in shorts {
        if timeline.video != montage.video || timeline.tracks.len() != montage.tracks.len()
            || timeline.tracks.iter().zip(&montage.tracks).any(|(a,b)| a.role != b.role) {
            return None;
        }
        let duration = timeline.duration();
        if !duration.is_finite() || duration <= 0.0 { return None; }
        for clip in &timeline.clips {
            let lane = timeline.tracks.iter().position(|track| track.id == clip.track_id)?;
            let mut clip = (**clip).clone();
            clip.track_id = montage.tracks[lane].id.clone();
            clip.start += elapsed;
            montage.clips.push(Arc::new(clip));
        }
        elapsed += duration;
    }
    let mut preview = project.clone();
    preview.active_timeline_id = montage.id.clone();
    preview.timelines[original_count] = Arc::new(montage);
    preview.timelines.truncate(original_count + 1);
    Some(preview)
}

pub(crate) fn range_design_clips(
    project: &Project,
    span: Span,
    offset: f64,
) -> Result<Vec<DesignClip>, String> {
    let source = project.active();
    let mut clips = Vec::new();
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
    Ok(clips)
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
        clips.extend(range_design_clips(project, span, offset)?);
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

#[cfg(test)]
mod dialogue_shorts_tests {
    use super::*;
    use concat_project::{Editor, model::{MediaItem, MediaKind}};
    #[test]
    fn local_topic_cut_keeps_exact_whole_matching_source_intervals_and_undoes() {
        let mut project = Project::new();
        project.media.push(MediaItem { id:"m1".into(), path:"talk.mp4".into(), duration:Some(40.0),
            has_audio:true, kind:MediaKind::Video, ..Default::default() });
        let cue = |start, end, text: &str| DialogueCue { media_id:"m1".into(), audio_stream:1,
            start,end,text:text.into(),words:Vec::new() };
        let cues=[cue(0.0,8.0,"产品超长"),cue(8.0,10.0,"其他"),cue(10.0,12.0,"产品介绍"),cue(11.0,13.0,"产品重叠"),cue(14.0,16.0,"产品总结")];
        let mut editor=Editor::from_document(&json!(project)).unwrap();
        let before=editor.project().clone();
        assert!(indexed_topic_dialogue_cut(&before,&cues,4.0,"不存在").is_err());
        assert!(indexed_topic_dialogue_cut(&before,&cues,4.0,"").is_err());
        let candidate=indexed_topic_dialogue_cut(&before,&cues,4.0,"产品").unwrap();
        assert_eq!(candidate.audio_assets,vec!["m1"]);
        editor.apply(candidate.as_batch()).unwrap();
        let timeline=editor.project().active();
        let voices:Vec<_>=timeline.clips.iter().filter(|clip| clip.kind==ClipKind::Video).collect();
        assert_eq!(voices.iter().map(|clip|(clip.source_start,clip.duration)).collect::<Vec<_>>(),vec![(10.0,2.0),(14.0,2.0)]);
        assert_eq!(timeline.duration(),4.0);
        assert_eq!(editor.project().timelines[0],before.timelines[0]);
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }

    #[test]
    fn shorts_create_multiple_timelines_preview_all_and_undo_once() {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m1".into(), path:"talk.mp4".into(), duration: Some(40.0),
            has_audio:true, kind:MediaKind::Video, ..Default::default()
        });
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let cue = |start, end| DialogueCue {
            media_id:"m1".into(), audio_stream:1, start, end,
            text:format!("原声{start}"), words:Vec::new()
        };
        let cues = [cue(0.0,3.0),cue(2.0,4.0),cue(5.0,8.0),cue(10.0,12.0),cue(14.0,25.0),cue(26.0,29.0)];
        assert!(indexed_dialogue_shorts(&before,&cues[..1],5.0).is_err());
        let candidate = indexed_dialogue_shorts(&before,&cues,5.0).unwrap();
        assert_eq!(candidate.audio_assets,vec!["m1"]);
        assert_eq!(candidate.commands.len(),6);
        editor.apply(candidate.as_batch()).unwrap();
        let after = editor.project().clone();
        assert_eq!(after.timelines[0],before.timelines[0]);
        assert_eq!(after.timelines.len(),4);
        let durations = after.timelines[1..].iter().map(|timeline| timeline.duration()).collect::<Vec<_>>();
        assert_eq!(durations, vec![3.0,5.0,3.0]);
        let preview = dialogue_shorts_preview(&after, before.timelines.len()).unwrap();
        let voices = preview.active().clips.iter().filter(|clip| clip.kind == ClipKind::Video).collect::<Vec<_>>();
        assert_eq!(preview.active().duration(),11.0);
        assert_eq!(voices.iter().map(|clip|(clip.start, clip.source_start)).collect::<Vec<_>>(),
            vec![(0.0,0.0),(3.0,5.0),(6.0,10.0),(8.0,26.0)]);
        assert_eq!(editor.project(),&after);
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }
}
