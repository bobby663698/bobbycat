// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

use std::path::PathBuf;

use concat_host::project_storage::{self, CacheUsage};

use crate::i18n::{t, tf};
use crate::ui::{App, StorageData};

use super::Studio;

#[derive(Default)]
pub(crate) struct StoragePane {
    open: bool,
    busy: bool,
    usage: Option<CacheUsage>,
    project_bytes: Option<u64>,
    export_space: Option<(u64, u64)>,
    status: String,
    failed: bool,
}

impl Studio {
    pub fn show_storage(&mut self) {
        self.storage.open = true;
        self.refresh_storage();
    }

    pub fn dismiss_storage(&mut self) {
        self.storage.open = false;
    }

    pub fn refresh_storage(&mut self) {
        self.measure_storage(false);
    }

    pub fn clear_storage_cache(&mut self) {
        self.measure_storage(true);
    }

    fn measure_storage(&mut self, clear: bool) {
        if self.storage.busy {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let root = PathBuf::from(session.path());
        let project = session.project();
        let active_proxies = project.media.iter().filter_map(|item| {
            let status = self.proxied.get(&item.id);
            if self.prefs.proxies_enabled()
                && matches!(
                    status,
                    Some(concat_host::proxy::Status::Ready | concat_host::proxy::Status::Pending)
                )
            {
                concat_host::proxy::path_for(
                    &root,
                    &item.path,
                    item.color_range.map(concat_export::engine_range),
                    item.color_space.is_hdr(),
                )
                .map(|path| path.to_string_lossy().into_owned())
            } else {
                None
            }
        });
        let references: Vec<_> = project
            .media
            .iter()
            .map(|item| item.path.clone())
            .chain(project.fonts.iter().map(|item| item.path.clone()))
            .chain(active_proxies)
            .collect();
        let export = PathBuf::from(&self.export.folder);
        let inactive_proxy_dir = (clear && !self.prefs.proxies_enabled())
            .then(|| project_storage::proxy_dir(&root));
        self.storage.busy = true;
        if clear {
            self.pause();
        }
        crate::host::spawn_long_in_project(
            move || {
                let cleared = if clear {
                    Some(project_storage::clear_rebuildable(&root, &references)?)
                } else {
                    None
                };
                let usage = project_storage::inspect(&root, &references)?;
                Ok::<_, String>((
                    usage,
                    cleared,
                    project_storage::project_bytes(&root),
                    project_storage::export_volume_space(&export),
                ))
            },
            move |studio, _, _, result| {
                studio.storage.busy = false;
                // Cleanup can delete a disabled proxy even if the following
                // inspection fails. Re-enabling it must not reuse a stale ID.
                if let Some(dir) = inactive_proxy_dir
                    && let Some(session) = &studio.session
                    && project_storage::proxy_dir(std::path::Path::new(session.path())) == dir
                {
                    concat_host::scheduler().pool().forget_proxy_directory(&dir);
                    studio.proxied.clear();
                }
                match result {
                    Ok((usage, cleared, project_bytes, export_space)) => {
                        studio.storage.project_bytes = project_bytes;
                        studio.storage.export_space = export_space;
                        studio.storage.usage = Some(usage);
                        studio.storage.failed = false;
                        studio.storage.status.clear();
                        if let Some((removed, skipped)) = cleared {
                            studio.storage.failed = skipped > 0;
                            studio.storage.status =
                                tf("storage.cleanupResult", &[&removed, &skipped]);
                            studio.request_media_art();
                            studio.request_preview();
                        }
                    }
                    Err(error) => {
                        studio.storage.usage = None;
                        studio.storage.project_bytes = None;
                        studio.storage.export_space = None;
                        studio.storage.failed = true;
                        studio.storage.status = tf("storage.error", &[&error]);
                    }
                }
            },
        );
    }

    pub fn choose_storage_folder(&mut self, export: bool) {
        let hint = if export {
            &self.export.folder
        } else {
            &self.start.location
        }
        .clone();
        let title = t(if export {
            "storage.defaultExport"
        } else {
            "storage.defaultProject"
        });
        crate::host::after_dialog(
            move || crate::platform::pick_folder(&title, &hint),
            move |studio, _, _, folder| {
                let folder = folder.to_string_lossy().into_owned();
                if export {
                    studio.export.folder = folder.clone();
                    studio.prefs.last_export_location = Some(folder);
                } else {
                    studio.start.location = folder.clone();
                    studio.prefs.last_project_location = Some(folder);
                }
                studio.prefs.save(&studio.host.dirs);
                studio.refresh_storage();
            },
        );
    }

    pub fn choose_cache_folder(&mut self, proxy: bool, reset: bool) {
        if !self.storage.open || self.storage.busy {
            return;
        }
        if reset {
            self.set_cache_folder(proxy, None);
            return;
        }
        let title = t(if proxy { "storage.proxy" } else { "storage.cache" });
        let hint = if proxy {
            &self.prefs.proxy_location
        } else {
            &self.prefs.cache_location
        }
        .clone()
        .unwrap_or_else(|| self.start.location.clone());
        crate::host::after_dialog(
            move || crate::platform::pick_folder(&title, &hint),
            move |studio, _, _, folder| {
                if folder.is_absolute() && folder.is_dir() {
                    studio.set_cache_folder(proxy, Some(folder.to_string_lossy().into_owned()));
                }
            },
        );
    }

    fn set_cache_folder(&mut self, proxy: bool, path: Option<String>) {
        if proxy {
            self.prefs.proxy_location = path;
        } else {
            self.prefs.cache_location = path;
        }
        self.prefs.save(&self.host.dirs);
        let project = self.session.as_ref().map(|s| PathBuf::from(s.path()));
        let old = project.as_deref().map(project_storage::proxy_dir);
        self.prefs.apply_storage_roots();
        if old != project.as_deref().map(project_storage::proxy_dir) {
            self.pause();
            concat_host::scheduler().pool().clear();
            self.proxied.clear();
            self.request_media_art();
            self.request_preview();
        }
        self.refresh_storage();
    }

    pub(crate) fn publish_storage(&self, app: &App) {
        let pane = &self.storage;
        if !pane.open && !app.get_storage().open {
            return;
        }
        let project = self
            .session
            .as_ref()
            .map(|session| session.path())
            .unwrap_or_default();
        let root = std::path::Path::new(project);
        let show = |bytes| crate::format::bytes(bytes as f32);
        let size = |field: fn(&CacheUsage) -> u64| {
            pane.usage
                .as_ref()
                .map(|usage| show(field(usage)))
                .unwrap_or_default()
        };
        app.set_storage(StorageData {
            open: pane.open,
            busy: pane.busy,
            can_clear: pane
                .usage
                .as_ref()
                .is_some_and(|usage| usage.rebuildable_bytes > 0),
            project: project.into(),
            cache: if project.is_empty() {
                Default::default()
            } else {
                project_storage::cache_dir(root)
                    .to_string_lossy()
                    .as_ref()
                    .into()
            },
            proxy: if project.is_empty() {
                Default::default()
            } else {
                project_storage::proxy_dir(root)
                    .to_string_lossy()
                    .as_ref()
                    .into()
            },
            project_size: pane
                .project_bytes
                .map(|bytes| tf("storage.projectBytes", &[&show(bytes)]))
                .unwrap_or_else(|| t("storage.measureUnavailable"))
                .into(),
            export_space: pane
                .export_space
                .map(|(free, total)| tf("storage.volumeSpace", &[&show(free), &show(total)]))
                .unwrap_or_else(|| t("storage.measureUnavailable"))
                .into(),
            cache_size: size(|usage| usage.bytes).into(),
            proxy_size: size(|usage| usage.proxy_bytes).into(),
            clear_size: size(|usage| usage.rebuildable_bytes).into(),
            default_project: self.start.location.as_str().into(),
            default_export: self.export.folder.as_str().into(),
            custom_cache: self.prefs.cache_location.is_some(),
            custom_proxy: self.prefs.proxy_location.is_some(),
            status: pane.status.as_str().into(),
            failed: pane.failed,
        });
    }
}
