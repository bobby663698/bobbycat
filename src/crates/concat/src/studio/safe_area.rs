// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors
//! Output-frame safety review. Scan the existing painted text geometry on request.

use super::{Footprint, Studio, shown};
use crate::ui::{App, SafeAreaGuides, SafeAreaRect, SafeAreaReview, SafeAreaWarning};
use concat_project::model::{Clip, ClipKind, KeyProperty};
use slint::{ComponentHandle as _, Model as _, ModelRc, VecModel};
use std::collections::{HashMap, HashSet};

#[path = "safe_area_geometry.rs"]
mod geometry;
use geometry::{Guides, Rect, Violations};

fn ui_rect(rect: Rect) -> SafeAreaRect {
    SafeAreaRect {
        left: rect.0 as f32,
        top: rect.1 as f32,
        right: rect.2 as f32,
        bottom: rect.3 as f32,
    }
}

fn guides_for(frame: (u32, u32)) -> SafeAreaGuides {
    let guides = Guides::for_frame(frame);
    SafeAreaGuides {
        title: ui_rect(guides.title),
        caption: ui_rect(guides.caption),
        control_right: ui_rect(guides.control_right),
        control_bottom: ui_rect(guides.control_bottom),
    }
}

/// Uses the dimensions and anchor reported by the title painter, the editor's
/// own key interpolation, and the same pixel-space rotated bounds as the stage.
fn placed_bounds(
    clip: &Clip,
    frame: (u32, u32),
    (width, height): (u32, u32),
    (dx, dy): (i32, i32),
    at: f64,
) -> Rect {
    let scale = shown(clip, KeyProperty::Scale, at);
    let rotation = shown(clip, KeyProperty::Rotation, at);
    let (sin, cos) = rotation.to_radians().sin_cos();
    let (dx, dy) = (f64::from(dx) * scale, f64::from(dy) * scale);
    let (w, h) = (f64::from(frame.0), f64::from(frame.1));
    let footprint = Footprint {
        cx: 0.5 + shown(clip, KeyProperty::OffsetX, at) + (dx * cos - dy * sin) / w,
        cy: 0.5 + shown(clip, KeyProperty::OffsetY, at) + (dx * sin + dy * cos) / h,
        w: f64::from(width) * scale / w,
        h: f64::from(height) * scale / h,
        rotation,
    };
    let (half_width, half_height) = footprint.half_bounds(frame);
    Rect(
        footprint.cx - half_width,
        footprint.cy - half_height,
        footprint.cx + half_width,
        footprint.cy + half_height,
    )
}

