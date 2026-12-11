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

impl AiPane {
    /// The pane's state, as Slint reads it.
    pub fn data(&self, revision: u64, project: &concat_project::Project) -> AiData {
        let material_status = if !self.open {
            String::new()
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
            AiMsg::PromptEdited(text) => self.prompt = text,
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
            AiMsg::Discard(index) => {
                if let Some(session) = &mut self.session {
                    let _ = session.discard(index);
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
        let endpoint = match concat_agent::Config::load() {
            Ok(config) => config.active_endpoint().cloned(),
            Err(_) => None,
        };
        let Some(endpoint) = endpoint else {
            self.adoption_revision = None;
            self.notice = t("ai.noEndpoint");
            return;
        };
        // The document on disk, not the one in memory: a prompt built from
        // unsaved state names ids the file does not hold, and an id the
        // project does not hold is the silent no-op this pipeline exists to
        // avoid.
        let Ok(timeline) = concat_autoedit::active_material_of(Path::new(&path), &studio.timeline().id) else {
            self.adoption_revision = None;
            self.notice = t("ai.noProject");
            return;
        };
        let brief = Brief {
            goal: self.prompt.clone(),
            recipe: self.recipe.clone(),
            ..Brief::default()
        };
        let mut session = Session::new(endpoint, brief, timeline);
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

    fn preview(&mut self, index: usize, studio: &mut Studio) {
        studio.flush_commit();
        if self.proposal_revision != Some(studio.edit_revision()) {
            self.session = None;
            self.adoption_revision = None;
            self.notice = t("ai.proposalExpired");
            return;
        }
        let Some(session) = &self.session else { return };
        let Stage::Ready(list) = session.stage() else {
            return;
        };
        let Some(offer) = list.get(index) else { return };
        let Verdict::Clean(attempt) = &offer.verdict else {
            return;
        };
        let name = tf("ai.previewName", &[&offer.candidate.title]);
        if let Some(project) = concat_project::from_document(attempt.diff.document())
            && studio.preview_scratch(&project, name)
        {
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
        let before = studio.edit_revision();
        studio.apply(Command::Batch { commands });
        if studio.edit_revision() != before {
            self.session = None;
            self.proposal_revision = None;
            self.notice = tf("ai.adopted", &[&title]);
            self.adoption_revision = Some(studio.edit_revision());
        }
    }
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
    fn undo_revision_hides_adoption_notice() {
        let mut pane = AiPane {
            notice: "Adopted candidate".to_owned(),
            adoption_revision: Some(7),
            ..AiPane::default()
        };

        assert_eq!(pane.data(7).status.as_str(), "Adopted candidate");
        assert!(pane.data(8).status.is_empty());

        pane.adoption_revision = None;
        pane.notice = "Candidate expired".to_owned();
        assert_eq!(pane.data(8).status.as_str(), "Candidate expired");
    }
}
