// SPDX-License-Identifier: AGPL-3.0-or-later

//! One explicitly selected, locally analyzed music bed for a rough-cut proposal.

use crate::{Candidate, db_to_linear};
use concat_project::commands::{DesignClip, NewMedia};
use concat_project::model::{Clip, ClipKind, MediaKind, MediaOrigin, TrackRole, ranges};
use concat_project::{Command, Project};

/// Evidence for the selected bin item. The host verifies the current source
/// and stream against both audio and speech caches before calling.
#[derive(Clone, Copy, Debug)]
pub struct MusicAnalysis<'a> {
    /// User-selected project media id.
    pub media_id: &'a str,
    /// Demuxer stream index for both measurements.
    pub stream: u32,
    /// Decoded audio duration in microseconds.
    pub duration_us: u64,
    /// Integrated source loudness in LUFS.
    pub integrated_lufs: f64,
    /// Recurring pulse, if measured, used only for fade lengths.
    pub bpm: Option<f64>,
    /// False requires completed speech analysis with no recognized speech.
    /// Missing or stale evidence must be rejected by the host.
    pub speech_detected: bool,
}

/// Extend a local rough cut on its new timeline. The original clips and
/// commands stay intact. A short bed plays once and leaves the rest unscored.
pub fn add_music_bed(
    project: &Project,
    mut candidate: Candidate,
    media: NewMedia,
    analysis: MusicAnalysis<'_>,
) -> Result<Candidate, String> {
    // Design placement reuses the first bin match by path. Require that
    // exact match to be the selected item, so nothing gets imported.
    let item = project
        .media
        .iter()
        .find(|m| m.path == media.path)
        .filter(|m| {
            !m.id.is_empty()
                && m.id == analysis.media_id
                && !m.missing
                && !m.placeholder
                && !m.path.trim().is_empty()
        })
        .ok_or("所选配乐已缺失或发生变化，请重新选择素材。")?;
    if item.kind != MediaKind::Audio
        || !item.has_audio
        || media.kind != MediaKind::Audio
        || !media.has_audio
        || (!item.audio_tracks.is_empty()
            && !item.audio_tracks.iter().any(|t| t.index == analysis.stream))
    {
        return Err("请选择已分析的独立音频素材，并核对音轨。".into());
    }
    if analysis.speech_detected
        || item.origin == Some(MediaOrigin::Speech)
        || media.origin == Some(MediaOrigin::Speech)
        || candidate.audio_assets.contains(&item.id)
    {
        return Err("请另选一段不含口播的音乐。".into());
    }
    if !analysis.integrated_lufs.is_finite()
        || analysis
            .bpm
            .is_some_and(|bpm| !bpm.is_finite() || bpm <= 0.0)
        || item.duration.is_some_and(|d| !d.is_finite() || d <= 0.0)
        || item.duration != media.duration
    {
        return Err("配乐分析无效，请重新分析素材。".into());
    }

    let [
        Command::AddTimeline,
        Command::InsertDesignClips { clips, start },
    ] = candidate.commands.as_slice()
    else {
        return Err("仅能为尚未配乐的新时间线粗剪添加配乐。".into());
    };
    if *start != 0.0
        || clips
            .iter()
            .any(|entry| entry.role == Some(TrackRole::AudioB) || entry.clip.media_id == item.id)
    {
        return Err("请使用从零开始且尚未配乐的粗剪。".into());
    }
    let picture_end = clips
        .iter()
        .filter(|entry| entry.clip.kind == ClipKind::Video)
        .map(|entry| entry.clip.start + entry.clip.duration)
        .fold(0.0, f64::max);
    let length = (analysis.duration_us as f64 / 1_000_000.0)
        .min(item.duration.unwrap_or(picture_end))
        .min(picture_end);
    // Clip::blank would otherwise round a short source up to one frame.
    if !(ranges::MIN_CLIP_DURATION..=ranges::MAX_TIME).contains(&length) {
        return Err("粗剪画面或配乐时长不足。".into());
    }

    candidate.audio_assets.push(item.id.clone());
    for key in ["timing_review_required", "timingReviewRequired"] {
        if let Some(pending) = project.extra.get(key).and_then(|value| value.as_array()) {
            let ids: Vec<_> = pending
                .iter()
                .filter_map(|id| id.as_str())
                .map(str::to_owned)
                .collect();
            if crate::guard_pending_asr(&candidate, &ids).is_some() {
                return Err("所用音频的语音时间仍待审核，请先完成审核。".into());
            }
        }
    }

    // Aim for -33 LUFS, with at least 18 dB attenuation even on quiet
    // sources. These are source-based estimates, not a measured final mix.
    let gain_db = (-33.0 - analysis.integrated_lufs).clamp(-42.0, -18.0);
    let beat = analysis
        .bpm
        .map_or(0.5, |bpm| (60.0 / bpm).clamp(0.25, 1.0));
    let mut clip = Clip::blank("", "", ClipKind::Audio, &item.name, 0.0, length);
    clip.media_id.clone_from(&item.id);
    clip.audio_stream = Some(analysis.stream);
    clip.volume = db_to_linear(gain_db);
    clip.fade_in = beat.min(length / 4.0);
    clip.fade_out = (beat * 2.0).min(length / 4.0);

    // Resolve the empty AudioB lane independently of the picture layers.
    candidate.commands.push(Command::InsertDesignClips {
        start: 0.0,
        clips: vec![DesignClip {
            clip,
            layer: 0,
            role: Some(TrackRole::AudioB),
            media: Some(media),
            background: None,
        }],
    });
    candidate.title.push_str("（配乐）");
    candidate.rationale.push_str(&format!(
        "所选配乐从片头播放 {length:.2} 秒，增益 {gain_db:.1} dB，淡入淡出，不循环。原片音量保持不变。"
    ));
    Ok(candidate)
}

