// SPDX-License-Identifier: AGPL-3.0-or-later
//! The saved source and what preview and automation see are deliberately distinct.

use concat_host::{Session, projects};
use concat_project::{Command, model::TextStyle};
use serde_json::json;

fn project() -> (tempfile::TempDir, projects::ProjectInfo, Session) {
    let dir = tempfile::tempdir().unwrap();
    let info = projects::create(
        dir.path().to_str().unwrap(),
        "手改",
        960,
        540,
        24,
        1,
        [0, 0, 0, 255],
    )
    .unwrap();
    let mut session = Session::open_info(&info).unwrap();
    session
        .apply(Command::AddTextClip {
            track_id: Some("T1".into()),
            start: 0.,
            above: false,
            style: Some(TextStyle {
                content: "原稿".into(),
                ..Default::default()
            }),
            duration: Some(5.),
            offset_y: None,
        })
        .unwrap();
    (dir, info, session)
}

#[test]
fn saved_layers_override_per_field_without_baking_the_flat_mirror_or_source() {
    let (_dir, info, session) = project();
    let mut doc = session.document();
    doc["overrides"] = json!([
        {"at":"c1","text":"第一稿","style":{"color":"#ff0000"},"t":[0.25,-0.1]},
        {"at":"c1","text":"定稿","s":1.5,"r":15.0}
    ]);
    projects::save(&info.path, &doc).unwrap();
    let loaded = Session::open_info(&info).unwrap();
    let c = loaded.project().active().clip("c1").unwrap();
    let text = c.text.as_ref().unwrap();
    assert_eq!(text.content, "定稿");
    assert_eq!(text.color, "#ff0000");
    assert_eq!(
        (c.offset_x, c.offset_y, c.scale, c.rotation),
        (0.25, -0.1, 1.5, 15.)
    );
    assert_eq!(loaded.document()["clips"], doc["clips"]);
    assert_eq!(loaded.document()["timelines"], doc["timelines"]);
    assert_eq!(loaded.document()["overrides"], doc["overrides"]);
    assert!(!loaded.can_undo());
}

#[test]
fn manual_typing_and_style_survive_reopen_and_restore_separately() {
    let (_dir, info, mut session) = project();
    let original = session.document();
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.text.as_mut().unwrap().set_content("手".into(), None);
    session.record_manual(&clip, false).unwrap();
    clip.text.as_mut().unwrap().set_content("手改".into(), None);
    session.record_manual(&clip, true).unwrap();
    clip.text.as_mut().unwrap().color = "#aabbcc".into();
    session.record_manual(&clip, true).unwrap();
    session.save(None).unwrap();
    let doc = projects::read_document(&info.path).unwrap().unwrap();
    assert_eq!(
        doc["overrides"],
        json!([
            {"at":"c1","text":"手改"},
            {"at":"c1","style":{"color":"#aabbcc"}}
        ])
    );
    assert_eq!(doc["clips"], original["clips"]);
    assert_eq!(doc["timelines"], original["timelines"]);
    let mut session = Session::open_info(&info).unwrap();
    assert!(!session.can_undo());
    assert_eq!(session.restore().unwrap(), "c1");
    let t = session
        .project()
        .active()
        .clip("c1")
        .unwrap()
        .text
        .as_ref()
        .unwrap();
    assert_eq!(t.content, "手改");
    assert_ne!(t.color, "#aabbcc");
    assert_eq!(session.restore().unwrap(), "c1");
    assert_eq!(session.document(), original);
    session.save(None).unwrap();
    let session = Session::open_info(&info).unwrap();
    assert_eq!(session.document(), original);
    assert!(!session.can_undo());
}

