// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_autoedit::highlights::{apply, from_view, genre_drafts, plan, preview};
use concat_autoedit::prompts::Genre;
use concat_project::model::{Clip, ClipKind, MediaItem, TextStyle};
use concat_project::{Command, Editor, Project};
use serde_json::{Value, json};
use std::sync::Arc;

fn source() -> Project {
    let mut project = Project::new();
    project.media.push(MediaItem {
        id: "m1".into(),
        path: "talk.mp4".into(),
        duration: Some(60.0),
        width: Some(1920),
        height: Some(1080),
        has_audio: true,
        ..Default::default()
    });
    let mut clip = Clip::blank("c2", "T3", ClipKind::Video, "Talk", 0.0, 60.0);
    clip.media_id = "m1".into();
    project.active_mut().clips.push(Arc::new(clip));
    project
}

fn caption(project: &mut Project, start: f64, duration: f64, text: &str) {
    let id = format!("c{}", project.active().clips.len() + 5);
    let mut clip = Clip::blank(id, "T2", ClipKind::Text, "字幕", start, duration);
    clip.text = Some(TextStyle {
        content: text.into(),
        ..Default::default()
    });
    project.active_mut().clips.push(Arc::new(clip));
}

#[test]
fn five_genres_reuse_chapter_title_and_quote_only_captions_inside_the_highlight() {
    let mut project = source();
    project.media[0].path = r"E:\private\talk.mp4".into();
    let video = Arc::make_mut(&mut project.active_mut().clips[0]);
    video.source_start = 3.0;
    video.speed = 2.0;
    video.duration = 20.0;
    caption(&mut project, 1.0, 2.0, "如何开场？\n先说哪一句？");
    caption(&mut project, 3.0, 4.0, "先展示成片。");
    let original = project.clone();
    for genre in [
        Genre::InterviewQa,
        Genre::PanelDebate,
        Genre::MonologueInsight,
        Genre::IrlStream,
        Genre::DocumentaryNarrative,
    ] {
        let drafts = genre_drafts(&project, "T2", genre);
        assert_eq!(drafts.len(), 1, "{genre:?}");
        let (draft, evidence) = &drafts[0];
        assert_eq!(draft.title, "如何开场？");
        assert_eq!(draft.source_id, "c6");
        assert_eq!((draft.section.start, draft.section.end), (1.0, 7.0));
        assert_eq!(draft.highlight, draft.section);
        assert_eq!(evidence.cut.payoff_quote, "先展示成片。");
        assert_eq!(evidence.cut.payoff_span, (3.0, 7.0));
        assert!((1..=100).contains(&evidence.cut.score));
        assert!(evidence.cut.reason.contains("字幕"));
        assert_eq!(evidence.sources.len(), 1);
        let source = &evidence.sources[0];
        assert_eq!(source.filename, "talk.mp4");
        assert_eq!(source.clip_id, "c2");
        assert_eq!((source.span.start, source.span.end), (5.0, 17.0));
    }
    assert_eq!(project, original);
}

#[test]
fn genre_sources_follow_cuts_and_reject_gaps_under_a_quote() {
    let mut project = source();
    Arc::make_mut(&mut project.active_mut().clips[0]).duration = 4.0;
    let mut second = Clip::blank("c3", "T3", ClipKind::Video, "B", 4.0, 6.0);
    second.media_id = "m1".into();
    second.source_start = 12.0;
    project.active_mut().clips.push(Arc::new(second));
    caption(&mut project, 1.0, 6.0, "一个句子跨越两处取景。");
    let drafts = genre_drafts(&project, "T2", Genre::DocumentaryNarrative);
    let sources = &drafts[0].1.sources;
    assert_eq!(sources.len(), 2);
    assert_eq!((sources[0].span.start, sources[0].span.end), (1.0, 4.0));
    assert_eq!((sources[1].span.start, sources[1].span.end), (12.0, 15.0));
    Arc::make_mut(&mut project.active_mut().clips[1]).start = 5.0;
    assert!(genre_drafts(&project, "T2", Genre::DocumentaryNarrative).is_empty());
}

