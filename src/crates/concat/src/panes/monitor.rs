// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The monitor: the frame at the playhead, one request at a time.
//!
//! The pane owns the picture, the busy and wanted flags that serialise
//! requests, the quality tier per timeline, and the worker that draws a
//! frame. What goes into the frame - the flattened clips with their
//! titles, a look being auditioned, a cutout being painted - is the
//! controller's to say, and the pane asks it for that list. A request
//! while one is out waits for it, and the newest wins; a frame that
//! could not be drawn says so once per project and then stops repeating
//! itself.
//!
//! The stage's gestures - pressing, dragging and releasing a picture on
//! the monitor - are not here: one [`crate::studio::Gesture`] spans the
//! stage and the lanes, so they live with the timeline's.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use concat_export::PreviewReads;
use concat_host::preview::FrameSpec;
use concat_project::model::{MediaItem, Project};

use crate::host::{spawn_detached, spawn_frame};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;

/// Everything that can happen to the monitor.
pub enum MonitorMsg {
    /// The frame at the playhead is wanted.
    Request,
    /// The worker is done: a frame, or why not, and whether it was the
    /// exact frame asked for once a scrub rested.
    Frame(Result<Picture, String>, FrameSpec, Lane, Duration),
    /// A scrub has rested on a picture that was only the nearest one at
    /// hand: the exact frame is wanted now.
    Refine,
    /// The quality picker: 0 full, 1 half, 2 quarter.
    QualityChanged(i32),
    /// A project opened: the monitor starts clean and may complain again.
    Opened,
    /// The project closed: nothing to show.
    Closed,
}

impl std::fmt::Debug for MonitorMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request => write!(f, "Request"),
            Self::Refine => write!(f, "Refine"),
            Self::Frame(result, spec, lane, _) => write!(
                f,
                "Frame({}, {spec:?}, {lane:?})",
                match result {
                    Ok(Picture::Sources(_)) => "sources".to_owned(),
                    Ok(Picture::Pixels(_, w, h, ..)) => format!("{w}x{h} pixels"),
                    Err(error) => format!("error {error:?}"),
                }
            ),
            Self::QualityChanged(index) => write!(f, "QualityChanged({index})"),
            Self::Opened => write!(f, "Opened"),
            Self::Closed => write!(f, "Closed"),
        }
    }
}

/// A monitor frame on its way to the window.
pub enum Picture {
    /// Decoded and placed, waiting to be drawn on the window's own device -
    /// which happens back on this thread, never on the worker that decoded
    /// it. See `Monitor::texture_of`.
    Sources(concat_export::PreviewSources),
    /// Raw RGBA, to be uploaded, and whether every picture in it is the
    /// exact one.
    Pixels(Vec<u8>, u32, u32, bool, PreviewReads),
}

impl Picture {
    /// Whether every picture in the frame is the one at its instant, not
    /// the nearest at hand a scrub was shown; see `FrameSpec::nearest`.
    fn exact(&self) -> bool {
        match self {
            Picture::Sources(sources) => sources.exact(),
            Picture::Pixels(_, _, _, exact, _) => *exact,
        }
    }

    fn reads(&self) -> PreviewReads {
        match self {
            Picture::Sources(sources) => sources.reads(),
            Picture::Pixels(_, _, _, _, reads) => *reads,
        }
    }
}

/// Which of the monitor's two requests a frame answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// The frame at the playhead: one at a time, the newest wins.
    Main,
    /// The exact frame where a scrub rested, after the nearest one was
    /// shown. Out beside the main lane, so a scrub that starts again does
    /// not wait for a walk that may take most of a second.
    Refine,
}

/// How soon after its last move the playhead counts as still moving, so
/// the next frame asked for is a scrub's: a pointer reports every 16 ms
/// while it drags, a held arrow key every 30 to 50.
const SCRUB_GAP: std::time::Duration = std::time::Duration::from_millis(250);

/// How long a scrub rests on a nearest picture before the exact frame is
/// asked for: past a pause between a hand's movements, short enough that
/// the true frame is there by the time anyone looks.
const SCRUB_REST: std::time::Duration = std::time::Duration::from_millis(120);
const CATCH_UP_FRAMES: i64 = 4;

pub(crate) fn preview_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("BOBBYCAT_PREVIEW_TRACE").as_deref() == Ok("1"))
}

// A rendered still can anchor playback. Only the timing log is optional.
// The two lanes may finish out of order, or after Play.
#[derive(Default)]
struct PreviewTrace {
    pending: [Option<(i64, u64)>; 2], // requested timeline frame and revision per lane
    still: Option<(i64, u64, bool)>,  // last accepted still and Picture::exact()
    after_render: std::cell::Cell<bool>,
    start: Option<Instant>,
}

