// SPDX-License-Identifier: AGPL-3.0-or-later
//! Timeline contact sheets share the editor's compositor, title painter and
//! source decoder. Only the requested output frame is expanded to HD.

use super::{EditorialData, EditorialReviewAction as Action, Studio};
use crate::{format::frames_timecode, host, platform};
use concat_core::time::Rational;
use concat_host::{
    media,
    preview::{FrameSpec, Monitor},
    titles::Titles,
};
use concat_media::{DecodeOptions, Decoder, FrameSource};
use concat_project::model::{ClipKind, Timeline};
use slint::{Image, ModelRc, SharedPixelBuffer, VecModel};
use std::{path::PathBuf, sync::Arc, time::Instant};

#[derive(Clone, Copy)]
struct Point {
    at: f64,
    label: &'static str,
}

struct Card {
    point: Point,
    current: Image,
    other: Image,
    error: String,
}

#[derive(Default)]
pub(super) struct Sheet {
    timeline: String,
    revision: u64,
    running: bool,
    reference: Option<PathBuf>,
    cards: Vec<Card>,
    hd: Option<Card>,
    message: String,
    first_ms: Option<u128>,
    count: usize,
}

impl Sheet {
    fn valid(&self, studio: &Studio) -> bool {
        self.timeline == studio.timeline().id && self.revision == studio.edit_revision()
    }

    pub(super) fn publish(&self, studio: &Studio, data: &mut EditorialData) {
        data.sheet_busy = self.running;
        data.sheet_status = self.message.as_str().into();
        if !self.valid(studio) {
            if !self.cards.is_empty() {
                data.sheet_status = "时间线已变更，请重新生成缩略图".into();
            }
            return;
        }
        let label = |card: &Card| {
            format!(
                "{} · {} {}",
                frames_timecode(card.point.at as f32, studio.frame_rate()),
                card.point.label,
                card.error
            )
        };
        data.sheet_labels = ModelRc::new(VecModel::from(
            self.cards
                .iter()
                .map(|c| slint::SharedString::from(label(c)))
                .collect::<Vec<_>>(),
        ));
        data.sheet_current = ModelRc::new(VecModel::from(
            self.cards
                .iter()
                .map(|c| c.current.clone())
                .collect::<Vec<_>>(),
        ));
        data.sheet_other = ModelRc::new(VecModel::from(
            self.cards
                .iter()
                .map(|c| c.other.clone())
                .collect::<Vec<_>>(),
        ));
        if let Some(file) = &self.reference {
            data.sheet_version = file
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .as_ref()
                .into();
        }
        if let Some(hd) = &self.hd {
            data.hd_label = label(hd).into();
            data.hd_current = hd.current.clone();
            data.hd_other = hd.other.clone();
        }
    }
}

pub(super) fn seconds(input: &str, fps: f32) -> Option<f64> {
    let values = input
        .trim()
        .split(':')
        .map(|p| p.parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if values.iter().any(|v| !v.is_finite() || *v < 0.) {
        return None;
    }
    let integer = |v: f64| v.fract() == 0.;
    let nominal = f64::from(fps.round().max(1.));
    match values.as_slice() {
        [s] => Some(*s),
        [m, s] if integer(*m) && *s < 60. => Some(m * 60. + s),
        [h, m, s] if integer(*h) && integer(*m) && *m < 60. && *s < 60. => {
            Some(h * 3600. + m * 60. + s)
        }
        [h, m, s, f]
            if values.iter().all(|n| integer(*n)) && *m < 60. && *s < 60. && *f < nominal =>
        {
            Some(h * 3600. + m * 60. + s + f / nominal)
        }
        _ => None,
    }
    .filter(|v| v.is_finite())
}

fn samples(input: &str, action: Action, duration: f64, fps: f32) -> Result<Vec<Point>, String> {
    if !duration.is_finite() || duration <= 0. {
        return Err("请先在时间线上放入片段".into());
    }
    let step = 1. / f64::from(fps.max(1.));
    let mut times = if action == Action::SheetFull {
        Vec::new()
    } else {
        input
            .split([',', '，', ' '])
            .filter(|s| !s.trim().is_empty())
            .map(|s| seconds(s, fps).ok_or("请填写秒数或有效时码"))
            .collect::<Result<Vec<_>, _>>()?
    };
    if action != Action::SheetPoints {
        let (start, end) = match times.as_slice() {
            [] if action == Action::SheetFull => (0., duration),
            [a, b] if *a < *b && *b <= duration => (*a, *b),
            _ => return Err("请输入区间起止秒数，如 2,8".into()),
        };
        let last = (end - step).max(start);
        times = (0..8)
            .map(|i| start + (last - start) * f64::from(i) / 7.)
            .collect();
    }
    if !(1..=8).contains(&times.len()) || times.iter().any(|&t| t >= duration) {
        return Err("请选择片内 1 到 8 个时间点，不含结束点".into());
    }
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-8);
    Ok(times
        .into_iter()
        .map(|at| Point {
            at,
            label: "时间线",
        })
        .collect())
}

