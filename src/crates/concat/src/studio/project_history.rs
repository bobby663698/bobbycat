// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::path::{Path, PathBuf};
use std::sync::Arc;

use concat_host::project_history::{self, Recovery, Snapshot};
use concat_project::model::{Clip, ClipKind};
use slint::{ModelRc, VecModel};

use crate::i18n::{t, tf};
use crate::ui::{App, ProjectHistoryData};

use super::Studio;

#[derive(Default)]
pub(crate) struct ProjectHistoryPane {
    open: bool,
    live: bool,
    revision: Option<u64>,
    request: u64,
    source: PathBuf,
    entries: Vec<Snapshot>,
    selected: i32,
    preview: Option<Arc<Recovery>>,
    busy: bool,
    status: String,
    error: bool,
}

// These are base values, independent of keyframes and timing.
fn lock_options(clip: &Clip) -> &'static [(&'static str, &'static str, &'static str)] {
    const ALL: &[(&str, &str, &str)] = &[
        ("text", "字幕内容", "Text"),
        ("color", "文字颜色", "Text color"),
        ("position", "位置", "Position"),
        ("scale", "缩放", "Scale"),
        ("rotation", "旋转", "Rotation"),
        ("opacity", "不透明度", "Opacity"),
    ];
    if clip.text.is_some() {
        ALL
    } else if clip.kind.is_visual() || clip.kind == ClipKind::Shape {
        &ALL[2..]
    } else {
        &[]
    }
}

