// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The source preview: a file from the library seen and heard on its own,
//! before it is anywhere near the timeline (#197).
//!
//! A click on a video or a still in the bin shows it on the monitor,
//! paused at its start, with a chip that names it; Play and Space play it,
//! the monitor's timecode moves through it. A click on a sound plays it at
//! once, with a line moving across its card; a second click pauses it.
//! The timeline is not touched: the monitor and the speakers are lent a
//! scratch copy of the project holding the one clip, and given back the
//! moment the person clicks the timeline or the chip's cross.

use std::sync::Arc;

use concat_project::Command;
use concat_project::commands::{self, IdMint};
use concat_project::model::{MediaKind, Project};

use crate::studio::Studio;
use crate::ui::SourcePreview;
use slint::{ComponentHandle, SharedString};

/// The file lent to the monitor and the speakers.
pub struct Source {
    pub media_id: String,
    pub(crate) return_to_ai: bool,
    pub(crate) return_to_tracking: bool,
    preparing_titles: bool,
    pub name: String,
    pub kind: MediaKind,
    /// The bin's row for the file, for its card to show the playing line;
    /// -1 for a sound from the Audio page.
    pub row: i32,
    /// The Audio page's card for the file, or empty for one in the bin.
    pub card: String,
    /// The scratch project flattened, as the monitor draws it.
    pub clips: Arc<Vec<concat_export::ExportClip>>,
    pub duration: f64,
    pub time: f64,
    pub playing: bool,
    /// Follows the speakers' clock while it plays.
    timer: slint::Timer,
}

fn scratch_kind(timeline: &concat_project::model::Timeline) -> MediaKind {
    use concat_project::model::ClipKind;

    let has_picture = timeline.clips.iter().any(|clip| {
        (clip.kind.is_visual() || matches!(clip.kind, ClipKind::Text | ClipKind::Shape))
            && timeline
                .tracks
                .iter()
                .any(|track| track.id == clip.track_id && track.visible)
    });
    if has_picture {
        MediaKind::Video
    } else {
        MediaKind::Audio
    }
}

/// The project as it is, with its active timeline holding only `media_id`
/// from zero: what the source preview draws and plays.
fn scratch(project: &Project, media_id: &str) -> Option<Project> {
    let mut scratch = project.clone();
    let timeline = scratch.active_mut();
    timeline.clips.clear();
    if timeline.tracks.is_empty() {
        return None;
    }
    commands::apply(
        &mut scratch,
        &mut IdMint::default(),
        Command::AddClipAtFirstFree {
            media_id: media_id.to_owned(),
            start: 0.0,
        },
    )
    .ok()?;
    Some(scratch)
}

impl Studio {
    /// A card was clicked. A sound plays, or pauses when it is the one
    /// playing; a picture goes on the monitor, paused at its start.
    pub fn preview_media(&mut self, media_id: &str, row: i32) {
        if let Some(source) = self.source.as_ref()
            && source.media_id == media_id
            && source.card.is_empty()
        {
            if source.kind == MediaKind::Audio {
                self.source_toggle();
            }
            return;
        }
        let Some(media) = self.project().media_by_id(media_id).cloned() else {
            return;
        };
        let Some(project_dir) = self
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let Some(scratch) = scratch(self.project(), media_id) else {
            return;
        };
        // The timeline stops: the speakers and the monitor are the
        // source's now.
        self.pause();
        if let Some(old) = self.source.take() {
            old.timer.stop();
        }
        let clips = Arc::new(concat_export::flatten::flatten_timeline_in(
            &scratch,
            None,
            Some(&project_dir),
        ));
        let duration = scratch
            .active()
            .clips
            .first()
            .map_or(0.0, |clip| clip.duration);
        self.host
            .playback
            .set_clips_with_assets(project_dir, crate::studio::audio_specs(&clips), Some(self.project()));
        self.host.playback.seek(0.0);
        self.source = Some(Source {
            return_to_ai: false,
            return_to_tracking: false,
            preparing_titles: false,
            media_id: media_id.to_owned(),
            name: media.name.clone(),
            kind: media.kind,
            row,
            card: String::new(),
            clips,
            duration,
            time: 0.0,
            playing: false,
            timer: slint::Timer::default(),
        });
        if media.kind == MediaKind::Audio {
            self.source_toggle();
        }
        self.request_preview();
    }

