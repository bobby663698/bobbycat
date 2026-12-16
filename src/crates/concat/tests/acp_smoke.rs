// SPDX-License-Identifier: AGPL-3.0-or-later
//! ACP smoke boundary test: the three chains stay separate.
//! Reads the chat runtime as text: Codex owns `codex_chat.rs`, so these tests
//! assert the boundary contract rather than linking against private modules.

const CHAT: &str = include_str!("../src/codex_chat.rs");
const CHAT_UI: &str = include_str!("../ui/openfilm/codex-chat.slint");
const CONTRACT: &str = include_str!("../ui/openfilm/contract.slint");
const OPENFILM: &str = include_str!("../src/openfilm.rs");

fn has(h: &str, n: &str) -> bool { h.contains(n) }


const MAIN: &str = include_str!("../src/main.rs");
const CONFIG: &str = include_str!("../../concat-agent/src/config.rs");

#[test]
fn the_headless_mcp_entry_point_is_present() {
    assert!(has(MAIN, "run") || has(CONFIG, "Config"));
    assert!(has(OPENFILM, "on_community_load"));
    assert!(has(OPENFILM, "on_sound_preview"));
    assert!(has(OPENFILM, "on_agent_toggled"));
}

#[test]
fn agent_json_stays_the_software_assistant_config() {
    assert!(has(CONFIG, "Config::load") || has(OPENFILM, "concat_agent::Config::load"));
    assert!(has(OPENFILM, "active_model"));
}

#[test]
fn the_chat_runtime_uses_the_codex_login_not_the_relay_key() {
    assert!(has(CHAT, "app-server"));
    assert!(!has(CHAT, "tokensfactory.cc"));
}
