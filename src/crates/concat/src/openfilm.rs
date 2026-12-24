// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! What the OpenFilm panel's buttons do.
//!
//! The panel is Slint (`ui/openfilm/`), and every control reports through one
//! callback on the `OpenFilm` global. This module answers them: it fetches the
//! community feed, downloads a film into a project folder, auditions a sound,
//! and says which agents this computer has.
//!
//! Nothing here blocks the window. A callback does its slow part on a thread
//! or hands it to the platform's own file dialog, and the answer comes back
//! through `upgrade_in_event_loop` - which is why every arm holds a `Weak`
//! rather than a borrow of the app.
//!
//! The status integers are the ones the contract states: `0` idle, `1`
//! loading, `2` ready, `3` downloading, `4` failed.

use crate::ui::{AgentChoice, App, CommunityFilm, SoundClip};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

pub(crate) mod reference_compare;
mod shots;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

// Preview links open in the user browser, so only known community hosts are offered.
fn official_preview_url(url: &str) -> bool {
    let Some(path) = url.strip_prefix("https://assets.openfilm.dev/")
        .or_else(|| url.strip_prefix("https://openfilm.dev/"))
    else {
        return false;
    };
    !path.is_empty() && !path.contains(char::is_control) && !path.contains('\\')
}

// Where the community read endpoints live.
const BASE: &str = "https://openfilm.dev";
/// What the request says it is.
const UA: &str = "bobbycat/0.2.19 (+https://bobbycat.local)";

#[test]
fn community_preview_requires_an_official_https_origin() {
    assert!(official_preview_url("https://assets.openfilm.dev/films/example/preview.mp4"));
    assert!(official_preview_url("https://openfilm.dev/community/preview"));
    for url in [
        "https://assets.openfilm.dev.example.org/films/example",
        "https://openfilm.dev@example.org/preview",
        "http://openfilm.dev/community/preview",
        "https://openfilm.dev/",
        r"https://openfilm.dev/films\example",
    ] {
        assert!(!official_preview_url(url));
    }
}

/// One row of the feed, before it becomes Slint's struct.
#[derive(Debug, Clone)]
pub struct Film {
    pub owner: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub category: String,
    pub seconds: f32,
    pub license: String,
    pub poster: String,
    pub preview: String,
    pub bytes: i32,
}

impl Film {
    fn into_slint(self) -> CommunityFilm {
        CommunityFilm {
            owner: self.owner.into(),
            name: self.name.into(),
            title: self.title.into(),
            description: self.description.into(),
            category: self.category.into(),
            duration_sec: self.seconds,
            license: self.license.into(),
            poster_url: self.poster.into(),
            preview_url: self.preview.into(),
            bytes: self.bytes,
        }
    }
}

// A malformed reply must not replace the last usable list with an empty one.
fn feed_items(body: &[u8]) -> Result<Vec<serde_json::Value>, String> {
    let mut page: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "invalid community feed")?;
    match page.get_mut("items").map(serde_json::Value::take) {
        Some(serde_json::Value::Array(items)) => Ok(items),
        _ => Err("invalid community feed".into()),
    }
}

/// The feed, read anonymously: the endpoints answer without a key.
pub fn feed(limit: usize) -> Result<Vec<Film>, String> {
    let url = format!("{BASE}/v1/community/feed?kind=films&limit={}", limit.min(50));
    let items = feed_items(&get(&url)?)?;
    let mut out = Vec::new();
    for f in items {
        let s = |k: &str| f.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
        let play = f.get("playback").cloned().unwrap_or(serde_json::Value::Null);
        let owner = s("owner");
        let name = s("name");
        if validate_entry(&owner, &name).is_err() {
            continue;
        }
        out.push(Film {
            poster: format!("{BASE}/v1/community/films/{owner}/{name}/poster"),
            preview: play
                .get("preview")
                .and_then(|x| x.as_str())
                .filter(|url| official_preview_url(url))
                .unwrap_or("")
                .to_owned(),
            title: {
                let t = s("title");
                if t.is_empty() { name.clone() } else { t }
            },
            description: s("description"),
            category: {
                let c = s("category");
                if c.is_empty() { "短片创作".to_owned() } else { c }
            },
            seconds: f.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) as f32,
            license: s("license").trim().to_owned(),
            bytes: f
                .get("hosted")
                .and_then(|h| h.get("bytes"))
                .and_then(|b| b.as_i64())
                .unwrap_or(0)
                .min(i32::MAX as i64) as i32,
            owner,
            name,
        });
    }
    Ok(out)
}

fn transfer_error(error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "community transfer timed out".into(),
        kind => format!("community connection interrupted ({kind:?})"),
    }
}

fn response(url: &str, asset: bool) -> Result<Box<dyn Read>, String> {
    use std::time::Duration;
    // A total deadline overrides ureq's socket timeouts, including during body reads.
    let request = if asset {
        ureq::builder()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(25))
            .timeout_write(Duration::from_secs(10))
            .build()
            .get(url)
    } else {
        ureq::agent().get(url).timeout(Duration::from_secs(40))
    };
    request.set("User-Agent", UA).call()
        .map_err(|error| {
            let reason = match error {
                ureq::Error::Status(code, _) => format!("HTTP {code}"),
                ureq::Error::Transport(err) => std::error::Error::source(&err)
                    .and_then(|e| e.downcast_ref::<std::io::Error>())
                    .map(transfer_error)
                    .unwrap_or_else(|| format!("community connection failed ({:?})", err.kind())),
            };
            log::warn!("openfilm: request failed ({reason})");
            reason
        })
        .map(|response| response.into_reader() as Box<dyn Read>)
}

fn get(url: &str) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    response(url, false)?
        .read_to_end(&mut buf)
        .map_err(|e| transfer_error(&e))?;
    Ok(buf)
}

/// Where downloads land: the user's own folder, made if absent.
fn download_root() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("bobbycat-community")
}

/// The directory and metadata returned after a complete download.
pub struct Fetched {
    pub dir: PathBuf,
    pub kept: usize,
    pub wanted: usize,
    pub credit: bool,
    media: Vec<(PathBuf, String)>,
}

fn checked_relative_path(raw: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for piece in raw.split(['/', '\\']) {
        if piece.is_empty()
            || piece == "."
            || piece == ".."
            || piece.ends_with([' ', '.'])
            || piece
                .chars()
                .any(|c| c.is_control() || "<>:\"|?*".contains(c))
        {
            return None;
        }
        let stem = piece.split('.').next()?.trim_end().to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        {
            return None;
        }
        path.push(piece);
    }
    Some(path)
}

fn target_is_absent(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", dir.display())),
        Ok(_) => Err(format!(
            "Community download already exists at {}",
            dir.display()
        )),
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    Ok(())
}

fn save_asset(
    body: impl Read,
    dest: &Path,
    wanted: u64,
    digest: &str,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| format!("{}: {e}", dest.display()))?;
    verify_stream(body, file, wanted, digest, cancel, Some(report))
}

