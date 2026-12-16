// SPDX-License-Identifier: AGPL-3.0-or-later

//! Auto-edit tools address the same open session as timeline_read. The
//! destination host reconstructs and applies the edit under the session lock.

use concat_api::{ApiError, Request};
use concat_autoedit::highlights;
use concat_project::Project;
use serde_json::{Value, json};

use crate::{backend::Backend, summary};

fn path(arguments: &mut Value) -> Result<String, ApiError> {
    arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("path"))
        .and_then(|v| {
            v.as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| ApiError::invalid("请指定已打开工程的路径。"))
}

fn snapshot(path: &str, backend: &mut dyn Backend) -> Result<Project, ApiError> {
    let mut view = backend.call(Request::ProjectGet {
        path: path.to_owned(),
    })?;
    highlights::from_view(view["project"].take())
        .map_err(|err| ApiError::failed(format!("无法读取当前工程时间线。{err}")))
}

pub(crate) fn plan(mut arguments: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = path(&mut arguments)?;
    let project = snapshot(&path, backend)?;
    highlights::plan(&project, arguments).map_err(ApiError::invalid)
}

pub(crate) fn preview(mut arguments: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = path(&mut arguments)?;
    let id = arguments["candidate_id"]
        .as_str()
        .ok_or_else(|| ApiError::invalid("请选择一个候选片段。"))?;
    let frame = arguments["frame"]
        .as_u64()
        .ok_or_else(|| ApiError::invalid("帧编号必须为从 0 开始的整数。"))?;
    let project = snapshot(&path, backend)?;
    let time = highlights::preview(&project, id, frame).map_err(ApiError::invalid)?;
    let video = project.active().video;
    let mut picture = backend.call(Request::PreviewFrame {
        path,
        time,
        output: None,
        width: Some(video.width),
        height: Some(video.height),
    })?;
    if picture["width"] != video.width
        || picture["height"] != video.height
        || picture["png"].as_str().is_none_or(str::is_empty)
    {
        return Err(ApiError::failed("预览图为空或尺寸与工程不一致。"));
    }
    Ok(json!({ "base64_png": picture["png"].take() }))
}

pub(crate) fn apply(mut arguments: Value, backend: &mut dyn Backend) -> Result<Value, ApiError> {
    let path = path(&mut arguments)?;
    let candidate_ids: Vec<String> = serde_json::from_value(arguments["candidate_ids"].take())
        .map_err(|_| ApiError::invalid("请提供候选编号列表。"))?;
    let view = backend.call(Request::AutoeditApply {
        path,
        recipe: arguments["recipe"].take(),
        candidate_ids,
    })?;
    Ok(json!({
        "batch_id": view["project"]["activeTimelineId"],
        "summary": summary::view(&view),
        "dirty": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{Clip, ClipKind, TextStyle};

    #[test]
    fn plan_and_preview_only_read_the_open_snapshot_and_apply_submits_once() {
        struct Probe(Vec<Request>);
        impl Backend for Probe {
            fn describe(&self) -> Value {
                Value::Null
            }

            fn call(&mut self, request: Request) -> Result<Value, ApiError> {
                let response = match &request {
                    Request::ProjectGet { .. } => {
                        let mut project = Project::new();
                        let video = Clip::blank("c1", "T3", ClipKind::Video, "采访", 0.0, 10.0);
                        let mut caption = Clip::blank("c2", "T2", ClipKind::Text, "字幕", 3.0, 4.0);
                        caption.text = Some(TextStyle {
                            content: "这里是现场。".into(),
                            ..Default::default()
                        });
                        project.active_mut().clips = vec![video.into(), caption.into()];
                        json!({"project": project})
                    }
                    Request::PreviewFrame {
                        time,
                        width,
                        height,
                        output,
                        ..
                    } => {
                        assert_eq!((*time, *width, *height), (4.0, Some(1920), Some(1080)));
                        assert!(output.is_none());
                        json!({"png":"test-image","width":1920,"height":1080})
                    }
                    Request::AutoeditApply { candidate_ids, .. } => {
                        assert_eq!(candidate_ids.len(), 1);
                        json!({"project":{"activeTimelineId":"tl2"}})
                    }
                    _ => panic!("unexpected request"),
                };
                self.0.push(request);
                Ok(response)
            }
        }
        let mut backend = Probe(Vec::new());
        let result = plan(
            json!({"path":"open","target":"vertical","genre":"monologue_insight",
            "soft_min":1,"safety_max":10,"n_clips":1}),
            &mut backend,
        )
        .unwrap();
        let id = &result["candidates"][0]["id"];
        let image = preview(
            json!({"path":"open","candidate_id":id,"frame":30}),
            &mut backend,
        )
        .unwrap();
        assert_eq!(image["base64_png"], "test-image");
        let adopted = apply(
            json!({"path":"open","recipe":result["recipe"],"candidate_ids":[id]}),
            &mut backend,
        )
        .unwrap();
        assert_eq!(adopted["batch_id"], "tl2");
        assert_eq!(adopted["dirty"], true);
        assert!(matches!(
            backend.0.as_slice(),
            [
                Request::ProjectGet { .. },
                Request::ProjectGet { .. },
                Request::PreviewFrame { .. },
                Request::AutoeditApply { .. }
            ]
        ));
    }
}
