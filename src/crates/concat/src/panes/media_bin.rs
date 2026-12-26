// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The media bin: the project's files as cards, filtered, sorted and
//! selected.
//!
//! The bin owns what is the window's about the media and not the
//! document's: the integer row Slint knows each item by, the selection,
//! the filter and the sort, and the card artwork. The peaks and
//! filmstrips are not here: the lanes draw them too, so they stay on the
//! controller's art store. An import probes on a worker and comes back
//! as [`MediaMsg::Imported`], one batch of `AddMedia` commands.

mod analysis;
mod library;
pub(crate) use library::verify_download;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use concat_host::media::{self, MediaSummary};
use concat_project::Command;
use concat_project::model::{self, MediaItem, MediaOrigin, Project};

use crate::format::wave_path;
use crate::host::{probe_error, spawn_in_project};
use crate::i18n::{t, tf};
use crate::panes::Msg;
use crate::studio::Studio;
use crate::ui::{MediaFilter, MediaItemData, MediaKind};

/// Everything that can happen to the bin.
#[derive(Clone, Debug)]
pub enum MediaMsg {
    FilterChanged(MediaFilter),
    /// 0 added, 1 name, 2 kind.
    SortChanged(i32),
    SearchChanged(String),
    /// A card clicked, by its row; additive keeps what was selected.
    Select {
        row: i32,
        additive: bool,
    },
    /// A marquee closed over the grid: the block of cells it caught.
    Band {
        columns: i32,
        from_col: i32,
        to_col: i32,
        from_row: i32,
        to_row: i32,
        additive: bool,
    },
    Remove(i32),
    RemoveSelected,
    /// A card in the grid was dragged and let go on another place in it:
    /// the row it came from and the slot, in the shown order, it was let
    /// go at (0 = before the first card, len = after the last).
    Reorder {
        from_row: i32,
        to_slot: i32,
    },
    /// Files picked, dropped or handed over by the platform.
    Import(Vec<PathBuf>),
    /// The import's worker is done probing.
    Imported {
        results: Vec<Result<MediaSummary, String>>,
        receipts: HashMap<String, serde_json::Value>,
        markdown_skipped: bool,
    },
    /// Everything selected goes on the timeline at the playhead.
    AddSelectedAtPlayhead,
    /// The phone's Add: what was picked, in the order it was picked, onto
    /// the main lane - at the playhead, or after the last picture on it
    /// when `at_end` (the lanes' plus).
    AddPicked {
        at_end: bool,
    },
    /// The phone's Media sheet opened: a pick starts from nothing.
    ClearPicks,
}

/// The bin's state.
pub struct MediaBin {
    /// Slint's rows are integers; the document's ids are strings. Assigned
    /// once per id and never reused, so a payload in flight names the row it
    /// was dragged from.
    rows: HashMap<String, i32>,
    next_row: i32,
    project_name: String,
    other_projects: Vec<MediaItem>,
    search_epoch: u64,
    pub selected: HashSet<String>,
    pub(crate) analysis_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    analysis_asset: Option<String>,
    pub(crate) analysis_status: String,
    pub(crate) analysis_filter: i32,
    pub(crate) analysis_rows: Vec<crate::ui::MaterialAnalysisRow>,
    /// The selection in the order it was made, oldest first: the order a
    /// phone's picks are numbered and laid down in, as every phone
    /// editor's picker numbers them. May name what has since been let go
    /// of; [`MediaBin::picked_in_order`] reads it against `selected`.
    picked: Vec<String>,
    pub filter: MediaFilter,
    pub query: String,
    pub tag_editor: Option<String>,
    /// 0 = Added, 1 = Name, 2 = Kind
    pub sort: usize,
    /// The cards' pictures by media id.
    pub thumbs: HashMap<String, slint::Image>,
    /// A card's waveform path by media id, with the peaks it was drawn
    /// from and the duration it spans: the rows are rebuilt on every
    /// publish, thirty times a second in playback, and the path is the
    /// one expensive line of a row.
    waves: std::cell::RefCell<HashMap<String, (usize, f32, slint::SharedString)>>,
}

impl Default for MediaBin {
    fn default() -> Self {
        Self {
            rows: HashMap::new(),
            next_row: 1,
            project_name: String::new(),
            other_projects: Vec::new(),
            search_epoch: 0,
            selected: HashSet::new(),
            analysis_cancel: None,
            analysis_asset: None,
            analysis_status: String::new(),
            analysis_filter: 0,
            analysis_rows: Vec::new(),
            picked: Vec::new(),
            filter: MediaFilter::All,
            query: String::new(),
            tag_editor: None,
            sort: 0,
            thumbs: HashMap::new(),
            waves: Default::default(),
        }
    }
}