fn verify_stream(
    mut body: impl Read,
    mut file: impl Write,
    wanted: u64,
    digest: &str,
    cancel: &AtomicBool,
    mut report: Option<&mut dyn FnMut(u64)>,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        check_cancelled(cancel)?;
        let chunk = body.read(&mut buffer);
        // A stop during a blocked read wins even if the read just timed out.
        check_cancelled(cancel)?;
        let count = chunk.map_err(|e| {
            if report.is_none() {
                return format!("failed to read saved asset ({:?})", e.kind());
            }
            log::warn!("openfilm: asset read failed ({:?}), received {bytes}/{wanted} bytes", e.kind());
            transfer_error(&e)
        })?;
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(count as u64)
            .filter(|n| *n <= wanted)
            .ok_or("asset exceeds its declared size")?;
        file.write_all(&buffer[..count])
            .map_err(|e| e.to_string())?;
        hash.update(&buffer[..count]);
        if let Some(tick) = &mut report {
            tick(bytes);
        }
    }
    if bytes != wanted {
        return Err(format!("asset: {bytes} bytes, wanted {wanted}"));
    }
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(digest) {
        return Err("asset: sha256 mismatch".into());
    }
    Ok(())
}

fn stage_film(
    dir: PathBuf,
    film: &serde_json::Value,
    attribution: serde_json::Value,
    progress: &dyn Fn(i32),
    cancel: &AtomicBool,
    open: impl Fn(&str) -> Result<Box<dyn Read>, String>,
) -> Result<Fetched, String> {
    check_cancelled(cancel)?;
    let files = film
        .get("files")
        .and_then(|v| v.as_array())
        .filter(|files| !files.is_empty())
        .ok_or("the film lists no files")?;
    let mut assets = Vec::with_capacity(files.len());
    let mut total = 0u64;
    for item in files {
        let raw = item["path"].as_str().ok_or("community entry has no path")?;
        let path =
            checked_relative_path(raw).ok_or_else(|| format!("Invalid community path: {raw:?}"))?;
        let url = item["url"]
            .as_str()
            .filter(|url| url.starts_with("https://"))
            .ok_or_else(|| format!("Missing HTTPS download URL for {raw:?}"))?;
        let bytes = item["bytes"]
            .as_u64()
            .ok_or_else(|| format!("Missing size for {raw:?}"))?;
        let digest = item["sha256"]
            .as_str()
            .filter(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or_else(|| format!("Missing or invalid SHA-256 for {raw:?}"))?;
        total = total
            .checked_add(bytes)
            .ok_or("community manifest size overflow")?;
        assets.push((path, url, bytes, digest));
    }

    let root = dir
        .parent()
        .ok_or("community download has no parent directory")?;
    fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    // Revisiting a film may find a previous download. Keep it read-only,
    // re-check its credit and every digest against the current manifest.
    if dir.try_exists().map_err(|e| e.to_string())? {
        let conflict = || format!("existing community download: {}", dir.display());
        let existing = fs::read(dir.join("community.json")).map_err(|_| conflict())?;
        let meta: serde_json::Value = serde_json::from_slice(&existing).map_err(|_| conflict())?;
        if meta != attribution || dir.is_symlink() {
            return Err(conflict());
        }
        let canonical = dir.canonicalize().map_err(|_| conflict())?;
        let mut media = Vec::new();
        for (index, (path, _, bytes, digest)) in assets.iter().enumerate() {
            let file = dir.join(path).canonicalize().map_err(|_| conflict())?;
            if !file.starts_with(&canonical) || !file.is_file() {
                return Err(conflict());
            }
            let reader = fs::File::open(&file).map_err(|_| conflict())?;
            verify_stream(reader, std::io::sink(), *bytes, digest, cancel, None)
                .map_err(|why| if why == "cancelled" { why } else { conflict() })?;
            if importable(path) { media.push((dir.join(path), digest.to_ascii_lowercase())); }
            progress((((index + 1) * 99) / assets.len()) as i32);
        }
        return Ok(Fetched {
            dir, media, kept: files.len(), wanted: files.len(), credit: true,
        });
    }
    target_is_absent(&dir)?;
    let stage = tempfile::Builder::new()
        .prefix(".bobbycat-incomplete-")
        .tempdir_in(root)
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let credit = serde_json::to_vec_pretty(&attribution).map_err(|e| e.to_string())?;
    fs::write(stage.path().join("community.json"), credit).map_err(|e| e.to_string())?;

    let mut done = 0u64;
    let mut media = Vec::new();
    let mut said = -1;
    for (path, url, bytes, digest) in assets {
        check_cancelled(cancel)?;
        if importable(&path) {
            media.push((dir.join(&path), digest.to_ascii_lowercase()));
        }
        let dest = stage.path().join(path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        // Never replace a staged file. This also rejects aliases to the
        // attribution file and duplicate paths on case-insensitive volumes.
        let body = open(url);
        check_cancelled(cancel)?;
        // The checked manifest bounds done + received. Only publication earns 100%.
        save_asset(body?, &dest, bytes, digest, cancel, &mut |received| {
            let percent = (u128::from(done + received) * 100 / u128::from(total.max(1))).min(99) as i32;
            if percent > said {
                progress(percent);
                said = percent;
            }
        })?;
        done += bytes;
    }

    check_cancelled(cancel)?;
    // A complete download includes a non-empty directory. The same-filesystem
    // rename never replaces another complete download, even if we race it.
    target_is_absent(&dir)?;
    check_cancelled(cancel)?;
    fs::rename(stage.path(), &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Fetched {
        dir,
        kept: files.len(),
        wanted: files.len(),
        credit: true,
        media,
    })
}

fn validate_entry(owner: &str, name: &str) -> Result<(), String> {
    for slug in [owner, name] {
        if slug.is_empty()
            || !slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("Invalid community identifier".into());
        }
    }
    Ok(())
}

fn film_attribution(
    owner: &str,
    name: &str,
    detail: &str,
    film: &serde_json::Value,
    listed_license: &str,
) -> Result<serde_json::Value, String> {
    let title = film["title"].as_str().unwrap_or(name);
    let license = film["license"].as_str().unwrap_or("").trim();
    if license.is_empty() {
        return Err("community license missing".into());
    }
    if license != listed_license.trim() {
        return Err("Community license changed. Refresh the list before downloading.".into());
    }
    let files = film["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut meta = serde_json::json!({
        "owner": owner, "name": name, "title": title, "license": license,
        "source": detail, "credit": format!("{title} / {owner} / {detail} / {license}"),
        "files": files.len(),
    });
    // A download shares one receipt. Preserve an explicit denial on any
    // included file, using the flag read by the project archiver.
    if std::iter::once(film).chain(files).any(|entry| {
        ["redistributable", "allowRedistribution", "redistributionAllowed"]
            .iter()
            .any(|key| entry[*key] == false)
    }) {
        meta["redistributable"] = false.into();
    }
    Ok(meta)
}

#[test]
fn community_receipt_keeps_restrictions_and_checks_the_displayed_license() {
    use serde_json::json;
    let receipt = |film: &serde_json::Value| {
        film_attribution("alice", "rain", "https://openfilm.dev/v1/community/films/alice/rain", film, "CC-BY-4.0")
    };
    let mut film = json!({"title": "雨", "license": "CC-BY-4.0", "files": [{}]});
    let meta = receipt(&film).unwrap();
    assert_eq!(meta["credit"], "雨 / alice / https://openfilm.dev/v1/community/films/alice/rain / CC-BY-4.0");
    assert!(meta.get("redistributable").is_none());
    for key in ["redistributable", "allowRedistribution", "redistributionAllowed"] {
        let mut denied = film.clone();
        denied[key] = false.into();
        assert_eq!(receipt(&denied).unwrap()["redistributable"], false);
    }
    film["files"][0]["allowRedistribution"] = false.into();
    assert_eq!(receipt(&film).unwrap()["redistributable"], false);
    assert!(receipt(&json!({"license": "  "})).is_err());
    assert!(receipt(&json!({"license": "CC0-1.0"})).is_err());
}

