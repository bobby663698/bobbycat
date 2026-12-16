// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local navigation through the active timeline's markers and text clips.

use crate::commands::{self, CAPTION_STYLE_OVERRIDE_KEY, Command, CommandError, IdMint, TrimEdge};
use crate::model::{Clip, ClipKind, Project, TextStyle, Timeline};
use crate::shorts::Span;

const CAPTION_GAP: f64 = 6.0;
const HIGHLIGHT_SECONDS: f64 = 20.0;
const TITLE_CHARS: usize = 56;

/// One draft title and clip range, with the original caption as evidence.
#[derive(Debug, PartialEq)]
pub struct CaptionMoment<'a> {
    /// The ID of the first caption in this group.
    pub source_id: &'a str,
    /// The unchanged source text to show beside the suggestion.
    pub source: &'a str,
    /// Exact bounds of the caption quoted as evidence.
    pub source_span: Span,
    /// Proposed title from the first caption line.
    pub title: String,
    /// Full subtitle group, the first timestamp of which can start a chapter.
    pub section: Span,
    /// Bounded run from that same source group that can become a short.
    pub highlight: Span,
}

/// Generates local drafts from groups of at least two timed text clips on
/// the caller's caption track, breaking groups at six seconds of silence.
pub fn caption_moments<'a>(timeline: &'a Timeline, track_id: &str) -> Vec<CaptionMoment<'a>> {
    let mut captions: Vec<(&Clip, &str)> = timeline
        .clips
        .iter()
        .filter_map(|clip| {
            let words = clip.text.as_ref()?.content.as_str();
            (clip.kind == ClipKind::Text
                && clip.track_id == track_id
                && clip.start.is_finite()
                && clip.start >= 0.0
                && (clip.start + clip.duration).is_finite()
                && clip.duration > 0.0
                && words.chars().any(char::is_alphanumeric))
            .then_some((clip.as_ref(), words))
        })
        .collect();
    captions.sort_by(|a, b| a.0.start.total_cmp(&b.0.start));

    let mut moments = Vec::new();
    let mut group_start = 0;
    let mut group_end: f64 = 0.0;
    for (index, (clip, _)) in captions.iter().enumerate() {
        if index > group_start && clip.start - group_end >= CAPTION_GAP {
            if let Some(moment) = caption_moment(&captions[group_start..index], group_end) {
                moments.push(moment);
            }
            group_start = index;
            group_end = 0.0;
        }
        group_end = group_end.max(clip.start + clip.duration);
    }
    if let Some(moment) = caption_moment(&captions[group_start..], group_end) {
        moments.push(moment);
    }
    moments
}

/// The same bounded first line for adjacent-caption and genre suggestions.
pub fn caption_title(source: &str) -> Option<String> {
    let first_line = source
        .lines()
        .map(str::trim)
        .find(|line| line.chars().any(char::is_alphanumeric))?;
    let mut title: String = first_line.chars().take(TITLE_CHARS).collect();
    if first_line.chars().count() > TITLE_CHARS {
        title.push('…');
    }
    Some(title)
}

fn caption_moment<'a>(group: &[(&'a Clip, &'a str)], end: f64) -> Option<CaptionMoment<'a>> {
    let [(first, source), _, ..] = group else {
        return None;
    };
    let start = first.start;
    let title = caption_title(source)?;
    let limit = start + HIGHLIGHT_SECONDS;
    let highlight_end = group
        .iter()
        .map(|(clip, _)| clip.start + clip.duration)
        .filter(|end| *end <= limit)
        .fold((first.start + first.duration).min(limit), f64::max);
    Some(CaptionMoment {
        source_id: &first.id,
        source,
        source_span: Span {
            start,
            end: start + first.duration,
        },
        title,
        section: Span { start, end },
        highlight: Span {
            start,
            end: highlight_end,
        },
    })
}

/// Finds one main video clip containing all selected subtitles. Mixed
/// caption tracks or subtitles spanning separate videos need a new selection.
pub fn caption_cut_source<'a>(
    timeline: &'a Timeline,
    captions: &[&Clip],
) -> Option<(&'a str, String)> {
    let first = captions.first()?;
    if captions.iter().any(|clip| {
        clip.kind != ClipKind::Text || clip.text.is_none() || clip.track_id != first.track_id
    }) {
        return None;
    }
    let track = timeline.background_lane()?;
    let mut sources = timeline.clips.iter().filter(|clip| {
        clip.kind == ClipKind::Video
            && clip.track_id == track
            && captions.iter().all(|caption| {
                caption.start >= clip.start
                    && caption.start + caption.duration <= clip.start + clip.duration
            })
    });
    let source = sources.next()?;
    if sources.next().is_some() {
        return None;
    }
    Some((&source.id, first.track_id.clone()))
}

