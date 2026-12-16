// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! One local library for individual designs and multi-part style kits.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Component, Path};
use std::sync::Mutex;

use concat_effects::{Catalogue, Kind};
use concat_project::Command;
use concat_project::commands::{ClipPatch, DesignClip, NewMedia};
use concat_project::model::{
    AppliedFilter, Background, Clip, ClipKind, CustomFont, MediaItem, Project, TextStyle,
    Transition,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::projects;

const LIBRARY: &str = "designs";
const ADJUST: &str = "concat.adjust";
static SAVING: Mutex<()> = Mutex::new(());

/// A component that can be collected separately or grouped in a style kit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StylePart {
    /// Editable opening clips, laid on their own lanes at the start.
    Intro,
    /// Typography and placement for existing subtitle clips.
    Captions,
    /// Editable title, shape and logo clips laid at the playhead.
    LowerThird,
    /// A reusable transition for the selected cuts.
    Transition,
    /// Colour adjustments and looks for the selected picture clips.
    Color,
    /// Editable closing clips appended after the last clip.
    Outro,
}

impl StylePart {
    fn placement(self) -> bool {
        matches!(self, Self::Intro | Self::LowerThird | Self::Outro)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Intro => "intro",
            Self::Captions => "caption style",
            Self::LowerThird => "lower third",
            Self::Transition => "transition",
            Self::Color => "colour grade",
            Self::Outro => "outro",
        }
    }
}

/// A library entry. The same entry holds a single design or a kit.
#[derive(Clone, Debug)]
pub struct DesignInfo {
    /// Stable library key derived from the name, used to load the design.
    pub id: String,
    /// The user-supplied name as shown in the library.
    pub name: String,
    /// The saved components available to apply.
    pub parts: Vec<StylePart>,
}

/// A read-only preview of what one adoption will change.
#[derive(Clone, Debug)]
pub struct DesignPlan {
    /// An atomic edit to adopt after confirming the preview.
    pub command: Command,
    /// Each requested part and how many clips it would affect.
    pub changes: Vec<DesignChange>,
}

/// How many clips will be added or updated for one checked part.
#[derive(Clone, Copy, Debug)]
pub struct DesignChange {
    /// The selected part.
    pub part: StylePart,
    /// The count of clips this part will add or update.
    pub clips: usize,
}

#[derive(Default, Deserialize, Serialize)]
struct Design {
    name: String,
    parts: BTreeMap<StylePart, Part>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Part {
    Clips {
        clips: Vec<DesignClip>,
        fonts: Vec<CustomFont>,
    },
    Caption {
        style: TextStyle,
        offset_x: f64,
        offset_y: f64,
        font: Option<CustomFont>,
    },
    Transition {
        transition: Transition,
        clip: Option<Clip>,
    },
    Color {
        effects: Vec<AppliedFilter>,
    },
}

/// Lists the reusable designs in name order.
pub fn list(config: &Path) -> Vec<DesignInfo> {
    let Ok(entries) = fs::read_dir(config.join(LIBRARY)) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok()?;
            valid_id(&id).then_some(())?;
            let design = read(&entry.path()).ok()??;
            Some(info(id, design))
        })
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

/// Saves or updates the supplied parts of a named design. Each source list
/// contains the IDs of the currently selected clips on the open timeline.
/// Parts not supplied retain their previously saved contents.
pub fn save(
    config: &Path,
    project_path: &str,
    project: &Project,
    name: &str,
    sources: &[(StylePart, Vec<String>)],
) -> Result<DesignInfo, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) || sources.is_empty() {
        return Err("Name the design and choose at least one part to save.".to_owned());
    }
    let id = format!("{:x}", Sha256::digest(name.to_lowercase().as_bytes()));
    let root = config.join(LIBRARY).join(&id);
    let _saving = SAVING.lock().unwrap_or_else(|error| error.into_inner());
    let mut design = read(&root)?.unwrap_or_default();
    let project_path = Path::new(project_path);
    let assets = root.join(super::ASSETS);
    for (part, ids) in sources {
        let source = selected(project, ids);
        if source.is_empty() {
            return Err(format!("Select the clips for the {}.", part.label()));
        }
        let captured = capture(*part, &source, project, project_path, &assets)?;
        design.parts.insert(*part, captured);
    }
    design.name = name.to_owned();
    let document = serde_json::to_value(&design).map_err(|error| error.to_string())?;
    projects::save(&root.to_string_lossy(), &document)?;
    Ok(info(id, design))
}

