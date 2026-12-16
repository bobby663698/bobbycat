// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Placement that changes over a clip.
//!
//! A clip's transform and opacity are one value each. An *animation* is a
//! set of keys on top of them: for each of scale, the two offsets, rotation
//! and opacity, a list of `(at, value)` with `at` a fraction of the clip's
//! length, eased between neighbours. The values are relative to the clip's
//! own - a scale key is a factor, an offset key an addition, an opacity key
//! a factor - so the same animation means the same motion on any clip, and
//! a preset never has to know where the clip sits.
//!
//! This is the one place the per-frame arithmetic lives; the plan asks the
//! clip, and the clip asks here.

use crate::mask::{ShapeMask, StackedMask};
use crate::timeline::Transform;

pub use concat_eval::{
    Curve, Ease, Extrapolation, Key, Segment, Track, bezier_y_at_x, envelope, resolve_auto,
};

/// Every animatable property's keys.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Animation {
    /// A factor on the clip's scale; 1 is as placed.
    pub scale: Track,
    /// Added to the clip's horizontal offset, in frame widths.
    pub offset_x: Track,
    /// Added to the clip's vertical offset, in frame heights.
    pub offset_y: Track,
    /// Added to the clip's rotation, in degrees.
    pub rotation: Track,
    /// A factor on the clip's pull across, `Transform::stretch_x`; 1 is as
    /// placed. A factor like the scale's, because both are sizes.
    pub stretch_x: Track,
    /// The same for the pull down, `Transform::stretch_y`.
    pub stretch_y: Track,
    /// A factor on the clip's opacity; 1 is as set.
    pub opacity: Track,
    /// A factor on the clip's gain; 1 is as mixed. Sound rather than
    /// picture, but the same shape of fact - a value that changes over the
    /// clip - so it is a track here and not a second mechanism somewhere
    /// else. Nothing in the compositor reads it; the mixer does.
    pub volume: Track,
}

/// The keys of a mask's numbers; see [`ShapeMask`] for what each is.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct MaskTracks {
    /// The centre across.
    pub x: Track,
    /// The centre down.
    pub y: Track,
    /// The box's width.
    pub width: Track,
    /// The box's height.
    pub height: Track,
    /// The turn, in degrees.
    pub rotation: Track,
    /// The corners' roundness.
    pub roundness: Track,
    /// The edge's softness.
    pub feather: Track,
    /// A factor on the box, both ways.
    pub scale: Track,
    /// How much the mask counts.
    pub opacity: Track,
    /// How far its edge is moved out.
    pub expand: Track,
}

impl MaskTracks {
    /// True when no number has a key.
    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
            && self.y.is_empty()
            && self.width.is_empty()
            && self.height.is_empty()
            && self.rotation.is_empty()
            && self.roundness.is_empty()
            && self.feather.is_empty()
            && self.scale.is_empty()
            && self.opacity.is_empty()
            && self.expand.is_empty()
    }

    /// `base` at `x`, a fraction of the clip: each keyed number its ride's
    /// value there, the rest as they are.
    pub fn mask_at(&self, base: ShapeMask, x: f64) -> ShapeMask {
        ShapeMask {
            x: self.x.value_at(x, base.x),
            y: self.y.value_at(x, base.y),
            width: self.width.value_at(x, base.width).max(0.001),
            height: self.height.value_at(x, base.height).max(0.001),
            rotation: self.rotation.value_at(x, base.rotation),
            roundness: self.roundness.value_at(x, base.roundness).clamp(0.0, 1.0),
            feather: self.feather.value_at(x, base.feather).clamp(0.0, 1.0),
            ..base
        }
    }
}

/// One of a clip's masks as the engine plays it: how it stands, its box's
/// scale, and the keys its numbers ride. Unlike the placement's, its keys
/// are absolute - a key is the value itself, not a factor or an addition
/// - since a mask has no preset to be relative to.
#[derive(Clone, PartialEq, Debug)]
pub struct RidingMask {
    /// The mask as it stands, its box at a scale of one.
    pub base: StackedMask,
    /// A factor on the box, both ways.
    pub scale: f64,
    /// Its numbers' keys, by a fraction of the clip.
    pub tracks: MaskTracks,
}

impl RidingMask {
    /// A mask with no keys, at a scale of one.
    pub fn still(base: StackedMask) -> RidingMask {
        RidingMask {
            base,
            scale: 1.0,
            tracks: MaskTracks::default(),
        }
    }

