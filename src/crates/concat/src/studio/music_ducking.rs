// SPDX-License-Identifier: AGPL-3.0-or-later

//! Desktop controls for local speech detection and music ducking.

mod beats;

use super::Studio;
use crate::i18n::t;
use crate::ui::{DuckingAction, DuckingData, DuckingRange};
use beats::{BeatPlan, beat_hint, beat_title};
use concat_project::ducking::{self, Settings};
use concat_project::model::Clip;
use concat_project::{Command, Editor};
use slint::{ModelRc, SharedString, VecModel};

struct Proposal {
    revision: u64,
    timeline: String,
    music: Clip,
    document: serde_json::Value,
    bounds: (f64, f64),
    detected: Vec<(f64, f64)>,
    edited: Option<Vec<(f64, f64)>>,
}

impl Proposal {
    fn ranges(&self, settings: &Settings) -> Vec<(f64, f64)> {
        self.edited.clone().unwrap_or_else(|| {
            ducking::merge_spans(
                &self.detected,
                settings.merge_gap.max(settings.attack + settings.release),
            )
        })
    }

    fn current(&self, studio: &Studio) -> bool {
        self.revision == studio.edit_revision() && self.timeline == studio.project().active().id
    }
}

#[derive(Default)]
pub(crate) struct MusicDucking {
    open: bool,
    busy: bool,
    previewing: bool,
    clips: Vec<(String, SharedString)>,
    voice: Option<usize>,
    music: Option<usize>,
    inputs: [Option<String>; 4],
    status: String,
    proposal: Option<Proposal>,
    beat_mode: bool,
    videos: Vec<(String, SharedString)>,
    target: Option<usize>,
    beats: Option<BeatPlan>,
}

impl MusicDucking {
    fn selection_hint(&self) -> String {
        if self.beat_mode {
            beat_hint()
        } else if self.voice.is_some() && self.music.is_some() && self.voice != self.music {
            String::new()
        } else {
            select_message()
        }
    }

