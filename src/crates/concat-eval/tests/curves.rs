// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Behaviour shared by the native and WebAssembly evaluators.

use concat_eval::{Curve, Ease, Extrapolation, Key, Segment, Track, envelope, resolve_auto};

fn key(at: f64, value: f64) -> Key {
    Key {
        at,
        value,
        ease: Ease::LINEAR,
    }
}

fn segment(segment: Segment) -> Curve {
    Curve {
        segment: Some(segment),
        ..Curve::default()
    }
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
}

#[test]
fn legacy_keys_clamp_and_the_right_ease_remains_effective() {
    let end = Key {
        ease: Ease::IN,
        ..key(1.5, 1.0)
    };
    let track = Track::new(vec![end, key(f64::NAN, 3.0), key(-1.0, 0.0)]);
    assert_eq!(track.keys().len(), 2);
    assert_eq!((track.keys()[0].at, track.keys()[1].at), (0.0, 1.0));
    assert!(track.curve(0).is_default() && track.curve(99).is_default());
    close(track.value_at(0.5, 0.0), Ease::IN.apply(0.5));
    let straight = Track::with_curves(vec![
        (track.keys()[1], Curve::default()),
        (track.keys()[0], segment(Segment::Linear)),
    ]);
    close(straight.value_at(0.5, 0.0), 0.5);
}

#[test]
fn hold_and_asymmetric_extrapolation_survive_sampling() {
    let track = Track::with_curves(vec![
        (
            key(0.25, 0.0),
            Curve {
                before: Extrapolation::Loop,
                ..segment(Segment::Hold)
            },
        ),
        (key(0.375, 1.0), segment(Segment::Linear)),
        (
            key(0.5, 2.0),
            Curve {
                after: Extrapolation::PingPong,
                ..Curve::default()
            },
        ),
    ]);
    let flat = track.resample(12);
    assert_eq!(flat.keys().len(), 3);
    for (time, expected) in [
        (0.0, 0.0),
        (0.1875, 1.5),
        (0.25, 0.0),
        (0.375 - 1e-10, 0.0),
        (0.375, 1.0),
        (0.5, 2.0),
        (0.5625, 1.5),
        (0.75, 0.0),
        (1.0, 2.0),
    ] {
        close(track.value_at(time, 9.0), expected);
        close(flat.value_at(time, 9.0), expected);
    }
}

#[test]
fn one_sided_and_coincident_tracks_do_not_divide_by_zero() {
    let c = Curve {
        before: Extrapolation::PingPong,
        after: Extrapolation::Loop,
        ..Curve::default()
    };
    let single = Track::with_curves(vec![(key(0.5, 3.0), c)]);
    let same = Track::with_curves(vec![(key(0.5, 3.0), c), (key(0.5, 4.0), c)]);
    for time in [0.0, 0.5, 1.0] {
        close(single.value_at(time, 0.0), 3.0);
        close(
            same.value_at(time, 0.0),
            if time <= 0.5 { 3.0 } else { 4.0 },
        );
    }
}

#[test]
fn both_handles_and_off_clip_keys_survive_a_trim() {
    let track = Track::with_curves(vec![
        (
            key(0.0, 0.0),
            Curve {
                outgoing: Some([0.2, 0.8]),
                ..segment(Segment::Spline)
            },
        ),
        (
            key(1.0, 1.0),
            Curve {
                incoming: Some([0.8, 1.2]),
                ..Curve::default()
            },
        ),
    ]);
    close(track.value_at(0.5, 0.0), 0.875);
    let trimmed = track.slice(0.25, 0.75);
    assert_eq!((trimmed.keys()[0].at, trimmed.keys()[1].at), (-0.5, 1.5));
    for t in [0.0, 0.125, 0.5, 0.875, 1.0] {
        close(
            trimmed.value_at(t, 9.0),
            track.value_at(0.25 + 0.5 * t, 9.0),
        );
    }
    close(trimmed.resample(12).value_at(0.5, 0.0), 0.875);
}

#[test]
fn auto_is_explicit_monotone_and_preserves_custom_handles() {
    let spline = segment(Segment::Spline);
    let mut rows = [
        (key(0.0, 0.0), spline),
        (key(0.25, 1.0), spline),
        (key(0.5, 1.25), spline),
        (
            key(1.0, 0.0),
            Curve {
                incoming: Some([0.9, 1.0]),
                ..Curve::default()
            },
        ),
    ];
    let unresolved = Track::with_curves(rows.to_vec());
    close(unresolved.value_at(0.125, 0.0), 0.5);
    assert!(unresolved.curve(0).outgoing.is_none());
    resolve_auto(&mut rows);
    close(rows[0].1.outgoing.unwrap()[1], 0.0);
    close(rows[1].1.outgoing.unwrap()[1], 1.6 / 3.0);
    close(rows[2].1.incoming.unwrap()[1], 1.0);
    close(rows[2].1.outgoing.unwrap()[1], 0.0);
    assert_eq!(rows[3].1.incoming, Some([0.9, 1.0]));
    let track = Track::with_curves(rows.to_vec());
    for i in 0..=100 {
        assert!((0.0..=1.25).contains(&track.value_at(f64::from(i) / 100.0, 0.0)));
    }
}

#[test]
fn fades_overlap_and_audio_uses_squared_gain() {
    close(envelope(0.5, 1.0, 1.0, 1.0, false), 0.25);
    close(envelope(0.5, 1.0, 1.0, 1.0, true), 0.0625);
    close(envelope(0.0, 1.0, 0.0, 0.0, false), 1.0);
    close(envelope(1.1, 1.0, 0.0, 0.0, true), 0.0);
}
