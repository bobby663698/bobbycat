// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

const KEEP: &str = "clipAttributes.keep";

#[derive(Default)]
pub(crate) struct ClipAttributes {
    request: Option<Request>,
    error: String,
}

struct Request {
    targets: Vec<String>,
    timeline: String,
    revision: u64,
    source: Option<Clip>,
    source_sound: bool,
}

#[derive(Default)]
struct Changes {
    x: Option<f64>,
    y: Option<f64>,
    scale: Option<f64>,
    volume: Option<f64>,
    fade_in: Option<f64>,
    fade_out: Option<f64>,
}

fn number(input: &str, valid: impl FnOnce(f64) -> bool) -> Result<Option<f64>, ()> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let value: f64 = input.replace(',', ".").parse().map_err(|_| ())?;
    if value.is_finite() && valid(value) {
        Ok(Some(value))
    } else {
        Err(())
    }
}

impl Changes {
    fn parse(values: &ClipAttributeValues) -> Result<Self, ()> {
        Ok(Self {
            x: number(values.x.as_str(), |_| true)?.map(|v| v / 100.0),
            y: number(values.y.as_str(), |_| true)?.map(|v| v / 100.0),
            scale: number(values.scale.as_str(), |v| v > 0.0)?.map(|v| v / 100.0),
            volume: number(values.volume.as_str(), |v| v >= 0.0)?.map(|v| v / 100.0),
            fade_in: number(values.fade_in.as_str(), |v| v >= 0.0)?,
            fade_out: number(values.fade_out.as_str(), |v| v >= 0.0)?,
        })
    }

    fn apply(&self, clip: &mut Clip, sound: bool, filter: Option<&str>) {
        if picture(clip.kind) {
            clip.offset_x = self.x.unwrap_or(clip.offset_x);
            clip.offset_y = self.y.unwrap_or(clip.offset_y);
            clip.scale = self.scale.unwrap_or(clip.scale);
            if let Some(filter) = filter {
                clip.video_effects.push(AppliedFilter::new(filter));
            }
        }
        if sound {
            clip.volume = self.volume.unwrap_or(clip.volume);
        }
        if sound || picture(clip.kind) {
            clip.fade_in = self.fade_in.unwrap_or(clip.fade_in);
            clip.fade_out = self.fade_out.unwrap_or(clip.fade_out);
        }
    }
}

fn picture(kind: model::ClipKind) -> bool {
    kind.is_visual() || matches!(kind, model::ClipKind::Text | model::ClipKind::Shape)
}

fn catalogue_options(kind: concat_effects::Kind) -> Vec<&'static concat_effects::Package> {
    let mut options: Vec<_> = Catalogue::builtin().of_kind(kind).collect();
    options.sort_by(|left, right| {
        left.manifest.effect.name.cmp(&right.manifest.effect.name)
            .then_with(|| left.id().cmp(right.id()))
    });
    options
}

fn labels(kind: concat_effects::Kind) -> ModelRc<SharedString> {
    let labels = std::iter::once(SharedString::from(t(KEEP)))
        .chain(
            catalogue_options(kind)
                .into_iter()
                .map(|package| i18n::package_name(package).into()),
        )
        .collect::<Vec<_>>();
    ModelRc::new(VecModel::from(labels))
}

fn choice(kind: concat_effects::Kind, index: i32) -> Option<(&'static str, &'static str)> {
    catalogue_options(kind)
        .get(usize::try_from(index.checked_sub(1)?).ok()?)
        .copied()
        .map(|package| (package.id(), package.manifest.effect.name.as_str()))
}

fn colour_link(link: &AppliedFilter) -> bool {
    link.id == ADJUST_ID
        || Catalogue::builtin()
            .get(&link.id)
            .is_some_and(|package| package.manifest.effect.kind == concat_effects::Kind::Filter)
}

fn paste(clip: &mut Clip, source: &Clip, values: &ClipAttributeValues, sound: bool) {
    let visual = picture(clip.kind) && picture(source.kind);
    if values.position && visual {
        clip.offset_x = source.offset_x;
        clip.offset_y = source.offset_y;
    }
    if values.colour && visual {
        let at = clip.video_effects.iter().position(colour_link);
        clip.video_effects.retain(|entry| !colour_link(entry));
        let at = at.unwrap_or(clip.video_effects.len());
        clip.video_effects.splice(
            at..at,
            source
                .video_effects
                .iter()
                .filter(|entry| colour_link(entry))
                .cloned(),
        );
    }
    if values.sound_effects && sound {
        clip.filters = source.filters.clone();
    }
    if values.keys {
        let compatible = |property: model::KeyProperty| {
            if property == model::KeyProperty::Volume {
                sound
            } else {
                visual
            }
        };
        clip.keys.retain(|key| {
            !compatible(key.property)
                || !source.keys.iter().any(|from| from.property == key.property)
        });
        clip.keys.extend(
            source
                .keys
                .iter()
                .filter(|key| compatible(key.property))
                .cloned(),
        );
    }
}

