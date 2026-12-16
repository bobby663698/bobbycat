// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The Plugins pane: the programs this app did not write, and what they may
//! do. Every plugin is a folder under `<data>/plugins` holding a
//! `bobbycat-plugin.json`. The folder is scanned when the window opens and
//! on demand; a manifest that does not read is kept in the list with the
//! sentence from [`concat_plugin::manifest::Problem`], so a broken plugin
//! is visible instead of silently absent.
//!
//! Enabling a plugin completes the `hello`/`ready` handshake, then keeps the
//! child alive with a bridge on its own thread. The pane owns that session:
//! `plugin_host` gates and dispatches the lines, this pane only starts and
//! stops them. What is remembered across runs is which plugins the person
//! turned off.

mod install;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use concat_api::Api;
use concat_plugin::loader::{self, LoadConfig};
use concat_plugin::manifest::{Manifest, Problem};
use concat_plugin::paths::Context;
use concat_plugin::permissions::{Capability, Grant};
use slint::{ModelRc, SharedString, VecModel};

use crate::panes::Msg;
use crate::plugin_host::{self, PluginHost, PluginSession};
use crate::studio::Studio;
use crate::ui::{PluginData, PluginsSheetData};

/// The file a plugin folder must hold to be one.
const MANIFEST: &str = "bobbycat-plugin.json";

/// One thing the sheet did.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum PluginsMsg {
    /// Open the sheet.
    Open,
    /// Close it.
    Close,
    /// Install a new folder or replace the disabled plugin of this id.
    Install(String),
    /// Read the plugins folder again.
    Rescan,
    /// Turn a plugin on: complete its handshake, then remember it.
    Enable { id: String },
    /// Turn a plugin off. Its files stay.
    Disable { id: String },
    /// Delete a plugin's folder.
    Uninstall { id: String },
    /// The handshake worker's verdict: the live session, or why not.
    Loaded {
        id: String,
        result: Result<PluginSession, String>,
    },
}

/// One row of the list: a plugin folder and what became of it.
struct Row {
    /// Folder name, the id used by prefs and the messages.
    id: String,
    /// Its manifest, when it read and passed its own checks.
    manifest: Option<Manifest>,
    /// Why it cannot be used, in words a person can act on.
    problem: String,
    /// The handshake result when it was last enabled.
    state: String,
}

impl Row {
    fn name(&self) -> String {
        self.manifest
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.id.clone())
    }

    fn enabled(&self, studio: &Studio) -> bool {
        self.manifest.is_some()
            && !studio
                .prefs
                .disabled_plugins
                .iter()
                .any(|id| id == &self.id)
    }

    fn capabilities(&self) -> String {
        match &self.manifest {
            Some(m) => {
                let grant = Grant::new(m.permissions.capabilities.iter().copied());
                let names: Vec<&str> = grant.held().map(Capability::as_str).collect();
                if names.is_empty() {
                    "-".to_owned()
                } else {
                    names.join(", ")
                }
            }
            None => String::new(),
        }
    }
}

#[derive(Default)]
pub struct PluginsPane {
    open: bool,
    rows: Vec<Row>,
    scanned: bool,
    error: String,
    /// Live plugins, by folder id. Dropping one kills its child.
    sessions: HashMap<String, PluginSession>,
    starting: HashSet<String>,
    installing: bool,
}

impl PluginsPane {
    /// The pane's state, as Slint reads it.
    pub fn data(&self, studio: &Studio) -> PluginsSheetData {
        let rows: Vec<PluginData> = self
            .rows
            .iter()
            .map(|row| PluginData {
                id: SharedString::from(row.id.clone()),
                name: SharedString::from(row.name()),
                version: SharedString::from(
                    row.manifest
                        .as_ref()
                        .map(|m| m.version.clone())
                        .unwrap_or_default(),
                ),
                capabilities: SharedString::from(if let Some(m) = &row.manifest {
                    format!("{} · 读 [{}] · 写 [{}] · {}", row.capabilities(),
                        m.permissions.read.join(", "), m.permissions.write.join(", "), m.entry.command)
                } else { row.capabilities() }),
                detail: SharedString::from(if row.problem.is_empty() {
                    row.state.clone()
                } else {
                    row.problem.clone()
                }),
                enabled: row.enabled(studio) && self.sessions.contains_key(&row.id),
            })
            .collect();
        PluginsSheetData {
            open: self.open,
            plugins: ModelRc::new(VecModel::from(rows)),
            error: SharedString::from(self.error.clone()),
        }
    }

