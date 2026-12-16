// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Makes a project folder that opens with its own copies of the files it uses.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use concat_project::model::Background;
use concat_vision::store::ARCHIVE_ASSETS_DIR;
use serde_json::Value;

use crate::projects;

mod dependencies;

const PORTABLE: &str = "portableArchive";

struct CopyFile {
    source: PathBuf,
    relative: PathBuf,
}

/// Public attribution fields from a local community download. This does
/// not grant redistribution rights or verify the downloaded file's bytes.
pub fn community_credit(path: &Path) -> Option<Value> {
    dependencies::community_credit(path)
}

/// Saves an editable archive of the current snapshot to a new project folder.
/// The destination's parent must already exist. The source and any existing
/// destination are left untouched.
pub fn create(source: &Path, document: &Value, destination: &Path) -> Result<(), String> {
    let source = std::path::absolute(source)
        .map_err(|error| format!("could not resolve {}: {error}", source.display()))?;
    let destination = new_destination(&source, destination)?;
    let (mut document, files) = plan(&source, document)?;
    document[PORTABLE] = Value::Bool(true);
    write_archive(&destination, document, files)
}

fn write_archive(destination: &Path, mut document: Value, files: Vec<CopyFile>) -> Result<(), String> {
    // Reserve the destination atomically. The manifest (which makes it a
    // project) is written last, after all of its referenced files are present.
    fs::create_dir(destination)
        .map_err(|error| format!("could not create {}: {error}", destination.display()))?;
    let result = copy_files(destination, &files)
        .and_then(|list| dependencies::write(destination, &mut document, &files, list))
        .and_then(|()| projects::save(&destination.to_string_lossy(), &document));
    match result {
        Ok(()) => Ok(()),
        Err(error) => match fs::remove_dir_all(destination) {
            Ok(()) => Err(error),
            Err(cleanup) => Err(format!(
                "{error}\ncould not remove the unfinished folder {}: {cleanup}",
                destination.display()
            )),
        },
    }
}

