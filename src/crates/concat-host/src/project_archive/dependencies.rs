// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Archive-time inventory. The receiving machine must check its own fonts and plugins.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) const INVENTORY: &str = "BobbyCat-dependencies.json";

/// Current downloads include a creator directory. Older ones went straight
/// under bobbycat-community. Do not look for receipts anywhere else.
fn community_folder(path: &Path) -> Option<&Path> {
    path.ancestors().skip(1).find(|dir| {
        let Some(parent) = dir.parent() else {
            return false;
        };
        let name = parent
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        dir.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("bobbycat-"))
            && (name == "bobbycat-community"
                || (name.starts_with("creator-")
                    && parent
                        .parent()
                        .and_then(Path::file_name)
                        .is_some_and(|s| s == "bobbycat-community")))
    })
}

fn read_json(path: &Path, limit: u64) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    serde_json::from_reader(File::open(path).ok()?.take(limit)).ok()
}

pub(super) fn restricted(item: &Value) -> bool {
    [
        "redistributable",
        "allowRedistribution",
        "redistributionAllowed",
    ]
    .iter()
    .any(|name| item[*name] == false)
        || item["license"].as_str().is_some_and(|license| {
            let text = license.to_ascii_lowercase();
            [
                "no-redistribution",
                "no redistribution",
                "non-redistributable",
                "禁止再分发",
                "不得再分发",
                "不可再分发",
            ]
            .iter()
            .any(|mark| text.contains(*mark))
        })
}

pub(super) fn contains_credentials(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| {
            let key = key.to_ascii_lowercase().replace(['-', '_'], "");
            (matches!(
                key.as_str(),
                "apikey"
                    | "apitoken"
                    | "accesstoken"
                    | "refreshtoken"
                    | "password"
                    | "token"
                    | "authorization"
                    | "secret"
                    | "clientsecret"
                    | "privatekey"
                    | "authtoken"
            ) && value.as_str().is_some_and(|s| !s.is_empty()))
                || contains_credentials(value)
        }),
        Value::Array(items) => items.iter().any(contains_credentials),
        Value::String(s) => {
            s.contains("PRIVATE KEY-----")
                || s.split_whitespace().any(|piece| {
                    piece.len() >= 20
                        && ["sk-", "ghp_", "github_pat_"]
                            .iter()
                            .any(|prefix| piece.starts_with(*prefix))
                })
                || ["?token=", "&token=", "?api_key=", "&api_key=", "Bearer "]
                    .iter()
                    .any(|token| s.contains(*token))
        }
        _ => false,
    }
}

fn credit(data: &Value, folder: Option<&Path>) -> Option<Value> {
    let source = data["source"].as_str()?;
    let (owner, name) = source
        .strip_prefix("https://openfilm.dev/v1/community/films/")?
        .split_once('/')?;
    if [owner, name].iter().any(|s| {
        s.is_empty()
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }) {
        return None;
    }
    if let Some(folder) = folder {
        let parent = folder.parent()?.file_name()?.to_str()?;
        if folder.file_name()?.to_str()?.strip_prefix("bobbycat-")? != name
            || parent.strip_prefix("creator-").is_some_and(|p| p != owner)
        {
            return None;
        }
    }
    let mut public = json!({
        "source": source,
        "credit": data["credit"].as_str(),
        "license": data["license"].as_str(),
    });
    if restricted(data) {
        public["redistributable"] = Value::Bool(false);
    }
    (!contains_credentials(&public)).then_some(public)
}

pub(super) fn community_credit(path: &Path) -> Option<Value> {
    let folder = community_folder(path)?;
    let data = read_json(&folder.join("community.json"), 64 * 1024)?;
    credit(&data, Some(folder))
}

/// Never open a filename provided by an old manifest. Its path is only
/// compared against the known asset name and the digest of the new copy.
fn old_receipts(root: &Path) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    let Some(report) = read_json(&root.join(INVENTORY), 16 * 1024 * 1024) else {
        return map;
    };
    for file in report["files"].as_array().into_iter().flatten() {
        if let (Some(path), Some(community)) = (file["path"].as_str(), file.get("community")) {
            let mut entry = community.clone();
            if entry.is_object() {
                entry["sha256"] = file["sha256"].clone();
            }
            map.entry(path.to_owned())
                .and_modify(|value| *value = Value::Null)
                .or_insert(entry);
        }
    }
    map
}

