// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The interface's words in other languages.
//!
//! A locale is one JSON file of keys to words - `"export.tenBitColour":
//! "10-Bit-Farbe"` - and a `_` entry naming the language in its own words.
//! A key is dotted lowerCamelCase: the area of the interface the string
//! belongs to (`common` for one used all over), then a name for it. Every
//! string a person reads passes through [`t`] here or `I18n.t` in the
//! `.slint` tree by its key. `en.json` holds the English for every key and
//! sits under whatever language is chosen, so a string with no translation
//! yet reads in English rather than as a key, and adding a language is
//! adding a file.
//!
//! Only packaged labels are localized. The manifest, identifiers, user
//! presets and project text keep their original values.
//!
//! Two places hold locales. The ones the app ships live in `locales/` next
//! to this crate's `src/` and are compiled in. Anyone can add or correct a
//! language without a build by dropping `<code>.json` into the `locales`
//! folder of the app's config directory; a file there with a shipped
//! locale's code lays its entries over the shipped ones, so a correction
//! is a file of the lines that change.
//!
//! One lookup is a hash-map read behind a read lock, and the active
//! catalogue is swapped whole, so changing language is one write and every
//! string reads it on its next evaluation. A file from before keys, keyed
//! by the English itself, still loads: each English line is read as the
//! key `en.json` gives it.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::{Arc, OnceLock, RwLock};

use concat_host::AppDirs;

#[path = "catalog_zh.rs"]
mod catalog_zh;

pub(crate) fn catalog_label(text: &str) -> &str {
    if current() == "zh-Hans" {
        catalog_zh::label(text)
    } else {
        text
    }
}

// Installed effects may reuse a built-in's English name or knob labels.
pub(crate) fn package_label<'a>(package: &concat_effects::Package, text: &'a str) -> &'a str {
    if package.folder.is_none() { catalog_label(text) } else { text }
}

pub(crate) fn package_name(package: &concat_effects::Package) -> &str {
    package_label(package, &package.manifest.effect.name)
}

pub(crate) fn catalog_description(package: &concat_effects::Package) -> &str {
    let meta = &package.manifest.effect;
    if package.folder.is_none() && current() == "zh-Hans" {
        catalog_zh::description(&meta.name, &meta.description)
    } else {
        &meta.description
    }
}

/// A language the interface can be in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    /// The locale's code, and the name of its file: "de", "pt-BR", ...
    pub code: String,
    /// The language's name for itself, as Settings lists it: whoever is
    /// stranded in a language they cannot read must still recognise their
    /// own.
    pub name: String,
}

/// The code the interface starts in, and the language of the keys.
pub const ENGLISH: &str = "en";

/// The locales the app ships, as `(code, file)`. `en.json` is the
/// inventory - every key, with its English - which is what a translator
/// starts a new file from, and what every language falls back to.
pub(crate) const BUILT_IN: [(&str, &str); 26] = [
    ("en", include_str!("../locales/en.json")),
    ("ar", include_str!("../locales/ar.json")),
    ("az", include_str!("../locales/az.json")),
    ("bn", include_str!("../locales/bn.json")),
    ("de", include_str!("../locales/de.json")),
    ("es", include_str!("../locales/es.json")),
    ("fa", include_str!("../locales/fa.json")),
    ("fr", include_str!("../locales/fr.json")),
    ("he", include_str!("../locales/he.json")),
    ("hi", include_str!("../locales/hi.json")),
    ("hr", include_str!("../locales/hr.json")),
    ("id", include_str!("../locales/id.json")),
    ("it", include_str!("../locales/it.json")),
    ("ja", include_str!("../locales/ja.json")),
    ("ko", include_str!("../locales/ko.json")),
    ("nl", include_str!("../locales/nl.json")),
    ("pl", include_str!("../locales/pl.json")),
    ("pt-BR", include_str!("../locales/pt-BR.json")),
    ("ru", include_str!("../locales/ru.json")),
    ("th", include_str!("../locales/th.json")),
    ("tr", include_str!("../locales/tr.json")),
    ("uk", include_str!("../locales/uk.json")),
    ("ur", include_str!("../locales/ur.json")),
    ("vi", include_str!("../locales/vi.json")),
    ("zh-Hans", include_str!("../locales/zh-Hans.json")),
    ("zh-TW", include_str!("../locales/zh-TW.json")),
];

