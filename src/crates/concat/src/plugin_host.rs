// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The host side of a live plugin session.
//!
//! [`concat_plugin::bridge`] moves lines between a child and a host; this
//! module decides what those lines mean. A line is parsed with
//! [`Call::parse`], judged against the plugin's grant and path roots, then
//! handed to [`Api::dispatch`] unchanged - no API request type is added
//! here, so a change to the plugin vocabulary cannot force a change to the
//! editor's RPC.
//!
//! Every refusal carries `plugin.denied` in `data.code`. That string is the
//! contract the plugin branches on; the JSON-RPC number only classifies
//! the transport. The number is chosen in one place, from
//! [`paths::Reason::top_level`].
//!
//! A session keeps the child alive for the whole bridge loop. The pipes are
//! taken out of the [`PluginProcess`] and owned by the bridge thread, so
//! dropping the session kills the child and the bridge sees EOF.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;

use concat_api::Api;
use concat_api::message::{ApiError, ErrorCode, Response};
use concat_api::rpc::{Call, Id, Message};
use concat_plugin::Manifest;
use concat_plugin::bridge::{self, Host};
use concat_plugin::loader::PluginProcess;
use concat_plugin::paths::{self, Context, Kind, Root};
use concat_plugin::permissions::{self, DENIED, Grant, Refusal, Roots};
use serde_json::{Map, Value, json};

/// Largest line the bridge accepts from a plugin while it is running.
pub const LINE_CAP: usize = 64 * 1024;

/// The host a plugin talks to: one API, one grant, one set of roots.
pub struct PluginHost {
    api: Api,
    grant: Grant,
    read: Vec<Root>,
    write: Vec<Root>,
}

impl PluginHost {
    /// Builds a host for one plugin, resolving its roots against `ctx`.
    ///
    /// A manifest whose roots cannot be resolved is refused here, before
    /// any call is dispatched, with the same `Denied` a load-time check
    /// would have produced.
    pub fn new(api: Api, manifest: &Manifest, ctx: &Context) -> Result<PluginHost, paths::Denied> {
        let (read, write) = manifest.roots(ctx)?;
        Ok(PluginHost {
            api,
            grant: Grant::new(manifest.permissions.capabilities.iter().copied()),
            read,
            write,
        })
    }
}

/// The number a path refusal gets, chosen once from the reason's mood.
fn number(reason: paths::Reason) -> ErrorCode {
    match reason.top_level() {
        Kind::Invalid => ErrorCode::Invalid,
        Kind::Failed => ErrorCode::Failed,
        Kind::Refused => ErrorCode::Refused,
    }
}

/// A refusal frame. `data.code` is the stable string, never the number.
fn denied(
    id: Option<Id>,
    code: ErrorCode,
    message: String,
    mut data: Map<String, Value>,
) -> String {
    data.insert("code".to_owned(), Value::from(DENIED));
    json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(Value::Null),
        "error": {
            "code": code.number(),
            "message": message,
            "data": Value::Object(data),
        },
    })
    .to_string()
}

/// A capability refusal, with the field a plugin can act on.
fn refusal(id: Option<Id>, method: &str, why: Refusal) -> String {
    let (code, message, field, value) = match why {
        Refusal::Denied { capability } => (
            ErrorCode::Refused,
            format!("插件没有申请 {} 能力", capability.unwrap_or("相应的")),
            "capability",
            capability.map_or(Value::Null, Value::from),
        ),
        Refusal::Closed { why } => (
            ErrorCode::Refused,
            format!("插件不允许调用 {method}"),
            "why",
            Value::from(why),
        ),
        Refusal::Unknown => (
            ErrorCode::Invalid,
            format!("未知方法 {method}"),
            "method",
            Value::from(method),
        ),
    };
    let mut data = Map::new();
    data.insert(field.to_owned(), value);
    denied(id, code, message, data)
}

