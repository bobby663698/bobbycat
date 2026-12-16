// SPDX-License-Identifier: AGPL-3.0-or-later

//! Windows narration with one independently editable clip per nonempty line.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use concat_host::media;
use concat_project::Command;
use concat_project::model::{MediaOrigin, Timeline, TrackRole};
use concat_speech::JobStage;
use concat_speech::tts::{Family, SYSTEM_ID, SpeakRequest};

use super::Studio;
use crate::host::{on_ui_in_project, project_epoch, spawn_long_in_project};
use crate::i18n::t;
use crate::panes::pace::{Pace, Stage};

fn paragraphs(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

// Find room for all takes together. The generic auto-placement command
// cannot see the editor's lane locks and also considers muted tracks.
fn narration_track(
    timeline: &Timeline,
    start: f64,
    duration: f64,
    locked: impl Fn(&str) -> bool,
) -> Option<String> {
    [Some(TrackRole::AudioA), Some(TrackRole::AudioB), None]
        .into_iter()
        .find_map(|role| {
            timeline
                .tracks
                .iter()
                .find(|track| {
                    track.role == role
                        && !track.muted
                        && !locked(&track.id)
                        && timeline.is_free(&track.id, start, duration, &[])
                })
                .map(|track| track.id.clone())
        })
}

// A cancelled or stale worker must not leave unreferenced takes behind.
// Only paths just created by the exclusive Windows WAV writer enter this list.
#[derive(Default)]
struct PendingTakes(Vec<String>);

impl Drop for PendingTakes {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Studio {
    pub(crate) fn narrate_by_line(&mut self, slot: &Arc<concat_host::SingleFlight>) {
        if self.speech.running || self.speech.family != Family::System {
            return;
        }
        let lines = paragraphs(&self.speech.text);
        if lines.is_empty() {
            self.speech.message = t("speech.nothingToReadYet");
            return;
        }
        let Some(voice) = self.speech.offered().get(self.speech.voice).map(|v| v.id) else {
            self.speech.message = t("speech.noVoiceRead");
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let project = session.path().to_owned();
        let timeline = self.timeline().id.clone();
        let start = self
            .speech
            .clip
            .as_ref()
            .and_then(|id| self.clip(id))
            .map_or(f64::from(self.playhead), |clip| clip.start);
        let speed = self.speech.speed;
        let speech = Arc::clone(&self.host.speech);
        let dirs = self.host.dirs.clone();
        let Ok(job) = slot.begin("narration") else {
            self.speech.message = "正在结束上一段配音，请稍后重试。".to_owned();
            return;
        };
        self.prefs.tts_voice = Some(voice);
        self.prefs.save(&dirs);
        self.speech.message.clear();
        self.speech.running = true;
        let count = lines.len() as f32;
        self.speech.pace = Pace::new(vec![(Stage::Working, count)]);
        let epoch = project_epoch();
        let worker_cancel = job.cancel_handle();
        spawn_long_in_project(
            move || {
                let mut pending = PendingTakes::default();
                let mut items = Vec::with_capacity(lines.len());
                for (index, text) in lines.into_iter().enumerate() {
                    if worker_cancel.load(Ordering::Acquire) || project_epoch() != epoch {
                        return Err("已取消分段配音。".to_owned());
                    }
                    let ticket = Arc::clone(&worker_cancel);
                    on_ui_in_project(epoch, move |studio, _, _| {
                        if !ticket.load(Ordering::Acquire) {
                            studio.speech.pace.report(JobStage::Working {
                                done: index as f32 / count,
                                next: (index + 1) as f32 / count,
                            });
                        }
                    });
                    let request = SpeakRequest {
                        model_id: SYSTEM_ID.to_owned(),
                        voice,
                        reference: None,
                        text,
                        speed,
                        project: project.clone(),
                    };
                    let spoken = speech.speak(&dirs, &request, |_| {})?;
                    pending.0.push(spoken.path.clone());
                    let mut item = media::probe(&spoken.path)?.to_new_media();
                    item.origin = Some(MediaOrigin::Speech);
                    items.push(item);
                }
                Ok((pending, items))
            },
            move |studio, _, _, result| {
                if job.cancelled() {
                    return;
                }
                studio.speech.running = false;
                let (mut pending, items) = match result {
                    Ok(takes) if studio.timeline().id == timeline => takes,
                    Ok(_) => {
                        studio.notify("时间线已切换，未添加配音。", true);
                        return;
                    }
                    Err(error) => {
                        if !studio.speech.open {
                            studio.notify(&error, true);
                        }
                        studio.speech.message = error;
                        return;
                    }
                };
                const GESTURE: &str = "narrate-by-line";
                let mut media_ids = Vec::with_capacity(items.len());
                studio.flush_commit();
                studio.last_commit = None;
                let Some(session) = studio.session.as_mut() else {
                    return;
                };
                session.end_gesture();
                let placed = (|| {
                    let duration = items.iter().map(|item| item.duration).sum::<Option<f64>>();
                    for item in items {
                        let id = studio.apply_within(GESTURE, Command::AddMedia { item })?;
                        media_ids.push(id);
                    }
                    let track_id = duration
                        .and_then(|seconds| {
                            narration_track(studio.timeline(), start, seconds, |id| studio.locked(id))
                        })
                        .or_else(|| studio.apply_within(GESTURE, Command::AddTrack { bottom: true }))?;
                    studio.apply_within(
                        GESTURE,
                        Command::AddClipsInSequence {
                            media_ids: media_ids.clone(),
                            track_id: Some(track_id),
                            start,
                            ripple: false,
                        },
                    )
                })();
                // Any takes already in the bin belong to the project, even
                // if a later edit was refused.
                pending.0.drain(..media_ids.len());
                studio.session.as_mut().unwrap().end_gesture();
                if let Some(id) = placed {
                    studio.close_source();
                    studio.selection = vec![id];
                    studio.speech.open = false;
                    studio.notify(&t("speech.voiceAddedTimeline"), false);
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{Clip, ClipKind, Track};

    #[test]
    fn narration_needs_one_unmuted_unlocked_track_free_for_the_whole_batch() {
        let mut timeline = Timeline::default();
        for (id, role) in [
            ("free", None),
            ("b", Some(TrackRole::AudioB)),
            ("a", Some(TrackRole::AudioA)),
        ] {
            timeline.tracks.push(Track {
                id: id.into(),
                role,
                ..Track::default()
            });
        }
        let pick = |timeline: &Timeline, locked: &str| {
            narration_track(timeline, 1.0, 4.0, |id| id == locked)
        };
        assert_eq!(pick(&timeline, "").as_deref(), Some("a"));
        assert_eq!(pick(&timeline, "a").as_deref(), Some("b"));
        timeline.tracks[2].muted = true;
        assert_eq!(pick(&timeline, "").as_deref(), Some("b"));
        timeline.clips.push(Arc::new(Clip::blank(
            "later", "b", ClipKind::Audio, "later", 4.0, 2.0,
        )));
        assert_eq!(pick(&timeline, "").as_deref(), Some("free"));
        assert_eq!(pick(&timeline, "free"), None);
    }

    #[test]
    fn chinese_lines_keep_punctuation_and_skip_blank_takes() {
        assert_eq!(
            paragraphs("  开场。\r\n \n第二句，别抢拍！\n第三段。 "),
            ["开场。", "第二句，别抢拍！", "第三段。"]
        );
        assert!(paragraphs(" \t\n\r\n").is_empty());
    }
}
