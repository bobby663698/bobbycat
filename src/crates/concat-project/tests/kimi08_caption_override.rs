// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::commands::{CAPTION_STYLE_OVERRIDE_KEY, ClipPatch};
use concat_project::model::{Clip, ClipKind, Project, TextStyle};
use concat_project::{Command, DocumentSettings, Editor, to_document};
use std::sync::Arc;

#[test]
fn explicit_caption_override_round_trips_and_is_undoable() {
    let mut project = Project::new();
    let track = project.active().tracks[0].id.clone();
    let mut caption = Clip::blank("c20", &track, ClipKind::Text, "原文", 2.0, 1.0);
    caption.text = Some(TextStyle {
        content: "原文".into(),
        ..Default::default()
    });
    project.active_mut().clips.push(Arc::new(caption));
    let settings = DocumentSettings {
        name: "Subtitle style override".into(),
        width: 640,
        height: 360,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let mut editor = Editor::from_document(&to_document(&settings, &project)).unwrap();
    let before = editor.project().clone();
    assert!(
        before
            .active()
            .clip("c20")
            .unwrap()
            .extra
            .get(CAPTION_STYLE_OVERRIDE_KEY)
            .is_none()
    );

    for value in [true, false] {
        editor
            .apply(Command::UpdateClip {
                clip_id: "c20".into(),
                patch: ClipPatch {
                    caption_style_override: Some(value),
                    ..Default::default()
                },
            })
            .unwrap();
        let saved = to_document(&settings, editor.project());
        let reopened = Editor::from_document(&saved).unwrap();
        let clip = reopened.project().active().clip("c20").unwrap();
        assert_eq!(
            clip.extra[CAPTION_STYLE_OVERRIDE_KEY].as_bool(),
            Some(value)
        );
        let mut unchanged = clip.clone();
        unchanged.extra.remove(CAPTION_STYLE_OVERRIDE_KEY);
        assert_eq!(&unchanged, before.active().clip("c20").unwrap());
    }
    editor.undo();
    assert_eq!(
        editor.project().active().clip("c20").unwrap().extra[CAPTION_STYLE_OVERRIDE_KEY].as_bool(),
        Some(true)
    );
    editor.undo();
    assert_eq!(editor.project(), &before);
}