/// One language's strings.
struct Catalog {
    code: String,
    strings: HashMap<String, String>,
}

fn active() -> &'static RwLock<Option<Arc<Catalog>>> {
    static ACTIVE: OnceLock<RwLock<Option<Arc<Catalog>>>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(None))
}

/// The English for every key, read once: what a key no locale translates
/// reads as, and - turned round - how a file keyed by the English is read.
struct English {
    by_key: HashMap<String, String>,
    by_text: HashMap<String, Vec<String>>,
}

fn english() -> &'static English {
    static ENGLISH_STRINGS: OnceLock<English> = OnceLock::new();
    ENGLISH_STRINGS.get_or_init(|| {
        let by_key = parse(BUILT_IN[0].1)
            .map(|(_, strings)| strings)
            .unwrap_or_default();
        let mut by_text: HashMap<String, Vec<String>> = HashMap::new();
        for (key, text) in &by_key {
            by_text.entry(text.clone()).or_default().push(key.clone());
        }
        English { by_key, by_text }
    })
}

// Older user files and builds of the settings panel use the numeric keys.
const VOICE_PRESET_ALIASES: [(&str, &str); 3] = [
    ("voicePreset.0", "voicePreset.lightCleanup"),
    ("voicePreset.1", "voicePreset.indoorNarration"),
    ("voicePreset.2", "voicePreset.interview"),
];

/// Apply a legacy English label to every key that shares it. Explicit
/// keys take precedence regardless of the input map's iteration order.
fn keyed(mut strings: HashMap<String, String>) -> HashMap<String, String> {
    let english = english();
    for (old, new) in VOICE_PRESET_ALIASES {
        if let Some(value) = strings.remove(old) {
            strings.entry(new.to_owned()).or_insert(value);
        }
    }
    let mut out = HashMap::new();
    for (key, value) in strings {
        if !english.by_key.contains_key(&key)
            && let Some(keys) = english.by_text.get(&key)
        {
            for real in keys {
                out.entry(real.clone()).or_insert_with(|| value.clone());
            }
        } else {
            out.insert(key, value);
        }
    }
    out
}

/// Where a machine's own locales live.
pub fn user_dir(dirs: &AppDirs) -> std::path::PathBuf {
    dirs.config.join("locales")
}

/// Every language on offer: English, then the shipped locales, then any
/// the machine adds, each once, by code. A machine's file for a shipped
/// code renames it if its `_` entry says so.
pub fn languages(dirs: &AppDirs) -> Vec<Language> {
    let mut out: Vec<Language> = vec![Language {
        code: ENGLISH.to_owned(),
        name: "English".to_owned(),
    }];
    for (code, text) in BUILT_IN {
        if code == ENGLISH {
            continue;
        }
        if let Some((name, _)) = parse(text) {
            out.push(Language {
                code: code.to_owned(),
                name,
            });
        }
    }
    let mut added: Vec<Language> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(user_dir(dirs)) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(code) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|code| !code.is_empty())
            else {
                continue;
            };
            let Some((name, _)) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| parse(&text))
            else {
                continue;
            };
            match out.iter_mut().find(|held| held.code == code) {
                Some(held) => {
                    if !name.is_empty() {
                        held.name = name;
                    }
                }
                None => added.push(Language {
                    code: code.to_owned(),
                    name: if name.is_empty() {
                        code.to_owned()
                    } else {
                        name
                    },
                }),
            }
        }
    }
    added.sort_by(|a, b| a.code.cmp(&b.code));
    out.extend(added);
    out
}

/// Makes `code` the interface's language: the shipped locale of that code,
/// with the machine's own file of the same code laid over it. English, or
/// a code nothing answers to, is `en.json`.
pub fn select(code: &str, dirs: &AppDirs) {
    let mut strings: HashMap<String, String> = HashMap::new();
    if code != ENGLISH
        && let Some((_, built_in)) = BUILT_IN
            .iter()
            .find(|(held, _)| *held == code)
            .and_then(|(_, text)| parse(text))
    {
        strings = built_in;
    }
    if let Some((_, own)) = std::fs::read_to_string(user_dir(dirs).join(format!("{code}.json")))
        .ok()
        .and_then(|text| parse(&text))
    {
        strings.extend(keyed(own));
    }
    let catalog = (!strings.is_empty() || code != ENGLISH).then(|| {
        Arc::new(Catalog {
            code: code.to_owned(),
            strings,
        })
    });
    if let Ok(mut slot) = active().write() {
        *slot = catalog;
    }
}