#[test]
fn genre_drafts_never_invent_dialogue_from_silence_or_hidden_text() {
    let mut project = source();
    let drafts = |p: &Project| genre_drafts(p, "T2", Genre::MonologueInsight).len();
    assert_eq!(drafts(&project), 0);
    caption(&mut project, 2.0, 6.0, "[音乐]");
    assert_eq!(drafts(&project), 0);
    project.active_mut().clips.pop();
    caption(&mut project, 2.0, 6.0, "真实对白。");
    project.media[0].has_audio = false;
    assert_eq!(drafts(&project), 0);
    project.media[0].has_audio = true;
    assert_eq!(drafts(&project), 1);
    Arc::make_mut(&mut project.active_mut().clips[0]).volume = 0.0;
    assert_eq!(drafts(&project), 0);
    Arc::make_mut(&mut project.active_mut().clips[0]).volume = 1.0;
    project
        .active_mut()
        .tracks
        .iter_mut()
        .find(|t| t.id == "T2")
        .unwrap()
        .visible = false;
    assert_eq!(drafts(&project), 0);
}

fn talk() -> Project {
    let mut project = source();
    for i in 0..12 {
        caption(
            &mut project,
            i as f64 * 5.0,
            5.0,
            &format!("现场字幕第{}句。", i + 1),
        );
    }
    project
}

fn options(genre: &str) -> Value {
    json!({"target":"vertical","genre":genre,"soft_min":3.0,"safety_max":30.0,"n_clips":3})
}

#[test]
fn keep_complete_sentences_before_the_next_one_would_exceed_the_limit() {
    let mut project = source();
    for i in 0..10 {
        caption(&mut project, i as f64 * 6.0 + 0.5, 5.0, "A complete sentence.");
    }
    for (limit, span) in [(16.0, 11.0), (17.0, 17.0)] {
        let mut request = options("monologue_insight");
        request["safety_max"] = json!(limit);
        let result = plan(&project, request).unwrap();
        let cuts = result["candidates"].as_array().unwrap();
        assert_eq!(cuts.len(), 3);
        assert!(cuts.iter().all(|cut| {
            cut["end"].as_f64().unwrap() - cut["start"].as_f64().unwrap() == span
        }));
    }
}

#[test]
fn transcript_quotes_and_preview_are_inside_the_same_span() {
    let project = talk();
    let before = project.clone();
    let result = plan(&project, options("monologue_insight")).unwrap();
    let cuts = result["candidates"].as_array().unwrap();
    assert_eq!(cuts.len(), 3);
    for (i, cut) in cuts.iter().enumerate() {
        assert!(cut["reason"].as_str().unwrap().contains("口播"));
        assert!(cut["score"].as_u64().is_some_and(|n| n > 0 && n <= 100));
        let start = i as f64 * 20.0;
        assert_eq!(cut["span"], json!([start, start + 20.0]));
        assert_eq!(
            cut["payoff_quote"],
            format!("现场字幕第{}句。", 4 * (i + 1))
        );
        assert_eq!(cut["payoff_span"], json!([start + 15.0, start + 20.0]));
        let id = cut["id"].as_str().unwrap();
        assert_eq!(preview(&project, id, 0).unwrap(), start);
        assert_eq!(preview(&project, id, 30).unwrap(), start + 1.0);
        assert!(preview(&project, id, 600).is_err());
    }
    assert_eq!(project, before);
}

