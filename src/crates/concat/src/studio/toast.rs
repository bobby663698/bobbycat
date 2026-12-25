// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The bottom-right notices: up to [`MAX_UP`] at a time, how long each
//! holds, and how a repeat of one already up is treated.
//!
//! The window owns the timing of each card (it pauses while the pointer
//! rests on that card), so it says when a notice is gone, by token; this
//! owns the list and the rules, because that is state and wants testing
//! without a window.

use crate::ui::ToastKind;

/// How long a confirmation stays: a glance.
const DONE_HOLD_MS: i64 = 4_000;
/// The least a warning or a failure stays: long enough to be read and acted
/// on, which is what its row of actions is for.
const PROBLEM_HOLD_MS: i64 = 10_000;
/// The most it stays without the pointer on it. Past this a notice is a
/// page, and the log is where a page belongs.
const PROBLEM_HOLD_CAP_MS: i64 = 20_000;
/// Characters read in the least hold; every 15 past them buy a second.
const PROBLEM_READ_CHARS: i64 = 60;
const CHARS_PER_SECOND: i64 = 15;
/// How many cards the column shows at once; a fourth pushes the oldest one
/// out, so a burst never becomes a wall.
pub const MAX_UP: usize = 3;

/// One notice on screen.
#[derive(Clone, PartialEq, Debug)]
pub struct ToastEntry {
    /// Bumped once per notice: the same sentence said twice is two notices
    /// (unless they are up together; see [`ToastState::raise`]).
    pub token: i32,
    pub message: String,
    pub kind: ToastKind,
    /// How long the window holds it, pointer away; see [`hold_ms`].
    pub hold_ms: i64,
}

/// The bottom-right notices. `token` is the last token handed out and is
/// what the host watches to tell whether a frame raised one.
#[derive(Default)]
pub struct ToastState {
    pub token: i32,
    /// Oldest first: the column draws them in this order, the newest at the
    /// bottom edge.
    pub entries: Vec<ToastEntry>,
}

impl ToastState {
    /// Puts `message` up. Returns whether the list changed.
    ///
    /// A notice equal to one still up (same kind, same words) is not shown
    /// twice: the one up is refreshed in place — its token moves so the
    /// card restarts its hold and rise — rather than a second copy stacked
    /// under it, which is what a retry loop or a held key would otherwise
    /// build.
    ///
    /// At [`MAX_UP`] the oldest confirmation or warning gives its place to
    /// the new one first, and only then the oldest failure: a problem still
    /// up outranks a glance for the last row, the same way an autosave never
    /// wiped a failure when there was one card.
    pub fn raise(&mut self, message: &str, kind: ToastKind) -> bool {
        self.token = self.token.wrapping_add(1);
        let token = self.token;
        let hold = hold_ms(kind, message);
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| e.kind == kind && e.message == message)
        {
            existing.token = token;
            existing.hold_ms = hold;
            return true;
        }
        self.entries.push(ToastEntry {
            token,
            message: message.into(),
            kind,
            hold_ms: hold,
        });
        while self.entries.len() > MAX_UP {
            // The notice just pushed never gives its own place back: look
            // for a non-failure among the ones already up, else the oldest.
            let last = self.entries.len() - 1;
            let victim = self
                .entries
                .iter()
                .enumerate()
                .find_map(|(i, e)| (i != last && e.kind != ToastKind::Failed).then_some(i))
                .unwrap_or(0);
            self.entries.remove(victim);
        }
        true
    }

    /// The window says notice `token` has gone, by running out or by its
    /// close button. A token already replaced is not up and changes nothing.
    pub fn gone(&mut self, token: i32) {
        self.entries.retain(|e| e.token != token);
    }
}

