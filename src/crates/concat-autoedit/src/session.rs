// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! One conversation with a model, as a state a window can draw.
//!
//! The pieces already exist and each is tested on its own: [`crate::agent`]
//! asks and parses, [`crate::commit`] tries a candidate on a copy and adopts
//! it. What none of them owns is the *order* - ask, try each answer, offer
//! what survived, adopt the one chosen - and that order is where the two
//! failures that matter live:
//!
//! - a model that reports a gap instead of answering,
//! - a candidate whose commands changed nothing.
//!
//! Both are ordinary outcomes, not errors, and a window that draws them as
//! errors teaches the person to ignore errors. So they are stages here, and
//! the caller switches on the stage rather than on a `Result`.
//!
//! Nothing here knows about a window, a thread or a pixel: [`Session::ask`]
//! blocks, so the caller owns the thread. That is what makes the whole thing
//! testable against a stub endpoint on loopback.

use crate::ProposeError;
use crate::candidate::Candidate;
use crate::commit::{self, Rejection, Verdict};
use crate::director::{Brief, ParseError};
use crate::preview::{Diff, PreviewError};
use concat_agent::Endpoint;
use std::path::Path;

/// Where a conversation stands.
pub enum Stage {
    /// Nothing asked yet, or the last round was cleared.
    Idle,
    /// The model's answer, tried on a copy of the project.
    ///
    /// Every candidate that came back is here, including the ones that came
    /// to nothing: a person may still want to know they were proposed.
    Ready(Vec<Offered>),
    /// The model reported missing material instead of proposing a cut.
    ///
    /// This is an answer. It carries the model's own words about the gap and
    /// is shown as text, not as a failure.
    Blocked(String),
    /// The call or the parse failed: no endpoint, a wrong key, a reply that
    /// was not candidates.
    Failed(String),
}

/// One candidate and what it came to on the copy.
pub struct Offered {
    /// What the model proposed.
    pub candidate: Candidate,
    /// Whether it may be adopted, came to nothing, or was refused.
    pub verdict: Verdict,
}

/// Why a session could not do what was asked of it.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// `adopt` while nothing is being offered.
    #[error("nothing is being offered")]
    NoOffer,
    /// An index past the end of the offer.
    #[error("no candidate {0}")]
    NoSuchCandidate(usize),
    /// The project could not be copied or written.
    #[error("{0}")]
    Preview(#[from] PreviewError),
}

/// One conversation: the ask, the answers, and the one that is taken.
pub struct Session {
    endpoint: Option<Endpoint>,
    brief: Brief,
    timeline: String,
    stage: Stage,
}

impl Session {
    /// A conversation that has asked nothing yet.
    pub fn new(endpoint: Endpoint, brief: Brief, timeline: impl Into<String>) -> Self {
        Self {
            endpoint: Some(endpoint),
            brief,
            timeline: timeline.into(),
            stage: Stage::Idle,
        }
    }

    /// Both offers start at the same saved revision, never from each other's output.
    pub(crate) fn compare(path: &Path, pair: [&serde_json::Value; 2]) -> Option<Self> {
        let mut offers = Vec::with_capacity(2);
        for item in pair {
            let Stage::Ready(mut one) = script_stage(path, &item.to_string()) else {
                return None;
            };
            offers.append(&mut one);
        }
        let mut session = Self::script(String::new());
        session.stage = Stage::Ready(offers);
        (session.adoptable() == 2).then_some(session)
    }

    pub(crate) fn checked_cut(path: &Path, candidate: Candidate) -> Self {
        let mut session = Self::script(String::new());
        session.stage = candidate_stage(path, candidate);
        session
    }

    /// A single local candidate, never sent to a model. Parsing and copy
    /// validation run on the same worker as an ordinary round.
    pub fn script(json: String) -> Self {
        Self {
            endpoint: None,
            brief: Brief {
                goal: json,
                ..Brief::default()
            },
            timeline: String::new(),
            stage: Stage::Idle,
        }
    }

    /// Where it stands.
    pub fn stage(&self) -> &Stage {
        &self.stage
    }

    /// Replaces the timeline the next question is asked about.
    ///
    /// The document moves while a person edits; asking about the one read
    /// when the session opened would name ids that no longer exist, and an
    /// id that does not exist is the silent no-op this whole pipeline is
    /// built around.
    pub fn set_timeline(&mut self, timeline: impl Into<String>) {
        self.timeline = timeline.into();
    }

