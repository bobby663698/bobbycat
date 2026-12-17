// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The tracking sheet: one frame of the clip, a box drawn on it, and the
//! run that follows the box through the rest of it.
//!
//! The sheet does no photography and no tracking itself. It asks the host
//! for a still of the clip at the playhead, turns a drag on that picture
//! into a box in its own pixels ([`concat_core::roi`]), and asks the host
//! to follow the box; the answer becomes a mask on the clip, keyed on its
//! centre, which is then a mask like any other - drawn, keyed and deleted
//! by the same controls as one drawn by hand.
//!
//! The box is kept in the picture's pixels, never in the sheet's
//! coordinates: the window may be resized between the drag and the press
//! of Follow, and a box stored the other way would move with it.

use std::sync::Arc;

use concat_core::frame::Frame;
use concat_core::motion::{Cycle, Move};
use concat_core::roi::{Point, Roi, RoiFractions, Viewport};
use concat_project::Command;
use concat_project::commands::ClipPatch;
use concat_project::model::{Clip, ClipKind, Framing, KEY_EPSILON, KeyProperty, Mask, MaskMode, MaskShape, MaskTracking, TrackingGap};

use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::TrackingData;

/// Everything that can happen to the tracking sheet.
#[derive(Clone, Debug)]
pub enum TrackingMsg {
    /// Draw a box: read the clip's frame at the playhead first.
    Pick,
    /// Track a local box to place a silent, masked blur copy.
    PickPrivacy(String),
    /// Redraw a tracked mask at the playhead and follow forward from there.
    Correct(String),
    /// Jump to an unresolved span of a tracked mask.
    FindGap(String),
    /// Track a subject to propose position keys for a portrait canvas.
    PickReframe,
    /// Play the proposal on a disposable project.
    PreviewReframe,
    /// The frame that came back, or why none did.
    Picked(Result<Arc<Frame>, String>),
    /// The pointer on the picture's room: 0 pressed, 1 moved, 2 released.
    /// The four numbers are the pointer and the room, in the sheet's own
    /// coordinates; which pixel they mean is worked out here.
    Point(i32, f32, f32, f32, f32),
    /// Follow the box through the clip.
    Follow,
    /// The run that came back: the mask's path, or why there is none.
    Followed(Result<Run, String>),
    Dismiss,
}

/// A finished run, on its way to a mask.
#[derive(Clone, Debug)]
pub struct Run {
    /// The clip the box was drawn on.
    pub clip_id: String,
    /// The source seconds the run read between. The first stop's own, not
    /// the clip's: a box drawn at the playhead is followed from there.
    pub from: f64,
    /// The source second it stopped at.
    pub to: f64,
    /// Each stop: a fraction of the run, and the box there.
    pub stops: Vec<(f64, RoiFractions)>,
    /// The share of the box's points that kept up.
    pub kept: f32,
    /// True when the target was covered or gone and the path ends there.
    pub lost: bool,
}

impl Run {
    fn complete_for_reframe(&self) -> bool {
        !self.lost && self.kept >= 0.5 && self.stops.last().is_some_and(|(at, _)| *at == 1.0)
    }

    fn retry_if_incomplete(self, reframe: bool, retry: impl FnOnce() -> Result<Self, String>) -> Self {
        if !reframe || self.complete_for_reframe() {
            return self;
        }
        match retry() {
            Ok(next) => {
                log::debug!(
                    "tracking: dense reframe stops={} kept={} lost={} last={:?}",
                    next.stops.len(), next.kept, next.lost, next.stops.last().map(|s| s.0)
                );
                if next.complete_for_reframe() {
                    return next;
                }
            }
            Err(error) => log::debug!("tracking: no dense reframe: {error}"),
        }
        self
    }
}

/// What is being followed: the clip, its file, and the source seconds the
/// clip plays between.
#[derive(Clone, Debug)]
struct Target {
    clip_id: String,
    path: String,
    from: f64,
    to: f64,
}

#[derive(Clone, Default)]
enum TrackIntent {
    #[default]
    Follow,
    Privacy(String),
    Correct { owner: String, mask: String },
}

/// The sheet's state.
#[derive(Default)]
pub struct TrackingPane {
    pub open: bool,
    /// A still is being read, or the clip is being followed.
    pub busy: bool,
    /// The frame being drawn on.
    pub image: slint::Image,
    /// Its size in its own pixels.
    picture: Option<(u32, u32)>,
    /// What the frame was read for, kept so the follow does not have to
    /// read the selection again: it may have moved on by then.
    target: Option<Target>,
    intent: TrackIntent,
    mask_revision: Option<u64>,
    reframe_revision: Option<u64>,
    center_preview: bool,
    proposal: Option<Command>,
    /// Where the drag began, in picture pixels, while one is under way.
    start: Option<Point>,
    /// The box as it stands, in picture pixels.
    pub roi: Option<Roi>,
    /// Where the box's picture was last written as a mask. Kept so a clip
    /// can be bound to it afterwards, from its own menu: a track ends with
    /// this sheet closing, and the person then picks the sticker to move.
    pub last_mask: Option<(String, String)>,
    /// The room the picture was last given, in the sheet's coordinates.
    view: (f32, f32),
    /// What the sheet's footer says.
    pub status: String,
}

impl TrackingPane {
    /// Applies one message. The studio is the rest of the window; this
    /// pane's own slot on it is a blank while this runs, as every pane's is.
    pub fn update(&mut self, msg: TrackingMsg, studio: &mut Studio) {
        match msg {
            TrackingMsg::Pick => self.pick(studio, false, TrackIntent::Follow),
            TrackingMsg::PickPrivacy(id) => self.pick(studio, false, TrackIntent::Privacy(id)),
            TrackingMsg::Correct(id) => {
                if let Some((owner, mask)) = tracked_mask_for(studio, &id, self.last_mask.as_ref()) {
                    self.pick(studio, false, TrackIntent::Correct { owner, mask });
                }
            }
            TrackingMsg::FindGap(id) => self.jump_to_gap(studio, &id),
            TrackingMsg::PickReframe => self.pick(studio, true, TrackIntent::Follow),
            TrackingMsg::PreviewReframe => self.preview_reframe(studio),
            TrackingMsg::Picked(result) => self.picked(studio, result),
            TrackingMsg::Point(phase, x, y, width, height) => {
                self.pointed(phase, x, y, width, height);
            }
            TrackingMsg::Follow if self.proposal.is_some() => self.apply_reframe(studio),
            TrackingMsg::Follow => self.follow(),
            TrackingMsg::Followed(result) => self.followed(studio, result),
            TrackingMsg::Dismiss => self.dismiss(),
        }
    }

