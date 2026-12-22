// SPDX-License-Identifier: AGPL-3.0-or-later

mod feedback;
mod review;

use concat_autoedit::highlights::{HighlightEvidence, genre_drafts};
use concat_autoedit::prompts::Genre;
use concat_project::editorial::{
    CaptionMoment, ReviewFinding, ReviewFixKind, ReviewKind, caption_moments, chapter_span,
    review_findings, review_fix, search,
};
use concat_project::model::{Bookmark, BookmarkColor};

use super::*;
use crate::ui::{
    Editorial, EditorialData, EditorialReviewAction, EditorialReviewRow, EditorialRow,
    EditorialSuggestion, EditorialSuggestionAction, EditorialTab,
};

const GENRES: [(Option<Genre>, &str, &str); 6] = [
    (None, "按字幕分段", "Caption groups"),
    (Some(Genre::InterviewQa), "访谈问答", "Interview"),
    (Some(Genre::PanelDebate), "圆桌辩论", "Panel discussion"),
    (Some(Genre::MonologueInsight), "观点口播", "Monologue"),
    (Some(Genre::IrlStream), "现场互动", "Live stream"),
    (Some(Genre::DocumentaryNarrative), "纪录叙事", "Documentary"),
];

const COLORS: [(BookmarkColor, u32); 6] = [
    (BookmarkColor::Default, 0),
    (BookmarkColor::Red, 0xffff6b70),
    (BookmarkColor::Orange, 0xffffaa58),
    (BookmarkColor::Green, 0xff79d28e),
    (BookmarkColor::Blue, 0xff6bb6f2),
    (BookmarkColor::Purple, 0xffbd96ee),
];

#[derive(Default)]
pub(super) struct EditorialPane {
    pub(super) open: bool,
    pub(super) multicam_sync_busy: bool,
    pub(super) query: String,
    tab: EditorialTab,
    pub(super) rules: super::editorial_rules::EditorialRules,
    caption_track: Option<String>,
    genre: usize,
    pending_review: Option<PendingReview>,
    skipped: ReviewSkips,
    sheet: review::Sheet,
    feedback: feedback::Feedback,
}

fn row_span(timeline: &Timeline, id: &str, marker: bool) -> Option<concat_project::shorts::Span> {
    if marker {
        return chapter_span(timeline, id);
    }
    let clip = timeline.clip(id).filter(|c| c.kind == model::ClipKind::Text)?;
    Some(concat_project::shorts::Span {
        start: clip.start,
        end: clip.start + clip.duration,
    })
}

#[derive(Default)]
struct ReviewSkips {
    revision: u64,
    timeline: String,
    ids: std::collections::HashSet<String>,
}

impl ReviewSkips {
    fn current(&self, revision: u64, timeline: &str) -> bool {
        self.revision == revision && self.timeline == timeline
    }

    fn skip(&mut self, revision: u64, timeline: String, id: &str) {
        if !self.current(revision, &timeline) {
            self.ids.clear();
            self.revision = revision;
            self.timeline = timeline;
        }
        self.ids.insert(id.to_owned());
    }
}

struct PendingReview {
    id: String,
    timeline: String,
    track: String,
    revision: u64,
    command: Command,
}

impl Studio {
    pub(crate) fn editorial_open(&mut self) {
        self.editorial.open = self.session.is_some();
    }

    pub(crate) fn editorial_close(&mut self) {
        self.editorial.open = false;
    }

    pub(crate) fn editorial_search(&mut self, query: String) {
        self.editorial.query = query;
    }

    pub(crate) fn editorial_save(&mut self, id: &str, label: String, color: i32, chapter: bool) {
        if !self.editorial.open || label.trim().is_empty() {
            return;
        }
        let color = COLORS
            .get(color.max(0) as usize)
            .map(|(color, _)| *color)
            .unwrap_or_default();
        let command = if id.is_empty() {
            Command::CreateBookmark {
                at: self.playhead.into(),
                label,
                color,
                chapter,
            }
        } else {
            Command::SetBookmarkDetails {
                bookmark_id: id.to_owned(),
                label,
                color,
                chapter,
            }
        };
        self.apply(command);
    }

