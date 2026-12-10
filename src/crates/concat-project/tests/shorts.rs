// SPDX-License-Identifier: AGPL-3.0-or-later

//! A short takes its own timeline, with subtitles, and leaves the editor alone.

use concat_project::shorts::{Selection, ShortError, Span, extract};
use concat_project::{Command, DocumentSettings, Editor, srt};

fn fixture() -> Editor {
    Editor::from_document(
        &serde_json::from_str(include_str!("fixtures/minimal-project.json")).unwrap(),
    )
    .unwrap()
}

#[test]
fn boundary_clips_rebase_and_keep_overlapping_subtitles() {
    let mut editor = fixture();
    let id = editor
        .apply(Command::AddTextClip {
            track_id: Some("t2".into()),
            above: false,
            start: 2.5,
            duration: Some(1.5),
            offset_y: None,
            style: Some(concat_project::model::TextStyle {
                content: "A title at the right edge".into(),
                ..Default::default()
            }),
        })
        .unwrap()
        .created_id
        .unwrap();
    let before = editor.project().clone();
    let short = extract(
        editor.project(),
        "tl1",
        Selection::Range(Span {
            start: 1.0,
            end: 3.0,
        }),
    )
    .unwrap();
    assert_eq!(editor.project(), &before);
    assert!(editor.undo());
    let timeline = short.project.active();
    let picture = timeline.clip("c1").unwrap();
    assert_eq!(
        (picture.start, picture.duration, picture.source_start),
        (0.0, 2.0, 1.0)
    );
    let first = timeline.clip("c2").unwrap();
    assert_eq!((first.start, first.duration), (0.0, 1.5));
    let next = timeline.clip(&id).unwrap();
    assert_eq!((next.start, next.duration), (1.5, 0.5));
    assert_eq!(
        srt::title_cues(timeline, Some("t2")).last().unwrap().text,
        "A title at the right edge"
    );
    let doc = concat_project::to_document(
        &DocumentSettings {
            name: "Short".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        },
        &short.project,
    );
    let reopened = Editor::from_document(&doc).unwrap();
    assert_eq!(
        srt::title_cues(reopened.project().active(), Some("t2")),
        srt::title_cues(timeline, Some("t2"))
    );
}

#[test]
fn clip_and_bookmark_selections_resolve_to_explicit_ranges() {
    let mut editor = fixture();
    let mut mark = |at| {
        editor
            .apply(Command::AddBookmark {
                at,
                label: "Mark".into(),
            })
            .unwrap()
            .created_id
            .unwrap()
    };
    let a = mark(0.5);
    let b = mark(2.0);
    let short = extract(
        editor.project(),
        "tl1",
        Selection::Bookmarks { start: &a, end: &b },
    )
    .unwrap();
    assert_eq!(
        short.span,
        Span {
            start: 0.5,
            end: 2.0
        }
    );
    assert_eq!(short.project.active().bookmarks.len(), 1);
    assert_eq!(short.project.active().bookmarks[0].at, 0.0);
    let short = extract(editor.project(), "tl1", Selection::Clips(&["c2".into()])).unwrap();
    assert_eq!(
        short.span,
        Span {
            start: 0.0,
            end: 2.5
        }
    );
    assert!(short.project.active().clip("c1").is_some());
    assert!(matches!(
        extract(
            editor.project(),
            "tl1",
            Selection::Clips(&["missing".into()])
        ),
        Err(ShortError::MissingSelection)
    ));
    assert!(matches!(
        extract(
            editor.project(),
            "tl1",
            Selection::Range(Span {
                start: 2.0,
                end: 1.0
            })
        ),
        Err(ShortError::InvalidSpan)
    ));
}

#[test]
fn caption_highlight_tokens_follow_the_cropped_clock() {
    use concat_project::{caption_timing::CaptionHighlight, model::TextStyle};
    let mut editor = Editor::new();
    let id = editor
        .apply(Command::AddTextClip {
            track_id: None,
            above: true,
            start: 0.0,
            duration: Some(4.0),
            offset_y: None,
            style: Some(TextStyle {
                content: "one two".into(),
                highlight: Some(CaptionHighlight::estimate("one two", 4.0)),
                ..Default::default()
            }),
        })
        .unwrap()
        .created_id
        .unwrap();
    let timeline_id = &editor.project().active().id;
    let short = extract(
        editor.project(),
        timeline_id,
        Selection::Range(Span {
            start: 1.0,
            end: 3.0,
        }),
    )
    .unwrap();
    let clip = short.project.active().clip(&id).unwrap();
    let style = clip.text.as_ref().unwrap();
    assert_eq!(style.content, "one two");
    let tokens = &style.highlight.as_ref().unwrap().tokens;
    assert_eq!(tokens.len(), 2);
    assert_eq!((tokens[0].start, tokens[0].stop), (0.0, 1.0));
    assert_eq!((tokens[1].start, tokens[1].stop), (1.0, 2.0));
    assert!(matches!(
        extract(
            editor.project(),
            timeline_id,
            Selection::Range(Span {
                start: 3.99,
                end: 4.0
            })
        ),
        Err(ShortError::TooShort(_))
    ));
}