#[test]
fn batch_preserves_source_rebases_audio_and_captions_and_undoes_once() {
    let raw = talk();
    let settings = concat_project::DocumentSettings {
        name: "Test".into(),
        width: 1920,
        height: 1080,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let mut editor = Editor::from_document(&concat_project::to_document(&settings, &raw)).unwrap();
    let original = editor.project().clone();
    // Model the JSON round-trip through a window server.
    let snapshot: Project =
        serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
    let result = plan(&snapshot, options("monologue_insight")).unwrap();
    let ids = [2usize, 0].map(|i| result["candidates"][i]["id"].as_str().unwrap().to_owned());
    let batch = apply(editor.project(), result["recipe"].clone(), ids.to_vec()).unwrap();
    assert!(matches!(&batch, Command::Batch { .. }));
    assert!(!editor.can_undo());
    assert!(editor.apply(batch).unwrap().applied);
    let edited = editor.project();
    assert_eq!(edited.timelines.len(), 2);
    assert_eq!(edited.timelines[0], original.timelines[0]);
    assert_eq!(edited.media, original.media);
    let timeline = edited.active();
    assert_eq!((timeline.video.width, timeline.video.height), (1080, 1920));
    let shots: Vec<_> = timeline
        .clips
        .iter()
        .filter(|c| c.kind == ClipKind::Video)
        .collect();
    assert_eq!(shots.len(), 2);
    assert_eq!(
        (shots[0].source_start, shots[0].start, shots[0].duration),
        (40.0, 0.0, 20.0)
    );
    assert_eq!(
        (shots[1].source_start, shots[1].start, shots[1].duration),
        (0.0, 20.0, 20.0)
    );
    assert!(
        shots
            .iter()
            .all(|shot| shot.media_id == "m1" && shot.muted != Some(true))
    );
    let cues = concat_project::srt::title_cues(timeline, None);
    assert_eq!(cues.len(), 8);
    assert_eq!((&cues[0].text[..], cues[0].start), ("现场字幕第9句。", 0.0));
    assert_eq!(
        (&cues[4].text[..], cues[4].start),
        ("现场字幕第1句。", 20.0)
    );
    assert!(editor.undo());
    assert_eq!(editor.project(), &original);
    assert!(!editor.can_undo());
}

#[test]
fn stale_unknown_repeated_and_tampered_cuts_are_refused() {
    let mut project = talk();
    let result = plan(&project, options("monologue_insight")).unwrap();
    let id = result["candidates"][0]["id"].as_str().unwrap().to_owned();
    let recipe = result["recipe"].clone();
    for ids in [vec![], vec![id.clone(), id.clone()], vec!["unknown".into()]] {
        assert!(apply(&project, recipe.clone(), ids).is_err());
    }
    let mut changed = recipe.clone();
    changed["target"] = json!("horizontal");
    assert!(apply(&project, changed, vec![id.clone()]).is_err());
    let mut injected = recipe.clone();
    injected["commands"] = json!([]);
    assert!(apply(&project, injected, vec![id.clone()]).is_err());
    project.active_mut().clips.pop();
    assert!(preview(&project, &id, 0).is_err());
    assert!(apply(&project, recipe, vec![id]).is_err());
}

#[test]
fn dialogue_rejects_a_lone_question_and_rolls_back_the_next_one() {
    let mut project = source();
    caption(&mut project, 0.0, 17.0, "长开场。");
    caption(&mut project, 17.0, 3.0, "改动难在哪里？");
    caption(&mut project, 20.0, 6.0, "要让两种设备协调，");
    caption(&mut project, 26.0, 4.0, "所以先把格式统一。");
    caption(&mut project, 30.0, 4.0, "还有别的吗？");
    for genre in ["interview_qa", "panel_debate"] {
        let result = plan(&project, options(genre)).unwrap();
        assert_eq!(result["candidates"].as_array().unwrap().len(), 1);
        let cut = &result["candidates"][0];
        assert_eq!(cut["span"], json!([17.0, 30.0]));
        assert_eq!(cut["payoff_quote"], "所以先把格式统一。");
    }
}

#[test]
fn live_and_documentary_ignore_different_non_story_lines() {
    for (genre, lead, tail) in [
        ("irl_stream", "试麦，请点个赞。", "点点关注。"),
        ("documentary_narrative", "片头导语。", "特别鸣谢。"),
    ] {
        let mut project = source();
        caption(&mut project, 0.0, 4.0, lead);
        caption(&mut project, 4.0, 5.0, "他第一次到了这里。");
        caption(&mut project, 9.0, 4.0, tail);
        let result = plan(&project, options(genre)).unwrap();
        assert_eq!(result["candidates"][0]["span"], json!([4.0, 9.0]));
    }
}

#[test]
fn rough_cut_quotes_the_caption_role_instead_of_an_incidental_title() {
    let mut project = source();
    caption(&mut project, 0.0, 5.0, "封面标题。");
    caption(&mut project, 5.0, 5.0, "片尾标题。");
    caption(&mut project, 2.0, 5.0, "这里才是受访者的原话。");
    let t = project.active_mut();
    Arc::make_mut(&mut t.clips[0]).track_id = "T1".into();
    Arc::make_mut(&mut t.clips[3]).track_id = "T3".into();
    let result = plan(&project, options("monologue_insight")).unwrap();
    assert_eq!(result["candidates"][0]["payoff_quote"], "这里才是受访者的原话。");
}

#[test]
fn missing_captions_and_incomplete_or_overlong_sentences_do_not_become_quotes() {
    let mut project = source();
    assert!(
        plan(&project, options("monologue_insight"))
            .unwrap_err()
            .contains("SRT")
    );
    caption(&mut project, 0.0, 20.0, "因为前面的内容，");
    caption(&mut project, 20.0, 15.0, "才会有现在的结果。");
    assert!(plan(&project, options("monologue_insight")).is_err());
    let mut longer = options("monologue_insight");
    longer["safety_max"] = json!(60.0);
    assert_eq!(
        plan(&project, longer.clone()).unwrap()["candidates"][0]["end"],
        35.0
    );
    let captions = project.active_mut().tracks.iter_mut()
        .find(|t| t.id == "T2").unwrap();
    captions.visible = false;
    assert!(plan(&project, longer).unwrap_err().contains("SRT"));
    assert!(plan(&project, options("irl_stream")).is_err());
}

#[test]
fn socket_rounding_does_not_invalidate_a_recipe_or_round_the_edit() {
    let mut project = talk();
    let start = 0.12345678912345f64;
    let first = Arc::make_mut(&mut project.active_mut().clips[1]);
    first.start = start;
    first.duration = 5.0 - start;
    let mut wire = json!(project);
    wire["timelines"][0]["clips"][1]["start"] = json!(start.next_up());
    let snapshot = from_view(wire).unwrap();
    let mut options = options("monologue_insight");
    let min = 3.123456789012345f64;
    options["soft_min"] = json!(min);
    let mut result = plan(&snapshot, options).unwrap();
    let id = result["candidates"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(preview(&project, &id, 0).unwrap(), start);
    result["recipe"]["soft_min"] = json!(min.next_up());
    let batch = apply(&project, result["recipe"].clone(), vec![id]).unwrap();
    let Command::Batch { commands } = batch else {
        panic!()
    };
    let Some(Command::InsertDesignClips { clips, .. }) = commands.last() else {
        panic!()
    };
    assert_eq!(clips[0].clip.source_start, start);
}

#[test]
fn never_plan_from_an_empty_or_lossy_window_view() {
    assert!(from_view(json!({"timelines": [], "activeTimelineId":"missing"})).is_err());
    let mut wire = json!(talk());
    wire["timelines"][0]["clips"][1]["duration"] = json!("bad-duration");
    assert!(from_view(wire).is_err());
}

fn role_cut_fixture() -> Project {
    let mut project = talk();
    for clip in &mut project.active_mut().clips {
        let clip = Arc::make_mut(clip);
        clip.track_id = match clip.kind {
            ClipKind::Video => "T1",
            ClipKind::Text => "T3",
            _ => unreachable!(),
        }
        .into();
    }
    project
}

fn first_cut(project: &Project) -> Command {
    let result = plan(project, options("monologue_insight")).unwrap();
    let id = result["candidates"][0]["id"].as_str().unwrap().to_owned();
    apply(project, result["recipe"].clone(), vec![id]).unwrap()
}

#[test]
fn rough_cut_reuses_empty_roles_and_undoes_once() {
    use concat_project::model::TrackRole;

    let mut editor = Editor::from_document(&json!(role_cut_fixture())).unwrap();
    let before = editor.project().clone();
    let batch = first_cut(&before);
    editor.apply(batch).unwrap();
    let cut = editor.project().active();
    assert_eq!(cut.tracks.len(), 5);
    for (kind, role) in [
        (ClipKind::Video, TrackRole::ARoll),
        (ClipKind::Text, TrackRole::Caption),
    ] {
        let mut matches = cut.clips.iter().filter(|clip| clip.kind == kind).peekable();
        assert!(matches.peek().is_some());
        for clip in matches {
            assert_eq!(cut.track(&clip.track_id).unwrap().role, Some(role));
        }
    }
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(!editor.can_undo());
}

#[test]
fn rough_cut_preserves_mixed_layer_order_and_legacy_free_tracks() {
    use concat_project::model::{Track, TrackRole};

    let mut source = role_cut_fixture();
    let timeline = source.active_mut();
    let title = timeline
        .tracks
        .iter()
        .position(|t| t.role == Some(TrackRole::Caption))
        .unwrap();
    timeline.tracks.insert(
        title,
        Track {
            id: "extra".into(),
            ..Track::default()
        },
    );
    let mut overlay = (*timeline.clips[0]).clone();
    overlay.id = "overlay".into();
    overlay.track_id = "extra".into();
    timeline.clips.push(Arc::new(overlay));

    let mut editor = Editor::from_document(&json!(source)).unwrap();
    editor.apply(first_cut(editor.project())).unwrap();
    let cut = editor.project().active();
    let occupied: Vec<_> = cut
        .tracks
        .iter()
        .filter(|t| cut.clips.iter().any(|clip| clip.track_id == t.id))
        .map(|t| t.role)
        .collect();
    assert_eq!(
        occupied,
        [Some(TrackRole::ARoll), None, Some(TrackRole::Caption)]
    );

    let mut legacy = role_cut_fixture();
    for lane in &mut legacy.active_mut().tracks {
        lane.role = None;
    }
    let mut editor = Editor::from_document(&json!(legacy)).unwrap();
    editor.apply(first_cut(editor.project())).unwrap();
    let cut = editor.project().active();
    assert_eq!(cut.tracks.len(), 6); // Four original starter lanes plus picture and text.
    assert!(cut.tracks.iter().all(Track::is_removable));
}

#[test]
fn rough_cut_does_not_reuse_occupied_lanes() {
    let mut editor = Editor::from_document(&json!(role_cut_fixture())).unwrap();
    let Command::Batch { mut commands } = first_cut(editor.project()) else {
        panic!("expected a staged cut");
    };
    // Insert directly over the source to exercise the occupied-target guard.
    let insert = commands.pop().unwrap();
    assert!(matches!(insert, Command::InsertDesignClips { .. }));
    editor.apply(insert).unwrap();
    let active = editor.project().active();
    assert_eq!(active.tracks.len(), 7);
    assert!(active.tracks[5..].iter().all(|t| t.role.is_none()));
}

#[test]
fn indexed_rough_cut_uses_new_silent_timeline_and_undoes_once() {
    use concat_autoedit::highlights::indexed_rough_cut;
    let mut project = source();
    project.media[0].name = "A".into();
    let mut other = project.media[0].clone();
    other.id = "m2".into();
    other.path = "second.mp4".into();
    other.name = "B".into();
    other.duration = Some(6.0);
    project.media.push(other);
    let evidence = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m1","visual":{"shortlist":{"ranges":[
            {"startUs":1_000_000_u64,"endUs":6_000_000_u64},
            {"startUs":8_000_000_u64,"endUs":12_000_000_u64,"possibleSimilarToEarlier":true},
            {"startUs":20_000_000_u64,"endUs":24_000_000_u64} ]}}},
        {"mediaId":"m2","visual":{"shortlist":{"ranges":[
            {"startUs":4_000_000_u64,"endUs":10_000_000_u64}]}}},
        {"mediaId":"missing","visual":{"shortlist":{"ranges":[{"startUs":0,"endUs":6_000_000_u64}]}}}
    ]}}});
    let mut editor = Editor::from_document(&json!(project)).unwrap();
    let before = editor.project().clone();
    let candidate = indexed_rough_cut(&before, &evidence, 7.0).unwrap();
    assert!(candidate.audio_assets.is_empty());
    assert_eq!(editor.project(), &before);
    editor.apply(candidate.as_batch()).unwrap();
    let current = editor.project();
    assert_eq!(current.timelines.len(), before.timelines.len()+1);
    assert_eq!(current.timelines[0], before.timelines[0]);
    assert_eq!(current.media.len(), before.media.len());
    let clips = &current.active().clips;
    assert_eq!(clips.len(), 3);
    assert_eq!((clips[0].source_start,clips[0].duration,clips[0].start),(1.0,4.0,0.0));
    assert_eq!((clips[1].source_start,clips[1].duration,clips[1].start),(4.0,2.0,4.0));
    assert_eq!((clips[2].source_start,clips[2].duration,clips[2].start),(20.0,1.0,6.0));
    assert!(clips.iter().all(|c| c.muted == Some(true)));
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}