    pub(crate) fn editorial_remove(&mut self, id: &str) {
        if self.editorial.open && !id.is_empty() {
            self.apply(Command::RemoveBookmark {
                bookmark_id: id.to_owned(),
            });
        }
    }

    pub(crate) fn editorial_jump(&mut self, id: &str, marker: bool) {
        let timeline = self.timeline();
        let at = if marker {
            timeline
                .bookmarks
                .iter()
                .find(|mark| mark.id == id)
                .map(|mark| mark.at)
        } else {
            timeline.clip(id).map(|clip| clip.start)
        };
        if let Some(at) = at {
            self.editorial_close();
            self.pause();
            self.seek(at as f32);
        }
    }

    pub(crate) fn editorial_export(&mut self, id: &str) {
        if chapter_span(self.timeline(), id).is_some() {
            self.editorial_close();
            self.handle(crate::panes::Msg::Export(
                crate::panes::export::ExportMsg::OpenChapter(id.to_owned()),
            ));
        }
    }

    pub(crate) fn editorial_row_short(&mut self, id: &str, marker: bool, preview: bool) {
        if !self.editorial.open || self.editorial.tab != EditorialTab::Markers {
            return;
        }
        self.flush_commit();
        if let Some(span) = row_span(self.timeline(), id, marker) {
            self.editorial_short(span, preview);
        }
    }

    fn editorial_short(&mut self, span: concat_project::shorts::Span, preview: bool) {
        if !preview {
            self.save_short_window(false, Some(span));
            return;
        }
        let Some(session) = &self.session else { return };
        let selection = concat_project::shorts::Selection::Range(span);
        let short = match crate::short_project::extract(session.base_project(), session.project(), selection) {
            Ok(short) => short,
            Err(error) => {
                self.notify(&error.to_string(), true);
                return;
            }
        };
        let title = i18n::tf("editorial.highlightRange", &[
            &frames_timecode(span.start as f32, self.frame_rate()),
            &frames_timecode(span.end as f32, self.frame_rate()),
        ]);
        let visible = concat_project::overrides::visible(&short.project);
        if self.preview_scratch(&visible, title) {
            self.editorial_close();
        } else {
            self.notify(&t("ai.previewUnavailable"), true);
        }
    }

    pub(crate) fn editorial_tab(&mut self, tab: EditorialTab) {
        self.editorial.tab = tab;
    }

    pub(crate) fn editorial_pick_track(&mut self, index: i32) {
        if let Some((_, id)) = self.text_tracks().get(index.max(0) as usize) {
            self.editorial.caption_track = Some((*id).to_owned());
        }
    }

    pub(crate) fn editorial_pick_genre(&mut self, index: i32) {
        if (0..GENRES.len() as i32).contains(&index) {
            self.editorial.genre = index as usize;
        }
    }

    fn suggestion_drafts(
        &self,
        track: &str,
    ) -> Vec<(CaptionMoment<'_>, Option<HighlightEvidence<'_>>)> {
        match GENRES[self.editorial.genre].0 {
            Some(genre) => genre_drafts(self.project(), track, genre)
                .into_iter()
                .map(|(draft, evidence)| (draft, Some(evidence)))
                .collect(),
            None => caption_moments(self.timeline(), track)
                .into_iter()
                .map(|draft| (draft, None))
                .collect(),
        }
    }

