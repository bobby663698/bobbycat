// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::multicam::Sync;

use super::*;
use crate::ui::{EditorialMulticamAction, EditorialMulticamData, EditorialTab};

impl Studio {
    fn multicam_selection(&self) -> Option<([&Clip; 2], &Clip)> {
        let selection: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.clip(id))
            .collect();
        let [_, _, _] = selection.as_slice() else {
            return None;
        };
        let mut cameras = selection
            .iter()
            .copied()
            .filter(|clip| clip.kind == model::ClipKind::Video);
        let angles = [cameras.next()?, cameras.next()?];
        let master = selection
            .iter()
            .copied()
            .find(|clip| clip.kind == model::ClipKind::Audio)?;
        Some((angles, master))
    }

    pub(crate) fn open_multicam(&mut self) {
        self.editorial_open();
        self.editorial_tab(EditorialTab::Multicam);
    }

    pub(super) fn editorial_multicam_data(&self) -> EditorialMulticamData {
        let [shortcut_a, shortcut_b] =
            ["camera-a", "camera-b"].map(|action| keymap::label(&self.prefs, action).into());
        if let Some(sync) = Sync::of(self.timeline()) {
            return EditorialMulticamData {
                ready: true,
                can_cut: !self.locked(&sync.picture_track)
                    && f64::from(self.playhead) < sync.duration,
                can_move_cut: self
                    .sole_selection()
                    .and_then(|id| self.clip(&id))
                    .is_some_and(|clip| clip.track_id == sync.picture_track && clip.start > 0.0)
                    && !self.locked(&sync.picture_track),
                angle_a: sync.angles[0].name.as_str().into(),
                angle_b: sync.angles[1].name.as_str().into(),
                sync_label: tf(
                    "multicam.currentB",
                    &[&format!("{:.3}", sync.angles[1].source_zero)],
                )
                .into(),
                shortcut_a,
                shortcut_b,
                ..Default::default()
            };
        }
        if let Some(([angle_a, angle_b], master)) = self.multicam_selection() {
            return EditorialMulticamData {
                can_create: true,
                angle_a: angle_a.name.as_str().into(),
                angle_b: angle_b.name.as_str().into(),
                master: master.name.as_str().into(),
                shortcut_a,
                shortcut_b,
                ..Default::default()
            };
        }
        EditorialMulticamData::default()
    }

    pub(crate) fn multicam_cut(&mut self, angle: usize) {
        if let Some(sync) = Sync::of(self.timeline())
            && !self.locked(&sync.picture_track)
        {
            self.apply(Command::CutMulticam {
                angle,
                at: f64::from(self.playhead),
            });
        }
    }

    pub(crate) fn editorial_multicam_action(
        &mut self,
        action: EditorialMulticamAction,
        swap: bool,
        value: &str,
    ) {
        if !self.editorial.open {
            return;
        }
        match action {
            EditorialMulticamAction::Create => {
                let Some((angles, master)) = self.multicam_selection() else {
                    return;
                };
                let mut angle_ids = angles.map(|clip| clip.id.clone());
                if swap {
                    angle_ids.swap(0, 1);
                }
                let audio_id = master.id.clone();
                if self
                    .apply(Command::CreateMulticam {
                        angle_ids,
                        audio_id,
                        name: t("multicam.timelineName"),
                    })
                    .is_some()
                {
                    self.pause();
                    self.seek(0.0);
                }
            }
            EditorialMulticamAction::AngleA => self.multicam_cut(0),
            EditorialMulticamAction::AngleB => self.multicam_cut(1),
            EditorialMulticamAction::MoveCut => {
                if self.editorial_multicam_data().can_move_cut
                    && let Some(right_id) = self.sole_selection()
                {
                    self.apply(Command::MoveMulticamCut {
                        right_id,
                        at: f64::from(self.playhead),
                    });
                }
            }
            EditorialMulticamAction::Correct => {
                let Some(offset) = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|offset| offset.is_finite())
                else {
                    self.notify(&t("multicam.invalidOffset"), true);
                    return;
                };
                if let Some(sync) = Sync::of(self.timeline())
                    && !self.locked(&sync.picture_track)
                {
                    self.apply(Command::CorrectMulticamB { offset });
                }
            }
        }
    }
}
