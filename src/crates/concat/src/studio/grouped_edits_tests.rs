// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Command, Studio, TextStyle, seeded_studio};
use crate::ui::ClipAttributeValues;
use concat_project::{commands::clip_group, model::ClipKind};

fn caption(s: &mut Studio, label: &str) -> String {
    s.apply(Command::AddTextClip {
        track_id: None,
        above: true,
        start: 0.,
        duration: Some(1.5),
        offset_y: Some(0.2),
        style: Some(TextStyle {
            content: label.into(),
            ..Default::default()
        }),
    })
    .expect("fixture: caption")
}

fn group_case(entry: &str, locked: bool) {
    let (_temp, mut s, video) = seeded_studio();
    s.apply(Command::DetachAudio {
        clip_id: video.clone(),
    })
    .expect("fixture: original audio");
    let words = caption(&mut s, "QA_SUB");
    s.playhead = 0.;
    s.place_at_playhead("sticker:annotations/alert-circle");
    for kind in [
        ClipKind::Video,
        ClipKind::Audio,
        ClipKind::Text,
        ClipKind::Image,
    ] {
        assert_eq!(
            s.timeline()
                .clips
                .iter()
                .filter(|c| c.kind == kind && c.start < 0.5 && c.start + c.duration > 0.5)
                .count(),
            1,
            "fixture: {kind:?}"
        );
    }
    s.selection = s.timeline().clips.iter().map(|c| c.id.clone()).collect();
    s.clip_action(&video, "group-clips");
    let group = clip_group(s.clip(&video).unwrap())
        .expect("fixture: group")
        .to_owned();
    assert!(
        s.timeline()
            .clips
            .iter()
            .all(|c| clip_group(c) == Some(group.as_str()))
    );
    let lane = s.clip(&words).unwrap().track_id.clone();
    if locked {
        s.track_flags(s.row_of(&lane), true, false, true);
        assert!(s.locked(&lane), "fixture: caption lane not locked");
    }
    s.selection = if entry == "no-selection" {
        vec![]
    } else {
        vec![video.clone()]
    };
    let before = s.timeline().clips.clone();
    let revision = s.edit_revision();
    match entry {
        "razor" => s.split_clip_at(&video, 0.5),
        "all" => s.split_at(0.5, false),
        _ => s.split_at(0.5, true),
    }
    let after = s.timeline();
    let cut: Vec<_> = after
        .clips
        .iter()
        .filter(|c| c.start == 0.5)
        .map(|c| (&c.id, c.kind, c.start, c.source_start))
        .collect();
    if locked {
        assert!(after.clips == before, "locked group was partially cut");
        assert_eq!(s.edit_revision(), revision, "locked group changed history");
        return;
    }
    assert_eq!(cut.len(), 4, "every overlapping group member must split");
    for orig in &before {
        let head = after.clip(&orig.id).unwrap();
        assert_eq!(head.duration, 0.5);
        let tail = after
            .clips
            .iter()
            .find(|c| c.track_id == orig.track_id && c.start == 0.5)
            .expect("missing same-lane tail");
        assert_eq!(clip_group(tail), Some(group.as_str()));
        assert!((head.duration + tail.duration - orig.duration).abs() < 1e-6);
        if matches!(orig.kind, ClipKind::Video | ClipKind::Audio) {
            assert!((tail.source_start - orig.source_start - 0.5).abs() < 1e-6);
        }
    }
    s.undo();
    assert!(
        s.timeline().clips == before,
        "one undo must restore all four lanes and group metadata"
    );
}

#[test]
fn k25_selected_group_control() {
    group_case("selected", false);
}
#[test]
fn k25_selected_lock_control() {
    group_case("selected", true);
}
#[test]
fn k25_razor_splits_all_four() {
    group_case("razor", false);
}
#[test]
fn k25_razor_respects_peer_lock() {
    group_case("razor", true);
}
#[test]
fn k25_no_selection_respects_peer_lock() {
    group_case("no-selection", true);
}
#[test]
fn k25_all_mode_respects_peer_lock() {
    group_case("all", true);
}

fn open_pair(s: &mut Studio, a: &str, b: &str) {
    s.selection = vec![a.into(), b.into()];
    s.clip_action(a, "batch-clip-attributes");
    let d = s.clip_attribute_data();
    assert!(
        d.open && !d.pasting && d.count == 2,
        "fixture: batch dialog"
    );
}

#[test]
fn k23_batch_distinguishes_two_different_target_sets() {
    let (_temp, mut s, _video) = seeded_studio();
    let a = caption(&mut s, "QA_A");
    let b = caption(&mut s, "QA_B");
    let c = caption(&mut s, "QA_C");
    let before = s.timeline().clips.clone();
    open_pair(&mut s, &a, &b);
    let ab = s.clip_attribute_data();
    s.close_clip_attributes();
    open_pair(&mut s, &a, &c);
    let ac = s.clip_attribute_data();
    assert!(s.timeline().clips == before);
    for id in [&a, &b] {
        assert!(
            ab.targets
                .lines()
                .any(|line| line.split("  ·  ").nth(1) == Some(id.as_str()))
        );
    }
    assert!(
        ac.targets
            .lines()
            .any(|line| line.split("  ·  ").nth(1) == Some(c.as_str()))
    );
    assert_ne!(ab.targets, ac.targets);
}

