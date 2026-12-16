// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Seed the project template folder with editable projects and motion graphics.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use super::MANIFEST;

const SAMPLES: [(&str, &str); 5] = [
    (
        "三段教程（内置）",
        include_str!("samples/three-part-tutorial.json"),
    ),
    (
        "两人访谈（内置）",
        include_str!("samples/two-person-interview.json"),
    ),
    ("动效片头（内置）", include_str!("samples/opening.json")),
    ("动效字幕条（内置）", include_str!("samples/lower-third.json")),
    ("动效信息卡（内置）", include_str!("samples/info-card.json")),
];

pub(super) fn install(library: &Path) -> io::Result<()> {
    fs::create_dir_all(library)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(library.join(".bobbycat-samples.lock"))?;
    lock.lock()?;
    for (name, json) in SAMPLES {
        install_one(library, name, json)?;
    }
    Ok(())
}

fn install_one(library: &Path, name: &str, json: &str) -> io::Result<()> {
    let prefix = format!("{name} ");
    let already_present = fs::read_dir(library)?.filter_map(Result::ok).any(|entry| {
        let folder = entry.file_name();
        let folder = folder.to_string_lossy();
        let sample_name = folder == name
            || folder
                .strip_prefix(&prefix)
                .is_some_and(|suffix| suffix.parse::<usize>().is_ok());
        sample_name
            && fs::read(entry.path().join(MANIFEST)).is_ok_and(|bytes| bytes == json.as_bytes())
    });
    if already_present {
        return Ok(());
    }
    let mut copy = 1usize;
    loop {
        let root = if copy == 1 {
            library.join(name)
        } else {
            library.join(format!("{name} {copy}"))
        };
        let manifest = root.join(MANIFEST);
        match fs::create_dir(&root) {
            Ok(()) => {
                let mut file = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(manifest)?;
                return file
                    .write_all(json.as_bytes())
                    .and_then(|()| file.sync_all());
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => copy += 1,
            Err(error) => return Err(error),
        }
    }
}
