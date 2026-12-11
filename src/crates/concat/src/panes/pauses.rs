// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read-only pause detection for the selected audio or video clip.

use slint::{ModelRc, SharedString, VecModel};

use crate::format::frames_timecode;
use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{PauseData, PauseRow};

#[derive(Debug)]
pub enum PauseMsg {
    Open,
    Close,
    Run(String, String),
    Locate(usize),
    Toggle(usize),
    Apply,
    Listen(usize),
    Finished {
        revision: u64,
        result: Result<Vec<(f64, f64)>, String>,
    },
}

#[derive(Default)]
pub struct PausePane {
    open: bool,
    busy: bool,
    status: String,
    rows: Vec<SharedString>,
    ranges: Vec<(f64, f64)>,
    checked: Vec<bool>,
    playhead_row: Option<usize>,
    subject: Option<(String, u64)>,
}

impl PausePane {
    pub fn data(&self) -> PauseData {
        PauseData {
            open: self.open,
            busy: self.busy,
            status: self.status.as_str().into(),
            rows: ModelRc::new(VecModel::from(
                self.rows
                    .iter()
                    .zip(&self.checked)
                    .enumerate()
                    .map(|(index, (label, &checked))| PauseRow {
                        label: label.clone(),
                        checked,
                        at_playhead: self.playhead_row == Some(index),
                    })
                    .collect::<Vec<_>>(),
            )),
            can_apply: !self.busy && self.checked.contains(&true),
        }
    }

    pub fn update(&mut self, message: PauseMsg, studio: &mut Studio) {
        match message {
            PauseMsg::Open => {
                if self.subject.as_ref().is_some_and(|(id, revision)| {
                    *revision == studio.edit_revision()
                        && studio.sole_selection().as_ref() == Some(id)
                }) {
                    self.open = true;
                    self.follow_playhead(studio.playhead);
                    return;
                }
                *self = Self {
                    open: true,
                    ..Self::default()
                };
            }
            PauseMsg::Close => self.open = false,
            PauseMsg::Listen(index) => {
                let Some((id, revision)) = &self.subject else {
                    return;
                };
                if *revision != studio.edit_revision() {
                    self.status = t("pauses.changed");
                    return;
                }
                if let Some(&(start, end)) = self.ranges.get(index) {
                    if studio.preview_pause_join(id, start, end) {
                        self.open = false;
                    } else {
                        self.status = t("pauses.listenFailed");
                    }
                }
            }
            PauseMsg::Run(minimum, margin) => self.run(studio, &minimum, &margin),
            PauseMsg::Toggle(index) => {
                if let Some(checked) = self.checked.get_mut(index) {
                    *checked = !*checked;
                }
            }
            PauseMsg::Locate(index) => {
                if let Some(&(start, _)) = self.ranges.get(index) {
                    if self
                        .subject
                        .as_ref()
                        .is_some_and(|(_, revision)| *revision == studio.edit_revision())
                    {
                        studio.seek(start as f32);
                        self.open = false;
                    }
                }
            }
            PauseMsg::Apply => {
                studio.flush_commit();
                let Some((id, revision)) = &self.subject else {
                    return;
                };
                if *revision != studio.edit_revision() {
                    self.status = t("pauses.changed");
                    return;
                }
                let spans: Vec<_> = self
                    .ranges
                    .iter()
                    .zip(&self.checked)
                    .filter_map(|(&range, &checked)| checked.then_some(range))
                    .collect();
                let Some(first_cut) = spans.iter().map(|&(start, _)| start).min_by(f64::total_cmp)
                else {
                    return;
                };
                let Some(clip) = studio.clip(id) else {
                    return;
                };
                let timeline = studio.project().active();
                let follows_main =
                    timeline.linkage && timeline.background_lane() == Some(clip.track_id.as_str());
                if studio.locked(&clip.track_id)
                    || (follows_main
                        && timeline.clips.iter().any(|other| {
                            other.track_id != clip.track_id
                                && other.start >= first_cut - 1e-6
                                && studio.locked(&other.track_id)
                        }))
                {
                    self.status = t("pauses.trackLocked");
                    return;
                }
                let before = studio.edit_revision();
                studio.apply(concat_project::Command::RemovePauses {
                    clip_id: id.clone(),
                    spans,
                });
                if studio.edit_revision() != before {
                    *self = Self::default();
                }
            }
            PauseMsg::Finished { revision, result } => {
                self.busy = false;
                if revision != studio.edit_revision() {
                    self.status = t("pauses.changed");
                    return;
                }
                match result {
                    Ok(candidates) => {
                        let rate = studio.frame_rate();
                        let total: f64 = candidates.iter().map(|(start, end)| end - start).sum();
                        self.status = if candidates.is_empty() {
                            t("pauses.empty")
                        } else {
                            tf(
                                "pauses.summary",
                                &[&candidates.len(), &format!("{total:.2}")],
                            )
                        };
                        self.checked = vec![true; candidates.len()];
                        self.ranges = candidates.clone();
                        self.follow_playhead(studio.playhead);
                        self.rows = candidates
                            .into_iter()
                            .map(|(start, end)| {
                                let start_label = frames_timecode(start as f32, rate);
                                let end_label = frames_timecode(end as f32, rate);
                                let duration = format!("{:.2}", end - start);
                                tf("pauses.row", &[&start_label, &end_label, &duration]).into()
                            })
                            .collect();
                    }
                    Err(error) => self.status = tf("pauses.failed", &[&error]),
                }
            }
        }
    }

