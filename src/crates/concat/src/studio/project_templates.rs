use super::*;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct ProjectTemplates {
    pub open: bool,
    name: String,
    entries: Vec<templates::TemplateInfo>,
    selected: Option<usize>,
    slot: Option<usize>,
    fills: Vec<templates::SlotFill>,
    destination: Option<PathBuf>,
    error: Option<TemplateError>,
    busy: bool,
}

enum TemplateError {
    Slot(String),
    Create(String),
}

fn rows<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

impl ProjectTemplates {
    fn template(&self) -> Option<&templates::TemplateInfo> {
        self.entries.get(self.selected?)
    }

    fn set_slot(&mut self, slot: Option<usize>) {
        if self.slot != slot && matches!(self.error, Some(TemplateError::Slot(_))) {
            self.error = None;
        }
        self.slot = slot;
    }

    pub(crate) fn edit_name(&mut self, name: &str) {
        if self.name.trim() != name.trim() && matches!(self.error, Some(TemplateError::Create(_))) {
            self.error = None;
        }
        name.clone_into(&mut self.name);
    }

    fn ready(&self) -> bool {
        self.open
            && !self.busy
            && !self.name.trim().is_empty()
            && self.destination.is_some()
            && self
                .template()
                .is_some_and(|entry| entry.slots.len() == self.fills.len())
    }
}

impl Studio {
    pub fn use_project_template(&mut self) {
        let entries = templates::list(&self.host.dirs.config);
        let first = entries.first().map(|entry| entry.path.clone());
        self.project_templates = ProjectTemplates {
            open: true,
            entries,
            ..Default::default()
        };
        if let Some(id) = first {
            self.pick_project_template(&id);
        }
    }

    pub fn pick_project_template(&mut self, id: &str) {
        let panel = &mut self.project_templates;
        if panel.busy {
            return;
        }
        let Some(index) = panel.entries.iter().position(|entry| entry.path == id) else {
            return;
        };
        if panel.selected == Some(index) {
            return;
        }
        let entry = &panel.entries[index];
        panel.selected = Some(index);
        panel.slot = (!entry.slots.is_empty()).then_some(0);
        panel.name = entry.name.clone();
        panel.fills.clear();
        panel.error = None;
    }

    pub fn pick_project_slot(&mut self, id: &str) {
        let panel = &mut self.project_templates;
        let slot = panel
            .template()
            .and_then(|entry| entry.slots.iter().position(|slot| slot.media_id == id));
        panel.set_slot(slot);
    }

    pub fn choose_project_template_media(&mut self, template_id: &str, slot_id: &str) {
        let panel = &mut self.project_templates;
        let Some(slot) = panel
            .template()
            .filter(|entry| entry.path == template_id)
            .and_then(|entry| entry.slots.iter().find(|slot| slot.media_id == slot_id))
            .cloned()
        else {
            return;
        };
        if panel.busy {
            return;
        }
        let template_id = template_id.to_owned();
        panel.busy = true;
        crate::host::after_dialog(
            move || {
                Some(
                    platform::pick_files(&tf("template.pickSlot", &[&slot.name]), None)
                        .map(|paths| (slot, paths)),
                )
            },
            move |studio, _, _, picked| {
                let panel = &mut studio.project_templates;
                let Some((slot, mut paths)) = picked else {
                    panel.busy = false;
                    return;
                };
                if paths.len() != 1 {
                    panel.busy = false;
                    panel.error = Some(TemplateError::Slot(tf("template.oneFile", &[&slot.name])));
                    return;
                }
                let path = paths.remove(0);
                spawn_long(
                    move || {
                        let item = concat_host::media::probe(&path.to_string_lossy())
                            .map_err(|err| format!("{}: {err}", slot.name))?
                            .to_new_media();
                        if item.kind != slot.kind {
                            return Err(tf("template.wrongKind", &[&slot.name]));
                        }
                        Ok(templates::SlotFill {
                            media_id: slot.media_id,
                            item,
                        })
                    },
                    move |studio, _, _, result| {
                        let panel = &mut studio.project_templates;
                        if !panel.open
                            || !panel
                                .template()
                                .is_some_and(|entry| entry.path == template_id)
                        {
                            return;
                        }
                        panel.busy = false;
                        match result {
                            Ok(fill) => {
                                panel.fills.retain(|old| old.media_id != fill.media_id);
                                panel.fills.push(fill);
                                panel.error = None;
                            }
                            Err(error) => panel.error = Some(TemplateError::Slot(error)),
                        }
                    },
                );
            },
        );
    }

    pub fn choose_project_template_destination(&mut self) {
        let panel = &mut self.project_templates;
        if !panel.open || panel.busy {
            return;
        }
        panel.busy = true;
        crate::host::after_dialog(
            || Some(platform::pick_folder(&t("template.destination"), "")),
            |studio, _, _, folder| {
                let panel = &mut studio.project_templates;
                panel.busy = false;
                if let Some(folder) = folder {
                    panel.destination = Some(folder);
                    panel.error = None;
                }
            },
        );
    }