/// Download every verified file and publish the directory as a unit.
pub fn fetch_film(
    owner: &str,
    name: &str,
    listed_license: &str,
    progress: &dyn Fn(i32),
    cancel: &Arc<AtomicBool>,
) -> Result<Fetched, String> {
    validate_entry(owner, name)?;
    check_cancelled(cancel)?;
    let detail = format!("{BASE}/v1/community/films/{owner}/{name}");
    let dir = download_root().join(format!("creator-{owner}")).join(format!("bobbycat-{name}"));
    let body = get(&detail);
    check_cancelled(cancel)?;
    let body = body?;
    let v: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| "invalid community manifest")?;
    let film = v.get("film").ok_or("the service gave no film")?;
    let meta = film_attribution(owner, name, &detail, film, listed_license)?;
    stage_film(dir, film, meta, progress, cancel, |url| response(url, true))
}

/// The models the person's own endpoints name, in the order the settings
/// list them. Empty when there are none.
fn my_models() -> Vec<String> {
    let Ok(config) = concat_agent::Config::load() else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for endpoint in &config.endpoints {
        if endpoint.model.is_empty() {
            continue;
        }
        if !out.contains(&endpoint.model) {
            out.push(endpoint.model.clone());
        }
    }
    out
}

/// Use the same embedded catalogue as the native preview and timeline actions.
/// A file found beside the executable is not evidence of a bundled sound.
const SOUND_MANIFEST: &[u8] = include_bytes!("../../../../assets/audio/community/manifest.json");

const SOUND_GROUPS: [&str; 11] = [
    "界面点击", "界面反馈", "界面提示", "科幻电子", "上升音", "嗖声", "撞击", "日常拟音", "脚步声", "背景音乐", "音乐提示",
];

fn shipped_sounds() -> Vec<SoundClip> {
    let catalogue = concat_host::sounds::Catalogue::parse(SOUND_MANIFEST)
        .expect("community sound catalogue");
    let mut out = Vec::with_capacity(catalogue.sounds.len());
    for sound in catalogue.sounds {
        let file = &sound.file;
        out.push(SoundClip {
            path: format!("assets/audio/community/{file}").into(),
            name: pretty_sound_name(file).into(),
            category: sound_category(&sound).into(),
            seconds: sound.duration as f32,
            license: sound.license.into(),
            source: sound.source.into(),
            author: sound.author.into(),
        });
    }
    let group = |clip: &SoundClip| SOUND_GROUPS.iter().position(|&c| c == clip.category.as_str());
    out.sort_by(|a, b| group(a).cmp(&group(b))
        .then_with(|| a.name.as_str().cmp(b.name.as_str())));
    out
}

#[test]
fn independent_sounds_match_the_embedded_catalogue() {
    let catalogue: concat_host::sounds::Catalogue = serde_json::from_slice(SOUND_MANIFEST).unwrap();
    let clips = initial_sounds();
    assert_eq!(clips.len(), catalogue.sounds.len());
    let mut groups: Vec<_> = clips.iter().map(|clip| clip.category.as_str()).collect();
    groups.dedup();
    assert_eq!(groups, SOUND_GROUPS);
    let category = |id: &str| sound_category(catalogue.get(id).unwrap());
    assert_eq!(category("kenney-interface-confirmation-001"), "界面反馈");
    assert_eq!(category("kenney-interface-error-001"), "界面提示");
    assert_eq!(category("kenney-rpg-dooropen-1"), "日常拟音");
    assert_eq!(category("kenney-rpg-dropleather"), "日常拟音");
    assert_eq!(category("kenney-impact-footstep-snow-001"), "脚步声");
    assert_eq!(category("kenney-impact-impactwood-heavy-000"), "撞击");
    assert_eq!(category("kenney-digital-powerup1"), "上升音");
    assert_eq!(category("kenney-jingle-nes-00"), "音乐提示");
    assert_eq!(category("kenney-casino-card-fan-1"), "日常拟音");
    assert_eq!(category("artisticdude-rpg-door"), "日常拟音");
    assert_eq!(category("artisticdude-rpg-swing2"), "嗖声");
    assert_eq!(category("artisticdude-rpg-sword-unsheathe5"), "日常拟音");
    assert_eq!(pretty_sound_name("artisticdude-rpg-swing2.wav"), "武器挥动风声 2 · artisticdude");
    assert_eq!(pretty_sound_name("artisticdude-rpg-sword-unsheathe5.wav"), "刀剑出鞘碰击 5 · artisticdude");
    assert_eq!(pretty_sound_name("artisticdude-rpg-door.wav"), "吱呀开门拟音 · artisticdude");
    assert_eq!(pretty_sound_name("artisticdude-rpg-metal-small2.wav"), "小金属物拟音 2 · artisticdude");
    assert_eq!(pretty_sound_name("kenney-casino-card-fan-1.ogg"), "展开纸牌 1 · Kenney");
    assert_eq!(pretty_sound_name("kenney-jingle-nes-00.ogg"), "8位音乐提示 00 · Kenney");
    let mut ids = std::collections::HashSet::new();
    for clip in &clips {
        let file = clip.path.as_str().strip_prefix("assets/audio/community/").unwrap();
        let id = Path::new(file).file_stem().and_then(|name| name.to_str()).unwrap();
        assert!(ids.insert(id), "duplicate sound {id}");
        let sound = catalogue.get(id).expect("preview and add need an existing native id");
        assert_eq!(sound.file, file);
        assert_eq!(clip.author.as_str(), sound.author.as_str());
        assert_eq!(clip.source.as_str(), sound.source.as_str());
        assert_eq!(clip.license.as_str(), sound.license.as_str());
        assert!(clip.seconds > 0.0);
        assert_eq!(clip.seconds, sound.duration as f32);
    }
}