#[test]
fn indexed_rough_cut_handles_missing_data_and_never_pads_its_target() {
    use concat_autoedit::highlights::indexed_rough_cut;
    let project = source();
    assert!(indexed_rough_cut(&project, &json!({}), 30.0).is_err());
    assert!(indexed_rough_cut(&project, &json!({}), f64::NAN).is_err());
    let data = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m1","visual":{"shortlist":{"ranges":[{"startUs":0,"endUs":1_000_000_u64}]}}}
    ]}}});
    let candidate = indexed_rough_cut(&project, &data, 30.0).unwrap();
    let Command::InsertDesignClips { clips, .. } = &candidate.commands[1] else { panic!("expected clips") };
    assert_eq!(clips.len(),1);
    assert_eq!(clips[0].clip.duration,1.0);
}

#[test]
fn reference_paced_visual_rough_cut_bounds_caps_and_never_pads() {
    use concat_autoedit::highlights::indexed_rough_cut_with_cap;
    let project = source();
    let data = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m1","visual":{"shortlist":{"ranges":[
            {"startUs":0,"endUs":4_000_000_u64},
            {"startUs":5_000_000_u64,"endUs":10_000_000_u64}
        ]}}}
    ]}}});
    for invalid in [f64::NAN, f64::INFINITY, 0.49, 4.01] {
        assert!(indexed_rough_cut_with_cap(&project, &data, 30.0, invalid).is_err());
    }
    let mut editor = Editor::from_document(&json!(project)).unwrap();
    let before = editor.project().clone();
    let candidate = indexed_rough_cut_with_cap(&before, &data, 30.0, 1.0).unwrap();
    editor.apply(candidate.as_batch()).unwrap();
    let current = editor.project();
    assert_eq!(current.timelines[0], before.timelines[0]);
    assert_eq!(current.media.len(), before.media.len());
    assert_eq!(current.active().clips.len(), 2);
    assert!(current.active().clips.iter().all(|clip| clip.duration == 1.0 && clip.muted == Some(true)));
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}