/// The monitor's state.
#[derive(Default)]
pub struct MonitorPane {
    /// The last frame drawn.
    pub image: slint::Image,
    /// One in-flight Automation edit, waiting for its own monitor revision.
    pub(crate) edit_frame: Option<(u64, std::sync::mpsc::Sender<()>)>,
    busy: bool,
    wanted: bool,
    /// Said once per project: a monitor that cannot decode says so, and
    /// then stops repeating itself.
    failed: bool,
    /// The rejected external blend already reported for the shown frames.
    blend_warning: Option<String>,
    /// Said once a run: the picture is drawn on the CPU, slower and without
    /// effects, since no graphics device would draw it.
    told_slow: bool,
    /// 0 Full, 1 Half, 2 Quarter of the output size, by timeline id. Kept
    /// per timeline because the cost it trades against is the timeline's
    /// frame - a 4K cut wants the quarter setting that a 1080p cut beside
    /// it does not - and the trade is the window's, not the document's,
    /// so it is remembered here and not saved.
    quality: HashMap<String, usize>,
    // The user's choice is unchanged. Two consecutive slow full-resolution
    // frames lower this play run only; an isolated slow seek must not do it.
    slow_full: u8,
    timeline: String,
    // Renderer support survives a replay. The last frame index does not.
    renderer_seen: std::cell::Cell<bool>,
    drawn: std::cell::Cell<Option<i64>>,
    // Exact picture where the transport paused, before rounding to a cut.
    parked: Option<(f32, f64)>,
    /// Only timeline playback has a project frame budget, not source playback.
    asked: Option<Instant>,
    /// How the frames of the current playback arrived.
    cadence: Cadence,
    trace: PreviewTrace,
    /// The instant last asked for, and when the playhead last moved: a
    /// move within [`SCRUB_GAP`] of the one before is a scrub.
    moved: Option<(f32, std::time::Instant)>,
    /// The picture on the monitor is only the nearest one at hand.
    inexact: bool,
    /// An exact frame is out on the [`Lane::Refine`] lane.
    refining: bool,
    /// Asks for the exact frame once a scrub has rested; see [`SCRUB_REST`].
    rest: slint::Timer,
}

// Transport ticks belong to the frame containing the audio clock. Hand the
// renderer that frame's start, otherwise its nearest-frame rounding can show
// the next frame early and ask prefetch for a different source frame.
fn playback_instant(time: f64, fps: f64) -> f64 {
    if fps <= 0.0 {
        return time;
    }
    (time * fps + 1e-6).floor() / fps
}

/// Cumulative timeline preview stats, every five seconds and at stop.
/// These are images ready for the window, not display presentation times.
/// A 29.97 fps source on a 60 fps timeline can repeat a picture without
/// repeating or skipping a timeline index.
#[derive(Default, Debug, PartialEq)]
struct Cadence {
    shown: u32,
    /// Frames showing the same timeline frame as the one before.
    repeated: u32,
    /// Timeline frames that passed without ever being shown.
    skipped: u32,
    /// The longest a request waited for its frame.
    worst: Duration,
    first: Option<Instant>,
    elapsed: Duration,
    worker: Duration,
    window: Duration,
    textures: u32,
    composite_submit: Duration,
    reads: PreviewReads,
    over_budget: u32,
    last: Option<i64>,
}

impl Cadence {
    fn count(
        &mut self,
        index: i64,
        fps: f64,
        asked: Instant,
        wait: Duration,
        worker: Duration,
        window: Duration,
    ) {
        self.shown += 1;
        self.worker += worker;
        self.window += window;
        self.over_budget += u32::from(wait.as_secs_f64() * fps > 1.0);
        self.worst = self.worst.max(wait);
        match self.last {
            Some(last) if index == last => self.repeated += 1,
            Some(last) if index > last + 1 => {
                self.skipped += u32::try_from(index - last - 1).unwrap_or(u32::MAX);
            }
            _ => {}
        }
        self.last = Some(index);

        let previous = self.elapsed;
        self.elapsed = asked.duration_since(*self.first.get_or_insert(asked)) + wait;
        if self.elapsed.as_secs() / 5 > previous.as_secs() / 5 {
            self.summary(fps, "running");
        }
    }

    fn non_repeated_ready_fps(&self) -> f64 {
        f64::from(self.shown.saturating_sub(self.repeated)) / self.elapsed.as_secs_f64().max(1e-9)
    }

    fn summary(&self, fps: f64, phase: &str) {
        let rate = f64::from(self.shown) / self.elapsed.as_secs_f64().max(1e-9);
        log::info!(
            "playback {phase}: {fps:.3} timeline fps · {rate:.2} ready fps · {} frames ({} textures) · \
             {} repeated, {} skipped · {} over budget · worst wait {} · avg worker {}, window {} · \
             shown video layers: {} proxy, {} original · avg texture submit {} · elapsed_us={} · non_repeated_ready_fps={:.2}",
            self.shown,
            self.textures,
            self.repeated,
            self.skipped,
            self.over_budget,
            concat_log::span(self.worst),
            concat_log::span(self.worker / self.shown),
            concat_log::span(self.window / self.shown),
            self.reads.proxy,
            self.reads.original,
            concat_log::span(self.composite_submit / self.textures.max(1)),
            self.elapsed.as_micros(),
            self.non_repeated_ready_fps(),
        );
    }

    fn report(&mut self, fps: f64) {
        if self.shown > 0 {
            self.summary(fps, "stop");
        }
        *self = Self::default();
    }
}

impl MonitorPane {
    pub(crate) fn automatic(&self) -> bool {
        self.slow_full >= 2
    }

    pub(crate) fn still_rendered(&self) {
        if self.trace.still.is_some() {
            self.trace.after_render.set(true);
        }
    }

