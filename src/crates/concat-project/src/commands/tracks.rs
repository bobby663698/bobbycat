// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Lanes: adding, removing and muting or hiding them.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use super::*;

/// Applies one of this module's commands. Any other is a routing error.
pub(super) fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    match command {
        Command::AddTrack { bottom } => {
            let timeline = project.active_mut();
            let id = mint.next("t");
            let track = Track {
                id: id.clone(),
                ..Track::default()
            };
            // The stack is stored bottom first: the last track is the lane
            // drawn on top.
            if bottom {
                timeline.tracks.insert(0, track);
            } else {
                timeline.tracks.push(track);
            }
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::RemoveTrack { track_id } => {
            if let Some(role) = project.active().track(&track_id).and_then(|t| t.role) {
                return Err(CommandError::TrackNotRemovable { id: track_id, role });
            }
            let timeline = project.active_mut();
            if timeline.tracks.len() <= 1 {
                return Err(CommandError::LastTrack);
            }
            let track_count = timeline.tracks.len();
            timeline.tracks.retain(|track| track.id != track_id);
            timeline.clips.retain(|clip| clip.track_id != track_id);
            // Clips only ever sit on existing tracks, so an unknown id - the
            // tolerated no-op - removes neither.
            let applied = timeline.tracks.len() != track_count;
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetTrackFlag {
            track_id,
            flag,
            value,
        } => {
            let timeline = project.active_mut();
            let applied = timeline
                .tracks
                .iter_mut()
                .find(|track| track.id == track_id)
                .is_some_and(|track| match flag {
                    TrackFlag::Visible => assign(&mut track.visible, value),
                    TrackFlag::Muted => assign(&mut track.muted, value),
                });
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocumentSettings, Editor};
    use serde_json::json;

    fn saved(editor: &Editor) -> serde_json::Value {
        editor.to_document(&DocumentSettings {
            name: "Roles".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        })
    }

    #[test]
    fn starter_roles_round_trip_and_new_timelines_get_fresh_ids() {
        let doc = saved(&Editor::new());
        assert_eq!(doc["tracks"], doc["timelines"][0]["tracks"]);
        let mut editor = Editor::from_document(&doc).unwrap();
        let first = editor.project().timelines[0].clone();
        let expected = [
            ("T5", "audio-b", TrackRole::AudioB),
            ("T4", "audio-a", TrackRole::AudioA),
            ("T1", "a-roll", TrackRole::ARoll),
            ("T2", "b-roll", TrackRole::BRoll),
            ("T3", "caption", TrackRole::Caption),
        ];
        assert_eq!(first.tracks.len(), expected.len());
        for (i, (id, wire, role)) in expected.into_iter().enumerate() {
            assert_eq!(doc["tracks"][i]["role"], wire);
            assert_eq!(first.tracks[i].id, id);
            assert_eq!(first.tracks[i].role, Some(role));
            assert!(!first.tracks[i].is_removable());
        }
        editor.apply(Command::AddTimeline).unwrap();
        let next = &editor.project().active().tracks;
        assert_eq!(next.len(), first.tracks.len());
        for (a, b) in first.tracks.iter().zip(next) {
            assert_eq!(a.role, b.role);
            assert!(first.track(&b.id).is_none());
        }
    }

    #[test]
    fn protected_deletion_preserves_clips_and_history_but_flags_still_work() {
        let mut editor = Editor::new();
        editor
            .apply(Command::AddTextClip {
                track_id: Some("T3".into()),
                start: 0.0,
                style: None,
                duration: None,
                offset_y: None,
                above: false,
            })
            .unwrap();
        let original = editor.project().timelines[0].clone();
        assert_eq!(original.clips.len(), 1);
        for lane in &original.tracks {
            let error = editor
                .apply(Command::RemoveTrack {
                    track_id: lane.id.clone(),
                })
                .unwrap_err();
            assert_eq!(
                error,
                CommandError::TrackNotRemovable {
                    id: lane.id.clone(),
                    role: lane.role.unwrap(),
                }
            );
            assert!(Arc::ptr_eq(&editor.project().timelines[0], &original));
        }
        assert!(editor.undo());
        assert!(editor.project().active().clips.is_empty());
        assert!(!editor.undo());
        assert!(editor.redo());
        editor
            .apply(Command::SetTrackFlag {
                track_id: "T3".into(),
                flag: TrackFlag::Visible,
                value: false,
            })
            .unwrap();
        assert!(!editor.project().active().track("T3").unwrap().visible);
    }

    #[test]
    fn missing_role_stays_free_even_on_an_old_t1_lane() {
        let mut old = Editor::from_document(&json!({
            "tracks": [{"id":"T1", "unrecognised": 9}, {"id":"T2"}],
            "clips": [{"id":"c1","trackId":"T1","kind":"text","start":0.0,"duration":1.0}]
        }))
        .unwrap();
        let doc = saved(&old);
        assert_eq!(doc["tracks"][0]["unrecognised"], 9);
        assert!(doc["tracks"][0].get("role").is_none());
        assert_eq!(old.project().active().clips.len(), 1);
        old.apply(Command::RemoveTrack {
            track_id: "T1".into(),
        })
        .unwrap();
        assert_eq!(old.project().active().tracks.len(), 1);
        assert!(old.project().active().clips.is_empty());
        old.apply(Command::AddTimeline).unwrap();
        assert_eq!(old.project().active().tracks.len(), 4);
        assert!(
            old.project()
                .active()
                .tracks
                .iter()
                .all(Track::is_removable)
        );

        let mut fresh = Editor::new();
        let extra = fresh
            .apply(Command::AddTrack { bottom: true })
            .unwrap()
            .created_id
            .unwrap();
        assert!(
            fresh
                .project()
                .active()
                .track(&extra)
                .unwrap()
                .is_removable()
        );
        fresh
            .apply(Command::RemoveTrack {
                track_id: extra.clone(),
            })
            .unwrap();
        assert!(fresh.project().active().track(&extra).is_none());
    }

    #[test]
    fn detached_streams_fill_dialogue_then_music_then_free_lanes() {
        let mut editor = Editor::new();
        let extra = editor
            .apply(Command::AddTrack { bottom: true })
            .unwrap()
            .created_id
            .unwrap();
        let project = editor.project_mut();
        project.media.push(MediaItem {
            id: "source".into(),
            has_audio: true,
            audio_tracks: serde_json::from_value(json!([
                {"index": 1}, {"index": 2}, {"index": 3}
            ]))
            .unwrap(),
            ..MediaItem::default()
        });
        let mut clip = Clip::blank("v", "T1", ClipKind::Video, "test", 0.0, 2.0);
        clip.media_id = "source".into();
        project.active_mut().clips.push(Arc::new(clip));
        editor
            .apply(Command::DetachAudio {
                clip_id: "v".into(),
            })
            .unwrap();
        let tracks: Vec<_> = editor
            .project()
            .active()
            .clips
            .iter()
            .filter(|clip| clip.kind == ClipKind::Audio)
            .map(|clip| clip.track_id.as_str())
            .collect();
        assert_eq!(tracks, ["T4", "T5", extra.as_str()]);
    }
}