    /// The sheet as Slint shows it.
    pub fn data(&self) -> TrackingData {
        let (x, y, width, height) = self.box_in_view();
        TrackingData {
            open: self.open,
            picture: self.image.clone(),
            box_x: x,
            box_y: y,
            box_width: width,
            box_height: height,
            show_box: self.roi.is_some(),
            status: self.status.clone().into(),
            busy: self.busy,
            reframe: self.reframe_revision.is_some(),
            proposal: self.proposal.is_some(),
            center_preview: self.center_preview && self.proposal.is_none(),
            confirmable: !self.busy
                && (self.proposal.is_some() || self.roi.is_some_and(|roi| roi.is_confirmable())),
        }
    }

    /// Reads the clip's still at the playhead, and opens the sheet on it.
    fn pick(&mut self, studio: &mut Studio, reframe: bool, intent: TrackIntent) {
        if self.busy {
            return;
        }
        studio.flush_commit();
        let target = match &intent {
            TrackIntent::Follow => target_of(studio),
            TrackIntent::Privacy(id) => studio.clip(id)
                .filter(|clip| clip.masks.iter().all(|mask| mask.mode == MaskMode::None))
                .and_then(|clip| clip_target(studio, clip)),
            TrackIntent::Correct { owner, mask } => correction_target(studio, owner, mask),
        };
        let Some(mut target) = target else {
            studio.notify(&t(if matches!(intent, TrackIntent::Follow) {
                "tracking.pickAClip"
            } else {
                "tracking.correctionUnavailable"
            }), true);
            return;
        };
        self.intent = intent;
        self.mask_revision = (!reframe).then(|| studio.edit_revision());
        self.proposal = None;
        self.reframe_revision = None;
        self.center_preview = false;
        if reframe {
            let Some((clip, fill)) = reframe_target(studio, &target.clip_id) else {
                studio.notify(&t("tracking.reframeUnsupported"), true);
                return;
            };
            let last = (clip.duration - 1.0 / studio.timeline().video.rate()).max(0.0);
            target.from = clip.source_start;
            target.to = clip.source_start + last * clip.speed;
            self.center_preview = clip.scale != fill;
            self.reframe_revision = Some(studio.edit_revision());
        }
        self.busy = true;
        self.open = true;
        self.status = t("tracking.reading");
        self.target = Some(target.clone());
        let path = target.path.clone();
        let from = target.from;
        crate::host::spawn_long_in_project(
            move || {
                concat_host::media::still_at(&path, from, concat_host::track::FOLLOW_WIDTH)
                    .map(Arc::new)
            },
            |studio, _, _, result| {
                studio.handle(crate::panes::Msg::Tracking(TrackingMsg::Picked(result)));
            },
        );
    }

    /// The still arrived, or did not.
    fn picked(&mut self, studio: &mut Studio, result: Result<Arc<Frame>, String>) {
        self.busy = false;
        match result {
            Ok(frame) => {
                self.picture = Some((frame.width(), frame.height()));
                self.image = crate::host::image_of(&frame);
                self.roi = None;
                self.start = None;
                self.open = true;
                self.status = t("tracking.hint");
            }
            Err(error) => {
                // A file the decoder cannot read is a notice, not a sheet
                // with nothing in it.
                self.open = false;
                self.picture = None;
                self.target = None;
                log::warn!("tracking: no still for the playhead: {error}");
                studio.notify(&tf("tracking.couldNotRead", &[&error]), true);
            }
        }
    }

    /// The pointer moved on the picture's room.
    fn pointed(&mut self, phase: i32, x: f32, y: f32, width: f32, height: f32) {
        let Some(picture) = self.picture else {
            return;
        };
        let Some(view) = Viewport::fit(picture.0, picture.1, f64::from(width), f64::from(height))
        else {
            return;
        };
        self.view = (width, height);
        if phase == 0 {
            // A press on a bar starts nothing: the bars are the sheet's,
            // not the picture's.
            match view.to_pixel(f64::from(x), f64::from(y)) {
                Some(point) => {
                    self.start = Some(point);
                    self.roi = None;
                    self.status = t("tracking.hint");
                }
                None => {
                    self.start = None;
                    self.roi = None;
                    self.status = t("tracking.outside");
                }
            }
            return;
        }
        let Some(start) = self.start else {
            return;
        };
        // A pointer past the picture while dragging means its edge, which
        // is what a person letting go outside the window meant.
        let end = view.clamp_to_pixel(f64::from(x), f64::from(y));
        let roi = Roi::of_drag(start, end, picture.0, picture.1);
        self.roi = Some(roi);
        self.status = describe(roi);
        if phase == 2 {
            self.start = None;
        }
    }

    /// Follows the box through the clip, on a worker.
    fn follow(&mut self) {
        if self.busy {
            return;
        }
        let (Some(roi), Some(target)) = (self.roi, self.target.clone()) else {
            return;
        };
        if !roi.is_confirmable() {
            return;
        }
        self.busy = true;
        self.status = t("tracking.following");
        let request = concat_host::track::Request {
            path: target.path.clone(),
            from: target.from,
            to: target.to,
            roi,
        };
        let clip_id = target.clip_id.clone();
        let (from, to) = (request.from, request.to);
        crate::host::spawn_long_in_project(
            move || {
                let as_run = |path: concat_host::track::Path| Run {
                    clip_id: clip_id.clone(),
                    from,
                    to,
                    stops: path.stops,
                    kept: path.kept,
                    lost: path.lost,
                };
                // Every follow gets the denser retry once the 10 Hz pass
                // comes back incomplete, not only a portrait reframe: a turn
                // that drops below the sparse sampling's reach is exactly
                // what the dense pass was built to survive.
                concat_host::track::follow(&request, |_| {}).map(|path| {
                    as_run(path).retry_if_incomplete(true, || {
                        concat_host::track::retry_reframe(&request).map(as_run)
                    })
                })
            },
            |studio, _, _, result| {
                studio.handle(crate::panes::Msg::Tracking(TrackingMsg::Followed(result)));
            },
        );
    }