    /// Handle one message. As in every pane, this is the only code that
    /// changes the pane's state.
    pub fn update(&mut self, msg: PluginsMsg, studio: &mut Studio) {
        match msg {
            PluginsMsg::Open => {
                self.open = true;
                self.error.clear();
                if !self.scanned {
                    self.rescan(studio);
                }
            }
            PluginsMsg::Close => self.open = false,
            PluginsMsg::Install(id) => {
                if self.installing || self.starting.contains(&id) || self.sessions.contains_key(&id) {
                    self.error = "请先等待安装结束并停用要更新的插件。".into();
                    return;
                }
                crate::host::after_dialog(
                    || crate::platform::pick_folder("选择包含 bobbycat-plugin.json 的插件目录", ""),
                    move |studio, _, _, folder| {
                        if studio.plugins.installing || studio.plugins.sessions.contains_key(&id)
                            || studio.plugins.starting.contains(&id) { return; }
                        studio.plugins.installing = true;
                        let root = plugins_dir(studio);
                        crate::host::spawn_long(
                            move || install::install(&root, &folder, &id),
                            |studio, _, _, result| {
                                studio.plugins.installing = false;
                                match result {
                                    Ok(id) => {
                                        studio.handle(Msg::Plugins(PluginsMsg::Rescan));
                                        studio.handle(Msg::Plugins(PluginsMsg::Disable { id }));
                                    }
                                    Err(error) => studio.plugins.error = error,
                                }
                            },
                        );
                    },
                );
            }
            PluginsMsg::Rescan => self.rescan(studio),
            PluginsMsg::Enable { id } => self.enable(&id, studio),
            PluginsMsg::Disable { id } => {
                self.sessions.remove(&id);
                self.set_disabled(studio, &id, true);
                if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
                    row.state = crate::i18n::t("plugins.disabled");
                }
            }
            PluginsMsg::Uninstall { id } => self.uninstall(&id, studio),
            PluginsMsg::Loaded { id, result } => {
                self.starting.remove(&id);
                // Only a plugin that answered is trusted as enabled. A
                // failed handshake leaves the choice as it was and shows
                // why in the row.
                match result {
                    Ok(session) => {
                        let api = session.api();
                        self.set_disabled(studio, &id, false);
                        self.sessions.insert(id.clone(), session);
                        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
                            row.state = crate::i18n::tf("plugins.readyApi", &[&api]);
                        }
                    }
                    Err(error) => {
                        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
                            row.state = error;
                        }
                    }
                }
            }
        }
    }

    /// Read the plugins folder. A folder whose manifest will not read is
    /// kept with its problem so the person can see and remove it.
    fn rescan(&mut self, studio: &Studio) {
        self.scanned = true;
        self.error.clear();
        self.rows.clear();
        let root = plugins_dir(studio);
        let Ok(entries) = std::fs::read_dir(&root) else {
            // No plugins folder yet is the usual case, not an error.
            return;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if !entry.path().is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            let file = entry.path().join(MANIFEST);
            let row = match std::fs::read_to_string(&file) {
                Ok(text) => match Manifest::load(&text) {
                    Ok(m) => match m.check() {
                        Ok(()) => Row {
                            id,
                            manifest: Some(m),
                            problem: String::new(),
                            state: String::new(),
                        },
                        Err(problem) => Row::problem(id, problem),
                    },
                    Err(problem) => Row::problem(id, problem),
                },
                Err(error) => Row {
                    id,
                    manifest: None,
                    problem: format!("{MANIFEST}: {error}"),
                    state: String::new(),
                },
            };
            self.rows.push(row);
        }
    }

    /// Start a plugin and keep it alive. A refusal is shown in the row,
    /// never trusted.
    fn enable(&mut self, id: &str, studio: &mut Studio) {
        let Some(index) = self.rows.iter().position(|row| row.id == id) else {
            return;
        };
        let Some(manifest) = self.rows[index].manifest.clone() else {
            return;
        };
        if self.installing || !self.starting.insert(id.to_owned()) { return; }
        let dir = plugins_dir(studio).join(id);
        let ctx = context_for(studio, &dir);
        let dirs = studio.host.dirs.clone();
        // The handshake waits at most a few seconds; run it off the window
        // thread so a plugin that never answers cannot freeze the UI. The
        // live session crosses back as a message and is kept by this pane.
        let who = id.to_owned();
        let config = LoadConfig::default();
        crate::host::spawn_long(
            move || {
                let process = loader::load(&manifest, &dir, &ctx, &config)
                    .map_err(|error| error.to_string())?;
                let api = Api::with_dirs(dirs, Arc::new(|_| {}));
                let host =
                    PluginHost::new(api, &manifest, &ctx).map_err(|error| error.to_string())?;
                let ready = process.ready.api;
                Ok(plugin_host::attach(
                    process,
                    host,
                    plugin_host::LINE_CAP,
                    ready,
                ))
            },
            move |studio, _, _, result| {
                studio.handle(Msg::Plugins(PluginsMsg::Loaded { id: who, result }));
            },
        );
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.state = crate::i18n::t("plugins.starting");
        }
    }

    fn set_disabled(&self, studio: &mut Studio, id: &str, disabled: bool) {
        let list = &mut studio.prefs.disabled_plugins;
        if disabled {
            if !list.iter().any(|value| value == id) {
                list.push(id.to_owned());
            }
        } else {
            list.retain(|value| value != id);
        }
        studio.prefs.save(&studio.host.dirs);
    }

    fn uninstall(&mut self, id: &str, studio: &mut Studio) {
        if self.installing || self.starting.contains(id) || !self.rows.iter().any(|r| r.id == id) {
            return;
        }
        let dir = plugins_dir(studio).join(id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                self.sessions.remove(id);
                self.set_disabled(studio, id, false);
                self.rows.retain(|row| row.id != id);
            }
            Err(error) => self.error = format!("{id}: {error}"),
        }
    }
}

impl Row {
    fn problem(id: String, problem: Problem) -> Row {
        Row {
            id,
            manifest: None,
            problem: problem.message(),
            state: String::new(),
        }
    }
}

/// Where plugins live: beside the other large, user-supplied state.
fn plugins_dir(studio: &Studio) -> PathBuf {
    studio.host.dirs.data.join("plugins")
}

/// The folders a plugin resolves `${PROJECT}` / `${HOME}` / `${PLUGIN}`
/// against. With no project open, `${PROJECT}` still names a real folder:
/// the app's data directory, which is where a plugin may be asked to work.
fn context_for(studio: &Studio, plugin_dir: &Path) -> Context {
    let project = studio
        .session
        .as_ref()
        .map(|session| PathBuf::from(session.path()))
        .unwrap_or_else(|| studio.host.dirs.data.clone());
    Context {
        project,
        home: dirs::home_dir().unwrap_or_else(|| studio.host.dirs.data.clone()),
        plugin: plugin_dir.to_path_buf(),
    }
}