impl Studio {
    pub fn show_project_history(&mut self) {
        self.flush_commit();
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
            live: !only_if_present,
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

    fn history_session(&self) -> Option<&concat_host::Session> {
        let pane = &self.project_history;
        self.session.as_ref().filter(|s| {
            pane.open && pane.live && Path::new(s.path()) == pane.source
        })
    }

    pub fn name_project_history(&mut self, label: &str) {
        if self.project_history.busy {
            return;
        }
        let Some(session) = self.history_session() else { return };
        let document = session.document();
        let label = label.to_owned();
        let pane = &mut self.project_history;
        let root = pane.source.clone();
        let request = pane.request;
        pane.busy = true;
        crate::host::spawn_long_in_project(
            move || {
                project_history::save_named(&root, &document, &label)?;
                project_history::snapshots(&root)
            },
            move |studio, _, _, answer| {
                let pane = &mut studio.project_history;
                if pane.request != request {
                    return;
                }
                pane.busy = false;
                match answer {
                    Ok(entries) => {
                        pane.entries = entries;
                        pane.selected = -1;
                        pane.preview = None;
                        pane.error = false;
                        pane.status = if crate::i18n::current() == "zh-Hans" {
                            "已保存命名版本，自动保存不会替换它。"
                        } else {
                            "Named version saved. Autosaves will keep this version."
                        }.into();
                    }
                    Err(error) => {
                        pane.error = true;
                        pane.status = tf("projectHistory.error", &[&error]);
                    }
                }
            },
        );
    }

    pub fn lock_project_property(&mut self, index: i32) {
        let Some(session) = self.history_session() else { return };
        let [id] = self.selection.as_slice() else { return };
        let Some(clip) = session.project().active().clip(id) else { return };
        let Some(&(key, _, _)) = lock_options(clip).get(index as usize) else { return };
        if self.project_history.busy {
            return;
        }
        let Some(session) = self.session.as_mut() else { return };
        if let Err(error) = session.toggle_property_lock(id, key) {
            self.project_history.error = true;
            self.project_history.status = error;
            return;
        }
        self.last_commit = None;
        self.after_change();
        self.project_history.error = false;
        self.project_history.status.clear();
        if self.project_history.selected >= 0 {
            self.pick_project_history(self.project_history.selected);
        }
    }

    pub fn pick_project_history(&mut self, index: i32) {
        let current = self.history_session().map(|s| s.project().clone());
        let revision = current.as_ref().map(|_| self.edit_revision());
        let pane = &mut self.project_history;
        let Some(entry) = pane
            .entries
            .get(index as usize)
            .cloned()
            .filter(|_| pane.open && !pane.busy)
        else {
            return;
        };
        pane.selected = index;
        pane.revision = revision;
        pane.preview = None;
        pane.status = String::new();
        pane.error = false;
        pane.busy = true;
        pane.request = pane.request.wrapping_add(1);
        let request = pane.request;
        crate::host::spawn_long_in_project(
            move || entry.preview_against(current.as_ref()),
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
        if pane.busy || !pane.open || pane.revision.is_some_and(|r| r != self.edit_revision()) {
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
                let revision = studio.edit_revision();
                let pane = &mut studio.project_history;
                if pane.revision.is_some_and(|r| r != revision) {
                    return;
                }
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
        let zh = crate::i18n::current() == "zh-Hans";
        let live = self.history_session();
        let mut locks = Vec::<slint::SharedString>::new();
        let mut lock_hint = String::new();
        if let Some(s) = live
            && let [id] = self.selection.as_slice()
            && let Some(clip) = s.project().active().clip(id)
        {
            let mut locked = Vec::new();
            for &(key, cn, en) in lock_options(clip) {
                let label = if zh { cn } else { en };
                let action = if s.property_locked(id, key) {
                    locked.push(label);
                    if zh { "解锁" } else { "Unlock" }
                } else if zh { "锁定" } else { "Lock" };
                locks.push(format!("{action} · {label}").into());
            }
            if !locks.is_empty() {
                let name: String = clip.name.lines().next().unwrap_or_default().chars().take(18).collect();
                let detail = if locked.is_empty() {
                    if zh { "暂无锁定".to_owned() } else { "No locks".to_owned() }
                } else if zh {
                    format!("已锁定 {}", locked.join("、"))
                } else {
                    format!("Locked {}", locked.join(", "))
                };
                lock_hint = format!("{name} · {detail}");
            }
        }
        let stale = pane.revision.is_some_and(|r| r != self.edit_revision());
        let mut comparison = String::new();
        let mut warning = false;
        if let Some(diff) = pane.preview.as_ref().and_then(|p| p.diff.as_ref()) {
            let (a, d, c) = (diff.added, diff.removed, diff.changed);
            comparison = if zh {
                format!("与当前工程相比，新增 {a}、移除 {d}、修改 {c} 个片段。")
            } else {
                format!("Compared with this edit, {a} clips added, {d} removed, {c} changed.")
            };
            if !diff.conflicts.is_empty() {
                warning = true;
                let n = diff.conflicts.len();
                let ids = diff.conflicts[..n.min(3)].join(", ");
                comparison.push_str(&if zh {
                    format!("\n{n} 个片段有手改或锁定冲突（{ids}）。副本按所选版本恢复。")
                } else {
                    format!("\n{n} clips have conflicting edits or locks ({ids}). The copy uses the saved version.")
                });
            }
            if stale {
                warning = true;
                comparison = if zh {
                    "当前工程已变化，请重新选择版本，刷新差异后再恢复。"
                } else {
                    "The edit changed. Select the version again to refresh before restoring."
                }.into();
            }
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
            can_recover: pane.preview.is_some() && !stale,
            live: live.is_some(),
            locks: ModelRc::new(VecModel::from(locks)),
            lock_hint: lock_hint.into(),
            comparison: comparison.into(),
            warning,
            error: pane.error,
            selected: pane.selected,
            summary: summary.unwrap_or_default().into(),
            status: pane.status.as_str().into(),
            entries: ModelRc::new(VecModel::from(
                pane.entries
                    .iter()
                    .map(|entry| {
                        let stamp = concat_log::timestamp(entry.saved_at);
                        match &entry.label {
                            Some(name) => format!("{name} · {stamp}").into(),
                            None => stamp.into(),
                        }
                    })
                    .collect::<Vec<_>>(),
            )),
        });
    }
}
