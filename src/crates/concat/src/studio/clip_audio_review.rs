// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use concat_media::audio::AudioMeasurement;
use concat_host::material_index::{self, SourceIdentity};

const TARGET_LUFS: f64 = -16.0;
const PEAK_CEILING_DBTP: f64 = -1.0;

#[derive(Debug)]
struct GainPlan {
    volume: f64,
    adjustment_db: f64,
    predicted_lufs: f64,
    predicted_peak_dbtp: f64,
}

fn gain_plan(volume: f64, measured: &AudioMeasurement) -> Option<GainPlan> {
    let lufs = measured.integrated_lufs.filter(|v| v.is_finite())?;
    let true_peak = measured.true_peak.filter(|v| v.is_finite() && *v >= 0.0)?;
    // FFmpeg metadata rounds the linear value to 0.001. Keep an upper bound.
    let peak = measured.sample_peak.max(true_peak + 0.001);
    if !volume.is_finite() || volume <= 0.0 || !peak.is_finite() || peak <= 0.0 {
        return None;
    }
    let target_db = TARGET_LUFS - lufs;
    let peak_limit_db = PEAK_CEILING_DBTP - 20.0 * peak.log10();
    let volume_limit_db = 20.0 * (4.0 / volume).log10();
    let adjustment_db = target_db.min(peak_limit_db).min(6.0).min(volume_limit_db);
    let next = volume * 10_f64.powf(adjustment_db / 20.0);
    if !next.is_finite() || next <= 0.0 || adjustment_db.abs() < 0.05 {
        return None;
    }
    Some(GainPlan {
        volume: next,
        adjustment_db,
        predicted_lufs: lufs + adjustment_db,
        predicted_peak_dbtp: 20.0 * peak.log10() + adjustment_db,
    })
}

/// All clips sharing a mix apply the same multiplier. Using the largest
/// current volume enforces the per-clip cap for the entire group.
fn group_gain_plan(volumes: &[f64], measured: &AudioMeasurement) -> Option<(GainPlan, Vec<f64>)> {
    if volumes.is_empty() || volumes.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return None;
    }
    let largest = volumes.iter().copied().reduce(f64::max)?;
    let plan = gain_plan(largest, measured)?;
    let multiplier = plan.volume / largest;
    Some((plan, volumes.iter().map(|v| v * multiplier).collect()))
}

fn plain_clip_for_gain(clip: &Clip) -> bool {
    matches!(clip.kind, model::ClipKind::Audio | model::ClipKind::Video)
        && clip.muted != Some(true)
        && clip.volume.is_finite() && clip.volume > 0.0
        && !clip.is_keyed(model::KeyProperty::Volume)
        && clip.speed == 1.0 && clip.speed_curve.is_none()
        && clip.filters.is_empty() && clip.voice.is_none()
        && clip.enhanced.is_none() && clip.clap_audio().is_none()
        && !clip.extra.contains_key("reverse")
}

// Flattening can produce clips from nested or substituted media. A matching
// timeline interval alone cannot establish which editable audio source it is.
fn same_audio_source(flat: &concat_export::ExportClip, clip: &Clip, project: &concat_project::Project) -> bool {
    let kind_matches = matches!((flat.kind, clip.kind),
        (concat_export::ClipKind::Audio, model::ClipKind::Audio)
        | (concat_export::ClipKind::Video, model::ClipKind::Video));
    kind_matches && flat.audio_stream == clip.audio_stream
        && project.media_by_id(&clip.media_id).is_some_and(|media| media.path == flat.path)
}

fn gain_detail(plan: &GainPlan) -> String {
    let GainPlan { adjustment_db, predicted_lufs, predicted_peak_dbtp, .. } = plan;
    match crate::i18n::current().as_str() {
        "zh-Hans" => format!("建议 {adjustment_db:+.1} dB · 预计 {predicted_lufs:.1} LUFS / {predicted_peak_dbtp:.1} dBTP（目标 -16 LUFS；编码前真峰值估计与增益受限）"),
        "zh-TW" => format!("建議 {adjustment_db:+.1} dB · 預估 {predicted_lufs:.1} LUFS / {predicted_peak_dbtp:.1} dBTP（目標 -16 LUFS；編碼前真峰值估計與增益受限）"),
        _ => format!("Suggested {adjustment_db:+.1} dB · estimated {predicted_lufs:.1} LUFS / {predicted_peak_dbtp:.1} dBTP (-16 LUFS target; estimated pre-encode peak and gain limited)"),
    }
}

