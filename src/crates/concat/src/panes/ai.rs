// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The AI sheet: one round of cuts, from a sentence to a chosen cut.
//!
//! The work is split where the engine's own rules put it. The round itself -
//! the prompt, the call, the parse, the copy each answer is tried on - is
//! [`concat_autoedit::Session`], which knows nothing about a window. This
//! pane runs that round on a worker (the call blocks), draws its stage, and
//! turns an adopted candidate into one [`Command::Batch`], so the edit is
//! undoable like every other and the window updates the way it always does.
//!
//! Two outcomes are drawn as what they are, not as errors: a model that
//! names the material it is missing, and a candidate whose commands changed
//! nothing. Both are ordinary answers; a person who learns to dismiss them
//! will dismiss the one that matters.

use std::path::Path;

use concat_agent::Flavour;
use concat_autoedit::{
    Brief, Change, ChangeAction, ChangeKind, Offered, Recipe, Session, Stage, Verdict,
};
use concat_project::Command;
use slint::{ModelRc, SharedString, VecModel};

use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{AiData, AiOffer, AiRecipe};

/// Everything that can happen to the AI sheet.
pub enum AiMsg {
    /// Open it.
    Open,
    /// Close it.
    Close,
    /// What the person typed.
    PromptEdited(String),
    /// A house style was chosen, by name; empty clears it.
    RecipePicked(String),
    /// Ask for one round.
    Ask,
    /// Probe a model list or the local MCP service.
    Diagnose(bool),
    /// Show or hide the desktop model settings.
    ModelSetup(bool),
    /// Save model settings without contacting the endpoint.
    SaveModel {
        base: String,
        model: String,
        key: String,
        key_env: String,
        protocol: i32,
    },
    /// The round came back, whatever it came to.
    Asked(Box<Session>),
    /// Take the candidate at this index.
    Adopt(usize),
    /// Play the candidate's tried project without adopting it.
    Preview(usize),
    /// Save the reviewed offer into a separate full-length or 15-second project.
    SaveVersion(usize, bool),
    /// Save or load a local plain-text goal, never executable commands.
    Template(bool),
    /// Drop it.
    Discard(usize),
}

// Written by hand rather than derived: a `Session` holds an endpoint and a
// whole timeline, and the activity log only ever wants to know which kind of
// message passed - printing either of those would put a model's address and
// a project's contents in a log line.
impl std::fmt::Debug for AiMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open => "AiMsg::Open",
            Self::Close => "AiMsg::Close",
            Self::PromptEdited(_) => "AiMsg::PromptEdited",
            Self::RecipePicked(_) => "AiMsg::RecipePicked",
            Self::Ask => "AiMsg::Ask",
            Self::Diagnose(_) => "AiMsg::Diagnose",
            Self::ModelSetup(_) => "AiMsg::ModelSetup",
            Self::SaveModel { .. } => "AiMsg::SaveModel",
            Self::Asked(_) => "AiMsg::Asked",
            Self::Adopt(_) => "AiMsg::Adopt",
            Self::Preview(_) => "AiMsg::Preview",
            Self::SaveVersion(..) => "AiMsg::SaveVersion",
            Self::Template(_) => "AiMsg::Template",
            Self::Discard(_) => "AiMsg::Discard",
        })
    }
}

#[derive(Default)]
pub struct AiPane {
    open: bool,
    previewing: bool,
    restore_preview_focus: bool,
    prompt: String,
    busy: bool,
    session: Option<Session>,
    #[cfg(windows)]
    delivered: Option<crate::codex_chat::delivery::Pending>,
    proposal_revision: Option<u64>,
    /// The house style a round is made in, when one is chosen. Kept as the
    /// recipe itself rather than its name so the prompt can be built without
    /// looking anything up again.
    recipe: Option<Recipe>,
    /// A line under the prompt that is the pane's own: why a round could not
    /// start, or which cut was taken. A round's own outcome lives in its
    /// stage.
    notice: String,
    adoption_revision: Option<u64>,
    model_checking: bool,
    model_status: String,
    model_setup_open: bool,
    model_setup_base: String,
    model_setup_model: String,
    model_setup_protocol: i32,
    model_setup_error: String,
    mcp_checking: bool,
    mcp_status: String,
}

fn is_script(prompt: &str) -> bool {
    // Malformed JSON, arrays and pasted code fences must not fall through
    // to an external endpoint either.
    prompt.trim_start().starts_with(['{', '[', '`'])
}