/// `kenney-interface-select-006.ogg` -> `选择 006 · Kenney`: the shipped
/// library is shown in Chinese, while the file name stays the stable id.
fn pretty_sound_name(file: &str) -> String {
    let stem = Path::new(file).file_stem().and_then(|name| name.to_str()).unwrap_or(file);
    let (maker, rest) = if let Some(r) = stem.strip_prefix("kenney-interface-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("kenney-ui-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("kenney-digital-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("kenney-sci-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("kenney-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("indiedevs-") {
        ("IndieDevs", r)
    } else if stem.starts_with("artisticdude-rpg-") {
        ("artisticdude", stem)
    } else {
        ("", stem)
    };
    let mut parts = rest.rsplitn(2, '-');
    let named = match (parts.next(), parts.next()) {
        (Some(num), Some(word)) if num.chars().all(|c| c.is_ascii_digit()) => {
            format!("{} {}", sound_word(word), num)
        }
        _ => sound_word(rest),
    };
    if maker.is_empty() {
        named
    } else {
        format!("{named} · {maker}")
    }
}

/// The words a sound may carry in its file name, in the library's language.
fn sound_word(word: &str) -> String {
    let w = word.trim_end_matches(|c: char| c.is_ascii_digit());
    let n = word.trim_start_matches(|c: char| !c.is_ascii_digit());
    let label = match w {
        "select" => "选择", "click" => "点击", "toggle" => "切换",
        "open" => "打开", "close" => "关闭", "confirmation" => "确认",
        "error" => "错误", "drop" => "放下", "back" => "返回",
        "rollover" => "悬停", "switch" => "开关", "tick" => "刻度",
        "bong" => "钟鸣提示", "glass" => "玻璃轻响", "glitch" => "故障杂音",
        "maximize" => "窗口最大化", "minimize" => "窗口最小化",
        "pluck" => "拨弦", "question" => "询问提示", "scratch" => "刮擦声",
        "scroll" => "滚动", "twotone" => "双音提示", "threetone" => "三音提示",
        "phaserup" => "相位上扫", "powerup" => "能量上升",
        "pepsound" => "电子音", "computernoise" => "计算机噪声",
        "lowfrequency-explosion" => "低频爆炸", "slide" => "滑动",
        "button" => "按钮", "interface" => "界面", "ui" => "界面",
        "rpg-belthandle" => "摆弄腰带", "rpg-bookclose" => "合上书本",
        "rpg-bookflip" => "翻书", "rpg-bookopen" => "打开书本",
        "rpg-bookplace" => "放下书本", "rpg-chop" => "劈砍",
        "rpg-cloth" => "衣料摩擦", "rpg-clothbelt" => "布带摩擦",
        "rpg-creak" => "吱呀声", "rpg-doorclose" => "关门", "rpg-dooropen" => "开门",
        "rpg-drawknife" => "拔刀", "rpg-dropleather" => "皮革落地",
        "rpg-footstep" => "脚步声", "rpg-handlecoins" => "拨弄硬币",
        "rpg-handlesmallleather" => "小皮件摩擦", "rpg-knifeslice" => "刀刃划过",
        "rpg-metalclick" => "金属咔嗒声", "rpg-metallatch" => "金属插销",
        "rpg-metalpot" => "金属锅碰响",
        "artisticdude-rpg-armor-light" => "轻甲拟音",
        "artisticdude-rpg-beads" => "珠串拟音",
        "artisticdude-rpg-bottle" => "瓶子拟音",
        "artisticdude-rpg-bubble" => "气泡拟音",
        "artisticdude-rpg-chainmail" => "锁子甲拟音",
        "artisticdude-rpg-cloth-heavy" => "厚布拟音",
        "artisticdude-rpg-cloth" => "布料拟音",
        "artisticdude-rpg-coin" => "硬币拟音",
        "artisticdude-rpg-metal-ringing" => "金属回响拟音",
        "artisticdude-rpg-metal-small" => "小金属物拟音",
        "artisticdude-rpg-wood-small" => "小木件拟音",
        "artisticdude-rpg-door" => "吱呀开门拟音",
        "artisticdude-rpg-swing" => "武器挥动风声",
        "artisticdude-rpg-sword-unsheathe" => "刀剑出鞘碰击",
        "impact-footstep-carpet" => "地毯脚步", "impact-footstep-concrete" => "水泥地脚步",
        "impact-footstep-grass" => "草地脚步", "impact-footstep-snow" => "雪地脚步",
        "impact-footstep-wood" => "木地板脚步", "impact-impactbell-heavy" => "重敲铃铛",
        "impact-impactgeneric-light" => "轻微碰撞", "impact-impactmining" => "采矿敲击",
        "impact-impactglass-light" => "玻璃轻碰", "impact-impactglass-medium" => "玻璃碰撞",
        "impact-impactglass-heavy" => "玻璃重击", "impact-impactmetal-light" => "金属轻碰",
        "impact-impactmetal-medium" => "金属碰撞", "impact-impactmetal-heavy" => "金属重击",
        "impact-impactplank-medium" => "木板敲击", "impact-impactplate-light" => "盘子轻碰",
        "impact-impactplate-medium" => "盘子碰撞", "impact-impactplate-heavy" => "盘子重击",
        "impact-impactpunch-medium" => "拳击", "impact-impactpunch-heavy" => "重拳击打",
        "impact-impactsoft-medium" => "软物撞击", "impact-impactsoft-heavy" => "软物重击",
        "impact-impacttin-medium" => "铁皮敲击", "impact-impactwood-light" => "木头轻碰",
        "impact-impactwood-medium" => "木头碰撞", "impact-impactwood-heavy" => "木头重击",
        "casino-card-fan" => "展开纸牌",
        "casino-card-place" => "放置纸牌",
        "casino-card-shove" => "推移纸牌",
        "casino-card-shuffle" => "洗牌",
        "casino-card-slide" => "滑动纸牌",
        "casino-cards-pack-open" => "打开牌盒",
        "casino-cards-pack-take-out" => "取出纸牌",
        "casino-chip-lay" => "放置筹码",
        "casino-chips-collide" => "筹码碰撞",
        "casino-chips-handle" => "摆弄筹码",
        "casino-chips-stack" => "堆放筹码",
        "casino-dice-grab" => "拿起骰子",
        "casino-dice-shake" => "摇动骰子",
        "casino-dice-throw" => "掷骰子",
        "casino-die-throw" => "掷单颗骰子",
        "jingle-nes" => "8位音乐提示",
        "jingle-hit" => "重音音乐提示",
        "jingle-pizzi" => "拨弦音乐提示",
        "jingle-sax" => "萨克斯音乐提示",
        "jingle-steel" => "钢鼓音乐提示",
        "dark-forest-waltz-demo" => "幽暗森林圆舞曲",
        "phantom-party-demo" => "幻影派对",
        "pixel-paradise-demo" => "像素乐园",
        "pixel-prowler-demo" => "像素潜行者",
        "pixelated-hearts-parade-demo" => "像素爱心巡游",
        "pixelated-paradise-demo" => "像素天堂",
        "running-happy-demo" => "快乐奔跑",
        "whimsical-walk-in-the-woods-demo" => "林间漫步",
        "whimsical-wanderer-demo" => "奇想漫游者",
        "whimsical-wanderlust-demo" => "漫游之念",
        _ => return word.to_owned(),
    };
    if n.is_empty() || n == w { label.to_owned() } else { format!("{label} {n}") }
}

/// Use the catalogue category first: the Impact pack also contains footsteps.
fn sound_category(sound: &concat_host::sounds::Listed) -> &'static str {
    let id = sound.id.as_str();
    match sound.category.as_str() {
        "Music" => "背景音乐",
        "Jingle" => "音乐提示",
        "Foley" if id.contains("footstep") => "脚步声",
        "Foley" => "日常拟音",
        "Impact" => "撞击",
        "Riser" => "上升音",
        "Whoosh" => "嗖声",
        _ if id.starts_with("kenney-sci-") || id.starts_with("kenney-digital-") => "科幻电子",
        _ if id.contains("error") || id.contains("question") || id.contains("bong") => "界面提示",
        _ if id.contains("select") || id.contains("click") || id.contains("toggle")
            || id.contains("switch") || id.contains("open") || id.contains("close") => "界面点击",
        _ => "界面反馈",
    }
}

// Only paths verified by stage_film can enter the media bin. The downloaded
// project may also contain text, scripts and documents: do not run or import those.
fn importable(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "mts" | "m2ts" | "mp3" | "wav" | "aac"
            | "m4a" | "flac" | "ogg" | "png" | "jpg" | "jpeg" | "webp" | "gif"
            | "bmp" | "tif" | "tiff"
    )
}