/// Copies visual styling while keeping the target's words, timing and inline overrides.
pub fn caption_appearance(source: &Clip, target: &Clip) -> Option<TextStyle> {
    if source.id == target.id
        || source.kind != ClipKind::Text
        || target.kind != ClipKind::Text
        || target
            .extra
            .get(CAPTION_STYLE_OVERRIDE_KEY)
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    {
        return None;
    }
    let target_text = target.text.as_ref()?;
    let mut style = source.text.clone()?;
    style.content.clone_from(&target_text.content);
    style.highlight.clone_from(&target_text.highlight);
    style.runs.clone_from(&target_text.runs);
    (style != *target_text).then_some(style)
}

/// A local timeline check that can be reviewed without changing the edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewKind {
    /// Nearby captions have the same meaningful text.
    RepeatedCaption,
    /// A substantial caption has unusually little reading time.
    DenseCaption,
    /// A sub-0.42-second main video clip is cut directly between two shots.
    ShortShot,
}

/// One finding with its source clip and time window.
#[derive(Debug, PartialEq)]
pub struct ReviewFinding<'a> {
    /// Which local rule fired.
    pub kind: ReviewKind,
    /// Existing source clip that can be located in the edit.
    pub clip_id: &'a str,
    /// Evidence range on the unmodified active timeline.
    pub span: Span,
    /// Quoted subtitle text or clip display name.
    pub context: &'a str,
}

/// Reviews text on each lane separately and very short shots on the main
/// video lane. These are mechanical hints for someone reviewing the edit.
pub fn review_findings(timeline: &Timeline) -> Vec<ReviewFinding<'_>> {
    use std::collections::BTreeMap;

    let mut lanes: BTreeMap<&str, Vec<(&Clip, &str)>> = BTreeMap::new();
    let mut shots = Vec::new();
    let main_lane = timeline.background_lane();
    for clip in &timeline.clips {
        let end = clip.start + clip.duration;
        if !end.is_finite() || clip.start < 0.0 || clip.duration <= 0.0 {
            continue;
        }
        if clip.kind == ClipKind::Text
            && let Some(text) = clip.text.as_ref()
        {
            lanes
                .entry(&clip.track_id)
                .or_default()
                .push((clip, &text.content));
        }
        if clip.kind == ClipKind::Video && Some(clip.track_id.as_str()) == main_lane {
            shots.push(clip.as_ref());
        }
    }

    let mut findings = Vec::new();
    for captions in lanes.values_mut() {
        captions.sort_by(|a, b| a.0.start.total_cmp(&b.0.start));
        let mut prior = None::<(&Clip, String)>;
        for &(clip, context) in captions.iter() {
            let normalized: String = context
                .chars()
                .filter(|glyph| glyph.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            let reading_units = caption_reading_units(&normalized);
            let end = clip.start + clip.duration;
            if reading_units >= 18 && reading_units as f64 / clip.duration > 20.0 {
                findings.push(ReviewFinding {
                    kind: ReviewKind::DenseCaption,
                    clip_id: &clip.id,
                    span: Span {
                        start: clip.start,
                        end,
                    },
                    context,
                });
            }
            if reading_units >= 8
                && let Some((before, words)) = prior.as_ref()
                && *words == normalized
                && (clip.start - before.start - before.duration).abs() <= 2.0
            {
                findings.push(ReviewFinding {
                    kind: ReviewKind::RepeatedCaption,
                    clip_id: &clip.id,
                    span: Span {
                        start: before.start,
                        end: end.max(before.start + before.duration),
                    },
                    context,
                });
            }
            prior = Some((clip, normalized));
        }
    }
    shots.sort_by(|a, b| a.start.total_cmp(&b.start));
    for [before, shot, after] in shots.windows(3).map(|three| [three[0], three[1], three[2]]) {
        let end = shot.start + shot.duration;
        if shot.duration < 0.42
            && (shot.start - before.start - before.duration).abs() <= 0.08
            && (after.start - end).abs() <= 0.08
            && shot.transition_in.is_none()
            && after.transition_in.is_none()
        {
            findings.push(ReviewFinding {
                kind: ReviewKind::ShortShot,
                clip_id: &shot.id,
                span: Span {
                    start: shot.start,
                    end,
                },
                context: if shot.name.is_empty() {
                    &shot.id
                } else {
                    &shot.name
                },
            });
        }
    }
    findings.sort_by(|a, b| a.span.start.total_cmp(&b.span.start));
    findings
}