fn checkpoints(timeline: &Timeline, fps: f32) -> Vec<Point> {
    let end = timeline.duration();
    let mut points = vec![
        Point {
            at: 0.,
            label: "片头",
        },
        Point {
            at: (end - 1. / f64::from(fps.max(1.))).max(0.),
            label: "片尾",
        },
    ];
    // Include up to six representative moments of each kind across the film.
    for captions in [false, true] {
        let mut found = Vec::new();
        for clip in &timeline.clips {
            if !timeline
                .tracks
                .iter()
                .any(|t| t.id == clip.track_id && t.visible)
            {
                continue;
            }
            if captions && clip.kind == ClipKind::Text {
                found.push(Point {
                    at: clip.start + clip.duration * 0.5,
                    label: "字幕",
                });
            } else if !captions && clip.transition_in.is_some() {
                found.push(Point {
                    at: clip.start,
                    label: "转场",
                });
            }
        }
        found.sort_by(|a, b| a.at.total_cmp(&b.at));
        if found.len() <= 6 {
            points.extend(found);
        } else {
            points.extend((0..6).map(|i| found[i * (found.len() - 1) / 5]));
        }
    }
    points.sort_by(|a, b| a.at.total_cmp(&b.at));
    points
}

fn fit(w: u32, h: u32, side: u32) -> (u32, u32) {
    let scale = (f64::from(side) / f64::from(w.max(h).max(1))).min(1.);
    let size = |v| ((f64::from(v) * scale).round() as u32).max(1);
    (size(w), size(h))
}

pub(super) fn jump(studio: &mut Studio, at: f64) {
    let hit = studio
        .timeline()
        .clips
        .iter()
        .find(|c| {
            c.start <= at
                && at < c.start + c.duration
                && studio
                    .timeline()
                    .tracks
                    .iter()
                    .any(|t| t.id == c.track_id && t.visible)
        })
        .map(|c| c.id.clone());
    studio.selection = hit.into_iter().collect();
    studio.editorial_close();
    studio.pause();
    studio.seek(at as f32);
}

pub(super) fn pick_compare(studio: &mut Studio, at: Option<f64>) {
    let epoch = host::project_epoch();
    let timeline = studio.timeline().id.clone();
    if studio.editorial.sheet.running {
        return;
    }
    host::after_dialog(
        || {
            platform::pick_files(
                "选择一版已导出的视频，与当前时间线同秒对照",
                Some(("Video", &["mp4", "mov", "mkv", "webm"])),
            )?
            .into_iter()
            .next()
        },
        move |s, _, _, path| {
            if epoch != host::project_epoch() || s.timeline().id != timeline {
                return;
            }
            let samples = match at {
                Some(at) => vec![Point {
                    at,
                    label: "客户意见",
                }],
                None => checkpoints(s.timeline(), s.frame_rate()),
            };
            start(s, samples, Some(path), false);
        },
    );
}

pub(super) fn handle(s: &mut Studio, input: &str, action: Action) -> bool {
    match action {
        Action::SheetFull | Action::SheetRange | Action::SheetPoints => {
            if s.editorial.sheet.running {
                return true;
            }
            match samples(input, action, s.timeline().duration(), s.frame_rate()) {
                Ok(points) => start(s, points, None, false),
                Err(e) => s.editorial.sheet.message = e,
            }
        }
        Action::SheetCompare => pick_compare(s, None),
        Action::SheetBack => s.editorial.sheet.hd = None,
        Action::SheetJump | Action::SheetZoom => {
            let sheet = &s.editorial.sheet;
            if sheet.running || !sheet.valid(s) {
                return true;
            }
            let card = if input == "hd" {
                sheet.hd.as_ref()
            } else {
                input.parse::<usize>().ok().and_then(|i| sheet.cards.get(i))
            };
            if let Some(card) = card {
                let point = card.point;
                if action == Action::SheetJump {
                    jump(s, point.at);
                } else {
                    let reference = sheet.reference.clone();
                    s.pause();
                    s.seek(point.at as f32);
                    start(s, vec![point], reference, true);
                }
            }
        }
        _ => return false,
    }
    true
}

