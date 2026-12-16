// SPDX-License-Identifier: AGPL-3.0-or-later

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Panels adopt the read-only view in the next stage."
    )
)]

//! UI 只读投影：工程数据的唯一真相源是 [`concat_project::model::Project`]。
//!
//! 本模块不持有状态、不缓存、不反向写。同一份 `Project` 永远投影出同一份
//! 视图；视图只说"怎么显示"，不说"是什么"。
//!
//! 三条铁律：
//! 1. 工程数据只存在 `Project` 一份，UI 不留副本。
//! 2. 写入只走 `concat_project::editor::Editor::apply`。
//! 3. 本模块每个视图函数都是纯函数：无可变状态、无 I/O、无时钟。

use concat_project::model::{Clip, ClipKind, Project, Timeline, Track};

/// Borrow the window's effective project. The session has already resolved
/// overrides and an active gesture may have changed those same properties.
/// Reapplying overrides here would hide the draft until the gesture ended.
#[derive(Clone, Copy)]
pub(crate) struct ActiveView<'a> {
    pub(crate) project: &'a Project,
    pub(crate) timeline: &'a Timeline,
}

impl<'a> ActiveView<'a> {
    pub(crate) fn new(project: &'a Project) -> Self {
        Self {
            project,
            timeline: project.active(),
        }
    }

    pub(crate) fn single(self, selection: &[String]) -> Option<&'a Clip> {
        let [id] = selection else { return None };
        self.timeline.clip(id)
    }

    pub(crate) fn caption(self, track: &str, id: &str) -> Option<&'a Clip> {
        self.timeline
            .clip(id)
            .filter(|clip| is_caption(clip, track))
    }

    pub(crate) fn has_captions(self, track: &str) -> bool {
        self.timeline
            .clips
            .iter()
            .any(|clip| is_caption(clip, track))
    }

    pub(crate) fn captions(self, track: &str) -> Vec<&'a Clip> {
        let mut clips: Vec<_> = self
            .timeline
            .clips
            .iter()
            .map(|clip| clip.as_ref())
            .filter(|clip| is_caption(clip, track))
            .collect();
        clips.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        clips
    }

    // Bottom to top, stable within one lane. A hidden lane must not
    // provide the picture name when its overlay cannot be seen.
    pub(crate) fn pictures(self, at: f64) -> Vec<&'a Clip> {
        let order: std::collections::HashMap<_, _> = self
            .timeline
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.visible)
            .map(|(index, track)| (track.id.as_str(), index))
            .collect();
        let mut clips: Vec<_> = self
            .timeline
            .clips
            .iter()
            .map(|clip| clip.as_ref())
            .filter(|clip| {
                (clip.kind.is_visual() || matches!(clip.kind, ClipKind::Text | ClipKind::Shape))
                    && order.contains_key(clip.track_id.as_str())
                    && clip.start <= at
                    && at < clip.start + clip.duration
            })
            .collect();
        clips.sort_by_key(|clip| order[clip.track_id.as_str()]);
        clips
    }

    pub(crate) fn audio_tracks(
        self,
        clip: &Clip,
    ) -> (&'a [concat_project::model::AudioTrack], usize) {
        let Some(media) = self.project.media_by_id(&clip.media_id) else {
            return (&[], 0);
        };
        let index = media.audio_track_position(clip.audio_stream);
        let tracks = media.audio_tracks.as_slice();
        (if tracks.len() < 2 { &[] } else { tracks }, index)
    }

    // Lanes draw in insertion order (including ties). Only the captions
    // list and the ordered snapshot below need a chronological sort.
    pub(crate) fn lanes(self, span: Option<(f32, f32)>) -> impl Iterator<Item = &'a Clip> {
        self.timeline
            .clips
            .iter()
            .map(|clip| clip.as_ref())
            .filter(move |clip| {
                crate::panes::timeline::TimelinePane::shows(
                    span,
                    clip.start as f32,
                    clip.duration as f32,
                )
            })
    }
}

