// SPDX-License-Identifier: AGPL-3.0-or-later
//! Single UI-thread journal for the turn log, project changes and Markdown audit.

use super::{
    change::{self, Delta, Slot},
    privacy,
};
use crate::ui::{App, CodexChat, CodexChatMessage};
use concat_project::{Command, Project};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

thread_local! { static BOOK: RefCell<Journal> = RefCell::new(Journal::default()); }

#[derive(Default)]
struct Journal {
    path: String,
    file: PathBuf,
    entries: Vec<Entry>,
    pending: VecDeque<Vec<Delta>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    time: String,
    thread: String,
    turn: String,
    id: String,
    method: String,
    kind: String,
    name: String,
    args: String,
    status: i32,
    icon: String,
    clip: String,
    summary: String,
    changes: Vec<Delta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script: Option<super::delivery::Pending>,
}

fn append(path: &Path, line: &str) -> std::io::Result<()> {
    if path.is_symlink() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{line}")
}

fn describe(slot: &Slot) -> String {
    match slot {
        Slot::Absent => "不存在".into(),
        Slot::Value(v) => privacy::clean("", v).to_string(),
    }
}

impl Entry {
    fn call(&self) -> bool {
        self.kind == "act" && self.method == "item/completed"
    }
    fn values(&self) -> String {
        self.changes
            .iter()
            .map(|d| {
                format!(
                    "{}\n改前 {}\n改后 {}",
                    d.path.join("."),
                    describe(&d.before),
                    describe(&d.after)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn markdown(&self) -> String {
        let body = if self.changes.is_empty() {
            "改前 — · 改后 —".into()
        } else {
            self.values()
        };
        let line = format!(
            "{} · {} · 参数 {} · {} · {}",
            self.time, self.name, self.args, self.summary, body
        );
        // Indent as literal Markdown, including user-supplied title text.
        format!(
            "    {}",
            line.replace(['\r', '\n'], " ")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        )
    }
}

pub(crate) fn project(app: &App, path: Option<&str>, data: &Path) {
    let path = path.unwrap_or_default();
    BOOK.with_borrow_mut(|book| {
        if book.path == path {
            return;
        }
        let folder = data.join("ai-journal");
        let file = folder.join(format!(
            "{:x}.jsonl",
            Sha256::digest(path.to_lowercase().as_bytes())
        ));
        let entries = fs::File::open(&file)
            .ok()
            .map(|f| {
                BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .filter_map(|line| serde_json::from_str(&line).ok())
                    .collect()
            })
            .unwrap_or_default();
        *book = Journal {
            path: path.into(),
            file,
            entries,
            pending: VecDeque::new(),
        };
        let ui = app.global::<CodexChat>();
        ui.set_journal_hint("".into());
        ui.set_script_status("".into());
        ui.set_log_page(0);
        book.refresh(&ui);
    });
    restore_audio(&app.global::<CodexChat>());
}

// A local receipt is scoped to this project's journal, Codex thread and exact turn/item.
pub(super) fn restore_audio(ui: &CodexChat) {
    let model = ui.get_messages();
    let Some(rows) = model.as_any().downcast_ref::<VecModel<CodexChatMessage>>() else { return; };
    let thread = ui.get_thread_id();
    BOOK.with_borrow(|book| {
        let saved: std::collections::HashMap<_, _> = book.entries.iter()
            .filter(|e| e.method == "local/pauses" && e.thread == thread.as_str())
            .map(|e| (e.id.as_str(), e)).collect();
        for i in 0..rows.row_count() {
            let Some(mut frame) = rows.row_data(i).filter(|row| !row.audio_id.is_empty()) else { continue; };
            let entry = saved.get(frame.audio_id.as_str());
            frame.audio_detail = entry.map_or("", |e| e.args.as_str()).into();
            frame.clip_id = entry.map_or("", |e| e.clip.as_str()).into();
            rows.set_row_data(i, frame);
        }
    });
}

pub(crate) fn edited(path: &str, before: &Project, after: &Project) {
    BOOK.with_borrow_mut(|book| {
        if path == book.path {
            book.pending.push_back(change::between(before, after));
        }
    });
}

pub(super) fn writes_project(tool: &str) -> bool {
    matches!(
        tool,
        "autoedit_apply"
            | "voiceover_translate"
            | "captions_add"
            | "clip_add"
            | "clip_frame"
            | "clip_masks"
            | "clip_speed"
            | "clip_stabilize"
            | "clip_transform"
            | "clip_trim"
            | "clip_update"
            | "clips_add_sequence"
            | "clips_move"
            | "clips_remove"
            | "clips_split"
            | "edit_apply"
            | "edit_undo"
            | "edit_redo"
            | "effect_key_set"
            | "effect_layer_add"
            | "keyframe_clear"
            | "keyframe_set"
            | "mask_key_set"
            | "media_import"
            | "project_set_video"
            | "timeline_background"
            | "timeline_linkage"
            | "title_add"
            | "title_clear_word_styles"
            | "title_style_words"
            | "track_add"
    )
}

pub(super) fn record(
    ui: &CodexChat,
    thread: &str,
    turn: &str,
    method: &str,
    row: &CodexChatMessage,
    editor: bool,
) {
    BOOK.with_borrow_mut(|book| {
        if book.file.as_os_str().is_empty() {
            return;
        }
        if method == "turn/start" {
            book.pending.clear();
            ui.set_journal_hint("".into());
        }
        let mut event = Entry {
            time: concat_log::timestamp(std::time::SystemTime::now()),
            thread: thread.into(),
            turn: turn.into(),
            method: method.into(),
            id: row.item_id.to_string(),
            kind: row.kind.to_string(),
            name: privacy::text(&row.text),
            args: row.detail.to_string(),
            status: row.status,
            icon: row.icon.to_string(),
            clip: row.clip_id.to_string(),
            changes: vec![],
            script: None,
            summary: String::new(),
        };
        if event.call() {
            if book
                .entries
                .iter()
                .rev()
                .any(|e| e.call() && e.thread == thread && e.turn == turn && e.id == event.id)
            {
                return;
            }
            let writing = editor && writes_project(&event.name);
            let snapshot = if writing && row.status == 1 {
                // Several tools may finish together. Match the edited clip when
                // the reply or arguments identify it; otherwise use window order.
                let index = if event.clip.is_empty() {
                    Some(0)
                } else {
                    book.pending
                        .iter()
                        .position(|deltas| {
                            deltas.iter().any(|d| {
                                d.path
                                    .windows(2)
                                    .any(|p| p[0] == "clips" && p[1] == event.clip)
                            })
                        })
                        .or_else(|| (book.pending.len() == 1).then_some(0))
                };
                index.and_then(|i| book.pending.remove(i))
            } else {
                None
            };
            event.summary = match (row.status, snapshot) {
                (2, _) => "调用失败 · 无已确认改动".into(),
                (3, _) => "调用中断 · 未确认".into(),
                (_, Some(delta)) if !delta.is_empty() => {
                    if let Some(id) = delta.iter().find_map(|d| {
                        d.path
                            .windows(2)
                            .find(|p| p[0] == "clips")
                            .map(|p| p[1].clone())
                    }) {
                        event.clip = id;
                    }
                    let msg = format!("{} 处改动 · {}", delta.len(), delta[0].path.join("."));
                    event.changes = delta;
                    msg
                }
                (_, Some(_)) => "工程值未改变".into(),
                (_, None) if writing || !editor => "当前窗口无可核对的改动".into(),
                _ if event.name == "project_save" => "保存工程".into(),
                _ if event.name.starts_with("export_") => "导出任务 · 未改时间线".into(),
                _ => "未改当前时间线".into(),
            };
        }
        book.push(ui, event);
    });
}


pub(super) fn pending(thread: &str) -> Option<super::delivery::Pending> {
    BOOK.with_borrow(|book| {
        book.entries
            .iter()
            .rev()
            .find(|e| {
                e.thread == thread
                    && e.id == "bobbycat-script"
                    && matches!(
                        e.method.as_str(),
                        "script/received" | "script/discarded" | "item/completed"
                    )
            })
            .and_then(|event| event.script.clone())
    })
}

/// Store the proposal only in the private per-project journal. Only the final
/// adoption has an edit delta, so it alone reaches the Markdown audit.
pub(crate) fn script(
    pending: &super::delivery::Pending,
    method: &str,
    label: String,
    edit: Option<(&Project, &Project)>,
) {
    crate::host::Shell::with(|_, app| {
        let ui = app.global::<CodexChat>();
        let changes = edit
            .map(|(before, after)| change::between(before, after))
            .unwrap_or_default();
        let clip = changes
            .iter()
            .find_map(|delta| {
                delta
                    .path
                    .windows(2)
                    .find(|p| p[0] == "clips")
                    .map(|p| p[1].clone())
            })
            .unwrap_or_default();
        let adopted = method == "item/completed";
        let event = Entry {
            time: concat_log::timestamp(std::time::SystemTime::now()),
            thread: pending.thread.clone(),
            turn: pending.turn.clone(),
            id: "bobbycat-script".into(),
            method: method.into(),
            kind: if adopted { "act" } else { "notice" }.into(),
            name: label.clone(),
            args: String::new(),
            status: 1,
            icon: "edit".into(),
            clip,
            summary: if adopted {
                format!("{} 处改动", changes.len())
            } else {
                String::new()
            },
            changes,
            script: (method == "script/received").then(|| pending.clone()),
        };
        BOOK.with_borrow_mut(|book| book.push(&ui, event));
        ui.set_script_status(label.into());
    });
}

const PAGE: usize = 24;
impl Journal {
    fn push(&mut self, ui: &CodexChat, event: Entry) {
        let result = fs::create_dir_all(self.file.parent().unwrap()).and_then(|_| {
            append(&self.file, &serde_json::to_string(&event)?)?;
            if event.call() || event.method == "change/revert" {
                let folder = if self.path.is_empty() {
                    self.file.parent().unwrap()
                } else {
                    Path::new(&self.path)
                };
                append(&folder.join("ai-changes.md"), &event.markdown())?;
            }
            Ok(())
        });
        if let Err(e) = result {
            ui.set_journal_hint("记录写入失败，请检查目录权限与磁盘空间".into());
            log::warn!("Codex activity persistence failed: {e}");
        }
        self.entries.push(event);
        if ui.get_pane() != 0 {
            self.refresh(ui);
        }
    }

    fn refresh(&self, ui: &CodexChat) {
        let thread = ui.get_thread_id();
        let changes = ui.get_pane() == 2;
        let tab = ui.get_log_tab();
        let page = ui.get_log_page().max(0) as usize;
        let mut seen = std::collections::HashSet::new();
        let mut rows = vec![];
        for (i, e) in self.entries.iter().enumerate().rev() {
            if changes {
                if !e.call() && e.method != "change/revert" {
                    continue;
                }
            } else {
                if e.thread != thread.as_str() {
                    continue;
                }
                match tab {
                    0 if e.kind != "act" || !seen.insert((&e.turn, &e.id)) => continue,
                    1 if e.method != "turn/start" => continue,
                    2 if e.method == "turn/start" => continue,
                    _ => {}
                }
            }
            if rows.len() >= (page + 1) * PAGE + 1 {
                break;
            }
            rows.push((i, e));
        }
        ui.set_more_log(rows.len() > (page + 1) * PAGE);
        let display: Vec<_> = rows
            .into_iter()
            .skip(page * PAGE)
            .take(PAGE)
            .map(|(i, e)| {
                let mut info = if changes {
                    e.summary.clone()
                } else {
                    format!("{} · {}", e.method, e.kind)
                };
                if !e.args.is_empty() {
                    info.push_str(&format!("\n{}", e.args));
                }
                if changes && !e.changes.is_empty() {
                    info.push_str(&format!("\n{}", e.values()));
                }
                if !changes {
                    info.push_str(&format!("\nthreadId {}", e.thread));
                    if !e.turn.is_empty() {
                        info.push_str(&format!("\nturnId {}", e.turn));
                    }
                    if !e.id.is_empty() {
                        info.push_str(&format!("\nitemId {}", e.id));
                    }
                }
                let undone = changes
                    && self.entries[i + 1..].iter().any(|x| {
                        x.method == "change/revert"
                            && x.id == e.id
                            && x.turn == e.turn
                            && x.thread == e.thread
                    });
                CodexChatMessage {
                    item_id: i.to_string().into(),
                    kind: e.kind.as_str().into(),
                    text: if e.kind == "thought" {
                        "思考状态".into()
                    } else if e.name == "userMessage" {
                        "用户消息".into()
                    } else if e.kind == "text" {
                        "回复".into()
                    } else {
                        e.name.as_str().into()
                    },
                    detail: info.into(),
                    stamp: e.time.as_str().into(),
                    status: e.status,
                    icon: e.icon.as_str().into(),
                    clip_id: e.clip.as_str().into(),
                    can_revert: changes && !undone && !e.changes.is_empty(),
                    reverted: undone,
                    ..Default::default()
                }
            })
            .collect();
        ui.set_log_rows(ModelRc::new(VecModel::from(display)));
    }
}

pub(super) fn refresh(ui: &CodexChat) {
    ui.set_log_page(0);
    ui.set_opened_group("".into());
    BOOK.with_borrow(|book| book.refresh(ui));
}

pub(super) fn bind(ui: &CodexChat) {
    ui.on_log_view(|pane, tab, page| {
        crate::host::Shell::with(|_, app| {
            let ui = app.global::<CodexChat>();
            ui.set_pane(pane);
            ui.set_log_tab(tab);
            ui.set_log_page(page.max(0));
            BOOK.with_borrow(|book| book.refresh(&ui));
        });
    });
    ui.on_change_action(|index, revert| {
        crate::host::Shell::with(|shell, app| {
            let ui = app.global::<CodexChat>();
            if ui.get_running() || ui.get_switching() {
                return;
            }
            let mut studio = shell.studio.borrow_mut();
            if studio.echo.is_some() || studio.voiceover.recording() {
                ui.set_journal_hint("请先完成当前编辑或录音".into());
                return;
            }
            studio.flush_commit();
            let Some(session) = studio.session.as_ref() else {
                return;
            };
            let action = BOOK.with_borrow(|book| {
                let e = if let Ok(i) = index.parse::<usize>() {
                    book.entries.get(i)?
                } else if !revert {
                    book.entries.iter().rev().find(|e| e.method == "local/pauses"
                        && e.thread == ui.get_thread_id().as_str() && e.id == index.as_str() && e.status == 1)?
                } else {
                    return None;
                };
                if book.path != session.path() {
                    return None;
                }
                if !revert {
                    return Some((e.clip.clone(), None));
                }
                if e.changes.is_empty() || !e.call() {
                    return None;
                }
                let restored = change::inverse(session.base_project(), &e.changes)?;
                let entry = Entry {
                    time: concat_log::timestamp(std::time::SystemTime::now()),
                    thread: e.thread.clone(),
                    turn: e.turn.clone(),
                    id: e.id.clone(),
                    method: "change/revert".into(),
                    kind: "notice".into(),
                    name: format!("已撤销 {}", e.name),
                    icon: "undo".into(),
                    args: String::new(),
                    status: 1,
                    clip: String::new(),
                    summary: "已单独还原此项".into(),
                    script: None,
                    changes: vec![],
                };
                Some((String::new(), Some((restored, entry))))
            });
            let Some((clip, inverse)) = action else {
                ui.set_journal_hint("片段或关联字段已更改，未覆盖后续编辑".into());
                return;
            };
            if let Some((restored, entry)) = inverse {
                let revision = studio.edit_revision();
                studio.apply(Command::RevertAiEdit {
                    restored: Box::new(restored),
                });
                if studio.edit_revision() == revision {
                    ui.set_journal_hint("工程未改变".into());
                    return;
                }
                ui.set_journal_hint("已单独撤销，保留其他编辑".into());
                log::info!(
                    "Codex activity reverted item={} tool={}",
                    entry.id,
                    entry.name
                );
                BOOK.with_borrow_mut(|book| book.push(&ui, entry));
            } else if let Some(time) = studio.clip(&clip).map(|c| c.start as f32) {
                studio.end_audition();
                studio.pause();
                studio.seek(time);
                studio.selection = vec![clip.clone()];
                ui.set_journal_hint(format!("已定位到片段 {clip} · {time:.2} 秒").into());
                log::info!("Codex activity selected clip={clip} time={time}");
            } else {
                ui.set_journal_hint("当前时间线上找不到该片段".into());
                return;
            }
            studio.refresh_art();
            drop(studio);
            shell.studio.borrow().publish(&app, &shell.models);
            app.window().request_redraw();
        });
    });
}
