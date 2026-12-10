// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Placement of reusable design clips. A design always adds its own lanes.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::model::{Background, Clip, Project, Track};

use super::{Command, CommandError, IdMint, NewMedia, Outcome};

/// One portable clip in a reusable design, together with its file references.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesignClip {
    /// Clip state, whose start is relative to the start of the design.
    pub clip: Clip,
    /// Its original layer, ordered bottom first.
    pub layer: usize,
    /// Normal source media, when the clip plays a file.
    pub media: Option<NewMedia>,
    /// The clip background's image, when it uses one.
    pub background: Option<NewMedia>,
}

pub(super) fn insert(
    project: &mut Project,
    mint: &mut IdMint,
    clips: Vec<DesignClip>,
    start: f64,
) -> Result<Outcome, CommandError> {
    // This edit can also be used on its own, so stage media and lanes before
    // touching the live project, just as a normal batch does.
    let mut staged = project.clone();
    let mut staged_mint = mint.clone();
    let mut lanes = BTreeMap::new();
    for layer in clips.iter().map(|entry| entry.layer) {
        lanes.entry(layer).or_insert_with(String::new);
    }
    for lane in lanes.values_mut() {
        *lane = staged_mint.next("t");
        staged.active_mut().tracks.push(Track {
            id: lane.clone(),
            ..Track::default()
        });
    }

    let mut created_id = None;
    for DesignClip {
        mut clip,
        layer,
        media,
        background,
    } in clips
    {
        clip.media_id = match media {
            Some(item) => import(&mut staged, &mut staged_mint, item)?,
            None => String::new(),
        };
        if let Some(image) = background {
            clip.background = Some(Background::Image {
                media_id: import(&mut staged, &mut staged_mint, image)?,
            });
        }
        clip.id = staged_mint.next("c");
        clip.track_id.clone_from(&lanes[&layer]);
        clip.start += start;
        let clip = clip.tidy();
        created_id = Some(clip.id.clone());
        staged.active_mut().clips.push(Arc::new(clip));
    }

    let applied = created_id.is_some();
    if applied {
        *project = staged;
        *mint = staged_mint;
    }
    Ok(Outcome {
        created_id,
        applied,
    })
}

fn import(
    project: &mut Project,
    mint: &mut IdMint,
    item: NewMedia,
) -> Result<String, CommandError> {
    if let Some(existing) = project.media.iter().find(|media| media.path == item.path) {
        return Ok(existing.id.clone());
    }
    super::media::apply(project, mint, Command::AddMedia { item })?
        .created_id
        .ok_or(CommandError::MediaGone)
}
