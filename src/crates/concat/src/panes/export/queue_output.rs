// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::{Builder, TempDir, TempPath};

/// A queued render owns its work files and publishes only its finished output.
pub(super) struct QueueOutput {
    destination: String,
    render_path: PathBuf,
    _staging: TempDir,
    replace: bool,
}

impl QueueOutput {
    pub(super) fn new(destination: &str, replace: bool) -> Result<Self, String> {
        let file = Path::new(destination);
        let name = file
            .file_name()
            .ok_or_else(|| format!("could not name the export {destination}"))?;
        let folder = file
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).map_err(|error| {
            format!("could not create the folder {}: {error}", folder.display())
        })?;
        // The renderer creates scratch siblings of its output. Give each job
        // its own directory on the same filesystem as the final destination.
        let staging = Builder::new()
            .prefix(".bobbycat-export-")
            .tempdir_in(folder)
            .map_err(|error| format!("could not stage the export {destination}: {error}"))?;
        Ok(Self {
            destination: destination.into(),
            render_path: staging.path().join(name),
            _staging: staging,
            replace,
        })
    }

    pub(super) fn render_path(&self) -> &Path {
        &self.render_path
    }

    pub(super) fn publish(self, cancel: &AtomicBool) -> Result<String, String> {
        let finished = TempPath::try_from_path(self.render_path.clone())
            .map_err(|error| format!("could not open the export {}: {error}", self.destination))?;
        // The renderer may have finished muxing after the person cancelled.
        if cancel.load(Ordering::Relaxed) {
            return Err("export cancelled".to_owned());
        }
        let result = if self.replace {
            finished.persist(&self.destination)
        } else {
            // A file can appear during encoding, after the first conflict check.
            finished.persist_noclobber(&self.destination)
        };
        result.map_err(|error| format!("could not write {}: {}", self.destination, error.error))?;
        Ok(self.destination)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn an_output_named_like_another_jobs_scratch_file_survives() {
        let folder = tempfile::tempdir().unwrap();
        let neighbor = folder.path().join(".cut.concat-video.mp4");
        let first = QueueOutput::new(neighbor.to_str().unwrap(), false).unwrap();
        let first_stage = first.render_path().parent().unwrap().to_owned();
        fs::write(first.render_path(), b"first queued export").unwrap();
        first.publish(&AtomicBool::new(false)).unwrap();
        assert!(!first_stage.exists());

        let cut = folder.path().join("cut.mp4");
        let second = QueueOutput::new(cut.to_str().unwrap(), false).unwrap();
        let second_stage = second.render_path().parent().unwrap().to_owned();
        assert_ne!(first_stage, second_stage);
        let scratch = second.render_path().with_file_name(".cut.concat-video.mp4");
        fs::write(&scratch, b"second queued export").unwrap();
        fs::rename(scratch, second.render_path()).unwrap();
        let published = second.publish(&AtomicBool::new(false)).unwrap();
        assert_eq!(Path::new(&published), cut);
        assert_eq!(fs::read(cut).unwrap(), b"second queued export");
        assert_eq!(fs::read(neighbor).unwrap(), b"first queued export");
        assert!(!second_stage.exists());
    }

    #[test]
    fn another_file_arriving_during_encoding_is_never_clobbered() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("cut.mp4");
        let output = QueueOutput::new(destination.to_str().unwrap(), false).unwrap();
        let stage = output.render_path().parent().unwrap().to_owned();
        assert!(!destination.exists());
        fs::write(output.render_path(), b"encoded").unwrap();
        fs::write(&destination, b"late arrival").unwrap();
        assert!(output.publish(&AtomicBool::new(false)).is_err());
        assert_eq!(fs::read(destination).unwrap(), b"late arrival");
        assert!(!stage.exists());
    }

    #[test]
    fn cancellation_after_encoding_preserves_the_old_file_even_after_replace() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("cut.mp4");
        fs::write(&destination, b"existing").unwrap();
        let output = QueueOutput::new(destination.to_str().unwrap(), true).unwrap();
        let stage = output.render_path().parent().unwrap().to_owned();
        fs::write(output.render_path(), b"encoded").unwrap();
        let cancel = AtomicBool::new(false);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(output.publish(&cancel).unwrap_err(), "export cancelled");
        assert_eq!(fs::read(destination).unwrap(), b"existing");
        assert!(!stage.exists());
    }

    #[test]
    fn confirmed_replacement_publishes_at_the_requested_path() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("cut.mp4");
        fs::write(&destination, b"existing").unwrap();
        let output = QueueOutput::new(destination.to_str().unwrap(), true).unwrap();
        let stage = output.render_path().parent().unwrap().to_owned();
        fs::write(output.render_path(), b"encoded").unwrap();
        assert_eq!(
            Path::new(&output.publish(&AtomicBool::new(false)).unwrap()),
            destination
        );
        assert_eq!(fs::read(destination).unwrap(), b"encoded");
        assert!(!stage.exists());
    }
}
