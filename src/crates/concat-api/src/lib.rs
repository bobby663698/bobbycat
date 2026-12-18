// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The BobbyCat API: the one dispatcher every way of driving the editor
//! without its window goes through.
//!
//! The command line, a daemon on a socket, an MCP server, a plugin: each is
//! a transport, and a transport is a loop that reads a [`Request`], hands
//! it to [`Api::dispatch`], and writes the [`Response`] back, forwarding
//! the [`Event`]s the API's jobs raise as they come. Nothing about what a
//! request *means* lives in a transport, so two of them cannot disagree,
//! and a method added here reaches all of them. What a line transport puts
//! around the three is the JSON-RPC 2.0 envelope in [`rpc`].
//!
//! The crate decides nothing about the edit either. Edits are
//! `concat_project` [`Command`]s carried as they are; projects, media,
//! templates, titles, cutouts and exports are `concat_host`'s. What this
//! crate owns is the choreography the window performs by hand - probe then
//! add, find masks and paint titles before rendering, save through the
//! session - stated once so a file exported here is the file the window
//! would have written.
//!
//! One [`Api`] holds one session per open project folder. It is not
//! thread-safe by design: a transport that serves several callers owns the
//! one `Api` and serialises through it, the way the window's event loop
//! does. A method that would keep everyone waiting - an export - runs as a
//! job on its own thread instead: [`Api::dispatch`] returns its name at
//! once and the job reports through the [`EventSink`] the API was made
//! with, from that thread, which is why the sink must be `Send + Sync`.

#[cfg(feature = "schema")]
mod contract;
mod job;
pub mod message;
#[cfg(test)]
mod project_close_tests;
pub mod rpc;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use base64::Engine as _;
use concat_effects::Catalogue;
use concat_effects::manifest::Kind;
use concat_export::{ExportClip, ExportRequest};
pub use concat_host::AppDirs;
use concat_host::cutout::{self, AnalyseRequest, Cutouts};
use concat_host::export::{self, Exporter};
use concat_host::export_apart;
use concat_host::preview::{FrameSpec, Monitor};
use concat_host::session::EditorView;
use concat_host::stabilize::{StabilizeRequest, Stabilizers};
use concat_host::templates::{self, SlotFill};
use concat_host::{ProjectInfo, Session, Titles, lock, media, projects};
use concat_project::model::VideoSettings;
use concat_project::{Command, DocumentSettings, Project};

pub use message::{
    API_VERSION, ApiError, Dirs, Done, ErrorCode, Event, ExportSpec, Fill, JobState, JobStatus,
    PackageInfo, ParamInfo, Picture, Reply, Request, Response, Started, VersionInfo, VoiceoverCue, Written,
};

/// The export sheet's middle quality, and what an export gets when the
/// caller says nothing.
const DEFAULT_CRF: u8 = 20;
/// The x264 preset every export uses unless told otherwise.
const DEFAULT_PRESET: &str = "medium";

/// What every build of the API serves, before what is decided by the
/// build or the embedder is added; see [`VersionInfo::capabilities`].
const CAPABILITIES: &[&str] = &["events"];

/// The JSON Schema of [`Request`]: one alternative per method, each the
/// object its params are with `method` naming it, and every type a request
/// carries - an edit [`Command`] and all it holds - under `$defs`. The
/// descriptions are this crate's and `concat_project`'s doc comments, so
/// what a caller is told about a field is what its maintainer wrote next
/// to it. Generated, never written by hand: a method or a command field
/// added to the types is in the schema on the next build.
#[cfg(feature = "schema")]
pub use contract::contract_schema;

/// The JSON Schema of [`Request`] alone; see [`contract_schema`] for the
/// whole contract.
#[cfg(feature = "schema")]
pub fn request_schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(Request)).unwrap_or_default()
}

/// Where a job's events go. Called from the job's thread, so a transport
/// that writes them to a caller locks its writer inside.
pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

/// The largest frame a preview or an export may ask for, a side: 8K, the
/// engine's own ceiling. A caller with the token is trusted to edit, not
/// to ask the machine for seventeen gigabytes of pixels (audit 2026-09-23,
/// #4).
pub const MAX_SIDE: u32 = concat_core::frame::MAX_SIDE;
/// The highest constant rate factor any codec here takes.
const MAX_CRF: u8 = 63;
/// The fastest frame rate an export may ask for.
const MAX_RATE: f64 = 240.0;

/// Who holds a project folder open on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// The window, on screen.
    Window,
    /// The API, for a caller on a socket.
    Api,
}

impl std::fmt::Display for Holder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Holder::Window => "the window",
            Holder::Api => "the API",
        })
    }
}

/// Why a project folder could not be claimed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The other side of this process has it: the window, or the API it
    /// serves.
    Here(Holder),
    /// Another process has it - a second window, `concat --mcp`, the CLI -
    /// as its lock file says.
    Elsewhere(lock::Owner),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Here(holder) => write!(f, "open in {holder}"),
            Refusal::Elsewhere(owner) => {
                let what = if owner.role == "window" {
                    "a BobbyCat window"
                } else {
                    "another BobbyCat process"
                };
                match owner.pid {
                    Some(pid) => write!(f, "open in {what} (process {pid})"),
                    None => write!(f, "open in {what}"),
                }
            }
        }
    }
}

/// One claimed folder: who has it in this process, and the lock that
/// keeps every other process off it.
struct Claim {
    holder: Holder,
    /// `None` where the folder would not take a lock file - one that
    /// cannot be written - which costs the guard, not the open.
    _lock: Option<lock::ProjectLock>,
}

/// The project folders open on this machine and who has each, shared
/// between a window and the API it embeds, so neither opens a folder the
/// other is editing and saves over its work (audit 2026-09-23, #5). Cheap
/// to clone; every clone is the same register.
///
/// Each claimed folder is also locked against every other process
/// ([`lock::ProjectLock`]): a second window, `concat --mcp` working on its
/// own, the CLI. The lock goes with the claim, and with the process if it
/// dies, so a crash leaves a folder the next opener takes over.
#[derive(Clone, Default)]
pub struct OpenProjects(Arc<Mutex<BTreeMap<String, Claim>>>);

impl OpenProjects {
    /// Claims `path` for `holder`. Refused, naming who has it, when the
    /// other side of this process does or another process does; claiming
    /// again what one already holds is fine.
    pub fn claim(&self, path: &str, holder: Holder) -> Result<(), Refusal> {
        let key = key_of(path);
        let mut open = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match open.get(&key) {
            Some(claim) if claim.holder != holder => Err(Refusal::Here(claim.holder)),
            Some(_) => Ok(()),
            None => {
                let role = match holder {
                    Holder::Window => "window",
                    Holder::Api => "api",
                };
                let lock = match lock::ProjectLock::acquire(Path::new(path), role) {
                    Ok(lock) => Some(lock),
                    Err(lock::LockError::Held(owner)) => return Err(Refusal::Elsewhere(owner)),
                    // A folder that will not take the file: a read-only
                    // one, which nobody can save over anyway.
                    Err(lock::LockError::Io(_)) => None,
                };
                open.insert(
                    key,
                    Claim {
                        holder,
                        _lock: lock,
                    },
                );
                Ok(())
            }
        }
    }

    /// Gives `path` back, whoever had it.
    pub fn release(&self, path: &str) {
        let key = key_of(path);
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&key);
    }

    /// Who has `path` open, if anyone.
    pub fn holder(&self, path: &str) -> Option<Holder> {
        let key = key_of(path);
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .map(|claim| claim.holder)
    }
}

// Compute both stamps on the host. A wire round trip through a different
// JSON parser must not invalidate identical floating-point settings.
fn voice_stamp(document: &serde_json::Value) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    document.to_string().hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// Use the same ID mint and undo boundary as a two-layer design. Media probing
/// runs on the API thread, never inside the window dispatcher.
fn translated_tracks(path: &str, cues: Vec<VoiceoverCue>) -> Result<Command, ApiError> {
    use concat_project::commands::DesignClip;
    use concat_project::model::{Clip, ClipKind, MediaKind, TextStyle};
    if cues.is_empty() {
        return Err(ApiError::invalid("no translated lines"));
    }
    let root = Path::new(path).canonicalize().map_err(|_| ApiError::invalid("project not found"))?;
    let mut clips = Vec::new();
    let mut until = 0.0;
    for VoiceoverCue { start, end, text, file } in cues {
        let duration = end - start;
        if !start.is_finite() || !end.is_finite() || start < until || duration < 1.0 / 60.0 || text.trim().is_empty() {
            return Err(ApiError::invalid("translated cues must be ordered, nonempty and non-overlapping"));
        }
        until = end;
        let audio = Path::new(&file).canonicalize().map_err(|_| ApiError::invalid("voice file not found"))?;
        if !audio.starts_with(&root) || !audio.is_file() {
            return Err(ApiError::invalid("voice files must be in the project folder"));
        }
        let item = media::probe(&file).map_err(ApiError::failed)?.to_new_media();
        if item.kind != MediaKind::Audio || item.duration.is_none_or(|d| (d - duration).abs() > 0.001) {
            return Err(ApiError::invalid("audio and translated cue durations differ"));
        }
        clips.push(DesignClip {
            role: None,
            clip: Clip { name: item.name.clone(), kind: ClipKind::Audio, start, duration, ..Clip::default() },
            layer: 0, media: Some(item), background: None,
        });
        clips.push(DesignClip {
            role: None,
            clip: Clip {
                name: text.clone(), kind: ClipKind::Text, start, duration, offset_y: 0.35,
                text: Some(TextStyle { content: text, ..TextStyle::default() }),
                ..Clip::default()
            },
            layer: 1, media: None, background: None,
        });
    }
    Ok(Command::InsertDesignClips { clips, start: 0.0 })
}

