// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two camera sources aligned from placed clips and one unchanged master sound track.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::commands::{Command, CommandError, IdMint, Outcome};
use crate::model::{Clip, ClipKind, Project, Timeline, Track, ranges::MIN_CLIP_DURATION};
use crate::shorts::{Span, crop};

const SYNC_KEY: &str = "bobbycatMulticam";
const CUT_EPSILON: f64 = 1e-7;

/// A camera source and the media time that plays at the new timeline's zero.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Angle {
    /// The shared media bin ID.
    pub media_id: String,
    /// User-facing camera label.
    pub name: String,
    /// Media timestamp of project time 0 in seconds.
    pub source_zero: f64,
}

/// Persistent sync data for the camera track of an ordinary editable timeline.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Sync {
    /// The A and B cameras.
    pub angles: [Angle; 2],
    /// Only this track changes when switching camera.
    pub picture_track: String,
    /// The initial common length of the two pictures and master audio.
    pub duration: f64,
}

impl Sync {
    /// Reads the stored two-angle alignment from a composed timeline.
    pub fn of(timeline: &Timeline) -> Option<Self> {
        let value = timeline.extra.get(SYNC_KEY)?.clone();
        serde_json::from_value(value).ok()
    }

    fn write(self, timeline: &mut Timeline) -> Result<(), CommandError> {
        let value = serde_json::to_value(self).map_err(|_| CommandError::InvalidMulticam)?;
        timeline.extra.insert(SYNC_KEY.to_owned(), value);
        Ok(())
    }
}

pub(crate) fn create(
    project: &mut Project,
    mint: &mut IdMint,
    angle_ids: [String; 2],
    audio_id: String,
    name: String,
) -> Result<Outcome, CommandError> {
    let invalid = || CommandError::InvalidMulticam;
    let source = project.active();
    let a = source.clip(&angle_ids[0]).ok_or_else(invalid)?;
    let b = source.clip(&angle_ids[1]).ok_or_else(invalid)?;
    let master = source.clip(&audio_id).ok_or_else(invalid)?;
    if a.kind != ClipKind::Video
        || b.kind != ClipKind::Video
        || master.kind != ClipKind::Audio
        || a.media_id == b.media_id
        || [a, b, master].iter().any(|clip| {
            clip.speed != 1.0
                || clip.speed_curve.is_some()
                || !clip.source_start.is_finite()
                || clip.source_start < 0.0
                || !clip.start.is_finite()
                || !(clip.start + clip.duration).is_finite()
                || project.media_by_id(&clip.media_id).is_none()
        })
    {
        return Err(invalid());
    }
    let start = a.start.max(b.start).max(master.start);
    let end = (a.start + a.duration)
        .min(b.start + b.duration)
        .min(master.start + master.duration);
    let duration = end - start;
    if duration < MIN_CLIP_DURATION {
        return Err(invalid());
    }

    let angles = [a, b].map(|clip| Angle {
        source_zero: clip.source_start + (start - clip.start),
        name: clip.name.clone(),
        media_id: clip.media_id.clone(),
    });
    let picture = Track {
        id: mint.next("t"),
        muted: true,
        ..Track::default()
    };
    let sound = Track {
        id: mint.next("t"),
        ..Track::default()
    };
    let camera = Clip {
        id: mint.next("c"),
        track_id: picture.id.clone(),
        media_id: a.media_id.clone(),
        name: a.name.clone(),
        kind: ClipKind::Video,
        start: 0.0,
        source_start: angles[0].source_zero,
        duration,
        volume: 0.0,
        muted: Some(true),
        ..Clip::default()
    };
    let mut audio = crop(master, Span { start, end }, start, end);
    audio.id = mint.next("c");
    audio.track_id = sound.id.clone();
    audio.detached_from = None;
    audio.extra.remove(crate::commands::CLIP_GROUP_KEY);
    audio.muted = Some(false);

    let sync = Sync {
        angles,
        picture_track: picture.id.clone(),
        duration,
    };
    let id = mint.next("tl");
    let mut timeline = Timeline {
        id: id.clone(),
        name,
        video: source.video,
        background: source.background.clone(),
        tracks: vec![picture, sound],
        clips: vec![Arc::new(camera), Arc::new(audio)],
        ..Timeline::default()
    };
    sync.write(&mut timeline)?;
    project.active_timeline_id = id.clone();
    project.timelines.push(Arc::new(timeline));
    Ok(Outcome {
        applied: true,
        created_id: Some(id),
    })
}