/// The string values of `field`, whether it is one string or an array.
fn strings<'a>(object: &'a Map<String, Value>, field: &str) -> Vec<&'a str> {
    match object.get(field) {
        Some(Value::String(text)) => vec![text.as_str()],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

impl Host for PluginHost {
    fn request(&mut self, line: &str) -> Option<String> {
        let call = match Call::parse(line) {
            Ok(call) => call,
            Err((id, error)) => {
                return Some(
                    Message::Reply {
                        id,
                        response: Response::Error(error),
                    }
                    .to_json(),
                );
            }
        };
        // The method comes from the parsed Request's own serde tag. Nothing
        // is duplicated in a second enum here.
        let object = match serde_json::to_value(&call.request) {
            Ok(Value::Object(object)) => object,
            _ => {
                return Some(
                    Message::Reply {
                        id: call.id,
                        response: Response::Error(ApiError::invalid("a request is an object")),
                    }
                    .to_json(),
                );
            }
        };
        let method = object.get("method").and_then(Value::as_str).unwrap_or("");

        if let Err(why) = self.grant.check(method) {
            return Some(refusal(call.id, method, why));
        }
        if let Some(fields) = permissions::paths_of(method) {
            for (field, roots) in fields {
                for requested in strings(&object, field) {
                    let checked = match roots {
                        Roots::Read => paths::validate(requested, &self.read),
                        Roots::Write => paths::validate(requested, &self.write),
                        Roots::Either => paths::validate(requested, &self.read)
                            .or_else(|_| paths::validate(requested, &self.write)),
                    };
                    if let Err(denied_path) = checked {
                        let message = denied_path.message();
                        let reason = denied_path.reason();
                        let code = number(reason);
                        let mut data = denied_path.data().clone();
                        // The stable machine code beside `plugin.denied`:
                        // a plugin can branch on why its path was refused.
                        data.insert("reason".to_owned(), Value::from(reason.as_str()));
                        return Some(denied(call.id, code, message, data));
                    }
                }
            }
        }
        let response = self.api.dispatch(call.request);
        Some(
            Message::Reply {
                id: call.id,
                response,
            }
            .to_json(),
        )
    }
}

/// Counts answered lines without changing what the host answers.
struct Counting<'a> {
    inner: &'a mut PluginHost,
    count: Arc<AtomicU64>,
}

impl Host for Counting<'_> {
    fn request(&mut self, line: &str) -> Option<String> {
        let reply = self.inner.request(line);
        if reply.is_some() {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
        reply
    }
}

/// A plugin that is still running after it was enabled.
pub struct PluginSession {
    process: PluginProcess,
    worker: Option<JoinHandle<u64>>,
    answered: Arc<AtomicU64>,
    api: u32,
}

impl PluginSession {
    /// The child's pid, for the host's process table.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// The api major the child reported in its ready frame.
    pub fn api(&self) -> u32 {
        self.api
    }

    /// How many call lines the bridge has answered so far.
    pub fn answered(&self) -> u64 {
        self.answered.load(Ordering::Relaxed)
    }
}

impl std::fmt::Debug for PluginSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginSession")
            .field("pid", &self.pid())
            .field("api", &self.api)
            .field("answered", &self.answered())
            .finish_non_exhaustive()
    }
}

impl Drop for PluginSession {
    fn drop(&mut self) {
        // Killing the child closes its pipes and ends the bridge. Dropping
        // the join handle detaches instead of blocking the window on a
        // plugin that forked and kept the write end open.
        drop(self.worker.take());
    }
}

