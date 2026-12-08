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

use concat_autoedit::{Brief, Offered, Recipe, Session, Stage, Verdict};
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
}

impl AiPane {
    /// The pane's state, as Slint reads it.
    pub fn data(&self, revision: u64) -> AiData {
        let mut stage = 0;
        let mut status = if self.adoption_revision.is_none_or(|adopted| adopted == revision) {
            self.notice.clone()
        } else {
            String::new()
        };
        let mut offers = Vec::new();
        if let Some(session) = &self.session {
            match session.stage() {
                Stage::Ready(list) => {
                    stage = 1;
                    offers = list.iter().map(offer_of).collect();
                }
                Stage::Blocked(gap) => {
                    stage = 2;
                    status = gap.clone();
                }
                Stage::Failed(why) => {
                    stage = 3;
                    status = why.clone();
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
            prompt: self.prompt.as_str().into(),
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
            stage,
            status: status.as_str().into(),
            offers: ModelRc::new(VecModel::from(offers)),
        }
    }

    /// Handles one message.
    pub fn update(&mut self, msg: AiMsg, studio: &mut Studio) {
        match msg {
            AiMsg::Open => {
                self.open = true;
                self.adoption_revision = None;
                self.notice.clear();
            }
            AiMsg::Close => self.open = false,
            AiMsg::PromptEdited(text) => self.prompt = text,
            AiMsg::RecipePicked(name) => {
                self.recipe = if name.is_empty() {
                    None
                } else {
                    Recipe::builtin().into_iter().find(|one| one.name == name)
                };
            }
            AiMsg::Ask => self.ask(studio),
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
        let Ok(timeline) = concat_autoedit::timeline_of(Path::new(&path)) else {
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

/// One candidate, as the sheet draws it.
fn offer_of(one: &Offered) -> AiOffer {
    let (state, changes, adoptable, note) = match &one.verdict {
        Verdict::Clean(attempt) => {
            let count = attempt.diff.notes.len();
            (0, tf("ai.changes", &[&count]), true, String::new())
        }
        Verdict::Inert(_) => (1, t("ai.noChange"), false, t("ai.inert")),
        Verdict::Rejected(rejection) => (2, t("ai.noChange"), false, rejection.why.clone()),
    };
    AiOffer {
        id: at_most(&one.candidate.id),
        title: at_most(&one.candidate.title),
        rationale: at_most(&one.candidate.rationale),
        changes: changes.into(),
        details: match &one.verdict {
            Verdict::Clean(attempt) => attempt.diff.notes.join("\n").into(),
            _ => SharedString::default(),
        },
        state,
        note: at_most(&note),
        adoptable,
    }
}

/// A string Slint can hold, cut if it is absurdly long rather than refused.
fn at_most(text: &str) -> SharedString {
    SharedString::from(text.chars().take(400).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::AiPane;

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