impl Studio {
    pub(super) fn clip_attribute_data(&self) -> ClipAttributeData {
        let Some(request) = self.clip_attributes.request.as_ref() else {
            return ClipAttributeData::default();
        };
        let clips = || request.targets.iter().filter_map(|id| self.clip(id));
        let visual = clips().any(|clip| picture(clip.kind));
        let sound = clips().any(|clip| self.clip_has_sound(clip));
        ClipAttributeData {
            open: true,
            pasting: request.source.is_some(),
            visual,
            sound,
            transition: clips().any(|clip| self.transition_duration(clip, 1.0).is_some()),
            source_visual: request
                .source
                .as_ref()
                .is_some_and(|clip| picture(clip.kind)),
            source_sound: request.source.as_ref().is_some_and(|clip| {
                matches!(clip.kind, model::ClipKind::Video | model::ClipKind::Audio)
            }),
            count: request.targets.len() as i32,
            targets: clips()
                .map(|clip| {
                    let start = crate::format::frames_timecode(clip.start as f32, self.frame_rate());
                    let name = clip.name.split_whitespace().collect::<Vec<_>>().join(" ");
                    let mut fields = Vec::new();
                    if picture(clip.kind) {
                        fields.push(t("clipAttributes.position"));
                        fields.push(t("clipAttributes.colour"));
                    }
                    if self.clip_has_sound(clip) {
                        fields.push(t("clipAttributes.sound"));
                    }
                    if self.transition_duration(clip, 1.0).is_some() {
                        fields.push(t("clipAttributes.transition"));
                    }
                    format!("{start}  ·  {}  ·  {name}  ·  {}", clip.id, fields.join(" / "))
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
            error: self.clip_attributes.error.as_str().into(),
            filters: labels(concat_effects::Kind::Filter),
            transitions: labels(concat_effects::Kind::Transition),
        }
    }

    pub(crate) fn open_clip_attributes(&mut self, id: &str, pasting: bool) {
        self.flush_commit();
        let targets = if self.selection.iter().any(|selected| selected == id) {
            self.selection.clone()
        } else {
            vec![id.to_owned()]
        };
        if !pasting && targets.len() < 2 {
            return;
        }
        if targets.iter().any(|id| {
            !self
                .clip(id)
                .is_some_and(|clip| !self.locked(&clip.track_id))
        }) {
            self.notify(&t("clipAttributes.locked"), true);
            return;
        }
        let (source, source_sound) = if pasting {
            let [held] = self.clipboard.as_slice() else {
                return;
            };
            let has_sound = match held.clip.kind {
                model::ClipKind::Audio => true,
                model::ClipKind::Video => held.media.as_ref().is_some_and(|media| media.has_audio),
                _ => false,
            };
            (Some(held.clip.clone()), has_sound)
        } else {
            (None, false)
        };
        self.clip_attributes = ClipAttributes {
            request: Some(Request {
                targets,
                timeline: self.project().active().id.clone(),
                revision: self.edit_revision(),
                source,
                source_sound,
            }),
            error: String::new(),
        };
    }

    pub(crate) fn close_clip_attributes(&mut self) {
        self.clip_attributes = ClipAttributes::default();
    }

    pub(crate) fn confirm_clip_attributes(&mut self, values: ClipAttributeValues) {
        self.flush_commit();
        let Some(request) = self.clip_attributes.request.as_ref() else {
            return;
        };
        if self.edit_revision() != request.revision
            || self.project().active().id != request.timeline
        {
            self.close_clip_attributes();
            self.notify(&t("clipAttributes.stale"), true);
            return;
        }
        let changes = match Changes::parse(&values) {
            Ok(changes) => changes,
            Err(()) => {
                self.clip_attributes.error = t("clipAttributes.invalid");
                return;
            }
        };
        let filter = choice(concat_effects::Kind::Filter, values.filter).map(|(id, _)| id);
        let transition = choice(concat_effects::Kind::Transition, values.transition);
        let mut commands = Vec::new();
        let mut changed = 0;
        for id in &request.targets {
            let Some(clip) = self.clip(id) else {
                continue;
            };
            let mut after = clip.clone();
            let sound = self.clip_has_sound(clip);
            if let Some(source) = request.source.as_ref() {
                paste(&mut after, source, &values, sound && request.source_sound);
            } else {
                changes.apply(&mut after, sound, filter);
            }
            let before = commands.len();
            commands.extend(clip_edit_commands(id, clip, &after, false));
            if request.source.is_none()
                && let Some((transition_id, name)) = transition
                && let Some(duration) =
                    self.transition_duration(clip, f64::from(TRANSITION_DURATION))
            {
                commands.push(Command::AddTransitionClip {
                    track_id: None,
                    start: (clip.start - duration / 2.0).max(0.0),
                    duration: Some(duration),
                    transition_id: transition_id.to_owned(),
                    name: name.to_owned(),
                });
            }
            if commands.len() > before {
                changed += 1;
            }
        }
        if commands.is_empty() {
            self.clip_attributes.error = t("clipAttributes.nothing");
            return;
        }
        let revision = self.edit_revision();
        self.apply_manual_batch(commands);
        if self.edit_revision() != revision {
            self.close_clip_attributes();
            self.notify(&tf("clipAttributes.updated", &[&changed]), false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::Editor;
    use concat_project::doc::DocumentSettings;
    use model::{ClipKey, KeyProperty};

    fn add_text(editor: &mut Editor, start: f64) -> String {
        editor
            .apply(Command::AddTextClip {
                track_id: None,
                above: true,
                start,
                style: None,
                duration: Some(1.0),
                offset_y: None,
            })
            .unwrap()
            .created_id
            .unwrap()
    }

    fn key(property: KeyProperty, at: f64, value: f64) -> ClipKey {
        ClipKey {
            property,
            at,
            value,
            ease: Default::default(),
            curve: Default::default(),
        }
    }

    #[test]
    fn batch_edits_only_filled_fields_and_undoes_both_targets_at_once() {
        let mut editor = Editor::new();
        let ids = [add_text(&mut editor, 0.0), add_text(&mut editor, 2.0)];
        let settings = DocumentSettings {
            name: "Test project".into(),
            width: 640,
            height: 360,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        let original = editor.to_document(&settings);
        let changes = Changes::parse(&ClipAttributeValues {
            x: "-12,5".into(),
            scale: "125".into(),
            fade_in: "0.25".into(),
            ..Default::default()
        })
        .unwrap();
        let commands = ids
            .iter()
            .flat_map(|id| {
                let before = editor.project().active().clip(id).unwrap();
                let mut after = before.clone();
                changes.apply(&mut after, false, None);
                assert_eq!(after.offset_y, before.offset_y);
                assert_eq!(after.volume, before.volume);
                assert_eq!(after.fade_out, before.fade_out);
                assert_eq!(after.text, before.text);
                clip_edit_commands(id, before, &after, false)
            })
            .collect();
        editor.apply(Command::Batch { commands }).unwrap();
        for id in ids {
            let clip = editor.project().active().clip(&id).unwrap();
            assert_eq!(
                (clip.offset_x, clip.scale, clip.fade_in),
                (-0.125, 1.25, 0.25)
            );
        }
        assert!(editor.undo());
        assert_eq!(editor.to_document(&settings), original);
    }

    #[test]
    fn selective_paste_keeps_unchecked_attributes_and_uses_relative_key_times() {
        let mut target = Clip {
            kind: model::ClipKind::Video,
            offset_x: 0.3,
            scale: 1.4,
            volume: 0.42,
            video_effects: vec![AppliedFilter::new("test.blur")],
            filters: vec![AppliedFilter::new("test.old-tone")],
            keys: vec![
                key(KeyProperty::OffsetX, 0.8, 0.3),
                key(KeyProperty::Volume, 0.6, 0.4),
            ],
            ..Default::default()
        };
        let source = Clip {
            kind: model::ClipKind::Video,
            offset_x: -0.25,
            scale: 1.2,
            volume: 0.9,
            video_effects: vec![
                AppliedFilter::new(ADJUST_ID),
                AppliedFilter::new("test.grain"),
            ],
            filters: vec![AppliedFilter::new("test.new-tone")],
            keys: vec![key(KeyProperty::OffsetX, 0.1, -0.8)],
            ..Default::default()
        };
        let values = ClipAttributeValues {
            colour: true,
            keys: true,
            ..Default::default()
        };
        paste(&mut target, &source, &values, true);
        assert_eq!(
            (target.offset_x, target.scale, target.volume),
            (0.3, 1.4, 0.42)
        );
        assert!(target.keys.contains(&source.keys[0]));
        assert!(target.keys.contains(&key(KeyProperty::Volume, 0.6, 0.4)));
        assert_eq!(target.keys.len(), 2);

        let before = target.clone();
        paste(
            &mut target,
            &Clip { kind: model::ClipKind::Video, ..Default::default() },
            &ClipAttributeValues { keys: true, sound_effects: true, ..Default::default() },
            false,
        );
        assert_eq!(target.keys, before.keys);
        assert_eq!(target.filters, before.filters);
        assert_eq!(target.filters[0].id, "test.old-tone");
        let links = target
            .video_effects
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(links, ["test.blur", ADJUST_ID]);
    }

    #[test]
    fn invalid_atomic_batch_values_are_rejected_before_commands_are_built() {
        let values = ClipAttributeValues {
            x: "10".into(),
            scale: "0".into(),
            ..Default::default()
        };
        assert!(Changes::parse(&values).is_err());
        assert!(number("NaN", |_| true).is_err());
        assert_eq!(number(" ", |_| false), Ok(None));
    }
}
