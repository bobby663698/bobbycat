// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The library's Audio page (#60): the user's own sounds, kept across
//! projects.
//!
//! A sound comes in by the page's Import button, or by being dropped on
//! the window while the page is up; it is copied into the app's own
//! folder (see `concat_host::sounds`) on a worker, and its card shows its
//! name, its length and its envelope. A click plays it through the source
//! preview, as a sound in the bin plays; its plus lays it at the playhead
//! on the first lane with room, and a drag lays it where it is dropped.
//! Either way it is copied into the project's folder and imported into the
//! bin first, so the project owns its own copy and a sound later removed
//! from the library takes nothing with it.
//!
//! A card is named by an id with its shelf in front - `mine-…` - so one
//! payload, `sound:<card>:<name>`, carries any shelf's sound.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use concat_host::sounds::{self, Catalogue, Library, Sound};
use concat_project::Command;
use slint::SharedString;

use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{SoundCardData, VoiceCardData};

/// The prefix of a card id on the Mine shelf.
const MINE: &str = "mine-";
/// The prefix of a card id on the BobbyCat shelf.
const CONCAT: &str = "concat-";

/// The BobbyCat shelf's categories, as the manifest names them; the sidebar
/// shows them in the interface's language, after All.
pub const CATEGORIES: [&str; 5] = ["Whoosh", "Impact", "Riser", "Ambience", "Music"];

/// Where the BobbyCat shelf stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BobbyCatState {
    /// Not asked for: the shelf offers to load it.
    #[default]
    Idle,
    Loading,
    Ready,
    /// The assets repository has no manifest yet.
    Soon,
    /// It could not be reached.
    Offline,
}

/// What to do with a BobbyCat sound once it has arrived.
#[derive(Clone, Debug)]
pub enum Then {
    /// Play it.
    Preview,
    /// Lay it on this lane, or the first with room, at this moment.
    Place(Option<String>, f64),
}

/// Everything that can happen to the Audio page.
#[derive(Clone, Debug)]
pub enum SoundsMsg {
    /// Files picked, or dropped while the page was up.
    Import(Vec<PathBuf>),
    /// The import's worker is done copying and reading.
    Imported(Vec<Result<Sound, String>>),
    /// A card clicked: play it, or pause it when it is the one playing.
    Preview(String),
    /// A card's plus: onto the timeline at the playhead.
    Add(String),
    /// "Remove from library": the copy deleted.
    Remove(String),
    /// Whether a library is showing the page, so a drop of sound files on
    /// the window goes into the library rather than the bin.
    Shown(bool),
    /// "Load BobbyCat sounds", or Refresh: the manifest fetched.
    LoadBobbyCat,
    /// The manifest's worker is done: the list, none yet, or why not.
    BobbyCatLoaded(Result<Option<Catalogue>, String>),
    /// A category of the BobbyCat shelf picked: 0 All, then [`CATEGORIES`].
    BobbyCatCategory(i32),
    /// A BobbyCat sound's download, how far.
    Fetching(String, u64, f32),
    /// A BobbyCat sound's download is done.
    Fetched(String, u64, Result<PathBuf, String>),
}

struct PendingSound {
    token: u64,
    progress: f32,
    then: Then,
    epoch: u64,
    timeline: String,
    revision: u64,
    digest: String,
}

/// The page's state.
#[derive(Default)]
pub struct SoundsPane {
    /// The user's own sounds.
    pub library: Library,
    /// A library is showing the page.
    pub shown: bool,
    /// A sound import running.
    pub importing: bool,
    /// BobbyCat's sounds, once the manifest has been read, and where the
    /// shelf stands.
    pub catalogue: Catalogue,
    pub concat: BobbyCatState,
    /// The category shown: 0 All, then a row of [`CATEGORIES`].
    pub category: usize,
    /// Downloads running, by card: how far, and what to do once in.
    fetching: HashMap<String, PendingSound>,
    /// The labels and search index are stable across playback frames.
    cards: RefCell<(String, Vec<SoundCardData>)>,
    /// Stops the downloads when the window goes.
    cancel: Arc<AtomicBool>,
    /// Where the downloads go: the app's data folder.
    dirs: Option<concat_host::AppDirs>,
    /// Each card's envelope as path commands, by card id: the cards are
    /// published on every frame of playback, and the path is the one
    /// expensive line of one.
    waves: RefCell<HashMap<String, SharedString>>,
}

