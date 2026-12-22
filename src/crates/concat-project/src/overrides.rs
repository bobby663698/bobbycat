// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sparse manual edits. The editor owns the source. Draw and inspect a copy
//! with rows applied in document order, including rows loaded from disk.

use crate::model::{Clip, Project, TextStyle};
use serde_json::{Value, json};
use std::sync::Arc;

/// Resolve a project read from a saved proposal or a scratch preview.
pub fn visible(project: &Project) -> std::borrow::Cow<'_, Project> {
    match project.extra.get("overrides").and_then(Value::as_array) {
        Some(rows) if !rows.is_empty() => std::borrow::Cow::Owned(self::project(project, rows)),
        _ => std::borrow::Cow::Borrowed(project),
    }
}

/// "at" is a persistent clip ID. Translation is in canvas fractions,
/// scale is a factor and rotation is in degrees, like SetClipTransform.
pub fn project(base: &Project, rows: &[Value]) -> Project {
    let mut view = base.clone();
    if rows.is_empty() {
        view.extra.remove("overrides");
        return view;
    }
    view.extra
        .insert("overrides".into(), Value::Array(rows.to_vec()));
    for row in rows {
        let Some(at) = row["at"].as_str() else {
            continue;
        };
        let Some(timeline) = view.timelines.iter_mut().find(|t| t.clip(at).is_some()) else {
            // Keep a dangling row. A subsequent undo may bring its target back.
            continue;
        };
        if let Some(clip) = Arc::make_mut(timeline).clip_mut(at) {
            overlay(clip, row);
        }
    }
    view
}

pub(crate) fn overlay(clip: &mut Clip, row: &Value) {
    if let (Some(x), Some(y)) = (row["t"][0].as_f64(), row["t"][1].as_f64()) {
        clip.offset_x = x;
        clip.offset_y = y;
    }
    if let Some(s) = row["s"].as_f64() {
        clip.scale = s;
    }
    if let Some(r) = row["r"].as_f64() {
        clip.rotation = r;
    }
    let style = &row["style"];
    if let Some(x) = style["stretchX"].as_f64() {
        clip.stretch_x = x;
    }
    if let Some(y) = style["stretchY"].as_f64() {
        clip.stretch_y = y;
    }
    if let Some(opacity) = style["clipOpacity"].as_f64() {
        clip.opacity = opacity;
    }
    if let Some(title) = &mut clip.text {
        if let Some(content) = row["text"].as_str() {
            title.set_content(content.to_owned(), None);
            clip.name = crate::commands::first_line(content);
        }
        if let Some(changes) = style.as_object() {
            let mut current = json!(title);
            for (key, value) in changes {
                if key != "content" {
                    current[key] = value.clone();
                }
            }
            if let Ok(updated) = serde_json::from_value::<TextStyle>(current) {
                *title = updated;
            }
        }
    }
    *clip = clip.clone().tidy();
}

/// Record only the fields the person actually changed. A later base edit to a
/// different property (e.g. a font change under a colour correction) still shows.
pub fn between(before: &Clip, after: &Clip) -> Option<Value> {
    let mut row = json!({"at": before.id});
    if (before.offset_x, before.offset_y) != (after.offset_x, after.offset_y) {
        row["t"] = json!([after.offset_x, after.offset_y]);
    }
    if before.scale != after.scale {
        row["s"] = json!(after.scale);
    }
    if before.rotation != after.rotation {
        row["r"] = json!(after.rotation);
    }
    if before.stretch_x != after.stretch_x {
        row["style"]["stretchX"] = json!(after.stretch_x);
    }
    if before.stretch_y != after.stretch_y {
        row["style"]["stretchY"] = json!(after.stretch_y);
    }
    if before.opacity != after.opacity {
        row["style"]["clipOpacity"] = json!(after.opacity);
    }
    if let (Some(a), Some(b)) = (&before.text, &after.text)
        && a != b
    {
        if a.content != b.content {
            row["text"] = json!(b.content);
            // Replay treats the whole line as one edit. Separate replacements may
            // leave the original runs intact even though replay would erase them.
            if !a.runs.is_empty() && a.runs == b.runs {
                let mut replay = a.clone();
                replay.set_content(b.content.clone(), None);
                if replay.runs != b.runs {
                    row["style"]["runs"] = json!(b.runs);
                }
            }
        }
        let old = json!(a);
        let new = json!(b);
        // Include removed optional fields (e.g. clearing highlights or runs).
        for key in old.as_object()?.keys().chain(new.as_object()?.keys()) {
            if key != "content" && old[key] != new[key] {
                row["style"][key] = new[key].clone();
            }
        }
    }
    (row.as_object()?.len() > 1).then_some(row)
}

/// Consecutive updates of one control form one reversible gesture. A new
/// property or another clip always gets a new row, even within a typing burst.
pub fn same_control(a: &Value, b: &Value) -> bool {
    fn keys(v: &Value) -> impl Iterator<Item = &String> {
        v.as_object().into_iter().flat_map(|obj| obj.keys())
    }
    a["at"] == b["at"] && keys(a).eq(keys(b)) && keys(&a["style"]).eq(keys(&b["style"]))
}
