// SPDX-License-Identifier: AGPL-3.0-or-later

//! Caption highlighting uses character ranges and clip-relative seconds.

use crate::model::{RunStyle, TextStyle};
use serde::{Deserialize, Serialize};

/// Describes where a timing value came from.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimingOrigin {
    /// Distributed over a known caption interval, without audio alignment.
    Estimated,
    /// Aligned by a recognizer that returned token boundaries.
    Recognizer,
    /// Supplied or adjusted by the editor.
    Manual,
}

/// One timed character or word.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionToken {
    /// Start of the token, in Unicode scalar offsets.
    pub first: usize,
    /// First character after the token.
    pub end: usize,
    /// Start time relative to the clip origin.
    pub start: f64,
    /// Exclusive end time relative to the clip origin.
    pub stop: f64,
    /// Provenance of the current time range.
    pub origin: TimingOrigin,
}

/// The caption's highlight settings and timeline.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionHighlight {
    /// Content these character ranges refer to.
    pub text: String,
    /// False bypasses highlighting while retaining the timing.
    pub enabled: bool,
    /// Fill of the currently active token.
    pub color: String,
    /// Tokens in textual and temporal order.
    pub tokens: Vec<CaptionToken>,
}

impl CaptionHighlight {
    /// Estimates equally spaced token intervals. Han characters are individual
    /// tokens, Latin letters and digits form runs, and punctuation stays unlit.
    pub fn estimate(text: &str, duration: f64) -> Self {
        let mut spans = Vec::new();
        let mut word = None;
        for (index, ch) in text.chars().enumerate() {
            let han = matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF);
            if ch.is_alphanumeric() && !han {
                word.get_or_insert(index);
                continue;
            }
            if let Some(first) = word.take() {
                spans.push((first, index));
            }
            if han {
                spans.push((index, index + 1));
            }
        }
        if let Some(first) = word {
            spans.push((first, text.chars().count()));
        }
        let count = spans.len() as f64;
        let tokens = if duration.is_finite() && duration > 0.0 {
            spans
                .into_iter()
                .enumerate()
                .map(|(i, (first, end))| CaptionToken {
                    first,
                    end,
                    start: duration * (i as f64 / count),
                    stop: duration * ((i + 1) as f64 / count),
                    origin: TimingOrigin::Estimated,
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            text: text.into(),
            enabled: true,
            color: "#ffd54f".into(),
            tokens,
        }
    }

    /// Adjusts a token without allowing overlap or moving outside the clip.
    pub fn retime(&mut self, index: usize, start: f64, stop: f64, duration: f64) -> bool {
        if index >= self.tokens.len()
            || !duration.is_finite()
            || !start.is_finite()
            || !stop.is_finite()
            || start < 0.0
            || stop <= start
            || stop > duration
            || index
                .checked_sub(1)
                .is_some_and(|i| self.tokens[i].stop > start)
            || self
                .tokens
                .get(index + 1)
                .is_some_and(|next| stop > next.start)
        {
            return false;
        }
        let token = &mut self.tokens[index];
        token.start = start;
        token.stop = stop;
        token.origin = TimingOrigin::Manual;
        true
    }
}

/// Produces a frame-local text style for the shared title painter.
/// Existing per-character styles keep their other properties.
pub fn highlighted_style(style: &TextStyle, time: f64, duration: f64) -> Option<TextStyle> {
    let timing = style
        .highlight
        .as_ref()
        .filter(|h| h.enabled && h.text == style.content)?;
    let length = style.content.chars().count();
    let mut previous = (0, 0.0);
    for token in &timing.tokens {
        if token.first < previous.0
            || token.first >= token.end
            || token.end > length
            || !token.start.is_finite()
            || !token.stop.is_finite()
            || token.start < previous.1
            || token.start >= token.stop
            || !duration.is_finite()
            || token.stop > duration
        {
            return None;
        }
        previous = (token.end, token.stop);
    }
    let token = timing
        .tokens
        .iter()
        .find(|token| token.start <= time && time < token.stop)?;
    let mut styled = style.clone();
    styled.style_range(
        token.first,
        token.end,
        &RunStyle {
            color: Some(timing.color.clone()),
            ..RunStyle::default()
        },
    );
    styled.highlight = None;
    Some(styled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_styles_omit_timing_and_mixed_text_has_character_offsets() {
        let value = serde_json::json!({"content":"中文 test 42！"});
        let mut style: TextStyle = serde_json::from_value(value).unwrap();
        assert_eq!(style.highlight, None);
        assert!(
            serde_json::to_value(&style)
                .unwrap()
                .get("highlight")
                .is_none()
        );
        style.highlight = Some(CaptionHighlight::estimate(&style.content, 4.0));
        let timings = style.highlight.as_ref().unwrap();
        assert_eq!(
            timings
                .tokens
                .iter()
                .map(|t| (t.first, t.end, t.origin))
                .collect::<Vec<_>>(),
            [
                (0, 1, TimingOrigin::Estimated),
                (1, 2, TimingOrigin::Estimated),
                (3, 7, TimingOrigin::Estimated),
                (8, 10, TimingOrigin::Estimated)
            ]
        );
        let reopened: TextStyle =
            serde_json::from_value(serde_json::to_value(&style).unwrap()).unwrap();
        assert_eq!(reopened, style);
    }

    #[test]
    fn frame_style_uses_half_open_manual_timing_and_preserves_word_formatting() {
        let mut style = TextStyle {
            content: "中 text".into(),
            ..Default::default()
        };
        style.style_range(
            2,
            6,
            &RunStyle {
                italic: Some(true),
                ..Default::default()
            },
        );
        let mut timing = CaptionHighlight::estimate(&style.content, 2.0);
        assert!(!timing.retime(1, 0.5, 2.0, 2.0));
        assert!(!timing.retime(1, 1.2, 2.1, 2.0));
        assert!(timing.retime(1, 1.2, 1.8, 2.0));
        assert_eq!(timing.tokens[1].origin, TimingOrigin::Manual);
        style.highlight = Some(timing);
        assert!(highlighted_style(&style, 1.0, 2.0).is_none());
        let frame = highlighted_style(&style, 1.2, 2.0).unwrap();
        assert_eq!(frame.run_style_at(2).color.as_deref(), Some("#ffd54f"));
        assert_eq!(frame.run_style_at(2).italic, Some(true));
        assert_eq!(frame.run_style_at(0).color, None);
        assert!(highlighted_style(&style, 1.8, 2.0).is_none());
        style.highlight.as_mut().unwrap().enabled = false;
        assert!(highlighted_style(&style, 1.2, 2.0).is_none());
        style.highlight.as_mut().unwrap().enabled = true;
        style.content.push('!');
        assert!(highlighted_style(&style, 1.2, 2.0).is_none());
    }
}

/// The half-open plain and highlighted stills that make up a caption.
/// Malformed or disabled timings leave the original title untouched.
pub fn highlight_intervals(
    style: &TextStyle,
    duration: f64,
) -> Option<Vec<(f64, f64, Option<TextStyle>)>> {
    let timing = style.highlight.as_ref()?;
    let mut intervals = Vec::new();
    let mut cursor = 0.0;
    for token in &timing.tokens {
        let painted = highlighted_style(style, token.start, duration)?;
        if cursor < token.start {
            intervals.push((cursor, token.start, None));
        }
        intervals.push((token.start, token.stop, Some(painted)));
        cursor = token.stop;
    }
    if intervals.is_empty() {
        return None;
    }
    if cursor < duration {
        intervals.push((cursor, duration, None));
    }
    Some(intervals)
}

#[cfg(test)]
#[test]
fn frame_input_matches_still_intervals_at_token_boundaries() {
    let mut style = TextStyle {
        content: "中 word".into(),
        ..Default::default()
    };
    let mut timing = CaptionHighlight::estimate(&style.content, 2.0);
    assert!(timing.retime(1, 1.25, 1.75, 2.0));
    style.highlight = Some(timing);
    let intervals = highlight_intervals(&style, 2.0).unwrap();
    for time in [0.0, 0.999, 1.0, 1.249, 1.25, 1.749, 1.75, 1.999] {
        let still = intervals
            .iter()
            .find(|(start, end, _)| *start <= time && time < *end)
            .unwrap();
        assert_eq!(still.2, highlighted_style(&style, time, 2.0), "{time}");
    }
}
