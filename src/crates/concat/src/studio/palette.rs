// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! The command palette: Ctrl+K opens one field over the window, and what is
//! typed narrows the menu bar's own rows. A pick runs through the same door
//! a click on the menu takes (`app-menu-selected`), so a command cannot
//! mean one thing in the menu and another in the palette.

use super::*;

/// How many rows the palette draws at once. The rest are reached by typing
/// more; the footer says when there are more than fit.
pub const PALETTE_ROWS: usize = 9;

#[derive(Default)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    /// Index into every match, not the drawn window of them.
    pub selected: usize,
}

/// The commands `query` lets through: labels and chords, ignoring case and
/// surrounding space. An empty query lets every command through.
fn matching(commands: &[MenuItemData], query: &str) -> Vec<MenuItemData> {
    let needle = query.trim().to_lowercase();
    commands
        .iter()
        .filter(|item| {
            needle.is_empty()
                || item.label.to_lowercase().contains(needle.as_str())
                || item.shortcut.to_lowercase().contains(needle.as_str())
        })
        .cloned()
        .collect()
}

impl Studio {
    /// Every command the palette can run, in menu order: the three menus'
    /// enabled actions. The rules and heading rows stay behind, and so do
    /// the rows that are off — a command that cannot run now is not a
    /// command, and running it would do nothing.
    fn palette_commands(&self) -> Vec<MenuItemData> {
        (0..=2)
            .flat_map(|menu| self.menu_rows(menu))
            .filter(|item| item.kind == MenuRow::Action && item.enabled && !item.id.is_empty())
            .collect()
    }

    fn palette_matches(&self) -> Vec<MenuItemData> {
        matching(&self.palette_commands(), &self.palette.query)
    }

    pub fn palette_open(&mut self) {
        self.palette = PaletteState {
            open: true,
            ..PaletteState::default()
        };
    }

    pub fn palette_close(&mut self) {
        self.palette = PaletteState::default();
    }

    pub fn palette_filter(&mut self, query: &str) {
        self.palette.query = query.to_owned();
        self.palette.selected = 0;
    }

    /// Moves the highlight by `by`, wrapping at either end of every match.
    pub fn palette_step(&mut self, by: i32) {
        let count = self.palette_matches().len();
        if count == 0 {
            self.palette.selected = 0;
            return;
        }
        let at = self.palette.selected.min(count - 1) as i32;
        self.palette.selected = (at + by).rem_euclid(count as i32) as usize;
    }

    /// The rows to draw, and how many matched in all.
    pub fn palette_rows(&self) -> (Vec<MenuItemData>, usize) {
        let matches = self.palette_matches();
        let total = matches.len();
        (matches.into_iter().take(PALETTE_ROWS).collect(), total)
    }

    /// Closes the palette and says whether `id` was one of the rows on
    /// offer: a click on a list the query has since moved past does
    /// nothing.
    pub fn palette_pick(&mut self, id: &str) -> bool {
        let known = self.palette_matches().iter().any(|item| item.id.as_str() == id);
        self.palette_close();
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, label: &str, shortcut: &str) -> MenuItemData {
        MenuItemData {
            id: id.into(),
            label: label.into(),
            kind: MenuRow::Action,
            shortcut: shortcut.into(),
            enabled: true,
            ..Default::default()
        }
    }

    fn commands() -> Vec<MenuItemData> {
        vec![
            row("export", "Export", "Ctrl+E"),
            row("undo", "Undo", "Ctrl+Z"),
            row("split", "Split at playhead", "Ctrl+B"),
        ]
    }

    #[test]
    fn an_empty_query_lists_everything() {
        assert_eq!(matching(&commands(), "").len(), 3);
        assert_eq!(matching(&commands(), "   ").len(), 3);
    }

    #[test]
    fn a_query_narrows_by_label_ignoring_case_and_space() {
        let hits = matching(&commands(), "  sPlIt ");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id.as_str(), "split");
    }

    #[test]
    fn a_query_matches_a_chord_too() {
        let hits = matching(&commands(), "ctrl+e");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id.as_str(), "export");
    }

    #[test]
    fn a_query_nobody_answers_is_empty() {
        assert!(matching(&commands(), "nothing called this").is_empty());
    }
}
