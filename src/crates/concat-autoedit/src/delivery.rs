// SPDX-License-Identifier: AGPL-3.0-or-later
//! A complete chat reply can offer one local edit script for human review.

use crate::{Candidate, Session};
use concat_project::Command;
use serde::Deserialize;
use serde_json::value::Value;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    #[serde(rename = "bobbycatScript")]
    script: Value,
}

// ClipPatch replaces each chain wholesale. A tint in the audio chain can
// silently erase sound effects without changing a single video frame.
pub(crate) fn invalid_tint(cmd: &Command) -> bool {
    let Command::UpdateClip { patch, .. } = cmd else {
        return false;
    };
    let range = |id: &str| match id {
        "cool" | "concat.cool" => Some(7000.0..=11000.0),
        "warm" | "concat.warm" => Some(3000.0..=6000.0),
        _ => None,
    };
    patch
        .filters
        .iter()
        .flatten()
        .any(|f| range(&f.id).is_some())
        || patch.video_effects.iter().flatten().any(|f| {
            matches!(
                (range(&f.id), f.params.get("temperature")),
                (Some(bounds), Some(value)) if !bounds.contains(value)
            )
        })
}

/// Read only the final structured response, never a fragment of prose or a tool result.
pub fn parse(reply: &str, end: f64) -> Result<String, &'static str> {
    let script = payload(reply)?;
    validate(&script, end)?;
    Ok(script.to_string())
}

/// Comparisons are opt-in. A single-script request still rejects arrays.
pub fn parse_pair(reply: &str, end: f64) -> Result<String, &'static str> {
    let scripts = payload(reply)?;
    let [a, b] = pair(&scripts)?;
    validate(a, end)?;
    validate(b, end)?;
    Ok(scripts.to_string())
}

fn pair(scripts: &Value) -> Result<[&Value; 2], &'static str> {
    match scripts.as_array().map(Vec::as_slice) {
        Some([a, b]) if a["id"] != b["id"] && a["commands"] != b["commands"] => Ok([a, b]),
        _ => Err("请生成两份编号和剪辑内容均不同的独立方案"),
    }
}

fn payload(reply: &str) -> Result<Value, &'static str> {
    let raw = reply.trim();
    let body = raw
        .strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(raw);
    let malformed = "脚本格式错误，请重新生成完整的剪辑脚本";
    let Envelope { script } = serde_json::from_str(body).map_err(|_| malformed)?;
    Ok(script)
}

fn validate(script: &Value, end: f64) -> Result<(), &'static str> {
    let malformed = "脚本格式错误，请重新生成完整的剪辑脚本";
    let candidate: Candidate = serde_json::from_value(script.clone()).map_err(|_| malformed)?;
    if candidate.id.trim().is_empty() || candidate.title.trim().is_empty() || candidate.is_empty() {
        return Err(malformed);
    }
    for cmd in &candidate.commands {
        // Reject out-of-range values before the interactive editor can clamp them.
        if invalid_tint(cmd) {
            return Err("请把调色写入视频效果 videoEffects 并核对色温，filters 仅用于音频");
        }
        let invalid = match cmd {
            Command::Batch { .. } => return Err("脚本格式错误，不能嵌套整组命令"),
            Command::AddMedia { item }
            | Command::FillSlot { item, .. }
            | Command::ConsolidateClips { item, .. } => {
                let path = Path::new(&item.path);
                if !path.is_absolute()
                    || item.path.starts_with(r"\\")
                    || item.path.starts_with("//")
                    || !path.is_file()
                {
                    return Err("素材路径缺失或不可用，请检查本地文件");
                }
                false
            }
            Command::AddTextClip {
                start,
                duration,
                offset_y,
                ..
            } => {
                *start < 0.
                    || *start >= end
                    || duration.is_some_and(|d| d < 1. / 60. || start + d > end + 0.000001)
                    || offset_y.is_some_and(|y| y.abs() > 1.)
            }
            Command::UpdateClip { patch, .. } => {
                patch.opacity.is_some_and(|v| !(0.0..=1.0).contains(&v))
            }
            _ => false,
        };
        if invalid {
            return Err("脚本命令越界，请检查片段范围和参数");
        }
    }
    Ok(())
}

// InsertDesignClips is deliberately not a wire command. Persist only the
// selection. Rebuild it from the saved project's own clips on every trial.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SelectedCut {
    local_cut: String,
    recipe: Value,
    title: String,
    reason: String,
}

impl SelectedCut {
    fn candidate(&self, project: &concat_project::Project) -> Result<Candidate, &'static str> {
        let stale = "选段已过期或素材缺失，请重新选段";
        let Command::Batch { mut commands } = crate::highlights::apply(
            project, self.recipe.clone(), vec![self.local_cut.clone()]
        ).map_err(|_| stale)? else { return Err(stale) };
        if matches!(commands.first(), Some(Command::SetTimelineVideo { video, .. }) if *video == project.active().video) {
            commands.retain(|c| !matches!(c, Command::SetTimelineVideo { .. }));
        }
        let mut candidate = Candidate::new(&self.local_cut, &self.title, commands);
        candidate.rationale.clone_from(&self.reason);
        Ok(candidate)
    }
}

/// Check an offered selection against the live edit before queuing its local trial.
pub fn selected_cut(project: &concat_project::Project, recipe: Value, id: &str, title: String, reason: &str) -> Result<String, &'static str> {
    let cut = SelectedCut { local_cut: id.into(), recipe, title, reason: reason.into() };
    cut.candidate(project)?;
    serde_json::to_string(&cut).map_err(|_| "无法保存选段")
}

/// Run through the same all-or-nothing check as the paste field, without adopting.
pub fn trial(path: &Path, script: String) -> Result<Session, &'static str> {
    if !path.join("concat.json").is_file() {
        return Err("工程路径缺失，请重新打开工程");
    }
    if script.trim_start().starts_with('[') {
        let scripts: Value = serde_json::from_str(&script).map_err(|_| "方案数据损坏")?;
        return Session::compare(path, pair(&scripts)?)
            .ok_or("两份方案未全部通过副本试跑，请检查目标片段与参数");
    }
    let session = if let Ok(cut) = serde_json::from_str::<SelectedCut>(&script) {
        let error = "无法读取选段对应的工程";
        let data = std::fs::read(path.join("concat.json")).map_err(|_| error)?;
        let doc = serde_json::from_slice(&data).map_err(|_| error)?;
        let project = concat_project::from_document(&doc).ok_or(error)?;
        Session::checked_cut(path, cut.candidate(&project)?)
    } else {
        let mut session = Session::script(script);
        session.ask(path);
        session
    };
    if session.adoptable() != 1 {
        return Err("脚本试跑失败，命令越界、目标缺失或部分命令未生效");
    }
    Ok(session)
}
