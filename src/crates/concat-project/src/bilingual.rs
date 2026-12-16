// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Links two existing subtitle clips and tracks whether the translation needs review.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::commands::{CommandError, Outcome};
use crate::model::{Clip, ClipKind, Timeline};
use crate::srt;

const PAIRS: &str = "bilingualSubtitlePairs";

/// A translation and the source text it was last checked against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitlePair {
    /// Original subtitle clip in this timeline.
    pub source_id: String,
    /// Translation clip on a separate track in this timeline.
    pub translation_id: String,
    source_text: String,
}

/// Whether the translation still corresponds to the last confirmed source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranslationStatus {
    /// Both clips exist and the source text is unchanged.
    Current,
    /// The original changed. The existing translation is still usable as text.
    NeedsReview,
    /// A clip is missing, no longer text, or the clips now share a track.
    Unavailable,
}

impl SubtitlePair {
    /// Evaluates the current timeline without modifying either subtitle.
    pub fn status(&self, timeline: &Timeline) -> TranslationStatus {
        match subtitle_clips(timeline, &self.source_id, &self.translation_id) {
            Some((source, _))
                if source
                    .text
                    .as_ref()
                    .is_some_and(|text| text.content == self.source_text) =>
            {
                TranslationStatus::Current
            }
            Some(_) => TranslationStatus::NeedsReview,
            None => TranslationStatus::Unavailable,
        }
    }
}

/// Reads a timeline's links. Projects saved before links were introduced have none.
pub fn pairs(timeline: &Timeline) -> Vec<SubtitlePair> {
    read_pairs(timeline).unwrap_or_default()
}

/// Exports exactly one existing track; other tracks never contribute cues.
pub fn export_track_srt(timeline: &Timeline, track_id: &str) -> Option<String> {
    timeline
        .tracks
        .iter()
        .any(|track| track.id == track_id)
        .then(|| srt::write(&srt::title_cues(timeline, Some(track_id))))
}

fn read_pairs(timeline: &Timeline) -> Result<Vec<SubtitlePair>, CommandError> {
    match timeline.extra.get(PAIRS) {
        Some(value) => {
            serde_json::from_value(value.clone()).map_err(|_| CommandError::InvalidSubtitlePair)
        }
        None => Ok(Vec::new()),
    }
}

pub(crate) fn remap_pairs(timeline: &mut Timeline, clips: &HashMap<String, String>) {
    if !timeline.extra.contains_key(PAIRS) {
        return;
    }
    let Ok(mut pairs) = read_pairs(timeline) else {
        return;
    };
    pairs.retain_mut(|pair| {
        let (Some(source), Some(translation)) =
            (clips.get(&pair.source_id), clips.get(&pair.translation_id))
        else {
            return false;
        };
        pair.source_id.clone_from(source);
        pair.translation_id.clone_from(translation);
        true
    });
    timeline.extra.insert(
        PAIRS.into(),
        serde_json::to_value(pairs).expect("subtitle links serialize"),
    );
}

fn subtitle_clips<'a>(
    timeline: &'a Timeline,
    source_id: &str,
    translation_id: &str,
) -> Option<(&'a Clip, &'a Clip)> {
    let source = timeline.clip(source_id)?;
    let translation = timeline.clip(translation_id)?;
    (source.kind == ClipKind::Text
        && translation.kind == ClipKind::Text
        && source.text.is_some()
        && translation.text.is_some()
        && source.track_id != translation.track_id)
        .then_some((source, translation))
}

pub(crate) fn confirm(
    timeline: &mut Timeline,
    source_id: String,
    translation_id: String,
) -> Result<Outcome, CommandError> {
    let Some((source, _)) = subtitle_clips(timeline, &source_id, &translation_id) else {
        return Err(CommandError::InvalidSubtitlePair);
    };
    let source_text = source
        .text
        .as_ref()
        .ok_or(CommandError::InvalidSubtitlePair)?
        .content
        .clone();
    let mut pairs = read_pairs(timeline)?;
    let next = SubtitlePair {
        source_id,
        translation_id,
        source_text,
    };
    // A deleted counterpart must not prevent the remaining clip from being paired again.
    pairs.retain(|pair| {
        let touches_next = pair.source_id == next.source_id
            || pair.source_id == next.translation_id
            || pair.translation_id == next.source_id
            || pair.translation_id == next.translation_id;
        !touches_next || pair.status(timeline) != TranslationStatus::Unavailable
    });
    if pairs.iter().any(|pair| {
        pair.source_id == next.translation_id
            || pair.translation_id == next.source_id
            || (pair.source_id == next.source_id && pair.translation_id != next.translation_id)
            || (pair.translation_id == next.translation_id && pair.source_id != next.source_id)
    }) {
        return Err(CommandError::InvalidSubtitlePair);
    }
    if let Some(existing) = pairs
        .iter_mut()
        .find(|pair| pair.source_id == next.source_id)
    {
        if *existing == next {
            return Ok(Outcome::default());
        }
        *existing = next;
    } else {
        pairs.push(next);
    }
    timeline.extra.insert(
        PAIRS.into(),
        serde_json::to_value(pairs).expect("subtitle links serialize"),
    );
    Ok(Outcome {
        applied: true,
        ..Outcome::default()
    })
}