    pub(crate) fn data(&self) -> DuckingData {
        if !self.open {
            return DuckingData::default();
        }
        let ranges = self
            .proposal
            .as_ref()
            .zip(self.settings())
            .map(|(proposal, settings)| proposal.ranges(&settings))
            .unwrap_or_default();
        let mut voices: Vec<_> = self.clips.iter().map(|(_, name)| name.clone()).collect();
        if self.beat_mode {
            voices.insert(0, t("common.none").into());
        }
        let beat_rows = self
            .beats
            .iter()
            .flat_map(|plan| &plan.rows)
            .map(|beat| DuckingRange {
                start: format!("{:.3}", beat.at).into(),
                cut: beat.cut,
                can_cut: beat.can_cut,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        DuckingData {
            beat_mode: self.beat_mode,
            beat_title: beat_title().into(),
            voices: ModelRc::new(VecModel::from(voices)),
            videos: ModelRc::new(VecModel::from(
                std::iter::once(SharedString::from(t("editorial.marker")))
                    .chain(self.videos.iter().map(|(_, name)| name.clone()))
                    .collect::<Vec<_>>(),
            )),
            target: self.target.map_or(0, |index| index as i32 + 1),
            beat_rows: ModelRc::new(VecModel::from(beat_rows)),
            open: self.open,
            busy: self.busy,
            clips: ModelRc::new(VecModel::from(
                self.clips
                    .iter()
                    .map(|(_, name)| name.clone())
                    .collect::<Vec<_>>(),
            )),
            voice: self.voice.map_or(-1, |index| index as i32),
            music: self.music.map_or(-1, |index| index as i32),
            can_detect: self.music.is_some()
                && self.voice != self.music
                && (self.beat_mode || self.voice.is_some()),
            can_apply: !ranges.is_empty()
                || self
                    .beats
                    .as_ref()
                    .is_some_and(|plan| !plan.rows.is_empty()),
            status: self.status.as_str().into(),
            inputs: ModelRc::new(VecModel::from(
                self.inputs
                    .iter()
                    .zip(["12", "0.20", "0.50", "0.35"])
                    .map(|(value, fallback)| {
                        SharedString::from(value.as_deref().unwrap_or(fallback))
                    })
                    .collect::<Vec<_>>(),
            )),
            ranges: ModelRc::new(VecModel::from(
                ranges
                    .into_iter()
                    .map(|(start, end)| DuckingRange {
                        start: format!("{start:.3}").into(),
                        end: format!("{end:.3}").into(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            )),
        }
    }

    pub(crate) fn return_from_preview(&mut self) {
        if std::mem::take(&mut self.previewing) {
            self.open = true;
        }
    }

    fn open(&mut self, studio: &mut Studio) {
        if self.previewing {
            studio.close_source();
            self.return_from_preview();
            return;
        }
        if studio.session.is_none() {
            return;
        }
        if !self.busy {
            self.proposal = None;
            self.beats = None;
            self.beat_mode = false;
            self.videos = studio
                .timeline()
                .clips
                .iter()
                .filter(|clip| clip.kind == concat_project::model::ClipKind::Video)
                .map(|clip| {
                    let time =
                        crate::format::frames_timecode(clip.start as f32, studio.frame_rate());
                    (clip.id.clone(), format!("{} · {time}", clip.name).into())
                })
                .collect();
            self.target = self
                .videos
                .iter()
                .position(|(id, _)| studio.selection.contains(id));
            self.clips = studio
                .project()
                .active()
                .clips
                .iter()
                .filter(|clip| studio.clip_has_sound(clip))
                .map(|clip| {
                    let time =
                        crate::format::frames_timecode(clip.start as f32, studio.frame_rate());
                    (clip.id.clone(), format!("{} · {time}", clip.name).into())
                })
                .collect();
            let mut selected = studio
                .selection
                .iter()
                .filter_map(|id| self.clips.iter().position(|(clip_id, _)| clip_id == id));
            self.voice = selected.next();
            self.music = selected.next();
            self.status = self.selection_hint();
        }
        self.open = true;
    }

    fn detect(&mut self, studio: &mut Studio) {
        studio.flush_commit();
        self.proposal = None;
        let clip = |index: usize| studio.clip(&self.clips.get(index)?.0).cloned();
        let Some((voice, music)) = self
            .voice
            .zip(self.music)
            .filter(|(voice, music)| voice != music)
            .and_then(|(voice, music)| Some((clip(voice)?, clip(music)?)))
        else {
            self.status = select_message();
            return;
        };
        let Some(session) = studio.session.as_ref() else {
            return;
        };
        if studio.locked(&music.track_id) {
            self.status = message("ducking.locked", "The music track is locked.");
            return;
        }
        let project = studio.project();
        let readable = |clip: &Clip| {
            project
                .media_by_id(&clip.media_id)
                .filter(|media| std::path::Path::new(&media.path).is_file())
                .map(|media| media.path.clone())
        };
        let Some(path) = readable(&voice).filter(|_| readable(&music).is_some()) else {
            self.status = message("ducking.missing", "A media file could not be read.");
            return;
        };
        let bounds = (
            voice.start.max(music.start),
            (voice.start + voice.duration).min(music.start + music.duration),
        );
        if bounds.0 >= bounds.1 {
            self.status = message("ducking.unchanged", "No range needs ducking.");
            return;
        }

        let mut proposal = Proposal {
            revision: studio.edit_revision(),
            timeline: project.active().id.clone(),
            music,
            document: session.document(),
            bounds,
            detected: Vec::new(),
            edited: None,
        };
        let dirs = studio.host.dirs.clone();
        self.busy = true;
        self.status = message("ducking.working", "Detecting speech…");
        crate::host::spawn_long_in_project(
            move || {
                proposal.detected = detect_speech(&dirs, Some(&path), &voice, bounds)?;
                Ok::<_, String>(proposal)
            },
            |studio, _, _, result| {
                let current = result
                    .as_ref()
                    .is_ok_and(|proposal| proposal.current(studio));
                let pane = &mut studio.music_ducking;
                pane.busy = false;
                pane.status = match result {
                    Ok(_) if !current => stale_message(),
                    Ok(proposal) if proposal.detected.is_empty() => {
                        message("ducking.empty", "No speech was detected in the overlap.")
                    }
                    Ok(proposal) => {
                        pane.proposal = Some(proposal);
                        ready_message()
                    }
                    Err(error) => error,
                };
            },
        );
    }

    fn settings(&self) -> Option<Settings> {
        let parse = |index: usize, default: f64| {
            let value = match self.inputs[index].as_deref() {
                Some(text) => text.trim().replace(',', ".").parse::<f64>().ok()?,
                None => default,
            };
            (value.is_finite() && value >= 0.0).then_some(value)
        };
        let settings = Settings {
            reduction_db: parse(0, 12.0)?,
            attack: parse(1, 0.2)?,
            release: parse(2, 0.5)?,
            merge_gap: parse(3, 0.35)?,
        };
        (settings.attack > 0.0 && settings.release > 0.0).then_some(settings)
    }

    fn command(&mut self, studio: &mut Studio) -> Option<(Command, f64)> {
        studio.flush_commit();
        if self.beat_mode {
            return self.beat_command(studio);
        }
        let proposal = self.proposal.as_ref()?;
        if !proposal.current(studio) {
            self.status = stale_message();
            self.proposal = None;
            return None;
        }
        if studio.locked(&proposal.music.track_id) {
            self.status = message("ducking.locked", "The music track is locked.");
            return None;
        }
        let settings = self.settings()?;
        let ranges = proposal.ranges(&settings);
        match ducking::command(&proposal.music, &ranges, &settings) {
            Ok(Some(command)) => {
                let start = ranges
                    .iter()
                    .map(|(start, _)| *start)
                    .min_by(f64::total_cmp)
                    .unwrap_or(proposal.bounds.0);
                Some((command, (start - settings.attack - 1.0).max(0.0)))
            }
            Ok(None) => {
                self.status = message("ducking.unchanged", "No range needs ducking.");
                None
            }
            Err(error) => {
                self.status = error.to_owned();
                None
            }
        }
    }

    fn edit_range(
        &mut self,
        studio: &mut Studio,
        action: DuckingAction,
        index: usize,
        value: &str,
    ) {
        let Some(settings) = self.settings() else {
            return;
        };
        let Some(proposal) = self.proposal.as_mut() else {
            return;
        };
        if !proposal.current(studio) {
            self.status = stale_message();
            self.proposal = None;
            return;
        }
        let mut ranges = proposal.ranges(&settings);
        let Some(range) = ranges.get_mut(index) else {
            return;
        };
        match action {
            DuckingAction::Locate => {
                studio.seek(range.0 as f32);
                return;
            }
            DuckingAction::Remove => {
                ranges.remove(index);
            }
            DuckingAction::SetRange => {
                let parsed = value
                    .split_once('|')
                    .and_then(|(start, end)| Some((seconds(start)?, seconds(end)?)))
                    .filter(|&(start, end)| {
                        start >= proposal.bounds.0 - 0.0005 && end <= proposal.bounds.1 + 0.0005
                    })
                    .map(|(start, end)| (start.max(proposal.bounds.0), end.min(proposal.bounds.1)))
                    .filter(|(start, end)| start < end);
                let Some(parsed) = parsed else {
                    self.status = message(
                        "ducking.bounds",
                        "Enter times in the clip overlap, with end after start.",
                    );
                    return;
                };
                *range = parsed;
            }
            _ => return,
        }
        proposal.edited = Some(ranges);
        self.status = ready_message();
    }

    fn update(&mut self, studio: &mut Studio, action: DuckingAction, index: i32, value: &str) {
        if action == DuckingAction::Open {
            self.open(studio);
            return;
        }
        if self.busy || !self.open {
            return;
        }
        let index = usize::try_from(index).ok();
        match action {
            DuckingAction::Open => {}
            DuckingAction::Close => {
                self.open = false;
                self.proposal = None;
                self.beats = None;
            }
            DuckingAction::Mode | DuckingAction::Target => {
                if action == DuckingAction::Mode {
                    self.beat_mode = index == Some(1);
                    if self.beat_mode && self.music.is_none() && self.target.is_none() {
                        self.music = self.voice.take();
                    }
                    self.proposal = None;
                } else {
                    self.target = index.filter(|i| *i < self.videos.len());
                }
                self.beats = None;
                self.status = self.selection_hint();
            }
            DuckingAction::Voice | DuckingAction::Music => {
                let role = index.filter(|index| *index < self.clips.len());
                if action == DuckingAction::Voice {
                    self.voice = role
                } else {
                    self.music = role
                }
                self.proposal = None;
                self.beats = None;
                self.status = self.selection_hint();
            }
            DuckingAction::Detect if self.beat_mode => self.detect_beats(studio),
            DuckingAction::Detect => self.detect(studio),
            DuckingAction::Parameter => {
                if let Some(input) = index.and_then(|index| self.inputs.get_mut(index)) {
                    *input = Some(value.to_owned());
                }
                self.status = if self.settings().is_none() {
                    message(
                        "ducking.numbers",
                        "Use non-negative numbers and positive ramp times.",
                    )
                } else if self.proposal.is_some() {
                    ready_message()
                } else {
                    self.selection_hint()
                };
            }
            DuckingAction::SetRange
            | DuckingAction::Remove
            | DuckingAction::Locate
            | DuckingAction::ToggleCut => {
                if let Some(index) = index {
                    if self.beat_mode {
                        self.edit_beat(studio, action, index);
                    } else {
                        self.edit_range(studio, action, index, value);
                    }
                }
            }
            DuckingAction::Preview => {
                let Some((command, start)) = self.command(studio) else {
                    return;
                };
                let editor = if self.beat_mode {
                    studio
                        .session
                        .as_ref()
                        .and_then(|session| Editor::from_document(&session.document()))
                } else {
                    self.proposal
                        .as_ref()
                        .and_then(|proposal| Editor::from_document(&proposal.document))
                };
                let preview = editor.and_then(|mut editor| {
                    editor.apply(command).ok()?;
                    Some(studio.visible_scratch(editor.project().clone()))
                });
                if preview.as_ref().is_some_and(|project| {
                    let title = if self.beat_mode {
                        beat_title()
                    } else {
                        message("ducking.title", "Auto duck music")
                    };
                    studio.preview_scratch(project, title)
                }) {
                    studio.source_seek(start);
                    self.previewing = true;
                    self.open = false;
                } else {
                    self.status =
                        message("ducking.previewError", "The preview could not be played.");
                }
            }
            DuckingAction::Apply => {
                let Some((command, _)) = self.command(studio) else {
                    return;
                };
                let before = studio.edit_revision();
                studio.apply(command);
                if studio.edit_revision() != before {
                    self.open = false;
                    self.proposal = None;
                    self.beats = None;
                }
            }
        }
    }
}

impl Studio {
    pub(crate) fn music_ducking_action(&mut self, action: DuckingAction, index: i32, value: &str) {
        let mut pane = std::mem::take(&mut self.music_ducking);
        pane.update(self, action, index, value);
        self.music_ducking = pane;
    }
}

// Detector offsets are relative to the requested source window. Keep the
// original clip's curve for both directions, even when scanning a short cut.
fn speech_window(voice: &Clip, bounds: (f64, f64)) -> Option<(f64, f64)> {
    let start = bounds.0.max(voice.start);
    let end = bounds.1.min(voice.start + voice.duration);
    if start >= end {
        return None;
    }
    let offset = concat_project::speed::source_consumed(voice, start - voice.start);
    let length = concat_project::speed::source_consumed(voice, end - voice.start) - offset;
    Some((offset, length))
}

fn detect_speech(
    dirs: &concat_host::AppDirs,
    path: Option<&str>,
    voice: &Clip,
    bounds: (f64, f64),
) -> Result<Vec<(f64, f64)>, String> {
    let Some((offset, length)) = speech_window(voice, bounds) else {
        return Ok(Vec::new());
    };
    let mut raw = concat_speech::ducking::detect(
        dirs,
        path.ok_or_else(|| t("ducking.missing"))?,
        voice.source_start + offset,
        length,
        voice.audio_stream,
    )?;
    for (start, end) in &mut raw {
        *start += offset;
        *end += offset;
    }
    Ok(ducking::timeline_spans(voice, &raw)
        .into_iter()
        .filter_map(|(start, end)| {
            let start = start.max(bounds.0);
            let end = end.min(bounds.1);
            (start < end).then_some((start, end))
        })
        .collect())
}

fn seconds(text: &str) -> Option<f64> {
    let value: f64 = text.trim().replace(',', ".").parse().ok()?;
    value.is_finite().then_some(value)
}

fn message(key: &str, fallback: &str) -> String {
    let translated = t(key);
    if translated == key {
        fallback.to_owned()
    } else {
        translated
    }
}

fn select_message() -> String {
    message("ducking.select", "Choose two different clips with audio.")
}

fn stale_message() -> String {
    message(
        "ducking.stale",
        "The project changed. Reopen and detect again.",
    )
}

fn ready_message() -> String {
    message("ducking.ready", "Edit ranges, then listen or apply.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{ClipKind, SpeedPoint};

    #[test]
    fn speech_uses_only_the_overlapping_source_window() {
        let mut voice = Clip::blank("voice", "t", ClipKind::Audio, "voice", 5.0, 3600.0);
        voice.source_start = 7.0;
        voice.speed = 2.0;
        assert_eq!(speech_window(&voice, (0.0, 5.0)), None);
        assert_eq!(speech_window(&voice, (3605.0, 3610.0)), None);
        assert_eq!(speech_window(&voice, (1.0, 10.0)), Some((0.0, 10.0)));
        assert_eq!(speech_window(&voice, (905.0, 915.0)), Some((1800.0, 20.0)));
        assert_eq!(
            speech_window(&voice, (3600.0, 3610.0)),
            Some((7190.0, 10.0))
        );

        voice.duration = 4.0;
        voice.speed_curve = Some(vec![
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
        // A linear speed ramp consumes 2.5 source seconds by its midpoint.
        let (offset, length) = speech_window(&voice, (7.0, 9.0)).unwrap();
        assert!((offset - 2.5).abs() < 1e-6);
        assert!((length - 3.5).abs() < 1e-6);
        let spans = ducking::timeline_spans(&voice, &[(offset, offset + length)]);
        assert!((spans[0].0 - 7.0).abs() < 1e-6);
        assert!((spans[0].1 - 9.0).abs() < 1e-6);
    }
}