/// Explicitly extend an already prepared local dialogue finish with verified
/// audio-activity ducking. The callback reads the exact underlying voice
/// clip source window and returns relative speech spans from the local VAD.
pub fn add_verified_speech_ducking(
    mut candidate: Candidate,
    mut detect: impl FnMut(&Clip) -> Result<Vec<(f64, f64)>, String>,
) -> Result<Candidate, String> {
    use concat_project::{ducking, model::KeyProperty};
    let [Command::AddTimeline, Command::InsertDesignClips { clips: picture, start: picture_start },
        Command::InsertDesignClips { clips: bed, start: bed_start }] = candidate.commands.as_mut_slice()
    else { return Err("请先生成包含口播与所选音乐的本地成片方案。".into()); };
    if *picture_start != 0.0 || *bed_start != 0.0 || bed.len()!=1
        || bed[0].role!=Some(TrackRole::AudioB) || bed[0].clip.kind!=ClipKind::Audio {
        return Err("配乐候选不符合独立底乐轨要求。".into());
    }
    let music=&mut bed[0].clip;
    if music.is_keyed(KeyProperty::Volume) {
        return Err("候选配乐已经有音量曲线。".into());
    }
    let mut speech=Vec::new();
    let mut voice_count=0;
    for entry in picture.iter().filter(|entry|entry.role==Some(TrackRole::ARoll)) {
        let voice=&entry.clip;
        if voice.kind!=ClipKind::Video || voice.muted==Some(true) || voice.audio_stream.is_none()
            || voice.duration<=0.0 || !voice.duration.is_finite() {
            return Err("口播源音轨信息不完整。".into());
        }
        voice_count+=1;
        let (_,length)=ducking::source_window(voice);
        let spans=detect(voice)?;
        if spans.is_empty() || spans.iter().any(|&(start,end)|
            !start.is_finite() || !end.is_finite() || start<0.0 || end<=start || end>length+0.05) {
            return Err("实际语音检测未覆盖完整可用的口播片段。".into());
        }
        let mapped=ducking::timeline_spans(voice,&spans);
        if mapped.is_empty() { return Err("无法映射口播时间。".into()); }
        speech.extend(mapped);
    }
    if voice_count==0 { return Err("没有可用的口播片段。".into()); }
    let settings=ducking::Settings{reduction_db:8.0,attack:0.15,release:0.35,merge_gap:0.20};
    let command=ducking::command(music,&speech,&settings).map_err(str::to_owned)?
        .ok_or("底乐与确认的语音没有重叠，无法生成压乐方案。")?;
    let Command::UpdateClip{patch,..}=command else {return Err("压乐曲线生成失败。".into());};
    for key in patch.volume_keys.ok_or("压乐曲线缺失。")? {
        music.set_key(KeyProperty::Volume,key.at,key.value,key.ease);
    }
    candidate.id="local-dialogue-ducking".into();
    candidate.title="本地口播压乐".into();
    candidate.rationale.push_str("在本地真实语音活动区间，底乐在原有音量上额外降低 8 dB，间歇恢复原配乐音量；原声、字幕和其余片段保持不变。");
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlights::{DialogueCue, indexed_dialogue_cut};
    use concat_project::Editor;
    use concat_project::model::MediaItem;
    use serde_json::json;

    fn fixture() -> (Project, Candidate, NewMedia, MusicAnalysis<'static>) {
        let mut project = Project::new();
        project.media.push(MediaItem {
            id: "m1".into(),
            path: "talk.mp4".into(),
            name: "Talk".into(),
            duration: Some(30.0),
            has_audio: true,
            ..Default::default()
        });
        project.media.push(MediaItem {
            id: "m2".into(),
            path: "music.wav".into(),
            name: "Music".into(),
            duration: Some(20.0),
            kind: MediaKind::Audio,
            has_audio: true,
            audio_tracks: vec![serde_json::from_value(json!({"index": 2})).unwrap()],
            ..Default::default()
        });
        let media = serde_json::from_value(json!(project.media[1])).unwrap();
        let cues = [DialogueCue {
            media_id: "m1".into(),
            audio_stream: 1,
            start: 3.0,
            end: 8.0,
            text: "原声".into(), words:Vec::new(),
        }];
        let cut = indexed_dialogue_cut(&project, &cues, 30.0).unwrap();
        let analysis = MusicAnalysis {
            media_id: "m2",
            stream: 2,
            duration_us: 20_000_000,
            integrated_lufs: -12.0,
            bpm: Some(120.0),
            speech_detected: false,
        };
        (project, cut, media, analysis)
    }

    #[test]
    fn preserves_dialogue_and_captions_reuses_music_lane_and_undoes_once() {
        let (project, cut, media, analysis) = fixture();
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let scored = add_music_bed(&before, cut.clone(), media, analysis).unwrap();
        assert!(scored.commands.starts_with(&cut.commands));
        assert_eq!(scored.audio_assets, vec!["m1", "m2"]);
        editor.apply(scored.as_batch()).unwrap();
        let current = editor.project();
        assert_eq!(current.timelines.len(), 2);
        assert_eq!(current.timelines[0], before.timelines[0]);
        assert_eq!(current.media, before.media);
        let timeline = current.active();
        assert_eq!(timeline.duration(), 5.0);
        assert_eq!(timeline.tracks.len(), 5);
        assert_eq!(timeline.clips.len(), 3);
        let voice = &timeline.clips[0];
        assert_ne!(voice.muted, Some(true));
        assert_eq!((voice.audio_stream, voice.volume), (Some(1), 1.0));
        assert_eq!(timeline.clips[1].text.as_ref().unwrap().content, "原声");
        let bed = &timeline.clips[2];
        assert_eq!(bed.kind, ClipKind::Audio);
        assert_eq!(bed.media_id, "m2");
        assert_eq!(bed.audio_stream, Some(2));
        assert_eq!((bed.start, bed.source_start, bed.duration), (0.0, 0.0, 5.0));
        assert_eq!(bed.volume, db_to_linear(-21.0));
        assert_eq!((bed.fade_in, bed.fade_out), (0.5, 1.0));
        assert!(
            timeline
                .tracks
                .iter()
                .any(|t| t.id == bed.track_id && t.role == Some(TrackRole::AudioB))
        );
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn complete_dialogue_composes_cutaway_and_music_in_one_undo() {
        use crate::highlights::add_dialogue_b_roll;
        let (mut project, cut, media, analysis) = fixture();
        project.media.push(MediaItem {
            id: "m3".into(), path: "cutaway.mp4".into(), name: "Cutaway".into(),
            duration: Some(8.0), has_audio: true, ..Default::default()
        });
        let evidence = json!({"materialContext":{"indexedSources":{"records":[
            {"mediaId":"m3","visual":{"shortlist":{"ranges":[
                {"startUs":1_000_000_u64,"endUs":3_000_000_u64}
            ]}}}
        ]}}});
        let mut editor = Editor::from_document(&json!(project)).unwrap();
        let before = editor.project().clone();
        let with_cutaway = add_dialogue_b_roll(&before, &evidence, cut, "m3").unwrap();
        let scored = add_music_bed(&before, with_cutaway, media, analysis).unwrap();
        assert_eq!(scored.audio_assets, vec!["m1", "m2"]);
        editor.apply(scored.as_batch()).unwrap();
        let current = editor.project();
        assert_eq!(current.timelines[0], before.timelines[0]);
        assert_eq!(current.media, before.media);
        let timeline = current.active();
        assert_eq!(timeline.duration(), 5.0);
        assert_eq!(timeline.clips.len(), 4);
        let clip = |id: &str| timeline.clips.iter().find(|c| c.media_id == id).unwrap();
        let voice = clip("m1");
        let music = clip("m2");
        let cutaway = clip("m3");
        let caption = timeline.clips.iter().find(|c| c.kind == ClipKind::Text).unwrap();
        let lane = |id: &str| timeline.tracks.iter().position(|track| track.id == id).unwrap();
        assert!(lane(&voice.track_id) < lane(&cutaway.track_id));
        assert!(lane(&cutaway.track_id) < lane(&caption.track_id));
        assert_eq!(timeline.tracks[lane(&music.track_id)].role, Some(TrackRole::AudioB));
        assert_eq!((voice.start, voice.source_start, voice.duration), (0.0, 3.0, 5.0));
        assert_ne!(voice.muted, Some(true));
        assert_eq!(cutaway.muted, Some(true));
        assert_eq!(music.volume, db_to_linear(-21.0));
        assert_eq!(caption.text.as_ref().unwrap().content, "原声");
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn explicit_dialogue_ducking_changes_only_music_curve_and_undoes_once() {
        use concat_project::model::KeyProperty;
        let (project,cut,media,analysis)=fixture();
        let mut editor=Editor::from_document(&json!(project)).unwrap();
        let before=editor.project().clone();
        let bed=add_music_bed(&before,cut,media,analysis).unwrap();
        assert!(add_verified_speech_ducking(bed.clone(),|_|Ok(vec![])).is_err());
        let ducked=add_verified_speech_ducking(bed.clone(),|voice|{
            assert_eq!(voice.media_id,"m1");
            assert_eq!((voice.source_start,voice.duration),(3.0,5.0));
            Ok(vec![(0.5,1.2),(3.2,4.0)])
        }).unwrap();
        assert_eq!(ducked.commands[..2],bed.commands[..2]);
        assert_eq!(ducked.audio_assets,bed.audio_assets);
        editor.apply(ducked.as_batch()).unwrap();
        let current=editor.project();
        assert_eq!(current.timelines[0],before.timelines[0]);
        assert_eq!(current.active().duration(),5.0);
        let music=current.active().clips.iter().find(|clip|clip.media_id=="m2").unwrap();
        let base=db_to_linear(-21.0);
        let at=|seconds|music.value_at(KeyProperty::Volume,seconds/5.0);
        assert!((at(0.8)-base*db_to_linear(-8.0)).abs()<1e-6);
        assert!((at(2.3)-base).abs()<1e-6);
        assert!((at(3.6)-base*db_to_linear(-8.0)).abs()<1e-6);
        assert!((at(4.8)-base).abs()<1e-6);
        assert!(editor.undo());
        assert_eq!(editor.project(),&before);
    }

    #[test]
    fn uses_shorter_audio_limit_and_bounds_gain_and_fades_without_looping() {
        let (mut project, cut, mut media, mut analysis) = fixture();
        media.duration = Some(4.0);
        project.media[1].duration = media.duration;
        for (duration_us, lufs, bpm, expected) in [
            (250_000, -55.0, None, (0.25, -18.0, 0.0625, 0.0625)),
            (5_000_000, -8.0, Some(150.0), (4.0, -25.0, 0.4, 0.8)),
        ] {
            analysis.duration_us = duration_us;
            analysis.integrated_lufs = lufs;
            analysis.bpm = bpm;
            let scored = add_music_bed(&project, cut.clone(), media.clone(), analysis).unwrap();
            let Command::InsertDesignClips { clips, .. } = &scored.commands[2] else {
                panic!()
            };
            assert_eq!(clips.len(), 1);
            let bed = &clips[0].clip;
            assert_eq!(
                (bed.duration, bed.volume, bed.fade_in, bed.fade_out),
                (expected.0, db_to_linear(expected.1), expected.2, expected.3)
            );
            assert!(add_music_bed(&project, scored, media.clone(), analysis).is_err());
        }
    }

    #[test]
    fn rejects_speech_wrong_stream_bad_measurements_and_subframe_sources() {
        let (project, cut, media, a) = fixture();
        for bad in [
            MusicAnalysis {
                speech_detected: true,
                ..a
            },
            MusicAnalysis {
                media_id: "m1",
                ..a
            },
            MusicAnalysis { stream: 1, ..a },
            MusicAnalysis {
                duration_us: 10_000,
                ..a
            },
            MusicAnalysis {
                integrated_lufs: f64::NAN,
                ..a
            },
            MusicAnalysis {
                bpm: Some(f64::INFINITY),
                ..a
            },
        ] {
            assert!(add_music_bed(&project, cut.clone(), media.clone(), bad).is_err());
        }
    }

    #[test]
    fn rejects_offline_unselected_or_pending_audio_and_non_rough_cuts() {
        let (mut project, mut cut, media, analysis) = fixture();
        let refused = |p: &Project, c: &Candidate| {
            assert!(add_music_bed(p, c.clone(), media.clone(), analysis).is_err());
        };
        project
            .extra
            .insert("timingReviewRequired".into(), json!(["m2"]));
        refused(&project, &cut);
        project.extra.clear();
        project.media[1].origin = Some(MediaOrigin::Speech);
        refused(&project, &cut);
        project.media[1].origin = None;
        project.media[1].missing = true;
        refused(&project, &cut);
        project.media[1].missing = false;
        project.media[1].placeholder = true;
        refused(&project, &cut);
        project.media[1].placeholder = false;
        let add_timeline = cut.commands.remove(0);
        refused(&project, &cut);
        cut.commands.insert(0, add_timeline);
        project.media.pop();
        refused(&project, &cut);
    }
}