/// Plans adopting only the checked parts into the current timeline. This
/// reads the kit and its assets without writing to either project.
pub fn plan(
    config: &Path,
    project: &Project,
    id: &str,
    parts: &[StylePart],
    playhead: f64,
    selected_clip_ids: &[String],
) -> Result<DesignPlan, String> {
    build_plan(
        config,
        project,
        id,
        parts,
        playhead,
        selected_clip_ids,
        false,
    )
}

/// As for individual designs, but retain per-caption exceptions, animated
/// positions, existing transitions and hand-graded effects. A checked part
/// without an eligible target remains visible in the preview with a zero count.
pub fn plan_kit(
    config: &Path,
    project: &Project,
    id: &str,
    parts: &[StylePart],
    playhead: f64,
    selected_clip_ids: &[String],
) -> Result<DesignPlan, String> {
    build_plan(
        config,
        project,
        id,
        parts,
        playhead,
        selected_clip_ids,
        true,
    )
}

fn build_plan(
    config: &Path,
    project: &Project,
    id: &str,
    parts: &[StylePart],
    playhead: f64,
    selected_clip_ids: &[String],
    kit: bool,
) -> Result<DesignPlan, String> {
    if !valid_id(id) {
        return Err("The saved design no longer exists.".to_owned());
    }
    if parts.is_empty() {
        return Err("Choose at least one part of the design to apply.".to_owned());
    }
    if !playhead.is_finite() {
        return Err("Move the playhead to a valid time.".to_owned());
    }
    let root = config.join(LIBRARY).join(id);
    let design = read(&root)?.ok_or("The saved design no longer exists.")?;
    let selected = selected(project, selected_clip_ids);
    let mut commands = Vec::new();
    let mut changes = Vec::new();
    let mut timeline_end = project.active().duration();
    let mut fonts: BTreeMap<String, String> = BTreeMap::new();
    let parts: BTreeSet<_> = parts.iter().copied().collect();
    for part in parts {
        let contents = design
            .parts
            .get(&part)
            .ok_or_else(|| format!("The kit contains no {}.", part.label()))?;
        let clips = match contents {
            Part::Clips {
                clips,
                fonts: custom,
            } => {
                for font in custom {
                    add_font(&mut fonts, project, &root, font)?;
                }
                let mut clips = clips.clone();
                for entry in &mut clips {
                    for item in [&mut entry.media, &mut entry.background]
                        .into_iter()
                        .flatten()
                    {
                        item.path = bundled_path(&root, &item.path)?;
                    }
                }
                let count = clips.len();
                let start = match part {
                    StylePart::Intro => 0.0,
                    StylePart::Outro => timeline_end,
                    _ => playhead.max(0.0),
                };
                for entry in &clips {
                    timeline_end = timeline_end.max(start + entry.clip.start + entry.clip.duration);
                }
                commands.push(Command::InsertDesignClips { clips, start });
                count
            }
            Part::Caption {
                style,
                offset_x,
                offset_y,
                font,
            } => {
                use concat_project::commands::CAPTION_STYLE_OVERRIDE_KEY;
                use concat_project::model::KeyProperty;

                let mut updated = 0;
                for clip in &selected {
                    if clip.kind != ClipKind::Text
                        || kit
                            && clip
                                .extra
                                .get(CAPTION_STYLE_OVERRIDE_KEY)
                                .and_then(serde_json::Value::as_bool)
                                == Some(true)
                    {
                        continue;
                    }
                    let Some(original) = &clip.text else { continue };
                    let mut look = style.clone();
                    look.content.clone_from(&original.content);
                    look.runs.clone_from(&original.runs);
                    look.highlight.clone_from(&original.highlight);
                    let x = (!kit
                        || (!clip.is_keyed(KeyProperty::OffsetX) && clip.offset_x != *offset_x))
                        .then_some(*offset_x);
                    let y = (!kit
                        || (!clip.is_keyed(KeyProperty::OffsetY) && clip.offset_y != *offset_y))
                        .then_some(*offset_y);
                    if kit && look == *original && x.is_none() && y.is_none() {
                        continue;
                    }
                    if !kit || look != *original {
                        commands.push(Command::UpdateClip {
                            clip_id: clip.id.clone(),
                            patch: ClipPatch {
                                text: Some(Some(look)),
                                caption_style_override: (!kit).then_some(true),
                                ..ClipPatch::default()
                            },
                        });
                    }
                    if x.is_some() || y.is_some() {
                        commands.push(Command::SetClipTransform {
                            clip_id: clip.id.clone(),
                            scale: None,
                            offset_x: x,
                            offset_y: y,
                            rotation: None,
                            stretch_x: None,
                            stretch_y: None,
                        });
                    }
                    updated += 1;
                }
                if updated == 0 && !kit {
                    return Err("Select the subtitle clips to style.".to_owned());
                }
                if updated > 0
                    && let Some(font) = font
                {
                    add_font(&mut fonts, project, &root, font)?;
                }
                updated
            }
            Part::Transition { transition, clip } => {
                let cuts: Vec<_> = selected
                    .iter()
                    .copied()
                    .filter(|target| target.kind.is_visual() && has_cut_before(project, target))
                    .filter(|target| {
                        !kit || (target.transition_in.is_none()
                            && !project.active().clips.iter().any(|other| {
                                other.kind == ClipKind::Transition
                                    && other.start <= target.start
                                    && target.start < other.start + other.duration
                            }))
                    })
                    .collect();
                if cuts.is_empty() && !kit {
                    return Err(
                        "Select an incoming picture clip at a cut to apply the transition."
                            .to_owned(),
                    );
                }
                if let Some(clip) = clip {
                    for target in &cuts {
                        let mut clip = clip.clone();
                        clip.start = 0.0;
                        let start = (target.start - clip.duration / 2.0).max(0.0);
                        commands.push(Command::InsertDesignClips {
                            clips: vec![DesignClip {
                                role: None,
                                clip,
                                layer: 0,
                                media: None,
                                background: None,
                            }],
                            start,
                        });
                    }
                } else {
                    for target in &cuts {
                        commands.push(Command::UpdateClip {
                            clip_id: target.id.clone(),
                            patch: ClipPatch {
                                transition_in: Some(Some(transition.clone())),
                                ..ClipPatch::default()
                            },
                        });
                    }
                }
                cuts.len()
            }
            Part::Color { effects } => {
                let targets: Vec<_> = selected
                    .iter()
                    .copied()
                    .filter(|clip| clip.kind.is_visual() || clip.kind == ClipKind::Layer)
                    .collect();
                if targets.is_empty() && !kit {
                    return Err(
                        "Select the picture clips or adjustment layers to grade.".to_owned()
                    );
                }
                let mut updated = 0;
                for target in &targets {
                    let mut chain = target.video_effects.clone();
                    let mut pending = effects.clone();
                    for entry in &mut chain {
                        if let Some(index) = pending.iter().position(|effect| effect.id == entry.id)
                        {
                            let effect = pending.remove(index);
                            if !kit {
                                *entry = effect;
                            }
                        }
                    }
                    if kit && pending.is_empty() {
                        continue;
                    }
                    chain.extend(pending);
                    updated += 1;
                    commands.push(Command::UpdateClip {
                        clip_id: target.id.clone(),
                        patch: ClipPatch {
                            video_effects: Some(chain),
                            ..ClipPatch::default()
                        },
                    });
                }
                updated
            }
        };
        changes.push(DesignChange { part, clips });
    }
    let mut commands_with_fonts = fonts
        .into_iter()
        .map(|(family, path)| Command::AddFont { family, path })
        .collect::<Vec<_>>();
    commands_with_fonts.extend(commands);
    let command = Command::Batch {
        commands: commands_with_fonts,
    };
    Ok(DesignPlan { command, changes })
}

