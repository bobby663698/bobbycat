// SPDX-License-Identifier: AGPL-3.0-or-later

//! Estimate a single slip of camera B against the fixed master audio.
//! This compares the same recorded sound. It does not correct clock drift.

/// A match strong enough to suggest for review.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// Delta for `CorrectMulticamB`, in seconds. Positive means that the
    /// matching sound occurs later in B, so advance B's source in-point.
    pub offset_seconds: f64,
    /// Absolute normalized correlation of the full overlap, in 0..=1.
    /// This measures waveform agreement, not a calibrated probability.
    pub confidence: f64,
}

// Pearson correlation allows gain and DC differences. Microphones may also
// have opposite polarity. Reject silence, including a constant DC level.
fn correlation(pairs: impl Iterator<Item = (f32, f32)>) -> f64 {
    let (mut n, mut x, mut y, mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (a, b) in pairs {
        let (a, b) = (f64::from(a), f64::from(b));
        n += 1.0;
        x += a;
        y += b;
        xx += a * a;
        yy += b * b;
        xy += a * b;
    }
    if n < 64.0 {
        return 0.0;
    }
    xx -= x * x / n;
    yy -= y * y / n;
    if xx <= n * 1e-8 || yy <= n * 1e-8 {
        return 0.0;
    }
    ((xy - x * y / n).abs() / (xx * yy).sqrt()).min(1.0)
}

/// Compare mono f32 samples decoded from the same timeline instant, at the
/// same rate (up to 16 kHz). A 2–4 kHz rate is sufficient for a first pass.
/// Search both signs up to the requested limit (at most 10 seconds), using
/// the first 20 common seconds and requiring at least half to overlap.
/// Supply at least one second and 128 samples on both sides.
/// Returns `None` for invalid, weak or ambiguous evidence, including a
/// search too narrow to distinguish an independent competing peak.
pub fn estimate(
    master: &[f32],
    camera_b: &[f32],
    sample_rate: u32,
    max_offset_seconds: f64,
) -> Option<Estimate> {
    if !(1..=16_000).contains(&sample_rate) || !(0.0..=10.0).contains(&max_offset_seconds) {
        return None;
    }
    let rate = sample_rate as usize;
    let n = master.len().min(camera_b.len()).min(20 * rate);
    let limit = ((max_offset_seconds * rate as f64).floor() as usize).min(n / 2);
    let radius = rate / 500; // Adjacent samples within 2 ms may form one peak.
    if n < rate.max(128) || limit <= radius {
        return None;
    }
    let (master, camera_b) = (&master[..n], &camera_b[..n]);
    for samples in [master, camera_b] {
        if !samples.iter().all(|v| v.is_finite())
            || samples.iter().all(|&v| (v - samples[0]).abs() < 1e-4)
        {
            return None;
        }
    }

    // Search every integer lag, but sample at most 1024 master positions.
    // Keep a transient as well as a regular sample from each block so a
    // short clap between regular samples can still anchor the search.
    let mean = master.iter().map(|&v| f64::from(v)).sum::<f64>() / n as f64;
    let magnitude = |i: usize| (f64::from(master[i]) - mean).abs();
    let block = n.div_ceil(512);
    let mut positions = Vec::with_capacity(1024);
    for start in (0..n).step_by(block) {
        let peak = (start..(start + block).min(n))
            .max_by(|&a, &b| magnitude(a).total_cmp(&magnitude(b)))?;
        positions.push(start);
        if peak != start {
            positions.push(peak);
        }
    }

    // For lag d compare master[i] with B[i+d]. Never wrap or pad the overlap.
    let limit = limit as isize;
    let scores: Vec<_> = (-limit..=limit)
        .map(|lag| {
            let score = correlation(positions.iter().filter_map(|&i| {
                let j = i.checked_add_signed(lag)?;
                camera_b.get(j).map(|&b| (master[i], b))
            }));
            (lag, score)
        })
        .collect();
    let &(lag, best) = scores.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    if best < 0.55
        || scores
            .iter()
            .any(|&(other, score)| other.abs_diff(lag) > radius && best - score < 0.08)
    {
        return None;
    }

    // Require agreement over the entire overlap, not just the loud attacks.
    let a = &master[(-lag).max(0) as usize..];
    let b = &camera_b[lag.max(0) as usize..];
    let confidence = correlation(a.iter().copied().zip(b.iter().copied()));
    (confidence >= 0.55).then_some(Estimate {
        offset_seconds: lag as f64 / rate as f64,
        confidence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1_000;
    const N: usize = 3_000;

    // Repeatable broadband sound without a random-number dependency.
    fn signal(mut seed: u32) -> Vec<f32> {
        (0..N)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 - 0.5
            })
            .collect()
    }

    #[test]
    fn returns_the_signed_camera_source_slip_despite_gain_dc_and_noise() {
        let master = signal(123);
        let noise = signal(543);
        for lag in [-217_isize, 0, 373] {
            let camera: Vec<_> = noise
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    let source = i.checked_add_signed(-lag).and_then(|j| master.get(j));
                    0.05 - 0.45 * source.copied().unwrap_or(0.0) + 0.04 * v
                })
                .collect();
            let result = estimate(&master, &camera, RATE, 0.5).unwrap();
            assert_eq!(result.offset_seconds, lag as f64 / f64::from(RATE));
            assert!((0.99..=1.0).contains(&result.confidence));
        }
    }

    #[test]
    fn captures_an_off_grid_clap_only_within_the_requested_window() {
        let mut master = vec![0.0; N];
        let mut camera = vec![0.0; N];
        master[1_019] = 0.9;
        camera[1_269] = 0.4;
        assert_eq!(
            estimate(&master, &camera, RATE, 0.25)
                .unwrap()
                .offset_seconds,
            0.25
        );
        assert!(estimate(&master, &camera, RATE, 0.249).is_none());
    }

    #[test]
    fn rejects_silence_dc_unrelated_sound_and_periodic_ambiguity() {
        let master = signal(77);
        let repeated: Vec<_> = (0..N).map(|i| master[i % 147]).collect();
        assert!(estimate(&master, &vec![0.0; N], RATE, 0.5).is_none());
        assert!(estimate(&vec![0.2; N], &master, RATE, 0.5).is_none());
        assert!(estimate(&master, &signal(42), RATE, 0.5).is_none());
        assert!(estimate(&repeated, &repeated, RATE, 0.5).is_none());
    }

    #[test]
    fn rejects_invalid_windows_and_nonfinite_input() {
        let mut master = signal(123);
        assert!(estimate(&master[..256], &master, RATE, 0.2).is_none());
        assert!(estimate(&master, &master, 0, 0.2).is_none());
        assert!(estimate(&master, &master, RATE, f64::NAN).is_none());
        assert!(estimate(&master, &master, RATE, 11.0).is_none());
        master[17] = f32::NAN;
        assert!(estimate(&master, &master, RATE, 0.2).is_none());
    }
}