fn community_error(reason: &str) -> String {
    let zh = crate::i18n::current() == "zh-Hans";
    if let Some(dir) = reason.strip_prefix("existing community download: ") {
        return if zh {
            format!("无法核验旧下载，原文件未覆盖。请检查目录和读取权限。如需重新下载，请先备份并移走旧目录：\n{dir}")
        } else {
            format!("Could not verify the existing download. No files were overwritten. Check read access or back up and move this folder before downloading again:\n{dir}")
        };
    }
    if !zh {
        return reason.to_owned();
    }
    community_error_zh(reason).to_owned()
}

fn community_error_zh(reason: &str) -> &'static str {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("invalid community feed") {
        "社区列表格式异常，请稍后刷新。"
    } else if lower.contains("article has no text") {
        "这篇帖子暂无正文，仍可阅读摘要。"
    } else if lower.contains("license changed") {
        "作品许可已变化，请刷新列表，核对许可后再下载。"
    } else if lower.contains("license") {
        "作品没有标明许可，暂不支持下载。"
    } else if lower.contains("exists") || lower.contains("already") {
        "下载目录已存在，为避免覆盖请先移走原目录。"
    } else if lower.contains("sha256") || lower.contains("mismatch") || lower.contains("digest") {
        "素材校验失败，没有导入工程。请重试。"
    } else if lower.contains("bytes, wanted") || lower.contains("exceeds its declared size") {
        "素材大小与清单不符，没有导入工程。请重试下载。"
    } else if lower.contains("path") || lower.contains("invalid") || lower.contains("missing https download url") {
        "作品清单含无效地址或文件名，已停止下载。"
    } else if lower.contains("permission") || lower.contains("denied") {
        "无法写入下载目录，请检查权限。"
    } else if lower.contains("404") {
        "社区已找不到此内容，请刷新列表。"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "社区连接或素材传输超时，请检查网络后重试。"
    } else if lower.contains("connection") || lower.contains("unexpected eof") {
        "素材传输中断，请检查网络后重试。"
    } else if lower.contains("http") {
        "社区服务未响应，请检查网络后重试。"
    } else {
        "无法读取社区内容或保存素材，请检查文件和可用空间后重试。"
    }
}

// A community refresh can reorder or prepend films. Only a matching
// source can supply a bundled image, file count and additional description.
fn community_art_index(sources: &[serde_json::Value], film: &CommunityFilm) -> i32 {
    sources.iter().find(|source| {
        source["owner"].as_str() == Some(film.owner.as_str())
            && source["name"].as_str() == Some(film.name.as_str())
            && source["source"].as_str() == Some(film.poster_url.as_str())
    }).and_then(|source| source["file"].as_str()?.strip_suffix(".jpg")?.parse().ok())
        .unwrap_or(-1)
}

const COMMUNITY_ART: &str = include_str!("../ui/openfilm/posters/sources.json");

#[test]
fn community_art_follows_identity_when_feed_order_changes() {
    let mut sources: Vec<serde_json::Value> = serde_json::from_str(COMMUNITY_ART).unwrap();
    sources.reverse();
    for source in &sources {
        let mut film = CommunityFilm {
            owner: source["owner"].as_str().unwrap().into(),
            name: source["name"].as_str().unwrap().into(),
            poster_url: source["source"].as_str().unwrap().into(),
            ..Default::default()
        };
        let index = community_art_index(&sources, &film);
        assert_eq!(format!("{index:02}.jpg"), source["file"].as_str().unwrap());
        film.owner = "another-author".into();
        assert_eq!(community_art_index(&sources, &film), -1);
    }
    assert_eq!(community_art_index(&sources, &CommunityFilm::default()), -1);
}

fn community_matches(row: &CommunityFilm, query: &str) -> bool {
    query.split_whitespace().all(|word| {
        [&row.title, &row.owner, &row.category, &row.description, &row.license]
            .iter().any(|field| field.to_lowercase().contains(word))
    })
}

// Resolve the selection at completion, not the tab or row that started the request.
fn refreshed_index(rows: &[CommunityFilm], selected: Option<&CommunityFilm>, query: &str) -> i32 {
    let Some(old) = selected else { return -1 };
    let query = query.to_lowercase();
    rows.iter().position(|row| {
        row.owner == old.owner && row.name == old.name && community_matches(row, &query)
    }).map_or(-1, |index| index as i32)
}

#[test]
fn community_refresh_tracks_identity_and_respects_a_changed_filter() {
    let film = CommunityFilm {
        owner: "msqq".into(), name: "film-b".into(), title: "小镇的黎明".into(), ..Default::default()
    };
    let other = CommunityFilm { owner: "another".into(), ..film.clone() };
    let rows = [other, film.clone()];
    assert_eq!(refreshed_index(&rows, Some(&film), "小镇 MSQQ"), 1);
    assert_eq!(refreshed_index(&rows[..1], Some(&film), ""), -1);
    assert_eq!(refreshed_index(&rows, Some(&film), "another"), -1);
    assert_eq!(refreshed_index(&rows, None, ""), -1);
}