fn mix_title() -> String {
    match crate::i18n::current().as_str() {
        "zh-Hans" => "测量同期混音",
        "zh-TW" => "測量同期混音",
        _ => "Measure mix over clip",
    }
    .to_owned()
}

fn mix_scope() -> String {
    match crate::i18n::current().as_str() {
        "zh-Hans" => "测量同期未静音轨道和处理层的编码前采样峰值、估计真峰值和综合响度。未计入区间开始前的回声、混响等历史，可能漏报峰值。",
        "zh-TW" => "測量同期未靜音軌道和處理層的編碼前取樣峰值、估計真峰值與整合響度。未計入區間開始前的回聲、殘響等歷史，可能漏報峰值。",
        _ => "Pre-encode sample peak, estimated true peak and integrated loudness of audible tracks and layers. Effects start fresh here, so earlier echo or reverb tails can be missed.",
    }.to_owned()
}

#[derive(Default)]
pub(crate) struct ClipAudioReview {
    mix: bool,
    // The dialog edits one shared choice before requesting a rescan.
    mix_choice: ModelRc<bool>,
    target: Option<String>,
    ticket: u64,
    revision: u64,
    busy: bool,
    failed: bool,
    result: Option<AudioMeasurement>,
    normalization_targets: Vec<String>,
    normalization_sources: Vec<(std::path::PathBuf, SourceIdentity)>,
}

impl Studio {
    pub(super) fn clip_audio_review_data(&self) -> ClipAudioReviewData {
        let review = &self.clip_audio_review;
        let Some(id) = review.target.as_ref() else {
            return ClipAudioReviewData::default();
        };
        let stale = review.revision != self.edit_revision();
        let time = |seconds: f64| frames_timecode(seconds as f32, self.frame_rate());
        let clip = self.clip(id);
        let mut data = ClipAudioReviewData {
            open: true,
            mix_choice: review.mix_choice.clone(),
            mix_label: mix_title().into(),
            title: if review.mix {
                mix_title()
            } else {
                t("clipAudioReview.title")
            }
            .into(),
            scope: if review.mix {
                mix_scope()
            } else {
                t("clipAudioReview.scope")
            }
            .into(),
            busy: review.busy,
            name: clip.map_or_else(SharedString::default, |clip| clip.name.as_str().into()),
            range: clip.map_or_else(SharedString::default, |clip| {
                format!(
                    "{} – {}",
                    time(clip.start),
                    time(clip.start + clip.duration)
                )
                .as_str()
                .into()
            }),
            status: if review.busy {
                t("clipAudioReview.measuring")
            } else if stale {
                t("clipAudioReview.stale")
            } else if review.failed {
                t("clipAudioReview.failed")
            } else {
                String::new()
            }
            .as_str()
            .into(),
            normalize_label: match (review.mix, crate::i18n::current().as_str()) {
                (true, "zh-Hans") => "应用同期混音增益",
                (true, "zh-TW") => "套用同期混音增益",
                (true, _) => "Apply mix gain",
                (false, "zh-Hans") => "应用建议增益",
                (false, "zh-TW") => "套用建議增益",
                (false, _) => "Apply suggested gain",
            }.into(),
            ..Default::default()
        };
        if let Some((_, plan)) = self.normalization_offer() {
            let detail = gain_detail(&plan);
            data.normalize_detail = if review.mix {
                let count = review.normalization_targets.len();
                match crate::i18n::current().as_str() {
                    "zh-Hans" => format!("{count} 个完整片段等比例增益，保持相对音量 · {detail}"),
                    "zh-TW" => format!("{count} 個完整片段等比例增益，保持相對音量 · {detail}"),
                    _ => format!("{count} whole clips, equal gain preserves relative levels · {detail}"),
                }.into()
            } else { detail.into() };
            data.normalize_ready = true;
        }
        if !stale && let Some(result) = review.result.as_ref() {
            let mut peak = if result.sample_peak > 0.0 {
                format!("{:.2} dBFS", 20.0 * result.sample_peak.log10())
            } else {
                t("clipAudioReview.silence")
            };
            if let Some(true_peak) = result.true_peak.filter(|v| *v > 0.0) {
                peak.push_str(&format!(" / {:.2} dBTP", 20.0 * true_peak.log10()));
            }
            let loudness = result.integrated_lufs.map_or_else(
                || t("clipAudioReview.unavailable"),
                |lufs| format!("{lufs:.1} LUFS"),
            );
            data.peak = peak.as_str().into();
            data.loudness = loudness.as_str().into();
            data.suspect = tf(
                "clipAudioReview.suspect",
                &[&result.suspect_samples, &result.clipping_runs],
            )
            .as_str()
            .into();
            data.rows = ModelRc::new(VecModel::from(
                result
                    .spans
                    .iter()
                    .map(|span| {
                        let row = format!("{} – {}", time(span.start), time(span.end));
                        SharedString::from(row.as_str())
                    })
                    .collect::<Vec<_>>(),
            ));
        }
        data
    }

