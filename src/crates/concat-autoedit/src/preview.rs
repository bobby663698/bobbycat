// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! A copy of a project folder, what commands come to on it, and how it is
//! adopted back.
//!
//! The copy is the document, not the media. A candidate changes where clips
//! sit, not what they point at, so a few kilobytes of `concat.json` buy the
//! isolation a folder buys: the original is never opened for writing, and
//! the copy goes away with this value whether the candidate was adopted or
//! dropped.
//!
//! Measured on the engine (see `concat-project/tests/stage0.rs`): a command
//! naming an id the project does not hold is a silent no-op that reports
//! `applied: false`, and `Command::Batch` is atomic in memory only. So the
//! commands are applied one at a time here, each outcome is kept, and the
//! document is compared before and after rather than trusted to a status.

use concat_project::{Command, CommandError, DocumentSettings, Editor};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

/// The document a project folder holds.
const MANIFEST: &str = "concat.json";
/// Folders written before the name changed.
const LEGACY: &[&str] = &["wolfcut.json"];

/// Why a copy could not be made or a command could not be tried.
#[derive(Debug, Error)]
pub enum PreviewError {
    /// The folder holds no project document.
    #[error("no project at {0}")]
    NoProject(PathBuf),
    /// The document is there but does not read as one.
    #[error("the document at {0} does not read")]
    Unreadable(PathBuf),
    /// One command was refused; the batch stops there.
    #[error("command {index} was refused: {source}")]
    Refused {
        /// Which command, from zero.
        index: usize,
        /// What the engine said.
        #[source]
        source: CommandError,
    },
    /// No scratch directory could be claimed.
    #[error("could not claim a scratch directory under {0}")]
    NoScratch(PathBuf),
    /// The file system said no.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A document that read as text did not read as JSON.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

/// What the commands came to.
#[derive(Clone, Debug)]
pub struct Attempt {
    /// Per command, in order: whether it changed anything. A `false` here is
    /// what a wrong id looks like - no error, no change.
    pub applied: Vec<bool>,
    /// What the document looks like now.
    pub diff: Diff,
}

/// The difference between the document before and after.
#[derive(Clone, Debug)]
pub struct Diff {
    /// Whether anything a person would see changed.
    pub changed: bool,
    /// Text summary for callers that display one line per change.
    pub notes: Vec<String>,
    /// Stable object-level changes from the two written documents.
    pub changes: Vec<Change>,
    /// The document after; what [`ProjectCopy::adopt`] writes back.
    after: Value,
}

/// The part of the project that changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    /// A clip within a timeline.
    Clip,
    /// An item in the media bin.
    Media,
    /// A track within a timeline.
    Track,
    /// A timeline's own fields, excluding its tracks and clips.
    Timeline,
}

/// Whether a project object was added, removed, or edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeAction {
    /// An object appeared.
    Added,
    /// An object disappeared.
    Removed,
    /// An existing object differs.
    Modified,
}

/// A change confirmed by the editor's written project data.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// What happened to the object.
    pub action: ChangeAction,
    /// Which sort of object changed.
    pub kind: ChangeKind,
    /// The containing timeline for clips and tracks.
    pub timeline_id: Option<String>,
    /// The object's persisted ID.
    pub id: String,
    /// The prior object, absent for additions.
    pub before: Option<Value>,
    /// The resulting object, absent for removals.
    pub after: Option<Value>,
    /// Prior and resulting zero-based positions among timelines present in both documents.
    pub timeline_order: Option<(usize, usize)>,
}
/// A copy of one project's document, in a scratch directory of its own.
pub struct ProjectCopy {
    root: PathBuf,
    manifest: PathBuf,
    original: PathBuf,
}

impl ProjectCopy {
    /// Copies `project`'s document into a fresh scratch directory.
    pub fn of(project: &Path) -> Result<Self, PreviewError> {
        let source = manifest_path(project);
        if !source.is_file() {
            return Err(PreviewError::NoProject(project.to_path_buf()));
        }
        let root = scratch_dir()?;
        let manifest = root.join(MANIFEST);
        fs::copy(&source, &manifest)?;
        Ok(Self {
            root,
            manifest,
            original: project.to_path_buf(),
        })
    }

