// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The captions sheet: the tray's Captions tool, as a form and then as a
//! progress report.
//!
//! One switch says what it captions: "Use Sample Voice", on, takes
//! the words from a clip with sound, chosen in the sheet from the clips on
//! the timeline that have any; off, from a script typed in it. It opens on
//! when a clip with sound is selected, or when a clip's menu opened it on
//! that clip, and off otherwise. Either lands as one batch of title clips,
//! one undo step.
//! The transcriber runs on a worker and reports as
//! [`CaptionsMsg::Progress`], ending as [`CaptionsMsg::Finished`].
//!
//! The sheet also reads a SubRip file in as captions, with the same look,
//! and writes the timeline's captions out as one.

#[path = "caption_bilingual.rs"]
mod workbench_bilingual;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use concat_project::Command;
use concat_project::ass;
use concat_project::model::{ClipKind, TextStyle};
use concat_project::srt;
use concat_speech::JobStage;
use concat_speech::transcribe::Segment;
use slint::ComponentHandle;

use crate::host::{on_ui_in_project, spawn_long_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::panes::pace::{Pace, Stage, Timings};
use crate::panes::settings::installed;
use crate::studio::Studio;
use crate::ui::CaptionsSheetData;

/// Where a caption sits, by the sheet's row: a frame-height fraction from
/// the centre, positive down. Bottom, centre, top.
const CAPTION_OFFSETS: [f64; 3] = [0.35, 0.0, -0.35];
/// A caption's cap height by the sheet's row, as a fraction of the frame.
const CAPTION_SIZES: [f64; 3] = [0.04, 0.05, 0.065];
/// Reserve five percent on either side. Font shaping and wrapping are shared
/// by preview and export. Only deliberate line breaks belong in the text.
const CAPTION_WIDTH: f64 = 0.90;
/// A rough speaking rate, for a script's timing and the speech sheet's
/// estimate.
pub const CHARS_PER_SECOND: f32 = 14.0;

/// Everything that can happen to the captions sheet.
#[derive(Clone, Debug)]
pub enum CaptionsMsg {
    /// The tray's Captions tool: the selected clip's voice when it has
    /// sound, the script otherwise.
    Open,
    /// A clip's menu: the sheet on that clip's voice.
    OpenOnClip(String),
    WorkbenchTrack(i32),
    Assist(String, crate::caption_assist::Action),
    BilingualConfirm(String, String),
    BilingualSave(String, String),
    BilingualVisibility(i32),
    BilingualStack,
    BilingualExport(bool),
    WorkbenchLocate(String),
    WorkbenchEdit(String, String),
    WorkbenchDraft(String, String, i32),
    WorkbenchFormat(crate::ui::CaptionFormat),
    WorkbenchCheck(String, bool),
    WorkbenchPreviewCut,
    WorkbenchApplyCut,
    WorkbenchWordCut(String, i32, bool),
    WorkbenchStyle(bool, i32),
    WorkbenchSaveLook(String),
    WorkbenchStyleOverride(bool),
    /// The table header's select-all box.
    WorkbenchSelectAll(bool),
    WorkbenchFind(String, String),
    WorkbenchTerms(String),
    WorkbenchTermsEdited(String),
    WorkbenchPunctuation,
    WorkbenchConfirm(String, bool),
    WorkbenchConfirmAll(bool),
    WorkbenchCorrectionScope(bool),
    WorkbenchAutoWrap,
    WorkbenchReplace,
    WorkbenchResetReplace,
    Close,
    /// The library's Captions page came into view, or left it: a desk's
    /// home for what the phone's sheet shows.
    Shown(bool),
    /// The "Use Sample Voice" switch.
    VoiceToggled(bool),
    /// Row in the list of clips with sound.
    SourceChanged(i32),
    TextEdited(String),
    ModelChanged(i32),
    /// Row in the language list: 0 is "Auto-detect", then
    /// [`concat_speech::transcribe::LANGUAGES`] in its order.
    LanguageChanged(i32),
    PlacementChanged(i32),
    SizeChanged(i32),
    /// Run the pass the sheet describes.
    Begin,
    Cancel,
    /// The transcriber's worker reporting the stage it is in.
    Progress(JobStage),
    /// The transcriber's worker is done: what was said, or why not.
    Finished(Result<Vec<Segment>, String>),
    /// Asks for a subtitle file to read in: SubRip, or Advanced SubStation
    /// Alpha. The two carry the same three things this sheet uses - when a
    /// line starts, when it ends, what it says - so one door reads both and
    /// the extension decides which parser sees it.
    ImportSubtitles,
    /// The subtitle file chosen: its cues as captions.
    ImportSubtitlesFrom(PathBuf),
    /// Asks where to write the captions as SubRip.
    ExportSrt,
    /// Where they go.
    ExportSrtTo(PathBuf),
}

/// The clip a transcription is running over, as the finished segments
/// need it: where it starts on the timeline and how fast it plays.
#[derive(Clone, Debug)]
struct Subject {
    start: f64,
    speed: f64,
    duration: f64,
    /// The look chosen when the run began.
    look: (f64, f64),
    /// The transcriber model, and the thirty-second windows whisper reads
    /// the sound in: what the run's timing is kept by.
    model: String,
    windows: f32,
    reused: bool,
    cancelled: Arc<AtomicBool>,
}

/// Seconds whisper takes over one thirty-second window, per megabyte of
/// model, before a run on the model has been timed: about a second for
/// base and ten for medium on eight cores of a recent CPU.
const WINDOW_SECONDS_PER_MB: f32 = 1.0 / 160.0;

/// The captions sheet's state.
#[derive(Default)]
pub struct CaptionsPane {
    /// The sheet is up: a phone's, or a window too narrow for the library.
    pub open: bool,
    /// The library's Captions page is up, on a desk.
    pub shown: bool,
    /// "Use Sample Voice": the words come from [`Self::clip`]'s sound
    /// when on, from [`Self::text`] when off.
    pub from_voice: bool,
    /// The clip whose voice is transcribed: one with sound, chosen from the
    /// timeline's. Kept while the switch is off, so turning it back on
    /// returns to the same clip. The panel floats over a live editor, so
    /// a clip with sound selected since is the one shown and run instead;
    /// see [`Self::subject_clip`].
    pub clip: Option<String>,
    /// The sole selection when [`Self::clip`] was chosen - opened on, or
    /// picked from the list - so a later selection can be told from it.
    chosen_with: Option<String>,
    /// The script's words.
    pub text: String,
    /// Row in the installed transcriber list.
    pub model: usize,
    /// The language the voice speaks, by whisper's code; `None` is
    /// whisper's to hear. Remembered across runs as
    /// `Preferences::caption_language`, so a person who captions in
    /// Indonesian says so once. An English-only model ignores it.
    pub language: Option<String>,
    /// 0 bottom, 1 centre, 2 top.
    pub placement: usize,
    /// 0 small, 1 medium, 2 large.
    pub size: usize,
    pub running: bool,
    /// How far the running transcription looks.
    pub pace: Pace,
    /// Why the last run failed, when it did.
    pub message: String,
    /// The clip under the running transcription.
    subject: Option<Subject>,
    /// How long each model took this session, for the next run's bar.
    timings: Timings,
    /// What the style picker's search holds.
    pub style_query: String,
    workbench_track: Option<((String, String), String)>,
    cut_revision: Option<((String, String), u64)>,
    cut_ids: Vec<String>,
    cut_previewed: bool,
    word_cut_draft: Option<((String, String), u64, String, i32)>,
    correction: Option<CaptionCorrection>,
    correction_all_tracks: bool,
    layout_terms: Option<((String, String), Vec<String>)>,
}

struct CaptionCorrection {
    scope: (String, String),
    tracks: Vec<String>,
    revision: u64,
    rows: Vec<(crate::ui::CaptionCorrectionRow, TextStyle)>,
}

impl CaptionsPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: CaptionsMsg, studio: &mut Studio) {
        match msg {
            CaptionsMsg::WorkbenchTrack(index) => {
                self.cut_ids.clear();
                self.cut_previewed = false;
                self.word_cut_draft = None;
                self.correction = None;
                self.pick_workbench_track(studio, index);
            }
            CaptionsMsg::Assist(id, action) => {
                let track = self.workbench_track(studio).map(str::to_owned);
                let terms = self.protected_terms(studio);
                let result = crate::caption_assist::apply(studio, track.as_deref(), &id, action, terms);
                crate::host::Shell::with(|_, app| {
                    app.global::<crate::ui::CaptionAssist>()
                        .set_feedback(result.err().map(t).unwrap_or_default().into());
                });
            }
            CaptionsMsg::BilingualConfirm(source, translation) => {
                self.confirm_bilingual(studio, source, translation);
            }
            CaptionsMsg::BilingualSave(id, words) => self.save_bilingual(studio, &id, words),
            CaptionsMsg::BilingualVisibility(mode) => self.bilingual_visibility(studio, mode),
            CaptionsMsg::BilingualStack => self.stack_bilingual(studio),
            CaptionsMsg::BilingualExport(translation) => self.export_bilingual(studio, translation),
            CaptionsMsg::WorkbenchCheck(id, checked) => self.check_cut(studio, id, checked),
            CaptionsMsg::WorkbenchPreviewCut => self.cut_sentences(studio, false),
            CaptionsMsg::WorkbenchApplyCut => self.cut_sentences(studio, true),
            CaptionsMsg::WorkbenchWordCut(id, index, apply) => self.cut_word(studio, id, index, apply),
            CaptionsMsg::WorkbenchFind(needle, replacement) => {
                self.find_corrections(studio, &needle, &replacement)
            }
            CaptionsMsg::WorkbenchConfirm(id, confirmed) => {
                if let Some(correction) = self.correction.as_mut()
                    && let Some((row, _)) = correction.rows.iter_mut().find(|(row, _)| row.id == id.as_str())
                {
                    row.confirmed = confirmed;
                }
            }
            CaptionsMsg::WorkbenchConfirmAll(confirmed) => {
                if self.current_correction(studio).is_some() && let Some(draft) = self.correction.as_mut() {
                    for (row, _) in &mut draft.rows { row.confirmed = confirmed; }
                }
            }
            CaptionsMsg::WorkbenchCorrectionScope(all) => {
                self.correction_all_tracks = all;
                self.correction = None;
            }
            CaptionsMsg::WorkbenchAutoWrap => self.auto_wrap(studio),
            CaptionsMsg::WorkbenchTerms(table) => self.find_term_corrections(studio, &table),
            CaptionsMsg::WorkbenchTermsEdited(table) => {
                self.correction = None;
                self.remember_layout_terms(studio, &table);
            }
            CaptionsMsg::WorkbenchPunctuation => {
                self.preview_corrections(studio, chinese_punctuation)
            }
            CaptionsMsg::WorkbenchReplace => self.apply_corrections(studio),
            CaptionsMsg::WorkbenchStyleOverride(value) => self.set_style_override(studio, value),
            CaptionsMsg::WorkbenchSelectAll(on) => self.check_all_cuts(studio, on),
            CaptionsMsg::WorkbenchResetReplace => self.correction = None,
            CaptionsMsg::WorkbenchSaveLook(name) => self.save_workbench_look(studio, &name),
            CaptionsMsg::WorkbenchStyle(checked, position) => {
                self.apply_workbench_style(studio, checked, position)
            }
            CaptionsMsg::WorkbenchLocate(id) => self.locate_workbench_row(studio, &id),
            CaptionsMsg::WorkbenchEdit(id, text) => self.edit_workbench_row(studio, &id, &text, None),
            CaptionsMsg::WorkbenchDraft(id, text, caret) => {
                self.edit_workbench_row(studio, &id, &text, Some(caret))
            }
            CaptionsMsg::WorkbenchFormat(format) => self.apply_caption_format(studio, &format),
            // A run in progress is shown as it is, however the panel is
            // asked for again: closing it never stopped the run.
            CaptionsMsg::Open | CaptionsMsg::OpenOnClip(_) if self.running => {
                self.open = true;
                self.show_in_library(studio);
            }
            CaptionsMsg::Open => {
                let selected = studio.sole_selection();
                self.open_on(studio, selected, false);
                self.show_in_library(studio);
            }
            CaptionsMsg::OpenOnClip(id) => {
                self.open_on(studio, Some(id), true);
                self.show_in_library(studio);
            }
            CaptionsMsg::Close => self.open = false,
            CaptionsMsg::Shown(shown) => {
                if shown && !self.shown {
                    Self::bind_workbench_edits();
                }
                // First shown with nothing asked for yet: the panel as the
                // tray's button would set it up, without the sheet.
                if shown
                    && !self.shown
                    && !self.open
                    && !self.running
                    && self.clip.is_none()
                    && self.text.is_empty()
                {
                    let selected = studio.sole_selection();
                    self.open_on(studio, selected, false);
                    self.open = false;
                }
                self.shown = shown;
            }
            CaptionsMsg::VoiceToggled(on) => {
                self.from_voice = on;
                self.message.clear();
                let sources = sources(studio);
                if on
                    && !self
                        .clip
                        .as_ref()
                        .is_some_and(|id| sources.iter().any(|s| &s.id == id))
                {
                    self.clip = sources.first().map(|source| source.id.clone());
                    self.chosen_with = studio.sole_selection();
                }
            }
            CaptionsMsg::SourceChanged(index) => {
                if let Some(source) = usize::try_from(index)
                    .ok()
                    .and_then(|index| sources(studio).into_iter().nth(index))
                {
                    self.clip = Some(source.id);
                    self.chosen_with = studio.sole_selection();
                    self.message.clear();
                }
            }
            CaptionsMsg::TextEdited(text) => self.text = text,
            CaptionsMsg::ModelChanged(index) => self.model = index.max(0) as usize,
            CaptionsMsg::LanguageChanged(index) => {
                self.language = language_at(index);
                studio.prefs.caption_language = self.language.clone();
                studio.prefs.save(&studio.host.dirs);
            }
            CaptionsMsg::PlacementChanged(index) => {
                self.placement = (index.max(0) as usize).min(2);
            }
            CaptionsMsg::SizeChanged(index) => self.size = (index.max(0) as usize).min(2),
            CaptionsMsg::Begin => {
                if self.from_voice {
                    self.run_sound(studio);
                } else {
                    self.run_script(studio);
                }
            }
            CaptionsMsg::Cancel => {
                if let Some(subject) = self.subject.take() {
                    subject.cancelled.store(true, Ordering::Relaxed);
                    studio.host.transcriber.cancel();
                }
                self.running = false;
                self.open = false;
            }
            CaptionsMsg::Progress(stage) => self.pace.report(stage),
            CaptionsMsg::Finished(result) => {
                self.running = false;
                let subject = self.subject.take();
                if let (Ok(_), Some(subject)) = (&result, &subject) && !subject.reused {
                    self.timings
                        .keep(&subject.model, self.pace.learned(subject.windows));
                }
                match result {
                    Ok(segments) => {
                        let Some(subject) = subject else {
                            return;
                        };
                        let look = subject.look;
                        let (base, font) = caption_base(studio);
                        let cues = concat_project::caption_layout::speech_cues(
                            segments.iter().map(|s| (s.start, s.end, s.text.clone())),
                            subject.start,
                            subject.speed,
                            subject.duration,
                            self.protected_terms(studio),
                        );
                        let commands = speech_commands(cues, &segments, &subject, look, base.as_ref());
                        let count = commands.len();
                        self.open = false;
                        if count == 0 {
                            log::info!("captions: placed none · nothing was said in the clip");
                            studio.notify(&t("captions.nothingSaidClip"), true);
                        } else {
                            log::info!(
                                "captions: placed {count} captions from {:.2} s",
                                subject.start
                            );
                            let _told = crate::studio::Asked::told();
                            studio.apply(Command::Batch {
                                commands: font.into_iter().chain(commands).collect(),
                            });
                            let message = if subject.reused { "captions.reusedCaptions" } else { "captions.addedCaptions" };
                            studio.notify(&tf(message, &[&count]), false);
                        }
                    }
                    // Asked for: the sheet is already on its way down.
                    Err(error) if error.contains("cancel") => self.open = false,
                    // Closed while it ran: the panel is not there to say
                    // it, so the notice does, and the panel too next time.
                    Err(error) => {
                        log::warn!("captions: transcription failed: {error}");
                        let message = caption_error(crate::i18n::current().as_str(), error);
                        if !self.open {
                            studio.notify(&message, true);
                        }
                        self.message = message;
                    }
                }
            }
            // Asked with the studio unborrowed, on a turn of its own; see
            // `host::after_dialog`.
            CaptionsMsg::ImportSubtitles => crate::host::pick_files_then(
                t("captions.importSubtitles"),
                Some((t("captions.subtitleFiles"), &["srt", "ass", "ssa"])),
                |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(Msg::Captions(CaptionsMsg::ImportSubtitlesFrom(path)));
                    }
                },
            ),
            CaptionsMsg::ImportSubtitlesFrom(path) => self.import_subtitles(studio, &path),
            CaptionsMsg::ExportSrt => self.ask_export_srt(studio),
            CaptionsMsg::ExportSrtTo(path) => self.export_srt(studio, &path),
        }
    }

    /// A subtitle file's cues as captions where the file times them, with
    /// the sheet's look: one batch, one undo step. A file that is not
    /// UTF-8 is read as best it can be.
    ///
    /// The extension picks the parser. Both formats carry the three things
    /// this sheet uses - when a line starts, when it ends, what it says -
    /// so an Advanced SubStation Alpha file keeps its timing and its words
    /// and loses only what it alone has: per-line style, alignment and the
    /// override tags `ass` already drops when it reads one.
    fn import_subtitles(&mut self, studio: &mut Studio, path: &Path) {
        let advanced = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("ass") || extension.eq_ignore_ascii_case("ssa")
            });
        let cues = std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                let text = String::from_utf8_lossy(&bytes);
                if advanced {
                    ass::parse(&text)
                        .map(|document| {
                            document
                                .cues
                                .into_iter()
                                .map(|cue| srt::Cue {
                                    start: cue.start,
                                    end: cue.end,
                                    text: cue.text,
                                })
                                .collect::<Vec<srt::Cue>>()
                        })
                        .map_err(|error| error.to_string())
                } else {
                    srt::parse(&text).map_err(|error| error.to_string())
                }
            });
        let cues = match cues {
            Ok(cues) => cues,
            Err(error) => {
                log::warn!(
                    "captions: reading the subtitles in {} failed: {error}; no captions were placed",
                    crate::studio::file_name_of(&path.to_string_lossy())
                );
                let message = caption_error(crate::i18n::current().as_str(), error);
                self.message = tf("captions.couldNotReadSubtitles", &[&message]);
                return;
            }
        };
        let look = self.look();
        let (base, font) = caption_base(studio);
        let commands = srt_commands(cues, look, base.as_ref());
        if commands.is_empty() {
            self.message = t("captions.noSubtitlesInFile");
            return;
        }
        let count = commands.len();
        self.open = false;
        log::info!(
            "captions: placed {count} captions from the subtitles in {}",
            crate::studio::file_name_of(&path.to_string_lossy())
        );
        let _told = crate::studio::Asked::told();
        studio.apply(Command::Batch {
            commands: font.into_iter().chain(commands).collect(),
        });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// Asks where to write the captions, offering the project's folder
    /// and its name. A phone has no such dialog: the file is written
    /// beside the project under a name nothing there has, and handed to
    /// the phone to put where its file manager shows it.
    fn ask_export_srt(&mut self, studio: &mut Studio) {
        if export_lane(studio).is_none() {
            self.message = t("captions.noCaptionsToExport");
            return;
        }
        let name = format!("{}.srt", file_stem(studio));
        // No project, no project folder: Documents, as anywhere else a
        // file is written with nothing better to offer.
        let folder = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .unwrap_or_else(|| PathBuf::from(crate::studio::home_folder("Documents")));
        if cfg!(any(target_os = "android", target_os = "ios")) {
            let path = unique_path(&folder, &name);
            self.export_srt(studio, &path);
            return;
        }
        let title = t("captions.exportSrt");
        let family = t("captions.subRipSubtitles");
        crate::host::after_dialog(
            move || {
                let chosen = crate::platform::save_file(
                    &title,
                    &folder,
                    &name,
                    (family.as_str(), &["srt"]),
                )?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("srt")
                    },
                )
            },
            |studio, _, _, path| studio.handle(Msg::Captions(CaptionsMsg::ExportSrtTo(path))),
        );
    }

    /// Writes the captions to `path` as SubRip, and says how many and
    /// where - on a phone, once the phone has put the file where it shows
    /// it.
    fn export_srt(&mut self, studio: &mut Studio, path: &Path) {
        let Some(lane) = export_lane(studio) else {
            self.message = t("captions.noCaptionsToExport");
            return;
        };
        let cues = srt::title_cues(studio.timeline(), Some(&lane.track_id));
        if let Err(error) = std::fs::write(path, srt::write(&cues)) {
            log::warn!(
                "captions: writing the subtitles to {} failed: {error}; nothing was exported",
                crate::studio::file_name_of(&path.to_string_lossy())
            );
            self.message = tf("captions.couldNotWriteSubtitles", &[&error]);
            return;
        }
        log::info!(
            "captions: exported {} captions to {}",
            cues.len(),
            crate::studio::file_name_of(&path.to_string_lossy())
        );
        self.open = false;
        let count = cues.len();
        // Which lane was written goes without saying when it was the
        // selected title's, or the only lane with titles; otherwise the
        // notice says it was the busiest, and how to pick another.
        let busiest = lane.busiest && srt::title_lanes(studio.timeline()) > 1;
        let say = move |studio: &mut Studio, place: &str| {
            // Each key spelled out where it is used: scripts/locales.py
            // finds the strings the source asks for by reading it.
            let said = if busiest {
                tf("captions.exportedBusiestLane", &[&count, &place])
            } else {
                tf("captions.exportedCaptions", &[&count, &place])
            };
            studio.notify(&said, false);
        };
        let written = path.to_path_buf();
        let handed = crate::platform::publish_document(
            path.to_path_buf(),
            "application/x-subrip",
            move |result| {
                crate::host::on_ui(move |studio, _, _| match result {
                    Ok(place) => say(studio, &place),
                    Err(error) => {
                        log::warn!(
                            "captions: wanted {} handed to the phone's files and it was not: {error}; it stays in the project's folder",
                            crate::studio::file_name_of(&written.to_string_lossy())
                        );
                        studio.notify(
                            &tf(
                                "captions.couldNotPublishSubtitles",
                                &[&written.display(), &error],
                            ),
                            true,
                        );
                    }
                });
            },
        );
        if !handed {
            say(studio, &path.display().to_string());
        }
    }

    /// The sheet opened afresh. `clip` is the clip it was opened on, if
    /// any: the switch starts on when that clip has sound, or when a clip's
    /// menu asked for its voice (`voice`), in which case a clip without
    /// sound falls to the first clip that has some.
    /// On a desk the panel is the library's Captions page, not a sheet:
    /// the library is put in the dock if it was taken out, and turned to
    /// that page. A phone, or a window too narrow for the library beside
    /// the work, keeps the sheet.
    fn show_in_library(&mut self, studio: &mut Studio) {
        if studio.meters.phone || studio.compact {
            return;
        }
        self.open = false;
        if !studio.dock.contains(crate::ui::PaneKind::Media) {
            crate::add_pane(studio, crate::ui::PaneKind::Media);
            studio.remember_layout_soon();
        }
        studio.captions_jump += 1;
    }

    fn open_on(&mut self, studio: &Studio, clip: Option<String>, voice: bool) {
        let installed = installed(&studio.settings.transcribers);
        let model = installed.iter().position(|model| model.active).unwrap_or(0);
        let sources = sources(studio);
        let sounding = clip.filter(|id| sources.iter().any(|source| &source.id == id));
        let from_voice = voice || sounding.is_some();
        let clip = sounding.or_else(|| {
            from_voice
                .then(|| sources.first().map(|source| source.id.clone()))
                .flatten()
        });
        *self = CaptionsPane {
            open: true,
            from_voice,
            clip,
            chosen_with: studio.sole_selection(),
            model,
            // A code the list no longer has is heard instead.
            language: studio
                .prefs
                .caption_language
                .clone()
                .filter(|code| language_row(Some(code)) > 0),
            placement: 0,
            size: 1,
            timings: std::mem::take(&mut self.timings),
            shown: self.shown,
            ..CaptionsPane::default()
        };
    }

    /// The clip the panel transcribes, and the one its list shows - the
    /// same answer for both, so it never runs a clip it is not showing.
    /// The editor stays live under the panel: a clip with sound selected
    /// since the panel's clip was chosen is the one meant now, and is
    /// taken. Otherwise the chosen clip while it is still on the timeline
    /// with sound, and none - nothing to run - when it is not.
    fn subject_clip(&self, studio: &Studio, sources: &[Source]) -> Option<String> {
        follow_selection(
            studio.sole_selection(),
            self.chosen_with.as_deref(),
            self.clip.as_deref(),
            |id| sources.iter().any(|source| source.id == id),
        )
    }

    /// A caption's look, by the sheet's rows: where it sits and its size.
    fn look(&self) -> (f64, f64) {
        (
            CAPTION_OFFSETS[self.placement.min(2)],
            CAPTION_SIZES[self.size.min(2)],
        )
    }

    /// The script as titles, one after another from the playhead.
    fn run_script(&mut self, studio: &mut Studio) {
        if self.text.trim().is_empty() {
            self.message = t("captions.nothingToCaptionYet");
            return;
        }
        let look = self.look();
        let mut at = f64::from(studio.playhead);
        let (base, font) = caption_base(studio);
        let columns = crate::caption_assist::caption_columns(
            &studio.timeline().video,
            CAPTION_WIDTH,
            look.1,
            base.as_ref().map_or(0.0, |style| style.tracking),
        );
        let lines = script_captions(&self.text, self.protected_terms(studio), columns * 2);
        let commands: Vec<Command> = lines
            .into_iter()
            .map(|(text, seconds)| {
                let command = caption_clip(text, at, seconds, look, base.as_ref());
                at += seconds;
                command
            })
            .collect();
        let count = commands.len();
        self.open = false;
        log::info!(
            "captions: placed {count} captions from a script, from {:.2} s",
            studio.playhead
        );
        let _told = crate::studio::Asked::told();
        studio.apply(Command::Batch {
            commands: font.into_iter().chain(commands).collect(),
        });
        studio.notify(&tf("captions.addedCaptions", &[&count]), false);
    }

    /// The sheet's clip through the transcriber on a worker, reporting into
    /// the sheet as it goes.
    fn run_sound(&mut self, studio: &mut Studio) {
        // The clip the panel shows, and no other: see `subject_clip`.
        let Some(clip) = self
            .subject_clip(studio, &sources(studio))
            .and_then(|id| studio.clip(&id))
            .cloned()
        else {
            self.message = t("captions.clipNoLongerTimeline");
            return;
        };
        let Some(media) = studio.project().media_by_id(&clip.media_id).cloned() else {
            self.message = t("captions.clipHasNoFile");
            return;
        };
        let Some((model, megabytes)) = installed(&studio.settings.transcribers)
            .get(self.model)
            .map(|model| (model.id.clone(), model.megabytes))
        else {
            self.message = t("captions.downloadTranscriberModelFirst");
            return;
        };
        let request = concat_speech::transcribe::TranscribeRequest {
            path: media.path.clone(),
            audio_stream: clip.audio_stream,
            source_start: clip.source_start,
            window: concat_project::speed::source_consumed(&clip, clip.duration),
            model_id: model.clone(),
            language: (!concat_speech::transcribe::english_only(&model))
                .then(|| self.language.clone())
                .flatten(),
        };
        let dirs = studio.host.dirs.clone();
        let transcriber = Arc::clone(&studio.host.transcriber);
        // The run as the bar lays it out: the sound read in at a few
        // hundred times its length, the model loaded unless it still is,
        // and whisper a window at a time - at the pace the last run on
        // this model measured, or the estimate by its size.
        let windows = (request.window / 30.0).ceil().max(1.0) as f32;
        let learned = self.timings.get(&model);
        let loaded = studio.host.transcriber.loaded_model().as_deref() == Some(model.as_str());
        let load = if loaded {
            0.0
        } else {
            learned.load.unwrap_or(0.5 + megabytes / 400.0)
        };
        let per_window = learned
            .per_unit
            .unwrap_or(0.3 + megabytes * WINDOW_SECONDS_PER_MB);
        self.pace = Pace::new(vec![
            (Stage::Reading, 0.2 + request.window as f32 / 400.0),
            (Stage::Loading, load),
            (Stage::Working, windows * per_window),
        ]);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.subject = Some(Subject {
            start: clip.start,
            speed: if clip.speed_curve.is_some() { 1.0 } else { clip.speed },
            reused: false,
            cancelled: cancelled.clone(),
            duration: clip.duration,
            look: self.look(),
            model,
            windows,
        });
        self.running = true;
        self.message.clear();
        let epoch = crate::host::project_epoch();
        let project = studio.session.as_ref().map(|session| PathBuf::from(session.path()));
        let timeline = studio.timeline().id.clone();
        let stop = cancelled.clone();
        spawn_long_in_project(
            move || {
                let cached = project.and_then(|root| {
                    crate::material_audio::cached_caption_segments(&root, &clip.media_id, &dirs, &request)
                });
                if stop.load(Ordering::Relaxed) { return None; }
                let reused = cached.is_some();
                let mut result = match cached {
                    Some(segments) => Ok(segments),
                    None => transcriber.transcribe(&dirs, &request, move |stage| {
                        let stop = stop.clone();
                        on_ui_in_project(epoch, move |studio, _, _| {
                            if !stop.load(Ordering::Relaxed) {
                                studio.handle(Msg::Captions(CaptionsMsg::Progress(stage)));
                            }
                        });
                    }),
                };
                if let Ok(segments) = &mut result && clip.speed_curve.is_some() {
                    retime_speech_curve(&clip, segments);
                }
                Some((result, reused, clip))
            },
            move |studio, _, _, finished| {
                let Some((result, reused, clip)) = finished else { return };
                if cancelled.load(Ordering::Relaxed) { return; }
                if studio.timeline().id != timeline || studio.clip(&clip.id) != Some(&clip)
                    || studio.project().media_by_id(&clip.media_id).is_none_or(|item| item.path != media.path) {
                    studio.captions.running = false;
                    studio.captions.subject = None;
                    studio.notify(&t("ai.proposalExpired"), true);
                    return;
                }
                if let Some(subject) = studio.captions.subject.as_mut() {
                    subject.reused = reused;
                }
                studio.handle(Msg::Captions(CaptionsMsg::Finished(result)));
            },
        );
    }

    /// Whether the model the sheet has chosen hears only English.
    fn english_only(&self, studio: &Studio) -> bool {
        installed(&studio.settings.transcribers)
            .get(self.model)
            .is_some_and(|model| concat_speech::transcribe::english_only(&model.id))
    }

    /// The sheet's language list: "Auto-detect", then every language
    /// whisper knows by its own name. An English-only model hears English
    /// and nothing else, so its list is English alone, and is not a choice.
    /// Empty while the sheet is closed, which is most of the time.
    pub fn language_rows(&self, studio: &Studio) -> Vec<slint::SharedString> {
        if !self.open && !self.shown {
            return Vec::new();
        }
        if self.english_only(studio) {
            return vec![ENGLISH.into()];
        }
        std::iter::once(t("captions.autoDetect").into())
            .chain(
                concat_speech::transcribe::LANGUAGES
                    .iter()
                    .map(|(_, name)| (*name).into()),
            )
            .collect()
    }

    fn bind_workbench_edits() {
        use crate::host::Shell;
        Shell::with(|_, app| {
            let panel = app.global::<crate::ui::CaptionWorkbench>();
            app.global::<crate::ui::CaptionAssist>().on_apply_wrap(|id| {
                Shell::with(|shell, app| {
                    shell.studio.borrow_mut().handle(Msg::Captions(CaptionsMsg::Assist(
                        id.to_string(), crate::caption_assist::Action::Wrap,
                    )));
                    shell.studio.borrow_mut().refresh_art();
                    shell.studio.borrow().publish(&app, &shell.models);
                });
            });
            panel.on_words_edited(|id, text, caret| {
                Shell::with(|shell, app| {
                    shell.studio.borrow_mut().handle(Msg::Captions(CaptionsMsg::WorkbenchDraft(
                        id.to_string(), text.to_string(), caret,
                    )));
                    shell.studio.borrow().publish_lanes(&app, &shell.models);
                });
            });
            panel.on_select_all_changed(|on| {
                Shell::with(|shell, app| {
                    shell.studio.borrow_mut().handle(Msg::Captions(CaptionsMsg::WorkbenchSelectAll(on)));
                    shell.studio.borrow().publish(&app, &shell.models);
                });
            });
            panel.on_format_apply(|format| {
                Shell::with(|shell, app| {
                    shell.studio.borrow_mut().handle(Msg::Captions(CaptionsMsg::WorkbenchFormat(format)));
                    shell.studio.borrow_mut().refresh_art();
                    shell.studio.borrow().publish(&app, &shell.models);
                });
            });
        });
    }

    fn workbench_scope(studio: &Studio) -> Option<(String, String)> {
        let session = studio.session.as_ref()?;
        Some((session.path().to_owned(), studio.timeline().id.clone()))
    }

    fn workbench_tracks(studio: &Studio) -> Vec<&concat_project::model::Track> {
        let view = studio.view();
        view.timeline
            .tracks
            .iter()
            .filter(|track| view.has_captions(&track.id))
            .collect()
    }

    fn workbench_track<'a>(&'a self, studio: &Studio) -> Option<&'a str> {
        let (scope, track) = self.workbench_track.as_ref()?;
        (Some(scope) == Self::workbench_scope(studio).as_ref()
            && studio.timeline().tracks.iter().any(|lane| lane.id == *track)
            && studio.view().has_captions(track))
        .then_some(track.as_str())
    }

    fn workbench_row<'a>(
        &self,
        studio: &'a Studio,
        id: &str,
    ) -> Option<&'a concat_project::model::Clip> {
        let track = self.workbench_track(studio)?;
        studio.view().caption(track, id)
    }

    fn pick_workbench_track(&mut self, studio: &Studio, index: i32) {
        self.workbench_track = Self::workbench_scope(studio).and_then(|scope| {
            let track = Self::workbench_tracks(studio)
                .get(usize::try_from(index).ok()?)?
                .id
                .clone();
            Some((scope, track))
        });
    }

    fn locate_workbench_row(&self, studio: &mut Studio, id: &str) {
        let Some(start) = self.workbench_row(studio, id).map(|clip| clip.start) else {
            return;
        };
        studio.flush_commit();
        studio.end_audition();
        studio.transition_selected = None;
        studio.selection = vec![id.to_owned()];
        studio.seek(start as f32);
    }

    fn edit_workbench_row(&self, studio: &mut Studio, id: &str, text: &str, caret: Option<i32>) {
        if !self
            .workbench_row(studio, id)
            .is_some_and(|clip| !studio.locked(&clip.track_id))
        {
            return;
        }
        if studio.sole_selection().as_deref() == Some(id) {
            // Type into the inspector's pending edit. Switching sentences,
            // saving and invoking another command all flush that same draft.
            studio.clip_set_words(text, caret.unwrap_or(-1));
            if caret.is_none() {
                studio.flush_commit_as_command();
            }
        }
    }

    fn find_corrections(&mut self, studio: &mut Studio, needle: &str, replacement: &str) {
        if !needle.is_empty() {
            self.preview_corrections(studio, |words| {
                words.match_indices(needle).map(|(at, hit)| (at..at + hit.len(), replacement)).collect()
            });
        }
    }

    fn protected_terms(&self, studio: &Studio) -> &[String] {
        self.layout_terms
            .as_ref()
            .filter(|(scope, _)| Self::workbench_scope(studio).as_ref() == Some(scope))
            .map_or(&[], |(_, names)| names.as_slice())
    }

    fn remember_layout_terms<'a>(
        &mut self,
        studio: &Studio,
        table: &'a str,
    ) -> Option<Vec<(&'a str, &'a str)>> {
        let terms = parse_caption_terms(table);
        self.layout_terms = Self::workbench_scope(studio).zip(terms.as_ref().map(|terms| {
            let mut names: Vec<_> = terms
                .iter()
                .flat_map(|&(variant, canonical)| [variant.to_owned(), canonical.to_owned()])
                .collect();
            names.sort_unstable();
            names.dedup();
            names
        }));
        terms
    }

    fn find_term_corrections(&mut self, studio: &mut Studio, table: &str) {
        let Some(terms) = self.remember_layout_terms(studio, table) else {
            self.correction = None;
            studio.notify(&t("captions.termInvalid"), true);
            return;
        };
        if !terms.is_empty() {
            self.preview_corrections(studio, |words| replace_caption_terms(words, &terms));
        }
    }

    fn correction_tracks(&self, studio: &Studio) -> Vec<String> {
        if self.correction_all_tracks {
            Self::workbench_tracks(studio).into_iter().filter(|track| !studio.locked(&track.id))
                .map(|track| track.id.clone()).collect()
        } else {
            self.workbench_track(studio).filter(|track| !studio.locked(track))
                .map(str::to_owned).into_iter().collect()
        }
    }

    fn preview_corrections<'a>(
        &mut self, studio: &mut Studio,
        matches: impl Fn(&str) -> Vec<(std::ops::Range<usize>, &'a str)>,
    ) {
        studio.flush_commit();
        self.correction = None;
        let tracks = self.correction_tracks(studio);
        let Some(scope) = Self::workbench_scope(studio) else { return };
        if tracks.is_empty() { return; }
        let mut rows: Vec<_> = studio
            .timeline()
            .clips
            .iter()
            .filter_map(|clip| {
                if !tracks.contains(&clip.track_id) || studio.view().caption(&clip.track_id, &clip.id).is_none() {
                    return None;
                }
                let original = clip.text.as_ref()?;
                let words = &original.content;
                let edits = matches(words);
                if edits.is_empty() { return None; }
                let mut revised = original.clone();
                // Right to left keeps every original offset valid and untouched styles in place.
                for (range, replacement) in edits.into_iter().rev() {
                    if revised.runs.is_empty() && revised.highlight.is_none() {
                        revised.content.replace_range(range, replacement);
                        continue;
                    }
                    let mut content = revised.content.clone();
                    let caret = content[..range.start].chars().count() + replacement.chars().count();
                    content.replace_range(range, replacement);
                    crate::caption_assist::set_words(&mut revised, &content, Some(caret));
                }
                (revised.content != *words).then(|| {
                    (
                        clip.start,
                        crate::ui::CaptionCorrectionRow {
                            id: clip.id.as_str().into(),
                            time: crate::format::frames_timecode(
                                clip.start as f32,
                                studio.frame_rate(),
                            )
                            .into(),
                            original: words.as_str().into(),
                            revised: revised.content.as_str().into(),
                            confirmed: false,
                        },
                        revised,
                    )
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.id.as_str().cmp(b.1.id.as_str()))
        });
        log::debug!("caption correction preview: {} matches across {} tracks, revision {}", rows.len(), tracks.len(), studio.edit_revision());
        self.correction = Some(CaptionCorrection {
            scope,
            tracks,
            revision: studio.edit_revision(),
            rows: rows.into_iter().map(|(_, row, text)| (row, text)).collect(),
        });
    }

    fn current_correction(&self, studio: &Studio) -> Option<&CaptionCorrection> {
        self.correction.as_ref().filter(|draft| {
            Self::workbench_scope(studio).as_ref() == Some(&draft.scope)
                && self.correction_tracks(studio) == draft.tracks
                && studio.edit_revision() == draft.revision
        })
    }

    fn apply_corrections(&mut self, studio: &mut Studio) {
        studio.flush_commit();
        let Some(draft) = self.current_correction(studio) else {
            self.correction = None;
            studio.notify(&t("captions.correctionExpired"), true);
            return;
        };
        let commands: Vec<_> = draft
            .rows
            .iter()
            .filter(|(row, _)| row.confirmed)
            .filter_map(|(row, revised)| {
                let clip = studio.clip(row.id.as_str())?;
                if !draft.tracks.contains(&clip.track_id) { return None; }
                let original = studio.view().caption(&clip.track_id, &clip.id)?.text.as_ref()?;
                if original.content != row.original.as_str() { return None; }
                let text = revised.clone();
                Some(Command::UpdateClip {
                    clip_id: row.id.to_string(),
                    patch: concat_project::commands::ClipPatch {
                        text: Some(Some(text)),
                        ..Default::default()
                    },
                })
            })
            .collect();
        if !commands.is_empty() {
            studio.apply_manual_batch(commands);
            self.correction = None;
        }
    }

    /// Give existing imported or older captions a bounded layout box. The
    /// font shaper uses this pixel width during both preview and export,
    /// while intentional line breaks and subtitle times remain verbatim.
    fn auto_wrap(&self, studio: &mut Studio) {
        studio.flush_commit();
        let Some(track) = self.workbench_track(studio) else { return };
        if studio.locked(track) { return; }
        let commands: Vec<_> = studio.timeline().clips.iter()
            .filter(|clip| clip.kind == ClipKind::Text && clip.track_id == track)
            .filter_map(|clip| {
                let mut text = clip.text.clone()?;
                if text.max_width > 0.0 && text.max_width <= CAPTION_WIDTH { return None; }
                text.max_width = CAPTION_WIDTH;
                Some(Command::UpdateClip { clip_id: clip.id.clone(),
                    patch: concat_project::commands::ClipPatch {
                        text: Some(Some(text)), ..Default::default()
                    }
                })
            }).collect();
        let count = commands.len().to_string();
        if !commands.is_empty() { studio.apply_manual_batch(commands); }
        studio.notify(&tf("captions.autoWrapCount", &[&count]), false);
    }

    fn set_style_override(&self, studio: &mut Studio, value: bool) {
        studio.flush_commit();
        let Some(clip) = studio
            .sole_selection()
            .and_then(|id| self.workbench_row(studio, &id))
        else {
            return;
        };
        if !studio.locked(&clip.track_id) && clip.text.is_some() {
            studio.apply(Command::UpdateClip {
                clip_id: clip.id.clone(),
                patch: concat_project::commands::ClipPatch {
                    caption_style_override: Some(value),
                    ..Default::default()
                },
            });
        }
    }

    fn save_workbench_look(&mut self, studio: &mut Studio, name: &str) {
        studio.flush_commit();
        let Some(clip) = studio
            .sole_selection()
            .and_then(|id| self.workbench_row(studio, &id))
        else {
            return;
        };
        let Some(style) = clip
            .text
            .as_ref()
            .filter(|_| !studio.locked(&clip.track_id))
        else {
            return;
        };
        let name = name.trim();
        let key = name.to_lowercase();
        if studio
            .text_presets
            .iter()
            .any(|preset| preset.name.to_lowercase() == key)
        {
            studio.notify(&t("captions.lookNameTaken"), true);
            return;
        }
        match crate::presets::save_caption_look(&studio.host.dirs, name, style, clip.offset_y) {
            Ok(id) => {
                studio.text_presets = crate::presets::all(&studio.host.dirs);
                studio.prefs.caption_style = Some(id);
                studio.prefs.save(&studio.host.dirs);
                self.style_query.clear();
                studio.notify(&tf("captions.lookSaved", &[&name]), false);
            }
            Err(error) => {
                use std::io::ErrorKind;
                let message = match error.kind() {
                    ErrorKind::AlreadyExists => t("captions.lookNameTaken"),
                    ErrorKind::InvalidInput => t("captions.lookNameInvalid"),
                    ErrorKind::InvalidData => t("captions.lookStyleInvalid"),
                    _ => tf("captions.lookSaveFailed", &[&error]),
                };
                studio.notify(&message, true);
            }
        }
    }

    fn apply_caption_format(&self, studio: &mut Studio, format: &crate::ui::CaptionFormat) {
        studio.flush_commit();
        let Some(track) = self.workbench_track(studio) else {
            return;
        };
        let Some(reference) = self.workbench_row(studio, format.id.as_str()) else {
            return;
        };
        if studio.locked(track)
            || studio.sole_selection().as_deref() != Some(format.id.as_str())
            || (format.scope == 1 && !self.cut_is_current(studio))
        {
            return;
        }
        let mut commands = Vec::new();
        for clip in studio.view().captions(track) {
            let included = match format.scope {
                0 => clip.id == format.id.as_str(),
                1 => self.cut_ids.contains(&clip.id),
                2 => true,
                _ => false,
            };
            if included {
                format_sentence(clip, reference, format, &mut commands);
            }
        }
        if commands.is_empty() {
            studio.notify(&t("captions.styleNoChange"), false);
        } else {
            studio.apply_manual_batch(commands);
        }
    }

    fn apply_workbench_style(&self, studio: &mut Studio, checked_only: bool, position: i32) {
        studio.flush_commit();
        let Some(track) = self.workbench_track(studio) else {
            return;
        };
        let Some(reference) = studio
            .sole_selection()
            .and_then(|id| self.workbench_row(studio, &id))
        else {
            return;
        };
        if reference.text.is_none() || studio.locked(track) || (checked_only && !self.cut_is_current(studio)) {
            return;
        }

        let Some(preset) = studio
            .text_presets
            .iter()
            .find(|preset| preset.id == caption_style_id(studio))
        else {
            return;
        };
        let mut commands = Vec::new();
        let mut font_changed = false;
        let y = usize::try_from(position)
            .ok()
            .and_then(|index| CAPTION_OFFSETS.get(index).copied())
            .or(preset.offset_y);
        for clip in &studio.timeline().clips {
            if clip.track_id != track
                || clip.kind != ClipKind::Text
                || (checked_only && !self.cut_ids.contains(&clip.id))
            {
                continue;
            }
            font_changed |= style_sentence(clip, Some(reference), &preset.style, y, &mut commands);
        }
        if commands.is_empty() {
            studio.notify(&t("captions.styleNoChange"), false);
            return;
        }
        let family = preset.style.font_family.trim().trim_matches('"');
        let font = crate::presets::install_font(&studio.host.dirs, preset).or_else(|| {
            if !font_changed
                || studio
                    .project()
                    .fonts
                    .iter()
                    .any(|font| font.family == family)
            {
                return None;
            }
            studio
                .installed_fonts
                .iter()
                .find(|(held, _)| held == family)
                .cloned()
        });
        if let Some((family, path)) = font {
            commands.insert(0, Command::AddFont { family, path });
        }
        studio.apply_manual_batch(commands);
    }

    fn cut_is_current(&self, studio: &Studio) -> bool {
        Self::workbench_scope(studio)
            .map(|scope| (scope, studio.edit_revision()))
            .is_some_and(|key| self.cut_revision.as_ref() == Some(&key))
    }

    /// The table header's select-all box: checks or clears every unlocked
    /// caption on the current track at once.
    fn check_all_cuts(&mut self, studio: &Studio, checked: bool) {
        let Some(track) = self.workbench_track(studio) else {
            return;
        };
        let ids: Vec<String> = studio
            .view()
            .captions(track)
            .into_iter()
            .filter(|clip| !studio.locked(&clip.track_id))
            .map(|clip| clip.id.clone())
            .collect();
        for id in ids {
            self.check_cut(studio, id, checked);
        }
    }

    fn check_cut(&mut self, studio: &Studio, id: String, checked: bool) {
        if !self
            .workbench_row(studio, &id)
            .is_some_and(|clip| !studio.locked(&clip.track_id))
        {
            return;
        }
        if !self.cut_is_current(studio) {
            self.cut_ids.clear();
            self.cut_revision =
                Self::workbench_scope(studio).map(|scope| (scope, studio.edit_revision()));
        }
        self.cut_ids.retain(|old| old != &id);
        if checked {
            self.cut_ids.push(id);
        }
        self.cut_previewed = false;
    }

    fn try_cut(
        &self,
        studio: &Studio,
    ) -> Result<(Command, concat_project::model::Project), String> {
        let invalid = || t("captions.cutUnavailable");
        let track = self.workbench_track(studio).ok_or_else(invalid)?;
        let timeline = studio.timeline();
        let mut sources = timeline.clips.iter().filter(|clip| {
            clip.kind == ClipKind::Video
                && Some(clip.track_id.as_str()) == timeline.background_lane()
                && !self.cut_ids.is_empty()
                && self.cut_ids.iter().all(|id| {
                    self.workbench_row(studio, id).is_some_and(|row| {
                        row.start >= clip.start
                            && row.start + row.duration <= clip.start + clip.duration
                    })
                })
        });
        let source = sources.next().ok_or_else(invalid)?;
        if sources.next().is_some() {
            return Err(invalid());
        }
        let (command, project) = studio
            .session
            .as_ref()
            .ok_or_else(invalid)?
            .preview_caption_removal(source.id.clone(), track.to_owned(), self.cut_ids.clone())
            .map_err(|error| match error {
                concat_project::CommandError::InvalidPauseSpans
                | concat_project::CommandError::InvalidCaptionRemoval => invalid(),
                concat_project::CommandError::PauseWouldRemoveSubtitle
                | concat_project::CommandError::PauseWouldTrimKeyframedSubtitle => {
                    t("captions.cutProtected")
                }
                _ => error.to_string(),
            })?;
        let project = studio.visible_scratch(project);
        let locked = timeline.tracks.iter().any(|track| {
            studio.locked(&track.id)
                && !timeline
                    .clips
                    .iter()
                    .filter(|clip| clip.track_id == track.id)
                    .eq(project
                        .active()
                        .clips
                        .iter()
                        .filter(|clip| clip.track_id == track.id))
        });
        if locked {
            return Err(t("captions.cutLocked"));
        }
        Ok((command, project))
    }

    fn cut_sentences(&mut self, studio: &mut Studio, apply: bool) {
        if !apply { self.word_cut_draft = None; }
        studio.flush_commit();
        if !self.cut_is_current(studio) || (apply && !self.cut_previewed) {
            self.cut_previewed = false;
            studio.notify(&t("ai.proposalExpired"), true);
            return;
        }
        self.cut_previewed = false;
        match self.try_cut(studio) {
            Ok((command, _)) if apply => {
                studio.close_source();
                studio.apply(command);
            }
            Ok((_, project)) => {
                self.cut_previewed = studio.preview_scratch(&project, t("captions.cutPreview"));
                if !self.cut_previewed {
                    studio.notify(&t("ai.previewUnavailable"), true);
                }
            }
            Err(message) => studio.notify(&message, true),
        }
    }

    fn cut_word(&mut self, studio: &mut Studio, id: String, index: i32, apply: bool) {
        if !apply { self.cut_previewed = false; }
        studio.flush_commit();
        let Some(scope) = Self::workbench_scope(studio) else { return };
        let key = (scope, studio.edit_revision(), id.clone(), index);
        if apply && self.word_cut_draft.as_ref() != Some(&key) {
            studio.notify(&t("ai.proposalExpired"), true);
            return;
        }
        self.word_cut_draft = None;
        let plan = (|| {
            let (edited, command) = crate::caption_assist::plan_word_cut(
                studio, self.workbench_track(studio), &id, index,
            )?;
            let session = studio.session.as_ref().ok_or_else(|| t("captions.cutUnavailable"))?;
            let project = session.preview_manual_batch(std::slice::from_ref(&edited), vec![command.clone()])
                .map_err(|error| {
                    log::warn!("word cut trial refused: {error}");
                    t("captions.cutUnavailable")
                })?;
            let timeline = studio.timeline();
            if timeline.tracks.iter().any(|track| studio.locked(&track.id)
                && !timeline.clips.iter().filter(|clip| clip.track_id == track.id)
                    .eq(project.active().clips.iter().filter(|clip| clip.track_id == track.id))) {
                return Err(t("captions.cutLocked"));
            }
            Ok((edited, command, project))
        })();
        match plan {
            Ok((edited, command, _)) if apply => {
                studio.close_source();
                studio.apply_manual_batch(vec![
                    Command::UpdateClip { clip_id: edited.id, patch: concat_project::commands::ClipPatch {
                        text: Some(edited.text), ..Default::default()
                    }},
                    command,
                ]);
            }
            Ok((_, _, project)) => {
                if studio.preview_scratch(&project, t("captions.wordCutPreview")) {
                    self.word_cut_draft = Some(key);
                } else {
                    studio.notify(&t("ai.previewUnavailable"), true);
                }
            }
            Err(message) => studio.notify(&message, true),
        }
    }

    pub fn publish_workbench(
        &self,
        studio: &Studio,
        global: crate::ui::CaptionWorkbench<'_>,
        assist: crate::ui::CaptionAssist<'_>,
    ) {
        use slint::{Model, VecModel};

        if !self.shown || studio.session.is_none() {
            return;
        }
        self.publish_bilingual(studio, &global);
        let tracks = Self::workbench_tracks(studio);
        let track_id = self.workbench_track(studio);
        let layout_terms = self.protected_terms(studio);
        let cut_index = self.word_cut_draft.as_ref()
            .filter(|(scope, revision, id, _)| Self::workbench_scope(studio).as_ref() == Some(scope)
                && studio.edit_revision() == *revision
                && studio.sole_selection().as_deref() == Some(id.as_str()))
            .map_or(-1, |(_, _, _, index)| *index);
        assist.set_word_cut_apply_index(cut_index);
        crate::caption_assist::publish(studio, track_id, layout_terms, assist);
        let names: Vec<slint::SharedString> = tracks
            .iter()
            .map(|track| track.id.as_str().into())
            .collect();
        if !global.get_tracks().iter().eq(names.iter().cloned()) {
            global.set_tracks(std::rc::Rc::new(VecModel::from(names)).into());
        }
        let index = tracks
            .iter()
            .position(|track| Some(track.id.as_str()) == track_id)
            .map_or(-1, |index| index as i32);
        if global.get_track() != index {
            global.set_track(index);
        }

        let clips = track_id.map_or_else(Vec::new, |track| studio.view().captions(track));
        let correction = self.current_correction(studio);
        let correction_rows = correction.map_or(&[][..], |draft| draft.rows.as_slice());
        if !global
            .get_corrections()
            .iter()
            .eq(correction_rows.iter().map(|(row, _)| row.clone()))
        {
            global
                .set_corrections(std::rc::Rc::new(VecModel::from(
                    correction_rows.iter().map(|(row, _)| row.clone()).collect::<Vec<_>>(),
                )).into());
        }
        global.set_correction_empty(correction.is_some_and(|draft| draft.rows.is_empty()));
        global.set_correction_all_tracks(self.correction_all_tracks);
        global.set_can_correct(!self.correction_tracks(studio).is_empty());
        global.set_can_auto_wrap(track_id.is_some_and(|track| !studio.locked(track)));
        let selected_count = correction_rows.iter().filter(|(row, _)| row.confirmed).count();
        global.set_can_replace(selected_count > 0);
        global.set_correction_count(if correction.is_some() {
            tf("captions.correctionCount", &[&selected_count.to_string(), &correction_rows.len().to_string()]).into()
        } else { "".into() });
        let cut_current = self.cut_is_current(studio);
        global.set_can_preview(cut_current && !self.cut_ids.is_empty());
        global.set_can_apply(cut_current && self.cut_previewed);
        let selected_id = studio.sole_selection();
        let index = clips
            .iter()
            .position(|clip| Some(clip.id.as_str()) == selected_id.as_deref())
            .map_or(-1, |index| index as i32);
        global.set_selected_index(index);
        let rows: Vec<_> = clips
            .into_iter()
            .enumerate()
            .map(|(index, clip)| crate::ui::CaptionWorkbenchRow {
                id: clip.id.as_str().into(),
                ordinal: (index + 1) as i32,
                checked: cut_current && self.cut_ids.contains(&clip.id),
                checkable: !studio.locked(&clip.track_id),
                time: crate::format::frames_timecode(clip.start as f32, studio.frame_rate()).into(),
                duration: format!("{:.2}s", clip.duration as f32 / studio.frame_rate()).into(),
                content: crate::project_view::text_body(clip).into(),
            })
            .collect();
        let checkable = rows.iter().filter(|row| row.checkable).count();
        let checked = rows.iter().filter(|row| row.checkable && row.checked).count();
        let all_checked = checkable > 0 && checked == checkable;
        if global.get_all_checked() != all_checked {
            global.set_all_checked(all_checked);
        }
        if !global.get_rows().iter().eq(rows.iter().cloned()) {
            global.set_rows(std::rc::Rc::new(VecModel::from(rows)).into());
        }

        let selected = selected_id.and_then(|id| self.workbench_row(studio, &id));
        let id = selected.map_or("", |clip| clip.id.as_str());
        let words = selected.map_or("", crate::project_view::text_body);
        if global.get_selected() != id {
            global.set_selected(id.into());
        }
        if global.get_words() != words {
            global.set_words(words.into());
        }
        let editable = selected.is_some_and(|clip| !studio.locked(&clip.track_id));
        global.set_can_style(editable && selected.is_some_and(|clip| clip.text.is_some()));
        let choice = selected.and_then(caption_style_override);
        global.set_style_mode(match choice {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        });
        if global.get_editable() != editable {
            global.set_editable(editable);
        }
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> CaptionsSheetData {
        let sources = if self.open || self.shown {
            sources(studio)
        } else {
            Vec::new()
        };
        let source = self
            .subject_clip(studio, &sources)
            .and_then(|id| sources.iter().position(|source| source.id == id))
            .map_or(-1, |index| index as i32);
        let labels: Vec<slint::SharedString> = sources
            .into_iter()
            .map(|source| source.label.into())
            .collect();
        let english_only = self.english_only(studio);
        CaptionsSheetData {
            open: self.open,
            from_voice: self.from_voice,
            sources: std::rc::Rc::new(slint::VecModel::from(labels)).into(),
            source,
            text: self.text.as_str().into(),
            model: self.model as i32,
            language: if english_only {
                0
            } else {
                language_row(self.language.as_deref()) as i32
            },
            language_fixed: english_only,
            placement: self.placement as i32,
            size: self.size as i32,
            running: self.running,
            progress: self.pace.floor,
            ceiling: self.pace.ceiling,
            step: self.pace.step,
            left: self.pace.left,
            stage: match self.pace.stage() {
                Some(Stage::Loading) => t("captions.loadingTheModel"),
                Some(Stage::Working) => t("captions.transcribing"),
                _ => t("captions.readingTheSound"),
            }
            .into(),
            ready: !installed(&studio.settings.transcribers).is_empty(),
            message: self.message.as_str().into(),
        }
    }
}

/// English, as the language list names it.
const ENGLISH: &str = "English";

/// The language list's row for `code`: 0, "Auto-detect", for none and
/// for a code the list does not have.
fn language_row(code: Option<&str>) -> usize {
    code.and_then(|code| {
        concat_speech::transcribe::LANGUAGES
            .iter()
            .position(|(known, _)| *known == code)
    })
    .map_or(0, |index| index + 1)
}

/// The language at row `index` of the list; `None` for "Auto-detect" and
/// for a row past its end.
fn language_at(index: i32) -> Option<String> {
    usize::try_from(index)
        .ok()
        .and_then(|row| row.checked_sub(1))
        .and_then(|row| concat_speech::transcribe::LANGUAGES.get(row))
        .map(|(code, _)| (*code).to_owned())
}

/// Both cached and newly transcribed segments use window-relative source
/// seconds. For ramps map each boundary before laying out captions at 1x.
fn retime_speech_curve(clip: &concat_project::model::Clip, segments: &mut [Segment]) {
    let map = |start, end| {
        concat_project::ducking::timeline_spans(clip, &[(start, end)])
            .first().map(|&(a, b)| (a - clip.start, b - clip.start))
    };
    for segment in segments {
        if let Some(span) = map(segment.start, segment.end) {
            (segment.start, segment.end) = span;
        }
        for word in &mut segment.words {
            if let Some(span) = map(word.start, word.stop) {
                (word.start, word.stop) = span;
            }
        }
    }
}

/// Imported cues keep the file's timing, including captions shorter than
/// generated speech segments. The title command applies the engine's minimum
/// clip duration where needed.
fn speech_commands(
    cues: Vec<srt::Cue>,
    segments: &[Segment],
    subject: &Subject,
    look: (f64, f64),
    base: Option<&TextStyle>,
) -> Vec<Command> {
    use concat_project::caption_timing::{CaptionHighlight, CaptionToken, TimingOrigin};
    cues.into_iter().filter(|cue| !cue.text.trim().is_empty()).map(|cue| {
        let text = cue.text.trim();
        let mut command = caption_clip(text.to_owned(), cue.start, cue.end - cue.start, look, base);
        if let Command::AddTextClip { style: Some(style), .. } = &mut command {
            let mut matches = segments.iter().filter_map(|segment| {
                let mut matches = segment.text.match_indices(text);
                let (byte, _) = matches.next()?;
                if matches.next().is_some() { return None; }
                let start = subject.start + segment.start / subject.speed;
                let end = subject.start + segment.end / subject.speed;
                if cue.start < start - 0.001 || cue.end > end + 0.001 { return None; }
                Some((segment, segment.text[..byte].chars().count()))
            });
            if let Some((segment, offset)) = matches.next().filter(|_| matches.next().is_none()) {
                let length = text.chars().count();
                let tokens: Vec<_> = segment.words.iter().filter_map(|word| {
                    let start = subject.start + word.start / subject.speed - cue.start;
                    let stop = subject.start + word.stop / subject.speed - cue.start;
                    (word.first >= offset && word.end <= offset + length && start >= 0.0 && stop <= cue.end - cue.start).then(|| CaptionToken {
                        first: word.first - offset, end: word.end - offset, start, stop, origin: TimingOrigin::Recognizer,
                    })
                }).collect();
                if !tokens.is_empty() {
                    style.highlight = Some(CaptionHighlight { text: text.into(), enabled: false, color: "#ffd54f".into(), tokens });
                }
            }
        }
        command
    }).collect()
}

fn srt_commands(cues: Vec<srt::Cue>, look: (f64, f64), base: Option<&TextStyle>) -> Vec<Command> {
    cues.into_iter()
        .filter(|cue| !cue.text.trim().is_empty())
        .map(|cue| {
            caption_clip(
                cue.text.trim().to_owned(),
                cue.start,
                cue.end - cue.start,
                look,
                base,
            )
        })
        .collect()
}

/// The lane an SRT export writes out.
struct ExportLane {
    track_id: String,
    /// Chosen as the lane with the most titles, not by a selected title.
    busiest: bool,
}

/// The lane whose titles are written out as captions: the selected
/// title's; or with no title selected, the lane with the most titles -
/// captions come many to a lane, a title card one or two, and nothing
/// else in the document tells them apart (see `srt::busiest_title_lane`).
/// None when the timeline has no title.
fn export_lane(studio: &Studio) -> Option<ExportLane> {
    let selected = studio
        .sole_selection()
        .and_then(|id| studio.clip(&id))
        .filter(|clip| clip.kind == ClipKind::Text)
        .map(|clip| clip.track_id.clone());
    match selected {
        Some(track_id) => Some(ExportLane {
            track_id,
            busiest: false,
        }),
        None => srt::busiest_title_lane(studio.timeline()).map(|track_id| ExportLane {
            track_id,
            busiest: true,
        }),
    }
}

/// The name an export is offered under: the project's, as one file name,
/// or "captions" with no project or no usable name.
fn file_stem(studio: &Studio) -> String {
    let name = studio
        .session
        .as_ref()
        .map(|session| session.settings().name)
        .unwrap_or_default();
    let stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if stem.is_empty() {
        "captions".to_owned()
    } else {
        stem.to_owned()
    }
}

/// `name` in `dir`, or `name (2)`, `name (3)`... until nothing there is
/// written over.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

/// [`CaptionsPane::subject_clip`] with the studio taken out: `selected`
/// the sole selection, `chosen_with` the selection when `clip` was chosen,
/// and `sounds` whether a clip is on the timeline with sound.
fn follow_selection(
    selected: Option<String>,
    chosen_with: Option<&str>,
    clip: Option<&str>,
    sounds: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(selected) = selected.filter(|id| sounds(id))
        && Some(selected.as_str()) != chosen_with
    {
        return Some(selected);
    }
    clip.filter(|id| sounds(id)).map(str::to_owned)
}

/// A clip on the timeline whose voice can be captioned, as the sheet's
/// list shows it.
struct Source {
    id: String,
    label: String,
}

/// The clips on the current timeline that have sound, in the order they
/// play: an audio clip, or a video whose file has an audio stream.
fn sources(studio: &Studio) -> Vec<Source> {
    let project = studio.project();
    let mut clips: Vec<_> = studio
        .timeline()
        .clips
        .iter()
        .filter(|clip| studio.clip_has_sound(clip))
        .map(|clip| {
            let name = project
                .media_by_id(&clip.media_id)
                .map_or(clip.name.as_str(), |media| media.name.as_str());
            (clip.start, clip.id.clone(), name.to_owned())
        })
        .collect();
    clips.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    clips
        .into_iter()
        .map(|(start, id, name)| Source {
            id,
            label: source_label(&name, start),
        })
        .collect()
}

/// A clip as the list names it: its file and where it starts on the
/// timeline, so two clips of one file are told apart.
fn source_label(name: &str, start: f64) -> String {
    let seconds = start.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{name} · {hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{name} · {minutes}:{seconds:02}")
    }
}

/// One caption as a title clip: its words, when and for how long, and
/// its look.
fn caption_clip(
    text: String,
    start: f64,
    duration: f64,
    look: (f64, f64),
    base: Option<&TextStyle>,
) -> Command {
    let (offset_y, font_size) = look;
    // The kept look where there is one - family, weight, colours, stroke,
    // shadow, background - at the caption's own size and place; the
    // bundled face otherwise.
    let style = match base {
        Some(base) => TextStyle {
            content: text,
            font_size,
            max_width: CAPTION_WIDTH,
            max_height: 0.0,
            // Runs are some words' looks, and these are other words.
            runs: Vec::new(),
            highlight: None,
            ..base.clone()
        },
        None => TextStyle {
            content: text,
            font_family: "Hanken Grotesk".to_owned(),
            font_size,
            font_weight: 600.0,
            max_width: CAPTION_WIDTH,
            ..TextStyle::default()
        },
    };
    Command::AddTextClip {
        track_id: None,
        above: true,
        start,
        style: Some(style),
        duration: Some(duration),
        offset_y: Some(offset_y),
    }
}

/// A zero choice leaves the field alone, including custom colours, words,
/// hand-entered line breaks and existing timing. Never flatten animated Y.
fn format_sentence(
    clip: &concat_project::model::Clip,
    reference: &concat_project::model::Clip,
    format: &crate::ui::CaptionFormat,
    commands: &mut Vec<Command>,
) {
    let Some(text) = &clip.text else { return };
    let mut style = text.clone();
    let choice = |index: i32| usize::try_from(index).ok().and_then(|i| i.checked_sub(1));
    if let Some(size) = choice(format.size).and_then(|i| CAPTION_SIZES.get(i)) {
        style.font_size = *size;
    }
    if let Some(spacing) = choice(format.spacing).and_then(|i| [1.0, 1.2, 1.5].get(i).copied()) {
        style.line_height = spacing;
    }
    if let Some(stroke) = choice(format.stroke).and_then(|i| [0.0, 0.002, 0.004].get(i).copied()) {
        style.stroke_width = stroke;
    }
    if let Some(plate) = choice(format.plate).and_then(|i| ["", "#00000099", "#000000"].get(i).copied()) {
        style.background = plate.to_owned();
    }
    let y = choice(format.position).and_then(|i| CAPTION_OFFSETS.get(i).copied());
    style_sentence(clip, (format.scope != 0).then_some(reference), &style, y, commands);
}

/// Both the quick controls and the text library edit only matching fields.
/// An explicit per-sentence choice takes priority over the reference style.
fn style_sentence(
    clip: &concat_project::model::Clip,
    reference: Option<&concat_project::model::Clip>,
    look: &TextStyle,
    position: Option<f64>,
    commands: &mut Vec<Command>,
) -> bool {
    let Some(text) = &clip.text else { return false };
    let choice = caption_style_override(clip);
    if reference.is_some() && choice == Some(true) {
        return false;
    }
    let reference = reference.filter(|_| choice != Some(false));
    let mut styled = text.clone();
    macro_rules! follow {
        ($($field:ident),+ $(,)?) => {
            $(if reference.and_then(|c| c.text.as_ref()).is_none_or(|r| r.$field == text.$field) {
                styled.$field = look.$field.clone();
            })+
        };
    }
    follow!(
        font_family,
        font_size,
        font_weight,
        color,
        stroke_width,
        stroke_color,
        background,
        line_height
    );
    let font_changed = styled.font_family != text.font_family;
    if styled != *text {
        commands.push(Command::UpdateClip {
            clip_id: clip.id.clone(),
            patch: concat_project::commands::ClipPatch {
                text: Some(Some(styled)),
                ..Default::default()
            },
        });
    }
    if let Some(y) = position
        && reference.is_none_or(|r| r.offset_y == clip.offset_y)
        && clip.offset_y != y
        && !clip.is_keyed(concat_project::model::KeyProperty::OffsetY)
    {
        commands.push(Command::SetClipTransform {
            clip_id: clip.id.clone(),
            offset_x: None,
            offset_y: Some(y),
            scale: None,
            rotation: None,
            stretch_x: None,
            stretch_y: None,
        });
    }
    font_changed
}

fn caption_style_override(clip: &concat_project::model::Clip) -> Option<bool> {
    clip.extra
        .get(concat_project::commands::CAPTION_STYLE_OVERRIDE_KEY)
        .and_then(|value| value.as_bool())
}

fn parse_caption_terms(table: &str) -> Option<Vec<(&str, &str)>> {
    let mut terms = Vec::new();
    for line in table.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (variant, canonical) = line.split_once('→')?;
        let (variant, canonical) = (variant.trim(), canonical.trim());
        if variant.is_empty() || canonical.is_empty() || terms.iter().any(|(old, _)| *old == variant) {
            return None;
        }
        terms.push((variant, canonical));
    }
    terms.sort_by_key(|(variant, _)| std::cmp::Reverse(variant.len()));
    Some(terms)
}