// Only move the new titles. Use the same three positions as the caption panel.
fn place_translations(project: &Project, command: &mut Command) {
    use concat_project::model::{ClipKind, KeyProperty};
    let Command::InsertDesignClips { clips, .. } = command else { return };
    let timeline = project.active();
    let mut titles: Vec<_> = timeline.clips.iter().filter(|c| {
        c.kind == ClipKind::Text && timeline.track(&c.track_id).is_some_and(|lane| lane.visible)
    }).collect();
    titles.sort_by(|a, b| a.start.total_cmp(&b.start));
    // translated_tracks checked chronological order and non-overlap.
    let mut first = 0;
    for line in clips.iter_mut().map(|layer| &mut layer.clip).filter(|c| c.kind == ClipKind::Text) {
        while first < titles.len() && titles[first].start + titles[first].duration <= line.start {
            first += 1;
        }
        let mut positions = [(-0.35, f64::INFINITY), (0.0, f64::INFINITY), (0.35, f64::INFINITY)];
        for title in titles[first..].iter().take_while(|c| c.start < line.start + line.duration) {
            if title.start + title.duration <= line.start {
                continue;
            }
            let at = ((line.start - title.start) / title.duration).clamp(0.0, 1.0);
            let y = title.value_at(KeyProperty::OffsetY, at);
            for (slot, distance) in &mut positions {
                *distance = (*distance).min((*slot - y).abs());
            }
        }
        // max_by keeps the last equal entry, preserving bottom alignment when free.
        line.offset_y = positions.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0;
    }
}

/// Operations that must run on the thread owning the open editor.
/// Rendering and media probing stay on the API thread.
pub enum SessionOp {
    /// Current state, including unsaved changes and undo availability.
    View,
    /// The document a save would write.
    Document,
    /// Apply one undoable command.
    Apply(Box<Command>),
    /// A cut plan is checked on the window thread, immediately before the edit.
    Autoedit(serde_json::Value, Vec<String>),
    /// Keep the time taken synthesising audio outside the window. Recheck the source.
    Voiceover(String, Box<Command>),
    /// Change the active timeline's video settings.
    SetVideo(VideoSettings),
    /// Step back through this session's history.
    Undo,
    /// Step forward through this session's history.
    Redo,
    /// Explicit save, after checking the API's write roots.
    Save(Option<String>),
}

impl SessionOp {
    /// Execute against the owner's existing editor. Never opens a second session.
    pub fn execute(self, session: &mut Session) -> Result<Reply, ApiError> {
        let view = match self {
            Self::View => session.view(),
            Self::Document => return Ok(Reply::Document(session.document())),
            Self::Apply(command) => session.apply(*command).map_err(refused)?,
            Self::Autoedit(recipe, ids) => {
                let command = concat_autoedit::highlights::apply(session.project(), recipe, ids)
                    .map_err(ApiError::invalid)?;
                session.apply(command).map_err(refused)?
            }
            Self::Voiceover(expected, mut command) => {
                if voice_stamp(&session.document()) != expected {
                    return Err(ApiError::invalid("project changed during voice synthesis"));
                }
                place_translations(session.project(), &mut command);
                session.apply(*command).map_err(refused)?
            }
            Self::SetVideo(video) => session.set_video(video).map_err(refused)?,
            Self::Undo => session.undo(),
            Self::Redo => session.redo(),
            Self::Save(name) => {
                session.save(name.as_deref()).map_err(ApiError::failed)?;
                return Ok(Reply::Done(Done {}));
            }
        };
        Ok(Reply::View(Box::new(view)))
    }
}

type WindowHandler = dyn Fn(&str, SessionOp) -> Result<Reply, ApiError> + Send;

/// The API borrows its own project. A live window lends an immutable snapshot
/// for the duration of a preview or export, without copying the editor's history.
struct RenderSource<'a> {
    project: Cow<'a, Project>,
    path: String,
    settings: DocumentSettings,
}

/// The dispatcher: the open sessions and the services behind them.
pub struct Api {
    dirs: AppDirs,
    /// Open projects by canonical folder path.
    sessions: BTreeMap<String, Session>,
    window: Option<Box<WindowHandler>>,
    /// Where this API may write: a created project, an instantiated
    /// template, an export or a preview file lands under one of these.
    /// Empty means anywhere, for the process's own owner at a terminal.
    roots: Vec<PathBuf>,
    /// Which project folders are open on this machine, across this API
    /// and a window it is embedded in.
    open: OpenProjects,
    titles: Titles,
    cutouts: Arc<Cutouts>,
    stabilizers: Arc<Stabilizers>,
    monitor: Monitor,
    exporter: Exporter,
    export_program: Option<PathBuf>,
    events: EventSink,
    jobs: Jobs,
    /// Every job's last known state and each running one's stop flag, fed
    /// by the events on their way to `events`.
    book: Arc<job::Book>,
    /// [`VersionInfo::capabilities`], in the order they were added.
    capabilities: Vec<String>,
}

/// A way to stop the jobs of one [`Api`] from any thread, without waiting
/// for its thread to be free: what a server that is shutting down calls
/// before it waits for that thread. Cheap to clone.
#[derive(Clone)]
pub struct Stopper {
    book: Arc<job::Book>,
    cutouts: Arc<Cutouts>,
}

impl Stopper {
    /// Asks every job this API started to stop at its next frame - its
    /// own and no other, even where the export slot is shared with a
    /// window. Each then ends with [`ErrorCode::Cancelled`]. How many
    /// were running.
    pub fn cancel_all(&self) -> usize {
        let running = self.book.cancel_all();
        if running > 0 {
            // A job still finding masks is in the analysis, not the
            // render; the analysis is this API's own.
            self.cutouts.cancel();
        }
        running
    }
}

/// Loads the same package folder as the window, once per headless process.
/// An absent directory freezes an empty blend snapshot until the next process.
fn install_packages(dirs: &AppDirs, monitor: &Monitor) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    let directory = dirs.config.join("effects");
    INSTALLED.call_once(|| {
        let mut validate = monitor.blend_validator();
        for error in Catalogue::install_with(&directory, &mut |package| {
            if let Some(pass) = package.blend_pass() {
                validate(&pass)
            } else {
                Ok(())
            }
        }) {
            log::warn!("effects: an external package was not loaded: {error}");
        }
    });
}

impl Api {
    /// An API over this machine's app directories, reporting its jobs
    /// through `events`.
    pub fn new(events: EventSink) -> Result<Api, String> {
        let mut api = Api::with_dirs(AppDirs::locate()?, events);
        // A worker locates these same directories. An embedder's custom
        // directories are private to with_dirs and cannot be reconstructed.
        if cfg!(windows) {
            api.export_program = export_apart::program().map(Path::to_path_buf);
        }
        Ok(api)
    }

