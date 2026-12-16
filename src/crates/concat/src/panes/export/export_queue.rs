// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::path::{Path, PathBuf};

use super::{
    ExportFormat, ExportPane, ExportPhase, ExportPlan, ExportReport, ExportScope, Studio, t, tf,
};
use crate::host::project_epoch;
use crate::panes::Msg;
use crate::platform;
use crate::ui::{ExportQueueAction, ExportQueueRow};
use slint::{ModelRc, VecModel};

#[derive(Default)]
pub(super) struct ExportQueue {
    items: Vec<Item>,
    mode: RunMode,
    notice: String,
    epoch: u64,
    preparing: bool,
}

struct Item {
    plan: ExportPlan,
    source: String,
    destination: PathBuf,
    state: ItemState,
    project_copy: Option<PathBuf>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum RunMode {
    #[default]
    Idle,
    Batch,
    Retry(usize),
}

#[derive(PartialEq, Eq, serde::Serialize)]
enum ItemState {
    Pending,
    NeedsOverwrite,
    Running,
    Done,
    Failed(String),
    Skipped,
    Cancelled,
}

impl ItemState {
    fn retryable(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Skipped | Self::Cancelled)
    }
}

impl Item {
    fn record(&self, review: Option<&super::quality::Review>) -> Result<(), String> {
        if let Some(folder) = &self.project_copy {
            let entry = serde_json::json!({
                "cut": self.source, "project": folder, "output": self.plan.spec.output,
                "status": self.state, "quality": review,
            });
            super::quality::record(folder, "BobbyCat-成片记录-", &entry)?;
        }
        Ok(())
    }
}

impl ExportPane {
    fn import_cuts(&mut self, studio: &mut Studio) {
        if self.scope != ExportScope::Timeline {
            self.queue.notice = "批量成片请选择当前时间线".into();
            return;
        }
        let template = match self.plan(studio) {
            Ok(plan) => plan,
            Err(error) => {
                self.queue.notice = error;
                return;
            }
        };
        let Some(session) = studio.session.as_ref() else { return; };
        let base = session.base_project().clone();
        let settings = session.settings();
        let epoch = project_epoch();
        crate::host::after_dialog(
            || platform::pick_files("选择批量成片清单，另存各段工程", Some(("JSON", &["json"])))?
                .into_iter().next(),
            move |studio, _, _, path| {
                let pane = &mut studio.export;
                if epoch != project_epoch() || !pane.queue_can_edit() {
                    return;
                }
                let reserved = pane.queue.items.iter().map(|i| i.destination.clone()).collect();
                pane.queue.preparing = true;
                pane.queue.notice = "正在检查清单并另存项目…".into();
                crate::host::spawn_long_in_project(
                    move || super::batch::prepare(&path, template, base, settings, reserved),
                    |studio, _, _, result| {
                        let queue = &mut studio.export.queue;
                        queue.preparing = false;
                        match result {
                            Ok(batch) => {
                                queue.notice = batch.notice;
                                queue.items.extend(batch.rows.into_iter().map(|row| Item {
                                    plan: row.plan,
                                    source: row.name,
                                    destination: row.destination,
                                    state: ItemState::Pending,
                                    project_copy: Some(row.directory),
                                }));
                            }
                            Err(error) => queue.notice = error,
                        }
                    },
                );
            },
        );
    }

    pub(super) fn reset_queue_for_project(&mut self) {
        let epoch = project_epoch();
        if self.queue.epoch != epoch && self.queue_active().is_none() {
            self.review_path.clear();
            self.reviews.clear();
            self.queue = ExportQueue {
                epoch,
                ..ExportQueue::default()
            };
        }
    }