fn start(s: &mut Studio, points: Vec<Point>, reference: Option<PathBuf>, hd: bool) {
    if s.editorial.sheet.running {
        return;
    }
    if let Err(error) = s.prepare_snapshot() {
        s.editorial.sheet.message = error;
        return;
    }
    let Some(session) = s.session.as_ref() else {
        return;
    };
    let project = session.project().clone();
    let duration = project.active().duration();
    if points.is_empty()
        || points
            .iter()
            .any(|p| !p.at.is_finite() || p.at < 0. || p.at >= duration)
    {
        s.editorial.sheet.message = "所选时间超出当前时间线".into();
        return;
    }
    let settings = session.settings();
    let folder = PathBuf::from(session.path());
    let dirs = s.host.dirs.clone();
    let revision = s.edit_revision();
    let epoch = host::project_epoch();
    let sheet = &mut s.editorial.sheet;
    if !hd {
        *sheet = Sheet {
            timeline: project.active_timeline_id.clone(),
            revision,
            reference: reference.clone(),
            ..Sheet::default()
        };
    }
    sheet.running = true;
    sheet.first_ms = None;
    sheet.count = 0;
    sheet.message = "正在从原素材合成画面…".into();
    let started = Instant::now();
    host::spawn_long_in_project(
        move || {
            let side = if hd { 1920 } else { 320 };
            let (w, h) = fit(settings.width, settings.height, side);
            let peer = reference
                .map(|path| {
                    let info = media::probe(&path.to_string_lossy())?;
                    let video = info.video.ok_or("对照文件没有画面")?;
                    let (width, height) = fit(video.width, video.height, side);
                    Ok::<_, String>((path, width, height, info.duration))
                })
                .transpose()?;
            let mut layers =
                concat_export::flatten::flatten_timeline_in(&project, None, Some(&folder));
            layers.extend(
                Titles::new(&dirs)
                    .clips(&project, w, h)
                    .into_iter()
                    .map(|t| t.clip),
            );
            let layers = Arc::new(layers);
            let video = project.active().video;
            let monitor = Monitor::new();
            for point in points {
                if epoch != host::project_epoch() {
                    return Err("工程已切换".into());
                }
                let pixels = monitor.frame(
                    layers.clone(),
                    &settings,
                    FrameSpec {
                        time: point.at,
                        width: w,
                        height: h,
                        moving: false,
                        proxy: false,
                        color_space: video.color_space,
                        canvas: video.canvas,
                        nearest: false,
                    },
                )?;
                let other = peer
                    .as_ref()
                    .map(|(path, width, height, limit)| {
                        if limit.is_some_and(|d| point.at >= d) {
                            return Err("超出对照版本时长".to_owned());
                        }
                        let time = Rational::approximate(point.at).ok_or("无效时间")?;
                        let opts = DecodeOptions::default()
                            .scaled_to(*width, *height)
                            .starting_at(time)
                            .in_software()
                            .threaded(1);
                        Decoder::open(path, &opts)
                            .and_then(|mut d| d.next_frame())
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| "该秒无对照画面".to_owned())
                    })
                    .transpose();
                host::on_ui_in_project(epoch, move |studio, _, _| {
                    if !studio.editorial.sheet.valid(studio) {
                        return;
                    }
                    let sheet = &mut studio.editorial.sheet;
                    let current = Image::from_rgba8(
                        SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&pixels, w, h),
                    );
                    let mut row = Card {
                        point,
                        current,
                        other: Image::default(),
                        error: String::new(),
                    };
                    sheet.count += 1;
                    match other {
                        Ok(Some(image)) => {
                            row.other = host::image_of(&image);
                            sheet.count += 1;
                        }
                        Err(e) => row.error = e,
                        Ok(None) => {}
                    }
                    if hd {
                        sheet.hd = Some(row);
                    } else {
                        sheet.cards.push(row);
                    }
                    let first = *sheet
                        .first_ms
                        .get_or_insert_with(|| started.elapsed().as_millis());
                    sheet.message = format!("首图就绪 {first} 毫秒 · 已抽取 {} 帧", sheet.count);
                });
            }
            Ok::<(), String>(())
        },
        move |studio, _, _, result| {
            let current = studio.editorial.sheet.valid(studio);
            let sheet = &mut studio.editorial.sheet;
            sheet.running = false;
            if !current {
                sheet.message = "时间线已变更，请重新生成".into();
            } else if let Err(e) = result {
                sheet.message = format!("抽帧未完成 · {e}");
            }
            log::info!(
                "review: hd={hd} first_ready_ms={:?} frames={} elapsed_ms={}",
                sheet.first_ms,
                sheet.count,
                started.elapsed().as_millis()
            );
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_seconds_and_frame_codes_are_checked() {
        assert_eq!(seconds("00:01:23:15", 30.), Some(83.5));
        assert_eq!(seconds("1:02.5", 30.), Some(62.5));
        for t in ["-1", "NaN", "0:60", "0:00:02:30", "1::3", "invalid"] {
            assert!(seconds(t, 30.).is_none());
        }
    }

    #[test]
    fn sheets_respect_intervals_and_exclude_the_end() {
        let points = samples("", Action::SheetFull, 10., 25.).unwrap();
        assert_eq!(points.len(), 8);
        assert!(points[0].at == 0. && (points[7].at - 9.96).abs() < 1e-7);
        let range = samples("2,4", Action::SheetRange, 10., 25.).unwrap();
        assert!(range.iter().all(|p| p.at >= 2. && p.at < 4.));
        assert!(samples("2,1", Action::SheetRange, 10., 25.).is_err());
        assert!(samples("10", Action::SheetPoints, 10., 25.).is_err());
        let points = samples("2，0:01,1", Action::SheetPoints, 10., 25.).unwrap();
        assert_eq!(
            points.iter().map(|p| p.at).collect::<Vec<_>>(),
            vec![1., 2.]
        );
        assert_eq!(fit(2160, 3840, 1920), (1080, 1920));
    }
}