    /// An API over the given directories: a test's scratch, or an embedder
    /// with a home of its own.
    pub fn with_dirs(dirs: AppDirs, events: EventSink) -> Api {
        let monitor = Monitor::new();
        install_packages(&dirs, &monitor);
        let book = Arc::new(job::Book::default());
        let events: EventSink = {
            let book = Arc::clone(&book);
            Arc::new(move |event: Event| {
                book.record(&event);
                events(event);
            })
        };
        Api {
            book,
            titles: Titles::new(&dirs),
            cutouts: Arc::new(Cutouts::new(&dirs.data)),
            stabilizers: Arc::new(Stabilizers::new()),
            monitor,
            exporter: Exporter::new(),
            export_program: None,
            sessions: BTreeMap::new(),
            window: None,
            roots: Vec::new(),
            open: OpenProjects::default(),
            events,
            jobs: Jobs::default(),
            dirs,
            capabilities: CAPABILITIES.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// The directories this API works under.
    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    /// Adds a name to [`VersionInfo::capabilities`]: what the transport
    /// or embedder around this API serves that the API cannot know of
    /// itself, such as the sockets it is listening on. A name already
    /// there is not repeated.
    pub fn add_capability(&mut self, name: &str) {
        if !self.capabilities.iter().any(|known| known == name) {
            self.capabilities.push(name.to_owned());
        }
    }

    /// What stops this API's jobs from another thread; see [`Stopper`].
    pub fn stopper(&self) -> Stopper {
        Stopper {
            book: Arc::clone(&self.book),
            cutouts: Arc::clone(&self.cutouts),
        }
    }

    /// [`Request::ExportStatus`].
    pub fn job_status(&mut self, job: &str) -> Result<JobStatus, ApiError> {
        self.jobs.reap(&self.book);
        self.book.status(job).ok_or_else(|| {
            ApiError::new(
                ErrorCode::NotFound,
                format!("no job {job}: it never ran, or ended long ago"),
            )
        })
    }

    /// The export slot, for an embedder that shares it with a window.
    pub fn exporter(&self) -> Exporter {
        self.exporter.clone()
    }

    /// Takes an embedder's export slot in place of its own, so "one export
    /// at a time" holds across a window and this API together.
    pub fn share_exporter(&mut self, exporter: Exporter) {
        self.exporter = exporter;
    }

    /// Takes an embedder's register of open projects in place of its own,
    /// so a folder the window has open is refused here, and the other way
    /// round.
    pub fn share_open_projects(&mut self, open: OpenProjects) {
        self.open = open;
        self.window = None;
        self.capabilities.retain(|name| name != "window.live");
    }

    /// Share the embedded window's project register and route its claims to
    /// their owner. No lock on the register is held across the callback.
    pub fn share_window(
        &mut self,
        open: OpenProjects,
        handler: impl Fn(&str, SessionOp) -> Result<Reply, ApiError> + Send + 'static,
    ) {
        self.open = open;
        self.window = Some(Box::new(handler));
        self.add_capability("window.live");
    }

    fn window_for(&self, path: &str) -> Option<&WindowHandler> {
        let handler = self.window.as_deref()?;
        (self.open.holder(path) == Some(Holder::Window)).then_some(handler)
    }

    fn operate(&mut self, path: &str, operation: SessionOp) -> Result<Reply, ApiError> {
        if let Some(send) = self.window_for(path) {
            return send(path, operation);
        }
        operation.execute(self.session_mut(path)?)
    }

    fn view_result(reply: Reply) -> Result<EditorView, ApiError> {
        match reply {
            Reply::View(view) => Ok(*view),
            _ => Err(ApiError::failed("expected the current editor view")),
        }
    }

    /// Confines every write to `roots`: from here on a created project, an
    /// instantiated template, an export and a preview file must land under
    /// one of them, and any other path is `refused`. Reads - a probe, a
    /// project opened by path - are not confined. An empty list confines
    /// nothing, which is right for the process's own owner at a terminal
    /// and wrong for a socket.
    pub fn restrict_writes_to(&mut self, roots: Vec<PathBuf>) {
        self.roots = roots
            .into_iter()
            .map(|root| root.canonicalize().unwrap_or(root))
            .collect();
    }

    /// The roots writes are confined to; empty when they are not.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// `path` as somewhere this API may write, or why not.
    fn writable(&self, path: &str) -> Result<(), ApiError> {
        if self.roots.is_empty() {
            return Ok(());
        }
        let outside = || {
            let roots = self
                .roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            ApiError::new(
                ErrorCode::Refused,
                format!("{path} is outside where this API writes ({roots})"),
            )
        };
        let given = Path::new(path);
        // A `..` past the part of the path that exists cannot be resolved
        // and would walk out of a root on paper while staying under it in
        // this check; there is no reason a caller needs one.
        if given
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(outside());
        }
        let target = resolved(given);
        if self.roots.iter().any(|root| target.starts_with(root)) {
            Ok(())
        } else {
            Err(outside())
        }
    }

    /// How many jobs are still running.
    pub fn running(&mut self) -> usize {
        self.jobs.reap(&self.book);
        self.jobs.threads.len()
    }

    /// Waits for every running job to end. A transport calls this before
    /// it exits, so an export begun on its last line still finishes.
    pub fn finish(&mut self) {
        self.jobs.finish();
    }

    /// Runs one request. The response is what the request is worth; a job
    /// it begins reports through the sink from then on.
    pub fn dispatch(&mut self, request: Request) -> Response {
        self.jobs.reap(&self.book);
        self.run(request).into()
    }

    fn run(&mut self, request: Request) -> Result<Reply, ApiError> {
        let view = |view: EditorView| Ok(Reply::View(Box::new(view)));
        match request {
            Request::Version => Ok(Reply::Version(self.version())),
            Request::RuntimeClearCards => {
                concat_host::cards::clear_generated(&self.dirs().runtime_folder("cards"))
                    .map_err(|err| ApiError::new(ErrorCode::Failed, err.to_string()))?;
                Ok(Reply::Done(Done {}))
            }
            Request::ProjectCreate {
                location,
                name,
                video,
            } => view(self.create(&location, &name, video.unwrap_or_default())?),
            Request::ProjectOpen { path } => view(self.open(&path)?),
            Request::ProjectClose { path, save } => {
                self.close(&path, save)?;
                Ok(Reply::Done(Done {}))
            }
            Request::ProjectList => Ok(Reply::Projects(self.recents())),
            Request::ProjectGet { path } => self.operate(&path, SessionOp::View),
            Request::ProjectDocument { path } => self.operate(&path, SessionOp::Document),
            Request::ProjectSave { path, name } => {
                self.save(&path, name.as_deref())?;
                Ok(Reply::Done(Done {}))
            }
            Request::ProjectSetVideo { path, video } => {
                self.operate(&path, SessionOp::SetVideo(video))
            }
            Request::EditApply { path, command } => self.operate(&path, SessionOp::Apply(command)),
            Request::AutoeditApply { path, recipe, candidate_ids } => {
                self.operate(&path, SessionOp::Autoedit(recipe, candidate_ids))
            }
            Request::VoiceoverSource { path } => {
                self.writable(&path)?;
                let Reply::Document(document) = self.operate(&path, SessionOp::Document)? else {
                    return Err(ApiError::failed("the current project has no document"));
                };
                Ok(Reply::Document(serde_json::json!({
                    "expected": voice_stamp(&document), "document": document
                })))
            }
            Request::VoiceoverApply { path, expected, cues } => {
                self.writable(&path)?;
                let command = translated_tracks(&path, cues)?;
                self.operate(&path, SessionOp::Voiceover(expected, Box::new(command)))
            }
            Request::EditUndo { path } => self.operate(&path, SessionOp::Undo),
            Request::EditRedo { path } => self.operate(&path, SessionOp::Redo),
            Request::MediaProbe { path } => {
                Ok(Reply::Media(media::probe(&path).map_err(ApiError::failed)?))
            }
            Request::MediaImport { path, file } => view(self.import(&path, &file)?),
            Request::CatalogueList { kind } => Ok(Reply::Packages(catalogue(kind.as_deref())?)),
            Request::TemplateList => Ok(Reply::Templates(templates::list(&self.dirs.config))),
            Request::TemplateInstantiate {
                template,
                location,
                name,
                fills,
            } => view(self.instantiate(&template, &location, &name, fills)?),
            Request::TemplateSave { path, name } => {
                Ok(Reply::Template(self.save_template(&path, &name)?))
            }
            Request::ExportRun { path, spec } => Ok(Reply::Started(self.export(&path, &spec)?)),
            Request::ExportCancel { job } => {
                self.cancel(&job)?;
                Ok(Reply::Done(Done {}))
            }
            Request::ExportStatus { job } => Ok(Reply::Job(self.job_status(&job)?)),
            Request::PreviewFrame {
                path,
                time,
                output,
                width,
                height,
            } => {
                let size = width.zip(height);
                match output {
                    Some(output) => Ok(Reply::Written(self.frame(&path, time, &output, size)?)),
                    None => Ok(Reply::Picture(self.picture(&path, time, size)?)),
                }
            }
        }
    }

    /// [`Request::Version`].
    pub fn version(&self) -> VersionInfo {
        VersionInfo {
            api_version: API_VERSION.to_owned(),
            concat: env!("CARGO_PKG_VERSION").to_owned(),
            dirs: Dirs::from(&self.dirs),
            capabilities: {
                let mut capabilities = self.capabilities.clone();
                if self.monitor.has_gpu() {
                    capabilities.push("gpu".to_owned());
                }
                capabilities
            },
        }
    }

    /// [`Request::ProjectCreate`]: the folder, its manifest, and a session
    /// on it, remembered in recents like a project the window made.
    pub fn create(
        &mut self,
        location: &str,
        name: &str,
        video: VideoSettings,
    ) -> Result<EditorView, ApiError> {
        self.writable(location)?;
        let info = projects::create(
            location,
            name,
            video.width,
            video.height,
            video.rate_num,
            video.rate_den,
            video.canvas,
        )
        .map_err(ApiError::failed)?;
        self.adopt(info)
    }

    /// [`Request::ProjectOpen`].
    pub fn open(&mut self, path: &str) -> Result<EditorView, ApiError> {
        if let Some(send) = self.window_for(path) {
            return Self::view_result(send(path, SessionOp::View)?);
        }
        let key = key_of(path);
        if let Some(session) = self.sessions.get(&key) {
            return Ok(session.view());
        }
        let info = projects::open(path).map_err(ApiError::failed)?;
        self.adopt(info)
    }

    /// Opens a session on a project the host just described and puts it at
    /// the front of the recents list.
    fn adopt(&mut self, info: ProjectInfo) -> Result<EditorView, ApiError> {
        if let Err(refusal) = self.open.claim(&info.path, Holder::Api) {
            // A window holding it is the case an agent meets: say how to
            // go through that window instead of around it.
            let how = match &refusal {
                Refusal::Elsewhere(owner) if owner.role == "window" => {
                    ". To work on it from an agent, turn on Settings > Automation in that window and run the agent with `concat --mcp window`."
                }
                Refusal::Elsewhere(_) => ". Close it there first",
                Refusal::Here(_) => "",
            };
            return Err(ApiError::new(
                ErrorCode::Refused,
                format!("{} is {refusal}{how}", info.path),
            ));
        }
        let session = match Session::open_info(&info) {
            Ok(session) => session,
            Err(error) => {
                self.open.release(&info.path);
                return Err(ApiError::failed(error));
            }
        };
        // Recents are a convenience for the launch screen; a machine whose
        // config folder cannot be written still edits.
        let _ = projects::remember(&self.dirs.config, &info);
        let view = session.view();
        self.sessions.insert(key_of(&info.path), session);
        Ok(view)
    }

    /// [`Request::ProjectClose`].
    pub fn close(&mut self, path: &str, save: bool) -> Result<(), ApiError> {
        // A client may release its interest, never the window's project lock.
        let live = self.window_for(path).is_some();
        if save {
            self.save(path, None)?;
        }
        if live {
            return Ok(());
        }
        let closed = self
            .sessions
            .remove(&key_of(path))
            .map(drop)
            .ok_or_else(|| not_open(path));
        if closed.is_ok() {
            self.open.release(path);
        }
        closed
    }

    /// [`Request::ProjectList`].
    pub fn recents(&self) -> Vec<ProjectInfo> {
        projects::list(&self.dirs.config)
    }

    /// [`Request::ProjectSave`]. The document lands in the project's own
    /// folder, so a save is confined the way a create is, and
    /// [`Api::close`] with `save` set - which comes through here - is
    /// confined with it. Opening confines nothing: reads stay open by
    /// path, only writes are held to the roots.
    pub fn save(&mut self, path: &str, name: Option<&str>) -> Result<(), ApiError> {
        self.writable(path)?;
        self.operate(path, SessionOp::Save(name.map(str::to_owned)))?;
        Ok(())
    }

    /// [`Request::EditApply`].
    pub fn apply(&mut self, path: &str, command: Command) -> Result<EditorView, ApiError> {
        Self::view_result(self.operate(path, SessionOp::Apply(Box::new(command)))?)
    }

    /// [`Request::MediaImport`]: the probe and the add, as one.
    pub fn import(&mut self, path: &str, file: &str) -> Result<EditorView, ApiError> {
        let item = media::probe(file).map_err(ApiError::failed)?.to_new_media();
        self.apply(path, Command::AddMedia { item })
    }

    /// [`Request::TemplateInstantiate`].
    pub fn instantiate(
        &mut self,
        template: &str,
        location: &str,
        name: &str,
        fills: Vec<Fill>,
    ) -> Result<EditorView, ApiError> {
        self.writable(location)?;
        // Every file is probed before anything is made, so a bad path
        // refuses the whole request rather than leaving a folder behind.
        let fills = fills
            .into_iter()
            .map(|fill| {
                Ok(SlotFill {
                    media_id: fill.media_id,
                    item: media::probe(&fill.file)
                        .map_err(ApiError::failed)?
                        .to_new_media(),
                })
            })
            .collect::<Result<Vec<SlotFill>, ApiError>>()?;
        let info =
            templates::instantiate(template, location, name, fills).map_err(ApiError::failed)?;
        self.adopt(info)
    }

    /// [`Request::TemplateSave`].
    pub fn save_template(
        &mut self,
        path: &str,
        name: &str,
    ) -> Result<concat_host::templates::TemplateInfo, ApiError> {
        let session = self.session(path)?;
        templates::save(
            &self.dirs.config,
            &session.document(),
            &session.settings(),
            session.path(),
            name,
        )
        .map_err(ApiError::failed)
    }

    /// [`Request::ExportRun`]: what the window's Export sheet does, in its
    /// order, on a thread of its own. Masks first, because the frame loop
    /// reads whatever is in the project's cache and draws the picture as
    /// shot where there is none; then the render, with the titles already
    /// painted here and rejoining the clip list as stills.
    pub fn export(&mut self, path: &str, spec: &ExportSpec) -> Result<Started, ApiError> {
        self.writable(&spec.output)?;
        let source = self.render_source(path)?;
        let project = &*source.project;
        if project.active().clips.is_empty() {
            return Err(ApiError::new(
                ErrorCode::Refused,
                "There is nothing on the timeline to export",
            ));
        }
        let settings = source.settings;
        let (width, height) = checked_size(
            spec.width.unwrap_or(settings.width),
            spec.height.unwrap_or(settings.height),
        )?;
        if let Some(crf) = spec.crf
            && crf > MAX_CRF
        {
            return Err(ApiError::invalid(format!("crf {crf} is over {MAX_CRF}")));
        }
        let rate_num = spec.rate_num.unwrap_or(settings.rate_num);
        let rate_den = spec.rate_den.unwrap_or(settings.rate_den);
        checked_rate(rate_num, rate_den)?;
        let hdr = project.active().video.color_space.is_hdr() && spec.hdr.unwrap_or(true);
        let codec = match spec.codec.as_deref() {
            None if hdr => export::VideoCodec::Hevc,
            None => export::VideoCodec::H264,
            Some(name) => export::VideoCodec::parse(name).ok_or_else(|| {
                ApiError::invalid(format!(
                    "unknown codec {name:?}: h264, hevc, av1, prores-4444 or vp9-alpha"
                ))
            })?,
        };
        if hdr && codec == export::VideoCodec::H264 {
            return Err(ApiError::invalid(
                "H.264 does not carry HDR: hevc or av1, or hdr false for SDR".to_owned(),
            ));
        }
        let color_range = match spec.color_range.as_deref() {
            None => export::ColorRange::Limited,
            Some(name) => export::ColorRange::parse(name).ok_or_else(|| {
                ApiError::invalid(format!("unknown colour range {name:?}: limited or full"))
            })?,
        };
        let host_spec = export::ExportSpec {
            output: spec.output.clone(),
            crf: spec.crf.unwrap_or(DEFAULT_CRF),
            preset: spec
                .preset
                .clone()
                .unwrap_or_else(|| DEFAULT_PRESET.to_owned()),
            codec,
            ten_bit: spec.ten_bit.unwrap_or(false),
            rate_mode: export::RateMode::Vbr,
            bitrate_kbps: 0,
            color_range,
            hdr,
        };

        let project_path = source.path;
        let project_dir = PathBuf::from(&project_path);
        let masks: Vec<(String, AnalyseRequest)> = Cutouts::requests(project, &project_dir)
            .into_iter()
            .filter(|(_, request)| Cutouts::outstanding(request) != 0)
            .collect();
        let steadies: Vec<(String, StabilizeRequest)> =
            Stabilizers::requests(project, &project_dir)
                .into_iter()
                .filter(|(_, request)| !Stabilizers::outstanding(request).is_empty())
                .collect();
        let request = if let Some(program) = &self.export_program {
            if program.as_os_str().is_empty() {
                return Err(ApiError::failed("导出进程无法启动，请重试导出。"));
            }
            // Capture the live edit, including unsaved titles and fonts.
            // The worker paints them once, after mask and motion analysis.
            let order = export_apart::Order::new(
                project, project_dir, &host_spec, width, height, rate_num, rate_den,
            );
            ExportTarget::Worker(program.clone(), order)
        } else {
            let titles = self.title_clips(project, width, height);
            let mut request = export::request_for(project, &project_dir, &host_spec, titles);
            request.width = width;
            request.height = height;
            request.rate_num = rate_num;
            request.rate_den = rate_den;
            ExportTarget::Local(request)
        };

        let slot = self
            .exporter
            .begin()
            .map_err(|message| ApiError::new(ErrorCode::Busy, message))?;
        let started = Started {
            job: self.jobs.mint(),
            path: project_path,
            output: spec.output.clone(),
        };
        self.book.start(
            JobStatus::running(&started.job, &started.path, &started.output),
            slot.cancel_handle(),
        );
        let job = ExportJob {
            name: started.job.clone(),
            path: started.path.clone(),
            request,
            masks,
            cutouts: Arc::clone(&self.cutouts),
            steadies,
            stabilizers: Arc::clone(&self.stabilizers),
            events: Arc::clone(&self.events),
        };
        let book = Arc::clone(&self.book);
        let name = started.job.clone();
        let thread = std::thread::Builder::new()
            .name(format!("export {}", started.job))
            .spawn(move || job.run(slot))
            .map_err(|error| {
                book.abandon(&name);
                ApiError::failed(format!("could not start the export: {error}"))
            })?;
        self.jobs.threads.push((started.job.clone(), thread));
        Ok(started)
    }

    /// [`Request::ExportCancel`].
    pub fn cancel(&mut self, job: &str) -> Result<(), ApiError> {
        self.jobs.reap(&self.book);
        if !self.jobs.threads.iter().any(|(name, _)| name == job) {
            return Err(ApiError::new(
                ErrorCode::NotFound,
                format!("no job {job} is running"),
            ));
        }
        // Whichever phase it is in: the analysis ahead of the render, or
        // the render itself.
        self.cutouts.cancel();
        self.stabilizers.cancel();
        self.exporter.cancel();
        Ok(())
    }

    /// The timeline's titles painted for a `width` × `height` frame, as
    /// the stills that stand in for them.
    fn title_clips(&self, project: &Project, width: u32, height: u32) -> Vec<ExportClip> {
        self.titles
            .clips(project, width, height)
            .into_iter()
            .map(|title| title.clip)
            .collect()
    }

    /// [`Request::PreviewFrame`] with an output: the paused monitor's true
    /// frame, to a file.
    pub fn frame(
        &mut self,
        path: &str,
        time: f64,
        output: &str,
        size: Option<(u32, u32)>,
    ) -> Result<Written, ApiError> {
        self.writable(output)?;
        let (width, height, pixels) = self.pixels(path, time, size)?;
        write_png(Path::new(output), width, height, &pixels)?;
        Ok(Written {
            path: output.to_owned(),
            width,
            height,
        })
    }

    /// [`Request::PreviewFrame`] without one: the same frame, inline.
    pub fn picture(
        &mut self,
        path: &str,
        time: f64,
        size: Option<(u32, u32)>,
    ) -> Result<Picture, ApiError> {
        let (width, height, pixels) = self.pixels(path, time, size)?;
        let mut png = Vec::new();
        encode_png(&mut png, width, height, &pixels)
            .map_err(|error| ApiError::failed(format!("could not encode the frame: {error}")))?;
        Ok(Picture {
            width,
            height,
            png: base64::engine::general_purpose::STANDARD.encode(png),
        })
    }

    /// The composited RGBA frame at `time`.
    fn pixels(
        &mut self,
        path: &str,
        time: f64,
        size: Option<(u32, u32)>,
    ) -> Result<(u32, u32, Vec<u8>), ApiError> {
        let source = self.render_source(path)?;
        let project = &*source.project;
        let settings = source.settings;
        let (width, height) = size.unwrap_or((settings.width, settings.height));
        let (width, height) = checked_size(width, height)?;
        let mut clips = concat_export::flatten::flatten_timeline_in(
            project,
            None,
            Some(Path::new(&source.path)),
        );
        clips.extend(self.title_clips(project, width, height));
        let pixels = self
            .monitor
            .frame(
                Arc::new(clips),
                &settings,
                FrameSpec {
                    time,
                    width,
                    height,
                    moving: false,
                    proxy: false,
                    color_space: project.active().video.color_space,
                    canvas: project.active().video.canvas,
                    nearest: false,
                },
            )
            .map_err(ApiError::failed)?;
        Ok((width, height, pixels))
    }

    fn render_source(&self, path: &str) -> Result<RenderSource<'_>, ApiError> {
        if let Some(send) = self.window_for(path) {
            let view = Self::view_result(send(path, SessionOp::View)?)?;
            let video = view.project.active().video;
            return Ok(RenderSource {
                project: Cow::Owned(view.project),
                path: path.to_owned(),
                settings: DocumentSettings {
                    name: view.settings.name,
                    width: video.width,
                    height: video.height,
                    rate_num: video.rate_num,
                    rate_den: video.rate_den,
                    canvas: video.canvas,
                },
            });
        }
        let session = self.session(path)?;
        Ok(RenderSource {
            project: Cow::Borrowed(session.project()),
            path: session.path().to_owned(),
            settings: session.settings(),
        })
    }