fn measured_times(clip: &Clip, frame_rate: f64) -> Vec<f64> {
    let last_visible = (clip.duration - 1.0 / frame_rate).max(0.0);
    let mut times = vec![0.0];
    times.extend(
        clip.keys
            .iter()
            .filter(|key| {
                matches!(
                    key.property,
                    KeyProperty::Scale
                        | KeyProperty::OffsetX
                        | KeyProperty::OffsetY
                        | KeyProperty::Rotation
                        | KeyProperty::Opacity
                )
            })
            .map(|key| (key.at * clip.duration).min(last_visible)),
    );
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

impl Studio {
    fn safe_area_scope(&self, review: &SafeAreaReview<'_>) -> String {
        let Some(session) = self.session.as_ref() else {
            return String::new();
        };
        let (width, height) = self.output_size();
        format!(
            "{:?}/{:?}/{}/{width}x{height}/{}/{}/{}/{:?}",
            session.path(),
            self.timeline().id,
            self.revision,
            review.get_check_titles(),
            review.get_check_captions(),
            review.get_reserve_controls(),
            self.timeline()
                .tracks
                .iter()
                .map(|track| self.locked(&track.id))
                .collect::<Vec<_>>(),
        )
    }

    /// Called on editor publish. Retains results on playback/seek and clears them
    /// when the project, timeline, output, edit revision, or check rules change.
    pub(crate) fn publish_safe_area(&self, app: &App) {
        let review = app.global::<SafeAreaReview>();
        let guides = guides_for(self.output_size());
        if guides != review.get_guides() {
            review.set_guides(guides);
        }
        if review.get_checked()
            && review.get_report_scope().as_str() != self.safe_area_scope(&review)
        {
            review.set_checked(false);
            review.set_incomplete(false);
            review.set_warnings(ModelRc::default());
            review.set_report_scope("".into());
        }
    }

    pub(crate) fn scan_safe_area(&mut self, app: &App) {
        self.flush_commit();
        self.publish_safe_area(app);
        let review = app.global::<SafeAreaReview>();
        let scope = self.safe_area_scope(&review);
        let frame = self.output_size();
        let (titles, captions, controls) = (
            review.get_check_titles(),
            review.get_check_captions(),
            review.get_reserve_controls(),
        );
        if scope.is_empty() || frame.0 == 0 || frame.1 == 0 || !(titles || captions || controls) {
            return;
        }
        let timeline = self.timeline();
        let clips: HashMap<_, _> = timeline
            .clips
            .iter()
            .filter_map(|clip| {
                (clip.kind == ClipKind::Text
                    && clip.duration > 0.0
                    && clip
                        .text
                        .as_ref()
                        .is_some_and(|text| !text.content.trim().is_empty() && text.opacity > 0.0)
                    && timeline
                        .track(&clip.track_id)
                        .is_some_and(|track| track.visible))
                .then_some((clip.id.as_str(), clip.as_ref()))
            })
            .collect();

        let mut warnings = Vec::new();
        let mut complete = true;
        if !clips.is_empty() {
            let (painted, ready) = self.host.titles.ready(self.project(), frame.0, frame.1);
            complete = ready;
            let guides = Guides::for_frame(frame);
            let frame_rate = f64::from(self.frame_rate()).max(1.0);
            let mut checked = HashSet::new();
            for painted in &painted {
                let id = painted.clip_id.as_str();
                let Some(&clip) = clips.get(id) else {
                    continue;
                };
                if painted.block.0 == 0 || painted.block.1 == 0 {
                    continue;
                }
                // Plain word highlights can fan one clip out into cached stills.
                // The title painter preserves the base layout for those stills.
                if !checked.insert(id) {
                    continue;
                }
                for local in measured_times(clip, frame_rate) {
                    let at = local / clip.duration;
                    if shown(clip, KeyProperty::Opacity, at) <= 0.0 {
                        continue;
                    }
                    let bounds = placed_bounds(clip, frame, painted.block, painted.offset, at);
                    let flags = guides.check(bounds, titles, captions, controls);
                    if flags == Violations::default() {
                        continue;
                    }
                    warnings.push(SafeAreaWarning {
                        id: id.into(),
                        name: clip.name.as_str().into(),
                        seconds: (clip.start + local) as f32,
                        title: flags.title,
                        caption: flags.caption,
                        outside: flags.title || flags.caption,
                        blocked: flags.blocked,
                        locked: self.locked(&clip.track_id),
                    });
                    break;
                }
            }
        }
        warnings.sort_by(|a, b| {
            a.seconds
                .total_cmp(&b.seconds)
                .then_with(|| a.id.as_str().cmp(b.id.as_str()))
        });
        review.set_warnings(ModelRc::new(VecModel::from(warnings)));
        review.set_report_scope(scope.into());
        review.set_incomplete(!complete);
        review.set_checked(true);
    }

    pub(crate) fn jump_safe_area(&mut self, app: &App, id: &str, seconds: f32) {
        self.flush_commit();
        self.publish_safe_area(app);
        let review = app.global::<SafeAreaReview>();
        if !review.get_checked()
            || !review
                .get_warnings()
                .iter()
                .any(|warning| warning.id.as_str() == id && warning.seconds == seconds)
        {
            return;
        }
        let Some(clip) = self.clip(id) else {
            return;
        };
        let locked = self.locked(&clip.track_id);
        if self.voiceover.recording() {
            self.seek(seconds);
            return;
        }
        self.end_audition();
        self.pause();
        self.seek(seconds);
        if !locked && self.playhead == seconds {
            self.transition_selected = None;
            self.selection = vec![id.to_owned()];
        }
    }
}
