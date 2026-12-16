// SPDX-License-Identifier: AGPL-3.0-or-later
//! Inspect the published file, including the encoder and muxer's output.
//! A failed inspection never discards or re-renders a finished export.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use concat_media::{DecodeOptions, Decoder, FrameSource, audio};
use serde::Serialize;

use super::{ExportPane, Studio};

#[derive(Clone, Copy, Serialize, PartialEq, Debug)]
enum Kind {
    Black,
    Silence,
    Peak,
    NoAudio,
}

#[derive(Serialize, Debug)]
struct Issue {
    kind: Kind,
    start: f64,
    end: f64,
    intentional: bool,
}

impl Issue {
    fn line(&self) -> String {
        let label = match self.kind {
            Kind::Black => "黑场",
            Kind::Silence => "静音",
            Kind::Peak => "疑似爆音",
            Kind::NoAudio => "缺少音轨",
        };
        let mark = if self.intentional {
            " · 已标记为刻意保留"
        } else {
            ""
        };
        format!("{:.2}–{:.2} 秒 · {label}{mark}", self.start, self.end)
    }

    fn tag(&self) -> &'static str {
        match (self.kind, self.intentional) {
            (Kind::Black | Kind::Silence, true) => "取消标记",
            (Kind::Black, false) => "刻意留黑",
            (Kind::Silence, false) => "刻意静音",
            _ => "",
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Review {
    pub(super) path: String,
    revision: u64,
    frames: u64,
    tracks: usize,
    peak: Option<f64>,
    lufs: Option<f64>,
    clipping_runs: u64,
    issues: Vec<Issue>,
    error: Option<String>,
    #[serde(skip)]
    record: String,
}

#[derive(Default)]
struct Interval(Option<f64>);

impl Interval {
    fn sample(&mut self, yes: bool, at: f64, kind: Kind, issues: &mut Vec<Issue>) {
        if yes {
            self.0.get_or_insert(at);
        } else if let Some(start) = self.0.take() {
            let threshold = if kind == Kind::Black { 0.5 } else { 1.0 };
            if at - start + 1e-9 >= threshold {
                issues.push(Issue {
                    kind,
                    start,
                    end: at,
                    intentional: false,
                });
            }
        }
    }
}

/// Always reserve a fresh sibling, even when a prior report has been replaced
/// by a user file or link. Intentional marks produce a new audit snapshot.
pub(super) fn record(
    directory: &Path,
    prefix: &str,
    data: &impl Serialize,
) -> Result<String, String> {
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".json")
        .tempfile_in(directory)
        .map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(file.as_file_mut(), data).map_err(|e| e.to_string())?;
    file.as_file_mut().sync_data().map_err(|e| e.to_string())?;
    let (_, path) = file.keep().map_err(|e| e.to_string())?;
    Ok(path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned())
}

impl Review {
    pub(super) fn check(path: &str, cancel: &AtomicBool) -> Self {
        let mut report = Self {
            path: path.to_owned(),
            ..Self::default()
        };
        report.error = report.decode(cancel).err();
        if cancel.load(Ordering::Relaxed) {
            report.error = Some("已停止质检，成片仍保留".into());
        }
        report.issues.sort_by(|a, b| a.start.total_cmp(&b.start));
        report.save();
        report
    }

    fn save(&mut self) {
        let folder = Path::new(&self.path).parent().unwrap_or(Path::new("."));
        self.record = match record(folder, "BobbyCat-质检-", self) {
            Ok(name) => name,
            Err(error) => format!("质检记录未保存 · {error}"),
        };
    }

