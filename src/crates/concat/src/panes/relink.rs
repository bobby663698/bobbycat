// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The missing media dialog: what a project cannot find, and one folder
//! to look for it in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use concat_project::Command;
use concat_project::model::{MediaKind, MissingMedia};
use slint::VecModel;

use crate::i18n::{t, tf};
use crate::platform;
use crate::studio::Studio;
use crate::ui::{MissingMediaItem, RelinkData};

/// Everything that can happen to the relink dialog.
#[derive(Clone, Debug)]
pub enum RelinkMsg {
    /// A project opened with files it cannot find.
    Show(Vec<MissingMedia>),
    /// The window came back to the front: what the project cannot find
    /// now, which may have changed while it was away.
    Recheck(Vec<MissingMedia>),
    /// Pick a folder and look for every missing file inside it.
    RelinkAll,
    /// The folder the picker answered with: look inside it.
    RelinkIn(PathBuf),
    FolderScanned {
        scan_id: u64,
        review_empty: bool,
        index: HashMap<String, FolderMatch>,
    },
    Choice(String, u64, i32),
    Checked(u64, Vec<ReviewCheck>, Result<(), String>),
    /// Pick one missing file by hand.
    Locate(String),
    /// The file the picker answered with for that one: it, whatever it
    /// is called now, and its folder searched for the rest.
    Located(String, PathBuf),
    ManualChecked(String, String, PathBuf, Result<MediaKind, String>),
    /// Take one missing file out of the project, with the clips that use
    /// it, so it is never asked after again. One undo brings both back.
    Remove(String),
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderMatch {
    Found(PathBuf),
    Ambiguous(Vec<PathBuf>),
}

struct RelinkCandidate {
    id: String,
    original: String,
    found: FolderMatch,
    choice: Option<usize>,
}

impl RelinkCandidate {
    fn choices(&self) -> &[PathBuf] {
        match &self.found {
            FolderMatch::Found(_) => &[],
            FolderMatch::Ambiguous(paths) => paths,
        }
    }

