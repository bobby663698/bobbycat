// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whole-reference pacing from the visual index. Luma changes can miss short
//! shots or mark flashes as cuts. The grid describes sampled pictures only:
//! no frame-accurate edits, story or style are inferred from visual samples.
//! Audio statistics, when present, are separately measured on the source stream.

use crate::material_index::{self, AudioEvidence, ProbeRecord, VisualRecord, VisualToneSummary};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// How the observed sampling grid compares with the probed source duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Coverage {
    /// From zero through the final sampling window, including a short tail.
    FullGrid,
    /// A prefix or suffix of the known duration is missing.
    Partial,
    /// The probe gave no duration against which to check the final window.
    UnknownDuration,
}

/// Statistics on a half-open range of source time.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pace {
    /// Inclusive start in microseconds.
    pub start_us: u64,
    /// Exclusive sampling window end in microseconds, not a frame timestamp.
    pub end_us: u64,
    /// Grid sample instants in the range, including repeated pictures.
    pub sample_count: u64,
    /// Candidate boundaries in the range. The first picture is never a cut.
    pub cut_count: usize,
    /// Candidate boundaries per minute of observed time.
    pub cuts_per_minute: f64,
}

/// Sampled shot lengths in microseconds. Quartiles use nearest rank.
/// The mean and the midpoint of an even sample round down to a microsecond.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShotLengthsUs {
    /// Shortest observed shot.
    pub min: u64,
    /// Lower quartile.
    pub p25: u64,
    /// Median length.
    pub median: u64,
    /// Average length.
    pub mean: u64,
    /// Upper quartile.
    pub p75: u64,
    /// Longest observed shot.
    pub max: u64,
}

/// Numeric evidence from the source's first audio stream, without any audio or
/// beat timestamps. Duration agreement is not a statement of audiovisual sync.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AudioProfile {
    NoAudio,
    #[default]
    Unavailable,
    Measured {
        decoded_duration_us: u64,
        duration_matches_source: Option<bool>,
        integrated_lufs: Option<f64>,
        bpm: Option<f64>,
        beat_count: usize,
    },
}

/// The caller obtains evidence only through a validated probe and matching
/// source-hash cache entry or fresh local analysis.
pub fn summarize_audio(probe: &ProbeRecord, audio: Option<&AudioEvidence>) -> AudioProfile {
    let Some(stream) = probe.media.audio_streams.first().copied() else {
        return AudioProfile::NoAudio;
    };
    let Some(audio) = audio.filter(|record| record.stream == Some(stream)) else {
        return AudioProfile::Unavailable;
    };
    let Some(decoded_duration_us) = audio.duration_us.filter(|duration| *duration > 0) else {
        return AudioProfile::Unavailable;
    };
    let bpm = audio.bpm.filter(|bpm| {
        bpm.is_finite() && *bpm > 0.0 && audio.beats_us.len() >= 3
            && audio.beats_us.windows(2).all(|pair| pair[0] < pair[1])
            && audio.beats_us.last().is_some_and(|time| *time < decoded_duration_us)
    });
    AudioProfile::Measured {
        decoded_duration_us,
        // Allow a small amount of codec padding, but expose mismatched duration.
        duration_matches_source: probe.media.duration_us.map(|duration| duration.abs_diff(decoded_duration_us) <= 100_000),
        integrated_lufs: audio.integrated_lufs.filter(|lufs| lufs.is_finite()),
        bpm,
        beat_count: if bpm.is_some() { audio.beats_us.len() } else { 0 },
    }
}

/// Bounded numeric summary. No paths, asset identifiers, fingerprints or pictures.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceProfile {
    /// Probed source duration in microseconds, when available.
    pub source_duration_us: Option<u64>,
    /// Time between grid samples in microseconds, shared by every range.
    pub sample_interval_us: u64,
    /// Whether the grid covers the known source duration.
    pub coverage: Coverage,
    /// Statistics across all sampled time, including dark and frozen stretches.
    pub overall: Pace,
    /// Early, middle and late thirds of the observed time, if at least three
    /// samples exist. A cut at a dividing instant belongs to the later third.
    pub thirds: Option<[Pace; 3]>,
    /// Total number of candidate shots, including the opening one.
    pub shot_count: usize,
    /// Whole shots, never split at the boundaries of the thirds.
    pub shot_lengths_us: ShotLengthsUs,
    /// Separate meter and pulse evidence, absent in older visual-only summaries.
    #[serde(default)]
    pub audio: AudioProfile,
    /// Whole observed RGB/luma statistics; missing in older profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<VisualToneSummary>,
}

