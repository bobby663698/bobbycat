// SPDX-License-Identifier: AGPL-3.0-or-later

//! Caption content, styled character ranges, and project history.

use concat_project::commands::ClipPatch;
use concat_project::model::{Clip, ClipKind, Project, RunStyle, TextRun, TextStyle};
use concat_project::{Command, DocumentSettings, Editor, to_document};
use std::sync::Arc;

#[test]
fn editing_caption_words_preserves_timing_and_round_trips_as_one_undo_step() {
    let mut project = Project::new();
    let track = project.active().tracks[0].id.clone();
    let mut caption = Clip::blank("c20", &track, ClipKind::Text, "甲乙 丙", 2.0, 1.0);
    caption.text = Some(TextStyle {
        content: "甲乙 丙".into(),
        stroke_width: 0.002,
        runs: vec![TextRun {
            start: 3,
            end: 4,
            style: RunStyle {
                color: Some("#ffc400".into()),
                ..Default::default()
            },
        }],
        ..Default::default()
    });
    project.active_mut().clips.push(Arc::new(caption));
    let settings = DocumentSettings {
        name: "Caption edit".into(),
        width: 640,
        height: 360,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let before = to_document(&settings, &project);
    let mut editor = Editor::from_document(&before).unwrap();

    let mut expected = editor.project().clone();
    let target = expected
        .active_mut()
        .clips_where(|clip| clip.id == "c20")
        .next()
        .unwrap();
    let style = target.text.as_mut().unwrap();
    style.content = "甲新乙 丙".into();
    style.runs[0].start = 4;
    style.runs[0].end = 5;
    target.name = "甲新乙 丙".into();

    let mut style = editor
        .project()
        .active()
        .clip("c20")
        .unwrap()
        .text
        .clone()
        .unwrap();
    style.set_content("甲新乙 丙".into(), Some(2));
    editor
        .apply(Command::UpdateClip {
            clip_id: "c20".into(),
            patch: ClipPatch {
                text: Some(Some(style)),
                ..Default::default()
            },
        })
        .unwrap();

    let edited = editor.to_document(&settings);
    assert_eq!(edited, to_document(&settings, &expected));
    let parsed = edited.to_string().parse().unwrap();
    let reopened = Editor::from_document(&parsed).unwrap();
    assert_eq!(reopened.to_document(&settings), edited);
    assert!(editor.undo());
    assert_eq!(editor.to_document(&settings), before);
    assert!(!editor.undo());
}

fn sentence_project() -> Project {
    use concat_project::model::{Bookmark, MediaItem, MediaKind, Track};

    let mut project = Project::new();
    project.media.push(MediaItem {
        id: "m10".into(),
        path: "footage.mp4".into(),
        name: "Footage".into(),
        kind: MediaKind::Video,
        duration: Some(30.0),
        ..Default::default()
    });
    let timeline = project.active_mut();
    timeline.linkage = true;
    let main = timeline.tracks.last().unwrap().id.clone();
    let mut source = Clip::blank("c10", main, ClipKind::Video, "Footage", 0.0, 12.0);
    source.media_id = "m10".into();
    source.source_start = 10.0;
    source.speed = 1.5;
    timeline.clips.push(Arc::new(source));
    for (track, id, start, duration, content) in [
        ("caption", "c11", 2.0, 1.0, "First selected"),
        ("caption", "c12", 4.0, 1.0, "人工修订，保留"),
        ("caption", "c13", 7.0, 1.0, "Second selected"),
        ("caption", "c14", 9.0, 1.0, "Last sentence"),
        ("title", "c15", 0.2, 0.5, "Title"),
    ] {
        if timeline.track(track).is_none() {
            timeline.tracks.insert(
                0,
                Track {
                    id: track.into(),
                    ..Default::default()
                },
            );
        }
        let mut clip = Clip::blank(id, track, ClipKind::Text, content, start, duration);
        clip.text = Some(TextStyle {
            content: content.into(),
            ..Default::default()
        });
        timeline.clips.push(Arc::new(clip));
    }
    timeline.bookmarks.push(Bookmark {
        id: "bm1".into(),
        at: 9.0,
        label: "After cuts".into(),
        ..Bookmark::default()
    });
    project
}

fn sentence_settings() -> DocumentSettings {
    DocumentSettings {
        name: "Sentence cuts".into(),
        width: 640,
        height: 360,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    }
}

#[test]
fn disjoint_caption_cuts_share_preview_and_apply_without_touching_history() {
    let settings = sentence_settings();
    let before = to_document(&settings, &sentence_project());
    let mut editor = Editor::from_document(&before).unwrap();
    let (command, preview) = editor
        .preview_caption_removal(
            "c10".into(),
            "caption".into(),
            vec!["c13".into(), "c11".into()],
        )
        .unwrap();
    assert_eq!(editor.to_document(&settings), before);
    assert!(!editor.undo());
    let timeline = preview.active();
    assert!(timeline.clip("c11").is_none() && timeline.clip("c13").is_none());
    let kept = timeline.clip("c12").unwrap();
    assert_eq!((kept.start, kept.duration), (3.0, 1.0));
    assert_eq!(kept.text.as_ref().unwrap().content, "人工修订，保留");
    assert_eq!(timeline.clip("c14").unwrap().start, 7.0);
    assert_eq!(timeline.clip("c15").unwrap().start, 0.2);
    assert_eq!(timeline.bookmarks[0].at, 7.0);
    let source: Vec<_> = timeline
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video)
        .map(|c| (c.start, c.duration, c.source_start))
        .collect();
    assert_eq!(
        source,
        [(0.0, 2.0, 10.0), (2.0, 4.0, 14.5), (6.0, 4.0, 22.0)]
    );
    editor.apply(command).unwrap();
    assert_eq!(
        editor.to_document(&settings),
        to_document(&settings, &preview)
    );
    assert!(editor.undo());
    assert_eq!(editor.to_document(&settings), before);
    assert!(!editor.undo());
}

