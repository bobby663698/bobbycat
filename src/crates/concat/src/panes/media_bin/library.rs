// SPDX-License-Identifier: AGPL-3.0-or-later

//! The project shelf is read-only. Only an explicit drop imports a file.

use super::*;
use concat_host::projects;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

fn digest(path: &Path) -> Option<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

pub(crate) fn verify_download(path: &Path, expected: &str) -> bool {
    digest(path).is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
}

pub(super) fn download_credit(path: &Path) -> Option<Value> {
    let mut credit = concat_host::project_archive::community_credit(path)?;
    credit["sha256"] = digest(path)?.into();
    Some(credit)
}

pub(super) fn downloaded(item: &MediaItem) -> bool {
    item.extra.get("community").is_some_and(|credit| {
        credit["source"]
            .as_str()
            .is_some_and(|source| source.starts_with("https://openfilm.dev/v1/community/films/"))
    })
}

fn project_name<'a>(item: &'a MediaItem, current: &'a str) -> &'a str {
    item.extra
        .get("libraryProject")
        .and_then(Value::as_str)
        .unwrap_or(current)
}

pub(super) fn matches(item: &MediaItem, query: &str, project: Option<&str>) -> bool {
    query.split_whitespace().all(|word| {
        let contains = |value: &str| value.to_lowercase().contains(word);
        contains(&item.name)
            || Path::new(&item.path)
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(contains)
            || item.tags().any(contains)
            || project.is_some_and(|name| contains(project_name(item, name)))
            || (item.origin == Some(MediaOrigin::Speech) && "生成 旁白 配音 语音".contains(word))
            || (item.origin == Some(MediaOrigin::Processed) && "生成 已处理".contains(word))
            || (downloaded(item) && {
                let credit = &item.extra["community"];
                "社区下载".contains(word)
                    || item.kind == model::MediaKind::Audio && "音频 音乐".contains(word)
                    || ["credit", "license"]
                        .iter()
                        .any(|k| credit[*k].as_str().is_some_and(contains))
            })
    })
}

pub(super) fn label(item: &MediaItem, project: Option<&str>) -> String {
    let mut label = match project {
        Some(current) => format!("{} · {}", project_name(item, current), item.name),
        None => item.name.clone(),
    };
    if downloaded(item) {
        let receipt = &item.extra["community"];
        for key in ["credit", "license"] {
            if let Some(text) = receipt[key].as_str().filter(|s| !s.is_empty()) {
                label.push_str(" · ");
                label.extend(text.chars().take(100));
            }
        }
    }
    label
}

fn other_projects(config: &Path, current: &str) -> Vec<MediaItem> {
    let mut rows = Vec::new();
    for info in projects::list(config) {
        if info.path == current {
            continue;
        }
        let Ok(Some(document)) = projects::read_document(&info.path) else {
            continue;
        };
        let Some(project) = concat_project::from_document(&document) else {
            continue;
        };
        for mut item in project.media {
            if item.placeholder || item.path.is_empty() {
                continue;
            }
            item.extra
                .insert("libraryProject".into(), info.name.clone().into());
            rows.push(item);
        }
    }
    rows
}

impl MediaBin {
    pub(crate) fn other(&self, id: &str) -> Option<&MediaItem> {
        if self.filter != MediaFilter::Projects {
            return None;
        }
        self.other_projects.iter().find(|m| m.id == id)
    }

    pub(super) fn browse_projects(&mut self, studio: &Studio) {
        self.search_epoch = self.search_epoch.wrapping_add(1);
        let epoch = self.search_epoch;
        for item in self.other_projects.drain(..) {
            self.rows.remove(&item.id);
        }
        if self.filter != MediaFilter::Projects {
            return;
        }
        let Some(session) = studio.session.as_ref() else {
            return;
        };
        self.project_name = studio.project_name.clone();
        let current = session.path().to_owned();
        let config = studio.host.dirs.config.clone();
        crate::host::spawn_long_in_project(
            move || other_projects(&config, &current),
            move |studio, _, _, mut entries| {
                let bin = &mut studio.media;
                if bin.filter != MediaFilter::Projects || epoch != bin.search_epoch {
                    return;
                }
                for item in &mut entries {
                    item.id = format!("bobbycat-project-{}", bin.next_row);
                    bin.rows.insert(item.id.clone(), bin.next_row);
                    bin.next_row += 1;
                }
                bin.other_projects = entries;
            },
        );
    }
}

// Re-probe on the worker. A path in a recent project can point to a moved
// file; never bring the old licence over to different bytes.
fn prepare(
    asset: MediaItem,
) -> Result<(concat_project::commands::NewMedia, Option<Value>), String> {
    let path = Path::new(&asset.path);
    let mut item = media::probe(&asset.path)?.to_new_media();
    item.origin = asset.origin;
    let credit = if downloaded(&asset) {
        let mut receipt = asset.extra["community"].clone();
        if !receipt["sha256"]
            .as_str()
            .is_some_and(|hash| verify_download(path, hash))
        {
            return Err("社区文件与原下载记录不符，请重新下载后再试。".into());
        }
        if let Some(object) = receipt.as_object_mut() {
            object.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "source" | "credit" | "license" | "redistributable" | "sha256"
                )
            });
        }
        Some(receipt)
    } else {
        download_credit(path)
    };
    Ok((item, credit))
}

