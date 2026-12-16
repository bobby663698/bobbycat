// SPDX-License-Identifier: AGPL-3.0-or-later

#![expect(dead_code, reason = "The scalar draft adapter is retained for view-only callers.")]

//! 面板编辑中的临时草稿：只活在 UI 层，永不进入 `Project`。
//!
//! 见 `project_view` 的三条铁律。草稿只是"屏幕上还没提交的样子"，
//! 单字段适配器保留原有显示名和变换接口。桌面编辑用同一草稿槽保存活动时间线，
//! 提交时由 Studio 逐字段比较并分派到已有命令与手改路径。

use crate::project_view::TimelineView;
use concat_project::model::{Project, Timeline};
use std::borrow::Cow;
use std::sync::Arc;

/// 一份未提交的编辑。
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    /// 正在输入的文本。
    Text {
        /// 目标片段 id。
        clip_id: String,
        /// 正在改的字段名，用于回报与调试。
        field: &'static str,
        /// 当前输入内容。
        value: String,
    },
    /// 正在拖动的画面参数。
    Transform {
        /// 目标片段 id。
        clip_id: String,
        /// 横向偏移。
        offset_x: f64,
        /// 纵向偏移。
        offset_y: f64,
        /// 缩放倍率。
        scale: f64,
        /// 旋转角度。
        rotation: f64,
    },
}

/// 面板共享的草稿槽：同一时刻只有一份未提交编辑。
pub struct DraftStore<D = Draft> {
    current: Option<D>,
}

impl<D> Default for DraftStore<D> {
    fn default() -> Self {
        Self { current: None }
    }
}

impl<D> DraftStore<D> {
    /// 开始一份草稿，替换掉未提交的旧草稿。
    pub fn begin(&mut self, draft: D) {
        self.current = Some(draft);
    }

    /// 丢弃当前草稿。
    pub fn clear(&mut self) {
        self.current = None;
    }

    /// 当前草稿，只读。
    pub fn current(&self) -> Option<&D> {
        self.current.as_ref()
    }

    pub(crate) fn current_mut(&mut self) -> Option<&mut D> {
        self.current.as_mut()
    }

    pub(crate) fn take(&mut self) -> Option<D> {
        self.current.take()
    }

    pub(crate) fn is_some(&self) -> bool {
        self.current.is_some()
    }

    pub(crate) fn is_none(&self) -> bool {
        self.current.is_none()
    }
}

/// Timeline and its inspector commit belong to the same gesture. A lane
/// or stage drag has no inspector targets and owns its own release action.
pub(crate) struct TimelineDraft {
    timeline: Arc<Timeline>,
    pub(crate) targets: Vec<String>,
    pub(crate) pending: bool,
    pub(crate) timer: slint::Timer,
}

impl TimelineDraft {
    pub(crate) fn new(project: &Project, targets: Vec<String>) -> Self {
        // Project::active falls back to the first timeline for stale IDs.
        let active = project
            .timelines
            .iter()
            .find(|t| t.id == project.active_timeline_id)
            .unwrap_or(&project.timelines[0]);
        Self {
            timeline: Arc::clone(active),
            targets,
            pending: false,
            timer: slint::Timer::default(),
        }
    }

    pub(crate) fn active(&self) -> &Timeline {
        &self.timeline
    }

    pub(crate) fn active_mut(&mut self) -> &mut Timeline {
        Arc::make_mut(&mut self.timeline)
    }
}

impl DraftStore<TimelineDraft> {
    /// Only the renderer requires a whole Project. Borrow it when idle;
    /// during a drag substitute the draft timeline just for this frame.
    pub(crate) fn for_render<'a>(&self, project: &'a Project) -> Cow<'a, Project> {
        let Some(draft) = self.current() else {
            return Cow::Borrowed(project);
        };
        let Some(index) = project
            .timelines
            .iter()
            .position(|t| t.id == draft.timeline.id)
        else {
            return Cow::Borrowed(project);
        };
        let mut frame = project.clone();
        frame.timelines[index] = Arc::clone(&draft.timeline);
        Cow::Owned(frame)
    }
}

impl DraftStore {
    /// 把草稿叠加到视图上，得到"屏幕上该显示的样子"；不改入参。
    ///
    /// 目前每次克隆整条视图（O(n)）。若某条时间线片段极多且拖动掉帧，
    /// 再改成只克隆被改的那一个片段，接口不变。
    pub fn overlay(&self, view: &TimelineView) -> TimelineView {
        let Some(draft) = &self.current else {
            return view.clone();
        };
        let mut out = view.clone();
        for track in &mut out.tracks {
            for clip in &mut track.clips {
                match draft {
                    Draft::Text { clip_id, value, .. } if &clip.id == clip_id => {
                        clip.name = value.clone();
                    }
                    Draft::Transform {
                        clip_id,
                        offset_x,
                        offset_y,
                        scale,
                        rotation,
                    } if &clip.id == clip_id => {
                        clip.offset_x = *offset_x;
                        clip.offset_y = *offset_y;
                        clip.scale = *scale;
                        clip.rotation = *rotation;
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

/// 草稿提交后的编辑意图，由 studio 层转成 `concat_project::commands::Command`。
#[derive(Clone, Debug, PartialEq)]
pub enum EditIntent {
    /// 改片段显示名。
    RenameClip {
        /// 目标片段 id。
        clip_id: String,
        /// 新名字。
        name: String,
    },
    /// 改画面变换。
    Transform {
        /// 目标片段 id。
        clip_id: String,
        /// 横向偏移。
        offset_x: f64,
        /// 纵向偏移。
        offset_y: f64,
        /// 缩放倍率。
        scale: f64,
        /// 旋转角度。
        rotation: f64,
    },
}

/// 把草稿转成编辑意图；没有草稿时返回 `None`。
pub fn commit(draft: &Draft) -> Option<EditIntent> {
    match draft {
        Draft::Text { clip_id, value, .. } => Some(EditIntent::RenameClip {
            clip_id: clip_id.clone(),
            name: value.clone(),
        }),
        Draft::Transform {
            clip_id,
            offset_x,
            offset_y,
            scale,
            rotation,
        } => Some(EditIntent::Transform {
            clip_id: clip_id.clone(),
            offset_x: *offset_x,
            offset_y: *offset_y,
            scale: *scale,
            rotation: *rotation,
        }),
    }
}