impl AiPane {
    /// The pane's state, as Slint reads it.
    pub fn data(&self, revision: u64, project: &concat_project::Project) -> AiData {
        let material_status = if !self.open {
            String::new()
        } else if is_script(&self.prompt) {
            t("ai.scriptMode")
        } else if self.prompt.trim().is_empty() {
            t("ai.scriptHint")
        } else if concat_autoedit::has_local_text(project) {
            t("ai.currentTimelineMaterial")
        } else {
            t("ai.localCaptionsNeeded")
        };
        let mut stage = 0;
        let mut status = if self
            .adoption_revision
            .is_none_or(|adopted| adopted == revision)
        {
            self.notice.clone()
        } else {
            String::new()
        };
        let mut offers = Vec::new();
        if let Some(session) = &self.session {
            match session.stage() {
                Stage::Ready(list) => {
                    stage = 1;
                    let expired = self.proposal_revision != Some(revision);
                    if expired {
                        status = t("ai.proposalExpired");
                    }
                    offers = list
                        .iter()
                        .map(|item| {
                            let mut offer = offer_of(item);
                            offer.adoptable &= !expired;
                            offer
                        })
                        .collect();
                }
                Stage::Blocked(gap) => {
                    stage = 2;
                    status = gap.clone();
                }
                Stage::Failed(why) => {
                    stage = 3;
                    status = if why == concat_autoedit::director::INVALID_PLAN_NOTICE {
                        t("ai.invalidPlanRetry")
                    } else if why == concat_autoedit::session::INVALID_SCRIPT {
                        t("ai.scriptInvalid")
                    } else {
                        why.clone()
                    };
                }
                Stage::Idle => {}
            }
        }
        let recipes = Recipe::builtin()
            .into_iter()
            .map(|one| AiRecipe {
                name: one.name.as_str().into(),
                title: if one.title.is_empty() {
                    one.name.as_str().into()
                } else {
                    one.title.as_str().into()
                },
            })
            .collect::<Vec<_>>();
        AiData {
            open: self.open,
            previewing: self.previewing,
            restore_preview_focus: self.restore_preview_focus,
            prompt: self.prompt.as_str().into(),
            material_status: material_status.into(),
            style: self
                .recipe
                .as_ref()
                .map(|one| SharedString::from(one.title.as_str()))
                .unwrap_or_default(),
            recipes: ModelRc::new(VecModel::from(recipes)),
            recipe: self
                .recipe
                .as_ref()
                .map(|one| SharedString::from(one.name.as_str()))
                .unwrap_or_default(),
            busy: self.busy,
            model_checking: self.model_checking,
            model_status: self.model_status.as_str().into(),
            model_setup_open: self.model_setup_open,
            model_setup_base: self.model_setup_base.as_str().into(),
            model_setup_model: self.model_setup_model.as_str().into(),
            model_setup_protocol: self.model_setup_protocol,
            model_setup_error: self.model_setup_error.as_str().into(),
            model_setup_secure_key: cfg!(windows),
            mcp_checking: self.mcp_checking,
            mcp_status: self.mcp_status.as_str().into(),
            stage,
            status: status.as_str().into(),
            offers: ModelRc::new(VecModel::from(offers)),
        }
    }

    #[cfg(windows)]
    pub(crate) fn leave_delivery(&mut self, studio: &mut Studio) -> bool {
        if self.delivered.take().is_none() {
            return false;
        }
        if let Some(source) = studio.source.as_mut().filter(|s| s.return_to_ai) {
            source.return_to_ai = false;
            studio.close_source();
        }
        self.session = None;
        self.proposal_revision = None;
        self.open = false;
        self.previewing = false;
        self.notice.clear();
        true
    }