impl SoundsPane {
    /// The library as it is on this machine's disk.
    pub fn open(dirs: &concat_host::AppDirs) -> SoundsPane {
        // The manifest as last fetched, if it ever was: the shelf is
        // there from the first frame, and no request is made for it.
        let catalogue = sounds::cached_catalogue(dirs);
        SoundsPane {
            library: Library::open(dirs),
            concat: if catalogue.is_some() {
                BobbyCatState::Ready
            } else {
                BobbyCatState::Idle
            },
            catalogue: catalogue.unwrap_or_default(),
            dirs: Some(dirs.clone()),
            ..SoundsPane::default()
        }
    }

    fn begin_refresh(&mut self) -> Option<concat_host::AppDirs> {
        if self.concat == BobbyCatState::Loading {
            return None;
        }
        let dirs = self.dirs.clone()?;
        self.concat = BobbyCatState::Loading;
        Some(dirs)
    }

    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: SoundsMsg, studio: &mut Studio) {
        match msg {
            SoundsMsg::Shown(on) => self.shown = on,
            SoundsMsg::LoadBobbyCat => {
                let Some(dirs) = self.begin_refresh() else {
                    return;
                };
                crate::host::spawn_long(
                    move || sounds::fetch_catalogue(&dirs),
                    |studio, _, _, result| {
                        studio.handle(Msg::Sounds(SoundsMsg::BobbyCatLoaded(result)));
                    },
                );
            }
            SoundsMsg::BobbyCatLoaded(result) => match result {
                Ok(Some(catalogue)) => {
                    self.catalogue = catalogue;
                    self.cards.get_mut().0.clear();
                    self.concat = BobbyCatState::Ready;
                }
                Ok(None) => self.concat = BobbyCatState::Soon,
                Err(error) => {
                    log::warn!(
                        "network: wanted BobbyCat's sound list and could not fetch it: {error}; the Audio page shows what it had, or says it is offline"
                    );
                    // A list already on screen stays: the refresh failed,
                    // not the shelf.
                    if self.catalogue.sounds.is_empty() {
                        self.concat = BobbyCatState::Offline;
                    } else {
                        self.concat = BobbyCatState::Ready;
                        studio.notify(&t("sounds.offline"), true);
                    }
                }
            },
            SoundsMsg::BobbyCatCategory(index) => {
                self.category = (index.max(0) as usize).min(CATEGORIES.len());
                self.cards.get_mut().0.clear();
            }
            SoundsMsg::Fetching(card, token, done) => {
                if let Some(pending) = self.fetching.get_mut(&card).filter(|pending| pending.token == token) {
                    pending.progress = done;
                }
            }
            SoundsMsg::Fetched(card, token, result) => {
                if !self.fetching.get(&card).is_some_and(|pending| pending.token == token) {
                    return;
                }
                let Some(pending) = self.fetching.remove(&card) else {
                    return;
                };
                let listed = self.listed(&card);
                let name = listed.map(|sound| sound.name.clone()).unwrap_or_default();
                if pending.epoch != crate::host::project_epoch()
                    || pending.timeline != studio.timeline().id
                    || !listed.is_some_and(|sound| sound.sha256 == pending.digest)
                    || matches!(&pending.then, Then::Place(..)) && pending.revision != studio.edit_revision()
                    || matches!(&pending.then, Then::Place(Some(track), _) if studio.locked(track)
                        || !studio.timeline().tracks.iter().any(|lane| lane.id == *track))
                {
                    log::info!("discarded sound request for changed project, timeline, or catalogue: {card}");
                    studio.notify(&tf("sounds.downloadFailed", &[&name, &t("codexChat.retry")]), true);
                    return;
                }
                match result {
                    Ok(path) => match pending.then {
                        Then::Preview => studio.preview_file(&card, &name, &path),
                        Then::Place(track_id, start) => {
                            studio.place_sound(&name, &path, track_id, start);
                        }
                    },
                    Err(error) if error == "cancelled" => {}
                    Err(error) => {
                        studio.notify(&tf("sounds.downloadFailed", &[&name, &error]), true);
                    }
                }
            }
            SoundsMsg::Import(paths) => {
                let (taken, refused): (Vec<PathBuf>, Vec<PathBuf>) =
                    paths.into_iter().partition(|path| sounds::is_sound(path));
                if let Some(path) = refused.first() {
                    studio.notify(&tf("sounds.notASound", &[&display_name(path)]), true);
                }
                if taken.is_empty() {
                    return;
                }
                self.importing = true;
                let dir = self.library.dir.clone();
                crate::host::spawn_long(
                    move || {
                        taken
                            .iter()
                            .map(|path| sounds::prepare(&dir, path))
                            .collect::<Vec<_>>()
                    },
                    |studio, _, _, results| {
                        studio.handle(Msg::Sounds(SoundsMsg::Imported(results)));
                    },
                );
            }
            SoundsMsg::Imported(results) => {
                self.importing = false;
                let mut added = 0;
                let mut failure = None;
                // Oldest first, so the last picked ends up at the top
                // with the rest of them under it in the order picked.
                for result in results.into_iter().rev() {
                    match result.and_then(|sound| self.library.add(sound)) {
                        Ok(()) => added += 1,
                        Err(error) => failure = Some(error),
                    }
                }
                if let Some(error) = failure {
                    studio.notify(&error, true);
                } else if added == 1 {
                    studio.notify(&t("sounds.addedOne"), false);
                } else if added > 1 {
                    studio.notify(&tf("sounds.addedMany", &[&added]), false);
                }
            }
            SoundsMsg::Preview(card) => {
                if let Some((name, path)) = self.file_of(&card) {
                    studio.preview_file(&card, &name, &path);
                } else {
                    self.fetch(&card, Then::Preview, studio.timeline().id.clone(), studio.edit_revision());
                }
            }
            SoundsMsg::Add(card) => {
                let start = f64::from(studio.playhead.max(0.0));
                if let Some((name, path)) = self.file_of(&card) {
                    studio.place_sound(&name, &path, None, start);
                } else {
                    self.fetch(&card, Then::Place(None, start), studio.timeline().id.clone(), studio.edit_revision());
                }
            }
            SoundsMsg::Remove(card) => {
                let Some(id) = card.strip_prefix(MINE) else {
                    return;
                };
                // Not playing what is about to be deleted.
                if studio
                    .source
                    .as_ref()
                    .is_some_and(|source| source.card == card)
                {
                    studio.close_source();
                }
                let name = self
                    .library
                    .get(id)
                    .map(|sound| sound.name.clone())
                    .unwrap_or_default();
                match self.library.remove(id) {
                    Ok(()) => {
                        self.waves.borrow_mut().remove(&card);
                        studio.notify(&tf("sounds.removed", &[&name]), false);
                    }
                    Err(error) => studio.notify(&error, true),
                }
            }
        }
    }

    /// User-imported audio is ready immediately. Catalogue sounds always
    /// go through the worker to verify their cached or downloaded bytes.
    pub fn file_of(&self, card: &str) -> Option<(String, PathBuf)> {
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), self.library.path_of(sound)))
    }

    /// A card as a payload names it, for a drop: its name and its length.
    pub fn summary(&self, card: &str) -> Option<(String, f64)> {
        if let Some(sound) = self.listed(card) {
            return Some((sound.name.clone(), sound.duration));
        }
        let id = card.strip_prefix(MINE)?;
        let sound = self.library.get(id)?;
        Some((sound.name.clone(), sound.duration))
    }

    /// The BobbyCat sound a card names.
    fn listed(&self, card: &str) -> Option<&sounds::Listed> {
        self.catalogue.get(card.strip_prefix(CONCAT)?)
    }

    /// Downloads a BobbyCat sound on a worker, then does `then` with it. A
    /// second ask while it comes only changes what is done with it.
    pub fn fetch(&mut self, card: &str, then: Then, timeline: String, revision: u64) {
        let (Some(sound), Some(dirs)) = (self.listed(card).cloned(), self.dirs.clone()) else {
            return;
        };
        let epoch = crate::host::project_epoch();
        if let Some(held) = self.fetching.get_mut(card) {
            if held.digest == sound.sha256 {
                held.then = then;
                held.epoch = epoch;
                held.timeline = timeline;
                held.revision = revision;
            }
            return;
        }
        static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let token = TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.fetching.insert(card.to_owned(), PendingSound {
            token, progress: 0.0, then, epoch, timeline, revision, digest: sound.sha256.clone(),
        });
        let cancel = Arc::clone(&self.cancel);
        let (key, done) = (card.to_owned(), card.to_owned());
        crate::host::spawn_long(
            move || {
                sounds::fetch_sound(&dirs, &sound, &cancel, &mut |received, total| {
                    if total > 0 {
                        let fraction = (received as f32 / total as f32).clamp(0.0, 1.0);
                        let key = key.clone();
                        crate::host::on_ui(move |studio, _, _| {
                            studio.handle(Msg::Sounds(SoundsMsg::Fetching(key, token, fraction)));
                        });
                    }
                })
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Sounds(SoundsMsg::Fetched(done, token, result)));
            },
        );
    }

    /// Join display metadata to the native catalogue. Only native IDs reach
    /// the preview, drag and insert handlers, including before the first play.
    fn sound_cards(&self, language: &str) -> Vec<SoundCardData> {
        let original = Catalogue::parse(include_bytes!("../../../../../assets/audio/manifest.json"))
            .expect("built-in sound catalogue");
        let mut bundled: HashMap<_, _> = original.sounds.into_iter()
            .map(|sound| {
                let (name, group) = match sound.id.as_str() {
                    "whoosh-air-short" => ("短促风声", "嗖声"),
                    "whoosh-deep-slow" => ("低沉掠过", "嗖声"),
                    "impact-low-thud" => ("低沉闷响", "撞击"),
                    "impact-metal-tick" => ("金属轻敲", "撞击"),
                    "riser-short-tension" => ("短促上升音", "上升音"),
                    "sub-drop-down" => ("低频下坠", "下降音"),
                    "click-ui-soft" => ("轻柔点击", "界面点击"),
                    "pop-bubble" => ("气泡破裂", "界面反馈"),
                    "ambience-room-tone" => ("室内底噪", "环境音"),
                    "music-pulse-loop" => ("脉冲循环", "背景音乐"),
                    _ => (sound.name.as_str(), sound.category.as_str()),
                };
                (sound.id, (name.to_owned(), group.to_owned()))
            })
            .collect();
        for clip in crate::openfilm::initial_sounds() {
            if let Some(id) = Path::new(clip.path.as_str()).file_stem().and_then(|s| s.to_str()) {
                bundled.insert(id.to_owned(), (clip.name.to_string(), clip.category.to_string()));
            }
        }

        let category = self.category.checked_sub(1).and_then(|row| CATEGORIES.get(row));
        let mut cards: Vec<_> = self.catalogue.sounds.iter()
            .filter(|sound| category.is_none_or(|wanted| sound.category.eq_ignore_ascii_case(wanted)))
            .map(|sound| {
                let local = bundled.get(&sound.id);
                let (name, group) = match local {
                    Some(labels) if language == "zh-Hans" => labels.clone(),
                    _ => (sound.name.clone(), category_label(&sound.category)),
                };
                let detail = format!("{group} · {}", sound.license);
                let attribution = format!("{name}\n{} · {}\n{}", sound.author, sound.license, sound.source);
                let keywords = format!(
                    "{name} {detail} {} {} {} {} {} {}",
                    sound.name, sound.category, sound.id, sound.file, sound.author, sound.source,
                );
                SoundCardData {
                    ready: local.is_some(),
                    id: format!("{CONCAT}{}", sound.id).into(),
                    name: name.into(),
                    duration: sound.duration as f32,
                    detail: detail.into(),
                    attribution: attribution.into(),
                    keywords: keywords.to_lowercase().into(),
                    progress: -1.0,
                    ..Default::default()
                }
            })
            .collect();
        cards.sort_by(|a, b| a.detail.as_str().cmp(b.detail.as_str()));
        cards
    }

    /// Publish live fetch progress without rebuilding the search index or
    /// probing the cache for sounds that can already play offline.
    pub fn concat_rows(&self) -> Vec<SoundCardData> {
        let Some(dirs) = self.dirs.as_ref() else {
            return Vec::new();
        };
        let language = crate::i18n::current();
        let mut cards = self.cards.borrow_mut();
        if cards.0 != language {
            *cards = (language.clone(), self.sound_cards(&language));
        }
        let mut rows = cards.1.clone();
        for row in &mut rows {
            let id = row.id.as_str();
            row.progress = self.fetching.get(id).map_or(-1.0, |pending| pending.progress);
            if !row.ready && let Some(sound) = self.listed(id) {
                row.ready = sounds::cached_file(dirs, sound).is_file();
            }
        }
        rows
    }

    /// The Mine shelf's cards.
    pub fn mine(&self) -> Vec<SoundCardData> {
        self.library
            .sounds
            .iter()
            .map(|sound| {
                let card = format!("{MINE}{}", sound.id);
                SoundCardData {
                    wave: self.wave(&card, &sound.bars),
                    id: card.into(),
                    name: sound.name.as_str().into(),
                    duration: sound.duration as f32,
                    detail: SharedString::new(),
                    removable: true,
                    ready: true,
                    progress: -1.0,
                    ..Default::default()
                }
            })
            .collect()
    }

    /// The envelope of a card, drawn once.
    fn wave(&self, card: &str, bars: &[f32]) -> SharedString {
        if bars.is_empty() {
            return SharedString::new();
        }
        self.waves
            .borrow_mut()
            .entry(card.to_owned())
            .or_insert_with(|| crate::format::bars_path(bars, 0.7).into())
            .clone()
    }
}

