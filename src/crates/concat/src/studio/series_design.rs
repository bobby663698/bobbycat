use super::*;
use concat_host::templates::design::{self, DesignInfo, StylePart};
use slint::{ModelRc, VecModel};

const PARTS: [StylePart; 6] = [
    StylePart::Intro,
    StylePart::Captions,
    StylePart::LowerThird,
    StylePart::Transition,
    StylePart::Color,
    StylePart::Outro,
];
const KINDS: [StylePart; 6] = [
    StylePart::Intro,
    StylePart::Outro,
    StylePart::LowerThird,
    StylePart::Captions,
    StylePart::Transition,
    StylePart::Color,
];
const LABELS: [&str; 6] = [
    "seriesDesign.intro",
    "seriesDesign.captions",
    "seriesDesign.lowerThird",
    "mediaPane.transitions",
    "series.partColor",
    "seriesDesign.outro",
];

#[derive(Default)]
pub(crate) struct SeriesDesign {
    mode: Option<bool>,
    kind: usize,
    entries: Vec<DesignInfo>,
    id: String,
    selected: [bool; 6],
    status: String,
    replacement: Option<(String, usize, Vec<String>, serde_json::Value)>,
    preview: Option<Preview>,
}

struct Preview {
    ticket: i32,
    document: serde_json::Value,
    selection: Vec<String>,
    targets: Vec<String>,
    playhead: f32,
    plan: design::DesignPlan,
    summary: String,
}

fn model<T: Clone + 'static>(values: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values))
}

impl SeriesDesign {
    pub fn open(&self) -> bool {
        self.mode.is_some()
    }

    fn shown(&self) -> impl Iterator<Item = &DesignInfo> {
        self.entries
            .iter()
            .filter(|item| self.mode == Some(true) || item.parts.contains(&KINDS[self.kind]))
    }

    fn available(&self) -> [bool; 6] {
        let entry = self.entries.iter().find(|entry| entry.id == self.id);
        PARTS.map(|part| entry.is_some_and(|entry| entry.parts.contains(&part)))
    }
}

impl Studio {
    pub fn open_series_design(&mut self, kit: bool) {
        self.flush_commit_as_command();
        if self.session.is_none() {
            return;
        }
        self.series_design = SeriesDesign {
            mode: Some(kit),
            entries: design::list(&self.host.dirs.config),
            ..Default::default()
        };
        self.series_choose_first();
    }

    pub fn close_series_design(&mut self) {
        self.series_design = SeriesDesign::default();
    }

    fn series_choose_first(&mut self) {
        let id = self
            .series_design
            .shown()
            .next()
            .map(|item| item.id.clone())
            .unwrap_or_default();
        self.series_pick(&id);
    }

    pub fn series_kind(&mut self, kind: i32) {
        if let Ok(kind) = usize::try_from(kind)
            && kind < KINDS.len()
        {
            self.series_design.kind = kind;
            self.series_choose_first();
        }
    }

    pub fn series_pick(&mut self, id: &str) {
        let panel = &mut self.series_design;
        panel.id = id.to_owned();
        panel.selected = panel.available();
        panel.replacement = None;
        panel.preview = None;
        panel.status.clear();
    }

    pub fn series_part(&mut self, kind: i32, selected: bool) {
        let panel = &mut self.series_design;
        if let Ok(kind) = usize::try_from(kind)
            && kind < PARTS.len()
            && panel.available()[kind]
        {
            panel.selected[kind] = selected;
            panel.preview = None;
            panel.status.clear();
        }
    }

    pub fn series_save(&mut self, kind: i32, name: &str, replace: bool) {
        let Ok(kind) = usize::try_from(kind) else {
            return;
        };
        let Some(part) = KINDS.get(kind).copied() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let name = name.trim();
        let key = (
            name.to_lowercase(),
            kind,
            self.selection.clone(),
            session.document(),
        );
        let panel = &mut self.series_design;
        let config = &self.host.dirs.config;
        let entries = design::list(config);
        let exists = entries
            .iter()
            .any(|entry| entry.name.to_lowercase() == key.0 && entry.parts.contains(&part));
        if exists && (!replace || panel.replacement.as_ref() != Some(&key)) {
            panel.replacement = Some(key);
            return;
        }
        panel.replacement = None;
        match design::save(
            config,
            session.path(),
            session.project(),
            name,
            &[(part, self.selection.clone())],
        ) {
            Ok(info) => {
                panel.entries = design::list(config);
                panel.id = info.id;
                panel.status = info.name;
            }
            Err(error) => panel.status = error,
        }
    }

    fn series_plan(&self, id: &str, parts: &[StylePart]) -> Result<design::DesignPlan, String> {
        let selection: Vec<_> = self
            .selection
            .iter()
            .filter(|id| {
                self.clip(id)
                    .is_some_and(|clip| !self.locked(&clip.track_id))
            })
            .cloned()
            .collect();
        design::plan(
            &self.host.dirs.config,
            self.project(),
            id,
            parts,
            f64::from(self.playhead),
            &selection,
        )
    }

