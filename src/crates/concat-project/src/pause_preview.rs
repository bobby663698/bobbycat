// SPDX-License-Identifier: AGPL-3.0-or-later

//! Disposable timelines for auditioning a pause removal.

use crate::commands::{self, Command, IdMint};
use crate::model::{ClipKind, Project, ranges::MIN_CLIP_DURATION};

/// Builds a short, disposable view of the proposed edit. The same ripple
/// command used by Apply keeps separate titles and marks on the right frames.
pub fn preview_join(project: &Project, clip_id: &str, start: f64, end: f64) -> Option<Project> {
    const CONTEXT: f64 = 0.75;
    const EPSILON: f64 = 1e-8;
    let clip = project.active().clip(clip_id)?;
    let clip_end = clip.start + clip.duration;
    if !start.is_finite()
        || !end.is_finite()
        || start <= clip.start
        || end <= start
        || end >= clip_end
    {
        return None;
    }
    let first = (start - CONTEXT).max(clip.start);
    let last = start + (clip_end - end).min(CONTEXT);
    let track = clip.track_id.clone();
    let mut scratch = project.clone();
    let mut mint = IdMint::default();
    mint.adopt_project(&scratch);
    let outcome = commands::apply(
        &mut scratch,
        &mut mint,
        Command::RemovePauses {
            clip_id: clip_id.into(),
            spans: vec![(start, end)],
        },
    )
    .ok()?;
    if !outcome.applied {
        return None;
    }

    let timeline = scratch.active_mut();
    let tail = timeline
        .clips
        .iter()
        .find(|piece| {
            piece.track_id == track
                && (piece.start - start).abs() < EPSILON
                && (piece.start + piece.duration - (clip_end - (end - start))).abs() < EPSILON
        })?
        .id
        .clone();
    timeline.clips.retain(|piece| {
        piece.id == clip_id
            || piece.id == tail
            || (piece.kind == ClipKind::Text && piece.track_id != track)
    });
    for time in [first, last] {
        let clip_ids: Vec<_> = scratch
            .active()
            .clips
            .iter()
            .filter(|clip| {
                clip.start + MIN_CLIP_DURATION < time
                    && time < clip.start + clip.duration - MIN_CLIP_DURATION
            })
            .map(|clip| clip.id.clone())
            .collect();
        if !clip_ids.is_empty() {
            commands::apply(
                &mut scratch,
                &mut mint,
                Command::SplitClips { clip_ids, time },
            )
            .ok()?;
        }
    }

    let timeline = scratch.active_mut();
    timeline.clips.retain(|clip| {
        let clip_end = clip.start + clip.duration;
        first < clip_end
            && clip.start < last
            && clip.start >= first - MIN_CLIP_DURATION
            && clip_end <= last + MIN_CLIP_DURATION
    });
    for clip in timeline.clips_where(|_| true) {
        let offset = (first - clip.start).max(0.0);
        let end = (last - clip.start).min(clip.duration);
        if offset > 0.0 || end < clip.duration {
            let old_duration = clip.duration;
            clip.source_start += crate::speed::source_consumed(clip, offset);
            clip.rewindow_keys(old_duration, offset, end);
            crate::speed::refit_curve(clip, old_duration, offset, end);
            clip.duration = end - offset;
        }
        clip.start = (clip.start - first).max(0.0);
        if clip.track_id == track && clip.start == 0.0 {
            clip.transition_in = None;
        }
    }
    timeline
        .bookmarks
        .retain(|mark| (first..last).contains(&mark.at));
    for mark in &mut timeline.bookmarks {
        mark.at -= first;
    }
    Some(scratch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::model::Clip;

    #[test]
    fn audition_keeps_source_offsets_and_does_not_change_the_project() {
        let mut project = Project::new();
        let track_id = project.active().tracks[0].id.clone();
        project.active_mut().clips.push(Arc::new(Clip {
            id: "c12".into(),
            track_id,
            start: 4.0,
            source_start: 10.0,
            duration: 8.0,
            speed: 2.0,
            ..Clip::default()
        }));
        let audition = preview_join(&project, "c12", 6.0, 8.0).unwrap();
        let clips = &audition.active().clips;
        assert_eq!(clips.len(), 2);
        assert_eq!(
            (clips[0].start, clips[0].duration, clips[0].source_start),
            (0.0, 0.75, 12.5)
        );
        assert_eq!(
            (clips[1].start, clips[1].duration, clips[1].source_start),
            (0.75, 0.75, 18.0)
        );
        assert_eq!(project.active().clips.len(), 1);
        assert_eq!(project.active().clips[0].duration, 8.0);
        assert!(preview_join(&project, "c12", 4.0, 8.0).is_none());
    }

    #[test]
    fn audition_includes_an_independent_caption_across_the_join() {
        let mut project = Project::new();
        let video_track = project.active().tracks[3].id.clone();
        let caption_track = project.active().tracks[0].id.clone();
        project.active_mut().linkage = true;
        project.active_mut().clips.extend([
            Arc::new(Clip {
                id: "c20".into(),
                track_id: video_track,
                kind: ClipKind::Video,
                start: 4.0,
                duration: 8.0,
                ..Clip::default()
            }),
            Arc::new(Clip {
                id: "c21".into(),
                track_id: caption_track,
                kind: ClipKind::Text,
                text: Some(crate::model::TextStyle {
                    content: "Hand-edited caption".into(),
                    ..Default::default()
                }),
                start: 5.5,
                duration: 3.125,
                ..Clip::default()
            }),
        ]);

        let preview = preview_join(&project, "c20", 6.0, 8.0).unwrap();
        let caption = preview.active().clip("c21").unwrap();
        assert_eq!((caption.start, caption.duration), (0.25, 1.125));
        assert_eq!(preview.active().clips.len(), 3);
        assert_eq!(
            caption.text.as_ref().unwrap().content,
            "Hand-edited caption"
        );
        assert_eq!(
            (
                project.active().clip("c21").unwrap().start,
                project.active().clip("c21").unwrap().duration
            ),
            (5.5, 3.125)
        );
    }
}
