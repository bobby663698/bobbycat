// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Reusable designs remain editable and undoable after adoption.

use concat_project::commands::{ClipPatch, DesignClip};
use concat_project::model::{Clip, ClipKind, TextStyle};
use concat_project::{Command, DocumentSettings, Editor};

#[test]
fn an_adopted_design_preserves_other_clips_and_undoes_as_one_edit() {
    let mut editor = Editor::new();
    let existing = editor
        .apply(Command::AddTextClip {
            track_id: Some("T1".into()),
            above: false,
            start: 1.0,
            style: Some(TextStyle {
                content: "Original words".into(),
                ..TextStyle::default()
            }),
            duration: Some(3.0),
            offset_y: None,
        })
        .unwrap()
        .created_id
        .unwrap();
    let original = editor.project().clone();
    let mut title = Clip::blank("c1", "T1", ClipKind::Text, "Saved title", 0.5, 3.0);
    title.text = Some(TextStyle {
        content: "Saved title".into(),
        ..TextStyle::default()
    });
    let design = Command::Batch {
        commands: vec![
            Command::InsertDesignClips {
                clips: vec![DesignClip {
                    role: None,
                    clip: title,
                    layer: 1,
                    media: None,
                    background: None,
                }],
                start: 2.0,
            },
            Command::UpdateClip {
                clip_id: existing.clone(),
                patch: ClipPatch {
                    opacity: Some(0.8),
                    ..ClipPatch::default()
                },
            },
        ],
    };
    let inserted_id = editor.apply(design).unwrap().created_id.unwrap();
    let inserted = editor.project().active().clip(&inserted_id).unwrap();
    assert_ne!(inserted_id, existing);
    assert_ne!(inserted.track_id, "T1");
    assert_eq!(inserted.start, 2.5);
    assert_eq!(inserted.text.as_ref().unwrap().content, "Saved title");
    assert_eq!(
        editor.project().active().clip(&existing).unwrap().opacity,
        0.8
    );
    let settings = DocumentSettings {
        name: "Destination".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let reopened = Editor::from_document(&editor.to_document(&settings)).unwrap();
    assert_eq!(
        reopened.project().active().clip(&inserted_id),
        Some(inserted)
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
}