#[test]
fn reference_pattern_cut_exact_duration_and_no_overlapping_or_repeated_ranges() {
    use concat_autoedit::highlights::indexed_rough_cut_with_pattern;
    let project = source();
    let evidence = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m1","visual":{"shortlist":{"ranges":[
            {"startUs":0,"endUs":2_000_000_u64},
            {"startUs":1_000_000_u64,"endUs":4_000_000_u64},
            {"startUs":4_000_000_u64,"endUs":8_000_000_u64}
        ]}}}
    ]}}});
    let mut editor = Editor::from_document(&json!(project)).unwrap();
    let before = editor.project().clone();
    let candidate = indexed_rough_cut_with_pattern(&before, &evidence, 4.0, &[1.0,3.0]).unwrap();
    editor.apply(candidate.as_batch()).unwrap();
    let clips = &editor.project().active().clips;
    assert_eq!(clips.len(),2);
    assert_eq!((clips[0].source_start, clips[0].duration),(0.0,1.0));
    assert_eq!((clips[1].source_start, clips[1].duration, clips[1].start),(4.0,3.0,1.0));
    assert!(clips.iter().all(|clip| clip.muted == Some(true)));
    assert_eq!(editor.project().timelines[0],before.timelines[0]);
    assert!(editor.undo());
    assert_eq!(editor.project(),&before);
    assert!(indexed_rough_cut_with_pattern(&before,&evidence,6.0,&[1.0,2.0,3.0]).is_err());
    assert!(indexed_rough_cut_with_pattern(&before,&evidence,4.0,&[1.0,2.0]).is_err());
}

