// SPDX-License-Identifier: AGPL-3.0-or-later
//! Invert only the fields touched by one window tool. Never walk the editor undo stack.

use concat_project::Project;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Slot {
    Absent,
    Value(Value),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Delta {
    pub path: Vec<String>,
    pub before: Slot,
    pub after: Slot,
    index: usize,
}

fn index(items: &[Value]) -> Option<std::collections::HashMap<&str, &Value>> {
    let mut by_id = std::collections::HashMap::with_capacity(items.len());
    for item in items {
        let id = item["id"].as_str()?;
        if id.is_empty() || by_id.insert(id, item).is_some() {
            return None;
        }
    }
    Some(by_id)
}

fn diff(path: &mut Vec<String>, a: &Value, b: &Value, out: &mut Vec<Delta>) {
    if a == b {
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for key in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                path.push(key.clone());
                match (x.get(key), y.get(key)) {
                    (Some(l), Some(r)) => diff(path, l, r, out),
                    (l, r) => out.push(Delta {
                        path: path.clone(),
                        before: l.cloned().map_or(Slot::Absent, Slot::Value),
                        after: r.cloned().map_or(Slot::Absent, Slot::Value),
                        index: 0,
                    }),
                }
                path.pop();
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            let pair = index(x).zip(index(y)).filter(|(left, right)| {
                let old = x
                    .iter()
                    .filter_map(|v| v["id"].as_str())
                    .filter(|id| right.contains_key(*id));
                let new = y
                    .iter()
                    .filter_map(|v| v["id"].as_str())
                    .filter(|id| left.contains_key(*id));
                old.eq(new)
            });
            let Some((left, right)) = pair else {
                out.push(Delta {
                    path: path.clone(),
                    before: Slot::Value(a.clone()),
                    after: Slot::Value(b.clone()),
                    index: 0,
                });
                return;
            };
            for (i, old) in x.iter().enumerate() {
                path.push(old["id"].as_str().unwrap().into());
                if let Some(new) = right.get(old["id"].as_str().unwrap()) {
                    diff(path, old, new, out);
                } else {
                    out.push(Delta {
                        path: path.clone(),
                        before: Slot::Value(old.clone()),
                        after: Slot::Absent,
                        index: i,
                    });
                }
                path.pop();
            }
            for new in y
                .iter()
                .filter(|n| !left.contains_key(n["id"].as_str().unwrap()))
            {
                path.push(new["id"].as_str().unwrap().into());
                out.push(Delta {
                    path: path.clone(),
                    before: Slot::Absent,
                    after: Slot::Value(new.clone()),
                    index: 0,
                });
                path.pop();
            }
        }
        _ => out.push(Delta {
            path: path.clone(),
            before: Slot::Value(a.clone()),
            after: Slot::Value(b.clone()),
            index: 0,
        }),
    }
}

pub(super) fn between(before: &Project, after: &Project) -> Vec<Delta> {
    let mut out = vec![];
    if let (Ok(a), Ok(b)) = (serde_json::to_value(before), serde_json::to_value(after)) {
        diff(&mut vec![], &a, &b, &mut out);
    }
    out
}

fn revert(root: &mut Value, delta: &Delta) -> Option<()> {
    let (key, parents) = delta.path.split_last()?;
    let mut node = root;
    for id in parents {
        node = match node {
            Value::Object(obj) => obj.get_mut(id)?,
            Value::Array(arr) => arr.iter_mut().find(|v| v["id"] == id.as_str())?,
            _ => return None,
        };
    }
    match node {
        Value::Object(obj) => {
            if obj.get(key).cloned().map_or(Slot::Absent, Slot::Value) != delta.after {
                return None;
            }
            match &delta.before {
                Slot::Absent => {
                    obj.remove(key);
                }
                Slot::Value(v) => {
                    obj.insert(key.clone(), v.clone());
                }
            }
        }
        Value::Array(arr) => {
            let pos = arr.iter().position(|v| v["id"] == key.as_str());
            if pos.map_or(Slot::Absent, |i| Slot::Value(arr[i].clone())) != delta.after {
                return None;
            }
            if let Some(i) = pos {
                arr.remove(i);
            }
            if let Slot::Value(v) = &delta.before {
                arr.insert(delta.index.min(arr.len()), v.clone());
            }
        }
        _ => return None,
    }
    Some(())
}

pub(super) fn inverse(project: &Project, changes: &[Delta]) -> Option<Project> {
    let mut data = serde_json::to_value(project).ok()?;
    for delta in changes {
        revert(&mut data, delta)?;
    }
    let restored: Project = serde_json::from_value(data.clone()).ok()?;
    // Reject a lossy decode or a dependency acquired since the edit.
    if serde_json::to_value(&restored).ok()? != data
        || restored.timelines.is_empty()
        || !restored
            .timelines
            .iter()
            .any(|t| t.id == restored.active_timeline_id)
    {
        return None;
    }
    for tl in &restored.timelines {
        for clip in &tl.clips {
            if !tl.tracks.iter().any(|t| t.id == clip.track_id)
                || (!clip.media_id.is_empty()
                    && project.media.iter().any(|m| m.id == clip.media_id)
                    && !restored.media.iter().any(|m| m.id == clip.media_id))
            {
                return None;
            }
        }
    }
    Some(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn later_edits_survive_but_conflicting_ones_are_refused() {
        let a = json!({"clips":[{"id":"a","x":1,"y":1}]});
        let b = json!({"clips":[{"id":"a","x":2,"y":1},{"id":"b"}]});
        let mut d = vec![];
        diff(&mut vec![], &a, &b, &mut d);
        let mut now = json!({"clips":[{"id":"c"},{"id":"a","x":2,"y":3},{"id":"b"}]});
        for entry in &d {
            revert(&mut now, entry).unwrap();
        }
        assert_eq!(now, json!({"clips":[{"id":"c"},{"id":"a","x":1,"y":3}]}));
        assert!(revert(&mut now, &d[0]).is_none());
    }
}
