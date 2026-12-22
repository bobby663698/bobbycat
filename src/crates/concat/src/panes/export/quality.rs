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
    TextBoxOutside,
}

#[derive(Serialize, Debug)]
struct Issue {
    kind: Kind,
    start: f64,
    end: f64,
    intentional: bool,
}

fn chinese(language: &str) -> bool {
    matches!(language, "zh-Hans" | "zh-TW")
}

pub(super) fn review_stage(language: &str) -> &'static str {
    if chinese(language) {
        "检查成片中的画面和声音…"
    } else {
        "Checking exported video and audio…"
    }
}

fn report_prefix(language: &str) -> &'static str {
    if chinese(language) {
        "BobbyCat-质检-"
    } else {
        "BobbyCat-review-"
    }
}

impl Issue {
    fn line(&self, zh: bool) -> String {
        let (label, unit, mark) = if zh {
            let label = match self.kind {
                Kind::Black => "黑场",
                Kind::Silence => "静音",
                Kind::Peak => "疑似爆音",
                Kind::NoAudio => "缺少音轨",
                Kind::TextBoxOutside => "字幕或标题的文字框可能越出画幅",
            };
            (label, "秒", " · 已标记为刻意保留")
        } else {
            let label = match self.kind {
                Kind::Black => "Black frames",
                Kind::Silence => "Silence",
                Kind::Peak => "Possible clipping",
                Kind::NoAudio => "No audio track",
                Kind::TextBoxOutside => "Caption or title box may extend outside the frame",
            };
            (label, "s", " · Marked as intentional")
        };
        let mark = if self.intentional { mark } else { "" };
        format!("{:.2}–{:.2} {unit} · {label}{mark}", self.start, self.end)
    }

    fn tag(&self, zh: bool) -> &'static str {
        match (self.kind, self.intentional, zh) {
            (Kind::Black | Kind::Silence, true, true) => "取消标记",
            (Kind::Black, false, true) => "刻意留黑",
            (Kind::Silence, false, true) => "刻意静音",
            (Kind::Black | Kind::Silence, true, false) => "Unmark",
            (Kind::Black | Kind::Silence, false, false) => "Mark intentional",
            _ => "",
        }
    }
}

