// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The bin and the fonts: what a project can place, before anything is placed.
//!
//! One arm per command, exactly as [`super::apply`] routes them here;
//! everything these arms share lives in the parent module.

use super::*;

/// Whether two bin paths name the same file. Windows reads `\` and `/`
/// alike and ignores case, so there `C:\v\a.mp4` and `c:/v/A.mp4` are one
/// file; elsewhere the paths must match exactly.
pub(super) fn same_path(a: &str, b: &str) -> bool {
    same_path_as(a, b, cfg!(windows))
}

fn same_path_as(a: &str, b: &str, windows: bool) -> bool {
    if a == b {
        return true;
    }
    let fold = |byte: u8| match byte {
        b'\\' => b'/',
        other => other.to_ascii_lowercase(),
    };
    windows && a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| fold(x) == fold(y))
}

/// Applies one of this module's commands. Any other is a routing error.
pub(super) fn apply(
    project: &mut Project,
    mint: &mut IdMint,
    command: Command,
) -> Result<Outcome, CommandError> {
    match command {
        Command::AddMedia { item } => {
            if project
                .media
                .iter()
                .any(|existing| same_path(&existing.path, &item.path))
            {
                return Ok(Outcome::default());
            }
            let id = mint.next("m");
            project.media.push(MediaItem {
                id: id.clone(),
                path: item.path,
                name: item.name,
                duration: item.duration,
                kind: item.kind,
                width: item.width,
                height: item.height,
                frame_rate: item.frame_rate,
                frame_rate_fraction: item.frame_rate_fraction,
                video_codec: item.video_codec,
                audio_codec: item.audio_codec,
                has_audio: item.has_audio,
                audio_tracks: item.audio_tracks,
                origin: item.origin,
                placeholder: false,
                missing: false,
                color_range: None,
                color_space: item.color_space,
                extra: Default::default(),
            });
            Ok(Outcome {
                created_id: Some(id),
                applied: true,
            })
        }

        Command::SetMediaPlaceholder {
            media_id,
            placeholder,
        } => {
            let applied = project
                .media
                .iter_mut()
                .find(|item| item.id == media_id)
                .is_some_and(|item| assign(&mut item.placeholder, placeholder));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::FillSlot { media_id, item } => {
            let media = project
                .media
                .iter_mut()
                .find(|existing| existing.id == media_id)
                .ok_or(CommandError::SlotGone)?;
            if !media.placeholder {
                return Err(CommandError::NotASlot);
            }

            // The slot keeps its id, so every clip that references it keeps
            // working; only the identity behind the id changes.
            media.path = item.path;
            media.name = item.name.clone();
            media.duration = item.duration;
            media.kind = item.kind;
            media.width = item.width;
            media.height = item.height;
            media.frame_rate = item.frame_rate;
            media.frame_rate_fraction = item.frame_rate_fraction;
            media.video_codec = item.video_codec;
            media.audio_codec = item.audio_codec;
            media.has_audio = item.has_audio;
            media.audio_tracks = item.audio_tracks;
            media.color_space = item.color_space;
            media.placeholder = false;
            let kind = match item.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            };

            // Slot timing is the template's: start, duration and speed stay
            // put, which is what keeps cuts on the beat. The in-point resets
            // because it referred to the old footage; a clip shorter than its
            // slot freeze-frames on its last frame downstream, which is the
            // renderer's existing behaviour for a trim past the media's end.
            // All timelines, like RemoveMedia: slots are not per-timeline.
            for timeline in project.timelines.iter_mut() {
                // A timeline with no clip of this media stays the
                // snapshot's.
                if !timeline.clips.iter().any(|clip| clip.media_id == media_id) {
                    continue;
                }
                let timeline = Arc::make_mut(timeline);
                for clip in timeline.clips_where(|clip| clip.media_id == media_id) {
                    {
                        clip.source_start = 0.0;
                        clip.kind = kind;
                        clip.name = item.name.clone();
                        // A stream index named against the old file means
                        // nothing against the new one.
                        clip.audio_stream = None;
                    }
                }
            }
            // Filling always changes the project: the target was a
            // placeholder and is one no longer.
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RemoveMedia { media_id } => {
            // All timelines, not just the active one: a shelved clip whose
            // media is gone would linger as a dead reference.
            let media_count = project.media.len();
            project.media.retain(|item| item.id != media_id);
            let mut applied = project.media.len() != media_count;
            for timeline in project.timelines.iter_mut().map(Arc::make_mut) {
                let clip_count = timeline.clips.len();
                timeline.clips.retain(|clip| clip.media_id != media_id);
                applied |= timeline.clips.len() != clip_count;
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::MoveMedia { media_id, index } => {
            let Some(from) = project
                .media
                .iter()
                .position(|item| item.id == media_id)
            else {
                return Ok(Outcome::default());
            };
            // The index counts the list once the item is out of it: a drop
            // names a slot in what is left, which is what keeps "before
            // this one" and "at the end" one arithmetic.
            let remaining = project.media.len() - 1;
            let to = index.min(remaining);
            if to == from {
                return Ok(Outcome::default());
            }
            let item = project.media.remove(from);
            project.media.insert(to, item);
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::AddFont { family, path } => {
            if project.fonts.iter().any(|font| font.path == path) {
                return Ok(Outcome::default());
            }
            project.fonts.push(CustomFont { family, path });
            Ok(Outcome {
                created_id: None,
                applied: true,
            })
        }

        Command::RemoveFont { family } => {
            // Clips keep the family name: the face may come back when the
            // file does.
            let font_count = project.fonts.len();
            project.fonts.retain(|font| font.family != family);
            let applied = project.fonts.len() != font_count;
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::UpdateMediaPath { media_id, new_path } => {
            let applied = project
                .media
                .iter_mut()
                .find(|item| item.id == media_id)
                .is_some_and(|item| assign(&mut item.path, new_path));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetMediaMissing { media_id, missing } => {
            let applied = project
                .media
                .iter_mut()
                .find(|item| item.id == media_id)
                .is_some_and(|item| assign(&mut item.missing, missing));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetMediaOrganization {
            media_id,
            favorite,
            tags,
        } => {
            let Some(item) = project.media.iter_mut().find(|item| item.id == media_id) else {
                return Ok(Outcome::default());
            };
            let mut applied = false;
            if let Some(favorite) = favorite
                && item.is_favorite() != favorite
            {
                if favorite {
                    item.extra.insert(
                        MediaItem::FAVORITE_KEY.to_owned(),
                        serde_json::Value::Bool(true),
                    );
                } else {
                    item.extra.remove(MediaItem::FAVORITE_KEY);
                }
                applied = true;
            }
            if let Some(tags) = tags {
                let mut unique = std::collections::HashSet::new();
                let tags: Vec<_> = tags
                    .iter()
                    .map(|tag| tag.trim())
                    .filter(|tag| !tag.is_empty() && unique.insert(tag.to_lowercase()))
                    .collect();
                if item.tags().ne(tags.iter().copied()) {
                    if tags.is_empty() {
                        item.extra.remove(MediaItem::TAGS_KEY);
                    } else {
                        item.extra
                            .insert(MediaItem::TAGS_KEY.to_owned(), serde_json::json!(tags));
                    }
                    applied = true;
                }
            }
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        Command::SetMediaColorRange { media_id, range } => {
            let applied = project
                .media
                .iter_mut()
                .find(|item| item.id == media_id)
                .is_some_and(|item| assign(&mut item.color_range, range));
            Ok(Outcome {
                created_id: None,
                applied,
            })
        }

        _ => unreachable!("commands::apply routes only this module's commands here"),
    }
}

#[cfg(test)]
mod tests {
    use super::same_path_as;

    #[test]
    fn windows_reads_either_slash_and_ignores_case() {
        assert!(same_path_as(r"C:\v\a.mp4", "c:/v/A.mp4", true));
        assert!(!same_path_as(r"C:\v\a.mp4", r"C:\v\b.mp4", true));
        assert!(!same_path_as(r"C:\v\a.mp4", r"C:\v\a.mp4.bak", true));
    }

    #[test]
    fn elsewhere_a_path_matches_only_itself() {
        assert!(same_path_as("/v/a.mp4", "/v/a.mp4", false));
        assert!(!same_path_as(r"/v/a\b.mp4", "/v/a/b.mp4", false));
        assert!(!same_path_as("/v/a.mp4", "/v/A.mp4", false));
    }
}