    /// A double click inserts the previewed item. Fit the first cut only:
    /// undo restores clips, not the timeline's scale.
    pub(crate) fn activate_media(&mut self, id: i32) {
        let before = self.timeline().clips.len();
        let previous_selection = self.selection.clone();
        let target = self.media.by_row(self.project(), id).and_then(|item| {
            self.project().media_by_id(&item.id)?;
            let index = self.bin_target(item)?;
            Some((item.id.clone(), self.timeline().tracks[index].id.clone()))
        });
        if let Some((media_id, track_id)) = target {
            let start = f64::from(self.playhead.max(0.0));
            if let Some(clip) = self.apply(Command::AddClip {
                media_id, track_id, start, ripple: false,
            }) {
                self.selection = vec![clip];
            }
        } else {
            self.place_at_playhead(&format!("media:{id}"));
        }
        if self.timeline().clips.len() > before {
            self.finish_media_insert(previous_selection, before == 0, None);
        }
    }

    pub(crate) fn finish_media_insert(
        &mut self,
        previous_selection: Vec<String>,
        first_clip: bool,
        library_card: Option<&str>,
    ) {
        if let [clip] = self.selection.as_slice() && !previous_selection.is_empty() {
            self.preview_insert_selections.insert(clip.clone(), previous_selection);
        }
        // A library probe may have finished after another preview opened.
        if library_card.is_none_or(|id| self.source.as_ref().is_some_and(|s| s.card == id)) {
            self.close_source();
        }
        if first_clip {
            self.lanes.frame_content(self.duration());
        }
        self.notify(if crate::i18n::current() == "zh-Hans" { "已插入 · Ctrl+Z 撤销" } else { "Inserted · Ctrl+Z to undo" }, false);
    }

    /// A card on the Audio page was clicked: its sound plays through the
    /// speakers as a sound from the bin does, without being in the bin, or
    /// pauses when it is the one playing. `card` names it for its card's
    /// playing line.
    pub fn preview_file(&mut self, card: &str, name: &str, path: &std::path::Path) {
        if let Some(source) = self.source.as_ref()
            && source.card == card
        {
            self.source_toggle();
            return;
        }
        let Some(project_dir) = self
            .session
            .as_ref()
            .map(|session| std::path::PathBuf::from(session.path()))
        else {
            return;
        };
        let summary = match concat_host::media::probe(&path.to_string_lossy()) {
            Ok(summary) => summary,
            Err(error) => {
                self.notify(&crate::host::probe_error(&error), true);
                return;
            }
        };
        // The scratch project with the file in its bin, under an id no
        // real item has, and the one clip cut from it.
        let mut scratch = self.project().clone();
        scratch.media.retain(|item| item.path != summary.path);
        let mut mint = IdMint::default();
        mint.adopt_project(&scratch);
        let Ok(Some(media_id)) = commands::apply(
            &mut scratch,
            &mut mint,
            Command::AddMedia {
                item: summary.to_new_media(),
            },
        )
        .map(|outcome| outcome.created_id) else {
            return;
        };
        let Some(scratch) = self::scratch(&scratch, &media_id) else {
            return;
        };
        self.pause();
        if let Some(old) = self.source.take() {
            old.timer.stop();
        }
        let clips = Arc::new(concat_export::flatten::flatten_timeline_in(
            &scratch,
            None,
            Some(&project_dir),
        ));
        let duration = scratch
            .active()
            .clips
            .first()
            .map_or(0.0, |clip| clip.duration);
        self.host
            .playback
            .set_clips_with_assets(project_dir, crate::studio::audio_specs(&clips), Some(self.project()));
        self.host.playback.seek(0.0);
        self.source = Some(Source {
            return_to_ai: false,
            return_to_tracking: false,
            preparing_titles: false,
            media_id,
            name: name.to_owned(),
            kind: MediaKind::Audio,
            row: -1,
            card: card.to_owned(),
            clips,
            duration,
            time: 0.0,
            playing: false,
            timer: slint::Timer::default(),
        });
        self.source_toggle();
        self.request_preview();
    }

    /// Plays a disposable preview of the two sides of a proposed removal.
    pub fn preview_pause_join(&mut self, id: &str, start: f64, end: f64) -> bool {
        let Some(scratch) =
            concat_project::pause_preview::preview_join(self.project(), id, start, end)
        else {
            return false;
        };
        self.preview_scratch(&scratch, crate::i18n::t("pauses.listen"))
    }