    pub(crate) fn displayed_zero(&self, revision: u64) -> bool {
        self.trace.still == Some((0, revision, true))
            && self.trace.after_render.get()
            && !self.inexact
            && !self.busy
            && !self.refining
    }

    // Only called after a confirmed static draw. It proves the renderer
    // notifies us, but is never counted as a playback draw.
    pub(crate) fn first_after_zero(&self, due: i64) -> Option<i64> {
        self.renderer_seen.set(true);
        // The still has already reached the renderer, so no draw wait is due.
        self.next_frame(0, due, 2.0)
    }

    pub(crate) fn trace_start(&mut self, head: f32, fps: f64, revision: u64) {
        let target = (f64::from(head) * fps + 1e-6).floor() as i64;
        let still = match self.trace.still {
            Some((frame, rev, exact)) => format!(
                "still_frame={frame} still_revision={rev} still_exact={exact} still_after_render={} needs_refine={}",
                self.trace.after_render.get(), self.inexact,
            ),
            None => "still_frame=unknown still_exact=unknown still_after_render=unknown".to_owned(),
        };
        log::info!(
            "preview start: target={target} head_s={head:.6} fps={fps:.6} revision={revision} {still} busy={} refining={}",
            self.busy, self.refining,
        );
        self.trace.start = Some(Instant::now());
    }

    pub(crate) fn playback_stopped(&mut self, fps: f64) {
        self.trace.start = None;
        self.slow_full = 0;
        self.asked = None;
        self.drawn.set(None);
        self.cadence.report(fps);
    }

    fn follow_timeline(&mut self, id: &str) {
        if self.timeline != id {
            id.clone_into(&mut self.timeline);
            self.trace.pending = [None; 2];
            self.trace.still = None;
            self.slow_full = 0;
            self.asked = None;
            self.drawn.set(None);
            self.parked = None;
        }
    }

    pub(crate) fn park(&mut self, head: f32, end: f64, fps: f64) {
        // The transport can point at the exclusive end of the timeline.
        let tail = ((end * fps - 1e-6).ceil() - 1.0).max(0.0) / fps;
        self.parked = Some((head, playback_instant(f64::from(head), fps).min(tail)));
    }

    pub(crate) fn still_time(&self, head: f32) -> f64 {
        match self.parked {
            Some((at, frame)) if at == head => frame,
            _ => f64::from(head),
        }
    }

    pub(crate) fn rendered(&self, index: i64) {
        self.renderer_seen.set(true);
        self.drawn.set(Some(index));
    }

    // The audio clock keeps running. On a brief UI stall, let a submitted
    // texture reach the renderer before replacing it and catch up one frame
    // per tick. Never stall on a hidden window or queue a long backlog.
    pub(crate) fn next_frame(&self, last: i64, due: i64, elapsed_frames: f64) -> Option<i64> {
        if due == last {
            return None;
        }
        if due > last && due - last <= CATCH_UP_FRAMES {
            if elapsed_frames < 2.0 && self.renderer_seen.get() && self.drawn.get() != Some(last) {
                return None;
            }
            return Some(last + 1);
        }
        Some(due)
    }

    fn check_budget(&mut self, wait: Duration, fps: f64) {
        if !self.automatic() {
            self.slow_full = if wait.as_secs_f64() * fps > 1.0 {
                self.slow_full + 1
            } else {
                0
            };
            if self.automatic() {
                log::info!("preview: two late full frames, using half resolution during playback");
            }
        }
    }

