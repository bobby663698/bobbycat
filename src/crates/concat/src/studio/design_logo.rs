// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use concat_host::media;
use concat_project::{
    Command,
    model::{Clip, ClipKind, MediaKind},
    speed::source_consumed,
};

use crate::host::{pick_files_then, project_epoch, spawn_in_project};
use crate::i18n::t;

use super::Studio;

impl Studio {
    /// A logo can be changed in place on a single unlocked still-image clip.
    pub fn can_replace_design_logo(&self) -> bool {
        self.selected_file(true).is_some()
    }

    /// Picks a new image and changes the selected logo as one undoable edit.
    pub fn replace_design_logo(&self) {
        self.replace_selected_file(true);
    }

    pub fn can_replace_clip_file(&self) -> bool {
        self.selected_file(false).is_some()
    }

    pub fn replace_clip_file(&self) {
        self.replace_selected_file(false);
    }

    fn replace_selected_file(&self, logo_only: bool) {
        let Some(clip) = self.selected_file(logo_only) else {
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
                    .selected_file(logo_only)
                    .is_some_and(|clip| clip.id == clip_id && clip.media_id == media_id)
        };

        let title = if logo_only {
            "seriesDesign.replaceLogo"
        } else {
            "relink.replaceClipFile"
        };
        let choose = if logo_only {
            "seriesDesign.chooseLogoImage"
        } else {
            "relink.chooseReplacement"
        };
        let filter = logo_only.then(|| {
            let extensions: &'static [&'static str] =
                &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"];
            (t("mediaPane.images"), extensions)
        });
        pick_files_then(t(title), filter, move |studio, _, _, paths| {
            if !still_current(studio) {
                return;
            }
            let [path] = paths.as_slice() else {
                studio.notify(&t(choose), true);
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
                        Ok(summary) => {
                            let Some(clip) = studio.selected_file(logo_only) else {
                                return;
                            };
                            let compatible = match (clip.kind, summary.kind) {
                                (ClipKind::Image, MediaKind::Image)
                                | (ClipKind::Video, MediaKind::Video) => true,
                                (ClipKind::Audio, MediaKind::Audio | MediaKind::Video) => {
                                    summary.audio.is_some()
                                }
                                _ => false,
                            };
                            if !compatible {
                                studio.notify(&t(choose), true);
                                return;
                            }
                            if clip.kind != ClipKind::Image
                                && clip.audio_stream.is_some_and(|index| {
                                    !summary
                                        .audio_tracks
                                        .iter()
                                        .any(|track| track.index == index)
                                })
                            {
                                studio.notify(&t("relink.replacementMissingStream"), true);
                                return;
                            }
                            let needed = clip.source_start + source_consumed(clip, clip.duration);
                            if clip.kind != ClipKind::Image
                                && summary
                                    .duration
                                    .is_some_and(|duration| duration + 0.001 < needed)
                            {
                                studio.notify(&t("relink.replacementTooShort"), true);
                                return;
                            }
                            let clip_id = clip.id.clone();
                            studio.apply(Command::ReplaceClipMedia {
                                clip_id,
                                item: summary.to_new_media(),
                                source_start: logo_only.then_some(0.0),
                                enhanced: false,
                                offset: 0.0,
                            });
                        }
                        Err(error) => studio.notify(&error, true),
                    }
                },
            );
        });
    }

    fn selected_file(&self, logo_only: bool) -> Option<&Clip> {
        self.session.as_ref()?;
        let id = self.sole_selection()?;
        self.clip(&id).filter(|clip| {
            let eligible = if logo_only {
                clip.kind == ClipKind::Image
            } else {
                matches!(
                    clip.kind,
                    ClipKind::Video | ClipKind::Audio | ClipKind::Image
                )
            };
            eligible && !self.locked(&clip.track_id)
        })
    }
}
