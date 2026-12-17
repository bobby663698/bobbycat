// SPDX-License-Identifier: AGPL-3.0-or-later

//! A local, read-only companion to one verified preview_frame, never an MCP call.
use super::{CodexChat, CodexChatMessage, activity, item_status, tool_receipt};
use crate::host::{self, Shell};
use concat_project::{Project, model::ClipKind};
use serde_json::Value;
use slint::{ComponentHandle, Model, VecModel};
use std::{
    path::Path,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) const PROMPT: &str = concat!(
    "\n\n[BobbyCat /审片] 仅检查当前打开的工程。路径不明请先询问。直接调用 timeline_read，",
    "在用户指定时间或首个含原声画面的片段中间直接调用一次 preview_frame（path、time，不传 output）。",
    "不要执行命令、编辑、导出或读取音频文件。仅据返回图片说明画面。原声停顿由本机单独检测，",
    "结果见取帧卡，不会发送给你。不要声称听到声音或猜测其内容。"
);

pub(super) enum Intent {
    Frames,
    Audio(Option<f64>),
}

// An ambiguous audio request must not fall through to the ordinary frame-taking recipe.
pub(super) fn intent(draft: &str) -> super::ChatResult<Intent> {
    const HELP: &str =
        "未自动取帧。分析原声请单独发送 /审片 分析原声 或 /审片 检测停顿，可加时间，例如 6.5 秒。";
    let mut words = draft.split_whitespace();
    if words.next() != Some("/审片") {
        return Ok(Intent::Frames);
    }
    if !matches!(words.next(), Some("分析原声" | "检测停顿")) {
        if [
            "分析原声",
            "检测停顿",
            "只读文件头",
            "取消",
            "跳过原声",
            "不要取帧",
            "不取帧",
            "别取帧",
            "禁止取帧",
        ]
        .iter()
        .any(|word| draft.contains(word))
        {
            return Err(HELP);
        }
        return Ok(Intent::Frames);
    }
    let at = match words.next() {
        None | Some("取一帧") => None,
        Some(value) => {
            let number = match value.strip_suffix('秒') {
                Some(raw) => raw,
                None if words.next().is_none_or(|unit| unit == "秒") => value,
                None => return Err(HELP),
            };
            Some(
                number
                    .parse::<f64>()
                    .ok()
                    .filter(|t| t.is_finite() && *t >= 0.)
                    .ok_or(HELP)?,
            )
        }
    };
    if words.next().is_some() {
        return Err(HELP);
    }
    Ok(Intent::Audio(at))
}

pub(super) struct Review {
    epoch: u64,
    revision: u64,
    path: String,
    permit: Arc<AtomicBool>,
    used: bool,
    at: Option<f64>,
}

#[derive(Clone)]
pub(super) struct Request {
    epoch: u64,
    revision: u64,
    permit: Weak<AtomicBool>,
    path: String,
    time: f64,
    item: String,
}

// Revoke synchronously on the click, even before the server thread sees Action::Stop.
// Dropping the worker's Review also revokes all queued work on switch or disconnect.
#[derive(Default, Clone)]
pub(super) struct Control(std::rc::Rc<std::cell::RefCell<Weak<AtomicBool>>>);

impl Control {
    pub(super) fn cancel(&self) {
        if let Some(token) = self.0.take().upgrade() {
            token.store(false, Ordering::Release);
        }
    }

    pub(super) fn arm(&self, draft: &str, epoch: u64, revision: u64, path: &str) -> Option<Review> {
        self.cancel();
        let Intent::Audio(at) = intent(draft).ok()? else {
            return None;
        };
        if path.is_empty() {
            return None;
        }
        let permit = Arc::new(AtomicBool::new(true));
        self.0.replace(Arc::downgrade(&permit));
        Some(Review {
            epoch,
            revision,
            path: path.replace('\\', "/"),
            permit,
            used: false,
            at,
        })
    }
}

impl Review {
    pub(super) fn request(&mut self, item: &Value) -> Option<Request> {
        if self.used
            || !self.permit.load(Ordering::Acquire)
            || item["tool"] != "preview_frame"
            || item["id"].as_str()?.is_empty()
            || item_status(item, false) != 1
            || tool_receipt(item) != "已返回画面"
        {
            return None;
        }
        let args = &item["arguments"];
        let path = args["path"].as_str()?;
        let time = args["time"].as_f64()?;
        if !self.path.eq_ignore_ascii_case(&path.replace('\\', "/"))
            || !time.is_finite()
            || time < 0.
            || self.at.is_some_and(|at| (at - time).abs() > 1e-6)
        {
            return None;
        }
        self.used = true;
        Some(Request {
            epoch: self.epoch,
            revision: self.revision,
            permit: Arc::downgrade(&self.permit),
            path: self.path.clone(),
            time,
            item: item["id"].as_str()?.into(),
        })
    }
}

