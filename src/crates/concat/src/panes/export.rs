// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The export sheet: the form, the running render, and the result.
//!
//! The first pane cut out of the window's controller, and the shape every
//! later one follows. The pane owns its state; every way it can change -
//! a field edited, a button pressed, a worker reporting - is one
//! [`ExportMsg`]; [`ExportPane::update`] is the only code that changes the
//! state; and [`ExportPane::data`] is the one place its Slint rows are
//! built. The controller it needs for context - the session, the output
//! size, the job slots - is handed to `update` as the studio, which the
//! pane reads and asks things of but never reaches into for its own
//! fields.

use concat_export::{ExportReport, Note};
use concat_host::export::{self, ExportSpec};
use concat_media::ColorRange;
use concat_project::{editorial, shorts};

use crate::format::{bytes, eta};
use crate::host::{on_ui, spawn_long};
use crate::i18n::{self, t, tf};
use crate::panes::Msg;
use crate::platform;
use crate::prefs::ExportFormat;
use crate::studio::{AUDIO_BPS, EXPORT_CRF, EXPORT_SHORT_SIDES, RATES, Studio, home_folder};
use crate::ui::{ExportData, ExportPhase};
use slint::{ModelRc, SharedString, VecModel};

mod batch;
mod export_queue;
mod quality;
mod queue_output;
use crate::ui::ExportQueueAction;
use export_queue::ExportQueue;
use queue_output::QueueOutput;

/// Everything that can happen to the export sheet.
#[derive(Clone, Debug)]
pub enum ExportMsg {
    /// The sheet is asked for: the menu, the tray button or ⌘E.
    Open,
    /// The sheet opens with the range that starts at this chapter marker.
    OpenChapter(String),
    /// The sheet is dismissed.
    Close,
    NameEdited(String),
    RateChanged(i32),
    CodecChanged(i32),
    TenBitChanged(bool),
    /// For an HDR timeline: written HDR (true), or tone-mapped to SDR.
    HdrChanged(bool),
    /// The target bitrate field, in Mbps: the bitrate becomes a custom one.
    BitrateChanged(f32),
    /// Which part of the project is exported: see [`ExportScope`].
    ScopeChanged(i32),
    /// Back to the form after a finished or failed render.
    Again,
    /// Pick the destination folder.
    Browse,
    /// The folder the picker answered with.
    FolderChosen(String),
    /// Show the finished file in the file manager.
    Reveal,
    Start,
    /// Start over a file already there: the confirmation sheet's answer.
    Overwrite,
    Cancel,
    /// A desktop action on the export queue or one of its rows.
    Queue(ExportQueueAction, i32),
    /// The folder picker answered for an existing queue item.
    QueueFolderChosen {
        /// The row to retry.
        index: usize,
        /// Its destination when the picker was opened.
        previous: String,
        /// The chosen folder.
        folder: std::path::PathBuf,
        /// The open project's generation when the picker was opened.
        epoch: u64,
    },
    /// A completed queue item, kept separate from a direct render.
    QueueFinished(usize, Result<ExportReport, String>, ExportFormat),
    /// The render's worker reporting where it is.
    Progress {
        /// Of the whole, `0..=1`.
        fraction: f32,
        /// What it is doing, in the person's language.
        stage: String,
        /// A row for a queued render; None for a direct render.
        queue_index: Option<usize>,
    },
    /// The render's worker is done: the file and its notes, or why it failed.
    Finished(Result<ExportReport, String>, ExportFormat),
    /// The phone has moved the file to where it shows it - the path under
    /// the phone's storage - or could not, and the file is where it was.
    Published(Result<String, String>),
}

/// What part of the project an export writes. Indexed from Slint, so the
/// order is the order of the labels in `ExportData::scopes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportScope {
    /// Only the active timeline: the export this app has always done.
    Timeline,
    /// Every timeline grouped in the active timeline's scene.
    Scene,
    /// Every timeline in the project, scenes in strip order, played back to
    /// back. The duration of the file is the sum of its timelines.
    AllScenes,
    /// The section starting at a selected chapter marker.
    Chapter,
}

impl ExportScope {
    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Scene,
            2 => Self::AllScenes,
            3 => Self::Chapter,
            _ => Self::Timeline,
        }
    }

    fn index(self) -> i32 {
        match self {
            Self::Timeline => 0,
            Self::Scene => 1,
            Self::AllScenes => 2,
            Self::Chapter => 3,
        }
    }
}

/// One output file. Scene timelines play back to back in this file;
/// separate jobs in the queue have their own ranges.
#[derive(Default)]
struct ExportSummary {
    seconds: f64,
    clips: usize,
    titles: usize,
    chapter: Option<shorts::Span>,
}

impl ExportSummary {
    fn size_bytes(&self, kbps: u32) -> f32 {
        (kbps as f32 * 1000.0 + AUDIO_BPS) * self.seconds as f32 / 8.0
    }
}

/// Everything a render needs from the edit and its form.
#[derive(Clone)]
struct ExportPlan {
    project: concat_project::model::Project,
    folder: std::path::PathBuf,
    spec: ExportSpec,
    format: ExportFormat,
    rate: (i64, i64),
    timeline_ids: Vec<String>,
    multi: bool,
}

/// The export sheet's state.
pub struct ExportPane {
    pub open: bool,
    /// Project epoch, timeline and playhead before the sheet borrowed the monitor.
    preview_origin: Option<(u64, String, f32)>,
    pub name: String,
    pub folder: String,
    pub resolution: usize,
    pub rate: usize,
    /// What part of the project is written; the active timeline by default.
    pub scope: ExportScope,
    chapter: Option<(String, String)>,
    /// The bitrate is the typed one, not the recommended one for the
    /// frame and the rate.
    pub custom: bool,
    /// Index into `VideoCodec::ALL`.
    pub codec: usize,
    pub ten_bit: bool,
    /// An HDR timeline written tone-mapped to SDR rather than as it is.
    pub sdr: bool,
    /// The typed bitrate in kbps, the one written when `custom`.
    pub bitrate: u32,
    pub phase: ExportPhase,
    pub progress: f32,
    pub stage: String,
    pub message: String,
    notes: Vec<Note>,
    /// Where the finished file is, for Reveal.
    pub written: String,
    /// When the render started, for a real ETA.
    started_at: Option<std::time::Instant>,
    queue: ExportQueue,
    reviews: std::collections::BTreeMap<String, quality::Review>,
    review_path: String,
}

