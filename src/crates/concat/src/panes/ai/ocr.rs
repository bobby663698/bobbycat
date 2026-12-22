// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local, explicit inspection of four source-video sample frames.

use super::{AiMsg, AiPane};
use crate::{host, panes::Msg, studio::Studio};
use concat_core::time::Rational;
use concat_host::{material_index::{SourceIdentity, file_identity}, ocr::{self, Error}};
use concat_media::{DecodeOptions, Decoder, FrameSource};
use concat_project::model::MediaKind;
use std::{path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}}};

const SAMPLES: usize = 4;
const REPORT_CHARACTERS_PER_SAMPLE: usize = 100;
const SIDE: u32 = 1536;

/// The optional suffix is an exact language tag. An empty suffix selects
/// an installed preferred language and reports the actual tag.
pub(super) fn command(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim();
    let suffix = prompt.strip_prefix("/识别画面文字").or_else(|| prompt.strip_prefix("/ocr"))?;
    if !suffix.is_empty() && !suffix.starts_with(char::is_whitespace) {
        return None;
    }
    Some(suffix.trim())
}

pub struct Scope {
    revision: u64,
    timeline: String,
    asset: String,
    source: PathBuf,
    identity: Option<SourceIdentity>,
}

impl Scope {
    fn current(&self, studio: &Studio) -> bool {
        self.revision == studio.edit_revision()
            && self.timeline == studio.timeline().id
            && studio.media.selected.len() == 1
            && studio.media.selected.contains(&self.asset)
            && studio.project().media_by_id(&self.asset).is_some_and(|media|
                !media.missing && !media.placeholder
                    && self.source.as_os_str() == std::path::Path::new(&media.path).as_os_str())
            && self.identity.as_ref().is_none_or(|identity|
                file_identity(&self.source).is_ok_and(|live| &live == identity))
    }
}

fn language_for(requested: &str, installed: &[String]) -> Option<String> {
    if !requested.is_empty() {
        return installed.iter().find(|tag| tag.eq_ignore_ascii_case(requested)).cloned();
    }
    let preferred = ["zh-Hans-CN", "en-US"];
    preferred.iter().find_map(|tag| installed.iter().find(|item| item.as_str() == *tag).cloned())
        .or_else(|| installed.first().cloned())
}

fn describe_error(error: Error) -> &'static str {
    match error {
        Error::Unavailable => "本机 OCR 服务不可用",
        Error::MissingLanguage => "未安装所选识别语言",
        Error::InvalidImage => "画面尺寸或像素无效",
        Error::RecognitionFailed => "系统 OCR 未能识别此帧",
    }
}

fn short_text(text: &str) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = cleaned.chars();
    let mut bounded: String = chars.by_ref().take(REPORT_CHARACTERS_PER_SAMPLE).collect();
    if chars.next().is_some() { bounded.push('…'); }
    bounded
}

fn inspect(
    scope: &mut Scope,
    duration: f64,
    width: u32,
    height: u32,
    language: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if cancelled() { return Err("画面文字识别已取消。".into()); }
    scope.identity = Some(file_identity(&scope.source).map_err(|_|"无法读取本地素材。")?);
    let languages = ocr::available_languages().map_err(describe_error)?;
    let language = language_for(language, &languages).ok_or("未安装所选 OCR 语言。")?;
    let scale = (f64::from(SIDE) / f64::from(width.max(height))).min(1.0);
    let side = |value: u32| ((f64::from(value) * scale).round() as u32).max(1);
    let mut report = vec![format!("本地 OCR · {language} · 仅四个采样位置（源视频时间）")];
    let mut recognized = 0;
    for index in 0..SAMPLES {
        if cancelled() { return Err("画面文字识别已取消。".into()); }
        let seconds = duration * (index as f64 + 0.5) / SAMPLES as f64;
        let Some(time) = Rational::approximate(seconds) else {
            return Err("素材时间码无效。".into());
        };
        let options = DecodeOptions::default().scaled_to(side(width), side(height)).starting_at(time);
        let mut decoder = match Decoder::open(&scope.source, &options) {
            Ok(decoder) => decoder,
            Err(_) => {
                report.push(format!("请求 {seconds:.2}s · 无法打开解码器"));
                continue;
            }
        };
        let frame = match decoder.next_frame() {
            Ok(Some(frame)) => frame,
            _ => {
                report.push(format!("请求 {seconds:.2}s · 无法取得画面"));
                continue;
            }
        };
        let label = decoder.position().map(|value| format!("{:.2}s", value.as_f64()))
            .unwrap_or_else(|| format!("请求 {seconds:.2}s"));
        if cancelled() { return Err("画面文字识别已取消。".into()); }
        match ocr::recognize_rgba(frame.width(), frame.height(), frame.pixels(), &language) {
            Ok(result) => {
                recognized += 1;
                let text = short_text(&result.text);
                report.push(format!("{label} · {} · {} 个文字框：{}", result.language,
                    result.words.len(), if text.is_empty() { "未识别到文字" } else { &text }));
            }
            Err(error) => report.push(format!("{label} · {}", describe_error(error))),
        }
    }
    if cancelled() { return Err("画面文字识别已取消。".into()); }
    if file_identity(&scope.source).ok() != scope.identity {
        return Err("素材文件已变化，请重新识别。".into());
    }
    report.push(format!("成功识别 {recognized}/{SAMPLES} 帧；未上传，也未编辑工程。"));
    Ok(report.join("\n"))
}

