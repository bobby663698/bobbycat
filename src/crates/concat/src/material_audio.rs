// SPDX-License-Identifier: AGPL-3.0-or-later

//! Source audio evidence using the editor's native meters, beat detector and transcriber.

use concat_autoedit::beats::{self, Detector};
use concat_host::{AppDirs, material_index::{self, AudioEvidence, ProbeRecord, SpeechEvidence, SpeechSegment, SpeechWord}};
use concat_media::{AudioDecoder, AudioOptions, SampleFormat, audio::{AudioClip, measure_clips_observing}};
use concat_speech::transcribe::{Segment, TranscribeRequest, Transcriber, WordTiming};
use std::{path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}};

fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) { Err("material analysis cancelled".into()) } else { Ok(()) }
}

fn micros(seconds: f64) -> u64 { (seconds.max(0.0) * 1_000_000.0).round() as u64 }

fn regular_beat_train(bpm: f64, times: &[f64]) -> bool {
    if !bpm.is_finite() || bpm <= 0.0 || times.len() < 3 { return false; }
    let expected = ((times[times.len() - 1] - times[0]) * bpm / 60.0).round() + 1.0;
    times.len() as f64 >= expected * 0.7
}

pub(crate) fn analyze_audio(project: &Path, source: &Path, probe: &ProbeRecord, cancel: &AtomicBool) -> Result<AudioEvidence, String> {
    cancelled(cancel)?;
    if let Some(record) = material_index::cached_audio(project, probe) { return Ok(record); }
    let mut record = AudioEvidence { stream: probe.media.audio_streams.first().copied(), duration_us: None, integrated_lufs: None, sample_peak: None, suspect_samples: 0, bpm: None, beats_us: Vec::new() };
    if let Some(stream) = record.stream {
        let options = AudioOptions { stream: Some(stream as usize), rate: beats::RATE, channels: 1, format: SampleFormat::F32, ..Default::default() };
        let mut decoder = AudioDecoder::open(source, &options).map_err(|e| e.to_string())?;
        let mut detector = Detector::default();
        let mut samples = 0u64;
        loop {
            cancelled(cancel)?;
            let Some(packet) = decoder.next_f32().map_err(|e| e.to_string())? else { break; };
            samples += packet.len() as u64;
            detector.push(&packet);
        }
        let duration = samples as f64 / f64::from(beats::RATE);
        record.duration_us = Some(micros(duration));
        if let Some((bpm, times)) = detector.finish().filter(|(bpm, times)| regular_beat_train(*bpm, times)) {
            record.bpm = Some(bpm);
            record.beats_us = times.into_iter().filter(|t| t.is_finite() && *t >= 0.0 && *t < duration).map(micros).collect();
        }
        if duration > 0.0 {
            let clip = AudioClip { path: source.into(), stream: Some(stream as usize), start: 0.0, duration, source_start: 0.0, speed: 1.0, tempo: Vec::new(), preserve_pitch: true, volume: 1.0, volume_curve: Default::default(), fade_in: 0.0, fade_out: 0.0, filter_chain: String::new() };
            let measured = measure_clips_observing(&[clip], 0.0, duration, |_, _| {
                if cancel.load(Ordering::Relaxed) { return Err(concat_media::Error::Ffi { operation: "material audio analysis", path: source.into(), detail: "cancelled".into() }); }
                Ok(())
            }).map_err(|e| e.to_string())?;
            record.integrated_lufs = measured.integrated_lufs.filter(|v| v.is_finite());
            record.sample_peak = Some(measured.sample_peak);
            record.suspect_samples = measured.suspect_samples;
            // The EBU meter mixes to stereo. For mono/stereo source peaks,
            // decode at native rate/channel count before channel conversion.
            let info = concat_media::probe(source).map_err(|e| e.to_string())?;
            if let Some(track) = info.audio_streams.iter().find(|track| track.index == stream && (1..=2).contains(&track.channels)) {
                let native = AudioOptions { stream: Some(stream as usize), rate: track.sample_rate, channels: track.channels as u16, format: SampleFormat::F32, ..Default::default() };
                let mut native_decoder = AudioDecoder::open(source, &native).map_err(|e| e.to_string())?;
                let mut peak = 0.0_f64;
                let mut suspect = 0;
                loop {
                    cancelled(cancel)?;
                    let Some(packet) = native_decoder.next_f32().map_err(|e| e.to_string())? else { break; };
                    for sample in packet {
                        let absolute = f64::from(sample.abs());
                        if absolute.is_finite() {
                            peak = peak.max(absolute);
                            if absolute >= 0.999 { suspect += 1; }
                        }
                    }
                }
                record.sample_peak = Some(peak);
                record.suspect_samples = suspect;
            }
        }
    }
    material_index::save_audio(project, source, probe, &record, cancel)?;
    Ok(record)
}

/// Read local, current-model speech evidence for a dialogue proposal. Source paths
/// and recognized words remain on the machine and are not put into model prompts.
pub(crate) fn indexed_dialogue_cues(
    folder: &Path, media: &[concat_project::model::MediaItem], dirs: &AppDirs,
) -> Vec<concat_autoedit::highlights::DialogueCue> {
    let Ok(status) = Transcriber::status(dirs) else { return Vec::new(); };
    let mut cues = Vec::new();
    for item in media {
        if item.missing || item.placeholder || !item.has_audio { continue; }
        let Some(probe) = material_index::cached_probe(folder, &item.id, Path::new(&item.path)) else { continue; };
        let Some(speech) = material_index::cached_speech(folder, &probe) else { continue; };
        if !probe.media.audio_streams.contains(&speech.stream) { continue; }
        let Some(model) = status.models.iter().find(|model| model.downloaded && model.id == speech.model_id) else { continue; };
        let path = Path::new(&status.models_dir).join(format!("ggml-{}.bin", model.id));
        if material_index::file_identity(&path).ok().as_ref() != Some(&speech.model_identity) { continue; }
        cues.extend(speech.segments.into_iter().map(|segment| concat_autoedit::highlights::DialogueCue {
            media_id: item.id.clone(), audio_stream: speech.stream,
            start: segment.start_us as f64 / 1_000_000.0,
            end: segment.end_us as f64 / 1_000_000.0, text: segment.text,
            words: segment.words.into_iter().map(|word| concat_autoedit::highlights::DialogueWord {
                first:word.first,end_char:word.end,start_seconds:word.start_us as f64/1_000_000.0,end_seconds:word.end_us as f64/1_000_000.0
            }).collect(),
        }));
    }
    cues
}
/// Explicit picture-and-speech mode: reject whole speech cues if the locally
/// sampled picture is incomplete or intersects a rule-nominated quality interval.
fn visual_topic_range_ok(visual: &material_index::VisualRecord, start: f64, end: f64) -> bool {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start
        || visual.sample_count == 0 || !visual.bright_luma_checked {
        return false;
    }
    let start = (start * 1_000_000.0).round() as u64;
    let end = (end * 1_000_000.0).round() as u64;
    let mut covered = start;
    for shot in &visual.shots {
        if shot.end_us <= covered { continue; }
        if shot.start_us > covered { break; }
        covered = shot.end_us;
        if covered >= end { break; }
    }
    covered >= end && !visual.quality_flags.iter().any(|flag|
        matches!(flag.code.as_str(), "dark" | "bright-luma" | "freeze")
            && flag.start_us < end && flag.end_us > start)
}

pub(crate) fn filter_visual_topic_cues(
    folder: &Path, media: &[concat_project::model::MediaItem],
    cues: &mut Vec<concat_autoedit::highlights::DialogueCue>, topic: &str,
    cancel: &AtomicBool,
) -> Result<(usize, usize), String> {
    let topic = topic.trim().to_lowercase();
    cues.retain(|cue| cue.text.to_lowercase().contains(&topic));
    let matched = cues.len();
    let mut visuals = std::collections::HashMap::new();
    for cue in cues.iter() {
        cancelled(cancel)?;
        if visuals.contains_key(&cue.media_id) { continue; }
        let item = media.iter().find(|item| item.id == cue.media_id)
            .ok_or("主题素材不可用")?;
        let source = Path::new(&item.path);
        let before = material_index::cached_probe(folder, &item.id, source)
            .ok_or("主题素材分析已过期，请重新分析")?;
        let (visual, _) = material_index::analyze_visual(folder, &item.id, source, cancel)?;
        let after = material_index::cached_probe(folder, &item.id, source)
            .ok_or("主题素材在画面分析时变化，请重新分析")?;
        if before.identity != after.identity || before.source_sha256 != visual.source_sha256 {
            return Err("主题素材在画面分析时变化，请重新分析".into());
        }
        visuals.insert(cue.media_id.clone(), visual);
    }
    cancelled(cancel)?;
    cues.retain(|cue| visuals.get(&cue.media_id)
        .is_some_and(|visual| visual_topic_range_ok(visual, cue.start, cue.end)));
    if matched > 0 && cues.is_empty() {
        return Err("匹配主题的完整语句均缺少连续画面证据或命中画质候选区间，请换素材或使用普通主题模式。".into());
    }
    Ok((matched, cues.len()))
}

/// The explicit local director's sequential source preparation.
#[derive(Clone)]
pub(crate) struct DialogueAnalysisJob {
    pub item: concat_project::model::MediaItem,
    /// Cutaway picture evidence only; speech/music require audio evidence.
    pub visual: bool,
}

pub(crate) fn dialogue_analysis_jobs(
    project: &concat_project::Project,
    cutaway: Option<&str>,
    music: Option<&str>,
) -> Result<Vec<DialogueAnalysisJob>, String> {
    use concat_project::model::MediaKind;
    use std::collections::HashSet;
    let cutaway_path = cutaway.and_then(|id| project.media_by_id(id)).map(|item| item.path.as_str());
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
    let mut voices = 0;
    for item in &project.media {
        let visual = cutaway == Some(item.id.as_str());
        let bed = music == Some(item.id.as_str());
        let voice = item.kind == MediaKind::Video && item.has_audio
            && cutaway_path != Some(item.path.as_str());
        if !visual && !bed && !voice { continue; }
        if item.missing || item.placeholder || item.path.trim().is_empty() {
            if visual || bed { return Err("所选空镜或音乐不可用。".into()); }
            continue;
        }
        if !seen.insert(item.path.as_str()) {
            if visual || bed { return Err("所选素材存在重复路径，请重新选择原素材。".into()); }
            continue;
        }
        voices += usize::from(voice);
        jobs.push(DialogueAnalysisJob { item: item.clone(), visual });
    }
    if voices == 0 { return Err("没有可用的有声口播视频。请导入素材，只有明确要用作空镜的视频才选中。".into()); }
    Ok(jobs)
}

