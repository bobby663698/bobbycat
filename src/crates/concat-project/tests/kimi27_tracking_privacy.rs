//! Local blur overlay placement, rejection, and undo.

use concat_project::commands::NewMedia;
use concat_project::doc::DocumentSettings;
use concat_project::model::{Mask, MaskMode, MaskShape, MaskTracking, MediaKind, TrackingGap};
use concat_project::{Command, Editor};

fn footage(editor: &mut Editor) -> String {
    let media = editor
        .apply(Command::AddMedia {
            item: NewMedia {
                path: "/sample/video.mov".into(),
                name: "video.mov".into(),
                duration: Some(8.0),
                kind: MediaKind::Video,
                width: Some(1280),
                height: Some(720),
                frame_rate: Some(25.0),
                frame_rate_fraction: None,
                video_codec: Some("h264".into()),
                audio_codec: Some("aac".into()),
                has_audio: true,
                audio_tracks: Vec::new(),
                origin: None,
                color_space: Default::default(),
            },
        })
        .unwrap()
        .created_id
        .unwrap();
    let track_id = editor.project().active().tracks[0].id.clone();
    editor
        .apply(Command::AddClip {
            media_id: media,
            track_id,
            start: 0.0,
            ripple: false,
        })
        .unwrap()
        .created_id
        .unwrap()
}

fn tracked(source: &str) -> Mask {
    let mut mask = Mask::of("", "", MaskShape::Rectangle);
    mask.tracking = Some(MaskTracking {
        source_clip: source.to_owned(),
        gaps: vec![TrackingGap {
            start: 4.0,
            end: 8.0,
        }],
    });
    mask
}

#[test]
fn masked_blur_keeps_original_picture_audio_and_one_step_undo() {
    let mut editor = Editor::new();
    let source = footage(&mut editor);
    let settings = DocumentSettings {
        name: "Test project".into(),
        width: 640,
        height: 360,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let baseline = editor.to_document(&settings);
    let original = editor.project().active().clip(&source).unwrap().clone();
    let id = editor
        .apply(Command::AddTrackedBlur {
            clip_id: source.clone(),
            name: "Tracked region".into(),
            mask: tracked(&source),
        })
        .unwrap()
        .created_id
        .unwrap();

    let timeline = editor.project().active();
    assert_eq!(timeline.clip(&source).unwrap(), &original);
    let overlay = timeline.clip(&id).unwrap();
    let source_lane = timeline
        .tracks
        .iter()
        .position(|track| track.id == original.track_id)
        .unwrap();
    assert_eq!(timeline.tracks[source_lane + 1].id, overlay.track_id);
    assert!(timeline.tracks[source_lane + 1].muted);
    assert_eq!(
        (
            overlay.start,
            overlay.duration,
            overlay.source_start,
            overlay.speed
        ),
        (
            original.start,
            original.duration,
            original.source_start,
            original.speed
        )
    );
    assert_eq!(overlay.media_id, original.media_id);
    assert_eq!(overlay.muted, Some(true));
    assert_eq!(overlay.volume, 0.0);
    assert!(overlay.filters.is_empty());
    assert!(overlay.detached_from.is_none());
    assert_eq!(overlay.masks.len(), 1);
    assert_eq!(overlay.masks[0].mode, MaskMode::Add);
    assert_eq!(
        overlay.video_effects.last().unwrap().id,
        "concat.gaussian-blur"
    );
    assert_eq!(
        overlay.masks[0].tracking.as_ref().unwrap().gaps[0].start,
        4.0
    );
    let initial_blur = editor.to_document(&settings);
    let mut corrected = overlay.masks[0].clone();
    let correction_at = 4.0 / original.duration;
    corrected.set_key("x", correction_at, 0.25, Default::default());
    corrected.tracking.as_mut().unwrap().gaps[0].start = 6.0;
    let outcome = editor
        .apply(Command::UpdateClip {
            clip_id: id.clone(),
            patch: concat_project::commands::ClipPatch {
                masks: Some(vec![corrected]),
                ..Default::default()
            },
        })
        .unwrap();
    assert!(outcome.applied);
    let reopened = Editor::from_document(&editor.to_document(&settings)).unwrap();
    let timeline = reopened.project().active();
    assert_eq!(timeline.clip(&source).unwrap(), &original);
    let mask = &timeline.clip(&id).unwrap().masks[0];
    assert!(mask.key_instant("x", correction_at));
    assert_eq!(mask.value_at("x", correction_at), 0.25);
    assert_eq!(
        mask.tracking.as_ref().unwrap().gaps,
        vec![TrackingGap { start: 6.0, end: 8.0 }]
    );
    assert!(editor.undo());
    assert_eq!(editor.to_document(&settings), initial_blur);
    assert!(editor.undo());
    assert_eq!(editor.to_document(&settings), baseline);
}

#[test]
fn mismatched_mask_is_refused_without_creating_a_track_or_clip() {
    let mut editor = Editor::new();
    let source = footage(&mut editor);
    let settings = DocumentSettings {
        name: "Test project".into(),
        width: 640,
        height: 360,
        rate_num: 30,
        rate_den: 1,
        canvas: [0, 0, 0, 255],
    };
    let baseline = editor.to_document(&settings);

    let rejected = editor
        .apply(Command::AddTrackedBlur {
            clip_id: source,
            name: "Rejected".into(),
            mask: tracked("not-the-source"),
        })
        .unwrap();
    assert!(!rejected.applied);
    assert!(rejected.created_id.is_none());
    assert_eq!(editor.to_document(&settings), baseline);
}
