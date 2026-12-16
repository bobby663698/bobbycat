//! Atomic removal of accepted pause spans using the normal ripple edit.

use super::{Command, CommandError, IdMint, Outcome, apply};
use crate::model::{ClipKind, Project};

pub(super) fn remove_caption_sentences(
    project: &mut Project,
    mint: &mut IdMint,
    source_clip_id: String,
    caption_track_id: &str,
    caption_ids: Vec<String>,
) -> Result<Outcome, CommandError> {
    use crate::model::Clip;

    let has_keys = |clip: &Clip| {
        !clip.keys.is_empty()
            || clip
                .filters
                .iter()
                .chain(&clip.video_effects)
                .any(|effect| !effect.keys.is_empty())
            || clip.masks.iter().any(|mask| !mask.keys.is_empty())
    };
    let invalid = || CommandError::InvalidCaptionRemoval;
    let timeline = project.active();
    let source = timeline.clip(&source_clip_id).ok_or_else(invalid)?;
    if !timeline.linkage
        || source.kind != ClipKind::Video
        || timeline.background_lane() != Some(source.track_id.as_str())
        || source.track_id == caption_track_id
        || timeline.track(caption_track_id).is_none()
        || source.speed_curve.is_some()
        || !source.speed.is_finite()
        || source.speed <= 0.0
        || has_keys(source)
        || caption_ids.is_empty()
    {
        return Err(invalid());
    }
    let mut selected = std::collections::HashSet::new();
    let mut spans = Vec::with_capacity(caption_ids.len());
    for id in &caption_ids {
        let caption = timeline.clip(id).ok_or_else(invalid)?;
        if !selected.insert(id.as_str())
            || caption.kind != ClipKind::Text
            || caption.text.is_none()
            || caption.track_id != caption_track_id
            || has_keys(caption)
        {
            return Err(invalid());
        }
        spans.push((caption.start, caption.start + caption.duration));
    }
    let overlaps = |clip: &Clip| {
        spans
            .iter()
            .any(|&(start, end)| clip.start < end && start < clip.start + clip.duration)
    };
    if timeline
        .clips
        .iter()
        .any(|clip| clip.id != source_clip_id && clip.track_id == source.track_id && overlaps(clip))
    {
        return Err(invalid());
    }
    if timeline.clips.iter().any(|clip| {
        clip.kind == ClipKind::Text
            && !selected.contains(clip.id.as_str())
            && has_keys(clip)
            && overlaps(clip)
    }) {
        return Err(CommandError::PauseWouldTrimKeyframedSubtitle);
    }

    // Sentences split from a single recognition segment share a boundary.
    // Cut their union once instead of attempting a zero-length split. Keep
    // the strict safety checks for overlaps, unselected words and clip ends.
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    spans.dedup_by(|later, earlier| {
        if (later.0 - earlier.1).abs() <= 1e-6 {
            earlier.1 = later.1;
            true
        } else {
            false
        }
    });
    apply(
        project,
        mint,
        Command::Batch {
            commands: vec![
                Command::RemoveClips {
                    clip_ids: caption_ids,
                    ripple: false,
                },
                Command::RemovePauses {
                    clip_id: source_clip_id,
                    spans,
                },
            ],
        },
    )
}

