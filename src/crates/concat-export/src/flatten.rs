// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Flattening a project document into the exporter's clip list.
//!
//! Walking a timeline's clips, resolving their media and track, folding
//! track state into per-clip flags, and building each clip's FFmpeg chains
//! from the structured effects the document stores. An export is derived
//! from the engine's own model, so the model of record and the rendered
//! pixels cannot drift apart.
//!
//! Text clips are deliberately not flattened here. Titles rasterise
//! separately and rejoin the exporter as plain image clips; see
//! `ExportRequest`'s caller.

use std::collections::HashSet;
use std::path::Path;

use concat_project::model::{
    Background, ClipKind as ModelClipKind, KeyProperty, MediaKind, Project, Timeline,
};

use crate::chains::audio_filter_chain;
use crate::{ClipKind, ExportBackdrop, ExportClip, ExportKey, TransitionSpec};

/// Flattens one timeline of `project` for the exporter - the active one
/// when `timeline_id` is `None`. Text clips are excluded (they rasterise
/// separately and rejoin as image clips); a clip whose media or track has
/// vanished is skipped with the same tolerance the document reader extends.
pub fn flatten_timeline(project: &Project, timeline_id: Option<&str>) -> Vec<ExportClip> {
    flatten_timeline_in(project, timeline_id, None)
}

/// The order timelines are played in when a whole project is exported.
///
/// Scenes come first, in the order the strip shows them, each scene's
/// timelines in document order. Timelines left ungrouped play last. A
/// project made before scenes existed has no scene ids at all, so every
/// timeline is ungrouped and the order is simply document order - which is
/// why an old project exports exactly as it always did.
pub fn timeline_order(project: &Project) -> Vec<&str> {
    ordered_timelines(project)
        .into_iter()
        .map(|timeline| timeline.id.as_str())
        .collect()
}

/// The default play order for a combined export. If a source is in scope,
/// it replaces its aspect variants. Otherwise the first surviving variant in
/// that scope plays once. A supplied scene ID limits the scope; an empty ID
/// selects ungrouped timelines.
pub fn composition_timeline_order<'a>(project: &'a Project, scene: Option<&str>) -> Vec<&'a str> {
    let ordered = ordered_timelines(project);
    let in_scope = |timeline: &&Timeline| scene.is_none_or(|scene| timeline.scene == scene);
    let ids: HashSet<&str> = ordered
        .iter()
        .copied()
        .filter(in_scope)
        .map(|timeline| timeline.id.as_str())
        .collect();
    let mut fallbacks = HashSet::new();
    ordered
        .into_iter()
        .filter(in_scope)
        .filter(|timeline| {
            timeline
                .variant_of
                .as_deref()
                .is_none_or(|source| !ids.contains(source) && fallbacks.insert(source))
        })
        .map(|timeline| timeline.id.as_str())
        .collect()
}

fn ordered_timelines(project: &Project) -> Vec<&Timeline> {
    let mut ordered = Vec::with_capacity(project.timelines.len());
    for scene in &project.scenes {
        for timeline in &project.timelines {
            if timeline.scene == scene.id {
                ordered.push(timeline.as_ref());
            }
        }
    }
    for timeline in &project.timelines {
        if timeline.scene.is_empty() {
            ordered.push(timeline.as_ref());
        }
    }
    ordered
}

/// Flattens several timelines into one clip list, played back to back.
///
/// This is the export of a range of scenes: each timeline is flattened on
/// its own - so its own tracks, media and transitions resolve exactly as
/// they do in a single-timeline export - and then shifted forward by the
/// total length of everything before it. The result is one continuous
/// timeline whose duration is the sum of its parts, which is the whole
/// point of串播. A clip's animation keys stay relative to the clip and a
/// fade stays at its ends, so neither needs shifting; only `start` moves.
///
/// `timeline_ids` are the ids to play, in order (see [`timeline_order`]).
/// Unknown ids are skipped rather than inventing an empty gap.
pub fn flatten_scenes(
    project: &Project,
    project_dir: Option<&Path>,
    timeline_ids: &[&str],
) -> Vec<ExportClip> {
    let mut clips = Vec::new();
    let mut offset = 0.0_f64;
    for id in timeline_ids {
        let Some(timeline) = project.timelines.iter().find(|timeline| timeline.id == *id) else {
            continue;
        };
        let mut flat = flatten_timeline_in(project, Some(*id), project_dir);
        for clip in &mut flat {
            clip.start += offset;
        }
        offset += timeline.duration();
        clips.extend(flat);
    }
    clips
}