    /// The mask at `x`, a fraction of the clip: its keyed numbers at their
    /// rides' values and its box scaled.
    pub fn at(&self, x: f64) -> StackedMask {
        let shape = self.tracks.mask_at(self.base.shape, x);
        let scale = self.tracks.scale.value_at(x, self.scale).max(0.001);
        StackedMask {
            shape: ShapeMask {
                width: shape.width * scale,
                height: shape.height * scale,
                ..shape
            },
            opacity: self
                .tracks
                .opacity
                .value_at(x, self.base.opacity)
                .clamp(0.0, 1.0),
            expand: self
                .tracks
                .expand
                .value_at(x, self.base.expand)
                .clamp(-0.5, 0.5),
            ..self.base
        }
    }
}

impl Animation {
    /// True when no property has a key.
    pub fn is_empty(&self) -> bool {
        self.scale.is_empty()
            && self.offset_x.is_empty()
            && self.offset_y.is_empty()
            && self.rotation.is_empty()
            && self.stretch_x.is_empty()
            && self.stretch_y.is_empty()
            && self.opacity.is_empty()
            && self.volume.is_empty()
    }

    /// The clip's transform at `x`, a fraction of its length.
    pub fn transform_at(&self, base: Transform, x: f64) -> Transform {
        Transform {
            scale: (base.scale * self.scale.value_at(x, 1.0)).max(0.001),
            offset_x: base.offset_x + self.offset_x.value_at(x, 0.0),
            offset_y: base.offset_y + self.offset_y.value_at(x, 0.0),
            rotation: base.rotation + self.rotation.value_at(x, 0.0),
            stretch_x: (base.stretch_x * self.stretch_x.value_at(x, 1.0)).max(0.001),
            stretch_y: (base.stretch_y * self.stretch_y.value_at(x, 1.0)).max(0.001),
        }
    }

    /// The clip's opacity at `x`.
    pub fn opacity_at(&self, base: f32, x: f64) -> f32 {
        (f64::from(base) * self.opacity.value_at(x, 1.0)).clamp(0.0, 1.0) as f32
    }