fn new_destination(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    let source = fs::canonicalize(source)
        .map_err(|error| format!("could not resolve {}: {error}", source.display()))?;
    let name = destination
        .file_name()
        .ok_or_else(|| format!("choose a new folder name for {}", destination.display()))?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)
        .map_err(|error| format!("could not resolve {}: {error}", parent.display()))?;
    if parent.ancestors().any(|ancestor| {
        ancestor == source
            || (cfg!(windows)
                && ancestor
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&source.to_string_lossy()))
    }) {
        return Err("choose an archive folder outside the source project".to_owned());
    }

    // Canonicalize the parent, not the new child, so the only path that can
    // be removed on failure is the fresh directory reserved in create().
    let destination = parent.join(name);
    match fs::symlink_metadata(&destination) {
        Ok(_) => Err(format!("{} already exists", destination.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(destination),
        Err(error) => Err(format!(
            "could not check {}: {error}",
            destination.display()
        )),
    }
}

fn plan(source: &Path, document: &Value) -> Result<(Value, Vec<CopyFile>), String> {
    let mut archived = document.clone();
    resolve_paths(source, &mut archived)?;
    let project = concat_project::from_document(&archived)
        .ok_or_else(|| "the open project is not a document this build can archive".to_owned())?;
    if !project.unread_summary().is_empty() {
        return Err("the project contains unreadable parts; open it with a compatible BobbyCat before archiving"
            .to_owned());
    }

    let mut used = HashSet::new();
    // A background or the original media can reappear while editing.
    for timeline in &project.timelines {
        if let Background::Image { media_id } = &timeline.background {
            used.insert(media_id.as_str());
        }
        for clip in &timeline.clips {
            if !clip.media_id.is_empty() {
                used.insert(clip.media_id.as_str());
            }
            if let Some(rendered) = clip.clap_media(&project) {
                used.insert(rendered.id.as_str());
            }
            if let Some(enhanced) = &clip.enhanced {
                used.insert(enhanced.original.as_str());
                used.insert(enhanced.copy.as_str());
            }
            if let Some(Background::Image { media_id }) = &clip.background {
                used.insert(media_id.as_str());
            }
        }
    }

    let mut missing: Vec<_> = used
        .iter()
        .filter(|id| project.media_by_id(id).is_none())
        .map(|id| format!("missing media reference {id}"))
        .collect();
    missing.sort();
    if let Some(media) = archived.get_mut("media").and_then(Value::as_array_mut) {
        media.retain(|item| item["id"].as_str().is_some_and(|id| used.contains(id)));
    }

    if dependencies::contains_credentials(&archived) {
        return Err("工程含访问凭据，请先移除密钥或认证信息再归档。".into());
    }

    let mut files = Vec::new();
    let mut paths = HashMap::new();
    for_each_asset(&mut archived, |field, item| {
        let Some(path) = item.get("path").and_then(Value::as_str) else {
            let name = item
                .get(if field == "media" { "id" } else { "family" })
                .and_then(Value::as_str)
                .unwrap_or(field);
            missing.push(format!("{name}: no file path"));
            return;
        };
        let source_path = Path::new(path);
        let name = source_path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let extension = source_path.extension().and_then(|s| s.to_str()).unwrap_or_default();
        let filename = name.to_ascii_lowercase();
        if filename.starts_with(".env")
            || matches!(filename.as_str(),
                ".netrc" | ".npmrc" | "id_rsa" | "id_ecdsa" | "id_ed25519" | "credentials")
            || matches!(
                extension.to_ascii_lowercase().as_str(),
                "env" | "key" | "pem" | "ppk" | "p12" | "pfx" | "json" | "toml" | "ini"
                    | "yaml" | "yml" | "config" | "xml" | "db" | "exe" | "dll" | "clap"
            )
        {
            missing.push(format!("{} · 配置、凭据或插件文件不能作为工程素材打包", asset_label(field, item)));
            return;
        }
        if dependencies::restricted(item) || dependencies::restricted(&item["community"]) {
            missing.push(format!("{} · 来源明确禁止再分发", asset_label(field, item)));
            return;
        }
        let base = match fs::metadata(source_path) {
            Ok(metadata) if metadata.is_file() => source_path
                .file_name()
                .map(|name| projects::folder_name(&name.to_string_lossy())),
            Ok(_) => {
                missing.push(format!(
                    "{} ({path}): expected a file",
                    asset_label(field, item)
                ));
                return;
            }
            Err(error) => {
                missing.push(format!("{} ({path}): {error}", asset_label(field, item)));
                return;
            }
        };
        let base = base.unwrap_or_else(|| "file".to_owned());
        let relative = format!("{ARCHIVE_ASSETS_DIR}/{}-{base}", files.len() + 1);
        files.push(CopyFile {
            source: source_path.to_path_buf(),
            relative: PathBuf::from(&relative),
        });
        if field == "media"
            && let Some(id) = item["id"].as_str()
        {
            paths.insert(id.to_owned(), relative.clone());
            if let Some(item) = item.as_object_mut() {
                item.remove("missing");
            }
        }
        item["path"] = Value::String(relative);
    });
    if !missing.is_empty() {
        return Err(format!(
            "Archive files are unavailable:\n{}",
            missing.join("\n")
        ));
    }

    let mut caches = HashSet::new();
    for clip in project
        .timelines
        .iter()
        .flat_map(|timeline| &timeline.clips)
    {
        let media_ids = std::iter::once(clip.media_id.as_str()).chain(
            clip.enhanced
                .iter()
                .flat_map(|entry| [entry.original.as_str(), entry.copy.as_str()]),
        );
        for media_id in media_ids {
            let Some(media) = project.media_by_id(media_id) else {
                continue;
            };
            let Some(relative) = paths.get(media_id) else {
                continue;
            };
            // Compute the destination key using the source root as a stand-in.
            // The archive-relative media key is identical under any root.
            let bundled = source.join(relative);
            let bundled = bundled.to_string_lossy();
            let mut include = |old: PathBuf, new: PathBuf| -> Result<(), String> {
                if caches.insert(new.clone()) {
                    let relative = new
                        .strip_prefix(source)
                        .expect("project cache under its root");
                    collect_cache(&old, relative, &mut files)?;
                }
                Ok(())
            };
            if let Some(cutout) = &clip.cutout {
                include(
                    concat_vision::mask_dir(source, &media.path, cutout.subject),
                    concat_vision::mask_dir(source, &bundled, cutout.subject),
                )?;
            }
            if clip.stabilize.is_some() {
                include(
                    concat_vision::stabilize::motion_dir(source, &media.path),
                    concat_vision::stabilize::motion_dir(source, &bundled),
                )?;
            }
            if let Some(mix) = &clip.voice {
                include(
                    concat_export::voice_stems_dir(
                        source,
                        &media.path,
                        clip.audio_stream,
                        mix.kind,
                    ),
                    concat_export::voice_stems_dir(source, &bundled, clip.audio_stream, mix.kind),
                )?;
            }
        }
    }

    Ok((archived, files))
}

/// Analysis may not yet exist for an edit. Copy exactly the assets already
/// used by the renderer, including the smart brush subdirectories.
fn collect_cache(source: &Path, relative: &Path, files: &mut Vec<CopyFile>) -> Result<(), String> {
    let kind = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not read {}: {error}", source.display())),
    };
    if kind.is_file() {
        // Do not bring along unrelated files left next to the renderer's caches.
        let name = source.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        if !matches!(name, "model" | "motion" | "voice.wav" | "rest.wav")
            && !name.strip_suffix(".png").is_some_and(|n| n.parse::<u64>().is_ok())
        {
            return Ok(());
        }
        files.push(CopyFile {
            source: source.to_path_buf(),
            relative: relative.to_path_buf(),
        });
    } else if kind.is_dir() {
        let entries = fs::read_dir(source)
            .map_err(|error| format!("could not list {}: {error}", source.display()))?;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("could not list {}: {error}", source.display()))?;
            collect_cache(&entry.path(), &relative.join(entry.file_name()), files)?;
        }
    } else {
        return Err(format!("unsupported cache entry {}", source.display()));
    }
    Ok(())
}