impl ReferenceProfile {
    /// Smaller is closer on the coarse decoded-code-value scale. Never compare
    /// incomplete grids, missing statistics or mismatched sample counts.
    pub fn tone_distance(&self, other: &Self) -> Option<u16> {
        if self.coverage != Coverage::FullGrid || other.coverage != Coverage::FullGrid {
            return None;
        }
        let a = self.tone.as_ref().filter(|tone| tone.valid_for(self.overall.sample_count))?;
        let b = other.tone.as_ref().filter(|tone| tone.valid_for(other.overall.sample_count))?;
        Some(u16::from(a.mean_frame_luma.abs_diff(b.mean_frame_luma))
            + u16::from(a.mean_frame_contrast.abs_diff(b.mean_frame_contrast))
            + u16::from(a.mean_rgb_spread.abs_diff(b.mean_rgb_spread)))
    }

    /// Conservative duration cap for a local silent rough cut. Reject
    /// incomplete or sparse evidence instead of inventing a reference style.
    pub fn rough_cut_cap_seconds(&self) -> Result<f64, String> {
        if self.coverage != Coverage::FullGrid
            || self.source_duration_us != Some(self.overall.end_us)
            || self.overall.start_us != 0
            || self.overall.sample_count < 3
            || self.shot_count < 2
            || self.shot_lengths_us.median == 0
        {
            return Err("参考片节奏尚无完整且足够的切镜证据，请重新分析参考片。".into());
        }
        Ok((self.shot_lengths_us.median as f64 / 1_000_000.0).clamp(0.5, 4.0))
    }
}

/// Run on a worker using a dedicated reference cache workspace outside the
/// edited project. The material index maintains its usual local cache there.
/// Call [`summarize`] directly when both records are already available.
pub fn analyze(
    workspace: &Path,
    asset_id: &str,
    source: &Path,
    cancel: &AtomicBool,
) -> Result<ReferenceProfile, String> {
    let (visual, _) = material_index::analyze_visual(workspace, asset_id, source, cancel)?;
    let probe = material_index::cached_probe(workspace, asset_id, source)
        .ok_or("reference probe changed or unavailable")?;
    if cancel.load(Ordering::Relaxed) {
        return Err("material analysis cancelled".into());
    }
    summarize(&probe, &visual)
}