fn replace_caption_terms<'a>(
    mut words: &str, terms: &[(&str, &'a str)],
) -> Vec<(std::ops::Range<usize>, &'a str)> {
    let len = words.len();
    let mut edits = Vec::new();
    while let Some(first) = words.chars().next() {
        if let Some((suffix, canonical)) = terms.iter().find_map(|(variant, canonical)| {
            words
                .strip_prefix(*variant)
                .map(|suffix| (suffix, *canonical))
        }) {
            edits.push((len - words.len()..len - suffix.len(), canonical));
            words = suffix;
        } else {
            words = &words[first.len_utf8()..];
        }
    }
    edits
}

fn chinese_punctuation(words: &str) -> Vec<(std::ops::Range<usize>, &'static str)> {
    fn han(ch: char) -> bool {
        matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
    }

    let mut chars = words.char_indices().peekable();
    let mut previous = None;
    let mut edits = Vec::new();
    while let Some((at, ch)) = chars.next() {
        let next = chars.peek().map(|&(_, ch)| ch);
        let adjacent = previous.is_some_and(han) || next.is_some_and(han);
        let between_han_and_break =
            previous.is_some_and(han) && next.is_none_or(|next| next.is_whitespace() || han(next));
        let replacement = match ch {
            ',' if adjacent => Some("，"),
            ';' if adjacent => Some("；"),
            ':' if adjacent => Some("："),
            '?' if adjacent => Some("？"),
            '!' if adjacent => Some("！"),
            '.' if between_han_and_break => Some("。"),
            _ => None,
        };
        if let Some(replacement) = replacement {
            edits.push((at..at + ch.len_utf8(), replacement));
        }
        previous = Some(ch);
    }
    edits
}

/// The look captions are set in, before their own size and place: the
/// text preset picked on the sheet (`Preferences::caption_style`), with
/// the font it brings registered on the project in the same undo step;
/// or, for the plain preset or none, the look a title was kept as.
fn caption_base(studio: &Studio) -> (Option<TextStyle>, Option<Command>) {
    let picked = studio
        .prefs
        .caption_style
        .as_deref()
        .filter(|id| *id != "default")
        .and_then(|id| studio.text_presets.iter().find(|preset| preset.id == id));
    match picked {
        Some(preset) => (
            Some(preset.style.clone()),
            crate::presets::install_font(&studio.host.dirs, preset)
                .map(|(family, path)| Command::AddFont { family, path }),
        ),
        None => (studio.prefs.title_style.clone(), None),
    }
}

/// The preset the sheet shows as picked: the one remembered, while it is
/// still on the list, else the plain one.
pub fn caption_style_id(studio: &Studio) -> &str {
    studio
        .prefs
        .caption_style
        .as_deref()
        .filter(|id| studio.text_presets.iter().any(|preset| preset.id == *id))
        .unwrap_or("default")
}

/// Longest a caption line gets before it is wrapped: about what two lines
/// of broadcast subtitle hold, and what a reader takes in at a glance.
const CAPTION_CHARS: usize = 42;

/// A script as caption lines, each with how long it stays up: a line's
/// reading time at [`CHARS_PER_SECOND`], held to one second at least so
/// a short word is not a flicker, and seven at most so a long line does
/// not hang. A line break in the script is a break the author asked for;
/// within a paragraph a sentence is a caption, and a long sentence wraps
/// at its words.
fn script_captions(text: &str, terms: &[String], columns: usize) -> Vec<(String, f64)> {
    use concat_project::caption_layout::{recommended_hold, suggest_with_terms};

    let mut cues = Vec::new();
    for sentence in text.lines().flat_map(sentences) {
        let layout = suggest_with_terms(&sentence, columns.min(CAPTION_CHARS), 2, 1, terms);
        for line in layout.lines {
            let seconds = line.text.chars().count() as f64 / f64::from(CHARS_PER_SECOND);
            let minimum = recommended_hold(line.text).unwrap_or(1.0);
            cues.push((line.text.to_owned(), seconds.max(minimum).clamp(1.0, 7.0)));
        }
    }
    cues
}

/// A paragraph's sentences. A full stop, question or exclamation mark ends
/// one when it is followed by space or by the end - so "3.5" and "e.g." hold
/// together - and the CJK marks end one on their own.
fn sentences(paragraph: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = paragraph.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        let ends = match ch {
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => chars.peek().is_none_or(|next| next.is_whitespace()),
            _ => false,
        };
        if ends {
            let sentence = current.trim();
            if !sentence.is_empty() {
                out.push(sentence.to_owned());
            }
            current.clear();
        }
    }
    let rest = current.trim();
    if !rest.is_empty() {
        out.push(rest.to_owned());
    }
    out
}

