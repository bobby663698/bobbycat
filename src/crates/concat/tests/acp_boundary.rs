// SPDX-License-Identifier: AGPL-3.0-or-later
//! ACP boundary tests. These read the contract files as text on purpose: the
//! chat runtime is owned by Codex (`codex_chat.rs`, `codex-chat.slint`), so a
//! test that linked against it would break the file ownership split. What is
//! asserted here is the wire contract both sides must keep.

use std::collections::BTreeSet;

const CHAT: &str = include_str!("../src/codex_chat.rs");
const CHAT_UI: &str = include_str!("../ui/openfilm/codex-chat.slint");
const CONTRACT: &str = include_str!("../ui/openfilm/contract.slint");
const MODELS: &str = include_str!("../ui/openfilm/models.slint");
const ZH_HANS: &str = include_str!("../locales/zh-Hans.json");
const ZH_TW: &str = include_str!("../locales/zh-TW.json");
const EN: &str = include_str!("../locales/en.json");

fn has(haystack: &str, needle: &str) -> bool { haystack.contains(needle) }

#[test]
fn acp_wire_methods_are_the_lowercase_ones() {
    // The app-server answers these, not the schema-title cased names.
    for method in ["thread/start", "turn/start", "turn/interrupt"] {
        assert!(has(CHAT, method), "missing wire method {method}");
    }
    // Streaming is incremental, never a single whole reply.
    assert!(has(CHAT, "item/agentMessage/delta"));
    assert!(has(CHAT, "turn/completed"));
    assert!(has(CHAT, "turn/started"));
}

#[test]
fn acp_approval_requests_are_all_matched() {
    for request in [
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
        "item/permissions/requestApproval",
    ] {
        assert!(has(CHAT, request), "unmatched approval {request}");
    }
}

#[test]
fn acp_timeouts_and_state_machine_are_bounded() {
    assert!(has(CHAT, "RPC_TIMEOUT: Duration = Duration::from_secs(12)"));
    assert!(has(CHAT, "IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60)"));
    assert!(has(CHAT, "self.deadline = now + IDLE_TIMEOUT"));
    assert!(has(CHAT, "turn.deadline = turn.deadline.min(Instant::now() + RPC_TIMEOUT)"));
    assert!(has(CHAT, "now >= turn.deadline && (pending.is_empty() || turn.pending_stop)"));
    // 0 disconnected, 1 connecting, 2 ready, 3 error.
    for state in ["set_connection(1)", "set_connection(2)", "set_connection(3)"] {
        assert!(has(CHAT, state), "missing {state}");
    }
    assert!(has(CHAT, "set_running(false)"));
    assert!(has(CHAT_UI, "in-out property <int> connection: 0"));
    assert!(has(CHAT_UI, "in-out property <bool> running"));
}

#[test]
fn bridge_exposes_chat_state_without_opening_the_sidebar_ui() {
    // The pill reads these two, mirrored by the Rust timer bridge.
    assert!(has(CONTRACT, "in-out property <int> chat-connection: 0"));
    assert!(has(CONTRACT, "in-out property <bool> chat-running"));
    assert!(has(CONTRACT, "callback tutorial-open"));
    assert!(has(CONTRACT, "in-out property <[CommunityFilm]> tutorials"));
}

#[test]
fn row_models_keep_the_fields_the_panels_bind() {
    // `description` is CommunityFilm-only (tutorials reuse that row shape);
    // `category` is shared by CommunityFilm and SoundClip for grouping.
    assert_eq!(MODELS.matches("description: string").count(), 1,
        "description belongs to CommunityFilm only");
    assert!(MODELS.matches("category: string").count() >= 2,
        "category must be on both row models");
    assert!(has(MODELS, "export struct CommunityFilm"));
    assert!(has(MODELS, "export struct SoundClip"));
}

#[test]
fn three_locales_carry_the_same_openfilm_keys() {
    let keys = |s: &str| -> BTreeSet<String> {
        // Locale files are flat key/value JSON, one key per line.
        s.lines()
            .filter_map(|l| l.trim().strip_prefix('"'))
            .filter_map(|l| l.split('"').next())
            .filter(|k| k.starts_with("openFilm."))
            .map(str::to_owned)
            .collect()
    };
    let hans = keys(ZH_HANS);
    let tw = keys(ZH_TW);
    let en = keys(EN);
    assert!(hans.len() >= 48, "zh-Hans has {} openFilm keys", hans.len());
    assert_eq!(hans, tw, "zh-TW is missing openFilm keys");
    assert_eq!(hans, en, "en is missing openFilm keys");
}

#[test]
fn chinese_resources_have_no_english_titles_left() {
    // The visible resource names are Chinese; the stable owner/name ids stay.
    for leftover in ["\"One Prompt\"", "\"OpenFilm intro\"",
                     "\"HELPY Media - Music Video Demo\"", "\"Select 006 · Kenney\""] {
        assert!(!has(ZH_HANS, leftover), "locale still has {leftover}");
    }
}
