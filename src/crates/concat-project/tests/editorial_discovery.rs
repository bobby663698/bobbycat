// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression coverage for local editorial navigation and rules.

use std::sync::Arc;

use concat_project::editorial::{
    ReviewFixKind, ReviewKind, caption_appearance, caption_cut_source, caption_moments,
    chapter_span, review_findings, review_fix, search,
};
use concat_project::model::{Bookmark, BookmarkColor, Clip, ClipKind, TextStyle};
use concat_project::shorts::{Selection, Span, extract};
use concat_project::{Command, Editor, Project};

#[test]
fn caption_rules_limit_cuts_to_one_source_and_preserve_words_when_copying_style() {
    let mut project = interview();
    let timeline = project.active_mut();
    let main = timeline.tracks.last().unwrap().id.clone();
    Arc::make_mut(&mut timeline.clips[0]).track_id = main.clone();
    let source_caption = Clip {
        id: "first-caption".into(),
        track_id: "dialogue".into(),
        kind: ClipKind::Text,
        start: 10.0,
        duration: 2.0,
        text: Some(TextStyle {
            content: "First line".into(),
            color: "#ff0000".into(),
            ..TextStyle::default()
        }),
        ..Clip::default()
    };
    let target_caption = Clip {
        id: "second-caption".into(),
        track_id: "dialogue".into(),
        kind: ClipKind::Text,
        start: 40.0,
        duration: 3.0,
        text: Some(TextStyle {
            content: "Second line".into(),
            color: "#ffffff".into(),
            ..TextStyle::default()
        }),
        ..Clip::default()
    };
    let visual = caption_appearance(&source_caption, &target_caption).unwrap();
    assert_eq!(visual.content, "Second line");
    assert_eq!(visual.color, "#ff0000");
    assert_eq!(
        caption_cut_source(timeline, &[&source_caption, &target_caption]),
        Some(("video", "dialogue".to_owned()))
    );
    let mut locked_look = target_caption.clone();
    locked_look.extra.insert(
        concat_project::commands::CAPTION_STYLE_OVERRIDE_KEY.to_owned(),
        serde_json::Value::Bool(true),
    );
    assert!(caption_appearance(&source_caption, &locked_look).is_none());
    let mut other_track = target_caption.clone();
    other_track.track_id = "other-captions".to_owned();
    assert!(caption_cut_source(timeline, &[&source_caption, &other_track]).is_none());
    let mut beyond_video = target_caption;
    beyond_video.start = 1201.0;
    assert!(caption_cut_source(timeline, &[&source_caption, &beyond_video]).is_none());
}

#[test]
fn review_finds_meaningful_repeats_dense_text_and_abrupt_short_shot_in_context() {
    let mut project = Project::default();
    let timeline = project.active_mut();
    let video_track = timeline.tracks.last().unwrap().id.clone();
    for (id, start, duration) in [
        ("first", 0.0, 4.0),
        ("flash", 4.0, 0.23),
        ("after", 4.23, 8.0),
    ] {
        timeline.clips.push(Arc::new(Clip {
            id: id.to_owned(),
            track_id: video_track.clone(),
            kind: ClipKind::Video,
            start,
            duration,
            ..Clip::default()
        }));
    }
    for (id, start, duration, text) in [
        ("repeat-start", 0.5, 1.0, "This is repeated."),
        ("repeat-end", 1.5, 1.0, "THIS IS REPEATED!"),
        ("dense", 3.0, 0.7, "这行字幕信息量很大需要留足阅读时间"),
        ("first-ok", 6.0, 1.0, "OK"),
        ("second-ok", 7.0, 1.0, "OK"),
    ] {
        timeline.clips.push(Arc::new(Clip {
            id: id.to_owned(),
            track_id: "captions".to_owned(),
            kind: ClipKind::Text,
            start,
            duration,
            text: Some(TextStyle {
                content: text.to_owned(),
                ..TextStyle::default()
            }),
            ..Clip::default()
        }));
    }
    let saved = serde_json::to_vec(&project).unwrap();
    let findings = review_findings(project.active());
    assert_eq!(findings.len(), 3);
    assert_eq!(
        (findings[0].kind, findings[0].clip_id, findings[0].span),
        (
            ReviewKind::RepeatedCaption,
            "repeat-end",
            Span {
                start: 0.5,
                end: 2.5
            }
        )
    );
    assert_eq!(
        (findings[1].kind, findings[1].clip_id),
        (ReviewKind::DenseCaption, "dense")
    );
    assert_eq!(
        (findings[2].kind, findings[2].clip_id),
        (ReviewKind::ShortShot, "flash")
    );
    assert_eq!(serde_json::to_vec(&project).unwrap(), saved);
}