    /// The run arrived, or did not.
    fn followed(&mut self, studio: &mut Studio, result: Result<Run, String>) {
        self.busy = false;
        match result {
            Ok(run) if self.reframe_revision.is_some() => self.propose_reframe(studio, run),
            Ok(run) => self.apply(studio, run),
            Err(error) => {
                self.status = t("tracking.failed");
                log::warn!("tracking: the follow stopped: {error}");
                studio.notify(&tf("tracking.failedDetail", &[&error]), true);
            }
        }
    }

    fn propose_reframe(&mut self, studio: &Studio, run: Run) {
        let Some((clip, scale)) = reframe_target(studio, &run.clip_id)
            .filter(|_| self.reframe_revision == Some(studio.edit_revision()))
        else {
            self.status = t("tracking.reframeUnsupported");
            return;
        };
        if !run.complete_for_reframe() {
            self.status = t("tracking.reframeIncomplete");
            return;
        }
        let canvas = studio.output_size();
        let Some(media) = studio.project().media_by_id(&clip.media_id) else {
            return;
        };
        let Some(source) = media.width.zip(media.height) else {
            self.status = t("tracking.reframeUnsupported");
            return;
        };
        let (gain_x, gain_y) = reframe_gain(source, canvas, scale);
        let mut commands = vec![Command::FrameClip {
            clip_id: clip.id.clone(),
            framing: Framing::Fill,
            at: 0.0,
        }];
        let stops = run
            .stops
            .into_iter()
            .map(|(at, roi)| (clip_fraction(clip, run.from, run.to, at), roi))
            .collect();
        for (at, roi) in reframe_key_stops(stops) {
            for (property, center, gain) in [
                (KeyProperty::OffsetX, roi.x, gain_x),
                (KeyProperty::OffsetY, roi.y, gain_y),
            ] {
                commands.push(Command::SetClipKey {
                    clip_id: clip.id.clone(),
                    property,
                    at,
                    value: reframe_offset(center, gain),
                    ease: Default::default(),
                });
            }
        }
        self.proposal = Some(Command::Batch { commands });
        self.status = t("tracking.reframeReady");
    }

    fn current_reframe(&self, studio: &Studio) -> Option<(&Command, f64)> {
        let target = self.target.as_ref()?;
        let (clip, _) = reframe_target(studio, &target.clip_id)?;
        (self.reframe_revision == Some(studio.edit_revision()))
            .then_some((self.proposal.as_ref()?, clip.start))
    }

    fn preview_reframe(&mut self, studio: &mut Studio) {
        studio.flush_commit();
        if self.center_preview && self.proposal.is_none() && !self.busy
            && let Some(target) = self.target.as_ref()
        {
            self.proposal = Some(Command::FrameClip {
                clip_id: target.clip_id.clone(),
                framing: Framing::Fill,
                at: 0.0,
            });
            self.roi = None;
            self.status = format!("{} · {}", t("textPanel.center"), t("clipInspector.fill"));
        }
        let Some((command, start)) = self.current_reframe(studio) else {
            self.status = t("tracking.reframeUnsupported");
            return;
        };
        let mut scratch = studio.project().clone();
        if concat_project::commands::apply(
            &mut scratch,
            &mut concat_project::commands::IdMint::default(),
            command.clone(),
        )
        .is_ok()
            && studio.preview_scratch(&scratch, t("tracking.reframe"))
        {
            studio.source_seek(start);
            if let Some(source) = studio.source.as_mut() {
                source.return_to_tracking = true;
            }
            self.open = false;
        }
    }

    pub(crate) fn return_from_preview(&mut self) {
        self.open = self.proposal.is_some();
    }

    fn apply_reframe(&mut self, studio: &mut Studio) {
        studio.flush_commit();
        let Some((command, _)) = self.current_reframe(studio) else {
            self.status = t("tracking.reframeUnsupported");
            return;
        };
        studio.apply(command.clone());
        self.dismiss();
    }

    fn jump_to_gap(&self, studio: &mut Studio, id: &str) {
        let Some((owner, mask)) = tracked_mask_for(studio, id, self.last_mask.as_ref()) else {
            studio.notify(&t("tracking.noTrack"), true);
            return;
        };
        let Some(tracking) = studio.clip(&owner)
            .and_then(|clip| clip.masks.iter().find(|held| held.id == mask))
            .and_then(|mask| mask.tracking.as_ref())
        else {
            return;
        };
        let Some(source) = studio.clip(&tracking.source_clip) else {
            studio.notify(&t("tracking.correctionUnavailable"), true);
            return;
        };
        let now = f64::from(studio.playhead);
        let position = |second: f64| source.start + (second - source.source_start) / source.speed;
        let spans: Vec<_> = tracking.gaps.iter()
            .map(|gap| (position(gap.start).max(source.start), position(gap.end).min(source.start + source.duration)))
            .filter(|(start, end)| start < end)
            .collect();
        let selected = spans.iter().find(|(start, _)| *start > now + 0.001).or_else(|| spans.first());
        if let Some(&(start, end)) = selected {
            studio.seek(start as f32);
            let rate = studio.frame_rate();
            let start = crate::format::frames_timecode(start as f32, rate);
            let end = crate::format::frames_timecode(end as f32, rate);
            studio.notify(&tf("tracking.gapAt", &[&start, &end]), true);
        } else {
            studio.notify(&t("tracking.noGaps"), false);
        }
    }

