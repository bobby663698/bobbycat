// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Warm the existing local index for an explicit selection. Single-source
//! analysis still owns the shot rows, comparisons, thumbnails and seek targets.

use super::{MediaBin, Project, Studio};
use crate::{host, i18n, material_audio};
use concat_host::material_index;
use concat_project::model::MediaKind;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

struct Job {
    id: String,
    name: String,
    path: String,
}

impl MediaBin {
    // A batch never borrows a card as its identity. Keep Cancel visible even
    // after the user selects another card or clears the selection.
    pub(crate) fn analysis_visible(&self) -> bool {
        self.current_analysis()
            || (self.analysis_asset.is_none()
                && (self.analysis_cancel.is_some() || self.selected.len() > 1))
    }

    fn jobs(&self, project: &Project) -> Vec<Job> {
        project
            .media
            .iter()
            .filter(|item| {
                self.selected.contains(&item.id)
                    && !item.placeholder
                    && !item.missing
                    && !item.path.is_empty()
                    && matches!(item.kind, MediaKind::Video | MediaKind::Audio)
            })
            .map(|item| Job {
                id: item.id.clone(),
                name: item.name.clone(),
                path: item.path.clone(),
            })
            .collect()
    }

    fn owns_batch(&self, token: &Arc<AtomicBool>) -> bool {
        self.analysis_asset.is_none()
            && self
                .analysis_cancel
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, token))
    }
}

#[derive(Default)]
struct Counts {
    indexed: usize,
    speech: usize,
    failed: usize,
    first_failure: Option<String>,
}

// One worker, one source at a time. Never count a cancelled item as a failure.
fn run(
    jobs: &[Job],
    cancel: &AtomicBool,
    mut index: impl FnMut(usize, &Job) -> Result<bool, String>,
) -> Counts {
    let mut counts = Counts::default();
    for (i, job) in jobs.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match index(i, job) {
            Ok(has_text) => {
                counts.indexed += 1;
                if has_text {
                    counts.speech += 1;
                }
            }
            Err(_) if cancel.load(Ordering::Relaxed) => break,
            Err(_) => {
                counts.failed += 1;
                counts.first_failure.get_or_insert_with(|| job.name.clone());
            }
        }
    }
    counts
}

