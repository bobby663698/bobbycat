// SPDX-License-Identifier: AGPL-3.0-or-later
//! The same projection is used for the chat, local event log and Markdown.

use serde_json::Value;

fn masked_path(s: &str) -> String {
    let leaf = s.rsplit(['\\', '/']).next().unwrap_or_default();
    if leaf.contains('.') && !leaf.starts_with('.') && !leaf.contains(['?', '#', '=']) {
        format!("…/{leaf}")
    } else {
        "…".into()
    }
}

pub(super) fn text(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if [
        "bearer ",
        "sk-",
        "ghp_",
        "github_pat_",
        "-----begin ",
        "password=",
        "token=",
        "api_key=",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return "••••".into();
    }
    if s.contains(":\\")
        || s.contains(":/")
        || s.contains("\\\\")
        || s.starts_with('/')
        || s.contains(" /")
        || s.contains("../")
        || s.contains(".\\")
    {
        return masked_path(s);
    }
    s.into()
}

// Server previews can be entire pasted messages. A rail row has room for one line.
pub(super) fn title(preview: &str) -> String {
    let json = serde_json::from_str::<Value>(preview).ok();
    let raw = json
        .as_ref()
        .and_then(|v| v["content"].as_str())
        .unwrap_or(preview);
    let mut file = None;
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let line = line.trim_start_matches(['#', ' ', '>']);
        let display = text(line);
        if display == "…" || display.starts_with("…/") {
            file.get_or_insert(display);
            continue;
        }
        if !display.is_empty() {
            return display
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(120)
                .collect();
        }
    }
    file.unwrap_or_default()
}

pub(super) fn clean(key: &str, v: &Value) -> Value {
    let k = key.to_ascii_lowercase().replace(['_', '-'], "");
    if [
        "token",
        "password",
        "passwd",
        "secret",
        "authorization",
        "apikey",
        "privatekey",
        "cookie",
        "credential",
        "headers",
        "signature",
    ]
    .iter()
    .any(|p| k.contains(p))
        || matches!(k.as_str(), "key" | "env" | "auth" | "commandline")
    {
        return Value::String("••••".into());
    }
    match v {
        Value::Array(items) => Value::Array(items.iter().map(|a| clean(key, a)).collect()),
        Value::Object(fields) => {
            Value::Object(fields.iter().map(|(k, v)| (text(k), clean(k, v))).collect())
        }
        Value::String(s) => {
            if k == "command" || k == "script" || k == "cmd" || s.starts_with("data:") {
                return Value::String("••••".into());
            }
            if matches!(
                k.as_str(),
                "cwd" | "dir" | "directory" | "folder" | "projectpath" | "workingdirectory"
            ) {
                return Value::String("…".into());
            }
            let mut display = text(s);
            if display == *s && (s.contains('\\') || s.contains('/')) {
                display = masked_path(s);
            }
            Value::String(display)
        }
        _ => v.clone(),
    }
}

pub(super) fn arguments(item: &Value) -> String {
    if item["type"] == "commandExecution" || item["tool"] == "system_command" {
        return r#"{"command":"••••","cwd":"…"}"#.into();
    }
    let args = &item["arguments"];
    if args.is_null() {
        return String::new();
    }
    let parsed = args
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    clean("", parsed.as_ref().unwrap_or(args)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn rail_never_shows_a_multiline_path_dump() {
        let p = "E:\\work\\take.mp4\r\nC:\\Users\\private\\voice.wav\n读一下这两段";
        assert_eq!(title(p), "读一下这两段");
        assert_eq!(title("E:\\sample\\take.mp4"), "…/take.mp4");
        assert_eq!(title(r###"{"content":"## 调色\n第二行"}"###), "调色");
    }
    #[test]
    fn preserve_fields_but_never_a_directory_or_credential() {
        let out = arguments(
            &json!({"arguments":{"time":2.5,"nested":[{"path":"E:\\user\\v.mp4","apiKey":"abc"}],"cwd":"E:/user"}}),
        );
        assert!(out.contains("v.mp4") && out.contains("2.5") && out.contains("apiKey"));
        assert!(!out.contains("user") && !out.contains("abc"));
    }
}