    fn session(&self, path: &str) -> Result<&Session, ApiError> {
        self.sessions
            .get(&key_of(path))
            .ok_or_else(|| not_open(path))
    }

    fn session_mut(&mut self, path: &str) -> Result<&mut Session, ApiError> {
        self.sessions
            .get_mut(&key_of(path))
            .ok_or_else(|| not_open(path))
    }
}

/// The jobs the API has begun, by name, with the thread each runs on.
#[derive(Default)]
struct Jobs {
    minted: u64,
    threads: Vec<(String, JoinHandle<()>)>,
}

impl Jobs {
    /// The next name.
    fn mint(&mut self) -> String {
        self.minted += 1;
        format!("j{}", self.minted)
    }

    /// Forgets the threads that have ended. One that ended without its
    /// last event - a panic in the render - is booked as failed.
    fn reap(&mut self, book: &job::Book) {
        self.threads.retain(|(name, thread)| {
            let ended = thread.is_finished();
            if ended {
                book.abandon(name);
            }
            !ended
        });
    }

    /// Waits for the rest.
    fn finish(&mut self) {
        for (_, thread) in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

enum ExportTarget {
    Local(ExportRequest),
    Worker(PathBuf, export_apart::Order),
}

/// An export in flight: everything its thread needs, owned.
struct ExportJob {
    name: String,
    path: String,
    request: ExportTarget,
    masks: Vec<(String, AnalyseRequest)>,
    cutouts: Arc<Cutouts>,
    steadies: Vec<(String, StabilizeRequest)>,
    stabilizers: Arc<Stabilizers>,
    events: EventSink,
}

impl ExportJob {
    /// The whole job, start to end, on the thread it is called from. The
    /// slot is held until this returns, so the next export waits its turn.
    fn run(self, slot: concat_host::jobs::Job) {
        let (width, height) = match &self.request {
            ExportTarget::Local(request) => (request.width, request.height),
            ExportTarget::Worker(_, order) => (order.width, order.height),
        };
        let outcome = self
            .masks(&slot)
            .and_then(|()| self.steadies(&slot))
            .and_then(|()| {
                let report = |progress| {
                    (self.events)(Event::progress(&self.name, &self.path, progress));
                };
                match &self.request {
                    ExportTarget::Local(request) => export::run(request, slot.cancel_flag(), report),
                    // Never fall back to the window's process on a spawn failure.
                    ExportTarget::Worker(program, order) => {
                        if slot.cancelled() {
                            return Err("cancelled".to_owned());
                        }
                        export_apart::run(program, order, slot.cancel_flag(), report)
                            .ok_or_else(|| "导出进程无法启动，请重试导出。".to_owned())?
                            .map_err(|halt| halt.to_string())
                    }
                }
            });
        let event = match outcome {
            Ok(output) => Event::ExportDone {
                job: self.name.clone(),
                path: self.path.clone(),
                output,
                width,
                height,
            },
            Err(message) => Event::ExportFailed {
                job: self.name.clone(),
                path: self.path.clone(),
                error: if slot.cancelled() {
                    ApiError::new(ErrorCode::Cancelled, "The export was cancelled")
                } else {
                    ApiError::failed(message)
                },
            },
        };
        (self.events)(event);
    }

    /// Runs every cutout analysis the timeline still needs, one after the
    /// other, so the render that follows cuts every clip it should.
    fn masks(&self, slot: &concat_host::jobs::Job) -> Result<(), String> {
        for (media_id, request) in &self.masks {
            if slot.cancelled() {
                return Err("cancelled".to_owned());
            }
            self.cutouts.analyse(request, &mut |progress| {
                let (fetching, fraction) = match progress {
                    cutout::Progress::Fetching { received, total } => {
                        (true, received as f32 / total.max(1) as f32)
                    }
                    cutout::Progress::Analysing(fraction) => (false, fraction),
                };
                (self.events)(Event::CutoutProgress {
                    job: self.name.clone(),
                    path: self.path.clone(),
                    media_id: media_id.clone(),
                    fetching,
                    fraction,
                });
            })?;
        }
        Ok(())
    }
}

impl ExportJob {
    /// Measures every stabilized clip's media the timeline still needs,
    /// one after the other, so the render that follows steadies every
    /// clip it should.
    fn steadies(&self, slot: &concat_host::jobs::Job) -> Result<(), String> {
        for (media_id, request) in &self.steadies {
            if slot.cancelled() {
                return Err("cancelled".to_owned());
            }
            self.stabilizers.analyse(request, &mut |fraction| {
                (self.events)(Event::StabilizeProgress {
                    job: self.name.clone(),
                    path: self.path.clone(),
                    media_id: media_id.clone(),
                    fraction,
                });
            })?;
        }
        Ok(())
    }
}

/// [`Request::CatalogueList`]: the built-in packages plus whatever
/// [`Catalogue::install`] added, in id order.
fn catalogue(kind: Option<&str>) -> Result<Vec<PackageInfo>, ApiError> {
    let kind = match kind {
        None => None,
        Some("effect") => Some(Kind::Effect),
        Some("filter") => Some(Kind::Filter),
        Some("audio") => Some(Kind::Audio),
        Some("transition") => Some(Kind::Transition),
        Some("generator") => Some(Kind::Generator),
        Some("blend") => Some(Kind::Blend),
        Some(other) => {
            return Err(ApiError::invalid(format!(
                "{other:?} is not a kind: effect, filter, audio, transition, generator or blend"
            )));
        }
    };
    let mut packages: Vec<PackageInfo> = Catalogue::builtin()
        .packages()
        .filter(|package| kind.is_none_or(|kind| package.kind() == kind))
        .map(|package| {
            let meta = &package.manifest.effect;
            PackageInfo {
                id: meta.id.clone(),
                name: meta.name.clone(),
                kind: format!("{:?}", meta.kind).to_ascii_lowercase(),
                category: meta.category.clone(),
                description: meta.description.clone(),
                intensity: meta.intensity.clone(),
                params: package
                    .manifest
                    .params
                    .iter()
                    .map(|param| ParamInfo {
                        key: param.key.clone(),
                        label: param.label.clone(),
                        kind: format!("{:?}", param.kind).to_ascii_lowercase(),
                        min: param.min,
                        max: param.max,
                        default: param.default,
                        step: param.step,
                        unit: param.unit.clone(),
                        animate: param.animate,
                        values: param.values.clone(),
                        labels: param.labels.clone(),
                    })
                    .collect(),
            }
        })
        .collect();
    packages.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(packages)
}

/// The key a project folder is held under: its canonical path where the
/// folder exists, so `.` and an absolute spelling of it are one session,
/// and the path as given where it does not yet.
impl Drop for Api {
    /// The register is shared with an embedder that outlives this API:
    /// what it held open is given back.
    fn drop(&mut self) {
        for key in self.sessions.keys() {
            self.open.release(key);
        }
    }
}

/// A frame size a caller may ask for, or why not.
fn checked_size(width: u32, height: u32) -> Result<(u32, u32), ApiError> {
    if width == 0 || height == 0 {
        return Err(ApiError::invalid("A frame needs a width and a height"));
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(ApiError::invalid(format!(
            "{width}×{height} is over {MAX_SIDE} a side"
        )));
    }
    Ok((width, height))
}

/// A frame rate a caller may ask for, or why not.
fn checked_rate(num: i64, den: i64) -> Result<(), ApiError> {
    if num <= 0 || den <= 0 {
        return Err(ApiError::invalid(
            "A frame rate needs a positive numerator and denominator",
        ));
    }
    if num as f64 / den as f64 > MAX_RATE {
        return Err(ApiError::invalid(format!(
            "{num}/{den} is over {MAX_RATE} frames a second"
        )));
    }
    Ok(())
}

/// `path` with its symlinks resolved as far as it exists: the deepest
/// ancestor that is there, canonicalised, with the rest appended. A file
/// not written yet still says where it would land.
fn resolved(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = existing.canonicalize() {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn key_of(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|canonical| canonical.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}

fn not_open(path: &str) -> ApiError {
    ApiError::new(
        ErrorCode::NotOpen,
        format!("{path} is not open - open it first"),
    )
}

/// The edit layer's no, as the code that says so.
fn refused(message: String) -> ApiError {
    ApiError::new(ErrorCode::Refused, message)
}

/// Writes RGBA pixels as a PNG, creating the folder above the file.
fn write_png(output: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), ApiError> {
    let could_not = |error: &dyn std::fmt::Display| {
        ApiError::failed(format!("could not write {}: {error}", output.display()))
    };
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            ApiError::failed(format!("could not create {}: {error}", parent.display()))
        })?;
    }
    let file = std::fs::File::create(output).map_err(|error| could_not(&error))?;
    encode_png(std::io::BufWriter::new(file), width, height, pixels)
        .map_err(|error| could_not(&error))
}

/// Encodes RGBA pixels as a PNG into `sink`.
fn encode_png(
    sink: impl std::io::Write,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(sink, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels)?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::commands::NewMedia;
    use concat_project::model::MediaKind;
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn headless_packages_are_loaded_once_from_the_config_effects_folder() {
        // Exercise the real constructor in its own process: this test must
        // not install packages into the other API tests' global catalogue.
        const CHILD: &str = "BOBBYCAT_HEADLESS_PACKAGES_TEST";
        const ROOT: &str = "BOBBYCAT_HEADLESS_PACKAGES_ROOT";
        let Some(mode) = std::env::var_os(CHILD) else {
            let scratch = tempfile::tempdir().unwrap();
            for mode in ["empty-start", "restarted"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "tests::headless_packages_are_loaded_once_from_the_config_effects_folder",
                        "--nocapture",
                    ])
                    .env(CHILD, mode)
                    .env(ROOT, scratch.path())
                    .output()
                    .expect("run the isolated constructor test");
                assert!(
                    output.status.success(),
                    "{mode}: {}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };
        let scratch = PathBuf::from(std::env::var_os(ROOT).expect("the parent's scratch folder"));
        let dirs = AppDirs {
            config: scratch.join("config"),
            data: scratch.join("data"),
        };
        let sink: EventSink = Arc::new(|_| {});
        let put = |directory: &Path, id: &str| {
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(directory.join("effect.toml"), format!("[effect]\nid = \"{id}\"\nname = \"Local effect\"\nkind = \"audio\"\n[ffmpeg]\nchain = \"volume=0.5\"\n")).unwrap();
        };
        if mode == "empty-start" {
            assert!(!dirs.config.join("effects").exists());
            let _empty = Api::with_dirs(dirs.clone(), Arc::clone(&sink));
            put(&dirs.config.join("effects/first"), "test.headless-first");
            put(&dirs.data.join("effects/wrong"), "test.wrong-directory");
            let blend_folder = dirs.config.join("effects/photocopy");
            std::fs::create_dir(&blend_folder).unwrap();
            std::fs::write(
                blend_folder.join("effect.toml"),
                include_str!("../../concat-effects/tests/fixtures/blend-photocopy/effect.toml"),
            )
            .unwrap();
            std::fs::write(
                blend_folder.join("photocopy.wgsl"),
                include_str!("../../concat-effects/tests/fixtures/blend-photocopy/photocopy.wgsl"),
            )
            .unwrap();
            let mut later = Api::with_dirs(dirs, sink);
            let Reply::Packages(packages) = ok(later.dispatch(Request::CatalogueList {
                kind: Some("blend".to_owned()),
            })) else {
                panic!("catalogue.list did not return packages");
            };
            assert!(
                packages.is_empty(),
                "installation after startup waits for restart"
            );
            assert!(Catalogue::builtin().get("test.headless-first").is_none());
            return;
        }
        assert_eq!(mode, "restarted");
        // The previous child installed files; this is the new process that
        // may finally load them through the normal headless constructor.
        let mut first = Api::with_dirs(dirs.clone(), Arc::clone(&sink));
        assert!(Catalogue::builtin().get("test.headless-first").is_some());
        assert!(Catalogue::builtin().get("test.wrong-directory").is_none());
        let Reply::Packages(packages) = ok(first.dispatch(Request::CatalogueList {
            kind: Some("blend".to_owned()),
        })) else {
            panic!("catalogue.list did not return packages");
        };
        assert!(
            packages
                .iter()
                .any(|package| package.id == "plug.photocopy"),
            "the actual external blend must load through the headless constructor"
        );
        put(&dirs.config.join("effects/second"), "test.headless-second");
        let _second = Api::with_dirs(dirs, sink);
        assert!(
            Catalogue::builtin().get("test.headless-second").is_none(),
            "later API sessions must not reinstall packages"
        );
        assert!(Catalogue::builtin().get("test.headless-first").is_some());
    }

    /// An API whose config and data live in a scratch folder that goes
    /// away with the test, and whose events pile up where a test can read
    /// them.
    fn api() -> (Api, tempfile::TempDir, Arc<Mutex<Vec<Event>>>) {
        let scratch = tempfile::tempdir().expect("scratch");
        let dirs = AppDirs {
            config: scratch.path().join("config"),
            data: scratch.path().join("data"),
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let api = Api::with_dirs(
            dirs,
            Arc::new(move |event| sink.lock().expect("events").push(event)),
        );
        (api, scratch, events)
    }

    fn ok(response: Response) -> Reply {
        match response {
            Response::Result(reply) => reply,
            Response::Error(error) => panic!("refused: {error}"),
        }
    }

    fn err(response: Response) -> ApiError {
        match response {
            Response::Result(_) => panic!("worked, unexpectedly"),
            Response::Error(error) => error,
        }
    }

    fn view(reply: Reply) -> EditorView {
        match reply {
            Reply::View(view) => *view,
            _ => panic!("not a view"),
        }
    }

    fn still(path: &str) -> NewMedia {
        NewMedia {
            path: path.to_owned(),
            name: "still.png".to_owned(),
            duration: None,
            kind: MediaKind::Image,
            width: Some(640),
            height: Some(360),
            frame_rate: None,
            frame_rate_fraction: None,
            video_codec: None,
            audio_codec: None,
            has_audio: false,
            audio_tracks: Vec::new(),
            origin: None,
            color_space: Default::default(),
        }
    }

    /// A project named `name` under the scratch folder, open.
    fn project(api: &mut Api, scratch: &tempfile::TempDir, name: &str) -> String {
        let location = scratch.path().to_string_lossy().into_owned();
        ok(api.dispatch(Request::ProjectCreate {
            location: location.clone(),
            name: name.to_owned(),
            video: None,
        }));
        scratch.path().join(name).to_string_lossy().into_owned()
    }

    #[test]
    fn version_names_what_the_build_serves() {
        let (mut api, _scratch, _events) = api();
        let base = api.version();
        assert_eq!(base.api_version, API_VERSION);
        assert_eq!(base.capabilities, vec!["events".to_owned()]);
        assert!(!base.capabilities.iter().any(|name| name == "gpu"));

        api.add_capability("json-rpc");
        api.add_capability("json-rpc");
        api.add_capability("grpc");
        let served = serde_json::to_value(ok(api.dispatch(Request::Version))).expect("JSON");
        assert_eq!(
            served["capabilities"],
            json!(["events", "json-rpc", "grpc"]),
            "each name once, in the order added"
        );
    }

    #[test]
    fn a_request_parses_by_method_and_carries_a_command_verbatim() {
        let request: Request = serde_json::from_value(json!({
            "method": "edit.apply",
            "path": "/p",
            "command": { "op": "addTextClip", "start": 1.5 }
        }))
        .expect("parses");
        assert_eq!(
            request,
            Request::EditApply {
                path: "/p".to_owned(),
                command: Box::new(Command::AddTextClip {
                    above: false,
                    track_id: None,
                    start: 1.5,
                    style: None,
                    duration: None,
                    offset_y: None,
                }),
            }
        );
    }

    #[test]
    fn a_response_is_a_result_or_an_error_object() {
        let worked = serde_json::to_value(Response::Result(Reply::Done(Done {}))).expect("json");
        assert_eq!(worked, json!({ "result": {} }));
        let refused =
            serde_json::to_value(Response::Error(ApiError::new(ErrorCode::Refused, "no")))
                .expect("json");
        assert_eq!(
            refused,
            json!({ "error": { "code": "refused", "message": "no" } })
        );
    }

    #[test]
    fn create_edit_save_and_reopen_round_trip() {
        let (mut api, scratch, _) = api();
        let location = scratch.path().join("projects");
        std::fs::create_dir_all(&location).expect("location");
        let location = location.to_string_lossy().into_owned();

        let created = view(ok(api.dispatch(Request::ProjectCreate {
            location: location.clone(),
            name: "Round trip".to_owned(),
            video: Some(VideoSettings {
                canvas: [0, 0, 0, 255],
                width: 1080,
                height: 1920,
                rate_num: 60,
                rate_den: 1,
                color_space: Default::default(),
            }),
        })));
        assert_eq!(created.settings.width, 1080);
        assert_eq!(created.settings.height, 1920);
        assert_eq!(created.settings.rate_num, 60);
        let path = format!("{location}/Round trip");
        assert!(projects::is_project(Path::new(&path)));

        let added = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddMedia {
                item: still("/nowhere/still.png"),
            }),
        })));
        let media_id = added.created_id.expect("minted");
        let placed = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddClipAtFirstFree {
                media_id,
                start: 2.0,
            }),
        })));
        assert!(placed.can_undo);
        assert_eq!(placed.project.active().clips.len(), 1);

        ok(api.dispatch(Request::ProjectClose {
            path: path.clone(),
            save: true,
        }));
        assert_eq!(
            err(api.dispatch(Request::ProjectGet { path: path.clone() })),
            not_open(&path)
        );

        let reopened = view(ok(api.dispatch(Request::ProjectOpen { path: path.clone() })));
        assert_eq!(reopened.project.active().clips.len(), 1);
        assert_eq!(reopened.project.active().clips[0].start, 2.0);
        assert!(!reopened.can_undo, "history does not survive a save");

        let recents = match ok(api.dispatch(Request::ProjectList)) {
            Reply::Projects(list) => list,
            _ => panic!("not a list"),
        };
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].name, "Round trip");
    }

    /// A clip's mask over the wire, as a caller writes it: put on through
    /// `updateClip`'s patch, its numbers keyed through `setClipKey`, and
    /// read back in the project the reply carries (#239).
    #[test]
    fn a_mask_is_set_and_keyed_through_the_api() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Masked");
        let added = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddMedia {
                item: still("/nowhere/still.png"),
            }),
        })));
        let placed = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddClipAtFirstFree {
                media_id: added.created_id.expect("minted"),
                start: 0.0,
            }),
        })));
        let clip_id = placed.project.active().clips[0].id.clone();
        for command in [
            json!({ "op": "updateClip", "clipId": clip_id,
                    "patch": { "masks": [{ "source": { "kind": "shape", "shape": "star" },
                                           "feather": 0.3, "invert": true }] } }),
            json!({ "op": "setMaskKey", "clipId": clip_id, "maskId": "mask-1",
                    "number": "width", "at": 0.0, "value": 0.2 }),
            json!({ "op": "setMaskKey", "clipId": clip_id, "maskId": "mask-1",
                    "number": "width", "at": 1.0, "value": 1.2 }),
        ] {
            let request: Request = serde_json::from_value(json!({
                "method": "edit.apply", "path": path, "command": command
            }))
            .expect("parses");
            ok(api.dispatch(request));
        }
        let got = view(ok(api.dispatch(Request::ProjectGet { path })));
        let clip = &got.project.active().clips[0];
        let mask = &clip.masks[0];
        assert_eq!(mask.shape(), Some(concat_project::model::MaskShape::Star));
        assert!(mask.invert && (mask.feather - 0.3).abs() < 1e-12);
        let width = mask.value_at("width", 0.5);
        assert!((width - 0.7).abs() < 1e-12, "the key rides: {width}");
    }

    #[test]
    fn a_refusal_is_the_command_layers_sentence_with_its_code() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Refused");
        let created = view(ok(api.dispatch(Request::ProjectGet { path: path.clone() })));
        let track_id = created.project.active().tracks[0].id.clone();
        let refused = err(api.dispatch(Request::EditApply {
            path,
            command: Box::new(Command::AddClip {
                media_id: "m999".to_owned(),
                track_id,
                start: 0.0,
                ripple: false,
            }),
        }));
        assert_eq!(refused.code, ErrorCode::Refused);
        assert_eq!(refused.message, "That media is no longer in the bin.");
    }

    #[test]
    fn creating_over_a_project_is_refused() {
        let (mut api, scratch, _) = api();
        let location = scratch.path().to_string_lossy().into_owned();
        let create = || Request::ProjectCreate {
            location: location.clone(),
            name: "Twice".to_owned(),
            video: None,
        };
        ok(api.dispatch(create()));
        let again = err(api.dispatch(create()));
        assert_eq!(again.code, ErrorCode::Failed);
        assert!(again.message.contains("already exists"));
    }

    #[test]
    fn the_catalogue_lists_packages_with_their_knobs() {
        let packages = catalogue(Some("filter")).expect("kind");
        assert!(!packages.is_empty());
        assert!(packages.iter().all(|package| package.kind == "filter"));
        assert!(packages.windows(2).all(|pair| pair[0].id < pair[1].id));
        assert_eq!(
            catalogue(Some("look")).expect_err("not a kind").code,
            ErrorCode::Invalid
        );
        let all = catalogue(None).expect("all");
        assert!(all.len() > packages.len());
        assert!(all.iter().any(|package| !package.params.is_empty()));
    }

    #[test]
    fn a_method_on_a_closed_project_says_so() {
        let (mut api, _scratch, _) = api();
        let refused = err(api.dispatch(Request::EditUndo {
            path: "/never".to_owned(),
        }));
        assert_eq!(refused, not_open("/never"));
        assert_eq!(refused.code, ErrorCode::NotOpen);
    }

    #[test]
    fn undo_and_redo_step_the_history() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "History");
        ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddTextClip {
                above: false,
                track_id: None,
                start: 0.0,
                style: None,
                duration: Some(3.0),
                offset_y: None,
            }),
        }));
        let undone = view(ok(api.dispatch(Request::EditUndo { path: path.clone() })));
        assert!(undone.project.active().clips.is_empty());
        assert!(undone.can_redo);
        let redone = view(ok(api.dispatch(Request::EditRedo { path })));
        assert_eq!(redone.project.active().clips.len(), 1);
    }

    #[test]
    fn voiceover_places_each_translation_away_from_its_source_and_undo_restores_it() {
        use concat_project::commands::DesignClip;
        use concat_project::model::{Clip, ClipKind, TextStyle};
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Two positions");
        let session = api.session_mut(&path).unwrap();
        let mut clips = Vec::new();
        for (start, offset_y) in [(0.0, 0.35), (2.0, -0.35)] {
            session.apply(Command::AddTextClip {
                above: true, track_id: None, start, duration: Some(2.0), offset_y: Some(offset_y),
                style: Some(TextStyle { content: "source".into(), ..TextStyle::default() }),
            }).unwrap();
            clips.push(DesignClip {
                role: None,
                clip: Clip {
                    kind: ClipKind::Text, start, duration: 1.0, offset_y: 0.35,
                    text: Some(TextStyle { content: "translated".into(), ..TextStyle::default() }),
                    ..Clip::default()
                },
                layer: 1, media: None, background: None,
            });
        }
        let before = session.project().clone();
        let command = Command::InsertDesignClips { clips, start: 0.0 };
        let op = SessionOp::Voiceover(voice_stamp(&session.document()), Box::new(command));
        let result = view(op.execute(session).unwrap());
        let titles = &result.project.active().clips;
        assert_eq!(titles.len(), 4);
        assert_eq!((titles[0].offset_y, titles[1].offset_y), (0.35, -0.35));
        assert_eq!((titles[2].offset_y, titles[3].offset_y), (-0.35, 0.35));
        assert_eq!(session.undo().project, before);
    }

    #[test]
    fn voiceover_checks_the_write_root_and_rejects_empty_cues() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Voice");
        let read = Request::VoiceoverSource { path: path.clone() };
        let Reply::Document(source) = ok(api.dispatch(read.clone())) else { panic!("missing source") };
        let token = source["expected"].as_str().unwrap();
        assert_eq!(token, voice_stamp(&source["document"]));
        let invalid = Request::VoiceoverApply { path: path.clone(), expected: token.into(), cues: vec![] };
        assert!(err(api.dispatch(invalid)).message.contains("no translated lines"));
        let other = tempfile::tempdir().unwrap();
        api.restrict_writes_to(vec![other.path().into()]);
        err(api.dispatch(read));
    }

    #[test]
    fn the_document_is_what_a_save_writes() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Doc");
        let document = match ok(api.dispatch(Request::ProjectDocument { path: path.clone() })) {
            Reply::Document(document) => document,
            _ => panic!("not a document"),
        };
        ok(api.dispatch(Request::ProjectSave {
            path: path.clone(),
            name: None,
        }));
        assert_eq!(
            projects::read_document(&path)
                .expect("saved")
                .expect("a document"),
            document
        );
    }

    #[test]
    fn an_empty_timeline_has_nothing_to_export_and_no_job_to_cancel() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Empty");
        let refused = err(api.dispatch(Request::ExportRun {
            path,
            spec: ExportSpec {
                output: scratch
                    .path()
                    .join("out.mp4")
                    .to_string_lossy()
                    .into_owned(),
                ..ExportSpec::default()
            },
        }));
        assert_eq!(refused.code, ErrorCode::Refused);
        let missing = err(api.dispatch(Request::ExportCancel {
            job: "j1".to_owned(),
        }));
        assert_eq!(missing.code, ErrorCode::NotFound);
        assert_eq!(api.running(), 0);
    }

    #[test]
    fn an_unavailable_export_worker_fails_the_job_without_rendering_in_the_host() {
        let (mut api, scratch, _) = api();
        assert!(api.export_program.is_none(), "custom host stays local");
        api.export_program = Some(scratch.path().join("missing-worker.exe"));
        let path = project(&mut api, &scratch, "Worker");
        ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddTextClip {
                track_id: None,
                above: false,
                start: 0.0,
                style: None,
                duration: Some(0.1),
                offset_y: None,
            }),
        }));
        let output = scratch.path().join("out.mp4");
        let spec = ExportSpec {
            output: output.to_string_lossy().into_owned(),
            ..ExportSpec::default()
        };
        let program = api.export_program.replace(PathBuf::new());
        assert_eq!(api.export(&path, &spec).unwrap_err().code, ErrorCode::Failed);
        api.export_program = program;
        let started = api.export(&path, &spec).expect("job started");
        api.finish();
        let status = api.job_status(&started.job).expect("job status");
        assert_eq!(status.state, JobState::Failed);
        let error = status.error.expect("worker error");
        assert_eq!(error.code, ErrorCode::Failed);
        assert_eq!(error.message, "导出进程无法启动，请重试导出。");
        assert!(!output.exists());
        assert!(api.exporter.begin().is_ok(), "the slot is free to retry");
    }

    #[test]
    fn an_export_is_a_job_that_reports_how_it_ended() {
        let (mut api, scratch, events) = api();
        let path = project(&mut api, &scratch, "Job");
        // A still that does not exist: the job starts, since the timeline
        // has a clip, and fails in the render, which is an event.
        let added = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddMedia {
                item: still("/nowhere/still.png"),
            }),
        })));
        ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(Command::AddClipAtFirstFree {
                media_id: added.created_id.expect("minted"),
                start: 0.0,
            }),
        }));
        let started = match ok(api.dispatch(Request::ExportRun {
            path: path.clone(),
            spec: ExportSpec {
                output: scratch
                    .path()
                    .join("out.mp4")
                    .to_string_lossy()
                    .into_owned(),
                ..ExportSpec::default()
            },
        })) {
            Reply::Started(started) => started,
            _ => panic!("not a job"),
        };
        assert_eq!(started.job, "j1");
        api.finish();
        let events = events.lock().expect("events");
        let last = events.last().expect("the job said how it ended");
        assert_eq!(last.job(), "j1");
        match last {
            Event::ExportFailed {
                path: at, error, ..
            } => {
                assert_eq!(at, &path);
                assert_eq!(error.code, ErrorCode::Failed);
            }
            other => panic!("ended with {other:?}"),
        }
        drop(events);
        assert_eq!(api.running(), 0);
        // Asked afterwards, by a caller who was not listening, the job
        // says the same.
        let status = match ok(api.dispatch(Request::ExportStatus {
            job: "j1".to_owned(),
        })) {
            Reply::Job(status) => status,
            _ => panic!("not a job's status"),
        };
        assert_eq!(status.state, JobState::Failed);
        assert_eq!(status.path, path);
        assert_eq!(
            status.error.map(|error| error.code),
            Some(ErrorCode::Failed)
        );
        let unknown = err(api.dispatch(Request::ExportStatus {
            job: "j9".to_owned(),
        }));
        assert_eq!(unknown.code, ErrorCode::NotFound);
        assert_eq!(api.stopper().cancel_all(), 0, "nothing left to stop");
    }

    #[test]
    fn a_frame_comes_back_inline_when_no_output_is_named() {
        let (mut api, scratch, _) = api();
        let path = project(&mut api, &scratch, "Frame");
        let picture = match ok(api.dispatch(Request::PreviewFrame {
            path: path.clone(),
            time: 0.0,
            output: None,
            width: Some(16),
            height: Some(9),
        })) {
            Reply::Picture(picture) => picture,
            _ => panic!("not a picture"),
        };
        assert_eq!((picture.width, picture.height), (16, 9));
        let png = base64::engine::general_purpose::STANDARD
            .decode(picture.png)
            .expect("base64");
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let reader = decoder.read_info().expect("a PNG");
        assert_eq!((reader.info().width, reader.info().height), (16, 9));

        let refused = err(api.dispatch(Request::PreviewFrame {
            path,
            time: 0.0,
            output: None,
            width: Some(0),
            height: Some(9),
        }));
        assert_eq!(refused.code, ErrorCode::Invalid);
    }

    #[test]
    fn writes_stay_under_the_roots() {
        let (mut api, scratch, _events) = api();
        let allowed = scratch.path().join("allowed");
        std::fs::create_dir_all(&allowed).expect("allowed");
        api.restrict_writes_to(vec![allowed.clone()]);
        let outside = scratch
            .path()
            .join("elsewhere")
            .to_string_lossy()
            .into_owned();
        let refused = err(api.dispatch(Request::ProjectCreate {
            location: outside.clone(),
            name: "Out".to_owned(),
            video: None,
        }));
        assert_eq!(refused.code, ErrorCode::Refused);
        assert!(!scratch.path().join("elsewhere").exists(), "nothing made");
        let inside = allowed.to_string_lossy().into_owned();
        ok(api.dispatch(Request::ProjectCreate {
            location: inside.clone(),
            name: "In".to_owned(),
            video: None,
        }));
        let path = format!("{inside}/In");
        for output in [
            format!("{inside}/../elsewhere/frame.png"),
            format!("{outside}/frame.png"),
        ] {
            let refused = err(api.dispatch(Request::PreviewFrame {
                path: path.clone(),
                time: 0.0,
                output: Some(output.clone()),
                width: None,
                height: None,
            }));
            assert_eq!(refused.code, ErrorCode::Refused, "{output}");
        }
        // Under the root, into a folder not there yet, is fine.
        let written = serde_json::to_value(ok(api.dispatch(Request::PreviewFrame {
            path,
            time: 0.0,
            output: Some(format!("{inside}/frames/first.png")),
            width: Some(16),
            height: Some(9),
        })))
        .expect("JSON");
        assert!(
            written["path"]
                .as_str()
                .is_some_and(|written| written.ends_with("first.png"))
        );
    }

    /// A project a caller can open but not write to: `open` confines
    /// nothing, so a folder outside the roots still opens and still reads,
    /// but the save that would land in it is refused. Closing without
    /// saving is fine - nothing is written.
    #[test]
    fn saving_a_project_outside_the_roots_is_refused() {
        let (mut api, scratch, _events) = api();
        // Made before the roots are named, so it lies outside them.
        let path = project(&mut api, &scratch, "Elsewhere");
        let allowed = scratch.path().join("allowed");
        std::fs::create_dir_all(&allowed).expect("allowed");
        api.restrict_writes_to(vec![allowed]);
        // Reading is not confined: the same project still answers.
        ok(api.dispatch(Request::ProjectGet { path: path.clone() }));
        let refused = err(api.dispatch(Request::ProjectSave {
            path: path.clone(),
            name: None,
        }));
        assert_eq!(refused.code, ErrorCode::Refused, "{}", refused.message);
        // The folder is untouched by the refusal.
        ok(api.dispatch(Request::ProjectClose { path, save: false }));
    }

    #[test]
    fn a_frame_over_8k_a_side_is_invalid() {
        let (mut api, scratch, _events) = api();
        let path = project(&mut api, &scratch, "Big");
        let refused = err(api.dispatch(Request::PreviewFrame {
            path,
            time: 0.0,
            output: None,
            width: Some(65_535),
            height: Some(65_535),
        }));
        assert_eq!(refused.code, ErrorCode::Invalid);
    }

    fn live_project(api: &mut Api, scratch: &tempfile::TempDir) -> (String, Arc<Mutex<Session>>) {
        let path = project(api, scratch, "Live");
        api.close(&path, false).unwrap();
        let open = OpenProjects::default();
        open.claim(&path, Holder::Window).unwrap();
        let session = Session::open_info(&projects::open(&path).unwrap()).unwrap();
        let owner = Arc::new(Mutex::new(session));
        let target = owner.clone();
        api.share_window(open, move |path, action| {
            let mut current = target.lock().unwrap();
            assert_eq!(key_of(current.path()), key_of(path));
            action.execute(&mut current)
        });
        (path, owner)
    }

    fn title(start: f64) -> Command {
        Command::AddTextClip {
            above: true,
            track_id: None,
            start,
            style: None,
            duration: Some(1.0),
            offset_y: None,
        }
    }

    #[test]
    fn window_reads_the_current_edit_before_open_without_reloading_the_manifest() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let manifest = projects::manifest_path(Path::new(&path));
        let disk = std::fs::read(&manifest).unwrap();
        owner.lock().unwrap().apply(title(0.0)).unwrap();
        let alias = Path::new(&path).join(".").to_string_lossy().into_owned();
        let get = view(ok(api.dispatch(Request::ProjectGet { path: alias })));
        assert_eq!(get.project.active().clips.len(), 1);
        assert!(get.can_undo);
        let opened = view(ok(api.dispatch(Request::ProjectOpen { path: path.clone() })));
        assert_eq!(opened.project, get.project);
        owner.lock().unwrap().apply(title(2.0)).unwrap();
        let Reply::Document(doc) =
            ok(api.dispatch(Request::ProjectDocument { path: path.clone() }))
        else {
            panic!("missing document");
        };
        assert_eq!(doc, owner.lock().unwrap().document());
        assert_eq!(
            api.render_source(&path)
                .unwrap()
                .project
                .active()
                .clips
                .len(),
            2
        );
        assert_eq!(std::fs::read(manifest).unwrap(), disk);
        assert!(api.sessions.is_empty());
    }

    #[test]
    fn window_edits_and_local_undo_use_one_history_in_both_directions() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let first = view(ok(api.dispatch(Request::EditApply {
            path: path.clone(),
            command: Box::new(title(0.0)),
        })));
        let id = first.created_id.unwrap();
        assert!(owner.lock().unwrap().project().active().clip(&id).is_some());
        api.apply(&path, title(2.0)).unwrap();
        assert_eq!(owner.lock().unwrap().undo().project.active().clips.len(), 1);
        let redo = view(ok(api.dispatch(Request::EditRedo { path: path.clone() })));
        assert_eq!(redo.project.active().clips.len(), 2);
        owner.lock().unwrap().apply(title(4.0)).unwrap();
        let undo = view(ok(api.dispatch(Request::EditUndo { path: path.clone() })));
        assert_eq!(undo.project, redo.project);
        assert!(owner.lock().unwrap().can_redo());
        let video = VideoSettings {
            width: 640,
            height: 360,
            ..VideoSettings::default()
        };
        ok(api.dispatch(Request::ProjectSetVideo {
            path: path.clone(),
            video,
        }));
        let mut window = owner.lock().unwrap();
        assert_eq!(window.video().width, 640);
        assert!(!window.can_redo());
        assert_eq!(window.undo().project, redo.project);
        assert!(api.sessions.is_empty());
    }

    #[test]
    fn window_batch_is_one_step_and_a_refused_edit_preserves_redo() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let batch = Command::Batch {
            commands: vec![title(0.0), title(2.0)],
        };
        let added = api.apply(&path, batch).unwrap();
        assert_eq!(added.project.active().clips.len(), 2);
        assert!(
            owner
                .lock()
                .unwrap()
                .undo()
                .project
                .active()
                .clips
                .is_empty()
        );

        let invalid = Command::AddClipAtFirstFree {
            media_id: "missing".into(),
            start: 0.0,
        };
        assert_eq!(
            api.apply(&path, invalid).err().unwrap().code,
            ErrorCode::Refused
        );
        let mut session = owner.lock().unwrap();
        assert!(!session.can_undo());
        assert_eq!(session.redo().project, added.project);
    }

    #[test]
    fn window_manual_edit_after_undo_prevents_api_redo_of_the_old_batch() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let manifest = projects::manifest_path(Path::new(&path));
        let disk = std::fs::read(&manifest).unwrap();
        let base = owner.lock().unwrap().apply(title(0.0)).unwrap();
        let batch = Command::Batch {
            commands: vec![title(2.0), title(4.0)],
        };
        assert_eq!(
            api.apply(&path, batch)
                .unwrap()
                .project
                .active()
                .clips
                .len(),
            3
        );
        let undone = owner.lock().unwrap().undo();
        assert_eq!(undone.project, base.project);
        assert!(undone.can_redo);

        let manual = owner.lock().unwrap().apply(title(6.0)).unwrap();
        let current = view(ok(api.dispatch(Request::EditRedo { path: path.clone() })));
        assert_eq!(current.project, manual.project);
        assert!(!current.can_redo);
        let previous = view(ok(api.dispatch(Request::EditUndo { path })));
        assert_eq!(previous.project, base.project);
        assert_eq!(owner.lock().unwrap().redo().project, manual.project);
        assert_eq!(std::fs::read(manifest).unwrap(), disk);
        assert!(api.sessions.is_empty());
    }

    #[test]
    fn window_failed_batch_leaves_manual_edits_and_the_redo_branch_intact() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let first = owner.lock().unwrap().apply(title(0.0)).unwrap();
        let second = owner.lock().unwrap().apply(title(2.0)).unwrap();
        assert_eq!(owner.lock().unwrap().undo().project, first.project);

        let invalid = Command::AddClipAtFirstFree {
            media_id: "missing".into(),
            start: 0.0,
        };
        let batch = Command::Batch {
            commands: vec![title(4.0), invalid],
        };
        assert_eq!(
            api.apply(&path, batch).err().unwrap().code,
            ErrorCode::Refused
        );
        let current = view(ok(api.dispatch(Request::ProjectGet { path: path.clone() })));
        assert_eq!(current.project, first.project);
        assert!(current.can_redo);
        let restored = view(ok(api.dispatch(Request::EditRedo { path })));
        assert_eq!(restored.project, second.project);
        assert_eq!(owner.lock().unwrap().undo().project, first.project);
    }

    #[test]
    fn window_route_keeps_lock_write_roots_and_other_projects_separate() {
        let (mut api, scratch, _) = api();
        let (path, owner) = live_project(&mut api, &scratch);
        let other = project(&mut api, &scratch, "Other");
        api.apply(&other, title(0.0)).unwrap();
        assert!(!owner.lock().unwrap().can_undo());
        api.restrict_writes_to(vec![PathBuf::from(&other)]);
        assert_eq!(api.save(&path, None).unwrap_err().code, ErrorCode::Refused);
        api.close(&path, false).unwrap();
        assert_eq!(api.open.holder(&path), Some(Holder::Window));
        assert!(api.open(&path).unwrap().project.active().clips.is_empty());
        api.open.release(&path);
        let missing = err(api.dispatch(Request::ProjectGet { path }));
        assert_eq!(missing.code, ErrorCode::NotOpen);
        assert_eq!(api.open(&other).unwrap().project.active().clips.len(), 1);
    }

    #[test]
    fn a_project_the_window_holds_is_refused_and_the_other_way_round() {
        let (mut api, scratch, _events) = api();
        let path = project(&mut api, &scratch, "Mine");
        ok(api.dispatch(Request::ProjectClose {
            path: path.clone(),
            save: false,
        }));
        let open = OpenProjects::default();
        api.share_open_projects(open.clone());
        open.claim(&path, Holder::Window)
            .expect("the window has it");
        let refused = err(api.dispatch(Request::ProjectOpen { path: path.clone() }));
        assert_eq!(refused.code, ErrorCode::Refused);
        open.release(&path);
        ok(api.dispatch(Request::ProjectOpen { path: path.clone() }));
        assert_eq!(open.holder(&path), Some(Holder::Api));
        assert_eq!(
            open.claim(&path, Holder::Window),
            Err(Refusal::Here(Holder::Api)),
            "and the window is refused in turn"
        );
        assert!(
            Path::new(&path).join(lock::FILE).exists(),
            "and every other process by the lock"
        );
        ok(api.dispatch(Request::ProjectClose {
            path: path.clone(),
            save: false,
        }));
        assert_eq!(open.holder(&path), None, "closing gives it back");
        assert!(!Path::new(&path).join(lock::FILE).exists(), "lock and all");
    }

    /// Two registers are two processes as far as the lock goes: an API
    /// that does not share the window's register - `concat --mcp` on its
    /// own - is kept off a folder the window has, and told the way in.
    #[test]
    fn a_project_another_process_holds_is_refused_with_the_way_in() {
        let (mut other, _other_scratch, _other_events) = api();
        let (mut api, scratch, _events) = api();
        let path = project(&mut api, &scratch, "Held");
        ok(api.dispatch(Request::ProjectClose {
            path: path.clone(),
            save: false,
        }));
        let window = lock::ProjectLock::acquire(Path::new(&path), "window").expect("the window");
        let refused = err(api.dispatch(Request::ProjectOpen { path: path.clone() }));
        assert_eq!(refused.code, ErrorCode::Refused);
        assert!(
            refused.message.contains("a BobbyCat window (process"),
            "{}",
            refused.message
        );
        assert!(
            refused.message.contains("concat --mcp window"),
            "{}",
            refused.message
        );
        drop(window);
        ok(api.dispatch(Request::ProjectOpen { path: path.clone() }));

        let refused = err(other.dispatch(Request::ProjectOpen { path: path.clone() }));
        assert!(
            refused.message.contains("another BobbyCat process"),
            "{}",
            refused.message
        );
    }
}