    fn selected(&self) -> Option<&PathBuf> {
        match &self.found {
            FolderMatch::Found(path) => Some(path),
            FolderMatch::Ambiguous(paths) => paths.get(self.choice?),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewCheck {
    id: String,
    original: String,
    path: PathBuf,
    kind: MediaKind,
    hash: Option<String>,
}

impl ReviewCheck {
    fn verify(&self) -> Result<(), String> {
        if !self.path.is_file() || self.path.is_symlink() {
            return Err(t("relink.noLongerAvailable"));
        }
        match inspect(&self.path, self.hash.as_deref()) {
            Ok(kind) if kind == self.kind => Ok(()),
            Ok(_) => Err(t("relink.manualWrongKind")),
            Err(error) => Err(tf("relink.manualUnreadable", &[&error])),
        }
    }
}

fn inspect(path: &Path, expected: Option<&str>) -> Result<MediaKind, String> {
    if expected.is_some_and(|hash| !super::media_bin::verify_download(path, hash)) {
        return Err("社区文件与原下载记录不符，请选择相同内容的文件。".to_owned());
    }
    concat_host::media::probe(&path.to_string_lossy()).map(|media| media.kind)
}

/// The relink dialog's state.
#[derive(Default)]
pub struct RelinkPane {
    pub open: bool,
    pub items: Vec<MissingMedia>,
    /// The media whose dialog the user closed: no dialog mentions them
    /// again until they come back and go missing anew.
    dismissed: HashSet<String>,
    scan_id: u64,
    searching: bool,
    review: Option<Vec<RelinkCandidate>>,
}

fn community_hash(studio: &Studio, id: &str) -> Option<String> {
    let item = studio.project().media_by_id(id)?;
    // A malformed community receipt must not silently turn into a local file.
    Some(item.extra.get("community")?["sha256"].as_str().unwrap_or_default().to_owned())
}

impl RelinkPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: RelinkMsg, studio: &mut Studio) {
        match msg {
            RelinkMsg::Show(items) => {
                self.sync_flags(studio, &items);
                self.show(items);
            }
            // A return to the front: forget media that is back (losing it
            // again will be news), keep the silence the user asked for on
            // the rest, and open on whatever missing is new to them.
            RelinkMsg::Recheck(missing) => {
                self.sync_flags(studio, &missing);
                self.recheck(missing);
            }
            // The picker runs with the studio unborrowed and answers as a
            // message of its own; see `host::after_dialog`.
            RelinkMsg::RelinkAll => {
                if self.searching {
                    return;
                }
                if self.review_ready() {
                    self.apply_review(studio);
                    return;
                }
                let title = t("relink.selectFolderContainingMedia");
                crate::host::after_dialog(
                    move || platform::pick_folder(&title, ""),
                    |studio, _, _, folder| {
                        studio.handle(crate::panes::Msg::Relink(RelinkMsg::RelinkIn(folder)));
                    },
                );
            }
            RelinkMsg::RelinkIn(folder) => self.search_folder(studio, folder, true),
            RelinkMsg::FolderScanned {
                scan_id,
                review_empty,
                index,
            } => {
                if self.open && self.searching && self.scan_id == scan_id {
                    self.searching = false;
                    let assigned = studio.project().media.iter()
                        .map(|media| path_key(&media.path)).collect();
                    let candidates = self.matches(&index, &assigned);
                    self.review = (review_empty || !candidates.is_empty()).then_some(candidates);
                }
            }
            RelinkMsg::Choice(id, scan_id, index) => self.choose(&id, scan_id, index),
            RelinkMsg::Checked(scan_id, checks, result) => {
                if !self.open || !self.searching || scan_id != self.scan_id {
                    return;
                }
                self.searching = false;
                if checks != self.checks(studio) {
                    studio.notify(&t("relink.noLongerAvailable"), true);
                } else if let Err(error) = result {
                    studio.notify(&error, true);
                } else {
                    self.finish_review(studio);
                }
            }
            RelinkMsg::Locate(id) => {
                let Some(item) = self.items.iter().find(|item| item.id == id) else {
                    return;
                };
                let title = tf("relink.locateFile", &[&item.name]);
                crate::host::pick_files_then(title, None, move |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(crate::panes::Msg::Relink(RelinkMsg::Located(id, path)));
                    }
                });
            }
            RelinkMsg::Located(id, path) => {
                let Some(original) = self.items.iter().find(|item| item.id == id).map(|item| item.path.clone()) else { return; };
                let expected = community_hash(studio, &id);
                crate::host::spawn_long_in_project(
                    move || {
                        let result = inspect(&path, expected.as_deref());
                        (id, original, path, result)
                    },
                    |studio, _, _, (id, original, path, result)| {
                        studio.handle(crate::panes::Msg::Relink(RelinkMsg::ManualChecked(id, original, path, result)));
                    },
                );
            }
            RelinkMsg::ManualChecked(id, original, path, result) => {
                if !self.open || !self.items.iter().any(|item| item.id == id && item.path == original) {
                    return;
                }
                let Some(expected) = studio.project().media_by_id(&id).map(|media| media.kind) else { return; };
                match result {
                    Ok(kind) if kind == expected => self.located(studio, &id, path),
                    Ok(_) => studio.notify(&t("relink.manualWrongKind"), true),
                    Err(error) => studio.notify(&tf("relink.manualUnreadable", &[&error]), true),
                }
            }
            RelinkMsg::Remove(id) => self.remove(studio, &id),
            RelinkMsg::Dismiss => self.dismiss(),
        }
    }