fn is_caption(clip: &Clip, track: &str) -> bool {
    clip.track_id == track && clip.kind == ClipKind::Text
}

pub(crate) fn text_body(clip: &Clip) -> &str {
    clip.text
        .as_ref()
        .map_or("", |style| style.content.as_str())
}

/// 一个片段在界面上需要的全部字段；数值与 `Clip` 一一对应。
#[derive(Clone, Debug, PartialEq)]
pub struct ClipView {
    /// 片段 id，命令用它定位目标。
    pub id: String,
    /// 所在轨道 id。
    pub track_id: String,
    /// 素材 id；文本片段为空。
    pub media_id: String,
    /// 显示名。
    pub name: String,
    /// 渲染种类。
    pub kind: ClipKind,
    /// 时间线起点（秒）。
    pub start: f64,
    /// 时间线占用时长（秒）。
    pub duration: f64,
    /// 素材内入点（秒）。
    pub source_start: f64,
    /// 线性增益，1 为原声。
    pub volume: f64,
    /// 画面缩放倍率。
    pub scale: f64,
    /// 相对画面中心的横向偏移，按画面宽度的比例。
    pub offset_x: f64,
    /// 纵向偏移，按画面高度的比例，正值向下。
    pub offset_y: f64,
    /// 顺时针旋转角度。
    pub rotation: f64,
    /// 不透明度，0 到 1。
    pub opacity: f64,
    /// 播放速度倍率，1 为常速。
    pub speed: f64,
}

impl ClipView {
    /// 从 `Clip` 抄一份显示字段；只读，不改来源。
    fn of(clip: &Clip) -> Self {
        Self {
            id: clip.id.clone(),
            track_id: clip.track_id.clone(),
            media_id: clip.media_id.clone(),
            name: clip.name.clone(),
            kind: clip.kind,
            start: clip.start,
            duration: clip.duration,
            source_start: clip.source_start,
            volume: clip.volume,
            scale: clip.scale,
            offset_x: clip.offset_x,
            offset_y: clip.offset_y,
            rotation: clip.rotation,
            opacity: clip.opacity,
            speed: clip.speed,
        }
    }
}

/// 一条轨道：轨属性 + 该轨的片段（按 `start` 升序，读的人不必再排）。
#[derive(Clone, Debug, PartialEq)]
pub struct TrackView {
    /// 轨道 id。
    pub id: String,
    /// 画面是否参与合成。
    pub visible: bool,
    /// 音频是否静音。
    pub muted: bool,
    /// 该轨片段，按时间升序。
    pub clips: Vec<ClipView>,
}

/// 一条时间线的投影。
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineView {
    /// 时间线 id。
    pub id: String,
    /// 标签名。
    pub name: String,
    /// 轨道，按模型顺序（由底向上，显示时反向排列）。
    pub tracks: Vec<TrackView>,
}

/// 一条时间线的投影：`Track` 本身不含片段，片段靠 `Clip::track_id` 归轨。
///
/// `Timeline::clips` 是插入顺序，不是时间顺序（见 `model.rs` 的字段文档），
/// 所以这里必须按 `start` 排序后再交给界面。
pub fn timeline_view(timeline: &Timeline) -> TimelineView {
    TimelineView {
        id: timeline.id.clone(),
        name: timeline.name.clone(),
        tracks: timeline
            .tracks
            .iter()
            .map(|track: &Track| {
                let mut clips: Vec<ClipView> = timeline
                    .clips
                    .iter()
                    .filter(|clip| clip.track_id == track.id)
                    .map(|clip| ClipView::of(clip))
                    .collect();
                clips.sort_by(|a, b| a.start.total_cmp(&b.start));
                TrackView {
                    id: track.id.clone(),
                    visible: track.visible,
                    muted: track.muted,
                    clips,
                }
            })
            .collect(),
    }
}

