// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::editorial::{caption_appearance, caption_cut_source};

use super::*;
use crate::ui::{EditorialRuleAction, EditorialRuleData};

#[derive(Default)]
pub(super) struct EditorialRules {
    pending_cut: Option<PendingCut>,
}

struct PendingCut {
    command: Command,
    timeline_id: String,
    revision: u64,
    selection: Vec<String>,
}

impl Studio {
    fn rule_captions(&self) -> Vec<&Clip> {
        let mut captions: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.clip(id))
            .filter(|clip| clip.kind == model::ClipKind::Text && clip.text.is_some())
            .collect();
        captions.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        captions
    }

    fn rule_sound_clips(&self) -> impl Iterator<Item = &Clip> {
        self.selection
            .iter()
            .filter_map(|id| self.clip(id))
            .filter(|clip| self.clip_has_sound(clip) && !self.locked(&clip.track_id))
    }

    fn rule_style_commands(&self, captions: &[&Clip]) -> Vec<Command> {
        let Some(source) = captions.first() else {
            return Vec::new();
        };
        let mut commands = Vec::new();
        for caption in captions {
            if self.locked(&caption.track_id) {
                continue;
            }
            if let Some(style) = caption_appearance(source, caption) {
                commands.extend([
                    Command::UpdateClip {
                        clip_id: caption.id.clone(),
                        patch: concat_project::commands::ClipPatch {
                            text: Some(Some(style)),
                            ..Default::default()
                        },
                    },
                    Command::UpdateClip {
                        clip_id: caption.id.clone(),
                        patch: concat_project::commands::ClipPatch {
                            name: Some(caption.name.clone()),
                            ..Default::default()
                        },
                    },
                ]);
            }
        }
        commands
    }

    fn rule_cut_is_current(&self, cut: &PendingCut) -> bool {
        cut.timeline_id == self.timeline().id
            && cut.revision == self.edit_revision()
            && cut.selection == self.selection
    }

    pub(super) fn editorial_rule_data(&self) -> EditorialRuleData {
        let captions = self.rule_captions();
        let sound_count = self.rule_sound_clips().count();
        EditorialRuleData {
            can_pause: self
                .sole_selection()
                .and_then(|id| self.clip(&id))
                .is_some_and(|clip| self.clip_has_sound(clip) && !self.locked(&clip.track_id)),
            can_preview_cut: caption_cut_source(self.timeline(), &captions).is_some(),
            can_apply_cut: self
                .editorial
                .rules
                .pending_cut
                .as_ref()
                .is_some_and(|cut| self.rule_cut_is_current(cut)),
            can_copy_style: !self.rule_style_commands(&captions).is_empty(),
            sound_count: sound_count as i32,
            selection_summary: tf("editorial.ruleSelection", &[&captions.len(), &sound_count])
                .into(),
        }
    }

    pub(crate) fn editorial_rule_action(&mut self, action: EditorialRuleAction, value: &str) {
        if !self.editorial.open {
            return;
        }
        self.flush_commit();
        match action {
            EditorialRuleAction::Pauses => {
                if self.editorial_rule_data().can_pause {
                    self.editorial_close();
                    self.handle(crate::panes::Msg::Pause(
                        crate::panes::pauses::PauseMsg::Open,
                    ));
                }
            }
            EditorialRuleAction::PreviewCut => self.editorial_preview_caption_cut(),
            EditorialRuleAction::ApplyCut => {
                if let Some(cut) = self.editorial.rules.pending_cut.take()
                    && self.rule_cut_is_current(&cut)
                {
                    self.close_source();
                    self.apply(cut.command);
                }
            }
            EditorialRuleAction::Gain => {
                let Some(gain) = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                else {
                    self.notify(&t("editorial.ruleVolumeInvalid"), true);
                    return;
                };
                let commands = self
                    .rule_sound_clips()
                    .filter(|clip| clip.volume != gain / 100.0)
                    .map(|clip| Command::UpdateClip {
                        clip_id: clip.id.clone(),
                        patch: concat_project::commands::ClipPatch {
                            volume: Some(gain / 100.0),
                            ..Default::default()
                        },
                    })
                    .collect();
                self.editorial_apply_rule_batch(commands);
            }
            EditorialRuleAction::CopyStyle => {
                let commands = self.rule_style_commands(&self.rule_captions());
                self.editorial_apply_rule_batch(commands);
            }
        }
    }

    fn editorial_apply_rule_batch(&mut self, commands: Vec<Command>) {
        if !commands.is_empty() {
            let revision = self.edit_revision();
            self.apply(Command::Batch { commands });
            if self.edit_revision() != revision {
                self.notify(&t("editorial.ruleApplied"), false);
            }
        }
    }

    fn editorial_preview_caption_cut(&mut self) {
        self.editorial.rules.pending_cut = None;
        let timeline = self.timeline();
        let captions = self.rule_captions();
        let Some((source, track)) = caption_cut_source(timeline, &captions) else {
            self.notify(&t("captions.cutUnavailable"), true);
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let (command, scratch) = match session.preview_caption_removal(
            source.to_owned(),
            track,
            captions.iter().map(|caption| caption.id.clone()).collect(),
        ) {
            Ok(preview) => preview,
            Err(error) => {
                self.notify(&error.to_string(), true);
                return;
            }
        };
        let locked_lane_would_change = timeline.tracks.iter().any(|track| {
            self.locked(&track.id)
                && !timeline
                    .clips
                    .iter()
                    .filter(|clip| clip.track_id == track.id)
                    .eq(scratch
                        .active()
                        .clips
                        .iter()
                        .filter(|clip| clip.track_id == track.id))
        });
        if locked_lane_would_change {
            self.notify(&t("captions.cutLocked"), true);
            return;
        }
        let pending = PendingCut {
            command,
            timeline_id: timeline.id.clone(),
            revision: self.edit_revision(),
            selection: self.selection.clone(),
        };
        if self.preview_scratch(&scratch, t("captions.cutPreview")) {
            self.editorial.rules.pending_cut = Some(pending);
            self.editorial_close();
            self.notify(&t("editorial.rulePreviewReady"), false);
        } else {
            self.notify(&t("ai.previewUnavailable"), true);
        }
    }
}