impl Studio {
    pub(crate) fn place_from_library(
        &mut self,
        id: &str,
        track_id: Option<String>,
        start: f64,
    ) -> bool {
        let Some(asset) = self.media.other(id).cloned() else {
            return false;
        };
        let card = asset.id.clone();
        let timeline = self.timeline().id.clone();
        crate::host::spawn_long_in_project(
            move || prepare(asset),
            move |studio, _, _, result| {
                if studio.timeline().id != timeline
                    || track_id.as_ref().is_some_and(|id| {
                        studio.locked(id) || !studio.timeline().tracks.iter().any(|t| t.id == *id)
                    })
                {
                    return;
                }
                let (item, credit) = match result {
                    Ok(item) => item,
                    Err(error) => {
                        studio.notify(&error, true);
                        return;
                    }
                };
                studio.insert_library_item(&card, track_id, start, item, credit);
            },
        );
        true
    }

    fn insert_library_item(
        &mut self,
        card: &str,
        track_id: Option<String>,
        start: f64,
        item: concat_project::commands::NewMedia,
        credit: Option<Value>,
    ) {
        self.flush_commit();
        let Some(session) = self.session.as_ref() else { return };
        let first_new = session.project().media.len();
        let path = item.path.clone();
        let existing = session.project().media.iter().find(|m| {
            m.path == path || cfg!(windows)
                && m.path.replace('\\', "/").eq_ignore_ascii_case(&path.replace('\\', "/"))
        });
        let previous = track_id.is_none()
            .then(|| (self.selection.clone(), self.timeline().clips.is_empty()));
        let place = |media_id| match track_id {
            Some(track_id) => Command::AddClip { media_id, track_id, start, ripple: true },
            None => Command::AddClipAtFirstFree { media_id, start },
        };
        let command = if let Some(media) = existing {
            place(media.id.clone())
        } else {
            // Use the live editor's ID allocation, even after undo. Only the batch commits.
            let add = Command::AddMedia { item };
            let scratch = match session.preview_manual_batch(&[], vec![add.clone()]) {
                Ok(project) => project,
                Err(error) => {
                    self.notify(&error, true);
                    return;
                }
            };
            let Some(media) = scratch.media.get(first_new) else { return };
            Command::Batch { commands: vec![add, place(media.id.clone())] }
        };
        let Some(created) = self.apply(command) else { return };
        if let (Some(session), Some(receipt)) = (&mut self.session, credit) {
            session.finish_community_import(first_new, &HashMap::from([(path, receipt)]));
        }
        self.selection = vec![created];
        if let Some((selection, first_clip)) = previous {
            self.finish_media_insert(selection, first_clip, Some(card));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn library_shelves_and_chinese_project_search_preserve_favorites_and_tags() {
        let mut music = MediaItem {
            id: "m1".into(),
            name: "主题.wav".into(),
            kind: model::MediaKind::Audio,
            ..Default::default()
        };
        music.extra.insert("community".into(),json!({"source":"https://openfilm.dev/v1/community/films/alice/song","credit":"阿梨","license":"CC-BY-4.0"}));
        music
            .extra
            .insert("bobbyCatTags".into(), json!(["轻快", "旅拍"]));
        music.extra.insert("bobbyCatFavorite".into(), json!(true));
        let voice = MediaItem {
            origin: Some(MediaOrigin::Speech),
            id: "m2".into(),
            name: "voice.wav".into(),
            kind: model::MediaKind::Audio,
            ..Default::default()
        };
        assert!(MediaBin::shows(MediaFilter::Downloads, &music));
        assert!(MediaBin::shows(MediaFilter::Favorites, &music));
        assert!(!MediaBin::shows(MediaFilter::Personal, &music));
        assert!(MediaBin::shows(MediaFilter::Generated, &voice));
        assert!(!MediaBin::shows(MediaFilter::Downloads, &voice));
        assert!(matches(&voice, "旁白", None));
        assert!(matches(&music, "海岸 轻快 阿梨 cc-by", Some("海岸旅拍")));
        assert!(!matches(&music, "海岸 轻快", Some("室内")));
        let mut bin = MediaBin::default();
        let mut project = Project::default();
        project.media.push(voice);
        bin.filter = MediaFilter::Projects;
        bin.assign_rows(&project);
        bin.other_projects.push(music);
        bin.rows.insert("m1".into(), 22);
        bin.query = "轻快".into();
        assert_eq!(bin.visible(&project).len(), 1);
        assert_eq!(bin.by_row(&project, 22).unwrap().name, "主题.wav");
        bin.filter = MediaFilter::All;
        assert!(bin.by_row(&project, 22).is_none());
        assert!(bin.visible(&project).is_empty());
    }

    #[test]
    fn library_insert_and_undo_restore_selection_view_and_credited_media_in_one_step() {
        let (root, mut studio, selected) = crate::studio::seeded_studio();
        let path = root.path().join("library.png");
        image::RgbaImage::new(16, 16).save(&path).unwrap();
        let item = media::probe(path.to_str().unwrap()).unwrap().to_new_media();
        let credit = json!({"credit":"Alice","license":"CC-BY-4.0","sha256":digest(&path).unwrap()});
        let card = "bobbycat-project-1";
        studio.lanes.width = 650.0;
        studio.lanes.scroll_left = 0.25;
        let view = |s: &Studio| (s.playhead, s.lanes.scroll_left, s.lanes.seconds_per_pixel);
        let before = studio.project().clone();
        let initial_view = view(&studio);
        studio.insert_library_item(card, Some("gone".into()), 0.0, item.clone(), None);
        assert_eq!(studio.project(), &before);
        assert!(!studio.session.as_ref().unwrap().can_undo());

        studio.preview_file(card, "library.png", &path);
        assert_eq!(studio.source.as_ref().unwrap().card, card);
        studio.insert_library_item(card, None, 0.0, item.clone(), Some(credit.clone()));
        assert!(studio.source.is_none());
        assert_eq!(view(&studio), initial_view);
        let inserted = studio.selection[0].clone();
        let media_id = studio.clip(&inserted).unwrap().media_id.clone();
        assert_eq!(studio.project().media.len(), before.media.len() + 1);
        assert_eq!(studio.project().media_by_id(&media_id).unwrap().extra["community"], credit);
        studio.undo();
        assert_eq!(studio.project(), &before);
        assert_eq!(studio.selection, vec![selected]);
        assert_eq!(view(&studio), initial_view);
        assert!(!studio.session.as_ref().unwrap().can_undo());
        studio.redo();
        assert_eq!(studio.clip(&inserted).unwrap().media_id, media_id);
        assert_eq!(studio.project().media_by_id(&media_id).unwrap().extra["community"], credit);

        // A later use owns only its clip, and must leave a newer preview alone.
        let after = studio.project().clone();
        studio.preview_file("newer", "library.png", &path);
        studio.insert_library_item(card, None, 0.0, item, None);
        assert_eq!(studio.source.as_ref().unwrap().card, "newer");
        assert_eq!(studio.project().media.len(), after.media.len());
        assert_eq!(studio.timeline().clips.len(), after.active().clips.len() + 1);
        studio.undo();
        assert_eq!(studio.project(), &after);
        studio.close_source();
    }

    #[test]
    fn library_receipt_survives_undo_relink_offline_reopen_and_rejects_changed_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let folder = root.join("bobbycat-community/creator-alice/bobbycat-song");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("music.wav");
        std::fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../assets/audio/music-pulse-loop.wav"
            ),
            &path,
        )
        .unwrap();
        let receipt = folder.join("community.json");
        std::fs::write(&receipt,br#"{"source":"https://openfilm.dev/v1/community/films/alice/song","credit":"Alice","license":"CC-BY-4.0","redistributable":false,"other":"not exported"}"#).unwrap();
        let credit = download_credit(&path).unwrap();
        assert_eq!(credit["redistributable"], false);
        assert!(credit.get("other").is_none());
        let info = projects::create(
            root.to_str().unwrap(),
            "海岸旅拍",
            1920,
            1080,
            30,
            1,
            [0, 0, 0, 255],
        )
        .unwrap();
        projects::remember(root, &info).unwrap();
        let mut session = concat_host::Session::open_info(&info).unwrap();
        let item = media::probe(path.to_str().unwrap()).unwrap().to_new_media();
        let original = item.path.clone();
        let cut = session.apply(Command::AddMedia { item }).unwrap();
        session.finish_community_import(0, &HashMap::from([(original, credit.clone())]));
        session.undo();
        assert!(session.project().media.is_empty());
        session.redo();
        assert_eq!(session.project().media[0].extra["community"], credit);
        let moved = root.join("music.wav");
        std::fs::rename(path, &moved).unwrap();
        std::fs::remove_file(receipt).unwrap();
        assert!(verify_download(&moved, credit["sha256"].as_str().unwrap()));
        session
            .apply(Command::UpdateMediaPath {
                media_id: cut.created_id.unwrap(),
                new_path: moved.to_str().unwrap().into(),
            })
            .unwrap();
        session.save(None).unwrap();
        let reopened = concat_host::Session::open_info(&info).unwrap();
        assert_eq!(reopened.project().media[0].extra["community"], credit);
        assert!(other_projects(root, &info.path).is_empty());
        let mut recent = other_projects(root, "another");
        assert_eq!(recent.len(), 1);
        let asset = recent.pop().unwrap();
        assert!(matches(&asset, "海岸 音乐", Some("another")));
        let (_, carried) = prepare(asset.clone()).unwrap();
        assert_eq!(carried, Some(credit.clone()));
        std::fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../assets/audio/click-ui-soft.wav"
            ),
            &moved,
        )
        .unwrap();
        assert!(!verify_download(&moved, credit["sha256"].as_str().unwrap()));
        assert!(prepare(asset).is_err());
    }
}