fn capture(
    part: StylePart,
    selected: &[&Clip],
    project: &Project,
    project_path: &Path,
    assets: &Path,
) -> Result<Part, String> {
    if part.placement() {
        let allowed = |clip: &Clip| {
            matches!(
                clip.kind,
                ClipKind::Text | ClipKind::Image | ClipKind::Shape
            ) || part != StylePart::LowerThird
                && matches!(clip.kind, ClipKind::Video | ClipKind::Audio)
        };
        if !selected.iter().all(|clip| allowed(clip)) {
            return Err(format!(
                "The selection contains a clip that cannot be saved as a {}.",
                part.label()
            ));
        }
        let timeline = project.active();
        let first = selected
            .iter()
            .map(|clip| clip.start)
            .fold(f64::INFINITY, f64::min);
        let mut clips = Vec::new();
        let mut fonts = BTreeMap::new();
        for original in selected {
            let layer = timeline
                .tracks
                .iter()
                .position(|track| track.id == original.track_id)
                .ok_or("A selected clip's track no longer exists.")?;
            let mut clip = portable_clip(original);
            clip.start -= first;
            let media = if clip.media_id.is_empty() {
                None
            } else {
                Some(bundle_media(project, project_path, assets, &clip.media_id)?)
            };
            let background = match &clip.background {
                Some(Background::Image { media_id }) => {
                    Some(bundle_media(project, project_path, assets, media_id)?)
                }
                _ => None,
            };
            if let Some(style) = &clip.text
                && !fonts.contains_key(&style.font_family)
                && let Some(font) = bundle_font(project, project_path, assets, &style.font_family)?
            {
                fonts.insert(style.font_family.clone(), font);
            }
            clips.push(DesignClip {
                role: None,
                clip,
                layer,
                media,
                background,
            });
        }
        return Ok(Part::Clips {
            clips,
            fonts: fonts.into_values().collect(),
        });
    }
    let [clip] = selected else {
        return Err(format!("Select one source clip for the {}.", part.label()));
    };
    match part {
        StylePart::Captions => {
            let mut style = clip
                .text
                .clone()
                .ok_or("Select a subtitle with the style to save.")?;
            let font = bundle_font(project, project_path, assets, &style.font_family)?;
            style.content.clear();
            style.runs.clear();
            style.highlight = None;
            Ok(Part::Caption {
                style,
                offset_x: clip.offset_x,
                offset_y: clip.offset_y,
                font,
            })
        }
        StylePart::Transition => {
            if clip.kind == ClipKind::Transition {
                let link = clip
                    .video_effects
                    .first()
                    .ok_or("Select a configured transition.")?;
                let transition = Transition {
                    id: link.id.clone(),
                    duration: clip.duration,
                    params: link.params.clone(),
                };
                Ok(Part::Transition {
                    transition,
                    clip: Some(portable_clip(clip)),
                })
            } else {
                let transition = clip
                    .transition_in
                    .clone()
                    .ok_or("Select a configured transition.")?;
                Ok(Part::Transition {
                    transition,
                    clip: None,
                })
            }
        }
        StylePart::Color => {
            let catalogue = Catalogue::builtin();
            let effects: Vec<_> = clip
                .video_effects
                .iter()
                .filter(|effect| {
                    effect.id == ADJUST
                        || catalogue
                            .get(&effect.id)
                            .is_some_and(|package| package.kind() == Kind::Filter)
                })
                .cloned()
                .collect();
            if effects.is_empty() {
                return Err("Select a clip or adjustment layer with a colour grade.".to_owned());
            }
            Ok(Part::Color { effects })
        }
        _ => unreachable!("placement parts were captured above"),
    }
}

