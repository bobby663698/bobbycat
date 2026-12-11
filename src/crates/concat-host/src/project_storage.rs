// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Inspection and selective cleanup of a project's cache.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct CacheUsage {
    pub bytes: u64,
    pub proxy_bytes: u64,
    pub rebuildable_bytes: u64,
}

pub fn cache_dir(project: &Path) -> PathBuf {
    project.join("cache")
}

pub fn proxy_dir(project: &Path) -> PathBuf {
    cache_dir(project).join("proxy")
}

/// Logical file bytes inside the project directory, including its cache.
pub fn project_bytes(project: &Path) -> Option<u64> {
    let canonical = project.canonicalize().ok()?;
    canonical.parent()?;
    files(&canonical, &canonical, true).ok().map(|files| {
        files
            .into_iter()
            .fold(0u64, |total, (_, bytes)| total.saturating_add(bytes))
    })
}

/// Space available to this process on the destination volume, not bytes
/// attributed to the export directory. This query never enumerates files.
#[cfg(windows)]
pub fn export_volume_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    if !path.is_dir() {
        return None;
    }
    let directory: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    let mut total = 0;
    // The buffer is NUL terminated, and the output pointers refer to live u64 values.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            directory.as_ptr(),
            &mut available,
            &mut total,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some((available, total))
}

#[cfg(not(windows))]
pub fn export_volume_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

pub fn inspect(project: &Path, referenced: &[String]) -> Result<CacheUsage, String> {
    let root = cache_dir(project);
    let referenced = protected_files(project, referenced)?;
    let mut usage = CacheUsage::default();
    let proxies = proxy_dir(project);
    for (path, bytes) in files(project, &root, false)? {
        usage.bytes += bytes;
        if path.starts_with(&proxies) {
            usage.proxy_bytes += bytes;
        }
        if rebuildable(&root, &path, &referenced) {
            usage.rebuildable_bytes += bytes;
        }
    }
    Ok(usage)
}

/// Remove only files whose formats are written by the regenerable caches.
/// Enhanced and reversed media may live under this same directory.
pub fn clear_rebuildable(project: &Path, referenced: &[String]) -> Result<(usize, usize), String> {
    let root = cache_dir(project);
    let referenced = protected_files(project, referenced)?;
    let mut removed = 0;
    let mut skipped = 0;
    for (path, _) in files(project, &root, false)? {
        if rebuildable(&root, &path, &referenced) {
            match fs::remove_file(path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => skipped += 1,
            }
        }
    }
    Ok((removed, skipped))
}

fn protected_files(project: &Path, active: &[String]) -> Result<HashSet<PathBuf>, String> {
    use crate::project_history::snapshots;
    let history = snapshots(project)?;
    Ok(active
        .iter()
        .cloned()
        .chain(
            history
                .iter()
                .filter_map(|entry| entry.preview().ok())
                .flat_map(|view| view.asset_paths()),
        )
        .filter_map(|path| PathBuf::from(path).canonicalize().ok())
        .collect())
}

fn rebuildable(root: &Path, path: &Path, protected: &HashSet<PathBuf>) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    let hex_name = |suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|stem| stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let generated = if parent == root.join("proxy") {
        hex_name(".mp4")
    } else if parent == root.join("audio") {
        hex_name(".wav")
    } else if parent == root.join("art") {
        name.ends_with(".thumb.jpg") || (name.contains(".strip.") && name.ends_with(".jpg"))
    } else {
        parent == root && name == "poster.jpg"
    };
    generated
        && root.canonicalize().is_ok_and(|root| {
            path.canonicalize().is_ok_and(|canonical| {
                canonical.starts_with(root) && !protected.contains(&canonical)
            })
        })
}

fn files(
    project: &Path,
    root: &Path,
    allow_project_root: bool,
) -> Result<Vec<(PathBuf, u64)>, String> {
    let directory = |path: &Path| -> Result<Option<PathBuf>, String> {
        let error_at = |error| format!("{}: {error}", path.display());
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Ok(None);
                    }
                }
                path.canonicalize().map(Some).map_err(error_at)
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error_at(error)),
        }
    };
    let Some(canonical) = directory(root)? else {
        return Ok(Vec::new());
    };
    let project_root = project.canonicalize().map_err(|error| error.to_string())?;
    if !canonical.starts_with(&project_root) || (!allow_project_root && canonical == project_root) {
        return Err(format!(
            "{} points outside the project's cache",
            root.display()
        ));
    }
    let mut seen = HashSet::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        let Some(resolved) = directory(&dir)? else {
            continue;
        };
        if !resolved.starts_with(&canonical) || !seen.insert(resolved) {
            continue;
        }
        for entry in fs::read_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))? {
            let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("{}: {error}", path.display())),
            };
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    continue;
                }
            }
            if metadata.is_dir() {
                dirs.push(path);
            } else if metadata.is_file() {
                files.push((path, metadata.len()));
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_reports_all_bytes_and_clears_only_unreferenced_regenerable_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cache = cache_dir(root);
        fs::create_dir_all(cache.join("proxy")).unwrap();
        let editable = cache.join("enhance-1.mp4");
        let retained = cache.join("proxy/1111111111111111.mp4");
        let disposable = cache.join("proxy/2222222222222222.mp4");
        let work_file = cache.join("proxy/3333333333333333.mp4.part");
        for (path, length) in [
            (&editable, 1),
            (&retained, 2),
            (&disposable, 3),
            (&work_file, 4),
        ] {
            fs::write(path, vec![0; length]).unwrap();
        }
        let references = [retained.to_string_lossy().into_owned()];
        let usage = inspect(root, &references).unwrap();
        assert_eq!(
            (usage.bytes, usage.proxy_bytes, usage.rebuildable_bytes),
            (10, 9, 3)
        );
        assert_eq!(clear_rebuildable(root, &references).unwrap(), (1, 0));
        assert!(editable.is_file() && retained.is_file() && work_file.is_file());
        assert!(!disposable.exists());
    }
}