#[test]
fn refreshing_a_ready_shelf_keeps_its_rows_and_starts_only_once() {
    let temp = tempfile::tempdir().unwrap();
    let mut pane = SoundsPane::open(&concat_host::AppDirs::under(temp.path()));
    let before = pane.catalogue.clone();
    assert_eq!(pane.concat, BobbyCatState::Ready);
    assert!(pane.begin_refresh().is_some());
    assert_eq!(pane.concat, BobbyCatState::Loading);
    assert!(pane.begin_refresh().is_none());
    assert_eq!(pane.catalogue, before);
}

#[test]
fn bundled_sounds_have_one_searchable_native_card_each() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = concat_host::AppDirs::under(temp.path());
    let pane = SoundsPane::open(&dirs);
    let rows = pane.sound_cards("zh-Hans");
    assert_eq!(rows.len(), 392);
    let mut ids = std::collections::HashSet::new();
    for row in &rows {
        assert!(ids.insert(row.id.as_str()));
        let sound = pane.listed(row.id.as_str()).expect("preview and add need a native ID");
        assert!(row.ready);
        assert!(row.keywords.as_str().contains(sound.file.to_lowercase().as_str()));
        assert!(row.attribution.as_str().contains(sound.author.as_str()));
        assert!(row.attribution.as_str().contains(sound.license.as_str()));
        assert!(row.attribution.as_str().contains(sound.source.as_str()));
    }
    for (term, count) in [
        ("kenney", 345), ("indiedevs", 10), ("artisticdude", 27), ("cc0-1.0", 392),
        ("whoosh-air-short", 1), ("kenney-interface-back-001", 1), ("不存在的音效", 0),
    ] {
        assert_eq!(rows.iter().filter(|row| row.keywords.as_str().contains(term)).count(), count);
    }
    assert!(rows.iter().any(|row| row.keywords.as_str().contains("界面点击")));
}