    pub fn series_apply(&mut self, id: &str) {
        if self.series_design.mode != Some(false) || self.session.is_none() {
            return;
        }
        match self.series_plan(id, &[KINDS[self.series_design.kind]]) {
            Ok(plan) => {
                self.apply(plan.command);
                self.close_series_design();
            }
            Err(error) => self.series_design.status = error,
        }
    }

    /// No selection means the programme. Do not turn unrelated titles into
    /// subtitles or grade artwork on an overlay lane. An explicit selection
    /// never expands, even if every chosen clip is locked.
    fn kit_targets(&self) -> Vec<String> {
        use concat_project::model::{ClipKind, TrackRole};
        let timeline = self.timeline();
        timeline
            .clips
            .iter()
            .filter(|clip| {
                if self.locked(&clip.track_id) {
                    return false;
                }
                if !self.selection.is_empty() {
                    return self.selection.contains(&clip.id);
                }
                timeline.track(&clip.track_id).is_some_and(|track| {
                    track.visible
                        && match clip.kind {
                            ClipKind::Text => track.role == Some(TrackRole::Caption),
                            ClipKind::Video => true,
                            ClipKind::Image => {
                                matches!(track.role, Some(TrackRole::ARoll | TrackRole::BRoll))
                            }
                            _ => false,
                        }
                })
            })
            .map(|clip| clip.id.clone())
            .collect()
    }

    fn kit_trial(&self, ticket: i32) -> Result<(Preview, concat_project::Project), String> {
        let session = self.session.as_ref().ok_or_else(|| t("ducking.stale"))?;
        let panel = &self.series_design;
        let parts: Vec<_> = PARTS
            .into_iter()
            .zip(panel.selected)
            .filter_map(|(part, on)| on.then_some(part))
            .collect();
        let targets = self.kit_targets();
        // The visible project already contains manual corrections. Never bake
        // them into the source text, style or transform while applying a kit.
        let plan = design::plan_kit(
            &self.host.dirs.config,
            session.base_project(),
            &panel.id,
            &parts,
            f64::from(self.playhead),
            &targets,
        )?;
        let document = session.document();
        let mut scratch = concat_project::Editor::from_document(&document)
            .ok_or_else(|| t("ai.previewUnavailable"))?;
        if !scratch
            .apply(plan.command.clone())
            .map_err(|err| err.to_string())?
            .applied
        {
            return Err(t("captions.styleNoChange"));
        }
        let summary = plan
            .changes
            .iter()
            .filter_map(|change| {
                let i = PARTS.iter().position(|part| *part == change.part)?;
                Some(format!("{}: {}", t(LABELS[i]), change.clips))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let preview = Preview {
            ticket,
            document,
            selection: self.selection.clone(),
            targets,
            playhead: self.playhead,
            plan,
            summary,
        };
        Ok((preview, self.visible_scratch(scratch.project().clone())))
    }

    pub fn series_preview(&mut self, ticket: i32) {
        if self.series_design.mode != Some(true) || ticket <= 0 {
            return;
        }
        self.series_design.preview = None;
        match self.kit_trial(ticket) {
            Ok((preview, project)) => {
                let timeline = self.timeline();
                let first = project
                    .active()
                    .clips
                    .iter()
                    .filter(|clip| timeline.clip(&clip.id) != Some(clip.as_ref()))
                    .map(|clip| clip.start)
                    .reduce(f64::min);
                if let Some(first) = first
                    && self.preview_scratch(&project, t("series.brandKitTitle"))
                {
                    self.source_seek((first - 0.3).max(0.0));
                    self.series_design.preview = Some(preview);
                    self.series_design.status.clear();
                } else {
                    self.series_design.status = t("captions.styleNoChange");
                }
            }
            Err(error) => self.series_design.status = error,
        }
    }

    pub fn series_adopt(&mut self, ticket: i32) {
        if self.source.is_some() {
            return;
        }
        let Some(preview) = self.series_design.preview.take() else {
            return;
        };
        if ticket != preview.ticket || !self.series_preview_current(&preview) {
            self.series_design.status = t("ducking.stale");
            return;
        }
        self.apply(preview.plan.command);
        self.close_series_design();
    }

    fn series_preview_current(&self, preview: &Preview) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.document() == preview.document)
            && self.selection == preview.selection
            && self.playhead == preview.playhead
            && self.kit_targets() == preview.targets
    }