impl Default for ExportPane {
    fn default() -> Self {
        Self {
            open: false,
            preview_origin: None,
            name: t("common.untitledProject"),
            // An iPhone's sandbox has no Movies the app may make, as it has
            // no Desktop (#299); Documents is the folder Files shows, and a
            // finished export goes on to Photos from there.
            folder: home_folder(if cfg!(target_os = "ios") {
                "Documents/Exports"
            } else {
                "Movies"
            }),
            resolution: 2,
            rate: 0,
            scope: ExportScope::Timeline,
            chapter: None,
            custom: false,
            codec: 0,
            ten_bit: false,
            sdr: false,
            bitrate: 8000,
            phase: ExportPhase::Idle,
            progress: 0.0,
            stage: String::new(),
            message: String::new(),
            notes: Vec::new(),
            written: String::new(),
            started_at: None,
            queue: ExportQueue::default(),
            reviews: Default::default(),
            review_path: String::new(),
        }
    }
}

impl ExportPane {
    /// Applies one message. The studio is the rest of the window, for
    /// what the sheet needs to know and to start; the pane's own state is
    /// `self`, and while this runs the studio's copy of it is a blank the
    /// pane must not read.
    pub fn update(&mut self, msg: ExportMsg, studio: &mut Studio) {
        match msg {
            msg @ (ExportMsg::Open | ExportMsg::OpenChapter(_)) => {
                studio.flush_commit();
                if !self.open || self.entry_playhead(studio).is_none() {
                    self.preview_origin = studio.session.as_ref().map(|session| {
                        (
                            crate::host::project_epoch(),
                            session.project().active().id.clone(),
                            studio.playhead,
                        )
                    });
                }
                self.open = true;
                self.reset_queue_for_project();
                if self.phase == ExportPhase::Running {
                    return;
                }
                self.phase = ExportPhase::Idle;
                self.message.clear();
                self.notes.clear();
                self.restore_format(studio);
                self.rate = 0;
                if let ExportMsg::OpenChapter(id) = msg {
                    self.chapter = Some((studio.timeline().id.clone(), id));
                    self.scope = ExportScope::Chapter;
                } else {
                    self.chapter = None;
                    if self.scope == ExportScope::Chapter {
                        self.scope = ExportScope::Timeline;
                    }
                }
            }
            ExportMsg::Close => {
                self.restore_playhead(studio);
                self.preview_origin = None;
                self.open = false;
            }
            ExportMsg::NameEdited(name) => self.name = name,
            ExportMsg::RateChanged(index) => {
                self.rate = (index.max(0) as usize).min(Self::rates(studio).len() - 1);
            }
            // A codec this device cannot encode is not taken: the picker
            // says so under it, and the choice before stands.
            ExportMsg::CodecChanged(index) => {
                let index = (index.max(0) as usize).min(concat_media::VideoCodec::ALL.len() - 1);
                if writable(concat_media::VideoCodec::ALL[index]) {
                    self.codec = index;
                }
            }
            ExportMsg::TenBitChanged(on) => self.ten_bit = on,
            ExportMsg::HdrChanged(on) => self.sdr = !on,
            ExportMsg::BitrateChanged(mbps) => {
                if mbps.is_finite() {
                    self.bitrate = ((mbps * 1000.0).round() as u32).clamp(500, 400_000);
                    self.custom = true;
                }
            }
            ExportMsg::ScopeChanged(index) => {
                let scope = ExportScope::from_index(index);
                if scope != ExportScope::Chapter || self.chapter.is_some() {
                    self.scope = scope;
                }
            }
            ExportMsg::Again => {
                self.phase = ExportPhase::Idle;
                self.progress = 0.0;
                self.notes.clear();
            }
            // The picker runs with the studio unborrowed and answers as a
            // message of its own; see `host::after_dialog`.
            ExportMsg::Browse => {
                let title = i18n::t("export.exportTo");
                let current = self.folder.clone();
                crate::host::after_dialog(
                    move || platform::pick_folder(&title, &current),
                    |studio, _, _, folder| {
                        studio.handle(Msg::Export(ExportMsg::FolderChosen(
                            folder.to_string_lossy().into_owned(),
                        )));
                    },
                );
            }
            ExportMsg::FolderChosen(folder) => {
                self.folder = folder.clone();
                studio.prefs.last_export_location = Some(folder);
                studio.prefs.save(&studio.host.dirs);
            },
            ExportMsg::Reveal => {
                if !self.written.is_empty()
                    && let Err(error) = platform::reveal(&self.written)
                {
                    studio.notify(&i18n::tf("export.couldNotShowFile", &[&error]), true);
                }
            }
            ExportMsg::Start => self.start(studio),
            ExportMsg::Overwrite => self.begin(studio, true),
            ExportMsg::Queue(action, index) => {
                self.queue_action(action, index, studio);
                // A successful review jump closed the sheet onto the finished file.
                if !self.open {
                    self.preview_origin = None;
                }
            }
            ExportMsg::QueueFolderChosen {
                index,
                previous,
                folder,
                epoch,
            } => {
                if epoch == crate::host::project_epoch() {
                    self.retry_queue_in_folder(index, &previous, &folder, studio);
                }
            }
            ExportMsg::QueueFinished(index, result, format) => {
                self.finish_queue_item(index, result, format, studio)
            }
            ExportMsg::Cancel => {
                if self.queue_active().is_some() {
                    self.cancel_queue(studio);
                } else {
                    studio.host.exporter.cancel();
                    self.phase = ExportPhase::Idle;
                    self.progress = 0.0;
                }
                // The form stays open and can scrub again before dismissal.
                self.restore_playhead(studio);
            }
            ExportMsg::Progress {
                fraction,
                stage,
                queue_index,
            } => {
                if self.phase == ExportPhase::Running && self.queue_active() == queue_index {
                    // Gone back: the export started again from its first
                    // frame on the slower encoder, and the time left is
                    // reckoned from there.
                    if fraction < self.progress {
                        self.started_at = Some(std::time::Instant::now());
                    }
                    self.progress = fraction.clamp(0.0, 1.0);
                    self.stage = stage;
                }
            }
            ExportMsg::Finished(..) if self.queue_active().is_some() => {}
            ExportMsg::Finished(Ok(ExportReport { path, notes }), format) => {
                Self::remember_format(format, studio);
                self.phase = ExportPhase::Done;
                self.progress = 1.0;
                self.written = path.clone();
                self.notes = notes;
                // A phone moves the file to where its gallery shows it, and
                // the sheet says "finished" once it is there.
                let handed = platform::publish_export(path.into(), |result| {
                    on_ui(move |studio, _, _| {
                        studio.handle(Msg::Export(ExportMsg::Published(result)));
                    });
                });
                if !handed {
                    studio.notify(&t("export.exportFinished"), false);
                }
            }
            ExportMsg::Published(Ok(path)) => {
                self.written = path;
                studio.notify(&t("export.exportFinished"), false);
            }
            ExportMsg::Published(Err(error)) => {
                let folder = platform::published_folder().unwrap_or_default();
                studio.notify(&tf("export.couldNotPublish", &[&folder, &error]), true);
            }
            ExportMsg::Finished(Err(error), _) => {
                if self.phase == ExportPhase::Idle {
                    // Cancelled: the sheet already went back to idle.
                    return;
                }
                self.phase = ExportPhase::Failed;
                self.message = error.clone();
                studio.notify(&tf("export.exportFailed", &[&error]), true);
            }
        }
    }

