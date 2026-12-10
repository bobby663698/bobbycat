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

    pub fn series_preview(&mut self, ticket: i32) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let panel = &self.series_design;
        if panel.mode != Some(true) {
            return;
        }
        let parts: Vec<_> = PARTS
            .into_iter()
            .zip(panel.selected)
            .filter_map(|(part, on)| on.then_some(part))
            .collect();
        match self.series_plan(&panel.id, &parts) {
            Ok(plan) => {
                let summary = plan
                    .changes
                    .iter()
                    .filter_map(|change| {
                        let i = PARTS.iter().position(|part| *part == change.part)?;
                        Some(format!("{}: {}", t(LABELS[i]), change.clips))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.series_design.preview = Some(Preview {
                    ticket,
                    document: session.document(),
                    selection: self.selection.clone(),
                    playhead: self.playhead,
                    plan,
                    summary,
                });
                self.series_design.status.clear();
            }
            Err(error) => {
                self.series_design.preview = None;
                self.series_design.status = error;
            }
        }
    }

    pub fn series_adopt(&mut self, ticket: i32) {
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
    }

    pub(super) fn publish_series_design(&self, app: &App) {
        let panel = &self.series_design;
        if !panel.open() && !app.get_series_design().open && !app.get_series_kit().open {
            return;
        }
        let kit = panel.mode == Some(true);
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
            status: panel.status.as_str().into(),
        });
    }
}
