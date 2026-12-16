// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_autoedit::{Stage, delivery};
use concat_project::Editor;
use serde_json::json;

const DOC: &str = include_str!("../../concat-project/tests/fixtures/minimal-project.json");

#[test]
fn pair_is_explicit_atomic_and_independent() {
    let dir = std::env::temp_dir().join(format!("bc-pair-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("concat.json");
    std::fs::write(&file, DOC).unwrap();
    let one = |id: &str, text: &str| json!({"id":id,"title":text,"commands":[
        {"op":"addTextClip","above":true,"start":0.0,"duration":2.0,"style":{"content":text}}
    ]});
    let a = one("a", "先讲故事");
    let b = one("b", "开门见山");
    let envelope = |pair| json!({"bobbycatScript":pair}).to_string();
    let raw = envelope(json!([a, b]));
    assert!(delivery::parse(&raw, 8.).is_err());
    for bad in [json!([a]), json!([a, b, a]), json!([a, one("a", "其他")]),
        json!([a, one("b", "先讲故事")]), json!([a, {"id":"b","title":"坏","commands":[]}])] {
        assert!(delivery::parse_pair(&envelope(bad), 8.).is_err());
    }
    let script = delivery::parse_pair(&raw, 8.).unwrap();
    let mut session = delivery::trial(&dir, script).unwrap();
    let Stage::Ready(offers) = session.stage() else { panic!() };
    assert_eq!(offers.len(), 2);
    for (index, offer) in offers.iter().enumerate() {
        let concat_autoedit::Verdict::Clean(attempt) = &offer.verdict else { panic!() };
        let text = attempt.diff.document().to_string();
        assert_eq!(text.contains("先讲故事"), index == 0);
        assert_eq!(text.contains("开门见山"), index == 1);
    }
    session.discard(0).unwrap();
    assert_eq!(session.adoptable(), 1);
    let Stage::Ready(left) = session.stage() else { panic!() };
    let mut editor = Editor::from_document(&serde_json::from_str(DOC).unwrap()).unwrap();
    let before = editor.project().clone();
    assert!(editor.apply(left[0].candidate.as_batch()).unwrap().applied);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    let bad = json!({"id":"bad","title":"失效","commands":[
        {"op":"updateClip","clipId":"missing","patch":{"opacity":0.2}}]});
    let script = delivery::parse_pair(&envelope(json!([a,bad])), 8.).unwrap();
    assert!(delivery::trial(&dir, script).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), DOC);
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

fn reply(commands: serde_json::Value) -> String {
    json!({"bobbycatScript":{"id":"draft","title":"字幕和冷色","commands":commands}}).to_string()
}

#[test]
fn only_complete_structured_replies_can_enter_the_copy() {
    let invalid = [
        "{".to_string(),
        "{}".to_string(),
        reply(json!([])),
        reply(json!([{"op":"batch","commands":[]}])),
        reply(json!([{"op":"noSuchTool"}])),
        reply(json!([{"op":"addTextClip","start":30,"duration":2}])),
        reply(json!([{"op":"updateClip","clipId":"c1","patch":{"opacity":4}}])),
    ];
    for raw in invalid {
        assert!(delivery::parse(&raw, 8.).is_err(), "{raw}");
    }
}

#[test]
fn missing_media_path_is_not_a_valid_offer() {
    let raw = reply(
        json!([{"op":"addMedia","item":{"name":"missing.mp4","path":"","kind":"video","hasAudio":true}}]),
    );
    assert!(matches!(delivery::parse(&raw, 8.),Err(reason) if reason.contains("路径")));
}

#[test]
fn trial_and_recovery_leave_the_file_and_manual_rows_intact_then_one_undo() {
    let mut doc: serde_json::Value = serde_json::from_str(DOC).unwrap();
    doc["timelines"][0]["clips"][0]["filters"] = json!([{"id":"concat.echo"}]);
    doc["overrides"] = json!([{"at":"c1","t":[0.05,0.12]},{"at":"c1","s":1.2}]);
    let dir = std::env::temp_dir().join(format!("bc-script-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("concat.json");
    let bytes = serde_json::to_vec(&doc).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    let payload = reply(json!([
        {"op":"addTextClip","above":true,"start":0.2,"duration":2.5,"offsetY":0.32,"style":{"content":"晨光"}},
        {"op":"updateClip","clipId":"c1","patch":{"videoEffects":[{"id":"concat.cool","params":{"temperature":8500}}]}}
    ]));
    let mut editor = Editor::from_document(&doc).unwrap();
    let baseline = editor.project().clone();
    for _ in 0..2 {
        let script = delivery::parse(&payload, 8.).unwrap();
        let round = delivery::trial(&dir, script).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        let Stage::Ready(list) = round.stage() else {
            panic!()
        };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].candidate.commands.len(), 2);
        assert!(editor.apply(list[0].candidate.as_batch()).unwrap().applied);
        assert_eq!(
            editor.project().extra.get("overrides"),
            Some(&doc["overrides"])
        );
        let clip = editor.project().timelines[0].clip("c1").unwrap();
        assert_eq!(
            clip.filters,
            baseline.timelines[0].clip("c1").unwrap().filters
        );
        assert_eq!(clip.filters[0].id, "concat.echo");
        assert_eq!(clip.video_effects.len(), 1);
        assert_eq!(clip.video_effects[0].id, "concat.cool");
        assert_eq!(clip.video_effects[0].params["temperature"], 8500.);
        assert!(editor.undo());
        assert_eq!(&baseline, editor.project());
        assert!(!editor.undo());
    }
    let bad = reply(json!([
        {"op":"addTextClip","above":true,"start":0.,"duration":2.},
        {"op":"updateClip","clipId":"missing","patch":{"opacity":0.5}}
    ]));
    assert!(delivery::trial(&dir, delivery::parse(&bad, 8.).unwrap()).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    std::fs::remove_file(file).unwrap();
    assert!(delivery::trial(&dir, delivery::parse(&payload, 8.).unwrap()).is_err());
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn color_effects_must_use_the_video_chain_in_chat_and_pasted_scripts() {
    for patch in [
        json!({"filters":[{"id":"concat.cool","params":{"temperature":8200}}]}),
        json!({"filters":[{"id":"warm"}]}),
        json!({"videoEffects":[{"id":"cool","params":{"temperature":6999}}]}),
        json!({"videoEffects":[{"id":"concat.warm","params":{"temperature":6001}}]}),
    ] {
        let raw = reply(json!([{"op":"updateClip","clipId":"c1","patch":patch}]));
        assert!(delivery::parse(&raw, 8.).is_err(), "{raw}");
        let candidate = serde_json::from_str::<serde_json::Value>(&raw).unwrap();
        let mut session = concat_autoedit::Session::script(candidate["bobbycatScript"].to_string());
        session.ask(std::path::Path::new("missing"));
        assert!(
            matches!(session.stage(), Stage::Failed(reason) if reason == concat_autoedit::session::INVALID_SCRIPT)
        );
    }
}