struct Sample {
    path: String,
    clip: String,
    stream: Option<u32>,
    start: f64,
    duration: f64,
    timeline: f64,
    speed: f64,
}

fn source(project: &Project, time: f64) -> Result<Sample, &'static str> {
    let timeline = project.active();
    let mut clips = timeline.clips.iter().filter_map(|clip| {
        if !matches!(clip.kind, ClipKind::Video | ClipKind::Audio)
            || !(clip.start <= time && time < clip.start + clip.duration)
            || clip.muted == Some(true)
            || clip.volume <= 0.
            || timeline.track(&clip.track_id)?.muted
        {
            return None;
        }
        let media = project.media_by_id(&clip.media_id)?;
        media.has_audio.then_some((clip, media))
    });
    let (clip, media) = clips.next().ok_or("该帧没有可确认的原声")?;
    if clips.next().is_some() {
        return Err("该帧叠有多路音频");
    }
    if clip.kind != ClipKind::Video || !timeline.track(&clip.track_id).is_some_and(|t| t.visible) {
        return Err("无法确认画面片段自带的原声");
    }
    if !Path::new(&media.path).is_absolute() || media.path.starts_with(['/', '\\']) {
        return Err("音源不是本机文件路径");
    }
    let speed = clip.speed;
    if clip.speed_curve.is_some() || !speed.is_finite() || speed <= 0. {
        return Err("无法确认变速音源区间");
    }
    // Bound decoding to 30 source seconds around the frame and stay inside the clip.
    let total = clip.duration * speed;
    let duration = total.min(30.);
    let offset = ((time - clip.start) * speed - duration / 2.)
        .max(0.)
        .min(total - duration);
    Ok(Sample {
        path: media.path.clone(),
        clip: clip.id.clone(),
        stream: clip.audio_stream,
        start: clip.source_start + offset,
        duration,
        timeline: clip.start + offset / speed,
        speed,
    })
}

// Check the drive before touching it and each ancestor before following the next
// component, just as for local reads in permissions.rs. Run this only on the worker.
fn local_file(raw: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    let raw = raw.replace('/', "\\");
    if !raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !raw[1..].starts_with(":\\")
        || raw[3..]
            .split('\\')
            .any(|s| s.is_empty() || s.contains(':') || s.ends_with(['.', ' ']))
    {
        return false;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let drive = [u16::from(raw.as_bytes()[0]), 58, 92, 0];
    // SAFETY: drive is a NUL-terminated UTF-16 drive root valid for this call.
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6) {
        return false;
    }
    let mut path = std::path::PathBuf::from(&raw[..3]);
    for part in raw[3..].split('\\') {
        path.push(part);
        let Ok(info) = path.symlink_metadata() else {
            return false;
        };
        if info.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    path.is_file()
}

impl Sample {
    fn analyze(&self, dirs: &concat_host::AppDirs) -> Result<String, &'static str> {
        let pauses = concat_speech::pauses::detect_with_margin(
            dirs,
            &self.path,
            self.start,
            self.duration,
            self.stream,
            0.8 * self.speed,
            0.1 * self.speed,
        )
        .map_err(|_| "本机解码或语音检测失败")?;
        Ok(format!(
            "本机原声 · {:.2}–{:.2} 秒 · ≥0.8 秒停顿候选 {} 处",
            self.timeline,
            self.timeline + self.duration / self.speed,
            pauses.len()
        ))
    }
}

pub(super) fn key(turn: &str, item: &str) -> String {
    serde_json::json!([turn, item]).to_string()
}

impl Request {
    fn permitted(&self, epoch: u64) -> bool {
        self.permit
            .upgrade()
            .is_some_and(|p| p.load(Ordering::Acquire))
            && self.epoch == epoch
    }

    fn current(&self, epoch: u64, revision: u64, path: &str) -> bool {
        self.permitted(epoch)
            && self.revision == revision
            && self.path.eq_ignore_ascii_case(&path.replace('\\', "/"))
    }