fn review_project() -> Editor {
    let document = serde_json::json!({
        "version": 2,
        "media": [
            {"id":"m1","path":"before.mp4","name":"Before","kind":"video","duration":20.0},
            {"id":"m2","path":"flash.mp4","name":"Flash","kind":"video","duration":1.0},
            {"id":"m3","path":"after.mp4","name":"After","kind":"video","duration":12.0},
            {"id":"m4","path":"master.wav","name":"Master","kind":"audio","duration":10.0}
        ],
        "timelines": [{
            "id": "tl1",
            "name": "Review fixes",
            "tracks": [{"id":"t1"},{"id":"t2"},{"id":"t3"}],
            "clips": [
                {"id":"c1","kind":"video","trackId":"t3","mediaId":"m1","start":0.0,"duration":4.0},
                {"id":"c2","kind":"video","trackId":"t3","mediaId":"m2","start":4.0,"duration":0.25},
                {"id":"c3","kind":"video","trackId":"t3","mediaId":"m3","start":4.25,"duration":5.75},
                {"id":"c4","kind":"audio","trackId":"t2","mediaId":"m4","start":0.0,"duration":10.0},
                {"id":"c5","kind":"text","trackId":"t1","start":0.5,"duration":1.0,
                    "text":{"content":"This line repeats."}},
                {"id":"c6","kind":"text","trackId":"t1","start":1.5,"duration":1.0,
                    "text":{"content":"This line repeats."}},
                {"id":"c7","kind":"text","trackId":"t1","start":5.0,"duration":0.75,
                    "text":{"content":"字幕信息较多需要留出阅读时间"}}
            ]
        }]
    });
    Editor::from_document(&document).unwrap()
}

#[test]
fn review_fixes_preview_actual_edits_and_undo_on_the_same_project() {
    let mut editor = review_project();
    let original = editor.project().clone();
    for (finding_kind, fix_kind) in [
        (ReviewKind::RepeatedCaption, ReviewFixKind::RemoveRepeat),
        (ReviewKind::DenseCaption, ReviewFixKind::ExtendCaption),
        (ReviewKind::ShortShot, ReviewFixKind::ExtendPreviousShot),
    ] {
        let finding = review_findings(editor.project().active())
            .into_iter()
            .find(|finding| finding.kind == finding_kind)
            .unwrap();
        let fix = review_fix(editor.project(), &finding).unwrap();
        assert_eq!(fix.kind, fix_kind);
        let edited = fix.preview(editor.project()).unwrap();
        assert_eq!(editor.project(), &original);
        let timeline = edited.active();
        assert_eq!(timeline.duration(), original.active().duration());
        assert_eq!(timeline.clip("c4"), original.active().clip("c4"));
        assert!(
            !review_findings(timeline)
                .iter()
                .any(|hit| hit.kind == finding_kind)
        );
        match fix_kind {
            ReviewFixKind::RemoveRepeat => {
                assert!(timeline.clip("c6").is_none());
                assert_eq!(timeline.clip("c1"), original.active().clip("c1"));
            }
            ReviewFixKind::ExtendCaption => {
                let before = original.active().clip("c7").unwrap();
                let after = timeline.clip("c7").unwrap();
                assert_eq!(after.start, before.start);
                assert_eq!(after.text, before.text);
                assert!(after.duration > before.duration);
            }
            ReviewFixKind::ExtendPreviousShot => {
                assert!(timeline.clip("c2").is_none());
                assert_eq!(timeline.clip("c1").unwrap().duration, 4.25);
                assert_eq!(timeline.clip("c3"), original.active().clip("c3"));
            }
            ReviewFixKind::ExtendFollowingShot => unreachable!(),
        }
        editor.apply(fix.command).unwrap();
        assert_eq!(editor.project(), &edited);
        assert!(editor.undo());
        assert_eq!(editor.project(), &original);
    }
}