impl AiPane {
    pub(super) fn cancel_ocr(&mut self) {
        if let Some(token) = self.ocr_token.take() {
            token.store(true, Ordering::Relaxed);
            self.busy = false;
            self.notice.clear();
        }
    }

    pub(super) fn ask_ocr(&mut self, studio: &Studio, language: &str) {
        self.session = None;
        self.proposal_revision = None;
        self.adoption_revision = None;
        #[cfg(windows)]
        self.discard_delivery();
        if language.len() > 35 || !language.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            self.notice = "请输入 /识别画面文字 或 /识别画面文字 zh-Hans-CN。".into();
            return;
        }
        if studio.session.is_none() {
            self.notice = "请先打开项目。".into(); return;
        }
        let selected = &studio.media.selected;
        let Some(media) = studio.project().media.iter().find(|media| selected.contains(&media.id))
            .filter(|media| selected.len() == 1 && media.kind == MediaKind::Video
                && !media.missing && !media.placeholder)
        else { self.notice = "请先在素材库选中一条本地视频。".into(); return; };
        let (Some(duration), Some(width), Some(height)) = (media.duration, media.width, media.height)
        else { self.notice = "该视频的尺寸或时长未知。".into(); return; };
        if !duration.is_finite() || duration <= 0.0 || width == 0 || height == 0 {
            self.notice = "该视频的尺寸或时长无效。".into(); return;
        }
        let mut scope = Scope {
            revision: studio.edit_revision(),
            timeline: studio.timeline().id.clone(),
            asset: media.id.clone(),
            source: PathBuf::from(&media.path),
            identity: None,
        };
        let token = Arc::new(AtomicBool::new(false));
        self.ocr_token = Some(token.clone());
        self.busy = true;
        self.notice = "正在本机识别画面文字，关闭窗口或修改命令可取消。".into();
        let worker = token.clone();
        let language = language.to_owned();
        host::spawn_long_in_project(
            move || {
                let result = inspect(&mut scope, duration, width, height, &language, &worker);
                (scope, result)
            },
            move |studio, _, _, (scope, result)| studio.handle(Msg::Ai(AiMsg::OcrDone(token, scope, result))),
        );
    }

    pub(super) fn finish_ocr(
        &mut self, token: Arc<AtomicBool>, scope: Scope, result: Result<String, String>, studio: &Studio,
    ) {
        if self.ocr_token.as_ref().is_none_or(|current| !Arc::ptr_eq(current, &token)) {
            return;
        }
        self.ocr_token = None;
        self.busy = false;
        if !self.open || token.load(Ordering::Relaxed) { return; }
        if !scope.current(studio) {
            self.notice = "工程、素材或选中项已变化，请重新识别。".into();
            return;
        }
        self.notice = result.unwrap_or_else(|error| error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_command_and_report_are_bounded() {
        assert_eq!(command(" /识别画面文字 "), Some(""));
        assert_eq!(command("/ocr zh-Hans-CN"), Some("zh-Hans-CN"));
        assert_eq!(command("/识别画面文字和发送"), None);
        assert_eq!(command("/ocrtool"), None);
        assert_eq!(language_for("en-us", &["en-US".into()]), Some("en-US".into()));
        assert_eq!(language_for("en-US", &["zh-Hans-CN".into()]), None);
        assert_eq!(short_text(&"字".repeat(110)).chars().count(), 101);
        assert_eq!(short_text("A\n B"), "A B");
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Windows zh-Hans-CN OCR and BOBBYCAT_OCR_FIXTURE"]
    fn real_desktop_ocr_samples_four_source_frames_without_api() {
        let path = PathBuf::from(std::env::var_os("BOBBYCAT_OCR_FIXTURE")
            .expect("set BOBBYCAT_OCR_FIXTURE to the generated six-second video"));
        let mut scope = Scope {
            revision: 1,
            timeline: "test-timeline".into(),
            asset: "test-asset".into(),
            source: path,
            identity: None,
        };
        let cancel = AtomicBool::new(false);
        // The fixture is 1280x720, 30 fps, six seconds of static text.
        let report = inspect(&mut scope, 6.0, 1280, 720, "zh-Hans-CN", &cancel).unwrap();
        println!("{report}");
        assert!(scope.identity.is_some());
        assert!(report.contains("本地 OCR · zh-Hans-CN"));
        assert!(report.contains("成功识别 4/4 帧"));
        let rows: Vec<_> = report.lines().filter(|line| line.contains("个文字框：")).collect();
        assert_eq!(rows.len(), SAMPLES);
        for (index, row) in rows.into_iter().enumerate() {
            let (time, body) = row.split_once(" · ").unwrap();
            let observed = time.strip_suffix('s').unwrap().parse::<f64>().unwrap();
            let requested = 6.0 * (index as f64 + 0.5) / SAMPLES as f64;
            assert!((observed - requested).abs() < 0.1, "{row}");
            let (lang, content) = body.split_once(" · ").unwrap();
            assert_eq!(lang, "zh-Hans-CN");
            let (boxes, text) = content.split_once(" 个文字框：").unwrap();
            assert!(boxes.parse::<usize>().unwrap() > 0, "{row}");
            let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            assert!(text.contains("中文字幕") && text.contains("TEST") && text.contains("123"), "{row}");
        }
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(inspect(&mut scope, 6.0, 1280, 720, "zh-Hans-CN", &cancel),
            Err("画面文字识别已取消。".into()));
    }
}