#[test]
fn community_refresh_distinguishes_invalid_and_empty_feeds() {
    assert!(feed_items(br#"{"items":[]}"#).unwrap().is_empty());
    for invalid in [r#"{"items":null}"#, "{}", "not json"] {
        assert!(feed_items(invalid.as_bytes()).is_err());
    }
}

#[test]
fn community_search_and_verified_media_selection() {
    let film = CommunityFilm {
        title: "湖畔日落".into(), owner: "FilmMaker".into(),
        category: "航拍".into(), license: "CC-BY-4.0".into(), ..Default::default()
    };
    assert!(community_matches(&film, "湖畔"));
    assert!(community_matches(&film, "filmmaker"));
    assert!(community_matches(&film, "航拍"));
    assert!(community_matches(&film, "湖畔 filmmaker cc-by"));
    assert!(!community_matches(&film, "航拍 cc0"));
    assert!(!community_matches(&film, "配乐"));
    assert!(importable(Path::new("media/clip.MOV")));
    assert!(importable(Path::new("recording.OGG")));
    for path in ["film.html", "clip.mp4.exe", "timeline.json", "script.md", "meta"] {
        assert!(!importable(Path::new(path)));
    }
}

#[test]
fn community_progress_tracks_chunks_and_cancel_does_not_publish() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let data = vec![5u8; 128 * 1024];
    let film = serde_json::json!({"files": [{
        "path": "sample.mp4", "url": "https://example.test/sample.mp4",
        "bytes": data.len(), "sha256": format!("{:x}", Sha256::digest(&data)),
    }]});
    let cancel = AtomicBool::new(false);
    let progress = std::cell::RefCell::new(Vec::new());
    let download = |name: &str, report: &dyn Fn(i32)| {
        stage_film(tmp.path().join(name), &film, serde_json::Value::Null, report, &cancel, |_| {
            Ok(Box::new(std::io::Cursor::new(data.clone())))
        })
    };
    let saved = download("ok", &|n| progress.borrow_mut().push(n)).unwrap();
    assert_eq!(*progress.borrow(), [50, 99]);
    assert!(saved.dir.join("sample.mp4").is_file());
    let stopped = download("stop", &|_| cancel.store(true, Ordering::Relaxed));
    assert!(matches!(stopped, Err(reason) if reason == "cancelled"));
    assert!(!tmp.path().join("stop").exists());
}

#[test]
fn community_transfer_errors_use_the_io_kind_only() {
    for (kind, expected) in [
        (ErrorKind::TimedOut, "超时"),
        (ErrorKind::WouldBlock, "超时"),
        (ErrorKind::ConnectionReset, "传输中断"),
    ] {
        let reason = transfer_error(&std::io::Error::new(kind, "private detail"));
        assert!(!reason.contains("private detail"));
        assert!(community_error_zh(&reason).contains(expected));
    }
}

#[test]
fn revisiting_a_community_download_rechecks_all_files_without_overwriting() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("download");
    let cancel = AtomicBool::new(false);
    let raw = b"example";
    let film = serde_json::json!({"files": [{
        "path": "assets/shot.MOV", "url": "https://example.test/shot.mov",
        "bytes": raw.len(), "sha256": format!("{:x}", Sha256::digest(raw)),
    }]});
    let meta = serde_json::json!({"owner":"alice","name":"movie","license":"CC0"});
    let first = stage_film(dir.clone(), &film, meta.clone(), &|_| {}, &cancel, |_| {
        Ok(Box::new(std::io::Cursor::new(raw.to_vec())))
    }).unwrap();
    assert_eq!(first.media.len(), 1);
    let check = |credit| stage_film(dir.clone(), &film, credit, &|_| {}, &cancel, |_| panic!("no download"));
    assert!(check(serde_json::json!({"owner":"bob"})).is_err());
    assert_eq!(check(meta.clone()).unwrap().media, first.media);
    assert_eq!(film["files"][0]["sha256"], first.media[0].1);
    fs::write(&first.media[0].0, b"changed").unwrap();
    let error = check(meta).err().unwrap();
    assert_eq!(error, format!("existing community download: {}", dir.display()));
    assert_eq!(fs::read(&first.media[0].0).unwrap(), b"changed");
}

/// Keep the manifest hash pinned from download to import, even for older
/// local receipts. The worker returns nothing to import if a check fails.
fn prepare_community_import(
    files: &[(PathBuf, String)],
    license: &str,
) -> Result<crate::panes::media_bin::MediaMsg, String> {
    use crate::panes::media_bin::{MediaMsg, verify_download};
    let mut receipts = std::collections::HashMap::new();
    let mut results = Vec::with_capacity(files.len());
    for (path, expected) in files {
        let mut credit = concat_host::project_archive::community_credit(path)
            .filter(|entry| entry["license"] == license && verify_download(path, expected))
            .ok_or_else(|| {
                if crate::i18n::current() == "zh-Hans" {
                    "社区文件或署名与下载记录不符，请在社区重新校验后再导入。"
                } else {
                    "Community media or credit changed. Verify the download again before importing."
                }
            })?;
        credit["sha256"] = expected.clone().into();
        let result = concat_host::media::probe(&path.to_string_lossy());
        if let Ok(summary) = &result {
            receipts.insert(summary.path.clone(), credit);
        }
        results.push(result);
    }
    Ok(MediaMsg::Imported { results, receipts, markdown_skipped: false })
}

#[test]
fn replacing_a_download_before_import_does_not_transfer_its_credit() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("bobbycat-community/creator-alice/bobbycat-song");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("music.wav");
    let bytes = include_bytes!("../../../../assets/audio/music-pulse-loop.wav");
    fs::write(&path, bytes).unwrap();
    let hash = format!("{:x}", Sha256::digest(bytes));
    let files = vec![(path.clone(), hash.clone())];
    let receipt = dir.join("community.json");
    fs::write(&receipt, br#"{"source":"https://openfilm.dev/v1/community/films/alice/song","credit":"Alice","license":"CC-BY-4.0","redistributable":false}"#).unwrap();
    assert!(prepare_community_import(&files, "CC0").is_err());
    let crate::panes::media_bin::MediaMsg::Imported { results, receipts, .. } =
        prepare_community_import(&files, "CC-BY-4.0").unwrap() else { panic!() };
    let credit = &receipts[&results[0].as_ref().unwrap().path];
    assert_eq!(credit["sha256"], hash);
    assert_eq!(credit["redistributable"], false);
    fs::write(&path, include_bytes!("../../../../assets/audio/click-ui-soft.wav")).unwrap();
    assert!(prepare_community_import(&files, "CC-BY-4.0").is_err());
    fs::write(&path, bytes).unwrap();
    fs::remove_file(receipt).unwrap();
    assert!(prepare_community_import(&files, "CC-BY-4.0").is_err());
}

