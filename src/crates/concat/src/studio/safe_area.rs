// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors
//! Output-frame safety review. Scan the existing painted text geometry on request.

use super::{Footprint, Studio};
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

fn margins(review: &SafeAreaReview<'_>) -> [i32; 5] {
    [
        review.get_title_margin(),
        review.get_caption_margin(),
        review.get_caption_bottom(),
        review.get_control_right(),
        review.get_control_bottom(),
    ]
}

fn ui_guides(guides: Guides) -> SafeAreaGuides {
    SafeAreaGuides {
        title: ui_rect(guides.title),
        caption: ui_rect(guides.caption),
        control_right: ui_rect(guides.control_right),
        control_bottom: ui_rect(guides.control_bottom),
    }
}

/// Visit actual output frames, including those between keys. A static title
/// only needs one measurement. Build interpolation tracks once per title.
fn first_violation(
    clip: &Clip,
    frame: (u32, u32),
    rate: f64,
    (width, height): (u32, u32),
    (dx, dy): (i32, i32),
    guides: Guides,
    (titles, captions, controls): (bool, bool, bool),
) -> Option<(f64, Violations, Rect)> {
    let start_frame = |time: f64| ((time * rate - 1e-8).ceil().max(0.0)) as u64;
    let start = start_frame(clip.start);
    let end = start_frame(clip.start + clip.duration);
    let motion = clip.motion.as_ref().and_then(|m| m.engine());
    let animated = motion.is_some() || !clip.keys.is_empty();
    let stop = if animated { end } else { end.min(start.saturating_add(1)) };
    let x = clip.track_on(KeyProperty::OffsetX);
    let y = clip.track_on(KeyProperty::OffsetY);
    let scales = clip.track_on(KeyProperty::Scale);
    let rotations = clip.track_on(KeyProperty::Rotation);
    let opacity = clip.track_on(KeyProperty::Opacity);
    let (w, h) = (f64::from(frame.0), f64::from(frame.1));
    for index in start..stop {
        let seconds = index as f64 / rate;
        let local = (seconds - clip.start).max(0.0);
        let at = local / clip.duration;
        let pose = motion.as_ref().map_or(concat_core::motion::Pose::REST, |m| {
            m.pose_at(local, clip.duration)
        });
        if opacity.value_at(at, clip.opacity) * pose.opacity <= 0.0 {
            continue;
        }
        let scale = (scales.value_at(at, clip.scale) * pose.scale).max(0.001);
        let rotation = rotations.value_at(at, clip.rotation) + pose.rotation;
        let (sin, cos) = rotation.to_radians().sin_cos();
        let sx = scale * pose.stretch_x.max(0.001);
        let sy = scale * pose.stretch_y.max(0.001);
        let (dx, dy) = (f64::from(dx) * sx, f64::from(dy) * sy);
        let footprint = Footprint {
            cx: 0.5 + x.value_at(at, clip.offset_x) + pose.dx + (dx * cos - dy * sin) / w,
            cy: 0.5 + y.value_at(at, clip.offset_y) + pose.dy + (dx * sin + dy * cos) / h,
            w: f64::from(width) * sx / w,
            h: f64::from(height) * sy / h,
            rotation,
        };
        let (half_width, half_height) = footprint.half_bounds(frame);
        let bounds = Rect(
            footprint.cx - half_width,
            footprint.cy - half_height,
            footprint.cx + half_width,
            footprint.cy + half_height,
        );
        let flags = guides.check(bounds, titles, captions, controls);
        if flags != Violations::default() {
            return Some((seconds, flags, bounds));
        }
    }
    None
}

impl Studio {
    /// The export report uses the actual picture edge, not the editor's guide margins.
    /// Leave animations to the manual scan, which can check every output frame.
    pub(crate) fn static_text_crosses_edge(
        clip: &Clip,
        painted: &concat_host::TitleClip,
        frame: (u32, u32),
        rate: f64,
    ) -> Option<bool> {
        if !clip.keys.is_empty() || clip.motion.is_some() || !clip.masks.is_empty()
            || !clip.video_effects.is_empty() || clip.transition_in.is_some()
            || clip.fade_in > 0.0 || clip.fade_out > 0.0
            || clip.flip_h || clip.flip_v || clip.duration * rate < 1.0
            || painted.block.0 == 0 || painted.block.1 == 0
        {
            return None;
        }
        let guides = Guides::for_frame(frame).adjusted([0; 5]);
        match first_violation(
            clip, frame, rate, painted.block, painted.offset, guides, (true, false, false),
        ) {
            // A box placed wholly offscreen may be parked there intentionally.
            Some((_, _, bounds)) => guides.title.overlaps(bounds).then_some(true),
            None => Some(false),
        }
    }

    fn safe_area_scope(&self, review: &SafeAreaReview<'_>) -> String {
        let Some(session) = self.session.as_ref() else {
            return String::new();
        };
        let (width, height) = self.output_size();
        format!(
            "{:?}/{:?}/{}/{width}x{height}/{}/{}/{}/{:?}/{:?}",
            session.path(),
            self.timeline().id,
            self.revision,
            review.get_check_titles(),
            review.get_check_captions(),
            review.get_reserve_controls(),
            margins(review),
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
        let guides = ui_guides(Guides::for_frame(self.output_size()).adjusted(margins(&review)));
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
            let guides = Guides::for_frame(frame).adjusted(margins(&review));
            let frame_rate = timeline.video.rate().max(1.0);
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
                if let Some((seconds, flags, _)) = first_violation(
                    clip,
                    frame,
                    frame_rate,
                    painted.block,
                    painted.offset,
                    guides,
                    (titles, captions, controls),
                ) {
                    warnings.push(SafeAreaWarning {
                        id: id.into(),
                        name: clip.name.as_str().into(),
                        seconds: seconds as f32,
                        title: flags.title,
                        caption: flags.caption,
                        outside: flags.title || flags.caption,
                        blocked: flags.blocked,
                        locked: self.locked(&clip.track_id),
                    });
                }
            }
            complete &= checked.len() == clips.len();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_crosses_a_guide_between_safe_endpoints() {
        let mut clip = Clip::blank("t", "lane", ClipKind::Text, "Title", 1.0, 2.0);
        let frame = (100, 100);
        let guides = Guides::for_frame(frame);
        let scan = |clip: &Clip| {
            first_violation(clip, frame, 30.0, (78, 50), (0, 0), guides, (true, false, false))
        };
        assert!(scan(&clip).is_none());
        clip.set_key(KeyProperty::Rotation, 0.0, 0.0, Default::default());
        clip.set_key(KeyProperty::Rotation, 1.0, 180.0, Default::default());
        let (seconds, flags, _) = scan(&clip).unwrap();
        assert!(seconds > 1.0 && seconds < 2.0 && flags.title);
        assert!((seconds * 30.0 - (seconds * 30.0).round()).abs() < 1e-8);
        clip.opacity = 0.0;
        assert!(scan(&clip).is_none());
    }

    #[test]
    fn jump_time_is_the_first_visible_output_frame_after_a_cut() {
        let clip = Clip::blank("t", "lane", ClipKind::Text, "Title", 1.01, 2.0);
        let frame = (100, 100);
        let hit = first_violation(
            &clip, frame, 30.0, (85, 50), (0, 0), Guides::for_frame(frame), (true, false, false),
        );
        assert_eq!(hit.unwrap().0, 31.0 / 30.0);
    }
}