#[test]
fn dialogue_rough_cut_keeps_complete_cues_audio_and_subtitles_with_one_undo() {
    use concat_autoedit::highlights::{DialogueCue,indexed_dialogue_cut};
    let project = source();
    let cues = vec![
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:1.0,end:3.0,text:"第一句。".into(),words:Vec::new() },
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:5.0,end:8.0,text:"第二句，不删字。".into(),words:Vec::new() },
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:9.0,end:11.0,text:"第三句。".into(),words:Vec::new() }
    ];
    let mut editor = Editor::from_document(&json!(project)).unwrap();
    let before = editor.project().clone();
    let candidate = indexed_dialogue_cut(&before,&cues,6.0).unwrap();
    assert_eq!(candidate.audio_assets,vec!["m1"]);
    editor.apply(candidate.as_batch()).unwrap();
    let current=editor.project();
    assert_eq!(current.timelines[0],before.timelines[0]);
    let cut=current.active();
    let video: Vec<_> = cut.clips.iter().filter(|c|c.kind==ClipKind::Video).collect();
    let captions: Vec<_> = cut.clips.iter().filter(|c|c.kind==ClipKind::Text).collect();
    assert_eq!(video.len(),2);
    assert_eq!(captions.len(),2);
    assert_eq!(cut.duration(),5.0);
    assert_eq!((video[1].start,video[1].source_start,video[1].duration),(2.0,5.0,3.0));
    assert!(video.iter().all(|c|c.audio_stream==Some(1) && c.muted!=Some(true)));
    assert_eq!(captions[1].text.as_ref().unwrap().content,"第二句，不删字。");
    assert_eq!(captions[1].offset_y,0.35);
    assert_eq!(captions[1].start,2.0);
    assert!(editor.undo());
    assert_eq!(editor.project(),&before);
    assert!(indexed_dialogue_cut(&before,&cues,1.0).is_err());
}

#[test]
fn dialogue_rough_cut_rejects_pending_timing_and_stale_or_overlapping_cues() {
    use concat_autoedit::highlights::{DialogueCue,indexed_dialogue_cut};
    let mut project=source();
    let cues = vec![
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:0.0,end:2.0,text:"一".into(),words:Vec::new() },
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:1.5,end:4.0,text:"重叠".into(),words:Vec::new() },
        DialogueCue { media_id:"missing".into(),audio_stream:1,start:5.0,end:6.0,text:"缺失".into(),words:Vec::new() },
        DialogueCue { media_id:"m1".into(),audio_stream:1,start:59.0,end:62.0,text:"越界".into(),words:Vec::new() }
    ];
    let candidate=indexed_dialogue_cut(&project,&cues,10.0).unwrap();
    let Command::InsertDesignClips {clips,..}=&candidate.commands[1] else {panic!("expected clips")};
    assert_eq!(clips.len(),2);
    project.extra.insert("timing_review_required".into(),json!(["m1"]));
    assert!(indexed_dialogue_cut(&project,&cues,10.0).is_err());
}