#[test]
fn chinese_sound_cards_keep_distinct_variants_and_original_names_searchable() {
    let temp = tempfile::tempdir().unwrap();
    let pane = SoundsPane::open(&concat_host::AppDirs::under(temp.path()));
    let rows = pane.sound_cards("zh-Hans");
    assert_eq!(rows.len(), 392);
    let mut titles = std::collections::HashSet::new();
    for row in &rows {
        let sound = pane.listed(row.id.as_str()).unwrap();
        let title = row.name.as_str().split(" · ").next().unwrap();
        assert!(title.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{title}");
        assert!(!title.chars().any(|c| c.is_ascii_alphabetic()), "{title}");
        assert!(titles.insert(title), "ambiguous title: {title}");
        let stem = sound.id.trim_end_matches(|c: char| c.is_ascii_digit());
        assert!(title.ends_with(&sound.id[stem.len()..]), "{}", sound.id);
        assert!(row.keywords.as_str().contains(sound.name.to_lowercase().as_str()));
    }
    for row in pane.sound_cards("en") {
        assert_eq!(row.name.as_str(), pane.listed(row.id.as_str()).unwrap().name.as_str());
    }
}

/// A category as the interface says it: one of the five in its language,
/// or the manifest's own word.
pub fn category_label(category: &str) -> String {
    match category.to_ascii_lowercase().as_str() {
        "whoosh" => t("sounds.catWhoosh"),
        "impact" => t("sounds.catImpact"),
        "riser" => t("sounds.catRiser"),
        "ambience" => t("sounds.catAmbience"),
        "music" => t("sounds.catMusic"),
        "jingle" if crate::i18n::current() == "zh-Hans" => "音乐提示".into(),
        _ => category.to_owned(),
    }
}

/// A file's name, for a notice.
fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

impl Studio {
    /// The Voices shelf: the user's saved clones, the speakers of the voice
    /// models on disk, and the styles; and whether any model is on disk.
    pub fn voice_cards(
        &self,
    ) -> (
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        Vec<VoiceCardData>,
        bool,
    ) {
        use crate::panes::speech::{STYLES, letter_avatar, voice_names};
        let saved = self
            .speech
            .saved
            .iter()
            .map(|voice| VoiceCardData {
                id: format!("saved-{}", voice.id).into(),
                name: voice.name.as_str().into(),
                // The line the user wrote about it, or what it is.
                detail: voice
                    .description
                    .clone()
                    .unwrap_or_else(|| t("speech.savedVoice"))
                    .into(),
                avatar: self.speech.saved_avatar(voice),
                removable: true,
            })
            .collect();
        let models = crate::panes::settings::installed(&self.settings.voices);
        let families: Vec<_> = models
            .iter()
            .map(|model| concat_speech::tts::family_of(&model.id))
            .collect();
        let builtin = self
            .speech
            .speakers
            .iter()
            .filter(|speaker| {
                families.contains(&speaker.family) && !concat_speech::tts::is_clone(speaker.id)
            })
            .map(|speaker| {
                let (name, detail) = voice_names(&speaker.name);
                VoiceCardData {
                    id: format!("builtin-{}", speaker.id).into(),
                    avatar: letter_avatar(&name),
                    name: name.into(),
                    detail: detail.into(),
                    removable: false,
                }
            })
            .collect();
        let catalogue = concat_effects::Catalogue::builtin();
        let styles = STYLES
            .iter()
            .enumerate()
            .map(|(row, style)| {
                let name = (style.name)();
                let effects: Vec<String> = style
                    .effects
                    .iter()
                    .filter_map(|id| catalogue.get(id))
                    .map(|package| crate::i18n::package_name(package).to_owned())
                    .collect();
                VoiceCardData {
                    id: format!("style-{row}").into(),
                    avatar: letter_avatar(&name),
                    name: name.into(),
                    detail: effects.join(" + ").into(),
                    removable: false,
                }
            })
            .collect();
        (saved, builtin, styles, !models.is_empty())
    }

    /// A card on the Voices shelf clicked: Text to speech on it.
    pub fn open_voice(&mut self, card: &str) {
        use crate::panes::speech::{SpeechMsg, VoiceChoice};
        let choice = if let Some(id) = card.strip_prefix("saved-") {
            VoiceChoice::Saved(id.to_owned())
        } else if let Some(id) = card.strip_prefix("builtin-").and_then(|id| id.parse().ok()) {
            VoiceChoice::Builtin(id)
        } else if let Some(row) = card.strip_prefix("style-").and_then(|row| row.parse().ok()) {
            VoiceChoice::Style(row)
        } else {
            return;
        };
        self.handle(Msg::Speech(SpeechMsg::OpenWith(choice)));
    }

    /// A saved voice's bin on the Voices shelf.
    pub fn forget_voice(&mut self, card: &str) {
        if let Some(id) = card.strip_prefix("saved-") {
            self.handle(Msg::Speech(crate::panes::speech::SpeechMsg::ForgetVoice(
                id.to_owned(),
            )));
        }
    }

    /// What a `sound:` payload's card is, for the drop's plan: its name
    /// and length.
    pub fn sound_summary(&self, card: &str) -> Option<(String, f64)> {
        self.sounds.summary(card)
    }

    /// A card dropped on a lane, or added at the playhead: see
    /// [`Studio::place_sound`].
    pub fn place_card(&mut self, card: &str, track_id: Option<String>, start: f64) {
        if let Some((name, path)) = self.sounds.file_of(card) {
            self.place_sound(&name, &path, track_id, start);
        } else {
            // One of BobbyCat's not downloaded yet: it lands where it was
            // dropped once it is in.
            let timeline = self.timeline().id.clone();
            let revision = self.edit_revision();
            self.sounds.fetch(card, Then::Place(track_id, start), timeline, revision);
        }
    }

    /// Lays a library sound on the timeline: copied into the project's
    /// folder and imported into the bin first - once; a second use finds
    /// the copy already there - then cut onto `track_id` at `start`, or at
    /// `start` on the first lane with room. Selects what it made.
    pub fn place_sound(&mut self, name: &str, path: &Path, track_id: Option<String>, start: f64) {
        let media_id = match self.adopt_sound(name, path) {
            Ok(id) => id,
            Err(error) => {
                self.notify(&error, true);
                return;
            }
        };
        // Onto the timeline: the monitor and the speakers go back to it.
        self.close_source();
        let created = match track_id {
            Some(track_id) => self.apply(Command::AddClip {
                media_id,
                track_id,
                start,
                ripple: true,
            }),
            None => self.apply(Command::AddClipAtFirstFree { media_id, start }),
        };
        if let Some(id) = created {
            self.selection = vec![id];
        }
    }

    /// The bin's id for a library sound in this project: its copy in the
    /// project's `audio` folder, made and imported when it is not there
    /// yet. Only reuse a copy whose contents match this sound.
    fn adopt_sound(&mut self, name: &str, path: &Path) -> Result<String, String> {
        let project = self
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()))
            .ok_or_else(|| t("sounds.openProjectFirst"))?;
        let folder = project.join("audio");
        let target = project_sound_copy(&folder, path, name, |candidate| {
            self.project()
                .media
                .iter()
                .any(|item| Path::new(&item.path) == candidate)
        })
        .map_err(|error| tf("sounds.couldNotCopy", &[&name, &error]))?;
        let target_text = target.to_string_lossy().into_owned();
        if let Some(item) = self
            .project()
            .media
            .iter()
            .find(|item| item.path == target_text)
        {
            return Ok(item.id.clone());
        }
        let summary = concat_host::media::probe(&target_text)?;
        let mut item = summary.to_new_media();
        item.name = format!("{name}{}", sound_extension(path));
        let created = self.apply(Command::AddMedia { item });
        created
            .or_else(|| {
                self.project()
                    .media
                    .iter()
                    .find(|item| item.path == target_text)
                    .map(|item| item.id.clone())
            })
            .ok_or_else(|| tf("sounds.couldNotCopy", &[&name, &"?"]))
    }
}