    /// Removes one missing file from the project, and every clip of it on
    /// every timeline, as `RemoveMedia` does; the dialog closes once
    /// nothing is left on it.
    fn remove(&mut self, studio: &mut Studio, id: &str) {
        let Some(name) = self
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.name.clone())
        else {
            return;
        };
        if studio.session.is_none() {
            return;
        }
        studio.apply(Command::RemoveMedia {
            media_id: id.to_owned(),
        });
        self.items.retain(|item| item.id != id);
        self.dismissed.remove(id);
        if self.items.is_empty() {
            self.open = false;
        }
        studio.notify(&crate::i18n::tf("relink.removed", &[&name]), false);
        studio.request_media_art();
        studio.request_preview();
    }

    /// Opens the dialog on a project's missing files, as opening a project
    /// does. A dismissal is about the project it was made in, so one from
    /// an earlier project is forgotten here.
    fn show(&mut self, items: Vec<MissingMedia>) {
        self.open = true;
        self.items = items;
        self.dismissed.clear();
        self.searching = false;
        self.review = None;
    }

    /// Applies a check made while the project is open - on a return to the
    /// front - to the dialog: media that is back is forgotten, dismissed
    /// media stays quiet, and the rest is the dialog's list.
    fn recheck(&mut self, missing: Vec<MissingMedia>) {
        let still: HashSet<&str> = missing.iter().map(|item| item.id.as_str()).collect();
        self.dismissed.retain(|id| still.contains(id.as_str()));
        self.items = missing
            .into_iter()
            .filter(|item| !self.dismissed.contains(&item.id))
            .collect();
        self.open = !self.items.is_empty();
        if let Some(rows) = &mut self.review {
            rows.retain(|row| self.items.iter().any(|m| m.id == row.id && m.path == row.original));
        }
        if !self.open {
            self.searching = false;
            self.review = None;
        }
    }

    /// Writes the scan's answer onto the media items so the bin and the
    /// timeline can draw an offline state without this dialog. Only items
    /// whose flag actually changed are sent, as one undoable batch; an
    /// unchanged project gets no history entry at all.
    fn sync_flags(&mut self, studio: &mut Studio, missing: &[MissingMedia]) {
        if studio.session.is_none() {
            return;
        }
        let absent: HashSet<&str> = missing.iter().map(|item| item.id.as_str()).collect();
        let commands: Vec<Command> = studio
            .project()
            .media
            .iter()
            .filter(|item| item.missing != absent.contains(item.id.as_str()))
            .map(|item| Command::SetMediaMissing {
                media_id: item.id.clone(),
                missing: absent.contains(item.id.as_str()),
            })
            .collect();
        if !commands.is_empty() {
            studio.apply(Command::Batch { commands });
        }
    }

    /// Closes the dialog, and keeps it closed for what it was listing
    /// until those files are back and go missing again.
    fn dismiss(&mut self) {
        self.dismissed
            .extend(self.items.iter().map(|item| item.id.clone()));
        self.open = false;
        self.searching = false;
        self.review = None;
    }

    fn search_folder(&mut self, studio: &Studio, folder: PathBuf, deep: bool) {
        if !self.open || self.items.is_empty() || self.searching {
            return;
        }
        let counts = self.name_counts();
        let names = counts.keys().cloned().collect();
        self.scan_id = self.scan_id.wrapping_add(1);
        let scan_id = self.scan_id;
        self.searching = true;
        self.review = None;
        let receipts: Vec<_> = self.items.iter().filter_map(|item| {
            let name = file_key(Path::new(&item.path))?;
            // Two missing originals may have different receipts for the same basename.
            if counts[&name] != 1 {
                return None;
            }
            Some((name, community_hash(studio, &item.id)?))
        }).collect();
        crate::host::spawn_long_in_project(
            move || {
                let mut index = index_folder(&folder, deep, &names);
                for (name, hash) in receipts {
                    if let Some(FolderMatch::Found(path)) = index.get(&name)
                        && !super::media_bin::verify_download(path, &hash)
                    {
                        index.remove(&name);
                    }
                }
                index
            },
            move |studio, _, _, index| {
                studio.handle(crate::panes::Msg::Relink(RelinkMsg::FolderScanned {
                    scan_id,
                    review_empty: deep,
                    index,
                }));
            },
        );
    }

    /// A manual selection is explicit. Offer a review of other matches beside it.
    fn located(&mut self, studio: &mut Studio, id: &str, path: PathBuf) {
        let Some(item) = self.items.iter().find(|item| item.id == id) else {
            return;
        };
        let candidate = RelinkCandidate {
            id: item.id.clone(),
            original: item.path.clone(),
            found: FolderMatch::Found(path.clone()),
            choice: None,
        };
        self.apply(studio, vec![candidate]);
        self.searching = false;
        self.review = None;
        if let Some(folder) = path.parent() {
            self.search_folder(studio, folder.to_path_buf(), false);
        }
    }

    fn name_counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for item in &self.items {
            if let Some(name) = file_key(Path::new(&item.path)) {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        counts
    }

    fn matches(
        &self,
        index: &HashMap<String, FolderMatch>,
        assigned: &HashSet<String>,
    ) -> Vec<RelinkCandidate> {
        let counts = self.name_counts();
        self.items
            .iter()
            .filter_map(|item| {
                let name = file_key(Path::new(&item.path))?;
                let candidate = index.get(&name)?;
                let found = match candidate {
                    // A manual relink may have just assigned this only match to
                    // another original, leaving one missing item with the same name.
                    FolderMatch::Found(path)
                        if counts[&name] > 1 || assigned.contains(&path_key(&path.to_string_lossy())) =>
                    {
                        FolderMatch::Ambiguous(vec![path.clone()])
                    }
                    _ => candidate.clone(),
                };
                Some(RelinkCandidate {
                    id: item.id.clone(),
                    original: item.path.clone(),
                    found,
                    choice: None,
                })
            })
            .collect()
    }

    // Only an index into the current scan can be submitted. A second click clears it.
    fn choose(&mut self, id: &str, scan_id: u64, index: i32) {
        if !self.open || self.searching || scan_id != self.scan_id {
            return;
        }
        let Ok(index) = usize::try_from(index) else { return };
        let Some(row) = self.review.iter_mut().flatten().find(|row| row.id == id) else { return };
        if row.choices().get(index).is_some()
            && self.items.iter().any(|m| m.id == row.id && m.path == row.original)
        {
            row.choice = (row.choice != Some(index)).then_some(index);
        }
    }

    fn review_ready(&self) -> bool {
        self.review.as_ref().is_some_and(|items| {
            items.iter().any(|item| {
                item.selected().is_some()
                    && self
                        .items
                        .iter()
                        .any(|media| media.id == item.id && media.path == item.original)
            })
        })
    }

    // Probe unique names too. A matching basename alone cannot establish media kind.
    fn checks(&self, studio: &Studio) -> Vec<ReviewCheck> {
        self.review.iter().flatten().filter_map(|row| {
            let path = row.selected()?;
            let hash = community_hash(studio, &row.id);
            Some(ReviewCheck {
                id: row.id.clone(),
                original: row.original.clone(),
                path: path.clone(),
                kind: studio.project().media_by_id(&row.id)?.kind,
                hash,
            })
        }).collect()
    }

    fn apply_review(&mut self, studio: &mut Studio) {
        let checks = self.checks(studio);
        if checks.is_empty() {
            return;
        }
        let scan_id = self.scan_id;
        self.searching = true;
        crate::host::spawn_long_in_project(
            move || {
                let result = checks.iter().try_for_each(ReviewCheck::verify);
                (checks, result)
            },
            move |studio, _, _, (checks, result)| {
                studio.handle(crate::panes::Msg::Relink(RelinkMsg::Checked(scan_id, checks, result)));
            },
        );
    }

    fn finish_review(&mut self, studio: &mut Studio) {
        let (ready, pending): (Vec<_>, Vec<_>) = self.review.take().unwrap_or_default()
            .into_iter().partition(|row| row.selected().is_some());
        self.review = (!pending.is_empty()).then_some(pending);
        self.apply(studio, ready);
    }

    /// Update the source and online flag in one undoable edit.
    fn apply(&mut self, studio: &mut Studio, candidates: Vec<RelinkCandidate>) {
        if studio.session.is_none() {
            return;
        }
        let missing = studio.project().missing_media();
        let mut commands = Vec::new();
        for item in candidates {
            let Some(path) = item.selected() else {
                continue;
            };
            if !path.is_file()
                || !missing
                    .iter()
                    .any(|media| media.id == item.id && media.path == item.original)
            {
                continue;
            }
            commands.push(Command::UpdateMediaPath {
                media_id: item.id.clone(),
                new_path: path.to_string_lossy().into_owned(),
            });
            commands.push(Command::SetMediaMissing {
                media_id: item.id,
                missing: false,
            });
        }
        let count = commands.len() / 2;
        if count > 0 {
            studio.apply(Command::Batch { commands });
            studio.notify(&tf("relink.found", &[&count, &missing.len()]), false);
        } else {
            studio.notify(&t("relink.noLongerAvailable"), false);
        }
        self.recheck(studio.project().missing_media());
        studio.request_media_art();
        studio.request_preview();
    }

    /// The dialog as Slint shows it.
    pub fn data(&self, studio: &Studio) -> RelinkData {
        // How many clips each missing file is in, across every timeline:
        // what its Remove takes with it.
        let clips_of = |id: &str| -> i32 {
            studio.session.as_ref().map_or(0, |session| {
                session
                    .project()
                    .timelines
                    .iter()
                    .map(|timeline| {
                        timeline
                            .clips
                            .iter()
                            .filter(|clip| clip.media_id == id)
                            .count()
                    })
                    .sum::<usize>() as i32
            })
        };
        let kind_of = |id: &str| -> i32 {
            let kind = studio.session.as_ref().and_then(|session| {
                session
                    .project()
                    .media
                    .iter()
                    .find(|media| media.id == id)
                    .map(|media| media.kind)
            });
            match kind {
                Some(MediaKind::Audio) => 1,
                Some(MediaKind::Image) => 2,
                _ => 0,
            }
        };
        RelinkData {
            open: self.open,
            reviewing: self.review.is_some(),
            searching: self.searching,
            scan: self.scan_id.to_string().into(),
            can_apply: self.review_ready(),
            items: slint::ModelRc::new(VecModel::from(
                self.items
                    .iter()
                    .map(|item| MissingMediaItem {
                        id: item.id.clone().into(),
                        name: item.name.clone().into(),
                        folder: Path::new(&item.path)
                            .parent()
                            .map(|folder| shorten(&folder.to_string_lossy()))
                            .unwrap_or_default()
                            .into(),
                        choices: slint::ModelRc::new(VecModel::from(
                            self.review.iter().flatten()
                                .filter(|row| row.id == item.id && row.original == item.path)
                                .flat_map(|row| row.choices())
                                .map(|path| slint::SharedString::from(path.to_string_lossy().as_ref()))
                                .collect::<Vec<_>>(),
                        )),
                        selected: self.review.iter().flatten()
                            .find(|row| row.id == item.id && row.original == item.path)
                            .and_then(|row| row.choice).map_or(-1, |i| i as i32),
                        candidate: self
                            .review
                            .as_ref()
                            .map_or_else(String::new, |review| {
                                match review
                                    .iter()
                                    .find(|row| row.id == item.id && row.original == item.path)
                                {
                                    Some(RelinkCandidate {
                                        found: FolderMatch::Found(path),
                                        ..
                                    }) => shorten(&path.to_string_lossy()),
                                    Some(RelinkCandidate {
                                        found: FolderMatch::Ambiguous(_),
                                        ..
                                    }) => t("relink.ambiguous"),
                                    None => t("relink.noMatch"),
                                }
                            })
                            .into(),
                        kind: kind_of(&item.id),
                        clips: clips_of(&item.id),
                    })
                    .collect::<Vec<_>>(),
            )),
        }
    }
}

fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/").to_lowercase()
    } else {
        path.to_owned()
    }
}

fn file_key(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(if cfg!(windows) {
        name.to_lowercase()
    } else {
        name.to_owned()
    })
}

/// Index regular files without following links out of the chosen directory.
fn index_folder(
    folder: &Path,
    deep: bool,
    names: &HashSet<String>,
) -> HashMap<String, FolderMatch> {
    let Ok(root) = folder.canonicalize() else {
        return HashMap::new();
    };
    let mut index = HashMap::new();
    let mut seen = HashSet::new();
    let mut directories = vec![folder.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let Ok(canonical) = directory.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(&root) || !seen.insert(canonical) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if deep && kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && let Some(name) = file_key(&path)
                && names.contains(&name)
            {
                index.entry(name).or_insert_with(Vec::new).push(path);
            }
        }
    }
    index.into_iter().map(|(name, mut paths)| {
        paths.sort_unstable();
        let found = if paths.len() == 1 {
            FolderMatch::Found(paths.pop().unwrap())
        } else {
            FolderMatch::Ambiguous(paths)
        };
        (name, found)
    }).collect()
}

/// A path as a row shows it: the home folder as ~.
fn shorten(path: &str) -> String {
    let Some(home) = std::env::home_dir() else {
        return path.to_owned();
    };
    let home = home.to_string_lossy();
    match path.strip_prefix(home.as_ref()) {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::MAIN_SEPARATOR) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(id: &str, path: &str) -> MissingMedia {
        MissingMedia {
            id: id.to_owned(),
            name: format!("{id}.mp4"),
            path: path.to_owned(),
        }
    }

    #[test]
    fn recursive_search_marks_duplicate_matches_and_ignores_unrelated_files() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        std::fs::create_dir_all(root.join("nested/deeper")).unwrap();
        for file in [
            "same.mp4",
            "nested/same.mp4",
            "nested/deeper/unique.mp4",
            "other.mp4",
        ] {
            std::fs::write(root.join(file), []).unwrap();
        }
        let names = HashSet::from(["same.mp4".to_owned(), "unique.mp4".to_owned()]);

        let shallow = index_folder(root, false, &names);
        assert_eq!(
            shallow,
            HashMap::from([(
                "same.mp4".to_owned(),
                FolderMatch::Found(root.join("same.mp4"))
            )])
        );

        let deep = index_folder(root, true, &names);
        assert_eq!(deep.len(), 2);
        assert_eq!(
            deep["same.mp4"],
            FolderMatch::Ambiguous(vec![root.join("nested/same.mp4"), root.join("same.mp4")])
        );
        assert_eq!(
            deep["unique.mp4"],
            FolderMatch::Found(root.join("nested/deeper/unique.mp4"))
        );
    }

    #[test]
    fn review_skips_duplicate_original_names_and_invalidates_stale_rows() {
        let mut pane = RelinkPane::default();
        pane.show(vec![
            missing("m1", "/gone/same.mp4"),
            missing("m2", "/another/same.mp4"),
        ]);
        let index = HashMap::from([(
            "same.mp4".to_owned(),
            FolderMatch::Found(PathBuf::from("/found/same.mp4")),
        )]);

        let candidates = pane.matches(&index, &HashSet::new());
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.choices() == [PathBuf::from("/found/same.mp4")]
                    && candidate.selected().is_none())
        );
        pane.review = Some(candidates);
        assert!(!pane.review_ready());

        pane.recheck(vec![missing("m1", "/gone/same.mp4")]);
        pane.review = Some(pane.matches(&index, &HashSet::new()));
        assert!(pane.review_ready());
        pane.recheck(vec![missing("m1", "/moved/same.mp4")]);
        assert!(!pane.review_ready());
    }

    #[test]
    fn a_manual_match_is_not_automatically_shared_with_a_second_missing_original() {
        let mut pane = RelinkPane::default();
        pane.show(vec![missing("m2", "/gone/same.mp4")]);
        let path = PathBuf::from("/found/same.mp4");
        let index = HashMap::from([("same.mp4".to_owned(), FolderMatch::Found(path.clone()))]);
        let used = HashSet::from([path_key("/found/same.mp4")]);
        pane.review = Some(pane.matches(&index, &used));
        assert!(!pane.review_ready());
        assert_eq!(pane.review.as_ref().unwrap()[0].choices(), &[path]);
        pane.choose("m2", pane.scan_id, 0);
        assert!(pane.review_ready());
    }

    #[test]
    fn choices_are_per_original_and_never_accept_stale_or_foreign_indices() {
        let mut pane = RelinkPane::default();
        pane.show(vec![missing("m1", "/a/name.png"), missing("m2", "/b/name.png")]);
        let paths = vec![PathBuf::from("/first/name.png"), PathBuf::from("/second/name.png")];
        let index = HashMap::from([("name.png".to_owned(), FolderMatch::Ambiguous(paths.clone()))]);
        pane.scan_id = 4;
        pane.review = Some(pane.matches(&index, &HashSet::new()));
        pane.choose("m1", 3, 1);
        pane.choose("foreign", 4, 0);
        pane.choose("m1", 4, 2);
        pane.choose("m1", 4, -1);
        assert!(!pane.review_ready());
        pane.choose("m1", 4, 1);
        assert!(pane.review_ready());
        let rows = pane.review.as_ref().unwrap();
        assert_eq!(rows[0].selected(), Some(&paths[1]));
        assert!(rows[1].selected().is_none());
        pane.choose("m2", 4, 0);
        pane.choose("m1", 4, 1);
        let rows = pane.review.as_ref().unwrap();
        assert!(rows[0].selected().is_none());
        assert_eq!(rows[1].selected(), Some(&paths[0]));
        pane.recheck(vec![missing("m2", "/new/name.png")]);
        pane.choose("m2", 4, 0);
        assert!(!pane.review_ready());
    }

    #[test]
    fn selected_path_requires_the_original_community_receipt_and_a_live_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = ReviewCheck {
            id: "m2".into(),
            original: "/gone/name.png".into(),
            path: dir.path().join("name.png"),
            kind: MediaKind::Image,
            hash: Some("0".repeat(64)),
        };
        assert_eq!(file.verify().unwrap_err(), t("relink.noLongerAvailable"));
        std::fs::write(&file.path, b"wrong content").unwrap();
        assert!(file.verify().unwrap_err().contains("社区文件与原下载记录不符"));
        assert!(inspect(&file.path, Some("")).unwrap_err().contains("社区文件与原下载记录不符"));
    }

    #[test]
    fn a_recheck_opens_the_dialog_on_what_is_missing() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
        assert_eq!(pane.items[0].id, "m1");
    }

    #[test]
    fn a_dismissed_file_stays_quiet_while_it_is_missing() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        assert!(!pane.open, "dismissing closes the dialog");

        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(!pane.open, "and the same missing file does not reopen it");
        assert!(pane.items.is_empty());
    }

    #[test]
    fn a_file_that_comes_back_and_goes_missing_again_is_news() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        // Back on disk: the check finds nothing and forgets the dismissal.
        pane.recheck(Vec::new());
        assert!(!pane.open);
        // Gone a second time: the dialog should be back.
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
    }

    #[test]
    fn a_new_missing_file_opens_the_dialog_beside_a_dismissed_one() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        pane.recheck(vec![
            missing("m1", "/gone/a.mp4"),
            missing("m2", "/gone/b.mp4"),
        ]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
        assert_eq!(pane.items[0].id, "m2", "only the news is listed");
    }

    #[test]
    fn a_recheck_that_finds_nothing_closes_the_dialog() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.recheck(Vec::new());
        assert!(!pane.open);
        assert!(pane.items.is_empty());
    }

    #[test]
    fn opening_a_project_forgets_an_earlier_projects_dismissals() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        // Another project opens with the same id missing: Show is the
        // project-open path, and it starts the dialog afresh.
        pane.show(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
    }
}