    pub(crate) fn measure_clip_audio(&mut self, id: &str) {
        self.scan_audio(id, false);
    }

    fn scan_audio(&mut self, id: &str, mix: bool) {
        self.flush_commit();
        let Some((clip, session)) = self.clip(id).zip(self.session.as_ref()) else {
            return;
        };
        let Some(track) = self
            .timeline()
            .tracks
            .iter()
            .position(|track| track.id == clip.track_id)
        else {
            return;
        };
        let (from, to) = (clip.start, clip.start + clip.duration);
        let mut clips = session.flattened_clips();
        let (clips, buses, normalization_targets) = if mix {
            use concat_export::ClipKind;
            clips.retain(|c| !c.muted && c.start < to && c.start + c.duration > from);
            let buses = concat_export::audio_buses(&clips);
            clips.retain(|c| {
                c.kind == ClipKind::Audio
                    || (c.kind == ClipKind::Video && c.has_audio.unwrap_or(true))
            });
            // A common linear gain can only make the measured mix predictable
            // if every contributing clip is wholly inside the reviewed range,
            // maps uniquely to a model clip, and has no bus/effect processing.
            let targets = if buses.is_empty() {
                let mut ids = Vec::new();
                let mut valid = true;
                for flat in &clips {
                    let Some(lane) = self.timeline().tracks.get(flat.track) else {
                        valid = false; break;
                    };
                    let mut matching = self.timeline().clips.iter().filter(|c| {
                        c.track_id == lane.id && c.start == flat.start
                            && c.duration == flat.duration && c.source_start == flat.source_start
                    });
                    let Some(candidate) = matching.next() else { valid = false; break; };
                    if matching.next().is_some() || !plain_clip_for_gain(candidate)
                        || !same_audio_source(flat, candidate, session.project())
                        || flat.volume != candidate.volume || !flat.filter_chain.is_empty()
                        || flat.start < from || flat.start + flat.duration > to
                        || ids.contains(&candidate.id)
                        || self.locked(&candidate.track_id) || session.property_locked(&candidate.id, "volume")
                    { valid = false; break; }
                    ids.push(candidate.id.clone());
                }
                if valid { ids } else { Vec::new() }
            } else { Vec::new() };
            (clips, buses, targets)
        } else {
            let mut matching = clips.into_iter().filter(|c| {
                c.track == track
                    && c.start == from
                    && c.duration == clip.duration
                    && c.source_start == clip.source_start
            });
            let Some(flat) = matching.next() else {
                self.notify(&t("clipAudioReview.failed"), true);
                return;
            };
            let can_offer = matching.next().is_none() && plain_clip_for_gain(clip) && !flat.muted
                && same_audio_source(&flat, clip, session.project())
                && flat.volume == clip.volume && flat.filter_chain.is_empty();
            (if flat.muted { Vec::new() } else { vec![flat] }, Vec::new(), if can_offer { vec![id.to_owned()] } else { Vec::new() })
        };
        let ticket = self.clip_audio_review.ticket.wrapping_add(1);
        self.clip_audio_review = ClipAudioReview {
            mix,
            mix_choice: ModelRc::new(VecModel::from(vec![mix])),
            target: Some(id.to_owned()),
            ticket,
            revision: self.edit_revision(),
            busy: true,
            failed: false,
            result: None,
            normalization_targets: normalization_targets.clone(),
            normalization_sources: Vec::new(),
        };
        crate::host::spawn_long_in_project(
            move || {
                let pieces: Vec<_> = clips.iter().flat_map(concat_export::audio_pieces).collect();
                let before = if !normalization_targets.is_empty() && pieces.len() == normalization_targets.len() {
                    pieces.iter().map(|piece| {
                        material_index::file_identity(&piece.path).ok().map(|identity| (piece.path.clone(), identity))
                    }).collect::<Option<Vec<_>>>()
                } else { None };
                let result = concat_media::audio::measure_mix(&pieces, &buses, from, to)?;
                let sources = before.filter(|sources| sources.iter().all(|(path, identity)| {
                    material_index::file_identity(path).ok().as_ref() == Some(identity)
                })).unwrap_or_default();
                Ok::<_, concat_media::Error>((result, sources))
            },
            move |studio, _, _, result| {
                let review = &mut studio.clip_audio_review;
                if review.ticket == ticket && review.target.is_some() {
                    review.busy = false;
                    review.failed = result.is_err();
                    let (report, sources) = result.ok().map_or((None, Vec::new()), |(report, sources)| {
                        (Some(report), sources)
                    });
                    review.result = report;
                    review.normalization_sources = sources;
                }
            },
        );
    }

