// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automation requests for the project on screen, serialized with local input.

use super::{Studio, same_folder};
use crate::host::{Shell, project_epoch};
use concat_api::{ApiError, ErrorCode, Reply, SessionOp};
use slint::ComponentHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

// A detached old server may still have work queued when Automation restarts.
static SERVICE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn handler() -> impl Fn(&str, SessionOp) -> Result<Reply, ApiError> + Send {
    let service = SERVICE.fetch_add(1, Ordering::AcqRel) + 1;
    move |path, op| {
        dispatch(move |studio| service == SERVICE.load(Ordering::Acquire) && studio.host.server.is_some(), path, op, false)
    }
}

// The chat worker owns a private listener, independent of the Automation switch.
// A queued call must still belong to a live chat when the UI receives it.
#[cfg(windows)]
pub(crate) fn chat_handler(
    live: std::sync::Weak<()>,
) -> impl Fn(&str, SessionOp) -> Result<Reply, ApiError> + Send {
    move |path, op| {
        let live = live.clone();
        dispatch(move |_| live.upgrade().is_some(), path, op, true)
    }
}

/// Called from the Automation worker. A rendezvous before execution means a
/// timed-out request cannot edit the project later, after a modal dialog closes.
fn dispatch(
    current: impl FnOnce(&Studio) -> bool + Send + 'static,
    path: &str,
    op: SessionOp,
    _chat: bool,
) -> Result<Reply, ApiError> {
    let epoch = project_epoch();
    let path = path.to_owned();
    let (start, ready) = mpsc::sync_channel(0);
    let (answer, result) = mpsc::channel();
    slint::invoke_from_event_loop(move || {
        if start.send(()).is_err() {
            return;
        }
        Shell::with(|shell, app| {
            let mut frame = None;
            let reply = (|| {
                let mut studio = shell.studio.try_borrow_mut().map_err(|_| {
                    ApiError::new(ErrorCode::Busy, "the window is processing another edit")
                })?;
                if !current(&studio) {
                    return Err(ApiError::new(
                        ErrorCode::Busy,
                        "the automation service restarted",
                    ));
                }
                if epoch != project_epoch() {
                    return Err(ApiError::new(
                        ErrorCode::NotOpen,
                        "the window changed projects",
                    ));
                }
                let revision = studio.edit_revision();
                let saving = matches!(op, SessionOp::Save(_));
                let editing = matches!(
                    op,
                    SessionOp::Apply(_)
                        | SessionOp::Autoedit(..)
                        | SessionOp::Voiceover(..)
                        | SessionOp::SetVideo(_)
                        | SessionOp::Undo
                        | SessionOp::Redo
                );
                #[cfg(windows)]
                if _chat && (editing || saving) {
                    let chat = app.global::<crate::ui::CodexChat>();
                    if chat.get_running() && chat.get_script_turn() {
                        return Err(ApiError::new(ErrorCode::Busy, "preview only: waiting for manual adoption"));
                    }
                }
                // Exclude pending manual inspector edits from the tool's delta.
                #[cfg(windows)]
                let before = if _chat && editing && studio.session.as_ref().is_some_and(|s| same_folder(s.path(), &path)) {
                    studio.flush_commit();
                    studio.session.as_ref().map(|s| s.base_project().clone())
                } else { None };
                let response = studio.window_operation(&path, op);
                #[cfg(windows)]
                if let (Some(before), Some(session)) = (before, studio.session.as_ref()) {
                    if response.is_ok() {
                        crate::codex_chat::activity::edited(session.path(), &before, session.base_project());
                    }
                }
                if editing && response.is_ok() && revision != studio.edit_revision() {
                    let (published, wait) = mpsc::channel();
                    studio.monitor.edit_frame = Some((studio.edit_revision(), published));
                    frame = Some(wait);
                }
                // Even a read can settle a pending inspector commit.
                if revision != studio.edit_revision() || saving {
                    studio.refresh_art();
                    drop(studio);
                    shell.studio.borrow().publish(&app, &shell.models);
                    app.window().request_redraw();
                }
                response
            })();
            let _ = answer.send((reply, frame));
        });
    })
    .map_err(|_| ApiError::failed("the window event loop has stopped"))?;
    ready
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| ApiError::new(ErrorCode::Busy, "the window did not start the request"))?;
    let (reply, frame) = result
        .recv()
        .map_err(|_| ApiError::failed("the window closed"))?;
    // Only the API worker waits. Do not turn an already committed edit into
    // a retryable failure if a decoder stalls or the project closes.
    if let Some(wait) = frame
        && matches!(
            wait.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    {
        log::warn!("automation: edit applied but preview is still pending");
    }
    reply
}

impl Studio {
    /// An older in-flight frame must not acknowledge the new edit.
    pub(crate) fn publish_edit_frame(&mut self, revision: u64, app: &crate::ui::App) {
        if let Some((_, signal)) = self
            .monitor
            .edit_frame
            .take_if(|(target, _)| revision >= *target)
        {
            self.publish_frame(app);
            app.window().request_redraw();
            let _ = signal.send(());
        }
    }

    fn window_operation(&mut self, path: &str, op: SessionOp) -> Result<Reply, ApiError> {
        let closed = || ApiError::new(ErrorCode::NotOpen, "this project is no longer on screen");
        if !self
            .session
            .as_ref()
            .is_some_and(|s| same_folder(s.path(), path))
        {
            return Err(closed());
        }
        // The inspector holds a short debounce timer. Land its command on
        // the same stack before a read, undo or subsequent automation edit.
        self.flush_commit();
        if self.echo.is_some() && !matches!(op, SessionOp::View | SessionOp::Document) {
            return Err(ApiError::new(
                ErrorCode::Busy,
                "finish the current gesture first",
            ));
        }
        match op {
            SessionOp::View | SessionOp::Document => {
                op.execute(self.session.as_mut().ok_or_else(closed)?)
            }
            SessionOp::Undo | SessionOp::Redo => {
                if matches!(op, SessionOp::Undo) {
                    self.undo_base();
                } else {
                    self.redo_base();
                }
                SessionOp::View.execute(self.session.as_mut().ok_or_else(closed)?)
            }
            SessionOp::Save(_) => {
                let session = self.session.as_mut().ok_or_else(closed)?;
                let saved = op.execute(session)?;
                self.project_name = session.settings().name;
                self.autosave.stop();
                self.pending_cut = None;
                self.dirty = false;
                Ok(saved)
            }
            SessionOp::Apply(_) | SessionOp::Autoedit(..) | SessionOp::Voiceover(..) | SessionOp::SetVideo(_) => {
                self.end_burst();
                self.last_commit = None;
                let session = self.session.as_mut().ok_or_else(closed)?;
                let source = matches!(op, SessionOp::Autoedit(..))
                    .then(|| Box::new(session.project().clone()));
                let before = session.video().color_space;
                let reply = op.execute(session)?;
                let after = session.video().color_space;
                if let Some(source) = source {
                    self.hold_cut_until_save(source, self.dirty);
                }
                // This is the native invalidation path. It retains surviving
                // selections and refreshes the preview at the existing playhead.
                self.after_change();
                self.tell_of_hdr(before, after);
                Ok(reply)
            }
        }
    }
}
