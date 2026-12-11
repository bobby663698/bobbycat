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
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

/// Where the community's read endpoints live.
const BASE: &str = "https://openfilm.dev";
/// What the request says it is.
const UA: &str = "bobbycat/0.2.19 (+https://bobbycat.local)";

/// One row of the feed, before it becomes Slint's struct.
#[derive(Debug, Clone)]
pub struct Film {
    pub owner: String,
    pub name: String,
    pub title: String,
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
            duration_sec: self.seconds,
            license: self.license.into(),
            poster_url: self.poster.into(),
            preview_url: self.preview.into(),
            bytes: self.bytes,
        }
    }
}

/// The feed, read anonymously: the endpoints answer without a key.
pub fn feed(limit: usize) -> Result<Vec<Film>, String> {
    let url = format!("{BASE}/v1/community/feed?kind=films&limit={}", limit.min(50));
    let body = get(&url)?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
    let items = v
        .get("items")
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for f in items {
        let s = |k: &str| f.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
        let play = f.get("playback").cloned().unwrap_or(serde_json::Value::Null);
        let owner = s("owner");
        let name = s("name");
        if owner.is_empty() || name.is_empty() {
            continue;
        }
        out.push(Film {
            poster: format!("{BASE}/v1/community/films/{owner}/{name}/poster"),
            preview: play
                .get("preview")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_owned(),
            title: {
                let t = s("title");
                if t.is_empty() { name.clone() } else { t }
            },
            seconds: f.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) as f32,
            license: s("license"),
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

/// One GET, as bytes.
fn get(url: &str) -> Result<Vec<u8>, String> {
    let resp = ureq::agent()
        .get(url)
        .set("User-Agent", UA)
        .timeout(std::time::Duration::from_secs(40))
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let mut buf = Vec::new();
    use std::io::Read;
    resp.into_reader()
        .read_to_end(&mut buf)
        .map_err(|e| format!("{url}: {e}"))?;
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

/// What a finished download actually did, so the panel can tell a complete
/// one from a partial one. A run that skipped entries still returns files;
/// reporting 100 % on it would say "done" over a folder that is not.
pub struct Fetched {
    pub dir: PathBuf,
    pub kept: usize,
    pub wanted: usize,
    pub credit: bool,
}

/// One film's every file, into `download_root()/bobbycat-<name>`.
///
/// `progress` is called only when the whole percentage changes; `cancel` is
/// read between files. The folder, the count that landed and whether the
/// credit line was written all come back, so a partial run is visible.
pub fn fetch_film(
    owner: &str,
    name: &str,
    progress: &dyn Fn(i32),
    cancel: &Arc<AtomicBool>,
) -> Result<Fetched, String> {
    let detail = format!("{BASE}/v1/community/films/{owner}/{name}");
    let body = get(&detail)?;
    let v: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("{detail}: {e}"))?;
    let film = v.get("film").ok_or("the service gave no film")?;
    let files = film
        .get("files")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    if files.is_empty() {
        return Err("the film lists no files".into());
    }
    let total: u64 = files
        .iter()
        .map(|f| f.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0))
        .sum();

    let dir = download_root().join(format!("bobbycat-{name}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{dir:?}: {e}"))?;

    let mut done = 0u64;
    let mut kept = 0usize;
    let mut said = -1i32;
    for entry in &files {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let rel = entry.get("path").and_then(|p| p.as_str()).unwrap_or("");
        let url = entry.get("url").and_then(|u| u.as_str()).unwrap_or("");
        let want = entry.get("bytes").and_then(|b| b.as_u64()).unwrap_or(0);
        let want_sha = entry.get("sha256").and_then(|s| s.as_str()).unwrap_or("");
        if rel.is_empty() || url.is_empty() || rel.contains("..") || rel.starts_with('/') {
            continue;
        }
        let dest = dir.join(rel.replace('\\', "/"));
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let bytes = get(url)?;
        if bytes.len() as u64 != want {
            return Err(format!("{rel}: {} bytes, wanted {want}", bytes.len()));
        }
        if !want_sha.is_empty() {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(&bytes);
            let got = format!("{:x}", h.finalize());
            if got != want_sha {
                return Err(format!("{rel}: sha256 mismatch"));
            }
        }
        std::fs::write(&dest, &bytes).map_err(|e| format!("{rel}: {e}"))?;
        kept += 1;
        done += bytes.len() as u64;
        if total > 0 {
            let pct = ((done as f64 / total as f64) * 100.0).round() as i32;
            if pct != said {
                said = pct;
                progress(pct);
            }
        }
    }

    let credit = format!(
        "{} / {owner} / {detail} / {}",
        film.get("title").and_then(|t| t.as_str()).unwrap_or(name),
        film.get("license").and_then(|l| l.as_str()).unwrap_or(""),
    );
    let meta = serde_json::json!({
        "owner": owner,
        "name": name,
        "title": film.get("title"),
        "license": film.get("license"),
        "source": detail,
        "credit": credit,
        "files": kept,
    });
    let credit = std::fs::write(
        dir.join("community.json"),
        serde_json::to_vec_pretty(&meta).unwrap_or_default(),
    )
    .is_ok();
    log::info!(
        "openfilm: {owner}/{name} {kept}/{} files into {} (credit {})",
        files.len(),
        dir.display(),
        if credit { "written" } else { "NOT written" }
    );
    Ok(Fetched { dir, kept, wanted: files.len(), credit })
}

/// Which agents this computer has: the folder each keeps, or its program on
/// PATH. The third row is the person's own endpoint, usable when the editor
/// holds one.
fn detect_agents() -> [bool; 3] {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let dir = |n: &str| {
        home.as_ref()
            .map(|h| h.join(n))
            .is_some_and(|p| p.exists())
    };
    let codex = dir(".codex") || which("codex").is_some();
    let claude = dir(".claude") || which("claude").is_some();
    let custom = concat_agent::Config::load()
        .map(|c| !c.endpoints.is_empty())
        .unwrap_or(false);
    [codex, claude, custom]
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

fn which(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for ext in ["", ".exe", ".cmd"] {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// The folder the sounds ship in: beside the executable, or at the repository
/// root when this is a development build (the assets live above `src/`, not
/// inside it).
fn sound_dir() -> Option<PathBuf> {
    let mut tries: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            tries.push(dir.join("assets/audio/community"));
            tries.push(dir.join("resources/assets/audio/community"));
        }
    }
    tries.push(PathBuf::from("assets/audio/community"));
    // `CARGO_MANIFEST_DIR` is `src/crates/concat`; the sounds sit at the
    // repository root, three levels up.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    tries.push(manifest.join("../../../assets/audio/community"));
    tries.push(manifest.join("../../assets/audio/community"));
    tries.into_iter().find(|p| p.is_dir())
}

/// The sounds this build ships, with absolute paths so a row can be played
/// whatever folder the editor was started from.
fn shipped_sounds() -> Vec<SoundClip> {
    let Some(dir) = sound_dir() else {
        log::warn!("openfilm: no sound folder found beside the executable");
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("ogg") {
                continue;
            }
            let Some(file) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            // The row's `path` must stay the relative one the panel tests:
            // `sound-tab.slint` decides `bundled` - and therefore whether the
            // native player and the drag into a lane are offered - by
            // `clip.path.starts-with("assets/audio/community/kenney-interface-")`.
            // An absolute path fails that test, so the row plays nobody's
            // sound and cannot be dragged. The folder was found by looking
            // beside the executable; the row still spells it relatively.
            let rel = format!("assets/audio/community/{file}");
            let (author, source) = provenance(file);
            out.push(SoundClip {
                path: rel.into(),
                name: pretty_sound_name(file).into(),
                seconds: 0.0,
                license: "CC0-1.0".into(),
                source: source.into(),
                author: author.into(),
            });
        }
    }
    out.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    out
}

/// Who made a bundled sound, by the prefix its file carries. The installer
/// ships two sets, not one.
fn provenance(file: &str) -> (&'static str, &'static str) {
    if file.starts_with("indiedevs-") {
        ("IndieDevs", "https://indiedevs.net/assets/sfx-pack")
    } else {
        ("Kenney", "https://kenney.nl/assets/interface-sounds")
    }
}

/// `kenney-interface-select-006.ogg` -> `Select 006 · Kenney`, the way the
/// catalogue the panel starts with writes it.
fn pretty_sound_name(file: &str) -> String {
    let stem = file.strip_suffix(".ogg").unwrap_or(file);
    let (maker, rest) = if let Some(r) = stem.strip_prefix("kenney-interface-") {
        ("Kenney", r)
    } else if let Some(r) = stem.strip_prefix("indiedevs-") {
        ("IndieDevs", r)
    } else {
        ("", stem)
    };
    let mut parts = rest.rsplitn(2, '-');
    let named = match (parts.next(), parts.next()) {
        (Some(num), Some(word)) if num.chars().all(|c| c.is_ascii_digit()) => {
            format!("{} {}", title_case(word), num)
        }
        _ => stem.to_owned(),
    };
    if maker.is_empty() {
        named
    } else {
        format!("{named} · {maker}")
    }
}

fn title_case(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Answers every callback the panel has.
pub fn bind(app: &App) {
    let weak = app.as_weak();
    let cancel = Arc::new(AtomicBool::new(false));

    // ── the feed ────────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_community_load(move || {
                let weak0 = weak.clone();
                let _ = weak0.upgrade_in_event_loop(|app| {
                    app.global::<crate::ui::OpenFilm>().set_community_state(1);
                });
                let weak = weak.clone();
                std::thread::spawn(move || {
                    let answer = feed(50);
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        let g = app.global::<crate::ui::OpenFilm>();
                        match answer {
                            Ok(films) => {
                                let n = films.len();
                                let rows: Vec<CommunityFilm> =
                                    films.into_iter().map(Film::into_slint).collect();
                                g.set_films(ModelRc::new(VecModel::from(rows)));
                                g.set_community_state(2);
                                g.set_community_failure_reason("".into());
                                log::info!("openfilm: feed {n} films");
                            }
                            Err(why) => {
                                log::warn!("openfilm: the feed: {why}");
                                g.set_community_state(4);
                                g.set_community_failure_reason(why.into());
                            }
                        }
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
                cancel.store(false, Ordering::Relaxed);
                // A download that starts is not a failure: clear whatever the
                // last one said, because the panel draws that slot as a red
                // sentence the moment it is non-empty.
                let weak0 = weak.clone();
                let _ = weak0.upgrade_in_event_loop(|app| {
                    let g = app.global::<crate::ui::OpenFilm>();
                    g.set_community_state(3);
                    g.set_community_download_percent(0);
                    g.set_community_failure_reason("".into());
                });
                let weak = weak.clone();
                let cancel = cancel.clone();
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
                    let answer = fetch_film(&owner, &name, &tick, &cancel);
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        let g = app.global::<crate::ui::OpenFilm>();
                        match answer {
                            Ok(f) if f.kept == f.wanted && f.credit => {
                                g.set_community_state(2);
                                g.set_community_download_percent(100);
                                g.set_community_failure_reason("".into());
                                log::info!("openfilm: saved to {}", f.dir.display());
                            }
                            // Files landed but the folder is not the film:
                            // say which, rather than a green 100 % over a
                            // folder that is short or has no credit line.
                            Ok(f) => {
                                g.set_community_state(4);
                                g.set_community_download_percent(100);
                                g.set_community_failure_reason(
                                    format!(
                                        "{} of {} files landed; credit {}",
                                        f.kept,
                                        f.wanted,
                                        if f.credit { "written" } else { "NOT written" }
                                    )
                                    .into(),
                                );
                            }
                            Err(why) => {
                                let cancelled = why == "cancelled";
                                g.set_community_state(if cancelled { 2 } else { 4 });
                                if cancelled {
                                    g.set_community_failure_reason("".into());
                                } else {
                                    g.set_community_failure_reason(why.into());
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
    {
        app.global::<crate::ui::OpenFilm>()
            .on_community_open(|owner, name| {
                let url = format!("{BASE}/v1/community/films/{owner}/{name}");
                log::info!("openfilm: open {url}");
                if let Err(e) = opener::open(&url) {
                    log::warn!("openfilm: could not open {url}: {e}");
                }
            });
    }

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
                    let found = detect_agents();
                    let names = ["codex", "claude-code", "custom"];
                    let labels = ["Codex", "Claude Code", "Custom"];
                    let rows: Vec<AgentChoice> = (0..3)
                        .map(|i| AgentChoice {
                            id: names[i].into(),
                            name: labels[i].into(),
                            enabled: found[i],
                        })
                        .collect();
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
                            .unwrap_or_else(|| "default".into());
                        g.set_model_name(model.into());
                    }
                    if g.get_reasoning_level().is_empty() {
                        g.set_reasoning_level("low".into());
                    }
                    if g.get_agent_speed().is_empty() {
                        g.set_agent_speed("Off".into());
                    }
                    if g.get_selected_agent_id().is_empty() {
                        let first = if found[0] {
                            "codex"
                        } else if found[1] {
                            "claude-code"
                        } else {
                            "custom"
                        };
                        g.set_selected_agent_id(first.into());
                    }
                });
            });
    }

    // ── choosing one ────────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_agent_picked(move |id| {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    app.global::<crate::ui::OpenFilm>().set_selected_agent_id(id);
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
                        "Choose a reference clip",
                        Some(("Film", &["mp4", "mov", "mkv", "webm"])),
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
                        g.set_reference_state(0);
                        g.set_reference_failure_reason("".into());
                    });
                });
            });
    }

    // ── analysing one ───────────────────────────────────────────────────
    {
        let weak = weak.clone();
        app.global::<crate::ui::OpenFilm>()
            .on_reference_analyze(move |path| {
                log::info!("openfilm: analyse {path}");
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let g = app.global::<crate::ui::OpenFilm>();
                    g.set_reference_state(4);
                    g.set_reference_failure_reason(
                        "analysis needs a model key; no plan was made".into(),
                    );
                });
            });
    }

    // ── the two things a candidate can do ───────────────────────────────
    {
        app.global::<crate::ui::OpenFilm>()
            .on_candidate_preview(|index| {
                log::info!("openfilm: preview candidate {index}");
            });
        app.global::<crate::ui::OpenFilm>()
            .on_candidate_adopt(|index| {
                log::info!("openfilm: adopt candidate {index}");
            });
    }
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
