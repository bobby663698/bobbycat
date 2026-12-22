// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Personal house styles. The caller supplies a trusted local settings directory.
//! Names identify entries inside JSON, never filesystem paths. Only a selected
//! recipe belongs in a model brief.

use crate::recipe::Recipe;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;

const FILE: &str = "user-recipes.json";
const MAX_BYTES: usize = 1024 * 1024;
static BUILTINS: LazyLock<Vec<Recipe>> = LazyLock::new(Recipe::builtin);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid recipe name, fields or size")]
    Invalid,
    #[error("built-in styles are read-only")]
    BuiltIn,
    #[error("a personal style already has this name")]
    Duplicate,
    #[error("personal style not found")]
    NotFound,
    #[error("personal style library is damaged or unsupported")]
    Corrupt,
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn check_name(name: &str) -> Result<(), Error> {
    if matches!(name, "" | "." | "..")
        || name.trim() != name
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
    {
        return Err(Error::Invalid);
    }
    if BUILTINS
        .iter()
        .any(|style| style.name.eq_ignore_ascii_case(name))
    {
        return Err(Error::BuiltIn);
    }
    Ok(())
}

fn validate(recipe: &Recipe) -> Result<(), Error> {
    check_name(&recipe.name)?;
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if recipe.target_seconds.is_some_and(|v| !positive(v))
        || recipe
            .shot
            .is_some_and(|s| !positive(s.min) || !positive(s.max) || s.min > s.max)
        || recipe
            .subtitles
            .font_size
            .is_some_and(|v| !positive(v) || v > 1.0)
        || recipe.subtitles.max_chars_per_line == Some(0)
        || recipe
            .colour
            .strength
            .is_some_and(|v| !(0.0..=1.0).contains(&v))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

// Recipe's permissive deserializer ignores unknown keys. Do not silently
// discard those keys on import or when updating another item in the library.
fn known_fields(row: &Value) -> bool {
    fn only(object: &Value, fields: &[&str]) -> bool {
        object.is_null()
            || object
                .as_object()
                .is_some_and(|map| map.keys().all(|key| fields.contains(&key.as_str())))
    }
    only(
        row,
        &[
            "name",
            "title",
            "tone",
            "target_seconds",
            "shot",
            "transitions",
            "subtitles",
            "colour",
            "music",
            "avoid",
        ],
    ) && only(&row["shot"], &["min", "max"])
        && only(
            &row["transitions"],
            &["default", "on_scene_change", "avoid"],
        )
        && only(&row["subtitles"], &["font_size", "max_chars_per_line"])
        && only(&row["colour"], &["preset", "strength"])
}

/// Personal recipes in insertion order. A missing library starts empty.
pub fn list(dir: &Path) -> Result<Vec<Recipe>, Error> {
    let path = dir.join(FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.len() > MAX_BYTES as u64 => return Err(Error::Corrupt),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let data = fs::read(path)?;
    // Deserialize directly into Recipe too, so duplicate known fields are errors.
    let recipes: Vec<Recipe> = serde_json::from_slice(&data).map_err(|_| Error::Corrupt)?;
    let rows: Vec<Value> = serde_json::from_slice(&data).map_err(|_| Error::Corrupt)?;
    let mut names = HashSet::new();
    for (recipe, row) in recipes.iter().zip(&rows) {
        if !known_fields(row) || validate(recipe).is_err() || !names.insert(&recipe.name) {
            return Err(Error::Corrupt);
        }
    }
    Ok(recipes)
}

pub fn load(dir: &Path, name: &str) -> Result<Option<Recipe>, Error> {
    Ok(list(dir)?.into_iter().find(|recipe| recipe.name == name))
}

// Lock a separate file so atomic replacement cannot invalidate the writer lock.
// A failed write removes only our own newly created temporary file.
fn edit(
    dir: &Path,
    apply: impl FnOnce(&mut Vec<Recipe>) -> Result<(), Error>,
) -> Result<(), Error> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("user-recipes.lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    let mut recipes = list(dir)?;
    apply(&mut recipes)?;
    let bytes = serde_json::to_vec(&recipes).map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::Invalid);
    }
    let temp = dir.join(format!(".user-recipes-{}.tmp", std::process::id()));
    let mut file = File::create_new(&temp)?;
    let result = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&temp, dir.join(FILE)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(Error::Io)
}

/// Import a single recipe JSON object, refusing to replace any existing style.
pub fn import(dir: &Path, json: &str) -> Result<Recipe, Error> {
    if json.len() > MAX_BYTES
        || !known_fields(&serde_json::from_str(json).map_err(|_| Error::Invalid)?)
    {
        return Err(Error::Invalid);
    }
    let recipe = Recipe::from_json(json).map_err(|_| Error::Invalid)?;
    validate(&recipe)?;
    edit(dir, |recipes| {
        if recipes.iter().any(|r| r.name == recipe.name) {
            return Err(Error::Duplicate);
        }
        recipes.push(recipe.clone());
        Ok(())
    })?;
    Ok(recipe)
}

