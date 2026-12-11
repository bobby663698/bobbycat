// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actions for the selected sentence's caption assistance controls.

use crate::i18n::{t, tf};
use crate::studio::Studio;
use concat_project::Command;
use concat_project::caption_layout::{recommended_hold, suggest_with_terms};
use concat_project::caption_timing::{CaptionHighlight, TimingOrigin, highlight_intervals};
use concat_project::commands::ClipPatch;
use concat_project::model::{Clip, ClipKind, TextStyle};
use slint::{Model, SharedString, VecModel};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub(crate) enum Action {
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
) -> Result<(), &'static str> {
    studio.flush_commit();
    let clip = selected(studio, track_id)
        .filter(|clip| clip.id == clip_id)
        .ok_or("captions.assistReselect")?;
    if studio.locked(&clip.track_id) {
        return Err("captions.assistLocked");
    }
    let patch = text_patch(clip.text.as_ref().unwrap(), clip.duration, action)?;
    if let Some(style) = patch {
        studio.apply(Command::UpdateClip {
            clip_id: clip_id.to_owned(),
            patch: ClipPatch {
                text: Some(Some(style)),
                ..Default::default()
            },
        });
    }
    Ok(())
}

fn text_patch(
    style: &TextStyle,
    duration: f64,
    action: Action,
) -> Result<Option<TextStyle>, &'static str> {
    let mut next = style.clone();
    match action {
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
        let video = &studio.timeline().video;
        let portrait = video.height > video.width;
        let safe_height = if portrait {
            video.height * 3 / 5
        } else {
            video.height * 4 / 5
        };
        let line_height =
            (style.font_size * f64::from(video.height) * style.line_height).ceil() as u32;
        let suggested = suggest_with_terms(
            &style.content,
            if portrait { 24 } else { 42 },
            safe_height,
            line_height,
            protected_terms,
        );
        if let Some(minimum) = recommended_hold(&style.content)
            && clip.duration < minimum
        {
            let available = format!("{:.1}", clip.duration);
            let recommended = format!("{minimum:.1}");
            advice.push_str(&tf("captions.assistHold", &[&available, &recommended]));
            advice.push('\n');
        }
        if suggested.exceeds_safe_height {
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
    view.set_highlight_on(enabled);
    if view.get_advice() != advice.as_str() {
        view.set_advice(SharedString::from(advice));
    }
}