    /// Plays a temporary timeline without replacing the open project.
    pub(crate) fn preview_scratch(&mut self, scratch: &Project, name: String) -> bool {
        if scratch.active().duration() <= 0.0 {
            return false;
        }
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let project_dir = std::path::PathBuf::from(session.path());
        let duration = scratch
            .active()
            .clips
            .iter()
            .map(|clip| clip.start + clip.duration)
            .fold(0.0, f64::max);
        let (width, height) = self.output_size();
        let kind = scratch_kind(scratch.active());
        let mut clips =
            concat_export::flatten::flatten_timeline_in(scratch, None, Some(&project_dir));
        // Flattening omits titles and shapes. Keep the usual cached pieces
        // and paint any missing ones before starting the preview clock.
        let (titles, complete) = self.host.titles.ready(scratch, width, height);
        let unpainted = (!complete).then(|| clips.clone());
        clips.extend(titles.into_iter().map(|title| title.clip));
        let clips = Arc::new(clips);
        self.pause();
        if let Some(old) = self.source.take() {
            old.timer.stop();
        }
        self.host
            .playback
            .set_clips_with_assets(project_dir, crate::studio::audio_specs(&clips), Some(self.project()));
        self.host.playback.seek(0.0);
        self.source = Some(Source {
            return_to_ai: false,
            return_to_tracking: false,
            preparing_titles: !complete,
            media_id: String::new(),
            name,
            kind,
            row: -1,
            card: String::new(),
            clips: Arc::clone(&clips),
            duration,
            time: 0.0,
            playing: false,
            timer: slint::Timer::default(),
        });
        if let Some(mut media) = unpainted {
            let project = scratch.clone();
            let titles = Arc::clone(&self.host.titles);
            crate::host::spawn_long_in_project(
                move || {
                    media.extend(
                        titles
                            .clips(&project, width, height)
                            .into_iter()
                            .map(|title| title.clip),
                    );
                    Arc::new(media)
                },
                move |studio, _, _, painted| {
                    // An older painting cannot replace a newer preview or
                    // restart a source the user already closed.
                    let Some(source) = studio
                        .source
                        .as_mut()
                        .filter(|source| Arc::ptr_eq(&source.clips, &clips))
                    else {
                        return;
                    };
                    source.clips = painted;
                    source.preparing_titles = false;
                    studio.source_toggle();
                    studio.request_preview();
                },
            );
        } else {
            self.source_toggle();
        }
        self.request_preview();
        true
    }

    /// Back to the timeline: its picture on the monitor, its sound in the
    /// speakers, the transport where the playhead was.
    pub fn close_source(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        source.timer.stop();
        self.host.playback.pause();
        self.sync_audio();
        self.host.playback.seek(f64::from(self.playhead));
        self.request_preview();
        if source.return_to_ai {
            self.ai.return_from_preview();
        }
        if source.return_to_tracking {
            self.track.return_from_preview();
        }
        self.music_ducking.return_from_preview();
    }