/// How long a notice holds with the pointer away from it. A confirmation
/// is a glance; a problem is read, so it holds longer the more there is to
/// read, up to a cap.
pub fn hold_ms(kind: ToastKind, message: &str) -> i64 {
    match kind {
        ToastKind::Done => DONE_HOLD_MS,
        ToastKind::Warning | ToastKind::Failed => {
            let chars = message.chars().count() as i64;
            let extra = (chars - PROBLEM_READ_CHARS).max(0) * 1_000 / CHARS_PER_SECOND;
            (PROBLEM_HOLD_MS + extra).min(PROBLEM_HOLD_CAP_MS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A confirmation arriving over a failure stacks with it instead of
    /// being dropped, and does not displace it.
    #[test]
    fn a_confirmation_stacks_with_a_failure_still_up() {
        let mut toast = ToastState::default();
        assert!(toast.raise("Could not export: the disk is full", ToastKind::Failed));
        assert!(toast.raise("Project saved", ToastKind::Done));
        assert_eq!(toast.entries.len(), 2);
        assert_eq!(toast.entries[0].kind, ToastKind::Failed);
        assert_eq!(toast.entries[1].kind, ToastKind::Done);
    }

    /// The same sentence of the same kind twice while up refreshes the one
    /// card rather than stacking a duplicate; its token moves.
    #[test]
    fn a_repeat_while_up_refreshes_in_place() {
        let mut toast = ToastState::default();
        toast.raise("Project saved", ToastKind::Done);
        let first = toast.entries[0].token;
        toast.raise("Project saved", ToastKind::Done);
        assert_eq!(toast.entries.len(), 1);
        assert_ne!(toast.entries[0].token, first);
        assert_eq!(toast.token, toast.entries[0].token);
    }

    /// Once it has gone, the same sentence is a new notice.
    #[test]
    fn a_repeat_after_gone_is_a_new_card() {
        let mut toast = ToastState::default();
        toast.raise("Project saved", ToastKind::Done);
        let first = toast.entries[0].token;
        toast.gone(first);
        toast.raise("Project saved", ToastKind::Done);
        assert_eq!(toast.entries.len(), 1);
        assert_ne!(toast.entries[0].token, first);
    }

    /// A fourth notice makes room by dropping the oldest non-failure; with
    /// three failures up, the oldest failure goes.
    #[test]
    fn the_column_is_capped_and_spares_failures_first() {
        let mut toast = ToastState::default();
        toast.raise("a", ToastKind::Failed);
        toast.raise("b", ToastKind::Done);
        toast.raise("c", ToastKind::Warning);
        toast.raise("d", ToastKind::Failed);
        let msgs: Vec<&str> = toast.entries.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(msgs, ["a", "c", "d"]);
        toast.raise("e", ToastKind::Failed);
        let msgs: Vec<&str> = toast.entries.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(msgs, ["a", "d", "e"]);
        toast.raise("f", ToastKind::Done);
        let msgs: Vec<&str> = toast.entries.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(msgs, ["d", "e", "f"]);
    }

    /// The window reporting a notice already replaced does not take the
    /// newer one down.
    #[test]
    fn a_stale_gone_leaves_the_newer_one_up() {
        let mut toast = ToastState::default();
        toast.raise("Could not export", ToastKind::Failed);
        let old = toast.entries[0].token;
        toast.raise("Could not save", ToastKind::Failed);
        toast.gone(old);
        assert_eq!(toast.entries.len(), 1);
        assert_eq!(toast.entries[0].message, "Could not save");
    }

    #[test]
    fn holds_are_a_glance_for_done_and_grow_with_a_problems_length() {
        assert_eq!(hold_ms(ToastKind::Done, &"x".repeat(400)), 4_000);
        assert_eq!(hold_ms(ToastKind::Failed, "short"), 10_000);
        assert_eq!(hold_ms(ToastKind::Warning, &"x".repeat(60)), 10_000);
        assert_eq!(hold_ms(ToastKind::Failed, &"x".repeat(90)), 12_000);
        assert_eq!(hold_ms(ToastKind::Failed, &"x".repeat(210)), 20_000);
        assert_eq!(hold_ms(ToastKind::Failed, &"x".repeat(2_000)), 20_000);
        // Characters, not bytes: a sentence in Bengali is not held three
        // times as long as the same sentence in English.
        assert_eq!(hold_ms(ToastKind::Failed, &"অ".repeat(90)), 12_000);
    }
}
