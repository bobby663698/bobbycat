// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actions for the selected sentence's caption assistance controls.

use crate::i18n::{t, tf};
use crate::studio::Studio;
use concat_project::Command;
use concat_project::caption_layout::{CaptionLayout, recommended_hold, suggest_with_terms};
use concat_project::caption_timing::{CaptionHighlight, TimingOrigin, highlight_intervals};
use concat_project::commands::ClipPatch;
use concat_project::model::{Clip, ClipKind, TextStyle, VideoSettings};
use slint::{Model, SharedString, VecModel};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Wrap,
    Estimate,
    Toggle,
    Retime {
        index: i32,
        start: String,
        end: String,
    },
}

fn selected<'a>(studio: &'a Studio, track_id: Option<&str>) -> Option<&'a Clip> {
    let selected = studio.sole_selection()?;
    studio.clip(&selected).filter(|clip| {
        clip.kind == ClipKind::Text
            && Some(clip.track_id.as_str()) == track_id
            && clip.text.is_some()
    })
}

pub(crate) fn apply(
    studio: &mut Studio,
    track_id: Option<&str>,
    clip_id: &str,
    action: Action,
    terms: &[String],
) -> Result<(), &'static str> {
    studio.flush_commit();
    let clip = selected(studio, track_id)
        .filter(|clip| clip.id == clip_id)
        .ok_or("captions.assistReselect")?;
    if studio.locked(&clip.track_id) {
        return Err("captions.assistLocked");
    }
    let style = clip.text.as_ref().unwrap();
    let patch = text_patch(style, clip.duration, &studio.timeline().video, terms, action)?;
    if let Some(style) = patch {
        studio.apply_manual_batch(vec![Command::UpdateClip {
            clip_id: clip_id.to_owned(),
            patch: ClipPatch {
                text: Some(Some(style)),
                ..Default::default()
            },
        }]);
    }
    Ok(())
}

/// Keep the editor's hard breaks. A proposed wrap only inserts characters,
/// never replacing the words or retiming the caption.
fn layout<'a>(
    style: &'a TextStyle,
    video: &VideoSettings,
    terms: &[String],
) -> CaptionLayout<'a> {
    let height = f64::from(video.height);
    let safe: f64 = if video.height > video.width { 0.6 } else { 0.8 };
    let box_height = if style.max_height > 0.0 { style.max_height } else { 1.0 };
    let safe_height = (height * safe.min(box_height)) as u32;
    let line_height = (style.font_size * height * style.line_height.max(0.5)).ceil() as u32;
    let width = if style.max_width > 0.0 { style.max_width.min(1.0) } else { 1.0 };
    suggest_with_terms(
        &style.content,
        caption_columns(video, width, style.font_size, style.tracking),
        safe_height,
        line_height,
        terms,
    )
}

pub(crate) fn caption_columns(video: &VideoSettings, width: f64, size: f64, tracking: f64) -> usize {
    let advance = (size + tracking).max(0.01);
    let columns = 2.0 * width * f64::from(video.width) / (advance * f64::from(video.height.max(1)));
    (columns.floor() as usize).max(1)
}

fn break_positions(text: &str, suggestion: &CaptionLayout<'_>) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut previous = 0;
    for line in &suggestion.lines {
        // Each line is a verbatim slice of the original text.
        let Some(gap) = text[previous..].find(line.text) else { return Vec::new() };
        let start = previous + gap;
        if previous != 0 && !text[previous..start].contains('\n') {
            positions.push(start);
        }
        previous = start + line.text.len();
    }
    positions
}

fn apply_breaks(style: &TextStyle, positions: &[usize]) -> Option<TextStyle> {
    if positions.is_empty() {
        return None;
    }
    let mut next = style.clone();
    for &byte in positions.iter().rev() {
        let at = next.content[..byte].chars().count();
        next.content.insert(byte, '\n');
        next.edit_runs(concat_project::runs::TextEdit { at, removed: 0, inserted: 1 });
        if let Some(mark) = &mut next.highlight
            && mark.text == style.content
        {
            for token in &mut mark.tokens {
                token.first += usize::from(token.first >= at);
                token.end += usize::from(token.end > at);
            }
        }
    }
    if let Some(mark) = &mut next.highlight
        && mark.text == style.content
    {
        mark.text.clone_from(&next.content);
    }
    Some(next)
}

