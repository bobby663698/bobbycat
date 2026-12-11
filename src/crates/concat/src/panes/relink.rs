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
    Ambiguous,
}

struct RelinkCandidate {
    id: String,
    original: String,
    found: FolderMatch,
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
            RelinkMsg::RelinkIn(folder) => self.search_folder(folder, true),
            RelinkMsg::FolderScanned {
                scan_id,
                review_empty,
                index,
            } => {
                if self.open && self.searching && self.scan_id == scan_id {
                    self.searching = false;
                    let candidates = self.matches(&index);
                    self.review = (review_empty || !candidates.is_empty()).then_some(candidates);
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
                crate::host::spawn_long_in_project(
                    move || {
                        let result = concat_host::media::probe(&path.to_string_lossy()).map(|media| media.kind);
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

    fn search_folder(&mut self, folder: PathBuf, deep: bool) {
        if !self.open || self.items.is_empty() || self.searching {
            return;
        }
        let names = self
            .items
            .iter()
            .filter_map(|item| file_key(Path::new(&item.path)))
            .collect();
        self.scan_id = self.scan_id.wrapping_add(1);
        let scan_id = self.scan_id;
        self.searching = true;
        self.review = None;
        crate::host::spawn_long_in_project(
            move || index_folder(&folder, deep, &names),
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
        };
        self.apply(studio, vec![candidate]);
        self.searching = false;
        self.review = None;
        if let Some(folder) = path.parent() {
            self.search_folder(folder.to_path_buf(), false);
        }
    }

    fn matches(&self, index: &HashMap<String, FolderMatch>) -> Vec<RelinkCandidate> {
        let mut counts = HashMap::new();
        for item in &self.items {
            if let Some(name) = file_key(Path::new(&item.path)) {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        self.items
            .iter()
            .filter_map(|item| {
                let name = file_key(Path::new(&item.path))?;
                let candidate = index.get(&name)?;
                let found = if counts[&name] > 1 {
                    FolderMatch::Ambiguous
                } else {
                    candidate.clone()
                };
                Some(RelinkCandidate {
                    id: item.id.clone(),
                    original: item.path.clone(),
                    found,
                })
            })
            .collect()
    }

    fn review_ready(&self) -> bool {
        self.review.as_ref().is_some_and(|items| {
            items.iter().any(|item| {
                matches!(item.found, FolderMatch::Found(_))
                    && self
                        .items
                        .iter()
                        .any(|media| media.id == item.id && media.path == item.original)
            })
        })
    }

    fn apply_review(&mut self, studio: &mut Studio) {
        if let Some(candidates) = self.review.take() {
            self.apply(studio, candidates);
        }
    }

    /// Update the source and online flag in one undoable edit.
    fn apply(&mut self, studio: &mut Studio, candidates: Vec<RelinkCandidate>) {
        if studio.session.is_none() {
            return;
        }
        let missing = studio.project().missing_media();
        let mut commands = Vec::new();
        for item in candidates {
            let FolderMatch::Found(path) = item.found else {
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
                                        found: FolderMatch::Ambiguous,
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
    let mut index = HashMap::new();
    let Ok(root) = folder.canonicalize() else {
        return index;
    };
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
                index
                    .entry(name)
                    .and_modify(|value| *value = FolderMatch::Ambiguous)
                    .or_insert(FolderMatch::Found(path));
            }
        }
    }
    index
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
        assert_eq!(deep["same.mp4"], FolderMatch::Ambiguous);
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

        let candidates = pane.matches(&index);
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.found == FolderMatch::Ambiguous)
        );
        pane.review = Some(candidates);
        assert!(!pane.review_ready());

        pane.recheck(vec![missing("m1", "/gone/same.mp4")]);
        pane.review = Some(pane.matches(&index));
        assert!(pane.review_ready());
        pane.recheck(vec![missing("m1", "/moved/same.mp4")]);
        assert!(!pane.review_ready());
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
