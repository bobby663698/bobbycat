// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

use concat_core::{frame::Frame, time::Rational, timeline::Timeline};
use concat_project::model::AppliedFilter;
use concat_render::PlannedLayer;
use std::sync::Arc;

pub(crate) fn apply(
    frame: Arc<Frame>,
    chain: Option<&Vec<AppliedFilter>>,
    timeline: &Timeline,
    layer: &PlannedLayer,
    time: Rational,
    preview: bool,
) -> Result<Arc<Frame>, String> {
    let filters = chain.into_iter().flatten().filter_map(|effect| {
        let id = effect.id.strip_prefix("frei0r.")?;
        effect.enabled.then_some((id, effect))
    });
    let mut frame = frame;
    for (id, effect) in filters {
        let at = timeline
            .clip(layer.clip)
            .map_or(0.0, |clip| clip.fraction_at(time));
        let seconds = (time - layer.clip_start).as_f64().max(0.0);
        apply_at(id, effect, at, seconds, Arc::make_mut(&mut frame), preview)?;
    }
    Ok(frame)
}

pub(crate) fn apply_at(
    id: &str,
    effect: &AppliedFilter,
    at: f64,
    seconds: f64,
    frame: &mut Frame,
    preview: bool,
) -> Result<(), String> {
    let applied = apply_filter(id, effect, at, seconds, frame)
        .map_err(|error| format!("Frei0r {id}: {error}"))?;
    if !applied && !preview {
        return Err(unavailable(id));
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn apply_filter(
    id: &str,
    effect: &AppliedFilter,
    at: f64,
    seconds: f64,
    frame: &mut Frame,
) -> Result<bool, String> {
    use concat_plugin::frei0r::FilterSettings;
    with_filter(id, |filter| {
        let values = effect
            .params_at(at)
            .into_iter()
            .map(|(key, value)| {
                key.parse::<usize>()
                    .map(|index| (index, value))
                    .map_err(|_| format!("parameter {key} must be an ABI index"))
            })
            .collect::<Result<_, _>>()?;
        let settings = FilterSettings {
            plugin_id: id.to_owned(),
            values,
        };
        filter.apply(
            &settings,
            seconds,
            frame.width(),
            frame.height(),
            frame.pixels_mut(),
        )
    })
    .map(|result| result.is_some())
}

#[cfg(not(any(unix, windows)))]
fn apply_filter(_: &str, _: &AppliedFilter, _: f64, _: f64, _: &mut Frame) -> Result<bool, String> {
    Ok(false)
}

fn unavailable(id: &str) -> String {
    format!(
        "Frei0r {id} is unavailable. Restore the plugin or bypass it on the clip before exporting."
    )
}

pub(crate) fn check_export(request: &super::ExportRequest) -> Result<(), String> {
    let ids: std::collections::BTreeSet<_> = request
        .clips
        .iter()
        .filter(|clip| {
            !clip.hidden
                && matches!(
                    clip.kind,
                    super::ClipKind::Video | super::ClipKind::Image | super::ClipKind::Layer
                )
        })
        .flat_map(|clip| &clip.effects)
        .filter(|effect| effect.enabled)
        .filter_map(|effect| effect.id.strip_prefix("frei0r."))
        .collect();
    for id in ids {
        #[cfg(any(unix, windows))]
        native_frei0r_info(id).map_err(|error| format!("{} ({error})", unavailable(id)))?;
        #[cfg(not(any(unix, windows)))]
        return Err(unavailable(id));
    }
    Ok(())
}

/// Looks up a native filter by its installed filename stem and returns its metadata.
/// The installation directory is BOBBYCAT_FREI0R_DIR or the executable's frei0r subdirectory.
#[cfg(any(unix, windows))]
pub fn native_frei0r_info(
    id: &str,
) -> Result<(String, Vec<concat_plugin::frei0r::Parameter>), String> {
    with_filter(id, |filter| {
        Ok((filter.name().to_owned(), filter.parameters().to_vec()))
    })?
    .ok_or_else(|| format!("{id} is not installed"))
}

#[cfg(any(unix, windows))]
fn with_filter<T>(
    id: &str,
    action: impl FnOnce(&mut concat_plugin::frei0r::Filter) -> Result<T, String>,
) -> Result<Option<T>, String> {
    use concat_plugin::frei0r::Filter;
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{Mutex, OnceLock},
    };

    static FILTERS: OnceLock<Mutex<HashMap<PathBuf, Filter>>> = OnceLock::new();
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err("invalid installed filter ID".into());
    }
    let root = match std::env::var_os("BOBBYCAT_FREI0R_DIR") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("frei0r"),
    };
    let canonical = |path: PathBuf| match path.canonicalize() {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    };
    let Some(root) = canonical(root)? else {
        return Ok(None);
    };
    let name = format!("{id}.{}", std::env::consts::DLL_EXTENSION);
    let Some(path) = canonical(root.join(name))? else {
        return Ok(None);
    };
    if !path.starts_with(&root) {
        return Err("installed filter resolves outside its directory".into());
    }
    let mut filters = FILTERS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "installed filter registry is unavailable")?;
    let filter = match filters.entry(path) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            // Only libraries from the operator-configured trusted directory
            // may load. The project supplies a filename stem, never a path.
            let filter = unsafe { Filter::open(entry.key()) }?;
            entry.insert(filter)
        }
    };
    action(filter).map(Some)
}
