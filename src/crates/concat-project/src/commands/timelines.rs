// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Timelines: the tabs a project holds, their frames, names, order and which one is showing.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use std::collections::HashMap;

use super::*;

/// Applies one of this module's commands. Any other is a routing error.
pub(super) fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
    derivation_rows: Option<&[serde_json::Value]>,
) -> Result<Outcome, CommandError> {
    match command {
        Command::AddTimeline => {
            let id = mint.next("tl");
            let name = next_numbered(
                "Timeline",
                project
                    .timelines
                    .iter()
                    .map(|timeline| timeline.name.clone()),
            );
            let tracks = if project.active().tracks.iter().any(|t| t.role.is_some()) {
                Track::starters(|_| mint.next("t"))
            } else {
                // Keep the existing free-lane layout for older projects.
                (0..4)
                    .map(|_| Track {
                        id: mint.next("t"),
                        ..Track::default()
                    })
                    .collect()
            };
            // Born at the frame of the timeline you were looking at: the
            // likeliest second timeline is another cut of the same picture,
            // and the one that is not is a sheet away from being told so.
            let video = project.active().video;
            // And with its background, for the same reason: a second cut of
            // a vertical edit wants the same bars filled the same way.
            let background = project.active().background.clone();
            // And with the linkage it was set to: it is how the cut edits.
            let linkage = project.active().linkage;
            // And in the scene it was in: the likeliest second timeline is
            // another cut of the scene you were looking at, not a new one.
            let scene = project.active().scene.clone();
            project.timelines.push(Arc::new(Timeline {
                id: id.clone(),
                name,
                video,
                background,
                tracks,
                clips: Vec::new(),
                linkage,
                scene,
                variant_of: None,
                minimum_duration: None,
                bookmarks: Vec::new(),
                extra: Default::default(),
            }));
            project.active_timeline_id = id.clone();
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::DeriveTimeline {
            timeline_id,
            width,
            height,
            name,
        } => {
            let Some(source) = project.timelines.iter().find(|item| item.id == timeline_id) else {
                return Ok(Outcome::default());
            };
            let video = VideoSettings {
                width,
                height,
                ..source.video
            };
            let name = name.trim();
            if !video.is_sane() || name.is_empty() {
                return Ok(Outcome::default());
            }

            let mut copy = (**source).clone();
            // A derived timeline is an independent snapshot of the picture
            // and text the user actually sees. Resolve corrections into the
            // fresh copy before changing its clip IDs; leave the original
            // clips and sparse manual history completely untouched.
            let rows = derivation_rows.unwrap_or_else(|| {
                project.extra.get("overrides").and_then(serde_json::Value::as_array)
                    .map(Vec::as_slice).unwrap_or(&[])
            });
            for row in rows {
                if let Some(at) = row["at"].as_str()
                    && let Some(clip) = copy.clip_mut(at) {
                    crate::overrides::overlay(clip, row);
                }
            }
            let id = mint.next("tl");
            copy.id = id.clone();
            copy.name = name.to_owned();
            copy.video = video;
            copy.variant_of = Some(source.variant_of.clone().unwrap_or_else(|| source.id.clone()));

            let tracks: HashMap<_, _> = copy
                .tracks
                .iter_mut()
                .map(|track| {
                    let new_id = mint.next("t");
                    (std::mem::replace(&mut track.id, new_id.clone()), new_id)
                })
                .collect();
            let clips: HashMap<_, _> = copy
                .clips
                .iter()
                .map(|clip| (clip.id.clone(), mint.next("c")))
                .collect();
            for clip in &mut copy.clips {
                let clip = Arc::make_mut(clip);
                clip.id = clips[&clip.id].clone();
                clip.track_id = tracks[&clip.track_id].clone();
                clip.detached_from = clip
                    .detached_from
                    .as_ref()
                    .and_then(|parent| clips.get(parent))
                    .cloned();
            }
            for bookmark in &mut copy.bookmarks {
                bookmark.id = mint.next("bm");
            }
            crate::bilingual::remap_pairs(&mut copy, &clips);

            project.timelines.push(Arc::new(copy));
            project.active_timeline_id = id.clone();
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::SetTimelineVideo { timeline_id, video } => {
            if !video.is_sane() {
                return Ok(Outcome::default());
            }
            let applied = project
                .timelines
                .iter_mut()
                .find(|timeline| timeline.id == timeline_id)
                .is_some_and(|timeline| assign(&mut Arc::make_mut(timeline).video, video));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetTimelineBackground {
            timeline_id,
            background,
        } => {
            let applied = project
                .timelines
                .iter_mut()
                .find(|timeline| timeline.id == timeline_id)
                .is_some_and(|timeline| {
                    assign(&mut Arc::make_mut(timeline).background, background.tidy())
                });
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetTimelineLinkage { timeline_id, on } => {
            let applied = project
                .timelines
                .iter_mut()
                .find(|timeline| timeline.id == timeline_id)
                .is_some_and(|timeline| assign(&mut Arc::make_mut(timeline).linkage, on));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::RemoveTimeline { timeline_id } => {
            if project.timelines.len() <= 1 {
                return Err(CommandError::LastTimeline);
            }
            let Some(index) = project
                .timelines
                .iter()
                .position(|timeline| timeline.id == timeline_id)
            else {
                return Ok(Outcome::default());
            };
            if project.active_timeline_id == timeline_id {
                let neighbour = if index + 1 < project.timelines.len() {
                    index + 1
                } else {
                    index - 1
                };
                project.active_timeline_id = project.timelines[neighbour].id.clone();
            }
            project.timelines.remove(index);
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RenameTimeline { timeline_id, name } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Ok(Outcome::default());
            }
            let applied = project
                .timelines
                .iter_mut()
                .find(|timeline| timeline.id == timeline_id)
                .is_some_and(|timeline| {
                    assign(&mut Arc::make_mut(timeline).name, trimmed.to_owned())
                });
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SelectTimeline { timeline_id } => {
            // Short-circuiting is right here: an unknown id must not touch
            // the selection at all.
            let applied = project
                .timelines
                .iter()
                .any(|timeline| timeline.id == timeline_id)
                && assign(&mut project.active_timeline_id, timeline_id);
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::MoveTimeline { timeline_id, index } => {
            let Some(from) = project
                .timelines
                .iter()
                .position(|timeline| timeline.id == timeline_id)
            else {
                return Ok(Outcome::default());
            };
            let to = index.min(project.timelines.len() - 1);
            if to == from {
                return Ok(Outcome::default());
            }
            let timeline = project.timelines.remove(from);
            project.timelines.insert(to, timeline);
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::AddScene => {
            let id = mint.next("sc");
            let name = next_numbered(
                "Scene",
                project.scenes.iter().map(|scene| scene.name.clone()),
            );
            project.scenes.push(Scene {
                id: id.clone(),
                name,
                extra: Default::default(),
            });
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::RenameScene { scene_id, name } => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Ok(Outcome::default());
            }
            let Some(scene) = project.scenes.iter_mut().find(|scene| scene.id == scene_id) else {
                return Ok(Outcome::default());
            };
            scene.name = trimmed.to_owned();
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RemoveScene { scene_id } => {
            let Some(index) = project.scenes.iter().position(|scene| scene.id == scene_id) else {
                return Ok(Outcome::default());
            };
            project.scenes.remove(index);
            // The timelines are not deleted with the scene: they go back to
            // ungrouped, which is where they were before it existed. Losing
            // an afternoon's edit to a mis-click on a group heading would be
            // the wrong trade for a command whose name says "remove scene".
            for timeline in &mut project.timelines {
                let timeline = Arc::make_mut(timeline);
                if timeline.scene == scene_id {
                    timeline.scene.clear();
                }
            }
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::MoveTimelineToScene {
            timeline_id,
            scene_id,
        } => {
            // An unknown scene puts the timeline back in the ungrouped pile
            // rather than leaving it pointing at a scene that is not there.
            let target = if project.scenes.iter().any(|scene| scene.id == scene_id) {
                scene_id
            } else {
                String::new()
            };
            let Some(timeline) = project
                .timelines
                .iter_mut()
                .find(|timeline| timeline.id == timeline_id)
            else {
                return Ok(Outcome::default());
            };
            let timeline = Arc::make_mut(timeline);
            if timeline.scene == target {
                return Ok(Outcome::default());
            }
            timeline.scene = target;
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::AddBookmark { at, label } => apply(
            project,
            mint,
            Command::CreateBookmark {
                at,
                label,
                color: BookmarkColor::default(),
                chapter: false,
            },
            derivation_rows,
        ),

        Command::CreateBookmark {
            at,
            label,
            color,
            chapter,
        } => {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                return Ok(Outcome::default());
            }
            let id = mint.next("bm");
            let timeline = project.active_mut();
            let mark = Bookmark {
                id: id.clone(),
                at: at.max(0.0),
                label: trimmed.to_owned(),
                color,
                chapter,
            };
            let index = timeline
                .bookmarks
                .iter()
                .position(|existing| existing.at > mark.at)
                .unwrap_or(timeline.bookmarks.len());
            timeline.bookmarks.insert(index, mark);
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::SetBookmarkDetails {
            bookmark_id,
            label,
            color,
            chapter,
        } => {
            let label = label.trim();
            let Some(mark) = project
                .active_mut()
                .bookmarks
                .iter_mut()
                .find(|mark| mark.id == bookmark_id)
            else {
                return Ok(Outcome::default());
            };
            if label.is_empty()
                || (mark.label == label && mark.color == color && mark.chapter == chapter)
            {
                return Ok(Outcome::default());
            }
            mark.label = label.to_owned();
            mark.color = color;
            mark.chapter = chapter;
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RemoveBookmark { bookmark_id } => {
            let timeline = project.active_mut();
            let Some(index) = timeline
                .bookmarks
                .iter()
                .position(|mark| mark.id == bookmark_id)
            else {
                return Ok(Outcome::default());
            };
            timeline.bookmarks.remove(index);
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RenameBookmark { bookmark_id, label } => {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                return Ok(Outcome::default());
            }
            let timeline = project.active_mut();
            let Some(mark) = timeline
                .bookmarks
                .iter_mut()
                .find(|mark| mark.id == bookmark_id)
            else {
                return Ok(Outcome::default());
            };
            if mark.label == trimmed {
                return Ok(Outcome::default());
            }
            mark.label = trimmed.to_owned();
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}
