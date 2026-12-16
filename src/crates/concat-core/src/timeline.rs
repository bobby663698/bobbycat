// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The edit itself: a project, its tracks, and the clips on them.
//!
//! Tracks and clips live in arenas and are addressed by [`TrackId`] and
//! [`ClipId`]. Nothing here owns another editable object directly, which is
//! what makes undo, cross-references and multi-threaded rendering tractable.
//!
//! Track order is explicit and bottom-first: `track_ids()[0]` is composited
//! first and everything after it draws on top.

use std::path::{Path, PathBuf};

use crate::animate::Animation;
use crate::animate::RidingMask;
use crate::arena::{Arena, Id};
use crate::mask::MaskStack;
use crate::motion::{Motion, Pose};
use crate::retime::SpeedCurve;
use crate::time::{FrameRate, Rational, TimeRange};

/// Handle to a [`Track`].
pub type TrackId = Id<Track>;
/// Handle to a [`Clip`].
pub type ClipId = Id<Clip>;

/// What kind of material a track carries.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TrackKind {
    /// Picture.
    Video,
    /// Sound.
    Audio,
}

/// A standing lane's purpose. Its clips remain editable.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "kebab-case")
)]
pub enum TrackRole {
    /// Main picture.
    ARoll,
    /// Inserts and cutaways.
    BRoll,
    /// Dialogue.
    AudioA,
    /// Music and ambience.
    AudioB,
    /// Burned-in text.
    Caption,
}

impl TrackRole {
    /// Default display name for this lane.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ARoll => "A roll",
            Self::BRoll => "B roll",
            Self::AudioA => "Dialogue",
            Self::AudioB => "Music",
            Self::Caption => "Captions",
        }
    }

    /// Intended material, independent of track visibility and mute.
    pub const fn kind(self) -> TrackKind {
        match self {
            Self::ARoll | Self::BRoll | Self::Caption => TrackKind::Video,
            Self::AudioA | Self::AudioB => TrackKind::Audio,
        }
    }
}

/// Why a timeline edit was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditError {
    /// A standing lane cannot be deleted.
    TrackNotRemovable {
        /// The intact lane.
        id: TrackId,
        /// The purpose that protects it.
        role: TrackRole,
    },
}

/// Where a clip's pixels come from.
///
/// A path today. When a media library lands this becomes a handle into it, and
/// this is the one type that has to change.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct MediaRef {
    /// Path to the media file on disk.
    pub path: PathBuf,
}