fn caption_reading_units(text: &str) -> usize {
    text.chars()
        .filter(|glyph| glyph.is_alphanumeric())
        .map(|glyph| usize::from(is_east_asian(glyph)) + 1)
        .sum()
}

/// One conservative edit that can be previewed for an individual finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewFixKind {
    /// Remove the later title while leaving its audio and picture in place.
    RemoveRepeat,
    /// Extend a caption into proven blank space on the same track.
    ExtendCaption,
    /// Remove the short shot and extend the preceding source, including its sound.
    ExtendPreviousShot,
    /// Remove the short shot and slip the following source earlier, including its sound.
    ExtendFollowingShot,
}

/// A proposed command, ready to test on a copy before applying it.
#[derive(Debug)]
pub struct ReviewFix {
    /// Which change would be made.
    pub kind: ReviewFixKind,
    /// The exact edit that was proposed.
    pub command: Command,
}

impl ReviewFix {
    /// Tries the proposed command on a copy with independent IDs.
    pub fn preview(&self, source: &Project) -> Result<Project, CommandError> {
        let mut copy = source.clone();
        let mut mint = IdMint::default();
        mint.adopt_project(&copy);
        commands::apply(&mut copy, &mut mint, self.command.clone())?;
        Ok(copy)
    }
}

/// Chooses a definite change when the relevant source and lane have room.
pub fn review_fix(project: &Project, finding: &ReviewFinding<'_>) -> Option<ReviewFix> {
    let timeline = project.active();
    let clip = timeline.clip(finding.clip_id)?;
    let remove = || Command::RemoveClips {
        clip_ids: vec![clip.id.clone()],
        ripple: false,
    };
    let trim = |id: &str, edge: TrimEdge, delta: f64| Command::TrimClip {
        clip_id: id.to_owned(),
        edge,
        delta,
        ripple: false,
    };
    if finding.kind == ReviewKind::ShortShot {
        let (neighbour, kind, edge, delta) = shot_extension(project, timeline, clip)?;
        return Some(ReviewFix {
            kind,
            command: Command::Batch {
                commands: vec![remove(), trim(&neighbour.id, edge, delta)],
            },
        });
    }
    let text = clip.text.as_ref()?;
    if clip.kind != ClipKind::Text
        || !plain_review_clip(clip)
        || text.highlight.is_some()
        || crate::bilingual::pairs(timeline)
            .iter()
            .any(|pair| pair.source_id == clip.id || pair.translation_id == clip.id)
    {
        return None;
    }
    if finding.kind == ReviewKind::RepeatedCaption {
        return Some(ReviewFix {
            kind: ReviewFixKind::RemoveRepeat,
            command: remove(),
        });
    }
    let end = clip.start + clip.duration;
    let (_, ceiling) = timeline.room_around(&clip.id)?;
    let extra = (caption_reading_units(&text.content) as f64 / 19.5 - clip.duration).max(0.08);
    let extension_fits = (ceiling.min(timeline.duration()) - end) >= extra
        && !timeline.clips.iter().any(|other| {
            other.id != clip.id
                && other.track_id == clip.track_id
                && other.start < end + extra
                && other.start + other.duration > end
        });
    if extra > 1.5 || !extension_fits {
        return None;
    }
    Some(ReviewFix {
        kind: ReviewFixKind::ExtendCaption,
        command: trim(&clip.id, TrimEdge::End, extra),
    })
}

fn plain_review_clip(clip: &Clip) -> bool {
    clip.speed == 1.0
        && clip.speed_curve.is_none()
        && clip.keys.is_empty()
        && clip.masks.is_empty()
        && clip.motion.is_none()
        && clip.transition_in.is_none()
        && clip
            .filters
            .iter()
            .chain(&clip.video_effects)
            .all(|link| link.keys.is_empty())
        && commands::clip_group(clip).is_none()
}