    pub(super) fn start(self, thread: String, turn: String) {
        let id = key(&turn, &self.item);
        Shell::with(|shell, _| {
            let Ok(studio) = shell.studio.try_borrow() else {
                return;
            };
            let Some(session) = &studio.session else {
                return;
            };
            if !self.current(
                host::project_epoch(),
                studio.edit_revision(),
                session.path(),
            ) {
                return;
            }
            let sample = source(session.project(), self.time);
            let dirs = studio.host.dirs.clone();
            let job = self.clone();
            host::spawn_long_in_project(
                move || {
                    // The host checks the epoch on delivery, after work has run.
                    if !job.permitted(host::project_epoch()) {
                        return None;
                    }
                    let sample = sample.and_then(|s| {
                        local_file(&s.path)
                            .then_some(s)
                            .ok_or("无法确认本机原声文件")
                    });
                    if !job.permitted(host::project_epoch()) {
                        return None;
                    }
                    Some(sample.and_then(|s| s.analyze(&dirs).map(|detail| (s.clip, detail))))
                },
                move |studio, app, _, result| {
                    let Some(result) = result else {
                        return;
                    };
                    let Some(session) = &studio.session else {
                        return;
                    };
                    let ui = app.global::<CodexChat>();
                    if ui.get_thread_id() != thread.as_str()
                        || ui.get_switching()
                        || !self.current(
                            host::project_epoch(),
                            studio.edit_revision(),
                            session.path(),
                        )
                    {
                        return;
                    }
                    let model = ui.get_messages();
                    let Some(rows) = model.as_any().downcast_ref::<VecModel<CodexChatMessage>>()
                    else {
                        return;
                    };
                    let Some((index, mut frame)) = (0..rows.row_count())
                        .rev()
                        .filter_map(|i| rows.row_data(i).map(|row| (i, row)))
                        .take_while(|(_, row)| row.role != "user")
                        .find(|(_, row)| row.audio_id == id.as_str())
                    else {
                        return;
                    };
                    let (status, clip, detail) = match result {
                        Ok((clip, detail)) => (1, clip, detail),
                        Err(reason) => (2, String::new(), format!("未完成原声分析 · {reason}")),
                    };
                    let row = CodexChatMessage {
                        kind: "notice".into(),
                        text: "本机原声分析".into(),
                        icon: "analyze".into(),
                        item_id: id.into(),
                        status,
                        clip_id: clip.into(),
                        detail: detail.into(),
                        ..Default::default()
                    };
                    activity::record(&ui, &thread, &turn, "local/pauses", &row, false);
                    log::info!("Codex local/pauses status={status} {}", row.detail);
                    frame.audio_detail = row.detail;
                    frame.clip_id = row.clip_id;
                    rows.set_row_data(index, frame);
                },
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{Clip, MediaItem};
    use serde_json::json;

    fn project() -> Project {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m1".into(),
            has_audio: true,
            path: r"E:\qa\clip.mp4".into(),
            ..Default::default()
        });
        let track_id = project.active().tracks[0].id.clone();
        project.active_mut().clips.push(Arc::new(Clip {
            id: "c1".into(),
            track_id,
            media_id: "m1".into(),
            start: 3.,
            source_start: 10.,
            duration: 60.,
            speed: 2.,
            ..Default::default()
        }));
        project
    }

    fn frame() -> Value {
        json!({"id":"f1","type":"mcpToolCall","server":"bobbycat","tool":"preview_frame",
            "arguments":{"path":"E:/qa/demo","time":23.0},
            "result":{"content":[{"type":"image","data":"AQ=="}]}})
    }

    #[test]
    fn review_requires_explicit_draft_and_a_real_frame_receipt() {
        let control = Control::default();
        for text in [
            "/审片",
            "/审片 分析原声 不要分析原声",
            "/审片 检测停顿 只读文件头",
            "/审片 不要分析原声",
            "附件 /审片 分析原声",
            "/审片 只读文件头",
        ] {
            assert!(control.arm(text, 7, 9, "E:/qa/demo").is_none());
        }
        assert!(control.arm("/审片 分析原声", 7, 9, "").is_none());
        let mut review = control
            .arm("/审片 分析原声 取一帧", 7, 9, "E:/qa/demo")
            .unwrap();
        let mut probe = frame();
        probe["tool"] = json!("media_probe");
        probe["result"] = json!({"structuredContent":{"audio":{}}});
        assert_eq!(
            super::super::tool_receipt(&probe),
            "文件头 · 有音轨，未分析声音"
        );
        assert!(review.request(&probe).is_none());
        for (key, value) in [
            ("server", json!("other")),
            ("tool", json!("autoedit_preview")),
            ("status", json!("failed")),
            ("status", json!("cancelled")),
            ("result", json!({"content":[]})),
            ("arguments", json!({"time":-1})),
            ("arguments", json!({"path":"E:/qa/other","time":23})),
            ("id", json!("")),
        ] {
            let mut item = frame();
            item[key] = value;
            assert!(review.request(&item).is_none());
        }
        let job = review.request(&frame()).unwrap();
        assert!(review.request(&frame()).is_none());
        assert!(job.current(7, 9, r"e:\qa\demo"));
        assert!(!job.current(8, 9, r"e:\qa\demo"));
        assert!(!job.current(7, 10, r"e:\qa\demo"));
        assert!(!job.current(7, 9, r"e:\qa\other"));
        let queued = job.clone();
        assert!(queued.permitted(7));
        assert!(!queued.permitted(8));
        control.cancel();
        assert!(!queued.permitted(7));
        assert!(!job.current(7, 9, r"e:\qa\demo"));
        let mut next = control.arm("/审片 分析原声", 7, 9, "E:/qa/demo").unwrap();
        let second = next.request(&frame()).unwrap();
        assert!(!job.current(7, 9, r"e:\qa\demo"));
        assert!(second.current(7, 9, r"e:\qa\demo"));
        drop(next);
        assert!(!second.current(7, 9, r"e:\qa\demo"));
    }

    #[test]
    fn ambiguous_audio_commands_cannot_trigger_any_frame_recipe() {
        let control = Control::default();
        for text in [
            "/审片 分析原声 先别读音频",
            "/审片 检测停顿 只给建议",
            "/审片 分析原声 6.5 秒\n先不执行",
            "/审片 分析原声 NaN 秒",
            "/审片 检测停顿 -1秒",
            "/审片 不要分析原声",
            "/审片 只读文件头",
            "/审片 取消",
            "/审片 先别取帧",
        ] {
            assert!(control.arm(text, 1, 2, "E:/qa/demo").is_none());
            assert!(super::super::chat_input(text, text).is_err());
        }
        let frames = "/审片 0 到 4 秒，不要导出";
        assert!(
            super::super::chat_input(frames, frames)
                .unwrap()
                .ends_with(super::super::REVIEW_FRAMES)
        );
        for text in [
            "/审片 分析原声 6.5 秒",
            "/审片 检测停顿 6.5秒",
            "/审片 分析原声 6.5",
        ] {
            let mut review = control.arm(text, 1, 2, "E:/qa/demo").unwrap();
            assert!(
                super::super::chat_input(text, text)
                    .unwrap()
                    .ends_with(PROMPT)
            );
            let mut item = frame();
            assert!(review.request(&item).is_none());
            item["arguments"]["time"] = json!(6.5);
            assert!(review.request(&item).is_some());
        }
    }

    #[test]
    fn local_audio_requires_a_regular_file_without_redirection() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("本机原声.mp4");
        let raw = file.to_str().unwrap();
        assert!(!local_file(tmp.path().to_str().unwrap()));
        assert!(!local_file(raw));
        std::fs::write(&file, b"test").unwrap();
        assert!(local_file(raw));
        assert!(local_file(&raw.replace('\\', "/")));
        assert!(!local_file(&format!("{raw}:stream")));
        assert!(!local_file(r"E:\qa\..\clip.mp4"));
        assert!(!local_file(r"\\remote\share\clip.mp4"));
        assert!(!local_file("https://invalid.example/clip.mp4"));
    }

    #[test]
    fn window_is_bounded_and_uses_the_project_clip_not_tool_supplied_media() {
        let p = project();
        let sample = source(&p, 23.).unwrap();
        assert_eq!(sample.path, p.media[0].path);
        assert_eq!(sample.clip, "c1");
        assert!(sample.duration <= 30.);
        assert!(sample.start <= 50. && 50. < sample.start + sample.duration);
        assert!(source(&p, 2.).is_err());
        assert!(source(&p, 63.).is_err());
    }

    #[test]
    fn refuses_unknown_muted_ambiguous_and_unmappable_sources() {
        let mut p = project();
        p.media[0].has_audio = false;
        assert!(source(&p, 4.).is_err());
        p.media[0].has_audio = true;
        let clip = p.active().clips[0].clone();
        p.active_mut().clips.push(clip);
        assert!(source(&p, 4.).is_err());
        p.active_mut().clips.pop();
        p.active_mut().tracks[0].muted = true;
        assert!(source(&p, 4.).is_err());
        p.active_mut().tracks[0].muted = false;
        Arc::make_mut(&mut p.active_mut().clips[0]).kind = ClipKind::Audio;
        assert!(source(&p, 4.).is_err());
        Arc::make_mut(&mut p.active_mut().clips[0]).kind = ClipKind::Video;
        p.media[0].path = "https://invalid.example/clip.mp4".into();
        assert!(source(&p, 4.).is_err());
        p.media[0].path = r"\\remote\share\clip.mp4".into();
        assert!(source(&p, 4.).is_err());
        p.media[0].path = r"E:\qa\clip.mp4".into();
        Arc::make_mut(&mut p.active_mut().clips[0]).speed_curve = Some(vec![]);
        assert!(source(&p, 4.).is_err());
    }

    #[test]
    fn explicit_review_has_its_own_local_prompt_and_turn_key() {
        let review = "/审片 检测停顿";
        let input = super::super::chat_input(review, review).unwrap();
        assert!(input.contains(PROMPT));
        assert!(!input.contains("functions.exec"));
        assert_ne!(key("a", "b:c"), key("a:b", "c"));
        assert_ne!(key("turn1", "f1"), key("turn2", "f1"));
        let rows = super::super::resume_session(&mut String::new(), "s", Ok(json!({"thread":{"id":"s"}})), || {
            Ok(json!({"turns":[{"id":"turn1","items":[{"type":"userMessage","text":input},frame()]}]}))
        }).unwrap();
        assert_eq!(rows[0].text.as_str(), review);
        assert_eq!(rows[1].audio_id.as_str(), key("turn1", "f1"));
        assert!(rows[1].audio_detail.is_empty());
    }

    #[test]
    #[ignore = "set BOBBYCAT_QA_FRAME_RUN to an isolated MCP fixture directory"]
    fn offline_frame_receipt_and_local_audio() {
        let run = std::path::PathBuf::from(std::env::var_os("BOBBYCAT_QA_FRAME_RUN").unwrap());
        let replay = |n| -> Value {
            let raw = std::fs::read(run.join(format!("rpc-{n:02}.json"))).unwrap();
            let rpc: Value = serde_json::from_slice(&raw).unwrap();
            let call = &rpc["request"]["params"];
            json!({"type":"mcpToolCall","server":"bobbycat","id":format!("recorded-{n}"),
                "tool":call["name"], "arguments":call["arguments"], "result":rpc["response"]["result"]})
        };
        let added = replay(7);
        let path = added["arguments"]["path"].as_str().unwrap();
        let mut review = Control::default()
            .arm("/审片 分析原声", 1, 2, path)
            .unwrap();
        let probe = replay(4);
        assert!(review.request(&probe).is_none());
        let preview = replay(8);
        let job = review.request(&preview).unwrap();
        assert!(job.current(1, 2, path));
        let data = &added["result"]["structuredContent"];
        let media = &data["media"][0];
        let clip = &data["timeline"]["clips"][0];
        let file = run.join("work").join("clip.mp4");
        assert_eq!(file, Path::new(media["path"].as_str().unwrap()));
        assert_eq!(media["path"], probe["arguments"]["path"]);
        assert_eq!(media["id"], clip["media"]);
        let mut p = Project::new();
        p.media.push(MediaItem {
            id: media["id"].as_str().unwrap().into(),
            path: file.to_str().unwrap().into(),
            has_audio: media["hasAudio"].as_bool().unwrap(),
            ..Default::default()
        });
        p.active_mut().clips.push(Arc::new(Clip {
            id: clip["id"].as_str().unwrap().into(),
            media_id: clip["media"].as_str().unwrap().into(),
            track_id: clip["track"].as_str().unwrap().into(),
            start: clip["start"].as_f64().unwrap(),
            source_start: clip["sourceStart"].as_f64().unwrap(),
            duration: clip["duration"].as_f64().unwrap(),
            ..Default::default()
        }));
        let sample = source(&p, job.time).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let result = sample
            .analyze(&concat_host::AppDirs::under(tmp.path()))
            .unwrap();
        assert!(result.contains("停顿候选"));
        println!(
            "recorded preview_frame t={} clip={} {result}",
            job.time, sample.clip
        );
    }
}
