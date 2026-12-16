// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rhythm from decoded music. The period selects real attacks, never a synthetic grid.

use concat_project::{
    Command, ducking,
    model::{BookmarkColor, Clip, Timeline},
};

/// Feed mono samples at this rate, in arbitrary decoder-sized chunks.
pub const RATE: u32 = 16_000;
const HOP: usize = RATE as usize / 100;

/// Keep one rise in RMS per 10 ms instead of the full soundtrack.
#[derive(Default)]
pub struct Detector {
    count: usize,
    power: f64,
    previous: f64,
    rises: Vec<f64>,
}

impl Detector {
    /// Preserve partial analysis frames between decoder packets.
    pub fn push(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.power += f64::from(sample).powi(2);
            self.count += 1;
            if self.count == HOP {
                let rms = (self.power / HOP as f64).sqrt();
                self.rises.push((rms - self.previous).max(0.0));
                self.previous = rms;
                self.count = 0;
                self.power = 0.0;
            }
        }
    }

    /// Source BPM and window-relative times. Require a recurring pulse.
    pub fn finish(self) -> Option<(f64, Vec<f64>)> {
        let rises = self.rises;
        let mut onsets: Vec<usize> = Vec::new();
        for (i, &rise) in rises.iter().enumerate() {
            if rise < 0.001
                || (i > 0 && rise <= rises[i - 1])
                || rises.get(i + 1).is_some_and(|next| *next > rise)
            {
                continue;
            }
            let local = &rises[i.saturating_sub(25)..(i + 26).min(rises.len())];
            if rise * (local.len() as f64) < 3.0 * local.iter().sum::<f64>() {
                continue;
            }
            if let Some(last) = onsets.last_mut().filter(|last| i - **last < 12) {
                if rise > rises[*last] {
                    *last = i;
                }
            } else {
                onsets.push(i);
            }
        }
        // Vote for a recurring interval between 50 and 200 BPM. A tapered
        // vote tolerates a pulse straddling two analysis frames.
        let mut votes = [0.0_f64; 121];
        for (i, &at) in onsets.iter().enumerate() {
            for &next in &onsets[i + 1..] {
                let gap = next - at;
                if gap > 122 {
                    break;
                }
                for lag in gap.saturating_sub(2).max(30)..=(gap + 2).min(120) {
                    votes[lag] += (3 - lag.abs_diff(gap)) as f64 * (rises[at] * rises[next]).sqrt();
                }
            }
        }
        let period = (30_usize..=120)
            .rev()
            .max_by(|&a, &b| votes[a].total_cmp(&votes[b]))?;
        if votes[period] == 0.0 {
            return None;
        }

        // Follow the strongest recurring attacks. Anchor each next search
        // on an observed hit, allowing missing beats without inventing one.
        let tolerance = period / 6;
        let mut best = vec![0.0; onsets.len()];
        let mut parent = vec![None; onsets.len()];
        for (i, &at) in onsets.iter().enumerate() {
            best[i] = rises[at].sqrt();
            for j in (0..i).rev() {
                let gap = at - onsets[j];
                if gap > 4 * period + tolerance {
                    break;
                }
                let multiple = ((gap + period / 2) / period).max(1);
                let error = gap.abs_diff(multiple * period);
                if error > tolerance {
                    continue;
                }
                let score = best[j] + rises[at].sqrt() * (1.0 - error as f64 / period as f64);
                if score > best[i] {
                    best[i] = score;
                    parent[i] = Some(j);
                }
            }
        }
        let mut cursor = (0..onsets.len()).max_by(|&a, &b| best[a].total_cmp(&best[b]));
        let mut times = Vec::new();
        while let Some(i) = cursor {
            times.push(onsets[i] as f64 / 100.0);
            cursor = parent[i];
        }
        times.reverse();
        if times.len() < 3 {
            return None;
        }
        let elapsed = times.last()? - times[0];
        let intervals = times
            .windows(2)
            .map(|pair| ((pair[1] - pair[0]) * 100.0 / period as f64).round())
            .sum::<f64>();
        Some((60.0 * intervals / elapsed, times))
    }
}