    #[cfg(windows)]
    pub(crate) fn deliver(
        &mut self,
        studio: &mut Studio,
        pending: crate::codex_chat::delivery::Pending,
        session: Session,
    ) -> Result<(), &'static str> {
        if self.busy {
            return Err("AI 剪辑正在处理其他方案，请稍后重试");
        }
        self.leave_delivery(studio);
        let comparing = pending.comparing();
        self.prompt = pending.goal.clone();
        self.notice = pending.label();
        self.open = true;
        self.adoption_revision = None;
        self.proposal_revision = Some(studio.edit_revision());
        self.session = Some(session);
        self.delivered = Some(pending);
        if !comparing {
            self.preview(0, studio);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn discard_delivery(&mut self) {
        if let Some(pending) = self.delivered.take() {
            crate::codex_chat::activity::script(
                &pending,
                "script/discarded",
                "已放弃剪辑脚本".into(),
                None,
            );
        }
    }

    #[cfg(windows)]
    fn current_delivery(&mut self, studio: &Studio) -> bool {
        let Some(pending) = &self.delivered else {
            return true;
        };
        if let Err(why) = pending.check(studio).and_then(|_| {
            if self.proposal_revision == Some(studio.edit_revision()) {
                Ok(())
            } else {
                Err("工程修订不匹配，请重新生成脚本")
            }
        }) {
            self.notice = why.into();
            self.proposal_revision = None;
            self.session = None;
            crate::codex_chat::delivery::failed(why);
            return false;
        }
        true
    }

    /// Handles one message.
    pub fn update(&mut self, msg: AiMsg, studio: &mut Studio) {
        match msg {
            AiMsg::Open => {
                if let Some(source) = studio.source.as_mut().filter(|source| source.return_to_ai) {
                    source.return_to_ai = false;
                    studio.close_source();
                    self.return_from_preview();
                    return;
                }
                self.open = true;
                self.previewing = false;
                self.restore_preview_focus = false;
                self.adoption_revision = None;
                self.notice.clear();
            }
            AiMsg::Close => {
                self.open = false;
                self.restore_preview_focus = false;
                self.model_setup_open = false;
            }
            AiMsg::PromptEdited(text) => {
                #[cfg(windows)]
                if self.prompt != text && self.delivered.is_some() {
                    self.discard_delivery();
                    self.session = None;
                    self.proposal_revision = None;
                    self.notice.clear();
                }
                if self.prompt != text && (is_script(&self.prompt) || is_script(&text)) {
                    self.session = None;
                    self.proposal_revision = None;
                    self.notice.clear();
                }
                self.prompt = text;
            }
            AiMsg::RecipePicked(name) => {
                self.recipe = if name.is_empty() {
                    None
                } else {
                    Recipe::builtin().into_iter().find(|one| one.name == name)
                };
            }
            AiMsg::Ask => self.ask(studio),
            AiMsg::Diagnose(model) => self.diagnose(model),
            AiMsg::ModelSetup(open) => self.model_setup(open),
            AiMsg::SaveModel { base, model, key, key_env, protocol } => {
                self.save_model(&base, &model, &key, &key_env, protocol);
            }
            AiMsg::Asked(session) => {
                self.busy = false;
                self.session = Some(*session);
            }
            AiMsg::Adopt(index) => self.adopt(index, studio),
            AiMsg::Preview(index) => self.preview(index, studio),
            AiMsg::SaveVersion(index, short) => self.save_version(index, short, studio),
            AiMsg::Template(save) => self.template(save),
            AiMsg::Discard(index) => {
                let Some(session) = &mut self.session else { return };
                if session.discard(index).is_err() { return; }
                #[cfg(windows)]
                if let Some(pending) = &mut self.delivered {
                    if pending.keep_other(index) {
                        self.notice = pending.label();
                        crate::codex_chat::activity::script(
                            pending, "script/received", self.notice.clone(), None,
                        );
                    } else {
                        self.discard_delivery();
                        self.notice.clear();
                    }
                }
            }
        }
    }

    /// Starts one round on a worker: the call blocks for as long as the
    /// endpoint takes.
    fn ask(&mut self, studio: &mut Studio) {
        if self.busy {
            return;
        }
        if self.prompt.trim().is_empty() {
            self.adoption_revision = None;
            self.notice = t("ai.emptyPrompt");
            return;
        }
        let Some(path) = studio.session.as_ref().map(|one| one.path().to_owned()) else {
            self.adoption_revision = None;
            self.notice = t("ai.noProject");
            return;
        };
        studio.flush_commit();
        if studio.has_unsaved_edits() {
            self.adoption_revision = None;
            self.notice = t("ai.saveBeforeAsk");
            return;
        }
        let mut session = if is_script(&self.prompt) {
            let text = self.prompt.trim();
            let json = text
                .strip_prefix("```json")
                .and_then(|body| body.strip_suffix("```"))
                .unwrap_or(text);
            Session::script(json.to_owned())
        } else {
            let Some(endpoint) = active_model() else {
                self.adoption_revision = None;
                self.notice = t("ai.noEndpoint");
                return;
            };
            let Ok(timeline) =
                concat_autoedit::active_material_of(Path::new(&path), &studio.timeline().id)
            else {
                self.adoption_revision = None;
                self.notice = t("ai.noProject");
                return;
            };
            let brief = Brief {
                goal: self.prompt.clone(),
                recipe: self.recipe.clone(),
                ..Brief::default()
            };
            Session::new(endpoint, brief, timeline)
        };
        self.session = None;
        self.proposal_revision = Some(studio.edit_revision());
        self.busy = true;
        self.adoption_revision = None;
        self.notice.clear();
        crate::host::spawn_long_in_project(
            move || {
                session.ask(Path::new(&path));
                Box::new(session)
            },
            |studio, _, _, session| {
                studio.handle(crate::panes::Msg::Ai(AiMsg::Asked(session)));
            },
        );
    }

    fn model_setup(&mut self, open: bool) {
        if self.busy || self.model_checking {
            return;
        }
        self.model_setup_open = open;
        self.model_setup_error.clear();
        if open {
            match concat_agent::Config::load() {
                Ok(config) => {
                    let active = config.active_endpoint();
                    self.model_setup_base = active.map_or(String::new(), |ep| ep.base.clone());
                    self.model_setup_model = active.map_or(String::new(), |ep| ep.model.clone());
                    self.model_setup_protocol = match active.map(|ep| ep.flavour) {
                        Some(Flavour::Anthropic) => 1,
                        Some(Flavour::OpenAi) | None => 0,
                    };
                }
                Err(_) => {
                    self.model_setup_base.clear();
                    self.model_setup_model.clear();
                    self.model_setup_protocol = 0;
                    self.model_setup_error = t("ai.modelSetupConfigError");
                }
            }
        }
    }

    fn save_model(&mut self, base: &str, model: &str, key: &str, key_env: &str, protocol: i32) {
        use concat_agent::DesktopEndpointError;
        if !self.model_setup_open || self.busy || self.model_checking {
            return;
        }
        let flavour = match protocol {
            0 => Flavour::OpenAi,
            1 => Flavour::Anthropic,
            _ => {
                self.model_setup_error = t("ai.modelSetupConfigError");
                return;
            }
        };
        match concat_agent::Config::save_desktop_endpoint(base, model, key, key_env, flavour) {
            Ok(()) => {
                self.model_setup_open = false;
                self.model_setup_error.clear();
                self.model_status = t("ai.modelSetupSaved");
            }
            Err(error) => {
                let message = match error {
                    DesktopEndpointError::InvalidAddress => "ai.modelSetupAddressError",
                    DesktopEndpointError::MissingModel => "ai.modelSetupModelError",
                    DesktopEndpointError::InvalidEnv => "ai.modelSetupEnvError",
                    DesktopEndpointError::ConflictingKey => "ai.modelSetupConflict",
                    DesktopEndpointError::InvalidKey => "ai.modelSetupKeyError",
                    DesktopEndpointError::CredentialStore => "ai.modelSetupStoreError",
                    DesktopEndpointError::Config => "ai.modelSetupConfigError",
                };
                self.model_setup_error = t(message);
            }
        }
    }

    fn diagnose(&mut self, model: bool) {
        if model {
            if self.model_checking {
                return;
            }
            let Some(endpoint) = active_model() else {
                self.model_status = t("ai.noEndpoint");
                return;
            };
            self.model_checking = true;
            crate::host::spawn_long(
                move || {
                    let result = concat_agent::diagnose_model(&endpoint);
                    (endpoint, result)
                },
                |studio, _, _, (endpoint, result)| {
                    studio.ai.model_checking = false;
                    studio.ai.model_status = if active_model().is_some_and(|current| {
                        current.base == endpoint.base
                            && current.model == endpoint.model
                            && current.flavour == endpoint.flavour
                            && current.key == endpoint.key
                            && current.key_env == endpoint.key_env
                            && current.credential_ref == endpoint.credential_ref
                    }) {
                        model_diagnostic_status(result)
                    } else {
                        t("ai.diagnosticChanged")
                    };
                },
            );
        } else if !self.mcp_checking {
            self.mcp_checking = true;
            crate::host::spawn_long(check_local_mcp, |studio, _, _, result| {
                studio.ai.mcp_checking = false;
                studio.ai.mcp_status = match result {
                    Ok(count) => tf("ai.mcpPassed", &[&count]),
                    Err(key) => t(key),
                };
            });
        }
    }

    pub(crate) fn return_from_preview(&mut self) {
        self.previewing = false;
        self.restore_preview_focus = true;
        self.open = true;
    }

    fn template(&mut self, save: bool) {
        use crate::{host, platform};
        if self.busy { return; }
        let epoch = host::project_epoch();
        let text = self.prompt.trim().to_owned();
        let filter = ("BobbyCat", &["txt"][..]);
        if save && !valid_task(&text) {
            self.notice = "请先输入任务描述，模板只保存文字。".into();
            return;
        }
        host::after_dialog(
            move || if save {
                platform::save_file("另存任务模板", Path::new(""), "BobbyCat.txt", filter)
            } else {
                platform::pick_files("载入任务模板", Some(filter))?.into_iter().next()
            },
            move |studio, _, _, path| {
                if host::project_epoch() != epoch || studio.ai.busy { return; }
                if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("txt")) {
                    studio.ai.notice = "请选择 .txt 任务模板。".into();
                    return;
                }
                if save {
                    use std::io::Write;
                    studio.ai.notice = match std::fs::File::create_new(path)
                        .and_then(|mut file| file.write_all(text.as_bytes()))
                    {
                        Ok(()) => "任务模板已保存。".into(),
                        Err(err) => format!("无法另存，请换个新文件名。{err}"),
                    };
                    return;
                }
                let goal = std::fs::metadata(&path).ok().filter(|m| m.len() <= 65536)
                    .and_then(|_| std::fs::read_to_string(path).ok())
                    .filter(|goal| valid_task(goal.trim()));
                let Some(goal) = goal else {
                    studio.ai.notice = "模板需要是 64 KB 以内的纯文字任务。".into();
                    return;
                };
                studio.handle(crate::panes::Msg::Ai(AiMsg::PromptEdited(goal.trim().to_owned())));
                studio.ai.session = None;
                studio.ai.proposal_revision = None;
                studio.ai.notice = "已载入任务，可修改后再生成。".into();
            },
        );
    }