fn selected<'a>(project: &'a Project, ids: &[String]) -> Vec<&'a Clip> {
    let ids: BTreeSet<_> = ids.iter().map(String::as_str).collect();
    project
        .active()
        .clips
        .iter()
        .map(|clip| clip.as_ref())
        .filter(|clip| ids.contains(clip.id.as_str()))
        .collect()
}

fn has_cut_before(project: &Project, clip: &Clip) -> bool {
    let timeline = project.active();
    let frame_seconds = timeline.video.rate_den as f64 / timeline.video.rate_num.max(1) as f64;
    timeline.clips.iter().any(|before| {
        before.id != clip.id
            && before.track_id == clip.track_id
            && before.kind.is_visual()
            && before.start < clip.start
            && (before.start + before.duration - clip.start).abs() <= frame_seconds * 0.5
    })
}

fn portable_clip(source: &Clip) -> Clip {
    let mut clip = source.clone();
    clip.id.clear();
    clip.track_id.clear();
    clip.detached_from = None;
    clip.enhanced = None;
    // Extension fields can refer to a caption/track or live media in the
    // source project. Those associations do not travel as a design.
    clip.extra.clear();
    clip
}

fn bundle_media(
    project: &Project,
    project_path: &Path,
    assets: &Path,
    id: &str,
) -> Result<NewMedia, String> {
    let item: &MediaItem = project
        .media
        .iter()
        .find(|item| item.id == id && !item.placeholder)
        .ok_or("Fill or remove the missing media before saving the design.")?;
    Ok(NewMedia {
        path: bundle(project_path, assets, &item.path)?,
        name: item.name.clone(),
        duration: item.duration,
        kind: item.kind,
        width: item.width,
        height: item.height,
        frame_rate: item.frame_rate,
        frame_rate_fraction: item.frame_rate_fraction.clone(),
        video_codec: item.video_codec.clone(),
        audio_codec: item.audio_codec.clone(),
        has_audio: item.has_audio,
        audio_tracks: item.audio_tracks.clone(),
        origin: item.origin,
        color_space: item.color_space,
    })
}