impl MediaRef {
    /// References a file on disk.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The referenced path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A span of one piece of media, placed on a track.
#[derive(Clone, Debug)]
pub struct Clip {
    /// Where the pixels come from.
    pub media: MediaRef,
    /// The in-point: how far into the media the clip starts.
    pub source_start: Rational,
    /// Where the clip sits on the timeline.
    pub start: Rational,
    /// How long the clip runs on the timeline.
    pub duration: Rational,
    /// Playback rate: source seconds consumed per timeline second. One is
    /// normal speed. Always positive - enforce at the boundary that sets it.
    ///
    /// This is the *only* definition of retiming. Everything downstream - the
    /// frame plan, the export decoder rate, the audio graph - derives from it,
    /// so picture and sound cannot disagree about what a sped-up clip means.
    pub speed: Rational,
    /// Blend factor in `0.0..=1.0`, applied over whatever is beneath.
    pub opacity: f32,
    /// Ramp the picture's opacity from zero over this many seconds from the
    /// clip's start. Zero means no ramp.
    ///
    /// This is what a cross-dissolve is made of: the incoming clip overlaps
    /// the outgoing one and ramps in on top. It multiplies `opacity`, so a
    /// half-transparent clip fades up to half, not to solid.
    pub video_fade_in: Rational,
    /// Ramp the opacity back to zero over this many seconds into the clip's
    /// end. Zero means no ramp.
    pub video_fade_out: Rational,
    /// How the picture sits in the frame. Identity is fitted and centred.
    pub transform: Transform,
    /// Speed as it changes over the clip, when it does. Overrides `speed`
    /// for the time map; `speed` is then the curve's mean, kept so a sound
    /// path that needs one number has one. See [`SpeedCurve`].
    pub retime: Option<SpeedCurve>,
    /// Keys over the clip's placement and opacity, when it has any. See
    /// [`Animation`].
    pub animation: Option<Animation>,
    /// How it comes on, goes off and moves in between, over its keys; see
    /// [`Motion`]. None for none.
    pub motion: Option<Motion>,
    /// How the clip's colour meets what is beneath it.
    pub blend: Blend,
    /// One frame, held: every instant of the clip maps to `source_start`,
    /// and no decoder is paced along it. The pre-roll of a transition into
    /// a clip with no footage before its in-point is made of this - its
    /// first frame shown for the length of the dissolve, where other
    /// editors show "repeated frames".
    pub hold: bool,
    /// The masks that keep part of the picture, top first, each with the
    /// keys its numbers ride. Empty keeps all of it.
    pub masks: Vec<RidingMask>,
    /// How many times the frame the picture is drawn for, along the axis
    /// it is most: one - every picture but a title whose ink runs past the
    /// frame's edges, painted on a canvas grown to hold it. A picture past
    /// one is drawn at one of its pixels to one of the frame's, centred on
    /// the clip's centre, where any other is fitted inside the frame.
    pub overscan: f64,
}

/// How a layer's colour meets what is beneath it.
///
/// Source-over is the ordinary case. The next five are the fixed-function
/// blends a GPU offers over premultiplied colour, spelled the same way on
/// the CPU so the two paths agree pixel for pixel: with `s` the layer's
/// colour times its alpha and `d` the ground, Multiply is `s·d + d(1-a)`,
/// Screen `s(1-d) + d`, Add `s + d`, Lighten `max(s, d)`, Darken
/// `min(s, d)`.
///
/// The last six are piecewise or non-linear in the *ground*, so no blend
/// state can name them: the compositor reads the ground back as a texture
/// and evaluates them in a fragment shader (see
/// `concat-render/src/blend_modes.wgsl`, whose `mode` numbers are **these
/// variants' indices in [`Blend::ALL`]** - reordering `ALL` silently
/// repaints every document that names a mode).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Blend {
    /// Source over: the layer covers what is beneath by its alpha.
    #[default]
    Normal,
    /// Darkens: the ground times the layer.
    Multiply,
    /// Lightens: the inverse of multiplying the inverses.
    Screen,
    /// The sum, clipped.
    Add,
    /// The brighter of the two, per channel.
    Lighten,
    /// The darker of the two, per channel.
    Darken,
    /// Multiplies or screens by whether the ground is dark or light, so the
    /// ground's own detail survives at full strength.
    Overlay,
    /// Overlay's gentler cousin: a soft, non-linear dodge or burn of the
    /// ground, near the identity at mid grey.
    SoftLight,
    /// Overlay with the roles swapped: multiplies or screens by whether the
    /// *layer* is dark or light.
    HardLight,
    /// Darkens by dividing, deepening the ground's shadows towards black.
    ColorBurn,
    /// Brightens by dividing, blowing the ground's highlights towards white.
    ColorDodge,
    /// Darkens by adding: `layer + ground - 1`, clipped at black. The
    /// straight-line version of Multiply, harder than ColorBurn.
    LinearBurn,
}

impl Blend {
    /// Every mode, in menu order.
    ///
    /// **The index is load-bearing.** `blend_modes.wgsl` switches on these
    /// numbers, `concat-render` builds one pipeline per slot, and the
    /// inspector's menu is this array by position. Add at the end only.
    pub const ALL: [Blend; 12] = [
        Blend::Normal,
        Blend::Multiply,
        Blend::Screen,
        Blend::Add,
        Blend::Lighten,
        Blend::Darken,
        Blend::Overlay,
        Blend::SoftLight,
        Blend::HardLight,
        Blend::ColorBurn,
        Blend::ColorDodge,
        Blend::LinearBurn,
    ];

    /// The mode's name in a document: "normal", "multiply",
    /// "soft-light", ...
    ///
    /// This is bobbycat's storage spelling, kebab-case, and the whole legal
    /// value domain of a document's `blend` string; see
    /// [`Blend::all_names`]. It is *not* Jianying's spelling: `MixMode.json`
    /// uses its own `nameId` values (`soft_light`, `over_lay`, `glare_pc`,
    /// `color_filter`, ...), most of which are not this name with `-` swapped
    /// for `_`. An exporter must look them up in a table - the eleven real
    /// `nameId` / `effectId` / `resourceId` triples are in
    /// `bridge/departments/data/EXPORT_FIELDS.md` §0.6.2. The interface's
    /// translatable labels are a third set entirely, the lowerCamelCase keys
    /// `clipInspector.softLight` in `locales/*.json`.
    /// [`Blend::parse`] reads either spelling; `name` writes only this one.
    pub fn name(self) -> &'static str {
        match self {
            Blend::Normal => "normal",
            Blend::Multiply => "multiply",
            Blend::Screen => "screen",
            Blend::Add => "add",
            Blend::Lighten => "lighten",
            Blend::Darken => "darken",
            Blend::Overlay => "overlay",
            Blend::SoftLight => "soft-light",
            Blend::HardLight => "hard-light",
            Blend::ColorBurn => "color-burn",
            Blend::ColorDodge => "color-dodge",
            Blend::LinearBurn => "linear-burn",
        }
    }

    /// Every name a document may carry, in menu order - for the document
    /// layer to validate against rather than keeping a second copy of the
    /// list that can drift.
    pub fn all_names() -> impl Iterator<Item = &'static str> {
        Blend::ALL.into_iter().map(Blend::name)
    }

    /// The mode a document names, Normal for anything unknown.
    ///
    /// A name it writes is kebab-case ([`Blend::name`]); it also reads the
    /// underscored spelling `soft_light`, which is the one Jianying's own
    /// `MixMode.json` uses for `nameId`, so a file from either side loads.
    pub fn parse(name: &str) -> Blend {
        let name = name.trim();
        Blend::ALL
            .into_iter()
            .find(|mode| mode.matches_name(name))
            .unwrap_or_default()
    }

    /// Whether `name` is a spelling of this mode: its [`Blend::name`], or
    /// that name with `-` written as `_` (Jianying's `nameId` spelling).
    fn matches_name(self, name: &str) -> bool {
        let canonical = self.name();
        canonical == name || canonical.replace('-', "_") == name
    }

    /// This mode's slot in [`Blend::ALL`] - the mode number `blend_composite`
    /// switches on, and the index of every per-mode table in the renderer and
    /// the exporter.
    pub fn index(self) -> usize {
        BLEND_CARDS
            .iter()
            .position(|card| card.mode == self)
            .unwrap_or(0)
    }

    /// This mode's card: what a compositor needs to know about it, kept as
    /// data rather than as a branch in the renderer.
    pub fn card(self) -> &'static BlendCard {
        &BLEND_CARDS[self.index()]
    }
}

