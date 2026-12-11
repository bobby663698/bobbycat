// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::editorial::{
    ReviewFinding, ReviewFixKind, ReviewKind, caption_moments, chapter_span, review_findings,
    review_fix, search,
};
use concat_project::model::{Bookmark, BookmarkColor};

use super::*;
use crate::ui::{
    Editorial, EditorialData, EditorialReviewAction, EditorialReviewRow, EditorialRow,
    EditorialSuggestion, EditorialSuggestionAction, EditorialTab,
};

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
    pub(super) query: String,
    tab: EditorialTab,
    pub(super) rules: super::editorial_rules::EditorialRules,
    caption_track: Option<String>,
    pending_review: Option<PendingReview>,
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

    pub(crate) fn editorial_tab(&mut self, tab: EditorialTab) {
        self.editorial.tab = tab;
    }

    pub(crate) fn editorial_pick_track(&mut self, index: i32) {
        if let Some((_, id)) = self.text_tracks().get(index.max(0) as usize) {
            self.editorial.caption_track = Some((*id).to_owned());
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
        let tracks = self.text_tracks();
        let Some((_, track)) = tracks.get(self.suggestion_track_index(&tracks)) else {
            return;
        };
        let Some(draft) = caption_moments(self.timeline(), track)
            .into_iter()
            .find(|draft| draft.source_id == id)
        else {
            return;
        };
        let start = draft.section.start;
        match action {
            EditorialSuggestionAction::Preview => {
                self.editorial_jump(id, false);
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
            EditorialSuggestionAction::Short => {
                let highlight = draft.highlight;
                self.save_short_window(false, Some(highlight));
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
            if let Some(pending) = pending {
                self.editorial.pending_review = Some(pending);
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
        let suggestions: Vec<_> = tracks
            .get(active_track)
            .map(|(_, id)| caption_moments(timeline, id))
            .unwrap_or_default()
            .into_iter()
            .map(|draft| {
                let start = frame(draft.section.start);
                let source_end = frame(draft.source_span.end);
                let short_end = frame(draft.highlight.end);
                EditorialSuggestion {
                    id: draft.source_id.into(),
                    source: draft.source.into(),
                    title: draft.title.as_str().into(),
                    source_range: i18n::tf("editorial.captionRange", &[&start, &source_end]).into(),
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

        let review_rows: Vec<_> = if self.editorial.tab == EditorialTab::Review {
            review_findings(timeline)
                .into_iter()
                .map(|finding| {
                    let (label, hint) = review_labels(finding.kind);
                    let id = review_id(&finding);
                    let correction = timeline
                        .clip(finding.clip_id)
                        .filter(|clip| !self.locked(&clip.track_id))
                        .and_then(|_| review_fix(self.project(), &finding));
                    let can_adopt = self
                        .editorial
                        .pending_review
                        .as_ref()
                        .is_some_and(|pending| self.review_is_current(pending, &id));
                    EditorialReviewRow {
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
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        panel.set_data(EditorialData {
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
            review_rows: slint::ModelRc::new(slint::VecModel::from(review_rows)),
            rules: if self.editorial.tab == EditorialTab::Rules {
                self.editorial_rule_data()
            } else {
                Default::default()
            },
            caption_tracks: slint::ModelRc::new(slint::VecModel::from(track_names)),
            active_track: active_track as i32,
            suggestions: slint::ModelRc::new(slint::VecModel::from(suggestions)),
        });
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