    /// Asks the model and tries every answer on a copy of `project`.
    ///
    /// Blocks for as long as the endpoint takes. Returns the stage it ended
    /// in, which is also what [`Session::stage`] holds afterwards.
    pub fn ask(&mut self, project: &Path) -> &Stage {
        let Some(endpoint) = &self.endpoint else {
            self.stage = script_stage(project, &self.brief.goal);
            return &self.stage;
        };
        self.stage = match crate::agent::propose(endpoint, &self.brief, &self.timeline) {
            Ok(candidates) if candidates.is_empty() => {
                Stage::Failed("the model proposed no candidates".to_owned())
            }
            Ok(candidates) => {
                let mut offered = Vec::with_capacity(candidates.len());
                for candidate in candidates {
                    match commit::check(project, &candidate) {
                        Ok(verdict) => offered.push(Offered { candidate, verdict }),
                        // A project that cannot be copied is not one
                        // candidate's problem: the whole round fails.
                        Err(error) => {
                            return {
                                self.stage = Stage::Failed(error.to_string());
                                &self.stage
                            };
                        }
                    }
                }
                Stage::Ready(offered)
            }
            Err(ProposeError::Reply(ParseError::Blocked(gap))) => Stage::Blocked(gap),
            Err(other) => Stage::Failed(other.to_string()),
        };
        &self.stage
    }

    /// Adopts the candidate at `index`, if it is one that may be adopted.
    ///
    /// Returns the diff when something was written, and `None` when the
    /// candidate was not clean - an inert or refused candidate is not a
    /// write, and saying it was would be the lie this pipeline exists to
    /// avoid. The adopted candidate is taken out of the offer; the rest stay,
    /// because a person comparing two cuts usually takes one and discards
    /// the others afterwards.
    pub fn adopt(&mut self, project: &Path, index: usize) -> Result<Option<Diff>, SessionError> {
        let Stage::Ready(offered) = &mut self.stage else {
            return Err(SessionError::NoOffer);
        };
        let Some(one) = offered.get(index) else {
            return Err(SessionError::NoSuchCandidate(index));
        };
        if !matches!(one.verdict, Verdict::Clean(_)) {
            return Ok(None);
        }
        let diff = commit::adopt(project, &one.candidate)?;
        offered.remove(index);
        Ok(diff)
    }

    /// Drops one candidate without adopting it.
    pub fn discard(&mut self, index: usize) -> Result<(), SessionError> {
        let Stage::Ready(offered) = &mut self.stage else {
            return Err(SessionError::NoOffer);
        };
        if index >= offered.len() {
            return Err(SessionError::NoSuchCandidate(index));
        }
        offered.remove(index);
        Ok(())
    }

    /// How many candidates may be adopted right now.
    pub fn adoptable(&self) -> usize {
        match &self.stage {
            Stage::Ready(offered) => offered
                .iter()
                .filter(|one| matches!(one.verdict, Verdict::Clean(_)))
                .count(),
            _ => 0,
        }
    }

    /// The refusal a candidate carries, when it was refused before it could
    /// be a cut - what a window shows beside it.
    pub fn refusal(&self, index: usize) -> Option<&Rejection> {
        match &self.stage {
            Stage::Ready(offered) => match &offered.get(index)?.verdict {
                Verdict::Rejected(rejection) => Some(rejection),
                _ => None,
            },
            _ => None,
        }
    }

    /// Forgets the offer, keeping the endpoint and the brief.
    pub fn clear(&mut self) {
        self.stage = Stage::Idle;
    }
}

/// Stable error for the host to localise without echoing the pasted JSON.
pub const INVALID_SCRIPT: &str = "Invalid local edit script";

fn script_stage(project: &Path, text: &str) -> Stage {
    let invalid = || Stage::Failed(INVALID_SCRIPT.to_owned());
    let Ok(candidate) = serde_json::from_str::<Candidate>(text.trim()) else {
        return invalid();
    };
    candidate_stage(project, candidate)
}

fn candidate_stage(project: &Path, candidate: Candidate) -> Stage {
    let invalid = || Stage::Failed(INVALID_SCRIPT.to_owned());
    if candidate.id.trim().is_empty()
        || candidate.title.trim().is_empty()
        || candidate.is_empty()
        || candidate.commands.iter().any(|command| {
            matches!(command, concat_project::Command::Batch { .. })
                || crate::delivery::invalid_tint(command)
        })
    {
        return invalid();
    }
    // A single no-op (for example, a stale clip id) must not turn the
    // remainder of a pasted script into an apparently valid partial edit.
    let verdict = match commit::check(project, &candidate) {
        Ok(Verdict::Clean(attempt)) if attempt.applied.contains(&false) => return invalid(),
        Ok(verdict) => verdict,
        Err(error) => return Stage::Failed(error.to_string()),
    };
    Stage::Ready(vec![Offered { candidate, verdict }])
}
