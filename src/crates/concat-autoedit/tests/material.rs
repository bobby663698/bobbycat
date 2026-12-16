// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scoped desktop proposal evidence, with no model or network use.

use std::sync::Arc;

use concat_autoedit::{Brief, active_material, has_local_text, prompt};
use concat_project::Project;
use concat_project::model::{Bookmark, Clip, ClipKind, TextStyle, Timeline};
use serde_json::Value;

#[test]
fn only_active_timed_text_and_markers_are_available_and_transcript_is_never_inferred() {
    let mut project = Project::default();
    Arc::make_mut(&mut project.timelines[0]).name = "Current timeline".into();
    let active = project.active_mut();
    active.bookmarks.push(Bookmark {
        id: "bm1".into(),
        at: 5.5,
        label: "Turning point".into(),
        chapter: true,
        ..Bookmark::default()
    });
    let second = Timeline {
        id: "tl2".into(),
        name: "Separate private timeline".into(),
        clips: vec![Arc::new(Clip {
            id: "c88".into(),
            kind: ClipKind::Text,
            text: Some(TextStyle {
                content: "A different private subtitle".into(),
                ..TextStyle::default()
            }),
            ..Clip::default()
        })],
        ..Timeline::default()
    };
    project.timelines.push(Arc::new(second));
    assert!(!has_local_text(&project));

    let missing = active_material(&project);
    assert_eq!(
        missing["materialContext"]["localText"],
        Value::Array(vec![])
    );
    assert_eq!(
        missing["materialContext"]["sourceAudioEvidence"],
        "unavailable"
    );
    assert_eq!(missing["materialContext"]["frameEvidence"], "unavailable");
    assert_eq!(missing["materialContext"]["markers"][0]["at"], 5.5);
    assert!(!missing.to_string().contains("Separate private timeline"));

    let active = project.active_mut();
    active.clips.push(Arc::new(Clip {
        id: "c1".into(),
        track_id: "t2".into(),
        kind: ClipKind::Text,
        start: 1.25,
        duration: 2.5,
        text: Some(TextStyle {
            content: "请保留这句台词。".into(),
            ..TextStyle::default()
        }),
        ..Clip::default()
    }));
    assert!(has_local_text(&project));
    let before = serde_json::to_vec(&project).unwrap();
    let material = active_material(&project);
    let cue = &material["materialContext"]["localText"][0];
    assert_eq!(cue["clipId"], "c1");
    assert_eq!(cue["trackId"], "t2");
    assert_eq!(cue["start"], 1.25);
    assert_eq!(cue["end"], 3.75);
    assert_eq!(cue["text"], "请保留这句台词。");
    let message = prompt(&Brief::default(), &material.to_string());
    assert!(message.contains("local captions or SRT"));
    assert!(message.contains("without evaluating the shot"));
    assert!(!message.contains("A different private subtitle"));
    assert_eq!(serde_json::to_vec(&project).unwrap(), before);
}

#[test]
fn known_media_are_referenced_by_id_and_name_without_their_file_paths() {
    let document: Value = serde_json::from_str(include_str!(
        "../../concat-project/tests/fixtures/minimal-project.json"
    ))
    .unwrap();
    let project = concat_project::from_document(&document).unwrap();
    let material = active_material(&project);
    assert_eq!(material["media"][0]["id"], "m1");
    assert_eq!(material["media"][0]["name"], "fixture-picture.mp4");
    assert!(material["media"][0].get("path").is_none());
    assert!(!material.to_string().contains("media/fixture-picture.mp4"));
}

#[test]
fn caption_context_remains_bounded_and_unicode_stays_valid() {
    let mut project = Project::default();
    let timeline = project.active_mut();
    for index in 0..100 {
        timeline.clips.push(Arc::new(Clip {
            id: format!("c{index}"),
            kind: ClipKind::Text,
            start: index as f64,
            duration: 0.75,
            text: Some(TextStyle {
                content: "字".repeat(215),
                ..TextStyle::default()
            }),
            ..Clip::default()
        }));
    }
    let material = active_material(&project);
    let context = &material["materialContext"];
    assert_eq!(context["localTextCount"], 100);
    assert_eq!(context["localText"].as_array().unwrap().len(), 80);
    assert_eq!(context["localText"][79]["start"], 79.0);
    assert_eq!(
        context["localText"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        200
    );
}

#[test]
fn manual_rows_in_ai_context_use_effective_values_and_only_the_active_timeline() {
    let mut project = Project::default();
    project.active_mut().clips.push(Arc::new(Clip {
        id: "c1".into(),
        kind: ClipKind::Text,
        text: Some(TextStyle {
            content: "原文".into(),
            ..Default::default()
        }),
        ..Default::default()
    }));
    project.extra.insert("overrides".into(),serde_json::json!([
        {"at":"c1","text":"手改可见","style":{"color":"#334455","privatePath":"never send this path"}},
        {"at":"c88","text":"never send this orphan"}
    ]));
    let material = active_material(&project);
    assert_eq!(
        material["materialContext"]["localText"][0]["text"],
        "手改可见"
    );
    assert_eq!(material["overrides"][0]["at"], "c1");
    assert_eq!(material["overrides"][0]["style"]["color"], "#334455");
    assert!(!material.to_string().contains("never send"));
    assert_eq!(
        project
            .active()
            .clip("c1")
            .unwrap()
            .text
            .as_ref()
            .unwrap()
            .content,
        "原文"
    );
}