fn split_term_or_number(text: &str, terms: &[String]) -> bool {
    text.match_indices('\n').any(|(at, _)| {
        let left = text[..at].trim_end();
        let right = text[at + 1..].trim_start();
        let digits = |s: &str| s.chars().next().is_some_and(char::is_numeric);
        let separator = [',', '.', ':', '/', '-', '，', '．', '：', '／', '－'];
        (left.trim_end_matches(separator).ends_with(char::is_numeric)
            && digits(right.trim_start_matches(separator)))
            || terms.iter().any(|term| {
                term.char_indices().skip(1).any(|(i, _)| {
                    left.ends_with(&term[..i]) && right.starts_with(&term[i..])
                })
            })
    })
}

fn text_patch(
    style: &TextStyle,
    duration: f64,
    video: &VideoSettings,
    terms: &[String],
    action: Action,
) -> Result<Option<TextStyle>, &'static str> {
    let mut next = style.clone();
    match action {
        Action::Wrap => {
            let suggested = layout(style, video, terms);
            return Ok(apply_breaks(style, &break_positions(&style.content, &suggested)));
        }
        Action::Estimate => {
            let timing = CaptionHighlight::estimate(&style.content, duration);
            if timing.tokens.is_empty() {
                return Err("captions.assistEmpty");
            }
            next.highlight = Some(timing);
        }
        Action::Toggle => {
            let timing = next
                .highlight
                .as_mut()
                .filter(|timing| timing.text == style.content)
                .ok_or("captions.assistNoTiming")?;
            timing.enabled = !timing.enabled;
        }
        Action::Retime { index, start, end } => {
            let index = usize::try_from(index).map_err(|_| "captions.assistToken")?;
            let start = start
                .trim()
                .parse()
                .map_err(|_| "captions.assistStartInvalid")?;
            let end = end
                .trim()
                .parse()
                .map_err(|_| "captions.assistEndInvalid")?;
            let timing = next
                .highlight
                .as_mut()
                .filter(|timing| timing.text == style.content)
                .ok_or("captions.assistNoTiming")?;
            if !timing.retime(index, start, end, duration) {
                return Err("captions.assistRangeInvalid");
            }
        }
    }
    Ok((next != *style).then_some(next))
}

