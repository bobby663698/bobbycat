// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use concat_media::audio::AudioMeasurement;

#[derive(Default)]
pub(crate) struct ClipAudioReview {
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
        let Some(flat) = session.flattened_clips().into_iter().find(|exported| {
            exported.track == track
                && exported.start == from
                && exported.duration == clip.duration
                && exported.source_start == clip.source_start
        }) else {
            self.notify(&t("clipAudioReview.failed"), true);
            return;
        };
        let pieces = if flat.muted {
            Vec::new()
        } else {
            concat_export::audio_pieces(&flat)
        };
        let ticket = self.clip_audio_review.ticket.wrapping_add(1);
        self.clip_audio_review = ClipAudioReview {
            target: Some(id.to_owned()),
            ticket,
            revision: self.edit_revision(),
            busy: true,
            failed: false,
            result: None,
        };
        crate::host::spawn_long_in_project(
            move || concat_media::audio::measure_clips(&pieces, from, to),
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
            self.measure_clip_audio(&id);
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
