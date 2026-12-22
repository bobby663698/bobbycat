// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! One conversation, end to end, against a stub endpoint on loopback.
//!
//! What is checked here is the order the pieces are put in, and the two
//! outcomes a window must not draw as errors: a model reporting a gap, and a
//! candidate whose commands changed nothing.

use concat_agent::Endpoint;
use concat_autoedit::{Brief, Session, SessionError, Stage, Verdict};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

const MINIMAL: &str = include_str!("../../concat-project/tests/fixtures/minimal-project.json");

/// Serves `reply` as one OpenAI-shaped SSE stream, once.
fn stub(reply: &'static str) -> Endpoint {
    stub_receipt(reply,None)
}

fn stub_receipt(reply: &'static str, receipt: Option<std::sync::mpsc::Sender<serde_json::Value>>) -> Endpoint {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("the port it got").port();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let length: usize = text
            .split("content-length:")
            .nth(1)
            .and_then(|rest| rest.split("\r\n").next())
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        if stream.read_exact(&mut body).is_err() {
            return;
        }
        if let Some(receipt) = receipt {
            let _ = receipt.send(serde_json::from_slice(&body).expect("request JSON"));
        }
        let event = serde_json::json!({"choices": [{"delta": {"content": reply}}]});
        let payload = format!("data: {event}\n\ndata: [DONE]\n\n");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    Endpoint::custom("stub", format!("http://127.0.0.1:{port}/v1"), "stub-model")
}

/// A project folder holding the minimal fixture, under a name nothing else
/// holds.
fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "concat-session-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("scratch project");
    std::fs::write(dir.join("concat.json"), MINIMAL).expect("writes the document");
    dir
}

fn session(endpoint: Endpoint) -> Session {
    Session::new(endpoint, Brief::default(), "{}")
}

/// Two candidates that both change the document.
const TWO_CUTS: &str = r##"[
  {"id":"a","title":"Cut A","commands":[
    {"op":"addTextClip","above":true,"start":0.0,"duration":1.0,
     "style":{"content":"一","fontFamily":"SimHei","fontSize":0.05,"fontWeight":700,
     "color":"#ffffff","align":"center"}}]},
  {"id":"b","title":"Cut B","commands":[
    {"op":"addTextClip","above":true,"start":0.0,"duration":1.0,
     "style":{"content":"二","fontFamily":"SimHei","fontSize":0.05,"fontWeight":700,
     "color":"#ffffff","align":"center"}}]}
]"##;

/// One candidate whose command names a clip the project does not hold.
const WRONG_ID: &str = r#"[
  {"id":"nowhere","title":"Trim nothing","commands":[
    {"op":"trimClip","clipId":"no-such-clip","edge":"start","delta":0.5,"ripple":false}]}
]"#;

const IMAGE_CONTEXT: &str = r#"{
    "activeTimelineId":"tl1","media":[{"id":"m1","kind":"video"}],
    "timelines":[{"id":"tl1","tracks":[{"id":"t1"}],"clips":[{"id":"c1","mediaId":"m1"}]}]
}"#;