fn batch_case(x: &str, fade: &str) {
    let (_temp, mut s, video) = seeded_studio();
    let a = caption(&mut s, "QA_LEFT");
    let b = caption(&mut s, "QA_RIGHT");
    let before = s.timeline().clips.clone();
    let undo_mark = s.session.as_ref().unwrap().manual_count();
    open_pair(&mut s, &a, &b);
    s.confirm_clip_attributes(ClipAttributeValues {
        x: x.into(),
        fade_in: fade.into(),
        ..Default::default()
    });
    assert!(!s.clip_attribute_data().open, "batch rejected");
    assert_eq!(
        s.clip(&video),
        before.iter().find(|c| c.id == video).map(|c| c.as_ref())
    );
    for id in [&a, &b] {
        let got = s.clip(id).unwrap();
        let prior = before
            .iter()
            .find(|c| c.id.as_str() == id.as_str())
            .unwrap();
        assert_eq!(
            got.offset_x,
            if x.is_empty() { prior.offset_x } else { 0.125 }
        );
        assert_eq!(
            got.fade_in,
            if fade.is_empty() { prior.fade_in } else { 0.25 }
        );
        assert_eq!(
            (got.offset_y, got.scale, got.volume),
            (prior.offset_y, prior.scale, prior.volume)
        );
    }
    let rows = s.session.as_ref().unwrap().manual_count();
    let changed = s.timeline().clips.clone();
    s.undo();
    let after = s.session.as_ref().unwrap().manual_count();
    assert!(
        s.timeline().clips == before,
        "one undo did not restore the complete batch"
    );
    assert_eq!(after, undo_mark, "batch left extra manual overrides");
    assert!(s.undo_state().1);
    s.redo();
    assert!(
        s.timeline().clips == changed,
        "redo must restore ordinary and protected values"
    );
    assert_eq!(s.session.as_ref().unwrap().manual_count(), rows);
    s.undo();
    assert!(s.timeline().clips == before);
}

#[test]
fn k23_fade_only_control() {
    batch_case("", "0.25");
}
#[test]
fn k23_one_undo_restores_both_positions() {
    batch_case("12.5", "");
}
#[test]
fn k23_one_undo_restores_transform_and_fade() {
    batch_case("12.5", "0.25");
}

#[test]
fn batch_survives_undoing_a_later_command() {
    let (_temp, mut s, video) = seeded_studio();
    let a = caption(&mut s, "First");
    let before = s.timeline().clips.clone();
    open_pair(&mut s, &video, &a);
    s.confirm_clip_attributes(ClipAttributeValues {
        x: "12.5".into(),
        fade_in: "0.25".into(),
        ..Default::default()
    });
    let changed = s.timeline().clips.clone();
    assert!(before != changed);
    let other = caption(&mut s, "Later");
    let mut last = s.clip(&other).unwrap().clone();
    let old_y = last.offset_y;
    last.offset_y = 0.75;
    s.session.as_mut().unwrap().record_manual(&last, false).unwrap();
    assert_eq!(s.clip(&other).unwrap().offset_y, 0.75);
    s.undo();
    assert_eq!(s.clip(&other).unwrap().offset_y, old_y);
    s.undo();
    assert!(s.timeline().clips == changed);
    s.undo();
    assert!(s.timeline().clips == before);
    s.redo();
    assert!(s.timeline().clips == changed);
    s.redo();
    assert!(s.clip(&other).is_some());
}

#[test]
fn undo_then_new_manual_edit_does_not_redo_an_abandoned_fade() {
    let (_temp, mut s, video) = seeded_studio();
    let a = caption(&mut s, "First");
    let original = s.clip(&a).unwrap().fade_in;
    open_pair(&mut s, &video, &a);
    s.confirm_clip_attributes(ClipAttributeValues {
        x: "12.5".into(),
        fade_in: "0.25".into(),
        ..Default::default()
    });
    assert_ne!(s.clip(&a).unwrap().fade_in, original);
    s.undo();
    let mut after = s.clip(&a).unwrap().clone();
    after.offset_y = 0.75;
    s.session
        .as_mut()
        .unwrap()
        .record_manual(&after, false)
        .unwrap();
    assert!(!s.undo_state().1);
    assert!(!s.session.as_ref().unwrap().view().can_redo);
    s.redo_base();
    assert_eq!(s.clip(&a).unwrap().fade_in, original);
    s.redo();
    assert_eq!(s.clip(&a).unwrap().fade_in, original);
    assert_eq!(s.clip(&a).unwrap().offset_y, 0.75);
}

#[test]
fn rejected_batch_preserves_earlier_changes() {
    let (_temp, mut s, video) = seeded_studio();
    let mut a = s.clip(&video).unwrap().clone();
    a.offset_x = 0.75;
    let mut missing = a.clone();
    missing.id = "missing".into();
    let session = s.session.as_mut().unwrap();
    let before = session.document();
    let command = Command::DetachAudio { clip_id: video };
    assert!(
        session
            .apply_manual_batch(&[a, missing], vec![command])
            .is_err()
    );
    assert_eq!(session.document(), before);
}