/// One blend mode as data: the row a compositor, a menu and the exporter all
/// read, so a mode is described in one place instead of in a `match` in each
/// crate that has to know about it.
///
/// The set and its order are [`Blend::ALL`]'s - [`Blend::card`] finds a card
/// by index, so the two cannot disagree, and a mode added to the enum without
/// a card here leaves [`Blend::index`] reading someone else's row (a test in
/// this module fails first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlendCard {
    /// The mode this card describes.
    pub mode: Blend,
    /// The fragment entry point that weighs the layer against a copy of the
    /// stack beneath it, when the mode needs one. `None` for the modes
    /// wgpu's own blender expresses - and for Lighten and Darken, whose
    /// formulas are `BlendState`'s `Max` and `Min` but which still need the
    /// ground as a texture to clamp against.
    pub ground: Option<&'static str>,
    /// True when the fragment stage returns the *complete* composite, so the
    /// pipeline must write it with no blending at all. False for a mode whose
    /// shader returns a layer the blender then composites (Lighten, Darken).
    pub non_linear: bool,
}

/// Every card, in [`Blend::ALL`]'s order.
///
/// Adding a mode means adding a card here and a `.wgsl` entry point beside
/// it; nothing in `concat-render` names a mode by hand any more.
pub const BLEND_CARDS: [BlendCard; Blend::ALL.len()] = [
    BlendCard {
        mode: Blend::Normal,
        ground: None,
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Multiply,
        ground: None,
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Screen,
        ground: None,
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Add,
        ground: None,
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Lighten,
        ground: Some("fs_lighten"),
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Darken,
        ground: Some("fs_darken"),
        non_linear: false,
    },
    BlendCard {
        mode: Blend::Overlay,
        ground: Some("fs_overlay"),
        non_linear: true,
    },
    BlendCard {
        mode: Blend::SoftLight,
        ground: Some("fs_soft_light"),
        non_linear: true,
    },
    BlendCard {
        mode: Blend::HardLight,
        ground: Some("fs_hard_light"),
        non_linear: true,
    },
    BlendCard {
        mode: Blend::ColorBurn,
        ground: Some("fs_color_burn"),
        non_linear: true,
    },
    BlendCard {
        mode: Blend::ColorDodge,
        ground: Some("fs_color_dodge"),
        non_linear: true,
    },
    BlendCard {
        mode: Blend::LinearBurn,
        ground: Some("fs_linear_burn"),
        non_linear: true,
    },
];

/// The card a document's `blend` string names, in either spelling
/// [`Blend::parse`] reads; `None` for a name no mode has.
pub fn card_by_id(id: &str) -> Option<&'static BlendCard> {
    let id = id.trim();
    BLEND_CARDS.iter().find(|card| card.mode.matches_name(id))
}

/// A clip's placement in the output frame.
///
/// Deliberately resolution-independent: `scale` is relative to the fitted
/// size and the offsets are fractions of the frame, so the same transform
/// means the same picture on a 720p export and a 4K one.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Transform {
    /// Multiplier over the fitted size. 1 fills the frame, preserving aspect.
    pub scale: f64,
    /// Offset of the picture's centre from frame centre, as a fraction of
    /// frame width.
    pub offset_x: f64,
    /// Offset as a fraction of frame height.
    pub offset_y: f64,
    /// Clockwise rotation about the picture's centre, in degrees.
    pub rotation: f64,
    /// A multiplier on the fitted width beyond `scale`, for a picture
    /// pulled wider or narrower than its aspect. 1 keeps the aspect.
    pub stretch_x: f64,
    /// The same for the height.
    pub stretch_y: f64,
}