    fn reviewed(&mut self, index: usize, studio: &mut Studio) -> Option<(concat_project::Project, String)> {
        studio.flush_commit();
        #[cfg(windows)]
        if !self.current_delivery(studio) { return None; }
        if self.proposal_revision != Some(studio.edit_revision()) {
            self.session = None;
            self.adoption_revision = None;
            self.notice = t("ai.proposalExpired");
            return None;
        }
        let Stage::Ready(list) = self.session.as_ref()?.stage() else { return None };
        let offer = list.get(index)?;
        let Verdict::Clean(attempt) = &offer.verdict else { return None };
        let Some(project) = concat_project::from_document(attempt.diff.document()) else {
            self.notice = t("ai.previewUnavailable");
            return None;
        };
        Some((project, offer.candidate.title.clone()))
    }

    fn save_version(&mut self, index: usize, short: bool, studio: &mut Studio) {
        let Some((project, _)) = self.reviewed(index, studio) else { return };
        let Some(session) = &studio.session else { return };
        let version = match version_cut(project, short) {
            Ok(version) => version,
            Err(err) => { self.notice = err; return; }
        };
        let source = std::path::PathBuf::from(session.path());
        let parent = source.parent().unwrap_or(&source).to_string_lossy().into_owned();
        let settings = session.settings();
        let epoch = crate::host::project_epoch();
        let revision = studio.edit_revision();
        crate::host::after_dialog(
            move || crate::platform::pick_folder("选择独立版本的存放目录", &parent),
            move |studio, _, _, parent| {
                if crate::host::project_epoch() != epoch { return; }
                if revision != studio.edit_revision() {
                    studio.ai.notice = t("ai.proposalExpired");
                    return;
                }
                let name = format!("BobbyCat-{}-{:.2}s", index + 1, version.span.end);
                let mut path = parent.join(&name);
                let mut n = 1;
                while path.exists() {
                    n += 1;
                    path = parent.join(format!("{name}-{n}"));
                }
                studio.ai.notice = match crate::short_project::save(&version, &source, &path, settings) {
                    Ok(_) => format!("已另存可编辑工程 · {}", path.display()),
                    Err(err) => format!("另存失败 · {err}"),
                };
            },
        );
    }

