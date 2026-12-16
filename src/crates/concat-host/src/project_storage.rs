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

// These locations come from local preferences, never from a project file.
// Editable media (including reversed and enhanced originals) stays with the project.
#[derive(Default, Clone)]
struct Roots {
    cache: Option<PathBuf>,
    proxy: Option<PathBuf>,
}

static ROOTS: std::sync::RwLock<Roots> = std::sync::RwLock::new(Roots {
    cache: None,
    proxy: None,
});

/// Set separate absolute roots for caches and proxies. Other values use project storage.
pub fn set_roots(cache: Option<PathBuf>, proxy: Option<PathBuf>) {
    *ROOTS.write().unwrap() = Roots {
        cache: cache.filter(|p| p.is_absolute()),
        proxy: proxy.filter(|p| p.is_absolute()),
    };
}

fn external(base: &Path, project: &Path, kind: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let canonical = project.canonicalize();
    let project = canonical.as_deref().unwrap_or(project);
    let key = Sha256::digest(project.as_os_str().as_encoded_bytes());
    base.join("BobbyCat").join(format!("{key:x}")).join(kind)
}

impl Roots {
    fn cache(&self, project: &Path) -> PathBuf {
        match &self.cache {
            Some(base) => external(base, project, "cache"),
            None => project.join("cache"),
        }
    }

    fn proxy(&self, project: &Path) -> PathBuf {
        match &self.proxy {
            Some(base) => external(base, project, "proxy"),
            None => self.cache(project).join("proxy"),
        }
    }

    fn proxy_base<'a>(&'a self, project: &'a Path) -> &'a Path {
        self.proxy
            .as_deref()
            .or(self.cache.as_deref())
            .unwrap_or(project)
    }

    fn entries(&self, project: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
        let cache = self.cache(project);
        let mut entries = files(self.cache.as_deref().unwrap_or(project), &cache, false)?;
        if self.proxy.is_some() {
            let proxy = self.proxy(project);
            if !proxy.starts_with(&cache) {
                entries.extend(files(self.proxy_base(project), &proxy, false)?);
            }
        }
        Ok(entries)
    }
}

pub fn cache_dir(project: &Path) -> PathBuf {
    ROOTS.read().unwrap().cache(project)
}

pub fn proxy_dir(project: &Path) -> PathBuf {
    ROOTS.read().unwrap().proxy(project)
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
    let roots = ROOTS.read().unwrap().clone();
    let root = roots.cache(project);
    let proxies = roots.proxy(project);
    let referenced = protected_files(project, referenced)?;
    let mut usage = CacheUsage::default();
    for (path, bytes) in roots.entries(project)? {
        usage.bytes += bytes;
        if path.starts_with(&proxies) {
            usage.proxy_bytes += bytes;
        }
        if rebuildable(&root, &proxies, &path, &referenced) {
            usage.rebuildable_bytes += bytes;
        }
    }
    Ok(usage)
}

/// Remove only files whose formats are written by the regenerable caches.
/// Enhanced and reversed media may live under this same directory.
pub fn clear_rebuildable(project: &Path, referenced: &[String]) -> Result<(usize, usize), String> {
    let roots = ROOTS.read().unwrap().clone();
    let root = roots.cache(project);
    let proxies = roots.proxy(project);
    let referenced = protected_files(project, referenced)?;
    let mut removed = 0;
    let mut skipped = 0;
    for (path, _) in roots.entries(project)? {
        if rebuildable(&root, &proxies, &path, &referenced) {
            match fs::remove_file(path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => skipped += 1,
            }
        }
    }
    Ok((removed, skipped))
}

// A pending write can finish after the user picked a different proxy folder.
pub(crate) fn adopt_if_current(project: &Path, source: &Path, target: &Path) {
    let roots = ROOTS.read().unwrap();
    if target.parent() == Some(roots.proxy(project).as_path()) {
        crate::scheduler()
            .pool()
            .adopt_proxy(source, target.to_owned());
    }
}

