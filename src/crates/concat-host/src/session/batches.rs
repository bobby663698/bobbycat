// SPDX-License-Identifier: AGPL-3.0-or-later

//! A selection can change ordinary fields and protected rows in the same
//! gesture. Track only the boundary between those edits, never a second
//! copy of the editor history. Reopened rows retain individual Restore.

use super::{Command, Session};
use concat_project::model::Clip;
use serde_json::Value;

struct Batch {
    start: usize,
    count: usize,
    before: usize,
    native: bool,
    prior_manual: bool,
}

impl Batch {
    fn after(&self) -> usize {
        self.before + usize::from(self.native)
    }
}

#[derive(Default)]
pub(super) struct Batches {
    step: usize,
    gesture: Option<String>,
    applied: Vec<Batch>,
    undone: Vec<(Batch, Vec<Value>)>,
    // A new manual branch cannot replay the abandoned command half.
    redo_until: Option<usize>,
}

impl Batches {
    pub(super) fn native_edit(&mut self, gesture: Option<&str>) {
        if gesture.is_none() || gesture != self.gesture.as_deref() {
            self.step += 1;
        }
        self.gesture = gesture.map(str::to_owned);
        self.undone.clear();
        self.redo_until = None;
    }

    pub(super) fn allows_native_redo(&self) -> bool {
        self.redo_until.is_none_or(|stop| self.step < stop)
    }

    pub(super) fn end_gesture(&mut self) {
        self.gesture = None;
    }

    pub(super) fn ends_at(&self, index: usize) -> bool {
        self.applied
            .last()
            .is_some_and(|batch| batch.start + batch.count == index)
    }

    pub(super) fn manual_on_top(&self, count: usize, fallback: bool) -> bool {
        match self.applied.last() {
            Some(batch) if batch.start + batch.count == count => batch.after() == self.step,
            _ => fallback && count > 0,
        }
    }

    pub(super) fn manual_edit(&mut self) {
        if self.undone.iter().any(|(batch, _)| batch.native) {
            self.redo_until = Some(self.step);
        }
        self.undone.clear();
    }

    pub(super) fn remove(&mut self, index: usize) {
        self.manual_edit();
        self.applied.retain_mut(|batch| {
            if index < batch.start {
                batch.start -= 1;
            } else if index < batch.start + batch.count {
                batch.count -= 1;
            }
            batch.count > 0
        });
    }

    pub(super) fn undo_native(&mut self) {
        self.end_gesture();
        self.step = self.step.saturating_sub(1);
        // An explicit base-only undo (e.g. MCP) never deletes manual rows.
        self.applied.retain(|batch| batch.after() <= self.step);
    }

    pub(super) fn redo_native(&mut self) {
        self.end_gesture();
        self.step += 1;
        self.undone.retain(|(batch, _)| batch.before >= self.step);
    }
}

impl Session {
    /// Validate every correction before applying the ordinary command part.
    /// A rejected batch must leave both the timeline and its overlays intact.
    pub fn apply_manual_batch(
        &mut self,
        edits: &[Clip],
        commands: Vec<Command>,
    ) -> Result<bool, String> {
        let rows = self.manual_batch_rows(edits)?;
        let native = !commands.is_empty()
            && self
                .editor
                .apply(Command::Batch { commands })
                .map_err(|error| error.to_string())?
                .applied;
        if rows.is_empty() && !native {
            return Ok(false);
        }
        let step = self.batches.step;
        if native {
            self.batches.native_edit(None);
        } else {
            self.end_gesture();
            self.batches.manual_edit();
        }
        if rows.len() > 1 || (native && !rows.is_empty()) {
            self.batches.applied.push(Batch {
                start: self.overrides.len(),
                count: rows.len(),
                before: step,
                native,
                prior_manual: self.manual_last,
            });
        }
        self.manual_last = !rows.is_empty();
        self.overrides.extend(rows);
        self.refresh_overrides();
        Ok(true)
    }

    fn manual_batch_rows(&self, edits: &[Clip]) -> Result<Vec<Value>, String> {
        let mut rows = Vec::new();
        for edit in edits {
            let before = self.project().active().clip(&edit.id)
                .ok_or_else(|| format!("元素找不到，未写入手改 · {}", edit.id))?;
            if let Some(row) = concat_project::overrides::between(before, edit) {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// The visible result of the same native/manual batch, using the live
    /// editor's ID mint without committing either part.
    pub fn preview_manual_batch(
        &self, edits: &[Clip], commands: Vec<Command>,
    ) -> Result<concat_project::model::Project, String> {
        let mut rows = self.overrides.clone();
        rows.extend(self.manual_batch_rows(edits)?);
        let scratch = self.editor.preview_command(Command::Batch { commands })
            .map_err(|error| error.to_string())?;
        Ok(concat_project::overrides::project(&scratch, &rows))
    }

    /// Undo only a batch at the current tip, leaving later edits to normal undo.
    pub fn undo_manual_batch(&mut self) -> bool {
        let Some(batch) = self.batches.applied.last() else {
            return false;
        };
        if batch.after() != self.batches.step
            || batch.start + batch.count != self.overrides.len()
            || (batch.native && !self.editor.undo())
        {
            return false;
        }
        let batch = self.batches.applied.pop().unwrap();
        self.batches.step = batch.before;
        self.end_gesture();
        self.manual_last = batch.prior_manual;
        let rows = self.overrides.split_off(batch.start);
        self.batches.undone.push((batch, rows));
        self.refresh_overrides();
        true
    }

    fn batch_due(&self) -> bool {
        self.batches.undone.last().is_some_and(|(batch, _)| {
            batch.before == self.batches.step && batch.start == self.overrides.len()
        })
    }

    /// Include a pure protected-row batch even when Editor has no redo step.
    pub fn can_redo_edit(&self) -> bool {
        self.batch_due() || self.can_redo()
    }

    /// Replay the recorded rows, without recalculating values or reissuing commands.
    pub fn redo_edit(&mut self) -> bool {
        if !self.batch_due() {
            if !self.can_redo_edit() {
                return false;
            }
            self.redo();
            return true;
        }
        if self.batches.undone.last().unwrap().0.native && !self.editor.redo() {
            return false;
        }
        let (batch, rows) = self.batches.undone.pop().unwrap();
        self.batches.step = batch.after();
        self.end_gesture();
        self.batches.applied.push(batch);
        self.overrides.extend(rows);
        self.manual_last = true;
        self.refresh_overrides();
        true
    }
}