    fn normalization_offer(&self) -> Option<(Vec<Command>, GainPlan)> {
        let review = &self.clip_audio_review;
        if review.busy || review.revision != self.edit_revision()
            || review.normalization_sources.len() != review.normalization_targets.len()
            || review.normalization_sources.is_empty()
        {
            return None;
        }
        let session = self.session.as_ref()?;
        let mut volumes = Vec::new();
        for id in &review.normalization_targets {
            let clip = self.clip(id)?;
            if !plain_clip_for_gain(clip) || self.locked(&clip.track_id)
                || session.property_locked(id, "volume")
            { return None; }
            volumes.push(clip.volume);
        }
        let (plan, next) = group_gain_plan(&volumes, review.result.as_ref()?)?;
        let commands = review.normalization_targets.iter().zip(next).map(|(id, volume)| {
            Command::UpdateClip { clip_id: id.clone(), patch: ClipPatch { volume: Some(volume), ..Default::default() } }
        }).collect();
        Some((commands, plan))
    }

    pub(crate) fn apply_clip_audio_gain(&mut self) {
        self.flush_commit();
        let Some((commands, _)) = self.normalization_offer() else { return; };
        if !self.clip_audio_review.normalization_sources.iter().all(|(path, identity)| {
            material_index::file_identity(path).ok().as_ref() == Some(identity)
        }) {
            self.clip_audio_review.normalization_sources.clear();
            self.notify(&t("clipAudioReview.stale"), true);
            return;
        }
        let Some(id) = self.clip_audio_review.target.clone() else { return; };
        let mix = self.clip_audio_review.mix;
        self.apply(Command::Batch { commands });
        self.scan_audio(&id, mix);
    }

    pub(crate) fn rescan_clip_audio(&mut self) {
        if !self.clip_audio_review.busy
            && let Some(id) = self.clip_audio_review.target.clone()
        {
            let mix = self
                .clip_audio_review
                .mix_choice
                .row_data(0)
                .unwrap_or(false);
            self.scan_audio(&id, mix);
        }
    }

    pub(crate) fn close_clip_audio_review(&mut self) {
        self.clip_audio_review.target = None;
    }

