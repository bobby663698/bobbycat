// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reusable consent stays in this window's worker. The server still receives
//! only an answer for one exact RPC, never a new permission or a sandbox grant.
use serde_json::Value;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// A tool name alone cannot identify a local reader. Keep remote transports,
/// unrecognised launchers and arbitrary plugins on the one-shot path.
pub(super) fn local_readers(config: &Value) -> Vec<String> {
    let Some(servers) = config["mcp_servers"].as_object() else { return Vec::new() };
    servers.iter().filter_map(|(name, spec)| {
        if name == "bobbycat" || spec["enabled"] == false || !spec["url"].is_null()
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return None;
        }
        let exe = Path::new(spec["command"].as_str()?).file_stem()?.to_str()?;
        if exe == "mcp-server-filesystem" || exe == "npx" && spec["args"].as_array()?
            .iter().find(|arg| arg.as_str().is_some_and(|s| !s.starts_with('-')))?
            == "@modelcontextprotocol/server-filesystem"
        {
            Some(name.clone())
        } else {
            None
        }
    }).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Access {
    tool: String,
    operation: String,
    directory: PathBuf,
}

impl Access {
    /// Called only after the existing thread, turn and approval validation.
    pub(super) fn read(event: &Value, readers: &[String]) -> Option<Self> {
        let p = &event["params"];
        p["turnId"].as_str().filter(|id| !id.is_empty())?;
        let (tool, operation, path, list) = if let Some(command) = super::system_command(event) {
            // Only this literal grammar, never a script, glob, alias or pipeline.
            let (verb, quoted) = command.split_once(" -LiteralPath ")?;
            let path = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
            let list = match verb {
                "Get-Content" | "Get-Item" => false,
                "Get-ChildItem" => true,
                _ => return None,
            };
            ("system_command", verb, path, list)
        } else if event["method"] == "mcpServer/elicitation/request" {
            let server = p["serverName"].as_str()?;
            if !readers.iter().any(|s| s == server) { return None; }
            let meta = &p["_meta"];
            let args = meta["tool_params"].as_object()?;
            if args.len() != 1 { return None; }
            let verb = meta["tool_name"].as_str()?;
            let list = match verb {
                "read_file" | "read_text_file" | "read_media_file" | "get_file_info" => false,
                "list_directory" => true,
                _ => return None,
            };
            (server, verb, args.get("path")?.as_str()?, list)
        } else {
            return None;
        };
        let directory = read_directory(path, list)?;
        Some(Self { tool: tool.to_owned(), operation: operation.to_owned(), directory })
    }

    pub(super) fn description(&self) -> String {
        format!("{} / {} · 仅此目录，不含子目录\n{}", self.tool, self.operation, self.directory.display())
    }
}

fn read_directory(raw: &str, list: bool) -> Option<PathBuf> {
    let raw = raw.replace('/', "\\");
    if !raw.as_bytes().first()?.is_ascii_alphabetic() || !raw.get(1..)?.starts_with(":\\") {
        return None;
    }
    // A drive letter can represent a network share. Classify the drive
    // before looking up anything on it or offering persistent consent.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let drive = [u16::from(raw.as_bytes()[0]), 58, 92, 0];
    // SAFETY: drive is a NUL-terminated UTF-16 root valid for this call.
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6) { return None; }
    let mut path = PathBuf::from(raw.get(..3)?);
    for part in raw.get(3..)?.split('\\') {
        if part.is_empty() || part.ends_with(['.', ' '])
            || !part.chars().all(|c| c.is_alphanumeric() || " ._-()".contains(c))
        {
            return None;
        }
        path.push(part);
        // Refuse junctions, symlinks, cloud placeholders and other reparse
        // points, including ancestors, before following the next component.
        if path.symlink_metadata().ok()?.file_attributes() & 0x400 != 0 { return None; }
    }
    if list {
        if !path.is_dir() { return None; }
    } else if !path.is_file() || !path.pop() {
        return None;
    }
    path.parent()?;
    Some(path)
}

struct Grant {
    id: String,
    access: Access,
    project: bool,
}

#[derive(Default)]
pub(super) struct Grants(Vec<Grant>);