/// Use the editor's caption lane selection, including legacy timelines.
pub fn caption_spans(timeline: &Timeline) -> Vec<(f64, f64)> {
    concat_project::srt::visible_caption_cues(timeline, |_| true)
        .unwrap_or_default()
        .into_iter()
        .map(|cue| (cue.start, cue.end))
        .collect()
}

/// Mean playback tempo of the selected music, including any speed ramp.
pub fn timeline_bpm(music: &Clip, source_bpm: f64) -> f64 {
    let speed = music
        .speed_curve
        .as_deref()
        .and_then(concat_project::speed::engine_curve)
        .map_or(music.speed, |curve| curve.mean());
    source_bpm * speed
}

/// One proposed timeline marker, with an optional split at that same frame.
#[derive(Debug)]
pub struct Beat {
    /// Absolute timeline time, snapped to a video frame.
    pub at: f64,
    /// False during speech, on clip edges, or without a target.
    pub can_cut: bool,
    /// The user's current choice, initially spaced for readable shots.
    pub cut: bool,
}

/// Map detected source attacks through the music's speed curve. The protected
/// ranges include any speech and on-screen sentences in timeline seconds.
pub fn plan(
    music: &Clip,
    times: &[f64],
    target: Option<&Clip>,
    speech: &[(f64, f64)],
    rate: f64,
) -> Vec<Beat> {
    // At 30 fps, e.g. 0.25 s is exactly between frames. A binary search
    // on a constant rate can land on either side and jitter by a frame.
    let positions: Vec<_> = if music.speed_curve.is_none() {
        times
            .iter()
            .map(|&t| music.start + t / music.speed)
            .collect()
    } else {
        let windows: Vec<_> = times.iter().map(|&at| (at, at + 0.01)).collect();
        ducking::timeline_spans(music, &windows)
            .into_iter()
            .map(|(time, _)| time)
            .collect()
    };
    let protected = ducking::merge_spans(speech, 0.35);
    let mut previous = f64::NEG_INFINITY;
    let mut beats: Vec<Beat> = Vec::new();
    for time in positions {
        let at = (time * rate).round() / rate;
        if at < music.start
            || at >= music.start + music.duration
            || beats.last().is_some_and(|b| b.at == at)
        {
            continue;
        }
        let next = protected.partition_point(|&(_, end)| end + 0.10 < at);
        let can_cut = target.is_some_and(|video| {
            video.start + 0.25 <= at && at <= video.start + video.duration - 0.25
        }) && protected
            .get(next)
            .is_none_or(|&(start, _)| at < start - 0.10);
        let cut = can_cut && at - previous >= 1.8;
        if cut {
            previous = at;
        }
        beats.push(Beat { at, can_cut, cut });
    }
    beats
}

/// The same atomic edit is used for a scratch preview and for adoption.
pub fn command(
    timeline: &Timeline,
    beats: &[Beat],
    target: Option<&str>,
    label: &str,
) -> Option<Command> {
    let mut commands = Vec::new();
    let is_beat = |s: &str| matches!(s, "Beat" | "节拍" | "節拍");
    for beat in beats {
        if !timeline.bookmarks.iter().any(|mark| {
            (mark.at - beat.at).abs() < 1e-6
                && (mark.label == label
                    || (is_beat(label)
                        && is_beat(&mark.label)
                        && mark.color == BookmarkColor::Purple
                        && !mark.chapter))
        }) {
            commands.push(Command::CreateBookmark {
                at: beat.at,
                label: label.to_owned(),
                color: BookmarkColor::Purple,
                chapter: false,
            });
        }
    }
    if let Some(id) = target {
        // Split the tail first. The head retains the original ID throughout.
        for beat in beats.iter().rev().filter(|b| b.cut && b.can_cut) {
            commands.push(Command::SplitClips {
                clip_ids: vec![id.to_owned()],
                time: beat.at,
            });
        }
    }
    (!commands.is_empty()).then_some(Command::Batch { commands })
}