#[test]
fn dialogue_captions_use_timed_boundaries_without_changing_sound() {
    use concat_autoedit::highlights::{DialogueCue,DialogueWord,indexed_dialogue_cut};
    let project=source();
    let text="第一句。 第二句。 第三句。";
    let words=vec![
        DialogueWord{first:0,end_char:4,start_seconds:0.0,end_seconds:1.8},
        DialogueWord{first:5,end_char:9,start_seconds:2.5,end_seconds:4.5},
        DialogueWord{first:10,end_char:14,start_seconds:5.0,end_seconds:6.8},
    ];
    let cue=DialogueCue{media_id:"m1".into(),audio_stream:1,start:0.0,end:7.0,text:text.into(),words};
    let candidate=indexed_dialogue_cut(&project,&[cue],10.0).unwrap();
    let Command::InsertDesignClips{clips,..}=&candidate.commands[1] else {panic!("expected design")};
    let video:Vec<_>=clips.iter().filter(|entry| entry.clip.kind==ClipKind::Video).collect();
    let captions:Vec<_>=clips.iter().filter(|entry| entry.clip.kind==ClipKind::Text).collect();
    assert_eq!(video.len(),1);
    assert_eq!(video[0].clip.duration,7.0);
    assert_eq!(captions.len(),3);
    let joined=captions.iter().map(|entry| entry.clip.text.as_ref().unwrap().content.as_str()).collect::<String>();
    assert_eq!(joined,text);
    assert_eq!(captions[1].clip.start,2.5);
    assert_eq!(captions[2].clip.start,5.0);
}

#[test]
fn dialogue_b_roll_retains_voice_captions_layers_and_undo() {
    use concat_autoedit::highlights::{DialogueCue, add_dialogue_b_roll, indexed_dialogue_cut};
    let mut project = source();
    let mut b = project.media[0].clone();
    b.id = "m2".into();
    b.path = "cutaway.mp4".into();
    b.duration = Some(8.0);
    project.media.push(b);
    let mut editor = Editor::from_document(&json!(project)).unwrap();
    let before = editor.project().clone();
    let speech = indexed_dialogue_cut(&before, &[
        DialogueCue { media_id: "m1".into(), audio_stream: 1, start: 1.0, end: 6.0,
            text: "原声一".into(), words: Vec::new() },
        DialogueCue { media_id: "m1".into(), audio_stream: 1, start: 8.0, end: 13.0,
            text: "原声二".into(), words: Vec::new() },
    ], 10.0).unwrap();
    let evidence = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m2","visual":{"shortlist":{"ranges":[
            {"startUs":1_000_000_u64,"endUs":3_000_000_u64},
            {"startUs":2_000_000_u64,"endUs":4_000_000_u64},
            {"startUs":4_000_000_u64,"endUs":6_000_000_u64,"possibleSimilarToEarlier":true}
        ]}}}
    ]}}});
    assert!(add_dialogue_b_roll(&before, &json!({}), speech.clone(), "m2").is_err());
    assert!(add_dialogue_b_roll(&before, &evidence, speech.clone(), "m1").is_err());
    let candidate = add_dialogue_b_roll(&before, &evidence, speech.clone(), "m2").unwrap();
    let Command::InsertDesignClips { clips: original, .. } = &speech.commands[1] else { panic!() };
    let Command::InsertDesignClips { clips, .. } = &candidate.commands[1] else { panic!() };
    assert_eq!(candidate.audio_assets, speech.audio_assets);
    assert_eq!(clips.len(), original.len() + 1);
    for (actual, expected) in clips.iter().zip(original) {
        assert_eq!(actual.clip, expected.clip);
    }
    editor.apply(candidate.as_batch()).unwrap();
    let current = editor.project();
    assert_eq!(current.timelines[0], before.timelines[0]);
    assert_eq!(current.active().duration(), 10.0);
    let timeline = current.active();
    let voice = timeline.clips.iter().find(|c| c.media_id == "m1").unwrap();
    let b = timeline.clips.iter().find(|c| c.media_id == "m2").unwrap();
    let caption = timeline.clips.iter().find(|c| c.kind == ClipKind::Text).unwrap();
    let lane = |id: &str| timeline.tracks.iter().position(|t| t.id == id).unwrap();
    assert!(lane(&voice.track_id) < lane(&b.track_id));
    assert!(lane(&b.track_id) < lane(&caption.track_id));
    assert_eq!((b.start, b.source_start, b.duration), (1.5, 1.0, 2.0));
    assert_eq!(b.muted, Some(true));
    assert!(voice.muted != Some(true));
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}

