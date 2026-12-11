// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! A rolling history of successfully saved project documents, and recovery
//! into a different folder without replacing the current project.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use concat_project::Editor;
use serde_json::Value;

use crate::projects;

const DIRECTORY: &str = ".bobbycat-history";
const LIMIT: usize = 10;
static NEXT_ENTRY: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct Snapshot {
    file: PathBuf,
    pub saved_at: SystemTime,
}

pub struct Recovery {
    document: Value,
    pub name: String,
    pub timelines: usize,
    pub clips: usize,
    pub missing_media: usize,
}

pub(crate) fn record(root: &Path, bytes: &[u8]) -> Result<(), String> {
    let directory = root.join(DIRECTORY);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    let existing = snapshots(root)?;
    if existing
        .first()
        .is_some_and(|latest| fs::read(&latest.file).is_ok_and(|contents| contents == bytes))
    {
        return Ok(());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let nonce = NEXT_ENTRY.fetch_add(1, Ordering::Relaxed);
    let filename = format!("{timestamp:016}-{}-{nonce:016}.json", std::process::id());
    projects::write_atomic(&directory, &directory.join(filename), bytes)?;

    for old in existing.into_iter().skip(LIMIT - 1) {
        if let Err(error) = fs::remove_file(&old.file)
            && error.kind() != ErrorKind::NotFound
        {
            log::warn!(
                "project: pruning history {} failed: {error}",
                old.file.display()
            );
        }
    }
    Ok(())
}

/// Returns the kept saves newest first. It also works when the current
/// manifest is missing or corrupt.
pub fn snapshots(root: &Path) -> Result<Vec<Snapshot>, String> {
    let directory = root.join(DIRECTORY);
    match fs::symlink_metadata(&directory) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{} is not a history directory",
                directory.display()
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    }
    let entries = fs::read_dir(&directory).map_err(|error| error.to_string())?;
    let mut snapshots: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name();
            let stem = name.to_str()?.strip_suffix(".json")?;
            let mut fields = stem.split('-');
            let stamp = fields.next()?;
            let pid = fields.next()?;
            let nonce = fields.next()?;
            if stamp.len() != 16 || nonce.len() != 16 || fields.next().is_some() {
                return None;
            }
            let stamp = stamp.parse::<u64>().ok()?;
            pid.parse::<u32>().ok()?;
            nonce.parse::<u64>().ok()?;
            if stamp > 253_402_300_799_999 {
                return None;
            }
            Some(Snapshot {
                file: entry.path(),
                saved_at: UNIX_EPOCH + std::time::Duration::from_millis(stamp),
            })
        })
        .collect();
    snapshots.sort_by(|a, b| {
        b.saved_at
            .cmp(&a.saved_at)
            .then_with(|| b.file.cmp(&a.file))
    });
    Ok(snapshots)
}

impl Snapshot {
    /// Reads and validates this version in memory. The original and the
    /// history file are untouched. Relative media resolve from the project.
    pub fn preview(&self) -> Result<Recovery, String> {
        let file = &self.file;
        let kind = fs::symlink_metadata(file)
            .map_err(|error| error.to_string())?
            .file_type();
        if !kind.is_file() {
            return Err(format!("{} is not a snapshot file", file.display()));
        }
        let bytes = fs::read(file).map_err(|error| error.to_string())?;
        let mut document: Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let root = file
            .parent()
            .and_then(Path::parent)
            .ok_or("missing project folder")?;
        crate::project_archive::resolve_paths(root, &mut document)?;
        let editor = Editor::from_document(&document)
            .ok_or("this BobbyCat build cannot read the saved version")?;
        let project = editor.project();
        let name = document
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(Recovery {
            name,
            timelines: project.timelines.len(),
            clips: project
                .timelines
                .iter()
                .map(|timeline| timeline.clips.len())
                .sum(),
            missing_media: project.missing_media().len(),
            document,
        })
    }
}

impl Recovery {
    pub(crate) fn asset_paths(&self) -> Vec<String> {
        ["media", "fonts"]
            .into_iter()
            .filter_map(|key| self.document.get(key).and_then(Value::as_array))
            .flatten()
            .filter_map(|item| item.get("path").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    /// The destination must be a new folder. No existing project can be
    /// overwritten, including the one from which this version was taken.
    pub fn save_copy(&self, destination: &Path) -> Result<(), String> {
        fs::create_dir(destination)
            .map_err(|error| format!("could not create {}: {error}", destination.display()))?;
        let result = projects::save(&destination.to_string_lossy(), &self.document);
        if result.is_err() {
            let _ = fs::remove_dir(destination);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::DocumentSettings;

    fn edit(name: &str) -> Value {
        let settings = DocumentSettings {
            name: name.to_owned(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: concat_project::model::OPAQUE_BLACK,
        };
        Editor::with_video(settings.video()).to_document(&settings)
    }

    #[test]
    fn ordered_saves_persist_only_distinct_documents_and_recover_without_touching_original() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let path = project.to_string_lossy();
        let older_ticket = projects::ticket();
        let current = edit("current");
        projects::save(&path, &edit("first")).unwrap();
        projects::save(&path, &current).unwrap();
        projects::save(&path, &current).unwrap();
        let stale = projects::save_ordered(&path, &edit("stale"), older_ticket).unwrap();
        assert_eq!(stale, projects::Saved::Superseded);

        let saved = snapshots(&project).unwrap();
        assert_eq!(saved.len(), 2);
        let manifest = projects::manifest_path(&project);
        fs::write(&manifest, b"incomplete project file").unwrap();
        assert_eq!(saved[0].preview().unwrap().name, "current");
        let prior = saved[1].preview().unwrap();
        assert_eq!(prior.name, "first");
        assert_eq!(prior.timelines, 1);
        assert!(prior.save_copy(&project).is_err());
        let recovered = temp.path().join("recovered");
        prior.save_copy(&recovered).unwrap();
        assert_eq!(
            projects::open(&recovered.to_string_lossy()).unwrap().name,
            "first"
        );
        assert_eq!(fs::read(manifest).unwrap(), b"incomplete project file");
    }

    #[test]
    fn retains_latest_ten_without_removing_unrelated_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.to_string_lossy();
        for n in 0..12 {
            projects::save(&path, &edit(&format!("version {n}"))).unwrap();
        }
        fs::write(root.join(DIRECTORY).join("notes.json"), "keep").unwrap();
        let saved = snapshots(root).unwrap();
        assert_eq!(saved.len(), 10);
        assert_eq!(saved[0].preview().unwrap().name, "version 11");
        assert_eq!(saved[9].preview().unwrap().name, "version 2");
        assert!(root.join(DIRECTORY).join("notes.json").exists());
    }
}