/// Answers every callback the panel has.
pub fn bind(app: &App) {
    let weak = app.as_weak();
    let cancel = Arc::new(AtomicBool::new(false));
    let downloading = Arc::new(AtomicBool::new(false));

    let community = app.global::<crate::ui::OpenFilm>();
    let sources: Vec<serde_json::Value> = serde_json::from_str(COMMUNITY_ART).unwrap_or_default();
    community.on_community_art_index(move |row| community_art_index(&sources, &row));
    community.on_community_filter(|rows, query| {
        let query = query.trim().to_lowercase();
        let indices: Vec<i32> = rows.iter().enumerate()
            .filter(|(_, row)| community_matches(row, &query))
            .map(|(index, _)| index as i32)
            .collect();
        ModelRc::new(VecModel::from(indices))
    });
    let verified = Arc::new(std::sync::Mutex::new(Vec::<(PathBuf, String)>::new()));
    let media = verified.clone();
    let import_window = weak.clone();
    community.on_community_import(move || {
        let Some(window) = import_window.upgrade() else { return };
        let feed = window.global::<crate::ui::OpenFilm>();
        let Some(selected) = usize::try_from(feed.get_community_selected_index()).ok()
            .and_then(|index| feed.get_films().row_data(index)) else { return };
        if feed.get_community_state() == 1 || selected.license.trim().is_empty()
            || selected.owner != feed.get_downloaded_owner()
            || selected.name != feed.get_downloaded_name() { return; }
        let files = media.lock().unwrap().clone();
        if files.is_empty() { return; }
        crate::host::Shell::with(|shell, _| {
            if shell.studio.borrow().on_start { return; }
            let license = selected.license;
            crate::host::spawn_long_in_project(
                move || prepare_community_import(&files, &license),
                move |studio, app, _, result| match result {
                    Ok(message) => studio.handle(crate::panes::Msg::Media(message)),
                    Err(error) => {
                        let g = app.global::<crate::ui::OpenFilm>();
                        if g.get_downloaded_owner() == selected.owner && g.get_downloaded_name() == selected.name {
                            g.set_downloaded_owner("".into());
                            g.set_downloaded_name("".into());
                            g.set_downloaded_count(0);
                        }
                        studio.notify(&error, true);
                    }
                },
            );
        });
    });

    // ── the feed ────────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        let media = verified.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_community_load(move || {
                let Some(window) = weak.upgrade() else { return };
                let panel = window.global::<crate::ui::OpenFilm>();
                if matches!(panel.get_community_state(), 1 | 3) { return; }
                panel.set_downloading_name("".into());
                panel.set_downloading_owner("".into());
                panel.set_community_state(1);
                let media = media.clone();
                let weak = weak.clone();
                std::thread::spawn(move || {
                    let answer = feed(50);
                    let lessons = tutorials(50);
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        let g = app.global::<crate::ui::OpenFilm>();
                        let active = g.get_community_tab();
                        let current = if active == 0 { g.get_films() } else { g.get_tutorials() };
                        let selected = usize::try_from(g.get_community_selected_index()).ok()
                            .and_then(|index| current.row_data(index));
                        let mut failed = false;
                        for (tab, result) in [(0, answer), (1, lessons)] {
                            let error = match result {
                                Ok(items) => {
                                    let rows: Vec<_> = items.into_iter().map(Film::into_slint).collect();
                                    if tab == active {
                                        g.set_community_selected_index(refreshed_index(
                                            &rows, selected.as_ref(), &g.get_community_query(),
                                        ));
                                    }
                                    let model = ModelRc::new(VecModel::from(rows));
                                    if tab == 0 {
                                        // A film can keep its identity but change license or revision.
                                        media.lock().unwrap().clear();
                                        g.set_downloaded_owner("".into());
                                        g.set_downloaded_name("".into());
                                        g.set_downloaded_count(0);
                                        g.set_films(model);
                                    } else {
                                        g.set_tutorials(model);
                                    }
                                    String::new()
                                }
                                Err(why) => {
                                    failed = true;
                                    log::warn!("openfilm: feed {tab}: {why}");
                                    community_error(&why)
                                }
                            };
                            if tab == 0 { g.set_films_failure(error.into()); }
                            else { g.set_tutorials_failure(error.into()); }
                        }
                        g.set_community_state(if failed { 4 } else { 2 });
                        g.set_community_failure_reason("".into());
                    });
                });
            });
    }

    // ── download ────────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        let cancel = cancel.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_community_download(move |owner, name| {
                let Some(window) = weak.upgrade() else { return };
                let g = window.global::<crate::ui::OpenFilm>();
                let Some(listed) = g.get_films().iter()
                    .find(|row| row.owner == owner && row.name == name)
                else { return };
                if g.get_community_state() == 1 || downloading.swap(true, Ordering::Relaxed) {
                    return;
                }
                cancel.store(false, Ordering::Relaxed);
                g.set_downloading_name(name.clone());
                g.set_downloading_owner(owner.clone());
                g.set_community_state(3);
                g.set_community_download_percent(0);
                g.set_community_failure_reason("".into());
                let weak = weak.clone();
                let cancel = cancel.clone();
                let downloading = downloading.clone();
                let verified = verified.clone();
                std::thread::spawn(move || {
                    let last = Arc::new(AtomicI32::new(-1));
                    let back = weak.clone();
                    let last_in = last.clone();
                    let tick = move |pct: i32| {
                        if last_in.swap(pct, Ordering::Relaxed) == pct {
                            return;
                        }
                        let back = back.clone();
                        let _ = back.upgrade_in_event_loop(move |app| {
                            app.global::<crate::ui::OpenFilm>()
                                .set_community_download_percent(pct);
                        });
                    };
                    let answer = fetch_film(&owner, &name, &listed.license, &tick, &cancel);
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        downloading.store(false, Ordering::Relaxed);
                        let g = app.global::<crate::ui::OpenFilm>();
                        match answer {
                            Ok(f) if f.kept == f.wanted && f.credit => {
                                g.set_community_state(2);
                                g.set_community_download_percent(100);
                                g.set_community_failure_reason("".into());
                                debug_assert!(f.media.iter().all(|(path, _)| path.starts_with(&f.dir)));
                                let count = f.media.len() as i32;
                                *verified.lock().unwrap() = f.media;
                                g.set_downloaded_owner(owner);
                                g.set_downloaded_name(name);
                                g.set_downloaded_count(count);
                                log::info!("openfilm: verified {} files, {count} importable", f.kept);
                            }
                            // Files landed but the folder is not the film:
                            // say which, rather than a green 100 % over a
                            // folder that is short or has no credit line.
                            Ok(f) => {
                                g.set_community_state(4);
                                g.set_community_download_percent(99);
                                g.set_community_failure_reason(
                                    if crate::i18n::current() == "zh-Hans" {
                                        format!("已保存 {} / {} 个文件，署名{}。请重试下载。",
                                            f.kept, f.wanted, if f.credit { "已写入" } else { "未写入" })
                                    } else {
                                        format!("{} of {} files landed; credit {}", f.kept, f.wanted,
                                            if f.credit { "written" } else { "NOT written" })
                                    }.into(),
                                );
                            }
                            Err(why) => {
                                let cancelled = why == "cancelled";
                                g.set_community_state(if cancelled { 2 } else { 4 });
                                if cancelled {
                                    g.set_community_failure_reason("".into());
                                } else {
                                    g.set_community_failure_reason(community_error(&why).into());
                                }
                            }
                        }
                    });
                });
            });
    }

    // ── cancel ──────────────────────────────────────────────────────────
    {
        let cancel = cancel.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_community_cancel(move || {
                cancel.store(true, Ordering::Relaxed);
            });
    }

    // ── open a film's page ──────────────────────────────────────────────
    app.global::<crate::ui::OpenFilm>()
        .on_community_open(|preview_url| {
            let url = preview_url.as_str();
            official_preview_url(url) && opener::open(url).is_ok()
        });

    // ── sounds ──────────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_sound_preview(move |path| {
                // The audition itself belongs to the editor's own player; the
                // panel only says which row is playing.
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let g = app.global::<crate::ui::OpenFilm>();
                    if g.get_previewing_path().as_str() == path.as_str() {
                        g.set_previewing_path("".into());
                    } else {
                        g.set_previewing_path(path.clone());
                    }
                    g.set_sound_state(2);
                });
            });
    }

    // ── a sound into the bin ────────────────────────────────────────────
    {
        app.global::<crate::ui::OpenFilm>().on_sound_add(|path| {
            log::info!("openfilm: add sound {path}");
        });
    }

    // ── the agent pill ──────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_agent_toggled(move || {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let g = app.global::<crate::ui::OpenFilm>();
                    // `agent-pill.slint` writes the new state into the global
                    // before reporting, so this reads it rather than flipping
                    // it again: flipping made the first open read as a close
                    // and returned before anything was probed.
                    if !g.get_agent_expanded() {
                        return;
                    }

                    // Who is here, and what the person's own endpoints can do.
                    let chat = app.global::<crate::ui::CodexChat>();
                    let custom = concat_agent::Config::load().ok()
                        .is_some_and(|c| c.active_endpoint().is_some_and(|e| !e.model.trim().is_empty()));
                    let rows: Vec<AgentChoice> = [("codex", "Codex", true), ("custom", "BobbyCat AI", custom)]
                        .into_iter().map(|(id, name, present)| AgentChoice {
                            id: id.into(), name: name.into(),
                            enabled: present && chat.get_available(),
                        }).collect();
                    g.set_agents(ModelRc::new(VecModel::from(rows)));

                    // The model of the endpoint that is actually selected, not
                    // whichever endpoint happens to be listed first: the
                    // settings page lets a person switch, and the pill must
                    // name the one in use.
                    if g.get_model_name().is_empty() {
                        let model = concat_agent::Config::load()
                            .ok()
                            .and_then(|c| c.active_endpoint().map(|e| e.model.clone()))
                            .filter(|m| !m.is_empty())
                            .or_else(|| my_models().into_iter().next())
                            .unwrap_or_default();
                        g.set_model_name(model.into());
                    }
                    if g.get_reasoning_level().is_empty() {
                        g.set_reasoning_level("low".into());
                    }
                    if g.get_agent_speed().is_empty() {
                        g.set_agent_speed("Off".into());
                    }
                });
            });
    }

    // The list carries a short description. Read the article on demand and
    // discard older replies if a different card was selected in the meantime.
    {
        let weak = weak.clone();
        let request = Arc::new(AtomicI32::new(0));
        app.global::<crate::ui::OpenFilm>()
            .on_tutorial_open(move |owner, name| {
                let Some(window) = weak.upgrade() else { return };
                let g = window.global::<crate::ui::OpenFilm>();
                g.set_article_body("".into());
                g.set_article_state(1);
                let id = request.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                let request = request.clone();
                let weak = weak.clone();
                std::thread::spawn(move || {
                    let result = article_text(&owner, &name);
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        if request.load(Ordering::Relaxed) != id { return; }
                        let g = app.global::<crate::ui::OpenFilm>();
                        match result {
                            Ok(text) => {
                                g.set_article_body(text.into());
                                g.set_article_state(2);
                            }
                            Err(why) => {
                                g.set_article_body(community_error(&why).into());
                                g.set_article_state(4);
                            }
                        }
                    });
                });
            });
    }

    // ── the chat runtime, mirrored into the agent pill ──────────────────
    // The pill must report what the sidebar is doing without opening the
    // sidebar's UI file. A short timer reads the two public properties of
    // `CodexChat` and writes them onto `OpenFilm`; the pill binds those.
    {
        let weak = weak.clone();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(400), move || {
            let Some(app) = weak.upgrade() else { return; };
            let chat = app.global::<crate::ui::CodexChat>();
            let g = app.global::<crate::ui::OpenFilm>();
            let c = chat.get_connection() as i32;
            let r = chat.get_running();
            if g.get_chat_connection() != c { g.set_chat_connection(c); }
            if g.get_chat_running() != r { g.set_chat_running(r); }
        });
        // The timer has to outlive `bind`; Slint keeps repeated timers alive
        // on the event loop, so holding it here is enough on the desktop.
        std::mem::forget(timer);
    }

    // ── choosing one ────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_agent_picked(move |id| {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let chat = app.global::<crate::ui::CodexChat>();
                    if !chat.get_running() && !chat.get_switching() && chat.get_agent_phase() == 0 {
                        chat.invoke_pick_agent(id);
                    }
                });
            });
    }

    // ── the reference clip ──────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_reference_pick(move || {
                let weak = weak.clone();
                // The dialog goes on a thread of its own. `platform::
                // pick_files_async` only wraps the same blocking `rfd` call
                // on a desk, so calling it here would freeze the window for
                // as long as the picker is open - which reads as "stuck on
                // analysing" once the row's buttons grey out.
                std::thread::spawn(move || {
                    let Some(paths) = crate::platform::pick_files(
                        &crate::i18n::t("openFilm.referenceVideo"),
                        Some((&crate::i18n::t("common.video"), &["mp4", "mov", "mkv", "webm"])),
                    ) else {
                        return;
                    };
                    let Some(first) = paths.into_iter().next() else {
                        return;
                    };
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        let g = app.global::<crate::ui::OpenFilm>();
                        g.set_reference_path(first.display().to_string().into());
                        // 0 is "chosen, not analysed": the panel greys its
                        // buttons only at 1, so the person can still press
                        // Analyse after a pick. Setting 1 here left it
                        // disabled for ever, because nothing moved it on.
                        reference_compare::invalidate_profile();
                        reference_compare::reset(&app);
                    });
                });
            });
    }

    reference_compare::bind(app);
    shots::bind(app);
}