    fn entry_playhead(&self, studio: &Studio) -> Option<f32> {
        let (epoch, timeline, head) = self.preview_origin.as_ref()?;
        let active = studio.session.as_ref()?.project().active();
        (*epoch == crate::host::project_epoch() && *timeline == active.id).then_some(*head)
    }

    fn restore_playhead(&self, studio: &mut Studio) {
        if self.open
            && studio.source.is_none()
            && let Some(head) = self.entry_playhead(studio)
            && studio.playhead != head
        {
            studio.seek(head);
        }
    }

    fn remember_format(format: ExportFormat, studio: &mut Studio) {
        if studio.prefs.last_export_format.as_ref() != Some(&format) {
            studio.prefs.last_export_format = Some(format);
            studio.prefs.save(&studio.host.dirs);
        }
    }

    /// The resolution ladder for this project: the standard short sides,
    /// with the project's own among them where it is not already - a
    /// custom frame has its own rung - from largest to smallest.
    fn ladder(studio: &Studio) -> Vec<u32> {
        let mut rungs: Vec<u32> = EXPORT_SHORT_SIDES.to_vec();
        let own = Self::own_short(studio);
        if !rungs.contains(&own) {
            rungs.push(own);
        }
        rungs.sort_unstable_by(|a, b| b.cmp(a));
        rungs
    }

    /// The rates the sheet offers: the timeline's own first - what it is
    /// exported at unless the person picks another - then every other
    /// rate a project can be made at. A 25 fps cut used to export at 30
    /// unless someone noticed (audit 2026-10-04, #8).
    fn rates(studio: &Studio) -> Vec<(i64, i64)> {
        let video = studio.project().active().video;
        Self::rates_around((video.rate_num, video.rate_den.max(1)))
    }

    /// [`ExportPane::rates`] for a timeline at `own`.
    fn rates_around(own: (i64, i64)) -> Vec<(i64, i64)> {
        let same = |(num, den): (i64, i64)| num * own.1 == own.0 * den;
        std::iter::once(own)
            .chain(
                RATES
                    .iter()
                    .map(|&(_, num, den)| (num, den))
                    .filter(|&rate| !same(rate)),
            )
            .collect()
    }

    /// The rate the export renders at.
    fn rate(&self, studio: &Studio) -> (i64, i64) {
        let rates = Self::rates(studio);
        rates[self.rate.min(rates.len() - 1)]
    }

