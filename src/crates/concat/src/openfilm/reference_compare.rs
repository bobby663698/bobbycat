// SPDX-License-Identifier: AGPL-3.0-or-later

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use concat_core::{frame::Frame, time::Rational};
use concat_host::{
    dirs::AppDirs,
    media,
    preview::{FrameSpec, Monitor},
    titles::Titles,
};
use concat_media::{DecodeOptions, Decoder, FrameSource};
use concat_project::{DocumentSettings, Project};
use slint::{ComponentHandle, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use crate::{
    host,
    ui::{App, OpenFilm, ReferencePair},
};

static GENERATION: AtomicU64 = AtomicU64::new(0);
static PROFILE_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
#[derive(Clone)]
pub(crate) struct LocalReference {
    epoch: u64,
    generation: u64,
    source: std::path::PathBuf,
    digest: String,
    profile: concat_host::reference_profile::ReferenceProfile,
    shots: Vec<(u64, u64)>,
}

static LAST_PROFILE: Mutex<Option<LocalReference>> = Mutex::new(None);

/// The last successful whole-reference summary for the current project only.
pub(crate) fn current_profile() -> Option<serde_json::Value> {
    let stored = LAST_PROFILE.lock().ok()?;
    let reference = stored.as_ref()?;
    if reference.epoch != host::project_epoch() { return None; }
    serde_json::to_value(&reference.profile).ok()
}

pub(crate) fn local_reference() -> Option<LocalReference> {
    LAST_PROFILE.lock().ok()?.as_ref()
        .filter(|reference| reference.epoch == host::project_epoch()).cloned()
}

impl LocalReference {
    /// Verify the actual reference source again, then exclude reference material
    /// from the private local evidence. Only the numeric pace reaches the editor.
    pub(crate) fn rough_cut(
        &self,
        folder: &std::path::Path,
        project: &Project,
        mut evidence: serde_json::Value,
        target: f64,
        prefer_tone: bool,
        grade_reference: bool,
        rhythm_pattern: bool,
    ) -> Result<concat_autoedit::Candidate, String> {
        let cap = self.profile.rough_cut_cap_seconds()?;
        let stale = || !LAST_PROFILE.lock().ok().is_some_and(|current| {
            current.as_ref().is_some_and(|reference|
                reference.generation == self.generation && reference.epoch == self.epoch)
        });
        if stale() || concat_host::material_index::file_digest(&self.source, &AtomicBool::new(false))? != self.digest {
            return Err("参考片已更换，请重新分析后再生成。".into());
        }
        let reference_path = std::fs::canonicalize(&self.source).map_err(|err| err.to_string())?;
        let mut source_hashes = std::collections::HashSet::new();
        if let Some(records) = evidence["materialContext"]["indexedSources"]["records"].as_array_mut() {
            records.retain(|row| {
                let Some(media) = row["mediaId"].as_str().and_then(|id| project.media_by_id(id)) else {
                    return false;
                };
                let path = std::path::Path::new(&media.path);
                if std::fs::canonicalize(path).ok().as_ref() == Some(&reference_path) {
                    return false;
                }
                concat_host::material_index::cached_probe(folder, &media.id, path)
                    .is_some_and(|probe| probe.source_sha256 != self.digest
                        && (!rhythm_pattern || source_hashes.insert(probe.source_sha256)))
            });
            if prefer_tone {
                let mut ranked: Vec<_> = std::mem::take(records).into_iter().filter_map(|row| {
                    let media = project.media_by_id(row["mediaId"].as_str()?)?;
                    let path = std::path::Path::new(&media.path);
                    let probe = concat_host::material_index::cached_probe(folder, &media.id, path)?;
                    if probe.source_sha256 == self.digest { return None; }
                    let visual = concat_host::material_index::cached_visual(folder, &media.id, path)?;
                    let profile = concat_host::reference_profile::summarize(&probe, &visual).ok()?;
                    let distance = self.profile.tone_distance(&profile)?;
                    Some((distance, row))
                }).collect();
                ranked.sort_by_key(|(distance, _)| *distance);
                *records = ranked.into_iter().map(|(_, row)| row).collect();
                if records.is_empty() {
                    return Err("参考或自有素材缺少完整亮暗色彩采样，请重新分析。".into());
                }
            }
        }
        if stale() { return Err("参考片已更换，请重新分析后再生成。".into()); }
        if rhythm_pattern {
            let pattern = reference_pace_pattern(&self.shots, self.profile.source_duration_us, target)?;
            let mut candidate = concat_autoedit::highlights::indexed_rough_cut_with_pattern(project, &evidence, target, &pattern)?;
            let [concat_project::Command::AddTimeline, concat_project::Command::InsertDesignClips { clips, .. }] = candidate.commands.as_slice()
                else { return Err("逐镜节奏候选结构不符。".into()); };
            let cancel = AtomicBool::new(false);
            let mut checked = std::collections::HashSet::new();
            for entry in clips {
                let item = project.media_by_id(&entry.clip.media_id).ok_or("原片已失效。")?;
                let source = std::path::Path::new(&item.path);
                if checked.insert(source) {
                    let expected = concat_host::material_index::cached_probe(folder, &item.id, source)
                        .ok_or("原片分析已过期。")?.source_sha256;
                    if expected == self.digest || concat_host::material_index::file_digest(source, &cancel)? != expected {
                        return Err("原片已变化，请重新分析。".into());
                    }
                }
            }
            if stale() || concat_host::material_index::file_digest(&self.source, &cancel)? != self.digest {
                return Err("参考片已变化，请重新分析。".into());
            }
            candidate.id = "local-reference-pattern-cut".into();
            candidate.title = "本地参考节奏粗剪 · 逐镜".into();
            candidate.rationale = format!(
                "将参考片全片的 {} 个候选镜头时长按比例映射到目标，逐段从自有素材选择。剪切位置依赖采样，未生成参考转场、音频或参考画面。{}",
                pattern.len(), candidate.rationale
            );
            return Ok(candidate);
        }
        let mut candidate = concat_autoedit::highlights::indexed_rough_cut_with_cap(project, &evidence, target, cap)?;
        candidate.rationale = format!(
            "仅采用参考片全片采样的候选镜头中位长度（{:.2} 秒，实际片段上限 {cap:.2} 秒），不复制参考画面、声音、字幕、语义或调色。{}",
            self.profile.shot_lengths_us.median as f64 / 1_000_000.0, candidate.rationale,
        );
        if prefer_tone {
            candidate.title = "本地参考风格粗剪".into();
            candidate.rationale = format!(
                "按自有素材全片采样平均亮度、帧内灰度差和 RGB 通道差接近程度调整点选顺序；不是单镜头语义匹配或自动调色。{}",
                candidate.rationale
            );
        }
        if grade_reference {
            let [concat_project::Command::AddTimeline, concat_project::Command::InsertDesignClips { clips, .. }] = candidate.commands.as_mut_slice()
                else { return Err("参考配色候选结构不符。".into()); };
            if project.active().video.color_space.is_hdr() || clips.len() > 12 {
                return Err("参考配色仅支持 SDR 时间线，每次最多12个片段，请缩短目标。".into());
            }
            let duration = clips.iter().map(|clip| clip.clip.start + clip.clip.duration).fold(0.0, f64::max);
            let cancel = AtomicBool::new(false);
            let mut checked = std::collections::BTreeMap::new();
            let mut adjusted = 0;
            let mut detail = Vec::new();
            for entry in clips {
                if stale() { return Err("参考片已更换。".into()); }
                let clip = &mut entry.clip;
                let item = project.media_by_id(&clip.media_id).ok_or("原片已失效。")?;
                let source = std::path::Path::new(&item.path);
                let expected = concat_host::material_index::cached_probe(folder, &item.id, source)
                    .ok_or("原片分析已过期。")?.source_sha256;
                if expected == self.digest { return Err("不能使用参考片自身。".into()); }
                if !checked.contains_key(source) {
                    if concat_host::material_index::file_digest(source, &cancel)? != expected {
                        return Err("配色原片已变化，请重新分析。".into());
                    }
                    checked.insert(source.to_path_buf(), expected);
                }
                let progress = (clip.start + clip.duration / 2.0) / duration;
                let at = reference_shot_midpoint(&self.shots, progress)
                    .ok_or("没有对应的参考镜头采样。")?;
                let source_at = clip.source_start + clip.duration / 2.0;
                let look = crate::grading::sample_sdr_path_at(&self.source, at)?;
                let raw = crate::grading::sample_sdr_path_at(source, source_at)?;
                // Equal or insufficient color levels are not evidence of a usable curve.
                if let Ok(filter) = crate::grading::matched_filter(&raw, &look) {
                    clip.video_effects.push(filter);
                    adjusted += 1;
                    detail.push(format!("{:.1}s→参考{:.1}s", clip.start, at));
                }
            }
            for (source, expected) in checked {
                if concat_host::material_index::file_digest(&source, &cancel)? != expected {
                    return Err("配色原片已变化，请重新分析。".into());
                }
            }
            if stale() || concat_host::material_index::file_digest(&self.source, &cancel)? != self.digest {
                return Err("参考片已变化，请重新分析。".into());
            }
            if adjusted == 0 {
                return Err("没有可用的逐段颜色曲线，请更换自有素材或参考片。".into());
            }
            candidate.title = "本地参考风格粗剪 · 逐段配色".into();
            candidate.id = "local-reference-color-cut".into();
            candidate.rationale.push_str(&format!(
                "已为 {adjusted} 段独立候选镜头追加 50% RGB 曲线，按候选时间进度对应参考镜头的请求中点；无可用曲线的镜头保持原色。配色位置：{}。请预演核对，不代表镜头语义相同或精确复刻调色。",
                detail.join("、")
            ));
        }
        Ok(candidate)
    }
}

/// Scale measured candidate shot intervals while preserving their relative lengths.
fn reference_pace_pattern(shots: &[(u64, u64)], duration: Option<u64>, target: f64) -> Result<Vec<f64>, String> {
    let duration = duration.filter(|value| *value > 0).ok_or("参考片长度未知。")?;
    if !(2..=60).contains(&shots.len()) || !target.is_finite() {
        return Err("逐镜节奏需要完整的 2–60 个参考镜头。".into());
    }
    let mut previous = 0;
    let mut lengths = Vec::with_capacity(shots.len());
    for &(start, end) in shots {
        if start != previous || end <= start || end > duration {
            return Err("参考镜头区间不连续，请重新分析。".into());
        }
        let length = (end - start) as f64 / duration as f64 * target;
        if !(0.5..=4.0).contains(&length) {
            return Err("缩放后存在小于 0.5 秒或大于 4 秒的镜头，请调整目标时长。".into());
        }
        lengths.push(length);
        previous = end;
    }
    if previous != duration {
        return Err("参考镜头未覆盖全片，请重新分析。".into());
    }
    Ok(lengths)
}

/// Midpoint of the reference shot at the normalized candidate position.
fn reference_shot_midpoint(shots: &[(u64, u64)], progress: f64) -> Option<f64> {
    if !progress.is_finite() || !(0.0..1.0).contains(&progress) {
        return None;
    }
    let end = shots.last()?.1;
    let target = progress * end as f64;
    let (start, end) = shots.iter().copied().find(|(start, end)| {
        start < end && *start as f64 <= target && target < *end as f64
    })?;
    Some((start as f64 + (end - start) as f64 / 2.0) / 1_000_000.0)
}
/// Analyze pictures and the first audio stream using the same source identity.
fn analyze_profile(cache: &std::path::Path, asset: &str, source: &std::path::Path, cancel: &AtomicBool)
    -> Result<(concat_host::reference_profile::ReferenceProfile, String), String>
{
    use concat_host::{material_index, reference_profile};
    let (visual, _) = material_index::analyze_visual(cache, asset, source, cancel)?;
    let probe = material_index::cached_probe(cache, asset, source)
        .ok_or("参考片分析记录已过期")?;
    let mut profile = reference_profile::summarize(&probe, &visual)?;
    let audio = if probe.media.audio_streams.is_empty() {
        None
    } else {
        // A failed meter must not remove useful visual pacing.
        crate::material_audio::analyze_audio(cache, source, &probe, cancel).ok()
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("material analysis cancelled".into());
    }
    if material_index::file_digest(source, cancel)? != probe.source_sha256 {
        return Err("参考片在分析期间发生变化，请重新分析。".into());
    }
    profile.audio = reference_profile::summarize_audio(&probe, audio.as_ref());
    Ok((profile, probe.source_sha256))
}

fn audio_detail(audio: &concat_host::reference_profile::AudioProfile, chinese: bool) -> String {
    use concat_host::reference_profile::AudioProfile;
    match audio {
        AudioProfile::NoAudio => if chinese { "无音轨" } else { "No audio stream" }.into(),
        AudioProfile::Unavailable => if chinese { "音频分析不可用" } else { "Audio analysis unavailable" }.into(),
        AudioProfile::Measured { decoded_duration_us, duration_matches_source, integrated_lufs, bpm, beat_count } => {
            let duration = *decoded_duration_us as f64 / 1_000_000.0;
            let lufs = integrated_lufs.map(|value| format!("{value:.1} LUFS"))
                .unwrap_or_else(|| if chinese { "响度不可用" } else { "Loudness unavailable" }.into());
            let tempo = bpm.map(|value| {
                if chinese { format!("约 {value:.1} BPM / {beat_count} 个节拍候选") }
                else { format!("~{value:.1} BPM / {beat_count} beat candidates") }
            }).unwrap_or_else(|| if chinese { "无可靠节拍" } else { "No reliable beat" }.into());
            let coverage = match (duration_matches_source, chinese) {
                (Some(true), true) => "时长匹配",
                (Some(true), false) => "duration matches",
                (Some(false), true) => "时长不匹配",
                (Some(false), false) => "duration mismatch",
                (None, true) => "覆盖未确认",
                (None, false) => "coverage unconfirmed",
            };
            let track = if chinese { "首音轨" } else { "First audio stream" };
            format!("{track} {duration:.1}s ({coverage}) · {lufs} · {tempo}")
        }
    }
}

fn tone_detail(
    tone: Option<&concat_host::material_index::VisualToneSummary>, chinese: bool,
) -> String {
    let Some(tone) = tone else {
        return if chinese { "亮暗色彩采样不可用" } else { "Tone sampling unavailable" }.into();
    };
    if chinese {
        format!("粗采样 · 亮度 {}（{}–{}） · 反差 {} · 通道差 {}（0–255）",
            tone.mean_frame_luma, tone.min_frame_luma, tone.max_frame_luma,
            tone.mean_frame_contrast, tone.mean_rgb_spread)
    } else {
        format!("Coarse samples · luma {} ({}–{}) · contrast {} · RGB spread {} (0–255)",
            tone.mean_frame_luma, tone.min_frame_luma, tone.max_frame_luma,
            tone.mean_frame_contrast, tone.mean_rgb_spread)
    }
}

const SAMPLE_COUNT: usize = 4;
const FRAME_SIDE: f64 = 320.0;

pub(super) fn bind(app: &App) {
    let ui = app.global::<OpenFilm>();
    let weak = app.as_weak();
    ui.on_reference_reset(move || {
        if let Some(app) = weak.upgrade() {
            reset(&app);
        }
    });
    ui.on_reference_analyze(|path, reference, timeline, duration| {
        host::Shell::with(|shell, app| {
            reset(&app);
            invalidate_profile();
            let studio = shell.studio.borrow();
            let Some(session) = studio.session.as_ref() else {
                fail(&app, "openProject", None);
                return;
            };
            let Some(range) = Range::parse(&reference, &timeline, &duration) else {
                fail(&app, "invalidRange", None);
                return;
            };
            if range.timeline + range.duration > session.project().active().duration() + 1e-6 {
                fail(&app, "exceedsRange", Some(&localized(&app, "timeline")));
                return;
            }

            let epoch = host::project_epoch();
            let revision = studio.edit_revision();
            let generation = GENERATION.load(Ordering::Relaxed);
            let snapshot = Snapshot {
                project: session.project().clone(),
                settings: session.settings(),
                folder: session.path().into(),
                dirs: studio.host.dirs.clone(),
            };
            let cache = snapshot.dirs.data.join("reference-profiles");
            let cancel = Arc::new(AtomicBool::new(false));
            if let Ok(mut previous) = PROFILE_CANCEL.lock() { *previous = Some(cancel.clone()); }
            let path = path.to_string();
            app.global::<OpenFilm>().set_reference_state(1);
            host::spawn_long(
                move || {
                    let frames = compare(path.as_str(), range, snapshot)?;
                    let source = std::path::Path::new(&path);
                    let profile = concat_host::material_index::file_identity(source)
                        .and_then(|identity| {
                            let asset = format!("reference-{}", identity.sample_sha256);
                            let (profile, digest) = analyze_profile(&cache, &asset, source, &cancel)?;
                            let shots = concat_host::material_index::cached_visual(&cache, &asset, source)
                                .filter(|record| record.source_sha256 == digest)
                                .map(|record| record.shots.into_iter().map(|shot| (shot.start_us, shot.end_us)).collect())
                                .unwrap_or_default();
                            Ok(LocalReference {
                                epoch, generation, source: source.into(),
                                digest, profile, shots,
                            })
                        });
                    Ok((frames, profile))
                },
                move |studio, app, _, result| {
                    if generation != GENERATION.load(Ordering::Relaxed) {
                        return;
                    }
                    if epoch != host::project_epoch() || revision != studio.edit_revision() {
                        fail(app, "timelineChanged", None);
                        return;
                    }
                    let ui = app.global::<OpenFilm>();
                    match result {
                        Ok((frames, profile)) => {
                            if let (Some(first), Some(last)) = (frames.first(), frames.last()) {
                                ui.set_reference_range(format!(
                                    "{:.3} … {:.3} s", first.reference_time, last.reference_time
                                ).into());
                            }
                            if let Ok(reference) = profile {
                                let profile = &reference.profile;
                                let seconds = profile.source_duration_us.unwrap_or(profile.overall.end_us) as f64 / 1_000_000.0;
                                let mean = profile.shot_lengths_us.mean as f64 / 1_000_000.0;
                                let full = profile.coverage == concat_host::reference_profile::Coverage::FullGrid;
                                let detail = if crate::i18n::current() == "zh-Hans" {
                                    format!("{} · {:.1}s · {} 个候选镜头 · 平均 {:.2}s/镜头",if full { "全片采样节奏" } else { "采样节奏（覆盖未确认完整）" },seconds,profile.shot_count,mean)
                                } else {
                                    format!("{} · {:.1}s · {} candidate shots · mean {:.2}s/shot",if full { "Whole reference sampling" } else { "Reference sampling (coverage unconfirmed)" },seconds,profile.shot_count,mean)
                                };
                                let audio = audio_detail(&profile.audio, crate::i18n::current() == "zh-Hans");
                                let tone = tone_detail(profile.tone.as_ref(), crate::i18n::current() == "zh-Hans");
                                ui.set_reference_range(format!("{detail}\n{tone}\n{audio}").into());
                                if let Ok(mut previous) = LAST_PROFILE.lock() { *previous = Some(reference); }
                            } else {
                                ui.set_reference_range(if crate::i18n::current() == "zh-Hans" {
                                    "全片节奏未能计算，四帧对照仍可用。".into()
                                } else { "Whole-reference pacing unavailable. Frame comparison is ready.".into() });
                            }
                            let pairs: Vec<_> = frames
                                .into_iter()
                                .map(|frame| ReferencePair {
                                    reference_label: localized_arg(
                                        app,
                                        "referenceFrame",
                                        &format!("{:.3}", frame.reference_time),
                                    ),
                                    timeline_label: localized_arg(
                                        app,
                                        "timelineFrame",
                                        &format!("{:.3}", frame.timeline_time),
                                    ),
                                    reference_image: host::image_of(&frame.reference),
                                    timeline_image: slint::Image::from_rgba8(SharedPixelBuffer::<
                                        slint::Rgba8Pixel,
                                    >::clone_from_slice(
                                        &frame.timeline,
                                        frame.width,
                                        frame.height,
                                    )),
                                })
                                .collect();
                            ui.set_reference_pairs(ModelRc::from(Rc::new(VecModel::from(pairs))));
                            super::shots::reviewed(epoch, revision);
                            ui.set_reference_state(2);
                        }
                        Err(CompareError::ReferenceRange) => {
                            fail(app, "exceedsRange", Some(&localized(app, "referenceVideo")))
                        }
                        Err(CompareError::Render(error)) => {
                            let detail = match (crate::i18n::current().as_str(), error.as_str()) {
                                ("zh-Hans", "no video stream") => "参考片没有视频画面，请选择含画面的视频文件。",
                                ("zh-Hans", "unknown source duration") => "无法读取参考片时长，请检查文件是否完整。",
                                _ => error.as_str(),
                            };
                            fail(app, "compareFailed", Some(detail))
                        }
                    }
                },
            );
        });
    });
}

pub(super) fn invalidate_profile() {
    if let Ok(mut profile) = LAST_PROFILE.lock() { *profile = None; }
}

pub(super) fn reset(app: &App) {
    super::shots::reset(app);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut running) = PROFILE_CANCEL.lock() {
        if let Some(cancel) = running.take() { cancel.store(true,Ordering::Relaxed); }
    }
    let ui = app.global::<OpenFilm>();
    ui.set_reference_state(0);
    ui.set_reference_pairs(ModelRc::default());
    ui.set_reference_range(SharedString::default());
    ui.set_reference_failure_reason(SharedString::default());
}