    /// Turns the run into a mask on the clip, as one undo step.
    fn apply(&mut self, studio: &mut Studio, run: Run) {
        studio.flush_commit();
        if self.mask_revision != Some(studio.edit_revision()) {
            self.dismiss();
            studio.notify(&t("tracking.correctionUnavailable"), true);
            return;
        }
        let Some(clip) = studio.clip(&run.clip_id) else {
            self.dismiss();
            return;
        };
        let correction = match &self.intent {
            TrackIntent::Correct { owner, mask } => Some((owner.clone(), mask.clone())),
            _ => None,
        };
        let prior = correction.as_ref().and_then(|(owner, id)| {
            studio.clip(owner)?.masks.iter().find(|mask| mask.id == *id).cloned()
        });
        if correction.is_some() && prior.is_none() {
            self.dismiss();
            studio.notify(&t("tracking.correctionUnavailable"), true);
            return;
        }
        let privacy = prior.as_ref().is_some_and(|mask| mask.mode != MaskMode::None)
            || matches!(self.intent, TrackIntent::Privacy(_));
        let mask = tracked_run(clip, &run, prior, privacy);
        let gap_count = mask.tracking.as_ref().map_or(0, |tracking| tracking.gaps.len());
        let stops = run.stops.len();
        let mut remembered = None;
        let revision = studio.edit_revision();

        if privacy && correction.is_none() {
            if let Some(owner) = studio.apply(Command::AddTrackedBlur {
                clip_id: run.clip_id.clone(),
                name: t("tracking.privacyOverlay"),
                mask,
            }) {
                studio.selection = vec![owner];
            }
        } else {
            let owner = correction.as_ref().map_or(run.clip_id.as_str(), |(owner, _)| owner);
            let Some(owner_clip) = studio.clip(owner) else {
                self.dismiss();
                return;
            };
            let mut masks = owner_clip.masks.clone();
            let mask_id = if let Some((_, id)) = &correction {
                let Some(old) = masks.iter_mut().find(|mask| mask.id == *id) else {
                    self.dismiss();
                    return;
                };
                *old = mask;
                id.clone()
            } else {
                masks.push(mask);
                masks = Mask::tidy_all(masks);
                masks.last().map_or(String::new(), |mask| mask.id.clone())
            };
            studio.apply(Command::UpdateClip {
                clip_id: owner.to_owned(),
                patch: ClipPatch { masks: Some(masks), ..ClipPatch::default() },
            });
            if !privacy {
                remembered = Some((owner.to_owned(), mask_id));
            }
        }
        self.dismiss();
        if studio.edit_revision() == revision {
            studio.notify(&t("tracking.correctionUnavailable"), true);
            return;
        }
        if let Some(remembered) = remembered {
            self.last_mask = Some(remembered);
        }
        if gap_count > 0 {
            studio.notify(&tf("tracking.gapCount", &[&gap_count]), true);
        } else if correction.is_some() {
            studio.notify(&t(if privacy { "tracking.privacyCorrected" } else { "tracking.followCorrected" }), false);
        } else if run.kept < 0.5 {
            studio.warn(&tf("tracking.lowConfidence", &[&stops]));
        } else {
            studio.notify(&tf("tracking.followed", &[&stops]), false);
        }
    }

    fn dismiss(&mut self) {
        if self.busy {
            return;
        }
        self.open = false;
        self.roi = None;
        self.start = None;
        self.picture = None;
        self.target = None;
        self.image = slint::Image::default();
        self.status.clear();
        self.proposal = None;
        self.reframe_revision = None;
        self.center_preview = false;
    }

    /// The box, in the sheet's own coordinates, for Slint to draw.
    fn box_in_view(&self) -> (f32, f32, f32, f32) {
        let (Some(roi), Some(picture)) = (self.roi, self.picture) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let Some(view) = Viewport::fit(
            picture.0,
            picture.1,
            f64::from(self.view.0),
            f64::from(self.view.1),
        ) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let at = view.to_view(Point::new(f64::from(roi.x), f64::from(roi.y)));
        (
            at.x as f32,
            at.y as f32,
            (f64::from(roi.width) * view.scale) as f32,
            (f64::from(roi.height) * view.scale) as f32,
        )
    }
}

/// Where a moment of the run falls in the clip, as the clip's own fraction:
/// what a key is measured in.
///
/// A run is not the clip. The box is drawn at the playhead, so a clip
/// followed from its middle starts its run at nought while its first key
/// belongs at a half - writing the run's own fraction would put the path at
/// the clip's head, keyed against the wrong frames.
fn clip_fraction(clip: &Clip, from: f64, to: f64, at: f64) -> f64 {
    if !clip.duration.is_finite() || clip.duration <= 0.0 {
        return at.clamp(0.0, 1.0);
    }
    let speed = if clip.speed.is_finite() && clip.speed > 0.0 {
        clip.speed
    } else {
        1.0
    };
    let first = (from - clip.source_start) / speed;
    let span = (to - from) / speed;
    ((first + span * at) / clip.duration).clamp(0.0, 1.0)
}

/// What the footer says about a box.
fn describe(roi: Roi) -> String {
    if roi.is_confirmable() {
        tf("tracking.box", &[&roi.x, &roi.y, &roi.width, &roi.height])
    } else {
        tf("tracking.tooSmall", &[&Roi::MIN_SIDE])
    }
}

// Fill is relative to the contained picture, not to the native source size.
fn reframe_gain(source: (u32, u32), canvas: (u32, u32), fill: f64) -> (f64, f64) {
    let width = f64::from(source.0) / f64::from(canvas.0);
    let height = f64::from(source.1) / f64::from(canvas.1);
    let contained_fill = fill / width.max(height);
    (width * contained_fill, height * contained_fill)
}

fn reframe_offset(center: f64, gain: f64) -> f64 {
    // Frame sizing rounds the Fill factor to six decimal places.
    let limit = if gain <= 1.0 + 1e-6 {
        0.0
    } else {
        (gain - 1.0) / 2.0
    };
    (-center * gain).clamp(-limit, limit)
}

// Leave room at both endpoints for SetClipKey's inclusive replacement window.
fn reframe_key_stops(stops: Vec<(f64, RoiFractions)>) -> Vec<(f64, RoiFractions)> {
    let (Some(first), Some(last)) = (stops.first().copied(), stops.last().copied()) else {
        return Vec::new();
    };
    let mut keys = vec![first];
    if last.0 - first.0 <= KEY_EPSILON {
        return keys;
    }
    let mut previous = first.0;
    for stop in stops.into_iter().skip(1) {
        if stop.0 - previous > KEY_EPSILON && last.0 - stop.0 > KEY_EPSILON {
            previous = stop.0;
            keys.push(stop);
        }
    }
    keys.push(last);
    keys
}

fn motion_repositions(clip: &Clip) -> bool {
    clip.motion
        .as_ref()
        .and_then(|motion| motion.engine())
        .is_some_and(|motion| {
            [motion.enter, motion.exit]
                .into_iter()
                .flatten()
                .any(|moving| moving.kind != Move::Fade)
                || motion
                    .cycle
                    .is_some_and(|cycle| !matches!(cycle.kind, Cycle::Flicker | Cycle::Breathe))
        })
}