#[test]
fn adjacent_sentences_preview_one_cut_and_undo_together() {
    let settings = sentence_settings();
    let mut project = sentence_project();
    project.active_mut().clip_mut("c12").unwrap().start = 3.0;
    let before = to_document(&settings, &project);
    let mut editor = Editor::from_document(&before).unwrap();
    let (command, preview) = editor
        .preview_caption_removal(
            "c10".into(),
            "caption".into(),
            vec!["c12".into(), "c11".into()],
        )
        .unwrap();
    assert_eq!(editor.to_document(&settings), before);
    let timeline = preview.active();
    assert!(timeline.clip("c11").is_none() && timeline.clip("c12").is_none());
    assert_eq!(timeline.clip("c13").unwrap().start, 5.0);
    let pieces: Vec<_> = timeline
        .clips
        .iter()
        .filter(|clip| clip.kind == ClipKind::Video)
        .map(|clip| (clip.start, clip.duration, clip.source_start))
        .collect();
    assert_eq!(pieces, [(0.0, 2.0, 10.0), (2.0, 8.0, 16.0)]);
    editor.apply(command).unwrap();
    assert_eq!(editor.to_document(&settings), to_document(&settings, &preview));
    assert!(editor.undo());
    assert_eq!(editor.to_document(&settings), before);
    assert!(!editor.undo());
}

#[test]
fn unsafe_caption_plans_are_refused_without_removing_selected_sentences() {
    use concat_project::CommandError;
    use concat_project::model::{ClipKey, KeyProperty};

    let settings = sentence_settings();
    let cases = [
        ("linked-off", CommandError::InvalidCaptionRemoval),
        ("cross-track", CommandError::InvalidCaptionRemoval),
        ("at-source-end", CommandError::InvalidPauseSpans),
        ("another-source", CommandError::InvalidCaptionRemoval),
        ("selected-keyframes", CommandError::InvalidCaptionRemoval),
        (
            "protected-keyframes",
            CommandError::PauseWouldTrimKeyframedSubtitle,
        ),
        ("protected-entire", CommandError::PauseWouldRemoveSubtitle),
    ];
    for (case, expected) in cases {
        let mut project = sentence_project();
        let timeline = project.active_mut();
        let mut ids = vec!["c11".to_owned(), "c13".to_owned()];
        let key = || ClipKey {
            property: KeyProperty::Opacity,
            at: 0.5,
            value: 0.8,
            ease: Default::default(),
            curve: Default::default(),
        };
        match case {
            "linked-off" => timeline.linkage = false,
            "cross-track" => ids.push("c15".to_owned()),
            "at-source-end" => {
                timeline
                    .clips_where(|c| c.id == "c13")
                    .next()
                    .unwrap()
                    .start = 11.0
            }
            "another-source" => {
                let track = timeline.clip("c10").unwrap().track_id.clone();
                let mut other =
                    Clip::blank("c16", track, ClipKind::Video, "Other footage", 7.5, 1.0);
                other.media_id = "m10".into();
                timeline.clips.push(Arc::new(other));
            }
            "selected-keyframes" => timeline
                .clips_where(|c| c.id == "c13")
                .next()
                .unwrap()
                .keys
                .push(key()),
            "protected-keyframes" | "protected-entire" => {
                let mut text = Clip::blank(
                    "c16",
                    "caption",
                    ClipKind::Text,
                    "Protected",
                    7.25,
                    if case == "protected-entire" { 0.5 } else { 1.0 },
                );
                text.text = Some(TextStyle {
                    content: "Protected".into(),
                    ..Default::default()
                });
                if case == "protected-keyframes" {
                    text.keys.push(key());
                }
                timeline.clips.push(Arc::new(text));
            }
            _ => unreachable!(),
        }
        let before = to_document(&settings, &project);
        let mut editor = Editor::from_document(&before).unwrap();
        let preview = editor.preview_caption_removal("c10".into(), "caption".into(), ids.clone());
        assert_eq!(preview.err(), Some(expected.clone()), "{case}");
        let command = Command::RemoveCaptionSentences {
            source_clip_id: "c10".into(),
            caption_track_id: "caption".into(),
            caption_ids: ids,
        };
        assert_eq!(editor.apply(command).unwrap_err(), expected, "{case}");
        assert_eq!(editor.to_document(&settings), before, "{case}");
        assert!(!editor.undo(), "{case}");
    }
}
