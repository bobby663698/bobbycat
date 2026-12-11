// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded evidence sent for a desktop proposal on the active saved timeline.

use std::collections::HashSet;
use std::path::Path;

use concat_project::Project;
use concat_project::model::ClipKind;
use serde_json::{Value, json};

use crate::PreviewError;
use crate::preview::manifest_path;

const MAX_CLIPS: usize = 400;
const MAX_MEDIA: usize = 128;
const MAX_TRACKS: usize = 128;
const MAX_TEXT_ITEMS: usize = 80;
const MAX_MARKERS: usize = 64;
const MAX_TEXT_CHARS: usize = 200;

/// Reads a saved project and only describes the timeline still active on disk.
pub fn active_material_of(folder: &Path, expected_timeline: &str) -> Result<String, PreviewError> {
    let path = manifest_path(folder);
    if !path.is_file() {
        return Err(PreviewError::NoProject(folder.to_path_buf()));
    }
    let text = std::fs::read_to_string(&path)?;
    let document: Value =
        serde_json::from_str(&text).map_err(|_| PreviewError::Unreadable(path.clone()))?;
    let project = concat_project::from_document(&document)
        .filter(|project| project.active().id == expected_timeline)
        .ok_or(PreviewError::Unreadable(path))?;
    Ok(active_material(&project).to_string())
}

/// Whether the active timeline provides text that can ground dialogue requests.
pub fn has_local_text(project: &Project) -> bool {
    project.active().clips.iter().any(|clip| {
        clip.kind == ClipKind::Text
            && clip
                .text
                .as_ref()
                .is_some_and(|text| !text.content.trim().is_empty())
    })
}

/// Describes the active timeline, local text and marks using exact editor IDs
/// and absolute timeline seconds. Media paths, inactive edits and binary media
/// stay local. An absent caption does not become an inferred transcript.
pub fn active_material(project: &Project) -> Value {
    let timeline = project.active();
    let mut ordered_clips: Vec<_> = timeline.clips.iter().collect();
    ordered_clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    let referenced: HashSet<_> = ordered_clips
        .iter()
        .map(|clip| clip.media_id.as_str())
        .collect();

    let mut local_text = Vec::new();
    let mut local_text_count = 0;
    for clip in &ordered_clips {
        if clip.kind == ClipKind::Text
            && let Some(text) = clip.text.as_ref()
            && !text.content.trim().is_empty()
        {
            local_text_count += 1;
            if local_text.len() < MAX_TEXT_ITEMS {
                local_text.push(json!({
                    "clipId": clip.id,
                    "trackId": clip.track_id,
                    "start": clip.start,
                    "end": clip.start + clip.duration,
                    "text": shorten(text.content.trim(), MAX_TEXT_CHARS),
                }));
            }
        }
    }

    let clips: Vec<_> = ordered_clips
        .into_iter()
        .take(MAX_CLIPS)
        .map(|clip| {
            json!({
                "id": clip.id,
                "name": shorten(&clip.name, 96),
                "kind": clip.kind,
                "trackId": clip.track_id,
                "mediaId": clip.media_id,
                "start": clip.start,
                "duration": clip.duration,
                "sourceStart": clip.source_start,
                "speed": clip.speed,
                "offsetX": clip.offset_x,
                "offsetY": clip.offset_y,
                "scale": clip.scale,
                "volume": clip.volume,
                "muted": clip.muted,
            })
        })
        .collect();
    let mut markers: Vec<_> = timeline
        .bookmarks
        .iter()
        .filter(|marker| marker.at.is_finite())
        .collect();
    markers.sort_by(|a, b| a.at.total_cmp(&b.at));
    let marker_count = markers.len();
    let markers: Vec<_> = markers
        .into_iter()
        .take(MAX_MARKERS)
        .map(|marker| {
            json!({
                "id": marker.id, "at": marker.at,
                "label": shorten(&marker.label, 96), "chapter": marker.chapter,
            })
        })
        .collect();
    let tracks: Vec<_> = timeline
        .tracks
        .iter()
        .take(MAX_TRACKS)
        .map(|track| json!({"id": track.id, "visible": track.visible, "muted": track.muted}))
        .collect();
    let media: Vec<_> = project
        .media
        .iter()
        .filter(|item| referenced.contains(item.id.as_str()))
        .chain(
            project
                .media
                .iter()
                .filter(|item| !referenced.contains(item.id.as_str())),
        )
        .take(MAX_MEDIA)
        .map(|item| {
            json!({
                "id": item.id, "name": shorten(&item.name, 96), "kind": item.kind,
                "duration": item.duration, "width": item.width, "height": item.height,
                "hasAudio": item.has_audio, "frameRate": item.frame_rate,
            })
        })
        .collect();
    json!({
        "activeTimelineId": timeline.id,
        "timelines": [{
            "id": timeline.id,
            "name": shorten(&timeline.name, 96),
            "video": timeline.video,
            "trackCount": timeline.tracks.len(),
            "tracks": tracks,
            "clipCount": timeline.clips.len(),
            "clips": clips,
        }],
        "mediaCount": project.media.len(),
        "media": media,
        "materialContext": {
            "timeBase": "activeTimelineSeconds",
            "frameEvidence": "unavailable",
            "sourceAudioEvidence": "unavailable",
            "localTextCount": local_text_count,
            "localText": local_text,
            "markerCount": marker_count,
            "markers": markers,
        },
    })
}

fn shorten(text: &str, limit: usize) -> &str {
    text.char_indices()
        .nth(limit)
        .map_or(text, |(end, _)| &text[..end])
}