fn provenance(
    document: &mut Value,
    inputs: &[super::CopyFile],
    files: &mut [Value],
) -> Result<(), String> {
    let catalogue = crate::sounds::with_bundled(None);
    let mut previous = HashMap::new();
    let media = document.get_mut("media").and_then(Value::as_array_mut);
    // The planner schedules the retained media first, then fonts and caches.
    for ((item, input), file) in media.into_iter().flatten().zip(inputs).zip(files) {
        if item["path"] != file["path"] {
            return Err("归档清单与素材顺序不符".into());
        }
        let pinned = item.as_object_mut().and_then(|m| m.remove("community"));
        let inherited = pinned.or_else(|| {
            let parent = input.source.parent()?;
            if parent.file_name()? != super::ARCHIVE_ASSETS_DIR {
                return None;
            }
            let root = parent.parent()?;
            let key = format!(
                "{}/{}",
                super::ARCHIVE_ASSETS_DIR,
                input.source.file_name()?.to_str()?
            );
            previous
                .entry(root.to_path_buf())
                .or_insert_with(|| old_receipts(root))
                .get(&key)
                .cloned()
        });
        if let Some(entry) = inherited {
            if entry["sha256"] != file["sha256"] {
                file["community"] = Value::Null;
            } else if restricted(&entry) {
                return Err(format!(
                    "来源明确禁止再分发，未生成工程包 · {}",
                    file["path"]
                ));
            } else {
                file["community"] = credit(&entry, None).unwrap_or(Value::Null);
            }
        }
        if file["community"].is_object() {
            item["community"] = file["community"].clone();
            item["community"]["sha256"] = file["sha256"].clone();
        }
        if let Some(sound) = catalogue.sounds.iter().find(|s| {
            file["sha256"].as_str() == Some(s.sha256.as_str()) && file["bytes"] == s.bytes
        }) {
            file["bundledSound"] = json!({
                "id": sound.id, "author": sound.author, "license": sound.license, "source": sound.source
            });
        }
    }
    Ok(())
}

/// Hash the same bytes written, without a second pass over the footage.
pub(super) fn copy(source: &Path, target: &Path, relative: &Path) -> io::Result<Value> {
    let receipt = relative.starts_with(super::ARCHIVE_ASSETS_DIR)
        .then(|| community_folder(source)).flatten()
        .map(|dir| {
            let data = read_json(&dir.join("community.json"), 64 * 1024).unwrap_or(Value::Null);
            if restricted(&data) {
                return Err(io::Error::other("来源明确禁止再分发，未生成工程包"));
            }
            Ok(credit(&data, Some(dir)).unwrap_or(Value::Null))
        }).transpose()?;
    let mut from = File::open(source)?;
    let mut into = File::create_new(target)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    let mut bytes = 0_u64;
    loop {
        let n = from.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        into.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
        bytes += n as u64;
    }
    let mut file = json!({
        "path": relative.to_string_lossy().replace('\\', "/"),
        "bytes": bytes,
        "sha256": format!("{:x}", hash.finalize()),
    });
    if let Some(receipt) = receipt {
        file["community"] = receipt;
    }
    Ok(file)
}

pub(super) fn write(
    root: &Path,
    document: &mut Value,
    inputs: &[super::CopyFile],
    mut files: Vec<Value>,
) -> Result<(), String> {
    provenance(document, inputs, &mut files)?;
    let project = concat_project::from_document(document).ok_or("invalid archive document")?;
    let project = concat_project::overrides::visible(&project);
    let mut fonts = BTreeSet::new();
    let mut effects = BTreeSet::new();
    for clip in project.timelines.iter().flat_map(|t| &t.clips) {
        if let Some(text) = &clip.text {
            let family = text.font_family.trim().trim_matches(['"', '\'']);
            if !family.is_empty() && !project.fonts.iter().any(|font| font.family == family) {
                fonts.insert(family);
            }
        }
        for fx in clip.filters.iter().chain(&clip.video_effects) {
            effects.insert(("effect", fx.id.clone()));
        }
        if !clip.blend.is_empty() && clip.blend != "normal" {
            effects.insert(("blend", clip.blend.clone()));
        }
        if let Some(cut) = &clip.transition_in {
            effects.insert(("transition", cut.id.clone()));
        }
        if let Some(plugin) = clip.clap_audio() {
            effects.insert(("clap", plugin.plugin_id));
        }
    }
    let media: Vec<_> = project
        .media
        .iter()
        .map(|m| json!({"id":m.id, "path":m.path}))
        .collect();
    let missing_credits: Vec<_> = files
        .iter()
        .filter(|f| {
            f.get("community").is_some_and(|v| {
                v["license"].as_str().is_none_or(|s| s.trim().is_empty())
                    || v["credit"].as_str().is_none_or(|s| s.trim().is_empty())
            })
        })
        .map(|f| &f["path"])
        .collect();
    let verify_plugins: Vec<_> = effects.iter().filter(|(kind, id)| {
        *kind == "clap" || id.starts_with("frei0r.") || id.starts_with("plug.")
    }).map(|(_, id)| id).collect();
    let review_rights: Vec<_> = files.iter().filter(|file| {
        file["path"].as_str().is_some_and(|s| Path::new(s).starts_with(super::ARCHIVE_ASSETS_DIR))
            && (file.get("bundledSound").is_none() || file.get("community").is_some())
    }).map(|file| &file["path"]).collect();
    let inventory = json!({
        "schema": 1,
        "missingCommunityCredits": missing_credits,
        "files": files,
        "media": media,
        "bundledFonts": project.fonts,
        "verifyFonts": fonts,
        "verifyEffects": effects,
        "verifyPlugins": verify_plugins,
        "reviewRedistribution": review_rights,
        "note": "请整体移动工程目录。verifyFonts 和 verifyPlugins 需在接收端核对，未打包外部插件。reviewRedistribution 内的媒体和字体须自行确认转交权限，社区回执仅说明作品来源，缺失或文件变更时不沿用旧署名。请在接收端试听、修改字幕、保存重开后重新导出。",
    });
    let bytes = serde_json::to_vec_pretty(&inventory).map_err(|err| err.to_string())?;
    File::create_new(root.join(INVENTORY))
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(|err| format!("could not write {INVENTORY}: {err}"))
}