impl MediaBin {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: MediaMsg, studio: &mut Studio) {
        match msg {
            MediaMsg::FilterChanged(filter) => {
                self.filter = filter;
                self.browse_projects(studio);
            }
            MediaMsg::SortChanged(index) => self.sort = (index.max(0) as usize).min(2),
            MediaMsg::SearchChanged(query) => self.query = query,
            MediaMsg::Select { row, additive } => {
                let Some(id) = self
                    .by_row(studio.project(), row)
                    .map(|item| item.id.clone())
                else {
                    return;
                };
                if let Some(item) = self.other(&id) {
                    studio.preview_file(&item.id, &item.name, std::path::Path::new(&item.path));
                    self.selected.clear();
                    self.picked.clear();
                    return;
                }
                self.select(id.clone(), additive);
                // A plain click shows a picture on the monitor, or plays a
                // sound, without putting it on the timeline.
                if !additive {
                    studio.preview_media(&id, row);
                }
            }
            MediaMsg::Band {
                columns,
                from_col,
                to_col,
                from_row,
                to_row,
                additive,
            } => {
                self.selected = self.band(
                    studio.project(),
                    columns,
                    (from_col, to_col),
                    (from_row, to_row),
                    additive,
                );
                self.selected.retain(|id| studio.project().media_by_id(id).is_some());
                let selected = &self.selected;
                self.picked.retain(|id| selected.contains(id));
            }
            MediaMsg::Remove(row) => {
                if let Some(id) = self
                    .by_row(studio.project(), row)
                    .map(|item| item.id.clone())
                {
                    if self.other(&id).is_some() { return; }
                    self.selected.remove(&id);
                    studio.apply(Command::RemoveMedia { media_id: id });
                }
            }
            MediaMsg::RemoveSelected => {
                let doomed: Vec<String> = self.selected.drain().collect();
                if doomed.is_empty() {
                    return;
                }
                studio.apply(Command::Batch {
                    commands: doomed
                        .into_iter()
                        .map(|media_id| Command::RemoveMedia { media_id })
                        .collect(),
                });
            }
            MediaMsg::Reorder { from_row, to_slot } => {
                if let Some(command) = self.reorder_command(studio.project(), from_row, to_slot) {
                    studio.apply(command);
                }
            }
            MediaMsg::Import(mut paths) => {
                if paths.is_empty() || studio.session.is_none() {
                    return;
                }
                let requested = paths.len();
                paths.retain(|path| !is_markdown(path));
                let markdown_skipped = paths.len() != requested;
                if paths.is_empty() {
                    studio.warn(&t("mediaBin.markdownUseChat"));
                    return;
                }
                spawn_in_project(
                    move || {
                        let mut receipts = HashMap::new();
                        let results = paths.iter().map(|path| {
                            let summary = media::probe(&path.to_string_lossy())?;
                            if let Some(credit) = library::download_credit(path) {
                                receipts.insert(summary.path.clone(), credit);
                            }
                            Ok(summary)
                        }).collect::<Vec<_>>();
                        (results, receipts)
                    },
                    move |studio, _, _, (results, receipts)| {
                        studio.handle(Msg::Media(MediaMsg::Imported {
                            results,
                            receipts,
                            markdown_skipped,
                        }))
                    },
                );
            }
            MediaMsg::Imported {
                results,
                receipts,
                markdown_skipped,
            } => {
                let mut commands = Vec::new();
                let mut failures = Vec::new();
                for result in &results {
                    match result {
                        Ok(summary) => commands.push(Command::AddMedia {
                            item: summary.to_new_media(),
                        }),
                        Err(error) => failures.push(error),
                    }
                }
                let added = commands.len();
                if !commands.is_empty() {
                    let before: HashSet<String> = studio
                        .project()
                        .media
                        .iter()
                        .map(|item| item.id.clone())
                        .collect();
                    let first_new = studio.project().media.len();
                    let imported = studio.apply(Command::Batch { commands }).is_some();
                    if let Some(session) = &mut studio.session {
                        session.finish_community_import(first_new, &receipts);
                    }
                    // On a phone the files just brought in come back picked,
                    // in the order the system's picker gave them, so Add is
                    // the one tap left between the picker and the timeline.
                    if crate::platform::phone() {
                        let fresh: Vec<String> = studio
                            .project()
                            .media
                            .iter()
                            .filter(|item| !before.contains(&item.id))
                            .map(|item| item.id.clone())
                            .collect();
                        if !fresh.is_empty() {
                            self.selected = fresh.iter().cloned().collect();
                            self.picked = fresh;
                        }
                    }
                    if imported && let Some(command) = imported_canvas(studio.timeline(), &results)
                    {
                        studio.apply(command);
                        let (width, height) = studio.output_size();
                        // Through the locale files like every other notice
                        // here: the three arms this replaces left the other
                        // twenty-three languages reading English.
                        notify_import(
                            studio,
                            &tf("mediaBin.canvasMatchedVideo", &[&width, &height]),
                            false,
                            markdown_skipped,
                        );
                        return;
                    }
                }
                if let Some(error) = failures.first() {
                    notify_import(studio, &probe_error(error), true, markdown_skipped);
                } else if added > 0 {
                    notify_import(
                        studio,
                        &if added == 1 {
                            t("mediaBin.importedOneFile")
                        } else {
                            tf("mediaBin.importedFiles", &[&added])
                        },
                        false,
                        markdown_skipped,
                    );
                }
            }
            MediaMsg::AddSelectedAtPlayhead => {
                // Onto the timeline: the monitor goes back to it.
                studio.close_source();
                // In the order the grid shows the cards: what the person
                // saw is what lands, one after another.
                let ids = self.laydown_order(studio.project());
                // One after another on one lane, as one step - not each at
                // the playhead on a lane of its own, which stacked them.
                let start = f64::from(studio.playhead.max(0.0));
                studio.apply(Command::AddClipsInSequence {
                    media_ids: ids,
                    track_id: None,
                    start,
                    ripple: false,
                });
            }
            MediaMsg::AddPicked { at_end } => self.add_picked(studio, at_end),
            MediaMsg::ClearPicks => {
                self.selected.clear();
                self.picked.clear();
            }
        }
    }

    /// The selection in the order it was picked: what was picked one by
    /// one first, then anything selected another way, in the bin's order.
    pub fn picked_in_order(&self, project: &Project) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for id in &self.picked {
            if self.selected.contains(id) && !ids.contains(id) && project.media_by_id(id).is_some()
            {
                ids.push(id.clone());
            }
        }
        for item in &project.media {
            if self.selected.contains(&item.id) && !ids.contains(&item.id) {
                ids.push(item.id.clone());
            }
        }
        ids
    }

    /// The selection in the order the grid shows it, for a drag or an Add
    /// that lays several down one after another: what the pointer saw is
    /// what lands. Selected items the current view hides follow, in the
    /// document's order, so nothing picked is dropped on the way.
    pub fn laydown_order(&self, project: &Project) -> Vec<String> {
        let mut ids: Vec<String> = self
            .visible(project)
            .into_iter()
            .filter(|item| self.selected.contains(&item.id))
            .map(|item| item.id.clone())
            .collect();
        for item in &project.media {
            if self.selected.contains(&item.id) && !ids.contains(&item.id) {
                ids.push(item.id.clone());
            }
        }
        ids
    }

    /// What a card let go on another place in the grid asks the document
    /// to do: move it to the slot it was dropped at, in the order the grid
    /// shows. Only the document's own order is rearrangeable - sorted by
    /// name or kind the list is a reading, a filtered or searched grid is a
    /// slice of it - so anywhere else the drop is refused.
    pub fn reorder_command(
        &self,
        project: &Project,
        from_row: i32,
        to_slot: i32,
    ) -> Option<Command> {
        if self.sort != 0 || !self.query.trim().is_empty() {
            return None;
        }
        if matches!(self.filter, MediaFilter::Recent | MediaFilter::Projects) {
            return None;
        }
        let dragged = self.by_row(project, from_row)?.id.clone();
        // Other projects' files are not the document's: they cannot move.
        project.media_by_id(&dragged)?;
        let shown = self.visible(project);
        let from = shown.iter().position(|item| item.id == dragged)?;
        let len = shown.len();
        let slot = (to_slot.max(0) as usize).min(len);
        // The slot was read against the list with the card still in its old
        // place; once lifted out, slots behind it move up one.
        let at = if slot > from { slot - 1 } else { slot };
        if at == from {
            return None;
        }
        let rest: Vec<&MediaItem> = shown
            .iter()
            .filter(|item| item.id != dragged)
            .copied()
            .collect();
        // The dropped item goes before the card now at the slot, or after
        // the last shown card when it dropped past them all. Hidden items
        // between keep their places: the document's order is only nudged
        // where the drop said.
        let position = |wanted: &str| {
            project
                .media
                .iter()
                .filter(|item| item.id != dragged)
                .position(|item| item.id == wanted)
        };
        let index = match rest.get(at) {
            Some(next) => position(&next.id)?,
            None => {
                let last = rest.last()?;
                position(&last.id)? + 1
            }
        };
        Some(Command::MoveMedia {
            media_id: dragged,
            index,
        })
    }

    /// The phone's Add. Pictures go onto the main lane - the lowest one
    /// holding a picture, the main track - inserted where the playhead
    /// is (at the nearer edge of the clip under it, the rest of the lane
    /// moved along to make room) or after the lane's last clip, never past
    /// it into a gap; a timeline with no picture yet starts one. Anything
    /// with a sound file in it keeps the desk's rule, on the lowest lane
    /// free at the playhead for the whole run, since a song inserted into
    /// the picture would push the cut apart. The playhead goes to the last
    /// frame of what landed, so the next Add follows on, and the picks are
    /// let go of.
    fn add_picked(&mut self, studio: &mut Studio, at_end: bool) {
        let project = studio.project();
        let ids = self.picked_in_order(project);
        if ids.is_empty() {
            return;
        }
        let sound = ids.iter().any(|id| {
            project
                .media_by_id(id)
                .is_some_and(|item| item.kind == model::MediaKind::Audio)
        });
        let timeline = studio.timeline();
        let playhead = f64::from(studio.playhead.max(0.0));
        let lane = if sound {
            None
        } else {
            timeline.background_lane().map(str::to_owned)
        };
        let (track_id, start, ripple) = match lane {
            Some(lane) => {
                let end = timeline
                    .clips
                    .iter()
                    .filter(|clip| clip.track_id == lane)
                    .map(|clip| clip.start + clip.duration)
                    .fold(0.0, f64::max);
                // Under a clip, the nearer of its two edges: a playhead a
                // second into a long take means before it, not after it.
                let start = if at_end {
                    end
                } else {
                    timeline
                        .clips
                        .iter()
                        .find(|clip| {
                            clip.track_id == lane
                                && clip.start < playhead
                                && playhead < clip.start + clip.duration
                        })
                        .map_or(playhead.min(end), |clip| {
                            if playhead - clip.start < clip.duration / 2.0 {
                                clip.start
                            } else {
                                clip.start + clip.duration
                            }
                        })
                };
                (Some(lane), start, true)
            }
            None if at_end && !sound => (None, f64::from(studio.duration()), false),
            None => (None, playhead, false),
        };
        let before: HashSet<String> = timeline.clips.iter().map(|clip| clip.id.clone()).collect();
        // Onto the timeline: the monitor goes back to it.
        studio.close_source();
        studio.apply(Command::AddClipsInSequence {
            media_ids: ids,
            track_id,
            start,
            ripple,
        });
        let landed = studio
            .timeline()
            .clips
            .iter()
            .filter(|clip| !before.contains(&clip.id))
            .map(|clip| clip.start + clip.duration)
            .fold(None, |end: Option<f64>, at| {
                Some(end.map_or(at, |end| end.max(at)))
            });
        self.selected.clear();
        self.picked.clear();
        // A frame short of the end, so the monitor shows the last of what
        // landed rather than the black past it, and the next Add - nearer
        // that clip's end than its start - follows on after it.
        if let Some(end) = landed {
            let frame = 1.0 / f64::from(studio.frame_rate().max(1.0));
            studio.seek((end - frame).max(0.0) as f32);
        }
    }

    /// Gives every media item the integer row Slint knows it by. New items
    /// get the next number; nothing is ever renumbered.
    pub fn assign_rows(&mut self, project: &Project) {
        for item in &project.media {
            if !self.rows.contains_key(&item.id) {
                self.rows.insert(item.id.clone(), self.next_row);
                self.next_row += 1;
            }
        }
    }

    /// The item Slint's row names, if it is still in the project.
    pub fn by_row<'a>(&'a self, project: &'a Project, row: i32) -> Option<&'a MediaItem> {
        let id = self.rows.iter().find(|(_, held)| **held == row)?.0;
        project.media_by_id(id).or_else(|| self.other(id))
    }

    /// The row an id is shown at, for a message that names rows.
    pub fn row_of(&self, id: &str) -> Option<i32> {
        self.rows.get(id).copied()
    }

    /// Whether the filter lets an item through. The Media shelves, "All
    /// media" included, are the imports: a file the editor made is on its
    /// origin's shelf under Generated and nowhere else, so a read-aloud
    /// voice is not also the fifth thing under Audio.
    fn shows(filter: MediaFilter, item: &MediaItem) -> bool {
        let imported = item.origin.is_none();
        match filter {
            MediaFilter::All => imported,
            MediaFilter::Video => imported && item.kind == model::MediaKind::Video,
            MediaFilter::Audio => imported && item.kind == model::MediaKind::Audio,
            MediaFilter::Images => imported && item.kind == model::MediaKind::Image,
            MediaFilter::Speech => item.origin == Some(MediaOrigin::Speech),
            MediaFilter::Processed => item.origin == Some(MediaOrigin::Processed),
            MediaFilter::Favorites => item.is_favorite(),
            MediaFilter::Projects => true,
            MediaFilter::Personal => imported && !library::downloaded(item),
            MediaFilter::Downloads => library::downloaded(item),
            MediaFilter::Generated => item.origin.is_some(),
            // The current timeline's placement index decides this in visible().
            MediaFilter::Recent => true,
        }
    }

    pub(crate) fn current_analysis(&self) -> bool {
        self.selected.len() == 1
            && self.analysis_asset.as_ref().is_some_and(|id| self.selected.contains(id))
    }

    pub(crate) fn begin_analysis(&mut self, id: &str, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.begin_batch(cancel);
        self.analysis_asset = Some(id.to_owned());
    }

    pub(crate) fn begin_batch(&mut self, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if let Some(previous) = self.analysis_cancel.replace(cancel) {
            previous.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.analysis_asset = None;
        self.analysis_rows.clear();
    }

    /// A click: the one card, or toggled into what is held.
    fn select(&mut self, id: String, additive: bool) {
        if additive {
            if self.selected.remove(&id) {
                self.picked.retain(|held| *held != id);
            } else {
                self.selected.insert(id.clone());
                self.picked.retain(|held| *held != id);
                self.picked.push(id);
            }
        } else {
            self.selected.clear();
            self.selected.insert(id.clone());
            self.picked = vec![id];
        }
    }

    /// A marquee closed over the grid, as the block of cells it caught. The
    /// walk is over the filtered order, because that is what the grid was
    /// laid out from.
    fn band(
        &self,
        project: &Project,
        columns: i32,
        (from_col, to_col): (i32, i32),
        (from_row, to_row): (i32, i32),
        additive: bool,
    ) -> HashSet<String> {
        let mut next = if additive {
            self.selected.clone()
        } else {
            HashSet::new()
        };
        for (cell, item) in self.visible(project).into_iter().enumerate() {
            let cell = cell as i32;
            let (row, col) = (cell / columns.max(1), cell % columns.max(1));
            if row >= from_row && row <= to_row && col >= from_col && col <= to_col {
                next.insert(item.id.clone());
            }
        }
        next
    }

    /// The items the bin shows, filtered and in the chosen order.
    fn visible<'a>(&'a self, project: &'a Project) -> Vec<&'a MediaItem> {
        let query = self.query.trim().to_lowercase();
        let projects = self.filter == MediaFilter::Projects;
        let mut visible: Vec<&MediaItem> = project
            .media
            .iter()
            .chain(self.other_projects.iter().filter(|_| projects))
            .filter(|item| {
                Self::shows(self.filter, item)
                    || self.filter == MediaFilter::All && !query.is_empty()
            })
            .filter(|item| library::matches(item, &query, projects.then_some(self.project_name.as_str())))
            .collect();
        if self.filter == MediaFilter::Recent {
            let mut latest = HashMap::new();
            for clip in &project.active().clips {
                if clip.media_id.is_empty() {
                    continue;
                }
                // Editor-minted clip IDs carry their creation order across saves;
                // imported documents with other IDs still count as used.
                let serial = clip
                    .id
                    .strip_prefix('c')
                    .and_then(|digits| digits.parse::<u64>().ok())
                    .unwrap_or(0);
                let used = latest.entry(clip.media_id.as_str()).or_insert(0);
                *used = (*used).max(serial);
            }
            visible.retain(|item| latest.contains_key(item.id.as_str()));
            visible.sort_by_key(|item| std::cmp::Reverse(latest[item.id.as_str()]));
            return visible;
        }
        match self.sort {
            // Added: the import order, as the document keeps it.
            0 => {}
            1 => visible.sort_by_key(|item| item.name.to_lowercase()),
            // Video, then audio, then stills; each by name.
            2 => visible.sort_by(|a, b| {
                let rank = |kind: model::MediaKind| match kind {
                    model::MediaKind::Video => 0,
                    model::MediaKind::Audio => 1,
                    model::MediaKind::Image => 2,
                };
                rank(a.kind)
                    .cmp(&rank(b.kind))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            }),
            _ => {}
        }
        visible
    }

    /// The cards, as Slint shows them.
    pub fn rows(&self, studio: &Studio) -> Vec<MediaItemData> {
        let order = self.picked_in_order(studio.project());
        self.visible(studio.project())
            .into_iter()
            .map(|item| {
                // A card is a couple of hundred pixels: sixty-four bars,
                // each three quarters of its pitch, is what reads best at
                // that size - fuller than a lane's candles, on purpose.
                let wave = match studio.peaks.get(&item.id) {
                    Some(peaks) if item.kind == model::MediaKind::Audio => {
                        let duration = item.duration.unwrap_or(0.0) as f32;
                        let drawn_from = std::sync::Arc::as_ptr(peaks) as usize;
                        let mut waves = self.waves.borrow_mut();
                        match waves.get(&item.id) {
                            Some((from, span, path))
                                if *from == drawn_from && *span == duration =>
                            {
                                path.clone()
                            }
                            _ => {
                                let path: slint::SharedString =
                                    wave_path(peaks, 0.0, duration, 64, 0.75).as_str().into();
                                waves.insert(item.id.clone(), (drawn_from, duration, path.clone()));
                                path
                            }
                        }
                    }
                    _ => slint::SharedString::default(),
                };
                MediaItemData {
                    id: *self.rows.get(&item.id).unwrap_or(&0),
                    name: library::label(item, (self.filter == MediaFilter::Projects).then_some(self.project_name.as_str())).into(),
                    kind: media_kind_of(item.kind),
                    duration: item.duration.unwrap_or(0.0) as f32,
                    format: std::path::Path::new(&item.path)
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .map(|extension| extension.to_ascii_lowercase())
                        .unwrap_or_default()
                        .into(),
                    thumbnail: self.thumbs.get(&item.id).cloned().unwrap_or_default(),
                    wave,
                    missing: item.missing,
                    favorite: item.is_favorite(),
                    selected: self.selected.contains(&item.id),
                    pick: order
                        .iter()
                        .position(|id| *id == item.id)
                        .map_or(0, |at| at as i32 + 1),
                }
            })
            .collect()
    }
}

