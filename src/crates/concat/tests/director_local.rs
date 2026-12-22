// SPDX-License-Identifier: AGPL-3.0-or-later
//! Offline rough-cut chain against a supplied video fixture.

use concat_autoedit::{Session, active_material, highlights::indexed_rough_cut};
use concat_host::material_index::{analyze_probe, analyze_visual, attach_director_evidence, file_digest};
use concat_project::{Editor, Project};
use concat_project::model::MediaItem;
use std::{fs, path::PathBuf, sync::atomic::AtomicBool};

#[test]
#[ignore = "requires an explicit source video and a new evidence directory"]
fn real_source_local_rough_cut_creates_reviewable_timeline() {
    let source = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_SOURCE").expect("source path"));
    let folder = PathBuf::from(std::env::var_os("BOBBYCAT_DIRECTOR_EVIDENCE").expect("evidence directory"));
    fs::create_dir(&folder).expect("new isolated directory");
    let cancelled = AtomicBool::new(false);
    let source_sha = file_digest(&source, &cancelled).unwrap();
    let (probe, _) = analyze_probe(&folder, "m1", &source, &cancelled).unwrap();
    let (visual, _) = analyze_visual(&folder, "m1", &source, &cancelled).unwrap();
    let [width,height] = probe.media.dimensions.unwrap();
    let duration = probe.media.duration_us.unwrap() as f64 / 1_000_000.0;
    let mut project = Project::new();
    project.media.push(MediaItem {
        id: "m1".into(), path: source.to_string_lossy().into_owned(),
        name: source.file_name().unwrap().to_string_lossy().into_owned(),
        duration: Some(duration), width: Some(width), height: Some(height),
        has_audio: !probe.media.audio_streams.is_empty(), ..Default::default()
    });
    let doc = serde_json::json!(project);
    let mut editor = Editor::from_document(&doc).unwrap();
    let before = editor.project().clone();
    // Persist a real manifest before the copy-validation step.
    let file = folder.join("concat.json");
    let settings = concat_project::DocumentSettings {
        name: "Director QA".into(), width: 1920, height: 1080,
        rate_num: 30, rate_den: 1, canvas: [0,0,0,255],
    };
    let original = serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap();
    fs::write(&file, &original).unwrap();
    let mut evidence = active_material(&before);
    attach_director_evidence(&folder, &before.media, &[], &mut evidence);
    fs::write(folder.join("director-evidence.json"), serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    let candidate = indexed_rough_cut(&before, &evidence, 4.0).unwrap();
    let session = Session::local_rough_cut(&folder, Ok(candidate.clone()));
    assert_eq!(session.adoptable(), 1);
    assert_eq!(fs::read(&file).unwrap(), original);
    editor.apply(candidate.as_batch()).unwrap();
    let after = editor.project().clone();
    assert_eq!(after.timelines.len(), before.timelines.len()+1);
    let cut = after.active();
    assert!(!cut.clips.is_empty());
    assert!(cut.clips.iter().all(|clip| clip.muted == Some(true)
        && clip.source_start + clip.duration <= duration + 1e-8));
    let seconds = cut.duration();
    assert!(seconds >= 0.5 && seconds <= 4.0 + 1e-8);
    fs::write(folder.join("concat.json"), serde_json::to_vec_pretty(&editor.to_document(&settings)).unwrap()).unwrap();
    fs::write(folder.join("rough-cut-summary.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "sourceSha256Before": source_sha, "sourceSha256After": file_digest(&source, &cancelled).unwrap(),
        "sourceDuration": duration, "detectedShots": visual.shots.len(),
        "cutDuration": seconds, "cutClips": cut.clips.len(), "timelineId": cut.id,
        "originalTimelineId": before.active().id
    })).unwrap()).unwrap();
    assert_eq!(file_digest(&source, &cancelled).unwrap(), source_sha);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
}