    pub(super) fn queue_action(
        &mut self,
        action: ExportQueueAction,
        index: i32,
        studio: &mut Studio,
    ) {
        if cfg!(any(target_os = "android", target_os = "ios")) {
            return;
        }
        self.reset_queue_for_project();
        if self.queue_can_edit() && let Ok(at) = usize::try_from(index) {
            match action {
                ExportQueueAction::ReviewJump => self.replay_issue(at, studio),
                ExportQueueAction::ReviewMark => {
                    if let Some(review) = self.reviews.get_mut(&self.review_path) {
                        review.toggle(at);
                    }
                }
                ExportQueueAction::ReviewOpen => {
                    if let Some(item) = self.queue.items.get(at) {
                        self.review_path = item.plan.spec.output.clone();
                    }
                }
                _ => {}
            }
        }
        let index = usize::try_from(index)
            .ok()
            .filter(|index| *index < self.queue.items.len());
        match action {
            ExportQueueAction::ImportList if self.queue_can_edit() => self.import_cuts(studio),
            ExportQueueAction::Add if self.queue_can_edit() => self.enqueue(studio),
            ExportQueueAction::Start if self.queue_can_edit() => {
                self.start_queue(studio, RunMode::Batch);
            }
            ExportQueueAction::Retry if self.queue_can_edit() => {
                if let Some(index) =
                    index.filter(|index| self.queue.items[*index].state.retryable())
                {
                    self.queue.items[index].state = ItemState::Pending;
                    self.start_queue(studio, RunMode::Retry(index));
                }
            }
            ExportQueueAction::RetryTo if self.queue_can_edit() => {
                if let Some(index) =
                    index.filter(|index| self.queue.items[*index].state.retryable())
                {
                    self.choose_retry_folder(index);
                }
            }
            ExportQueueAction::Remove if self.queue_can_edit() => {
                if let Some(index) = index {
                    let item = self.queue.items.remove(index);
                    self.reviews.remove(&item.plan.spec.output);
                    self.queue.notice.clear();
                }
            }
            ExportQueueAction::Replace | ExportQueueAction::Skip => {
                if let Some(index) = index
                    .filter(|index| self.queue.items[*index].state == ItemState::NeedsOverwrite)
                {
                    if action == ExportQueueAction::Replace {
                        if self.launch_queue_item(index, true, studio) {
                            return;
                        }
                    } else {
                        self.queue.items[index].state = ItemState::Skipped;
                        self.record_queue_item(index);
                    }
                    self.continue_queue(studio, index);
                }
            }
            _ => {}
        }
    }

    fn enqueue(&mut self, studio: &mut Studio) {
        self.queue.notice.clear();
        let plan = match self.plan(studio) {
            Ok(plan) => plan,
            Err(error) => {
                self.queue.notice = error;
                return;
            }
        };
        let path = Path::new(&plan.spec.output);
        let destination = output_identity(path);
        // A queued row owns its destination until removed, including after failure.
        if self
            .queue
            .items
            .iter()
            .any(|item| same_output(&item.destination, &destination))
        {
            self.queue.notice = tf("export.queueDuplicate", &[&plan.spec.output]);
            return;
        }
        let timeline = plan.project.active();
        let source = match self.scope {
            ExportScope::Timeline => timeline.name.clone(),
            ExportScope::Chapter => self
                .chapter_marker(studio)
                .map_or_else(|| timeline.name.clone(), |mark| {
                    tf("editorial.exportScope", &[&mark.label])
                }),
            ExportScope::Scene => plan
                .project
                .scenes
                .iter()
                .find(|scene| scene.id == timeline.scene)
                .map_or_else(|| t("export.scopeScene"), |scene| scene.name.clone()),
            ExportScope::AllScenes => t("export.scopeAll"),
        };
        self.queue.items.push(Item {
            plan,
            source,
            destination,
            state: ItemState::Pending,
            project_copy: None,
        });
    }

    fn choose_retry_folder(&self, index: usize) {
        let previous = self.queue.items[index].plan.spec.output.clone();
        let title = t("export.exportTo");
        let current = Path::new(&previous)
            .parent()
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .into_owned();
        let epoch = self.queue.epoch;
        crate::host::after_dialog(
            move || platform::pick_folder(&title, &current),
            move |studio, _, _, folder| {
                studio.handle(Msg::Export(super::ExportMsg::QueueFolderChosen {
                    index,
                    previous,
                    folder,
                    epoch,
                }));
            },
        );
    }