    fn decode(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        let info = concat_host::media::probe(&self.path)?;
        self.tracks = info.audio_tracks.len();
        let fps = info
            .video
            .as_ref()
            .map(|v| v.frame_rate)
            .filter(|f| f.is_finite() && *f > 0.)
            .ok_or("缺少视频轨或有效帧率")?;
        let mut decoder = Decoder::open(
            &self.path,
            &DecodeOptions::default()
                .scaled_to(160, 90)
                .in_software()
                .threaded(1),
        )
        .map_err(|e| e.to_string())?;
        let mut black = Interval::default();
        let mut end = 0.0;
        while let Some(frame) = decoder
            .next_frame()
            .map_err(|e| format!("画面解码失败 · {e}"))?
        {
            if cancel.load(Ordering::Relaxed) {
                return Err("已停止质检".into());
            }
            let at = decoder
                .position()
                .map_or(self.frames as f64 / fps, |v| v.as_f64());
            black.sample(
                concat_host::media::is_dead(&frame),
                at,
                Kind::Black,
                &mut self.issues,
            );
            self.frames += 1;
            end = at + 1.0 / fps;
        }
        drop(decoder);
        if self.frames == 0 {
            return Err("没有可解码画面".into());
        }
        black.sample(false, end, Kind::Black, &mut self.issues);
        if self.tracks == 0 {
            self.issues.push(Issue {
                kind: Kind::NoAudio,
                start: 0.,
                end,
                intentional: false,
            });
        } else {
            let clip = audio::AudioClip {
                path: (&self.path).into(),
                stream: None,
                start: 0.,
                duration: end,
                source_start: 0.,
                speed: 1.,
                tempo: vec![],
                preserve_pitch: true,
                volume: 1.,
                volume_curve: Default::default(),
                fade_in: 0.,
                fade_out: 0.,
                filter_chain: String::new(),
            };
            let mut quiet = Interval::default();
            let report = audio::measure_clips_observing(&[clip], 0., end, |at, peak| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(concat_media::Error::Io {
                        path: (&self.path).into(),
                        source: std::io::ErrorKind::Interrupted.into(),
                    });
                }
                quiet.sample(peak < 0.001, at, Kind::Silence, &mut self.issues);
                Ok(())
            })
            .map_err(|e| format!("音轨解码失败 · {e}"))?;
            quiet.sample(false, end, Kind::Silence, &mut self.issues);
            self.peak = Some(report.sample_peak);
            self.lufs = report.integrated_lufs;
            self.clipping_runs = report.clipping_runs;
            self.issues
                .extend(report.spans.into_iter().map(|span| Issue {
                    kind: Kind::Peak,
                    start: span.start,
                    end: span.end,
                    intentional: false,
                }));
        }
        if let Some(duration) = info.duration
            && duration - end > (2. / fps).max(0.25)
        {
            return Err(format!(
                "画面仅解码到 {end:.2} 秒，文件时长 {duration:.2} 秒"
            ));
        }
        Ok(())
    }

    pub(super) fn summary(&self) -> String {
        let name = Path::new(&self.path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let mut text = format!("{name} · 解码 {} 帧 · {} 音轨", self.frames, self.tracks);
        if let Some(peak) = self.peak {
            let db = if peak > 0. {
                format!("{:.1}", 20. * peak.log10())
            } else {
                "−∞".into()
            };
            text += &format!(" · 峰值 {db} dBFS");
        }
        if let Some(lufs) = self.lufs {
            text += &format!(" · {lufs:.1} LUFS");
        }
        let remaining = self.issues.iter().filter(|i| !i.intentional).count();
        text += &format!(" · 待复核 {remaining} 项");
        if self.clipping_runs > 40 {
            text += &format!(" · 疑似爆音共 {} 处，列出前 40 处", self.clipping_runs);
        }
        if let Some(err) = &self.error {
            text += &format!("\n质检未完成 · {err}");
        }
        format!("{text}\n{}", self.record)
    }

    pub(super) fn rows(&self) -> Vec<slint::SharedString> {
        self.issues.iter().map(|i| i.line().into()).collect()
    }

    pub(super) fn tags(&self) -> Vec<slint::SharedString> {
        self.issues.iter().map(|i| i.tag().into()).collect()
    }

    pub(super) fn toggle(&mut self, index: usize) {
        if let Some(issue) = self.issues.get_mut(index)
            && !issue.tag().is_empty()
        {
            issue.intentional = !issue.intentional;
            self.revision += 1;
            self.save();
        }
    }

    // Use the rendered file as a disposable source, so chapter trims, scene
    // boundaries and subsequent timeline edits cannot move a reported frame.
    fn replay(&self, index: usize, studio: &mut Studio) -> Result<(), String> {
        use concat_project::{
            Command, Project,
            commands::{self, IdMint},
        };
        let at = self.issues.get(index).ok_or("问题已失效")?.start;
        let media = concat_host::media::probe(&self.path)?.to_new_media();
        let mut project = Project::new();
        let mut ids = IdMint::default();
        ids.adopt_project(&project);
        let media_id = commands::apply(&mut project, &mut ids, Command::AddMedia { item: media })
            .map_err(|e| e.to_string())?
            .created_id
            .ok_or("无法打开成片")?;
        commands::apply(
            &mut project,
            &mut ids,
            Command::AddClipAtFirstFree {
                media_id,
                start: 0.,
            },
        )
        .map_err(|e| e.to_string())?;
        if !studio.preview_scratch(&project, "成片质检".into()) {
            return Err("无法预览成片".into());
        }
        studio.source_seek(at);
        if studio.source.as_ref().is_some_and(|source| source.playing) {
            studio.source_toggle();
        }
        Ok(())
    }
}