    fn follow_playhead(&mut self, position: f32) {
        self.playhead_row = self
            .ranges
            .iter()
            .position(|&(start, end)| (start as f32..=end as f32).contains(&position));
    }
    fn run(&mut self, studio: &mut Studio, minimum: &str, margin: &str) {
        if self.busy {
            return;
        }
        self.rows.clear();
        self.ranges.clear();
        self.checked.clear();
        self.subject = None;
        let Ok(minimum) = minimum.trim().replace(',', ".").parse::<f64>() else {
            self.status = t("pauses.minimumInvalid");
            return;
        };
        if !minimum.is_finite() || minimum <= 0.0 {
            self.status = t("pauses.minimumInvalid");
            return;
        }
        let Ok(margin) = margin.trim().replace(',', ".").parse::<f64>() else {
            self.status = t("pauses.marginInvalid");
            return;
        };
        if !margin.is_finite() || margin < 0.0 {
            self.status = t("pauses.marginInvalid");
            return;
        }
        studio.flush_commit();
        let Some(clip) = studio
            .sole_selection()
            .and_then(|id| studio.clip(&id))
            .filter(|clip| studio.clip_has_sound(clip))
        else {
            self.status = t("pauses.selectClip");
            return;
        };
        if clip.speed_curve.is_some() {
            self.status = t("pauses.variableSpeed");
            return;
        }
        let Some(media) = studio.project().media_by_id(&clip.media_id) else {
            self.status = t("pauses.selectClip");
            return;
        };
        let dirs = studio.host.dirs.clone();
        let path = media.path.clone();
        let source_start = clip.source_start;
        let source_duration = clip.duration * clip.speed;
        let timeline_start = clip.start;
        let speed = clip.speed;
        let stream = clip.audio_stream;
        let revision = studio.edit_revision();
        self.subject = Some((clip.id.clone(), revision));
        self.busy = true;
        self.status = t("pauses.working");
        crate::host::spawn_long_in_project(
            move || {
                concat_speech::pauses::detect_with_margin(
                    &dirs,
                    &path,
                    source_start,
                    source_duration,
                    stream,
                    minimum * speed,
                    margin * speed,
                )
                .map(|candidates| {
                    candidates
                        .into_iter()
                        .map(|(start, end)| {
                            (timeline_start + start / speed, timeline_start + end / speed)
                        })
                        .collect()
                })
            },
            move |studio, _, _, result| {
                studio.handle(crate::panes::Msg::Pause(PauseMsg::Finished {
                    revision,
                    result,
                }));
            },
        );
    }
}