fn copy_files(destination: &Path, files: &[CopyFile]) -> Result<Vec<Value>, String> {
    let mut list = Vec::with_capacity(files.len());
    for file in files {
        let target = destination.join(&file.relative);
        let parent = target.parent().expect("archive file under its root");
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        let entry = dependencies::copy(&file.source, &target, &file.relative).map_err(|error| {
            format!(
                "could not copy {} to {}: {error}",
                file.source.display(),
                target.display()
            )
        })?;
        list.push(entry);
    }
    Ok(list)
}

fn asset_label<'a>(field: &'a str, item: &'a Value) -> &'a str {
    item.get("name")
        .or_else(|| item.get("family"))
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
        .unwrap_or(field)
}

fn for_each_asset(document: &mut Value, mut visit: impl FnMut(&str, &mut Value)) {
    for field in ["media", "fonts"] {
        if let Some(items) = document.get_mut(field).and_then(Value::as_array_mut) {
            for item in items.iter_mut().filter(|item| item.is_object()) {
                visit(field, item);
            }
        }
    }
}

fn change_paths(document: &mut Value, mut change: impl FnMut(&Path) -> Option<String>) {
    for_each_asset(document, |_, item| {
        if let Some(path) = item.get("path").and_then(Value::as_str)
            && !path.is_empty()
            && let Some(rewritten) = change(Path::new(path))
        {
            item["path"] = Value::String(rewritten);
        }
    });
}

/// Readers and decoders keep using absolute paths inside a session.
pub(crate) fn resolve_paths(root: &Path, document: &mut Value) -> Result<(), String> {
    let root = std::path::absolute(root)
        .map_err(|error| format!("could not resolve {}: {error}", root.display()))?;
    change_paths(document, |path| {
        path.components()
            .all(|part| {
                matches!(
                    part,
                    Component::Normal(_) | Component::CurDir | Component::ParentDir
                )
            })
            .then(|| root.join(path).to_string_lossy().into_owned())
    });
    Ok(())
}