    /// Last timeline frame handed to the window, including its request ordinal.
    /// One redraw may replace several prepared frames, or repaint the same one.
    pub(crate) fn playback_sample(&self) -> Option<(Instant, u32, i64)> {
        Some((self.cadence.first?, self.cadence.shown, self.cadence.last?))
    }

    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: MonitorMsg, studio: &mut Studio) {
        match msg {
            MonitorMsg::Request => self.request(studio, Lane::Main),
            MonitorMsg::Refine => {
                if self.inexact && !self.busy {
                    if self.refining {
                        // The previous scrub is still decoding. Its reply will
                        // request the latest position, exact if it stayed put.
                        self.wanted = true;
                    } else {
                        self.request(studio, Lane::Refine);
                    }
                }
            }
            MonitorMsg::Frame(result, spec, Lane::Refine, _) => {
                self.refining = false;
                // Shown only where the playhead still is: a scrub that went
                // on meanwhile has a nearer picture up already, of where it
                // is now.
                if (spec.time - f64::from(studio.preview_time())).abs() < 1e-6 {
                    self.show(result, spec, studio, Lane::Refine);
                }
                if self.wanted && !self.busy {
                    self.request(studio, Lane::Main);
                }
            }
            MonitorMsg::Frame(result, spec, Lane::Main, worker) => {
                self.busy = false;
                let fps = studio.project().active().video.rate();
                let texture = matches!(&result, Ok(Picture::Sources(_)));
                let reads = result.as_ref().map(Picture::reads).unwrap_or_default();
                // Textures: the worker prepares sources and the window submits
                // the composite. Pixels: the worker also composes the picture.
                let began = Instant::now();
                let shown = self.show(result, spec, studio, Lane::Main);
                let window = began.elapsed();
                if let Some(asked) = self.asked.take() {
                    if shown && studio.playing {
                        // Sample once at picture readiness, before writing trace lines.
                        let wait = asked.elapsed();
                        if studio.source.is_none() && self.quality_of(studio.project()) == 0 {
                            self.check_budget(wait, fps);
                        }
                        if preview_trace() {
                            log::info!(
                                "preview prepare: frame={} size={}x{} wait_us={} worker_us={} window_us={} proxy={} original={}",
                                (spec.time * fps + 1e-6).floor() as i64, spec.width, spec.height,
                                wait.as_micros(), worker.as_micros(), window.as_micros(),
                                reads.proxy, reads.original,
                            );
                        }
                        self.cadence.textures += u32::from(texture);
                        self.cadence.reads.proxy += reads.proxy;
                        self.cadence.reads.original += reads.original;
                        self.cadence.count(
                            (spec.time * fps + 1e-6).floor() as i64,
                            fps,
                            asked,
                            wait,
                            worker,
                            window,
                        );
                    }
                } else {
                    self.cadence.report(fps);
                }
                if self.wanted {
                    self.request(studio, Lane::Main);
                } else if self.inexact {
                    // The scrub may have rested on a picture that is only
                    // near: the exact one follows unless it moves again.
                    self.rest
                        .start(slint::TimerMode::SingleShot, SCRUB_REST, || {
                            crate::host::Shell::with(|shell, app| {
                                shell
                                    .studio
                                    .borrow_mut()
                                    .handle(Msg::Monitor(MonitorMsg::Refine));
                                shell.studio.borrow().publish_frame(&app);
                            });
                        });
                }
            }
            MonitorMsg::QualityChanged(index) => {
                self.asked = None;
                self.slow_full = 0;
                let id = studio.project().active_timeline_id.clone();
                self.quality.insert(id, (index.max(0) as usize).min(2));
                self.request(studio, Lane::Main);
            }
            MonitorMsg::Opened => {
                self.trace = PreviewTrace::default();
                self.failed = false;
                self.blend_warning = None;
            }
            MonitorMsg::Closed => {
                // The project epoch drops outstanding replies, so neither
                // lane can wait for one to reset its state after a reopen.
                self.rest.stop();
                self.busy = false;
                self.wanted = false;
                self.refining = false;
                self.inexact = false;
                self.moved = None;
                self.trace = PreviewTrace::default();
                self.timeline.clear();
                self.asked = None;
                self.parked = None;
                self.drawn.set(None);
                self.slow_full = 0;
                self.edit_frame = None;
                self.image = slint::Image::default();
            }
        }
    }

    /// Puts a worker's frame on the monitor, or says once why it could not.
    fn show(
        &mut self,
        result: Result<Picture, String>,
        spec: FrameSpec,
        studio: &mut Studio,
        lane: Lane,
    ) -> bool {
        let exact = result.as_ref().map_or(true, Picture::exact);
        let mut blend_error = None;
        let picture = match result {
            // Drawn here and not on the worker: this is the event loop,
            // the one thread the window's renderer submits from, and a
            // second thread submitting beside it hangs the GPU - see
            // `Monitor::texture_of`.
            Ok(Picture::Sources(sources)) => {
                let start = Instant::now();
                let texture = studio.host.monitor.texture_of(&sources, spec);
                if self.asked.is_some() {
                    self.cadence.composite_submit += start.elapsed();
                }
                blend_error = studio.host.monitor.take_blend_error();
                texture.and_then(|texture| {
                    slint::Image::try_from(texture)
                        .map_err(|error| format!("preview texture: {error}"))
                })
            }
            Ok(Picture::Pixels(bytes, width, height, ..)) => {
                if !self.told_slow && studio.host.monitor.drawn_slowly() {
                    self.told_slow = true;
                    studio.warn(&t("monitor.drawnSlowly"));
                }
                let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &bytes, width, height,
                );
                Ok(slint::Image::from_rgba8(buffer))
            }
            Err(error) => Err(error),
        };
        match picture {
            Ok(image) => {
                self.image = image;
                self.trace.still = self.trace.pending[lane as usize]
                    .take()
                    .map(|(frame, revision)| (frame, revision, exact));
                self.trace.after_render.set(false);
                // An exact proxy frame still needs an original after scrubbing.
                self.inexact = !exact || (spec.nearest && spec.proxy);
                if let Some(why) = self.changed_blend_warning(blend_error) {
                    log::warn!("preview: an external blend was left out: {why}");
                    studio.warn(&tf("monitor.previewFailed", &[&why]));
                }
                true
            }
            Err(error) => {
                self.trace.still = None;
                log::warn!(
                    "preview: a frame could not be drawn: {error}; the monitor shows the last one it had"
                );
                if !self.failed {
                    self.failed = true;
                    // The chain above is for the log. A file that has gone
                    // is said in a sentence, by its name: the chain names
                    // its whole path twice and reads as a stack trace.
                    let said = match missing_source(&error, &studio.project().media) {
                        Some(name) => tf("monitor.previewMissing", &[&name]),
                        None => tf("monitor.previewFailed", &[&error]),
                    };
                    studio.notify(&said, true);
                }
                false
            }
        }
    }

    /// Reports a continuing fallback once, and again only if it changes
    /// or a complete frame has cleared it in between.
    fn changed_blend_warning(&mut self, next: Option<String>) -> Option<String> {
        if self.blend_warning == next {
            return None;
        }
        self.blend_warning = next;
        self.blend_warning.clone()
    }

    /// The quality tier for the project's active timeline: 0 full, 1
    /// half, 2 quarter. Half until chosen.
    pub fn quality_of(&self, project: &Project) -> usize {
        let chosen = self
            .quality
            .get(&project.active_timeline_id)
            .copied()
            .unwrap_or(1);
        if chosen == 0 && self.automatic() {
            1
        } else {
            chosen
        }
    }

    /// The frame's size at a quality tier: the output scaled, rounded to
    /// even dimensions, never smaller than two pixels a side.
    pub fn frame_size(quality: usize, (width, height): (u32, u32)) -> (u32, u32) {
        let scale = match quality {
            0 => 1.0,
            1 => 0.5,
            _ => 0.25,
        };
        let side = |px: u32| ((f64::from(px) * scale).round() as u32).max(2) & !1;
        (side(width), side(height))
    }

    /// Whether the playhead moved within [`SCRUB_GAP`] of its last move and
    /// is somewhere new: a scrub, not a step.
    fn scrubbing(&self, studio: &Studio) -> bool {
        self.moved
            .is_some_and(|(at, when)| at != studio.preview_time() && when.elapsed() < SCRUB_GAP)
    }

    /// Asks the engine for the frame at the playhead - or under the pointer,
    /// while the preview axis has it - one at a time.
    ///
    /// While the playhead keeps moving - a drag, a throw, a held key, the
    /// pointer along the preview axis - a frame is a scrub's: the nearest
    /// picture at hand where the exact one would keep the hand waiting,
    /// and the exact one on [`Lane::Refine`] once it rests. A single move
    /// is asked for exactly, so one step back never flashes another frame.
    fn request(&mut self, studio: &mut Studio, lane: Lane) {
        if studio.on_start || studio.session.is_none() {
            return;
        }
        self.follow_timeline(&studio.project().active_timeline_id);
        let refine = lane == Lane::Refine;
        // A refine out does not hold up a scrub - the frame it walks to may
        // be most of a second away - but an exact request waits for it, as
        // it waits for any other.
        if self.busy || (self.refining && !refine && !self.scrubbing(studio)) {
            self.wanted = true;
            return;
        }
        let time = studio.preview_time();
        let moving = studio.playing || studio.source.as_ref().is_some_and(|source| source.playing);
        if moving || studio.source.is_some() || self.parked.is_some_and(|(head, _)| head != time) {
            self.parked = None;
        }
        let nearest = !refine && !moving && self.parked.is_none() && self.scrubbing(studio);
        if self.moved.is_none_or(|(at, _)| at != time) {
            self.moved = Some((time, std::time::Instant::now()));
        }
        if !refine {
            self.rest.stop();
        }
        let (width, height) =
            Self::frame_size(self.quality_of(studio.project()), studio.output_size());
        let Some((clips, settings, titles_ready)) = studio.preview_clips() else {
            return;
        };
        let quality = self.quality_of(studio.project());
        let fps = studio.project().active().video.rate();
        let warm_proxy = !moving && studio.source.is_none() && studio.prefs.proxies_enabled() && quality > 0;
        let spec = FrameSpec {
            time: if studio.playing && studio.source.is_none() {
                playback_instant(f64::from(time), fps)
            } else {
                self.still_time(time)
            },
            width,
            height,
            moving,
            // At Half and Quarter, play and scrub with proxies when enabled.
            // A single step, the frame after a scrub, and Full use the originals.
            proxy: studio.prefs.proxies_enabled() && quality > 0 && (moving || nearest),
            color_space: studio.project().active().video.color_space,
            canvas: studio.project().active().video.canvas,
            nearest,
        };
        if !studio.playing {
            self.cadence.report(studio.project().active().video.rate());
        }
        let monitor = studio.host.monitor.clone();
        if refine {
            self.refining = true;
        } else {
            self.busy = true;
            self.wanted = false;
            self.asked = (studio.playing && studio.source.is_none()).then(Instant::now);
        }
        let revision = studio.edit_revision();
        let mut first = None;
        // Paused compositions use concat_export::quantise (nearest), unlike transport ticks.
        self.trace.pending[lane as usize] =
            (!moving
                && studio.source.is_none()
                && studio.hover.is_none()
                && studio.echo.is_none()
                && titles_ready)
                .then(|| ((spec.time * fps).round().max(0.0) as i64, revision));
        if preview_trace() {
            if !refine
                && let Some(asked) = self.asked
                && let Some(start) = self.trace.start.take()
            {
                let frame = (spec.time * fps + 1e-6).floor() as i64;
                log::info!(
                    "preview first request: frame={frame} from_start_us={} revision={revision}",
                    asked.duration_since(start).as_micros(),
                );
                first = Some((frame, start, asked));
            }
        }
        spawn_frame(
            move || {
                // On the window's device the frame stays a texture; without
                // one it comes back as pixels and is uploaded here.
                let began = Instant::now();
                let frame = if monitor.has_gpu() {
                    monitor
                        .frame_sources(Arc::clone(&clips), &settings, spec)
                        .map(Picture::Sources)
                } else {
                    monitor
                        .frame_pixels_with_reads(Arc::clone(&clips), &settings, spec)
                        .map(|(bytes, exact, reads)| {
                            Picture::Pixels(bytes, width, height, exact, reads)
                        })
                };
                let worker = began.elapsed();
                // Decode-ahead for whatever comes next, on a worker of its
                // own, so the frame goes to the window without waiting for
                // it and the next frame can start meanwhile. Playing, the
                // full window ahead: the scheduler adds only the frames it
                // has not queued yet, so asking for all of them each frame
                // costs nothing and keeps a slow decode from catching up
                // with the playhead. Not for a scrub: the frames after one
                // it is passing through are walks from a keyframe, each one
                // the cost the scrub went to the nearest picture to avoid,
                // and in the way of the next.
                // A late original is already behind the playhead by more
                // than the lookahead. Opening readers for those discarded
                // frames (including the next cut) only increases pressure.
                let stale = spec.moving
                    && worker.as_secs_f64() * fps > f64::from(concat_media::prefetch::AHEAD);
                if !spec.nearest && !stale {
                    let monitor = monitor.clone();
                    let settings = settings.clone();
                    let ahead = if spec.moving {
                        concat_media::prefetch::AHEAD
                    } else {
                        2
                    };
                    // A paused display still uses the exact original. Warm
                    // the proxy at the current frame too, since prefetch
                    // starts one frame after its argument.
                    let mut next = spec;
                    if warm_proxy && fps > 0.0 {
                        next.time = playback_instant(spec.time, fps) - 1.0 / fps;
                        next.proxy = true;
                    }
                    spawn_detached(move || monitor.prefetch(clips, &settings, next, ahead));
                }
                (frame, worker)
            },
            move |studio, app, _, (result, worker)| {
                // The title painter requests a second frame for the same revision.
                // Only acknowledge the frame that included the completed text layers.
                let acknowledge = lane == Lane::Main && titles_ready && result.is_ok();
                if let Some((frame, start, asked)) = first {
                    log::info!(
                        "preview first result: frame={frame} decoded={} active={} from_start_us={} revision={revision}",
                        result.is_ok(), studio.monitor.asked == Some(asked), start.elapsed().as_micros(),
                    );
                }
                studio.handle(Msg::Monitor(MonitorMsg::Frame(result, spec, lane, worker)));
                if acknowledge {
                    studio.publish_edit_frame(revision, app);
                }
            },
        );
    }
}