    pub fn create_project_from_template(&mut self) {
        let panel = &mut self.project_templates;
        if !panel.ready() {
            return;
        }
        let (Some(entry), Some(destination)) = (panel.template(), panel.destination.as_ref())
        else {
            return;
        };
        let (template, location, name, fills) = (
            entry.path.clone(),
            destination.to_string_lossy().into_owned(),
            panel.name.trim().to_owned(),
            panel.fills.clone(),
        );
        panel.busy = true;
        spawn_long(
            move || templates::instantiate(&template, &location, &name, fills),
            |studio, _, _, result| {
                let panel = &mut studio.project_templates;
                panel.busy = false;
                match result {
                    Ok(info) => {
                        studio.project_templates = ProjectTemplates::default();
                        studio.notify(&tf("template.created", &[&info.path]), false);
                    }
                    Err(error) => panel.error = Some(TemplateError::Create(error)),
                }
            },
        );
    }

    pub(super) fn publish_project_templates(&self, app: &App) {
        let panel = &self.project_templates;
        if !panel.open && !app.get_series_project().open {
            return;
        }
        let slots = panel
            .template()
            .map(|entry| entry.slots.as_slice())
            .unwrap_or_default();
        app.set_series_project_slot_labels(rows(
            slots.iter().map(|slot| slot.name.as_str().into()).collect(),
        ));
        app.set_series_project_slots(rows(
            slots
                .iter()
                .map(|slot| {
                    let fill = panel
                        .fills
                        .iter()
                        .find(|fill| fill.media_id == slot.media_id);
                    crate::ui::SeriesProjectSlotRow {
                        id: slot.media_id.as_str().into(),
                        label: slot.name.as_str().into(),
                        detail: {
                            let kind = t(match slot.kind {
                                model::MediaKind::Image => "mediaPane.images",
                                model::MediaKind::Video => "common.video",
                                model::MediaKind::Audio => "common.audio",
                            });
                            if crate::i18n::current() == "zh-Hans" {
                                format!("{kind} · {:.1} 秒", slot.seconds).into()
                            } else {
                                format!("{kind} · {:.1} s", slot.seconds).into()
                            }
                        },
                        media_label: fill.map_or("", |f| f.item.name.as_str()).into(),
                        filled: fill.is_some(),
                    }
                })
                .collect(),
        ));
        app.set_series_project_entry_labels(rows(
            panel
                .entries
                .iter()
                .map(|entry| entry.name.as_str().into())
                .collect(),
        ));
        app.set_series_project_entries(rows(
            panel
                .entries
                .iter()
                .map(|entry| crate::ui::SeriesProjectTemplateRow {
                    id: entry.path.as_str().into(),
                    label: entry.name.as_str().into(),
                })
                .collect(),
        ));
        app.set_series_project(crate::ui::SeriesProjectTemplatesData {
            open: panel.open,
            busy: panel.busy,
            template_index: panel.selected.map_or(-1, |i| i as i32),
            slot_index: panel.slot.map_or(-1, |i| i as i32),
            filled_count: panel.fills.len() as i32,
            name: panel.name.as_str().into(),
            destination_label: panel
                .destination
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
            can_create: panel.ready(),
            status: if let Some(TemplateError::Slot(message) | TemplateError::Create(message)) =
                &panel.error
            {
                message.as_str().into()
            } else if panel.template().is_some_and(|item|
                    matches!(item.name.as_str(), "动效片头" | "动效字幕条" | "动效信息卡"))
            {
                if crate::i18n::current() == "zh-Hans" {
                    "选择一张图片。创建后打开新工程，双击文字可改标题，在属性中改颜色，拖动片段边缘改时长。"
                } else {
                    "Choose a picture. Open the new project to edit text, color and duration on its timeline."
                }.into()
            } else {
                "".into()
            },
            error: panel.error.is_some(),
        });
    }
}

#[test]
fn template_errors_follow_the_slot_or_project_name_that_failed() {
    let mut panel = ProjectTemplates {
        slot: Some(0),
        name: "A".into(),
        error: Some(TemplateError::Slot("wrong media".into())),
        ..Default::default()
    };
    panel.edit_name("B");
    panel.set_slot(Some(0));
    assert!(matches!(panel.error, Some(TemplateError::Slot(_))));
    panel.set_slot(Some(1));
    assert!(panel.error.is_none());

    panel.error = Some(TemplateError::Create("already exists".into()));
    panel.set_slot(Some(0));
    panel.edit_name(" B ");
    assert!(matches!(panel.error, Some(TemplateError::Create(_))));
    panel.edit_name("C");
    assert!(panel.error.is_none());
    assert_eq!(panel.name, "C");
}