    /// A rate as the sheet names it: "23.976 fps", "25 fps".
    fn rate_name((num, den): (i64, i64)) -> String {
        let name = match RATES.iter().find(|&&(_, n, d)| n * den == num * d) {
            Some((name, _, _)) => (*name).to_owned(),
            None => {
                let fps = format!("{:.3}", crate::studio::fps_of(num, den));
                fps.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
        };
        format!("{name} fps")
    }

    /// Opens on the last successful format that fits this timeline and device.
    fn restore_format(&mut self, studio: &Studio) {
        use concat_media::VideoCodec;
        self.resolution = Self::own_rung(studio);
        let saved = studio.prefs.last_export_format.as_ref();
        let codec = saved
            .and_then(|format| VideoCodec::parse(&format.codec))
            .filter(|codec| codec.encodable_known() != Some(false));
        if let Some(index) = codec.and_then(|codec| {
            VideoCodec::ALL
                .iter()
                .position(|&candidate| candidate == codec)
        }) {
            self.codec = index;
        } else {
            self.codec = 0;
            self.follow_canvas(studio);
        }

        let saved_bitrate = saved
            .filter(|_| codec == Some(self.codec(studio)))
            .and_then(|format| format.bitrate_kbps)
            .filter(|kbps| (500..=400_000).contains(kbps));
        self.custom = saved_bitrate.is_some();
        if let Some(kbps) = saved_bitrate {
            self.bitrate = kbps;
        }
        if let Some(format) = saved
            && let Some(rung) = Self::ladder(studio)
                .into_iter()
                .position(|short| Self::frame_for(studio, short) == (format.width, format.height))
        {
            self.resolution = rung;
        }
    }

    /// The project's short side, in pixels.
    fn own_short(studio: &Studio) -> u32 {
        let (width, height) = studio.output_size();
        width.min(height).max(2)
    }

    /// The default resolution is the one the timeline was cut at.
    fn own_rung(studio: &Studio) -> usize {
        let own = Self::own_short(studio);
        Self::ladder(studio)
            .iter()
            .position(|rung| *rung == own)
            .unwrap_or(0)
    }

    /// `short` scaled along the project's aspect and rounded to even
    /// dimensions, which is what the encoder's chroma subsampling needs.
    fn frame_for(studio: &Studio, short: u32) -> (u32, u32) {
        let (project_w, project_h) = studio.output_size();
        let (project_w, project_h) = (project_w.max(1) as f64, project_h.max(1) as f64);
        let even = |side: f64| ((side / 2.0).round() as u32 * 2).max(2);
        if project_w >= project_h {
            (even(short as f64 * project_w / project_h), short)
        } else {
            (short, even(short as f64 * project_h / project_w))
        }
    }

    /// The frame the export renders at: the sheet's rung of the ladder,
    /// along the project's aspect.
    pub fn size(&self, studio: &Studio) -> (u32, u32) {
        let ladder = Self::ladder(studio);
        let short = ladder[self.resolution.min(ladder.len() - 1)];
        Self::frame_for(studio, short)
    }

    /// The bitrate the file is written at, in kbps: the typed one, or the
    /// one YouTube asks uploads at for the frame - 5 Mbps at 720p, 8 at
    /// 1080p, 16 at 1440p and 40 at 4K, half again above 30 fps - which
    /// every other platform takes too, less for HEVC and AV1, which spend
    /// fewer bits on the same picture, and a quarter more at ten bits.
    /// Rounded to half a megabit, as a person would say it. The
    /// recommended one follows the frame, the rate and the codec until a
    /// bitrate is typed.
    pub fn target_kbps(&self, studio: &Studio) -> u32 {
        if self.custom {
            return self.bitrate;
        }
        let (width, height) = self.size(studio);
        let (num, den) = self.rate(studio);
        let fps = num as f32 / den.max(1) as f32;
        let base = match width.min(height) {
            0..=480 => 2_500.0,
            481..=720 => 5_000.0,
            721..=1080 => 8_000.0,
            1081..=1440 => 16_000.0,
            _ => 40_000.0,
        };
        let motion = if fps > 30.5 { 1.5 } else { 1.0 };
        let deep = if self.deep(studio) { 1.25 } else { 1.0 };
        let kbps = base * motion * self.codec(studio).size_factor() * deep;
        ((kbps / 500.0).round() * 500.0).max(500.0) as u32
    }

    /// The file's size, in bytes: the bitrate is an average the encoder
    /// keeps to, so this is what is written, give or take.
    pub fn size_bytes(&self, studio: &Studio) -> f32 {
        self.summary(studio).size_bytes(self.target_kbps(studio))
    }

    /// The codec a sheet opens on follows the canvas (#456): a timeline
    /// that lets something show through opens on ProRes 4444, which every
    /// editor takes with its alpha (VP9 where ProRes cannot be written),
    /// and an opaque one leaves an alpha codec picked for an overlay
    /// before for H.264, rather than writing it hundreds of megabits it
    /// has no use for. Within the sheet the pick is the person's.
    fn follow_canvas(&mut self, studio: &Studio) {
        use concat_media::VideoCodec;
        let chosen = VideoCodec::ALL[self.codec.min(VideoCodec::ALL.len() - 1)];
        let see_through = studio.timeline().video.canvas[3] < 255;
        let wanted = if see_through && !chosen.keeps_alpha() {
            [VideoCodec::ProRes4444, VideoCodec::Vp9Alpha]
                .into_iter()
                .find(|codec| writable(*codec))
        } else if !see_through && chosen.keeps_alpha() {
            Some(VideoCodec::H264)
        } else {
            None
        };
        if let Some(index) =
            wanted.and_then(|codec| VideoCodec::ALL.iter().position(|c| *c == codec))
        {
            self.codec = index;
        }
    }

    /// The codec the sheet has chosen - HEVC for an HDR file where H.264
    /// was, since H.264 does not carry HDR.
    pub fn codec(&self, studio: &Studio) -> concat_media::VideoCodec {
        let codec =
            concat_media::VideoCodec::ALL[self.codec.min(concat_media::VideoCodec::ALL.len() - 1)];
        if self.hdr(studio) && codec == concat_media::VideoCodec::H264 {
            concat_media::VideoCodec::Hevc
        } else {
            codec
        }
    }

    /// Whether the file is written HDR: the timeline is, the sheet was
    /// not told to tone-map it to SDR, and the codec an HDR file would be
    /// written in can be written at ten bits here - on a phone it cannot,
    /// and the file is tone-mapped rather than failing.
    pub fn hdr(&self, studio: &Studio) -> bool {
        let chosen =
            concat_media::VideoCodec::ALL[self.codec.min(concat_media::VideoCodec::ALL.len() - 1)];
        let deep = match chosen {
            concat_media::VideoCodec::H264 => concat_media::VideoCodec::Hevc,
            codec => codec,
        };
        // An overlay that keeps its alpha is written SDR: the export
        // tone-maps an HDR timeline for it.
        !chosen.keeps_alpha()
            && studio.timeline().video.color_space.is_hdr()
            && !self.sdr
            && deep.ten_bit_available()
            && writable(deep)
    }

    /// Whether the file is written at ten bits: HDR always, SDR when the
    /// switch asks and the codec can be written that deep here.
    pub fn deep(&self, studio: &Studio) -> bool {
        self.hdr(studio) || (self.ten_bit && self.codec(studio).ten_bit_available())
    }

    fn chapter_marker<'a>(&self, studio: &'a Studio) -> Option<&'a concat_project::model::Bookmark> {
        let (timeline_id, marker_id) = self.chapter.as_ref()?;
        let timeline = studio.timeline();
        if &timeline.id != timeline_id {
            return None;
        }
        timeline
            .bookmarks
            .iter()
            .find(|mark| &mark.id == marker_id && mark.chapter)
    }

    fn chapter_span(&self, studio: &Studio) -> Option<shorts::Span> {
        let marker = self.chapter_marker(studio)?;
        editorial::chapter_span(studio.timeline(), &marker.id)
    }

    fn summary(&self, studio: &Studio) -> ExportSummary {
        let mut summary = ExportSummary::default();
        if self.scope == ExportScope::Chapter {
            let Some(span) = self.chapter_span(studio) else {
                return summary;
            };
            summary.chapter = Some(span);
        }
        let active = studio.timeline();
        let timelines = &studio.project().timelines;
        for id in self.export_timeline_ids(studio) {
            let timeline = if id == active.id.as_str() {
                active
            } else if let Some(other) = timelines.iter().find(|timeline| timeline.id == id) {
                other.as_ref()
            } else {
                continue;
            };
            summary.seconds += summary
                .chapter
                .map_or_else(|| timeline.duration(), |span| span.end - span.start);
            for clip in &timeline.clips {
                if summary.chapter.is_some_and(|span| {
                    clip.start >= span.end || clip.start + clip.duration <= span.start
                }) {
                    continue;
                }
                summary.clips += 1;
                if clip.kind == concat_project::model::ClipKind::Text {
                    summary.titles += 1;
                }
            }
        }
        summary
    }

    /// The timelines this export plays, in order. Scenes come first in strip
    /// order and ungrouped timelines last, the order `timeline_order` gives;
    /// a single scene keeps only the timelines grouped in the active one.
    fn export_timeline_ids<'a>(&self, studio: &'a Studio) -> Vec<&'a str> {
        let project = studio.project();
        match self.scope {
            ExportScope::Timeline | ExportScope::Chapter => vec![project.active().id.as_str()],
            ExportScope::Scene => concat_export::flatten::composition_timeline_order(
                project,
                Some(project.active().scene.as_str()),
            ),
            ExportScope::AllScenes => {
                concat_export::flatten::composition_timeline_order(project, None)
            }
        }
    }

    fn start(&mut self, studio: &mut Studio) {
        self.begin(studio, false);
    }

    fn begin(&mut self, studio: &mut Studio, overwrite: bool) {
        if self.phase == ExportPhase::Running
            || self.queue_is_processing()
            || studio.session.is_none()
        {
            return;
        }
        let plan = match self.plan(studio) {
            Ok(plan) => plan,
            Err(error) => {
                self.phase = ExportPhase::Failed;
                self.message = error;
                return;
            }
        };
        let output = &plan.spec.output;
        if !overwrite && std::path::Path::new(output).exists() {
            studio.confirm = Some(crate::studio::Confirm::ReplaceExport {
                path: output.clone(),
            });
            return;
        }
        if let Some(folder) = std::path::Path::new(output).parent()
            && let Some((free, _)) = concat_host::project_storage::export_volume_space(folder)
            && let Some(warning) = space_warning(self.size_bytes(studio), free)
        {
            studio.notify(&warning, true);
        }
        if let Err(error) = self.render_plan(studio, plan, None) {
            self.phase = ExportPhase::Failed;
            self.message = error;
        }
    }

    fn plan(&self, studio: &mut Studio) -> Result<ExportPlan, String> {
        studio.prepare_snapshot()?;
        let Some(session) = studio.session.as_ref() else {
            return Err(t("export.nothingTimelineExport"));
        };
        if self.summary(studio).clips == 0 {
            return Err(t("export.nothingTimelineExport"));
        }
        let Some(name) = file_name(&self.name) else {
            return Err(t("export.nameNeedsToBeAFileName"));
        };
        let codec = self.codec(studio);
        let output = format!(
            "{}/{name}.{}",
            self.folder.trim_end_matches('/'),
            codec.container()
        );
        let spec = ExportSpec {
            output,
            crf: EXPORT_CRF,
            preset: "veryfast".into(),
            codec,
            ten_bit: self.deep(studio),
            rate_mode: concat_media::RateMode::Average,
            bitrate_kbps: self.target_kbps(studio),
            color_range: ColorRange::Limited,
            hdr: self.hdr(studio),
        };
        let (width, height) = self.size(studio);
        let format = ExportFormat {
            codec: codec.name().into(),
            width,
            height,
            bitrate_kbps: codec.rate_controlled().then_some(spec.bitrate_kbps),
        };
        let project = if self.scope == ExportScope::Chapter {
            let span = self
                .chapter_span(studio)
                .ok_or_else(|| t("editorial.chapterUnavailable"))?;
            shorts::extract(
                session.project(),
                &studio.timeline().id,
                shorts::Selection::Range(span),
            )
            .map_err(|error| tf("editorial.chapterExportError", &[&error]))?
            .project
        } else {
            session.project().clone()
        };
        Ok(ExportPlan {
            project,
            folder: std::path::PathBuf::from(session.path()),
            spec,
            format,
            rate: self.rate(studio),
            timeline_ids: self
                .export_timeline_ids(studio)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            multi: matches!(self.scope, ExportScope::Scene | ExportScope::AllScenes),
        })
    }

    // Every render uses the same worker, whether requested directly or queued.
    fn render_plan(
        &mut self,
        studio: &mut Studio,
        plan: ExportPlan,
        queue: Option<(usize, bool)>,
    ) -> Result<(), String> {
        let job = studio.host.exporter.begin()?;
        let ExportPlan {
            project,
            folder: project_dir,
            mut spec,
            format,
            rate: (num, den),
            timeline_ids: export_ids,
            multi,
        } = plan;
        let queue_index = queue.map(|(index, _)| index);
        let epoch = crate::host::project_epoch();
        self.reviews.remove(&spec.output);
        self.review_path.clear();
        let (width, height) = (format.width, format.height);
        let titles = std::sync::Arc::clone(&studio.host.titles);
        let monitor = studio.host.monitor.clone();

        studio.pause();
        self.phase = ExportPhase::Running;
        self.progress = 0.0;
        self.stage = t("export.preparing");
        self.message.clear();
        self.notes.clear();
        self.written.clear();
        self.started_at = Some(std::time::Instant::now());

        spawn_long(
            move || {
                let job = job;
                let cancel = job.cancel_flag();
                let stopped = || cancel.load(std::sync::atomic::Ordering::Relaxed);
                let output = queue
                    .map(|(_, replace)| QueueOutput::new(&spec.output, replace))
                    .transpose()?;
                if let Some(output) = &output {
                    spec.output = output.render_path().to_string_lossy().into_owned();
                }
                let mut checks = (!cfg!(any(target_os = "ios", target_os = "android")))
                    .then(quality::Review::default);
                let rate = crate::studio::fps_of(num, den);
                let finish = |mut report: ExportReport, checks: Option<quality::Review>| {
                    if let Some(output) = output {
                        report.path = output.publish(cancel)?;
                    }
                    let review = checks.map(|review| {
                        on_ui(move |studio, _, _| {
                            studio.handle(Msg::Export(ExportMsg::Progress {
                                fraction: 1.0,
                                stage: quality::review_stage(&i18n::current()).into(),
                                queue_index,
                            }));
                        });
                        review.check(&report.path, cancel)
                    });
                    Ok((report, review))
                };
                // Paint at the export frame; for a scene, each timeline's titles
                // are placed at the same offset as its media and audio.
                let mut request = if multi {
                    let ids: Vec<&str> = export_ids.iter().map(String::as_str).collect();
                    let mut clips =
                        concat_export::flatten::flatten_scenes(&project, Some(&project_dir), &ids);
                    let mut view = project.clone();
                    let mut offset = 0.0;
                    for id in export_ids {
                        view.active_timeline_id = id;
                        let painted = titles
                            .clips_unless(&view, width, height, cancel)
                            .ok_or_else(|| "export cancelled".to_owned())?;
                        if let Some(review) = &mut checks {
                            review.check_titles(&view, &painted, (width, height), rate, offset);
                        }
                        clips.extend(painted.into_iter().map(|title| {
                            let mut clip = title.clip;
                            clip.start += offset;
                            clip
                        }));
                        offset += view.active().duration();
                    }
                    export::request_from_clips(&project, &spec, clips)
                } else {
                    let painted = titles
                        .clips_unless(&project, width, height, cancel)
                        .ok_or_else(|| "export cancelled".to_owned())?;
                    if let Some(review) = &mut checks {
                        review.check_titles(&project, &painted, (width, height), rate, 0.0);
                    }
                    export::request_for(
                        &project,
                        &project_dir,
                        &spec,
                        painted.into_iter().map(|title| title.clip).collect(),
                    )
                };
                request.width = width;
                request.height = height;
                request.rate_num = num;
                request.rate_den = den;
                // The monitor's readers that sit idle are closed now rather
                // than ten seconds on by the sweep: on a phone up to three of
                // them hold MediaCodec decoder sessions, which the chip has
                // few of and its encoder and the export's own decoders need.
                // A reader comes back on the next frame the monitor asks of
                // it; the cached frames stay.
                let closed = concat_host::scheduler()
                    .pool()
                    .close_idle(std::time::Duration::ZERO);
                if closed > 0 {
                    log::debug!("export: closed {closed} idle preview decoder(s) before starting");
                }
                if stopped() {
                    return Err("export cancelled".to_owned());
                }
                // A normal single-timeline export runs in a worker of its
                // own: a driver, decoder or encoder that crashes there costs
                // one export, never the editor. The worker paints its own
                // titles from the same project at the same frame. Where no
                // helper can start, or the edit spans several timelines, the
                // window renders in its own process as before.
                if !multi
                    && std::env::var_os("CONCAT_EXPORT_IN_PROCESS").is_none()
                    && let Ok(program) = std::env::current_exe()
                {
                    let apart = concat_host::export_apart::Order::new(
                        &project,
                        project_dir.clone(),
                        &spec,
                        width,
                        height,
                        num,
                        den,
                    );
                    concat_host::scheduler()
                        .pool()
                        .close_idle(std::time::Duration::ZERO);
                    let mut report = |progress: export::Progress| {
                        let fraction = if progress.total > 0 {
                            progress.frame as f32 / progress.total as f32
                        } else {
                            0.0
                        };
                        let stage = match progress.stage {
                            "rendering" => t("export.renderingVideo"),
                            concat_export::RENDERING_IN_SOFTWARE => t("export.renderingInSoftware"),
                            "mixing audio" => t("export.mixingAudio"),
                            "muxing" => t("export.finalisingFile"),
                            other => other.to_owned(),
                        };
                        on_ui(move |studio, _, _| {
                            studio.handle(Msg::Export(ExportMsg::Progress {
                                fraction,
                                stage,
                                queue_index,
                            }));
                        });
                    };
                    if let Some(result) =
                        concat_host::export_apart::run(&program, &apart, cancel, &mut report)
                    {
                        // The worker hands back the path it wrote; its
                        // diagnostics stay in the worker's log, which the
                        // window copies, so the report carries no notes.
                        return result
                            .map(|path| ExportReport {
                                path,
                                notes: Vec::new(),
                            })
                            .map_err(|halt| halt.to_string())
                            .and_then(|report| finish(report, checks));
                    }
                }
                // A missing helper must not leave a Windows export sharing the
                // window device: a GPU loss would close the editor.
                #[cfg(target_os = "windows")]
                if !multi && std::env::var_os("CONCAT_EXPORT_IN_PROCESS").is_none() {
                    return Err("导出进程无法启动，请重试导出。".to_owned());
                }
                // The export draws on the window's device - a sibling of the
                // monitor's compositor - not on a second device opened
                // through the drivers for the export alone, which on Windows
                // laptops with NVIDIA chips took the whole app down at the
                // first frame with nothing in the log (issue #202). Not on
                // Vulkan, whose queue the window submits to from its own
                // thread (#324); see `Monitor::off_thread`. None there or
                // without a GPU, and the render then opens what it can.
                let compositor = monitor.off_thread();
                let report = export::run_report_on(&request, compositor, cancel, |progress| {
                    let fraction = if progress.total > 0 {
                        progress.frame as f32 / progress.total as f32
                    } else {
                        0.0
                    };
                    let stage = match progress.stage {
                        "rendering" => t("export.renderingVideo"),
                        concat_export::RENDERING_IN_SOFTWARE => t("export.renderingInSoftware"),
                        "mixing audio" => t("export.mixingAudio"),
                        "muxing" => t("export.finalisingFile"),
                        other => other.to_owned(),
                    };
                    on_ui(move |studio, _, _| {
                        studio.handle(Msg::Export(ExportMsg::Progress {
                            fraction,
                            stage,
                            queue_index,
                        }));
                    });
                })?;
                finish(report, checks)
            },
            move |studio, _, _, result| {
                let result = result.map(|(report, review)| {
                    if let Some(review) = review
                        && epoch == crate::host::project_epoch()
                    {
                        studio.export.review_path = review.path.clone();
                        studio.export.reviews.insert(review.path.clone(), review);
                    }
                    report
                });
                let message = match queue_index {
                    Some(index) => ExportMsg::QueueFinished(index, result, format),
                    None => ExportMsg::Finished(result, format),
                };
                studio.handle(Msg::Export(message));
            },
        );
        Ok(())
    }

    /// The sheet as Slint shows it.
    pub fn data(&self, studio: &Studio) -> ExportData {
        let (width, height) = self.size(studio);
        let (num, den) = self.rate(studio);
        let rate = num as f32 / den as f32;
        let summary = self.summary(studio);
        let size = bytes(summary.size_bytes(self.target_kbps(studio)));
        let chapter = summary.chapter;
        let mut scopes = vec![
            SharedString::from(t("export.scopeTimeline")),
            SharedString::from(t("export.scopeScene")),
            SharedString::from(t("export.scopeAll")),
        ];
        if let Some(mark) = self.chapter_marker(studio) {
            scopes.push(tf("editorial.exportScope", &[&mark.label]).into());
        }
        let container = self.codec(studio).container();
        let (queue_conflict, queue_conflict_path) = self.queue_conflict();
        let review = self.reviews.get(&self.review_path);
        ExportData {
            open: self.open,
            review_summary: review.map(|r| r.summary()).unwrap_or_default().into(),
            review_lines: ModelRc::new(VecModel::from(review.map(|r| r.rows()).unwrap_or_default())),
            review_tags: ModelRc::new(VecModel::from(review.map(|r| r.tags()).unwrap_or_default())),
            name: self.name.as_str().into(),
            // Where the file ends up: on a phone, the folder its gallery
            // shows, not the app's own that the export writes into.
            // The name as it will be written: trimmed, as `begin` trims it.
            path: match platform::published_folder() {
                Some(folder) => format!("{folder}/{}.{container}", self.name.trim()),
                None => format!(
                    "{}/{}.{container}",
                    self.folder.trim_end_matches('/'),
                    self.name.trim()
                ),
            }
            .into(),
            format: format!("{width} × {height} · {rate:.2} fps").into(),
            duration: if chapter.is_some() {
                crate::format::frames_timecode(summary.seconds as f32, studio.frame_rate()).into()
            } else {
                let whole = summary.seconds.max(0.0) as i32;
                format!("{}:{:02}", whole / 60, whole % 60).into()
            },
            contents: if summary.titles > 0 {
                tf(
                    "export.contentsClipsTitles",
                    &[&summary.clips, &summary.titles],
                )
            } else {
                tf("export.contentsClips", &[&summary.clips])
            }
            .into(),
            scope: self.scope.index(),
            preview_enabled: self.open
                && self.phase != ExportPhase::Running
                && self.entry_playhead(studio).is_some(),
            preview_start: chapter.map_or(0.0, |span| span.start as f32),
            preview_end: chapter.map_or(studio.duration(), |span| span.end as f32),
            scopes: ModelRc::new(VecModel::from(scopes)),
            resolution: self.resolution as i32,
            resolutions: {
                let sizes: Vec<SharedString> = Self::ladder(studio)
                    .iter()
                    .map(|rung| {
                        let (width, height) = Self::frame_for(studio, *rung);
                        format!("{width} × {height}").into()
                    })
                    .collect();
                ModelRc::new(VecModel::from(sizes))
            },
            rate: self.rate as i32,
            rates: {
                let names: Vec<SharedString> = Self::rates(studio)
                    .into_iter()
                    .map(|rate| Self::rate_name(rate).into())
                    .collect();
                ModelRc::new(VecModel::from(names))
            },
            rate_details: {
                let mut details: Vec<SharedString> =
                    vec![SharedString::new(); Self::rates(studio).len()];
                details[0] = t("export.timelineSize").into();
                ModelRc::new(VecModel::from(details))
            },
            codec: concat_media::VideoCodec::ALL
                .iter()
                .position(|codec| *codec == self.codec(studio))
                .unwrap_or(0) as i32,
            h264_encodable: writable(concat_media::VideoCodec::H264),
            hevc_encodable: writable(concat_media::VideoCodec::Hevc),
            av1_encodable: writable(concat_media::VideoCodec::Av1),
            prores_encodable: writable(concat_media::VideoCodec::ProRes4444),
            vp9_alpha_encodable: writable(concat_media::VideoCodec::Vp9Alpha),
            see_through: studio.timeline().video.canvas[3] < 255,
            keeps_alpha: self.codec(studio).keeps_alpha(),
            rate_controlled: self.codec(studio).rate_controlled(),
            ten_bit: self.ten_bit,
            hdr_timeline: studio.timeline().video.color_space.is_hdr(),
            hdr: self.hdr(studio),
            deep_available: concat_media::VideoCodec::ALL
                .iter()
                .any(|codec| codec.ten_bit_available()),
            hdr_label: match studio.timeline().video.color_space {
                concat_project::model::ColorSpace::Pq => "HDR (PQ)",
                _ => "HDR (HLG)",
            }
            .into(),
            target: self.target_kbps(studio) as f32 / 1000.0,
            encoding: {
                // "HEVC 10-bit · hardware": the standard, the depth when it
                // is the deeper one, and whether the platform's own encoder
                // will be doing it.
                let codec = self.codec(studio);
                let mut words = vec![codec.label().to_owned()];
                if self.deep(studio) {
                    words.push("10-bit".to_owned());
                }
                if self.hdr(studio) {
                    words.push(
                        match studio.timeline().video.color_space {
                            concat_project::model::ColorSpace::Pq => "PQ",
                            _ => "HLG",
                        }
                        .to_owned(),
                    );
                }
                if codec
                    .hardware_encoded_known(true, self.deep(studio))
                    .unwrap_or(false)
                {
                    words.push(format!("· {}", t("export.hardware")));
                }
                words.join(" ")
            }
            .into(),
            size_chosen: size.as_str().into(),
            phase: self.phase,
            progress: self.progress,
            stage: self.stage.as_str().into(),
            eta: if self.phase == ExportPhase::Running && self.progress > 0.02 {
                self.started_at
                    .map(|started| {
                        let elapsed = started.elapsed().as_secs_f32();
                        eta(elapsed / self.progress * (1.0 - self.progress)).into()
                    })
                    .unwrap_or_default()
            } else {
                slint::SharedString::new()
            },
            message: self.message.as_str().into(),
            notes: ModelRc::new(VecModel::from(
                self.notes
                    .iter()
                    .map(|note| SharedString::from(note_text(note)))
                    .collect::<Vec<_>>(),
            )),
            done_size: size.into(),
            empty: summary.clips == 0,
            queue_rows: self.queue_rows(),
            queue_message: self.queue_notice().into(),
            queue_working: self.queue_is_processing(),
            queue_pending: self.queue_has_pending(),
            queue_conflict,
            queue_conflict_path: queue_conflict_path.into(),
        }
    }
}

