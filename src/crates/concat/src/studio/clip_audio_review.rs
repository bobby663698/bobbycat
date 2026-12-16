// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use concat_media::audio::AudioMeasurement;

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
        "zh-Hans" => "测量同期未静音轨道和处理层的编码前采样峰值。未计入区间开始前的回声、混响等历史，可能漏报峰值。",
        "zh-TW" => "測量同期未靜音軌道和處理層的編碼前取樣峰值。未計入區間開始前的回聲、殘響等歷史，可能漏報峰值。",
        _ => "Pre-encode sample peak of audible tracks and layers. Effects start fresh here, so earlier echo or reverb tails can be missed.",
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
            ..Default::default()
        };
        if !stale && let Some(result) = review.result.as_ref() {
            let peak = if result.sample_peak > 0.0 {
                format!("{:.2} dBFS", 20.0 * result.sample_peak.log10())
            } else {
                t("clipAudioReview.silence")
            };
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
        let (clips, buses) = if mix {
            use concat_export::ClipKind;
            clips.retain(|c| !c.muted && c.start < to && c.start + c.duration > from);
            let buses = concat_export::audio_buses(&clips);
            clips.retain(|c| {
                c.kind == ClipKind::Audio
                    || (c.kind == ClipKind::Video && c.has_audio.unwrap_or(true))
            });
            (clips, buses)
        } else {
            let Some(flat) = clips.into_iter().find(|c| {
                c.track == track
                    && c.start == from
                    && c.duration == clip.duration
                    && c.source_start == clip.source_start
            }) else {
                self.notify(&t("clipAudioReview.failed"), true);
                return;
            };
            (if flat.muted { Vec::new() } else { vec![flat] }, Vec::new())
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
        };
        crate::host::spawn_long_in_project(
            move || {
                let pieces: Vec<_> = clips.iter().flat_map(concat_export::audio_pieces).collect();
                concat_media::audio::measure_mix(&pieces, &buses, from, to)
            },
            move |studio, _, _, result| {
                let review = &mut studio.clip_audio_review;
                if review.ticket == ticket && review.target.is_some() {
                    review.busy = false;
                    review.failed = result.is_err();
                    review.result = result.ok();
                }
            },
        );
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