    fn text_tracks(&self) -> Vec<(usize, &str)> {
        let timeline = self.timeline();
        let mut text_tracks = std::collections::HashSet::new();
        for clip in &timeline.clips {
            if clip.kind == model::ClipKind::Text && clip.text.is_some() {
                text_tracks.insert(clip.track_id.as_str());
            }
        }
        timeline
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| text_tracks.contains(track.id.as_str()))
            .map(|(index, track)| (index, track.id.as_str()))
            .collect()
    }

    fn suggestion_track_index(&self, tracks: &[(usize, &str)]) -> usize {
        self.editorial
            .caption_track
            .as_deref()
            .and_then(|chosen| tracks.iter().position(|(_, track)| *track == chosen))
            .or_else(|| {
                tracks.iter().position(|(index, _)| {
                    let track = &self.timeline().tracks[*index];
                    self.editorial.genre != 0
                        && track.visible
                        && track.role == Some(model::TrackRole::Caption)
                })
            })
            .unwrap_or_default()
    }

    fn suggestions_allow_chapter(&self, at: f64) -> bool {
        !self
            .timeline()
            .bookmarks
            .iter()
            .any(|mark| mark.chapter && (mark.at - at).abs() < 2.0)
    }

    fn suggestions_allow_title(&self, source_id: &str, at: f64, title: &str) -> bool {
        !self.timeline().clips.iter().any(|clip| {
            clip.id != source_id
                && clip.start == at
                && clip.text.as_ref().is_some_and(|text| text.content == title)
        })
    }

    pub(crate) fn editorial_suggestion_action(
        &mut self,
        id: &str,
        action: EditorialSuggestionAction,
    ) {
        if !self.editorial.open || self.editorial.tab != EditorialTab::Suggestions {
            return;
        }
        self.flush_commit();
        let tracks = self.text_tracks();
        let Some((_, track)) = tracks.get(self.suggestion_track_index(&tracks)) else {
            return;
        };
        let Some((draft, evidence)) = self
            .suggestion_drafts(track)
            .into_iter()
            .find(|(draft, _)| draft.source_id == id)
        else {
            return;
        };
        let start = draft.section.start;
        match action {
            EditorialSuggestionAction::Preview => {
                let at = evidence.map_or(start, |proof| proof.cut.payoff_span.0);
                self.editorial_close();
                self.pause();
                self.seek(at as f32);
            }
            EditorialSuggestionAction::Chapter if self.suggestions_allow_chapter(start) => {
                self.apply(Command::CreateBookmark {
                    at: start,
                    label: draft.title,
                    color: BookmarkColor::Default,
                    chapter: true,
                });
            }
            EditorialSuggestionAction::Title
                if self.suggestions_allow_title(id, start, &draft.title) =>
            {
                let mut style = new_title_style(&self.prefs);
                style.content = draft.title;
                self.apply(Command::AddTextClip {
                    track_id: None,
                    start,
                    style: Some(style),
                    duration: Some((draft.section.end - start).min(3.0)),
                    offset_y: None,
                    above: true,
                });
            }
            EditorialSuggestionAction::PreviewShort | EditorialSuggestionAction::Short => {
                self.editorial_short(draft.highlight, action == EditorialSuggestionAction::PreviewShort);
            }
            _ => {}
        }
    }

    fn review_is_current(&self, pending: &PendingReview, id: &str) -> bool {
        pending.id == id
            && pending.timeline == self.timeline().id
            && pending.revision == self.edit_revision()
            && !self.locked(&pending.track)
    }

    pub(crate) fn editorial_review_action(&mut self, id: &str, action: EditorialReviewAction) {
        if !self.editorial.open || self.editorial.tab != EditorialTab::Review {
            return;
        }
        if review::handle(self, id, action) || feedback::handle(self, id, action) {
            return;
        }
        if action == EditorialReviewAction::ShowAll {
            self.editorial.skipped.ids.clear();
            return;
        }
        if action == EditorialReviewAction::Adopt {
            self.flush_commit();
            if self
                .editorial
                .pending_review
                .as_ref()
                .is_some_and(|pending| self.review_is_current(pending, id))
                && let Some(pending) = self.editorial.pending_review.take()
            {
                self.close_source();
                let before = self.edit_revision();
                self.apply(pending.command);
                if self.edit_revision() != before {
                    self.notify(&t("editorial.reviewAdopted"), false);
                }
            }
            return;
        }

        let timeline = self.timeline();
        let Some(finding) = review_findings(timeline)
            .into_iter()
            .find(|finding| review_id(finding) == id)
        else {
            return;
        };
        if action == EditorialReviewAction::Skip {
            let timeline = timeline.id.clone();
            let revision = self.edit_revision();
            self.editorial.skipped.skip(revision, timeline, id);
            if self.editorial.pending_review.as_ref().is_some_and(|pending| pending.id == id) {
                self.editorial.pending_review = None;
                self.close_source();
            }
            return;
        }
        if action == EditorialReviewAction::Jump {
            let clip_id = finding.clip_id.to_owned();
            self.editorial_jump(&clip_id, false);
            return;
        }

        let span = concat_project::shorts::Span {
            start: (finding.span.start - 2.0).max(0.0),
            end: (finding.span.end + 2.0).min(timeline.duration()),
        };
        let timeline_id = timeline.id.clone();
        let (project, pending) = if action == EditorialReviewAction::PreviewFix {
            let Some(clip) = timeline
                .clip(finding.clip_id)
                .filter(|clip| !self.locked(&clip.track_id))
            else {
                return;
            };
            let Some(fix) = review_fix(self.project(), &finding) else {
                return;
            };
            let project = match fix.preview(self.project()) {
                Ok(project) => project,
                Err(error) => {
                    self.notify(&error.to_string(), true);
                    return;
                }
            };
            let pending = PendingReview {
                id: id.to_owned(),
                timeline: timeline_id.clone(),
                track: clip.track_id.clone(),
                revision: self.edit_revision(),
                command: fix.command,
            };
            (project, Some(pending))
        } else {
            (self.project().clone(), None)
        };
        let title = if pending.is_some() {
            t("editorial.reviewFix")
        } else {
            t("editorial.reviewPreviewTitle")
        };
        let cropped = concat_project::shorts::extract(
            &project,
            &timeline_id,
            concat_project::shorts::Selection::Range(span),
        );
        let shown = match cropped {
            Ok(preview) => self.preview_scratch(&preview.project, title),
            Err(_) => {
                let shown = self.preview_scratch(&project, title);
                if shown {
                    self.source_seek(span.start);
                }
                shown
            }
        };
        if shown {
            self.editorial.pending_review = pending;
            if self.editorial.pending_review.is_some() {
                self.notify(&t("editorial.reviewReady"), false);
            }
            self.editorial_close();
        } else {
            self.notify(&t("ai.previewUnavailable"), true);
        }
    }

    pub(super) fn publish_editorial(&self, app: &App) {
        let panel = app.global::<Editorial>();
        if !self.editorial.open || self.session.is_none() {
            if panel.get_data().open {
                panel.set_data(EditorialData::default());
            }
            return;
        }

        let timeline = self.timeline();
        let frame_rate = self.frame_rate();
        let duration = timeline.duration();
        let row = |id: &str, at: f64, context: &str, mark: Option<&Bookmark>| {
            let color_index = mark
                .and_then(|mark| COLORS.iter().position(|(color, _)| *color == mark.color))
                .unwrap_or_default();
            let chapter = mark.is_some_and(|mark| mark.chapter);
            EditorialRow {
                id: id.into(),
                context: context.into(),
                time: frames_timecode(at as f32, frame_rate).into(),
                marker: mark.is_some(),
                chapter,
                exportable: chapter && at >= 0.0 && at < duration,
                color_index: color_index as i32,
                accent: slint::Color::from_argb_encoded(COLORS[color_index].1),
            }
        };
        let query = &self.editorial.query;
        let rows: Vec<_> = if self.editorial.tab != EditorialTab::Markers {
            Vec::new()
        } else if query.trim().is_empty() {
            timeline
                .bookmarks
                .iter()
                .map(|mark| row(&mark.id, mark.at, &mark.label, Some(mark)))
                .collect()
        } else {
            search(timeline, query)
                .into_iter()
                .map(|hit| {
                    let mark = hit
                        .marker
                        .then(|| timeline.bookmarks.iter().find(|mark| mark.id == hit.id))
                        .flatten();
                    row(hit.id, hit.at, hit.context, mark)
                })
                .collect()
        };
        let tracks = if self.editorial.tab == EditorialTab::Suggestions {
            self.text_tracks()
        } else {
            Vec::new()
        };
        let active_track = self.suggestion_track_index(&tracks);
        let frame = |time: f64| frames_timecode(time as f32, frame_rate);
        let track_names: Vec<slint::SharedString> = tracks
            .iter()
            .map(|(index, _)| i18n::tf("studio.track", &[&(index + 1)]).into())
            .collect();
        let chinese = i18n::current() == "zh-Hans";
        let genres: Vec<slint::SharedString> = GENRES
            .iter()
            .map(|&(_, zh, en)| if chinese { zh } else { en }.into())
            .collect();
        let suggestions: Vec<_> = tracks
            .get(active_track)
            .map(|(_, id)| self.suggestion_drafts(id))
            .unwrap_or_default()
            .into_iter()
            .map(|(draft, evidence)| {
                let start = frame(draft.highlight.start);
                let short_end = frame(draft.highlight.end);
                let mut quote = draft.source;
                let mut span = (draft.source_span.start, draft.source_span.end);
                let mut reason = String::new();
                let mut sources: Vec<slint::SharedString> = Vec::new();
                if let Some(proof) = &evidence {
                    quote = &proof.cut.payoff_quote;
                    span = proof.cut.payoff_span;
                    reason = format!("{}/100  ·  {}", proof.cut.score, proof.cut.reason);
                    for source in &proof.sources {
                        sources.push(format!(
                            "{}  ·  {}–{}  ·  {}",
                            source.filename,
                            frame(source.span.start),
                            frame(source.span.end),
                            source.clip_id
                        ).into());
                    }
                }
                EditorialSuggestion {
                    id: draft.source_id.into(),
                    source: quote.into(),
                    reason: reason.into(),
                    sources: slint::ModelRc::new(slint::VecModel::from(sources)),
                    title: draft.title.as_str().into(),
                    source_range: i18n::tf("editorial.captionRange", &[&frame(span.0), &frame(span.1)])
                        .into(),
                    highlight_range: i18n::tf("editorial.highlightRange", &[&start, &short_end])
                        .into(),
                    add_chapter: self.suggestions_allow_chapter(draft.section.start),
                    add_title: self.suggestions_allow_title(
                        draft.source_id,
                        draft.section.start,
                        &draft.title,
                    ),
                }
            })
            .collect();

        let skips = &self.editorial.skipped;
        let mut skipped_count = 0;
        let review_rows: Vec<_> = if self.editorial.tab == EditorialTab::Review {
            review_findings(timeline)
                .into_iter()
                .filter_map(|finding| {
                    let id = review_id(&finding);
                    if skips.current(self.edit_revision(), &timeline.id) && skips.ids.contains(&id) {
                        skipped_count += 1;
                        return None;
                    }
                    let (label, hint) = review_labels(finding.kind);
                    let correction = timeline
                        .clip(finding.clip_id)
                        .filter(|clip| !self.locked(&clip.track_id))
                        .and_then(|_| review_fix(self.project(), &finding));
                    let can_adopt = self
                        .editorial
                        .pending_review
                        .as_ref()
                        .is_some_and(|pending| self.review_is_current(pending, &id));
                    Some(EditorialReviewRow {
                        id: id.into(),
                        label: t(label).into(),
                        context: finding.context.into(),
                        suggestion: t(correction
                            .as_ref()
                            .map_or(hint, |fix| review_fix_label(fix.kind)))
                        .into(),
                        can_preview_fix: correction.is_some(),
                        can_adopt,
                        range: format!("{}–{}", frame(finding.span.start), frame(finding.span.end))
                            .into(),
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        let mut data = EditorialData {
            open: true,
            query: query.as_str().into(),
            new_marker_label: i18n::tf(
                "editorial.atPlayhead",
                &[&frames_timecode(self.playhead, frame_rate)],
            )
            .into(),
            rows: slint::ModelRc::new(slint::VecModel::from(rows)),
            tab: self.editorial.tab,
            multicam: if self.editorial.tab == EditorialTab::Multicam {
                self.editorial_multicam_data()
            } else {
                Default::default()
            },
            skipped_count,
            review_rows: slint::ModelRc::new(slint::VecModel::from(review_rows)),
            rules: if self.editorial.tab == EditorialTab::Rules {
                self.editorial_rule_data()
            } else {
                Default::default()
            },
            caption_tracks: slint::ModelRc::new(slint::VecModel::from(track_names)),
            active_track: active_track as i32,
            genres: slint::ModelRc::new(slint::VecModel::from(genres)),
            active_genre: self.editorial.genre as i32,
            empty_genre_hint: if chinese {
                "没有可核对的候选。请选择可见的对白字幕轨道，检查原片、声音和完整句子，或切换体裁。"
            } else {
                "No matching excerpts. Check visible captions, footage, audio and complete sentences or choose another genre."
            }
            .into(),
            suggestions: slint::ModelRc::new(slint::VecModel::from(suggestions)),
            ..EditorialData::default()
        };
        if self.editorial.tab == EditorialTab::Review {
            self.editorial.sheet.publish(self, &mut data);
            self.editorial.feedback.publish(self, &mut data);
        }
        panel.set_data(data);
    }
}

fn review_id(finding: &ReviewFinding<'_>) -> String {
    format!("{:?}:{}", finding.kind, finding.clip_id)
}

fn review_labels(kind: ReviewKind) -> (&'static str, &'static str) {
    match kind {
        ReviewKind::RepeatedCaption => ("editorial.reviewRepeat", "editorial.reviewRepeatTip"),
        ReviewKind::DenseCaption => ("editorial.reviewDense", "editorial.reviewDenseTip"),
        ReviewKind::ShortShot => ("editorial.reviewShort", "editorial.reviewShortTip"),
    }
}

fn review_fix_label(kind: ReviewFixKind) -> &'static str {
    match kind {
        ReviewFixKind::RemoveRepeat => "editorial.reviewRemoveRepeat",
        ReviewFixKind::ExtendCaption => "editorial.reviewExtendCaption",
        ReviewFixKind::ExtendPreviousShot => "editorial.reviewExtendPrevious",
        ReviewFixKind::ExtendFollowingShot => "editorial.reviewExtendFollowing",
    }
}

#[cfg(test)]
mod tests {
    use super::{Bookmark, ReviewSkips, Timeline, row_span};
    use concat_project::model::{Clip, ClipKind};
    use concat_project::shorts::Span;
    use std::sync::Arc;

    #[test]
    fn skipped_findings_are_local_to_the_current_edit() {
        let mut skipped = ReviewSkips::default();
        skipped.skip(7, "TL1".into(), "ShortShot:c2");
        skipped.skip(7, "TL1".into(), "ShortShot:c2");
        assert_eq!(skipped.ids.len(), 1);
        assert!(skipped.current(7, "TL1"));
        assert!(!skipped.current(7, "TL2"));
        assert!(!skipped.current(8, "TL1"));
        skipped.skip(8, "TL1".into(), "DenseCaption:c2");
        assert!(!skipped.ids.contains("ShortShot:c2"));
    }

    #[test]
    fn marker_and_caption_ranges_end_at_different_boundaries() {
        let mut timeline = Timeline::default();
        timeline.clips.push(Arc::new(Clip {
            id: "caption".into(), kind: ClipKind::Text,
            start: 3., duration: 4., ..Default::default()
        }));
        for (id, at) in [("one", 2.), ("two", 5.)] {
            timeline.bookmarks.push(Bookmark {
                id: id.into(), at, chapter: true, ..Default::default()
            });
        }
        assert_eq!(row_span(&timeline, "one", true), Some(Span { start: 2., end: 5. }));
        assert_eq!(row_span(&timeline, "caption", false), Some(Span { start: 3., end: 7. }));
        assert_eq!(row_span(&timeline, "missing", true), None);
    }
}
