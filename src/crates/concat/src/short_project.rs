// SPDX-License-Identifier: AGPL-3.0-or-later

//! Save a short as a new project folder without changing the open session.

use std::fs;
use std::path::{Component, Path};

use concat_host::projects::{self, ProjectInfo};
use concat_project::{DocumentSettings, shorts::Short, to_document};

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