/// A single imported video can set the dimensions of an empty default canvas.
fn imported_canvas(
    timeline: &model::Timeline,
    results: &[Result<MediaSummary, String>],
) -> Option<Command> {
    if !timeline.clips.is_empty()
        || !matches!(
            (timeline.video.width, timeline.video.height),
            (1920, 1080) | (1080, 1920)
        )
    {
        return None;
    }
    let [Ok(summary)] = results else {
        return None;
    };
    if summary.kind != model::MediaKind::Video {
        return None;
    }
    let source = summary.video.as_ref()?;
    let video = model::VideoSettings {
        width: source.width,
        height: source.height,
        ..timeline.video
    };
    (video != timeline.video && video.is_sane()).then(|| Command::SetTimelineVideo {
        timeline_id: timeline.id.clone(),
        video,
    })
}

/// The document's kind as the card's.
fn media_kind_of(kind: model::MediaKind) -> MediaKind {
    match kind {
        model::MediaKind::Video => MediaKind::Video,
        model::MediaKind::Audio => MediaKind::Audio,
        model::MediaKind::Image => MediaKind::Image,
    }
}

fn is_markdown(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

fn notify_import(studio: &mut Studio, message: &str, failed: bool, markdown_skipped: bool) {
    if !markdown_skipped {
        studio.notify(message, failed);
        return;
    }
    let message = format!("{} {}", message, t("mediaBin.markdownUseChat"));
    if failed {
        studio.notify(&message, true);
    } else {
        studio.warn(&message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::{MediaKind as Kind, Project};

    #[test]
    fn markdown_files_are_routed_away_from_the_decoder() {
        for name in ["成片素材清单.md", "reference.MARKDOWN"] {
            assert!(is_markdown(std::path::Path::new(name)));
        }
        for name in ["clip.md.mov", "media", "clip.wav"] {
            assert!(!is_markdown(std::path::Path::new(name)));
        }
    }

    fn project() -> Project {
        let mut project = Project::default();
        for (id, name, kind) in [
            ("v1", "Zebra.mp4", Kind::Video),
            ("a1", "alpha.wav", Kind::Audio),
            ("i1", "Mid.png", Kind::Image),
            ("v2", "apple.mov", Kind::Video),
        ] {
            project.media.push(MediaItem {
                id: id.to_owned(),
                name: name.to_owned(),
                kind,
                ..MediaItem::default()
            });
        }
        project
    }

    fn portrait(kind: Kind) -> Result<MediaSummary, String> {
        Ok(MediaSummary {
            path: "portrait.mp4".into(),
            duration: Some(1.0),
            kind,
            video: (kind != Kind::Audio).then(|| concat_host::media::VideoStreamInfo {
                index: 0,
                codec: "mpeg4".into(),
                width: 1080,
                height: 1920,
                frame_rate: 30.0,
                frame_rate_fraction: "30/1".into(),
                color_range: None,
                color_space: model::ColorSpace::Sdr,
            }),
            audio: None,
            audio_tracks: Vec::new(),
        })
    }

    #[test]
    fn a_single_video_resizes_an_empty_default_canvas_without_changing_its_rate() {
        let original = model::VideoSettings {
            rate_num: 24000,
            rate_den: 1001,
            ..model::VideoSettings::default()
        };
        let mut editor = concat_project::Editor::with_video(original);
        let command = imported_canvas(editor.project().active(), &[portrait(Kind::Video)])
            .expect("resize is available");
        editor.apply(command).expect("resizes the canvas");
        assert_eq!(
            editor.project().active().video,
            model::VideoSettings {
                width: 1080,
                height: 1920,
                ..original
            }
        );
    }

    #[test]
    fn an_import_leaves_a_canvas_with_clips_alone() {
        let mut timeline = model::Timeline::default();
        timeline
            .clips
            .push(std::sync::Arc::new(model::Clip::default()));
        assert!(imported_canvas(&timeline, &[portrait(Kind::Video)]).is_none());
    }

    #[test]
    fn a_multi_file_import_leaves_the_canvas_alone() {
        let timeline = model::Timeline::default();
        assert!(
            imported_canvas(&timeline, &[portrait(Kind::Video), portrait(Kind::Video)]).is_none()
        );
        assert!(
            imported_canvas(
                &timeline,
                &[portrait(Kind::Video), Err("probe failed".into())]
            )
            .is_none()
        );
    }

    #[test]
    fn audio_and_stills_leave_the_canvas_alone() {
        let timeline = model::Timeline::default();
        for kind in [Kind::Audio, Kind::Image] {
            assert!(imported_canvas(&timeline, &[portrait(kind)]).is_none());
        }
    }

    #[test]
    fn undo_restores_the_original_canvas_and_keeps_the_media() {
        let mut editor = concat_project::Editor::new();
        let summary = portrait(Kind::Video).expect("a probed video");
        editor
            .apply(Command::Batch {
                commands: vec![Command::AddMedia {
                    item: summary.to_new_media(),
                }],
            })
            .expect("imports the video");
        let command = imported_canvas(editor.project().active(), &[Ok(summary)])
            .expect("resize is available");
        editor.apply(command).expect("resizes the canvas");
        assert_eq!(editor.project().active().video.width, 1080);
        assert!(editor.undo());
        assert_eq!(
            editor.project().active().video,
            model::VideoSettings::default()
        );
        assert_eq!(editor.project().media.len(), 1);
    }

    #[test]
    fn rows_are_assigned_once_and_never_reused() {
        let mut bin = MediaBin::default();
        let mut project = project();
        bin.assign_rows(&project);
        let zebra = bin.by_row(&project, 1).expect("row 1").id.clone();
        assert_eq!(zebra, "v1");
        // The first item goes; its row goes with it and is never given out
        // again, so a payload in flight cannot name the wrong file.
        project.media.remove(0);
        bin.assign_rows(&project);
        assert!(bin.by_row(&project, 1).is_none());
        project.media.push(MediaItem {
            id: "v3".to_owned(),
            ..MediaItem::default()
        });
        bin.assign_rows(&project);
        assert_eq!(bin.by_row(&project, 5).expect("a new row").id, "v3");
        assert!(bin.by_row(&project, 0).is_none(), "zero names nothing");
        assert!(bin.by_row(&project, -7).is_none());
    }

    #[test]
    fn a_filter_and_a_sort_shape_the_visible_list() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.filter = MediaFilter::Video;
        bin.sort = 1;
        let names: Vec<&str> = bin
            .visible(&project)
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4"], "by name, case aside");
        bin.filter = MediaFilter::All;
        bin.sort = 2;
        let names: Vec<&str> = bin
            .visible(&project)
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(names, ["apple.mov", "Zebra.mp4", "alpha.wav", "Mid.png"]);
        bin.sort = 99;
        assert_eq!(
            bin.visible(&project).len(),
            4,
            "an unknown sort keeps the order"
        );
    }

    #[test]
    fn project_search_favorites_and_recent_read_the_displayed_items() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.media[2].origin = Some(MediaOrigin::Processed);
        project.media[2]
            .extra
            .insert("bobbyCatFavorite".into(), serde_json::json!(true));
        project.media[2]
            .extra
            .insert("bobbyCatTags".into(), serde_json::json!(["Product"]));
        bin.query = "PRODUCT".into();
        assert_eq!(bin.visible(&project)[0].id, "i1");
        assert_eq!(
            bin.band(&project, 2, (0, 0), (0, 0), false),
            HashSet::from(["i1".into()])
        );

        bin.query.clear();
        bin.filter = MediaFilter::Favorites;
        assert_eq!(bin.visible(&project)[0].id, "i1");

        let clips = &mut project.active_mut().clips;
        for (id, media_id, start) in [
            ("c3", "a1", 30.0),
            ("c12", "v1", 0.0),
            ("old-id", "i1", 60.0),
        ] {
            clips.push(std::sync::Arc::new(model::Clip {
                id: id.into(),
                media_id: media_id.into(),
                start,
                ..Default::default()
            }));
        }
        bin.filter = MediaFilter::Recent;
        let ids: Vec<_> = bin
            .visible(&project)
            .into_iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(ids, ["v1", "a1", "i1"]);
    }

    #[test]
    fn a_generated_voice_is_on_its_own_shelf_and_no_other() {
        let mut bin = MediaBin::default();
        let mut project = project();
        project.media.push(MediaItem {
            id: "s1".to_owned(),
            name: "Voice 1.wav".to_owned(),
            kind: Kind::Audio,
            origin: Some(MediaOrigin::Speech),
            ..MediaItem::default()
        });
        let names = |bin: &MediaBin| -> Vec<String> {
            bin.visible(&project)
                .iter()
                .map(|item| item.name.clone())
                .collect()
        };
        // Not under All media, not under Audio, though it is audio.
        bin.filter = MediaFilter::All;
        assert_eq!(names(&bin).len(), 4, "the imports, and only them");
        bin.filter = MediaFilter::Audio;
        assert_eq!(names(&bin), ["alpha.wav"]);
        bin.filter = MediaFilter::Speech;
        assert_eq!(names(&bin), ["Voice 1.wav"]);
        // A marquee on the Speech shelf walks the Speech shelf.
        let caught = bin.band(&project, 3, (0, 2), (0, 0), false);
        assert_eq!(caught.len(), 1);
        assert!(caught.contains("s1"));
        // Rows are minted for it like any other, so a drag can name it.
        bin.assign_rows(&project);
        assert_eq!(bin.by_row(&project, 5).expect("row 5").id, "s1");
    }

    #[test]
    fn a_click_toggles_only_when_additive() {
        let mut bin = MediaBin::default();
        bin.select("a".into(), false);
        bin.select("b".into(), false);
        assert_eq!(bin.selected.len(), 1);
        assert!(bin.selected.contains("b"));
        bin.select("a".into(), true);
        assert_eq!(bin.selected.len(), 2);
        bin.select("a".into(), true);
        assert!(!bin.selected.contains("a"));
    }

    #[test]
    fn analysis_follows_exactly_one_selected_source() {
        let mut bin = MediaBin::default();
        bin.select("v1".into(), false);
        assert!(!bin.current_analysis());
        bin.begin_analysis("v1", Default::default());
        assert!(bin.current_analysis());
        bin.select("v2".into(), true);
        assert!(!bin.current_analysis());
        bin.select("v2".into(), false);
        assert!(!bin.current_analysis());
        bin.select("v1".into(), false);
        assert!(bin.current_analysis());
        bin.selected.clear();
        assert!(!bin.current_analysis());
    }

    #[test]
    fn a_new_source_supersedes_the_pending_analysis() {
        let mut bin = MediaBin::default();
        bin.select("v1".into(), false);
        let old = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        bin.begin_analysis("v1", old.clone());
        bin.select("v2".into(), false);
        bin.begin_analysis("v2", Default::default());
        assert!(old.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!std::sync::Arc::ptr_eq(bin.analysis_cancel.as_ref().unwrap(), &old));
        assert!(bin.current_analysis());
        bin.select("v1".into(), false);
        assert!(!bin.current_analysis());
    }

    #[test]
    fn picks_are_numbered_in_the_order_they_were_made() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.select("i1".into(), true);
        bin.select("v1".into(), true);
        bin.select("a1".into(), true);
        assert_eq!(bin.picked_in_order(&project), ["i1", "v1", "a1"]);
        // Let go of and picked again, it goes to the back of the line.
        bin.select("i1".into(), true);
        assert_eq!(bin.picked_in_order(&project), ["v1", "a1"]);
        bin.select("i1".into(), true);
        assert_eq!(bin.picked_in_order(&project), ["v1", "a1", "i1"]);
        // Selected some other way, it follows in the bin's order.
        bin.selected.insert("v2".into());
        assert_eq!(bin.picked_in_order(&project), ["v1", "a1", "i1", "v2"]);
        // A plain click starts over.
        bin.select("v2".into(), false);
        assert_eq!(bin.picked_in_order(&project), ["v2"]);
    }

    #[test]
    fn a_card_let_go_elsewhere_in_the_bin_asks_for_a_move() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.assign_rows(&project);
        let row = |bin: &MediaBin, id: &str| bin.row_of(id).expect("a row");
        // Dragged to the front: before whatever showed first.
        assert_eq!(
            bin.reorder_command(&project, row(&bin, "v2"), 0),
            Some(Command::MoveMedia {
                media_id: "v2".into(),
                index: 0,
            })
        );
        // Dropped past the last card: after the last shown one.
        assert_eq!(
            bin.reorder_command(&project, row(&bin, "v1"), 4),
            Some(Command::MoveMedia {
                media_id: "v1".into(),
                index: 3,
            })
        );
        // Dropped on itself, before or after its own middle: nothing to do.
        assert_eq!(bin.reorder_command(&project, row(&bin, "a1"), 1), None);
        assert_eq!(bin.reorder_command(&project, row(&bin, "a1"), 2), None);
        // A slice reorders within the document's order: v2 in front of v1
        // in the Video shelf is before v1 in the bin as well.
        bin.filter = MediaFilter::Video;
        assert_eq!(
            bin.reorder_command(&project, row(&bin, "v2"), 0),
            Some(Command::MoveMedia {
                media_id: "v2".into(),
                index: 0,
            })
        );
        // Sorted by name the grid is a reading, not a shelf; a search and
        // the Recent shelf are slices with no place to drop into.
        bin.filter = MediaFilter::All;
        bin.sort = 1;
        assert_eq!(bin.reorder_command(&project, row(&bin, "v2"), 0), None);
        bin.sort = 0;
        bin.query = "alpha".into();
        assert_eq!(bin.reorder_command(&project, row(&bin, "v2"), 0), None);
        bin.query.clear();
        bin.filter = MediaFilter::Recent;
        assert_eq!(bin.reorder_command(&project, row(&bin, "v2"), 0), None);
        bin.filter = MediaFilter::All;
        // A row that names nothing is refused, like a drag from elsewhere.
        assert_eq!(bin.reorder_command(&project, 999, 0), None);
    }

    #[test]
    fn a_laydown_follows_the_order_the_grid_shows() {
        let mut bin = MediaBin::default();
        let project = project();
        bin.selected = ["v1", "i1", "v2"].into_iter().map(str::to_owned).collect();
        // In the document's order.
        assert_eq!(bin.laydown_order(&project), ["v1", "i1", "v2"]);
        // Sorted by name, the cards land in the order they were read.
        bin.sort = 1;
        assert_eq!(bin.laydown_order(&project), ["v2", "i1", "v1"]);
        // A card the filter hides still lands, after the shown ones.
        bin.sort = 0;
        bin.filter = MediaFilter::Video;
        bin.selected.insert("a1".into());
        assert_eq!(bin.laydown_order(&project), ["v1", "v2", "i1", "a1"]);
    }

    #[test]
    fn a_band_walks_the_filtered_grid_and_survives_zero_columns() {
        let mut bin = MediaBin::default();
        let project = project();
        // Two columns over all four: rows are (v1 a1) (i1 v2).
        let caught = bin.band(&project, 2, (1, 1), (0, 1), false);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains("a1") && caught.contains("v2"));
        // Zero or negative columns is one column, not a division by zero.
        let caught = bin.band(&project, 0, (0, 0), (0, 3), false);
        assert_eq!(caught.len(), 4);
        let caught = bin.band(&project, -3, (0, 0), (5, 9), false);
        assert!(caught.is_empty(), "rows past the end catch nothing");
        // Additive keeps what was there; a filter changes the walk.
        bin.selected.insert("x".into());
        bin.filter = MediaFilter::Images;
        let caught = bin.band(&project, 1, (0, 0), (0, 0), true);
        assert_eq!(caught.len(), 2);
        assert!(caught.contains("i1") && caught.contains("x"));
    }
}