    pub(crate) fn locate_clip_audio(&mut self, index: i32) {
        if self.clip_audio_review.revision != self.edit_revision() {
            return;
        }
        let Some((id, start)) = self.clip_audio_review.target.clone().zip(
            self.clip_audio_review.result.as_ref().and_then(|report| {
                report
                    .spans
                    .get(usize::try_from(index).ok()?)
                    .map(|span| span.start)
            }),
        ) else {
            return;
        };
        self.close_clip_audio_review();
        self.selection = vec![id];
        self.seek(start as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(lufs: Option<f64>, peak: f64) -> AudioMeasurement {
        AudioMeasurement { integrated_lufs: lufs, sample_peak: peak, true_peak: Some(peak), ..Default::default() }
    }

    #[test]
    fn measured_gain_limits_sample_peak_and_boost_without_claiming_final_mix() {
        let exact = gain_plan(1.0, &measured(Some(-20.0), 0.4)).unwrap();
        assert!((exact.adjustment_db - 4.0).abs() < 1e-8);
        assert!((exact.predicted_lufs + 16.0).abs() < 1e-8);
        let peak_limited = gain_plan(1.0, &measured(Some(-25.0), 0.8)).unwrap();
        assert!((peak_limited.predicted_peak_dbtp + 1.0).abs() < 1e-8);
        assert!(peak_limited.predicted_lufs < -16.0);
        let boost_limited = gain_plan(1.0, &measured(Some(-35.0), 0.1)).unwrap();
        assert_eq!(boost_limited.adjustment_db, 6.0);
        let over_peak = gain_plan(1.0, &measured(Some(-12.0), 1.1)).unwrap();
        assert!(over_peak.adjustment_db < 0.0);
        assert!(over_peak.predicted_peak_dbtp <= -1.0);
        assert!(gain_plan(0.0, &measured(Some(-20.0), 0.5)).is_none());
        assert!(gain_plan(1.0, &measured(None, 0.0)).is_none());
        assert!(gain_plan(1.0, &measured(Some(f64::NAN), 0.5)).is_none());
        assert!(gain_plan(1.0, &measured(Some(-16.0), 0.4)).is_none());
    }

    #[test]
    fn gain_accounts_for_intersample_peak_and_missing_meter() {
        let mut measurement = measured(Some(-25.0), 0.6);
        measurement.true_peak = Some(0.95);
        let plan = gain_plan(1.0, &measurement).unwrap();
        assert!(plan.adjustment_db < 0.0);
        assert!(plan.predicted_peak_dbtp <= -1.0 + 1e-8);
        measurement.true_peak = None;
        assert!(gain_plan(1.0, &measurement).is_none());
    }

    #[test]
    fn measured_mix_gain_preserves_balance_and_limits_largest_clip() {
        let (plan, volumes) = group_gain_plan(&[0.5, 2.0], &measured(Some(-20.0), 0.8)).unwrap();
        assert!((volumes[1] / volumes[0] - 4.0).abs() < 1e-8);
        assert!((plan.predicted_peak_dbtp + 1.0).abs() < 1e-8);
        let (_, capped) = group_gain_plan(&[0.5, 3.5], &measured(Some(-30.0), 0.1)).unwrap();
        assert!((capped[1] - 4.0).abs() < 1e-8);
        assert!((capped[1] / capped[0] - 7.0).abs() < 1e-8);
        assert!(group_gain_plan(&[], &measured(Some(-20.0), 0.4)).is_none());
        assert!(group_gain_plan(&[1.0, f64::NAN], &measured(Some(-20.0), 0.4)).is_none());
    }

    #[test]
    fn measured_two_track_mix_gain_matches_actual_remeasurement() {
        use concat_media::audio::{AudioClip, measure_mix};
        let path = std::env::temp_dir().join(format!("bobbycat-r20-mix-{}.wav", std::process::id()));
        let rate = 48_000_u32;
        let frames = rate * 3;
        let data_len = frames * 4;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF"); bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt "); bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes()); bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes()); bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data"); bytes.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let sample = (std::f64::consts::TAU * 12_000.0 * f64::from(i) / f64::from(rate) + std::f64::consts::FRAC_PI_4).sin();
            let pcm = ((sample * 24_000.0) as i16).to_le_bytes();
            bytes.extend_from_slice(&pcm);
            bytes.extend_from_slice(&pcm);
        }
        std::fs::write(&path, bytes).unwrap();
        let first = AudioClip {
            path: path.clone(), stream: None, start: 0.0, duration: 3.0, source_start: 0.0,
            speed: 1.0, tempo: Vec::new(), preserve_pitch: true, volume: 1.1,
            volume_curve: Default::default(), fade_in: 0.0, fade_out: 0.0, filter_chain: String::new(),
        };
        let mut clips = [first.clone(), AudioClip { volume: 0.8, ..first }];
        let before = measure_mix(&clips, &[], 0.0, 3.0).unwrap();
        assert!(before.sample_peak > 0.9 && before.sample_peak < 1.0, "{before:?}");
        assert!(before.true_peak.unwrap() > before.sample_peak * 1.1, "{before:?}");
        assert!(before.integrated_lufs.is_some());
        let (plan, volumes) = group_gain_plan(&[clips[0].volume, clips[1].volume], &before).unwrap();
        for (clip, volume) in clips.iter_mut().zip(volumes) { clip.volume = volume; }
        let after = measure_mix(&clips, &[], 0.0, 3.0).unwrap();
        let actual_delta = 20.0 * (after.sample_peak / before.sample_peak).log10();
        assert!((actual_delta - plan.adjustment_db).abs() < 0.1, "{actual_delta}");
        assert!(after.sample_peak <= 10_f64.powf(-1.0 / 20.0) + 0.002);
        assert!(after.true_peak.unwrap() <= 10_f64.powf(-1.0 / 20.0) + 0.002);
        assert!((after.integrated_lufs.unwrap() - before.integrated_lufs.unwrap() - plan.adjustment_db).abs() < 0.2);
        assert!((clips[0].volume / clips[1].volume - 1.1 / 0.8).abs() < 1e-8);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn measured_gain_refuses_keyframed_or_retimed_audio() {
        let mut clip = Clip::blank("c1", "T4", model::ClipKind::Audio, "Voice", 0.0, 5.0);
        assert!(plain_clip_for_gain(&clip));
        clip.speed = 1.5;
        assert!(!plain_clip_for_gain(&clip));
        clip.speed = 1.0;
        clip.set_key(model::KeyProperty::Volume, 0.0, 1.0, concat_project::model::KeyEase::LINEAR);
        assert!(!plain_clip_for_gain(&clip));
    }
}