fn effective_speech_model<'a>(status: &'a concat_speech::transcribe::TranscriberStatus, preferred: Option<&str>)
    -> Option<&'a concat_speech::transcribe::ModelStatus> {
    status.models.iter().find(|model| model.downloaded && Some(model.id.as_str()) == preferred)
        .or_else(|| status.models.iter().filter(|model| model.downloaded && !model.english_only).min_by_key(|model| model.size_bytes))
        .or_else(|| status.models.iter().filter(|model| model.downloaded).min_by_key(|model| model.size_bytes))
}

fn current_dialogue_evidence(project: &Path, probe: &ProbeRecord, dirs: &AppDirs,
    preferred: Option<&str>, language: Option<&str>) -> bool {
    let Some(audio) = material_index::cached_audio(project, probe) else { return false };
    let Some(speech) = material_index::cached_speech(project, probe) else { return false };
    if audio.stream != Some(speech.stream) || !probe.media.audio_streams.contains(&speech.stream) {
        return false;
    }
    let Ok(status) = Transcriber::status(dirs) else { return false };
    let Some(model) = effective_speech_model(&status, preferred) else { return false; };
    if model.id != speech.model_id || speech.language.as_deref() != (if model.english_only { None } else { language }) {
        return false;
    }
    let path = Path::new(&status.models_dir).join(format!("ggml-{}.bin", model.id));
    material_index::file_identity(&path).ok().as_ref() == Some(&speech.model_identity)
}

/// No downloads or model API requests: use only locally installed transcription
/// and the same persistent evidence used by manual material analysis.
pub(crate) fn prepare_dialogue_analysis(
    project: &Path,
    jobs: &[DialogueAnalysisJob],
    dirs: &AppDirs,
    transcriber: &Arc<Transcriber>,
    preferred: Option<&str>,
    language: Option<String>,
    cancel: &Arc<AtomicBool>,
    mut progress: impl FnMut(usize, usize, &str, bool),
) -> Result<(), String> {
    cancelled(cancel)?;
    if !Transcriber::status(dirs)?.models.iter().any(|model| model.downloaded) {
        return Err("未安装本地转写模型，请先在设置中下载模型。".into());
    }
    for (index, job) in jobs.iter().enumerate() {
        cancelled(cancel)?;
        let item = &job.item;
        let source = Path::new(&item.path);
        let analyze = (|| {
            let (probe, _) = material_index::analyze_probe(project, &item.id, source, cancel)?;
            let cached = if job.visual {
                material_index::cached_visual(project, &item.id, source).is_some()
            } else {
                current_dialogue_evidence(project, &probe, dirs, preferred, language.as_deref())
            };
            progress(index + 1, jobs.len(), &item.name, cached);
            if !cached && job.visual {
                let (visual, _) = material_index::analyze_visual(project, &item.id, source, cancel)?;
                if visual.source_sha256 != probe.source_sha256 { return Err("空镜源已变化".into()); }
            } else if !cached {
                let audio = analyze_audio(project, source, &probe, cancel)?;
                if analyze_speech(project, source, &probe, &audio, dirs, transcriber, preferred,
                    language.clone(), cancel)?.is_none() {
                    return Err("本地语音分析不可用".into());
                }
            }
            cancelled(cancel)
        })();
        analyze.map_err(|why: String| format!("{}：{why}", item.name))?;
    }
    cancelled(cancel)
}

/// Shared by the real desktop ducking worker and its fixture test. The
/// existing VAD reads only the exact source window, with current indexed
/// speech/stream identity checked on both sides of the synchronous call.
pub(crate) fn detect_verified_voice_activity(
    folder: &Path,
    project: &concat_project::Project,
    dirs: &AppDirs,
    voice: &concat_project::model::Clip,
    token: &AtomicBool,
) -> Result<Vec<(f64,f64)>,String> {
    if token.load(Ordering::Relaxed) {return Err("压乐分析已取消。".into());}
    let item=project.media_by_id(&voice.media_id).ok_or("口播素材不可用")?;
    let source=Path::new(&item.path);
    let probe=material_index::cached_probe(folder,&item.id,source).ok_or("口播分析已过期")?;
    let stream=voice.audio_stream.ok_or("口播缺少已校验音轨")?;
    let speech=material_index::cached_speech(folder,&probe)
        .filter(|speech|speech.stream==stream).ok_or("口播语音证据已过期")?;
    if speech.segments.is_empty() {return Err("口播缺少有效语音证据。".into());}
    let (start,length)=concat_project::ducking::source_window(voice);
    let spans=concat_speech::ducking::detect(dirs,&item.path,start,length,Some(stream))?;
    if token.load(Ordering::Relaxed) {return Err("压乐分析已取消。".into());}
    let after=material_index::cached_probe(folder,&item.id,source).ok_or("口播素材已变化")?;
    if after.identity!=probe.identity || after.source_sha256!=probe.source_sha256 {
        return Err("口播素材已在检测时变化。".into());
    }
    Ok(spans)
}

/// A selected background track must have current audio and speech evidence.
/// Unknown speech evidence is a refusal, not an assertion that the file is music.
pub(crate) fn cached_music_bed(
    folder: &Path, item: &concat_project::model::MediaItem, dirs: &AppDirs,
) -> Result<(AudioEvidence, SpeechEvidence), String> {
    let unavailable = "请在资源库中完整分析选中的音乐（包含语音检测），再生成口播配乐。";
    let probe = material_index::cached_probe(folder,&item.id,Path::new(&item.path)).ok_or(unavailable)?;
    let audio = material_index::cached_audio(folder,&probe).ok_or(unavailable)?;
    let speech = material_index::cached_speech(folder,&probe).ok_or(unavailable)?;
    let status = Transcriber::status(dirs).map_err(|_| unavailable)?;
    let model = status.models.iter().find(|model| model.downloaded && model.id==speech.model_id).ok_or(unavailable)?;
    let path = Path::new(&status.models_dir).join(format!("ggml-{}.bin",model.id));
    if material_index::file_identity(&path).ok().as_ref()!=Some(&speech.model_identity)
        || audio.stream!=Some(speech.stream) || !probe.media.audio_streams.contains(&speech.stream) {
        return Err(unavailable.into());
    }
    if !speech.segments.is_empty() { return Err("选中音频包含识别出的语音，不能自动用作口播底乐。".into()); }
    Ok((audio,speech))
}
/// A cache miss must not index a movie or replace a transcript for another language.
pub(crate) fn cached_caption_segments(
    project: &Path,
    asset_id: &str,
    dirs: &AppDirs,
    request: &TranscribeRequest,
) -> Option<Vec<Segment>> {
    let probe = material_index::cached_probe(project, asset_id, Path::new(&request.path))?;
    let stream = request.audio_stream.or_else(|| probe.media.audio_streams.first().copied())?;
    let speech = material_index::cached_speech(project, &probe)?;
    if speech.stream != stream || speech.model_id != request.model_id || speech.language != request.language {
        return None;
    }
    let status = Transcriber::status(dirs).ok()?;
    let model = Path::new(&status.models_dir).join(format!("ggml-{}.bin", request.model_id));
    if material_index::file_identity(&model).ok()? != speech.model_identity {
        return None;
    }
    speech_window(speech.segments, micros(request.source_start), micros(request.source_start + request.window))
}

/// Rebase both sentence and Unicode word offsets to the audible source window.
/// Re-transcribe a boundary sentence if its retained words cannot be identified.
fn speech_window(segments: Vec<SpeechSegment>, from: u64, to: u64) -> Option<Vec<Segment>> {
    if to <= from { return None; }
    let seconds = |us: u64| (us.clamp(from, to) - from) as f64 / 1_000_000.0;
    let mut result = Vec::new();
    for segment in segments {
        if segment.end_us <= segment.start_us || segment.text.trim().is_empty() { return None; }
        if segment.end_us <= from || segment.start_us >= to { continue; }
        let length = segment.text.chars().count();
        let mut previous = (0, segment.start_us);
        for word in &segment.words {
            if word.first < previous.0 || word.end <= word.first || word.end > length
                || word.start_us < previous.1 || word.end_us <= word.start_us || word.end_us > segment.end_us {
                return None;
            }
            previous = (word.end, word.end_us);
        }
        if segment.start_us < from || segment.end_us > to {
            // Recognition may omit timed words in the middle of a sentence.
            // Cropping to the remaining offsets would silently drop speech.
            let mut span = segment.words.iter().peekable();
            for (pos, ch) in segment.text.chars().enumerate() {
                while span.peek().is_some_and(|w| w.end <= pos) { span.next(); }
                if ch.is_alphanumeric() && span.peek().is_none_or(|w| w.first > pos) { return None; }
            }
        }
        let mut words = segment.words;
        words.retain(|word| word.end_us > from && word.start_us < to);
        let first = if segment.start_us < from { words.first()?.first } else { 0 };
        let end = if segment.end_us > to { words.last()?.end } else { length };
        result.push(Segment {
            start: seconds(segment.start_us),
            end: seconds(segment.end_us),
            text: segment.text.chars().skip(first).take(end - first).collect(),
            words: words.into_iter().map(|word| WordTiming {
                first: word.first - first, end: word.end - first,
                start: seconds(word.start_us), stop: seconds(word.end_us),
            }).collect(),
        });
    }
    Some(result)
}

