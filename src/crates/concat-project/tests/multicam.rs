// SPDX-License-Identifier: AGPL-3.0-or-later

//! Manual two-angle sync, camera cuts, save/reopen and the separate master audio.

use concat_project::model::ClipKind;
use concat_project::multicam::Sync;
use concat_project::{Command, DocumentSettings, Editor, to_document};
use serde_json::{Value, json};

fn fixture() -> Editor {
    let mut document: Value =
        serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap();
    document["media"].as_array_mut().unwrap().push(json!({
        "id": "m3", "path": "media/angle-b.mp4", "name": "Camera B",
        "kind":"video", "duration": 40.0, "width":1920, "height":1080, "hasAudio":true
    }));
    document["media"][0]["duration"] = json!(40.0);
    document["media"][1]["duration"] = json!(40.0);
    document["timelines"][0]["clips"] = json!([
        {"id":"c1", "kind":"video", "mediaId":"m1", "trackId":"t1", "name":"A",
            "start":5.0, "sourceStart":4.0, "duration":12.0},
        {"id":"c2", "kind":"video", "mediaId":"m3", "trackId":"t2", "name":"B",
            "start":6.0, "sourceStart":7.0, "duration":12.0},
        {"id":"c3", "kind":"audio", "mediaId":"m2", "trackId":"t3", "name":"Master",
            "start":4.0, "sourceStart":3.0, "duration":15.0, "volume":0.7}
    ]);
    Editor::from_document(&document).unwrap()
}

fn compose(editor: &mut Editor) {
    editor
        .apply(Command::CreateMulticam {
            angle_ids: ["c1".into(), "c2".into()],
            audio_id: "c3".into(),
            name: "Interview multicam".into(),
        })
        .unwrap();
}

#[test]
fn switching_camera_and_correcting_sync_preserve_the_master_and_original_timeline() {
    let mut editor = fixture();
    let original = editor.project().active().clone();
    compose(&mut editor);
    let timeline = editor.project().active();
    let rig = Sync::of(timeline).unwrap();
    assert_eq!(rig.duration, 11.0);
    assert_eq!(rig.angles[0].source_zero, 5.0);
    assert_eq!(rig.angles[1].source_zero, 7.0);
    let master = timeline
        .clips
        .iter()
        .find(|clip| clip.kind == ClipKind::Audio)
        .unwrap()
        .clone();
    assert_eq!(
        (
            master.start,
            master.source_start,
            master.duration,
            master.volume
        ),
        (0.0, 5.0, 11.0, 0.7)
    );

    editor
        .apply(Command::CutMulticam { at: 3.0, angle: 1 })
        .unwrap();
    editor
        .apply(Command::CutMulticam { at: 8.0, angle: 0 })
        .unwrap();
    let timeline = editor.project().active();
    let pictures: Vec<_> = timeline
        .clips
        .iter()
        .filter(|clip| clip.kind == ClipKind::Video)
        .collect();
    assert_eq!(pictures.len(), 3);
    assert_eq!(
        (
            pictures[1].start,
            pictures[1].duration,
            pictures[1].source_start
        ),
        (3.0, 5.0, 10.0)
    );
    assert!(pictures.iter().all(|clip| clip.muted == Some(true)));
    assert!(timeline.track(&rig.picture_track).unwrap().muted);
    assert_eq!(timeline.clip(&master.id), Some(master.as_ref()));

    editor
        .apply(Command::CorrectMulticamB { offset: 0.5 })
        .unwrap();
    let timeline = editor.project().active();
    assert_eq!(Sync::of(timeline).unwrap().angles[1].source_zero, 7.5);
    assert_eq!(
        timeline
            .clips
            .iter()
            .find(|clip| clip.media_id == "m3")
            .unwrap()
            .source_start,
        10.5
    );
    assert_eq!(timeline.clip(&master.id), Some(master.as_ref()));
    assert_eq!(editor.project().timelines[0].as_ref(), &original);

    let doc = to_document(
        &DocumentSettings {
            name: "Multicam".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        },
        editor.project(),
    );
    let reopened = Editor::from_document(&doc).unwrap();
    assert_eq!(
        Sync::of(reopened.project().active()).unwrap().angles[1].source_zero,
        7.5
    );
    assert!(editor.undo());
    assert_eq!(
        Sync::of(editor.project().active()).unwrap().angles[1].source_zero,
        7.0
    );
    assert!(editor.undo());
    assert_eq!(editor.project().active().clips.len(), 3);
}

#[test]
fn moving_a_camera_cut_preserves_source_sync_and_does_not_move_the_master() {
    let mut editor = fixture();
    compose(&mut editor);
    let right_id = editor
        .apply(Command::CutMulticam { at: 3.0, angle: 1 })
        .unwrap()
        .created_id
        .unwrap();
    let master = editor
        .project()
        .active()
        .clips
        .iter()
        .find(|clip| clip.kind == ClipKind::Audio)
        .unwrap()
        .clone();
    editor
        .apply(Command::MoveMulticamCut {
            right_id: right_id.clone(),
            at: 4.0,
        })
        .unwrap();
    let timeline = editor.project().active();
    let right = timeline.clip(&right_id).unwrap();
    let left = timeline
        .clips
        .iter()
        .find(|clip| clip.kind == ClipKind::Video && clip.start == 0.0)
        .unwrap();
    assert_eq!(
        (
            left.duration,
            right.start,
            right.source_start,
            right.duration
        ),
        (4.0, 4.0, 11.0, 7.0)
    );
    assert_eq!(timeline.clip(&master.id), Some(master.as_ref()));
    let before = editor.project().clone();
    assert!(
        editor
            .apply(Command::MoveMulticamCut { right_id, at: 11.0 })
            .is_err()
    );
    assert_eq!(editor.project(), &before);
    assert!(editor.undo());
    assert_eq!(editor.project().active().clips[1].start, 3.0);
}

#[test]
fn invalid_camera_offsets_and_bounds_leave_the_multicam_timeline_unchanged() {
    let mut editor = fixture();
    compose(&mut editor);
    let original = editor.project().clone();
    assert!(
        editor
            .apply(Command::CorrectMulticamB { offset: -20.0 })
            .is_err()
    );
    assert!(
        editor
            .apply(Command::CutMulticam { at: 11.0, angle: 1 })
            .is_err()
    );
    assert!(
        !editor
            .apply(Command::CutMulticam { at: 2.0, angle: 0 })
            .unwrap()
            .applied
    );
    assert_eq!(editor.project(), &original);
}