fn shot_extension<'a>(
    project: &Project,
    timeline: &'a Timeline,
    shot: &Clip,
) -> Option<(&'a Clip, ReviewFixKind, TrimEdge, f64)> {
    let eligible = |clip: &Clip| {
        clip.kind == ClipKind::Video
            && clip.track_id == shot.track_id
            && plain_review_clip(clip)
            && clip.detached_from.is_none()
            && !timeline
                .clips
                .iter()
                .any(|other| other.detached_from.as_deref() == Some(&clip.id))
    };
    if Some(shot.track_id.as_str()) != timeline.background_lane()
        || !eligible(shot)
        || crate::multicam::Sync::of(timeline).is_some()
    {
        return None;
    }
    let end = shot.start + shot.duration;
    let touches = 1e-7;
    if timeline.clips.iter().any(|other| {
        other.id != shot.id
            && other.track_id == shot.track_id
            && other.start < end - touches
            && other.start + other.duration > shot.start + touches
    }) {
        return None;
    }
    let bounds = |clip: &Clip| {
        let media = project.media_by_id(&clip.media_id)?;
        (!media.placeholder && !media.missing)
            .then_some(media.duration?)
            .filter(|length| length.is_finite())
    };
    for other in timeline
        .clips
        .iter()
        .filter(|clip| clip.id != shot.id && eligible(clip))
    {
        if (other.start + other.duration - shot.start).abs() <= touches
            && bounds(other).is_some_and(|length| {
                other.source_start + other.duration + shot.duration <= length + 1e-9
            })
        {
            return Some((
                other,
                ReviewFixKind::ExtendPreviousShot,
                TrimEdge::End,
                shot.duration,
            ));
        }
    }
    for other in timeline
        .clips
        .iter()
        .filter(|clip| clip.id != shot.id && eligible(clip))
    {
        if (other.start - end).abs() <= touches
            && bounds(other)
                .is_some_and(|length| other.source_start + other.duration <= length + 1e-9)
            && other.source_start + 1e-9 >= shot.duration
        {
            return Some((
                other,
                ReviewFixKind::ExtendFollowingShot,
                TrimEdge::Start,
                -shot.duration,
            ));
        }
    }
    None
}

fn is_east_asian(glyph: char) -> bool {
    matches!(glyph, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

/// An existing timeline item that matched a search.
#[derive(Debug, PartialEq)]
pub struct SearchHit<'a> {
    /// The bookmark or text clip ID.
    pub id: &'a str,
    /// The timeline timestamp of the item.
    pub at: f64,
    /// The marker label or full text clip, preserving spelling and case.
    pub context: &'a str,
    /// Whether the item is a marker rather than a text clip.
    pub marker: bool,
}

/// Matches all whitespace-separated terms, ignoring case. No media is read.
pub fn search<'a>(timeline: &'a Timeline, query: &str) -> Vec<SearchHit<'a>> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let markers = timeline.bookmarks.iter().map(|mark| SearchHit {
        id: &mark.id,
        at: mark.at,
        context: &mark.label,
        marker: true,
    });
    let text_clips = timeline.clips.iter().filter_map(|clip| {
        if clip.kind != ClipKind::Text {
            return None;
        }
        Some(SearchHit {
            id: &clip.id,
            at: clip.start,
            context: &clip.text.as_ref()?.content,
            marker: false,
        })
    });
    let mut hits: Vec<_> = markers
        .chain(text_clips)
        .filter(|hit| {
            let text = hit.context.to_lowercase();
            hit.at.is_finite() && terms.iter().all(|term| text.contains(term))
        })
        .collect();
    hits.sort_by(|a, b| a.at.total_cmp(&b.at));
    hits
}

/// Looks up a chapter from its first marker to the next distinct chapter
/// boundary or, for the final chapter, to the end of the timeline.
pub fn chapter_span(timeline: &Timeline, bookmark_id: &str) -> Option<Span> {
    let duration = timeline.duration();
    let start = timeline
        .bookmarks
        .iter()
        .find(|mark| mark.id == bookmark_id && mark.chapter)?
        .at;
    if !start.is_finite() || start < 0.0 || start >= duration {
        return None;
    }
    let end = timeline
        .bookmarks
        .iter()
        .filter(|mark| mark.chapter && mark.at > start && mark.at < duration)
        .map(|mark| mark.at)
        .min_by(f64::total_cmp)
        .unwrap_or(duration);
    Some(Span { start, end })
}