fn localized(app: &App, key: &str) -> SharedString {
    let i18n = app.global::<crate::ui::I18n>();
    i18n.invoke_lookup(i18n.get_lang(), format!("openFilm.{key}").into())
}

fn localized_arg(app: &App, key: &str, argument: &str) -> SharedString {
    let i18n = app.global::<crate::ui::I18n>();
    i18n.invoke_lookup1(
        i18n.get_lang(),
        format!("openFilm.{key}").into(),
        argument.into(),
    )
}

fn fail(app: &App, key: &str, argument: Option<&str>) {
    let message = match argument {
        Some(argument) => localized_arg(app, key, argument),
        None => localized(app, key),
    };
    let ui = app.global::<OpenFilm>();
    ui.set_reference_failure_reason(message);
    ui.set_reference_state(4);
}

struct Range {
    reference: f64,
    timeline: f64,
    duration: f64,
}

impl Range {
    fn parse(reference: &str, timeline: &str, duration: &str) -> Option<Self> {
        let reference: f64 = reference.trim().parse().ok()?;
        let timeline: f64 = timeline.trim().parse().ok()?;
        let duration: f64 = duration.trim().parse().ok()?;
        (reference.is_finite()
            && reference >= 0.0
            && timeline.is_finite()
            && timeline >= 0.0
            && duration.is_finite()
            && duration > 0.0)
            .then_some(Self {
                reference,
                timeline,
                duration,
            })
    }
}

