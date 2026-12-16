// SPDX-License-Identifier: AGPL-3.0-or-later
//! Customer comments stay outside project edits. Replies can be reopened or
//! handed back as the same local JSON format; no online service is assumed.

use super::{EditorialData, EditorialReviewAction as Action, EditorialReviewRow, Studio, review};
use crate::{format::frames_timecode, host, platform};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use slint::{ModelRc, VecModel};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

#[derive(Clone, Serialize, Deserialize)]
struct Note {
    time: Value,
    comment: String,
    #[serde(default)]
    reply: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    id: String,
    #[serde(skip)]
    at: f64,
}

#[derive(Default)]
pub(super) struct Feedback {
    by_timeline: BTreeMap<String, Vec<Note>>,
    message: String,
}

fn parse(data: &[u8], fps: f32) -> Result<Vec<Note>, String> {
    let mut rows: Vec<Note> =
        serde_json::from_slice(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data))
            .map_err(|e| format!("意见 JSON 格式错误 · {e}"))?;
    if !(1..=500).contains(&rows.len()) {
        return Err("每次请导入 1–500 条意见".into());
    }
    for (n, row) in rows.iter_mut().enumerate() {
        row.at = row
            .time
            .as_f64()
            .or_else(|| row.time.as_str().and_then(|t| review::seconds(t, fps)))
            .filter(|at| at.is_finite() && *at >= 0.)
            .ok_or_else(|| format!("第 {} 条时间码无效", n + 1))?;
        if row.comment.trim().is_empty() {
            return Err(format!("第 {} 条缺少意见正文", n + 1));
        }
    }
    Ok(rows)
}

fn read(path: &Path, fps: f32) -> Result<Vec<Note>, String> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > LIMIT {
        return Err("意见文件超过 2 MB，请分批导入".into());
    }
    parse(&data, fps)
}

fn write(path: &Path, rows: &[Note]) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(rows).map_err(|e| e.to_string())?;
    if data.len() > 2 * 1024 * 1024 {
        return Err("回复过长，请缩短后再导出".into());
    }
    let mut file =
        std::fs::File::create_new(path).map_err(|e| format!("请选择新的回复文件名 · {e}"))?;
    file.write_all(&data)
        .and_then(|_| file.sync_data())
        .map_err(|e| e.to_string())
}

impl Feedback {
    fn merge(&mut self, timeline: String, rows: Vec<Note>) -> Result<usize, String> {
        let notes = self.by_timeline.entry(timeline).or_default();
        let mut fresh = Vec::new();
        for row in rows {
            if !notes.iter().chain(&fresh).any(|n| {
                n.id == row.id
                    && n.comment == row.comment
                    && n.at == row.at
                    && n.author == row.author
            }) {
                fresh.push(row);
            }
        }
        if notes.len() + fresh.len() > 500 {
            return Err("同一时间线最多处理 500 条意见".into());
        }
        let count = fresh.len();
        notes.extend(fresh);
        Ok(count)
    }

    pub(super) fn publish(&self, studio: &Studio, data: &mut EditorialData) {
        data.feedback_status = self.message.as_str().into();
        let Some(notes) = self.by_timeline.get(&studio.timeline().id) else {
            return;
        };
        let rows: Vec<_> = notes
            .iter()
            .enumerate()
            .map(|(i, n)| EditorialReviewRow {
                id: i.to_string().into(),
                range: frames_timecode(n.at as f32, studio.frame_rate()).into(),
                label: format!(
                    "{}  {}",
                    if n.reply.is_empty() {
                        "待处理"
                    } else {
                        "已回复"
                    },
                    n.author
                )
                .into(),
                context: n.comment.as_str().into(),
                suggestion: n.reply.as_str().into(),
                ..EditorialReviewRow::default()
            })
            .collect();
        data.feedback_rows = ModelRc::new(VecModel::from(rows));
    }
}