#[test]
fn review_checks_adjacent_source_handles_and_caption_gaps_before_proposing_edits() {
    let mut project = review_project().project().clone();
    project
        .media
        .iter_mut()
        .find(|media| media.id == "m1")
        .unwrap()
        .duration = Some(4.0);
    let timeline = project.active_mut();
    let mut next = Clip::clone(timeline.clip("c7").unwrap());
    next.id = "c8".to_owned();
    next.start = 5.75;
    next.text.as_mut().unwrap().content = "Next caption".to_owned();
    timeline.clips.push(Arc::new(next));
    let findings = review_findings(project.active());
    for kind in [ReviewKind::ShortShot, ReviewKind::DenseCaption] {
        let finding = findings
            .iter()
            .find(|finding| finding.kind == kind)
            .unwrap();
        assert!(review_fix(&project, finding).is_none());
    }

    project.active_mut().clip_mut("c3").unwrap().source_start = 1.0;
    let finding = review_findings(project.active())
        .into_iter()
        .find(|finding| finding.kind == ReviewKind::ShortShot)
        .unwrap();
    let fallback = review_fix(&project, &finding).unwrap();
    assert_eq!(fallback.kind, ReviewFixKind::ExtendFollowingShot);
    let edited = fallback.preview(&project).unwrap();
    let after = edited.active().clip("c3").unwrap();
    assert_eq!(
        (after.start, after.source_start, after.duration),
        (4.0, 0.75, 6.0)
    );
    assert!(edited.active().clip("c2").is_none());
}

fn interview() -> Project {
    let mut project = Project::default();
    let timeline = project.active_mut();
    timeline.clips.push(Arc::new(Clip {
        id: "video".into(),
        kind: ClipKind::Video,
        duration: 1200.0,
        source_start: 30.0,
        ..Clip::default()
    }));
    timeline.clips.push(Arc::new(Clip {
        id: "caption".into(),
        kind: ClipKind::Text,
        start: 602.0,
        duration: 4.0,
        text: Some(TextStyle {
            content: "第二部分\nThe Launch plan was approved".into(),
            ..TextStyle::default()
        }),
        ..Clip::default()
    }));
    for (id, at, label, chapter) in [
        ("opening", 0.0, "开场", true),
        ("detail", 150.0, "Interview launch note", false),
        ("main", 600.0, "重点", true),
        ("closing", 1130.0, "片尾", true),
    ] {
        timeline.bookmarks.push(Bookmark {
            id: id.into(),
            at,
            label: label.into(),
            chapter,
            ..Bookmark::default()
        });
    }
    project
}

#[test]
fn chapters_stop_at_the_next_chapter_or_timeline_end() {
    let project = interview();
    let timeline = project.active();
    for (id, start, end) in [
        ("opening", 0.0, 600.0),
        ("main", 600.0, 1130.0),
        ("closing", 1130.0, 1200.0),
    ] {
        assert_eq!(chapter_span(timeline, id), Some(Span { start, end }));
    }
    assert_eq!(chapter_span(timeline, "detail"), None);
    assert_eq!(chapter_span(timeline, "missing"), None);

    let span = chapter_span(timeline, "main").unwrap();
    let short = extract(&project, &timeline.id, Selection::Range(span)).unwrap();
    let exported = short.project.active();
    assert_eq!(exported.duration(), 530.0);
    assert_eq!(exported.clip("caption").unwrap().start, 2.0);
    assert_eq!(exported.clip("video").unwrap().source_start, 630.0);
    assert_eq!(project.active().duration(), 1200.0);
}