/// The name of the project's file a frame's error is about, when that file
/// is no longer on disk. Matched on the paths the project holds rather than
/// on the decoder's wording, so it holds whatever words the chain is in;
/// the check on disk keeps a file that is there but would not decode from
/// being called missing.
fn missing_source(error: &str, media: &[MediaItem]) -> Option<String> {
    media
        .iter()
        .filter(|item| !item.path.is_empty() && error.contains(item.path.as_str()))
        .find(|item| !std::path::Path::new(&item.path).exists())
        .map(|item| {
            std::path::Path::new(&item.path).file_name().map_or_else(
                || item.name.clone(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blend_warning_is_not_repeated_for_every_frame() {
        let mut pane = MonitorPane::default();
        let rejected = "plug.photocopy: invalid shader module".to_owned();
        assert_eq!(
            pane.changed_blend_warning(Some(rejected.clone())),
            Some(rejected.clone())
        );
        assert_eq!(pane.changed_blend_warning(Some(rejected.clone())), None);
        assert_eq!(pane.changed_blend_warning(None), None);
        assert_eq!(
            pane.changed_blend_warning(Some(rejected.clone())),
            Some(rejected)
        );
        assert_eq!(
            pane.changed_blend_warning(Some("plug.other: invalid shader module".to_owned())),
            Some("plug.other: invalid shader module".to_owned())
        );
    }

    fn media(path: &str) -> MediaItem {
        MediaItem {
            path: path.to_owned(),
            name: "shown name".to_owned(),
            ..MediaItem::default()
        }
    }

    /// A gone file is named, not pathed; one on disk that failed some other
    /// way is not called missing, and an error about no project file is left
    /// as it is.
    #[test]
    fn a_missing_source_is_named_by_its_file() {
        let gone = std::env::temp_dir().join("concat-test-gone/clip-1.mp4");
        let gone = gone.to_string_lossy().into_owned();
        let error = format!(
            "no layer decoded for the paused preview: {gone}: open failed for {gone}: No such file or directory"
        );
        let here = std::env::temp_dir().to_string_lossy().into_owned();
        assert_eq!(
            missing_source(&error, &[media(&here), media(&gone)]),
            Some("clip-1.mp4".to_owned())
        );
        let broken = format!("decode failed for {here}: bad data");
        assert_eq!(missing_source(&broken, &[media(&here)]), None);
        assert_eq!(
            missing_source("preview texture: lost", &[media(&gone)]),
            None
        );
    }

    #[test]
    fn a_frame_is_even_sided_and_never_vanishes() {
        assert_eq!(MonitorPane::frame_size(0, (1920, 1080)), (1920, 1080));
        assert_eq!(MonitorPane::frame_size(1, (1920, 1080)), (960, 540));
        assert_eq!(MonitorPane::frame_size(2, (1920, 1080)), (480, 270));
        // An odd output at half is rounded to even, as the encoder and the
        // chroma planes need.
        assert_eq!(MonitorPane::frame_size(1, (1001, 1001)), (500, 500));
        // Nothing gets smaller than two pixels a side, whatever the tier.
        assert_eq!(MonitorPane::frame_size(2, (1, 1)), (2, 2));
        assert_eq!(MonitorPane::frame_size(2, (0, 0)), (2, 2));
        // A tier past the picker's three is the smallest one.
        assert_eq!(MonitorPane::frame_size(9, (400, 400)), (100, 100));
    }

    #[test]
    fn only_a_settled_exact_zero_of_this_revision_can_start_at_one() {
        let mut pane = MonitorPane::default();
        pane.trace.still = Some((0, 7, true));
        assert!(!pane.displayed_zero(7));
        pane.still_rendered();
        assert!(pane.displayed_zero(7));
        assert!(!pane.displayed_zero(8));
        pane.inexact = true;
        assert!(!pane.displayed_zero(7));
        pane.inexact = false;
        pane.busy = true;
        assert!(!pane.displayed_zero(7));
        pane.busy = false;
        pane.refining = true;
        assert!(!pane.displayed_zero(7));
        pane.refining = false;
        pane.trace.still = Some((0, 7, false));
        assert!(!pane.displayed_zero(7));
        pane.trace.still = Some((2399, 7, true));
        assert!(!pane.displayed_zero(7));
    }

    #[test]
    fn the_first_tick_never_leads_audio_or_loses_a_short_startup_gap() {
        let mut pane = MonitorPane::default();
        pane.trace.still = Some((0, 7, true));
        pane.still_rendered();
        assert!(pane.displayed_zero(7));
        assert_eq!(pane.first_after_zero(0), None);
        assert_eq!(pane.first_after_zero(1), Some(1));
        assert_eq!(pane.first_after_zero(2), Some(1));
        assert_eq!(pane.playback_sample(), None);
        assert_eq!(pane.drawn.get(), None);
        assert_eq!(pane.next_frame(1, 3, 1.45), None);
        assert_eq!(pane.next_frame(1, 3, 2.0), Some(2));
        pane.rendered(1);
        assert_eq!(pane.next_frame(1, 3, 1.45), Some(2));
        assert_eq!(pane.first_after_zero(4), Some(1));
        assert_eq!(pane.first_after_zero(5), Some(5));
        assert_eq!(pane.next_frame(1, 6, 1.45), Some(6));
    }

    #[test]
    fn playback_holds_the_undrawn_frame_only_within_the_deadline() {
        let mut pane = MonitorPane::default();
        // A backend with no render notifications must never block the timer.
        assert_eq!(pane.next_frame(10, 11, 1.0), Some(11));
        pane.rendered(9);
        assert_eq!(pane.next_frame(10, 11, 1.0), None);
        assert_eq!(pane.next_frame(10, 11, 2.0), Some(11));
        pane.rendered(10);
        assert_eq!(pane.next_frame(10, 10, 0.1), None);
        assert_eq!(pane.next_frame(10, 12, 1.3), Some(11));
        assert_eq!(pane.next_frame(10, 14, 2.7), Some(11));
        // Large stalls and jumps rejoin the sound clock immediately.
        assert_eq!(pane.next_frame(10, 15, 5.0), Some(15));
        assert_eq!(pane.next_frame(10, 2, 0.3), Some(2));
        pane.playback_stopped(30.0);
        assert_eq!(pane.drawn.get(), None);
        // On replay the renderer is still present, but the opening frame
        // has no predecessor. Don't replace it before its first draw.
        assert_eq!(pane.next_frame(0, 1, 1.0), None);
        assert_eq!(pane.next_frame(0, 1, 2.0), Some(1));
        pane.rendered(0);
        assert_eq!(pane.next_frame(0, 1, 1.0), Some(1));
    }

    #[test]
    fn closing_with_frames_in_flight_does_not_block_the_next_project() {
        let root = tempfile::tempdir().unwrap();
        let dirs = concat_host::AppDirs::under(root.path());
        let mut studio = Studio::new(crate::host::Host::start_in(dirs, None).unwrap());
        studio.monitor.busy = true;
        studio.monitor.wanted = true;
        studio.monitor.refining = true;
        studio.monitor.inexact = true;
        studio.monitor.moved = Some((24.0, Instant::now()));
        studio.monitor.rendered(720);
        studio.monitor.quality.insert("TL1".into(), 2);

        studio.handle(Msg::Monitor(MonitorMsg::Closed));
        studio.handle(Msg::Monitor(MonitorMsg::Opened));
        let pane = &studio.monitor;
        assert!(!pane.busy && !pane.wanted && !pane.refining && !pane.inexact);
        assert!(pane.moved.is_none() && pane.drawn.get().is_none());
        assert!(pane.renderer_seen.get());
        assert_eq!(pane.quality.get("TL1"), Some(&2));
    }

    #[test]
    fn a_scrub_resting_during_an_older_refine_keeps_its_request() {
        let root = tempfile::tempdir().unwrap();
        let dirs = concat_host::AppDirs::under(root.path());
        let mut studio = Studio::new(crate::host::Host::start_in(dirs, None).unwrap());
        studio.monitor.refining = true;
        studio.monitor.inexact = true;
        // The main lane already schedules a new rest when its frame arrives.
        studio.monitor.busy = true;
        studio.handle(Msg::Monitor(MonitorMsg::Refine));
        assert!(!studio.monitor.wanted);
        studio.monitor.busy = false;
        studio.handle(Msg::Monitor(MonitorMsg::Refine));
        assert!(studio.monitor.refining && studio.monitor.wanted && !studio.monitor.busy);
    }

    #[test]
    fn stop_and_timeline_change_do_not_reuse_a_late_full_request() {
        let mut pane = MonitorPane::default();
        pane.follow_timeline("a");
        pane.slow_full = 2;
        pane.asked = Some(Instant::now());
        pane.follow_timeline("a");
        assert!(pane.automatic());
        pane.follow_timeline("b");
        assert!(!pane.automatic());
        assert!(pane.asked.is_none());
        pane.asked = Some(Instant::now());
        pane.playback_stopped(30.0);
        assert!(pane.asked.is_none());
    }

    #[test]
    fn a_paused_frame_stays_before_the_cut_and_never_past_the_tail() {
        let mut pane = MonitorPane::default();
        pane.park(5.99, 40.0, 30.0);
        assert_eq!(pane.still_time(5.99), 179.0 / 30.0);
        assert_eq!(pane.still_time(6.0), 6.0);
        pane.park(40.0, 40.0, 30.0);
        assert_eq!(pane.still_time(40.0), 1199.0 / 30.0);
        pane.park(1.01, 1.01, 30.0);
        assert_eq!(pane.still_time(1.01), 1.0);
        pane.park(0.0, 0.0, 30.0);
        assert_eq!(pane.still_time(0.0), 0.0);
    }

    #[test]
    fn only_consecutive_overruns_lower_full_preview_until_pause() {
        let mut pane = MonitorPane::default();
        let project = Project::default();
        pane.quality.insert(project.active_timeline_id.clone(), 0);
        let ms = std::time::Duration::from_millis;
        for wait in [40, 10, 34] {
            pane.check_budget(ms(wait), 30.0);
            assert_eq!(pane.quality_of(&project), 0);
        }
        pane.check_budget(ms(40), 30.0);
        assert_eq!(pane.quality_of(&project), 1);
        pane.check_budget(ms(2), 30.0);
        assert_eq!(pane.quality_of(&project), 1);
        pane.playback_stopped(30.0);
        assert_eq!(pane.quality_of(&project), 0);
    }

    #[test]
    fn a_late_timer_tick_still_draws_the_current_playback_frame() {
        assert_eq!(playback_instant(1.25, 0.0), 1.25);
        for fps in [30.0, 30_000.0 / 1001.0, 60.0] {
            for frame in [0, 1, 29, 30, 179, 180, 1199] {
                let tick = (f64::from(frame) + 0.75) / fps;
                let time = playback_instant(tick, fps);
                // The compositor rounds to the nearest frame. Its first read
                // and the next prefetched read must stay on the transport grid.
                assert_eq!((time * fps).round() as i32, frame);
                assert_eq!(((time + 1.0 / fps) * fps).round() as i32, frame + 1);
            }
        }
    }

    #[test]
    fn a_cadence_counts_repeats_and_gaps() {
        let ms = std::time::Duration::from_millis;
        let mut cadence = Cadence::default();
        let mut asked = Instant::now();
        for (index, wait) in [(0, 10), (1, 12), (1, 40), (4, 8)] {
            cadence.count(index, 30.0, asked, ms(wait), ms(4), ms(3));
            asked += ms(wait);
        }
        assert_eq!(cadence.shown, 4);
        assert_eq!(cadence.repeated, 1);
        assert_eq!(cadence.skipped, 2, "frames 2 and 3 never came");
        assert_eq!(cadence.worst, ms(40));
        assert_eq!(cadence.over_budget, 1);
        assert_eq!(cadence.elapsed, ms(70));
        assert!((cadence.non_repeated_ready_fps() - 3.0 / 0.070).abs() < 1e-8);
        assert_eq!(cadence.worker, ms(16));
        assert_eq!(cadence.window, ms(12));
        cadence.report(30.0);
        assert_eq!(cadence, Cadence::default(), "a report starts over");
    }

    #[test]
    fn a_running_summary_keeps_the_previous_timeline_index() {
        let ms = Duration::from_millis;
        let mut cadence = Cadence::default();
        let start = Instant::now();
        // A full five seconds at 60 fps, then one missed timeline frame.
        for index in (0..=302).filter(|&index| index != 301) {
            let asked = start + ms(index * 1000 / 60);
            let wait = if index == 299 { 17 } else { 16 };
            cadence.count(index as i64, 60.0, asked, ms(wait), ms(8), ms(3));
        }
        assert_eq!(cadence.shown, 302);
        assert_eq!(cadence.skipped, 1);
        assert_eq!(cadence.over_budget, 1);
        assert_eq!(cadence.elapsed, ms(5049));
    }

    #[test]
    fn quality_is_half_until_chosen_and_kept_per_timeline() {
        let mut pane = MonitorPane::default();
        let mut project = Project {
            active_timeline_id: "a".to_owned(),
            ..Project::default()
        };
        assert_eq!(pane.quality_of(&project), 1);
        pane.quality.insert("a".to_owned(), 2);
        assert_eq!(pane.quality_of(&project), 2);
        project.active_timeline_id = "b".to_owned();
        assert_eq!(pane.quality_of(&project), 1, "another timeline has its own");
    }
}