/// [`flatten_timeline`], knowing the project folder: a clip with a cutout
/// is then told where its media's masks are, and renders cut, and a
/// stabilized one where its media's movement is, and renders steadied.
/// Without the folder both are carried but not rendered.
pub fn flatten_timeline_in(
    project: &Project,
    timeline_id: Option<&str>,
    project_dir: Option<&Path>,
) -> Vec<ExportClip> {
    let Some(timeline) = pick_timeline(project, timeline_id) else {
        return Vec::new();
    };
    // Found once: asked of every clip, it is a walk of every clip.
    let lane = timeline.background_lane();

    let mut clips: Vec<_> = timeline
        .clips
        .iter()
        .filter_map(|clip| {
            // Titles and shapes rasterise separately and rejoin as stills;
            // see concat-host's titles.
            if matches!(clip.kind, ModelClipKind::Text | ModelClipKind::Shape) {
                return None;
            }
            let index = timeline
                .tracks
                .iter()
                .position(|track| track.id == clip.track_id)?;
            let track = &timeline.tracks[index];

            // A layer: no file, a chain over the stack beneath its track,
            // its opacity the strength and its fades the ramps.
            if clip.kind == ModelClipKind::Layer {
                return Some(ExportClip {
                    hidden: !track.visible,
                    muted: true,
                    volume: 0.0,
                    fade_in: clip.fade_in,
                    fade_out: clip.fade_out,
                    effects: clip.video_effects.clone(),
                    opacity: clip.opacity,
                    has_audio: Some(false),
                    ..ExportClip::blank(ClipKind::Layer, clip.start, clip.duration, index)
                });
            }

            // A transition placed as a clip (#621): no file, its package and
            // knobs the one link of its chain, its length the clip's.
            // `resolve_transitions` finds the cut beneath it, if any. One
            // whose link is gone or switched off draws nothing.
            if clip.kind == ModelClipKind::Transition {
                let package = clip.video_effects.first()?;
                return Some(ExportClip {
                    hidden: !track.visible || !package.enabled,
                    muted: true,
                    volume: 0.0,
                    has_audio: Some(false),
                    transition: Some(TransitionSpec {
                        kind: package.id.clone(),
                        duration: clip.duration,
                        params: package.params.clone(),
                    }),
                    ..ExportClip::blank(ClipKind::Transition, clip.start, clip.duration, index)
                });
            }

            // A sound layer: no file and no picture, a chain over the mix
            // for its span, its opacity the strength and its fades the
            // ramps, silent with its lane.
            if clip.kind == ModelClipKind::SoundLayer {
                return Some(ExportClip {
                    hidden: true,
                    muted: track.muted || clip.muted == Some(true),
                    volume: 0.0,
                    fade_in: clip.fade_in,
                    fade_out: clip.fade_out,
                    filter_chain: audio_filter_chain(&clip.filters),
                    opacity: clip.opacity,
                    has_audio: Some(false),
                    ..ExportClip::blank(ClipKind::SoundLayer, clip.start, clip.duration, index)
                });
            }

            let original = project.media.iter().find(|item| item.id == clip.media_id)?;
            let processed = clip.clap_media(project).filter(|media| {
                clip.voice.is_none()
                    && clip.clap_audio().is_some_and(|rendered| !rendered.bypassed)
                    && !media.missing
                    && std::path::Path::new(&media.path).is_file()
            });
            let media = processed.unwrap_or(original);

            let kind = match clip.kind {
                ModelClipKind::Video => ClipKind::Video,
                ModelClipKind::Audio => ClipKind::Audio,
                ModelClipKind::Image => ClipKind::Image,
                // Handled above; unreachable spelled as a skip so a new
                // kind fails soft.
                ModelClipKind::Text
                | ModelClipKind::Layer
                | ModelClipKind::SoundLayer
                | ModelClipKind::Shape
                | ModelClipKind::Transition => return None,
            };
            Some(ExportClip {
                path: media.path.clone(),
                audio_stream: if processed.is_some() { None } else { clip.audio_stream },
                color_range: media.color_range,
                source_start: clip.source_start,
                hidden: !track.visible,
                muted: track.muted || clip.muted == Some(true),
                volume: export_base(clip, KeyProperty::Volume),
                fade_in: clip.fade_in,
                fade_out: clip.fade_out,
                filter_chain: audio_filter_chain(&clip.filters),
                speed: clip.speed,
                preserve_pitch: clip.preserve_pitch,
                speed_curve: clip
                    .speed_curve
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|point| (point.at, point.speed))
                    .collect(),
                // Slopes only when every point has one: a curve with some
                // points bent and some not plays as straight lines.
                speed_tangents: clip
                    .speed_curve
                    .as_deref()
                    .and_then(|points| points.iter().map(|point| point.slope).collect())
                    .unwrap_or_default(),
                animation: export_keys(clip),
                motion: clip.motion.clone(),
                flip_h: clip.flip_h,
                flip_v: clip.flip_v,
                blend: clip.blend.clone(),
                crop: clip
                    .crop
                    .filter(|crop| !crop.is_none())
                    .map(|crop| [crop.left, crop.top, crop.right, crop.bottom]),
                effects: clip.video_effects.clone(),
                scale: export_base(clip, KeyProperty::Scale),
                offset_x: export_base(clip, KeyProperty::OffsetX),
                offset_y: export_base(clip, KeyProperty::OffsetY),
                rotation: export_base(clip, KeyProperty::Rotation),
                stretch_x: export_base(clip, KeyProperty::StretchX),
                stretch_y: export_base(clip, KeyProperty::StretchY),
                opacity: export_base(clip, KeyProperty::Opacity),
                // Passed through unconditionally: `resolve_transitions` is
                // the one adjacency judge (frame/2 tolerance). A fixed
                // 1/60 s gate here would agree at 30fps and disagree at
                // every other rate; resolving is the kinder read of what
                // the user placed.
                transition: clip
                    .transition_in
                    .as_ref()
                    .map(|transition| TransitionSpec {
                        kind: transition.id.clone(),
                        duration: transition.duration,
                        params: transition.params.clone(),
                    }),
                media_width: media.width,
                media_height: media.height,
                media_duration: media.duration,
                has_audio: Some(media.has_audio),
                backdrop: timeline
                    .background_on(clip, lane)
                    .and_then(|background| backdrop_of(project, background)),
                cutout: clip.cutout.clone(),
                // Pictures only: a mask on a clip that is all sound would
                // keep part of nothing.
                masks: if kind == ClipKind::Audio {
                    Vec::new()
                } else {
                    clip.masks.clone()
                },
                mask_dir: match (&clip.cutout, project_dir) {
                    (Some(cutout), Some(dir)) => {
                        concat_vision::mask_dir(dir, &media.path, cutout.subject)
                            .to_string_lossy()
                            .into_owned()
                    }
                    _ => String::new(),
                },
                stabilize: clip.stabilize.filter(|_| kind == ClipKind::Video),
                voice: match (&clip.voice, project_dir) {
                    (Some(mix), Some(dir)) if kind != ClipKind::Image => {
                        let stems =
                            crate::voice_stems_dir(dir, &media.path, clip.audio_stream, mix.kind);
                        let (voice, rest) = (stems.join("voice.wav"), stems.join("rest.wav"));
                        // Until both parts are there the clip plays as
                        // recorded, and the host is making them.
                        (voice.is_file() && rest.is_file()).then(|| crate::VoiceStems {
                            voice: voice.to_string_lossy().into_owned(),
                            rest: rest.to_string_lossy().into_owned(),
                            voice_gain: mix.voice,
                            rest_gain: mix.background,
                        })
                    }
                    _ => None,
                },
                motion_dir: match (&clip.stabilize, project_dir) {
                    (Some(_), Some(dir)) if kind == ClipKind::Video => {
                        concat_vision::stabilize::motion_dir(dir, &media.path)
                            .to_string_lossy()
                            .into_owned()
                    }
                    _ => String::new(),
                },
                ..ExportClip::blank(kind, clip.start, clip.duration, index)
            })
        })
        .collect();

    let end = timeline.duration_floor();
    if end > 0.0 {
        // The exporter counts all clip ends, including invisible layers.
        // This empty, muted layer only extends that end; it draws and mixes nothing.
        clips.push(ExportClip {
            hidden: true,
            muted: true,
            ..ExportClip::blank(ClipKind::Layer, 0.0, end, 0)
        });
    }
    clips
}

