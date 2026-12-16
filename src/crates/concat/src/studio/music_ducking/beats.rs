// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{MusicDucking, stale_message};
use crate::i18n::{current, t};
use crate::studio::Studio;
use crate::ui::DuckingAction;
use concat_autoedit::beats::{self, Beat, Detector};
use concat_media::{AudioDecoder, AudioOptions, SampleFormat};
use concat_project::{Command, ducking, model::Clip};

pub(super) struct BeatPlan {
    revision: u64,
    timeline: String,
    target: Option<String>,
    bpm: f64,
    pub(super) rows: Vec<Beat>,
    voice_failed: bool,
}

fn words(zh: &str, tw: &str, en: &str) -> String {
    match current().as_str() {
        "zh-Hans" => zh,
        "zh-TW" => tw,
        _ => en,
    }
    .to_owned()
}

pub(super) fn beat_hint() -> String {
    words(
        "选配乐后可只加标记。选视频可建议剪点，避开原声、所选口播及字幕。",
        "選配樂後可只加標記。選影片可建議剪點，避開原聲、所選口播及字幕。",
        "Pick music for markers. Choose a video for cuts outside dialogue, narration and captions.",
    )
}

pub(super) fn beat_title() -> String {
    words("节拍剪辑", "節拍剪輯", "Cut to beat")
}

fn analyze(music: &Clip, path: &str) -> Result<(f64, Vec<f64>), String> {
    let (start, duration) = ducking::source_window(music);
    let options = AudioOptions {
        start: Some(start),
        duration: Some(duration),
        stream: music.audio_stream.map(|index| index as usize),
        rate: beats::RATE,
        channels: 1,
        format: SampleFormat::F32,
        ..Default::default()
    };
    let mut decoder = AudioDecoder::open(path, &options).map_err(|_| t("ducking.missing"))?;
    let mut detector = Detector::default();
    while let Some(packet) = decoder.next_f32().map_err(|_| t("ducking.missing"))? {
        detector.push(&packet);
    }
    detector.finish().ok_or_else(|| {
        words(
            "未检测到稳定节拍，请换一段配乐。",
            "未偵測到穩定節拍，請換一段配樂。",
            "No steady beat detected. Try a different music clip.",
        )
    })
}

impl BeatPlan {
    fn current(&self, studio: &Studio) -> bool {
        self.revision == studio.edit_revision() && self.timeline == studio.timeline().id
    }

    fn summary(&self) -> String {
        let warning = if self.voice_failed {
            words(
                "口播检测失败，仅标记。",
                "口播偵測失敗，僅標記。",
                "Speech detection failed. Markers only.",
            )
        } else {
            String::new()
        };
        let cuts = self.rows.iter().filter(|b| b.cut).count();
        format!(
            "{} {:.1} BPM · {} {} · {} {}  {warning}",
            words("平均", "平均", "Avg."),
            self.bpm,
            t("editorial.marker"),
            self.rows.len(),
            t("phone.split"),
            cuts
        )
    }
}