    /// The scratch directory this copy lives in.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The project it was copied from.
    pub fn original(&self) -> &Path {
        &self.original
    }

    /// The copy's document, as it stands.
    pub fn document(&self) -> Result<Value, PreviewError> {
        let text = fs::read_to_string(&self.manifest)?;
        serde_json::from_str(&text).map_err(|_| PreviewError::Unreadable(self.manifest.clone()))
    }

    /// Applies the commands to the copy and reports what they came to.
    ///
    /// One at a time, not as a batch: a batch stops at the first refusal
    /// without saying which member refused, and the caller wants that
    /// index. A refusal leaves the copy as it was before that command, and
    /// the error carries the index and the engine's reason.
    pub fn try_commands(&self, commands: &[Command]) -> Result<Attempt, PreviewError> {
        let document = self.document()?;
        let mut editor = Editor::from_document(&document)
            .ok_or_else(|| PreviewError::Unreadable(self.manifest.clone()))?;
        let settings = settings_of(&document, &self.original);
        // Both sides of the comparison come out of the same writer, so a
        // field the reader fills in or leaves out cannot read as a change.
        // Comparing the file on disk with `to_document`'s output would make
        // every candidate look like it changed something.
        let before = editor.to_document(&settings);
        let mut applied = Vec::with_capacity(commands.len());
        for (index, command) in commands.iter().enumerate() {
            let outcome = editor
                .apply(command.clone())
                .map_err(|source| PreviewError::Refused { index, source })?;
            applied.push(outcome.applied);
        }
        let after = editor.to_document(&settings);
        Ok(Attempt {
            applied,
            diff: Diff::between(&before, &after),
        })
    }

    /// Writes the diff's document back over the original project's.
    ///
    /// Only `timelines` and `media` move: the identity fields around them
    /// (`version`, which timeline is active) are the original's and are
    /// left exactly as they were.
    pub fn adopt(&self, diff: &Diff) -> Result<(), PreviewError> {
        let target = manifest_path(&self.original);
        let text = fs::read_to_string(&target)?;
        let mut document: Value = serde_json::from_str(&text)?;
        if let Some(timelines) = diff.after.get("timelines") {
            document["timelines"] = timelines.clone();
        }
        if let Some(media) = diff.after.get("media") {
            document["media"] = media.clone();
        }
        let mut out = serde_json::to_string_pretty(&document)?;
        out.push('\n');
        fs::write(&target, out)?;
        Ok(())
    }
}

