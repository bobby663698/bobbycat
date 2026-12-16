// SPDX-License-Identifier: AGPL-3.0-or-later

//! Timeline derivation keeps editorial state independent and media shared.

use std::collections::HashSet;
use std::sync::Arc;

use concat_project::bilingual::{TranslationStatus, pairs};
use concat_project::model::{
    Bookmark, Clip, ClipKind, ColorSpace, KeyEase, KeyProperty, MediaItem, MediaKind, Project,
    TextStyle, VideoSettings,
};
use concat_project::{Command, DocumentSettings, Editor, to_document};

fn settings() -> DocumentSettings {
    DocumentSettings {
        name: "Aspect variants".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    }
}

fn derive(id: &str, width: u32, height: u32, name: &str) -> Command {
    Command::DeriveTimeline {
        timeline_id: id.into(),
        width,
        height,
        name: name.into(),
    }
}

#[test]
fn derives_three_independent_canvases_with_shared_media_and_local_links() {
    let mut project = Project::with_video(VideoSettings {
        rate_num: 30_000,
        rate_den: 1001,
        color_space: ColorSpace::Hlg,
        canvas: [19, 33, 42, 255],
        ..Default::default()
    });
    project.media.push(MediaItem {
        id: "m1".into(),
        path: "test-video.mp4".into(),
        kind: MediaKind::Video,
        ..Default::default()
    });
    let original = project.active_mut();
    original.linkage = false;
    original.bookmarks.push(Bookmark {
        id: "bm5".into(),
        at: 2.0,
        label: "Beat".into(),
        ..Bookmark::default()
    });
    let mut video = Clip::blank(
        "c10",
        &original.tracks[0].id,
        ClipKind::Video,
        "Video",
        0.0,
        5.0,
    );
    video.media_id = "m1".into();
    video.muted = Some(true);
    video.set_key(KeyProperty::OffsetX, 0.5, 0.25, KeyEase::LINEAR);
    let mut audio = Clip::blank(
        "c11",
        &original.tracks[1].id,
        ClipKind::Audio,
        "Audio",
        0.0,
        5.0,
    );
    audio.media_id = "m1".into();
    audio.detached_from = Some(video.id.clone());
    original.clips.extend([Arc::new(video), Arc::new(audio)]);
    for (id, track, words, y) in [
        ("c12", 2, "新原文", 0.31),
        ("c13", 3, "Human translation", 0.39),
    ] {
        let mut clip = Clip::blank(
            id,
            &original.tracks[track].id,
            ClipKind::Text,
            words,
            1.0,
            2.0,
        );
        clip.offset_y = y;
        clip.text = Some(TextStyle {
            content: words.into(),
            ..Default::default()
        });
        original.clips.push(Arc::new(clip));
    }
    original.extra.insert(
        "bilingualSubtitlePairs".into(),
        serde_json::json!([
            {"sourceId":"c12", "translationId":"c13", "sourceText":"旧原文"}
        ]),
    );

    let mut editor = Editor::from_document(&to_document(&settings(), &project)).unwrap();
    let source = editor.project().active().clone();
    let mut ids = Vec::new();
    for (width, height, name) in [
        (1920, 1080, "Wide"),
        (1080, 1920, "Tall"),
        (1080, 1080, "Square"),
    ] {
        let outcome = editor
            .apply(derive(&source.id, width, height, name))
            .unwrap();
        let copy = editor.project().active();
        let id = outcome.created_id.unwrap();
        assert_eq!(copy.id, id);
        ids.push(id);
        assert_eq!(copy.name, name);
        assert_eq!(
            copy.video,
            VideoSettings {
                width,
                height,
                ..source.video
            }
        );
        assert_eq!(copy.linkage, source.linkage);
        assert_eq!(copy.bookmarks[0].at, source.bookmarks[0].at);
        assert_eq!(copy.bookmarks[0].label, source.bookmarks[0].label);
        assert_eq!(copy.clips[0].media_id, "m1");
        assert_eq!(copy.clips[0].keys, source.clips[0].keys);
        assert_eq!(
            copy.clips[1].detached_from.as_deref(),
            Some(copy.clips[0].id.as_str())
        );
        assert_eq!(copy.clips[1].media_id, "m1");
        assert_eq!(copy.clips[2].track_id, copy.tracks[2].id);
        assert_eq!(copy.clips[2].offset_y, source.clips[2].offset_y);
        assert_eq!(copy.clips[3].text, source.clips[3].text);
        let pair = pairs(copy).pop().unwrap();
        assert_eq!(pair.source_id, copy.clips[2].id);
        assert_eq!(pair.translation_id, copy.clips[3].id);
        assert_eq!(pair.status(copy), TranslationStatus::NeedsReview);
    }
    let mut used = HashSet::new();
    for timeline in &editor.project().timelines {
        assert!(used.insert(&timeline.id));
        assert!(timeline.tracks.iter().all(|item| used.insert(&item.id)));
        assert!(timeline.clips.iter().all(|item| used.insert(&item.id)));
        assert!(timeline.bookmarks.iter().all(|item| used.insert(&item.id)));
    }
    assert_eq!(editor.project().media.len(), 1);

    assert!(editor.undo());
    assert_eq!(editor.project().timelines.len(), 3);
    assert_eq!(editor.project().active_timeline_id, ids[1]);
    assert!(editor.redo());
    assert_eq!(editor.project().active_timeline_id, ids[2]);

    let square = editor.project().active();
    let subtitle = square.clips[2].id.clone();
    let video = square.clips[0].id.clone();
    editor
        .apply(Command::SetClipKey {
            clip_id: video,
            property: KeyProperty::OffsetX,
            at: 0.5,
            value: -0.35,
            ease: KeyEase::LINEAR,
        })
        .unwrap();
    editor
        .apply(Command::SetClipTransform {
            clip_id: subtitle,
            scale: None,
            offset_x: None,
            offset_y: Some(0.18),
            rotation: None,
            stretch_x: None,
            stretch_y: None,
        })
        .unwrap();
    let square = editor.project().active();
    assert_ne!(square.clips[0].keys, source.clips[0].keys);
    assert_eq!(square.clips[2].offset_y, 0.18);
    assert_eq!(*editor.project().timelines[0], source);
    assert_eq!(
        editor.project().timelines[2].clips[2].offset_y,
        source.clips[2].offset_y
    );

    let saved = editor.to_document(&settings());
    let reopened = Editor::from_document(&saved).unwrap();
    assert_eq!(reopened.project(), editor.project());
}