impl Transform {
    /// Fitted, centred, unrotated.
    pub const IDENTITY: Transform = Transform {
        scale: 1.0,
        offset_x: 0.0,
        offset_y: 0.0,
        rotation: 0.0,
        stretch_x: 1.0,
        stretch_y: 1.0,
    };

    /// True when applying this transform would change nothing.
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Clip {
    /// A clip that starts at the beginning of its media and is fully opaque.
    pub fn new(media: MediaRef, start: Rational, duration: Rational) -> Self {
        Self {
            media,
            source_start: Rational::ZERO,
            start,
            duration,
            speed: Rational::ONE,
            opacity: 1.0,
            video_fade_in: Rational::ZERO,
            video_fade_out: Rational::ZERO,
            transform: Transform::IDENTITY,
            retime: None,
            animation: None,
            motion: None,
            blend: Blend::Normal,
            hold: false,
            masks: Vec::new(),
            overscan: 1.0,
        }
    }

    /// Where in the clip `time` falls, `0..=1`; zero outside it.
    pub fn fraction_at(&self, time: Rational) -> f64 {
        if self.duration.is_zero() {
            return 0.0;
        }
        ((time - self.start) / self.duration)
            .as_f64()
            .clamp(0.0, 1.0)
    }

    /// The placement at `time`: the clip's own, moved by its animation.
    pub fn transform_at(&self, time: Rational) -> Transform {
        let keyed = match &self.animation {
            Some(animation) => animation.transform_at(self.transform, self.fraction_at(time)),
            None => self.transform,
        };
        match self.pose_at(time) {
            Some(pose) => Transform {
                scale: (keyed.scale * pose.scale).max(0.001),
                offset_x: keyed.offset_x + pose.dx,
                offset_y: keyed.offset_y + pose.dy,
                rotation: keyed.rotation + pose.rotation,
                stretch_x: keyed.stretch_x * pose.stretch_x.max(0.001),
                stretch_y: keyed.stretch_y * pose.stretch_y.max(0.001),
            },
            None => keyed,
        }
    }

    /// Where the clip's moves have it at `time`; None for a clip with none.
    pub fn pose_at(&self, time: Rational) -> Option<Pose> {
        let motion = self.motion.as_ref().filter(|motion| !motion.is_empty())?;
        let local = (time - self.start).as_f64();
        Some(motion.pose_at(local, self.duration.as_f64()))
    }

    /// The masks at `time`, top first: each one's keyed numbers at their
    /// rides' values.
    pub fn masks_at(&self, time: Rational) -> MaskStack {
        let x = self.fraction_at(time);
        MaskStack {
            masks: self.masks.iter().map(|mask| mask.at(x)).collect(),
        }
    }

    /// The opacity at `time`, before the fade ramps: the clip's own, scaled
    /// by its animation.
    pub fn opacity_at(&self, time: Rational) -> f32 {
        let keyed = match &self.animation {
            Some(animation) => animation.opacity_at(self.opacity, self.fraction_at(time)),
            None => self.opacity,
        };
        match self.pose_at(time) {
            Some(pose) => (f64::from(keyed) * pose.opacity).clamp(0.0, 1.0) as f32,
            None => keyed,
        }
    }

    /// The opacity ramp factor at `time`, in `0.0..=1.0`.
    ///
    /// One at any instant outside the fade windows, and always one for a clip
    /// with no fades - the common case costs two comparisons. This lives on
    /// the clip, next to `source_time_at`, because it is the same kind of
    /// fact: the one definition every renderer has to agree with.
    pub fn video_fade_factor(&self, time: Rational) -> f32 {
        if self.video_fade_in.is_zero() && self.video_fade_out.is_zero() {
            return 1.0;
        }
        concat_eval::envelope(
            (time - self.start).as_f64(),
            self.duration.as_f64(),
            self.video_fade_in.as_f64(),
            self.video_fade_out.as_f64(),
            false,
        ) as f32
    }

    /// The span of timeline this clip occupies.
    pub fn range(&self) -> TimeRange {
        TimeRange::new(self.start, self.duration)
    }

    /// True if the clip is on screen at `time`.
    pub fn contains(&self, time: Rational) -> bool {
        self.range().contains(time)
    }

    /// Converts a timeline timestamp into a timestamp within the source media,
    /// or `None` if the clip is not on screen then.
    ///
    /// An affine map: `source_start + (time - start) * speed`. This is the one
    /// piece of arithmetic that every trim, ripple, slip and retime operation
    /// ultimately has to agree with, so it lives in exactly one place.
    pub fn source_time_at(&self, time: Rational) -> Option<Rational> {
        if !self.contains(time) {
            return None;
        }
        if self.hold {
            return Some(self.source_start);
        }
        let forward = match &self.retime {
            // The area under the curve, in fractions of the clip's length,
            // scaled back to seconds. Approximated to a rational at the end
            // so the rest of the arithmetic stays exact.
            Some(curve) => {
                let x = ((time - self.start) / self.duration).as_f64();
                let consumed = curve.consumed(x) * self.duration.as_f64();
                Rational::approximate(consumed).unwrap_or(Rational::ZERO)
            }
            None => (time - self.start) * self.speed,
        };
        Some(self.source_start + forward)
    }

    /// How much of the source this clip consumes: `duration * speed`, or the
    /// area under the curve when there is one.
    pub fn source_duration(&self) -> Rational {
        match &self.retime {
            Some(curve) => Rational::approximate(curve.mean() * self.duration.as_f64())
                .unwrap_or(self.duration),
            None => self.duration * self.speed,
        }
    }

    /// Whether a decoder can be paced at one rate for this clip: false when
    /// the speed changes over it, or when it holds one frame, in which case
    /// every frame has to be sought by its own source time.
    pub fn is_paced(&self) -> bool {
        self.retime.is_none() && !self.hold
    }
}

/// A horizontal lane of clips.
#[derive(Clone, Debug)]
pub struct Track {
    /// Display name.
    pub name: String,
    /// Picture or sound.
    pub kind: TrackKind,
    /// Standing assignment, absent on free tracks.
    pub role: Option<TrackRole>,
    /// When false the track is skipped entirely while rendering.
    pub enabled: bool,
    clips: Vec<ClipId>,
}

impl Track {
    /// An empty, enabled track.
    pub fn new(name: impl Into<String>, kind: TrackKind) -> Self {
        Self {
            name: name.into(),
            kind,
            role: None,
            enabled: true,
            clips: Vec::new(),
        }
    }