    fn preview(&mut self, index: usize, studio: &mut Studio) {
        let Some((project, title)) = self.reviewed(index, studio) else { return };
        let name = tf("ai.previewName", &[&title]);
        if studio.preview_scratch(&concat_project::overrides::visible(&project), name) {
            if let Some(source) = studio.source.as_mut() {
                source.return_to_ai = true;
            }
            self.previewing = true;
            self.restore_preview_focus = false;
            self.open = false;
        } else {
            self.adoption_revision = None;
            self.notice = t("ai.previewUnavailable");
        }
    }

    /// Applies one candidate as a single undoable edit.
    ///
    /// The commands go through [`Studio::apply`] rather than being written
    /// to the project file: the round was tried on a copy of the file, but
    /// the edit belongs to the window's own history, with its undo, its
    /// dirty flag and its redraw.
    fn adopt(&mut self, index: usize, studio: &mut Studio) {
        studio.flush_commit();
        #[cfg(windows)]
        if !self.current_delivery(studio) { return; }
        if self.proposal_revision != Some(studio.edit_revision()) {
            self.session = None;
            self.adoption_revision = None;
            self.notice = t("ai.proposalExpired");
            return;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        let (commands, title) = {
            let Stage::Ready(list) = session.stage() else {
                return;
            };
            let Some(one) = list.get(index) else {
                return;
            };
            if !matches!(one.verdict, Verdict::Clean(_)) {
                return;
            }
            (one.candidate.commands.clone(), one.candidate.title.clone())
        };
        #[cfg(windows)]
        let original = self.delivered.as_ref()
            .and_then(|_| studio.session.as_ref().map(|s| s.base_project().clone()));
        #[cfg(windows)]
        let count = commands.len();
        // Only local picks supply design clips. Ordinary scripts keep autosaving.
        #[cfg(windows)]
        let cut = (self.delivered.is_some()
            && commands.iter().any(|c| matches!(c, Command::InsertDesignClips { .. })))
            .then(|| (Box::new(studio.project().clone()), studio.has_unsaved_edits()));
        let before = studio.edit_revision();
        studio.apply(Command::Batch { commands });
        if studio.edit_revision() != before {
            #[cfg(windows)]
            if let Some((source, was_dirty)) = cut {
                studio.hold_cut_until_save(source, was_dirty);
            }
            #[cfg(windows)]
            if let (Some(pending), Some(original), Some(current)) =
                (self.delivered.take(), original, studio.session.as_ref())
            {
                crate::codex_chat::activity::script(&pending, "item/completed",
                    format!("整组脚本采用 · {count} 条"),
                    Some((&original, current.base_project())));
            }
            self.session = None;
            self.proposal_revision = None;
            self.notice = tf("ai.adopted", &[&title]);
            self.adoption_revision = Some(studio.edit_revision());
        }
    }
}

fn valid_task(text: &str) -> bool {
    !text.is_empty() && text.len() <= 65536 && !is_script(text) && !text.contains('\0')
}

fn version_cut(project: concat_project::Project, short: bool) -> Result<concat_project::shorts::Short, String> {
    use concat_project::shorts::{Selection, Short, Span};
    let end = project.active().duration();
    if !short {
        return Ok(Short { project, span: Span { start: 0., end } });
    }
    if end < 15. {
        return Err("当前方案不足 15 秒，请另存完整版本。".into());
    }
    let span = Span { start: 0., end: 15. };
    crate::short_project::extract(&project, &project, Selection::Range(span))
        .map_err(|err| err.to_string())
}

fn active_model() -> Option<concat_agent::Endpoint> {
    concat_agent::Config::load()
        .ok()?
        .active_endpoint()
        .cloned()
}

fn model_diagnostic_status(
    result: Result<concat_agent::ModelDiagnostic, concat_agent::ModelDiagnosticError>,
) -> String {
    use concat_agent::{ModelDiagnostic as Outcome, ModelDiagnosticError as Error};
    let key = match result {
        Ok(Outcome::Listed) => "ai.modelListed",
        Ok(Outcome::NotListed) => "ai.modelNotListed",
        Err(Error::Http(401 | 403)) => "ai.modelAuth",
        Err(Error::Http(code)) => return tf("ai.modelHttp", &[&code]),
        Err(Error::Transport) => "ai.modelTransport",
        Err(Error::InvalidResponse) => "ai.modelInvalid",
    };
    t(key)
}

fn check_local_mcp() -> Result<usize, &'static str> {
    use std::io::BufReader;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let init_error = "ai.mcpInitFailed";
    let mut command = Command::new(std::env::current_exe().map_err(|_| init_error)?);
    command
        .args(["--mcp", "headless"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|_| init_error)?;
    let input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    let (handshake, initialized) = std::sync::mpsc::channel();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(probe_mcp(input, BufReader::new(output), || {
            let _ = handshake.send(());
        }));
    });
    let timeout = Duration::from_secs(5);
    let result = if initialized.recv_timeout(timeout).is_ok() {
        receive
            .recv_timeout(timeout)
            .unwrap_or(Err("ai.mcpToolsFailed"))
    } else {
        Err(init_error)
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn probe_mcp(
    mut input: impl std::io::Write,
    mut output: impl std::io::BufRead,
    initialized: impl FnOnce(),
) -> Result<usize, &'static str> {
    let init_error = "ai.mcpInitFailed";
    let tools_error = "ai.mcpToolsFailed";
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": { "name": "bobbycat-diagnostic", "version": "1" }
            }
        })
    )
    .map_err(|_| init_error)?;
    let mut line = String::new();
    output.read_line(&mut line).map_err(|_| init_error)?;
    let reply: serde_json::Value = serde_json::from_str(&line).map_err(|_| init_error)?;
    if reply["id"] != 1 || !reply["result"]["protocolVersion"].is_string() {
        return Err(init_error);
    }
    initialized();
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "method": "notifications/initialized"
        })
    )
    .map_err(|_| tools_error)?;
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list"
        })
    )
    .map_err(|_| tools_error)?;
    line.clear();
    output.read_line(&mut line).map_err(|_| tools_error)?;
    let reply: serde_json::Value = serde_json::from_str(&line).map_err(|_| tools_error)?;
    if reply["id"] != 2 {
        return Err(tools_error);
    }
    reply["result"]["tools"]
        .as_array()
        .map(Vec::len)
        .ok_or(tools_error)
}