#[test]
fn image_round_uses_synthetic_frame_and_offers_a_validated_candidate() {
    let dir = project("image");
    let original = std::fs::read(dir.join("concat.json")).unwrap();
    let (send,receive) = std::sync::mpsc::channel();
    let mut endpoint = stub_receipt(r#"[
      {"id":"trim","title":"Trim source","commands":[
        {"op":"trimClip","clipId":"c1","edge":"end","delta":-0.5,"ripple":false}]},
      {"id":"add","title":"Add source","commands":[
        {"op":"addClip","mediaId":"m1","trackId":"t1","start":4.0,"ripple":false}]}
    ]"#, Some(send));
    endpoint.accepts_images = true;
    let frame = concat_agent::ImageAttachment::from_rgb(1,1,&[255,0,0]).unwrap();
    let mut style = concat_autoedit::Recipe::builtin().remove(0);
    style.title = "private-client".into();
    let brief = Brief {
        goal: "trim my selected footage".into(),
        recipe: Some(style),
        user_skill_guidance: Some("private-user-skill".into()),
        tone: Some("private-tone".into()),
        ..Brief::default()
    };
    let mut one = Session::new(endpoint, brief, IMAGE_CONTEXT);
    assert!(matches!(one.ask_with_images(&dir,&[frame],
        concat_agent::ImageConsent::ApprovedForThisRequest), Stage::Ready(_)));
    let request = receive.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    let content = request["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(),2);
    let sent = content[0]["text"].as_str().unwrap();
    assert!(sent.contains("trim my selected footage"));
    assert!(!sent.contains("private-"));
    assert_eq!(content[1]["type"],"image_url");
    assert!(content[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,"));
    assert_eq!(std::fs::read(dir.join("concat.json")).unwrap(),original);
    assert_eq!(one.adoptable(),2);
    assert!(one.adopt(&dir,0).unwrap().is_some());
    let after = std::fs::read(dir.join("concat.json")).unwrap();
    assert_ne!(after, original);
    // The second preview was verified on the old document.
    assert!(one.adopt(&dir,0).unwrap().is_none());
    assert_eq!(std::fs::read(dir.join("concat.json")).unwrap(), after);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn image_round_refuses_c2_global_edits_and_indirect_neighbour_changes() {
    let dir = project("image-scope");
    // The unshared c2 is immediately after c1. Even non-ripple slowdown moves it.
    let mut document: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
    let c2 = &mut document["timelines"][0]["clips"][1];
    c2["trackId"] = "t1".into();
    c2["start"] = 4.0.into();
    let original = document.to_string();
    let manifest = dir.join("concat.json");
    std::fs::write(&manifest, &original).unwrap();
    let mut endpoint = stub(r#"[
      {"id":"mixed","title":"One illegal target","commands":[
        {"op":"trimClip","clipId":"c1","edge":"end","delta":-0.5},
        {"op":"trimClip","clipId":"c2","edge":"end","delta":-0.5}]},
      {"id":"global","title":"New timeline","commands":[{"op":"addTimeline"}]},
      {"id":"push","title":"Push neighbour","commands":[
        {"op":"setClipSpeed","clipId":"c1","speed":0.5,"ripple":false}]}
    ]"#);
    endpoint.accepts_images = true;
    let frame = concat_agent::ImageAttachment::from_rgb(1,1,&[1,2,3]).unwrap();
    let mut one = Session::new(endpoint, Brief::default(), IMAGE_CONTEXT);
    assert!(matches!(one.ask_with_images(&dir, &[frame],
        concat_agent::ImageConsent::ApprovedForThisRequest), Stage::Ready(_)));
    assert_eq!(one.adoptable(), 0);
    let Stage::Ready(list) = one.stage() else { unreachable!() };
    let Verdict::Clean(raw) = concat_autoedit::check(&dir, &list[2].candidate).unwrap() else {
        panic!("the underlying speed change should be legal");
    };
    assert!(raw.diff.changes.iter().any(|change| change.id == "c2"));
    for index in 0..3 {
        assert_eq!(one.refusal(index).unwrap().why, concat_autoedit::session::IMAGE_SCOPE_NOTICE);
        assert!(one.adopt(&dir, index).unwrap().is_none());
    }
    assert_eq!(std::fs::read_to_string(manifest).unwrap(), original);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn two_answers_become_two_offers() {
    let dir = project("two");
    let mut one = session(stub(TWO_CUTS));
    match one.ask(&dir) {
        Stage::Ready(offered) => {
            assert_eq!(offered.len(), 2);
            assert!(
                offered
                    .iter()
                    .all(|o| matches!(o.verdict, Verdict::Clean(_)))
            );
        }
        other => panic!("expected offers, got {}", name(other)),
    }
    assert_eq!(one.adoptable(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_gap_is_an_answer_not_a_failure() {
    let dir = project("gap");
    let mut one = session(stub("BLOCKED: the main voice track is missing."));
    match one.ask(&dir) {
        Stage::Blocked(gap) => assert!(gap.contains("voice track"), "got {gap}"),
        other => panic!("expected a gap, got {}", name(other)),
    }
    assert_eq!(one.adoptable(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dead_endpoint_is_a_failure() {
    let dir = project("dead");
    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").expect("a port");
        probe.local_addr().expect("addr").port()
    };
    let mut one = session(Endpoint::custom(
        "dead",
        format!("http://127.0.0.1:{port}/v1"),
        "none",
    ));
    assert!(matches!(one.ask(&dir), Stage::Failed(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prose_instead_of_json_is_a_failure() {
    let dir = project("prose");
    let mut one = session(stub("I would start with the bus shot."));
    assert!(matches!(one.ask(&dir), Stage::Failed(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_candidate_that_changes_nothing_is_offered_but_not_adoptable() {
    let dir = project("inert");
    let before = std::fs::read_to_string(dir.join("concat.json")).expect("reads");
    let mut one = session(stub(WRONG_ID));
    match one.ask(&dir) {
        Stage::Ready(offered) => {
            assert_eq!(offered.len(), 1, "it was still proposed");
            assert!(matches!(offered[0].verdict, Verdict::Inert(_)));
        }
        other => panic!("expected an inert offer, got {}", name(other)),
    }
    assert_eq!(one.adoptable(), 0);
    assert!(
        one.adopt(&dir, 0)
            .expect("a refusal is not an error")
            .is_none(),
        "nothing is written for an inert candidate"
    );
    let after = std::fs::read_to_string(dir.join("concat.json")).expect("reads");
    assert_eq!(before, after, "and the project is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_candidate_with_no_commands_stops_the_round_with_the_reason() {
    // The parse is what refuses this one, before any copy is made: an answer
    // that proposes nothing is not an offer with a bad verdict, it is not an
    // offer at all.
    let dir = project("empty");
    let mut one = session(stub(
        r#"[{"id":"nothing","title":"Nothing","commands":[]}]"#,
    ));
    match one.ask(&dir) {
        Stage::Failed(why) => assert!(why.contains("proposes no commands"), "got {why}"),
        other => panic!("expected a failure, got {}", name(other)),
    }
    assert_eq!(one.adoptable(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_command_the_engine_refuses_carries_its_index() {
    let dir = project("refused");
    // A bin item that is not there: the engine refuses rather than no-ops.
    let mut one = session(stub(
        r#"[{"id":"gone","title":"Add from a gone bin","commands":[
        {"op":"addClip","mediaId":"no-such-media","trackId":"t1","start":0.0}]}]"#,
    ));
    match one.ask(&dir) {
        Stage::Ready(offered) => assert!(matches!(offered[0].verdict, Verdict::Rejected(_))),
        other => panic!("expected a refusal, got {}", name(other)),
    }
    let refusal = one.refusal(0).expect("the reason is there to show");
    assert_eq!(refusal.command, Some(0), "which command was refused");
    assert_eq!(one.adoptable(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adopting_a_clean_candidate_writes_and_leaves_the_other() {
    let dir = project("adopt");
    let mut one = session(stub(TWO_CUTS));
    one.ask(&dir);
    let diff = one
        .adopt(&dir, 0)
        .expect("adoption runs")
        .expect("a clean candidate writes");
    assert!(diff.changed);
    match one.stage() {
        Stage::Ready(offered) => assert_eq!(offered.len(), 1, "the taken one is gone"),
        other => panic!("expected the rest, got {}", name(other)),
    }
    assert_eq!(one.adoptable(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discarding_takes_one_off_without_writing() {
    let dir = project("discard");
    let before = std::fs::read_to_string(dir.join("concat.json")).expect("reads");
    let mut one = session(stub(TWO_CUTS));
    one.ask(&dir);
    one.discard(1).expect("discarding runs");
    assert_eq!(one.adoptable(), 1);
    let after = std::fs::read_to_string(dir.join("concat.json")).expect("reads");
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asking_nothing_and_adopting_are_kept_apart() {
    let dir = project("idle");
    let mut one = session(stub(TWO_CUTS));
    assert!(matches!(one.stage(), Stage::Idle));
    assert!(matches!(one.adopt(&dir, 0), Err(SessionError::NoOffer)));
    assert!(matches!(one.discard(0), Err(SessionError::NoOffer)));
    one.ask(&dir);
    assert!(matches!(
        one.adopt(&dir, 9),
        Err(SessionError::NoSuchCandidate(9))
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clearing_returns_to_idle_and_keeps_the_brief() {
    let dir = project("clear");
    let mut one = session(stub(TWO_CUTS));
    one.ask(&dir);
    one.clear();
    assert!(matches!(one.stage(), Stage::Idle));
    assert_eq!(one.adoptable(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stage's name, for a panic that says what came back instead.
fn name(stage: &Stage) -> &'static str {
    match stage {
        Stage::Idle => "idle",
        Stage::Ready(_) => "ready",
        Stage::Blocked(_) => "blocked",
        Stage::Failed(_) => "failed",
    }
}

#[test]
fn missing_zoom_time_is_safe_and_a_valid_retry_only_previews_a_copy() {
    use concat_autoedit::director::INVALID_PLAN_NOTICE;
    use concat_project::{Editor, model::KeyProperty};

    let dir = project("zoom-retry");
    let manifest = dir.join("concat.json");
    let mut document: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
    document["timelines"][0]["clips"][0]["duration"] = 8.0.into();
    let before = serde_json::to_vec(&document).unwrap();
    std::fs::write(&manifest, &before).unwrap();
    let bad = r#"[{"id":"zoom","title":"Zoom","commands":[{"op":"setClipKey","clipId":"c1","property":"scale","at":0.0,"value":1.0},{"op":"setClipKey","clipId":"c1","property":"scale","time":2.0,"value":1.08}]}]"#;
    let mut failed = session(stub(bad));
    assert!(matches!(failed.ask(&dir), Stage::Failed(text) if text == INVALID_PLAN_NOTICE));
    assert_eq!(failed.adoptable(), 0);
    assert!(matches!(failed.adopt(&dir, 0), Err(SessionError::NoOffer)));
    assert_eq!(std::fs::read(&manifest).unwrap(), before);

    let good = r#"[{"id":"zoom","title":"Zoom","commands":[{"op":"setClipKey","clipId":"c1","property":"scale","at":0.0,"value":1.0},{"op":"setClipKey","clipId":"c1","property":"scale","at":0.25,"value":1.08}]}]"#;
    let mut retry = session(stub(good));
    let Stage::Ready(offers) = retry.ask(&dir) else {
        panic!("retry did not produce a candidate")
    };
    let Verdict::Clean(attempt) = &offers[0].verdict else {
        panic!("zoom did not pass preview")
    };
    let preview = Editor::from_document(attempt.diff.document()).unwrap();
    let clip = preview.project().active().clip("c1").unwrap();
    assert_eq!(clip.duration, 8.0);
    let scale: Vec<_> = clip
        .keys_on(KeyProperty::Scale)
        .map(|key| (key.at * clip.duration, key.value))
        .collect();
    assert_eq!(scale, [(0.0, 1.0), (2.0, 1.08)]);
    assert_eq!(std::fs::read(&manifest).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn local_script_previews_one_copy_and_undo_reverts_the_whole_batch() {
    use concat_project::Editor;

    let dir = project("local-script");
    let script = r#"{"id":"trim","title":"Trim picture and voice","commands":[
        {"op":"trimClip","clipId":"c1","edge":"end","delta":-0.5,"ripple":false},
        {"op":"trimClip","clipId":"c3","edge":"end","delta":-0.5,"ripple":false}
    ]}"#;
    let mut session = Session::script(script.to_owned());
    let Stage::Ready(offers) = session.ask(&dir) else {
        panic!("local script should produce an offer");
    };
    assert_eq!(offers.len(), 1);
    let Verdict::Clean(attempt) = &offers[0].verdict else {
        panic!("valid script must be adoptable");
    };
    assert_eq!(attempt.applied, [true, true]);
    let preview = Editor::from_document(attempt.diff.document()).unwrap();
    let doc = serde_json::from_str(MINIMAL).unwrap();
    let mut editor = Editor::from_document(&doc).unwrap();
    let before = editor.project().clone();
    let batch = offers[0].candidate.as_batch();
    assert!(editor.apply(batch).unwrap().applied);
    for id in ["c1", "c3"] {
        assert_eq!(preview.project().active().clip(id).unwrap().duration, 3.5);
        assert_eq!(editor.project().active().clip(id).unwrap().duration, 3.5);
    }
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(!editor.undo());
    assert_eq!(
        std::fs::read_to_string(dir.join("concat.json")).unwrap(),
        MINIMAL
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn local_script_rejects_malformed_nested_and_partly_inert_edits() {
    let dir = project("local-bad-script");
    for script in [
        "{",
        TWO_CUTS,
        r#"{"id":"a","title":"empty","commands":[]}"#,
        r#"{"id":"a","title":"bad","commands":[{"op":"notAnEdit"}]}"#,
        r#"{"id":"a","title":"nested","commands":[{"op":"batch","commands":[]}]}"#,
        r#"{"id":"a","title":"mixed","commands":[
            {"op":"trimClip","clipId":"c1","edge":"end","delta":-0.5,"ripple":false},
            {"op":"trimClip","clipId":"gone","edge":"end","delta":-0.5,"ripple":false}
        ]}"#,
    ] {
        let mut session = Session::script(script.to_owned());
        assert!(matches!(session.ask(&dir), Stage::Failed(_)));
        assert_eq!(session.adoptable(), 0);
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("concat.json")).unwrap(),
        MINIMAL
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn indexed_rough_cut_session_checks_copy_before_adoption() {
    use concat_autoedit::highlights::indexed_rough_cut;
    use concat_project::Editor;
    use serde_json::json;
    let dir = project("indexed-rough-cut");
    let file = dir.join("concat.json");
    let before = std::fs::read(&file).unwrap();
    let doc = serde_json::from_slice(&before).unwrap();
    let editor = Editor::from_document(&doc).unwrap();
    let evidence = json!({"materialContext":{"indexedSources":{"records":[
        {"mediaId":"m1","visual":{"shortlist":{"ranges":[{"startUs":500_000_u64,"endUs":3_000_000_u64}]}}}
    ]}}});
    let offer = indexed_rough_cut(editor.project(), &evidence, 2.0);
    let mut session = Session::local_rough_cut(&dir, offer);
    assert_eq!(session.adoptable(),1);
    assert_eq!(std::fs::read(&file).unwrap(),before);
    assert!(session.adopt(&dir,0).unwrap().is_some());
    let after = std::fs::read(&file).unwrap();
    assert_ne!(after,before);
    let doc = serde_json::from_slice(&after).unwrap();
    let current = Editor::from_document(&doc).unwrap();
    assert_eq!(current.project().timelines.len(), editor.project().timelines.len()+1);
    assert_eq!(current.project().timelines[0],editor.project().timelines[0]);
    // File-only adoption preserves the original active timeline by contract.
    assert_eq!(current.project().active().id,editor.project().active().id);
    let cut = current.project().timelines.last().unwrap();
    assert_eq!(cut.clips[0].duration,2.0);
    assert_eq!(cut.clips[0].muted,Some(true));
    let blocked = Session::local_rough_cut(&dir,Err("缺少素材分析".into()));
    assert!(matches!(blocked.stage(), Stage::Blocked(_)));
    let _ = std::fs::remove_dir_all(&dir);
}