/// Summarize all indexed shots without reading files or using the bounded
/// thumbnail pack or director shortlist. Reject mismatched or broken evidence.
pub fn summarize(probe: &ProbeRecord, visual: &VisualRecord) -> Result<ReferenceProfile, String> {
    if probe.index_version != visual.index_version
        || probe.asset_id != visual.asset_id
        || probe.source_sha256.is_empty()
        || probe.source_sha256 != visual.source_sha256
    {
        return Err("reference evidence does not match the probe".into());
    }
    let interval = visual.sample_interval_us;
    let shots = &visual.shots;
    if probe.media.dimensions.is_none() || interval == 0 || shots.is_empty() {
        return Err("reference has no usable video samples".into());
    }

    let start = shots[0].start_us;
    let mut end = start;
    let mut lengths = Vec::with_capacity(shots.len());
    for shot in shots {
        if shot.start_us != end || shot.end_us <= end || !(end - start).is_multiple_of(interval) {
            return Err("invalid reference shot ranges".into());
        }
        lengths.push(shot.end_us - end);
        end = shot.end_us;
    }
    let span = end - start;
    let duration = probe.media.duration_us;
    if span.div_ceil(interval) != visual.sample_count || duration.is_some_and(|d| end > d) {
        return Err("inconsistent reference sample grid".into());
    }
    let coverage = match duration {
        None => Coverage::UnknownDuration,
        Some(d) if start == 0 && end == d => Coverage::FullGrid,
        Some(_) => Coverage::Partial,
    };

    // Decoder::next_paced records the target grid time. Count instants before
    // each edge, so fractional thirds neither duplicate nor drop a sample.
    let samples_before = |at: u64| (at - start).div_ceil(interval);
    let cuts_before = |at| shots[1..].partition_point(|shot| shot.start_us < at);
    let pace = |start_us, end_us| {
        let cut_count = cuts_before(end_us) - cuts_before(start_us);
        Pace {
            start_us,
            end_us,
            sample_count: samples_before(end_us) - samples_before(start_us),
            cut_count,
            cuts_per_minute: cut_count as f64 * 60_000_000.0 / (end_us - start_us) as f64,
        }
    };
    let thirds = (visual.sample_count >= 3).then(|| {
        let a = start + span.div_ceil(3);
        let b = end - span / 3;
        [pace(start, a), pace(a, b), pace(b, end)]
    });

    lengths.sort_unstable();
    let n = lengths.len();
    Ok(ReferenceProfile {
        source_duration_us: duration,
        sample_interval_us: interval,
        coverage,
        overall: pace(start, end),
        thirds,
        shot_count: n,
        audio: summarize_audio(probe, None),
        tone: visual.tone_summary.as_ref().filter(|tone| tone.valid_for(visual.sample_count)).cloned(),
        shot_lengths_us: ShotLengthsUs {
            min: lengths[0],
            p25: lengths[n.div_ceil(4) - 1],
            median: lengths[(n - 1) / 2].midpoint(lengths[n / 2]),
            mean: span / n as u64,
            p75: lengths[n - n / 4 - 1],
            max: lengths[n - 1],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material_index::{QualityFlag, ShotEvidence};
    use serde_json::json;

    #[test]
    fn reference_audio_reports_only_valid_first_stream_evidence() {
        let (mut probe, visual) = records(&[2_000_000, 2_000_000]);
        assert_eq!(summarize_audio(&probe, None), AudioProfile::NoAudio);
        probe.media.audio_streams = vec![2, 4];
        assert_eq!(summarize_audio(&probe, None), AudioProfile::Unavailable);
        let mut evidence = AudioEvidence {
            stream: Some(2), duration_us: Some(4_030_000), integrated_lufs: Some(-21.0),
            sample_peak: Some(0.5), suspect_samples: 0, bpm: Some(120.0),
            beats_us: vec![500_000, 1_000_000, 1_500_000],
        };
        let mut profile = summarize(&probe, &visual).unwrap();
        profile.audio = summarize_audio(&probe, Some(&evidence));
        assert_eq!(profile.audio, AudioProfile::Measured {
            decoded_duration_us: 4_030_000, duration_matches_source: Some(true),
            integrated_lufs: Some(-21.0), bpm: Some(120.0), beat_count: 3,
        });
        let json = serde_json::to_value(&profile).unwrap();
        assert_eq!(json["audio"]["status"], "measured");
        assert_eq!(json["audio"]["beatCount"], 3);
        assert!(json["audio"].get("beatsUs").is_none());
        let cap = profile.rough_cut_cap_seconds();
        evidence.beats_us = vec![500_000, 500_000, 1_500_000];
        evidence.duration_us = Some(2_000_000);
        evidence.integrated_lufs = Some(f64::NAN);
        profile.audio = summarize_audio(&probe, Some(&evidence));
        assert_eq!(profile.audio, AudioProfile::Measured {
            decoded_duration_us: 2_000_000, duration_matches_source: Some(false),
            integrated_lufs: None, bpm: None, beat_count: 0,
        });
        assert_eq!(profile.rough_cut_cap_seconds(), cap);
        evidence.stream = Some(4);
        assert_eq!(summarize_audio(&probe, Some(&evidence)), AudioProfile::Unavailable);
    }

    #[test]
    fn local_reference_pace_requires_full_coverage_and_has_bounded_caps() {
        let (probe, visual) = records(&[1_000_000, 2_000_000]);
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.rough_cut_cap_seconds(), Ok(1.5));
        let mut partial = profile.clone();
        partial.coverage = Coverage::Partial;
        assert!(partial.rough_cut_cap_seconds().is_err());
        let mut sparse = profile.clone();
        sparse.shot_count = 1;
        assert!(sparse.rough_cut_cap_seconds().is_err());
        let (probe, visual) = records(&[5_000_000, 6_000_000]);
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.rough_cut_cap_seconds(), Ok(4.0));
    }

    fn records(lengths_us: &[u64]) -> (ProbeRecord, VisualRecord) {
        let mut end = 0u64;
        let shots = lengths_us
            .iter()
            .map(|&length| {
                let start = end;
                end += length;
                ShotEvidence {
                    start_us: start,
                    end_us: end,
                    representative_us: start,
                    fingerprint: Some(42),
                }
            })
            .collect();
        let probe: ProbeRecord = serde_json::from_value(json!({
            "indexVersion": 2, "assetId": "private-id", "sourceSha256": "private-digest",
            "identity": {"bytes": 1, "sampleSha256": "test"},
            "media": {"durationUs": end, "dimensions": [1920, 1080], "audioStreams": []}
        }))
        .unwrap();
        let visual = VisualRecord {
            index_version: probe.index_version,
            asset_id: probe.asset_id.clone(),
            source_sha256: probe.source_sha256.clone(),
            sample_interval_us: 500_000,
            sample_count: end.div_ceil(500_000),
            shots,
            quality_flags: vec![],
            bright_luma_checked: true,
            low_edge_candidates: Some(Vec::new()),
            tone_summary: None,
        };
        (probe, visual)
    }

    #[test]
    fn tone_distance_requires_complete_real_samples_and_prefers_closer_values() {
        let (probe, mut visual) = records(&[2_000_000, 2_000_000]);
        let legacy = summarize(&probe, &visual).unwrap();
        assert!(legacy.tone.is_none());
        visual.tone_summary = Some(VisualToneSummary {
            sample_count: visual.sample_count, mean_frame_luma: 90,
            min_frame_luma: 20, max_frame_luma: 180,
            mean_frame_contrast: 120, mean_rgb_spread: 70,
        });
        let reference = summarize(&probe, &visual).unwrap();
        assert_eq!(reference.tone_distance(&reference), Some(0));
        assert_eq!(reference.tone_distance(&legacy), None);
        let mut close = reference.clone();
        close.tone.as_mut().unwrap().mean_frame_luma = 95;
        let mut far = reference.clone();
        far.tone.as_mut().unwrap().mean_frame_luma = 140;
        assert_eq!(reference.tone_distance(&close), Some(5));
        assert_eq!(reference.tone_distance(&far), Some(50));
        far.coverage = Coverage::Partial;
        assert_eq!(reference.tone_distance(&far), None);
        visual.tone_summary.as_mut().unwrap().sample_count += 1;
        assert!(summarize(&probe, &visual).unwrap().tone.is_none());
    }

    #[test]
    fn uses_the_whole_reference_including_a_short_final_window() {
        let mut lengths = vec![500_000; 100];
        lengths.push(10_250_000);
        let (probe, visual) = records(&lengths);
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.coverage, Coverage::FullGrid);
        assert_eq!(profile.shot_count, 101);
        assert_eq!(profile.shot_lengths_us.max, 10_250_000);
        assert_eq!(profile.overall.sample_count, 121);
        assert_eq!(profile.overall.cut_count, 100);
        let thirds = profile.thirds.unwrap();
        assert_eq!(thirds.map(|p| p.sample_count), [41, 40, 40]);
        assert_eq!(thirds.map(|p| p.cut_count), [40, 40, 20]);
        assert_eq!(thirds[2].end_us, 60_250_000);
    }

    #[test]
    fn counts_boundary_cuts_once_and_keeps_shot_lengths_intact() {
        let (probe, visual) = records(&[500_000, 1_500_000, 2_000_000, 2_000_000]);
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.overall.cuts_per_minute, 30.0);
        assert_eq!(profile.thirds.unwrap().map(|p| p.cut_count), [1, 1, 1]);
        assert_eq!(
            profile.shot_lengths_us,
            ShotLengthsUs {
                min: 500_000,
                p25: 500_000,
                median: 1_750_000,
                mean: 1_500_000,
                p75: 2_000_000,
                max: 2_000_000,
            }
        );
    }

    #[test]
    fn keeps_a_freeze_as_one_shot_and_serializes_only_statistics() {
        let (probe, mut visual) = records(&[10_000_000]);
        visual.quality_flags.push(QualityFlag {
            code: "freeze".into(),
            start_us: 0,
            end_us: 10_000_000,
        });
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.overall.cut_count, 0);
        assert_eq!(profile.shot_lengths_us.median, 10_000_000);
        let text = serde_json::to_string(&profile).unwrap();
        assert!(!text.contains("private") && !text.contains("fingerprint"));
        assert_eq!(
            serde_json::from_str::<ReferenceProfile>(&text).unwrap(),
            profile
        );
    }

    #[test]
    fn never_extrapolates_an_incomplete_grid() {
        let (mut probe, visual) = records(&[500_000, 500_000]);
        probe.media.duration_us = Some(60_000_000);
        let profile = summarize(&probe, &visual).unwrap();
        assert_eq!(profile.coverage, Coverage::Partial);
        assert_eq!(profile.overall.cuts_per_minute, 60.0);
        assert!(profile.thirds.is_none());
        probe.media.duration_us = None;
        assert_eq!(
            summarize(&probe, &visual).unwrap().coverage,
            Coverage::UnknownDuration
        );
    }

    #[test]
    fn rejects_stale_empty_discontinuous_or_inconsistent_evidence() {
        let (probe, mut visual) = records(&[500_000, 500_000]);
        visual.source_sha256.clear();
        assert!(summarize(&probe, &visual).is_err());
        visual.source_sha256.clone_from(&probe.source_sha256);
        visual.shots[1].start_us = 0;
        assert!(summarize(&probe, &visual).is_err());
        visual.shots[1].start_us = 500_000;
        visual.sample_count = 1;
        assert!(summarize(&probe, &visual).is_err());
        visual.shots.clear();
        assert!(summarize(&probe, &visual).is_err());
    }

    #[test]
    fn cancellation_precedes_any_cache_or_source_access() {
        let result = analyze(Path::new(""), "ref", Path::new(""), &AtomicBool::new(true));
        assert_eq!(result.unwrap_err(), "material analysis cancelled");
    }
}