    /// Play or pause the source, from where it stands; from its start
    /// again once it has played to the end.
    pub fn source_toggle(&mut self) {
        let Some(source) = self.source.as_mut() else {
            return;
        };
        if source.preparing_titles {
            return;
        }
        if source.playing {
            source.playing = false;
            source.timer.stop();
            self.host.playback.pause();
            return;
        }
        if source.time >= source.duration - 1e-3 {
            source.time = 0.0;
        }
        source.playing = true;
        self.host.playback.play(source.time);
        source.timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            || {
                crate::host::Shell::with(|shell, app| {
                    let mut studio = shell.studio.borrow_mut();
                    let position = studio.host.playback.position_now();
                    let Some(source) = studio.source.as_mut() else {
                        return;
                    };
                    source.time = position.min(source.duration);
                    let ended = source.time >= source.duration;
                    if ended {
                        source.playing = false;
                        source.timer.stop();
                    }
                    if ended {
                        studio.host.playback.pause();
                    }
                    studio.request_preview();
                    studio.publish_source(&app);
                });
            },
        );
        self.wake_meters();
    }

    /// The monitor's timecode moved through the source.
    pub fn source_seek(&mut self, seconds: f64) {
        let Some(source) = self.source.as_mut() else {
            return;
        };
        source.time = seconds.clamp(0.0, source.duration);
        let time = source.time;
        if source.playing {
            self.host.playback.play(time);
        } else {
            self.host.playback.seek(time);
        }
        self.request_preview();
    }

    /// What the window shows of the source: the chip, the card's line, the
    /// monitor's readout.
    pub fn publish_source(&self, app: &crate::ui::App) {
        let preview = app.global::<SourcePreview>();
        match self.source.as_ref() {
            Some(source) => {
                preview.set_open(true);
                preview.set_name(source.name.as_str().into());
                preview.set_original(!source.media_id.is_empty());
                preview.set_row(source.row);
                let item = self.project().media_by_id(&source.media_id);
                let size = item.and_then(|m| m.width.zip(m.height))
                    .map(|(w, h)| format!("{w} × {h}")).unwrap_or_default();
                preview.set_dimensions(size.into());
                preview.set_audio_count(item.map_or(0, |m| m.audio_tracks.len().max(usize::from(m.has_audio)) as i32));
                preview.set_target_row(item.filter(|_| source.row >= 0 && self.media.selected.len() == 1)
                    .and_then(|m| self.bin_target(m))
                    .map_or(-1, |i| (self.timeline().tracks.len() - 1 - i) as i32));
                preview.set_card(source.card.as_str().into());
                preview.set_time(source.time as f32);
                preview.set_duration(source.duration as f32);
                preview.set_playing(source.playing);
                preview.set_progress(if source.duration > 0.0 {
                    (source.time / source.duration) as f32
                } else {
                    0.0
                });
            }
            None => {
                preview.set_open(false);
                preview.set_original(false);
                preview.set_row(-1);
                preview.set_target_row(-1);
                preview.set_card(SharedString::new());
                preview.set_playing(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::{Msg, media_bin::MediaMsg};
    use concat_host::{AppDirs, Session, media, projects};

    #[test]
    fn preview_insert_and_undo_keep_the_existing_timeline_view() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let png = dir.join("still.png");
        image::RgbaImage::new(16, 16).save(&png).unwrap();
        let info = projects::create(
            &dir.to_string_lossy(), "Preview", 640, 360, 30, 1, [0, 0, 0, 255],
        ).unwrap();
        let dirs = AppDirs::under(&dir.join("app"));
        let mut studio = Studio::new(crate::host::Host::start_in(dirs, None).unwrap());
        studio.session = Some(Session::open_info(&info).unwrap());
        let item = media::probe(png.to_str().unwrap()).unwrap().to_new_media();
        let id = studio.apply(Command::AddMedia { item }).unwrap();
        let row = studio.media.row_of(&id).unwrap();
        studio.lanes.width = 650.0;
        studio.activate_media(row);
        assert_eq!(studio.lanes.seconds_per_pixel, studio.duration() * 1.3 / 650.0);
        studio.seek(studio.duration());
        studio.activate_media(row);
        studio.seek(studio.duration());
        studio.lanes.frame_content(studio.duration());
        studio.lanes.scroll_left = 0.25;
        let clips = studio.timeline().clips.clone();
        assert_eq!(clips.len(), 2);
        let view = |s: &Studio| (s.playhead, s.lanes.scroll_left, s.lanes.seconds_per_pixel);
        let before = view(&studio);
        let selected = vec![clips[1].id.clone(), clips[0].id.clone()];
        studio.selection = selected.clone();

        studio.handle(Msg::Media(MediaMsg::Select { row, additive: false }));
        assert_eq!(studio.source.as_ref().unwrap().media_id, id);
        studio.source_seek(0.5);
        let frame = 1.0 / studio.project().active().video.rate();
        for (step, expected) in [
            (1.0, 0.5 + frame),
            (10.0, 0.5 + 11.0 * frame),
            (-10.0, 0.5 + frame),
            (-1.0, 0.5),
        ] {
            studio.step_frames(step);
            assert!((studio.source.as_ref().unwrap().time - expected).abs() < 1e-6);
            assert_eq!(view(&studio), before);
        }
        assert_eq!(studio.timeline().clips, clips);
        assert_eq!(view(&studio), before);
        assert_eq!(studio.selection, selected);

        studio.activate_media(row);
        assert!(studio.source.is_none());
        assert_eq!(studio.timeline().clips.len(), 3);
        assert_eq!(studio.selection.len(), 1);
        assert_eq!(studio.clip(&studio.selection[0]).unwrap().start, f64::from(before.0));
        assert_eq!(view(&studio), before);
        studio.undo();
        assert_eq!(studio.timeline().clips, clips);
        assert_eq!(studio.selection, selected);
        assert_eq!(view(&studio), before);
    }
}