fn bundle_font(
    project: &Project,
    project_path: &Path,
    assets: &Path,
    family: &str,
) -> Result<Option<CustomFont>, String> {
    project
        .fonts
        .iter()
        .find(|font| font.family == family)
        .map(|font| {
            Ok(CustomFont {
                family: font.family.clone(),
                path: bundle(project_path, assets, &font.path)?,
            })
        })
        .transpose()
}

fn bundle(project_path: &Path, assets: &Path, source: &str) -> Result<String, String> {
    let source = project_path.join(source);
    let mut file = File::open(&source)
        .map_err(|error| format!("Cannot read design asset {}: {error}", source.display()))?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)
        .map_err(|error| format!("Cannot read design asset {}: {error}", source.display()))?;
    let hash = format!("{:x}", hash.finalize());
    fs::create_dir_all(assets).map_err(|error| error.to_string())?;
    let extension = source
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| value.len() <= 12 && value.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .unwrap_or("asset")
        .to_ascii_lowercase();
    let name = format!("{hash}.{extension}");
    let destination = assets.join(&name);
    if !destination.is_file() {
        let staged = assets.join(format!(".{hash}-{}.copying", std::process::id()));
        let result = fs::copy(&source, &staged).and_then(|_| fs::rename(&staged, &destination));
        if let Err(error) = result {
            let _ = fs::remove_file(&staged);
            if !destination.is_file() {
                return Err(format!("Cannot bundle {}: {error}", source.display()));
            }
        }
    }
    Ok(format!("{}/{name}", super::ASSETS))
}

fn bundled_path(root: &Path, relative: &str) -> Result<String, String> {
    let relative = Path::new(relative);
    let mut components = relative.components();
    if !matches!(components.next(), Some(Component::Normal(dir)) if dir == super::ASSETS)
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
    {
        return Err("The design has an invalid bundled asset path.".to_owned());
    }
    let path = root.join(relative);
    if !path.is_file() {
        return Err(format!("The design is missing {}.", path.display()));
    }
    Ok(path.to_string_lossy().into_owned())
}

fn add_font(
    fonts: &mut BTreeMap<String, String>,
    project: &Project,
    root: &Path,
    font: &CustomFont,
) -> Result<(), String> {
    let path = bundled_path(root, &font.path)?;
    if !project
        .fonts
        .iter()
        .any(|existing| existing.family == font.family)
    {
        fonts.entry(font.family.clone()).or_insert(path);
    }
    Ok(())
}

fn read(root: &Path) -> Result<Option<Design>, String> {
    let bytes = match fs::read(projects::manifest_path(root)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| error.to_string())
}