/// A save keeps archived files relative but leaves newly linked external
/// files alone until the user explicitly archives the edited project again.
pub(crate) fn paths_for_save<'a>(root: &Path, document: &'a Value) -> Cow<'a, Value> {
    if document.get(PORTABLE) != Some(&Value::Bool(true)) {
        return Cow::Borrowed(document);
    }
    let Ok(root) = std::path::absolute(root) else {
        return Cow::Borrowed(document);
    };
    let mut document = document.clone();
    change_paths(&mut document, |path| {
        path.strip_prefix(&root)
            .ok()
            .filter(|relative| relative.starts_with(ARCHIVE_ASSETS_DIR))
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
    });
    Cow::Owned(document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{
        Clip, ClipKind, CustomFont, Cutout, CutoutMode, Enhanced, MediaItem, MediaKind, Project,
        Stabilize, Subject, VoiceMix,
    };
    use concat_project::{DocumentSettings, to_document};
    use concat_vision::{Mask, MaskStore, stabilize::Motion};
    use std::sync::Arc;

    fn settings() -> DocumentSettings {
        DocumentSettings {
            name: "访谈".into(),
            width: 1280,
            height: 720,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn media(id: &str, path: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            name: id.into(),
            path: path.into(),
            kind: MediaKind::Video,
            duration: Some(10.0),
            has_audio: true,
            ..MediaItem::default()
        }
    }

    fn one_asset(path: &str) -> Value {
        let mut project = Project::default();
        project.media.push(media("m1", path));
        let track = project.active().tracks[0].id.clone();
        let mut clip = Clip::blank("c1", track, ClipKind::Video, "sample", 0.0, 2.0);
        clip.media_id = "m1".into();
        project.active_mut().clips.push(Arc::new(clip));
        to_document(&settings(), &project)
    }

    fn inventory(folder: &Path) -> Value {
        serde_json::from_slice(&fs::read(folder.join(dependencies::INVENTORY)).unwrap()).unwrap()
    }

    #[test]
    fn creator_download_retains_only_verified_receipts_after_a_move_and_rearchive() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let asset = "bobbycat-community/creator-alice/bobbycat-sample/sub/movie.mp4";
        let receipt =
            source.join("bobbycat-community/creator-alice/bobbycat-sample/community.json");
        write(&source.join(asset), b"film");
        write(&receipt, br#"{"source":"https://openfilm.dev/v1/community/films/alice/sample","credit":"Alice","license":"CC-BY-4.0","apiKey":"not-for-transfer"}"#);
        let public = community_credit(&source.join(asset)).unwrap();
        assert_eq!(public["credit"], "Alice");
        assert_eq!(public.as_object().unwrap().len(), 3);
        let first = tmp.path().join("copy");
        create(&source, &one_asset(asset), &first).unwrap();
        let moved = tmp.path().join("moved");
        fs::rename(first, &moved).unwrap();
        let mut document = projects::read_document(&moved.to_string_lossy())
            .unwrap()
            .unwrap();
        let file = inventory(&moved)["files"][0].clone();
        assert_eq!(document["media"][0]["community"]["sha256"], file["sha256"]);
        assert!(!document.to_string().contains("not-for-transfer"));
        let second = tmp.path().join("copy2");
        create(&moved, &document, &second).unwrap();
        assert_eq!(inventory(&second)["files"][0]["community"], public);

        // A pre-upgrade archive has only a dependency report. Its paths must
        // match literally and must never be resolved as filenames.
        document["media"][0]
            .as_object_mut()
            .unwrap()
            .remove("community");
        let legacy = tmp.path().join("legacy");
        create(&moved, &document, &legacy).unwrap();
        assert_eq!(inventory(&legacy)["files"][0]["community"], public);
        write(
            Path::new(document["media"][0]["path"].as_str().unwrap()),
            b"replacement",
        );
        let stale = tmp.path().join("stale");
        create(&moved, &document, &stale).unwrap();
        assert_eq!(
            inventory(&stale)["missingCommunityCredits"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let mut forged = inventory(&moved);
        forged["files"][0]["path"] = serde_json::json!("../archive-assets/1-movie.mp4");
        write(
            &moved.join(dependencies::INVENTORY),
            &serde_json::to_vec(&forged).unwrap(),
        );
        let untrusted = tmp.path().join("untrusted");
        create(&moved, &document, &untrusted).unwrap();
        assert!(inventory(&untrusted)["files"][0].get("community").is_none());
    }

    #[test]
    fn transfer_refuses_private_configuration_or_explicit_restrictions_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let destination = tmp.path().join("destination");
        write(&source.join("agent.json"), b"private");
        write(&source.join("frame.mp4"), b"video");
        let mut secret = one_asset("frame.mp4");
        secret["extraConfig"] = serde_json::json!({"api_key": "private-value"});
        let mut denied = one_asset("frame.mp4");
        denied["media"][0]["redistributable"] = Value::Bool(false);
        for document in [one_asset("agent.json"), secret, denied] {
            let message = create(&source, &document, &destination).unwrap_err();
            assert!(!message.contains("private-value"));
            assert!(!destination.exists());
        }
        let asset = "bobbycat-community/creator-alice/bobbycat-sample/frame.mp4";
        write(&source.join(asset), b"video");
        let receipt =
            source.join("bobbycat-community/creator-alice/bobbycat-sample/community.json");
        write(&receipt, br#"{"source":"https://openfilm.dev/v1/community/films/alice/sample?token=hidden","credit":"Alice"}"#);
        assert!(community_credit(&source.join(asset)).is_none());
        write(&receipt, br#"{"source":"https://openfilm.dev/v1/community/films/alice/sample","allowRedistribution":false}"#);
        assert_eq!(
            community_credit(&source.join(asset)).unwrap()["redistributable"],
            false
        );
        assert!(create(&source, &one_asset(asset), &destination).is_err());
        assert!(!destination.exists());
    }

    #[test]
    fn inventory_checks_visible_manual_fonts_plugins_and_renamed_bundled_audio() {
        use concat_project::model::TextStyle;

        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("project");
        let destination = tmp.path().join("destination");
        write(
            &source.join("renamed.ogg"),
            include_bytes!("../../../../assets/audio/community/kenney-interface-back-001.ogg"),
        );
        let mut project = Project::default();
        let mut audio = media("m1", "renamed.ogg");
        audio.kind = MediaKind::Audio;
        project.media.push(audio);
        let lane = project.active().tracks[0].id.clone();
        let mut clip = Clip::blank("c1", &lane, ClipKind::Audio, "audio", 0.0, 0.06);
        clip.media_id = "m1".into();
        let mut title = Clip::blank("c2", &lane, ClipKind::Text, "title", 0.1, 1.0);
        title.text = Some(TextStyle {
            content: "Subtitle".into(),
            ..Default::default()
        });
        title
            .video_effects
            .push(serde_json::from_value(serde_json::json!({"id":"frei0r.example"})).unwrap());
        project
            .active_mut()
            .clips
            .extend([Arc::new(clip), Arc::new(title)]);
        let mut document = to_document(&settings(), &project);
        document["overrides"] =
            serde_json::json!([{"at":"c2","style":{"fontFamily":"Manual Font"}}]);
        create(&source, &document, &destination).unwrap();
        let report = inventory(&destination);
        assert_eq!(report["files"][0]["bundledSound"]["license"], "CC0-1.0");
        assert_eq!(report["verifyFonts"][0], "Manual Font");
        assert_eq!(report["verifyPlugins"][0], "frei0r.example");
        assert!(
            report["reviewRedistribution"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let mut session = crate::Session::open(&destination.to_string_lossy(), settings()).unwrap();
        let mut changed = session.project().active().clip("c2").unwrap().clone();
        changed.text.as_mut().unwrap().content = "Revised".into();
        session.record_manual(&changed, false).unwrap();
        session.save(None).unwrap();
        drop(session);
        let reopened = crate::Session::open(&destination.to_string_lossy(), settings()).unwrap();
        let text = reopened
            .project()
            .active()
            .clip("c2")
            .unwrap()
            .text
            .as_ref()
            .unwrap();
        assert_eq!(text.content, "Revised");
        assert_eq!(text.font_family, "Manual Font");
        assert!(reopened.project().missing_media().is_empty());
    }

    #[test]
    fn inventory_distinguishes_files_from_dependencies_to_review() {
        use concat_project::model::TextStyle;
        use sha2::{Digest, Sha256};

        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("project");
        let asset = "bobbycat-community/bobbycat-sample/sub/movie.mp4";
        let receipt = source.join("bobbycat-community/bobbycat-sample/community.json");
        write(&source.join(asset), b"sample");
        write(&receipt, br#"{"source":"https://openfilm.dev/v1/community/films/a/sample","credit":"creator","license":"CC0-1.0","other":"not for transfer"}"#);
        let mut project = Project::default();
        project.media.push(media("m1", asset));
        let track = project.active().tracks[0].id.clone();
        let mut clip = Clip::blank("c1", &track, ClipKind::Video, "video", 0.0, 2.0);
        clip.media_id = "m1".into();
        clip.video_effects
            .push(serde_json::from_value(serde_json::json!({"id":"test.effect"})).unwrap());
        let mut title = Clip::blank("c2", &track, ClipKind::Text, "title", 2.0, 1.0);
        title.text = Some(TextStyle {
            font_family: "External Font".into(),
            ..TextStyle::default()
        });
        project
            .active_mut()
            .clips
            .extend([Arc::new(clip), Arc::new(title)]);
        let document = to_document(&settings(), &project);
        let archive = scratch.path().join("copy");
        create(&source, &document, &archive).unwrap();
        let report = |dir: &Path| -> Value {
            serde_json::from_slice(&fs::read(dir.join(dependencies::INVENTORY)).unwrap()).unwrap()
        };
        let result = report(&archive);
        let file = &result["files"][0];
        assert_eq!(file["sha256"], format!("{:x}", Sha256::digest(b"sample")));
        assert_eq!(file["bytes"], 6);
        assert_eq!(file["path"], "archive-assets/1-movie.mp4");
        assert_eq!(file["community"]["credit"], "creator");
        assert_eq!(file["community"]["license"], "CC0-1.0");
        assert!(file["community"].get("other").is_none());
        assert_eq!(result["verifyFonts"][0], "External Font");
        assert_eq!(result["verifyEffects"][0][1], "test.effect");
        assert!(
            result["missingCommunityCredits"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        let other = scratch.path().join("copy2");
        fs::remove_file(receipt).unwrap();
        create(&source, &document, &other).unwrap();
        assert_eq!(report(&other)["missingCommunityCredits"][0], file["path"]);
    }

    #[test]
    fn clap_audio_selection_survives_undo_reopen_and_archive() {
        use concat_media::audio::{MIX_RATE, mix_pcm};
        use concat_project::{Command, Editor};

        fn wave(sample: i16) -> Vec<u8> {
            let bytes = MIX_RATE * 4;
            let mut wave = b"RIFF".to_vec();
            wave.extend((36 + bytes).to_le_bytes());
            wave.extend(b"WAVEfmt ");
            wave.extend(16_u32.to_le_bytes());
            wave.extend(1_u16.to_le_bytes());
            wave.extend(2_u16.to_le_bytes());
            wave.extend(MIX_RATE.to_le_bytes());
            wave.extend((MIX_RATE * 4).to_le_bytes());
            wave.extend(4_u16.to_le_bytes());
            wave.extend(16_u16.to_le_bytes());
            wave.extend(b"data");
            wave.extend(bytes.to_le_bytes());
            for _ in 0..MIX_RATE * 2 {
                wave.extend(sample.to_le_bytes());
            }
            wave
        }

        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path().join("open");
        let dry = folder.join("source.wav");
        let wet = folder.join("audio/clap/gain.wav");
        write(&dry, &wave(8192));
        write(&wet, &wave(4096));
        let mut editor = Editor::new();
        let source = crate::media::probe(&dry.to_string_lossy()).unwrap().to_new_media();
        let audio = Command::AddMedia { item: source };
        let original = editor.apply(audio).unwrap().created_id.unwrap();
        let clip = Command::AddClip {
            media_id: original.clone(),
            track_id: editor.project().active().tracks[0].id.to_owned(),
            start: 0.0,
            ripple: false,
        };
        let clip_id = editor.apply(clip).unwrap().created_id.unwrap();
        let clip_before = editor.project().active().clip(&clip_id).unwrap().clone();
        let mut processed = crate::media::probe(&wet.to_string_lossy()).unwrap().to_new_media();
        processed.origin = Some(concat_project::model::MediaOrigin::Processed);
        let apply = Command::RenderClipClap {
            clip_id: clip_id.clone(), item: processed,
            plugin_id: "org.bobbycat.gain".into(), parameters: [(29, 0.5)].into(), render_id: "render-gain".into(),
        };
        let render_peak = |project: &Project| -> i16 {
            let clips = concat_export::flatten::flatten_timeline(project, None);
            let mut peak = 0_i16;
            mix_pcm(&concat_export::audio_pieces(&clips[0]), &[], 0.0, 0.8, |bytes| {
                for sample in bytes.chunks_exact(2) {
                    peak = peak.max(i16::from_le_bytes([sample[0], sample[1]]));
                }
                Ok(())
            }).unwrap();
            peak
        };
        let dry_peak = render_peak(editor.project());
        assert!(editor.apply(apply.clone()).unwrap().applied);
        let processed_peak = render_peak(editor.project());
        assert!(dry_peak > 4000 && (i32::from(dry_peak) - i32::from(processed_peak) * 2).abs() <= 6);
        let clip = editor.project().active().clip(&clip_id).unwrap();
        assert_eq!((clip.media_id.as_str(), clip.source_start, clip.duration),
            (original.as_str(), clip_before.source_start, clip_before.duration));

        let flag = Command::BypassClipClap { clip_id: clip_id.clone(), bypassed: true };
        assert!(editor.apply(flag).unwrap().applied);
        assert_eq!(render_peak(editor.project()), dry_peak);
        assert!(editor.undo());
        assert_eq!(render_peak(editor.project()), processed_peak);
        assert!(editor.undo());
        assert_eq!(*editor.project().active().clip(&clip_id).unwrap(), clip_before);
        assert!(editor.apply(apply).unwrap().applied);
        assert!(editor.apply(Command::BypassClipClap { clip_id: clip_id.clone(), bypassed: true }).unwrap().applied);

        let archived = fixture.path().join("archive");
        create(&folder, &editor.to_document(&settings()), &archived).unwrap();
        let document = projects::read_document(&archived.to_string_lossy()).unwrap().unwrap();
        let mut reopened = Editor::from_document(&document).unwrap();
        let clip = reopened.project().active().clip(&clip_id).unwrap();
        let effect = clip.clap_audio().unwrap();
        assert!(effect.bypassed);
        assert_eq!(effect.parameters[&29], 0.5);
        assert_eq!(reopened.project().media.len(), 2);
        assert_eq!(render_peak(reopened.project()), dry_peak);
        assert!(reopened.apply(Command::BypassClipClap { clip_id, bypassed: false }).unwrap().applied);
        assert_eq!(render_peak(reopened.project()), processed_peak);
    }

    #[test]
    fn moving_and_saving_an_archive_keeps_media_and_render_assets() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("原工程");
        let original = scratch.path().join("源").join("同名.mp4");
        let enhanced = source.join("处理/同名.mp4");
        let font = source.join("字体/标题.ttf");
        write(&original, b"raw");
        write(&enhanced, b"enhanced");
        write(&font, b"custom font");
        let original_path = original.to_string_lossy();

        let mut project = Project::default();
        project.media.push(media("m1", &original_path));
        project.media.push(media("m2", "处理/同名.mp4"));
        project.media.push(media("m3", "unused-offline.mp4"));
        project.fonts.push(CustomFont {
            family: "标题".into(),
            path: "字体/标题.ttf".into(),
        });
        let track = project.active().tracks[0].id.clone();
        let mut clip = Clip::blank("c1", &track, ClipKind::Video, "采访", 0.0, 2.0);
        clip.media_id = "m1".into();
        clip.enhanced = Some(Enhanced {
            original: "m1".into(),
            copy: "m2".into(),
            on: false,
            offset: 0.0,
        });
        clip.cutout = Some(Cutout {
            mode: CutoutMode::Auto,
            subject: Subject::Person,
            feather: 0.0,
            strokes: Vec::new(),
        });
        clip.stabilize = Some(Stabilize::default());
        clip.voice = Some(VoiceMix::KEEP_VOICE);
        project.active_mut().clips.push(Arc::new(clip));

        let mask_dir = concat_vision::mask_dir(&source, &original_path, Subject::Person);
        let mask = Mask::filled(4, 4, 255);
        MaskStore::open(&mask_dir).put(0, &mask).unwrap();
        let motion_dir = concat_vision::stabilize::motion_dir(&source, &original_path);
        let motion = Motion {
            aspect: 1.0,
            ..Motion::default()
        };
        motion.write(&motion_dir).unwrap();
        let stems =
            concat_export::voice_stems_dir(&source, &original_path, None, Default::default());
        write(&stems.join("voice.wav"), b"isolated");
        write(&stems.join("rest.wav"), b"background");

        let manifest = projects::manifest_path(&source);
        let document = to_document(&settings(), &project);
        projects::save(&source.to_string_lossy(), &document).unwrap();
        let original_manifest = fs::read(&manifest).unwrap();
        let archive = scratch.path().join("归档");
        create(&source, &document, &archive).unwrap();
        assert_eq!(fs::read(&manifest).unwrap(), original_manifest);
        assert_eq!(fs::read(&original).unwrap(), b"raw");

        let moved = scratch.path().join("新位置");
        fs::rename(&archive, &moved).unwrap();
        let mut session = crate::Session::open(&moved.to_string_lossy(), settings()).unwrap();
        let project = session.project();
        assert!(project.missing_media().is_empty());
        assert_eq!(project.media.len(), 2, "the unused bin item was omitted");
        assert_ne!(project.media[0].path, project.media[1].path);
        assert_eq!(fs::read(&project.media[0].path).unwrap(), b"raw");
        assert_eq!(fs::read(&project.media[1].path).unwrap(), b"enhanced");
        assert_eq!(fs::read(&project.fonts[0].path).unwrap(), b"custom font");
        assert!(
            project
                .media
                .iter()
                .all(|item| Path::new(&item.path).starts_with(&moved))
        );

        let flattened = session.flattened_clips();
        let rendered = flattened
            .iter()
            .find(|clip| clip.path == project.media[0].path)
            .unwrap();
        assert_eq!(
            MaskStore::open(Path::new(&rendered.mask_dir))
                .mask_at(0.0)
                .as_deref(),
            Some(&mask)
        );
        assert_eq!(
            Motion::read(Path::new(&rendered.motion_dir)).as_deref(),
            Some(&motion)
        );
        let voice = rendered.voice.as_ref().unwrap();
        assert_eq!(fs::read(&voice.voice).unwrap(), b"isolated");
        assert_eq!(fs::read(&voice.rest).unwrap(), b"background");

        session.save(Some("带走的副本")).unwrap();
        drop(session);
        let saved: Value =
            serde_json::from_slice(&fs::read(projects::manifest_path(&moved)).unwrap()).unwrap();
        assert_eq!(saved["name"], "带走的副本");
        for item in saved["media"]
            .as_array()
            .unwrap()
            .iter()
            .chain(saved["fonts"].as_array().unwrap())
        {
            let path = item["path"].as_str().unwrap();
            assert!(Path::new(path).starts_with(ARCHIVE_ASSETS_DIR));
        }
        let moved_again = scratch.path().join("第二个位置");
        fs::rename(&moved, &moved_again).unwrap();
        let reopened = crate::Session::open(&moved_again.to_string_lossy(), settings()).unwrap();
        assert!(reopened.project().missing_media().is_empty());
        let flattened = reopened.flattened_clips();
        assert!(flattened.iter().any(|clip| {
            MaskStore::open(Path::new(&clip.mask_dir))
                .mask_at(0.0)
                .as_deref()
                == Some(&mask)
        }));
    }

    #[test]
    fn cache_keys_accept_relative_project_locations_and_keep_external_keys() {
        use concat_vision::store::media_cache_hash;

        let relative = Path::new("归档");
        let root = std::path::absolute(relative).unwrap();
        let archive_media = root.join(ARCHIVE_ASSETS_DIR).join("1-源.mp4");
        assert_eq!(
            media_cache_hash(relative, &archive_media.to_string_lossy()),
            media_cache_hash(&root, &archive_media.to_string_lossy())
        );
        assert_eq!(
            media_cache_hash(relative, &archive_media.to_string_lossy()),
            media_cache_hash(
                &root.join("another-root"),
                &root
                    .join("another-root")
                    .join(ARCHIVE_ASSETS_DIR)
                    .join("1-源.mp4")
                    .to_string_lossy()
            )
        );
        let external = "outside.mp4";
        let original = external
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(media_cache_hash(relative, external), original);
    }

    #[test]
    fn a_copy_failure_cleans_up_the_new_folder() {
        let scratch = tempfile::tempdir().unwrap();
        let kept = scratch.path().join("keep.mp4");
        let lost = scratch.path().join("gone.mp4");
        write(&kept, b"source media");
        let destination = scratch.path().join("unfinished");
        let files = vec![
            CopyFile {
                source: kept.clone(),
                relative: PathBuf::from("archive-assets/1-keep.mp4"),
            },
            CopyFile {
                source: lost,
                relative: PathBuf::from("archive-assets/2-gone.mp4"),
            },
        ];

        let error = write_archive(&destination, Value::Null, files).unwrap_err();
        assert!(error.contains("gone.mp4"));
        assert!(!destination.exists());
        assert_eq!(fs::read(kept).unwrap(), b"source media");
    }

    #[test]
    fn reports_missing_files_without_touching_source_or_other_folders() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("source");
        fs::create_dir(&source).unwrap();
        let mut project = Project::default();
        project.media.push(media("m1", "missing.mp4"));
        project.fonts.push(CustomFont {
            family: "Missing".into(),
            path: "missing.ttf".into(),
        });
        project.active_mut().background = Background::Image {
            media_id: "m1".into(),
        };
        let document = to_document(&settings(), &project);
        projects::save(&source.to_string_lossy(), &document).unwrap();
        let manifest = projects::manifest_path(&source);
        let before = fs::read(&manifest).unwrap();

        let archive = scratch.path().join("new-archive");
        let error = create(&source, &document, &archive).unwrap_err();
        assert!(error.contains("missing.mp4") && error.contains("missing.ttf"));
        assert!(!archive.exists());

        let already_used = scratch.path().join("other");
        let sentinel = already_used.join("keep.txt");
        write(&sentinel, b"keep");
        let error = create(&source, &document, &already_used).unwrap_err();
        assert!(error.contains("already exists"));
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");

        let nested = source.join("nested");
        let error = create(&source, &document, &nested).unwrap_err();
        assert!(error.contains("outside the source"));
        assert!(!nested.exists());
        assert_eq!(fs::read(&manifest).unwrap(), before);
    }
}