impl ExportPane {
    pub(super) fn replay_issue(&mut self, index: usize, studio: &mut Studio) {
        if let Some(report) = self.reviews.get(&self.review_path) {
            match report.replay(index, studio) {
                Ok(()) => self.open = false,
                Err(error) => studio.notify(&error, true),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_file_is_probed_decoded_and_logged_without_touching_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../concat-media/fixtures/sound-starts-late.mov"
        );
        let file = dir.path().join("candidate.mov");
        std::fs::copy(source, &file).unwrap();
        let review = Review::check(file.to_str().unwrap(), &AtomicBool::new(false));
        assert!(review.error.is_none(), "{:?}", review.error);
        assert!(review.frames > 0 && review.tracks > 0 && review.peak.is_some_and(|v| v > 0.));
        assert!(dir.path().join(&review.record).is_file());
        assert_eq!(
            std::fs::read(source).unwrap(),
            std::fs::read(&file).unwrap()
        );

        std::fs::write(&file, b"invalid movie").unwrap();
        let failed = Review::check(file.to_str().unwrap(), &AtomicBool::new(false));
        assert!(failed.error.is_some());
        assert!(dir.path().join(&failed.record).is_file());
    }

    #[test]
    fn intervals_close_at_the_last_sample_and_require_a_full_run() {
        let mut issues = Vec::new();
        let mut run = Interval::default();
        for (start, end, kind) in [
            (0., 0.49, Kind::Black),
            (1., 1.50, Kind::Black),
            (2., 2.9, Kind::Silence),
            (3., 4., Kind::Silence),
        ] {
            run.sample(true, start, kind, &mut issues);
            run.sample(true, start + 0.1, kind, &mut issues);
            run.sample(false, end, kind, &mut issues);
        }
        assert_eq!(issues.len(), 2);
        assert_eq!((issues[0].start, issues[1].end), (1.0, 4.0));
    }

    #[test]
    fn only_intentional_black_or_silence_can_be_marked_and_snapshots_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let mut review = Review {
            path: dir.path().join("test.mp4").to_string_lossy().into_owned(),
            issues: [Kind::Black, Kind::Silence, Kind::Peak, Kind::NoAudio]
                .into_iter()
                .map(|kind| Issue {
                    kind,
                    start: 0.,
                    end: 1.,
                    intentional: false,
                })
                .collect(),
            ..Review::default()
        };
        for i in 0..4 {
            review.toggle(i);
        }
        assert_eq!(
            review
                .issues
                .iter()
                .map(|i| i.intentional)
                .collect::<Vec<_>>(),
            vec![true, true, false, false]
        );
        let old = dir.path().join(&review.record);
        review.toggle(1);
        assert!(!review.issues[1].intentional);
        assert_ne!(old, dir.path().join(&review.record));
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(old).unwrap()).unwrap();
        assert_eq!(v["issues"][1]["intentional"], true);
    }
}