pub(crate) fn keep_safe_sweep_targets(
    project: &Path,
    directory: &Path,
    paths: &mut Vec<PathBuf>,
    sources: &[PathBuf],
) -> Result<(), String> {
    let roots = ROOTS.read().unwrap().clone();
    let cache = roots.cache(project);
    if project.as_os_str().is_empty() || directory != cache.join("audio") {
        paths.clear();
        return Ok(());
    }
    // Newly opened projects can have no history at all. Protect the media
    // bin and the opening copy, including sources not used by audible clips.
    let mut paths_to_keep = sources.to_vec();
    for file in [crate::projects::manifest_path(project), crate::projects::opened_copy_path(project)] {
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        let mut doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        crate::project_archive::resolve_paths(project, &mut doc)?;
        if concat_project::from_document(&doc).is_none() {
            return Err(format!("unreadable project: {}", file.display()));
        }
        for key in ["media", "fonts"] {
            if let Some(rows) = doc.get(key) {
                for row in rows.as_array().ok_or("invalid asset list")? {
                    paths_to_keep.push(PathBuf::from(row["path"].as_str().ok_or("invalid asset path")?));
                }
            }
        }
    }
    let protected = protected_files(project, paths_to_keep)?;
    let files: HashSet<_> = files(roots.cache.as_deref().unwrap_or(project), directory, false)?
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    paths.retain(|path| {
        if path.parent() != Some(directory) || !files.contains(path) {
            return false;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let key = name
            .strip_suffix(".wav")
            .or_else(|| name.strip_suffix(".wav.decoding"));
        key.is_some_and(|k| k.len() == 16 && k.bytes().all(|b| b.is_ascii_hexdigit()))
            && path.canonicalize().is_ok_and(|p| !protected.contains(&p))
    });
    Ok(())
}

fn protected_files(
    project: &Path,
    active: impl IntoIterator<Item = impl AsRef<Path>>,
) -> Result<HashSet<PathBuf>, String> {
    let mut protected = HashSet::new();
    let mut protect = |path: &Path| -> Result<(), String> {
        match path.canonicalize() {
            Ok(resolved) => {
                protected.insert(resolved);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        Ok(())
    };
    for path in active {
        protect(path.as_ref())?;
    }
    for snapshot in crate::project_history::snapshots(project)? {
        for path in snapshot.preview()?.asset_paths() {
            protect(Path::new(&path))?;
        }
    }
    Ok(protected)
}

/// Opening a project may reclaim stale proxies, never source files or
/// assets needed by a saved version. If history is unreadable, skip the sweep.
pub(crate) fn stale_proxies(
    project: &Path,
    keep: &HashSet<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let roots = ROOTS.read().unwrap().clone();
    let cache = roots.cache(project);
    let dir = roots.proxy(project);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<_> = files(roots.proxy_base(project), &dir, false)?
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| path.parent() == Some(dir.as_path()) && !keep.contains(path))
        .collect();
    if paths.is_empty() {
        return Ok(paths);
    }
    let protected = protected_files(project, keep)?;
    paths.retain(|path| rebuildable(&cache, &dir, path, &protected));
    Ok(paths)
}

fn rebuildable(root: &Path, proxies: &Path, path: &Path, protected: &HashSet<PathBuf>) -> bool {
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
    let generated = if parent == proxies {
        hex_name(".mp4")
    } else if parent == root.join("audio") {
        hex_name(".wav")
    } else if parent == root.join("art") {
        name.ends_with(".thumb.jpg") || (name.contains(".strip.") && name.ends_with(".jpg"))
    } else {
        parent == root && name == "poster.jpg"
    };
    let boundary = if parent == proxies { proxies } else { root };
    generated
        && boundary.canonicalize().is_ok_and(|root| {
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
    let relative = root.strip_prefix(project).map_err(|e| e.to_string())?;
    if canonical != project_root.join(relative)
        || (!allow_project_root && canonical == project_root)
    {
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
    fn audio_sweep_keeps_sources_and_rejects_unrelated_names_and_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        let dir = cache_dir(project).join("audio");
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("1111111111111111.wav");
        let generated = dir.join("2222222222222222.wav");
        let partial = dir.join("3333333333333333.wav.decoding");
        let mut paths = vec![
            source.clone(),
            dir.join("recording.wav"),
            dir.join("other.decoding"),
            generated.clone(),
            partial.clone(),
            project.join("4444444444444444.wav"),
        ];
        for path in &paths {
            fs::write(path, b"keep").unwrap();
        }
        keep_safe_sweep_targets(project, &dir, &mut paths, &[source]).unwrap();
        assert_eq!(paths, vec![generated, partial]);
        keep_safe_sweep_targets(Path::new(""), &dir, &mut paths, &[]).unwrap();
        assert!(paths.is_empty());
    }

    #[test]
    fn audio_sweep_protects_unplaced_assets_before_the_first_history_save() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = cache_dir(root).join("audio");
        fs::create_dir_all(&dir).unwrap();
        let active = dir.join("1111111111111111.wav");
        let opened = dir.join("2222222222222222.wav");
        let unsaved = dir.join("3333333333333333.wav");
        let stale = dir.join("4444444444444444.wav");
        let mut paths = vec![active.clone(), opened.clone(), unsaved.clone(), stale.clone()];
        for path in &paths {
            fs::write(path, b"audio").unwrap();
        }
        let settings = concat_project::DocumentSettings {
            name: "media bin".into(), width: 640, height: 360, rate_num: 30, rate_den: 1,
            canvas: concat_project::model::OPAQUE_BLACK,
        };
        let mut doc = concat_project::Editor::with_video(settings.video()).to_document(&settings);
        for (file, source) in [(crate::projects::manifest_path(root), active),
                               (crate::projects::opened_copy_path(root), opened)] {
            doc["media"] = serde_json::json!([{
                "id":"m1", "name":"recording.wav", "kind":"audio", "duration":2.0,
                "path":source.strip_prefix(root).unwrap(), "hasAudio":true
            }]);
            fs::write(file, serde_json::to_vec(&doc).unwrap()).unwrap();
        }
        assert!(crate::project_history::snapshots(root).unwrap().is_empty());
        keep_safe_sweep_targets(root, &dir, &mut paths, &[unsaved]).unwrap();
        assert_eq!(paths, vec![stale]);
        fs::write(crate::projects::opened_copy_path(root), b"{").unwrap();
        assert!(keep_safe_sweep_targets(root, &dir, &mut paths, &[]).is_err());
    }

    #[test]
    fn configured_locations_are_isolated_per_project_and_inspected_together() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let roots = Roots {
            cache: Some(tmp.path().join("thumbs")),
            proxy: Some(tmp.path().join("video")),
        };
        let cache = roots.cache(&a);
        let proxy = roots.proxy(&a);
        assert_ne!(cache, roots.cache(&b));
        assert_ne!(proxy, roots.proxy(&b));
        assert_ne!(cache.join("proxy"), proxy);
        assert_eq!(
            Roots {
                cache: roots.cache.clone(),
                proxy: None
            }
            .proxy(&a),
            cache.join("proxy")
        );
        for dir in [&cache, &proxy, &roots.proxy(&b)] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(cache.join("poster.jpg"), b"art").unwrap();
        let path = proxy.join("1111111111111111.mp4");
        fs::write(&path, b"proxy").unwrap();
        fs::write(roots.proxy(&b).join("2222222222222222.mp4"), b"other").unwrap();
        let rows = roots.entries(&a).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().map(|(_, size)| size).sum::<u64>(), 8);
        assert!(rebuildable(&cache, &proxy, &path, &HashSet::new()));
        let keep = HashSet::from([path.canonicalize().unwrap()]);
        assert!(!rebuildable(&cache, &proxy, &path, &keep));
    }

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
