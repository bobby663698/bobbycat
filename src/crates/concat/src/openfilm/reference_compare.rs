// SPDX-License-Identifier: AGPL-3.0-or-later

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
            let path = path.to_string();
            app.global::<OpenFilm>().set_reference_state(1);
            host::spawn_long(
                move || compare(path.as_str(), range, snapshot),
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
                        Ok(frames) => {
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

pub(super) fn reset(app: &App) {
    super::shots::reset(app);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let ui = app.global::<OpenFilm>();
    ui.set_reference_state(0);
    ui.set_reference_pairs(ModelRc::default());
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
    use super::{Range, size};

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