/// The code of the language the interface is in.
pub fn current() -> String {
    active()
        .read()
        .ok()
        .and_then(|slot| slot.as_ref().map(|catalog| catalog.code.clone()))
        .unwrap_or_else(|| ENGLISH.to_owned())
}

/// `key` in the interface's language: its translation, else its English,
/// else - a key nothing lists - the key itself.
pub fn t(key: &str) -> String {
    let key = VOICE_PRESET_ALIASES
        .iter()
        .find_map(|&(old, new)| (old == key).then_some(new))
        .unwrap_or(key);
    translated(key)
        .or_else(|| english().by_key.get(key).cloned())
        .unwrap_or_else(|| key.to_owned())
}

/// User-facing edit errors are localized at the window boundary, leaving
/// the engine's protocol strings untouched.
pub(crate) fn command_error(error: &concat_project::CommandError) -> String {
    use concat_project::CommandError::*;
    match error {
        PauseWouldRemoveSubtitle => t("pauses.wouldRemoveSubtitle"),
        PauseWouldTrimKeyframedSubtitle => t("pauses.wouldTrimKeyframedSubtitle"),
        _ if current() != "zh-Hans" => error.to_string(),
        InvalidSubtitlePair => "请选择位于不同轨道且尚未配对的两个字幕片段。".into(),
        InvalidPauseSpans | InvalidCaptionRemoval => t("captions.cutUnavailable"),
        InvalidMulticam => "请选择两段时间重叠的机位片段与主音轨，并核对机位的时间范围。".into(),
        SlotGone => "模板占位已不存在。".into(),
        NotASlot => "所选素材不是模板占位。".into(),
        MediaGone => "所选素材已不在素材库中。".into(),
        TrackGone => "所选轨道已不存在。".into(),
        NoTracks => "时间线没有可用轨道。".into(),
        CannotMerge { reason } => match reason.as_str() {
            "Select two or more clips to merge." | "Select two or more distinct video clips to merge." => "请选择至少两个片段。",
            "Merged clips must be on the same track." | "Select video clips on the same track to merge." => "要合并的片段必须在同一轨道。",
            "Merged clips must come from the same file." => "要合并的片段必须来自同一个文件。",
            "Merged clips must play at the same speed." => "要合并的片段必须使用相同速度。",
            "Merged clips must be the same kind." => "要合并的片段必须是同种类型。",
            "A clip with a speed curve cannot be merged." => "含有变速曲线的片段无法合并。",
            "Merged clips must play the same audio track." => "要合并的片段必须播放同一音轨。",
            "Merged clips must use the same CLAP audio treatment." => "要合并的片段必须使用相同的 CLAP 音频处理。",
            "Merged clips must touch, with no gap or overlap." => "片段必须紧密相连，不能有间隙或重叠。",
            "These pieces are no longer in their original order." => "片段已偏离原素材顺序。",
            "A selected clip no longer exists." => "所选片段已不存在。",
            "Overlapping clips cannot be merged." => "重叠片段无法合并。",
            "Reattach detached audio before merging its video clips." => "请先恢复分离的音频，再合并视频片段。",
            "Select every clip inside the span to merge." => "请选择合并范围内的全部片段。",
            "Clips above other visible content cannot be merged into an opaque video." => "所选片段下方还有可见内容，无法合并为不透明视频。",
            "Include both sides of a transition in the merge." => "请同时选择转场两侧的片段。",
            _ => "无法合并所选片段，请检查素材、轨道及时间范围。详细原因见日志。",
        }.into(),
        TrackNotRemovable { id, .. } => format!("不能删除固定轨道 {id}。"),
        LastTrack => "时间线至少需要一条轨道。".into(),
        LastTimeline => "工程至少需要一条时间线。".into(),
        NotANumber => "编辑参数包含无效数值，请检查输入。".into(),
    }
}

/// The active language's line for `key`, if it has one.
fn translated(key: &str) -> Option<String> {
    active()
        .read()
        .ok()
        .and_then(|slot| slot.as_ref()?.strings.get(key).cloned())
}

/// [`t`], with `{0}`, `{1}`, ... replaced by `args` in order.
pub fn tf(key: &str, args: &[&dyn Display]) -> String {
    fill(&t(key), args)
}