impl Studio {
    pub(crate) fn analyze_selected_media(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let root = PathBuf::from(session.path());
        let jobs = self.media.jobs(self.project());
        let total = jobs.len();
        let skipped = self.media.selected.len().saturating_sub(total);
        let zh = i18n::current() == "zh-Hans";
        if total == 0 {
            self.notify(
                if zh {
                    "请选中当前工程中可用的视频或音频。"
                } else {
                    "Select available video or audio in this project."
                },
                true,
            );
            return;
        }
        let epoch = host::project_epoch();
        let cancel = Arc::new(AtomicBool::new(false));
        self.media.begin_batch(cancel.clone());
        self.media.analysis_status = format!("0/{total}");
        let worker = cancel.clone();
        let dirs = self.host.dirs.clone();
        let transcriber = self.host.transcriber.clone();
        let model = self.prefs.transcriber_model.clone();
        let language = self.prefs.caption_language.clone();
        host::spawn_long_in_project(
            move || {
                // Cached items can finish faster than the UI can publish a frame.
                let pending = Arc::new(Mutex::new(None));
                run(&jobs, &worker, |index, job| {
                    let status = format!("{}/{} · {}", index + 1, total, job.name);
                    if pending.lock().unwrap().replace(status).is_none() {
                        let latest = pending.clone();
                        let token = worker.clone();
                        host::on_ui_in_project(epoch, move |studio, _, _| {
                            if let Some(status) = latest.lock().unwrap().take()
                                && studio.media.owns_batch(&token)
                                && !token.load(Ordering::Relaxed)
                            {
                                studio.media.analysis_status = status;
                            }
                        });
                    }
                    let source = Path::new(&job.path);
                    let digest = material_index::analyze_visual(&root, &job.id, source, &worker)?
                        .0
                        .source_sha256;
                    let (probe, _) =
                        material_index::analyze_probe(&root, &job.id, source, &worker)?;
                    if digest != probe.source_sha256 {
                        return Err("source changed".into());
                    }
                    let audio = material_audio::analyze_audio(&root, source, &probe, &worker)?;
                    let speech = material_audio::analyze_speech(
                        &root,
                        source,
                        &probe,
                        &audio,
                        &dirs,
                        &transcriber,
                        model.as_deref(),
                        language.clone(),
                        &worker,
                    )?;
                    Ok(speech.is_some_and(|record| !record.segments.is_empty()))
                })
            },
            move |studio, _, _, counts| {
                if !studio.media.owns_batch(&cancel) {
                    return;
                }
                studio.media.analysis_cancel = None;
                let Counts {
                    indexed,
                    speech,
                    failed,
                    first_failure,
                } = counts;
                let cancelled = cancel.load(Ordering::Relaxed) && indexed + failed < total;
                let mut summary = if zh {
                    let label = if cancelled { "已取消" } else { "上批" };
                    format!(
                        "{label} · 已索引 {indexed}/{total} · 失败 {failed} · 跳过 {skipped} · 有文稿 {speech}"
                    )
                } else {
                    let label = if cancelled { "Cancelled" } else { "Last batch" };
                    format!(
                        "{label} · {indexed}/{total} indexed · {failed} failed · {skipped} skipped · {speech} with text"
                    )
                };
                if let Some(name) = first_failure {
                    summary.push_str(if zh {
                        " · 首个失败 "
                    } else {
                        " · First failed "
                    });
                    summary.push_str(&name);
                }
                if studio.media.selected.len() < 2 || failed != 0 {
                    studio.notify(&summary, failed != 0);
                }
                studio.media.analysis_status = summary;
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_project::model::MediaItem;

    fn selection() -> (MediaBin, Project) {
        let mut bin = MediaBin::default();
        let mut project = Project::default();
        for id in [
            "video",
            "audio",
            "still",
            "offline",
            "slot",
            "empty",
            "unselected",
        ] {
            project.media.push(MediaItem {
                id: id.into(),
                name: id.into(),
                kind: match id {
                    "audio" => MediaKind::Audio,
                    "still" => MediaKind::Image,
                    _ => MediaKind::Video,
                },
                path: if id == "empty" {
                    String::new()
                } else {
                    id.into()
                },
                missing: id == "offline",
                placeholder: id == "slot",
                ..Default::default()
            });
        }
        for id in [
            "elsewhere",
            "audio",
            "still",
            "empty",
            "slot",
            "video",
            "offline",
        ] {
            bin.select(id.into(), true);
        }
        (bin, project)
    }

    #[test]
    fn analysis_batch_preserves_selection_and_skips_other_projects_and_unavailable_items() {
        let (mut bin, project) = selection();
        let before = bin.selected.clone();
        let jobs = bin.jobs(&project);
        assert_eq!(
            jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            ["video", "audio"]
        );
        let token = Arc::new(AtomicBool::new(false));
        bin.begin_batch(token.clone());
        assert_eq!(bin.selected, before);
        bin.select("still".into(), false);
        assert!(bin.analysis_visible() && bin.owns_batch(&token));
        assert!(!bin.current_analysis());
        bin.selected.clear();
        assert!(bin.analysis_visible());
        bin.begin_analysis("video", Default::default());
        assert!(token.load(Ordering::Relaxed));
        assert!(!bin.owns_batch(&token));
    }

    #[test]
    fn analysis_batch_continues_after_errors_and_stops_on_cancel() {
        let (bin, project) = selection();
        let jobs = bin.jobs(&project);
        let cancel = AtomicBool::new(false);
        let counts = run(&jobs, &cancel, |i, _| {
            if i == 0 {
                Err("offline".into())
            } else {
                Ok(true)
            }
        });
        assert_eq!((counts.indexed, counts.failed, counts.speech), (1, 1, 1));
        assert_eq!(counts.first_failure.as_deref(), Some("video"));
        let counts = run(&jobs, &cancel, |i, _| {
            assert_eq!(i, 0);
            cancel.store(true, Ordering::Relaxed);
            Err("cancelled".into())
        });
        assert_eq!((counts.indexed, counts.failed), (0, 0));
    }
}