    /// Only free tracks may be removed.
    pub fn is_removable(&self) -> bool {
        self.role.is_none()
    }

    /// The clips on this track, in insertion order.
    pub fn clips(&self) -> &[ClipId] {
        &self.clips
    }
}

/// The edit: output format, tracks, and the clips on them.
#[derive(Debug)]
pub struct Timeline {
    /// Output frame rate.
    pub frame_rate: FrameRate,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// What shows where no picture covers the frame, as eight-bit straight
    /// `[r, g, b, a]`: the project's canvas colour, opaque black unless it
    /// was given another, and clear for an overlay. A transition to black
    /// still goes to black.
    pub canvas: [u8; 4],
    tracks: Arena<Track>,
    clips: Arena<Clip>,
    order: Vec<TrackId>,
}

impl Timeline {
    /// An empty timeline with the given output format.
    pub fn new(width: u32, height: u32, frame_rate: FrameRate) -> Self {
        Self {
            frame_rate,
            width,
            height,
            canvas: [0, 0, 0, 255],
            tracks: Arena::new(),
            clips: Arena::new(),
            order: Vec::new(),
        }
    }

    /// A 1920x1080, 30 fps timeline - the default for a new project.
    pub fn hd() -> Self {
        Self::new(1920, 1080, FrameRate::THIRTY)
    }

    /// Adds a track on top of the existing ones.
    pub fn add_track(&mut self, track: Track) -> TrackId {
        let id = self.tracks.insert(track);
        self.order.push(id);
        id
    }

    /// Track handles, bottom-most first. Composite in this order.
    pub fn track_ids(&self) -> &[TrackId] {
        &self.order
    }

    /// Borrows a track.
    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.get(id)
    }

    /// Mutably borrows a track.
    pub fn track_mut(&mut self, id: TrackId) -> Option<&mut Track> {
        self.tracks.get_mut(id)
    }

    /// Iterates over tracks bottom-most first.
    pub fn tracks(&self) -> impl Iterator<Item = (TrackId, &Track)> {
        self.order
            .iter()
            .filter_map(|&id| self.tracks.get(id).map(|track| (id, track)))
    }

    /// Removes a free track and all its clips. Protected or stale ids return None.
    pub fn remove_track(&mut self, id: TrackId) -> Option<Track> {
        self.try_remove_track(id).ok().flatten()
    }

    /// As [`Self::remove_track`], distinguishing a protected lane from a stale id.
    pub fn try_remove_track(&mut self, id: TrackId) -> Result<Option<Track>, EditError> {
        if let Some(role) = self.track(id).and_then(|track| track.role) {
            return Err(EditError::TrackNotRemovable { id, role });
        }
        let Some(track) = self.tracks.remove(id) else {
            return Ok(None);
        };
        for &clip in &track.clips {
            self.clips.remove(clip);
        }
        self.order.retain(|&other| other != id);
        Ok(Some(track))
    }