/// `{0}`, `{1}`, ... in `text` replaced by `args`.
fn fill(text: &str, args: &[&dyn Display]) -> String {
    let mut out = text.to_owned();
    for (index, arg) in args.iter().enumerate() {
        out = out.replace(&format!("{{{index}}}"), &arg.to_string());
    }
    out
}

/// A locale file's name for its language and its strings. `None` for a
/// file that is not a JSON object.
fn parse(text: &str) -> Option<(String, HashMap<String, String>)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let name = object
        .get("_")
        .and_then(|meta| meta.get("name"))
        .and_then(|name| name.as_str())
        .unwrap_or_default()
        .to_owned();
    let strings = object
        .iter()
        .filter(|(key, _)| key.as_str() != "_")
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect();
    Some((name, strings))
}

/// One test at a time may choose the language, since it is the process's;
/// and a test that reads English must hold this too, or it reads whatever
/// another thread chose (audit 2026-09-28, the two locale-flaky tests).
#[cfg(test)]
pub(crate) fn language_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language() -> std::sync::MutexGuard<'static, ()> {
        language_lock()
    }

    /// The inventory: every key the app can ask for, as `en.json` lists
    /// them with their English. `scripts/locales.py` keeps it in step with
    /// the source.
    fn inventory() -> HashMap<String, String> {
        parse(BUILT_IN[0].1).expect("en.json parses").1
    }

    #[test]
    fn external_effects_keep_their_own_words_even_when_names_match() {
        let _language = language();
        let dir = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(dir.path());
        let bundled = concat_effects::Catalogue::builtin().get("concat.adjust").unwrap();
        let mut external = bundled.clone();
        external.folder = Some(dir.path().to_owned());
        external.manifest.effect.description = "Artist's notes".into();
        select("zh-Hans", &dirs);
        let names = (package_name(bundled), package_name(&external));
        let description = catalog_description(&external);
        let labels = (package_label(bundled, "Angle"), package_label(&external, "Angle"));
        select(ENGLISH, &dirs);
        assert_eq!(names, ("调整", "Adjust"));
        assert_eq!(description, "Artist's notes");
        assert_eq!(labels, ("角度", "Angle"));
    }

    #[test]
    fn every_shipped_locale_parses_names_itself_and_keys_off_the_inventory() {
        let inventory = inventory();
        assert!(inventory.len() > 100, "the inventory is missing");
        for (code, text) in BUILT_IN {
            let (name, strings) = parse(text).unwrap_or_else(|| panic!("{code}.json parses"));
            assert!(!name.is_empty(), "{code}.json names its language");
            for key in strings.keys() {
                assert!(
                    inventory.contains_key(key),
                    "{code}.json translates {key:?}, which nothing asks for"
                );
            }
            if code != ENGLISH {
                // A shipped translation covers the inventory: a missing
                // line would read in English in the middle of a page.
                let missing: Vec<&String> = inventory
                    .keys()
                    .filter(|key| !strings.contains_key(*key))
                    .collect();
                assert!(missing.is_empty(), "{code}.json lacks {missing:?}");
            }
        }
    }

    /// Every file in `locales/` is compiled in, and nothing else is: a
    /// language dropped into the folder and never listed here would be
    /// one the README promises and Settings does not offer. English
    /// first, as the inventory, then the rest by code.
    #[test]
    fn every_locale_file_ships_and_each_once() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
        let mut files: Vec<String> = std::fs::read_dir(&folder)
            .expect("the locales folder")
            .flatten()
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()?
                    .strip_suffix(".json")
                    .map(str::to_owned)
            })
            .collect();
        files.sort();
        let mut shipped: Vec<String> = BUILT_IN.iter().map(|(code, _)| code.to_string()).collect();
        assert_eq!(shipped[0], ENGLISH);
        let rest = shipped[1..].to_vec();
        let mut sorted = rest.clone();
        sorted.sort();
        assert_eq!(
            rest, sorted,
            "BUILT_IN lists the locales by code after English"
        );
        shipped.sort();
        assert_eq!(shipped, files);
    }

    #[test]
    fn both_chinese_standards_ship_under_their_own_names() {
        let names: HashMap<&str, String> = BUILT_IN
            .iter()
            .map(|(code, text)| (*code, parse(text).expect("parses").0))
            .collect();
        assert_eq!(names["zh-Hans"], "简体中文");
        assert_eq!(names["zh-TW"], "繁體中文");
        // The two files are different translations, not one in two scripts
        // with a handful of lines swapped: the Taiwan file speaks of
        // 檔案 and 影片, the mainland file of 文件 and 视频.
        let hans = parse(BUILT_IN.iter().find(|(c, _)| *c == "zh-Hans").unwrap().1)
            .unwrap()
            .1;
        let tw = parse(BUILT_IN.iter().find(|(c, _)| *c == "zh-TW").unwrap().1)
            .unwrap()
            .1;
        assert_eq!(hans["common.export"], "导出");
        assert_eq!(tw["common.export"], "匯出");
        assert_eq!(hans["common.settings"], "设置");
        assert_eq!(tw["common.settings"], "設定");
    }

    /// Every key is dotted lowerCamelCase: an area, then a name for the
    /// string in it.
    #[test]
    fn every_key_is_dotted_lower_camel_case() {
        for key in inventory().keys() {
            let segments: Vec<&str> = key.split('.').collect();
            let fine = segments.len() >= 2
                && segments.iter().all(|segment| {
                    segment.starts_with(|c: char| c.is_ascii_lowercase())
                        && segment.chars().all(|c| c.is_ascii_alphanumeric())
                });
            assert!(fine, "{key:?} is not an area and a name in lowerCamelCase");
        }
    }

    /// A machine's own file from before keys, keyed by the English, still
    /// lays its lines over the shipped ones.
    #[test]
    fn a_file_keyed_by_the_english_still_reads() {
        let _language = language();
        let root = std::env::temp_dir().join(format!("concat-i18n-l-{}", std::process::id()));
        let dirs = AppDirs::under(&root);
        std::fs::create_dir_all(user_dir(&dirs)).expect("a locales folder");
        std::fs::write(
            user_dir(&dirs).join("de.json"),
            r#"{ "_": { "name": "Deutsch" }, "Settings": "Optionen", "common.export": "Ausgabe" }"#,
        )
        .expect("writes");
        select("de", &dirs);
        assert_eq!(t("common.settings"), "Optionen");
        assert_eq!(t("sessionRail.openSettings"), "Optionen");
        assert_eq!(t("common.export"), "Ausgabe");
        select(ENGLISH, &dirs);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_keys_override_legacy_labels_and_numeric_presets() {
        let (_, input) = parse(
            r#"{
                "Settings": "Optionen",
                "common.settings": "Einstellungen",
                "voicePreset.0": "Leicht",
                "Indoor narration": "Innen",
                "voicePreset.1": "Innenaufnahme",
                "voicePreset.2": "Alt",
                "voicePreset.interview": "Gespräch",
                "custom.note": "Hinweis"
            }"#,
        )
        .unwrap();
        let translated = keyed(input);
        assert_eq!(translated["common.settings"], "Einstellungen");
        assert_eq!(translated["sessionRail.openSettings"], "Optionen");
        assert_eq!(translated["voicePreset.lightCleanup"], "Leicht");
        assert_eq!(translated["voicePreset.indoorNarration"], "Innenaufnahme");
        assert_eq!(translated["voicePreset.interview"], "Gespräch");
        assert_eq!(translated["custom.note"], "Hinweis");
    }

    #[test]
    fn old_preset_references_resolve_in_the_active_language() {
        let _language = language();
        for (old, new) in VOICE_PRESET_ALIASES {
            assert!(english().by_key.contains_key(new));
            assert_eq!(t(old), t(new));
        }
    }

    #[test]
    fn placeholders_fill_in_order() {
        assert_eq!(fill("{1} of {0}", &[&3, &"a"]), "a of 3");
        assert_eq!(fill("plain", &[&1]), "plain");
    }

    /// A key no locale translates reads in English; one nothing lists at
    /// all reads as itself.
    #[test]
    fn a_missing_translation_reads_as_the_key() {
        let _language = language();
        let root = std::env::temp_dir().join(format!("concat-i18n-{}", std::process::id()));
        let dirs = AppDirs::under(&root);
        select("de", &dirs);
        assert_eq!(current(), "de");
        assert_eq!(t("a key nobody translated"), "a key nobody translated");
        assert_ne!(t("common.settings"), "Settings");
        select(ENGLISH, &dirs);
        assert_eq!(t("common.settings"), "Settings");
    }
}
