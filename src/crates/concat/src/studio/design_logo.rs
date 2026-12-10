// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use concat_host::media;
use concat_project::{
    Command,
    model::{Clip, ClipKind, MediaKind},
};

use crate::host::{pick_files_then, project_epoch, spawn_in_project};
use crate::i18n::t;

use super::Studio;

impl Studio {
    /// A logo can be changed in place on a single unlocked still-image clip.
    pub fn can_replace_design_logo(&self) -> bool {
        self.selected_logo().is_some()
    }

    /// Picks a new image and changes the selected logo as one undoable edit.
    pub fn replace_design_logo(&self) {
        let Some(clip) = self.selected_logo() else {
            return;
        };
        let epoch = project_epoch();
        let timeline = self.timeline().id.clone();
        let clip_id = clip.id.clone();
        let media_id = clip.media_id.clone();
        let still_current = move |studio: &Studio| {
            project_epoch() == epoch
                && studio.timeline().id == timeline
                && studio
                    .selected_logo()
                    .is_some_and(|clip| clip.id == clip_id && clip.media_id == media_id)
        };

        pick_files_then(
            t("seriesDesign.replaceLogo"),
            Some((
                t("mediaPane.images"),
                &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"],
            )),
            move |studio, _, _, paths| {
                if !still_current(studio) {
                    return;
                }
                let [path] = paths.as_slice() else {
                    studio.notify(&t("seriesDesign.chooseLogoImage"), true);
                    return;
                };
                let path = path.to_string_lossy().into_owned();
                spawn_in_project(
                    move || media::probe(&path),
                    move |studio, _, _, result| {
                        if !still_current(studio) {
                            return;
                        }
                        match result {
                            Ok(summary) if summary.kind == MediaKind::Image => {
                                let Some(clip_id) = studio.sole_selection() else {
                                    return;
                                };
                                studio.apply(Command::ReplaceClipMedia {
                                    clip_id,
                                    item: summary.to_new_media(),
                                    source_start: Some(0.0),
                                    enhanced: false,
                                    offset: 0.0,
                                });
                            }
                            Ok(_) => studio.notify(&t("seriesDesign.chooseLogoImage"), true),
                            Err(error) => studio.notify(&error, true),
                        }
                    },
                );
            },
        );
    }

    fn selected_logo(&self) -> Option<&Clip> {
        self.session.as_ref()?;
        let id = self.sole_selection()?;
        self.clip(&id)
            .filter(|clip| clip.kind == ClipKind::Image && !self.locked(&clip.track_id))
    }
}