#[test]
fn fractional_caption_edge_remains_valid_for_the_title_painter() {
    use concat_project::{
        caption_timing::{CaptionHighlight, highlighted_style},
        model::TextStyle,
    };

    let mut editor = Editor::new();
    let id = editor
        .apply(Command::AddTextClip {
            track_id: None,
            above: true,
            start: 0.1,
            duration: Some(1.0),
            offset_y: None,
            style: Some(TextStyle {
                content: "one".into(),
                highlight: Some(CaptionHighlight::estimate("one", 1.0)),
                ..Default::default()
            }),
        })
        .unwrap()
        .created_id
        .unwrap();
    let short = extract(
        editor.project(),
        &editor.project().active().id,
        Selection::Range(Span {
            start: 0.2,
            end: 0.4,
        }),
    )
    .unwrap();
    let clip = short.project.active().clip(&id).unwrap();
    let style = clip.text.as_ref().unwrap();
    assert_eq!(
        style.highlight.as_ref().unwrap().tokens[0].stop,
        clip.duration
    );
    assert!(highlighted_style(style, 0.1, clip.duration).is_some());
}

#[test]
fn cropped_mask_matches_source_and_cropped_motion_edges_do_not_replay() {
    use concat_project::model::{ClipMotion, ClipMove, KeyEase, Mask, MaskShape};
    use std::sync::Arc;

    let mut project = fixture().project().clone();
    let timeline = Arc::make_mut(&mut project.timelines[0]);
    let clip = timeline.clip_mut("c1").unwrap();
    let mut mask = Mask::of("tracked", "Tracked", MaskShape::Circle);
    mask.set_key("x", 0.0, -0.5, KeyEase::LINEAR);
    mask.set_key("x", 0.5, 0.0, KeyEase::LINEAR);
    mask.set_key("x", 1.0, 0.5, KeyEase::LINEAR);
    clip.masks.push(mask);
    let fade = ClipMove {
        kind: "fade".into(),
        seconds: 0.5,
    };
    clip.motion = Some(ClipMotion {
        enter: Some(fade.clone()),
        exit: Some(fade),
        cycle: None,
    });
    let original = clip.clone();
    let short = extract(
        &project,
        "tl1",
        Selection::Range(Span {
            start: 1.0,
            end: 3.0,
        }),
    )
    .unwrap();
    let clip = short.project.active().clip("c1").unwrap();
    assert!(clip.motion.is_none());
    for fraction in [0.0, 0.2, 0.5, 0.8, 1.0] {
        let old_fraction = (1.0 + fraction * clip.duration) / original.duration;
        assert!(
            (clip.masks[0].value_at("x", fraction) - original.masks[0].value_at("x", old_fraction))
                .abs()
                < 1e-10
        );
    }
    let head = extract(
        &project,
        "tl1",
        Selection::Range(Span {
            start: 0.0,
            end: 3.0,
        }),
    )
    .unwrap();
    let motion = head
        .project
        .active()
        .clip("c1")
        .unwrap()
        .motion
        .as_ref()
        .unwrap();
    assert!(motion.enter.is_some() && motion.exit.is_none());
}

#[test]
fn bookmarked_tail_gap_survives_project_round_trip_without_a_clip() {
    use std::sync::Arc;

    let mut editor = fixture();
    for at in [1.0, 6.0] {
        editor
            .apply(Command::AddBookmark {
                at,
                label: "Short boundary".into(),
            })
            .unwrap();
    }
    let mut project = editor.project().clone();
    let timeline = Arc::make_mut(&mut project.timelines[0]);
    timeline.clips.retain(|clip| clip.id == "c1");
    let mut later = (*timeline.clips[0]).clone();
    later.id = "later".into();
    later.start = 8.0;
    later.duration = 2.0;
    timeline.clips.push(Arc::new(later));
    let source = timeline.clone();
    let short = extract(
        &project,
        "tl1",
        Selection::Bookmarks {
            start: &source.bookmarks[0].id,
            end: &source.bookmarks[1].id,
        },
    )
    .unwrap();
    assert_eq!(short.project.active().duration(), 5.0);
    assert_eq!(short.project.active().clips.len(), 1);
    assert_eq!(short.project.active().clips[0].duration, 3.0);
    let document = concat_project::to_document(
        &DocumentSettings {
            name: "Gap".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        },
        &short.project,
    );
    let reopened = Editor::from_document(&document).unwrap();
    assert_eq!(reopened.project().active().duration(), 5.0);
    assert_eq!(reopened.project().active().clips.len(), 1);
    assert_eq!(project.active(), &source);
}

#[test]
fn short_of_an_aspect_variant_reopens_without_external_lineage() {
    use std::sync::Arc;

    let mut project = fixture().project().clone();
    let source_id = project.active().id.clone();
    let mut variant = project.active().clone();
    variant.id = "portrait".into();
    variant.variant_of = Some(source_id.clone());
    project.timelines.push(Arc::new(variant));
    project.active_timeline_id = "portrait".into();
    let settings = DocumentSettings {
        name: "Aspect variants".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let before = serde_json::to_vec(&concat_project::to_document(&settings, &project)).unwrap();

    let short = extract(&project, "portrait", Selection::Clips(&["c1".into()])).unwrap();
    let saved = concat_project::to_document(&settings, &short.project);
    let reopened = Editor::from_document(&saved).unwrap();
    assert_eq!(reopened.project().timelines.len(), 1);
    assert_eq!(reopened.project().active().id, "portrait");
    assert!(reopened.project().active().variant_of.is_none());
    assert_eq!(
        project.active().variant_of.as_deref(),
        Some(source_id.as_str())
    );
    assert_eq!(
        serde_json::to_vec(&concat_project::to_document(&settings, &project)).unwrap(),
        before
    );
}
