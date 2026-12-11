// SPDX-License-Identifier: AGPL-3.0-or-later

//! Make an editable, time-rebased short from a selection on one timeline.

use std::sync::Arc;

use crate::model::{Clip, ParamKey, Project, Timeline, ranges::MIN_CLIP_DURATION, rewindow};
use crate::speed;

/// Where the short starts and stops on the source timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    /// Inclusive start, in seconds.
    pub start: f64,
    /// Exclusive end, in seconds.
    pub end: f64,
}

/// Inputs already available to the editor. Every selection defines a time window across tracks.
pub enum Selection<'a> {
    /// A timeline range, including one supplied by a chapter picker.
    Range(Span),
    /// Caption search hits or clips selected on one or more tracks.
    Clips(&'a [String]),
    /// Two existing bookmark IDs, in chronological order.
    Bookmarks {
        /// The start bookmark.
        start: &'a str,
        /// The end bookmark.
        end: &'a str,
    },
}

/// The new edit. Relative asset paths still resolve from the original project directory.
pub struct Short {
    /// Independent one-timeline project with the short starting at zero.
    pub project: Project,
    /// Requested source window, including any empty lead or tail.
    pub span: Span,
}

/// Why no short was created.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ShortError {
    /// The explicit timeline ID no longer exists.
    #[error("The selected timeline is unavailable.")]
    MissingTimeline,
    /// A selected clip or marker is missing, or the selection is empty.
    #[error("Select existing clips or two existing markers.")]
    MissingSelection,
    /// The range is empty, non-finite, reversed or outside the source timeline.
    #[error("The short needs an ordered range within the timeline.")]
    InvalidSpan,
    /// There are no clips in the requested time range.
    #[error("No clips overlap the selected range.")]
    Empty,
    /// A boundary leaves a sliver the project format would extend on reopen.
    #[error("The selected range leaves a fragment shorter than the editor can store: {0}.")]
    TooShort(String),
}

/// Cuts a snapshot of the requested timeline. The source edit and its history stay available.
pub fn extract(
    project: &Project,
    timeline_id: &str,
    selection: Selection<'_>,
) -> Result<Short, ShortError> {
    let source = project
        .timelines
        .iter()
        .find(|timeline| timeline.id == timeline_id)
        .ok_or(ShortError::MissingTimeline)?;
    let span = resolve(source, selection)?;
    let mut timeline = (**source).clone();
    timeline.clips.clear();
    for clip in &source.clips {
        let start = clip.start.max(span.start);
        let end = (clip.start + clip.duration).min(span.end);
        if start >= end {
            continue;
        }
        if end - start + 1e-9 < MIN_CLIP_DURATION {
            return Err(ShortError::TooShort(clip.id.clone()));
        }
        timeline.clips.push(Arc::new(crop(clip, span, start, end)));
    }
    if timeline.clips.is_empty() {
        return Err(ShortError::Empty);
    }
    timeline
        .bookmarks
        .retain(|mark| span.start <= mark.at && mark.at < span.end);
    for mark in &mut timeline.bookmarks {
        mark.at -= span.start;
    }
    timeline.scene.clear();
    timeline.variant_of = None;
    timeline.minimum_duration = None;
    let length = span.end - span.start;
    if length - timeline.duration() > 1e-9 {
        timeline.minimum_duration = Some(length);
    }
    let mut short = project.clone();
    short.timelines = vec![Arc::new(timeline)];
    short.active_timeline_id = timeline_id.to_owned();
    short.scenes.clear();
    // Unread source entries have no known bounds and cannot be included safely.
    short.unread = Default::default();
    Ok(Short {
        project: short,
        span,
    })
}

fn resolve(timeline: &Timeline, selection: Selection<'_>) -> Result<Span, ShortError> {
    let span = match selection {
        Selection::Range(span) => span,
        Selection::Clips(ids) => {
            if ids.is_empty() {
                return Err(ShortError::MissingSelection);
            }
            let mut start = f64::INFINITY;
            let mut end: f64 = 0.0;
            for id in ids {
                let clip = timeline.clip(id).ok_or(ShortError::MissingSelection)?;
                start = start.min(clip.start);
                end = end.max(clip.start + clip.duration);
            }
            Span { start, end }
        }
        Selection::Bookmarks { start, end } => {
            let at = |id| {
                timeline
                    .bookmarks
                    .iter()
                    .find(|mark| mark.id == id)
                    .map(|mark| mark.at)
                    .ok_or(ShortError::MissingSelection)
            };
            Span {
                start: at(start)?,
                end: at(end)?,
            }
        }
    };
    if !span.start.is_finite()
        || !span.end.is_finite()
        || span.start < 0.0
        || span.end <= span.start
        || span.end > timeline.duration()
    {
        return Err(ShortError::InvalidSpan);
    }
    Ok(span)
}

pub(crate) fn crop(source: &Clip, span: Span, start: f64, end: f64) -> Clip {
    let mut clip = source.clone();
    clip.start = start - span.start;
    if start == source.start && end == source.start + source.duration {
        return clip;
    }

    let from = start - source.start;
    let to = end - source.start;
    clip.duration = end - start;
    clip.source_start += speed::source_consumed(source, from);
    clip.rewindow_keys(source.duration, from, to);
    speed::refit_curve(&mut clip, source.duration, from, to);
    let fractions = (from / source.duration, to / source.duration);
    for (mask, original) in clip.masks.iter_mut().zip(&source.masks) {
        for (name, keys) in &mut mask.keys {
            *keys = rewindow(
                original
                    .keys_on(name)
                    .iter()
                    .map(|key| (key.at, key.value, key.ease)),
                fractions,
                |at| original.value_at(name, at),
            )
            .into_iter()
            .map(|(at, value, ease)| ParamKey { at, value, ease })
            .collect();
        }
    }
    if let Some(mut motion) = clip.motion.take() {
        if from > 0.0 {
            motion.enter = None;
        }
        if to < source.duration {
            motion.exit = None;
        }
        clip.motion = motion.tidy();
    }
    // A new cut must not replay the original entrance or exit at the new boundary.
    if from > 0.0 {
        clip.fade_in = 0.0;
        clip.transition_in = None;
    }
    if to < source.duration {
        clip.fade_out = 0.0;
    }
    if let Some(highlight) = clip.text.as_mut().and_then(|text| text.highlight.as_mut()) {
        highlight.tokens.retain_mut(|token| {
            token.start = (token.start - from).clamp(0.0, clip.duration);
            token.stop = (token.stop - from).clamp(0.0, clip.duration);
            token.start < token.stop
        });
    }
    clip
}