#[test]
fn deleted_target_is_retained_and_never_attaches_to_a_new_clip() {
    let (_dir, info, mut session) = project();
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.offset_x = 0.25;
    session.record_manual(&clip, false).unwrap();
    let rows = session.document()["overrides"].clone();
    let remove = Command::RemoveClips {
        clip_ids: vec!["c1".into()],
        ripple: false,
    };
    session.apply(remove.clone()).unwrap();
    assert!(session.restore().unwrap_err().contains("元素找不到"));
    assert_eq!(session.document()["overrides"], rows);
    session.undo();
    assert_eq!(
        session.project().active().clip("c1").unwrap().offset_x,
        0.25
    );
    session.apply(remove).unwrap();
    session.save(None).unwrap();
    let mut session = Session::open_info(&info).unwrap();
    assert!(session.restore().unwrap_err().contains("元素找不到"));
    assert_eq!(session.document()["overrides"], rows);
    let next = session
        .apply(Command::AddTextClip {
            track_id: Some("T1".into()),
            start: 0.,
            above: false,
            style: None,
            duration: Some(1.),
            offset_y: None,
        })
        .unwrap()
        .created_id
        .unwrap();
    assert_ne!(next, "c1");
    assert_eq!(session.project().active().clip(&next).unwrap().offset_x, 0.);
}

#[test]
fn regeneration_and_its_native_undo_leave_the_manual_layer_in_place() {
    let (_dir, info, mut session) = project();
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.text
        .as_mut()
        .unwrap()
        .set_content("保留我的改字".into(), None);
    session.record_manual(&clip, false).unwrap();
    clip.rotation = 30.;
    clip.scale = 2.;
    session.record_manual(&clip, false).unwrap();
    let before = session.document();
    let edit = Command::UpdateClip {
        clip_id: "c1".into(),
        patch: concat_project::commands::ClipPatch {
            text: Some(Some(TextStyle {
                content: "AI 替换".into(),
                color: "#22aa55".into(),
                ..Default::default()
            })),
            ..Default::default()
        },
    };
    let view = session
        .apply(Command::Batch {
            commands: vec![edit],
        })
        .unwrap();
    let read = serde_json::to_value(&view).unwrap();
    assert_eq!(read["project"]["overrides"], before["overrides"]);
    assert_eq!(
        session
            .base_project()
            .active()
            .clip("c1")
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .content,
        "AI 替换"
    );
    let shown = session.project().active().clip("c1").unwrap();
    assert_eq!((shown.rotation, shown.scale), (30., 2.));
    assert_eq!(shown.text.as_ref().unwrap().content, "保留我的改字");
    assert_eq!(shown.text.as_ref().unwrap().color, "#22aa55");
    session.undo();
    assert_eq!(session.document(), before);
    session.redo();
    session.save(None).unwrap();
    let mut session = Session::open_info(&info).unwrap();
    assert_eq!(
        session
            .project()
            .active()
            .clip("c1")
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .content,
        "保留我的改字"
    );
    session.restore().unwrap();
    session.restore().unwrap();
    assert_eq!(
        session
            .project()
            .active()
            .clip("c1")
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .content,
        "AI 替换"
    );
}

#[test]
fn explicit_locks_survive_save_and_only_mask_the_requested_fields() {
    let (_dir, info, mut session) = project();
    assert!(session.toggle_property_lock("c1", "unknown").is_err());
    assert!(session.toggle_property_lock("missing", "opacity").is_err());
    assert_eq!(session.manual_count(), 0);
    let prior = session.document();
    session.toggle_property_lock("c1", "text").unwrap();
    session.toggle_property_lock("c1", "opacity").unwrap();
    assert_eq!(session.document()["timelines"], prior["timelines"]);
    session.apply(Command::UpdateClip {
        clip_id: "c1".into(),
        patch: concat_project::commands::ClipPatch {
            opacity: Some(0.25),
            text: Some(Some(TextStyle {
                content: "重写".into(),
                color: "#336699".into(),
                ..Default::default()
            })),
            ..Default::default()
        },
    }).unwrap();
    session.save(None).unwrap();
    let mut session = Session::open_info(&info).unwrap();
    let clip = session.project().active().clip("c1").unwrap();
    assert!(session.property_locked("c1", "text"));
    assert_eq!(clip.text.as_ref().unwrap().content, "原稿");
    assert_eq!(clip.text.as_ref().unwrap().color, "#336699");
    assert_eq!(clip.opacity, 1.);
    session.toggle_property_lock("c1", "opacity").unwrap();
    assert_eq!(session.project().active().clip("c1").unwrap().opacity, 0.25);
    assert!(session.property_locked("c1", "text"));
    session.restore().unwrap();
    let clip = session.project().active().clip("c1").unwrap();
    assert_eq!(clip.text.as_ref().unwrap().content, "重写");
    assert!(!session.can_undo());
}