    pub(super) fn publish_series_design(&self, app: &App) {
        let panel = &self.series_design;
        if !panel.open() && !app.get_series_design().open && !app.get_series_kit().open {
            return;
        }
        // The monitor owns the screen while the scratch source is playing.
        // Closing it publishes the original dialog and the same review ticket.
        let kit = panel.mode == Some(true) && !(panel.preview.is_some() && self.source.is_some());
        let shown: Vec<_> = panel.shown().collect();
        let index = shown
            .iter()
            .position(|item| item.id == panel.id)
            .map_or(-1, |index| index as i32);
        app.set_series_index(index);
        app.set_series_names(model(
            shown.iter().map(|item| item.name.as_str().into()).collect(),
        ));
        app.set_series_entries(model(
            shown
                .iter()
                .map(|item| crate::ui::SeriesDesignTemplateRow {
                    id: item.id.as_str().into(),
                    name: item.name.as_str().into(),
                })
                .collect(),
        ));
        let preview = panel
            .preview
            .as_ref()
            .filter(|preview| self.series_preview_current(preview));
        app.set_series_design(crate::ui::SeriesDesignTemplatesData {
            open: panel.mode == Some(false),
            busy: false,
            can_save: !self.selection.is_empty(),
            can_apply: index >= 0,
            replacement_required: panel.replacement.is_some(),
            status: panel.status.as_str().into(),
        });
        app.set_series_kit(crate::ui::SeriesBrandKitData {
            open: kit,
            kit_ids: model(shown.iter().map(|item| item.id.as_str().into()).collect()),
            kit_names: model(shown.iter().map(|item| item.name.as_str().into()).collect()),
            kit_index: index,
            available: model(panel.available().to_vec()),
            selected: model(panel.selected.to_vec()),
            busy: false,
            can_preview: index >= 0 && panel.selected.contains(&true),
            can_apply: preview.is_some_and(|p| !p.plan.changes.is_empty()),
            preview_ticket: preview.map_or(-1, |p| p.ticket),
            preview_summary: preview.map_or("", |p| p.summary.as_str()).into(),
            status: if panel.preview.is_some() && preview.is_none() {
                t("ducking.stale").into()
            } else if panel.status.is_empty() && kit {
                let zh = crate::i18n::current() == "zh-Hans";
                match (index >= 0, self.selection.is_empty(), zh) {
                    (false, _, true) => "在“设计模板”中将不同部分保存为同一名称，即可组成套件。",
                    (false, _, false) => "Save designs under one name to build a kit.",
                    (true, true, true) => "作用于全片的可见画面和字幕轨。保留手调项，关闭预演后再采用。",
                    (true, true, false) => "All visible footage and caption lanes. Close the preview to apply.",
                    (true, false, true) => "样式仅用于选中片段。保留手调项，关闭预演后再采用。",
                    (true, false, false) => "Styles target selected clips only. Close the preview to apply.",
                }.into()
            } else {
                panel.status.as_str().into()
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::TextStyle;

    #[test]
    fn kit_trial_respects_manual_overlays_and_expires_on_a_changed_selection() {
        let (_root, mut studio, video) = crate::studio::edit::sst_tests::seeded();
        let caption = |start: f64, size: f64, words: &str| Command::AddTextClip {
            track_id: None,
            above: true,
            start,
            style: Some(TextStyle {
                content: words.into(),
                font_size: size,
                color: "#EEEEEE".into(),
                ..Default::default()
            }),
            duration: Some(1.0),
            offset_y: None,
        };
        let design = studio.apply(caption(0.0, 0.08, "Template")).unwrap();
        let id = studio.apply(caption(2.0, 0.05, "Original")).unwrap();
        studio.selection = vec![design];
        studio.open_series_design(false);
        studio.series_save(3, "Kit", false);
        studio.close_series_design();

        let mut manual = studio.clip(&id).unwrap().clone();
        manual.text.as_mut().unwrap().content = "Edited manually".into();
        manual.text.as_mut().unwrap().color = "#11CC22".into();
        studio
            .session
            .as_mut()
            .unwrap()
            .record_manual(&manual, false)
            .unwrap();
        let before = studio.session.as_ref().unwrap().document();
        studio.selection.clear();
        assert!(studio.kit_targets().contains(&video));
        studio.selection = vec![id.clone()];
        studio.open_series_design(true);
        assert_eq!(studio.kit_targets(), [id.clone()]);
        let (review, scratch) = studio.kit_trial(1).unwrap();
        let text = scratch.active().clip(&id).unwrap().text.as_ref().unwrap();
        assert_eq!(text.content, "Edited manually");
        assert_eq!(text.color, "#11CC22");
        assert_eq!(text.font_size, 0.08);
        assert_eq!(studio.session.as_ref().unwrap().document(), before);

        studio.series_design.preview = Some(review);
        studio.selection.clear();
        studio.series_adopt(1);
        assert_eq!(studio.session.as_ref().unwrap().document(), before);
        studio.selection = vec![id.clone()];
        studio.series_design.preview = Some(studio.kit_trial(2).unwrap().0);
        studio.series_adopt(2);
        let session = studio.session.as_ref().unwrap();
        let base = session
            .base_project()
            .active()
            .clip(&id)
            .unwrap()
            .text
            .as_ref()
            .unwrap();
        assert_eq!(base.content, "Original");
        assert_eq!(base.color, "#EEEEEE");
        assert_eq!(base.font_size, 0.08);
        assert_eq!(studio.clip(&id).unwrap().text.as_ref(), Some(text));
        assert_eq!(session.manual_count(), 1);
        studio.undo();
        assert_eq!(studio.session.as_ref().unwrap().document(), before);
    }
}
