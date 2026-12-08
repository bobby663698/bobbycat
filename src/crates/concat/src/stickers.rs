// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! Offline picture stickers. Preview and placement use the same source bytes.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

use slint::{Image, ModelRc, VecModel};

use crate::ui::StickerAssetData;

pub(crate) struct Sticker {
    id: &'static str,
    name: &'static str,
    chinese: &'static str,
    filename: &'static str,
    extension: &'static str,
    group: i32,
    bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/bundled_stickers.rs"));

thread_local! {
    static PREVIEWS: RefCell<HashMap<&'static str, Image>> = RefCell::new(HashMap::new());
}

impl Sticker {
    pub(crate) fn label(&self) -> &'static str {
        if crate::i18n::current() == "zh-Hans" && !self.chinese.is_empty() {
            self.chinese
        } else {
            self.name
        }
    }

    fn preview(&self) -> Image {
        PREVIEWS.with(|previews| {
            previews
                .borrow_mut()
                .entry(self.id)
                .or_insert_with(|| {
                    Image::load_from_data(self.bytes, Some(self.extension)).unwrap_or_default()
                })
                .clone()
        })
    }

    /// Copies the sticker into the project, keeping any identical copy from a prior use.
    pub(crate) fn project_file(&self, project: &Path) -> io::Result<PathBuf> {
        let (pack, _) = self.id.split_once('/').expect("bundled sticker pack");
        let folder = project.join("stickers").join(pack);
        let path = folder.join(self.filename);
        match fs::read(&path) {
            Ok(existing) if existing == self.bytes => return Ok(path),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    path.display().to_string(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        fs::create_dir_all(folder)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        if let Err(error) = file.write_all(self.bytes) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(path)
    }
}

pub(crate) fn get(id: &str) -> Option<&'static Sticker> {
    BUNDLED.iter().find(|sticker| sticker.id == id)
}

pub(crate) fn rows(group: i32, query: &str) -> ModelRc<StickerAssetData> {
    let query = query.trim().to_lowercase();
    let rows: Vec<_> = BUNDLED
        .iter()
        .filter(|sticker| {
            sticker.group == group
                && (sticker.name.to_lowercase().contains(&query)
                    || sticker.chinese.contains(&query))
        })
        .map(|sticker| StickerAssetData {
            id: sticker.id.into(),
            label: sticker.label().into(),
            picture: sticker.preview(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn bundled_stickers_have_previews_and_are_searchable() {
        for (group, count) in [(0, 62), (1, 26), (2, 20)] {
            let model = rows(group, "");
            assert_eq!(model.row_count(), count);
            for row in model.iter() {
                assert!(row.picture.size().width > 0, "{}", row.id);
                assert!(!row.label.is_empty(), "{}", row.id);
            }
        }
        for query in ["  ALERT CIRCLE ", "圆形感叹号"] {
            let model = rows(1, query);
            assert_eq!(model.row_count(), 1, "{query}");
            assert_eq!(model.row_data(0).unwrap().id, "annotations/alert-circle");
        }
        assert_eq!(rows(2, "no such sticker").row_count(), 0);
    }
}
