// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors
//! Reading the edit back out of the session, and changing it.

use super::*;

impl Studio {
    // ── reading the edit ──

    /// The session owns the only committed project, including manual rows.
    pub fn project(&self) -> &Project {
        self.session.as_ref().map_or(&self.empty, Session::project)
    }

    pub(crate) fn view(&self) -> crate::project_view::ActiveView<'_> {
        let mut view = crate::project_view::ActiveView::new(self.project());
        if let Some(draft) = self.echo.current() {
            view.timeline = draft.active();
        }
        view
    }

    /// A trial command runs on a copy of the base editor. Resolve manual
    /// rows from the live session, including rows restored since opening.
    pub(crate) fn visible_scratch(&self, scratch: Project) -> Project {
        let Some(session) = self.session.as_ref() else {
            return scratch;
        };
        let rows = session
            .project()
            .extra
            .get("overrides")
            .and_then(serde_json::Value::as_array);
        if rows.is_none()
            && !scratch
                .extra
                .get("overrides")
                .is_some_and(serde_json::Value::is_array)
        {
            return scratch;
        }
        concat_project::overrides::project(&scratch, rows.map_or(&[], Vec::as_slice))
    }

    pub fn timeline(&self) -> &Timeline {
        self.view().timeline
    }

    pub fn clip(&self, id: &str) -> Option<&Clip> {
        self.timeline().clip(id)
    }

    /// The active timeline's frame rate. With no project open, the empty
    /// project's one timeline answers, at the default.
    pub fn frame_rate(&self) -> f32 {
        self.project().active().video.rate() as f32
    }

    /// The active timeline's output size.
    pub fn output_size(&self) -> (u32, u32) {
        let video = self.project().active().video;
        (video.width, video.height)
    }

    /// The monitor's quality tier for the active timeline: 0 full, 1 half,
    /// 2 quarter; see `MonitorPane::quality_of`.
    pub fn quality_of(&self) -> usize {
        self.monitor.quality_of(self.project())
    }

    /// The track a row index names. Rows count from the top of the panel and
    /// the model stores lanes bottom-most first - the compositing order - so
    /// this is the one place the two orders meet.
    /// Asks before the track on lane `row` goes, empty or not: a track is
    /// a whole lane of the cut, and the button that drops it sits beside
    /// the ones that hide and mute it.
    /// Lets go of every picture and waveform made for the project's media,
    /// as a project closes or another opens: the bin's thumbnails, the
    /// filmstrips, the waveform pyramids and their drawn envelopes. They
    /// were never dropped, so each project opened in a session added its
    /// art to the last one's until the app quit.
    pub(super) fn forget_art(&mut self) {
        self.peaks.clear();
        self.strips.clear();
        self.windows.clear();
        self.art_pending.clear();
        self.window_pending.clear();
        self.waves.borrow_mut().clear();
        self.media.thumbs.clear();
    }

    pub fn ask_remove_track(&mut self, row: i32) {
        let Some(track) = self.row_track(row).filter(|track| track.is_removable()) else {
            return;
        };
        self.confirm = Some(Confirm::RemoveTrack {
            track_id: track.id.clone(),
        });
    }

    /// The confirmation sheet's answer: go ahead with what it asked about.
    pub fn confirm_accepted(&mut self) {
        match self.confirm.take() {
            Some(Confirm::RemoveTrack { track_id }) => {
                self.apply(Command::RemoveTrack { track_id });
            }
            Some(Confirm::ReplaceExport { .. }) => {
                self.handle(crate::panes::Msg::Export(
                    crate::panes::export::ExportMsg::Overwrite,
                ));
            }
            Some(Confirm::Restart) => {
                let project = self
                    .session
                    .as_ref()
                    .map(|session| std::path::PathBuf::from(session.path()));
                crate::panes::settings::restart(project);
            }
            #[cfg(target_os = "android")]
            Some(Confirm::LastRunClosed) => {
                if let Err(error) = crate::platform::share_log() {
                    self.notify(&tf("settings.couldNotShareLog", &[&error]), true);
                }
            }
            Some(Confirm::QuitWithoutSaving { .. }) => {
                crate::closing("by Quit without saving");
                log::warn!(
                    "close: {} could not be saved, and the person chose to leave without it; its unsaved edits are lost",
                    self.project_name
                );
                self.release_project();
                slint::quit_event_loop().ok();
            }
            None => {}
        }
    }

    /// The confirmation sheet, as Slint shows it.
    pub(super) fn confirm_data(&self) -> crate::ui::ConfirmData {
        let Some(confirm) = &self.confirm else {
            return crate::ui::ConfirmData::default();
        };
        match confirm {
            Confirm::RemoveTrack { track_id } => {
                let clips = self
                    .timeline()
                    .clips
                    .iter()
                    .filter(|clip| &clip.track_id == track_id)
                    .count();
                let message = match clips {
                    0 => t("timeline.deleteTrackEmpty"),
                    1 => t("timeline.deleteTrackOneClip"),
                    many => tf("timeline.deleteTrackClips", &[&many]),
                };
                crate::ui::ConfirmData {
                    open: true,
                    title: t("timeline.deleteTrackTitle").into(),
                    message: message.into(),
                    action: t("common.delete").into(),
                    ..Default::default()
                }
            }
            Confirm::ReplaceExport { path } => crate::ui::ConfirmData {
                open: true,
                title: t("export.replaceFileTitle").into(),
                message: tf("export.replaceFileMessage", &[path]).into(),
                action: t("export.replace").into(),
                ..Default::default()
            },
            Confirm::QuitWithoutSaving { error } => crate::ui::ConfirmData {
                open: true,
                title: t("close.unsavedTitle").into(),
                message: tf("close.unsavedMessage", &[error]).into(),
                action: t("close.quitWithoutSaving").into(),
                ..Default::default()
            },
            Confirm::Restart => crate::ui::ConfirmData {
                open: true,
                title: t("settings.restartTitle").into(),
                message: t("settings.restartMessage").into(),
                action: t("settings.restartNow").into(),
                cancel: t("settings.restartLater").into(),
                calm: true,
                glyph: crate::ui::Glyph::Reset,
            },
            #[cfg(target_os = "android")]
            Confirm::LastRunClosed => crate::ui::ConfirmData {
                open: true,
                title: t("start.lastRunClosedTitle").into(),
                message: t("start.lastRunClosed").into(),
                action: t("settings.shareTheLog").into(),
                cancel: t("relink.notNow").into(),
                calm: true,
                glyph: crate::ui::Glyph::Export,
            },
        }
    }

    pub fn row_track(&self, row: i32) -> Option<&Track> {
        let tracks = &self.timeline().tracks;
        let count = tracks.len() as i32;
        if row < 0 || row >= count {
            return None;
        }
        tracks.get((count - 1 - row) as usize)
    }

    pub fn row_of(&self, track_id: &str) -> i32 {
        let tracks = &self.timeline().tracks;
        tracks
            .iter()
            .position(|track| track.id == track_id)
            .map(|index| tracks.len() as i32 - 1 - index as i32)
            .unwrap_or(0)
    }

    pub fn locked(&self, track_id: &str) -> bool {
        self.lanes
            .lane_view
            .get(track_id)
            .is_some_and(|view| view.locked)
    }

    pub(super) fn lane_size(&self, track_id: &str) -> TrackSize {
        self.lanes
            .lane_view
            .get(track_id)
            .map_or(TrackSize::Auto, |view| view.size)
    }

    /// How tall one lane is drawn: a lane takes the height of the tallest
    /// thing on it. Keep empty starter rows compact so all five fit together;
    /// empty free rows retain the default middle size.
    pub(super) fn lane_height(&self, lane: &Track) -> f32 {
        match self.lane_size(&lane.id) {
            TrackSize::Small => LANE_SMALL,
            TrackSize::Medium => LANE_MEDIUM,
            TrackSize::Large => LANE_LARGE,
            TrackSize::Auto => {
                let tallest = self
                    .timeline()
                    .clips
                    .iter()
                    .filter(|clip| clip.track_id == lane.id)
                    .map(|clip| match clip.kind {
                        model::ClipKind::Video | model::ClipKind::Image => LANE_LARGE,
                        model::ClipKind::Audio => LANE_MEDIUM,
                        // A title is its name strip alone; a layer has no
                        // picture at all; a shape's name says what it is.
                        // None needs a body's height.
                        model::ClipKind::Text
                        | model::ClipKind::Layer
                        | model::ClipKind::SoundLayer
                        | model::ClipKind::Shape
                        | model::ClipKind::Transition => LANE_SMALL,
                    })
                    .fold(0.0_f32, f32::max);
                if tallest > 0.0 {
                    tallest
                } else if lane.role.is_some() {
                    LANE_SMALL
                } else {
                    LANE_MEDIUM
                }
            }
        }
    }

    /// Every lane's height, top-most first.
    pub fn lane_heights(&self) -> Vec<f32> {
        self.timeline()
            .tracks
            .iter()
            .rev()
            .map(|lane| self.lane_height(lane))
            .collect()
    }

    pub fn row_at(&self, y: f32) -> i32 {
        row_at(&self.lane_heights(), y)
    }

    /// Seconds the project runs to, for Fit and for the scroll floor.
    pub fn duration(&self) -> f32 {
        self.timeline().duration() as f32
    }

    /// The edit point next to the playhead - the nearest clip start or end
    /// on any lane, the origin or the project's end - after it when
    /// `forward`, before it otherwise; the playhead itself when there is
    /// none that way. Counted in whole frames, so a playhead parked on a
    /// cut is on it and the next press goes on to the one beyond, however
    /// the seconds round. Up and Down, as Premiere and Resolve put them.
    pub fn edit_point(&self, forward: bool) -> f32 {
        let spans: Vec<(f64, f64)> = self
            .timeline()
            .clips
            .iter()
            .map(|clip| (clip.start, clip.duration))
            .collect();
        edit_point(&spans, self.playhead, self.frame_rate(), forward)
    }

    /// Clip edges, the playhead and zero all pull, and the nearest inside
    /// the threshold wins.
    /// How far a moving set of clips should shift so the nearest of its
    /// edges - any clip's start or end - lands on a snap target: the
    /// origin, the playhead, or an edge of a clip that is not moving. Zero
    /// when nothing is in reach. A drag used to snap only the dragged
    /// clip's start, so an end never met the next clip (reported on
    /// Reddit), and a group could snap to where its own clips had been.
    pub fn snap_shift(&self, edges: &[f32], threshold: f32, moving: &[&str]) -> f32 {
        if !self.lanes.snap {
            return 0.0;
        }
        let mut targets = vec![0.0, self.playhead];
        for clip in &self.timeline().clips {
            if moving.contains(&clip.id.as_str()) {
                continue;
            }
            targets.push(clip.start as f32);
            targets.push((clip.start + clip.duration) as f32);
        }
        let mut best = 0.0;
        let mut best_distance = threshold;
        for &edge in edges {
            for &target in &targets {
                let distance = (target - edge).abs();
                if distance < best_distance {
                    best = target - edge;
                    best_distance = distance;
                }
            }
        }
        best
    }

    pub fn snapped(&self, time: f32, threshold: f32, exclude: &str) -> f32 {
        if !self.lanes.snap {
            return time;
        }
        let mut best = time;
        let mut best_distance = threshold;
        let mut consider = |target: f32| {
            let distance = (target - time).abs();
            if distance < best_distance {
                best = target;
                best_distance = distance;
            }
        };
        consider(0.0);
        consider(self.playhead);
        for clip in &self.timeline().clips {
            if clip.id == exclude {
                continue;
            }
            consider(clip.start as f32);
            consider((clip.start + clip.duration) as f32);
        }
        best
    }

    // ── changing the edit ──

    /// Applies one command to the session and reports the id it minted.
    /// A refusal becomes a notice; the echo, if any, is dropped either way,
    /// because the session's project is the truth again.
    /// Logs one line of the activity trail, folding a burst of one kind
    /// of message into its first line and, when the burst ends - a
    /// different message, an edit, or a pause - one line with the count.
    pub(super) fn note_activity(&mut self, activity: crate::panes::Activity) {
        use crate::panes::Burst;
        let now = std::time::Instant::now();
        let Some(key) = activity.burst else {
            self.end_burst();
            log::log!(activity.level, "{}", activity.line);
            return;
        };
        match &mut self.activity_burst {
            Some(burst) if burst.key == key && now.duration_since(burst.last) < Burst::GAP => {
                burst.count += 1;
                burst.line = activity.line;
                burst.last = now;
            }
            _ => {
                self.end_burst();
                log::log!(activity.level, "{}", activity.line);
                self.activity_burst = Some(Burst {
                    key,
                    line: activity.line,
                    count: 1,
                    began: now,
                    last: now,
                });
            }
        }
    }

    /// Ends the burst being folded, if one is, with its count.
    pub(super) fn end_burst(&mut self) {
        if let Some(burst) = self.activity_burst.take() {
            burst.flush();
        }
    }

    /// Document revision used to reject proposals based on an earlier edit.
    pub(crate) fn edit_revision(&self) -> u64 {
        self.revision
    }

    /// AI candidates are validated against the saved manifest.
    pub(crate) fn has_unsaved_edits(&self) -> bool {
        self.dirty
    }

    pub fn apply(&mut self, mut command: Command) -> Option<String> {
        // An edit ends whatever burst the view was in.
        self.end_burst();
        let words = command_words(&command);
        Asked::log(format_args!("edit: {words}"));
        self.flush_commit();
        self.echo.clear();
        // Anything but an inspector commit ends the coalescing window; the
        // commit path sets `last_commit` again right after calling here.
        self.last_commit = None;
        let session = self.session.as_mut()?;
        // The AI inverse round-trips editable fields through serde. Unread
        // document entries are skipped there and belong to the open session.
        if let Command::RevertAiEdit { restored } = &mut command {
            restored.unread.clone_from(&session.base_project().unread);
        }
        let chosen = matches!(command, Command::SetTimelineVideo { .. });
        let before = session.video().color_space;
        match session.apply_typed(command) {
            Ok(view) => {
                let after = session.video().color_space;
                self.after_change();
                if !chosen {
                    self.tell_of_hdr(before, after);
                }
                view.created_id
            }
            Err(error) => {
                log::warn!("edit: {words} was asked for and refused: {error}; nothing changed");
                let message = match error {
                    concat_project::CommandError::PauseWouldRemoveSubtitle => {
                        crate::i18n::t("pauses.wouldRemoveSubtitle")
                    }
                    concat_project::CommandError::PauseWouldTrimKeyframedSubtitle => {
                        crate::i18n::t("pauses.wouldTrimKeyframedSubtitle")
                    }
                    _ => error.to_string(),
                };
                self.notify(&message, true);
                None
            }
        }
    }

    /// [`Studio::apply`] as one move of an inspector gesture: the same
    /// bookkeeping, but the editor folds it into the gesture's undo step
    /// and the coalescing window stays open for the next move.
    pub(super) fn apply_within(&mut self, gesture: &str, command: Command) -> Option<String> {
        // A knob's gesture, folded into one step; said at Debug, since a
        // dial turned is many of these.
        let words = command_words(&command);
        log::debug!("edit: {words} (part of one gesture)");
        self.flush_commit();
        self.echo.clear();
        let session = self.session.as_mut()?;
        let before = session.video().color_space;
        match session.apply_within(Some(gesture), command) {
            Ok(view) => {
                let after = session.video().color_space;
                self.after_change();
                self.tell_of_hdr(before, after);
                view.created_id
            }
            Err(error) => {
                log::warn!("edit: {words} was asked for and refused: {error}; nothing changed");
                self.notify(&error, true);
                None
            }
        }
    }

    /// [`Studio::apply`], or [`Studio::apply_within`] when `gesture` names
    /// one: for the edits that are a step of their own from one caller and
    /// part of a larger step from another, as laying a copy is.
    pub(super) fn apply_in(&mut self, gesture: Option<&str>, command: Command) -> Option<String> {
        match gesture {
            Some(gesture) => self.apply_within(gesture, command),
            None => self.apply(command),
        }
    }

    /// Says so when an edit turned the active timeline HDR - its first HDR
    /// clip, which the editor follows (see `Editor::follow_first_hdr`) - so
    /// the change is never a surprise, and says where it is set back.
    pub(super) fn tell_of_hdr(&mut self, before: model::ColorSpace, after: model::ColorSpace) {
        if before.is_sdr() && after.is_hdr() {
            let name = self.timeline().name.clone();
            self.notify(&tf("studio.timelineNowHdr", &[&name]), false);
        }
    }

    /// The bookkeeping every change to the edit needs: the caches that
    /// follow the document, the autosave, the monitor and the mix.
    pub(super) fn after_change(&mut self) {
        self.dirty = true;
        self.revision += 1;
        self.assign_media_rows();
        let survivors: HashSet<String> = self
            .timeline()
            .clips
            .iter()
            .map(|clip| clip.id.clone())
            .collect();
        self.selection.retain(|id| survivors.contains(id));
        self.schedule_autosave();
        self.sync_audio();
        self.request_media_art();
        self.request_preview();
        self.ensure_cutouts();
        self.ensure_stabilizers();
        self.ensure_voices();
        self.ensure_regions();
    }

    /// Only a direct inspector, canvas or caption edit reaches this boundary.
    /// Keep timing, keys, media, etc. on the normal command path. AI calls
    /// apply() directly and must never accidentally create a user correction.
    fn extract_manual_edits(&self, commands: &mut Vec<Command>) -> Vec<Clip> {
        let Some(session) = self.session.as_ref() else { return Vec::new() };
        let mut changes = Vec::<Clip>::new();
        commands.retain_mut(|command| {
            let id = match command {
                Command::SetClipTransform { clip_id, .. } => clip_id,
                Command::UpdateClip { clip_id, patch }
                    if patch.text.is_some() || patch.opacity.is_some() => clip_id,
                _ => return true,
            };
            let Some(original) = session.project().active().clip(id) else { return true };
            let pos = changes.iter().position(|c| c.id == *id).unwrap_or_else(|| {
                changes.push(original.clone());
                changes.len() - 1
            });
            let clip = &mut changes[pos];
            match command {
                Command::SetClipTransform { scale, offset_x, offset_y, rotation, stretch_x, stretch_y, .. } => {
                    clip.scale = scale.unwrap_or(clip.scale);
                    clip.offset_x = offset_x.unwrap_or(clip.offset_x);
                    clip.offset_y = offset_y.unwrap_or(clip.offset_y);
                    clip.rotation = rotation.unwrap_or(clip.rotation);
                    clip.stretch_x = stretch_x.unwrap_or(clip.stretch_x);
                    clip.stretch_y = stretch_y.unwrap_or(clip.stretch_y);
                    false
                }
                Command::UpdateClip { patch, .. } => {
                    if clip.text.is_some() && matches!(patch.text, Some(Some(_))) {
                        clip.text = patch.text.take().flatten();
                        patch.name = None; // the first-line label belongs to the projected text
                    }
                    if let Some(opacity) = patch.opacity.take() {
                        clip.opacity = opacity;
                    }
                    *patch != ClipPatch::default()
                }
                _ => true,
            }
        });
        changes
    }

    pub(crate) fn take_manual_edits(&mut self, commands: &mut Vec<Command>, continues: bool) {
        let changes = self.extract_manual_edits(commands);
        if changes.is_empty() {
            return;
        }
        let Some(session) = self.session.as_mut() else { return };
        let result = if changes.len() == 1 {
            session.record_manual(&changes[0], continues).map(|()| true)
        } else {
            session.apply_manual_batch(&changes, std::mem::take(commands))
        };
        match result {
            Ok(true) => {}
            Ok(false) => return,
            Err(message) => {
                self.notify(&message, true);
                return;
            }
        }
        self.last_commit = None;
        self.after_change();
    }

    pub(crate) fn apply_manual_batch(&mut self, mut commands: Vec<Command>) {
        self.flush_commit();
        let changes = self.extract_manual_edits(&mut commands);
        if changes.is_empty() {
            if !commands.is_empty() {
                self.apply(Command::Batch { commands });
            }
            return;
        }
        self.end_burst();
        self.echo.clear();
        self.last_commit = None;
        let Some(session) = self.session.as_mut() else { return };
        match session.apply_manual_batch(&changes, commands) {
            Ok(true) => self.after_change(),
            Ok(false) => {}
            Err(message) => { self.notify(&message, true); }
        }
    }

    pub fn restore_manual(&mut self) {
        self.flush_commit();
        self.echo.clear();
        self.words = None;
        self.last_commit = None;
        let Some(session) = self.session.as_mut() else { return };
        match session.restore() {
            Ok(id) => {
                self.after_change();
                self.notify(&format!("已还原一条手改 · {id}"), false);
            }
            Err(message) => self.notify(&message, true),
        }
    }

    // Undo a manual correction first when it was the last edit. After
    // undoing a later command, the base stack can also be empty while an
    // earlier correction is still visible. Ignore dangling rows in that case.
    fn manual_undo_due(session: &Session) -> bool {
        if session.manual_last() {
            return true;
        }
        if session.can_undo() || session.manual_count() == 0 {
            return false;
        }
        let project = session.project();
        project
            .extra
            .get("overrides")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["at"].as_str().is_some_and(|id| {
                        project
                            .timelines
                            .iter()
                            .any(|timeline| timeline.clip(id).is_some())
                    })
                })
            })
    }

    pub(super) fn undo_state(&self) -> (bool, bool) {
        self.session.as_ref().map_or((false, false), |session| {
            (
                session.can_undo() || Self::manual_undo_due(session),
                session.can_redo_edit(),
            )
        })
    }

    pub fn undo(&mut self) {
        self.flush_commit();
        if self.session.as_mut().is_some_and(Session::undo_manual_batch) {
            self.echo.clear();
            self.words = None;
            self.last_commit = None;
            self.after_change();
        } else if self.session.as_ref().is_some_and(Self::manual_undo_due) {
            self.restore_manual();
        } else {
            self.undo_base();
        }
    }

    pub(super) fn undo_base(&mut self) {
        self.flush_commit();
        self.echo.clear();
        self.words = None;
        self.last_commit = None;
        if let Some(session) = self.session.as_mut()
            && session.can_undo()
        {
            session.undo();
            Asked::log(format_args!("edit: Undo"));
            self.after_change();
        } else {
            log::debug!("edit: Undo was asked for with nothing to undo");
        }
    }

    pub fn redo(&mut self) {
        self.redo_inner(true);
    }

    pub(super) fn redo_base(&mut self) {
        self.redo_inner(false);
    }

    fn redo_inner(&mut self, include_manual: bool) {
        self.flush_commit();
        self.echo.clear();
        self.words = None;
        self.last_commit = None;
        let Some(session) = self.session.as_mut() else { return };
        let applied = if include_manual {
            session.redo_edit()
        } else if session.can_redo() {
            session.redo();
            true
        } else {
            false
        };
        if applied {
            Asked::log(format_args!("edit: Redo"));
            self.after_change();
        } else {
            log::debug!("edit: Redo was asked for with nothing to redo");
        }
    }

    /// Keep repeated moves on the same selection together. A new target
    /// must not steal a pending text edit or another clip's slider value.
    pub(super) fn begin_inspector_draft(&mut self, targets: Vec<String>) {
        if self
            .echo
            .current()
            .is_some_and(|draft| draft.targets == targets)
        {
            return;
        }
        self.flush_commit();
        self.echo.begin(crate::draft_store::TimelineDraft::new(
            self.project(),
            targets,
        ));
    }

    pub(super) fn reset_project_draft(&mut self) {
        self.echo.clear();
        self.last_commit = None;
        self.words = None;
    }

    /// A save or a new render can commit pending input, but cannot decide
    /// where the user will release an unfinished pointer gesture.
    pub(crate) fn prepare_snapshot(&mut self) -> Result<(), String> {
        self.flush_commit();
        if self.echo.is_some() {
            return Err("请先结束当前拖动或编辑，再重试。".into());
        }
        Ok(())
    }

    /// A lane or stage gesture is committed by its own release handler.
    pub fn begin_echo(&mut self) {
        if self.echo.is_none() {
            self.echo.begin(crate::draft_store::TimelineDraft::new(
                self.project(),
                Vec::new(),
            ));
        }
    }

    pub fn echo_clip_mut(&mut self, id: &str) -> Option<&mut Clip> {
        self.echo.current_mut()?.active_mut().clip_mut(id)
    }

    /// Both the window API and chat picks create an unsaved timeline.
    pub(crate) fn hold_cut_until_save(&mut self, source: Box<Project>, was_dirty: bool) {
        let new_id = self.project().active().id.clone();
        if source.timelines.iter().any(|t| t.id == new_id) {
            return;
        }
        // Chat adoption has already run after_change in this UI turn.
        self.autosave.stop();
        match &mut self.pending_cut {
            Some((ids, _, _)) if source.timelines.iter().any(|t| ids.contains(&t.id)) => {
                ids.push(new_id);
            }
            _ => self.pending_cut = Some((vec![new_id], source, was_dirty)),
        }
        self.notify("粗剪尚未保存。按 Ctrl+S 保存，或按 Ctrl+Z 撤销。", false);
    }

    pub(super) fn cut_awaits_save(&self) -> bool {
        self.pending_cut.as_ref().is_some_and(|(ids, _, _)| {
            self.session.as_ref().is_some_and(|session| {
                session.project().timelines.iter().any(|t| ids.contains(&t.id))
            })
        })
    }

    fn schedule_autosave(&mut self) {
        if let Some((_, before, was_dirty)) = &self.pending_cut {
            self.autosave.stop();
            if self.cut_awaits_save() {
                return;
            }
            // The cut was undone. Do not rewrite an unchanged clean project.
            // Retain the IDs so Redo gets exactly the same save protection.
            if !was_dirty && self.session.as_ref().is_some_and(|s| s.project() == before.as_ref()) {
                self.dirty = false;
                return;
            }
            // A new edit after undo discarded the cut's redo branch. Its old
            // snapshot must not suppress saving the undo of that new edit.
            if self.session.as_ref().is_some_and(|s| !s.can_redo()) {
                self.pending_cut = None;
            }
        }
        // A second and a half after the last change, not after the first:
        // a drag that commits ten edits saves once.
        self.autosave.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(1500),
            || {
                crate::host::Shell::with(|shell, app| {
                    shell.studio.borrow_mut().save(false);
                    shell.studio.borrow().publish_status(&app);
                });
            },
        );
    }

    /// Writes the document, on the save lane. `announce` says so on
    /// success; a failure is always said.
    ///
    /// The snapshot is taken here, on the window's thread, with the edit
    /// that asked for it already applied; the lane only writes it. It has
    /// a thread of its own, so a save never waits behind an export or an
    /// analysis, and a save still waiting when the next is asked for is
    /// replaced by it - see `host::spawn_save`.
    pub fn save(&mut self, announce: bool) {
        if !announce && self.cut_awaits_save() {
            return;
        }
        if announce && let Err(error) = self.prepare_snapshot() {
            self.notify(&error, true);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        self.autosave.stop();
        let (path, document) = session.prepare_save(None);
        if announce {
            self.pending_cut = None;
        } else if let Some((_, _, was_dirty)) = &mut self.pending_cut {
            // A deeper undo can be saved before the user redoes the cut.
            // Keep protecting the cut IDs but retire the on-disk baseline.
            *was_dirty = true;
        }
        // Capture the write order with the snapshot, not later when a
        // worker happens to pick it up.
        let ticket = projects::ticket();
        self.dirty = false;
        let name = self.project_name.clone();
        let began = std::time::Instant::now();
        crate::host::spawn_save(
            path.clone(),
            announce,
            move || projects::save_ordered(&path, &document, ticket),
            move |studio, _, _, result, announce| match result {
                Ok(_) if announce => {
                    log::info!(
                        "project: saved {name} in {}",
                        concat_log::span(began.elapsed())
                    );
                    studio.notify(&t("studio.projectSaved"), false);
                }
                Ok(_) => log::debug!(
                    "project: autosaved {name} in {}",
                    concat_log::span(began.elapsed())
                ),
                // The project stays marked as changed, so the next edit's
                // autosave and the next Save both try again.
                Err(error) if announce => {
                    log::error!(
                        "project: saving {name} failed: {error}; it stays marked unsaved and the next edit or Save tries again"
                    );
                    studio.dirty = true;
                    studio.notify(&tf("studio.couldNotSave", &[&error]), true);
                }
                Err(error) => {
                    log::warn!(
                        "project: autosaving {name} failed: {error}; it stays marked unsaved and the next edit or Save tries again"
                    );
                    studio.dirty = true;
                    studio.notify(&tf("studio.couldNotSave", &[&error]), true);
                }
            },
            |studio, app, _| studio.publish_status(app),
        );
    }

    /// Bind a clip to the mask the tracking sheet last wrote. The menu on
    /// the clip calls this after a track; the sheet itself is closed by then,
    /// so the path is read from what it left behind. A clip on the same lane
    /// as the mask, or one with no track yet, is left alone.
    pub(crate) fn bind_clip_to_last_mask(&mut self, clip_id: &str) {
        let Some((mask_clip_id, mask_id)) = crate::panes::tracking::follow_mask(self) else {
            self.notify(&t("tracking.noTrack"), true);
            return;
        };
        if clip_id == mask_clip_id {
            self.notify(&t("tracking.sameClip"), true);
            return;
        }
        if self.clip(clip_id).is_none() || self.clip(&mask_clip_id).is_none() {
            self.notify(&t("tracking.noTrack"), true);
            return;
        }
        let _ = self.apply(Command::BindClipToMask {
            clip_id: clip_id.to_owned(),
            mask_clip_id,
            mask_id,
            shift_x: 0.0,
            shift_y: 0.0,
        });
    }

    /// The audible clip set, handed to playback whenever the edit changes.
    /// Not while a library file has the speakers: the timeline's sound is
    /// handed back when it lets them go.
    pub(crate) fn sync_audio(&mut self) {
        if self.source.is_some() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let specs = audio_specs(&session.flattened_clips());
        self.host
            .playback
            .set_clips_with_assets(std::path::PathBuf::from(session.path()), specs, Some(session.project()));
    }
}

