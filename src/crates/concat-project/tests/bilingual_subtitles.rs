// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Bilingual subtitle editing, persistence and export regressions.

use concat_project::bilingual::{TranslationStatus, export_track_srt, pairs};
use concat_project::commands::ClipPatch;
use concat_project::model::TextStyle;
use concat_project::{Command, DocumentSettings, Editor, srt};

fn add_subtitle(editor: &mut Editor, content: &str) -> (String, String) {
    let id = editor
        .apply(Command::AddTextClip {
            track_id: None,
            above: true,
            start: 1.0,
            duration: Some(2.0),
            offset_y: None,
            style: Some(TextStyle {
                content: content.into(),
                ..TextStyle::default()
            }),
        })
        .unwrap()
        .created_id
        .unwrap();
    let track = editor
        .project()
        .active()
        .clip(&id)
        .unwrap()
        .track_id
        .clone();
    (id, track)
}

fn change_words(editor: &mut Editor, clip_id: &str, content: &str) {
    let mut style = editor
        .project()
        .active()
        .clip(clip_id)
        .unwrap()
        .text
        .clone()
        .unwrap();
    style.content = content.into();
    editor
        .apply(Command::UpdateClip {
            clip_id: clip_id.into(),
            patch: ClipPatch {
                text: Some(Some(style)),
                ..ClipPatch::default()
            },
        })
        .unwrap();
}

fn pair(source_id: &str, translation_id: &str) -> Command {
    Command::ConfirmSubtitlePair {
        source_id: source_id.into(),
        translation_id: translation_id.into(),
    }
}

fn status(editor: &Editor) -> TranslationStatus {
    let timeline = editor.project().active();
    pairs(timeline)[0].status(timeline)
}

#[test]
fn bilingual_edit_confirmation_and_link_are_undoable() {
    let mut editor = Editor::new();
    let (source, _) = add_subtitle(&mut editor, "初稿");
    let (translation, _) = add_subtitle(&mut editor, "Draft");
    assert!(editor.apply(pair(&source, &translation)).unwrap().applied);
    assert!(!editor.apply(pair(&source, &translation)).unwrap().applied);
    assert_eq!(status(&editor), TranslationStatus::Current);

    change_words(&mut editor, &source, "修订");
    assert_eq!(status(&editor), TranslationStatus::NeedsReview);
    change_words(&mut editor, &translation, "Human edit");
    assert_eq!(status(&editor), TranslationStatus::NeedsReview);
    assert!(editor.apply(pair(&source, &translation)).unwrap().applied);
    assert_eq!(status(&editor), TranslationStatus::Current);
    assert!(editor.undo());
    assert_eq!(status(&editor), TranslationStatus::NeedsReview);
    assert_eq!(
        editor
            .project()
            .active()
            .clip(&translation)
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .content,
        "Human edit"
    );
    assert!(editor.undo());
    assert!(editor.undo());
    assert_eq!(status(&editor), TranslationStatus::Current);
    assert!(editor.undo());
    assert!(pairs(editor.project().active()).is_empty());
}

#[test]
fn bilingual_links_and_separate_srt_tracks_survive_reopening() {
    let mut editor = Editor::new();
    let (source, source_track) = add_subtitle(&mut editor, "原文");
    let (translation, translation_track) = add_subtitle(&mut editor, "Manual translation");
    assert_ne!(source_track, translation_track);
    editor.apply(pair(&source, &translation)).unwrap();
    change_words(&mut editor, &source, "更新后的原文");
    let document = editor.to_document(&DocumentSettings {
        name: "Bilingual QA".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    });
    let text = serde_json::to_string(&document).unwrap();
    let reopened = Editor::from_document(&serde_json::from_str(&text).unwrap()).unwrap();
    let timeline = reopened.project().active();
    let links = pairs(timeline);
    assert_eq!(
        (&links[0].source_id, &links[0].translation_id),
        (&source, &translation)
    );
    assert_eq!(links[0].status(timeline), TranslationStatus::NeedsReview);
    for (track, words) in [
        (source_track, "更新后的原文"),
        (translation_track, "Manual translation"),
    ] {
        let cues = srt::parse(&export_track_srt(timeline, &track).unwrap()).unwrap();
        assert_eq!(
            cues,
            [srt::Cue {
                start: 1.0,
                end: 3.0,
                text: words.into()
            }]
        );
    }
    assert!(export_track_srt(timeline, "missing-track").is_none());
}

#[test]
fn legacy_projects_have_no_links_and_invalid_links_do_not_change_them() {
    let json = serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap();
    let mut editor = Editor::from_document(&json).unwrap();
    assert!(pairs(editor.project().active()).is_empty());
    assert!(editor.apply(pair("c1", "missing")).is_err());
    assert!(!editor.undo());
    assert!(pairs(editor.project().active()).is_empty());
}

#[test]
fn replacing_a_deleted_translation_is_undoable() {
    let mut editor = Editor::new();
    let (source, _) = add_subtitle(&mut editor, "原文");
    let (translation, _) = add_subtitle(&mut editor, "First translation");
    editor.apply(pair(&source, &translation)).unwrap();
    let (replacement, _) = add_subtitle(&mut editor, "Replacement");
    assert!(editor.apply(pair(&source, &replacement)).is_err());
    editor
        .apply(Command::RemoveClips {
            clip_ids: vec![translation.clone()],
            ripple: false,
        })
        .unwrap();
    assert_eq!(status(&editor), TranslationStatus::Unavailable);
    editor.apply(pair(&source, &replacement)).unwrap();
    assert_eq!(
        pairs(editor.project().active())[0].translation_id,
        replacement
    );
    assert!(editor.undo());
    assert_eq!(
        pairs(editor.project().active())[0].translation_id,
        translation
    );
    assert_eq!(status(&editor), TranslationStatus::Unavailable);
}