#[test]
fn undoing_a_music_swap_keeps_manual_captions_and_locks() {
    let (_dir, _info, mut session) = project();
    let song = |name: &str| serde_json::from_value::<concat_project::commands::NewMedia>(json!({
        "path": format!("/songs/{name}.wav"), "name": name, "kind": "audio",
        "hasAudio": true, "duration": 5.0
    })).unwrap();
    let media = session.apply(Command::AddMedia { item: song("first") }).unwrap().created_id.unwrap();
    let music = session.apply(Command::AddClip {
        media_id: media.clone(), track_id: "T4".into(), start: 0., ripple: false,
    }).unwrap().created_id.unwrap();
    let mut title = session.project().active().clip("c1").unwrap().clone();
    title.text.as_mut().unwrap().set_content("手改字幕".into(), None);
    session.record_manual(&title, false).unwrap();
    session.toggle_property_lock("c1", "color").unwrap();
    let before = session.document()["overrides"].clone();
    session.apply(Command::Batch {
        commands: vec![Command::ReplaceClipMedia {
            clip_id: music.clone(), item: song("second"), source_start: None,
            enhanced: false, offset: 0.,
        }],
    }).unwrap();
    assert_ne!(session.project().active().clip(&music).unwrap().media_id, media);
    assert!(!session.manual_last());
    session.undo();
    assert_eq!(session.project().active().clip(&music).unwrap().media_id, media);
    assert_eq!(session.document()["overrides"], before);
    let caption = session.project().active().clip("c1").unwrap();
    assert_eq!(caption.text.as_ref().unwrap().content, "手改字幕");
}

#[test]
fn named_version_previews_conflicts_and_recovers_to_a_separate_folder() {
    use concat_host::project_history::{save_named, snapshots};
    use std::path::Path;

    let (dir, info, mut session) = project();
    let root = Path::new(&info.path);
    let original = projects::read_document(&info.path).unwrap();
    save_named(root, &session.document(), "初稿-字幕").unwrap();
    assert_eq!(projects::read_document(&info.path).unwrap(), original);
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.text.as_mut().unwrap().set_content("新字幕".into(), None);
    session.record_manual(&clip, false).unwrap();
    session.save(None).unwrap();
    let entries = snapshots(root).unwrap();
    let first = entries.iter().find(|e| e.label.as_deref() == Some("初稿-字幕")).unwrap();
    let preview = first.preview_against(Some(session.project())).unwrap();
    let diff = preview.diff.as_ref().unwrap();
    assert_eq!((diff.added, diff.removed, diff.changed), (0, 0, 1));
    assert_eq!(diff.conflicts, ["c1"]);
    assert!(preview.save_copy(root).is_err());
    let copy = dir.path().join("restored");
    preview.save_copy(&copy).unwrap();
    let restored = Session::open_info(&projects::open(copy.to_str().unwrap()).unwrap()).unwrap();
    let text = |session: &Session| session.project().active().clip("c1").unwrap()
        .text.as_ref().unwrap().content.clone();
    assert_eq!(text(&restored), "原稿");
    assert_eq!(text(&Session::open_info(&info).unwrap()), "新字幕");
}