fn sound_extension(path: &Path) -> String {
    path.extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default()
}

/// A missing media file still owns its path: filling it with a different
/// sound would also change every old clip that refers to it.
fn project_sound_copy(
    folder: &Path,
    path: &Path,
    name: &str,
    referenced: impl Fn(&Path) -> bool,
) -> std::io::Result<PathBuf> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned());
    let extension = sound_extension(path);
    let mut target = folder.join(format!("{stem}{extension}"));
    let mut n = 2;
    loop {
        if target.is_file() && same_sound(path, &target)? {
            return Ok(target);
        }
        if !target.exists() && !referenced(&target) {
            std::fs::create_dir_all(folder)?;
            let mut copy = tempfile::NamedTempFile::new_in(folder)?;
            std::io::copy(&mut std::fs::File::open(path)?, &mut copy)?;
            copy.persist_noclobber(&target).map_err(|error| error.error)?;
            return Ok(target);
        }
        target = folder.join(format!("{stem} {n}{extension}"));
        n += 1;
    }
}

fn same_sound(source: &Path, target: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut a = std::fs::File::open(source)?;
    let mut b = std::fs::File::open(target)?;
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = ([0; 16_384], [0; 16_384]);
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(b.read(&mut right)? == 0);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

#[test]
fn same_size_sound_collision_preserves_old_audio_and_reuses_the_right_copy() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("audio");
    fs::create_dir(&folder).unwrap();
    let source = temp.path().join("tone.wav");
    let original = folder.join("tone.wav");
    let old = vec![0_u8; 96_044];
    let mut new = old.clone();
    *new.last_mut().unwrap() = 1;
    fs::write(&original, &old).unwrap();
    fs::write(&source, &new).unwrap();

    let copy = project_sound_copy(&folder, &source, "tone", |p| p == original.as_path()).unwrap();
    assert_eq!(copy, folder.join("tone 2.wav"));
    assert_eq!(fs::read(&original).unwrap(), old);
    assert_eq!(fs::read(&copy).unwrap(), new);
    let again = project_sound_copy(&folder, &source, "tone", |p| {
        p == original.as_path() || p == copy.as_path()
    })
    .unwrap();
    assert_eq!(again, copy);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
}

#[test]
fn sound_copy_skips_a_missing_file_still_referenced_by_the_project() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("tone.wav");
    let folder = temp.path().join("audio");
    let missing = folder.join("tone.wav");
    std::fs::write(&source, b"new").unwrap();
    let copy = project_sound_copy(&folder, &source, "tone", |p| p == missing.as_path()).unwrap();
    assert_eq!(copy, folder.join("tone 2.wav"));
    assert!(!missing.exists());
}