// Localize only the app's own diagnostics. Keep recorded errors and system details intact.
fn english_detail(detail: &str) -> String {
    match detail {
        "已停止质检，成片仍保留" => {
            return "Review stopped. The export was kept.".into();
        }
        "已停止质检" => return "Review stopped".into(),
        "缺少视频轨或有效帧率" => {
            return "Missing video track or invalid frame rate".into();
        }
        "没有可解码画面" => return "No decodable video frames".into(),
        _ => {}
    }
    if let Some((label, reason)) = detail.split_once(" · ") {
        let label = match label {
            "画面解码失败" => "Video decoding failed",
            "音轨解码失败" => "Audio decoding failed",
            "质检记录未保存" => "Review report could not be saved",
            _ => return detail.to_owned(),
        };
        return format!("{label} · {reason}");
    }
    if let Some(times) = detail
        .strip_prefix("画面仅解码到 ")
        .and_then(|s| s.strip_suffix(" 秒"))
        && let Some((end, duration)) = times.split_once(" 秒，文件时长 ")
    {
        return format!("Video decoding stopped at {end} s of {duration} s");
    }
    detail.to_owned()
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
    text_boxes_checked: usize,
    text_boxes_skipped: usize,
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
    /// Reuse painted geometry once per text clip, including highlighted word variants.
    /// No title text, source file names or additional pixel buffers enter the report.
    pub(super) fn check_titles(
        &mut self,
        project: &concat_project::Project,
        painted: &[concat_host::TitleClip],
        frame: (u32, u32),
        rate: f64,
        offset: f64,
    ) {
        let timeline = project.active();
        let boxes: std::collections::HashMap<_, _> = painted
            .iter()
            .map(|title| (title.clip_id.as_str(), title))
            .collect();
        for clip in &timeline.clips {
            if clip.kind != concat_project::model::ClipKind::Text
                || !clip.text.as_ref().is_some_and(|t| !t.content.trim().is_empty() && t.opacity > 0.)
                || !timeline.track(&clip.track_id).is_some_and(|t| t.visible)
                || (clip.opacity <= 0. && clip.keys.is_empty())
            {
                continue;
            }
            let Some(crosses) = boxes
                .get(clip.id.as_str())
                .and_then(|title| Studio::static_text_crosses_edge(clip, title, frame, rate))
            else {
                self.text_boxes_skipped += 1;
                continue;
            };
            self.text_boxes_checked += 1;
            if crosses {
                let start = clip.start + offset;
                self.issues.push(Issue {
                    kind: Kind::TextBoxOutside,
                    start: (start * rate - 1e-8).ceil().max(0.0) / rate,
                    end: start + clip.duration,
                    intentional: false,
                });
            }
        }
    }

    pub(super) fn check(self, path: &str, cancel: &AtomicBool) -> Self {
        let mut report = Self { path: path.to_owned(), ..self };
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
        self.record = match record(folder, report_prefix(&crate::i18n::current()), self) {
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
        self.summary_for(&crate::i18n::current())
    }

    fn summary_for(&self, language: &str) -> String {
        let zh = chinese(language);
        let name = Path::new(&self.path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let mut text = if zh {
            format!("{name} · 解码 {} 帧 · {} 音轨", self.frames, self.tracks)
        } else {
            let frame = if self.frames == 1 { "frame" } else { "frames" };
            let track = if self.tracks == 1 { "track" } else { "tracks" };
            format!(
                "{name} · {} {frame} decoded · {} audio {track}",
                self.frames, self.tracks
            )
        };
        if let Some(peak) = self.peak {
            let db = if peak > 0. {
                format!("{:.1}", 20. * peak.log10())
            } else {
                "−∞".into()
            };
            let peak_label = if zh { "峰值" } else { "Peak" };
            text += &format!(" · {peak_label} {db} dBFS");
        }
        if let Some(lufs) = self.lufs {
            text += &format!(" · {lufs:.1} LUFS");
        }
        if self.text_boxes_checked + self.text_boxes_skipped > 0 {
            let (checked, skipped) = (self.text_boxes_checked, self.text_boxes_skipped);
            if zh {
                text += &format!(" · 静态文字框已查 {checked} 项，另有 {skipped} 项未查");
            } else {
                text += &format!(" · Static text boxes checked: {checked}, skipped: {skipped}");
            }
        }
        let remaining = self.issues.iter().filter(|i| !i.intentional).count();
        if zh {
            text += &format!(" · 待复核 {remaining} 项");
        } else {
            text += &format!(" · {remaining} to review");
        }
        if self.clipping_runs > 40 {
            if zh {
                text += &format!(" · 疑似爆音共 {} 处，列出前 40 处", self.clipping_runs);
            } else {
                text += &format!(
                    " · {} possible clipping events, first 40 shown",
                    self.clipping_runs
                );
            }
        }
        if let Some(err) = &self.error {
            if zh {
                text += &format!("\n质检未完成 · {err}");
            } else {
                text += &format!("\nReview incomplete · {}", english_detail(err));
            }
        }
        if !zh && self.record.starts_with("质检记录未保存 · ") {
            format!("{text}\n{}", english_detail(&self.record))
        } else {
            format!("{text}\n{}", self.record)
        }
    }

    pub(super) fn rows(&self) -> Vec<slint::SharedString> {
        let zh = chinese(&crate::i18n::current());
        self.issues.iter().map(|i| i.line(zh).into()).collect()
    }

    pub(super) fn tags(&self) -> Vec<slint::SharedString> {
        let zh = chinese(&crate::i18n::current());
        self.issues.iter().map(|i| i.tag(zh).into()).collect()
    }

    pub(super) fn toggle(&mut self, index: usize) {
        if let Some(issue) = self.issues.get_mut(index)
            && matches!(issue.kind, Kind::Black | Kind::Silence)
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
        let zh = chinese(&crate::i18n::current());
        let at = self
            .issues
            .get(index)
            .ok_or(if zh {
                "问题已失效"
            } else {
                "This issue is no longer available."
            })?
            .start;
        let media = concat_host::media::probe(&self.path)?.to_new_media();
        let mut project = Project::new();
        let mut ids = IdMint::default();
        ids.adopt_project(&project);
        let media_id = commands::apply(&mut project, &mut ids, Command::AddMedia { item: media })
            .map_err(|e| e.to_string())?
            .created_id
            .ok_or(if zh {
                "无法打开成片"
            } else {
                "Could not open the export."
            })?;
        commands::apply(
            &mut project,
            &mut ids,
            Command::AddClipAtFirstFree {
                media_id,
                start: 0.,
            },
        )
        .map_err(|e| e.to_string())?;
        if !studio.preview_scratch(&project, crate::i18n::t("export.reviewResult")) {
            return Err(if zh {
                "无法预览成片"
            } else {
                "Could not preview the export."
            }
            .into());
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
    fn review_follows_the_display_language_without_changing_saved_data() {
        let mut review = Review {
            path: "proj-voice.mp4".into(),
            frames: 258,
            tracks: 1,
            peak: Some(0.5),
            lufs: Some(-18.2),
            record: format!("{}abc.json", report_prefix("en")),
            ..Review::default()
        };
        let stored = serde_json::to_value(&review).unwrap();
        assert_eq!(review_stage("en"), "Checking exported video and audio…");
        assert_eq!(review_stage("zh-Hans"), "检查成片中的画面和声音…");
        assert_eq!(
            review.summary_for("en"),
            "proj-voice.mp4 · 258 frames decoded · 1 audio track · Peak -6.0 dBFS · -18.2 LUFS · 0 to review\nBobbyCat-review-abc.json"
        );
        assert_eq!(
            review.summary_for("zh-Hans"),
            "proj-voice.mp4 · 解码 258 帧 · 1 音轨 · 峰值 -6.0 dBFS · -18.2 LUFS · 待复核 0 项\nBobbyCat-review-abc.json"
        );
        assert_eq!(serde_json::to_value(&review).unwrap(), stored);
        review.record = format!("{}old.json", report_prefix("zh-Hans"));
        assert!(review.summary_for("en").ends_with("BobbyCat-质检-old.json"));
        review.record = "质检记录未保存 · disk full".into();
        review.error = Some("音轨解码失败 · invalid data".into());
        review.clipping_runs = 41;
        let en = review.summary_for("en");
        assert!(en.contains("41 possible clipping events, first 40 shown"));
        assert!(en.contains("Review incomplete · Audio decoding failed · invalid data"));
        assert!(en.ends_with("Review report could not be saved · disk full"));
        assert!(
            review
                .summary_for("zh-Hans")
                .contains("质检未完成 · 音轨解码失败")
        );
    }

    #[test]
    fn review_issue_labels_and_actions_follow_the_display_language() {
        let mut issue = Issue {
            kind: Kind::Black,
            start: 0.,
            end: 1.5,
            intentional: false,
        };
        assert_eq!(issue.line(false), "0.00–1.50 s · Black frames");
        assert_eq!(issue.tag(false), "Mark intentional");
        assert_eq!(issue.tag(true), "刻意留黑");
        issue.kind = Kind::Silence;
        issue.intentional = true;
        assert_eq!(issue.line(true), "0.00–1.50 秒 · 静音 · 已标记为刻意保留");
        assert_eq!(
            issue.line(false),
            "0.00–1.50 s · Silence · Marked as intentional"
        );
        assert_eq!(issue.tag(false), "Unmark");
        for kind in [Kind::Peak, Kind::NoAudio, Kind::TextBoxOutside] {
            issue.kind = kind;
            assert!(issue.tag(false).is_empty() && issue.tag(true).is_empty());
        }
    }

    #[test]
    fn only_partially_clipped_static_text_is_reported_at_the_exported_scene_time() {
        use concat_project::model::{Clip, ClipKind, KeyProperty, TextStyle};
        let mut project = concat_project::Project::new();
        let timeline = project.active_mut();
        timeline.tracks.iter_mut().find(|track| track.id == "T2").unwrap().visible = false;
        let mut painted = Vec::new();
        // At 200 px wide a 120 px box spans x=40..160 when centred.
        for (index, (id, x)) in [
            ("normal", 0.), ("safe-margin-only", 0.17), ("clipped", 0.24),
            ("parked", 1.), ("moving", 0.24), ("hidden", 0.24), ("transparent", 0.24),
        ].into_iter().enumerate() {
            let start = index as f64;
            let lane = if id == "hidden" { "T2" } else { "T3" };
            let mut clip = Clip::blank(id, lane, ClipKind::Text, id, start, 1.);
            clip.text = Some(TextStyle::default());
            clip.offset_x = x;
            if id == "moving" {
                clip.set_key(KeyProperty::OffsetX, 0.5, x, Default::default());
            }
            if id == "transparent" { clip.opacity = 0.; }
            timeline.clips.push(std::sync::Arc::new(clip));
            painted.push(concat_host::TitleClip {
                clip_id: id.into(),
                clip: concat_export::ExportClip::blank(concat_export::ClipKind::Image, start, 1., 0),
                block: (120, 12), offset: (0, 0), frame: None,
            });
        }
        // Multiple highlight stills from one caption must not repeat the warning.
        painted.push(painted[2].clone());
        let mut review = Review::default();
        review.check_titles(&project, &painted, (200, 100), 30., 2.01);
        assert_eq!((review.text_boxes_checked, review.text_boxes_skipped), (3, 2));
        let [issue] = review.issues.as_slice() else { panic!("expected one cropped title") };
        assert_eq!(issue.kind, Kind::TextBoxOutside);
        assert!((issue.start - 121. / 30.).abs() < 1e-8 && (issue.end - 5.01).abs() < 1e-8);
        assert!(issue.line(true).contains("越出画幅") && issue.tag(true).is_empty());
        assert!(review.summary_for("en").contains("checked: 3, skipped: 2"));
        let data = serde_json::to_value(&review).unwrap();
        assert_eq!(data["issues"][0]["kind"], "TextBoxOutside");
        assert!(!data.to_string().contains("Your text"));
    }

    #[test]
    fn unpainted_text_is_unchecked_not_a_pass_or_an_overflow() {
        use concat_project::model::{Clip, ClipKind, TextStyle};
        let mut project = concat_project::Project::new();
        let mut clip = Clip::blank("missing", "T3", ClipKind::Text, "Caption", 0., 1.);
        clip.text = Some(TextStyle::default());
        project.active_mut().clips.push(std::sync::Arc::new(clip));
        let mut review = Review::default();
        review.check_titles(&project, &[], (1080, 1920), 30., 0.);
        assert!(review.issues.is_empty());
        assert_eq!((review.text_boxes_checked, review.text_boxes_skipped), (0, 1));
        assert!(review.summary_for("zh-Hans").contains("另有 1 项未查"));
    }

    #[test]
    fn finished_file_is_probed_decoded_and_logged_without_touching_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../concat-media/fixtures/sound-starts-late.mov"
        );
        let file = dir.path().join("candidate.mov");
        std::fs::copy(source, &file).unwrap();
        let review = Review::default().check(file.to_str().unwrap(), &AtomicBool::new(false));
        assert!(review.error.is_none(), "{:?}", review.error);
        assert!(review.frames > 0 && review.tracks > 0 && review.peak.is_some_and(|v| v > 0.));
        assert!(dir.path().join(&review.record).is_file());
        assert_eq!(
            std::fs::read(source).unwrap(),
            std::fs::read(&file).unwrap()
        );

        std::fs::write(&file, b"invalid movie").unwrap();
        let failed = Review::default().check(file.to_str().unwrap(), &AtomicBool::new(false));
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