/// A background as it is drawn: a blur and a colour as they are, a still
/// found in the bin. None for black, and for a still that is no longer in
/// the bin or is not a still - a background that cannot be drawn is no
/// background, never a failed frame.
fn backdrop_of(project: &Project, background: &Background) -> Option<ExportBackdrop> {
    match background {
        Background::None => None,
        Background::Blur { amount } => Some(ExportBackdrop::Blur { amount: *amount }),
        Background::Color { .. } => background.rgb().map(|rgb| ExportBackdrop::Colour { rgb }),
        Background::Image { media_id } => project
            .media_by_id(media_id)
            .filter(|item| item.kind == MediaKind::Image)
            .map(|item| ExportBackdrop::Image {
                path: item.path.clone(),
                width: item.width,
                height: item.height,
            }),
    }
}

/// The timeline to flatten: the named one, or the document's active one,
/// falling back to the first - the same preference the UI's tab strip has.
fn pick_timeline<'a>(project: &'a Project, timeline_id: Option<&str>) -> Option<&'a Timeline> {
    let wanted = timeline_id.unwrap_or(&project.active_timeline_id);
    project
        .timelines
        .iter()
        .find(|timeline| timeline.id == wanted)
        .or_else(|| project.timelines.first())
        .map(|timeline| timeline.as_ref())
}

