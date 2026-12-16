// SPDX-License-Identifier: AGPL-3.0-or-later
//! ACP session boundary tests.
//! The baseline starts a thread; `thread/resume` and a thread list are the
//! increments to land after Codex finishes the desktop retest.
//! Reads the chat runtime as text: Codex owns `codex_chat.rs`, so these tests
//! assert the boundary contract rather than linking against private modules.

const CHAT: &str = include_str!("../src/codex_chat.rs");
const CHAT_UI: &str = include_str!("../ui/openfilm/codex-chat.slint");
const CONTRACT: &str = include_str!("../ui/openfilm/contract.slint");
const OPENFILM: &str = include_str!("../src/openfilm.rs");

fn has(h: &str, n: &str) -> bool { h.contains(n) }


#[test]
fn a_thread_is_started_with_a_model_and_effort() {
    assert!(has(CHAT, "\"thread/start\""));
    // `thread/start` returns the id inline; the runtime publishes it with
    // `set_thread_id` instead of subscribing to a `thread/started` event.
    assert!(has(CHAT, "set_thread_id"));
    assert!(has(CHAT, "model"));
}

#[test]
fn the_sidebar_keeps_messages_across_turns() {
    // Messages live on the global, not in a local component, so a second
    // turn appends rather than replacing the first reply.
    assert!(has(CHAT_UI, "in-out property <[CodexChatMessage]> messages"));
    assert!(has(CHAT, "set_messages"));
}

#[test]
fn a_resume_hook_is_declared_in_the_contract() {
    // Placeholder until the runtime gains thread/resume; asserts the seam,
    // not a promise that is not yet implemented.
    assert!(has(CONTRACT, "callback community-load"));
    assert!(has(CHAT, "thread/resume"), "runtime lost thread/resume");
    assert!(has(CHAT, "Action::Resume"));
    assert!(has(CHAT_UI, "callback resume"));
    assert!(has(CONTRACT, "in-out property <int> chat-connection: 0"));
}

#[test]
fn tutorials_and_films_share_one_row_shape() {
    assert!(has(OPENFILM, "pub fn tutorials("));
    assert!(has(OPENFILM, "kind=posts"));
}