fn reframe_target<'a>(studio: &'a Studio, id: &str) -> Option<(&'a Clip, f64)> {
    let clip = studio.clip(id)?;
    if studio.selection.len() != 1 || studio.selection[0] != id || studio.locked(&clip.track_id) {
        return None;
    }
    let fill = portrait_fill(studio.project(), clip, studio.output_size())?;
    Some((clip, fill))
}

/// A centred Fill is a valid starting point for tracking. Manual values,
/// including explicit locks on unchanged coordinates, always take precedence.
fn portrait_fill(
    project: &concat_project::model::Project,
    clip: &Clip,
    canvas: (u32, u32),
) -> Option<f64> {
    let media = project.media_by_id(&clip.media_id)?;
    let fill = clip.framing_scale(Framing::Fill, (media.width, media.height), canvas, 0.0)?;
    if let Some(rows) = project.extra.get("overrides").and_then(|v| v.as_array())
        && rows.iter().any(|row| {
            row["at"].as_str() == Some(clip.id.as_str())
                && (row.get("t").is_some()
                    || row.get("s").is_some()
                    || row.get("r").is_some()
                    || row["style"].get("stretchX").is_some()
                    || row["style"].get("stretchY").is_some())
        })
    {
        return None;
    }
    (canvas.0 < canvas.1
        && clip.kind == ClipKind::Video
        && clip.speed.is_finite()
        && clip.speed > 0.0
        && clip.speed_curve.is_none()
        && clip.rotation == 0.0
        && !clip.flip_h
        && !clip.flip_v
        && clip.crop.is_none()
        && !motion_repositions(clip)
        && (clip.scale == 1.0 || clip.scale == fill)
        && clip.stretch_x == 1.0
        && clip.stretch_y == 1.0
        && clip.offset_x == 0.0
        && clip.offset_y == 0.0
        && !clip.keys.iter().any(|key| {
            matches!(
                key.property,
                KeyProperty::OffsetX
                    | KeyProperty::OffsetY
                    | KeyProperty::Scale
                    | KeyProperty::Rotation
                    | KeyProperty::StretchX
                    | KeyProperty::StretchY
            )
        }))
    .then_some(fill)
}