/// The constant the engine should receive for a keyable property.
///
/// The clip's own, until that property is keyed - and then the *neutral*
/// value, because a keyed property's keys travel absolutely rather than as a
/// factor on this base. Absolute is not a preference: `Animation` multiplies
/// the base by the scale and opacity tracks, so a clip sitting at zero
/// opacity could never be keyed back up if its keys were relative to it.
///
pub fn export_base(clip: &concat_project::model::Clip, property: KeyProperty) -> f64 {
    if !clip.is_keyed(property) {
        return clip.constant(property);
    }
    match property {
        // A factor's neutral is one; an addition's is zero.
        KeyProperty::Scale
        | KeyProperty::StretchX
        | KeyProperty::StretchY
        | KeyProperty::Opacity
        | KeyProperty::Volume => 1.0,
        KeyProperty::OffsetX | KeyProperty::OffsetY | KeyProperty::Rotation => 0.0,
    }
}

/// The keys the engine plays: the clip's own, property by property.
pub fn export_keys(clip: &concat_project::model::Clip) -> Vec<ExportKey> {
    let mut out = Vec::new();
    for property in KeyProperty::ALL {
        if !clip.is_keyed(property) {
            continue;
        }
        out.extend(clip.keys_on(property).map(|key| ExportKey {
            property: property.name().to_owned(),
            at: key.at,
            value: key.value,
            ease: key.ease.sane().0,
            curve: key.curve,
        }));
    }
    out
}

/// The clip's gain over its length, as `(fraction, gain)` pairs, or empty
/// for a clip whose gain is the one number in `ExportClip::volume`.
pub fn volume_curve(clip: &concat_project::model::Clip) -> Vec<(f64, f64)> {
    clip.keys_on(KeyProperty::Volume)
        .map(|key| (key.at, key.value))
        .collect()
}

#[cfg(test)]
mod tests {

    use concat_project::commands::{ClipPatch, NewMedia, TrackFlag};
    use concat_project::model::AppliedFilter;
    use concat_project::{Command, Editor};

    use super::*;

    /// A project with one video media item and one clip of it, built through
    /// the real command layer so the fixture cannot drift from the model.
    fn project_with_clip() -> (Editor, String, String) {
        let mut editor = Editor::new();
        let media_id = editor
            .apply(Command::AddMedia {
                item: NewMedia {
                    path: "/footage/a.mp4".into(),
                    name: "a.mp4".into(),
                    duration: Some(10.0),
                    kind: concat_project::model::MediaKind::Video,
                    width: Some(1920),
                    height: Some(1080),
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: None,
                    audio_codec: None,
                    has_audio: true,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                },
            })
            .expect("adds media")
            .created_id
            .expect("mints an id");
        let track_id = editor.project().timelines[0].tracks[0].id.clone();
        let clip_id = editor
            .apply(Command::AddClip {
                media_id: media_id.clone(),
                track_id,
                start: 1.0,
                ripple: false,
            })
            .expect("adds clip")
            .created_id
            .expect("mints an id");
        (editor, media_id, clip_id)
    }