fn info(id: String, design: Design) -> DesignInfo {
    DesignInfo {
        id,
        name: design.name,
        parts: design.parts.into_keys().collect(),
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::{Editor, model::MediaKind};

    fn text(editor: &mut Editor, words: &str, color: &str) -> String {
        editor
            .apply(Command::AddTextClip {
                track_id: None,
                above: true,
                start: 1.0,
                duration: Some(2.0),
                offset_y: Some(0.3),
                style: Some(TextStyle {
                    content: words.to_owned(),
                    color: color.to_owned(),
                    ..TextStyle::default()
                }),
            })
            .unwrap()
            .created_id
            .unwrap()
    }

    #[test]
    fn named_parts_reopen_and_apply_only_the_requested_part() {
        let dirs = tempfile::tempdir().unwrap();
        let mut source = Editor::new();
        let title = text(&mut source, "Source words", "#ff0000");
        let saved = save(
            dirs.path(),
            "",
            source.project(),
            "Interview",
            &[(StylePart::Intro, vec![title.clone()])],
        )
        .unwrap();
        save(
            dirs.path(),
            "",
            source.project(),
            "Interview",
            &[(StylePart::Captions, vec![title])],
        )
        .unwrap();
        let reopened = list(dirs.path());
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened[0].id, saved.id);
        assert_eq!(reopened[0].parts, [StylePart::Intro, StylePart::Captions]);

        let mut destination = Editor::new();
        let caption = text(&mut destination, "My own words", "#ffffff");
        let untouched = text(&mut destination, "Separate title", "#ffffff");
        let before = destination.project().clone();
        let preview = plan(
            dirs.path(),
            destination.project(),
            &saved.id,
            &[StylePart::Captions],
            0.0,
            std::slice::from_ref(&caption),
        )
        .unwrap();
        assert_eq!(destination.project(), &before);
        assert_eq!(preview.changes.len(), 1);
        assert_eq!(preview.changes[0].clips, 1);
        destination.apply(preview.command).unwrap();
        let timeline = destination.project().active();
        let styled = timeline.clip(&caption).unwrap().text.as_ref().unwrap();
        assert_eq!(styled.content, "My own words");
        assert_eq!(styled.color, "#ff0000");
        assert_eq!(timeline.clip(&untouched), before.active().clip(&untouched));
        assert_eq!(timeline.clips.len(), before.active().clips.len());
        assert!(destination.undo());
        assert_eq!(destination.project(), &before);
    }

    #[test]
    fn kit_preview_checks_only_requested_parts_and_undoes_every_change_together() {
        use concat_project::commands::CAPTION_STYLE_OVERRIDE_KEY;
        use concat_project::model::{KeyEase, KeyProperty};
        use std::sync::Arc;

        let dirs = tempfile::tempdir().unwrap();
        let mut template = Editor::new();
        let title = text(&mut template, "Template", "#FFCC00");
        let mut source = template.project().clone();
        let mut picture = Clip::blank("shot", "T1", ClipKind::Video, "Shot", 0.0, 2.0);
        let video = MediaItem {
            id: "m1".into(),
            path: dirs.path().join("shot.mp4").to_string_lossy().into_owned(),
            name: "shot.mp4".into(),
            kind: MediaKind::Video,
            duration: Some(6.0),
            ..MediaItem::default()
        };
        picture.media_id.clone_from(&video.id);
        source.media.push(video.clone());
        picture.transition_in = Some(Transition {
            id: "cross-fade".into(),
            duration: 0.3,
            params: Default::default(),
        });
        picture.video_effects.push(AppliedFilter::new(ADJUST));
        source.active_mut().clips.push(Arc::new(picture.clone()));
        use StylePart::{Captions, Color, Intro, LowerThird, Outro, Transition as Cut};
        let saved = save(
            dirs.path(),
            "",
            &source,
            "Kit",
            &[
                (Intro, vec![title.clone()]),
                (Captions, vec![title.clone()]),
                (LowerThird, vec![title.clone()]),
                (Cut, vec![picture.id.clone()]),
                (Color, vec![picture.id.clone()]),
                (Outro, vec![title]),
            ],
        )
        .unwrap();
        assert_eq!(saved.parts.len(), 6);

        let mut editor = Editor::new();
        let words = text(&mut editor, "My own words", "#FFFFFF");
        let protected = text(&mut editor, "Protected", "#BB3322");
        let mut project = editor.project().clone();
        project.media.push(video);
        let timeline = project.active_mut();
        timeline
            .clip_mut(&protected)
            .unwrap()
            .extra
            .insert(CAPTION_STYLE_OVERRIDE_KEY.into(), true.into());
        let caption = timeline.clip_mut(&words).unwrap();
        caption.offset_y = 0.18;
        caption.set_key(KeyProperty::OffsetY, 0.0, 0.18, KeyEase::LINEAR);
        let mut unselected = Clip::blank("c10", "T1", ClipKind::Video, "A", 0.0, 2.0);
        let mut target = Clip::blank("c11", "T1", ClipKind::Video, "B", 2.0, 2.0);
        unselected.media_id.clone_from(&picture.media_id);
        target.media_id.clone_from(&picture.media_id);
        picture.start = 4.0;
        picture.transition_in.as_mut().unwrap().duration = 0.7;
        picture.video_effects[0]
            .params
            .insert("contrast".into(), 0.75);
        timeline
            .clips
            .extend([unselected, target, picture].map(Arc::new));
        let settings = concat_project::DocumentSettings {
            name: "Trial".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        let doc = concat_project::to_document(&settings, &project);
        let mut live = Editor::from_document(&doc).unwrap();
        let before = live.project().clone();
        assert!(before.unread_summary().is_empty());
        for id in ["c10", "c11", "shot"] {
            assert_eq!(before.active().clip(id).unwrap().media_id, "m1");
        }
        let trial = plan_kit(
            dirs.path(),
            &before,
            &saved.id,
            &[Captions, Cut, Color, Outro],
            0.0,
            &[
                words.clone(),
                protected.clone(),
                "c11".into(),
                "shot".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            trial
                .changes
                .iter()
                .map(|c| (c.part, c.clips))
                .collect::<Vec<_>>(),
            [(Captions, 1), (Cut, 1), (Color, 1), (Outro, 1)]
        );
        let mut preview = Editor::from_document(&doc).unwrap();
        preview.apply(trial.command.clone()).unwrap();
        assert_eq!(live.project(), &before);
        assert!(!live.can_undo());
        live.apply(trial.command).unwrap();
        assert_eq!(live.project(), preview.project());
        let after = live.project().active();
        for id in [protected.as_str(), "c10", "shot"] {
            assert_eq!(after.clip(id), before.active().clip(id));
        }
        let caption = after.clip(&words).unwrap();
        assert_eq!(caption.text.as_ref().unwrap().content, "My own words");
        assert_eq!(caption.text.as_ref().unwrap().color, "#FFCC00");
        assert_eq!(caption.offset_y, 0.18);
        assert_eq!(caption.keys, before.active().clip(&words).unwrap().keys);
        let cut = after.clip("c11").unwrap();
        assert_eq!(cut.transition_in.as_ref().unwrap().duration, 0.3);
        assert_eq!(cut.video_effects[0].id, ADJUST);
        assert_eq!(after.clips.len(), before.active().clips.len() + 1);
        assert_eq!(
            after.clips.last().unwrap().start,
            before.active().duration()
        );
        assert!(live.undo());
        assert_eq!(live.project(), &before);
        assert!(!live.can_undo());
    }

    #[test]
    fn an_intro_still_has_its_logo_after_the_source_is_removed() {
        let dirs = tempfile::tempdir().unwrap();
        let source_path = dirs.path().join("logo.png");
        fs::write(&source_path, b"local image fixture").unwrap();
        let mut source = Editor::new();
        let media_id = source
            .apply(Command::AddMedia {
                item: NewMedia {
                    path: source_path.to_string_lossy().into_owned(),
                    name: "Logo".to_owned(),
                    duration: None,
                    kind: MediaKind::Image,
                    width: Some(100),
                    height: Some(100),
                    frame_rate: None,
                    frame_rate_fraction: None,
                    video_codec: None,
                    audio_codec: None,
                    has_audio: false,
                    audio_tracks: Vec::new(),
                    origin: None,
                    color_space: Default::default(),
                },
            })
            .unwrap()
            .created_id
            .unwrap();
        let logo = source
            .apply(Command::AddClip {
                media_id,
                track_id: "T1".to_owned(),
                start: 5.0,
                ripple: false,
            })
            .unwrap()
            .created_id
            .unwrap();
        let saved = save(
            dirs.path(),
            "",
            source.project(),
            "Logo",
            &[(StylePart::Intro, vec![logo])],
        )
        .unwrap();
        fs::remove_file(source_path).unwrap();
        let mut destination = Editor::new();
        let preview = plan(
            dirs.path(),
            destination.project(),
            &saved.id,
            &[StylePart::Intro],
            0.0,
            &[],
        )
        .unwrap();
        let placed = destination
            .apply(preview.command)
            .unwrap()
            .created_id
            .unwrap();
        assert_eq!(
            destination.project().active().clip(&placed).unwrap().start,
            0.0
        );
        let copied = &destination.project().media[0].path;
        assert_eq!(fs::read(copied).unwrap(), b"local image fixture");
        fs::remove_file(copied).unwrap();
        let error = plan(
            dirs.path(),
            destination.project(),
            &saved.id,
            &[StylePart::Intro],
            0.0,
            &[],
        )
        .unwrap_err();
        assert!(error.contains("missing"), "{error}");
    }
}
