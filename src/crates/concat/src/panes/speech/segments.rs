// SPDX-License-Identifier: AGPL-3.0-or-later

//! A blank line separates narration takes. Keep successful takes off the timeline
//! until all segments exist. A retry is scoped to the exact project and settings.
use super::MediaSummary;
use concat_speech::tts::{SYSTEM_ID, SpeakRequest};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn parts(text: &str) -> Vec<String> {
    let mut chunks = vec![];
    let mut phrase = String::new();
    for line in text.lines().chain([""]) {
        if line.trim().is_empty() {
            if !phrase.is_empty() {
                chunks.push(std::mem::take(&mut phrase));
            }
        } else {
            if !phrase.is_empty() {
                phrase.push('\n');
            }
            phrase.push_str(line);
        }
    }
    chunks
}

pub(super) fn provider(model: &str) -> &'static str {
    if model == SYSTEM_ID {
        "系统语音"
    } else {
        "本机 Chatterbox"
    }
}

#[derive(Default)]
pub(super) struct Takes {
    fingerprint: Vec<u8>,
    ready: Vec<Option<MediaSummary>>,
}

fn format_key(req: &SpeakRequest) -> Vec<u8> {
    let mut key = Sha256::new();
    for field in [&req.project, &req.model_id, &req.text] {
        key.update(field.len().to_le_bytes());
        key.update(field.as_bytes());
    }
    key.update(req.voice.to_le_bytes());
    key.update(req.speed.to_le_bytes());
    if let Some(sample) = &req.reference {
        key.update(sample.path.as_bytes());
        key.update(sample.start.to_le_bytes());
        if let Ok(meta) = std::fs::metadata(&sample.path) {
            key.update(meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified() {
                key.update(format!("{modified:?}"));
            }
        }
    }
    key.finalize().to_vec()
}

fn record_file(project: &str) -> Result<File, String> {
    let root = Path::new(project)
        .canonicalize()
        .map_err(|_| "找不到当前工程")?;
    if !concat_host::projects::is_project(&root) {
        return Err("找不到当前工程".into());
    }
    let audio = root.join("audio");
    std::fs::create_dir_all(&audio).map_err(|_| "无法创建工程音频目录")?;
    if audio.canonicalize().ok().as_ref() != Some(&audio) {
        return Err("音频目录指向工程外，请更换目录".into());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    File::create_new(audio.join(format!("narration-{stamp}-{}.jsonl", std::process::id())))
        .map_err(|_| "无法写入旁白生成记录".to_owned())
}

impl Takes {
    pub(super) fn count(&self) -> usize {
        self.ready.iter().flatten().count()
    }

    pub(super) fn render(
        &mut self,
        request: &SpeakRequest,
        cancel: &AtomicBool,
        mut synth: impl FnMut(&SpeakRequest) -> Result<MediaSummary, String>,
    ) -> Result<Vec<MediaSummary>, String> {
        let texts = parts(&request.text);
        if texts.is_empty() {
            return Err("没有可朗读的文稿".into());
        }
        let fingerprint = format_key(request);
        if fingerprint != self.fingerprint {
            self.fingerprint = fingerprint;
            self.ready = vec![None; texts.len()];
        }
        let mut log = record_file(&request.project)?;
        let mut failed = vec![];
        let mut reason = String::new();
        for (index, text) in texts.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let slot = &mut self.ready[index];
            let cached = slot
                .as_ref()
                .is_some_and(|item| Path::new(&item.path).is_file());
            if !cached {
                *slot = None;
                let mut part = request.clone();
                part.text.clone_from(text);
                match synth(&part) {
                    Ok(info) if info.duration.is_some_and(|d| d.is_finite() && d > 0.0) => {
                        *slot = Some(info)
                    }
                    Err(e) if e.contains("cancel") => return Err(e),
                    error => {
                        reason = error.err().unwrap_or_else(|| "没有可用音频".into());
                        failed.push((index + 1).to_string());
                    }
                }
            }
            let name = slot
                .as_ref()
                .and_then(|info| Path::new(&info.path).file_name())
                .map(|name| format!("audio/{}", name.to_string_lossy()));
            let status = if cached {
                "reused"
            } else if slot.is_some() {
                "generated"
            } else {
                "failed"
            };
            let entry = serde_json::json!({
                "segment": index+1, "total": texts.len(), "provider": provider(&request.model_id),
                "model": request.model_id, "voice": request.voice, "speed": request.speed,
                "cost": 0, "currency": "CNY", "text_sha256": format!("{:x}", Sha256::digest(text.as_bytes())),
                "status": status, "file": name, "seconds": slot.as_ref().and_then(|item| item.duration),
            });
            writeln!(log, "{entry}").map_err(|_| "无法保存旁白记录，请检查可用空间")?;
        }
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if !failed.is_empty() {
            if texts.len() == 1 {
                return Err(reason);
            }
            return Err(format!(
                "第 {} 段未生成。已保留 {} 段，保持文稿和音色不变可只重试失败段。",
                failed.join("、"),
                self.count()
            ));
        }
        self.fingerprint.clear();
        Ok(std::mem::take(&mut self.ready)
            .into_iter()
            .flatten()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &Path) -> SpeakRequest {
        std::fs::write(path.join("concat.json"), "{}").unwrap();
        SpeakRequest {
            project: path.to_string_lossy().to_string(),
            voice: 3000,
            model_id: SYSTEM_ID.to_owned(),
            speed: 1.0,
            reference: None,
            text: "甲\r\n   \r\n乙\n\n丙".into(),
        }
    }
    fn stub(req: &SpeakRequest) -> Result<MediaSummary, String> {
        let file = Path::new(&req.project).join(format!("audio/{}-{}.wav", req.voice, req.text));
        std::fs::write(&file, b"take").unwrap();
        Ok(MediaSummary {
            path: file.to_string_lossy().into_owned(),
            duration: Some(0.25),
            kind: concat_project::model::MediaKind::Audio,
            video: None,
            audio: None,
            audio_tracks: vec![],
        })
    }
    #[test]
    fn blank_lines_only_and_retry_the_failed_middle_take() {
        assert_eq!(parts("甲\n乙\n\n丙\n"), ["甲\n乙", "丙"]);
        let dir = tempfile::tempdir().unwrap();
        let req = request(dir.path());
        let mut takes = Takes::default();
        let cancel = AtomicBool::new(false);
        let error = takes.render(&req, &cancel, |r| {
            if r.text == "乙" {
                Err("offline".into())
            } else {
                stub(r)
            }
        });
        assert!(error.unwrap_err().contains("第 2 段"));
        assert_eq!(takes.count(), 2);
        let mut called = vec![];
        let results = takes
            .render(&req, &cancel, |r| {
                called.push(r.text.clone());
                stub(r)
            })
            .unwrap();
        assert_eq!(called, ["乙"]);
        assert_eq!(results.len(), 3);
        assert!(results[1].path.ends_with("3000-乙.wav"));
        let mut counts = [0, 0, 0];
        for entry in std::fs::read_dir(dir.path().join("audio")).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().unwrap() != "jsonl" {
                continue;
            }
            for row in std::fs::read_to_string(p).unwrap().lines() {
                let v: serde_json::Value = serde_json::from_str(row).unwrap();
                assert_eq!(v["cost"], 0);
                counts[match v["status"].as_str().unwrap() {
                    "generated" => 0,
                    "reused" => 1,
                    "failed" => 2,
                    _ => panic!(),
                }] += 1;
            }
        }
        assert_eq!(counts, [3, 2, 1]);
    }

    #[test]
    fn changed_service_keeps_old_files_and_cancel_never_restarts_the_next_take() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path());
        let mut takes = Takes::default();
        let cancel = AtomicBool::new(false);
        let result = takes.render(&req, &cancel, |r| {
            cancel.store(true, Ordering::Release);
            stub(r)
        });
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(takes.count(), 1);
        req.model_id = "chatterbox-turbo-q8".into();
        req.voice = 2000;
        let result = takes.render(&req, &AtomicBool::new(false), stub).unwrap();
        assert!(result.iter().all(|s| s.path.contains("2000-")));
        assert!(dir.path().join("audio/3000-甲.wav").is_file());
    }
}