    pub(super) fn retry_queue_in_folder(
        &mut self,
        index: usize,
        previous: &str,
        folder: &Path,
        studio: &mut Studio,
    ) {
        if !self.queue_can_edit() {
            return;
        }
        let Some(item) = self.queue.items.get(index) else {
            return;
        };
        if !item.state.retryable() || item.plan.spec.output != previous {
            return;
        }
        let Some(name) = Path::new(previous).file_name() else {
            return;
        };
        let output = folder.join(name);
        let destination = output_identity(&output);
        if self
            .queue
            .items
            .iter()
            .enumerate()
            .any(|(other, item)| other != index && same_output(&item.destination, &destination))
        {
            self.queue.notice = tf("export.queueDuplicate", &[&output.display()]);
            return;
        }
        let item = &mut self.queue.items[index];
        item.plan.spec.output = output.to_string_lossy().into_owned();
        item.destination = destination;
        item.state = ItemState::Pending;
        self.start_queue(studio, RunMode::Retry(index));
    }

    fn start_queue(&mut self, studio: &mut Studio, mode: RunMode) {
        self.queue.notice.clear();
        self.message.clear();
        self.notes.clear();
        self.phase = ExportPhase::Idle;
        self.queue.mode = mode;
        self.advance_queue(studio);
    }

    fn advance_queue(&mut self, studio: &mut Studio) {
        while self.queue.epoch == project_epoch() {
            let index = match self.queue.mode {
                RunMode::Idle => None,
                RunMode::Batch => self
                    .queue
                    .items
                    .iter()
                    .position(|item| item.state == ItemState::Pending),
                RunMode::Retry(index) => {
                    Some(index).filter(|index| self.queue.items[*index].state == ItemState::Pending)
                }
            };
            let Some(index) = index else {
                break;
            };
            let item = &mut self.queue.items[index];
            match std::fs::symlink_metadata(&item.plan.spec.output) {
                Ok(_) => {
                    item.state = ItemState::NeedsOverwrite;
                    return;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if self.launch_queue_item(index, false, studio) {
                        return;
                    }
                }
                Err(error) => {
                    item.state = ItemState::Failed(error.to_string());
                    self.record_queue_item(index);
                }
            }
        }
        self.queue.mode = RunMode::Idle;
    }

    fn launch_queue_item(&mut self, index: usize, replace: bool, studio: &mut Studio) -> bool {
        let plan = self.queue.items[index].plan.clone();
        match self.render_plan(studio, plan, Some((index, replace))) {
            Ok(()) => {
                self.queue.items[index].state = ItemState::Running;
                true
            }
            Err(error) => {
                self.queue.items[index].state = ItemState::Failed(error);
                self.record_queue_item(index);
                false
            }
        }
    }

    pub(super) fn queue_active(&self) -> Option<usize> {
        self.queue
            .items
            .iter()
            .position(|item| item.state == ItemState::Running)
    }

    pub(super) fn queue_is_processing(&self) -> bool {
        self.queue.preparing || self.queue.mode != RunMode::Idle || self.queue_active().is_some()
    }

    fn queue_can_edit(&self) -> bool {
        !self.queue_is_processing() && self.phase != ExportPhase::Running
    }

    pub(super) fn cancel_queue(&mut self, studio: &Studio) {
        // Keep the current row active until the worker drops the exporter slot.
        self.queue.mode = RunMode::Idle;
        studio.host.exporter.cancel();
    }

    pub(super) fn finish_queue_item(
        &mut self,
        index: usize,
        result: Result<ExportReport, String>,
        format: ExportFormat,
        studio: &mut Studio,
    ) {
        if self.queue_active() != Some(index) {
            return;
        }
        self.queue.items[index].state = match result {
            Ok(_) => {
                Self::remember_format(format, studio);
                ItemState::Done
            }
            Err(_) if self.queue.mode == RunMode::Idle => ItemState::Cancelled,
            Err(error) => ItemState::Failed(error),
        };
        self.phase = ExportPhase::Idle;
        self.record_queue_item(index);
        self.continue_queue(studio, index);
    }

    fn record_queue_item(&mut self, index: usize) {
        let item = &self.queue.items[index];
        if let Err(error) = item.record(self.reviews.get(&item.plan.spec.output)) {
            self.queue.notice = format!("{} · 任务记录未保存 · {error}", item.source);
        }
    }