fn article_text(owner: &str, name: &str) -> Result<String, String> {
    validate_entry(owner, name)?;
    let url = format!("{BASE}/v1/community/tutorials/{owner}/{name}");
    let data = get(&url)?;
    let value = serde_json::from_slice(&data).map_err(|e| format!("invalid article: {e}"))?;
    article_body(&value)
}

fn article_body(value: &serde_json::Value) -> Result<String, String> {
    let article = &value["tutorial"];
    ["body", "about"].iter()
        .filter_map(|key| article.get(*key)?.as_str())
        .find(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "article has no text".into())
}

#[test]
fn a_post_can_be_a_short_note_or_a_complete_lesson() {
    let short = serde_json::json!({"tutorial":{"about":"一条讨论", "body":""}});
    let long = serde_json::json!({"tutorial":{"about":"摘要", "body":"第一段\n第二段"}});
    assert_eq!(article_body(&short).unwrap(), "一条讨论");
    assert_eq!(article_body(&long).unwrap(), "第一段\n第二段");
    assert!(article_body(&serde_json::json!({})).is_err());
    assert!(validate_entry("writer", "../other").is_err());
}

/// The community's tutorials, lessons and making-of notes. The endpoint is
/// `feed?kind=posts`; `kind=tutorials` answers 400 and `/tutorials` is 404.
/// They use the same row shape as films so the panel reuses one row component.
pub fn tutorials(limit: usize) -> Result<Vec<Film>, String> {
    let url = format!("{BASE}/v1/community/feed?kind=posts&limit={}", limit.min(50));
    let items = feed_items(&get(&url)?)?;
    let mut out = Vec::new();
    for f in items {
        let s = |k: &str| f.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
        let owner = s("owner");
        let name = s("name");
        if validate_entry(&owner, &name).is_err() { continue; }
        let cover = f.get("cover").and_then(|c| c.get("sha256"))
            .and_then(|x| x.as_str()).unwrap_or("");
        let cat = match s("type").as_str() {
            "tutorial" => "入门教程", "lessons" => "新手课堂",
            "making-of" => "实战记录", "discussion" => "社区讨论",
            "collab" => "合作招募", _ => "社区教程",
        };
        out.push(Film {
            owner: owner.clone(),
            name: name.clone(),
            title: { let t = s("title"); if t.is_empty() { name.clone() } else { t } },
            description: s("description"),
            category: cat.into(),
            seconds: 0.0,
            license: s("license").trim().to_owned(),
            poster: if cover.is_empty() { String::new() }
                else { format!("{BASE}/library/community/v1/blobs/{cover}") },
            preview: String::new(),
            bytes: f.get("length").and_then(|x| x.as_i64()).unwrap_or(0)
                .min(i32::MAX as i64) as i32,
        });
    }
    Ok(out)
}

/// The sounds the panel starts with.
pub fn initial_sounds() -> Vec<SoundClip> {
    shipped_sounds()
}

/// The model the window opens with: the active endpoint's, from the same
/// `agent.json` the settings page writes. `None` when the person has not
/// configured one yet, which leaves the pill showing its "unset" words.
pub fn active_model() -> Option<String> {
    concat_agent::Config::load()
        .ok()
        .and_then(|c| c.active_endpoint().map(|e| e.model.clone()))
        .filter(|m| !m.is_empty())
        .or_else(|| my_models().into_iter().next())
}