    /// The clip's gain at `x`. Unclamped at the top: a key above unity is a
    /// clip being lifted, which is the whole point of keying gain, and the
    /// mixer is where clipping is anyone's business.
    pub fn volume_at(&self, base: f64, x: f64) -> f64 {
        (base * self.volume.value_at(x, 1.0)).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(at: f64, value: f64, ease: Ease) -> Key {
        Key { at, value, ease }
    }

    #[test]
    fn a_track_holds_its_ends_and_eases_between() {
        let track = Track::new(vec![
            key(0.5, 1.0, Ease::LINEAR),
            key(0.0, 0.0, Ease::LINEAR),
        ]);
        assert_eq!(track.value_at(-1.0, 7.0), 0.0);
        assert_eq!(track.value_at(0.25, 7.0), 0.5);
        assert_eq!(track.value_at(0.9, 7.0), 1.0);
        assert_eq!(Track::default().value_at(0.5, 7.0), 7.0);

        let eased = Track::new(vec![key(0.0, 0.0, Ease::LINEAR), key(1.0, 1.0, Ease::OUT)]);
        assert!(eased.value_at(0.5, 0.0) > 0.5);
        let eased = Track::new(vec![key(0.0, 0.0, Ease::LINEAR), key(1.0, 1.0, Ease::IN)]);
        assert!(eased.value_at(0.5, 0.0) < 0.5);
    }

    #[test]
    fn an_animation_is_relative_to_the_clip() {
        let animation = Animation {
            scale: Track::new(vec![
                key(0.0, 0.5, Ease::LINEAR),
                key(1.0, 1.0, Ease::LINEAR),
            ]),
            offset_x: Track::new(vec![
                key(0.0, 0.5, Ease::LINEAR),
                key(1.0, 0.0, Ease::LINEAR),
            ]),
            stretch_x: Track::new(vec![
                key(0.0, 1.0, Ease::LINEAR),
                key(1.0, 2.0, Ease::LINEAR),
            ]),
            opacity: Track::new(vec![
                key(0.0, 0.0, Ease::LINEAR),
                key(0.5, 1.0, Ease::LINEAR),
            ]),
            ..Animation::default()
        };
        let base = Transform {
            scale: 2.0,
            offset_x: 0.1,
            offset_y: -0.2,
            rotation: 10.0,
            stretch_x: 0.5,
            stretch_y: 0.8,
        };
        let mid = animation.transform_at(base, 0.5);
        assert!((mid.scale - 1.5).abs() < 1e-12);
        assert!((mid.offset_x - 0.35).abs() < 1e-12);
        assert_eq!(mid.offset_y, -0.2);
        assert_eq!(mid.rotation, 10.0);
        // A pull is a factor, as the scale is, and each axis rides alone.
        assert!((mid.stretch_x - 0.75).abs() < 1e-12);
        assert_eq!(mid.stretch_y, 0.8);
        assert!((animation.opacity_at(0.8, 0.25) - 0.4).abs() < 1e-6);
        assert_eq!(animation.opacity_at(0.8, 0.9), 0.8);
        assert!(!animation.is_empty());
        assert!(Animation::default().is_empty());
    }

    #[test]
    fn a_mask_rides_its_keys_absolutely() {
        let tracks = MaskTracks {
            width: Track::new(vec![
                key(0.0, 0.2, Ease::LINEAR),
                key(1.0, 0.6, Ease::LINEAR),
            ]),
            feather: Track::new(vec![
                key(0.0, 0.0, Ease::LINEAR),
                key(0.5, 2.0, Ease::LINEAR),
            ]),
            opacity: Track::new(vec![
                key(0.0, 1.0, Ease::LINEAR),
                key(1.0, 0.0, Ease::LINEAR),
            ]),
            ..MaskTracks::default()
        };
        assert!(!tracks.is_empty());
        let riding = RidingMask {
            base: StackedMask::adding(ShapeMask {
                width: 5.0,
                x: 0.1,
                ..ShapeMask::default()
            }),
            scale: 2.0,
            tracks,
        };
        let mid = riding.at(0.5);
        assert!(
            (mid.shape.width - 0.8).abs() < 1e-12,
            "the key, not a factor on 5, then the scale"
        );
        assert_eq!(mid.shape.x, 0.1, "an unkeyed number is the base's");
        assert_eq!(mid.shape.feather, 1.0, "held to its range");
        assert!((mid.opacity - 0.5).abs() < 1e-12);
        assert!((riding.at(0.25).shape.feather - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_eases_bend_the_way_their_names_say() {
        // The endpoints are pinned whatever the control points are.
        for ease in [Ease::LINEAR, Ease::IN, Ease::OUT, Ease::IN_OUT] {
            assert!((ease.apply(0.0) - 0.0).abs() < 1e-6, "{ease:?} at 0");
            assert!((ease.apply(1.0) - 1.0).abs() < 1e-6, "{ease:?} at 1");
        }
        // Only the straight line is straight, and it costs no solve.
        assert!(Ease::LINEAR.is_linear());
        assert_eq!(Ease::LINEAR.apply(0.37), 0.37);
        assert!(!Ease::IN.is_linear());

        // In starts slow, out starts fast, and in-out is symmetric about
        // the middle.
        assert!(Ease::IN.apply(0.5) < 0.5);
        assert!(Ease::OUT.apply(0.5) > 0.5);
        assert!((Ease::IN_OUT.apply(0.5) - 0.5).abs() < 1e-6);
        assert!(Ease::IN_OUT.apply(0.25) < 0.25);
        assert!(Ease::IN_OUT.apply(0.75) > 0.75);

        // Out of range is held, not extrapolated.
        assert_eq!(Ease::IN.apply(-1.0), 0.0);
        assert_eq!(Ease::IN.apply(2.0), 1.0);
    }

    #[test]
    fn resampling_follows_the_curve_it_flattens() {
        let track = Track::new(vec![
            key(0.0, 0.0, Ease::LINEAR),
            key(1.0, 4.0, Ease::IN_OUT),
        ]);
        let flat = track.resample(12);

        // Every segment of the flattened ride is straight, so a caller that
        // can only lerp - the mixer's filtergraph - reads it correctly.
        assert!(flat.keys().iter().all(|key| key.ease.is_linear()));
        assert!(flat.keys().len() > track.keys().len());

        // And it is the same ride, to a few thousandths of its range -
        // which on a gain ramp is a hundredth of a decibel.
        let range = 4.0;
        for step in 0..=40 {
            let x = f64::from(step) / 40.0;
            let error = (flat.value_at(x, 0.0) - track.value_at(x, 0.0)).abs();
            assert!(error < range * 0.005, "at {x}: off by {error}");
        }

        // A ride with nothing to flatten is handed back untouched, so the
        // common case costs neither keys nor expression length.
        let straight = Track::new(vec![
            key(0.0, 0.0, Ease::LINEAR),
            key(1.0, 1.0, Ease::LINEAR),
        ]);
        assert_eq!(straight.resample(12), straight);
    }
}