pub(super) fn handle(studio: &mut Studio, input: &str, action: Action) -> bool {
    let timeline = studio.timeline().id.clone();
    let epoch = host::project_epoch();
    match action {
        Action::FeedbackImport => {
            host::after_dialog(
                || {
                    platform::pick_files("导入客户意见", Some(("JSON", &["json"])))?
                        .into_iter()
                        .next()
                },
                move |s, _, _, path| {
                    if host::project_epoch() != epoch || s.timeline().id != timeline {
                        return;
                    }
                    let result = read(&path, s.frame_rate())
                        .and_then(|rows| s.editorial.feedback.merge(timeline, rows));
                    s.editorial.feedback.message = match result {
                        Ok(n) => {
                            format!("已加入 {n} 条，重复项保留已有回复。关闭项目之前请导出回复。")
                        }
                        Err(e) => e,
                    };
                },
            );
        }
        Action::FeedbackExport => {
            let Some(session) = studio.session.as_ref() else {
                return true;
            };
            let folder = std::path::PathBuf::from(session.path());
            host::after_dialog(
                move || {
                    platform::save_file(
                        "导出客户回复",
                        &folder,
                        "审片回复.json",
                        ("JSON", &["json"]),
                    )
                },
                move |s, _, _, path| {
                    if host::project_epoch() != epoch || s.timeline().id != timeline {
                        return;
                    }
                    let feedback = &mut s.editorial.feedback;
                    let Some(rows) = feedback.by_timeline.get(&timeline) else {
                        return;
                    };
                    feedback.message = match write(&path, rows) {
                        Ok(()) => format!(
                            "已写出 {} 条，待处理 {} 条",
                            rows.len(),
                            rows.iter().filter(|n| n.reply.is_empty()).count()
                        ),
                        Err(e) => e,
                    }
                },
            );
        }
        Action::FeedbackReply
        | Action::FeedbackReopen
        | Action::FeedbackJump
        | Action::FeedbackPair => {
            let (key, answer) = input.split_once('|').unwrap_or((input, ""));
            let Some(note) = key.parse::<usize>().ok().and_then(|i| {
                studio
                    .editorial
                    .feedback
                    .by_timeline
                    .get_mut(&timeline)?
                    .get_mut(i)
            }) else {
                return true;
            };
            let at = note.at;
            match action {
                Action::FeedbackReply => {
                    if answer.trim().is_empty() {
                        studio.editorial.feedback.message = "请填写处理说明".into();
                    } else {
                        note.reply = answer.trim().to_owned();
                        studio.editorial.feedback.message =
                            "已处理，导出回复后可在下次审片时重新导入".into();
                    }
                }
                Action::FeedbackReopen => {
                    note.reply.clear();
                    studio.editorial.feedback.message = "已改回待处理".into();
                }
                Action::FeedbackJump => {
                    if at >= studio.timeline().duration() {
                        studio.editorial.feedback.message = "该时间已超出当前版本范围".into();
                    } else {
                        review::jump(studio, at);
                    }
                }
                Action::FeedbackPair => review::pick_compare(studio, Some(at)),
                _ => {}
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_keeps_replies_isolates_timelines_and_round_trips() {
        let input = r#"[{"time":"00:00:03:15","comment":"修改标题","author":"甲"},{"time":1,"comment":"请删镜头"}]"#;
        let mut f = Feedback::default();
        let rows = parse(input.as_bytes(), 30.).unwrap();
        assert_eq!(rows[0].at, 3.5);
        assert_eq!(f.merge("a".into(), rows.clone()).unwrap(), 2);
        f.by_timeline.get_mut("a").unwrap()[0].reply = "已调整 | 请核对".into();
        assert_eq!(f.merge("a".into(), rows.clone()).unwrap(), 0);
        assert_eq!(f.merge("b".into(), rows).unwrap(), 2);
        assert!(f.by_timeline["b"][0].reply.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reply.json");
        write(&path, &f.by_timeline["a"]).unwrap();
        assert!(write(&path, &[]).is_err());
        let got = read(&path, 30.).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].reply, "已调整 | 请核对");
        assert!(got[1].reply.is_empty());
    }

    #[test]
    fn malformed_time_or_missing_comment_is_rejected_without_partial_import() {
        for bad in [
            r#"[{"time":"0:99","comment":"x"}]"#,
            r#"[{"time":-1,"comment":"x"}]"#,
            r#"[{"time":1,"comment":"a"},{"time":2,"comment":" "}]"#,
        ] {
            assert!(parse(bad.as_bytes(), 30.).is_err());
        }
    }
}