/// Explicit save updates an exact name in place or appends a new personal style.
pub fn save(dir: &Path, recipe: &Recipe) -> Result<(), Error> {
    validate(recipe)?;
    edit(dir, |recipes| {
        if let Some(old) = recipes.iter_mut().find(|r| r.name == recipe.name) {
            *old = recipe.clone();
        } else {
            recipes.push(recipe.clone());
        }
        Ok(())
    })
}

/// Remove only the selected personal style. The library and other styles remain.
pub fn delete(dir: &Path, name: &str) -> Result<(), Error> {
    check_name(name)?;
    edit(dir, |recipes| {
        let index = recipes
            .iter()
            .position(|r| r.name == name)
            .ok_or(Error::NotFound)?;
        recipes.remove(index);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(label: &str, test: impl FnOnce(&Path)) {
        let dir = std::env::temp_dir().join(format!("bc-recipes-{}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        test(&dir);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn named_styles_round_trip_and_only_explicit_save_replaces() {
        fixture("roundtrip", |dir| {
            assert!(list(dir).unwrap().is_empty());
            let mut first = Recipe::builtin().remove(0);
            first.name = "客户甲".into();
            let json = serde_json::to_string(&first).unwrap();
            assert_eq!(import(dir, &json).unwrap(), first);
            let second = import(dir, r#"{"name":"阿那亚风格","tone":"轻快"}"#).unwrap();
            first.tone = "舒缓".into();
            save(dir, &first).unwrap();
            assert!(matches!(import(dir, &json), Err(Error::Duplicate)));
            assert_eq!(list(dir).unwrap(), vec![first.clone(), second.clone()]);
            assert_eq!(load(dir, "客户甲").unwrap(), Some(first));
            delete(dir, "客户甲").unwrap();
            assert!(matches!(delete(dir, "客户甲"), Err(Error::NotFound)));
            assert_eq!(list(dir).unwrap(), vec![second]);
        });
    }

    #[test]
    fn invalid_names_builtins_and_unknown_fields_are_rejected() {
        fixture("invalid", |dir| {
            for mut style in Recipe::builtin() {
                assert!(matches!(save(dir, &style), Err(Error::BuiltIn)));
                assert!(matches!(delete(dir, &style.name), Err(Error::BuiltIn)));
                style.name = style.name.to_uppercase();
                let json = serde_json::to_string(&style).unwrap();
                assert!(matches!(import(dir, &json), Err(Error::BuiltIn)));
            }
            for name in ["", " ", ".", "..", "../a", r"C:\x", "a\nb", " 客户甲"] {
                let recipe = Recipe {
                    name: name.into(),
                    ..Recipe::default()
                };
                assert!(matches!(save(dir, &recipe), Err(Error::Invalid)));
                assert!(matches!(delete(dir, name), Err(Error::Invalid)));
            }
            for text in [
                "{",
                r#"{"name":"x","unknown":1}"#,
                r#"{"name":"x","name":"y"}"#,
                r#"{"name":"x","colour":{"typo":true}}"#,
                r#"{"name":"x","shot":{"min":3,"max":2}}"#,
                r#"{"name":"x","subtitles":{"font_size":2}}"#,
            ] {
                assert!(matches!(import(dir, text), Err(Error::Invalid)));
            }
            assert!(!dir.join(FILE).exists());
        });
    }

    #[test]
    fn corrupt_or_newer_library_is_never_silently_replaced() {
        fixture("corrupt", |dir| {
            let path = dir.join(FILE);
            let recipe = Recipe {
                name: "x".into(),
                ..Recipe::default()
            };
            for bad in [
                "[",
                r#"[{"name":"x"},{"name":"x"}]"#,
                r#"[{"name":"clean-expert"}]"#,
                r#"[{"name":"x","transitions":{"future":1}}]"#,
            ] {
                fs::write(&path, bad).unwrap();
                assert!(matches!(list(dir), Err(Error::Corrupt)));
                assert!(matches!(save(dir, &recipe), Err(Error::Corrupt)));
                assert!(matches!(
                    import(dir, r#"{"name":"y"}"#),
                    Err(Error::Corrupt)
                ));
                assert!(matches!(delete(dir, "x"), Err(Error::Corrupt)));
                assert_eq!(fs::read_to_string(&path).unwrap(), bad);
            }
        });
    }

    #[test]
    fn failed_staging_leaves_both_files_intact() {
        fixture("atomic", |dir| {
            let original = import(dir, r#"{"name":"x"}"#).unwrap();
            let temp = dir.join(format!(".user-recipes-{}.tmp", std::process::id()));
            fs::write(&temp, "unrelated").unwrap();
            assert!(matches!(delete(dir, "x"), Err(Error::Io(_))));
            assert_eq!(load(dir, "x").unwrap(), Some(original));
            assert_eq!(fs::read_to_string(temp).unwrap(), "unrelated");
        });
    }
}