/// No audio or no installed model is a normal unavailable speech result.
pub(crate) fn analyze_speech(project: &Path, source: &Path, probe: &ProbeRecord, audio: &AudioEvidence, dirs: &AppDirs, transcriber: &Arc<Transcriber>, preferred: Option<&str>, language: Option<String>, cancel: &Arc<AtomicBool>) -> Result<Option<SpeechEvidence>, String> {
    cancelled(cancel)?;
    let Some(stream) = audio.stream else { return Ok(None); };
    let Some(duration) = audio.duration_us.filter(|&us| us > 0) else { return Ok(None); };
    let status = Transcriber::status(dirs)?;
    let chosen = effective_speech_model(&status, preferred);
    let Some(model) = chosen else { return Ok(None); };
    let language = if model.english_only { None } else { language };
    let model_path = Path::new(&status.models_dir).join(format!("ggml-{}.bin", model.id));
    let identity = material_index::file_identity(&model_path)?;
    if let Some(cached) = material_index::cached_speech(project, probe)
        && cached.stream == stream && cached.model_id == model.id && cached.model_identity == identity && cached.language == language { return Ok(Some(cached)); }
    let digest = material_index::file_digest(&model_path, cancel)?;
    let request = TranscribeRequest { path: source.to_string_lossy().into_owned(), audio_stream: Some(stream), source_start: 0.0, window: duration as f64 / 1_000_000.0, model_id: model.id.clone(), language: language.clone() };
    let stop = cancel.clone();
    let engine = transcriber.clone();
    let segments = transcriber.transcribe(dirs, &request, move |_| {
        if stop.load(Ordering::Relaxed) { engine.cancel(); }
    })?;
    cancelled(cancel)?;
    if material_index::file_identity(&model_path)? != identity { return Err("speech model changed during analysis".into()); }
    let record = SpeechEvidence { stream, model_id: model.id.clone(), model_sha256: digest, model_identity: identity, language,
        segments: segments.into_iter().map(|segment| SpeechSegment { start_us: micros(segment.start), end_us: micros(segment.end).min(duration), text: segment.text,
            words: segment.words.into_iter().map(|word| SpeechWord { first: word.first, end: word.end, start_us: micros(word.start), end_us: micros(word.stop).min(duration) }).collect() }).filter(|segment| segment.end_us > segment.start_us).collect() };
    material_index::save_speech(project, source, probe, &record, cancel)?;
    Ok(Some(record))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_topic_screen_requires_coverage_and_rejects_quality_flags() {
        use material_index::{QualityFlag, ShotEvidence, VisualRecord};
        let mut visual = VisualRecord {
            index_version: 1, asset_id: "m1".into(), source_sha256: String::new(),
            sample_interval_us: 500_000, sample_count: 8, bright_luma_checked: true,
            shots: vec![
                ShotEvidence { start_us: 0, end_us: 2_000_000, representative_us: 0, fingerprint: None },
                ShotEvidence { start_us: 2_000_000, end_us: 4_000_000, representative_us: 2_000_000, fingerprint: None },
            ], quality_flags: Vec::new(), low_edge_candidates: None, tone_summary: None,
        };
        assert!(visual_topic_range_ok(&visual, 1.0, 3.0));
        assert!(!visual_topic_range_ok(&visual, 3.0, 5.0));
        visual.shots[1].start_us = 2_500_000;
        assert!(!visual_topic_range_ok(&visual, 1.0, 3.0));
        visual.shots[1].start_us = 2_000_000;
        for code in ["dark", "bright-luma", "freeze"] {
            visual.quality_flags = vec![QualityFlag {
                code: code.into(), start_us: 2_000_000, end_us: 3_000_000,
            }];
            assert!(!visual_topic_range_ok(&visual, 1.0, 3.0));
            assert!(visual_topic_range_ok(&visual, 0.0, 2.0));
        }
        visual.bright_luma_checked = false;
        assert!(!visual_topic_range_ok(&visual, 0.0, 2.0));
    }

    #[test]
    fn local_dialogue_analysis_requires_model_and_honors_cancel() {
        use concat_project::{Project, model::{MediaItem, MediaKind}};
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m1".into(), path: "talk.mp4".into(), duration: Some(30.0),
            kind: MediaKind::Video, has_audio: true, ..Default::default()
        });
        let jobs = dialogue_analysis_jobs(&project, None, None).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(dialogue_analysis_jobs(&project, Some("m1"), None).is_err());
        let temp = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(temp.path());
        let token = Arc::new(AtomicBool::new(false));
        let engine = Arc::new(Transcriber::new());
        let why = prepare_dialogue_analysis(temp.path(), &jobs, &dirs, &engine, None, None,
            &token, |_, _, _, _| panic!("no work without a model")).unwrap_err();
        assert!(why.contains("未安装"));
        token.store(true, Ordering::Relaxed);
        let why = prepare_dialogue_analysis(temp.path(), &jobs, &dirs, &engine, None, None,
            &token, |_, _, _, _| panic!("cancelled work")).unwrap_err();
        assert!(why.contains("cancelled"));
        project.media[0].duration = Some(901.0);
        for i in 2..=26 {
            let mut item = project.media[0].clone();
            item.id = format!("m{i}");
            item.path = format!("talk{i}.mp4");
            project.media.push(item);
        }
        assert_eq!(dialogue_analysis_jobs(&project, None, None).unwrap().len(), 26);
    }


    #[test]
    fn cached_captions_require_matching_media_stream_model_and_language() {
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let project = root.path();
        let source = project.join("voice.wav");
        // Four seconds of mono 16-bit PCM at 8 kHz.
        let mut wav = b"RIFF\x24\xfa\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\0\xfa\0\0".to_vec();
        wav.resize(44 + 64_000, 0);
        fs::write(&source, wav).unwrap();
        let dirs = AppDirs::under(&project.join("app"));
        let model = Path::new(&Transcriber::status(&dirs).unwrap().models_dir).join("ggml-tiny.bin");
        fs::write(&model, b"test model identity").unwrap();
        let cancel = AtomicBool::new(false);
        let (probe, _) = material_index::analyze_probe(project, "m1", &source, &cancel).unwrap();
        let mut request = TranscribeRequest {
            path: source.to_string_lossy().into_owned(), audio_stream: None,
            source_start: 1.0, window: 2.0, model_id: "tiny".into(), language: Some("zh".into()),
        };
        let cached = |r: &TranscribeRequest| cached_caption_segments(project, "m1", &dirs, r);
        assert!(cached(&request).is_none());
        let speech = SpeechEvidence {
            stream: probe.media.audio_streams[0], model_id: request.model_id.clone(),
            model_sha256: material_index::file_digest(&model, &cancel).unwrap(),
            model_identity: material_index::file_identity(&model).unwrap(),
            language: request.language.clone(),
            segments: vec![SpeechSegment {
                start_us: 0, end_us: 4_000_000, text: "甲乙丙丁".into(),
                words: (0..4).map(|i| SpeechWord {
                    first: i, end: i + 1, start_us: i as u64 * 1_000_000, end_us: (i + 1) as u64 * 1_000_000,
                }).collect(),
            }],
        };
        material_index::save_speech(project, &source, &probe, &speech, &cancel).unwrap();
        let audio = AudioEvidence {
            stream: Some(speech.stream), duration_us: Some(4_000_000),
            integrated_lufs: Some(-20.0), sample_peak: Some(0.2), suspect_samples: 0,
            bpm: None, beats_us: Vec::new(),
        };
        material_index::save_audio(project, &source, &probe, &audio, &cancel).unwrap();
        let job = DialogueAnalysisJob {
            item: concat_project::model::MediaItem {
                id: "m1".into(), path: source.to_string_lossy().into_owned(),
                duration: Some(4.0), has_audio: true, ..Default::default()
            },
            visual: false,
        };
        let token = Arc::new(AtomicBool::new(false));
        let engine = Arc::new(Transcriber::new());
        let mut cached_jobs = 0;
        prepare_dialogue_analysis(project, &[job], &dirs, &engine, Some("tiny"), Some("zh".into()), &token,
            |_, _, _, reused| {
                assert!(reused);
                cached_jobs += 1;
            }).unwrap();
        // The model fixture contains plain test text, so any attempt to
        // transcribe instead of reusing existing evidence would fail.
        assert_eq!(cached_jobs, 1);
        assert!(current_dialogue_evidence(project, &probe, &dirs, Some("tiny"), Some("zh")));
        assert!(!current_dialogue_evidence(project, &probe, &dirs, Some("tiny"), Some("ja")));
        fs::write(model.with_file_name("ggml-base.bin"), b"other model").unwrap();
        assert!(!current_dialogue_evidence(project, &probe, &dirs, Some("base"), Some("zh")));
        assert_eq!(material_index::cached_audio(project, &probe), Some(audio));
        let segments = cached(&request).unwrap();
        assert_eq!(segments[0].text, "乙丙");
        assert_eq!((segments[0].start, segments[0].end), (0.0, 2.0));
        assert_eq!(segments[0].words, [
            WordTiming { first: 0, end: 1, start: 0.0, stop: 1.0 },
            WordTiming { first: 1, end: 2, start: 1.0, stop: 2.0 },
        ]);
        request.audio_stream = Some(speech.stream + 1);
        assert!(cached(&request).is_none());
        request.audio_stream = Some(speech.stream);
        request.language = None;
        assert!(cached(&request).is_none());
        request.language = speech.language.clone();
        request.model_id = "base".into();
        assert!(cached(&request).is_none());
        request.model_id = speech.model_id.clone();
        assert_eq!(cached(&request).unwrap(), segments);
        fs::write(&model, b"different weights").unwrap();
        assert!(cached(&request).is_none());
        assert!(material_index::cached_probe(project, "m1", &source).is_some());
        fs::write(&source, b"different source").unwrap();
        assert!(material_index::cached_probe(project, "m1", &source).is_none());
        assert_eq!(material_index::cached_speech(project, &probe), Some(speech));
    }

    #[test]
    fn cached_captions_require_complete_word_coverage_only_at_a_cut() {
        let mut segment = SpeechSegment {
            start_us: 0, end_us: 3_000_000, text: "甲乙丙".into(),
            words: vec![
                SpeechWord { first: 0, end: 1, start_us: 0, end_us: 1_000_000 },
                SpeechWord { first: 2, end: 3, start_us: 2_000_000, end_us: 3_000_000 },
            ],
        };
        assert_eq!(speech_window(vec![segment.clone()], 0, 3_000_000).unwrap()[0].text, "甲乙丙");
        assert!(speech_window(vec![segment.clone()], 1_000_000, 3_000_000).is_none());
        segment.text = "甲，丙".into();
        assert_eq!(speech_window(vec![segment], 1_000_000, 3_000_000).unwrap()[0].text, "丙");
    }

    #[test]
    fn cached_captions_fall_back_on_unaligned_trim_and_bad_offsets() {
        let mut segment = SpeechSegment {
            start_us: 0, end_us: 1_000_000, text: "你好".into(), words: Vec::new(),
        };
        assert!(speech_window(vec![segment.clone()], 0, 1_000_000).is_some());
        assert!(speech_window(vec![segment.clone()], 100_000, 1_000_000).is_none());
        assert!(speech_window(vec![segment.clone()], 1_000_000, 2_000_000).unwrap().is_empty());
        segment.words.push(SpeechWord { first: 0, end: 3, start_us: 0, end_us: 500_000 });
        assert!(speech_window(vec![segment], 0, 1_000_000).is_none());
    }

    use concat_project::model::MediaKind;
    const CUTAWAY: (&str, MediaKind) = ("tone.mp4", MediaKind::Video);
    const MUSIC: (&str, MediaKind) = ("beat120.wav", MediaKind::Audio);

    #[test]
    #[ignore = "requires local speech video, tiny.en, and an empty evidence folder"]
    fn local_dialogue_rough_cut_uses_real_recognition_and_source_audio() {
        real_dialogue_project(&[]);
    }

    #[test]
    #[ignore = "requires sample4k-voice.mp4, tone.mp4 and isolated tiny.en"]
    fn local_dialogue_indexed_b_roll() {
        real_dialogue_project(&[CUTAWAY]);
    }

    #[test]
    #[ignore = "requires sample4k-voice.mp4, beat120.wav and isolated tiny.en"]
    fn local_dialogue_indexed_music_bed() {
        real_dialogue_project(&[MUSIC]);
    }

    #[test]
    #[ignore = "requires sample4k-voice.mp4, tone.mp4, beat120.wav and isolated tiny.en"]
    fn local_dialogue_indexed_finish() {
        real_dialogue_project(&[CUTAWAY, MUSIC]);
    }

    #[test]
    #[ignore = "requires sample4k-voice.mp4, tone.mp4, beat120.wav and isolated tiny.en"]
    fn local_dialogue_one_click_finish() {
        use concat_autoedit::{Session, Stage, Verdict};
        use concat_project::{DocumentSettings, Editor, Project};
        use concat_project::model::{ClipKind, MediaItem, TrackRole};
        use serde_json::json;
        use std::{env, fs, path::PathBuf};

        let source = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_SOURCE").unwrap());
        let root = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        assert!(root.is_absolute() && root.join("whisper-models/ggml-tiny.en.bin").is_file());
        let dirs = AppDirs::under(&root);
        let folder = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").unwrap()).join("auto-finish-project");
        fs::create_dir(&folder).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let engine = Arc::new(Transcriber::new());
        let mut project = Project::new();
        let mut hashes = Vec::new();
        for (i, (path, kind)) in [
            (source.clone(), MediaKind::Video),
            (source.with_file_name("tone.mp4"), MediaKind::Video),
            (source.with_file_name("beat120.wav"), MediaKind::Audio),
        ].into_iter().enumerate() {
            let id = format!("m{}", i+1);
            // Probe ordinary media metadata as import does, without creating
            // any of the director-specific persistent index files.
            let info = concat_media::probe(&path).unwrap();
            hashes.push(material_index::file_digest(&path, &cancel).unwrap());
            project.media.push(MediaItem {
                id: id.clone(), name: path.file_name().unwrap().to_string_lossy().into_owned(),
                path: path.to_string_lossy().into_owned(), kind,
                duration: info.duration.map(|duration| duration.as_f64()),
                width: info.video.as_ref().map(|video| video.width),
                height: info.video.as_ref().map(|video| video.height),
                has_audio: !info.audio_streams.is_empty(), ..Default::default()
            });
            assert!(material_index::cached_probe(&folder, &id, &path).is_none());
        }
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let settings = DocumentSettings {name:"One click finish QA".into(),width:1920,height:1080,
            rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let path = folder.join("concat.json");
        let original = serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path, &original).unwrap();
        let jobs = dialogue_analysis_jobs(&before, Some("m2"), Some("m3")).unwrap();
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs.iter().map(|job| (job.item.id.as_str(),job.visual)).collect::<Vec<_>>(),
            vec![("m1",false),("m2",true),("m3",false)]);
        let mut first = Vec::new();
        prepare_dialogue_analysis(&folder, &jobs, &dirs, &engine, Some("tiny.en"), None, &cancel,
            |i,n,name,cached| first.push(json!({"index":i,"total":n,"name":name,"cached":cached}))).unwrap();
        assert_eq!(first.len(),3);
        assert!(first.iter().all(|event|event["cached"] == false));
        let mut second = Vec::new();
        prepare_dialogue_analysis(&folder, &jobs, &dirs, &engine, Some("tiny.en"), None, &cancel,
            |i,n,name,cached| second.push(json!({"index":i,"total":n,"name":name,"cached":cached}))).unwrap();
        assert_eq!(second.len(),3);
        assert!(second.iter().all(|event|event["cached"] == true));
        assert_eq!(fs::read(&path).unwrap(),original);
        let voice_probe = material_index::cached_probe(&folder,"m1",&source).unwrap();
        let speech = material_index::cached_speech(&folder, &voice_probe).unwrap();
        assert_eq!(speech.model_id,"tiny.en");
        assert!(!speech.segments.is_empty());
        let mut cues = indexed_dialogue_cues(&folder, &before.media, &dirs);
        let voice_ids = jobs.iter().filter(|job| !job.visual && job.item.kind == MediaKind::Video)
            .map(|job| job.item.id.clone()).collect::<Vec<_>>();
        cues.retain(|cue| voice_ids.contains(&cue.media_id));
        assert!(!cues.is_empty() && cues.iter().all(|cue|cue.media_id=="m1"));
        let candidate = concat_autoedit::highlights::indexed_dialogue_cut(&before, &cues, 30.0).unwrap();
        let mut evidence = concat_autoedit::active_material(&before);
        let clips: Vec<_> = before.active().clips.iter().map(|clip|clip.as_ref()).collect();
        material_index::attach_director_evidence(&folder,&before.media,&clips,&mut evidence);
        let candidate = concat_autoedit::highlights::add_dialogue_b_roll(&before,&evidence,candidate,"m2").unwrap();
        let item = before.media_by_id("m3").unwrap();
        let (audio, bed) = cached_music_bed(&folder,item,&dirs).unwrap();
        assert!(bed.segments.is_empty());
        assert!((audio.bpm.unwrap()-120.0).abs()<=3.0);
        let analysis = concat_autoedit::music_bed::MusicAnalysis {media_id:&item.id,stream:bed.stream,
            duration_us:audio.duration_us.unwrap(),integrated_lufs:audio.integrated_lufs.unwrap(),
            bpm:audio.bpm,speech_detected:false};
        let candidate = concat_autoedit::music_bed::add_music_bed(&before,candidate,
            concat_autoedit::highlights::media(&before,"m3").unwrap(),analysis).unwrap();
        assert_eq!(candidate.audio_assets,vec!["m1","m3"]);
        let session=Session::local_rough_cut(&folder,Ok(candidate));
        assert_eq!(session.adoptable(),1);
        let Stage::Ready(offers)=session.stage() else {panic!("missing offer")};
        assert!(matches!(offers[0].verdict,Verdict::Clean(_)));
        assert_eq!(fs::read(&path).unwrap(),original);
        assert_eq!(editor.project(),&before);
        editor.apply(offers[0].candidate.as_batch()).unwrap();
        let current=editor.project();
        let cut=current.active();
        assert_eq!(current.media,before.media);
        assert_eq!(current.timelines.len(),before.timelines.len()+1);
        assert_eq!(current.timelines[0],before.timelines[0]);
        let video:Vec<_>=cut.clips.iter().filter(|clip|clip.kind==ClipKind::Video).collect();
        let caption:Vec<_>=cut.clips.iter().filter(|clip|clip.kind==ClipKind::Text).collect();
        let voice:Vec<_>=video.iter().filter(|clip|clip.media_id=="m1").collect();
        let cutaway:Vec<_>=video.iter().copied().filter(|clip|clip.media_id=="m2").collect();
        let music:Vec<_>=cut.clips.iter().filter(|clip|clip.media_id=="m3").collect();
        let lane=|id:&str|cut.tracks.iter().position(|track|track.id==id).unwrap();
        assert!(!voice.is_empty() && !caption.is_empty() && !cutaway.is_empty() && music.len()==1);
        assert!(voice.iter().all(|clip|clip.muted!=Some(true)&&clip.audio_stream==Some(speech.stream)));
        assert!(cutaway.iter().all(|clip|clip.muted==Some(true)));
        assert!(lane(&voice[0].track_id)<lane(&cutaway[0].track_id));
        assert!(lane(&cutaway[0].track_id)<lane(&caption[0].track_id));
        assert_eq!(cut.tracks[lane(&music[0].track_id)].role,Some(TrackRole::AudioB));
        assert!(music[0].volume>0.0&&music[0].volume<=concat_autoedit::db_to_linear(-18.0));
        assert!((voice.iter().map(|clip|clip.duration).sum::<f64>()-cut.duration()).abs()<1e-6);
        let rows=|clips:&Vec<&std::sync::Arc<concat_project::model::Clip>>|clips.iter().map(|clip|json!({
            "start":clip.start,"duration":clip.duration,"sourceStart":clip.source_start,
            "muted":clip.muted,"volume":clip.volume,"stream":clip.audio_stream
        })).collect::<Vec<_>>();
        for (item,hash) in current.media.iter().zip(&hashes) {
            assert_eq!(material_index::file_digest(Path::new(&item.path),&cancel).unwrap(),*hash);
        }
        let report=json!({"sourceSha256":hashes[0],"sourceSegments":speech.segments.len(),
            "cutDuration":cut.duration(),"timelineId":cut.id,"videoClips":video.len(),"captionClips":caption.len(),
            "stream":speech.stream,"firstAnalysis":first,"secondAnalysis":second,
            "extra":{"name":"tone.mp4","sha256":hashes[1],"clips":rows(&cutaway)},
            "music":{"name":"beat120.wav","sha256":hashes[2],"clips":rows(&music),
                "bpm":audio.bpm,"lufs":audio.integrated_lufs}});
        fs::write(&path,serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
        fs::write(folder.join("dialogue-summary.json"),serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }

    #[test]
    #[ignore = "requires generated mono PCM speech fixture with known inserted silence"]
    fn local_dialogue_pause_cut_uses_real_detector_and_pcm_fixture() {
        use concat_autoedit::{Session, Stage, Verdict, highlights::{DialogueCue, DialogueWord,indexed_dialogue_pause_cut}};
        use concat_project::{DocumentSettings, Editor, Project};
        use concat_project::model::{ClipKind, MediaItem, MediaKind};
        use serde_json::{Value,json};
        use std::{env,fs,path::PathBuf};
        let fixture=PathBuf::from(env::var_os("BOBBYCAT_PAUSE_FIXTURE").unwrap());
        let folder=PathBuf::from(env::var_os("BOBBYCAT_PAUSE_EVIDENCE").unwrap());
        fs::create_dir(&folder).unwrap();
        let metadata:Value=serde_json::from_slice(&fs::read(fixture.with_file_name("fixture-meta.json")).unwrap()).unwrap();
        let root=PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        let dirs=AppDirs::under(&root);
        let cancel=Arc::new(AtomicBool::new(false));
        let source_hash=material_index::file_digest(&fixture,&cancel).unwrap();
        assert_eq!(source_hash,metadata["fixtureSha256"].as_str().unwrap());
        let info=concat_media::probe(&fixture).unwrap();
        let duration=info.duration.unwrap().as_f64();
        assert!((duration-metadata["duration"].as_f64().unwrap()).abs()<0.001);
        let stream=info.audio_streams[0].index;
        let dimensions=info.video.as_ref().unwrap();
        let mut project=Project::new();
        project.media.push(MediaItem{id:"m1".into(),path:fixture.to_string_lossy().into_owned(),
            name:"Speech fixture with known inserted pause".into(),kind:MediaKind::Video,
            duration:Some(duration),width:Some(dimensions.width),height:Some(dimensions.height),
            has_audio:true,..Default::default()});
        let cue=DialogueCue{media_id:"m1".into(),audio_stream:stream,start:0.0,end:duration,
            text:metadata["text"].as_str().unwrap().into(),
            words:metadata["words"].as_array().unwrap().iter().map(|word|DialogueWord{
                first:word["first"].as_u64().unwrap() as usize,
                end_char:word["end"].as_u64().unwrap() as usize,
                start_seconds:word["start"].as_f64().unwrap(),
                end_seconds:word["stop"].as_f64().unwrap()
            }).collect()};
        assert!(cue.words.len()>2);
        let mut editor=Editor::from_document(&json!(project)).unwrap();
        let before=editor.project().clone();
        let settings=DocumentSettings{name:"Pause QA".into(),width:1920,height:1080,
            rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let path=folder.join("concat.json");
        let original=serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path,&original).unwrap();
        let mut detected=Vec::new();
        let candidate=indexed_dialogue_pause_cut(&before,&[cue.clone()],duration,|cue|{
            detected=concat_speech::pauses::detect_with_margin(&dirs,
                fixture.to_str().unwrap(),cue.start,cue.end-cue.start,Some(cue.audio_stream),1.0,0.15)?;
            Ok(detected.clone())
        }).unwrap();
        let safe_start=cue.words[1].end_seconds+0.15;
        let safe_end=cue.words[2].start_seconds-0.15;
        let chosen=detected.iter().map(|&(a,b)|(a.max(safe_start),b.min(safe_end)))
            .filter(|(a,b)|b-a>=0.5).max_by(|a,b|(a.1-a.0).total_cmp(&(b.1-b.0))).unwrap();
        assert!(chosen.0>=metadata["zeroStart"].as_f64().unwrap());
        assert!(chosen.1<=metadata["zeroEnd"].as_f64().unwrap());
        let expected=duration-(chosen.1-chosen.0);
        let session=Session::local_rough_cut(&folder,Ok(candidate));
        assert_eq!(session.adoptable(),1);
        let Stage::Ready(offers)=session.stage() else {panic!("missing preview")};
        assert!(matches!(offers[0].verdict,Verdict::Clean(_)));
        assert_eq!(fs::read(&path).unwrap(),original);
        editor.apply(offers[0].candidate.as_batch()).unwrap();
        let current=editor.project();
        assert_eq!(current.timelines[0],before.timelines[0]);
        assert_eq!(current.media,before.media);
        let timeline=current.active();
        let video:Vec<_>=timeline.clips.iter().filter(|c|c.kind==ClipKind::Video).collect();
        assert_eq!(video.len(),2);
        assert!((video[0].source_start).abs()<1e-8);
        assert!((video[0].duration-chosen.0).abs()<1e-8);
        assert!((video[1].source_start-chosen.1).abs()<1e-8);
        assert!((video[1].duration-(duration-chosen.1)).abs()<1e-8);
        assert!((timeline.duration()-expected).abs()<1e-8);
        assert!(video.iter().all(|c|c.audio_stream==Some(stream)&&c.muted!=Some(true)));
        let captions:Vec<_>=timeline.clips.iter().filter(|c|c.kind==ClipKind::Text).collect();
        assert_eq!(captions.iter().map(|c|c.text.as_ref().unwrap().content.as_str()).collect::<String>(),cue.text);
        let tokens:Vec<_>=captions.iter().flat_map(|c|{
            c.text.as_ref().unwrap().highlight.as_ref().unwrap().tokens.iter()
                .map(move |token| (c.start+token.start,c.start+token.stop,token.origin))
        }).collect();
        assert_eq!(tokens.len(),cue.words.len());
        for (i,(start,stop,origin)) in tokens.iter().enumerate() {
            let shift=if i<2 {0.0}else{chosen.1-chosen.0};
            assert!((*start-(cue.words[i].start_seconds-shift)).abs()<1e-8);
            assert!((*stop-(cue.words[i].end_seconds-shift)).abs()<1e-8);
            assert_eq!(*origin,concat_project::caption_timing::TimingOrigin::Recognizer);
        }
        assert_eq!(material_index::file_digest(&fixture,&cancel).unwrap(),source_hash);
        let report=json!({"fixtureSha256":source_hash,"timingProvenance":metadata["timingProvenance"],
            "detected":detected,"chosen":chosen,"sourceDuration":duration,"cutDuration":timeline.duration(),
            "timelineId":timeline.id,"captionClips":captions.len(),"videoClips":video.len(),
            "sourceRanges":video.iter().map(|c|json!([c.source_start,c.source_start+c.duration])).collect::<Vec<_>>()});
        fs::write(&path,serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
        fs::write(folder.join("pause-summary.json"),serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }

    #[test]
    #[ignore = "requires R13 aligned pause fixture, generated tone bed and isolated tiny.en"]
    fn local_dialogue_ducking_real_audio_candidate_and_undo() {
        use concat_autoedit::{Session, Stage, Verdict, highlights::{DialogueCue,DialogueWord,indexed_dialogue_cut},
            music_bed::{MusicAnalysis,add_music_bed,add_verified_speech_ducking}};
        use concat_project::{DocumentSettings,Editor,Project,to_document};
        use concat_project::model::{ClipKind,MediaItem,MediaKind,KeyProperty};
        use serde_json::{Value,json};
        use std::{env,fs,path::PathBuf};
        let fixture=PathBuf::from(env::var_os("BOBBYCAT_DUCK_FIXTURE").unwrap());
        let tone=PathBuf::from(env::var_os("BOBBYCAT_DUCK_TONE").unwrap());
        let folder=PathBuf::from(env::var_os("BOBBYCAT_DUCK_EVIDENCE").unwrap());
        fs::create_dir(&folder).unwrap();
        let root=PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        assert!(root.join("whisper-models/ggml-tiny.en.bin").is_file());
        let dirs=AppDirs::under(&root);
        let cancel=Arc::new(AtomicBool::new(false));
        let engine=Arc::new(Transcriber::new());
        let metadata:Value=serde_json::from_slice(&fs::read(fixture.with_file_name("fixture-meta.json")).unwrap()).unwrap();
        let fixture_hash=material_index::file_digest(&fixture,&cancel).unwrap();
        let tone_hash=material_index::file_digest(&tone,&cancel).unwrap();
        assert_eq!(fixture_hash,metadata["fixtureSha256"].as_str().unwrap());
        let mut project=Project::new();
        for (id,source,kind) in [("m1",&fixture,MediaKind::Video),("m2",&tone,MediaKind::Audio)] {
            let info=concat_media::probe(source).unwrap();
            project.media.push(MediaItem{id:id.into(),name:source.file_name().unwrap().to_string_lossy().into_owned(),
                path:source.to_string_lossy().into_owned(),kind,duration:info.duration.map(|d|d.as_f64()),
                width:info.video.as_ref().map(|v|v.width),height:info.video.as_ref().map(|v|v.height),
                has_audio:!info.audio_streams.is_empty(),..Default::default()});
        }
        let mut editor=Editor::from_document(&json!(project)).unwrap();
        let before=editor.project().clone();
        let settings=DocumentSettings{name:"Real dialogue ducking QA".into(),width:640,height:360,
            rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let path=folder.join("concat.json");
        let original=serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path,&original).unwrap();
        let jobs=dialogue_analysis_jobs(&before,None,Some("m2")).unwrap();
        prepare_dialogue_analysis(&folder,&jobs,&dirs,&engine,Some("tiny.en"),None,&cancel,|_,_,_,_|{}).unwrap();
        let probe=material_index::cached_probe(&folder,"m1",&fixture).unwrap();
        let speech=material_index::cached_speech(&folder,&probe).unwrap();
        assert!(!speech.segments.is_empty());
        // Keep the fixture's entire controlled 6.9s cue, including the inserted
        // silence. Fresh ASR may split it into segments and omit that gap.
        // The verified source stream/cache and real VAD still use the same
        // worker as the desktop, while these word times carry the R13 provenance.
        let duration=metadata["duration"].as_f64().unwrap();
        assert!((duration-6.9).abs()<1e-8);
        let cue=DialogueCue{media_id:"m1".into(),audio_stream:speech.stream,start:0.0,end:duration,
            text:metadata["text"].as_str().unwrap().into(),words:metadata["words"].as_array().unwrap()
                .iter().map(|word|DialogueWord{first:word["first"].as_u64().unwrap() as usize,
                    end_char:word["end"].as_u64().unwrap() as usize,start_seconds:word["start"].as_f64().unwrap(),
                    end_seconds:word["stop"].as_f64().unwrap()}).collect()};
        let cut=indexed_dialogue_cut(&before,&[cue],30.0).unwrap();
        let item=before.media_by_id("m2").unwrap();
        let (audio,bed)=cached_music_bed(&folder,item,&dirs).unwrap();
        assert!(bed.segments.is_empty());
        assert!(audio.duration_us.unwrap()>=6_900_000);
        let music=concat_autoedit::highlights::media(&before,"m2").unwrap();
        let ordinary=add_music_bed(&before,cut,music,MusicAnalysis{media_id:&item.id,stream:bed.stream,
            duration_us:audio.duration_us.unwrap(),integrated_lufs:audio.integrated_lufs.unwrap(),
            bpm:audio.bpm,speech_detected:false}).unwrap();
        let mut vad=Vec::new();
        let ducked=add_verified_speech_ducking(ordinary.clone(),|voice|{
            let spans=detect_verified_voice_activity(&folder,&before,&dirs,voice,&cancel)?;
            vad.extend(spans.iter().copied());
            Ok(spans)
        }).unwrap();
        assert!(vad.iter().any(|&(a,b)|a<1.5&&b>0.5));
        assert!(vad.iter().any(|&(a,b)|a<6.5&&b>4.5));
        assert!(!vad.iter().any(|&(a,b)|a<2.9&&b>3.3),"VAD bridges the known silent centre");
        assert_eq!(ordinary.commands[..2],ducked.commands[..2]);
        for (name,candidate) in [("ordinary",ordinary),("ducked",ducked)] {
            let session=Session::local_rough_cut(&folder,Ok(candidate));
            assert_eq!(session.adoptable(),1);
            let Stage::Ready(offers)=session.stage() else {panic!("candidate unavailable")};
            assert!(matches!(offers[0].verdict,Verdict::Clean(_)));
            assert_eq!(fs::read(&path).unwrap(),original);
            editor.apply(offers[0].candidate.as_batch()).unwrap();
            let current=editor.project();
            assert_eq!(current.timelines[0],before.timelines[0]);
            assert_eq!(current.media,before.media);
            assert!((current.active().duration()-duration).abs()<1e-8);
            let music=current.active().clips.iter().find(|c|c.media_id=="m2").unwrap();
            assert_eq!(music.is_keyed(KeyProperty::Volume),name=="ducked");
            let voice=current.active().clips.iter().find(|c|c.media_id=="m1"&&c.kind==ClipKind::Video).unwrap();
            assert_eq!((voice.source_start,voice.duration),(0.0,duration));
            assert_ne!(voice.muted,Some(true));
            let dir=folder.join(format!("{name}-project"));fs::create_dir(&dir).unwrap();
            fs::write(dir.join("concat.json"),serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
            // Only copies are changed for isolated stem exports.
            for stem in ["bed","voice"] {
                let mut copy=current.clone();
                for clip in &mut copy.active_mut().clips {
                    if (stem=="bed"&&clip.media_id=="m1")||(stem=="voice"&&clip.media_id=="m2") {
                        Arc::make_mut(clip).muted=Some(true);
                    }
                }
                let dir=folder.join(format!("{name}-{stem}-project"));fs::create_dir(&dir).unwrap();
                fs::write(dir.join("concat.json"),serde_json::to_vec_pretty(&to_document(&settings,&copy)).unwrap()).unwrap();
            }
            assert!(editor.undo());
            assert_eq!(editor.project(),&before);
        }
        assert_eq!(material_index::file_digest(&fixture,&cancel).unwrap(),fixture_hash);
        assert_eq!(material_index::file_digest(&tone,&cancel).unwrap(),tone_hash);
        fs::write(folder.join("ducking-summary.json"),serde_json::to_vec_pretty(&json!({
            "sourceSha256":fixture_hash,"toneSha256":tone_hash,"source":fixture,"tone":tone,
            "duration":duration,"zeroStart":metadata["zeroStart"],"zeroEnd":metadata["zeroEnd"],
            "timingProvenance":metadata["timingProvenance"],"vad":vad,"wholeCue":true,"oneUndoEach":true
        })).unwrap()).unwrap();
    }

    #[test]
    #[ignore = "requires isolated real example source and local ASR model"]
    fn local_topic_finish_real_transcription_candidate_and_undo() {
        use concat_project::{Editor, Project, DocumentSettings};
        use concat_project::model::{ClipKind, MediaItem, MediaKind};
        use std::{fs, path::PathBuf};
        let source=PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_SOURCE").unwrap());
        let root=PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        let folder=PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").unwrap()).join("topic-project");
        fs::create_dir_all(&folder).unwrap();
        assert!(root.join("whisper-models/ggml-tiny.en.bin").is_file());
        let dirs=AppDirs::under(&root);
        let cancel=Arc::new(AtomicBool::new(false));
        let digest=material_index::file_digest(&source,&cancel).unwrap();
        let (probe,_)=material_index::analyze_probe(&folder,"m1",&source,&cancel).unwrap();
        let mut project=Project::new();
        project.media.push(MediaItem { id:"m1".into(),kind:MediaKind::Video,path:source.to_string_lossy().into_owned(),name:"Fixture speech".into(),
            duration:Some(probe.media.duration_us.unwrap() as f64/1_000_000.0),has_audio:true,..Default::default() });
        let mut editor=Editor::from_document(&serde_json::json!(project)).unwrap();
        let before=editor.project().clone();
        let settings=DocumentSettings{name:"Topic QA".into(),width:1920,height:1080,rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let path=folder.join("concat.json");
        let original=serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path,&original).unwrap();
        let jobs=dialogue_analysis_jobs(&before,None,None).unwrap();
        prepare_dialogue_analysis(&folder,&jobs,&dirs,&Arc::new(Transcriber::new()),Some("tiny.en"),None,&cancel,|_,_,_,_|{}).unwrap();
        let cues=indexed_dialogue_cues(&folder,&before.media,&dirs);
        assert!(cues.iter().any(|cue|cue.text.to_lowercase().contains("hello")));
        let candidate=concat_autoedit::highlights::indexed_topic_dialogue_cut(&before,&cues,30.0,"hello").unwrap();
        assert!(concat_autoedit::highlights::indexed_topic_dialogue_cut(&before,&cues,30.0,"zz-no-evidence-zz").is_err());
        let session=concat_autoedit::Session::local_rough_cut(&folder,Ok(candidate.clone()));
        assert_eq!(session.adoptable(),1);
        assert_eq!(fs::read(&path).unwrap(),original);
        editor.apply(candidate.as_batch()).unwrap();
        let timeline=editor.project().active();
        let voices:Vec<_>=timeline.clips.iter().filter(|clip|clip.kind==ClipKind::Video).collect();
        assert!(!voices.is_empty());
        assert!(voices.iter().all(|clip|cues.iter().any(|cue|cue.text.to_lowercase().contains("hello")
            && cue.start==clip.source_start && (cue.end-cue.start-clip.duration).abs()<1e-8
            && clip.audio_stream==Some(cue.audio_stream))));
        let captions:Vec<_>=timeline.clips.iter().filter(|clip|clip.kind==ClipKind::Text).collect();
        assert!(!captions.is_empty());
        assert_eq!(editor.project().timelines[0],before.timelines[0]);
        let rendered=serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path,&rendered).unwrap();
        fs::write(folder.join("dialogue-summary.json"),serde_json::to_vec_pretty(&serde_json::json!({
            "topic":"hello","sourceSha256":digest,"cutDuration":timeline.duration(),"timelineId":timeline.id,
            "captionClips":captions.len(),"videoClips":voices.len(),"sourceRanges":voices.iter().map(|clip|[clip.source_start,clip.source_start+clip.duration]).collect::<Vec<_>>()
        })).unwrap()).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
        assert_eq!(material_index::file_digest(&source,&cancel).unwrap(),digest);
    }

    #[test]
    #[ignore = "requires generated moving/dark videos sharing local speech and isolated tiny.en"]
    fn local_visual_topic_finish_real_picture_transcription_candidate_and_undo() {
        use concat_autoedit::{Session, Stage, Verdict, highlights::indexed_topic_dialogue_cut};
        use concat_project::{Editor, Project, DocumentSettings, from_document};
        use concat_project::model::{ClipKind, MediaItem, MediaKind};
        use serde_json::json;
        use std::{fs, path::PathBuf};
        let source = PathBuf::from(std::env::var_os("BOBBYCAT_VISUAL_TOPIC_FIXTURES").unwrap());
        let root = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        let folder = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").unwrap())
            .join("visual-topic-project");
        fs::create_dir_all(&folder).unwrap();
        assert!(root.join("whisper-models/ggml-tiny.en.bin").is_file());
        let dirs = AppDirs::under(&root);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut project = Project::new();
        let mut digests = Vec::new();
        for (id, filename) in [("m1", "moving-voice.mp4"), ("m2", "dark-voice.mp4")] {
            let path = source.join(filename);
            digests.push(material_index::file_digest(&path, &cancel).unwrap());
            let probe = concat_media::probe(&path).unwrap();
            project.media.push(MediaItem {
                id: id.into(), kind: MediaKind::Video, path: path.to_string_lossy().into_owned(),
                name: filename.into(), duration: probe.duration.map(|duration| duration.as_f64()),
                width: probe.video.as_ref().map(|video| video.width),
                height: probe.video.as_ref().map(|video| video.height),
                has_audio: !probe.audio_streams.is_empty(), ..Default::default()
            });
        }
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let settings = DocumentSettings {
            name: "Visual topic QA".into(), width: 640, height: 360,
            rate_num: 30, rate_den: 1, canvas: [0, 0, 0, 255],
        };
        let path = folder.join("concat.json");
        let original = serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path, &original).unwrap();
        let jobs = dialogue_analysis_jobs(&before, None, None).unwrap();
        assert_eq!(jobs.len(), 2);
        prepare_dialogue_analysis(&folder, &jobs, &dirs, &Arc::new(Transcriber::new()),
            Some("tiny.en"), None, &cancel, |_, _, _, _| {}).unwrap();
        let mut cues = indexed_dialogue_cues(&folder, &before.media, &dirs);
        assert!(["m1", "m2"].iter().all(|id| cues.iter().any(|cue|
            cue.media_id == *id && cue.text.to_lowercase().contains("hello"))));
        let unfiltered = indexed_topic_dialogue_cut(&before, &cues, 30.0, "hello").unwrap();
        assert!(unfiltered.audio_assets.contains(&"m1".into()));
        assert!(unfiltered.audio_assets.contains(&"m2".into()));
        let (matched, accepted) = filter_visual_topic_cues(
            &folder, &before.media, &mut cues, "hello", &cancel,
        ).unwrap();
        assert!(matched > accepted && accepted > 0);
        assert!(cues.iter().all(|cue| cue.media_id == "m1"));
        let moving = material_index::cached_visual(&folder, "m1", &source.join("moving-voice.mp4")).unwrap();
        let dark = material_index::cached_visual(&folder, "m2", &source.join("dark-voice.mp4")).unwrap();
        assert!(moving.sample_count > 0 && dark.sample_count > 0);
        assert!(dark.quality_flags.iter().any(|flag| flag.code == "dark"));
        let candidate = indexed_topic_dialogue_cut(&before, &cues, 30.0, "hello").unwrap();
        let session = Session::local_rough_cut(&folder, Ok(candidate));
        assert_eq!(session.adoptable(), 1);
        let Stage::Ready(offers) = session.stage() else { panic!("missing offer") };
        let Verdict::Clean(attempt) = &offers[0].verdict else { panic!("unclean offer") };
        let reviewed = from_document(attempt.diff.document()).unwrap();
        assert_eq!(editor.project(), &before);
        assert_eq!(fs::read(&path).unwrap(), original);
        editor.apply(offers[0].candidate.as_batch()).unwrap();
        let timeline = editor.project().active();
        assert_eq!(timeline, reviewed.active());
        let voices: Vec<_> = timeline.clips.iter().filter(|clip| clip.kind == ClipKind::Video).collect();
        let captions: Vec<_> = timeline.clips.iter().filter(|clip| clip.kind == ClipKind::Text).collect();
        assert!(!voices.is_empty() && !captions.is_empty());
        assert!(voices.iter().all(|clip| cues.iter().any(|cue| clip.media_id == cue.media_id
            && cue.start == clip.source_start && (cue.end-cue.start-clip.duration).abs() < 1e-8
            && clip.audio_stream == Some(cue.audio_stream))));
        fs::write(&path, serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
        fs::write(folder.join("visual-topic-summary.json"), serde_json::to_vec_pretty(&json!({
            "matched": matched, "accepted": accepted, "cutDuration": timeline.duration(),
            "captionClips": captions.len(), "videoClips": voices.len(), "timelineId": timeline.id,
            "movingSamples": moving.sample_count, "darkSamples": dark.sample_count,
            "darkFlags": dark.quality_flags, "sourceSha256": digests,
        })).unwrap()).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        for (item, digest) in before.media.iter().zip(&digests) {
            assert_eq!(&material_index::file_digest(Path::new(&item.path), &cancel).unwrap(), digest);
        }
    }

    fn real_dialogue_project(extras: &[(&str, MediaKind)]) {
        use concat_project::{Editor, Project, DocumentSettings};
        use concat_project::model::{ClipKind, MediaItem, TrackRole};
        use std::{fs, path::PathBuf};
        let source = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_SOURCE").unwrap());
        let folder = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").unwrap());
        let folder = match extras {
            [] => folder,
            [(name, _)] => folder.join(format!("{name}-project")),
            _ => folder.join("finish-project"),
        };
        fs::create_dir(&folder).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let digest = material_index::file_digest(&source, &cancel).unwrap();
        let (probe, _) = material_index::analyze_probe(&folder, "m1", &source, &cancel).unwrap();
        let audio = analyze_audio(&folder,&source,&probe,&cancel).unwrap();
        let dirs = if !extras.is_empty() {
            let root = std::env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap();
            assert!(Path::new(&root).is_absolute());
            assert!(Path::new(&root).join("whisper-models/ggml-tiny.en.bin").is_file());
            AppDirs::under(Path::new(&root))
        } else {
            AppDirs::locate().unwrap()
        };
        let speech = analyze_speech(&folder,&source,&probe,&audio,&dirs,&Arc::new(Transcriber::new()),Some("tiny.en"),None,&cancel).unwrap().unwrap();
        assert!(!speech.segments.is_empty());
        let [width,height] = probe.media.dimensions.unwrap();
        let mut project=Project::new();
        project.media.push(MediaItem {
            id:"m1".into(),path:source.to_string_lossy().into_owned(),
            name:"Fixture speech".into(), duration:Some(probe.media.duration_us.unwrap() as f64/1_000_000.0),
            width:Some(width), height:Some(height), has_audio:true, ..Default::default()
        });
        let mut reports = Vec::new();
        for (i, &(name, kind)) in extras.iter().enumerate() {
            let id = format!("m{}", i + 2);
            assert_eq!(speech.model_id, "tiny.en");
            let side = source.with_file_name(name);
            let (probe, _) = material_index::analyze_probe(&folder, &id, &side, &cancel).unwrap();
            let info = &probe.media;
            assert_eq!(info.dimensions.is_some(), kind == MediaKind::Video);
            assert!(!info.audio_streams.is_empty());
            project.media.push(MediaItem {
                id: id.clone(), path: side.to_string_lossy().into_owned(), name: name.into(), kind,
                duration: Some(info.duration_us.unwrap() as f64 / 1_000_000.0),
                width: info.dimensions.map(|d| d[0]), height: info.dimensions.map(|d| d[1]),
                has_audio: !info.audio_streams.is_empty(), ..Default::default()
            });
            let mut extra_summary = serde_json::json!({"name": name, "sha256": probe.source_sha256});
            if kind == MediaKind::Video {
                let (visual, _) = material_index::analyze_visual(&folder, &id, &side, &cancel).unwrap();
                assert!(!visual.shots.is_empty());
                extra_summary["shots"] = visual.shots.len().into();
            } else {
                let audio = analyze_audio(&folder, &side, &probe, &cancel).unwrap();
                assert!(cached_music_bed(&folder, project.media_by_id(&id).unwrap(), &dirs).is_err());
                let bed = analyze_speech(&folder, &side, &probe, &audio, &dirs,
                    &Arc::new(Transcriber::new()), Some("tiny.en"), None, &cancel).unwrap().unwrap();
                assert_eq!(bed.model_id, "tiny.en");
                assert!(bed.segments.is_empty(), "beat fixture was classified as speech");
            }
            reports.push(extra_summary);
        }
        let mut editor=Editor::from_document(&serde_json::json!(project)).unwrap();
        let before=editor.project().clone();
        let settings=DocumentSettings{name:"Dialogue QA".into(),width:1920,height:1080,rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let path=folder.join("concat.json");
        let original=serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path,&original).unwrap();
        let mut cues=indexed_dialogue_cues(&folder,&before.media,&dirs);
        let selected = &before.media[1..];
        assert_eq!(selected.len(), extras.len());
        if let Some(item) = selected.iter().find(|item| item.kind == MediaKind::Video) {
            cues.retain(|cue| before.media_by_id(&cue.media_id).is_some_and(|m| m.path != item.path));
        }
        assert!(!cues.is_empty());
        let mut candidate=concat_autoedit::highlights::indexed_dialogue_cut(&before,&cues,30.0).unwrap();
        // As in /口播成片, layer the cutaway before adding the separate music command.
        for (item, extra_summary) in selected.iter().zip(&mut reports) {
            candidate = if item.kind == MediaKind::Video {
                let mut evidence = concat_autoedit::active_material(&before);
                let clips: Vec<_> = before.active().clips.iter().map(|clip| clip.as_ref()).collect();
                material_index::attach_director_evidence(&folder, &before.media, &clips, &mut evidence);
                concat_autoedit::highlights::add_dialogue_b_roll(&before, &evidence, candidate, &item.id).unwrap()
            } else {
                let (audio, bed) = cached_music_bed(&folder, item, &dirs).unwrap();
                assert!((audio.bpm.unwrap() - 120.0).abs() <= 3.0);
                let media = concat_autoedit::highlights::media(&before, &item.id).unwrap();
                let analysis = concat_autoedit::music_bed::MusicAnalysis {
                    media_id: &item.id, stream: bed.stream,
                    duration_us: audio.duration_us.unwrap(), integrated_lufs: audio.integrated_lufs.unwrap(),
                    bpm: audio.bpm, speech_detected: !bed.segments.is_empty(),
                };
                extra_summary["bpm"] = audio.bpm.unwrap().into();
                extra_summary["lufs"] = analysis.integrated_lufs.into();
                concat_autoedit::music_bed::add_music_bed(&before, candidate, media, analysis).unwrap()
            };
        }
        if extras.len() == 2 {
            assert_eq!(candidate.audio_assets, vec!["m1", "m3"]);
        }
        let session=concat_autoedit::Session::local_rough_cut(&folder,Ok(candidate.clone()));
        assert_eq!(session.adoptable(),1);
        assert_eq!(fs::read(&path).unwrap(),original);
        editor.apply(candidate.as_batch()).unwrap();
        let current=editor.project();
        let cut=current.active();
        let video:Vec<_>=cut.clips.iter().filter(|clip| clip.kind==ClipKind::Video).collect();
        let captions:Vec<_>=cut.clips.iter().filter(|clip| clip.kind==ClipKind::Text).collect();
        let voice: Vec<_> = video.iter().filter(|clip| clip.media_id == "m1").collect();
        assert!(!voice.is_empty() && captions.len() >= voice.len());
        assert!(voice.iter().all(|clip| clip.muted != Some(true) && clip.audio_stream == Some(speech.stream)));
        assert_eq!(current.media, before.media);
        assert_eq!(current.timelines.len(), before.timelines.len() + 1);
        let on_track = |id: &str, role| cut.tracks.iter().any(|t|
            t.id == id && t.role == Some(role) && t.visible && !t.muted);
        assert!(voice.iter().all(|v| on_track(&v.track_id, TrackRole::ARoll)));
        assert!(captions.iter().all(|c| on_track(&c.track_id, TrackRole::Caption)));
        for (item, extra_summary) in selected.iter().zip(&mut reports) {
            let hash = material_index::file_digest(Path::new(&item.path), &cancel).unwrap();
            assert_eq!(hash, extra_summary["sha256"].as_str().unwrap());
            let clips: Vec<_> = cut.clips.iter().filter(|clip| clip.media_id == item.id).collect();
            assert!(!clips.is_empty());
            extra_summary["clips"] = serde_json::Value::Array(clips.iter().map(|clip| serde_json::json!({
                "start": clip.start, "duration": clip.duration, "sourceStart": clip.source_start,
                "muted": clip.muted, "volume": clip.volume, "stream": clip.audio_stream,
            })).collect());
            let end = voice.iter().map(|clip| clip.start + clip.duration).fold(0.0, f64::max);
            assert!((end - cut.duration()).abs() < 1e-6);
            let is_video = item.kind == MediaKind::Video;
            let role = if is_video { TrackRole::BRoll } else { TrackRole::AudioB };
            for clip in &clips {
                assert!(on_track(&clip.track_id, role));
                if is_video {
                    assert_eq!((clip.kind, clip.muted), (ClipKind::Video, Some(true)));
                    assert!((0.5..=2.0).contains(&clip.duration));
                    assert!(voice.iter().any(|v| v.duration >= 4.0 && v.start < clip.start &&
                        clip.start + clip.duration < v.start + v.duration));
                } else {
                    assert_eq!(clips.len(), 1);
                    assert_eq!((clip.kind, clip.audio_stream), (ClipKind::Audio, Some(0)));
                    assert_ne!(clip.muted, Some(true));
                    assert_eq!((clip.start, clip.source_start), (0.0, 0.0));
                    assert!((clip.duration - end).abs() < 1e-6);
                    assert!(clip.volume > 0.0 && clip.volume <= concat_autoedit::db_to_linear(-18.0));
                    assert!(clip.fade_in > 0.0 && clip.fade_out > 0.0);
                }
            }
        }
        assert_eq!(current.timelines[0],before.timelines[0]);
        assert_eq!(material_index::file_digest(&source,&cancel).unwrap(),digest);
        fs::write(&path,serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
        let mut summary = serde_json::json!({
            "sourceSha256":digest,"sourceSegments":speech.segments.len(),"cutDuration":cut.duration(),
            "videoClips":video.len(),"captionClips":captions.len(),"timelineId":cut.id,"stream":speech.stream
        });
        for (key, report) in ["extra", "music"].into_iter().zip(reports) {
            summary[key] = report;
        }
        fs::write(folder.join("dialogue-summary.json"), serde_json::to_vec_pretty(&summary).unwrap()).unwrap();
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }

    #[test]
    #[ignore = "requires sample4k-voice.mp4, voice.mp4 and isolated tiny.en"]
    fn local_dialogue_shorts_use_indexed_sources() {
        use concat_autoedit::{Session, Stage, Verdict, highlights::{dialogue_shorts_preview, indexed_dialogue_shorts}};
        use concat_project::{DocumentSettings, Editor, Project, from_document, to_document};
        use concat_project::model::{ClipKind, MediaItem};
        use serde_json::json;
        use std::{env, fs, path::PathBuf};

        let source = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_SOURCE").unwrap());
        let root = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_MODEL_ROOT").unwrap());
        assert!(root.is_absolute() && root.join("whisper-models/ggml-tiny.en.bin").is_file());
        let dirs = AppDirs::under(&root);
        let folder = PathBuf::from(env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").unwrap()).join("shorts-project");
        fs::create_dir(&folder).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut project = Project::new();
        let mut hashes = Vec::new();
        // Different video sources with the same spoken recording. Index each file separately.
        for (id, path) in [("m1", source.clone()), ("m2", source.with_file_name("voice.mp4"))] {
            let (probe, _) = material_index::analyze_probe(&folder, id, &path, &cancel).unwrap();
            let audio = analyze_audio(&folder, &path, &probe, &cancel).unwrap();
            let speech = analyze_speech(&folder, &path, &probe, &audio, &dirs,
                &Arc::new(Transcriber::new()), Some("tiny.en"), None, &cancel).unwrap().unwrap();
            assert_eq!(speech.model_id, "tiny.en");
            assert_eq!(speech.segments.len(), 1);
            let [width, height] = probe.media.dimensions.unwrap();
            project.media.push(MediaItem {
                id: id.into(), path: path.to_string_lossy().into_owned(),
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                duration: Some(probe.media.duration_us.unwrap() as f64 / 1_000_000.0),
                width: Some(width), height: Some(height), has_audio: true, ..Default::default()
            });
            hashes.push(probe.source_sha256);
        }
        assert_ne!(hashes[0], hashes[1]);
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let count = before.timelines.len();
        let settings = DocumentSettings { name: "Shorts QA".into(), width: 1920, height: 1080,
            rate_num: 30, rate_den: 1, canvas: [0, 0, 0, 255] };
        let path = folder.join("concat.json");
        let original = serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
        fs::write(&path, &original).unwrap();
        let cues = indexed_dialogue_cues(&folder, &before.media, &dirs);
        assert_eq!(cues.len(), 2);
        assert!(indexed_dialogue_shorts(&before, &cues, 30.0).is_err());
        let candidate = indexed_dialogue_shorts(&before, &cues, 10.0).unwrap();
        assert_eq!(candidate.audio_assets, vec!["m1", "m2"]);
        let session = Session::local_rough_cut(&folder, Ok(candidate));
        assert_eq!(session.adoptable(), 1);
        let Stage::Ready(offers) = session.stage() else { panic!("missing offer") };
        let Verdict::Clean(attempt) = &offers[0].verdict else { panic!("unclean offer") };
        let reviewed = from_document(attempt.diff.document()).unwrap();
        let montage = dialogue_shorts_preview(&reviewed, count).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(editor.project(), &before);
        editor.apply(offers[0].candidate.as_batch()).unwrap();
        let current = editor.project();
        assert_eq!(current.media, before.media);
        assert_eq!(&current.timelines[..count], before.timelines.as_slice());
        assert_eq!(current.timelines.len(), count + 2);
        fs::write(&path, serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
        let saved = from_document(&serde_json::from_slice(&fs::read(&path).unwrap()).unwrap()).unwrap();
        assert_eq!(saved.timelines.len(), count + 2);
        assert_eq!(saved.media.len(), 2);
        assert_eq!(saved.active_timeline_id, current.active_timeline_id);
        let mut displayed = montage.active().clips.iter();
        let mut elapsed = 0.0;
        let mut shorts = Vec::new();
        for (i, timeline) in saved.timelines[count..].iter().enumerate() {
            assert_eq!(timeline.id, reviewed.timelines[count + i].id);
            let item = &saved.media[i];
            let cue = &cues[i];
            assert_eq!(material_index::file_digest(Path::new(&item.path), &cancel).unwrap(), hashes[i]);
            assert_eq!(cue.media_id, item.id);
            let mut videos = timeline.clips.iter().filter(|c| c.kind == ClipKind::Video);
            let voice = videos.next().unwrap();
            assert!(videos.next().is_none());
            assert_eq!(voice.media_id, item.id);
            assert_eq!(voice.audio_stream, Some(cue.audio_stream));
            assert_ne!(voice.muted, Some(true));
            assert_eq!(voice.start, 0.0);
            assert_eq!(micros(voice.source_start), micros(cue.start));
            assert_eq!(micros(voice.source_start + voice.duration), micros(cue.end));
            assert_eq!(micros(timeline.duration()), micros(voice.duration));
            assert!(timeline.duration() <= 10.0);
            let captions = timeline.clips.iter().filter(|c| c.kind == ClipKind::Text).count();
            assert!(captions > 0);
            for clip in &timeline.clips {
                let seen = displayed.next().unwrap();
                assert_eq!(seen.id, clip.id);
                assert_eq!(seen.kind, clip.kind);
                assert_eq!(seen.text.as_ref().map(|t| &t.content), clip.text.as_ref().map(|t| &t.content));
                assert_eq!(seen.media_id, clip.media_id);
                assert_eq!(micros(seen.start), micros(elapsed + clip.start));
                assert_eq!(micros(seen.source_start), micros(clip.source_start));
                assert_eq!(micros(seen.duration), micros(clip.duration));
            }
            elapsed += timeline.duration();
            let summary = json!({
                "timelineId":timeline.id, "cutDuration":timeline.duration(), "mediaId":item.id,
                "sourceSha256":hashes[i], "sourceSegments":1, "stream":cue.audio_stream,
                "sourceStartUs":micros(cue.start), "sourceEndUs":micros(cue.end),
                "videoClips":1, "captionClips":captions
            });
            let dir = folder.join(format!("short-{}", i + 1));
            fs::create_dir(&dir).unwrap();
            let mut copy = saved.clone();
            copy.active_timeline_id.clone_from(&timeline.id);
            let doc = to_document(&settings, &copy);
            assert_eq!(from_document(&doc).unwrap().active().id, timeline.id);
            fs::write(dir.join("concat.json"), serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
            fs::write(dir.join("dialogue-summary.json"), serde_json::to_vec_pretty(&summary).unwrap()).unwrap();
            shorts.push(summary);
        }
        assert!(displayed.next().is_none());
        assert_eq!(micros(montage.active().duration()), micros(elapsed));
        assert_ne!(shorts[0]["timelineId"], shorts[1]["timelineId"]);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
        let report = json!({"previewDuration":elapsed, "shorts":shorts});
        fs::write(folder.join("dialogue-summary.json"), serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }

    #[test]    fn beat_train_requires_regular_coverage() {
        assert!(regular_beat_train(120.0, &[0.0, 0.5, 1.0, 1.5, 2.0, 2.5]));
        assert!(!regular_beat_train(196.26, &[0.37, 0.99, 1.93, 2.22, 2.55, 2.86, 4.07, 4.65]));
    }

    #[test]
    #[ignore = "requires the independent mono tone fixture"]
    fn source_mono_peak_matches_native_samples() {
        let file = std::env::var_os("BOBBYCAT_MONO_PEAK_FIXTURE").expect("mono fixture");
        let source = Path::new(&file);
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (probe, _) = material_index::analyze_probe(root.path(), "m1", source, &cancel).unwrap();
        let result = analyze_audio(root.path(), source, &probe, &cancel).unwrap();
        let peak = result.sample_peak.unwrap();
        eprintln!("native peak={peak} dBFS={}", 20.0 * peak.log10());
        assert!((peak - 0.3073).abs() < 0.01);
    }

    #[test]
    #[ignore = "requires a local 120 BPM click fixture"]
    fn source_beat_fixture_finds_real_attacks() {
        let file = std::env::var_os("BOBBYCAT_BEAT_INDEX_FIXTURE").expect("beat fixture");
        let source = Path::new(&file);
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (probe, _) = material_index::analyze_probe(root.path(), "m1", source, &cancel).unwrap();
        let audio = analyze_audio(root.path(), source, &probe, &cancel).unwrap();
        assert!((audio.bpm.unwrap() - 120.0).abs() <= 3.0);
        assert!(audio.beats_us.len() >= 12);
        assert!(audio.beats_us.windows(2).all(|pair| pair[0] < pair[1]));
        eprintln!("beat bpm={:?} count={}", audio.bpm, audio.beats_us.len());
    }

    #[test]
    #[ignore = "requires local speech fixture and installed tiny.en model"]
    fn source_speech_fixture_reuses_model_specific_record() {
        let file = std::env::var_os("BOBBYCAT_AUDIO_INDEX_FIXTURE").expect("speech fixture");
        let source = Path::new(&file);
        let root = tempfile::tempdir().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let (probe, _) = material_index::analyze_probe(root.path(), "m1", source, &cancel).unwrap();
        let audio = analyze_audio(root.path(), source, &probe, &cancel).unwrap();
        let transcriber = Arc::new(Transcriber::new());
        let empty = AppDirs::under(&root.path().join("no-model"));
        assert!(analyze_speech(root.path(), source, &probe, &audio, &empty, &transcriber, None, None, &cancel).unwrap().is_none());
        let dirs = AppDirs::locate().unwrap();
        let speech = analyze_speech(root.path(), source, &probe, &audio, &dirs, &transcriber, Some("tiny.en"), None, &cancel).unwrap().unwrap();
        assert!(!speech.segments.is_empty());
        let words: usize = speech.segments.iter().map(|segment| segment.words.len()).sum();
        assert!(words > 0);
        assert_eq!(speech, analyze_speech(root.path(), source, &probe, &audio, &dirs, &transcriber, Some("tiny.en"), None, &cancel).unwrap().unwrap());
        eprintln!("speech model={} segments={} words={}", speech.model_id, speech.segments.len(), words);
    }

    #[test]
    #[ignore = "requires a local audio fixture"]
    fn source_audio_fixture_caches_real_measurement() {
        let file = std::env::var_os("BOBBYCAT_AUDIO_INDEX_FIXTURE").expect("audio fixture");
        let source = Path::new(&file);
        let root = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (probe, _) = material_index::analyze_probe(root.path(), "m1", source, &cancel).unwrap();
        let audio = analyze_audio(root.path(), source, &probe, &cancel).unwrap();
        assert!(audio.stream.is_some() && audio.duration_us.unwrap() > 0);
        assert!(audio.sample_peak.unwrap() > 0.0 && audio.integrated_lufs.is_some());
        assert_eq!(audio, analyze_audio(root.path(), source, &probe, &cancel).unwrap());
        eprintln!("audio stream={:?} duration={:?} lufs={:?} bpm={:?} beats={}", audio.stream, audio.duration_us, audio.integrated_lufs, audio.bpm, audio.beats_us.len());
    }
}