#[test]
fn deleted_highest_id_is_reserved_on_reopen_even_above_the_track_counter() {
    let (_dir, info, mut session) = project();
    let add = |start| Command::AddTextClip {
        track_id: Some("T1".into()),
        start,
        above: false,
        style: None,
        duration: Some(1.),
        offset_y: None,
    };
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.rotation = 18.;
    session.record_manual(&clip, false).unwrap();
    for n in 1..=4 {
        session.apply(add(5. + n as f64)).unwrap();
    }
    let mut fifth = session.project().active().clip("c5").unwrap().clone();
    fifth.scale = 2.;
    session.record_manual(&fifth, false).unwrap();
    session
        .apply(Command::RemoveClips {
            clip_ids: vec!["c5".into()],
            ripple: false,
        })
        .unwrap();
    session.save(None).unwrap();
    let mut session = Session::open_info(&info).unwrap();
    let new_id = session.apply(add(15.)).unwrap().created_id.unwrap();
    assert_ne!(new_id, "c5");
    assert_eq!(session.project().active().clip(&new_id).unwrap().scale, 1.);
    assert_eq!(session.restore().unwrap(), "c1");
    assert_eq!(session.document()["overrides"], json!([{"at":"c5","s":2.}]));
    assert!(session.restore().unwrap_err().contains("元素找不到"));
}

#[test]
fn derived_timelines_snapshot_visible_manual_edits_and_undo_as_one_native_step() {
    let (_dir, info, mut session) = project();
    let source_id = session.project().active().id.clone();
    let mut clip = session.project().active().clip("c1").unwrap().clone();
    clip.text.as_mut().unwrap().set_content("定稿".into(), None);
    clip.offset_y = 0.2;
    session.record_manual(&clip, false).unwrap();
    clip.text.as_mut().unwrap().color = "#aabbcc".into();
    session.record_manual(&clip, false).unwrap();
    let before = session.document();
    let source_before = session.base_project().active().clone();
    let rows = before["overrides"].clone();
    assert_eq!(source_before.clip("c1").unwrap().text.as_ref().unwrap().content, "原稿");
    assert_eq!(session.project().active().clip("c1").unwrap().text.as_ref().unwrap().content, "定稿");
    let derive = |width,height,name:&str|Command::DeriveTimeline{
        timeline_id:source_id.clone(),width,height,name:name.into()
    };

    // Independently check a saved-document editor with persisted overrides.
    let mut direct_document = before.clone();
    direct_document["overrides"].as_array_mut().unwrap().extend([
        json!({"at":"c999","text":"过期修正"}),
        json!({"at":"c1","s":"bad","t":[0.1,"bad"]}),
    ]);
    let mut direct = concat_project::Editor::from_document(&direct_document).unwrap();
    direct.apply(derive(1080,1920,"Direct portrait")).unwrap();
    let duplicate = &direct.project().active().clips[0];
    assert_eq!(duplicate.text,clip.text);
    assert_eq!(duplicate.offset_y,clip.offset_y);
    assert_eq!(direct.project().timelines[0].as_ref(),&source_before);
    assert_eq!(direct.project().extra["overrides"],direct_document["overrides"]);
    assert!(direct.undo());

    // Desktop Session owns its latest overrides separately, and its native
    // derived-copy command must use these unsaved rows, not stale base data.
    session.apply(Command::Batch{commands:vec![
        derive(1920,1080,"Wide"),derive(1080,1920,"Portrait")
    ]}).unwrap();
    assert_eq!(session.project().timelines.len(),3);
    assert_eq!(session.base_project().timelines[0].as_ref(),&source_before);
    assert_eq!(session.document()["overrides"],rows);
    let mut ids = Vec::new();
    for timeline in &session.base_project().timelines[1..] {
        let new_clip = &timeline.clips[0];
        assert_ne!(new_clip.id,"c1");
        ids.push(new_clip.id.clone());
        assert_eq!(new_clip.text,clip.text);
        assert_eq!(new_clip.offset_y,clip.offset_y);
        assert_eq!((new_clip.start,new_clip.duration),(clip.start,clip.duration));
    }
    assert_ne!(ids[0],ids[1]);
    let after = session.document();
    session.undo();
    assert_eq!(session.document(),before);
    session.redo();
    assert_eq!(session.document(),after);
    session.save(None).unwrap();
    let reopened = Session::open_info(&info).unwrap();
    assert_eq!(reopened.document(),after);
    assert_eq!(reopened.document()["overrides"],rows);
}