struct Snapshot {
    project: Project,
    settings: DocumentSettings,
    folder: std::path::PathBuf,
    dirs: AppDirs,
}

struct Sample {
    reference_time: f64,
    reference: Frame,
    timeline_time: f64,
    timeline: Vec<u8>,
    width: u32,
    height: u32,
}

enum CompareError {
    ReferenceRange,
    Render(String),
}

fn compare(path: &str, range: Range, snapshot: Snapshot) -> Result<Vec<Sample>, CompareError> {
    let media = media::probe(path).map_err(CompareError::Render)?;
    let video = media
        .video
        .ok_or_else(|| CompareError::Render("no video stream".into()))?;
    let limit = media
        .duration
        .ok_or_else(|| CompareError::Render("unknown source duration".into()))?;
    if range.reference + range.duration > limit + 1e-6 {
        return Err(CompareError::ReferenceRange);
    }
    let (source_width, source_height) = size(video.width, video.height);
    let (width, height) = size(snapshot.settings.width, snapshot.settings.height);
    let mut clips = concat_export::flatten::flatten_timeline_in(
        &snapshot.project,
        None,
        Some(&snapshot.folder),
    );
    clips.extend(
        Titles::new(&snapshot.dirs)
            .clips(&snapshot.project, width, height)
            .into_iter()
            .map(|title| title.clip),
    );
    let clips = Arc::new(clips);
    let video = snapshot.project.active().video;
    let monitor = Monitor::new();
    (0..SAMPLE_COUNT)
        .map(|index| {
            let offset = range.duration * (index as f64 + 0.5) / SAMPLE_COUNT as f64;
            let reference_time = range.reference + offset;
            let timeline_time = range.timeline + offset;
            let time = Rational::approximate(reference_time)
                .ok_or_else(|| CompareError::Render("invalid source timestamp".into()))?;
            let options = DecodeOptions::default()
                .scaled_to(source_width, source_height)
                .starting_at(time);
            // Do not rewind to the first frame when an overstated source duration
            // leads to EOF: that would mislabel the picture with the requested time.
            let reference = Decoder::open(path, &options)
                .and_then(|mut decoder| decoder.next_frame())
                .map_err(|error| CompareError::Render(error.to_string()))?
                .ok_or_else(|| {
                    CompareError::Render(format!("no source frame at {reference_time:.3} s"))
                })?;
            let timeline = monitor
                .frame(
                    clips.clone(),
                    &snapshot.settings,
                    FrameSpec {
                        time: timeline_time,
                        width,
                        height,
                        moving: false,
                        proxy: false,
                        color_space: video.color_space,
                        canvas: video.canvas,
                        nearest: false,
                    },
                )
                .map_err(CompareError::Render)?;
            Ok(Sample {
                reference_time,
                reference,
                timeline_time,
                timeline,
                width,
                height,
            })
        })
        .collect()
}