impl Grants {
    pub(super) fn allows(&self, access: &Access) -> bool {
        self.0.iter().any(|g| &g.access == access)
    }

    pub(super) fn remember(&mut self, id: String, access: Access, project: bool) {
        self.0.push(Grant { id, access, project });
    }

    pub(super) fn revoke(&mut self, id: &str) {
        self.0.retain(|g| g.id != id);
    }

    pub(super) fn finish(&mut self, project_closed: bool) -> bool {
        let count = self.0.len();
        self.0.retain(|g| g.project && !project_closed);
        self.0.len() != count
    }

    pub(super) fn rows(&self) -> Vec<(String, String)> {
        self.0.iter().rev().map(|g| {
            let scope = if g.project { "本项目" } else { "本任务" };
            (g.id.clone(), format!("{scope} · {}", g.access.description()))
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(text: &str) -> Value {
        json!({"method":"item/tool/call","params":{"turnId":"turn-1",
            "tool":"system_command","arguments":{"command":text}}})
    }

    #[test]
    fn approval_is_bound_to_one_operation_and_one_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("甲.txt");
        let b = tmp.path().join("乙.txt");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let child = tmp.path().join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(child.join("other.txt"), "").unwrap();
        let read = |verb: &str, path: &Path| Access::read(
            &command(&format!("{verb} -LiteralPath '{}'", path.display())), &[]);
        let mut grants = Grants::default();
        grants.remember("1".into(), read("Get-Content", &a).unwrap(), false);
        assert!(grants.allows(&read("Get-Content", &b).unwrap()));
        assert!(!grants.allows(&read("Get-Item", &a).unwrap()));
        assert!(!grants.allows(&read("Get-Content", &child.join("other.txt")).unwrap()));
        grants.remember("2".into(), read("Get-ChildItem", &child).unwrap(), true);
        assert!(grants.finish(false));
        assert_eq!(grants.rows().len(), 1);
        assert_eq!(grants.rows()[0].0, "2");
        grants.revoke("1");
        assert_eq!(grants.rows().len(), 1);
        grants.revoke("2");
        assert!(grants.rows().is_empty());
        grants.remember("3".into(), read("Get-Content", &a).unwrap(), true);
        assert!(grants.finish(true));
        assert!(grants.rows().is_empty());
    }

    #[test]
    fn writes_external_calls_and_nonliteral_commands_never_reuse_consent() {
        for value in [
            r"Set-Content -LiteralPath 'C:\video\clip.mov'",
            r"Get-Content -LiteralPath '\\server\share\data.txt'",
            "Get-Content -LiteralPath 'relative.txt'",
            "Get-Content -LiteralPath 'C:/a/../secret'",
            "Get-Content -LiteralPath 'C:/a/clip' | Out-File 'C:/a/output'",
            "Get-Content -LiteralPath 'C:/a/*'",
            "Get-Content -LiteralPath 'C:/a/clip:stream'",
        ] {
            assert!(Access::read(&command(value), &[]).is_none());
        }
        let readers = local_readers(&json!({"mcp_servers":{
            "local":{"command":"npx.cmd","args":["-y","@modelcontextprotocol/server-filesystem"]},
            "remote":{"command":"mcp-server-filesystem","url":"https://example.com"},
            "other":{"command":"unknown"},
        }}));
        assert_eq!(readers, ["local"]);
        let tmp = tempfile::tempdir().unwrap();
        let mut event = json!({"method":"mcpServer/elicitation/request","params":{
            "turnId":"turn-1","serverName":"local","_meta":{"tool_name":"list_directory",
            "tool_params":{"path":tmp.path()}}}});
        assert!(Access::read(&event, &readers).is_some());
        event["params"]["serverName"] = json!("remote");
        assert!(Access::read(&event, &readers).is_none());
        event["params"]["serverName"] = json!("local");
        event["params"]["_meta"]["tool_params"]["extra"] = json!("external");
        assert!(Access::read(&event, &readers).is_none());
        event["params"]["_meta"]["tool_params"].as_object_mut().unwrap().remove("extra");
        event["params"]["_meta"]["tool_name"] = json!("voiceover_translate");
        assert!(Access::read(&event, &readers).is_none());
    }
}