    /// Places a clip on a track. Returns `None` if the track handle is stale.
    pub fn add_clip(&mut self, track: TrackId, clip: Clip) -> Option<ClipId> {
        // Insert into the clip arena only once we know the track is real,
        // otherwise a stale handle leaks an orphaned clip.
        self.tracks.get(track)?;
        let id = self.clips.insert(clip);
        self.tracks
            .get_mut(track)
            .expect("checked above")
            .clips
            .push(id);
        Some(id)
    }

    /// Borrows a clip.
    pub fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.get(id)
    }

    /// Mutably borrows a clip.
    pub fn clip_mut(&mut self, id: ClipId) -> Option<&mut Clip> {
        self.clips.get_mut(id)
    }

    /// Removes a clip from wherever it sits.
    pub fn remove_clip(&mut self, id: ClipId) -> Option<Clip> {
        let clip = self.clips.remove(id)?;
        for (_, track) in self.tracks.iter_mut() {
            track.clips.retain(|&other| other != id);
        }
        Some(clip)
    }

    /// How many clips the timeline holds, across all tracks.
    pub const fn clip_count(&self) -> usize {
        self.clips.len()
    }

    /// The clip visible on `track` at `time`, if any.
    ///
    /// Clips on one track are not supposed to overlap; if they do, the
    /// last-added one wins, which matches what you see after a paste.
    pub fn clip_on_track_at(&self, track: TrackId, time: Rational) -> Option<ClipId> {
        let track = self.tracks.get(track)?;
        track
            .clips
            .iter()
            .rev()
            .copied()
            .find(|&id| self.clips.get(id).is_some_and(|clip| clip.contains(time)))
    }

    /// Where the last clip ends. Zero for an empty timeline.
    pub fn duration(&self) -> Rational {
        self.clips
            .iter()
            .map(|(_, clip)| clip.range().end())
            .max()
            .unwrap_or(Rational::ZERO)
    }

    /// How many whole output frames the timeline runs for.
    pub fn frame_count(&self) -> i64 {
        self.frame_rate.frames_in(self.duration())
    }
}

/// A timeline plus the things that surround it on disk.
#[derive(Debug)]
pub struct Project {
    /// Display name.
    pub name: String,
    /// The edit.
    pub timeline: Timeline,
}