pub(crate) fn publish(
    studio: &Studio,
    track_id: Option<&str>,
    protected_terms: &[String],
    view: crate::ui::CaptionAssist<'_>,
) {
    let clip = selected(studio, track_id);
    let id = clip.map_or("", |clip| clip.id.as_str());
    let changed_selection = view.get_clip_id() != id;
    if changed_selection {
        view.set_clip_id(id.into());
        view.set_feedback("".into());
    }
    view.set_editable(clip.is_some_and(|clip| !studio.locked(&clip.track_id)));
    let mut rows = Vec::<crate::ui::CaptionAssistToken>::new();
    let mut advice = String::new();
    let mut wrap_label = "";
    let mut enabled = false;
    if let Some(clip) = clip {
        let style = clip.text.as_ref().unwrap();
        if let Some(mark) = style
            .highlight
            .as_ref()
            .filter(|mark| mark.text == style.content)
        {
            enabled = mark.enabled;
            for token in &mark.tokens {
                let label: String = style
                    .content
                    .chars()
                    .skip(token.first)
                    .take(token.end.saturating_sub(token.first))
                    .collect();
                let origin = match token.origin {
                    TimingOrigin::Estimated => t("captions.assistEstimated"),
                    TimingOrigin::Recognizer => t("captions.assistRecognized"),
                    TimingOrigin::Manual => t("captions.assistManual"),
                };
                rows.push(crate::ui::CaptionAssistToken {
                    label: format!("{label} · {origin}").into(),
                    start: token.start.to_string().into(),
                    end: token.stop.to_string().into(),
                });
            }
            if enabled
                && (highlight_intervals(style, clip.duration).is_none()
                    || !clip.keys.is_empty()
                    || clip.motion.is_some()
                    || !clip.masks.is_empty()
                    || !clip.video_effects.is_empty()
                    || clip.transition_in.is_some()
                    || clip.fade_in != 0.0
                    || clip.fade_out != 0.0)
            {
                advice.push_str(&t("captions.assistUnavailable"));
                advice.push('\n');
            }
        }
        let suggested = layout(style, &studio.timeline().video, protected_terms);
        let zh = crate::i18n::current() == "zh-Hans";
        if split_term_or_number(&style.content, protected_terms) {
            advice.push_str(if zh {
                "手动换行拆开了术语或数字，请核对原文。\n"
            } else {
                "A manual break splits a term or number. Check the original wording.\n"
            });
        }
        if !break_positions(&style.content, &suggested).is_empty() {
            wrap_label = if zh { "采用建议换行" } else { "Apply suggested breaks" };
        }
        if let Some(minimum) = recommended_hold(&style.content)
            && clip.duration < minimum
        {
            let available = format!("{:.1}", clip.duration);
            let recommended = format!("{minimum:.1}");
            advice.push_str(&tf("captions.assistHold", &[&available, &recommended]));
            advice.push('\n');
        }
        if suggested.lines.len() > 2 || suggested.exceeds_safe_height {
            advice.push_str(&t("captions.assistHeight"));
            advice.push('\n');
        }
        if suggested.lines.iter().any(|line| line.exceeds_limit) {
            advice.push_str(&t("captions.assistWidth"));
            advice.push('\n');
        }
        for line in suggested.lines {
            advice.push_str(line.text);
            advice.push('\n');
        }
    }
    if !view.get_tokens().iter().eq(rows.iter().cloned()) {
        let labels: Vec<_> = rows.iter().map(|row| row.label.clone()).collect();
        view.set_labels(Rc::new(VecModel::from(labels)).into());
        view.set_tokens(Rc::new(VecModel::from(rows)).into());
        if view.get_token_index() >= view.get_tokens().row_count() as i32 {
            view.set_token_index(0);
        }
    }
    if changed_selection {
        view.set_token_index(0);
    }
    view.set_wrap_label(wrap_label.into());
    view.set_highlight_on(enabled);
    if view.get_advice() != advice.as_str() {
        view.set_advice(SharedString::from(advice));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{RunStyle, TextRun};

    #[test]
    fn suggested_breaks_keep_names_numbers_hard_breaks_and_token_times() {
        let terms = ["李小龙".to_owned()];
        let content = "本片由李小龙演示１，２３４．５６元\n下一行";
        let video = VideoSettings {
            width: 540,
            height: 960,
            ..Default::default()
        };
        let style = TextStyle {
            content: content.into(),
            font_size: 0.1,
            max_width: 0.9,
            tracking: 0.0,
            runs: vec![TextRun {
                start: 3,
                end: 6,
                style: RunStyle {
                    color: Some("#FFCC00".into()),
                    ..Default::default()
                },
            }],
            highlight: Some(CaptionHighlight::estimate(content, 3.0)),
            ..Default::default()
        };
        let suggestion = layout(&style, &video, &terms);
        assert!(suggestion.lines.len() > 2);
        assert!(suggestion.lines.iter().any(|line| line.exceeds_limit));
        let next = text_patch(&style, 3.0, &video, &terms, Action::Wrap)
            .unwrap()
            .unwrap();
        assert!(next.content.contains("李小龙"));
        assert!(next.content.contains("１，２３４．５６"));
        assert!(next.content.ends_with("\n下一行"));
        assert_eq!(next.content.replace('\n', ""), content.replace('\n', ""));
        let run = &next.runs[0];
        let colored: String = next
            .content
            .chars()
            .skip(run.start)
            .take(run.end - run.start)
            .collect();
        assert_eq!(colored.trim(), "李小龙");
        let timing = next.highlight.as_ref().unwrap();
        assert_eq!(timing.text, next.content);
        let original = style.highlight.as_ref().unwrap();
        assert_eq!(timing.tokens.len(), original.tokens.len());
        for (a, b) in original.tokens.iter().zip(&timing.tokens) {
            assert_eq!((a.start, a.stop, a.origin), (b.start, b.stop, b.origin));
            let before: String = content
                .chars()
                .skip(a.first)
                .take(a.end - a.first)
                .collect();
            let after: String = next
                .content
                .chars()
                .skip(b.first)
                .take(b.end - b.first)
                .collect();
            assert_eq!(before, after);
        }
        assert!(
            text_patch(&next, 3.0, &video, &terms, Action::Wrap)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn two_lines_can_exceed_a_hand_sized_caption_box() {
        let style = TextStyle {
            content: "一行\n二行".into(),
            max_height: 0.07,
            font_size: 0.05,
            line_height: 1.0,
            ..Default::default()
        };
        let video = VideoSettings::default();
        assert!(layout(&style, &video, &[]).exceeds_safe_height);
        let automatic = TextStyle { max_height: 0.0, ..style };
        assert!(!layout(&automatic, &video, &[]).exceeds_safe_height);
    }

    #[test]
    fn broken_names_and_formatted_numbers_warn_without_rewriting_the_source() {
        let terms = ["李小龙".to_owned()];
        assert!(split_term_or_number("来宾李\n小龙", &terms));
        assert!(split_term_or_number("售价１，\n２３４．５６元", &terms));
        assert!(split_term_or_number("时间 10:\n35", &terms));
        assert!(!split_term_or_number("来宾\n李小龙", &terms));
        assert!(!split_term_or_number("售价\n１，２３４．５６元", &terms));
    }
}
