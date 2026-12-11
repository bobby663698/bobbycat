// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::path::PathBuf;
use std::sync::Arc;

use concat_host::project_history::{self, Recovery, Snapshot};
use slint::{ModelRc, VecModel};

use crate::i18n::{t, tf};
use crate::ui::{App, ProjectHistoryData};

use super::Studio;

#[derive(Default)]
pub(crate) struct ProjectHistoryPane {
    open: bool,
    request: u64,
    source: PathBuf,
    entries: Vec<Snapshot>,
    selected: i32,
    preview: Option<Arc<Recovery>>,
    busy: bool,
    status: String,
    error: bool,
}

impl Studio {
    pub fn show_project_history(&mut self) {
        if let Some(session) = &self.session {
            self.read_project_history(PathBuf::from(session.path()), false);
        }
    }

    /// The normal Open flow can also surface history when the manifest
    /// could not be opened. A broken project with no history keeps its
    /// original error message and stays closed.
    pub(crate) fn offer_project_history(&mut self, root: PathBuf) {
        self.read_project_history(root, true);
    }

    fn read_project_history(&mut self, root: PathBuf, only_if_present: bool) {
        let request = self.project_history.request.wrapping_add(1);
        self.project_history = ProjectHistoryPane {
            open: !only_if_present,
            request,
            source: root.clone(),
            selected: -1,
            busy: !only_if_present,
            ..Default::default()
        };
        crate::host::spawn_long_in_project(
            move || project_history::snapshots(&root),
            move |studio, _, _, answer| {
                let pane = &mut studio.project_history;
                if pane.request != request {
                    return;
                }
                pane.busy = false;
                match answer {
                    Ok(entries) if only_if_present && entries.is_empty() => return,
                    Err(_) if only_if_present => return,
                    Ok(entries) => {
                        pane.open = true;
                        pane.entries = entries;
                    }
                    Err(error) => {
                        pane.status = tf("projectHistory.error", &[&error]);
                        pane.error = true;
                    }
                }
            },
        );
    }

    pub fn pick_project_history(&mut self, index: i32) {
        let pane = &mut self.project_history;
        let Some(entry) = pane
            .entries
            .get(index as usize)
            .cloned()
            .filter(|_| pane.open)
        else {
            return;
        };
        pane.selected = index;
        pane.preview = None;
        pane.status = String::new();
        pane.error = false;
        pane.busy = true;
        pane.request = pane.request.wrapping_add(1);
        let request = pane.request;
        crate::host::spawn_long_in_project(
            move || entry.preview(),
            move |studio, _, _, answer| {
                let pane = &mut studio.project_history;
                if pane.request != request {
                    return;
                }
                pane.busy = false;
                match answer {
                    Ok(preview) => pane.preview = Some(Arc::new(preview)),
                    Err(error) => {
                        pane.status = tf("projectHistory.error", &[&error]);
                        pane.error = true;
                    }
                }
            },
        );
    }

    pub fn recover_project_history(&mut self) {
        let pane = &self.project_history;
        if pane.busy || !pane.open {
            return;
        }
        let Some(preview) = pane.preview.clone() else {
            return;
        };
        let request = pane.request;
        let stamp = concat_log::timestamp(pane.entries[pane.selected as usize].saved_at);
        let folder_name = concat_host::projects::folder_name(&tf(
            "projectHistory.copyName",
            &[&preview.name, &stamp],
        ));
        let hint = pane
            .source
            .parent()
            .unwrap_or(&pane.source)
            .to_string_lossy()
            .into_owned();
        crate::host::after_dialog(
            move || crate::platform::pick_folder(&t("projectHistory.chooseDestination"), &hint),
            move |studio, _, _, parent| {
                let pane = &mut studio.project_history;
                if !pane.open || pane.busy || pane.request != request {
                    return;
                }
                pane.busy = true;
                pane.error = false;
                pane.status.clear();
                let destination = parent.join(folder_name);
                crate::host::spawn_long_in_project(
                    move || {
                        preview.save_copy(&destination)?;
                        Ok::<_, String>(destination)
                    },
                    move |studio, _, _, answer| {
                        let pane = &mut studio.project_history;
                        if pane.request != request {
                            return;
                        }
                        pane.busy = false;
                        match answer {
                            Ok(path) => {
                                pane.status = tf("projectHistory.savedCopy", &[&path.display()])
                            }
                            Err(error) => {
                                pane.status = tf("projectHistory.error", &[&error]);
                                pane.error = true;
                            }
                        }
                    },
                );
            },
        );
    }

    pub fn dismiss_project_history(&mut self) {
        self.project_history.open = false;
        self.project_history.request = self.project_history.request.wrapping_add(1);
    }

    pub(crate) fn publish_project_history(&self, app: &App) {
        let pane = &self.project_history;
        if !pane.open && !app.get_project_history().open {
            return;
        }
        let summary = pane.preview.as_ref().map(|preview| {
            tf(
                "projectHistory.summary",
                &[
                    &preview.name,
                    &preview.timelines,
                    &preview.clips,
                    &preview.missing_media,
                ],
            )
        });
        app.set_project_history(ProjectHistoryData {
            open: pane.open,
            busy: pane.busy,
            can_recover: pane.preview.is_some(),
            error: pane.error,
            selected: pane.selected,
            summary: summary.unwrap_or_default().into(),
            status: pane.status.as_str().into(),
            entries: ModelRc::new(VecModel::from(
                pane.entries
                    .iter()
                    .map(|entry| concat_log::timestamp(entry.saved_at).into())
                    .collect::<Vec<_>>(),
            )),
        });
    }
}