impl Drop for ProjectCopy {
    fn drop(&mut self) {
        // Ours, made a moment ago in a name nothing else holds; see
        // `scratch_dir`.
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Diff {
    fn between(before: &Value, after: &Value) -> Self {
        let before_objects = diff_objects(before);
        let after_objects = diff_objects(after);
        let keys: std::collections::BTreeSet<_> =
            before_objects.keys().chain(after_objects.keys()).collect();
        let before_order = shared_timeline_order(before, &after_objects);
        let after_order = shared_timeline_order(after, &before_objects);
        let mut changes = Vec::new();
        for key in keys {
            let was = before_objects.get(key);
            let is = after_objects.get(key);
            let (kind, timeline_id, id) = key;
            let timeline_order = before_order
                .get(id)
                .zip(after_order.get(id))
                .filter(|(from, to)| kind == &ChangeKind::Timeline && from != to)
                .map(|(&from, &to)| (from, to));
            if was == is && timeline_order.is_none() {
                continue;
            }
            let action = match (was, is) {
                (None, _) => ChangeAction::Added,
                (_, None) => ChangeAction::Removed,
                _ => ChangeAction::Modified,
            };
            changes.push(Change {
                action,
                kind: *kind,
                timeline_id: timeline_id.map(str::to_owned),
                id: (*id).to_owned(),
                before: was.cloned(),
                after: is.cloned(),
                timeline_order,
            });
        }
        changes.sort_by(|a, b| {
            (a.kind, a.action, &a.id, &a.timeline_id).cmp(&(
                b.kind,
                b.action,
                &b.id,
                &b.timeline_id,
            ))
        });
        let notes = changes
            .iter()
            .map(|change| {
                let sign = match change.action {
                    ChangeAction::Added => '+',
                    ChangeAction::Removed => '-',
                    ChangeAction::Modified => '~',
                };
                let kind = match change.kind {
                    ChangeKind::Clip => "clip",
                    ChangeKind::Media => "media",
                    ChangeKind::Track => "track",
                    ChangeKind::Timeline => "timeline",
                };
                format!("{sign} {kind} {}", change.id)
            })
            .collect();
        let changed = before.get("timelines") != after.get("timelines")
            || before.get("media") != after.get("media");
        Self {
            changed,
            notes,
            changes,
            after: after.clone(),
        }
    }

    /// The document after the commands, for a caller that wants to look at
    /// it whole rather than at the notes.
    pub fn document(&self) -> &Value {
        &self.after
    }
}

/// The manifest a folder actually uses, current name first.
pub(crate) fn manifest_path(root: &Path) -> PathBuf {
    let current = root.join(MANIFEST);
    if current.is_file() {
        return current;
    }
    for legacy in LEGACY {
        let candidate = root.join(legacy);
        if candidate.is_file() {
            return candidate;
        }
    }
    current
}

/// Claims a directory under the system temp folder that did not exist.
///
/// The name carries the clock, the pid and a counter, and the directory is
/// made with `create_dir`, which fails when the name is taken - so a name
/// left behind by a run that died is stepped past, never reused and never
/// deleted. The same rule the handoff verifier learned: a name is not
/// proof that this run made what is at it.
fn scratch_dir() -> Result<PathBuf, PreviewError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pid = std::process::id();
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("concat-preview-{stamp}-{pid}-{n}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(PreviewError::Io(e)),
        }
    }
    Err(PreviewError::NoScratch(base))
}

type ObjectKey<'a> = (ChangeKind, Option<&'a str>, &'a str);

fn diff_objects(document: &Value) -> BTreeMap<ObjectKey<'_>, Value> {
    let mut objects = BTreeMap::new();
    for timeline in array_of(document, "timelines") {
        let Some(id) = object_id(timeline) else {
            continue;
        };
        let mut fields = timeline.as_object().expect("timeline with an ID").clone();
        for (key, kind) in [("clips", ChangeKind::Clip), ("tracks", ChangeKind::Track)] {
            fields.remove(key);
            for child in array_of(timeline, key) {
                if let Some(child_id) = object_id(child) {
                    objects.insert((kind, Some(id), child_id), child.clone());
                }
            }
        }
        objects.insert((ChangeKind::Timeline, None, id), Value::Object(fields));
    }
    for media in array_of(document, "media") {
        if let Some(id) = object_id(media) {
            objects.insert((ChangeKind::Media, None, id), media.clone());
        }
    }
    objects
}

fn shared_timeline_order<'a>(
    document: &'a Value,
    other_objects: &BTreeMap<ObjectKey<'_>, Value>,
) -> BTreeMap<&'a str, usize> {
    array_of(document, "timelines")
        .filter_map(object_id)
        .filter(|id| other_objects.contains_key(&(ChangeKind::Timeline, None, id)))
        .enumerate()
        .map(|(position, id)| (id, position))
        .collect()
}

fn object_id(object: &Value) -> Option<&str> {
    object.get("id").and_then(Value::as_str)
}

fn array_of<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The settings the document implies, so `to_document` writes the same
/// frame and rate the copy was read with.
fn settings_of(document: &Value, project: &Path) -> DocumentSettings {
    let video = array_of(document, "timelines")
        .next()
        .and_then(|timeline| timeline.get("video"));
    let number = |key: &str, fallback: u64| {
        video
            .and_then(|v| v.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(fallback)
    };
    DocumentSettings {
        name: project
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        width: number("width", 1920) as u32,
        height: number("height", 1080) as u32,
        rate_num: number("rateNum", 30) as i64,
        rate_den: number("rateDen", 1) as i64,
        canvas: [0, 0, 0, 255],
    }
}