/// One candidate, as the sheet draws it.
fn offer_of(one: &Offered) -> AiOffer {
    let (state, details, note) = match &one.verdict {
        Verdict::Clean(attempt) => (
            0,
            attempt
                .diff
                .changes
                .iter()
                .map(change_line)
                .collect::<Vec<_>>(),
            String::new(),
        ),
        Verdict::Inert(_) => (1, Vec::new(), t("ai.inert")),
        Verdict::Rejected(rejection) => (2, Vec::new(), rejection.why.clone()),
    };
    let changes = if details.is_empty() {
        t("ai.noChange")
    } else {
        tf("ai.changes", &[&details.len()])
    };
    AiOffer {
        id: at_most(&one.candidate.id),
        title: at_most(&one.candidate.title),
        rationale: at_most(&one.candidate.rationale),
        changes: changes.into(),
        details: ModelRc::new(VecModel::from(details)),
        state,
        note: at_most(&note),
        adoptable: state == 0,
    }
}

fn change_line(change: &Change) -> SharedString {
    let action = t(match change.action {
        ChangeAction::Added => "ai.changeAdded",
        ChangeAction::Removed => "ai.changeRemoved",
        ChangeAction::Modified => "ai.changeModified",
    });
    let kind = t(match change.kind {
        ChangeKind::Clip => "ai.changeClip",
        ChangeKind::Media => "ai.changeMedia",
        ChangeKind::Track => "ai.changeTrack",
        ChangeKind::Timeline => "ai.changeTimeline",
    });
    let object = change.after.as_ref().or(change.before.as_ref());
    let name = object
        .and_then(|item| item.get("name"))
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&change.id);
    let mut line = tf("ai.changeRow", &[&action, &kind, &at_most(name)]);
    match (
        track_id(change.before.as_ref()),
        track_id(change.after.as_ref()),
    ) {
        (Some(before), Some(after)) if before != after => {
            line.push_str(&tf("ai.changeTrackMove", &[&before, &after]));
        }
        (Some(track), _) | (_, Some(track)) => {
            line.push_str(&tf("ai.changeTrackContext", &[&track]));
        }
        _ => {}
    }
    if let Some(timeline) = &change.timeline_id {
        line.push_str(&tf("ai.changeTimelineContext", &[timeline]));
    }
    line.into()
}

