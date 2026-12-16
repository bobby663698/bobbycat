// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install a local plugin as data. The operator grants execution separately.
use std::{fs, path::Path};

use super::{MANIFEST, Manifest};

fn ensure_plain(path: &Path) -> Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("插件目录不支持重解析点".into());
        }
    }
    if meta.is_symlink() || !(meta.is_file() || meta.is_dir()) {
        return Err("插件仅支持普通文件与目录".into());
    }
    Ok(meta)
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), String> {
    for entry in fs::read_dir(source).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let dst = target.join(entry.file_name());
        let meta = ensure_plain(&path)?;
        if meta.is_dir() {
            fs::create_dir(&dst).map_err(|e| e.to_string())?;
            copy_tree(&path, &dst)?;
        } else {
            fs::copy(&path, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn manifest(dir: &Path) -> Result<Manifest, String> {
    let file = dir.join(MANIFEST);
    if !ensure_plain(&file)?.is_file() {
        return Err("请选择插件目录".into());
    }
    let raw = fs::read_to_string(file).map_err(|e| e.to_string())?;
    Manifest::load(&raw).map_err(|err| err.message())
}

pub(super) fn install(root: &Path, selected: &Path, update: &str) -> Result<String, String> {
    ensure_plain(selected)?;
    let source = selected.canonicalize().map_err(|e| e.to_string())?;
    let plugin = manifest(&source)?;
    if !update.is_empty() && plugin.name != update {
        return Err("请选择同一插件的新版目录".into());
    }
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    ensure_plain(root)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let data = root.parent().ok_or("插件目录无效")?;
    if source.starts_with(&root) || data.starts_with(&source) {
        return Err("请选择独立的插件来源文件夹".into());
    }
    let dest = root.join(&plugin.name);
    if update.is_empty() {
        if dest.try_exists().map_err(|e| e.to_string())? {
            return Err("已有同名插件。请在原插件上选择更新。".into());
        }
    } else {
        ensure_plain(&dest)?;
        let previous = manifest(&dest)?;
        if previous.name != plugin.name || previous.version == plugin.version {
            return Err("更新必须是同一插件的不同版本".into());
        }
    }
    let staged = tempfile::tempdir_in(data).map_err(|e| e.to_string())?;
    if staged.path().starts_with(&source) {
        return Err("请选择独立的来源目录".into());
    }
    copy_tree(&source, staged.path())?;
    let copy = manifest(staged.path())?;
    if copy.name != plugin.name || copy.version != plugin.version {
        return Err("复制时插件清单已变化，请重试".into());
    }
    // Keep the old directory outside the scan root, including any user data.
    let backup = if update.is_empty() {
        None
    } else {
        let backup = tempfile::Builder::new()
            .prefix("plugin-backup-")
            .tempdir_in(data)
            .map_err(|e| e.to_string())?;
        let saved = backup.path().join(update);
        fs::rename(&dest, &saved).map_err(|e| e.to_string())?;
        let _ = backup.keep();
        Some(saved)
    };
    if let Err(error) = fs::rename(staged.path(), &dest) {
        if let Some(saved) = backup {
            fs::rename(&saved, &dest)
                .map_err(|_| format!("更新失败，原版位于 {}", saved.display()))?;
        }
        return Err(error.to_string());
    }
    Ok(plugin.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_update_is_explicit_and_retains_old_user_data() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("plugins");
        let source = tempfile::tempdir().unwrap();
        let write = |name: &str, version: &str| {
            let raw = serde_json::json!({
                "name":name, "version":version, "api":"1",
                "entry":{"kind":"process","command":"not-executed"}
            });
            fs::write(source.path().join(MANIFEST), raw.to_string()).unwrap();
        };
        write("../bad", "1.0.0");
        assert!(install(&root, source.path(), "").is_err());
        write("bc.sample", "1.0.0");
        let id = install(&root, source.path(), "").unwrap();
        let dir = root.join(&id);
        fs::write(dir.join("user.txt"), "notes").unwrap();
        assert!(install(&root, source.path(), "").is_err());
        assert!(install(&root, source.path(), &id).is_err());
        write("bc.sample", "1.1.0");
        assert!(install(&root, source.path(), "bc.other").is_err());
        install(&root, source.path(), &id).unwrap();
        assert_eq!(manifest(&dir).unwrap().version, "1.1.0");
        assert!(fs::read_dir(data.path()).unwrap().flatten().any(|d| {
            d.file_name()
                .to_string_lossy()
                .starts_with("plugin-backup-")
                && d.path().join("bc.sample/user.txt").is_file()
        }));
    }
}