/// 整个工程的投影，顺序与 `Project::timelines` 一致。
pub fn project_view(project: &Project) -> Vec<TimelineView> {
    concat_project::overrides::visible(project)
        .timelines
        .iter()
        .map(|timeline| timeline_view(timeline))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::{DocumentSettings, from_document, to_document};
    use serde_json::json;
    use std::sync::Arc;

    fn populated() -> Project {
        with_clips(Project::new())
    }

    // Before role lanes, T1 and T2 were the two bottom rows.
    fn legacy_populated() -> Project {
        let project = from_document(&json!({
            "version": 1,
            "tracks": [{"id":"T1"}, {"id":"T2"}, {"id":"T3"}, {"id":"T4"}],
            "clips": []
        }))
        .expect("legacy four-lane project");
        assert_eq!(project.active().tracks.len(), 4);
        assert!(project.active().tracks.iter().all(|t| t.role.is_none()));
        with_clips(project)
    }

    fn with_clips(mut project: Project) -> Project {
        for (id, track, start) in [("late", "T1", 5.), ("other", "T2", 1.), ("early", "T1", 0.)] {
            let mut clip = Clip::blank(id, track, ClipKind::Text, id, start, 1.);
            clip.text = Some(concat_project::model::TextStyle {
                content: id.to_owned(),
                ..Default::default()
            });
            project.active_mut().clips.push(Arc::new(clip));
        }
        project
    }

    #[test]
    fn lane_view_borrows_the_effective_project_and_keeps_boundary_clips() {
        let project = populated();
        let view = ActiveView::new(&project);
        let ids = |span| {
            view.lanes(span)
                .map(|clip| clip.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(None), ["late", "other", "early"]);
        assert_eq!(ids(Some((1., 2.))), ["other", "early"]);
        assert_eq!(ids(Some((2., 5.))), ["late", "other"]);
        assert!(std::ptr::eq(
            view.lanes(None).next().unwrap(),
            &*project.active().clips[0]
        ));
    }

    #[test]
    fn captions_and_lanes_see_the_same_text_and_drop_a_deleted_row() {
        let mut project = populated();
        let top = project.active_mut();
        let c = Arc::make_mut(&mut top.clips[1]);
        c.text.as_mut().unwrap().content = "new".into();
        top.clips.push(Arc::new(Clip::blank(
            "pic",
            "T2",
            ClipKind::Image,
            "pic",
            0.,
            4.,
        )));
        let view = ActiveView::new(&project);
        assert!(view.has_captions("T2"));
        assert_eq!(view.captions("T1")[0].id, "early");
        assert_eq!(view.captions("T2").len(), 1);
        let row = view.caption("T2", "other").unwrap();
        assert_eq!(text_body(row), "new");
        assert!(std::ptr::eq(view.lanes(None).nth(1).unwrap(), row));
        assert!(view.caption("T1", "other").is_none());
        project.active_mut().clips.remove(1);
        let view = ActiveView::new(&project);
        assert!(!view.has_captions("T2"));
        assert!(view.caption("T2", "other").is_none());
    }

    #[test]
    fn inspector_has_no_single_chain_for_stale_or_multiple_selections() {
        let mut project = populated();
        let top = Arc::make_mut(&mut project.active_mut().clips[0]);
        top.video_effects
            .push(concat_project::model::AppliedFilter::new("adjust"));
        let view = ActiveView::new(&project);
        assert!(view.single(&[]).is_none());
        assert!(view.single(&["removed".into()]).is_none());
        assert!(view.single(&["late".into(), "other".into()]).is_none());
        let chosen = view.single(&["late".into()]).unwrap();
        assert_eq!(chosen.video_effects[0].id, "adjust");
        assert!(std::ptr::eq(chosen, view.lanes(None).next().unwrap()));
    }

    #[test]
    fn sticker_and_monitor_agree_on_visibility_and_the_exclusive_end() {
        let mut project = legacy_populated();
        let t = project.active_mut();
        t.clips.insert(
            0,
            Arc::new(Clip::blank(
                "top",
                "T2",
                ClipKind::Image,
                "sticker",
                0.,
                0.5,
            )),
        );
        let view = ActiveView::new(&project);
        assert_eq!(view.pictures(0.).last().unwrap().id, "top");
        assert_eq!(view.pictures(0.5).last().unwrap().id, "early");
        project.active_mut().tracks[1].visible = false;
        let hidden = ActiveView::new(&project);
        assert_eq!(hidden.pictures(0.).last().unwrap().id, "early");
        assert!(hidden.pictures(1.).is_empty());
    }

    #[test]
    fn audio_choices_match_stream_indices_and_clear_for_single_stream_files() {
        let mut project = populated();
        let c = Arc::make_mut(&mut project.active_mut().clips[0]);
        c.media_id = "sound".into();
        c.audio_stream = Some(9);
        let track = |index| serde_json::from_value(json!({"index": index})).unwrap();
        project.media.push(concat_project::model::MediaItem {
            id: "sound".into(),
            audio_tracks: vec![track(3), track(9)],
            ..Default::default()
        });
        let view = ActiveView::new(&project);
        let (rows, index) = view.audio_tracks(view.timeline.clip("late").unwrap());
        assert_eq!(index, 1);
        assert_eq!(rows[index].index, 9);
        project.media[0].audio_tracks.pop();
        let view = ActiveView::new(&project);
        assert_eq!(
            view.audio_tracks(view.timeline.clip("late").unwrap()),
            (&[][..], 0)
        );
    }

    #[test]
    fn a_draft_wins_over_the_saved_override_until_cancelled() {
        let original = populated();
        let visible = concat_project::overrides::project(
            &original,
            &[json!({"at": "early", "text": "saved", "s": 1.5})],
        );
        let mut draft = visible.clone();
        let clip = draft.active_mut().clip_mut("early").unwrap();
        clip.text.as_mut().unwrap().content = "draft".into();
        clip.scale = 2.;
        let view = ActiveView::new(&draft);
        let caption = view.caption("T1", "early").unwrap();
        assert_eq!(text_body(caption), "draft");
        assert!(std::ptr::eq(
            caption,
            view.single(&["early".into()]).unwrap()
        ));
        assert_eq!(view.pictures(0.)[0].scale, 2.);
        let restored = ActiveView::new(&visible);
        assert_eq!(text_body(restored.captions("T1")[0]), "saved");
        assert_eq!(restored.pictures(0.)[0].scale, 1.5);
        assert_eq!(text_body(original.active().clip("early").unwrap()), "early");
    }

    #[test]
    fn projection_is_pure() {
        let mut project = legacy_populated();
        project
            .extra
            .insert("overrides".into(), json!([{"at":"early","s":1.25}]));
        let before = project.clone();
        let view = project_view(&project);
        assert_eq!(view, project_view(&project));
        assert_eq!(view[0].tracks[0].clips[0].scale, 1.25);
        assert_eq!(project.active().clip("early").unwrap().scale, 1.);
        assert_eq!(project, before);
    }

    #[test]
    fn role_lanes_project_bottom_to_top_and_only_visible_pictures_reach_the_monitor() {
        let mut project = Project::new();
        // Insert from the top down so insertion order cannot satisfy the layering check.
        for (id, lane, kind) in [
            ("caption", "T3", ClipKind::Text),
            ("sticker", "T2", ClipKind::Image),
            ("footage", "T1", ClipKind::Video),
            ("dialogue", "T4", ClipKind::Audio),
            ("music", "T5", ClipKind::Audio),
        ] {
            let clip = Clip::blank(id, lane, kind, id, 0., 1.);
            project.active_mut().clips.push(Arc::new(clip));
        }
        let view = project_view(&project);
        let rows: Vec<_> = view[0]
            .tracks
            .iter()
            .map(|track| {
                assert_eq!(track.clips.len(), 1);
                (track.id.as_str(), track.clips[0].id.as_str())
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("T5", "music"),
                ("T4", "dialogue"),
                ("T1", "footage"),
                ("T2", "sticker"),
                ("T3", "caption"),
            ]
        );
        let pictures = ActiveView::new(&project).pictures(0.);
        let ids: Vec<_> = pictures.iter().map(|clip| clip.id.as_str()).collect();
        assert_eq!(ids, ["footage", "sticker", "caption"]);
        project.active_mut().tracks[4].visible = false;
        let hidden = ActiveView::new(&project);
        assert_eq!(hidden.pictures(0.).last().unwrap().id, "sticker");
        assert!(hidden.pictures(1.).is_empty());
    }

    #[test]
    fn projection_sorted_by_start() {
        let project = legacy_populated();
        let view = timeline_view(project.active());
        let ids = |n: usize| {
            view.tracks[n]
                .clips
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(0), ["early", "late"]);
        assert_eq!(ids(1), ["other"]);
        assert_eq!(view.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), 3);
        assert_eq!(project.active().clips[0].id, "late");
    }

    #[test]
    fn every_clip_lands_on_exactly_one_track() {
        let project = populated();
        let timeline = project.active();
        let view = timeline_view(timeline);
        let mut seen = std::collections::HashSet::new();
        for track in &view.tracks {
            for clip in &track.clips {
                assert!(seen.insert(clip.id.as_str()));
                assert_eq!(timeline.clip(&clip.id).unwrap().track_id, track.id);
            }
        }
        assert_eq!(seen.len(), timeline.clips.len());
    }

    #[test]
    fn clips_are_time_ordered_within_a_track() {
        let mut project = legacy_populated();
        project.active_mut().clips.push(Arc::new(Clip::blank(
            "before", "T2", ClipKind::Text, "before", 0., 1.,
        )));
        let view = timeline_view(project.active());
        for track in &view.tracks {
            assert!(track.clips.windows(2).all(|p| p[0].start <= p[1].start));
        }
        assert_eq!(view.tracks[1].clips[0].id, "before");
    }

    #[test]
    fn equal_start_keeps_insertion_order() {
        let mut project = legacy_populated();
        project.active_mut().clips.push(Arc::new(Clip::blank(
            "also-early", "T1", ClipKind::Text, "same", 0., 1.,
        )));
        let view = timeline_view(project.active());
        let first = &view.tracks[0].clips;
        assert_eq!((first[0].id.as_str(), first[1].id.as_str()), ("early", "also-early"));
    }

    #[test]
    fn projection_preserves_unknown() {
        let settings = DocumentSettings {
            name: "Projection".into(),
            width: 1920,
            height: 1080,
            rate_num: 30,
            rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        let mut doc = to_document(&settings, &legacy_populated());
        doc["future"] = json!({"v":[11,42]});
        doc["timelines"][0]["clips"][0]["futureClip"] = json!("keep");
        let held = json!({"kind":"future-kind","id":"hold","trackId":"T1","data":[42]});
        doc["timelines"][0]["clips"]
            .as_array_mut()
            .unwrap()
            .push(held.clone());
        let project = from_document(&doc).unwrap();
        let before = to_document(&settings, &project);
        assert_eq!(project_view(&project)[0].tracks[0].clips.len(), 2);
        let after = to_document(&settings, &project);
        assert_eq!(before, after);
        assert_eq!(after["future"], doc["future"]);
        let clips = &after["timelines"][0]["clips"];
        assert_eq!(clips[0]["futureClip"], "keep");
        assert!(clips.as_array().unwrap().contains(&held));
        assert_eq!(after["clips"], *clips);
    }
}