fn caption_error(lang: &str, error: String) -> String {
    if lang != "zh-Hans" {
        return error;
    }
    if let Some((line, reason)) = error.strip_prefix("line ").and_then(|s| s.split_once(": "))
        && let Ok(line) = line.parse::<usize>()
    {
        let hint = match reason {
            "a cue number with no times after it" => "字幕序号后缺少时间码",
            "expected a cue number or its times" => "应填写字幕序号或起止时间码",
            "a dialogue line without a usable start time" => "开始时间无效",
            "a dialogue line without a usable end time" => "结束时间无效",
            "the cue ends before it starts" | "the dialogue ends before it starts" => {
                "结束时间早于开始时间"
            }
            "expected times as 00:00:00,000 --> 00:00:00,000" => {
                "请按 00:00:00,000 --> 00:00:00,000 的格式填写时间码"
            }
            _ => return error,
        };
        return format!("第 {line} 行，{hint}");
    }
    if let Some(model) = error.strip_prefix("model ")
        .and_then(|s| s.strip_suffix(" is not downloaded - see Settings > Transcriber"))
    {
        return format!("未找到语音模型 {model}，请在“设置 → 转录器”中下载。");
    }
    match error.as_str() {
        "nothing to transcribe: the clip covers no time" => return "片段时长为零，无法转写。".into(),
        "nothing to transcribe: the clip has no audio" => return "片段没有可转写的音频。".into(),
        "transcription cancelled" => return "已取消转写。".into(),
        _ => {}
    }
    match error.split_once(": ").map(|(cause, _)| cause) {
        Some("could not load the model") => "无法加载语音模型，请检查模型文件或重新下载。".into(),
        Some("could not start transcribing") => "无法启动转写，请检查模型和可用内存后重试。".into(),
        Some("could not hear the language") => "未能识别语言，请手动选择语言后重试。".into(),
        Some("transcription failed") => "语音转写失败，请检查音轨和所选模型后重试。".into(),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::{caption_error, script_captions, source_label};

    #[test]
    fn two_confirmed_corrections_restore_together_without_undoing_the_previous_pass() {
        use super::CaptionsMsg::*;
        use crate::{host::Host, panes::Msg::Captions, studio::Studio};
        use concat_host::{AppDirs, Session, projects};
        use concat_project::{Command, model::TextStyle};

        let root = tempfile::tempdir().unwrap();
        let info = projects::create(
            &root.path().to_string_lossy(), "QA09", 640, 360, 30, 1, [0, 0, 0, 255],
        ).unwrap();
        let dirs = AppDirs::under(&root.path().join("app"));
        let mut s = Studio::new(Host::start_in(dirs, None).unwrap());
        s.session = Some(Session::open_info(&info).unwrap());
        let track = s.timeline().tracks[0].id.clone();
        let mut ids = Vec::new();
        for (i, words) in ["甲, QA09", "乙 QA09", "丙 QA09"].iter().enumerate() {
            ids.push(s.apply(Command::AddTextClip {
                track_id: Some(track.clone()),
                above: true,
                start: i as f64,
                duration: Some(0.75),
                style: Some(TextStyle { content: (*words).into(), ..Default::default() }),
                offset_y: Some(0.3),
            }).unwrap());
        }
        let other_track = s.timeline().tracks[1].id.clone();
        let other = s.apply(Command::AddTextClip {
            track_id:Some(other_track), above:true, start:0.0,duration:Some(0.75),
            style:Some(TextStyle {content:"另轨 QA09".into(),..Default::default()}),offset_y:Some(0.3)
        }).unwrap();
        let other_text = |s: &Studio| s.clip(&other).unwrap().text.as_ref().unwrap().content.clone();
        let text = |s: &Studio, i: usize| {
            s.clip(&ids[i]).unwrap().text.as_ref().unwrap().content.clone()
        };
        let original = s.timeline().clone();
        s.handle(Captions(WorkbenchTrack(0)));
        s.handle(Captions(WorkbenchFind("甲,".into(), "甲，".into())));
        s.handle(Captions(WorkbenchConfirm(ids[0].clone(), true)));
        s.handle(Captions(WorkbenchReplace));
        assert_eq!(text(&s, 0), "甲， QA09");
        let before = s.timeline().clone();

        s.handle(Captions(WorkbenchFind("QA09".into(), "确认项".into())));
        s.handle(Captions(WorkbenchConfirmAll(true)));
        s.handle(Captions(WorkbenchConfirm(ids[1].clone(), false)));
        assert_eq!(s.timeline(), &before, "preview modified the timeline");
        s.handle(Captions(WorkbenchReplace));
        assert_eq!(text(&s, 0), "甲， 确认项");
        assert_eq!(text(&s, 2), "丙 确认项");
        assert_eq!(s.clip(&ids[1]), before.clip(&ids[1]));
        for id in &ids {
            let old = before.clip(id).unwrap();
            let new = s.clip(id).unwrap();
            assert_eq!((new.start, new.duration), (old.start, old.duration));
        }
        assert_eq!(s.session.as_ref().unwrap().base_project().active(), &original);

        s.undo();
        assert_eq!(text(&s, 0), "甲， QA09", "first confirmed row was left applied");
        assert_eq!(s.timeline(), &before, "one undo must restore both confirmed rows");
        s.undo();
        assert_eq!(s.timeline(), &original, "the previous pass remains a separate undo");
        assert_eq!(other_text(&s), "另轨 QA09");
        s.handle(Captions(WorkbenchCorrectionScope(true)));
        s.handle(Captions(WorkbenchFind("QA09".into(), "全轨".into())));
        s.handle(Captions(WorkbenchConfirmAll(true)));
        assert_eq!(s.timeline(), &original);
        s.handle(Captions(WorkbenchReplace));
        assert_eq!(other_text(&s), "另轨 全轨");
        assert_eq!(text(&s, 0), "甲, 全轨");
        s.undo();
        assert_eq!(s.timeline(), &original);
    }

    #[test]
    fn repeated_caption_hits_keep_intervening_runs_on_replay_and_undo() {
        use super::CaptionsMsg::*;
        use crate::{host::Host, panes::Msg::Captions, studio::Studio};
        use concat_host::{AppDirs, Session, projects};
        use concat_project::{Command, caption_timing::CaptionHighlight, model::{RunStyle, TextStyle}};

        let root = tempfile::tempdir().unwrap();
        let info = projects::create(&root.path().to_string_lossy(), "Styled", 640, 360, 30, 1, [0,0,0,255]).unwrap();
        let mut s = Studio::new(Host::start_in(AppDirs::under(&root.path().join("app")), None).unwrap());
        s.session = Some(Session::open_info(&info).unwrap());
        let mut style = TextStyle {
            content: "甲中甲".into(),
            highlight: Some(CaptionHighlight::estimate("甲中甲", 1.0)),
            ..Default::default()
        };
        style.style_range(1, 2, &RunStyle { font_weight: Some(700.0), ..Default::default() });
        let id = s.apply(Command::AddTextClip {
            track_id: Some(s.timeline().tracks[0].id.clone()), above: true, start: 0.0,
            duration: Some(1.0), style: Some(style), offset_y: Some(0.3),
        }).unwrap();
        s.handle(Captions(WorkbenchTrack(0)));
        let original = s.timeline().clone();
        for (replacement, expected, at) in [("乙", "乙中乙", 1), ("乙丙", "乙丙中乙丙", 2)] {
            s.handle(Captions(WorkbenchFind("甲".into(), replacement.into())));
            s.handle(Captions(WorkbenchReplace));
            assert_eq!(s.timeline(), &original, "an unchecked row must stay untouched");
            s.handle(Captions(WorkbenchConfirm(id.clone(), true)));
            s.handle(Captions(WorkbenchReplace));
            let style = s.clip(&id).unwrap().text.as_ref().unwrap();
            assert_eq!(style.content, expected);
            assert_eq!(style.run_style_at(at).font_weight, Some(700.0));
            let doc = s.session.as_ref().unwrap().document();
            let saved = concat_project::from_document(&doc).unwrap();
            let replay = concat_project::overrides::visible(&saved);
            assert_eq!(replay.active().clip(&id).unwrap().text.as_ref().unwrap().runs, style.runs);
            s.undo();
            assert_eq!(s.timeline(), &original);
        }
        s.selection = vec![id.clone()];
        s.handle(Captions(WorkbenchEdit(id.clone(), "甲\n中\n甲".into())));
        let clip = s.clip(&id).unwrap();
        assert_eq!(clip.duration, 1.0);
        let text = clip.text.as_ref().unwrap();
        assert_eq!(text.run_style_at(2).font_weight, Some(700.0));
        assert_eq!(text.highlight.as_ref().unwrap().text, "甲\n中\n甲");
        s.undo();
        assert_eq!(s.timeline(), &original);
    }

    #[test]
    fn switching_cut_previews_invalidates_the_previous_confirmation_even_on_failure() {
        use super::{CaptionsMsg, CaptionsPane};
        use crate::{host::Host, studio::Studio};
        let root = tempfile::tempdir().unwrap();
        let mut studio = Studio::new(Host::start_in(concat_host::AppDirs::under(root.path()), None).unwrap());
        let draft = (("project".to_owned(), "timeline".to_owned()), 1, "clip".to_owned(), 0);
        let mut pane = CaptionsPane { cut_previewed: true, ..Default::default() };
        pane.cut_word(&mut studio, "clip".into(), 0, false);
        assert!(!pane.cut_previewed);
        pane.word_cut_draft = Some(draft.clone());
        pane.cut_sentences(&mut studio, false);
        assert!(pane.word_cut_draft.is_none());
        pane.word_cut_draft = Some(draft);
        pane.update(CaptionsMsg::WorkbenchTrack(0), &mut studio);
        assert!(pane.word_cut_draft.is_none());
    }

    #[test]
    fn first_word_cut_removes_separator_and_preserves_following_timing() {
        use concat_project::{caption_timing::CaptionHighlight, model::TextStyle};
        let mut timing = CaptionHighlight::estimate("The Quick Brown", 3.0);
        assert!(timing.retime(0, 0.0, 1.0, 3.0));
        let style = TextStyle { content: "The Quick Brown".into(), highlight: Some(timing), ..Default::default() };
        let (next, interval) = crate::caption_assist::word_cut_style(&style, 3.0, 0).unwrap();
        assert_eq!(interval, (0.0, 1.0));
        assert_eq!(next.content, "Quick Brown");
        let mark = next.highlight.unwrap();
        assert_eq!(mark.text, next.content);
        assert_eq!((mark.tokens[0].first, mark.tokens[0].end, mark.tokens[0].start), (0, 5, 0.0));
    }

    #[test]
    fn aligned_word_cut_preview_and_undo_restore_video_and_caption() {
        use crate::{host::Host, studio::Studio};
        use concat_host::{AppDirs, Session, projects};
        use concat_project::{Command, DocumentSettings, model::{Clip, ClipKind, Project, TextStyle}, to_document};
        use concat_project::caption_timing::CaptionHighlight;
        use std::sync::Arc;
        let root = tempfile::tempdir().unwrap();
        let info = projects::create(&root.path().to_string_lossy(), "Word cut", 640, 360, 30, 1, [0,0,0,255]).unwrap();
        let mut project = Project::new();
        project.media.push(concat_project::model::MediaItem {
            id: "m10".into(), path: "fixture.mp4".into(), name: "Source".into(),
            kind: concat_project::model::MediaKind::Video, duration: Some(10.0), ..Default::default()
        });
        let timeline = project.active_mut();
        timeline.linkage = true;
        let caption_track = timeline.tracks[0].id.clone();
        let main_track = timeline.tracks.last().unwrap().id.clone();
        let mut source = Clip::blank("c10", &main_track, ClipKind::Video, "Source", 0.0, 10.0);
        source.media_id = "m10".into();
        let mut caption = Clip::blank("c11", &caption_track, ClipKind::Text, "甲乙丙", 2.0, 3.0);
        let mut timing = CaptionHighlight::estimate("甲乙丙", 3.0);
        timing.retime(1, 1.0, 2.0, 3.0);
        caption.text = Some(TextStyle { content: "甲乙丙".into(), highlight: Some(timing), ..Default::default() });
        let mut later = Clip::blank("c12", &caption_track, ClipKind::Text, "后句", 6.0, 1.0);
        later.text = Some(TextStyle { content: "后句".into(), ..Default::default() });
        timeline.clips.extend([Arc::new(source), Arc::new(caption), Arc::new(later)]);
        let settings = DocumentSettings { name:"Word cut".into(),width:640,height:360,rate_num:30,rate_den:1,canvas:[0,0,0,255] };
        projects::save(&info.path, &to_document(&settings,&project)).unwrap();
        let dirs = AppDirs::under(&root.path().join("app"));
        let mut s = Studio::new(Host::start_in(dirs, None).unwrap());
        s.session = Some(Session::open_info(&info).unwrap());
        s.selection = vec!["c11".into()];
        let before = s.timeline().clone();
        assert!(crate::caption_assist::plan_word_cut(&s, Some(&caption_track), "c11", 0).is_err(), "unconfirmed timing");
        let (edited, command) = crate::caption_assist::plan_word_cut(&s, Some(&caption_track), "c11", 1).unwrap();
        let preview = s.session.as_ref().unwrap().preview_manual_batch(std::slice::from_ref(&edited), vec![command.clone()]).unwrap();
        assert_eq!(s.timeline(), &before);
        assert_eq!(preview.active().clip("c11").unwrap().text.as_ref().unwrap().content, "甲丙");
        assert_eq!(preview.active().clip("c11").unwrap().duration, 2.0);
        assert_eq!(preview.active().clip("c12").unwrap().start, 5.0);
        assert_eq!(preview.active().clips.iter().filter(|c| c.kind == ClipKind::Video).map(|c| c.duration).sum::<f64>(),9.0);
        s.apply_manual_batch(vec![Command::UpdateClip { clip_id: edited.id, patch: concat_project::commands::ClipPatch {
            text: Some(edited.text), ..Default::default()
        }}, command]);
        assert_eq!(s.timeline(), preview.active());
        s.undo();
        assert_eq!(s.timeline(), &before);
    }

    #[test]
    fn automatic_track_wrap_updates_width_and_preserves_hard_breaks_and_undo() {
        use crate::{host::Host, studio::Studio, panes::Msg::Captions};
        use concat_host::{AppDirs, Session, projects};
        use concat_project::{Command, model::TextStyle};
        let root = tempfile::tempdir().unwrap();
        let info=projects::create(&root.path().to_string_lossy(),"Wrap",1080,1920,30,1,[0,0,0,255]).unwrap();
        let mut s=Studio::new(Host::start_in(AppDirs::under(&root.path().join("app")),None).unwrap());
        s.session=Some(Session::open_info(&info).unwrap());
        let track=s.timeline().tracks[0].id.clone();
        let mut ids=Vec::new();
        for (i,width) in [0.0,0.42,1.2].into_iter().enumerate() {
            ids.push(s.apply(Command::AddTextClip { track_id:Some(track.clone()),above:true,start:i as f64,
                duration:Some(0.75),style:Some(TextStyle { content:"手动换行
自动换行".into(),max_width:width,..Default::default() }),
                offset_y:Some(0.3) }).unwrap());
        }
        let before=s.timeline().clone();
        s.handle(Captions(super::CaptionsMsg::WorkbenchTrack(0)));
        s.handle(Captions(super::CaptionsMsg::WorkbenchAutoWrap));
        for (id,width) in ids.iter().zip([0.9,0.42,0.9]) {
            let clip=s.clip(id).unwrap();
            let old=before.clip(id).unwrap();
            assert_eq!(clip.text.as_ref().unwrap().content,old.text.as_ref().unwrap().content);
            assert_eq!((clip.start,clip.duration),(old.start,old.duration));
            assert_eq!(clip.text.as_ref().unwrap().max_width,width);
        }
        s.undo();
        assert_eq!(s.timeline(),&before);
    }

    #[test]
    fn chinese_errors_keep_the_subtitle_line_and_preserve_unrelated_text() {
        let message = "line 8: the dialogue ends before it starts";
        assert_eq!(caption_error("en", message.into()), message);
        assert_eq!(
            caption_error("zh-Hans", message.into()),
            "第 8 行，结束时间早于开始时间"
        );
        assert!(caption_error("zh-Hans", "could not load the model: io".into()).contains("模型"));
        let missing = "model small is not downloaded - see Settings > Transcriber";
        assert_eq!(caption_error("en", missing.into()), missing);
        assert_eq!(
            caption_error("zh-Hans", missing.into()),
            "未找到语音模型 small，请在“设置 → 转录器”中下载。"
        );
        assert_eq!(
            caption_error("zh-Hans", "nothing to transcribe: the clip has no audio".into()),
            "片段没有可转写的音频。"
        );
        assert_eq!(caption_error("zh-Hans", "cancel".into()), "cancel");
    }

    #[test]
    fn quick_and_named_styles_respect_exceptions_and_restore_following() {
        use concat_project::commands::CAPTION_STYLE_OVERRIDE_KEY;
        use concat_project::model::{Clip, ClipKind, KeyEase, KeyProperty, TextStyle};
        use concat_project::Command;

        let mut reference = Clip::blank("a", "T1", ClipKind::Text, "A", 0.0, 2.0);
        reference.text = Some(TextStyle {
            content: "A".into(),
            font_size: 0.05,
            line_height: 1.0,
            ..Default::default()
        });
        let mut sentence = reference.clone();
        sentence.id = "b".into();
        sentence.offset_y = 0.17;
        let text = sentence.text.as_mut().unwrap();
        text.content = "B\nC".into();
        text.font_size = 0.07;
        let format = crate::ui::CaptionFormat {
            scope: 2,
            size: 1,
            spacing: 3,
            position: 3,
            ..Default::default()
        };
        let mut commands = Vec::new();
        super::format_sentence(&sentence, &reference, &format, &mut commands);
        let [Command::UpdateClip { patch, .. }] = commands.as_slice() else { panic!() };
        let styled = patch.text.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(styled.content, "B\nC");
        assert_eq!(styled.font_size, 0.07);
        assert_eq!(styled.line_height, 1.5);
        let preset = TextStyle {
            content: "样式示例".into(),
            color: "#FFCC00".into(),
            font_size: 0.08,
            font_weight: 700.0,
            ..Default::default()
        };
        commands.clear();
        sentence.extra.insert(CAPTION_STYLE_OVERRIDE_KEY.into(), true.into());
        super::format_sentence(&sentence, &reference, &format, &mut commands);
        super::style_sentence(&sentence, Some(&reference), &preset, Some(0.3), &mut commands);
        assert!(commands.is_empty());
        sentence.extra.insert(CAPTION_STYLE_OVERRIDE_KEY.into(), false.into());
        super::style_sentence(&sentence, Some(&reference), &preset, Some(0.3), &mut commands);
        let [
            Command::UpdateClip { patch, .. },
            Command::SetClipTransform { offset_y: Some(y), .. }
        ] = commands.as_slice() else { panic!() };
        let styled = patch.text.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(styled.content, "B\nC");
        assert_eq!(styled.font_size, preset.font_size);
        assert_eq!(styled.color, preset.color);
        assert_eq!(styled.font_weight, preset.font_weight);
        assert_eq!(*y, 0.3);
        commands.clear();
        sentence.set_key(KeyProperty::OffsetY, 0.5, 0.22, KeyEase::LINEAR);
        super::format_sentence(&sentence, &reference, &format, &mut commands);
        assert!(matches!(commands.as_slice(), [Command::UpdateClip { .. }]));
    }

    #[test]
    fn cached_captions_map_speed_ramps_and_undo_without_touching_previous_edits() {
        use concat_project::{Command, Editor, caption_layout::speech_cues, model::{Clip, ClipKind, SpeedPoint}};
        use concat_speech::transcribe::{Segment, WordTiming};
        let mut clip = Clip::blank("c1", "t1", ClipKind::Video, "source", 10.0, 4.0);
        clip.source_start = 2.0;
        clip.speed_curve = Some(vec![
            SpeedPoint { at: 0.0, speed: 1.0, slope: None },
            SpeedPoint { at: 1.0, speed: 3.0, slope: None },
        ]);
        // Window-relative source offsets at timeline seconds 1, 2, 3, 4.
        let mut segments = vec![
            Segment { start: 1.25, end: 5.25, text: "第一句".into(), words: vec![
                WordTiming { first: 0, end: 1, start: 1.25, stop: 3.0 },
            ] },
            Segment { start: 5.25, end: 8.0, text: "第二句".into(), words: Vec::new() },
        ];
        super::retime_speech_curve(&clip, &mut segments);
        let subject = super::Subject {
            start: clip.start, speed: 1.0, duration: clip.duration, look: (0.35, 0.05),
            model: "tiny".into(), windows: 1.0, reused: true, cancelled: Default::default(),
        };
        let cues = speech_cues(
            segments.iter().map(|s| (s.start, s.end, s.text.clone())),
            subject.start, subject.speed, subject.duration, &[],
        );
        assert_eq!(cues.len(), 2);
        assert!((cues[0].start - 11.0).abs() < 1e-8);
        assert!((cues[1].start - 13.0).abs() < 1e-8);
        assert!((cues[1].end - 14.0).abs() < 1e-8);
        let commands = super::speech_commands(cues, &segments, &subject, subject.look, None);
        let Command::AddTextClip { style: Some(style), .. } = &commands[0] else { panic!() };
        let token = &style.highlight.as_ref().unwrap().tokens[0];
        assert!(token.start.abs() < 1e-8 && (token.stop - 1.0).abs() < 1e-8);
        let mut editor = Editor::new();
        editor.apply(super::caption_clip("原字幕".into(), 1.0, 1.0, subject.look, None)).unwrap();
        let before = editor.project().active().clone();
        editor.apply(Command::Batch { commands }).unwrap();
        assert_eq!(editor.project().active().clips.len(), before.clips.len() + 2);
        assert!(editor.undo());
        assert_eq!(editor.project().active(), &before);
    }

    #[test]
    fn speech_captions_keep_recognizer_timing_at_clip_speed() {
        use concat_project::{Command, srt, caption_timing::TimingOrigin};
        let segment = concat_speech::transcribe::Segment {
            start: 0.0, end: 4.0, text: "Hello".into(),
            words: vec![concat_speech::transcribe::WordTiming { first: 0, end: 5, start: 1.0, stop: 3.0 }],
        };
        let subject = super::Subject { start: 10.0, speed: 2.0, duration: 2.0, look: (0.35, 0.05), model: String::new(), windows: 1.0, reused: false, cancelled: Default::default() };
        let cues = srt::parse("1\n00:00:10,000 --> 00:00:12,000\nHello\n").unwrap();
        let commands = super::speech_commands(cues, &[segment], &subject, subject.look, None);
        let [Command::AddTextClip { style: Some(style), .. }] = commands.as_slice() else { panic!() };
        let highlight = style.highlight.as_ref().unwrap();
        assert!(!highlight.enabled);
        assert_eq!(highlight.tokens[0].origin, TimingOrigin::Recognizer);
        assert_eq!((highlight.tokens[0].start, highlight.tokens[0].stop), (0.5, 1.5));
    }

    #[test]
    fn manual_return_and_format_keep_the_words_and_neighbour_times() {
        use concat_project::{Command, Editor, srt};
        let cues = srt::parse(
            "1\n00:00:01,000 --> 00:00:03,000\n第一行\n第二行\n\n2\n00:00:03,000 --> 00:00:05,000\n保持原样\n",
        ).unwrap();
        let mut editor = Editor::new();
        let commands = super::srt_commands(cues.clone(), (0.35, 0.05), None);
        editor.apply(Command::Batch { commands }).unwrap();
        let before = editor.project().active().clone();
        let clip = &before.clips[0];
        let format = crate::ui::CaptionFormat {
            id: clip.id.as_str().into(),
            scope: 0,
            size: 1,
            spacing: 3,
            stroke: 2,
            plate: 2,
            position: 3,
        };
        let mut commands = Vec::new();
        super::format_sentence(clip, clip, &format, &mut commands);
        editor.apply(Command::Batch { commands }).unwrap();
        let after = editor.project().active();
        let changed = after.clip(&clip.id).unwrap();
        let style = changed.text.as_ref().unwrap();
        assert_eq!(style.font_size, 0.04);
        assert_eq!(style.line_height, 1.5);
        assert_eq!(style.stroke_width, 0.002);
        assert_eq!(style.background, "#00000099");
        assert_eq!(changed.offset_y, -0.35);
        assert_eq!(after.clips[1], before.clips[1]);
        assert_eq!(srt::title_cues(after, None), cues);
        assert!(editor.undo());
        assert_eq!(editor.project().active().clips, before.clips);
    }

    #[test]
    fn spoken_sentences_round_trip_without_changing_their_time() {
        use concat_project::{Command, Editor, caption_layout::speech_cues, srt};
        let cues = speech_cues(
            [(0.0, 4.0, "在阿那亚。第二句不抢跑！".into()), (5.0, 7.0, "收尾".into())],
            2.0,
            2.0,
            3.0,
            &[],
        );
        let mut editor = Editor::new();
        let commands = super::srt_commands(cues.clone(), (0.35, 0.05), None);
        editor.apply(Command::Batch { commands }).unwrap();
        let timeline = editor.project().active();
        assert_eq!(srt::title_cues(timeline, None), cues);
        assert_eq!(srt::parse(&srt::write(&cues)).unwrap(), cues);
        assert!(timeline.clips.iter().all(|clip| {
            clip.text.as_ref().unwrap().max_width == super::CAPTION_WIDTH
        }));
        assert!(editor.undo());
        assert!(editor.project().active().clips.is_empty());
    }

    #[test]
    fn imported_srt_preserves_short_cues_and_multiline_text() {
        let cues = concat_project::srt::parse(
            "1\n00:00:01,000 --> 00:00:01,100\nOlá\nAção\n\n2\n00:00:02,000 --> 00:00:03,000\nFim\n",
        ).unwrap();
        let commands = super::srt_commands(cues.clone(), (0.35, 0.04), None);
        let mut editor = concat_project::Editor::new();
        editor
            .apply(concat_project::Command::Batch { commands })
            .unwrap();
        let exported = concat_project::srt::write(&concat_project::srt::title_cues(
            editor.project().active(),
            None,
        ));
        assert_eq!(concat_project::srt::parse(&exported).unwrap(), cues);
        assert!(editor.undo());
        assert!(editor.project().active().clips.is_empty());
        assert!(editor.redo());
        assert_eq!(
            concat_project::srt::title_cues(editor.project().active(), None).len(),
            2
        );
    }

    /// The panel floats over a live editor: a clip with sound selected
    /// since the panel's clip was chosen is the one it shows and runs; a
    /// pick from its list holds until the selection moves again; and a
    /// chosen clip gone from the timeline is not run unseen.
    #[test]
    fn the_captioned_clip_follows_a_new_selection_of_a_clip_with_sound() {
        let sounds = |id: &str| ["a", "b", "c"].contains(&id);
        let follow = |selected: Option<&str>, chosen_with: Option<&str>, clip: Option<&str>| {
            super::follow_selection(selected.map(str::to_owned), chosen_with, clip, sounds)
        };
        // Opened on A, A still selected: A.
        assert_eq!(
            follow(Some("a"), Some("a"), Some("a")).as_deref(),
            Some("a")
        );
        // B selected on the timeline since: B.
        assert_eq!(
            follow(Some("b"), Some("a"), Some("a")).as_deref(),
            Some("b")
        );
        // C picked from the list with B selected: C, until the selection moves.
        assert_eq!(
            follow(Some("b"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // A title selected - no sound - leaves the choice alone.
        assert_eq!(
            follow(Some("t"), Some("b"), Some("c")).as_deref(),
            Some("c")
        );
        // The chosen clip deleted: nothing to run, rather than a clip unseen.
        assert_eq!(follow(None, None, Some("gone")), None);
    }

    /// Row 0 is "Auto-detect", and a language's row reads back as the
    /// same language; a code the list lacks, or a row past it, is heard.
    #[test]
    fn a_language_row_reads_back_as_its_code() {
        assert_eq!(super::language_row(None), 0);
        assert_eq!(super::language_row(Some("klingon")), 0);
        assert_eq!(super::language_at(0), None);
        assert_eq!(super::language_at(-1), None);
        assert_eq!(super::language_at(100_000), None);
        let row = super::language_row(Some("id"));
        assert!(row > 0);
        assert_eq!(super::language_at(row as i32).as_deref(), Some("id"));
        assert_eq!(
            concat_speech::transcribe::LANGUAGES[row - 1].1,
            "Bahasa Indonesia"
        );
    }

    #[test]
    fn imported_srt_ignores_empty_captions() {
        let cues = vec![concat_project::srt::Cue {
            start: 0.0,
            end: 1.0,
            text: "  ".into(),
        }];
        assert!(super::srt_commands(cues, (0.35, 0.04), None).is_empty());
    }

    /// A clip in the voice list is its file and where it starts, in
    /// minutes and seconds, with hours once there are any.
    #[test]
    fn a_voice_is_named_by_its_file_and_where_it_starts() {
        assert_eq!(source_label("Interview.mp4", 0.0), "Interview.mp4 · 0:00");
        assert_eq!(source_label("Interview.mp4", 72.9), "Interview.mp4 · 1:12");
        assert_eq!(source_label("Talk.wav", 3_725.0), "Talk.wav · 1:02:05");
        assert_eq!(source_label("Talk.wav", -1.0), "Talk.wav · 0:00");
    }

    #[test]
    fn portrait_script_preserves_registered_names_numbers_and_reading_time() {
        let words = "本片由李小龙演示１，２３４．５６元的样品。";
        let cues = script_captions(words, &["李小龙".into()], 10);
        assert!(cues.iter().any(|(line, _)| line.contains("李小龙")));
        assert!(cues.iter().any(|(line, _)| line.contains("１，２３４．５６")));
        assert_eq!(cues.iter().map(|(s, _)| s.as_str()).collect::<String>(), words);
        let long = script_captions("这里是中文口播的完整长句", &[], 42);
        assert_eq!(long.len(), 1);
        assert!(long[0].1 >= concat_project::caption_layout::recommended_hold(&long[0].0).unwrap());
    }

    /// A script becomes one caption per sentence, a hand line break is
    /// kept, a long sentence wraps at its words, and each line is held for
    /// its reading time within one to seven seconds.
    #[test]
    fn a_script_is_cut_into_readable_lines() {
        let lines = script_captions(
            "Hello there. This is version 3.5, mind!\n\nA sentence that runs on for far \
             longer than a caption line has any business running on for. Ok?",
            &[],
            super::CAPTION_CHARS,
        );
        let text: Vec<&str> = lines.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(
            text,
            [
                "Hello there.",
                "This is version 3.5, mind!",
                "A sentence that runs on for far longer",
                "than a caption line has any business",
                "running on for.",
                "Ok?",
            ]
        );
        assert!(
            lines
                .iter()
                .all(|(_, seconds)| (1.0..=7.0).contains(seconds))
        );
        assert_eq!(lines[0].1, 1.0);
        assert!(lines[2].1 > lines[0].1);
        assert!(script_captions("  \n ", &[], 42).is_empty());
        assert_eq!(script_captions("你好。再见！", &[], 42).len(), 2);
    }

    #[test]
    fn select_all_checks_and_clears_every_caption_on_the_track() {
        use super::CaptionsMsg::*;
        use crate::{host::Host, panes::Msg::Captions, studio::Studio};
        use concat_host::{AppDirs, Session, projects};
        use concat_project::{Command, model::TextStyle};

        let root = tempfile::tempdir().unwrap();
        let info = projects::create(
            &root.path().to_string_lossy(), "QA11", 640, 360, 30, 1, [0, 0, 0, 255],
        ).unwrap();
        let dirs = AppDirs::under(&root.path().join("app"));
        let mut s = Studio::new(Host::start_in(dirs, None).unwrap());
        s.session = Some(Session::open_info(&info).unwrap());
        let track = s.timeline().tracks[0].id.clone();
        let mut ids = Vec::new();
        for (i, words) in ["甲", "乙", "丙"].iter().enumerate() {
            ids.push(s.apply(Command::AddTextClip {
                track_id: Some(track.clone()),
                above: true,
                start: i as f64,
                duration: Some(0.75),
                style: Some(TextStyle { content: (*words).into(), ..Default::default() }),
                offset_y: Some(0.3),
            }).unwrap());
        }
        s.handle(Captions(WorkbenchTrack(0)));

        s.handle(Captions(WorkbenchSelectAll(true)));
        assert_eq!(s.captions.cut_ids.len(), 3);
        for id in &ids {
            assert!(s.captions.cut_ids.contains(id), "{id} should be checked");
        }

        s.handle(Captions(WorkbenchSelectAll(false)));
        assert!(s.captions.cut_ids.is_empty());
    }
}
