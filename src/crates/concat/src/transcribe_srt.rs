use concat_host::AppDirs;
use concat_project::srt::{self, Cue};
use concat_speech::transcribe::{Segment, TranscribeRequest, Transcriber, english_only};
use std::{io::Write, path::{Path, PathBuf}};

fn cues(segments: Vec<Segment>, start: f64, speed: f64, duration: f64) -> Vec<Cue> {
    concat_project::caption_layout::speech_cues(
        segments.into_iter().map(|s| (s.start, s.end, s.text)),
        start,
        speed,
        duration,
        &[],
    )
}

pub fn run(args: impl Iterator<Item = std::ffi::OsString>) -> Result<(), String> {
    let args: Vec<_> = args.collect();
    let [data, request, output, start, speed] = args.as_slice() else {
        return Err("用法: transcribe <本地数据目录> <请求.json> <新文件.srt> <时间线起点秒> <播放倍速>".into());
    };
    let start: f64 = start.to_string_lossy().parse().map_err(|_| "时间线起点无效")?;
    let speed: f64 = speed.to_string_lossy().parse().map_err(|_| "播放倍速无效")?;
    let request: TranscribeRequest = serde_json::from_slice(
        &std::fs::read(request).map_err(|e| e.to_string())?
    ).map_err(|e| e.to_string())?;
    let duration = request.window / speed;
    if !start.is_finite() || start < 0.0 || !speed.is_finite() || speed <= 0.0
        || !duration.is_finite() || duration <= 0.0 || !(start + duration).is_finite()
        || !request.source_start.is_finite() || request.source_start < 0.0 {
        return Err("时间窗口或倍速无效".into());
    }
    if request.language.as_deref() == Some("zh") && english_only(&request.model_id) {
        return Err("中文口播需要支持中文的 Whisper 模型".into());
    }
    if !Path::new(&request.path).is_absolute() || !Path::new(&request.path).is_file() {
        return Err("请指定存在的本地媒体文件绝对路径".into());
    }
    let output = PathBuf::from(output);
    if !output.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("srt")) || output.exists() {
        return Err("请选择新的 .srt 路径，已有字幕不会被覆盖".into());
    }
    let dirs = AppDirs::under(Path::new(data));
    let segments = Transcriber::new().transcribe(&dirs, &request, |_| {})?;
    let cues = cues(segments, start, speed, duration);
    if cues.is_empty() { return Err("没有检测到可导出的字幕".into()); }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
        .open(&output).map_err(|e| e.to_string())?;
    file.write_all(srt::write(&cues).as_bytes()).map_err(|e| e.to_string())
}

fn main() {
    if let Err(error) = run(std::env::args_os().skip(1)) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[test]
fn maps_trimmed_speech_to_timeline_and_clamps_tail() {
    let lines = cues(vec![Segment { start: 0.5, end: 5.0, text: " 中文 ".into(), words: Vec::new() }],
                     10.0, 2.0, 2.0);
    assert_eq!((lines[0].start, lines[0].end, lines[0].text.as_str()), (10.25, 12.0, "中文"));
    assert!(srt::write(&lines).contains("00:00:10,250 --> 00:00:12,000"));
}
