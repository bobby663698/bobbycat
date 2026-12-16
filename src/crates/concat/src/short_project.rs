// SPDX-License-Identifier: AGPL-3.0-or-later

//! Save a short as a new project folder without changing the open session.

use std::fs;
use std::path::{Component, Path};

use concat_host::projects::{self, ProjectInfo};
use concat_project::{DocumentSettings, shorts::Short, to_document};

/// Crop the untouched base. Only copy live corrections whose target survived.
/// Applying the display copy first would bake manual edits into the new base.
pub(crate) fn extract(
    base: &concat_project::Project,
    live: &concat_project::Project,
    selection: concat_project::shorts::Selection<'_>,
) -> Result<Short, concat_project::shorts::ShortError> {
    let mut short = concat_project::shorts::extract(base, &base.active_timeline_id, selection)?;
    short.project.extra.remove("overrides");
    if let Some(rows) = live.extra.get("overrides").and_then(serde_json::Value::as_array) {
        let kept: Vec<_> = rows.iter().filter(|row| {
            row["at"].as_str().is_some_and(|id| short.project.active().clip(id).is_some())
        }).cloned().collect();
        if !kept.is_empty() {
            short.project.extra.insert("overrides".into(), serde_json::Value::Array(kept));
        }
    }
    Ok(short)
}

/// Save a cut in a new folder under an existing parent. Link to the original
/// media and fonts so a normal File > Open can edit it without copying assets.
pub(crate) fn save(
    short: &Short,
    source_root: &Path,
    destination: &Path,
    mut settings: DocumentSettings,
) -> Result<ProjectInfo, String> {
    let source_root = std::path::absolute(source_root).map_err(|error| error.to_string())?;
    let source_directory = source_root
        .canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", source_root.display()))?;
    let destination = std::path::absolute(destination).map_err(|error| error.to_string())?;
    let folder = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("choose a name for the short project folder")?;
    let parent = destination
        .parent()
        .expect("an absolute path with a file name has a parent");
    let parent = parent
        .canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", parent.display()))?;
    if parent.starts_with(&source_directory) {
        return Err("choose a folder outside the source project".into());
    }
    let root = parent.join(folder);
    let path = root.to_str().ok_or("the short project path is not UTF-8")?;

    let project = resolve_assets(short, &source_root)?;
    settings.name = folder.to_owned();
    let document = to_document(&settings, &project);

    // Reserve the exact folder. An existing project, junction, empty folder or
    // concurrent save wins without any changes to its contents.
    fs::create_dir(&root)
        .map_err(|error| format!("could not create {}: {error}", root.display()))?;
    if let Err(error) = projects::save(path, &document) {
        let _ = fs::remove_dir(&root);
        return Err(error);
    }
    projects::open(path)
}

/// Make a short snapshot independent of the worker's working directory.
pub(crate) fn resolve_assets(
    short: &Short,
    source_root: &Path,
) -> Result<concat_project::model::Project, String> {
    let source_root = std::path::absolute(source_root).map_err(|error| error.to_string())?;
    let mut project = short.project.clone();
    for path in project
        .media
        .iter_mut()
        .map(|item| &mut item.path)
        .chain(project.fonts.iter_mut().map(|font| &mut font.path))
    {
        let asset = Path::new(path);
        if path.is_empty() || asset.is_absolute() {
            continue;
        }
        // A drive-relative or root-relative Windows path cannot be based on
        // the source directory unambiguously.
        if matches!(
            asset.components().next(),
            Some(Component::Prefix(_) | Component::RootDir)
        ) {
            return Err(format!(
                "asset path has no unambiguous source folder: {path}"
            ));
        }
        *path = source_root
            .join(asset)
            .to_str()
            .ok_or("the source asset path is not UTF-8")?
            .to_owned();
    }
    Ok(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_host::Session;
    use concat_project::Command;
    use concat_project::model::TextStyle;
    use concat_project::shorts::{Selection, Span};

    #[test]
    fn caption_short_reopens_with_its_editable_correction_and_no_unrelated_locks() {
        let tmp = tempfile::tempdir().unwrap();
        let info = projects::create(tmp.path().to_str().unwrap(), "source", 640, 360, 24, 1,
            [0, 0, 0, 255]).unwrap();
        let mut session = Session::open_info(&info).unwrap();
        for start in [0., 8.] {
            session.apply(Command::AddTextClip {
                track_id: Some("T1".into()), start, above: false,
                style: Some(TextStyle { content: "原稿".into(), ..Default::default() }),
                duration: Some(4.), offset_y: None,
            }).unwrap();
        }
        session.toggle_property_lock("c1", "color").unwrap();
        let mut title = session.project().active().clip("c2").unwrap().clone();
        title.text.as_mut().unwrap().set_content("校对稿".into(), None);
        session.record_manual(&title, false).unwrap();
        let original = session.document();
        let short = extract(session.base_project(), session.project(),
            Selection::Range(Span { start: 9., end: 11. })).unwrap();
        let destination = tmp.path().join("short");
        let copy = save(&short, Path::new(&info.path), &destination, session.settings()).unwrap();
        let mut reopened = Session::open_info(&copy).unwrap();
        let c = reopened.project().active().clip("c2").unwrap();
        assert_eq!((c.start, c.duration), (0., 2.));
        assert_eq!(c.text.as_ref().unwrap().content, "校对稿");
        assert_eq!(reopened.manual_count(), 1);
        assert_eq!(reopened.restore().unwrap(), "c2");
        let c = reopened.project().active().clip("c2").unwrap();
        assert_eq!(c.text.as_ref().unwrap().content, "原稿");
        assert_eq!(session.document(), original);
    }
}