#[test]
fn dialogue_pause_cut_requires_actual_quiet_and_preserves_all_text_and_source_words() {
    use concat_autoedit::highlights::{DialogueCue,DialogueWord,indexed_dialogue_pause_cut};
    let project=source();
    let cue=DialogueCue{media_id:"m1".into(),audio_stream:1,start:0.0,end:8.0,
        text:"first second third".into(),words:vec![
            DialogueWord{first:0,end_char:5,start_seconds:0.2,end_seconds:0.8},
            DialogueWord{first:6,end_char:12,start_seconds:3.0,end_seconds:3.8},
            DialogueWord{first:13,end_char:18,start_seconds:6.0,end_seconds:6.7},
        ]};
    assert!(indexed_dialogue_pause_cut(&project,&[cue.clone()],7.0,|_|Ok(vec![])).is_err());
    // A detected quiet run outside both word margins cannot nominate a cut.
    assert!(indexed_dialogue_pause_cut(&project,&[cue.clone()],7.0,|_|Ok(vec![(0.0,0.5)])).is_err());
    // With a six-second budget we must not take only the first part of the cue.
    assert!(indexed_dialogue_pause_cut(&project,&[cue.clone()],6.0,|_|Ok(vec![(1.0,2.7)])).is_err());
    let mut bad=cue.clone();
    bad.words.remove(1);
    assert!(indexed_dialogue_pause_cut(&project,&[bad],7.0,|_|panic!("unverified timing")).is_err());
    let mut editor=Editor::from_document(&json!(project)).unwrap();
    let before=editor.project().clone();
    let candidate=indexed_dialogue_pause_cut(&before,&[cue.clone()],7.0,|_|Ok(vec![(1.0,2.7)])).unwrap();
    assert_eq!(candidate.audio_assets,vec!["m1"]);
    editor.apply(candidate.as_batch()).unwrap();
    let current=editor.project();
    assert_eq!(current.timelines[0],before.timelines[0]);
    let cut=current.active();
    let videos:Vec<_>=cut.clips.iter().filter(|clip|clip.kind==ClipKind::Video).collect();
    assert_eq!(videos.len(),2);
    assert_eq!((videos[0].start,videos[0].source_start,videos[0].duration),(0.0,0.0,1.0));
    assert_eq!((videos[1].start,videos[1].source_start),(1.0,2.7));
    assert!((videos[1].duration-5.3).abs()<1e-8);
    assert!((cut.duration()-6.3).abs()<1e-8);
    assert!(videos.iter().all(|v|v.audio_stream==Some(1)&&v.muted!=Some(true)));
    let captions:Vec<_>=cut.clips.iter().filter(|clip|clip.kind==ClipKind::Text).collect();
    let text=captions.iter().map(|clip|clip.text.as_ref().unwrap().content.as_str()).collect::<String>();
    assert_eq!(text,cue.text);
    assert_eq!((captions[0].start,captions[0].duration),(0.0,1.0));
    assert_eq!(captions[1].start,1.0);
    let mut words=Vec::new();
    for caption in &captions {
        let text=caption.text.as_ref().unwrap();
        let chars:Vec<_>=text.content.chars().collect();
        let highlight=text.highlight.as_ref().unwrap();
        assert!(!highlight.enabled);
        for token in &highlight.tokens {
            assert_eq!(token.origin,concat_project::caption_timing::TimingOrigin::Recognizer);
            words.push((chars[token.first..token.end].iter().collect::<String>(),
                caption.start+token.start,caption.start+token.stop));
        }
    }
    assert_eq!(words.iter().map(|word|word.0.as_str()).collect::<Vec<_>>(),vec!["first","second","third"]);
    for (word,(start,stop)) in words.iter().zip([(0.2,0.8),(1.3,2.1),(4.3,5.0)]) {
        assert!((word.1-start).abs()<1e-8 && (word.2-stop).abs()<1e-8);
    }
    assert!(captions.iter().all(|clip|clip.start+clip.duration<=cut.duration()+1e-8));
    assert!(editor.undo());
    assert_eq!(editor.project(),&before);
}