fn track_id(object: Option<&serde_json::Value>) -> Option<&str> {
    object?.get("trackId")?.as_str()
}

/// A string Slint can hold, cut if it is absurdly long rather than refused.
fn at_most(text: &str) -> SharedString {
    SharedString::from(text.chars().take(400).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::{AiPane, change_line};
    use concat_autoedit::{Change, ChangeAction, ChangeKind};

    #[test]
    fn mcp_probe_distinguishes_initialization_and_tool_list_results() {
        use super::probe_mcp;
        let init = r#"{"id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
        let tools = r#"{"id":2,"result":{"tools":[]}}"#;
        assert_eq!(
            probe_mcp(Vec::new(), &b""[..], || {}),
            Err("ai.mcpInitFailed")
        );
        assert_eq!(
            probe_mcp(Vec::new(), init.as_bytes(), || {}),
            Err("ai.mcpToolsFailed")
        );
        let replies = format!("{init}\n{tools}\n");
        let mut requests = Vec::new();
        assert_eq!(probe_mcp(&mut requests, replies.as_bytes(), || {}), Ok(0));
        let methods: Vec<_> = String::from_utf8(requests)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["method"].clone())
            .collect();
        assert_eq!(
            methods,
            ["initialize", "notifications/initialized", "tools/list"]
        );
    }

    #[test]
    fn change_row_shows_the_object_and_both_tracks_on_a_move() {
        let change = Change {
            action: ChangeAction::Modified,
            kind: ChangeKind::Clip,
            timeline_id: Some("timeline-test".into()),
            id: "clip-test".into(),
            before: Some(serde_json::json!({"trackId": "track-before"})),
            after: Some(serde_json::json!({"trackId": "track-after"})),
            timeline_order: None,
        };
        let line = change_line(&change);
        let action = crate::i18n::t("ai.changeModified");
        let kind = crate::i18n::t("ai.changeClip");
        for expected in [
            action.as_str(),
            kind.as_str(),
            "clip-test",
            "track-before",
            "track-after",
            "timeline-test",
        ] {
            assert!(line.as_str().contains(expected), "{line}");
        }
    }

    #[test]
    fn task_templates_only_accept_editable_goals() {
        assert!(super::valid_task("生成两版片头，保留原声"));
        for text in ["", "{指令}", "[1]", "```json", "a\0b"] {
            assert!(!super::valid_task(text));
        }
        assert!(!super::valid_task(&"z".repeat(65537)));
    }

    #[test]
    fn saved_versions_keep_independent_timelines_and_refuse_overwrite() {
        let mut doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../concat-project/tests/fixtures/minimal-project.json"
        )).unwrap();
        doc["media"][0]["duration"] = 40.into();
        doc["timelines"][0]["clips"][0]["duration"] = 40.into();
        let original = concat_project::from_document(&doc).unwrap();
        let full = super::version_cut(original.clone(), false).unwrap();
        let mut short = super::version_cut(original.clone(), true).unwrap();
        short.project.active_mut().clip_mut("c1").unwrap().name = "short".to_owned();
        assert_eq!(original, full.project);
        assert_eq!(full.project.active().duration(), 40.);
        assert_eq!(short.project.active().duration(), 15.);
        let parent = tempfile::tempdir().unwrap();
        let source = parent.path().join("original");
        std::fs::create_dir(&source).unwrap();
        let settings = concat_project::DocumentSettings {
            name: "source".into(), width: 1920, height: 1080, rate_num: 30, rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        for (name, version) in [("forty", &full), ("fifteen", &short)] {
            let path = parent.path().join(name);
            crate::short_project::save(version, &source, &path, settings.clone()).unwrap();
            let file = path.join("concat.json");
            let saved = std::fs::read(&file).unwrap();
            assert!(crate::short_project::save(&short, &source, &path, settings.clone()).is_err());
            assert_eq!(std::fs::read(file).unwrap(), saved);
            let reopened = concat_project::from_document(&serde_json::from_slice(&saved).unwrap()).unwrap();
            assert_eq!(reopened.active().duration(), version.span.end);
            assert_eq!(reopened.active().clip("c1").unwrap().name == "short", name == "fifteen");
        }
        assert!(!source.join("concat.json").exists());
    }

    #[test]
    fn undo_revision_hides_adoption_notice() {
        let project = concat_project::Project::new();
        let mut pane = AiPane {
            notice: "Adopted candidate".to_owned(),
            adoption_revision: Some(7),
            ..AiPane::default()
        };

        assert_eq!(pane.data(7, &project).status.as_str(), "Adopted candidate");
        assert!(pane.data(8, &project).status.is_empty());

        pane.adoption_revision = None;
        pane.notice = "Candidate expired".to_owned();
        assert_eq!(pane.data(8, &project).status.as_str(), "Candidate expired");
    }
}