fn size(width: u32, height: u32) -> (u32, u32) {
    let scale = (FRAME_SIDE / f64::from(width.max(height).max(1))).min(1.0);
    let even = |n: u32| (((f64::from(n) * scale).round() as u32) & !1).max(2);
    (even(width), even(height))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a local video with a known 120 BPM audio click fixture"]
    fn reference_audio_fixture_measures_real_clicks() {
        use super::*;
        use concat_host::reference_profile::AudioProfile;
        let source = std::env::var_os("BOBBYCAT_REFERENCE_AUDIO_FIXTURE").expect("reference fixture");
        let source = std::path::Path::new(&source);
        let cache = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let (profile, digest) = analyze_profile(cache.path(), "ref", source, &cancel).unwrap();
        assert_eq!(digest, concat_host::material_index::file_digest(source, &cancel).unwrap());
        assert_eq!(profile.coverage, concat_host::reference_profile::Coverage::FullGrid);
        let AudioProfile::Measured { duration_matches_source, integrated_lufs, bpm, beat_count, .. } = profile.audio
            else { panic!("expected measured audio") };
        assert_eq!(duration_matches_source, Some(true));
        assert!(integrated_lufs.is_some_and(f64::is_finite));
        assert!(bpm.is_some_and(|value| (value - 120.0).abs() <= 3.0));
        assert!(beat_count >= 12);
    }

    use super::{Range, size};

    #[test]
    fn reference_pattern_preserves_unequal_intervals_and_rejects_incomplete_coverage() {
        let shots = [(0, 1_000_000), (1_000_000, 4_000_000)];
        assert_eq!(super::reference_pace_pattern(&shots, Some(4_000_000), 4.0).unwrap(), vec![1.0, 3.0]);
        assert_eq!(super::reference_pace_pattern(&shots, Some(4_000_000), 2.0).unwrap(), vec![0.5, 1.5]);
        assert!(super::reference_pace_pattern(&shots, Some(4_000_000), 8.0).is_err());
        assert!(super::reference_pace_pattern(&shots, Some(5_000_000), 4.0).is_err());
        assert!(super::reference_pace_pattern(&[(0,1),(2,4)], Some(4), 4.0).is_err());
    }

    #[test]
    fn reference_shot_mapping_uses_actual_interval_midpoints_and_refuses_gaps() {
        let shots = [(0, 1_000_000), (1_000_000, 4_000_000)];
        assert_eq!(super::reference_shot_midpoint(&shots, 0.1), Some(0.5));
        assert_eq!(super::reference_shot_midpoint(&shots, 0.25), Some(2.5));
        assert_eq!(super::reference_shot_midpoint(&shots, 0.9), Some(2.5));
        assert_eq!(super::reference_shot_midpoint(&shots, f64::NAN), None);
        assert_eq!(super::reference_shot_midpoint(&shots, 1.0), None);
        assert_eq!(super::reference_shot_midpoint(&[(0, 1), (3, 4)], 0.5), None);
    }

    #[test]
    #[ignore = "requires generated local reference/own/copy fixture, no external model"]
    fn reference_color_rough_cut_preserves_originals_and_undoes_once() {
        use super::*;
        use concat_project::{Command, DocumentSettings, Editor, Project};
        use concat_project::model::{MediaItem, MediaKind};
        use concat_host::material_index;
        use std::{fs, path::PathBuf};
        let fixture = PathBuf::from(std::env::var_os("BOBBYCAT_REFERENCE_COLOR_FIXTURE").unwrap());
        let folder = PathBuf::from(std::env::var_os("BOBBYCAT_REFERENCE_COLOR_EVIDENCE").unwrap());
        fs::create_dir(&folder).unwrap();
        let cache = folder.join("reference-cache");
        fs::create_dir(&cache).unwrap();
        let reference_file = fixture.join("reference.mp4");
        let own = fixture.join("own.mp4");
        let copied = fixture.join("reference-copy.mp4");
        let cancel = AtomicBool::new(false);
        let sources = [&reference_file, &own, &copied];
        let hashes: Vec<_> = sources.iter().map(|p| material_index::file_digest(p, &cancel).unwrap()).collect();
        assert_eq!(hashes[0], hashes[2]);
        assert_ne!(hashes[0], hashes[1]);
        let (profile, digest) = analyze_profile(&cache, "reference", &reference_file, &cancel).unwrap();
        assert!(profile.shot_count >= 2);
        let visual = material_index::cached_visual(&cache, "reference", &reference_file).unwrap();
        let reference = LocalReference { epoch: u64::MAX, generation: u64::MAX,
            source: reference_file.clone(), digest, profile, shots: visual.shots.into_iter().map(|s| (s.start_us, s.end_us)).collect() };
        struct RestoreProfile(Option<LocalReference>);
        impl Drop for RestoreProfile {
            fn drop(&mut self) { if let Ok(mut stored) = LAST_PROFILE.lock() { *stored = self.0.take(); } }
        }
        let _restore = RestoreProfile(LAST_PROFILE.lock().unwrap().replace(reference.clone()));
        let mut project = Project::new();
        // Include a copied reference file under a different name to test digest-based exclusion.
        for (id, path) in [("m1", &own), ("m2", &copied)] {
            project.media.push(MediaItem { id:id.into(), name:id.into(), path:path.to_string_lossy().into_owned(),
                kind:MediaKind::Video, duration:Some(4.0), width:Some(160), height:Some(90), ..Default::default() });
            material_index::analyze_visual(&folder,id,path,&cancel).unwrap();
        }
        let settings=DocumentSettings {name:"Reference color QA".into(),width:1920,height:1080,
            rate_num:30,rate_den:1,canvas:[0,0,0,255]};
        let mut editor=Editor::from_document(&serde_json::json!(project)).unwrap();
        let initial=editor.project().clone();
        let document=editor.to_document(&settings);
        let original=serde_json::to_vec(&document).unwrap();
        let manifest=folder.join("concat.json");
        fs::write(&manifest,&original).unwrap();
        let mut evidence=serde_json::to_value(&document).unwrap();
        material_index::attach_director_evidence(&folder,&initial.media,&[],&mut evidence);
        assert_eq!(evidence["materialContext"]["indexedSources"]["records"].as_array().unwrap().len(),2);
        let baseline=reference.rough_cut(&folder,&initial,evidence.clone(),3.0,true,false,false).unwrap();
        let graded=reference.rough_cut(&folder,&initial,evidence.clone(),3.0,true,true,false).unwrap();
        let pattern=reference.rough_cut(&folder,&initial,evidence,3.0,false,false,true).unwrap();
        let Command::InsertDesignClips { clips: pattern_clips, .. } = &pattern.commands[1]
            else { panic!("expected measured pattern"); };
        assert_eq!(pattern_clips.len(),2);
        assert!(pattern_clips.iter().all(|entry| entry.clip.media_id == "m1" && entry.clip.duration == 1.5));
        assert_eq!(pattern_clips[0].clip.source_start,0.0);
        assert_eq!(pattern_clips[1].clip.source_start,2.0);
        let mut stripped=graded.clone();
        let [Command::AddTimeline, Command::InsertDesignClips { clips,.. }] = stripped.commands.as_mut_slice()
            else {panic!("unexpected candidate structure")};
        assert!(!clips.is_empty());
        let mut adjusted=0;
        for entry in clips {
            assert_eq!(entry.clip.media_id,"m1");
            assert_eq!(entry.clip.muted,Some(true));
            if let Some(effect)=entry.clip.video_effects.pop() {
                assert_eq!(effect.id,"concat.color-match");
                assert_eq!(effect.params["strength"],50.0);
                adjusted+=1;
            }
        }
        assert!(adjusted>0);
        assert_eq!(stripped.commands,baseline.commands);
        for (name,candidate) in [("ordinary",&baseline),("graded",&graded),("pattern",&pattern)] {
            let session=concat_autoedit::Session::local_rough_cut(&folder,Ok(candidate.clone()));
            assert_eq!(session.adoptable(),1);
            assert_eq!(fs::read(&manifest).unwrap(),original);
            editor.apply(candidate.as_batch()).unwrap();
            assert_eq!(editor.project().timelines[0],initial.timelines[0]);
            assert_eq!(editor.project().media,initial.media);
            fs::write(folder.join(format!("{name}.json")),serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
            assert!(editor.undo());
            assert_eq!(editor.project(),&initial);
        }
        for (path,hash) in sources.into_iter().zip(hashes) {
            assert_eq!(material_index::file_digest(path,&cancel).unwrap(),hash);
        }
        assert_eq!(fs::read(&manifest).unwrap(),original);
    }

    #[test]
    fn comparison_ranges_require_valid_times() {
        assert!(Range::parse(" 0 ", "10.25", "2").is_some());
        assert!(Range::parse("NaN", "0", "2").is_none());
        assert!(Range::parse("0", "-1", "2").is_none());
        assert!(Range::parse("0", "0", "0").is_none());
        assert!(Range::parse("0", "0", "inf").is_none());
    }

    #[test]
    fn comparison_frames_fit_portrait_and_landscape() {
        assert_eq!(size(2160, 3840), (180, 320));
        assert_eq!(size(1920, 1080), (320, 180));
    }
}
