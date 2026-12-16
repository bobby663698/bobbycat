// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_autoedit::beats::{Detector, RATE, caption_spans, command, plan, timeline_bpm};
use concat_project::{
    Editor,
    model::{Clip, ClipKind, SpeedPoint, TextStyle, TrackRole},
};

#[test]
fn click_tracks_have_known_phase_and_tempo_even_across_packet_boundaries() {
    for bpm in [90.0, 120.0, 150.0] {
        let rate = f64::from(RATE);
        let mut pcm = vec![0.0; RATE as usize * 9];
        let mut expected = Vec::new();
        for i in 0..12 {
            if i == 4 {
                continue;
            } // A rest must not become a synthetic marker.
            let at = 0.173 + i as f64 * 60.0 / bpm;
            let offset = (at * rate).round() as usize;
            pcm[offset..offset + 128].fill(if i % 2 == 0 { 0.8 } else { 0.5 });
            expected.push(at);
        }
        let mut detector = Detector::default();
        for packet in pcm.chunks(977) {
            detector.push(packet);
        }
        let (actual, times) = detector.finish().unwrap();
        assert_eq!(times.len(), expected.len());
        let error = times
            .iter()
            .zip(expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f64::max);
        println!(
            "{bpm} BPM → {actual:.2} BPM, max error {:.2} ms",
            error * 1000.0
        );
        assert!((actual - bpm).abs() < 0.5);
        assert!(error <= 0.010);
    }
}

#[test]
fn a_three_beat_break_keeps_both_phrases_without_filling_the_rest() {
    let mut pcm = vec![0.0; RATE as usize * 12];
    let mut expected = Vec::new();
    for beat in 0..24 {
        if (8..=10).contains(&beat) {
            continue;
        }
        let at = 0.25 + beat as f64 * 0.5;
        let offset = (at * f64::from(RATE)) as usize;
        pcm[offset..offset + 160].fill(0.5);
        expected.push(at);
    }
    let mut detector = Detector::default();
    detector.push(&pcm);
    let (bpm, times) = detector.finish().unwrap();
    assert_eq!(bpm, 120.0);
    assert_eq!(times, expected);
    let music = Clip::blank("song", "a", ClipKind::Audio, "song", 0.0, 12.0);
    let marks = plan(&music, &times, None, &[], 30.0);
    assert_eq!(marks.len(), expected.len());
    for (beat, at) in marks.iter().zip(expected) {
        assert_eq!(beat.at, (at * 30.0).round() / 30.0);
    }
}

#[test]
fn silence_and_a_single_transient_do_not_produce_a_grid() {
    for amplitude in [0.0, 1.0] {
        let mut detector = Detector::default();
        let mut pcm = vec![0.0; RATE as usize * 3];
        pcm[1600] = amplitude;
        detector.push(&pcm);
        assert!(detector.finish().is_none());
    }
}

#[test]
fn retimed_music_protects_speech_short_gaps_and_video_edges() {
    let mut music = Clip::blank("song", "a", ClipKind::Audio, "song", 10.0, 4.0);
    music.source_start = 7.0;
    music.speed = 2.0;
    assert_eq!(timeline_bpm(&music, 120.0), 240.0);
    let video = Clip::blank("video", "v", ClipKind::Video, "video", 10.0, 4.0);
    let times = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.8];
    let speech = [(10.4, 10.85), (11.15, 11.6)];
    let beats = plan(&music, &times, Some(&video), &speech, 30.0);
    assert_eq!(beats.len(), times.len());
    assert_eq!(beats[2].at, 11.0);
    assert!(beats[..4].iter().all(|b| !b.can_cut));
    assert!(beats[4].cut);
    assert!(beats[5].can_cut && !beats[5].cut);
    assert!(!beats[7].can_cut);
    assert!(
        plan(&music, &times, None, &[], 30.0)
            .iter()
            .all(|b| !b.can_cut)
    );
}

#[test]
fn average_tempo_follows_the_whole_music_speed_curve() {
    let mut music = Clip::blank("song", "a", ClipKind::Audio, "song", 10.0, 4.0);
    music.speed_curve = Some(vec![
        SpeedPoint {
            at: 0.0,
            speed: 1.0,
            slope: None,
        },
        SpeedPoint {
            at: 1.0,
            speed: 2.0,
            slope: None,
        },
    ]);
    assert!((timeline_bpm(&music, 120.0) - 180.0).abs() < 1e-6);
}

#[test]
fn only_nonempty_visible_captions_protect_cuts() {
    let document = serde_json::from_str(include_str!(
        "../../concat-project/tests/fixtures/minimal-project.json"
    ))
    .unwrap();
    let mut project = Editor::from_document(&document).unwrap().project().clone();
    let timeline = project.active_mut();
    timeline.tracks[1].role = Some(TrackRole::Caption);
    timeline.clip_mut("c2").unwrap().text = Some(TextStyle {
        content: "  \n\t ".into(),
        ..Default::default()
    });
    assert!(caption_spans(timeline).is_empty());
    timeline
        .clip_mut("c2")
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .content = "对白".into();
    timeline.tracks[1].visible = false;
    assert!(caption_spans(timeline).is_empty());
    timeline.tracks[1].visible = true;
    let captions = caption_spans(timeline);
    assert_eq!(captions, [(0.0, 2.5)]);
    let rows = plan(
        timeline.clip("c3").unwrap(),
        &[1.0, 3.0],
        timeline.clip("c1"),
        &captions,
        30.0,
    );
    assert!(!rows[0].can_cut && rows[1].can_cut);
}

#[test]
fn adjusted_markers_and_splits_preview_on_a_copy_and_undo_as_one_edit() {
    let document = serde_json::from_str(include_str!(
        "../../concat-project/tests/fixtures/minimal-project.json"
    ))
    .unwrap();
    let mut live = Editor::from_document(&document).unwrap();
    let original = live.project().clone();
    let timeline = original.active();
    let mut beats = plan(
        timeline.clip("c3").unwrap(),
        &[0.5, 1.0, 1.5, 2.0, 2.5, 3.0],
        timeline.clip("c1"),
        &[(0.8, 1.3)],
        30.0,
    );
    beats.remove(3);
    beats[1].cut = true; // A protected beat stays a marker, even on a stale toggle.
    beats[2].cut = true;
    beats[3].cut = false;
    let edit = command(timeline, &beats, Some("c1"), "Beat").unwrap();
    let mut scratch = Editor::from_document(&document).unwrap();
    scratch.apply(edit.clone()).unwrap();
    assert_eq!(live.project(), &original);
    live.apply(edit).unwrap();
    assert_eq!(live.project(), scratch.project());
    let after = live.project().active();
    assert_eq!(after.bookmarks.len(), 5);
    assert_eq!(after.clips.len(), timeline.clips.len() + 2);
    assert_eq!(after.clip("c1").unwrap().duration, 0.5);
    assert_eq!(after.clip("c3"), timeline.clip("c3"));
    for label in ["Beat", "节拍", "節拍"] {
        assert!(command(after, &beats, None, label).is_none());
    }
    assert!(command(after, &beats, None, "Custom").is_some());
    assert!(live.undo());
    assert_eq!(live.project(), &original);
}
