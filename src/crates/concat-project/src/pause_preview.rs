// SPDX-License-Identifier: AGPL-3.0-or-later

use std::sync::Arc;

use crate::commands::{self, Command, IdMint};
use crate::model::Project;

/// Builds a short, disposable timeline showing the join across a proposed
/// removal. Uses the regular split command to preserve source time and keys.
pub fn preview_join(project: &Project, clip_id: &str, start: f64, end: f64) -> Option<Project> {
    const CONTEXT: f64 = 0.75;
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

    let mut scratch = project.clone();
    scratch.active_mut().clips.retain(|clip| clip.id == clip_id);
    let mut mint = IdMint::default();
    mint.adopt_project(&scratch);
    for time in [start, end, start - CONTEXT, end + CONTEXT] {
        let Some(piece) = scratch
            .active()
            .clips
            .iter()
            .find(|clip| clip.start < time && time < clip.start + clip.duration)
        else {
            continue;
        };
        let id = piece.id.clone();
        let outcome = commands::apply(
            &mut scratch,
            &mut mint,
            Command::SplitClips {
                clip_ids: vec![id],
                time,
            },
        )
        .ok()?;
        if (time == start || time == end) && !outcome.applied {
            return None;
        }
    }

    let timeline = scratch.active_mut();
    let mut before = timeline
        .clips
        .iter()
        .find(|clip| clip.start < start && (clip.start + clip.duration - start).abs() < 1e-8)?
        .clone();
    let mut after = timeline
        .clips
        .iter()
        .find(|clip| (clip.start - end).abs() < 1e-8)?
        .clone();

    let head = Arc::make_mut(&mut before);
    head.start = 0.0;
    head.transition_in = None;
    Arc::make_mut(&mut after).start = head.duration;
    timeline.clips = vec![before, after];
    Some(scratch)
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