#[test]
fn local_search_finds_marker_and_caption_in_chronological_order() {
    let project = interview();
    let timeline = project.active();
    let hits = search(timeline, " LAUNCH ");
    assert_eq!(hits.len(), 2);
    assert_eq!(
        (hits[0].id, hits[0].at, hits[0].marker),
        ("detail", 150.0, true)
    );
    assert_eq!(
        (hits[1].id, hits[1].at, hits[1].marker),
        ("caption", 602.0, false)
    );
    assert_eq!(hits[1].context, "第二部分\nThe Launch plan was approved");
    assert_eq!(search(timeline, "第二 LAUNCH approved")[0].id, "caption");
    assert!(search(timeline, "launch missing").is_empty());
    assert!(search(timeline, " ").is_empty());
}

#[test]
fn caption_suggestions_keep_original_text_and_leave_the_timeline_unchanged() {
    let mut project = interview();
    let timeline = project.active_mut();
    for (id, track_id, start, duration, content) in [
        (
            "opening-caption",
            "dialogue",
            3.0,
            3.0,
            "本期介绍。\n欢迎观看",
        ),
        ("next-line", "dialogue", 7.0, 4.0, "接着介绍细节"),
        ("later-line", "dialogue", 15.0, 13.0, "展示几个示例"),
        ("outro-caption", "dialogue", 40.0, 2.0, "片尾总结"),
        ("last-line", "dialogue", 43.0, 2.0, "感谢收看"),
        ("unrelated", "titles", 9.0, 3.0, "另一轨上的标题"),
    ] {
        timeline.clips.push(Arc::new(Clip {
            id: id.into(),
            track_id: track_id.into(),
            kind: ClipKind::Text,
            start,
            duration,
            text: Some(TextStyle {
                content: content.into(),
                ..TextStyle::default()
            }),
            ..Clip::default()
        }));
    }
    let original = serde_json::to_vec(&project).unwrap();
    let moments = caption_moments(project.active(), "dialogue");
    assert_eq!(moments.len(), 2);
    assert_eq!(moments[0].source_id, "opening-caption");
    assert_eq!(moments[0].source, "本期介绍。\n欢迎观看");
    assert_eq!(moments[0].title, "本期介绍。");
    assert_eq!(
        moments[0].source_span,
        Span {
            start: 3.0,
            end: 6.0
        }
    );
    assert_eq!(
        moments[0].section,
        Span {
            start: 3.0,
            end: 28.0
        }
    );
    assert_eq!(
        moments[0].highlight,
        Span {
            start: 3.0,
            end: 11.0
        }
    );
    assert_eq!(moments[1].source_id, "outro-caption");
    assert_eq!(
        moments[1].highlight,
        Span {
            start: 40.0,
            end: 45.0
        }
    );
    assert!(caption_moments(project.active(), "titles").is_empty());
    assert_eq!(serde_json::to_vec(&project).unwrap(), original);
}

#[test]
fn color_and_chapter_round_trip_and_one_undo_restores_the_original_marker() {
    let mut editor = Editor::new();
    let id = editor
        .apply(Command::AddBookmark {
            at: 1.0,
            label: "Original".into(),
        })
        .unwrap()
        .created_id
        .unwrap();
    let legacy = serde_json::to_value(&editor.project().active().bookmarks[0]).unwrap();
    assert!(legacy.get("color").is_none());
    assert!(legacy.get("chapter").is_none());
    let defaults: Bookmark = serde_json::from_value(legacy).unwrap();
    assert_eq!(defaults.color, BookmarkColor::Default);
    assert!(!defaults.chapter);

    editor
        .apply(Command::SetBookmarkDetails {
            bookmark_id: id,
            label: " Chapter 1 ".into(),
            color: BookmarkColor::Purple,
            chapter: true,
        })
        .unwrap();
    let saved = serde_json::to_vec(editor.project()).unwrap();
    let reopened: Project = serde_json::from_slice(&saved).unwrap();
    let mark = &reopened.active().bookmarks[0];
    assert_eq!(mark.label, "Chapter 1");
    assert_eq!(mark.color, BookmarkColor::Purple);
    assert!(mark.chapter);
    assert!(editor.undo());
    assert_eq!(&editor.project().active().bookmarks[0], &defaults);
}