pub(super) fn remove_pauses(
    project: &mut Project,
    mint: &mut IdMint,
    clip_id: String,
    mut spans: Vec<(f64, f64)>,
) -> Result<Outcome, CommandError> {
    if spans.is_empty() {
        return Ok(Outcome::default());
    }
    let timeline = project.active();
    let clip = timeline
        .clip(&clip_id)
        .ok_or(CommandError::InvalidPauseSpans)?;
    if clip.detached_from.is_some()
        || timeline
            .clips
            .iter()
            .any(|other| other.detached_from.as_deref() == Some(&clip_id))
    {
        return Err(CommandError::InvalidPauseSpans);
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut previous = clip.start;
    for &(start, end) in &spans {
        if start <= previous || end <= start || end >= clip.start + clip.duration {
            return Err(CommandError::InvalidPauseSpans);
        }
        previous = end;
    }

    let mut subtitles = std::collections::HashMap::new();
    let linked_main =
        timeline.linkage && timeline.background_lane() == Some(clip.track_id.as_str());
    if linked_main {
        for text in timeline
            .clips
            .iter()
            .filter(|text| text.kind == ClipKind::Text && text.track_id != clip.track_id)
        {
            let start = text.start - super::clips::removed_before(&spans, text.start);
            let end = text.start + text.duration;
            let end = end - super::clips::removed_before(&spans, end);
            if end - start <= 1e-6 {
                return Err(CommandError::PauseWouldRemoveSubtitle);
            }
            if spans.iter().any(|&(cut_start, cut_end)| {
                text.start < cut_end && cut_start < text.start + text.duration
            }) {
                if !text.keys.is_empty() {
                    return Err(CommandError::PauseWouldTrimKeyframedSubtitle);
                }
                subtitles.insert(text.id.clone(), (start, end - start));
            }
        }
    }

    let mut staged = project.clone();
    let mut staged_mint = mint.clone();
    let mut tail = clip_id;
    let mut removed = Vec::with_capacity(spans.len());
    for &(start, end) in &spans {
        let middle = apply(
            &mut staged,
            &mut staged_mint,
            Command::SplitClips {
                clip_ids: vec![tail],
                time: start,
            },
        )?
        .created_id
        .ok_or(CommandError::InvalidPauseSpans)?;
        tail = apply(
            &mut staged,
            &mut staged_mint,
            Command::SplitClips {
                clip_ids: vec![middle.clone()],
                time: end,
            },
        )?
        .created_id
        .ok_or(CommandError::InvalidPauseSpans)?;
        removed.push(middle);
    }
    let outcome = apply(
        &mut staged,
        &mut staged_mint,
        Command::RemoveClips {
            clip_ids: removed,
            ripple: true,
        },
    )?;
    let timeline = staged.active_mut();
    for clip in timeline.clips_where(|clip| subtitles.contains_key(&clip.id)) {
        (clip.start, clip.duration) = subtitles[&clip.id];
    }
    if linked_main {
        for bookmark in &mut timeline.bookmarks {
            bookmark.at -= super::clips::removed_before(&spans, bookmark.at);
        }
    }
    *project = staged;
    *mint = staged_mint;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Bookmark, Clip};
    use crate::{DocumentSettings, Editor, to_document};
    use std::sync::Arc;

    #[test]
    fn refuses_destructive_subtitle_edits_without_applying_any_pause() {
        use crate::model::{ClipKey, KeyProperty};

        let cases = [
            (
                "fully covered subtitle",
                7.25,
                0.5,
                vec![],
                CommandError::PauseWouldRemoveSubtitle,
            ),
            (
                "animated subtitle crossing the cut",
                6.5,
                2.0,
                vec![ClipKey {
                    property: KeyProperty::Opacity,
                    at: 0.5,
                    value: 0.75,
                    ease: Default::default(),
                    curve: Default::default(),
                }],
                CommandError::PauseWouldTrimKeyframedSubtitle,
            ),
        ];
        let settings = DocumentSettings {
            name: "Pause rejection".into(),
            width: 640,
            height: 360,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };

        for (case, start, duration, keys, expected) in cases {
            let mut editor = Editor::new();
            let timeline = editor.project_mut().active_mut();
            timeline.linkage = true;
            timeline.clips.push(Arc::new(Clip {
                id: "c11".into(),
                track_id: timeline.tracks[0].id.clone(),
                kind: ClipKind::Text,
                start,
                duration,
                keys,
                ..Clip::default()
            }));
            timeline.clips.push(Arc::new(Clip {
                id: "c12".into(),
                track_id: timeline.tracks[3].id.clone(),
                kind: ClipKind::Video,
                start: 2.0,
                duration: 10.0,
                source_start: 4.0,
                ..Clip::default()
            }));
            timeline.bookmarks.push(Bookmark {
                id: "bm1".into(),
                at: 10.0,
                label: "After both pauses".into(),
                ..Bookmark::default()
            });

            let before = to_document(&settings, editor.project());
            let result = editor.apply(Command::RemovePauses {
                clip_id: "c12".into(),
                spans: vec![(3.0, 4.0), (7.0, 8.0)],
            });
            assert_eq!(result.unwrap_err(), expected, "{case}");
            assert_eq!(to_document(&settings, editor.project()), before, "{case}");
            assert!(!editor.undo(), "{case} added an undo entry");
        }
    }

    #[test]
    fn multiple_pauses_ripple_and_undo_together() {
        let mut editor = Editor::new();
        let project = editor.project_mut();
        let track = project.active().tracks[3].id.clone();
        let subtitle_track = project.active().tracks[0].id.clone();
        project.active_mut().linkage = true;
        project.active_mut().clips.push(Arc::new(Clip {
            id: "c11".into(),
            track_id: subtitle_track,
            kind: ClipKind::Text,
            start: 3.0,
            duration: 4.0,
            ..Clip::default()
        }));
        project.active_mut().clips.push(Arc::new(Clip {
            id: "c12".into(),
            track_id: track,
            kind: ClipKind::Video,
            start: 2.0,
            duration: 10.0,
            source_start: 4.0,
            ..Clip::default()
        }));
        project.active_mut().bookmarks = [3.0, 4.5, 7.0, 10.0]
            .into_iter()
            .enumerate()
            .map(|(index, at)| Bookmark {
                id: format!("bm{index}"),
                at,
                label: format!("Mark {index}"),
                ..Bookmark::default()
            })
            .collect();
        let settings = DocumentSettings {
            name: "Pause test".into(),
            width: 640,
            height: 360,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };

        let original = to_document(&settings, editor.project());
        assert!(
            editor
                .apply(Command::RemovePauses {
                    clip_id: "c12".into(),
                    spans: vec![(4.0, 6.0), (5.0, 7.0)],
                })
                .is_err()
        );
        assert_eq!(to_document(&settings, editor.project()), original);
        editor
            .apply(Command::RemovePauses {
                clip_id: "c12".into(),
                spans: vec![(8.0, 9.0), (4.0, 5.0)],
            })
            .unwrap();
        let clips = &editor.project().active().clips;
        assert_eq!(
            clips
                .iter()
                .filter(|c| c.kind == ClipKind::Video)
                .map(|c| (c.start, c.duration, c.source_start))
                .collect::<Vec<_>>(),
            vec![(2.0, 2.0, 4.0), (4.0, 3.0, 7.0), (7.0, 3.0, 11.0)]
        );
        assert_eq!(
            editor
                .project()
                .active()
                .bookmarks
                .iter()
                .map(|mark| mark.at)
                .collect::<Vec<_>>(),
            vec![3.0, 4.0, 6.0, 8.0]
        );
        let subtitle = editor.project().active().clip("c11").unwrap();
        assert_eq!((subtitle.start, subtitle.duration), (3.0, 3.0));
        assert!(editor.undo());
        assert_eq!(to_document(&settings, editor.project()), original);

        editor.project_mut().active_mut().linkage = false;
        let bookmarks = editor.project().active().bookmarks.clone();
        editor
            .apply(Command::RemovePauses {
                clip_id: "c12".into(),
                spans: vec![(4.0, 5.0)],
            })
            .unwrap();
        assert_eq!(editor.project().active().bookmarks, bookmarks);
        assert_eq!(editor.project().active().clip("c11").unwrap().duration, 4.0);
    }
}