#[cfg(test)]
pub(crate) mod sst_tests {
    use super::*;

    pub(crate) fn seeded() -> (tempfile::TempDir, Studio, String) {
        let root = tempfile::tempdir().unwrap();
        let info = projects::create(
            &root.path().to_string_lossy(),
            "SST",
            640,
            360,
            30,
            1,
            [0, 0, 0, 255],
        )
        .unwrap();
        let input = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../concat-media/fixtures/sound-starts-late.mov"
        );
        let item = media::probe(input).unwrap().to_new_media();
        assert!(item.has_audio);
        let mut x = Session::open_info(&info).unwrap();
        let media_id = x
            .apply(Command::AddMedia { item })
            .unwrap()
            .created_id
            .unwrap();
        let track_id = x.project().active().tracks.last().unwrap().id.clone();
        let id = x
            .apply(Command::AddClip {
                media_id,
                track_id,
                start: 0.0,
                ripple: false,
            })
            .unwrap()
            .created_id
            .unwrap();
        let mut doc = x.document();
        doc["future"] = serde_json::json!({"v": [11, 42]});
        let held = serde_json::json!({"kind":"future-kind","id":"held-media","data":[42]});
        doc["media"].as_array_mut().unwrap().push(held.clone());
        projects::save(&info.path, &doc).unwrap();
        drop(x);
        let dirs = concat_host::AppDirs::under(&root.path().join("app"));
        let mut s = Studio::new(crate::host::Host::start_in(dirs, None).unwrap());
        s.session = Some(Session::open_info(&info).unwrap());
        s.lanes.snap = false;
        let x = s.session.as_ref().unwrap();
        assert!(!x.can_undo());
        assert!(!x.project().unread.is_empty());
        assert!(x.document()["media"].as_array().unwrap().contains(&held));
        assert_eq!(x.document()["future"], doc["future"]);
        s.selection = vec![id.clone()];
        (root, s, id)
    }

    fn caption(start: f64, n: usize) -> Command {
        Command::AddTextClip {
            track_id: None,
            above: true,
            start,
            style: Some(TextStyle {
                content: format!("字幕{n}"),
                ..Default::default()
            }),
            duration: Some(0.5),
            offset_y: Some(0.3),
        }
    }

    fn snapshot(s: &Studio) -> Vec<u8> {
        serde_json::to_vec(&s.session.as_ref().unwrap().document()).unwrap()
    }

    #[test]
    fn starter_rows_stay_editable_and_only_free_rows_offer_removal() {
        let root = tempfile::tempdir().unwrap();
        let dirs = concat_host::AppDirs::under(root.path());
        let mut s = Studio::new(crate::host::Host::start_in(dirs, None).unwrap());
        assert_eq!(s.lane_heights(), vec![LANE_SMALL; 5]);
        for row in 0..5 {
            assert_eq!(s.row_at(row as f32 * LANE_SMALL + 1.0), row);
            assert!(!s.locked(&s.row_track(row).unwrap().id));
            s.ask_remove_track(row);
            assert!(s.confirm.is_none());
        }
        s.track_flags(0, true, false, true);
        assert!(s.locked(&s.row_track(0).unwrap().id));
        s.set_lane_size(0, TrackSize::Large);
        assert_eq!(s.lane_heights()[0], LANE_LARGE);

        s.empty.active_mut().tracks.push(Track {
            id: "free".into(),
            ..Track::default()
        });
        assert_eq!(s.lane_heights()[0], LANE_MEDIUM);
        s.ask_remove_track(0);
        assert_eq!(
            s.confirm,
            Some(Confirm::RemoveTrack {
                track_id: "free".into()
            })
        );
    }

    #[test]
    fn adopted_cut_waits_for_explicit_save_across_undo_and_redo() {
        let (_root, mut s, _) = seeded();
        let before = s.project().clone();
        let file = std::path::Path::new(s.session.as_ref().unwrap().path()).join("concat.json");
        let bytes = std::fs::read(&file).unwrap();
        s.apply(Command::Batch { commands: vec![Command::AddTimeline] });
        assert!(s.autosave.running());
        s.hold_cut_until_save(Box::new(before.clone()), false);
        assert!(s.dirty && s.cut_awaits_save() && !s.autosave.running());
        s.save(false);
        assert!(s.dirty);
        s.undo();
        assert_eq!(s.project(), &before);
        assert!(!s.dirty && !s.autosave.running());
        s.redo();
        assert!(s.dirty && s.cut_awaits_save() && !s.autosave.running());
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        s.undo();
        s.apply(caption(0., 1)).unwrap();
        assert!(s.pending_cut.is_none() && s.autosave.running());
    }

    #[test]
    fn a_new_edit_after_undoing_a_cut_does_not_suppress_its_own_undo_save() {
        let (_root, mut s, _) = seeded();
        let source = s.session.as_ref().unwrap().project().clone();
        s.pending_cut = Some((vec!["undone-cut".to_owned()], Box::new(source.clone()), false));
        s.after_change();
        assert!(!s.dirty);
        assert!(s.pending_cut.is_some());
        s.apply(caption(0., 1)).unwrap();
        assert!(s.pending_cut.is_none());
        s.undo();
        assert_eq!(s.session.as_ref().unwrap().project(), &source);
        assert!(s.dirty);
        assert!(s.autosave.running());
    }

    #[test]
    fn new_gesture_keeps_pending_inspector_change() {
        let (_root, mut s, id) = seeded();
        s.clip_set(ClipField::Volume, 0.75);
        s.clip_commit();
        assert_eq!(s.clip(&id).unwrap().volume, 0.75);
        s.apply_within("new", caption(0.0, 1)).unwrap();
        s.flush_commit();
        assert_eq!(s.clip(&id).unwrap().volume, 0.75);
        assert!(s.echo.is_none());
        s.undo();
        assert_eq!(s.clip(&id).unwrap().volume, 0.75);
        s.undo();
        assert_eq!(s.clip(&id).unwrap().volume, 1.);
    }

    #[test]
    fn ai_revert_preserves_unread_entries_across_undo_and_redo() {
        let (_root, mut s, _) = seeded();
        let before = snapshot(&s);
        // AI history can reconstruct the editable data only.
        let data = serde_json::to_value(s.session.as_ref().unwrap().base_project()).unwrap();
        let restored: concat_project::Project = serde_json::from_value(data).unwrap();
        assert!(restored.unread.is_empty());
        s.apply(caption(0., 1)).unwrap();
        let after = snapshot(&s);
        s.apply(Command::RevertAiEdit {
            restored: Box::new(restored),
        });
        assert!(!s.session.as_ref().unwrap().base_project().unread.is_empty());
        assert_eq!(snapshot(&s), before);
        s.undo();
        assert_eq!(snapshot(&s), after);
        s.redo();
        assert_eq!(snapshot(&s), before);
    }

    #[test]
    fn undo_can_reach_a_manual_edit_after_undoing_a_base_command() {
        let (_root, mut s, id) = seeded();
        let before = snapshot(&s);
        s.clip_set(ClipField::Opacity, 0.5);
        s.clip_commit();
        s.flush_commit();
        let x = s.session.as_ref().unwrap();
        assert_eq!(x.manual_count(), 1);
        assert_eq!(x.base_project().active().clip(&id).unwrap().opacity, 1.);
        assert_eq!(x.project().active().clip(&id).unwrap().opacity, 0.5);
        s.apply(caption(0.0, 1)).unwrap();
        s.undo();
        assert_eq!(s.clip(&id).unwrap().opacity, 0.5);
        s.undo();
        assert_eq!(s.clip(&id).unwrap().opacity, 1.);
        assert_eq!(snapshot(&s), before);
    }

    #[test]
    fn changing_inspector_targets_keeps_each_clips_edit() {
        let (_root, mut s, id) = seeded();
        let title = s.apply(caption(0., 1)).unwrap();
        s.selection = vec![title.clone()];
        s.clip_set_words("changed", 7);
        s.selection = vec![id.clone()];
        s.clip_set(ClipField::Volume, 0.75);
        s.clip_commit();
        s.flush_commit();
        assert_eq!(
            s.clip(&title).unwrap().text.as_ref().unwrap().content,
            "changed"
        );
        assert_eq!(s.clip(&id).unwrap().volume, 0.75);
        assert_eq!(s.session.as_ref().unwrap().manual_count(), 1);
        assert!(s.echo.is_none());
    }

    #[test]
    fn trial_project_uses_live_manual_rows_even_after_restore() {
        let (_root, mut s, id) = seeded();
        let plain = s.project().clone();
        s.clip_set(ClipField::Opacity, 0.5);
        s.clip_commit();
        s.flush_commit();
        let preview = s.visible_scratch(plain.clone());
        assert_eq!(&preview, s.project());
        let mut stale = plain.clone();
        stale.extra = preview.extra.clone();
        assert_eq!(preview.active().clip(&id).unwrap().opacity, 0.5);
        s.restore_manual();
        assert_eq!(s.visible_scratch(stale), plain);
    }

    fn checkpoint(s: &Studio, shots: &mut Vec<Vec<u8>>) {
        let x = s.session.as_ref().unwrap();
        assert_eq!(s.project(), x.project());
        assert!(s.echo.is_none());
        assert_eq!(x.manual_count(), 0);
        let next = snapshot(s);
        assert_ne!(&next, shots.last().unwrap());
        shots.push(next);
    }

    #[test]
    fn ignored_lane_press_cannot_release_an_inspector_draft() {
        let (_root, mut s, id) = seeded();
        let title = s.apply(caption(0., 1)).unwrap();
        s.selection = vec![title.clone()];
        s.clip_set_words("changed", 7);
        s.clip_commit();
        s.split_clip_at(&id, 0.);
        s.clip_released();
        s.flush_commit();
        assert_eq!(
            s.clip(&title).unwrap().text.as_ref().unwrap().content,
            "changed"
        );
        assert_eq!(s.session.as_ref().unwrap().manual_count(), 1);
        assert!(s.echo.is_none());
    }

    #[test]
    fn late_inspector_blur_does_not_discard_a_lane_drag() {
        let (_root, mut s, id) = seeded();
        let initial = snapshot(&s);
        s.clip_pressed(&id, false, -1);
        s.clip_dragged(0.75, 0.);
        s.clip_commit();
        s.flush_commit();
        assert_eq!(snapshot(&s), initial);
        assert_eq!(s.clip(&id).unwrap().start, 0.75);
        s.clip_released();
        assert!(s.echo.is_none());
        assert_eq!(s.clip(&id).unwrap().start, 0.75);
        s.undo();
        assert_eq!(snapshot(&s), initial);
    }

    #[test]
    fn input_borrows_the_saved_project_and_only_changes_the_draft_timeline() {
        let (_root, mut s, id) = seeded();
        let title = s.apply(caption(0., 1)).unwrap();
        s.selection = vec![title.clone()];
        let initial = snapshot(&s);
        s.clip_set_words("draft", 5);
        let saved = s.session.as_ref().unwrap().project();
        assert!(std::ptr::eq(s.project(), saved));
        assert!(std::ptr::eq(
            s.clip(&id).unwrap(),
            saved.active().clip(&id).unwrap()
        ));
        assert_eq!(
            s.clip(&title).unwrap().text.as_ref().unwrap().content,
            "draft"
        );
        assert_eq!(
            saved
                .active()
                .clip(&title)
                .unwrap()
                .text
                .as_ref()
                .unwrap()
                .content,
            "字幕1"
        );
        assert_eq!(snapshot(&s), initial);
        s.reset_project_draft();
        s.flush_commit();
        assert!(s.echo.is_none());
        assert_eq!(
            s.clip(&title).unwrap().text.as_ref().unwrap().content,
            "字幕1"
        );
        assert_eq!(snapshot(&s), initial);
    }

    #[test]
    fn stage_drag_uses_one_preview_and_preserves_the_previous_manual_row() {
        let (_root, mut s, id) = seeded();
        let initial = snapshot(&s);
        s.clip_set(ClipField::Opacity, 0.5);
        s.clip_commit();
        s.flush_commit();
        let prior = snapshot(&s);
        s.stage_pressed(0.5, 0.5, false);
        s.stage_dragged(0.625, 0.5, false);
        s.clip_commit();
        s.flush_commit();
        assert_eq!(snapshot(&s), prior);
        assert_eq!(s.clip(&id).unwrap().offset_x, 0.125);
        let preview = s.preview_clips().unwrap().0;
        assert_eq!(preview[0].offset_x, 0.125);
        s.stage_released();
        assert!(s.echo.is_none());
        let session = s.session.as_ref().unwrap();
        assert_eq!(
            session.base_project().active().clip(&id).unwrap().offset_x,
            0.
        );
        assert_eq!(
            session.project().active().clip(&id).unwrap().offset_x,
            0.125
        );
        assert_eq!(
            session.document()["overrides"],
            serde_json::json!([
                {"at":id,"style":{"clipOpacity":0.5}},{"at":id,"t":[0.125,0.0]}
            ])
        );
        assert_eq!(s.preview_clips().unwrap().0[0].offset_x, 0.125);
        s.undo();
        assert_eq!(snapshot(&s), prior);
        s.undo();
        assert_eq!(snapshot(&s), initial);
    }

    #[test]
    fn inspector_batch_lands_once_for_original_targets() {
        let (_root, mut s, _) = seeded();
        let first = s.apply(caption(0., 1)).unwrap();
        let second = s.apply(caption(1., 2)).unwrap();
        s.selection = vec![first.clone(), second.clone()];
        let initial = snapshot(&s);
        s.clip_set(ClipField::Opacity, 0.75);
        s.clip_commit();
        s.clip_set(ClipField::Opacity, 0.5);
        s.clip_commit();
        assert_eq!(snapshot(&s), initial);
        s.selection.clear();
        s.flush_commit();
        s.flush_commit();
        assert!(s.echo.is_none());
        assert_eq!(s.clip(&first).unwrap().opacity, 0.5);
        assert_eq!(s.clip(&second).unwrap().opacity, 0.5);
        assert_eq!(s.session.as_ref().unwrap().manual_count(), 2);
        s.undo();
        assert_eq!(snapshot(&s), initial);
        s.redo();
        assert_eq!(s.clip(&first).unwrap().opacity, 0.5);
        assert_eq!(s.clip(&second).unwrap().opacity, 0.5);
        s.restore_manual();
        s.restore_manual();
        assert_eq!(snapshot(&s), initial);
    }

    #[test]
    fn five_edits_undo_and_redo_byte_for_byte() {
        editing_rounds(1);
    }

    #[test]
    fn twenty_edits_undo_and_redo_byte_for_byte() {
        editing_rounds(4);
    }

    fn editing_rounds(rounds: usize) {
        let (_root, mut s, id) = seeded();
        let mut shots = vec![snapshot(&s)];
        for n in 1..=rounds {
            let start = s.clip(&id).unwrap().start;
            s.apply(caption(start, n)).unwrap();
            checkpoint(&s, &mut shots);
            s.clip_pressed(&id, false, -1);
            s.clip_dragged(1.0, 0.);
            assert_eq!(&snapshot(&s), shots.last().unwrap());
            assert_eq!(s.clip(&id).unwrap().start, start + 1.);
            s.clip_released();
            checkpoint(&s, &mut shots);
            let k = n as f32;
            s.adjust_set("exposure", k * 0.125);
            s.clip_commit();
            assert_eq!(&snapshot(&s), shots.last().unwrap());
            s.flush_commit();
            checkpoint(&s, &mut shots);
            for (field, value) in [
                (ClipField::Volume, 1. - k * 0.125),
                (ClipField::Speed, 1. + k * 0.25),
            ] {
                s.clip_set(field, value);
                s.clip_commit();
                assert_eq!(&snapshot(&s), shots.last().unwrap());
                s.flush_commit();
                checkpoint(&s, &mut shots);
            }
        }
        assert_eq!(shots.len(), rounds * 5 + 1);
        for i in (0..rounds * 5).rev() {
            s.undo();
            assert_eq!(snapshot(&s), shots[i], "undo {i}");
        }
        let x = s.session.as_ref().unwrap();
        assert!(!x.can_undo());
        assert_eq!(
            serde_json::to_vec(&concat_project::to_document(
                &x.settings(),
                x.base_project()
            ))
            .unwrap(),
            shots[0]
        );
        for (i, want) in shots.iter().enumerate().skip(1) {
            s.redo();
            assert_eq!(&snapshot(&s), want, "redo {i}");
        }
        assert!(!s.session.as_ref().unwrap().can_redo());
    }
}
