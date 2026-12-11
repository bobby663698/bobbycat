// SPDX-License-Identifier: AGPL-3.0-or-later

//! Clip groups persist without changing ungrouped edits.

use std::sync::Arc;

use concat_project::commands::{clip_group, linked_clip_ids};
use concat_project::model::{Clip, ClipKind, MediaItem, MediaKind, Project};
use concat_project::{Command, DocumentSettings, Editor, to_document};

#[test]
fn a_clip_group_expands_the_cut_and_each_operation_undoes_once() {
    let mut project = Project::new();
    project.media.push(MediaItem {
        id: "m20".into(),
        path: "group-video.mp4".into(),
        kind: MediaKind::Video,
        ..Default::default()
    });
    let timeline = project.active_mut();
    let picture = timeline.tracks[3].id.clone();
    let words = timeline.tracks[0].id.clone();
    timeline.clips.extend([
        Arc::new(Clip {
            id: "c20".into(),
            kind: ClipKind::Video,
            media_id: "m20".into(),
            track_id: picture,
            duration: 3.0,
            ..Clip::default()
        }),
        Arc::new(Clip {
            id: "c21".into(),
            kind: ClipKind::Text,
            track_id: words.clone(),
            duration: 2.0,
            ..Clip::default()
        }),
        Arc::new(Clip {
            id: "c22".into(),
            kind: ClipKind::Text,
            track_id: words,
            start: 4.0,
            duration: 1.0,
            ..Clip::default()
        }),
    ]);
    let settings = DocumentSettings {
        name: "Clip groups".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let mut editor = Editor::from_document(&to_document(&settings, &project)).unwrap();
    let original = editor.project().clone();
    assert!(
        original.active().clip("c20").is_some(),
        "video survives reopening"
    );
    editor
        .apply(Command::SetClipGroup {
            clip_ids: vec!["c20".into(), "c21".into()],
            grouped: true,
        })
        .unwrap();
    let grouped = editor.project().clone();
    let timeline = grouped.active();
    let clip_ids = linked_clip_ids(timeline, &["c21".into()]);
    assert_eq!(clip_ids, ["c20", "c21"]);
    assert!(clip_group(timeline.clip("c22").unwrap()).is_none());
    let copy_settings = |editor: &mut Editor, from: &str, to: &str| {
        let mut like = editor.project().active().clip(from).unwrap().clone();
        like.volume = 0.5;
        editor
            .apply(Command::MatchClip {
                clip_id: to.into(),
                like: Box::new(like),
            })
            .unwrap();
    };
    copy_settings(&mut editor, "c21", "c22");
    assert!(clip_group(editor.project().active().clip("c22").unwrap()).is_none());
    assert!(editor.undo());
    copy_settings(&mut editor, "c22", "c21");
    assert_eq!(
        linked_clip_ids(editor.project().active(), &["c21".into()]),
        ["c20", "c21"]
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &grouped);
    editor
        .apply(Command::SplitClips {
            clip_ids,
            time: 1.0,
        })
        .unwrap();
    assert_eq!(editor.project().active().clips.len(), 5);
    assert!(editor.undo());
    assert_eq!(editor.project(), &grouped);

    editor
        .apply(Command::SetClipGroup {
            clip_ids: vec!["c21".into()],
            grouped: false,
        })
        .unwrap();
    assert_eq!(editor.project(), &original);
    assert!(editor.undo());
    assert_eq!(editor.project(), &grouped);
}