impl Project {
    /// A new, empty project at the given output format.
    pub fn new(name: impl Into<String>, timeline: Timeline) -> Self {
        Self {
            name: name.into(),
            timeline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retime::SpeedCurve;

    fn seconds(value: i64) -> Rational {
        Rational::from_int(value)
    }

    fn fixture() -> (Timeline, TrackId, ClipId) {
        let mut timeline = Timeline::hd();
        let track = timeline.add_track(Track::new("V1", TrackKind::Video));
        let clip = timeline
            .add_clip(
                track,
                Clip::new(MediaRef::new("a.mp4"), seconds(2), seconds(3)),
            )
            .expect("track exists");
        (timeline, track, clip)
    }

    #[test]
    fn a_clip_maps_timeline_time_to_source_time() {
        let (timeline, _, clip) = fixture();
        let clip = timeline.clip(clip).expect("clip exists");

        assert_eq!(clip.source_time_at(seconds(2)), Some(Rational::ZERO));
        assert_eq!(clip.source_time_at(seconds(4)), Some(seconds(2)));
        assert_eq!(clip.source_time_at(seconds(1)), None, "before the clip");
        assert_eq!(
            clip.source_time_at(seconds(5)),
            None,
            "the end is exclusive"
        );
    }

    /// A curve makes the map the area under the speed line, and keeps the
    /// source covered the same.
    #[test]
    fn a_curve_bends_the_map() {
        let mut clip = Clip::new(
            MediaRef::new("a.mp4"),
            Rational::ZERO,
            Rational::from_int(10),
        );
        // Half speed for the first half, double for the second: 2.5 s of
        // source in the first 5 s of timeline, 10 s in the second.
        clip.retime = SpeedCurve::new(&[(0.0, 0.5), (0.5, 0.5), (0.5, 2.0), (1.0, 2.0)]);
        fn at(clip: &Clip, seconds: i64) -> f64 {
            clip.source_time_at(Rational::from_int(seconds))
                .unwrap()
                .as_f64()
        }
        assert!((at(&clip, 5) - 2.5).abs() < 1e-6);
        assert!((at(&clip, 9) - 10.5).abs() < 1e-3);
        assert!((clip.source_duration().as_f64() - 12.5).abs() < 1e-6);
        assert!(!clip.is_paced());
    }

    #[test]
    fn speed_scales_the_source_time_map() {
        let (mut timeline, _, id) = fixture();
        {
            let clip = timeline.clip_mut(id).expect("clip exists");
            clip.speed = Rational::from_int(2);
            clip.source_start = seconds(10);
        }
        let clip = timeline.clip(id).expect("clip exists");

        // The clip covers timeline [2, 5) at 2x, so it consumes source [10, 16).
        assert_eq!(clip.source_time_at(seconds(2)), Some(seconds(10)));
        assert_eq!(clip.source_time_at(seconds(4)), Some(seconds(14)));
        assert_eq!(clip.source_duration(), seconds(6));

        // Half speed consumes half the source.
        timeline.clip_mut(id).expect("clip exists").speed = Rational::new(1, 2);
        let clip = timeline.clip(id).expect("clip exists");
        assert_eq!(clip.source_time_at(seconds(4)), Some(seconds(11)));
        assert_eq!(clip.source_duration(), Rational::new(3, 2));
    }

    #[test]
    fn an_in_point_offsets_the_source_time() {
        let (mut timeline, _, id) = fixture();
        timeline.clip_mut(id).expect("clip exists").source_start = seconds(10);
        let clip = timeline.clip(id).expect("clip exists");
        assert_eq!(clip.source_time_at(seconds(2)), Some(seconds(10)));
        assert_eq!(clip.source_time_at(seconds(3)), Some(seconds(11)));
    }

    #[test]
    fn a_held_clip_maps_every_instant_to_its_in_point() {
        let (mut timeline, _, id) = fixture(); // covers timeline [2, 5)
        {
            let clip = timeline.clip_mut(id).expect("clip exists");
            clip.source_start = seconds(10);
            clip.hold = true;
        }
        let clip = timeline.clip(id).expect("clip exists");
        assert_eq!(clip.source_time_at(seconds(2)), Some(seconds(10)));
        assert_eq!(clip.source_time_at(seconds(4)), Some(seconds(10)), "held");
        assert_eq!(clip.source_time_at(seconds(5)), None, "still ends");
        assert!(!clip.is_paced(), "sought, never paced");
    }

    #[test]
    fn video_fades_ramp_and_hold() {
        let (mut timeline, _, id) = fixture(); // covers timeline [2, 5)
        {
            let clip = timeline.clip_mut(id).expect("clip exists");
            clip.video_fade_in = Rational::ONE;
            clip.video_fade_out = Rational::ONE;
        }
        let clip = timeline.clip(id).expect("clip exists");

        assert_eq!(clip.video_fade_factor(seconds(2)), 0.0, "starts at zero");
        assert_eq!(
            clip.video_fade_factor(Rational::new(5, 2)),
            0.5,
            "halfway up"
        );
        assert_eq!(
            clip.video_fade_factor(seconds(3)),
            1.0,
            "holds at one between fades"
        );
        assert_eq!(
            clip.video_fade_factor(Rational::new(9, 2)),
            0.5,
            "halfway down"
        );
    }

    #[test]
    fn no_fade_means_no_attenuation() {
        let (timeline, _, id) = fixture();
        let clip = timeline.clip(id).expect("clip exists");
        assert_eq!(clip.video_fade_factor(seconds(2)), 1.0);
        assert_eq!(clip.video_fade_factor(seconds(4)), 1.0);
    }

    #[test]
    fn finds_the_clip_under_the_playhead() {
        let (timeline, track, clip) = fixture();
        assert_eq!(timeline.clip_on_track_at(track, seconds(3)), Some(clip));
        assert_eq!(timeline.clip_on_track_at(track, seconds(9)), None);
    }

    #[test]
    fn duration_is_the_end_of_the_last_clip() {
        let (mut timeline, track, _) = fixture();
        assert_eq!(timeline.duration(), seconds(5));

        timeline
            .add_clip(
                track,
                Clip::new(MediaRef::new("b.mp4"), seconds(5), seconds(4)),
            )
            .expect("track exists");
        assert_eq!(timeline.duration(), seconds(9));
        assert_eq!(timeline.frame_count(), 270); // 9s at 30fps
    }

    #[test]
    fn tracks_come_back_bottom_most_first() {
        let mut timeline = Timeline::hd();
        let lower = timeline.add_track(Track::new("V1", TrackKind::Video));
        let upper = timeline.add_track(Track::new("V2", TrackKind::Video));
        assert_eq!(timeline.track_ids(), &[lower, upper]);
    }

    #[test]
    fn protected_track_removal_leaves_handles_and_clips_intact() {
        let (mut timeline, id, clip) = fixture();
        let role = TrackRole::ARoll;
        timeline.track_mut(id).unwrap().role = Some(role);
        assert!(!timeline.track(id).unwrap().is_removable());
        assert_eq!(
            timeline.try_remove_track(id).unwrap_err(),
            EditError::TrackNotRemovable { id, role }
        );
        assert!(timeline.remove_track(id).is_none());
        assert_eq!(timeline.track_ids(), &[id]);
        assert_eq!(timeline.track(id).unwrap().clips(), &[clip]);
        assert!(timeline.clip(clip).is_some());
        assert!(timeline.remove_clip(clip).is_some());
        let free = timeline.add_track(Track::new("extra", TrackKind::Video));
        assert!(timeline.try_remove_track(free).unwrap().is_some());
        assert!(timeline.try_remove_track(free).unwrap().is_none());
    }

    #[test]
    fn removing_a_track_takes_its_clips_with_it() {
        let (mut timeline, track, clip) = fixture();
        timeline.remove_track(track);

        assert!(timeline.clip(clip).is_none());
        assert_eq!(timeline.clip_count(), 0);
        assert!(timeline.track_ids().is_empty());
        assert_eq!(timeline.duration(), Rational::ZERO);
    }

    #[test]
    fn removing_a_clip_unlinks_it_from_its_track() {
        let (mut timeline, track, clip) = fixture();
        assert!(timeline.remove_clip(clip).is_some());

        assert!(
            timeline
                .track(track)
                .expect("track exists")
                .clips()
                .is_empty()
        );
        assert_eq!(timeline.clip_on_track_at(track, seconds(3)), None);
        assert!(
            timeline.remove_clip(clip).is_none(),
            "removing twice is harmless"
        );
    }

    #[test]
    fn a_stale_track_handle_does_not_leak_a_clip() {
        let (mut timeline, track, _) = fixture();
        timeline.remove_track(track);

        let orphan = timeline.add_clip(
            track,
            Clip::new(MediaRef::new("c.mp4"), seconds(0), seconds(1)),
        );
        assert_eq!(orphan, None);
        assert_eq!(timeline.clip_count(), 0);
    }

    /// The cards are the modes, in the modes' order: `Blend::index` finds a
    /// card by scanning them, so a card missing or out of place would make
    /// every table keyed off the index read the wrong mode's row.
    #[test]
    fn the_cards_are_the_modes_in_menu_order() {
        assert_eq!(BLEND_CARDS.len(), Blend::ALL.len());
        for (index, card) in BLEND_CARDS.iter().enumerate() {
            assert_eq!(card.mode, Blend::ALL[index], "card {index}");
            assert_eq!(card.mode.index(), index, "{:?}", card.mode);
            assert_eq!(card.mode.card(), card, "{:?}", card.mode);
        }
    }

    /// A document's `blend` string names a card through either spelling, and
    /// a string no mode has names nothing - `Blend::parse` still answers
    /// Normal for it, which is what an old file with a mode since removed
    /// needs, but a caller looking up a card is told the truth.
    #[test]
    fn a_card_answers_to_the_names_a_document_may_write() {
        assert_eq!(
            card_by_id("soft-light").map(|card| card.mode),
            Some(Blend::SoftLight)
        );
        assert_eq!(
            card_by_id("soft_light").map(|card| card.mode),
            Some(Blend::SoftLight),
            "Jianying's nameId spelling"
        );
        assert_eq!(
            card_by_id(" linear-burn ").map(|card| card.mode),
            Some(Blend::LinearBurn),
            "surrounding space is not part of the name"
        );
        assert!(card_by_id("lightning").is_none());
        assert!(card_by_id("").is_none());
    }

    /// Eight modes weigh the layer against a copy of the stack; the six
    /// whose formula no `BlendState` can express return the complete
    /// composite. The renderer reads these two fields for every pass break
    /// and every `blend: None`, so they are asserted here rather than only
    /// where they are used.
    #[test]
    fn eight_cards_read_the_ground_and_six_of_those_are_non_linear() {
        let reading: Vec<Blend> = BLEND_CARDS
            .iter()
            .filter(|card| card.ground.is_some())
            .map(|card| card.mode)
            .collect();
        assert_eq!(
            reading,
            vec![
                Blend::Lighten,
                Blend::Darken,
                Blend::Overlay,
                Blend::SoftLight,
                Blend::HardLight,
                Blend::ColorBurn,
                Blend::ColorDodge,
                Blend::LinearBurn,
            ]
        );
        let non_linear: Vec<Blend> = BLEND_CARDS
            .iter()
            .filter(|card| card.non_linear)
            .map(|card| card.mode)
            .collect();
        assert_eq!(non_linear.len(), 6);
        assert!(
            BLEND_CARDS
                .iter()
                .filter(|card| card.non_linear)
                .all(|card| card.ground.is_some()),
            "a complete composite has to be computed against the ground"
        );

        for card in BLEND_CARDS.iter() {
            let should_read_ground = !matches!(
                card.mode,
                Blend::Normal | Blend::Multiply | Blend::Screen | Blend::Add
            );
            assert_eq!(card.ground.is_some(), should_read_ground, "{:?}", card.mode);
        }
    }

    /// Each entry point is named once: two cards sharing a name would build
    /// two pipelines from one function, and the second mode would silently
    /// draw the first's formula.
    #[test]
    fn every_ground_entry_point_has_one_card() {
        let mut names: Vec<&str> = BLEND_CARDS.iter().filter_map(|card| card.ground).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }
}
