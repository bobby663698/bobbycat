// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{CaptionsPane, PathBuf, file_stem};
use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{CaptionBilingualData, CaptionWorkbench};
use concat_project::Command;
use concat_project::bilingual::{self, SubtitlePair, TranslationStatus};
use concat_project::commands::{ClipPatch, TrackFlag};
use concat_project::model::{Clip, ClipKind};
use slint::{Model, SharedString, VecModel};
use std::rc::Rc;

impl CaptionsPane {
    fn bilingual_selection<'a>(&self, studio: &'a Studio) -> Option<&'a Clip> {
        studio
            .sole_selection()
            .and_then(|id| self.workbench_row(studio, &id))
    }

    fn bilingual_pair(&self, studio: &Studio) -> Option<SubtitlePair> {
        let selected = self.bilingual_selection(studio)?;
        bilingual::pairs(studio.timeline())
            .into_iter()
            .find(|pair| {
                (pair.source_id == selected.id || pair.translation_id == selected.id)
                    && pair.status(studio.timeline()) != TranslationStatus::Unavailable
            })
    }

    pub(super) fn publish_bilingual(&self, studio: &Studio, global: &CaptionWorkbench<'_>) {
        let mut data = CaptionBilingualData::default();
        let mut shown = -1;
        let mut ids = Vec::<SharedString>::new();
        let mut labels = Vec::<SharedString>::new();
        let timeline = studio.timeline();
        if let Some(pair) = self.bilingual_pair(studio) {
            let (source, translation) = (
                timeline.clip(&pair.source_id).unwrap(),
                timeline.clip(&pair.translation_id).unwrap(),
            );
            data.paired = true;
            data.source_id = source.id.as_str().into();
            data.translation_id = translation.id.as_str().into();
            data.source_text = source.text.as_ref().unwrap().content.as_str().into();
            data.translation_text = translation.text.as_ref().unwrap().content.as_str().into();
            data.source_writable = !studio.locked(&source.track_id);
            data.translation_writable = !studio.locked(&translation.track_id);
            data.needs_review = pair.status(timeline) == TranslationStatus::NeedsReview;
            data.can_switch = [source, translation].iter().all(|clip| {
                !studio.locked(&clip.track_id)
                    && timeline.clips.iter().all(|other| {
                        other.track_id != clip.track_id || other.kind == ClipKind::Text
                    })
            });
            data.can_stack = data.source_writable
                && data.translation_writable
                && source.keys.is_empty()
                && translation.keys.is_empty();
            let visible = |clip: &Clip| {
                timeline
                    .track(&clip.track_id)
                    .is_some_and(|track| track.visible)
            };
            shown = match (visible(source), visible(translation)) {
                (true, true) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (false, false) => -1,
            };
        } else if let Some(source) = self.bilingual_selection(studio)
            && source.text.is_some()
            && !studio.locked(&source.track_id)
        {
            data.source_id = source.id.as_str().into();
            let pairs = bilingual::pairs(timeline);
            let mut candidates: Vec<_> = timeline
                .clips
                .iter()
                .filter(|clip| {
                    clip.kind == ClipKind::Text
                        && clip.text.is_some()
                        && clip.track_id != source.track_id
                        && !studio.locked(&clip.track_id)
                        && !pairs.iter().any(|pair| {
                            pair.status(timeline) != TranslationStatus::Unavailable
                                && (pair.source_id == clip.id || pair.translation_id == clip.id)
                        })
                })
                .collect();
            candidates.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
            for clip in candidates {
                let time = crate::format::frames_timecode(clip.start as f32, studio.frame_rate());
                let excerpt: String = clip
                    .text
                    .as_ref()
                    .unwrap()
                    .content
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(32)
                    .collect();
                ids.push(clip.id.as_str().into());
                labels.push(format!("{} · {time} · {excerpt}", clip.track_id).into());
            }
        }
        if global.get_bilingual_visible() != shown {
            global.set_bilingual_visible(shown);
        }
        if global.get_bilingual() != data {
            global.set_bilingual(data);
        }
        if !global.get_translation_ids().iter().eq(ids.iter().cloned()) {
            global.set_translation_ids(Rc::new(VecModel::from(ids)).into());
        }
        if !global
            .get_translation_labels()
            .iter()
            .eq(labels.iter().cloned())
        {
            global.set_translation_labels(Rc::new(VecModel::from(labels)).into());
        }
    }

    pub(super) fn confirm_bilingual(
        &self,
        studio: &mut Studio,
        source_id: String,
        translation_id: String,
    ) {
        studio.flush_commit();
        let matches_selection = self.bilingual_pair(studio).map_or_else(
            || {
                self.bilingual_selection(studio)
                    .is_some_and(|clip| clip.id == source_id)
            },
            |pair| pair.source_id == source_id && pair.translation_id == translation_id,
        );
        if matches_selection
            && [&source_id, &translation_id].iter().all(|id| {
                studio
                    .clip(id.as_str())
                    .is_some_and(|clip| !studio.locked(&clip.track_id))
            })
        {
            studio.apply(Command::ConfirmSubtitlePair {
                source_id,
                translation_id,
            });
        }
    }

    pub(super) fn save_bilingual(&self, studio: &mut Studio, id: &str, words: String) {
        studio.flush_commit();
        let Some(pair) = self.bilingual_pair(studio) else {
            return;
        };
        if pair.source_id != id && pair.translation_id != id {
            return;
        }
        let Some(clip) = studio.clip(id) else { return };
        if studio.locked(&clip.track_id) {
            return;
        }
        let Some(mut text) = clip.text.clone() else {
            return;
        };
        if text.content != words {
            text.set_content(words, None);
            studio.apply(Command::UpdateClip {
                clip_id: id.to_owned(),
                patch: ClipPatch {
                    text: Some(Some(text)),
                    ..Default::default()
                },
            });
        }
    }

    pub(super) fn bilingual_visibility(&self, studio: &mut Studio, mode: i32) {
        studio.flush_commit();
        let (source, translation) = match mode {
            0 => (true, true),
            1 => (true, false),
            2 => (false, true),
            _ => return,
        };
        let Some(pair) = self.bilingual_pair(studio) else {
            return;
        };
        let timeline = studio.timeline();
        let mut commands = Vec::new();
        for (id, value) in [(pair.source_id, source), (pair.translation_id, translation)] {
            let track_id = &timeline.clip(&id).unwrap().track_id;
            if studio.locked(track_id)
                || timeline
                    .clips
                    .iter()
                    .any(|clip| clip.track_id == *track_id && clip.kind != ClipKind::Text)
            {
                return;
            }
            commands.push(Command::SetTrackFlag {
                track_id: track_id.clone(),
                flag: TrackFlag::Visible,
                value,
            });
        }
        studio.apply(Command::Batch { commands });
    }

    pub(super) fn stack_bilingual(&self, studio: &mut Studio) {
        studio.flush_commit();
        let Some(pair) = self.bilingual_pair(studio) else {
            return;
        };
        let mut commands = Vec::new();
        for (id, offset_y) in [(pair.source_id, 0.19), (pair.translation_id, 0.35)] {
            let clip = studio.clip(&id).unwrap();
            if studio.locked(&clip.track_id) || !clip.keys.is_empty() {
                return;
            }
            commands.push(Command::SetClipTransform {
                clip_id: id,
                offset_x: None,
                offset_y: Some(offset_y),
                scale: None,
                rotation: None,
                stretch_x: None,
                stretch_y: None,
            });
        }
        studio.apply(Command::Batch { commands });
    }

    pub(super) fn export_bilingual(&self, studio: &mut Studio, translation: bool) {
        studio.flush_commit();
        let Some(pair) = self.bilingual_pair(studio) else {
            return;
        };
        let id = if translation {
            &pair.translation_id
        } else {
            &pair.source_id
        };
        let clip = studio.clip(id).unwrap();
        let Some(srt) = bilingual::export_track_srt(studio.timeline(), &clip.track_id) else {
            return;
        };
        let Some(scope) = Self::workbench_scope(studio) else {
            return;
        };
        let revision = studio.edit_revision();
        let folder = PathBuf::from(&scope.0);
        let suffix = if translation { "translation" } else { "source" };
        let name = format!("{}-{suffix}.srt", file_stem(studio));
        let title = t("captions.exportSrt");
        let family = t("captions.subRipSubtitles");
        crate::host::after_dialog(
            move || {
                let chosen =
                    crate::platform::save_file(&title, &folder, &name, (&family, &["srt"]))?;
                Some(
                    if chosen
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("srt"))
                    {
                        chosen
                    } else {
                        chosen.with_extension("srt")
                    },
                )
            },
            move |studio, _, _, path| {
                if Self::workbench_scope(studio).as_ref() != Some(&scope)
                    || studio.edit_revision() != revision
                {
                    studio.notify(&t("captions.correctionExpired"), true);
                    return;
                }
                match std::fs::write(&path, srt) {
                    Ok(()) => studio.notify(
                        &tf("captions.bilingualExported", &[&path.to_string_lossy()]),
                        false,
                    ),
                    Err(error) => {
                        studio.notify(&tf("captions.couldNotWriteSubtitles", &[&error]), true)
                    }
                }
            },
        );
    }
}