/// Keeps `process` alive and pumps its pipes until the plugin closes them.
pub fn attach(mut process: PluginProcess, host: PluginHost, cap: usize, api: u32) -> PluginSession {
    let answered = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&answered);
    let (mut stdout, mut stdin) = process
        .take_pipes()
        .expect("the handshake left both pipes open");
    let worker = std::thread::spawn(move || {
        let mut host = host;
        let mut counted = Counting {
            inner: &mut host,
            count,
        };
        bridge::serve(&mut stdout, &mut stdin, &mut counted, cap).unwrap_or_default()
    });
    PluginSession {
        process,
        worker: Some(worker),
        answered,
        api,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_host::AppDirs;
    use std::path::PathBuf;

    const MANIFEST: &str = r#"{
      "name": "bobbycat.test-host",
      "version": "1.0.0",
      "api": "1",
      "entry": { "kind": "process", "command": "python3" },
      "permissions": {
        "read": ["${PROJECT}"],
        "write": [],
        "capabilities": ["project.read"]
      }
    }"#;

    fn fixture() -> (AppDirs, Context, Manifest) {
        let root = std::env::temp_dir().join(format!("bobbycat-host-{}", std::process::id()));
        for folder in ["project", "config", "data", "outside"] {
            let _ = std::fs::create_dir_all(root.join(folder));
        }
        let dirs = AppDirs {
            config: root.join("config"),
            data: root.join("data"),
        };
        let ctx = Context {
            project: root.join("project"),
            home: root.clone(),
            plugin: root.join("plugin"),
        };
        (dirs, ctx, Manifest::load(MANIFEST).expect("a manifest"))
    }

    fn host(dirs: AppDirs, ctx: &Context, manifest: &Manifest) -> PluginHost {
        let api = Api::with_dirs(dirs, Arc::new(|_| {}));
        PluginHost::new(api, manifest, ctx).expect("a host")
    }

    #[test]
    fn a_call_is_parsed_and_dispatched() {
        let (dirs, ctx, manifest) = fixture();
        let mut host = host(dirs, &ctx, &manifest);
        let reply = host
            .request(r#"{"jsonrpc":"2.0","id":1,"method":"version"}"#)
            .expect("every call gets a reply");
        let value: Value = serde_json::from_str(&reply).expect("JSON");
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 1);
        assert!(value.get("result").is_some(), "{reply}");
    }

    #[test]
    fn a_method_outside_the_grant_is_denied() {
        let (dirs, ctx, manifest) = fixture();
        let mut host = host(dirs, &ctx, &manifest);
        let reply = host
            .request(
                r#"{"jsonrpc":"2.0","id":2,"method":"export.run",
                    "params":{"path":"/p","output":"/o"}}"#,
            )
            .expect("a reply");
        let value: Value = serde_json::from_str(&reply).expect("JSON");
        assert_eq!(value["error"]["code"], ErrorCode::Refused.number());
        assert_eq!(value["error"]["data"]["code"], DENIED);
        assert_eq!(value["error"]["data"]["capability"], "export.run");
    }

    #[test]
    fn a_path_outside_the_roots_is_denied() {
        let (dirs, ctx, manifest) = fixture();
        let outside = ctx.project.parent().expect("a parent").join("outside");
        let line = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "project.get",
            "params": { "path": outside },
        })
        .to_string();
        let mut host = host(dirs, &ctx, &manifest);
        let reply = host.request(&line).expect("a reply");
        let value: Value = serde_json::from_str(&reply).expect("JSON");
        assert_eq!(value["error"]["data"]["code"], DENIED);
        assert_eq!(value["error"]["data"]["reason"], "path.escape");
    }

    #[test]
    fn a_grant_that_does_not_hold_export_still_reaches_version() {
        let (dirs, ctx, manifest) = fixture();
        let mut host = host(dirs, &ctx, &manifest);
        for id in 1..=3 {
            let reply = host
                .request(&json!({ "jsonrpc": "2.0", "id": id, "method": "version" }).to_string())
                .expect("a reply");
            let value: Value = serde_json::from_str(&reply).expect("JSON");
            assert_eq!(value["id"], id);
            assert!(value.get("result").is_some());
        }
    }

    #[test]
    fn a_host_keeps_the_project_it_was_built_with() {
        let (dirs, ctx, manifest) = fixture();
        let host = host(dirs, &ctx, &manifest);
        assert_eq!(host.read.len(), 1);
        assert_eq!(
            host.read[0].declared(),
            PathBuf::from(&ctx.project).as_path()
        );
        assert!(host.write.is_empty());
    }
}