#[test]
fn invalid_derivation_leaves_the_project_and_history_unmodified() {
    let mut editor = Editor::new();
    let before = editor.project().clone();
    for command in [
        derive("missing", 1080, 1920, "Tall"),
        derive("TL1", 0, 1920, "Tall"),
        derive("TL1", 1920, u32::MAX, "Tall"),
        derive("TL1", 1080, 1080, " "),
    ] {
        assert!(!editor.apply(command).unwrap().applied);
        assert_eq!(*editor.project(), before);
        assert!(!editor.undo());
    }
}

#[test]
fn adding_and_renaming_bookmarks_after_reopening_a_variant_uses_distinct_ids() {
    let mut editor = Editor::new();
    let original = editor
        .apply(Command::AddBookmark {
            at: 1.0,
            label: "Original".into(),
        })
        .unwrap()
        .created_id
        .unwrap();
    let portrait = editor
        .apply(derive("TL1", 1080, 1920, "Portrait"))
        .unwrap()
        .created_id
        .unwrap();
    let copied = editor.project().active().bookmarks[0].id.clone();
    assert_ne!(original, copied);

    let mut reopened = Editor::from_document(&editor.to_document(&settings())).unwrap();
    assert_eq!(reopened.project().active_timeline_id, portrait);
    assert_eq!(
        reopened.project().active().variant_of.as_deref(),
        Some("TL1")
    );
    let added = reopened
        .apply(Command::AddBookmark {
            at: 2.0,
            label: "New".into(),
        })
        .unwrap()
        .created_id
        .unwrap();
    assert_ne!(added, copied);
    assert_ne!(added, original);
    reopened
        .apply(Command::RenameBookmark {
            bookmark_id: added,
            label: "New label".into(),
        })
        .unwrap();
    let bookmarks = &reopened.project().active().bookmarks;
    assert_eq!(bookmarks[0].label, "Original");
    assert_eq!(bookmarks[1].label, "New label");
}