/// The first selected video and its source span from the playhead.
fn tracked_run(clip: &Clip, run: &Run, prior: Option<Mask>, privacy: bool) -> Mask {
    let start_at = clip_fraction(clip, run.from, run.to, 0.0);
    let before = prior.as_ref();
    let mut path = Vec::new();
    let source_start = clip.source_start;
    let mut gaps = before
        .and_then(|mask| mask.tracking.as_ref())
        .map(|tracking| tracking.gaps.iter().filter_map(|gap| {
            let end = gap.end.min(run.from);
            (end > gap.start).then_some(TrackingGap { start: gap.start, end })
        }).collect())
        .unwrap_or_else(|| {
            if run.from > source_start {
                vec![TrackingGap { start: source_start, end: run.from }]
            } else {
                Vec::new()
            }
        });
    let cover = RoiFractions { x: 0.0, y: 0.0, width: Mask::MAX_SIZE, height: Mask::MAX_SIZE };
    if let Some(mask) = before {
        let mut times: Vec<_> = ["x", "y", "width", "height"].into_iter()
            .flat_map(|number| mask.keys_on(number))
            .map(|key| key.at)
            .filter(|at| *at < start_at)
            .collect();
        // Mask::follow coalesces stops within KEY_INSTANT. Keep a separate
        // hold just before the redraw, even if subtraction rounds down.
        let hold = 2.0 * concat_project::model::KEY_INSTANT;
        if start_at > hold {
            times.push(start_at - hold);
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        for at in times {
            path.push((at, RoiFractions {
                x: mask.value_at("x", at),
                y: mask.value_at("y", at),
                width: mask.value_at("width", at),
                height: mask.value_at("height", at),
            }));
        }
    } else if privacy && start_at > 1e-6 {
        path.extend([(0.0, cover), (start_at - 1e-6, cover)]);
    }
    let run_length = run.to - run.from;
    let sample_step = 1.0 / ((run_length * concat_host::track::FOLLOW_RATE).round().max(2.0) - 1.0);
    for (index, &(at, bounds)) in run.stops.iter().enumerate() {
        let current = clip_fraction(clip, run.from, run.to, at);
        if let Some(&(previous, _)) = index.checked_sub(1).and_then(|i| run.stops.get(i))
            && at - previous > sample_step * 1.5
        {
            gaps.push(TrackingGap {
                start: run.from + run_length * previous,
                end: run.from + run_length * at,
            });
            if privacy {
                let previous = clip_fraction(clip, run.from, run.to, previous);
                path.extend([(previous + 1e-6, cover), (current - 1e-6, cover)]);
            }
        }
        path.push((current, bounds));
    }
    if (run.lost || run.stops.last().is_none_or(|(at, _)| *at < 1.0))
        && let Some(&(at, _)) = run.stops.last()
    {
        gaps.push(TrackingGap { start: run.from + (run.to - run.from) * at, end: run.to });
        if privacy {
            let last = clip_fraction(clip, run.from, run.to, at);
            path.extend([((last + 1e-6).min(1.0), cover), (1.0, cover)]);
        }
    }
    let mut mask = prior.unwrap_or_else(|| Mask::of("", "", MaskShape::Rectangle));
    mask.mode = if privacy { MaskMode::Add } else { MaskMode::None };
    mask.follow(&path);
    mask.tracking = Some(MaskTracking { source_clip: run.clip_id.clone(), gaps });
    mask
}

pub(crate) fn tracked_mask_for(
    studio: &Studio,
    clip_id: &str,
    recent: Option<&(String, String)>,
) -> Option<(String, String)> {
    let matches = |owner: &str, mask: &Mask| {
        mask.tracking.as_ref().is_some_and(|tracked| clip_id == owner || clip_id == tracked.source_clip)
    };
    if let Some((owner, id)) = recent
        && studio.clip(owner).is_some_and(|clip| clip.masks.iter().any(|mask| mask.id == *id && matches(owner, mask)))
    {
        return Some((owner.clone(), id.clone()));
    }
    studio.timeline().clips.iter().rev().find_map(|clip| {
        clip.masks.iter().rev().find(|mask| matches(&clip.id, mask))
            .map(|mask| (clip.id.clone(), mask.id.clone()))
    })
}

pub(crate) fn follow_mask(studio: &Studio) -> Option<(String, String)> {
    if let Some((owner, id)) = studio.track.last_mask.as_ref()
        && studio.clip(owner).is_some_and(|clip| clip.masks.iter().any(|mask| mask.id == *id))
    {
        return Some((owner.clone(), id.clone()));
    }
    studio.timeline().clips.iter().rev().find_map(|clip| {
        clip.masks.iter().rev().find(|mask| mask.mode == MaskMode::None && mask.tracking.is_some())
            .map(|mask| (clip.id.clone(), mask.id.clone()))
    })
}

fn correction_target(studio: &Studio, owner: &str, id: &str) -> Option<Target> {
    let overlay = studio.clip(owner)?;
    let tracking = overlay.masks.iter().find(|mask| mask.id == id)?.tracking.as_ref()?;
    let source = studio.clip(&tracking.source_clip)?;
    if studio.locked(&overlay.track_id)
        || (overlay.start, overlay.duration, overlay.source_start, overlay.speed)
            != (source.start, source.duration, source.source_start, source.speed)
    {
        return None;
    }
    clip_target(studio, source)
}

fn clip_target(studio: &Studio, clip: &Clip) -> Option<Target> {
    if clip.kind != ClipKind::Video || clip.speed_curve.is_some() || studio.locked(&clip.track_id)
        || !clip.speed.is_finite() || clip.speed <= 0.0
    {
        return None;
    }
    let media = studio.project().media_by_id(&clip.media_id)?;
    let last = (clip.start + clip.duration - 0.001).max(clip.start);
    let playhead = f64::from(studio.playhead).clamp(clip.start, last);
    let from = clip.source_start + (playhead - clip.start) * clip.speed;
    let to = clip.source_start + clip.duration * clip.speed;
    Some(Target { clip_id: clip.id.clone(), path: media.path.clone(), from, to })
}

fn target_of(studio: &Studio) -> Option<Target> {
    studio.selection.iter().filter_map(|id| studio.clip(id)).find_map(|clip| clip_target(studio, clip))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reframe_retry_only_replaces_an_incomplete_reframe_with_a_complete_one() {
        let run = |lost, kept, end| Run {
            clip_id: "subject".to_owned(),
            from: 1.25,
            to: 4.25,
            stops: vec![(0.0, RoiFractions::default()), (end, RoiFractions::default())],
            kept,
            lost,
        };
        let first = run(true, 0.24, 0.07);
        let complete = run(false, 0.50, 1.0);
        let never = || panic!("normal tracking or a complete shot must not retry");
        assert!(first.clone().retry_if_incomplete(false, never).lost);
        assert!(complete.clone().retry_if_incomplete(true, never).complete_for_reframe());
        for failed in [run(true, 0.69, 1.0), run(false, 0.49, 1.0), run(false, 0.75, 0.98)] {
            let kept = first.clone().retry_if_incomplete(true, || Ok(failed));
            assert_eq!(kept.stops, first.stops);
        }
        let fallback = first.clone().retry_if_incomplete(true, || Err("early EOF".to_owned()));
        assert_eq!(fallback.stops, first.stops);
        let retried = first.retry_if_incomplete(true, || Ok(complete));
        assert!(retried.complete_for_reframe());
    }

    #[test]
    fn portrait_fill_can_be_tracked_without_replacing_a_manual_crop_or_locked_position() {
        use concat_project::model::{MediaItem, MediaKind, Project};

        let mut project = Project::default();
        let mut clip = a_clip(3.0);
        clip.media_id = "wide".into();
        project.media.push(MediaItem {
            id: clip.media_id.clone(),
            kind: MediaKind::Video,
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        });
        let canvas = (1080, 1920);
        let fill = portrait_fill(&project, &clip, canvas).unwrap();
        clip.scale = fill;
        assert_eq!(portrait_fill(&project, &clip, canvas), Some(fill));
        assert_eq!(portrait_fill(&project, &clip, (1920, 1080)), None);
        clip.scale += 0.1;
        assert_eq!(portrait_fill(&project, &clip, canvas), None);
        clip.scale = fill;
        project.extra.insert("overrides".into(), serde_json::json!([
            {"at": "other", "t": [0, 0]}, {"at": "c", "style": {"clipOpacity": 0.5}}
        ]));
        assert_eq!(portrait_fill(&project, &clip, canvas), Some(fill));
        project.extra.insert("overrides".into(), serde_json::json!([
            {"at": "c", "lock": "position", "t": [0, 0]}
        ]));
        assert_eq!(portrait_fill(&project, &clip, canvas), None);
        project.extra.clear();
        clip.set_key(KeyProperty::OffsetX, 0.3, 0.12, Default::default());
        assert_eq!(portrait_fill(&project, &clip, canvas), None);
    }

    #[test]
    fn portrait_reframe_is_resolution_independent_and_never_reveals_the_canvas() {
        let canvas = (1080, 1920);
        for source in [(960, 540), (1920, 1080), (3840, 2160)] {
            let fill = concat_project::model::framing_scale(
                Framing::Fill,
                (f64::from(source.0), f64::from(source.1)),
                (f64::from(canvas.0), f64::from(canvas.1)),
                0.0,
            )
            .unwrap();
            let (x, y) = reframe_gain(source, canvas, fill);
            assert!((x - 3.160494).abs() < 1e-6);
            assert!((y - 1.0).abs() < 1e-6);
            assert_eq!(reframe_offset(0.48, y), 0.0);
            assert!((reframe_offset(0.1, x) + 0.3160494).abs() < 1e-6);
            let left = reframe_offset(0.49, x);
            let right = reframe_offset(-0.49, x);
            assert!((left + 1.080247).abs() < 1e-6);
            assert!((right - 1.080247).abs() < 1e-6);
            assert!(left + x / 2.0 >= 0.5 - 1e-6);
            assert!(right - x / 2.0 <= -0.5 + 1e-6);
        }
    }

    #[test]
    fn minute_long_tracking_keeps_both_ends_and_does_not_merge_through_key_insert() {
        let mut clip = a_clip(60.0);
        let stop = |sample| {
            let at = f64::from(sample) / 600.0;
            (
                at,
                RoiFractions {
                    x: at,
                    ..Default::default()
                },
            )
        };
        let stops: Vec<_> = (0..600).map(stop).collect();
        let keys = reframe_key_stops(stops);
        assert_eq!(keys.len(), 300);
        assert_eq!(keys.first(), Some(&stop(0)));
        assert_eq!(keys.last(), Some(&stop(599)));
        for (at, roi) in &keys {
            clip.set_key(KeyProperty::OffsetX, *at, roi.x, Default::default());
        }
        assert_eq!(clip.keys.len(), keys.len());
        assert_eq!(clip.keys[0].at, 0.0);
        assert_eq!(clip.keys.last().unwrap().at, stop(599).0);
    }

    #[test]
    fn portrait_reframe_rejects_slide_and_scale_motion_but_allows_a_fade() {
        use concat_project::model::{ClipLoop, ClipMotion, ClipMove};

        let mut clip = a_clip(4.0);
        clip.motion = Some(ClipMotion {
            enter: Some(ClipMove {
                kind: "fade".into(),
                seconds: 0.5,
            }),
            exit: None,
            cycle: None,
        });
        assert!(!motion_repositions(&clip));
        clip.motion.as_mut().unwrap().enter.as_mut().unwrap().kind = "slide-left".into();
        assert!(motion_repositions(&clip));
        let motion = clip.motion.as_mut().unwrap();
        motion.enter = None;
        motion.cycle = Some(ClipLoop {
            kind: "pulse".into(),
            seconds: 1.0,
            amount: 1.0,
        });
        assert!(motion_repositions(&clip));
    }

    #[test]
    fn correction_preserves_tracked_prefix_and_shrinks_unresolved_tail() {
        let clip = a_clip(10.0);
        let frame = |x: f64| RoiFractions { x, y: 0.0, width: 0.4, height: 0.5 };
        let initial = Run {
            clip_id: clip.id.clone(),
            from: 0.0,
            to: 10.0,
            stops: vec![(0.0, frame(0.1)), (0.1, frame(0.2)), (0.2, frame(0.3))],
            kept: 0.6,
            lost: true,
        };
        let base = tracked_run(&clip, &initial, None, false);
        assert_eq!(base.mode, MaskMode::None);
        let known = base.value_at("x", 0.1);
        let correction = Run {
            clip_id: clip.id.clone(),
            from: 4.0,
            to: 10.0,
            stops: (0..=60).map(|index| (f64::from(index) / 60.0, frame(-0.2))).collect(),
            kept: 0.9,
            lost: false,
        };
        let corrected = tracked_run(&clip, &correction, Some(base), false);
        assert_eq!(corrected.value_at("x", 0.1), known);
        assert_eq!(corrected.value_at("x", 0.399), 0.3);
        assert_eq!(corrected.value_at("x", 0.4), -0.2);
        assert_eq!(corrected.value_at("x", 0.8), -0.2);
        assert_eq!(corrected.tracking.unwrap().gaps.last(), Some(&TrackingGap { start: 2.0, end: 4.0 }));
    }

    // Kimi-26's 640×360, 30 fps fixture. The target disappears at frame 60
    // and is redrawn on the far side of the occluder at frame 105.
    fn corrected_attachment(kind: ClipKind) -> Clip {
        use concat_project::model::{ShapeKind, ShapeStyle, TextStyle};
        use concat_project::{Editor, Project};

        let mut source = Clip::blank("source", "T1", ClipKind::Video, "source", 0.0, 6.0);
        let roi = |x: f64| RoiFractions {
            x: x / 640.0 - 0.5,
            y: 160.0 / 360.0 - 0.5,
            width: 80.0 / 640.0,
            height: 56.0 / 360.0,
        };
        let initial = Run {
            clip_id: source.id.clone(),
            from: 0.4,
            to: 6.0,
            stops: (12..60)
                .step_by(3)
                .chain([59])
                .map(|frame| {
                    let i = f64::from(frame - 12);
                    (i / 168.0, roi(148.0 + 2.0 * i))
                })
                .collect(),
            kept: 0.5,
            lost: true,
        };
        source.masks = Mask::tidy_all(vec![tracked_run(&source, &initial, None, false)]);
        let mask_id = source.masks[0].id.clone();
        let correction = Run {
            clip_id: source.id.clone(),
            from: 3.5,
            to: 6.0,
            stops: (0..=25)
                .map(|i| (f64::from(i) / 25.0, roi(432.0 + 4.8 * f64::from(i))))
                .collect(),
            kept: 1.0,
            lost: false,
        };
        let corrected = tracked_run(&source, &correction, Some(source.masks[0].clone()), false);
        assert_eq!(
            corrected
                .tracking
                .as_ref()
                .unwrap()
                .gaps
                .last()
                .unwrap()
                .end,
            3.5
        );
        let mut overlay = Clip::blank("overlay", "T2", kind, "QA", 0.0, 6.0);
        if kind == ClipKind::Shape {
            overlay.shape = Some(ShapeStyle::of(ShapeKind::Arrow));
        } else if kind == ClipKind::Text {
            overlay.text = Some(TextStyle {
                content: "QA".into(),
                ..Default::default()
            });
        }
        use concat_project::model::{MediaItem, MediaKind};
        let mut project = Project::new();
        source.media_id = "m1".into();
        project.media.push(MediaItem {
            id: "m1".into(), path: "qa.mp4".into(), kind: MediaKind::Video,
            ..Default::default()
        });
        if kind == ClipKind::Image {
            overlay.media_id = "m2".into();
            project.media.push(MediaItem {
                id: "m2".into(), path: "sticker.png".into(), kind: MediaKind::Image,
                ..Default::default()
            });
        }
        project.active_mut().clips = vec![Arc::new(source), Arc::new(overlay)];
        let mut editor = Editor::from_document(&serde_json::json!(project)).unwrap();
        assert_eq!(editor.project().active().clips.len(), 2);
        let bind = Command::BindClipToMask {
            clip_id: "overlay".into(),
            mask_clip_id: "source".into(),
            mask_id,
            shift_x: 0.0,
            shift_y: 0.0,
        };
        assert!(editor.apply(bind.clone()).unwrap().applied);
        let previous = editor
            .project()
            .active()
            .clip("overlay")
            .unwrap()
            .keys
            .clone();
        let update = Command::UpdateClip {
            clip_id: "source".into(),
            patch: ClipPatch {
                masks: Some(vec![corrected]),
                ..Default::default()
            },
        };
        assert!(editor.apply(update).unwrap().applied);
        assert!(editor.apply(bind).unwrap().applied);
        assert!(editor.undo());
        assert_eq!(
            editor.project().active().clip("overlay").unwrap().keys,
            previous
        );
        assert!(editor.redo());
        let reopened = Editor::from_document(&serde_json::json!(editor.project())).unwrap();
        reopened.project().active().clip("overlay").unwrap().clone()
    }

    #[test]
    fn corrected_attachments_switch_at_the_requested_frame_not_before() {
        for kind in [ClipKind::Image, ClipKind::Shape, ClipKind::Text] {
            let clip = corrected_attachment(kind);
            for (frame, expected) in [
                (54, 232.0),
                (59, 242.0),
                (104, 242.0),
                (105, 432.0),
                (106, 433.6),
                (120, 456.0),
                (162, 523.2),
            ] {
                let at = f64::from(frame) / 180.0;
                let x = (clip.value_at(KeyProperty::OffsetX, at) + 0.5) * 640.0;
                let y = (clip.value_at(KeyProperty::OffsetY, at) + 0.5) * 360.0;
                assert!((x - expected).abs() <= 1.0, "{kind:?} frame {frame} x={x}");
                assert!((y - 160.0).abs() <= 1.0, "{kind:?} frame {frame} y={y}");
            }
        }
    }

    #[test]
    fn sticker_edge_crop_and_quarter_scale_use_the_same_corrected_keys() {
        use concat_render::{Compositor, CpuCompositor, FramePlan, PlannedLayer, detached_clip};

        let clip = corrected_attachment(ClipKind::Image);
        let mut marker = Frame::transparent(32, 32);
        marker.fill([255, 0, 255, 255]);
        let marker = Arc::new(marker);
        for (frame, expected_x) in [(54, 232.0), (120, 456.0), (162, 523.2)] {
            let at = f64::from(frame) / 180.0;
            for scale in [1.0, 0.25] {
                let mut layer = PlannedLayer::picture(detached_clip(), marker.clone());
                layer.transform.scale = scale;
                layer.transform.offset_x = clip.value_at(KeyProperty::OffsetX, at);
                layer.transform.offset_y = clip.value_at(KeyProperty::OffsetY, at);
                let mut plan = FramePlan::empty(640, 360);
                plan.layers.push(layer);
                let image = CpuCompositor.render(&plan);
                let (mut left, mut top, mut right, mut bottom) = (640usize, 360usize, 0usize, 0usize);
                for (i, pixel) in image.pixels().chunks_exact(4).enumerate() {
                    if pixel[0] > 128 && pixel[2] > 128 {
                        let (x, y) = (i % 640, i / 640);
                        left = left.min(x);
                        top = top.min(y);
                        right = right.max(x + 1);
                        bottom = bottom.max(y + 1);
                    }
                }
                assert!(left < right && top < bottom);
                let x = (left + right) as f64 * 0.5;
                let y = (top + bottom) as f64 * 0.5;
                let clipped = left == 0 || top == 0 || right == 640 || bottom == 360;
                assert_eq!(clipped, scale == 1.0, "frame {frame} at {scale}×");
                if !clipped {
                    assert!((x - expected_x).abs() / 640.0 <= 0.02);
                    assert!((y - 160.0).abs() / 360.0 <= 0.02);
                }
                println!("sticker frame={frame} scale={scale} center=({x},{y}) clipped={clipped}");
            }
        }
    }

    #[test]
    fn privacy_uses_a_cover_before_tracking_and_after_loss() {
        let clip = a_clip(10.0);
        let frame = RoiFractions { x: 0.2, y: -0.2, width: 0.4, height: 0.5 };
        let run = Run {
            clip_id: clip.id.clone(),
            from: 2.0,
            to: 10.0,
            stops: vec![(0.0, frame), (0.5, frame)],
            kept: 0.4,
            lost: true,
        };
        let mask = tracked_run(&clip, &run, None, true);
        assert_eq!(mask.mode, MaskMode::Add);
        assert_eq!(mask.value_at("width", 0.1), Mask::MAX_SIZE);
        assert_eq!(mask.value_at("width", 0.8), Mask::MAX_SIZE);
        assert_eq!(mask.tracking.unwrap().gaps.last(), Some(&TrackingGap { start: 6.0, end: 10.0 }));
    }

    fn a_clip(duration: f64) -> Clip {
        let mut clip = Clip::blank("c", "t", ClipKind::Video, "clip", 0.0, duration);
        clip.source_start = 0.0;
        clip.speed = 1.0;
        clip
    }

    #[test]
    fn a_run_that_starts_at_the_playhead_lands_where_the_playhead_is() {
        let clip = a_clip(10.0);
        // Drawn five seconds into a ten-second clip: the run's nought is
        // the clip's half, and its one is the clip's one.
        assert!((clip_fraction(&clip, 5.0, 10.0, 0.0) - 0.5).abs() < 1e-9);
        assert!((clip_fraction(&clip, 5.0, 10.0, 1.0) - 1.0).abs() < 1e-9);
        // A run with no span still answers the moment it was drawn at.
        assert!((clip_fraction(&clip, 5.0, 5.0, 1.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn the_clips_own_in_point_shifts_the_run() {
        let mut clip = a_clip(10.0);
        clip.source_start = 2.0;
        // The clip plays source 2s onwards, so source 7s is its own middle.
        assert!((clip_fraction(&clip, 7.0, 12.0, 0.0) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_tracked_mask_keeps_an_id_the_clip_menu_can_bind_to() {
        // A run mints one mask with no id; tidy gives it one. The id is what
        // last_mask remembers and what BindClipToMask later reads back.
        let mut masks = vec![Mask::of("", "", MaskShape::Rectangle)];
        masks[0].follow(&[(
            0.0,
            RoiFractions {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            },
        )]);
        let masks = Mask::tidy_all(masks);
        let id = masks.last().expect("one mask").id.clone();
        assert!(!id.is_empty(), "the menu needs an id to bind to");
        assert!(
            masks[0].keys.get("x").is_some_and(|keys| !keys.is_empty()),
            "the tracked path is keyed"
        );
    }

    #[test]
    fn a_faster_clip_fits_more_source_in_the_same_timeline() {
        let mut clip = a_clip(5.0);
        clip.speed = 2.0;
        assert!((clip_fraction(&clip, 0.0, 10.0, 0.5) - 0.5).abs() < 1e-9);
        // A run that reads past the clip's tail is held at the tail.
        assert_eq!(clip_fraction(&clip, 0.0, 20.0, 1.0), 1.0);
    }
}