fn note_text(note: &Note) -> String {
    match note {
        Note::UnknownBlend { id } => tf("export.note.unknownBlend", &[id]),
    }
}

/// Whether `codec` can be written here, as far as is known without
/// opening an encoder on the window's thread, which on a phone is seconds
/// of a window that does not answer. Until the start-up probe has found
/// out (`concat_media::encode::probe_encoders`), H.264 - which every
/// platform writes, a phone through its own software encoder where its
/// chip turns the export away - and whatever needs no encoder opened to
/// know.
fn writable(codec: concat_media::VideoCodec) -> bool {
    codec
        .encodable_known()
        .unwrap_or(codec == concat_media::VideoCodec::H264)
}

/// The typed name as the file's, or `None` for one that cannot be: empty
/// once trimmed, a dot or two, or holding a character no file system
/// here takes. The set is Windows' - a slash and a backslash, the colon,
/// the quote and the wildcards, the angle brackets and the bar - on every
/// platform, so a project's export is named the same wherever it is
/// opened; a control character is refused with them.
fn file_name(typed: &str) -> Option<String> {
    let name = typed.trim();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        return None;
    }
    let refused = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    (!name.chars().any(refused)).then(|| name.to_owned())
}

fn space_warning(estimated: f32, free: u64) -> Option<String> {
    (estimated > free as f32).then(|| {
        tf(
            "storage.lowExportSpace",
            &[&bytes(estimated), &bytes(free as f32)],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_warning_respects_the_available_bytes() {
        assert!(super::space_warning(1_000_000.0, 1_000_000).is_none());
        assert!(super::space_warning(1_000_000.0, 2_000_000).is_none());
        let warning = super::space_warning(2_000_000.0, 1_000_000).unwrap();
        assert!(warning.contains(&super::bytes(2_000_000.0)));
        assert!(warning.contains(&super::bytes(1_000_000.0)));
    }

    /// A name is a file's or the export does not start: trimmed, never
    /// empty, never a path, and none of the characters Windows refuses.
    #[test]
    fn the_file_name_is_a_file_name() {
        assert_eq!(file_name("  My cut "), Some("My cut".to_owned()));
        assert_eq!(file_name("cut.final"), Some("cut.final".to_owned()));
        assert_eq!(file_name("Ünïcödé 日本"), Some("Ünïcödé 日本".to_owned()));
        for bad in [
            "", "   ", ".", "..", "a/b", r"a\b", "c:d", "a?b", "<a>", "a|b", "a\"b", "a*", "a\tb",
        ] {
            assert_eq!(file_name(bad), None, "{bad:?}");
        }
    }

    /// The timeline's rate leads the list and is not offered twice; the
    /// NTSC fractions keep their camera names.
    #[test]
    fn the_timeline_rate_comes_first() {
        let rates = ExportPane::rates_around((25, 1));
        assert_eq!(rates[0], (25, 1));
        assert_eq!(rates.iter().filter(|rate| **rate == (25, 1)).count(), 1);
        assert_eq!(rates.len(), RATES.len());
        let rates = ExportPane::rates_around((50, 2));
        assert_eq!(rates.len(), RATES.len(), "25 written as 50/2 is still 25");
        let odd = ExportPane::rates_around((15, 1));
        assert_eq!((odd[0], odd.len()), ((15, 1), RATES.len() + 1));
        assert_eq!(ExportPane::rate_name((24000, 1001)), "23.976 fps");
        assert_eq!(ExportPane::rate_name((25, 1)), "25 fps");
        assert_eq!(ExportPane::rate_name((15, 1)), "15 fps");
        assert_eq!(ExportPane::rate_name((12500, 1000)), "12.5 fps");
    }
}

#[cfg(test)]
mod sst_tests {
    use super::*;
    use crate::ui::ClipField;

    #[test]
    fn export_preview_restores_on_cancel_and_close_without_editing_the_selection() {
        let (_root, mut s, id) = crate::studio::seeded_studio();
        s.seek(0.125);
        s.handle(Msg::Export(ExportMsg::Open));
        assert!(s.export.data(&s).preview_enabled);
        s.seek(0.25);
        s.handle(Msg::Export(ExportMsg::Open));
        s.export.phase = ExportPhase::Running;
        assert!(!s.export.data(&s).preview_enabled);
        s.handle(Msg::Export(ExportMsg::Cancel));
        assert!(s.export.open);
        assert_eq!(s.playhead, 0.125);
        assert!(s.export.data(&s).preview_enabled);

        s.seek(0.375);
        s.handle(Msg::Export(ExportMsg::Close));
        assert_eq!(s.playhead, 0.125);
        assert!(!s.export.data(&s).preview_enabled);
        s.seek(0.25);
        s.handle(Msg::Export(ExportMsg::Close));
        assert_eq!(s.playhead, 0.25);
        s.handle(Msg::Export(ExportMsg::OpenChapter("chapter".into())));
        s.seek(0.0);
        s.handle(Msg::Export(ExportMsg::Close));
        assert_eq!(s.playhead, 0.25);
        assert_eq!(s.selection, vec![id]);
        assert!(!s.session.as_ref().unwrap().can_undo());
    }

    #[test]
    fn export_preview_does_not_seek_another_project_or_timeline() {
        let (_root, mut s, _) = crate::studio::seeded_studio();
        s.seek(0.125);
        s.handle(Msg::Export(ExportMsg::Open));
        // Simulate an earlier project without changing the epoch for parallel tests.
        s.export.preview_origin.as_mut().unwrap().0 = u64::MAX;
        s.seek(0.25);
        assert!(!s.export.data(&s).preview_enabled);
        s.handle(Msg::Export(ExportMsg::Cancel));
        s.handle(Msg::Export(ExportMsg::Close));
        assert_eq!(s.playhead, 0.25);

        s.handle(Msg::Export(ExportMsg::Open));
        s.apply(concat_project::Command::AddTimeline).unwrap();
        s.seek(0.0);
        assert!(!s.export.data(&s).preview_enabled);
        s.handle(Msg::Export(ExportMsg::Close));
        assert_eq!(s.playhead, 0.0);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn export_preview_review_jump_keeps_the_finished_file_open() {
        let (root, mut s, id) = crate::studio::seeded_studio();
        // The fixture has no audio, so the quality check reports a jump target.
        let file = root.path().join("silent.mp4");
        std::fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../concat-media/fixtures/vfr-still-screen.mp4"
            ),
            &file,
        )
        .unwrap();
        let path = file.to_str().unwrap().to_owned();
        let review = quality::Review::default().check(&path, &std::sync::atomic::AtomicBool::new(false));
        assert!(!review.rows().is_empty());
        s.seek(0.125);
        s.handle(Msg::Export(ExportMsg::Open));
        s.seek(0.25);
        s.export.review_path = path.clone();
        s.export.reviews.insert(path, review);
        s.handle(Msg::Export(ExportMsg::Queue(
            ExportQueueAction::ReviewJump,
            0,
        )));
        assert!(!s.export.open);
        assert!(s.export.preview_origin.is_none());
        s.handle(Msg::Export(ExportMsg::Close));
        assert!(s.source.is_some());
        assert_eq!(s.playhead, 0.25);
        assert_eq!(s.selection, vec![id]);
    }

    #[test]
    fn scene_summary_and_estimate_include_other_timelines_when_active_is_empty() {
        use concat_project::Command;

        let (_root, mut s, _) = crate::studio::seeded_studio();
        let first_duration = s.timeline().duration();
        let scene_id = s.apply(Command::AddScene).unwrap();
        let timeline_id = s.apply(Command::AddTimeline).unwrap();
        s.apply(Command::MoveTimelineToScene {
            timeline_id,
            scene_id,
        });
        s.apply(Command::AddTextClip {
            track_id: None,
            above: true,
            start: 0.0,
            duration: Some(4.0),
            style: None,
            offset_y: None,
        })
        .unwrap();
        s.apply(Command::AddTimeline).unwrap();
        let mut pane = ExportPane {
            custom: true,
            bitrate: 8000,
            ..Default::default()
        };
        assert!(pane.data(&s).empty);
        pane.scope = ExportScope::Scene;
        let scene = pane.data(&s);
        assert!(!scene.empty);
        assert_eq!(scene.preview_end, 0.0);
        assert_eq!(scene.duration.as_str(), "0:04");
        assert_eq!(
            scene.contents.as_str(),
            tf("export.contentsClipsTitles", &[&1, &1])
        );
        let per_second = (8_000_000.0 + AUDIO_BPS) / 8.0;
        assert_eq!(pane.size_bytes(&s), 4.0 * per_second);
        assert_eq!(scene.size_chosen.as_str(), bytes(4.0 * per_second));
        pane.scope = ExportScope::AllScenes;
        let all = pane.data(&s);
        assert_eq!(
            all.contents.as_str(),
            tf("export.contentsClipsTitles", &[&2, &1])
        );
        let expected = (first_duration + 4.0) as f32 * per_second;
        assert_eq!(pane.size_bytes(&s), expected);
        assert_eq!(all.size_chosen.as_str(), bytes(expected));
    }

    #[test]
    fn export_plan_matches_preview_including_last_inspector_change() {
        let (_root, mut s, id) = crate::studio::seeded_studio();
        s.clip_set(ClipField::Opacity, 0.5);
        s.clip_commit();
        s.flush_commit();
        s.clip_set(ClipField::Volume, 0.75);
        s.clip_commit();
        let preview = s.clip(&id).unwrap().clone();
        let pane = ExportPane::default();
        let plan = pane.plan(&mut s).unwrap();
        assert_eq!(plan.project.active().clip(&id).unwrap().volume, 0.75);
        assert_eq!(plan.project.active().clip(&id).unwrap().opacity, 0.5);
        assert_eq!(plan.project.active().clip(&id).unwrap(), &preview);
        assert_eq!(&plan.project, s.session.as_ref().unwrap().project());
        assert!(s.echo.is_none());
        s.clip_pressed(&id, false, -1);
        s.clip_dragged(0.25, 0.);
        assert!(pane.plan(&mut s).is_err());
        s.clip_released();
        let landed = pane.plan(&mut s).unwrap();
        assert_eq!(landed.project.active().clip(&id).unwrap().start, 0.25);
        assert_eq!(&landed.project, s.session.as_ref().unwrap().project());
    }
}