impl MusicDucking {
    pub(super) fn detect_beats(&mut self, studio: &mut Studio) {
        studio.flush_commit();
        self.beats = None;
        let clip = |index: usize| studio.clip(&self.clips.get(index)?.0).cloned();
        let Some(music) = self.music.and_then(clip) else {
            return;
        };
        let path = |clip: &Clip| {
            studio
                .project()
                .media_by_id(&clip.media_id)
                .map(|media| media.path.clone())
        };
        let Some(file) = path(&music) else {
            self.status = t("ducking.missing");
            return;
        };
        let target = self
            .target
            .and_then(|i| studio.clip(&self.videos.get(i)?.0))
            .cloned();
        if let Some(video) = &target {
            if video.id == music.id || studio.locked(&video.track_id) {
                self.status = words(
                    "请选择另一段未锁定的视频。",
                    "請選擇另一段未鎖定的影片。",
                    "Choose a different, unlocked video.",
                );
                return;
            }
        }
        let mut protected = beats::caption_spans(studio.timeline());
        let mut sources = Vec::new();
        if let Some(video) = &target {
            if studio.clip_has_sound(video) {
                sources.push((video.clone(), path(video)));
            }
            if let Some(voice) = self.voice.and_then(clip)
                && voice.id != video.id
                && voice.id != music.id
            {
                sources.push((voice.clone(), path(&voice)));
            }
        }
        let dirs = studio.host.dirs.clone();
        let revision = studio.edit_revision();
        let timeline = studio.timeline().id.clone();
        let rate = studio.timeline().video.rate();
        self.busy = true;
        self.status = words(
            "正在分析节拍与口播…",
            "正在分析節拍與口播…",
            "Analyzing beats and speech…",
        );
        crate::host::spawn_long_in_project(
            move || {
                let (bpm, times) = analyze(&music, &file)?;
                let mut voice_failed = false;
                if let Some(video) = &target {
                    let bounds = (
                        music.start.max(video.start),
                        (music.start + music.duration).min(video.start + video.duration),
                    );
                    for (voice, path) in sources {
                        let Ok(spans) =
                            super::detect_speech(&dirs, path.as_deref(), &voice, bounds)
                        else {
                            voice_failed = true;
                            break;
                        };
                        protected.extend(spans);
                    }
                }
                let target = target.filter(|_| !voice_failed);
                let rows = beats::plan(&music, &times, target.as_ref(), &protected, rate);
                Ok::<_, String>(BeatPlan {
                    revision,
                    timeline,
                    target: target.map(|video| video.id),
                    bpm: beats::timeline_bpm(&music, bpm),
                    rows,
                    voice_failed,
                })
            },
            |studio, _, _, result| {
                let current = result.as_ref().is_ok_and(|plan| plan.current(studio));
                let pane = &mut studio.music_ducking;
                pane.busy = false;
                pane.status = match result {
                    Ok(_) if !current => stale_message(),
                    Ok(plan) => {
                        let status = plan.summary();
                        pane.beats = Some(plan);
                        status
                    }
                    Err(error) => error,
                };
            },
        );
    }

    pub(super) fn edit_beat(&mut self, studio: &mut Studio, action: DuckingAction, index: usize) {
        let Some(plan) = self.beats.as_mut() else {
            return;
        };
        if !plan.current(studio) {
            self.beats = None;
            self.status = stale_message();
            return;
        }
        let Some(beat) = plan.rows.get_mut(index) else {
            return;
        };
        match action {
            DuckingAction::Locate => studio.seek(beat.at as f32),
            DuckingAction::ToggleCut if beat.can_cut => beat.cut = !beat.cut,
            DuckingAction::Remove => {
                plan.rows.remove(index);
            }
            _ => return,
        }
        self.status = plan.summary();
    }

    pub(super) fn beat_command(&mut self, studio: &Studio) -> Option<(Command, f64)> {
        let plan = self.beats.as_ref()?;
        if !plan.current(studio) {
            self.beats = None;
            self.status = stale_message();
            return None;
        }
        if let Some(id) = &plan.target
            && studio
                .clip(id)
                .is_none_or(|video| studio.locked(&video.track_id))
        {
            self.status = words(
                "请先解锁视频轨。",
                "請先解鎖影片軌。",
                "Unlock the video track first.",
            );
            return None;
        }
        let start = plan
            .rows
            .iter()
            .find(|beat| beat.cut)
            .or(plan.rows.first())?
            .at;
        let Some(command) = beats::command(
            studio.timeline(),
            &plan.rows,
            plan.target.as_deref(),
            &words("节拍", "節拍", "Beat"),
        ) else {
            self.status = words(
                "这些节拍已标记。",
                "這些節拍已標記。",
                "These beats are already marked.",
            );
            return None;
        };
        Some((command, (start - 1.0).max(0.0)))
    }
}