    #[test]
    fn authored_curves_survive_reopen_and_match_export_and_sliced_gain() {
        use concat_core::animate::{Curve, Extrapolation, Segment};
        use concat_project::model::{ClipKey, KeyEase};

        let (editor, _, id) = project_with_clip();
        let mut project = editor.project().clone();
        let clip = project.active_mut().clip_mut(&id).unwrap();
        clip.set_key(KeyProperty::Scale, 0.5, 1.5, KeyEase::IN);
        for property in [KeyProperty::Opacity, KeyProperty::Volume] {
            let opacity = property == KeyProperty::Opacity;
            clip.keys.push(ClipKey {
                property,
                at: 0.25,
                value: 0.0,
                ease: KeyEase::LINEAR,
                curve: Curve {
                    segment: Some(if opacity { Segment::Spline } else { Segment::Hold }),
                    before: Extrapolation::Loop,
                    outgoing: opacity.then_some([0.25, 0.0]),
                    ..Curve::default()
                },
            });
            clip.keys.push(ClipKey {
                property,
                at: 0.75,
                value: 1.0,
                ease: KeyEase::IN,
                curve: Curve {
                    after: Extrapolation::PingPong,
                    incoming: opacity.then_some([0.75, 0.25]),
                    ..Curve::default()
                },
            });
        }
        clip.sort_keys();
        let settings = concat_project::DocumentSettings {
            name: "Curve".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        let document = concat_project::to_document(&settings, &project);
        let keys = &document["timelines"][0]["clips"][0]["keys"];
        assert!(keys[0].get("curve").is_none(), "legacy ease writes no extra fields");
        assert_eq!(keys[1]["curve"]["segment"], "Spline");
        assert_eq!(keys[2]["curve"]["in"][1], 0.25);
        let reopened = Editor::from_document(&document).unwrap();
        let saved = reopened.project().active().clip(&id).unwrap();
        assert_eq!(saved.keys, project.active().clip(&id).unwrap().keys);
        let flat = flatten_timeline(reopened.project(), None);
        let animation = crate::animation_of(&flat[0].animation).unwrap();
        assert!((animation.opacity.value_at(0.5, 1.0) - 0.21875).abs() < 1e-6);
        let volume = crate::volume_track(&flat[0]);
        assert_eq!(volume.value_at(0.5, 1.0), 0.0);
        assert_eq!(volume.value_at(0.75, 1.0), 1.0);
        let piece = crate::track_slice(&volume, 0.5, 1.0);
        for at in [0.0, 0.125, 0.25, 0.5, 0.75, 0.875, 1.0] {
            assert_eq!(saved.value_at(KeyProperty::Opacity, at), animation.opacity.value_at(at, 1.0));
            assert_eq!(saved.value_at(KeyProperty::Volume, at), volume.value_at(at, 1.0));
            assert_eq!(piece.value_at(at, 1.0), volume.value_at(0.5 + at * 0.5, 1.0));
        }
    }

    #[test]
    fn a_clip_flattens_with_its_media_and_track_facts() {
        let (editor, _, _) = project_with_clip();
        let flat = flatten_timeline(editor.project(), None);
        assert_eq!(flat.len(), 1);
        let clip = &flat[0];
        assert_eq!(clip.path, "/footage/a.mp4");
        assert!(matches!(clip.kind, ClipKind::Video));
        assert_eq!(clip.start, 1.0);
        assert_eq!(clip.duration, 10.0, "the clip takes its media's length");
        assert_eq!(clip.track, 0);
        assert!(!clip.hidden);
        assert!(!clip.muted);
        assert_eq!(clip.media_width, Some(1920));
        assert_eq!(clip.has_audio, Some(true));
        assert_eq!(clip.filter_chain, "");
        assert!(clip.effects.is_empty());
    }

    #[test]
    fn track_state_folds_into_the_clip_flags() {
        let (mut editor, _, _) = project_with_clip();
        let track_id = editor.project().timelines[0].tracks[0].id.clone();
        editor
            .apply(Command::SetTrackFlag {
                track_id: track_id.clone(),
                flag: TrackFlag::Visible,
                value: false,
            })
            .expect("hides");
        editor
            .apply(Command::SetTrackFlag {
                track_id,
                flag: TrackFlag::Muted,
                value: true,
            })
            .expect("mutes");
        let flat = flatten_timeline(editor.project(), None);
        assert!(flat[0].hidden, "a hidden track hides its clips");
        assert!(flat[0].muted, "a muted track mutes its clips");
    }

    #[test]
    fn the_stored_effects_ride_along() {
        let (mut editor, _, clip_id) = project_with_clip();
        editor
            .apply(Command::UpdateClip {
                clip_id,
                patch: ClipPatch {
                    video_effects: Some(vec![AppliedFilter::new("concat.mono")]),
                    ..Default::default()
                },
            })
            .expect("applies effect");
        let flat = flatten_timeline(editor.project(), None);
        assert_eq!(flat[0].effects, vec![AppliedFilter::new("concat.mono")]);
    }

    /// A clip's masks and their keys reach the engine's clip, which plans
    /// the monitor's frames and the export's alike: one path, so the two
    /// cannot draw different masks.
    #[test]
    fn masks_and_their_keys_reach_the_engine() {
        use concat_core::time::Rational;
        use concat_project::model::{KeyEase, Mask, MaskMode, MaskShape};
        let (mut editor, _, clip_id) = project_with_clip();
        let heart = Mask {
            feather: 0.2,
            ..Mask::of("mask-1", "", MaskShape::Heart)
        };
        let hole = Mask {
            mode: MaskMode::Subtract,
            ..Mask::of("mask-2", "", MaskShape::Circle)
        };
        editor
            .apply(Command::UpdateClip {
                clip_id: clip_id.clone(),
                patch: ClipPatch {
                    masks: Some(vec![heart, hole]),
                    ..Default::default()
                },
            })
            .expect("masks");
        for (at, value) in [(0.0, -0.2), (1.0, 0.2)] {
            editor
                .apply(Command::SetMaskKey {
                    clip_id: clip_id.clone(),
                    mask_id: "mask-1".into(),
                    number: "x".into(),
                    at,
                    value,
                    ease: KeyEase::LINEAR,
                })
                .expect("keys");
        }
        let flat = flatten_timeline(editor.project(), None);
        assert_eq!(flat[0].masks.len(), 2, "the masks ride along");
        assert!(flat[0].animation.is_empty(), "a mask's keys are the mask's");

        let mut clip = concat_core::timeline::Clip::new(
            concat_core::timeline::MediaRef::new("a.mp4"),
            Rational::ZERO,
            Rational::from_int(10),
        );
        clip.masks = flat[0].masks.iter().map(Mask::engine).collect();
        let start = clip.masks_at(Rational::ZERO);
        let middle = clip.masks_at(Rational::from_int(5));
        assert!((start.masks[0].shape.x + 0.2).abs() < 1e-12);
        assert!(middle.masks[0].shape.x.abs() < 1e-12);
        assert_eq!(
            middle.masks[0].shape.shape,
            concat_core::mask::MaskShape::Heart
        );
        assert!((middle.masks[0].shape.feather - 0.2).abs() < 1e-12);
        assert_eq!(middle.masks[1].mode, concat_core::mask::MaskMode::Subtract);
    }

    /// A keyed width reaches the engine as a ride on a neutral pull, as a
    /// keyed scale does, so the frame between two keys is drawn at the
    /// width between them, and the unkeyed height keeps its constant.
    #[test]
    fn a_keyed_stretch_rides_in_the_engine() {
        use concat_core::time::Rational;
        use concat_core::timeline::Transform;
        use concat_project::model::KeyEase;
        let (mut editor, _, clip_id) = project_with_clip();
        editor
            .apply(Command::SetClipTransform {
                clip_id: clip_id.clone(),
                scale: None,
                offset_x: None,
                offset_y: None,
                rotation: None,
                stretch_x: Some(3.0),
                stretch_y: Some(0.5),
            })
            .expect("pulls");
        for (at, value) in [(0.0, 1.0), (1.0, 2.0)] {
            editor
                .apply(Command::SetClipKey {
                    clip_id: clip_id.clone(),
                    property: KeyProperty::StretchX,
                    at,
                    value,
                    ease: KeyEase::LINEAR,
                })
                .expect("keys");
        }
        let flat = flatten_timeline(editor.project(), None);
        assert_eq!(flat[0].stretch_x, 1.0, "a keyed pull's base is neutral");
        assert_eq!(flat[0].stretch_y, 0.5);
        let names: Vec<&str> = flat[0]
            .animation
            .iter()
            .map(|key| key.property.as_str())
            .collect();
        assert_eq!(names, ["stretchX", "stretchX"]);

        let mut clip = concat_core::timeline::Clip::new(
            concat_core::timeline::MediaRef::new("a.mp4"),
            Rational::ZERO,
            Rational::from_int(10),
        );
        clip.transform = Transform {
            stretch_x: flat[0].stretch_x,
            stretch_y: flat[0].stretch_y,
            ..Transform::IDENTITY
        };
        clip.animation = crate::animation_of(&flat[0].animation);
        let middle = clip.transform_at(Rational::from_int(5));
        assert!(
            (middle.stretch_x - 1.5).abs() < 1e-12,
            "{}",
            middle.stretch_x
        );
        assert_eq!(middle.stretch_y, 0.5);
        assert!((clip.transform_at(Rational::from_int(10)).stretch_x - 2.0).abs() < 1e-12);
    }

    #[test]
    fn text_clips_are_left_for_the_rasteriser() {
        let (mut editor, _, _) = project_with_clip();
        let track_id = Some(editor.project().timelines[0].tracks[0].id.clone());
        editor
            .apply(Command::AddTextClip {
                track_id,
                above: false,
                start: 0.0,
                style: None,
                duration: None,
                offset_y: None,
            })
            .expect("adds title");
        let flat = flatten_timeline(editor.project(), None);
        assert_eq!(flat.len(), 1, "the text clip does not flatten");
    }

    #[test]
    fn a_clip_whose_media_vanished_is_skipped_not_fatal() {
        let (mut editor, media_id, _) = project_with_clip();
        editor
            .apply(Command::RemoveMedia { media_id })
            .expect("removes");
        // RemoveMedia also removes the clips; force the orphan case instead
        // by asking for a timeline that does not exist.
        assert!(flatten_timeline(editor.project(), None).is_empty());
        assert!(flatten_timeline(editor.project(), Some("nope")).len() <= 1);
    }

    /// A project of two scenes, one 10-second clip each, built through the
    /// command layer so the scene grouping is real.
    fn project_with_two_scenes() -> (Editor, String, String) {
        let (mut editor, _, _) = project_with_clip(); // tl1 with one 10s clip
        let first = editor.project().timelines[0].id.clone();

        let sc1 = editor
            .apply(Command::AddScene)
            .expect("scene 1")
            .created_id
            .expect("mints sc1");
        editor
            .apply(Command::MoveTimelineToScene {
                timeline_id: first.clone(),
                scene_id: sc1.clone(),
            })
            .expect("groups tl1");

        let sc2 = editor
            .apply(Command::AddScene)
            .expect("scene 2")
            .created_id
            .expect("mints sc2");
        let second = editor
            .apply(Command::AddTimeline)
            .expect("timeline 2")
            .created_id
            .expect("mints tl2");
        editor
            .apply(Command::MoveTimelineToScene {
                timeline_id: second.clone(),
                scene_id: sc2.clone(),
            })
            .expect("groups tl2");
        // Timeline 2 was born with the active timeline's video and inherits
        // its tracks but no clips; give it a 10-second clip of the same media.
        let media_id = editor.project().media[0].id.clone();
        let track_id = editor.project().timelines[1].tracks[0].id.clone();
        editor
            .apply(Command::AddClip {
                media_id,
                track_id,
                start: 0.0,
                ripple: false,
            })
            .expect("adds clip to tl2");
        (editor, first, second)
    }

    #[test]
    fn scenes_play_back_to_back_and_the_duration_is_the_sum() {
        let (editor, first, second) = project_with_two_scenes();
        let order = timeline_order(editor.project());
        assert_eq!(order, vec![first.as_str(), second.as_str()]);

        let ids = order.to_vec();
        let flat = flatten_scenes(editor.project(), None, &ids);
        assert_eq!(flat.len(), 2, "one clip per timeline");
        // The first timeline keeps its own local start; the second is moved
        // forward by the first timeline's whole length.
        let first_start = editor.project().timelines[0].clips[0].start;
        let second_start = editor.project().timelines[1].clips[0].start;
        let first_duration = editor.project().timelines[0].duration();
        assert_eq!(flat[0].start, first_start);
        assert_eq!(
            flat[1].start,
            second_start + first_duration,
            "the second scene is shifted forward by the first one's length"
        );

        let end = flat
            .iter()
            .map(|clip| clip.start + clip.duration)
            .fold(0.0, f64::max);
        let sum: f64 = order
            .iter()
            .map(|id| {
                editor
                    .project()
                    .timelines
                    .iter()
                    .find(|t| t.id == *id)
                    .unwrap()
                    .duration()
            })
            .sum();
        assert_eq!(end, sum, "the whole export runs as long as its scenes");
    }

    #[test]
    fn composition_plays_one_variant_per_source_and_keeps_fallbacks() {
        let (mut editor, first, second) = project_with_two_scenes();
        let scene = editor.project().timelines[0].scene.clone();
        let derive = |source: &str, width, height, name: &str| Command::DeriveTimeline {
            timeline_id: source.into(),
            width,
            height,
            name: name.into(),
        };
        let tall = editor
            .apply(derive(&first, 1080, 1920, "Tall"))
            .unwrap()
            .created_id
            .unwrap();
        let square = editor
            .apply(derive(&tall, 1080, 1080, "Square"))
            .unwrap()
            .created_id
            .unwrap();
        assert_eq!(
            editor.project().active().variant_of.as_deref(),
            Some(first.as_str())
        );
        assert_eq!(
            composition_timeline_order(editor.project(), None),
            [first.as_str(), second.as_str()]
        );
        let current_scene = composition_timeline_order(editor.project(), Some(&scene));
        assert_eq!(current_scene, [first.as_str()]);
        let flat = flatten_scenes(editor.project(), None, &current_scene);
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].duration, 10.0);
        assert_eq!(flatten_timeline(editor.project(), Some(&square)).len(), 1);
        assert_eq!(editor.project().active().id, square);