    fn continue_queue(&mut self, studio: &mut Studio, index: usize) {
        if self.queue.mode == RunMode::Retry(index) {
            self.queue.mode = RunMode::Idle;
        }
        self.advance_queue(studio);
    }

    pub(super) fn queue_rows(&self) -> ModelRc<ExportQueueRow> {
        let editable = self.queue_can_edit();
        ModelRc::new(VecModel::from(
            self.queue
                .items
                .iter()
                .map(|item| {
                    let (status, detail) = match &item.state {
                        ItemState::Pending => (t("export.queuePending"), String::new()),
                        ItemState::NeedsOverwrite => (t("export.queueConflict"), String::new()),
                        ItemState::Running => {
                            let status = if self.queue.mode == RunMode::Idle {
                                t("export.queueCancelling")
                            } else {
                                t("export.queueRunning")
                            };
                            (
                                status,
                                format!("{} · {:.0}%", self.stage, self.progress * 100.0),
                            )
                        }
                        ItemState::Done => (t("export.queueDone"), String::new()),
                        ItemState::Failed(error) => (t("export.queueFailed"), error.clone()),
                        ItemState::Skipped => (t("export.queueSkipped"), String::new()),
                        ItemState::Cancelled => (t("export.queueCancelled"), String::new()),
                    };
                    let format = &item.plan.format;
                    let summary = format!(
                        "{} · {} × {} · {}",
                        item.source, format.width, format.height, format.codec
                    );
                    let summary = match format.bitrate_kbps {
                        Some(kbps) => format!("{summary} · {:.2} Mb/s", f64::from(kbps) / 1000.0),
                        None => summary,
                    };
                    ExportQueueRow {
                        path: item.plan.spec.output.as_str().into(),
                        summary: summary.into(),
                        status: status.into(),
                        detail: detail.into(),
                        retry: editable && item.state.retryable(),
                        removable: editable,
                        review: editable && self.reviews.contains_key(&item.plan.spec.output),
                    }
                })
                .collect::<Vec<_>>(),
        ))
    }

    pub(super) fn queue_conflict(&self) -> (i32, &str) {
        self.queue
            .items
            .iter()
            .enumerate()
            .find(|(_, item)| item.state == ItemState::NeedsOverwrite)
            .map_or((-1, ""), |(index, item)| {
                (index as i32, item.plan.spec.output.as_str())
            })
    }

    pub(super) fn queue_notice(&self) -> &str {
        &self.queue.notice
    }

    pub(super) fn queue_has_pending(&self) -> bool {
        self.queue
            .items
            .iter()
            .any(|item| item.state == ItemState::Pending)
    }
}

pub(super) fn output_identity(path: &Path) -> PathBuf {
    match path.parent().zip(path.file_name()) {
        Some((parent, name)) => std::fs::canonicalize(parent)
            .map_or_else(|_| path.to_owned(), |parent| parent.join(name)),
        None => path.to_owned(),
    }
}

pub(super) fn same_output(first: &Path, second: &Path) -> bool {
    if cfg!(windows) {
        first.to_string_lossy().to_lowercase() == second.to_string_lossy().to_lowercase()
    } else {
        first == second
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_output_uses_a_canonical_folder_even_before_file_exists() {
        let folder = std::env::temp_dir();
        let first = output_identity(&folder.join(".").join("kimi-15.mp4"));
        let second = output_identity(&folder.join("kimi-15.mp4"));
        assert!(same_output(&first, &second));
        assert!(!same_output(&first, &folder.join("other.mp4")));
    }

    #[cfg(windows)]
    #[test]
    fn queued_output_detects_windows_case_collisions() {
        assert!(same_output(
            Path::new(r"E:\test\CUT.mp4"),
            Path::new(r"E:\test\cut.mp4")
        ));
    }

    #[test]
    fn only_unfinished_terminal_items_can_retry() {
        assert!(ItemState::Failed("encoder stopped".into()).retryable());
        assert!(ItemState::Skipped.retryable());
        assert!(ItemState::Cancelled.retryable());
        assert!(!ItemState::Pending.retryable());
        assert!(!ItemState::NeedsOverwrite.retryable());
        assert!(!ItemState::Running.retryable());
        assert!(!ItemState::Done.retryable());
    }
}