pub(crate) fn cut(
    project: &mut Project,
    mint: &mut IdMint,
    at: f64,
    angle_index: usize,
) -> Result<Outcome, CommandError> {
    let timeline = project.active();
    let sync = Sync::of(timeline).ok_or(CommandError::InvalidMulticam)?;
    let angle = sync
        .angles
        .get(angle_index)
        .ok_or(CommandError::InvalidMulticam)?;
    if !at.is_finite() || at < 0.0 || at >= sync.duration {
        return Err(CommandError::InvalidMulticam);
    }
    let Some(clip) = timeline.clips.iter().find(|clip| {
        clip.track_id == sync.picture_track
            && clip.kind == ClipKind::Video
            && clip.start <= at + CUT_EPSILON
            && at < clip.start + clip.duration - CUT_EPSILON
    }) else {
        return Err(CommandError::InvalidMulticam);
    };
    if clip.media_id == angle.media_id {
        return Ok(Outcome::default());
    }
    let clip_id = if (at - clip.start).abs() < CUT_EPSILON {
        clip.id.clone()
    } else {
        crate::commands::apply(
            project,
            mint,
            Command::SplitClips {
                clip_ids: vec![clip.id.clone()],
                time: at,
            },
        )?
        .created_id
        .ok_or(CommandError::InvalidMulticam)?
    };

    let timeline = project.active_mut();
    let index = timeline
        .clips
        .iter()
        .position(|clip| clip.id == clip_id)
        .ok_or(CommandError::InvalidMulticam)?;
    let clip = timeline.clip_at_mut(index);
    clip.media_id.clone_from(&angle.media_id);
    clip.name.clone_from(&angle.name);
    clip.source_start = angle.source_zero + clip.start;
    clip.muted = Some(true);
    Ok(Outcome {
        applied: true,
        created_id: Some(clip_id),
    })
}

pub(crate) fn move_cut(
    project: &mut Project,
    right_id: &str,
    at: f64,
) -> Result<Outcome, CommandError> {
    let invalid = || CommandError::InvalidMulticam;
    let timeline = project.active();
    let sync = Sync::of(timeline).ok_or_else(invalid)?;
    let right = timeline.clip(right_id).ok_or_else(invalid)?;
    let plain_camera = |clip: &Clip| {
        clip.track_id == sync.picture_track
            && clip.kind == ClipKind::Video
            && clip.speed == 1.0
            && clip.speed_curve.is_none()
            && clip.keys.is_empty()
            && clip.transition_in.is_none()
            && clip.motion.is_none()
            && clip
                .filters
                .iter()
                .chain(&clip.video_effects)
                .all(|effect| effect.keys.is_empty())
            && clip.masks.iter().all(|mask| mask.keys.is_empty())
    };
    if !plain_camera(right) || !at.is_finite() {
        return Err(invalid());
    }
    let (left_index, left) = timeline
        .clips
        .iter()
        .enumerate()
        .find(|(_, clip)| {
            plain_camera(clip)
                && clip.start < right.start
                && (clip.start + clip.duration - right.start).abs() < CUT_EPSILON
        })
        .ok_or_else(invalid)?;
    let end = right.start + right.duration;
    if at - left.start < MIN_CLIP_DURATION || end - at < MIN_CLIP_DURATION {
        return Err(invalid());
    }
    let right_angle = sync
        .angles
        .iter()
        .find(|angle| angle.media_id == right.media_id)
        .ok_or_else(invalid)?;
    if !sync
        .angles
        .iter()
        .any(|angle| angle.media_id == left.media_id)
    {
        return Err(invalid());
    }
    if (at - right.start).abs() < CUT_EPSILON {
        return Ok(Outcome::default());
    }

    let timeline = project.active_mut();
    let left = timeline.clip_at_mut(left_index);
    left.duration = at - left.start;
    let right_index = timeline
        .clips
        .iter()
        .position(|clip| clip.id == right_id)
        .ok_or_else(invalid)?;
    let right = timeline.clip_at_mut(right_index);
    right.start = at;
    right.source_start = right_angle.source_zero + at;
    right.duration = end - at;
    Ok(Outcome {
        applied: true,
        created_id: None,
    })
}

pub(crate) fn correct_b(project: &mut Project, offset: f64) -> Result<Outcome, CommandError> {
    let timeline = project.active();
    let mut sync = Sync::of(timeline).ok_or(CommandError::InvalidMulticam)?;
    let angle = &mut sync.angles[1];
    let new_zero = angle.source_zero + offset;
    let duration = project
        .media_by_id(&angle.media_id)
        .and_then(|media| media.duration)
        .ok_or(CommandError::InvalidMulticam)?;
    if !new_zero.is_finite() || new_zero < 0.0 || new_zero + sync.duration > duration + CUT_EPSILON
    {
        return Err(CommandError::InvalidMulticam);
    }
    if offset == 0.0 {
        return Ok(Outcome::default());
    }
    angle.source_zero = new_zero;
    let timeline = project.active_mut();
    for clip in &mut timeline.clips {
        if clip.track_id == sync.picture_track && clip.media_id == angle.media_id {
            let clip = Arc::make_mut(clip);
            clip.source_start = new_zero + clip.start;
        }
    }
    sync.write(timeline)?;
    Ok(Outcome {
        applied: true,
        created_id: None,
    })
}