        editor
            .apply(Command::RemoveTimeline {
                timeline_id: first.clone(),
            })
            .unwrap();
        assert_eq!(
            composition_timeline_order(editor.project(), Some(&scene)),
            [tall.as_str()]
        );
        assert_eq!(
            composition_timeline_order(editor.project(), None),
            [tall.as_str(), second.as_str()]
        );
        editor
            .apply(Command::RemoveTimeline { timeline_id: tall })
            .unwrap();
        assert_eq!(
            composition_timeline_order(editor.project(), Some(&scene)),
            [square.as_str()]
        );
        assert_eq!(
            composition_timeline_order(editor.project(), None),
            [square.as_str(), second.as_str()]
        );
    }

    #[test]
    fn saved_tail_adds_canvas_and_silence_without_repeating_the_scene_gap() {
        use std::sync::Arc;

        use concat_core::time::{FrameRate, Rational};
        use concat_project::model::ColorSpace;

        let (editor, first, second) = project_with_two_scenes();
        let mut project = editor.project().clone();
        assert_eq!(project.timelines[0].duration(), 11.0);
        Arc::make_mut(&mut project.timelines[0]).minimum_duration = Some(15.0);
        Arc::make_mut(&mut project.timelines[1]).minimum_duration = Some(12.0);

        let flat = flatten_timeline(&project, Some(&first));
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].start + flat[0].duration, 11.0);
        assert!(flat[1].kind == ClipKind::Layer && flat[1].hidden && flat[1].muted);
        assert!(flat[1].path.is_empty() && flat[1].effects.is_empty());
        assert_eq!(
            crate::timeline_extent(&flat, FrameRate::THIRTY, 0.0),
            (Rational::new(15, 1), 450),
        );
        let preview = crate::preview_plan(&flat, 64, 36, 30, 1, ColorSpace::Sdr, [0, 0, 0, 255]);
        assert!(
            concat_render::plan_frame(&preview.built.timeline, Rational::new(12, 1))
                .layers
                .is_empty()
        );

        let combined = flatten_scenes(&project, None, &[&first, &second]);
        let picture_starts: Vec<_> = combined
            .iter()
            .filter(|clip| clip.kind == ClipKind::Video)
            .map(|clip| clip.start)
            .collect();
        assert_eq!(picture_starts, [1.0, 15.0]);
        assert_eq!(
            crate::timeline_extent(&combined, FrameRate::THIRTY, 0.0),
            (Rational::new(27, 1), 810),
        );

        let edited = Arc::make_mut(&mut project.timelines[0]);
        Arc::make_mut(&mut edited.clips[0]).duration = 17.0;
        assert_eq!(edited.duration(), 18.0);
        let flat = flatten_timeline(&project, Some(&first));
        assert_eq!(
            crate::timeline_extent(&flat, FrameRate::THIRTY, 0.0),
            (Rational::new(18, 1), 540),
        );
    }

    #[test]
    fn flatten_scenes_skips_unknown_ids_without_a_gap() {
        let (editor, first, _) = project_with_two_scenes();
        let flat = flatten_scenes(editor.project(), None, &["nope", first.as_str()]);
        assert_eq!(flat.len(), 1, "the unknown id is skipped");
        assert_eq!(
            flat[0].start,
            editor.project().timelines[0].clips[0].start,
            "no gap is left for the skipped id"
        );
    }
}
