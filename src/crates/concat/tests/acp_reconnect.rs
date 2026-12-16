// SPDX-License-Identifier: AGPL-3.0-or-later
//! ACP disconnect/reconnect boundary tests.
//! Reads the chat runtime as text: Codex owns `codex_chat.rs`, so these tests
//! assert the boundary contract rather than linking against private modules.

const CHAT: &str = include_str!("../src/codex_chat.rs");
const CHAT_UI: &str = include_str!("../ui/openfilm/codex-chat.slint");
const CONTRACT: &str = include_str!("../ui/openfilm/contract.slint");
const OPENFILM: &str = include_str!("../src/openfilm.rs");

fn has(h: &str, n: &str) -> bool { h.contains(n) }


#[test]
fn error_state_and_disconnect_notice_exist() {
    assert!(has(CHAT, "set_connection(3)"));
    assert!(has(CHAT, "\"disconnected\""));
    assert!(has(CHAT, "connection-timeout"));
}

#[test]
fn the_bridge_polls_at_a_bounded_interval() {
    assert!(has(OPENFILM, "TimerMode::Repeated"));
    assert!(has(OPENFILM, "from_millis(400)"));
    assert!(has(OPENFILM, "get_chat_connection"));
    assert!(has(OPENFILM, "get_chat_running"));
}

#[test]
fn the_pill_can_show_every_connection_state() {
    for key in ["openFilm.chatConnected", "openFilm.chatConnecting",
                "openFilm.chatDisconnected", "openFilm.chatError",
                "openFilm.chatRunning"] {
        assert!(has(include_str!("../locales/zh-Hans.json"), key), "missing {key}");
    }
}

#[test]
fn a_reconnect_is_not_silent() {
    // The status detail is published to the UI, not swallowed.
    assert!(has(CHAT, "set_status_detail"));
    assert!(has(CHAT_UI, "in-out property <string> status-detail"));
}
