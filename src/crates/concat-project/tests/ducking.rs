// SPDX-License-Identifier: AGPL-3.0-or-later

//! Music ducking regression tests.

use concat_project::{
    Command, Editor,
    ducking::{Settings, command, merge_spans, source_window, timeline_spans},
    model::{Clip, ClipKind, KeyEase, KeyProperty, SpeedPoint},
    speed::source_consumed,
};

#[test]
fn detects_in_source_coordinates_and_maps_curved_playback() {
    let mut clip = Clip::blank("talk", "t1", ClipKind::Video, "Talk", 12.0, 8.0);
    clip.source_start = 4.0;
    clip.speed = 2.0;
    assert_eq!(source_window(&clip), (4.0, 16.0));
    let spans = timeline_spans(&clip, &[(4.0, 8.0)]);
    assert!((spans[0].0 - 14.0).abs() < 1e-8 && (spans[0].1 - 16.0).abs() < 1e-8);
    clip.speed_curve = Some(vec![
        SpeedPoint {
            at: 0.,
            speed: 0.5,
            slope: None,
        },
        SpeedPoint {
            at: 1.,
            speed: 2.,
            slope: None,
        },
    ]);
    let spans = timeline_spans(
        &clip,
        &[(source_consumed(&clip, 2.), source_consumed(&clip, 5.))],
    );
    assert!((spans[0].0 - 14.0).abs() < 1e-8 && (spans[0].1 - 17.0).abs() < 1e-8);
    assert_eq!(
        merge_spans(&[(4., 5.), (1., 2.), (2.1, 3.)], 0.15),
        vec![(1., 3.), (4., 5.)]
    );
}

#[test]
fn uses_existing_automation_and_undo_restores_the_exact_keys() {
    let value = serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap();
    let mut e = Editor::from_document(&value).unwrap();
    let property = KeyProperty::Volume;
    for (at, value) in [(0.0, 1.0), (0.5, 0.8), (1.0, 0.5)] {
        e.apply(Command::SetClipKey {
            clip_id: "c1".into(),
            property,
            at,
            value,
            ease: KeyEase::LINEAR,
        })
        .unwrap();
    }
    let before = e.project().clone();
    let clip = before.active().clip("c1").unwrap();
    let settings = Settings {
        reduction_db: 20.,
        attack: 0.25,
        release: 0.25,
        merge_gap: 0.1,
    };
    let edit = command(clip, &[(1., 3.)], &settings).unwrap().unwrap();
    e.apply(edit).unwrap();
    let music = e.project().active().clip("c1").unwrap();
    assert!((music.value_at(property, 0.5) - 0.08).abs() < 1e-9);
    for at in [0., 0.1, 0.8 + 0.05, 0.95, 1.] {
        assert!((music.value_at(property, at) - clip.value_at(property, at)).abs() < 1e-9);
    }
    let revised = Settings {
        reduction_db: 6.0,
        ..settings
    };
    let edit = command(clip, &[(1., 3.)], &revised).unwrap().unwrap();
    let mut preview = Editor::from_document(&value).unwrap();
    for key in clip.keys_on(property) {
        preview
            .apply(Command::SetClipKey {
                clip_id: clip.id.clone(),
                property,
                at: key.at,
                value: key.value,
                ease: key.ease,
            })
            .unwrap();
    }
    preview.apply(edit).unwrap();
    assert!(
        (preview
            .project()
            .active()
            .clip("c1")
            .unwrap()
            .value_at(property, 0.5)
            - 0.8 * 10_f64.powf(-6.0 / 20.0))
        .abs()
            < 1e-9
    );
    assert!(e.undo());
    assert_eq!(e.project(), &before);
}

#[test]
fn refuses_eased_automation_without_changing_the_original() {
    let value = serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap();
    let mut editor = Editor::from_document(&value).unwrap();
    let property = KeyProperty::Volume;
    for (at, value, ease) in [(0.0, 1.0, KeyEase::LINEAR), (1.0, 0.3, KeyEase::IN_OUT)] {
        editor
            .apply(Command::SetClipKey {
                clip_id: "c1".into(),
                property,
                at,
                value,
                ease,
            })
            .unwrap();
    }
    let before = editor.project().clone();
    let music = editor.project().active().clip("c1").unwrap();
    let outside = music.value_at(property, 0.1);
    let settings = Settings {
        reduction_db: 12.,
        attack: 0.25,
        release: 0.25,
        merge_gap: 0.1,
    };
    assert!(
        matches!(command(music, &[(1.0, 3.0)], &settings), Err(e) if e.contains("eased volume"))
    );
    assert_eq!(music.value_at(property, 0.1), outside);
    assert_eq!(editor.project(), &before);
}

#[test]
fn short_attack_on_three_minute_music_round_trips_and_remains_editable() {
    use concat_project::{DocumentSettings, to_document};
    let mut value: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap();
    value["timelines"][0]["clips"][0]["duration"] = 180.0.into();
    let mut editor = Editor::from_document(&value).unwrap();
    let property = KeyProperty::Volume;
    for (at, value) in [(0.0, 1.0), (0.5, 0.8), (1.0, 0.5)] {
        editor
            .apply(Command::SetClipKey {
                clip_id: "c1".into(),
                property,
                at,
                value,
                ease: KeyEase::LINEAR,
            })
            .unwrap();
    }
    let before = editor.project().clone();
    let original = before.active().clip("c1").unwrap();
    assert_eq!(original.duration, 180.0);
    let settings = Settings {
        reduction_db: 20.,
        attack: 0.2,
        release: 0.3,
        merge_gap: 0.1,
    };
    let edit = command(original, &[(60., 61.)], &settings)
        .unwrap()
        .unwrap();
    editor.apply(edit).unwrap();
    let document = to_document(
        &DocumentSettings {
            name: "Ducking".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        },
        editor.project(),
    );
    let mut reopened = Editor::from_document(&document).unwrap();
    let music = reopened.project().active().clip("c1").unwrap();
    let keys: Vec<_> = music.keys_on(property).collect();
    for t in [59.8, 60.0] {
        assert!(keys.iter().any(|key| (key.at * 180. - t).abs() < 1e-8));
    }
    for t in [10., 59.7, 61.4, 89., 100., 179.] {
        assert!(
            (music.value_at(property, t / 180.) - original.value_at(property, t / 180.)).abs()
                < 1e-9
        );
    }
    reopened
        .apply(Command::SetClipKey {
            clip_id: "c1".into(),
            property,
            at: 60. / 180.,
            value: 0.3,
            ease: KeyEase::LINEAR,
        })
        .unwrap();
    let edited = reopened.project().active().clip("c1").unwrap();
    assert!(
        edited
            .keys_on(property)
            .any(|key| (key.at * 180. - 59.8).abs() < 1e-8)
    );
    assert!((edited.value_at(property, 60. / 180.) - 0.3).abs() < 1e-8);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}
