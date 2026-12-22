// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read one explicitly selected directory, propose cutaways and create an
//! independent timeline in one undo step. Reference footage is never imported.
use crate::{host, i18n::{t, tf}, ui::{App, OpenFilm, ShotChoice}};
use concat_core::frame::Frame;
use concat_host::media;
use concat_project::{
    Command, Project,
    commands::{DesignClip, NewMedia},
    model::{Clip, ClipKind, Framing, MediaKind, TextStyle, TrackRole},
    srt::{self, Cue},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, fs, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}, time::SystemTime};

static GENERATION: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static REVIEW: RefCell<Option<(u64,u64)>> = const { RefCell::new(None) };
    static BANK: RefCell<Option<Plan>> = const { RefCell::new(None) };
}

struct Samples {
    images: Vec<Frame>,
    seconds: f64,
}

// Compare a normalized 5x5 grid so portrait and landscape frames can be
// ranked together. This measures layout and colour, never object identity.
fn difference(a: &Frame, b: &Frame) -> u32 {
    let mut delta = 0u32;
    for y in 0..5 {
        for x in 0..5 {
            let point = |frame: &Frame| frame.pixel(
                (2*x+1)*frame.width()/10, (2*y+1)*frame.height()/10).unwrap_or_default();
            let (a,b) = (point(a),point(b));
            for i in 0..3 { delta += u32::from(a[i].abs_diff(b[i])); }
        }
    }
    delta / 75
}

impl Samples {
    fn load(path: &str, from: f64, seconds: f64) -> Result<Self, String> {
        // filmstrip_between samples slice centres and caps a strip at 60 tiles.
        let count = ((seconds * 3.).ceil() as u32).clamp(1,60);
        let strip = media::filmstrip_between(path, from, from + seconds, count, 54)?;
        let w = strip.width() / count;
        let mut images = Vec::new();
        for i in 0..count {
            let left = (i * w * 4) as usize;
            let bytes = strip.rows().flat_map(|row| row[left..left+w as usize*4].iter().copied()).collect();
            images.push(Frame::from_rgba(w, strip.height(), bytes).ok_or_else(|| t("openFilm.shotFrameRead"))?);
        }
        Ok(Self { images, seconds })
    }

    fn frame(&self, at: f64) -> &Frame {
        let i = (at / self.seconds * self.images.len() as f64) as usize;
        &self.images[i.min(self.images.len()-1)]
    }

    fn edges(&self) -> Vec<f64> {
        let mut edges = vec![0.0];
        for (i, pair) in self.images.windows(2).enumerate() {
            let t = (i+1) as f64*self.seconds / self.images.len() as f64;
            if t - edges[edges.len()-1] >= 0.4 && self.seconds-t >= 0.4 && difference(&pair[0],&pair[1]) >= 58 {
                edges.push(t);
            }
        }
        edges.push(self.seconds);
        edges
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Stamp(PathBuf, u64, SystemTime);

fn stamp(root: &Path, path: &Path) -> Option<Stamp> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() { return None; }
    let canonical = path.canonicalize().ok()?;
    if canonical.parent()? != root { return None; }
    Some(Stamp(canonical, meta.len(), meta.modified().ok()?))
}

struct Source {
    media: NewMedia,
    stamp: Stamp,
    frames: Samples,
    cues: Vec<Cue>,
}

fn project_cues(project: &Project, path: &str) -> Vec<Cue> {
    let tl = project.active();
    let titles = srt::visible_caption_cues(tl, |_| true).unwrap_or_default();
    let mut result = Vec::new();
    for clip in tl.clips.iter().filter(|c| c.kind == ClipKind::Video && c.speed == 1.0
        && c.speed_curve.is_none() && project.media_by_id(&c.media_id).is_some_and(|m| m.path == path))
    {
        for cue in &titles {
            let start = cue.start.max(clip.start);
            let end = cue.end.min(clip.start + clip.duration);
            if start < end {
                result.push(Cue {start:start-clip.start+clip.source_start, end:end-clip.start+clip.source_start, text:cue.text.clone()});
            }
        }
    }
    result.sort_by(|a,b| a.start.total_cmp(&b.start));
    result.dedup();
    result
}

fn load_source(project: &Project, folder: &Path, path: &Path, identity: Stamp) -> Option<Source> {
    let file = path.to_str()?;
    let summary = media::probe(file).ok()?;
    let duration = summary.duration.filter(|s| s.is_finite() && *s > 0.)?;
    if summary.kind != MediaKind::Video || summary.video.is_none() { return None; }
    let subtitle = path.with_extension("srt");
    let cues = stamp(folder, &subtitle).and_then(|_| fs::read_to_string(subtitle).ok())
        .and_then(|text| srt::parse(&text).ok()).unwrap_or_else(||project_cues(project,file));
    let frames = Samples::load(file, 0., duration).ok()?;
    Some(Source { media:summary.to_new_media(), stamp:identity, frames, cues })
}

#[derive(Debug)]
struct OptionRow {
    source: usize,
    from: f64,
    to: f64,
    shot: (f64,f64),
    speech: Vec<String>,
    score: i32,
    reason: String,
}

struct Slot {
    start: f64,
    end: f64,
    reference: Option<Frame>,
    timings: Vec<(f64,f64)>,
    options: Vec<OptionRow>,
    selected: usize,
}

struct Plan {
    folder: PathBuf,
    sources: Vec<Source>,
    slots: Vec<Slot>,
    fill_canvas: Option<(u32,u32)>,
    epoch: u64,
    revision: u64,
    summary: String,
    adopted: String,
}

struct Brief {
    goal: String,
    duration: f64,
    reference: Option<PathBuf>,
    offset: f64,
    rhythm: bool,
    composition: bool,
    subtitles: Option<PathBuf>,
}

fn spans(brief: &Brief, samples: Option<&Samples>) -> Vec<f64> {
    if brief.rhythm && let Some(frames) = samples { return frames.edges(); }
    // Without a reference rhythm, make a simple evenly spaced opening.
    let parts = ((brief.duration/3.).round() as usize).clamp(1,60);
    (0..=parts).map(|i| brief.duration*i as f64/parts as f64).collect()
}

fn rank(slot: &Slot, brief: &Brief, sources: &[Source]) -> Vec<OptionRow> {
    let words: Vec<_> = brief.goal.split(|c:char| !c.is_alphanumeric()).filter(|w|!w.is_empty()).collect();
    let mut choices = Vec::new();
    let length = slot.end-slot.start;
    for (index, source) in sources.iter().enumerate() {
        for cut in source.frames.edges().windows(2) {
            if cut[1]-cut[0]+1e-6 < length { continue; }
            let n = (((cut[1]-cut[0])/length).floor() as usize).clamp(1,source.frames.images.len());
            for step in 0..n {
                let from = cut[0] + (cut[1]-cut[0])*step as f64/n as f64;
                let to = from + length;
                let frame = source.frames.frame((from+to)/2.);
                let speech: Vec<_> = source.cues.iter().filter(|c| c.start < to && c.end > from)
                    .map(|c|c.text.clone()).collect();
                if slot.timings.len() > speech.len() { continue; }
                let searchable = format!("{} {}", source.media.name, speech.join(" ")).to_lowercase();
                let matches = words.iter().filter(|w| searchable.contains(&w.to_lowercase())).count();
                let mut score = matches as i32*120;
                let mut reason = tf("openFilm.shotKeywords", &[&matches]);
                if brief.composition && let Some(reference) = &slot.reference {
                    let delta = difference(frame, reference);
                    score -= delta as i32;
                    reason.push_str(&tf("openFilm.shotColorDifference", &[&delta]));
                }
                if media::is_dead(frame) { score -= 256; reason.push_str(&t("openFilm.shotDark")); }
                choices.push(OptionRow {source:index, from,to, shot:(cut[0],cut[1]), speech, score, reason});
            }
        }
    }
    choices.sort_by(|a,b| b.score.cmp(&a.score));
    choices
}

fn scan(brief: Brief, folder: PathBuf, project: Project, epoch: u64, revision: u64, generation: u64) -> Result<Plan,String> {
    let root = folder.canonicalize().map_err(|_| t("openFilm.shotFolderAccess"))?;
    let reference = brief.reference.as_ref().map(fs::canonicalize).transpose().map_err(|_| t("openFilm.shotReferenceChanged"))?;
    let samples = if (brief.rhythm || brief.composition || brief.subtitles.is_some()) && let Some(path) = &brief.reference {
        Some(Samples::load(path.to_str().ok_or_else(|| t("openFilm.shotReferencePath"))?, brief.offset, brief.duration)?)
    } else { None };
    let timings:Vec<_> = if let Some(path) = &brief.subtitles {
        let data = fs::read_to_string(path).map_err(|_| t("openFilm.shotSrtRead"))?;
        let cues = srt::parse(&data).map_err(|_| t("openFilm.shotSrtParse"))?;
        let times: Vec<_> = cues.iter().map(|c|(c.start-brief.offset,c.end-brief.offset))
            .filter(|(a,b)| *a < brief.duration && *b > 0.).collect();
        if times.is_empty() { return Err(t("openFilm.shotSrtEmpty")); }
        times
    } else { Vec::new() };
    let mut paths:Vec<_> = fs::read_dir(&folder).map_err(|_| t("openFilm.shotFolderRead"))?
        .flatten().map(|item|item.path()).filter(|path| {
            path.extension().and_then(|s|s.to_str()).is_some_and(|e|
                matches!(e.to_ascii_lowercase().as_str(),"mp4"|"mov"|"mkv"|"webm"|"m4v"|"avi"|"mts"|"mxf"))
        }).collect();
    paths.sort();
    let mut sources = Vec::new();
    for path in paths {
        if GENERATION.load(Ordering::Relaxed)!=generation { return Err(t("openFilm.shotCancelled")); }
        if let Some(identity) = stamp(&root,&path)
            && reference.as_ref() != Some(&identity.0)
            && let Some(src) = load_source(&project,&root,&path,identity) { sources.push(src); }
    }
    if sources.is_empty() { return Err(t("openFilm.shotNoSources")); }
    let mut slots: Vec<Slot> = Vec::new();
    for pair in spans(&brief,samples.as_ref()).windows(2) {
        let (start,end) = (pair[0],pair[1]);
        let mut slot = Slot {
            start,end,reference:samples.as_ref().map(|s|s.frame((start+end)/2.).clone()),
            timings:timings.iter().map(|(a,b)|(a.max(start),b.min(end))).filter(|(a,b)|b-a>=0.05).collect(),
            options:Vec::new(),selected:0,
        };
        slot.options = rank(&slot,&brief,&sources);
        if slot.options.is_empty() {
            return Err(tf("openFilm.shotNoRange", &[&format!("{start:.2}"), &format!("{end:.2}"),
                &if slot.timings.is_empty() {String::new()} else {t("openFilm.shotNeedsSrt")}]));
        }
        // Prefer unused source ranges. Repetition is explicitly flagged in the UI.
        slot.selected = slot.options.iter().position(|o| !slots.iter().any(|s|{
            let used=&s.options[s.selected];
            used.source==o.source && used.from<o.to && used.to>o.from
        })).unwrap_or(0);
        slots.push(slot);
    }
    let mut parts = Vec::new();
    if brief.rhythm { parts.push(t("openFilm.shotRhythmHint")); }
    if brief.composition { parts.push(t("openFilm.shotCompositionHint")); }
    if brief.subtitles.is_some() { parts.push(t("openFilm.shotCaptionHint")); }
    let adopted = if parts.is_empty() { t("openFilm.shotIndependent") } else {
        tf("openFilm.shotReferenceRange", &[&format!("{:.2}",brief.offset), &format!("{:.2}",brief.offset+brief.duration), &parts.join(" · ")])
    };
    let summary = tf("openFilm.shotPlanSummary", &[&folder.display(), &sources.len(), &slots.len(), &adopted, &brief.goal]);
    let video=project.active().video;
    let fill_canvas=brief.composition.then_some((video.width,video.height));
    Ok(Plan { folder:root, sources, slots, fill_canvas, epoch,revision,summary,adopted })
}

impl Plan {
    fn command(&self) -> Command {
        let mut clips=Vec::new();
        for slot in &self.slots {
            let choice=&slot.options[slot.selected];
            let media = self.sources[choice.source].media.clone();
            let mut video=Clip::blank("","",ClipKind::Video,media.name.clone(),slot.start,slot.end-slot.start);
            video.source_start=choice.from;
            if let Some(canvas)=self.fill_canvas
                && let Some(scale)=video.framing_scale(Framing::Fill,(media.width,media.height),canvas,0.)
            {
                video.scale=scale;
            }
            clips.push(DesignClip {clip:video, layer:0,role:Some(TrackRole::ARoll),media:Some(media),background:None});
            for (i,(start,end)) in slot.timings.iter().enumerate() {
                let Some(content) = choice.speech.get(i) else { break };
                let mut title = Clip::blank("","",ClipKind::Text,t("captions.captions"),*start,end-start);
                title.offset_y=0.34;
                title.text=Some(TextStyle {content:content.clone(),..Default::default()});
                clips.push(DesignClip {clip:title,layer:1,role:Some(TrackRole::Caption),media:None,background:None});
            }
        }
        Command::Batch { commands:vec![
            Command::AddTimeline,
            Command::InsertDesignClips {clips,start:0.},
            Command::AddBookmark {at:0.,label:self.adopted.clone()},
        ]}
    }
}


pub(super) fn reviewed(epoch:u64, revision:u64) {
    REVIEW.replace(Some((epoch,revision)));
}

pub(super) fn reset(app:&App) {
    REVIEW.take();
    clear(&app.global::<OpenFilm>());
}

fn clear(ui:&OpenFilm) {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    BANK.take();
    ui.set_shot_choices(ModelRc::default());
    ui.set_shot_busy(false);
    ui.set_shot_status("".into());
}

fn show(ui:&OpenFilm, plan:&Plan) {
    let rows:Vec<_>=plan.slots.iter().enumerate().map(|(i,slot)| {
        let option=&slot.options[slot.selected];
        let source=&plan.sources[option.source];
        let repeated = plan.slots[..i].iter().any(|other|{
            let previous=&other.options[other.selected];
            previous.source==option.source && previous.to>option.from && previous.from<option.to
        });
        let words=if option.speech.is_empty() {t("openFilm.shotNoWords")} else {option.speech.join(" / ")};
        let note=if repeated {t("openFilm.shotRepeated")} else {String::new()};
        ShotChoice {
            title:tf("openFilm.shotPartTitle", &[&(i+1), &format!("{:.2}",slot.start), &format!("{:.2}",slot.end), &(slot.selected+1), &slot.options.len(), &note]).into(),
            evidence:tf("openFilm.shotEvidence", &[&source.media.name, &format!("{:.2}",option.from), &format!("{:.2}",option.to),
                &format!("{:.2}",option.shot.0), &format!("{:.2}",option.shot.1), &words, &option.reason]).into(),
            own: host::image_of(source.frames.frame((option.from+option.to)/2.)),
            reference: slot.reference.as_ref().map(host::image_of).unwrap_or_default(),
            replaceable:slot.options.len()>1,
        }
    }).collect();
    ui.set_shot_choices(ModelRc::new(VecModel::from(rows)));
    ui.set_shot_status(plan.summary.as_str().into());
}

pub(super) fn bind(app:&App) {
    let ui=app.global::<OpenFilm>();
    let weak=app.as_weak();
    ui.on_shot_reset(move || {
        if let Some(app)=weak.upgrade() { clear(&app.global::<OpenFilm>()); }
    });
    ui.on_shot_scan(|goal, start, duration, rhythm, subtitles, composition| {
        host::Shell::with(|shell,app|{
            let ui=app.global::<OpenFilm>();
            if ui.get_shot_busy() { return; }
            let studio=shell.studio.borrow();
            let epoch=host::project_epoch();
            let revision=studio.edit_revision();
            clear(&ui);
            if studio.session.is_none() { ui.set_shot_status(crate::i18n::t("openFilm.shotOpenProject").into()); return; }
            let Some(duration)=duration.trim().parse::<f64>().ok().filter(|s|s.is_finite() && *s>=0.1) else {
                ui.set_shot_status(crate::i18n::t("openFilm.shotMinDuration").into()); return;
            };
            if (rhythm||subtitles||composition) && (ui.get_reference_state()!=2
                || !REVIEW.with_borrow(|r| *r==Some((epoch,revision)))) {
                ui.set_shot_status(crate::i18n::t("openFilm.shotCompareFirst").into()); return;
            }
            let reference=ui.get_reference_path();
            let reference=(!reference.is_empty()).then(|| PathBuf::from(reference.as_str()));
            let offset=start.trim().parse::<f64>().unwrap_or(0.);
            let generation=GENERATION.load(Ordering::Relaxed);
            let goal=goal.trim().to_owned();
            host::after_dialog(
                move || {
                    let folder=crate::platform::pick_folder(&t("openFilm.shotPickFolder"),"")?;
                    let srt=if subtitles {
                        Some(crate::platform::pick_files(&t("openFilm.shotPickSrt"),Some(("SRT",&["srt"])))?.into_iter().next()?)
                    } else {None};
                    Some((folder,srt))
                },
                move |studio,app,_,(folder,srt)|{
                    let ui=app.global::<OpenFilm>();
                    if generation!=GENERATION.load(Ordering::Relaxed) { return; }
                    if epoch!=host::project_epoch() || revision!=studio.edit_revision() {
                        ui.set_shot_status(crate::i18n::t("openFilm.shotChanged").into()); return;
                    }
                    let Some(session)=studio.session.as_ref() else {return};
                    let project=session.project().clone();
                    let brief=Brief{goal,duration,reference,offset,rhythm,composition,subtitles:srt};
                    ui.set_shot_busy(true);
                    ui.set_shot_status(crate::i18n::t("openFilm.shotScanning").into());
                    host::spawn_long(move ||scan(brief,folder,project,epoch,revision,generation),
                        move |studio,app,_,result|{
                            if generation!=GENERATION.load(Ordering::Relaxed) { return; }
                            let ui=app.global::<OpenFilm>();
                            ui.set_shot_busy(false);
                            if epoch!=host::project_epoch() || revision!=studio.edit_revision() {
                                ui.set_shot_status(crate::i18n::t("openFilm.shotChanged").into()); return;
                            }
                            match result {
                                Ok(plan)=>{show(&ui,&plan); BANK.replace(Some(plan));}
                                Err(reason)=>ui.set_shot_status(reason.into())
                            }
                        });
                });
        });
    });
    let weak=app.as_weak();
    ui.on_shot_replace(move |index,step|{
        if let Some(app)=weak.upgrade() {
            BANK.with_borrow_mut(|bank|{
                let Some(plan)=bank.as_mut() else {return};
                let Some(slot)=plan.slots.get_mut(index as usize) else {return};
                let count=slot.options.len();
                slot.selected=(slot.selected+if step<0 {count-1} else {1})%count;
                show(&app.global::<OpenFilm>(),plan);
            });
        }
    });
    ui.on_shot_apply(||{
        let Some(plan)=BANK.take() else {return};
        host::Shell::with(|shell,app|{
            let ui=app.global::<OpenFilm>();
            clear(&ui);
            let mut studio=shell.studio.borrow_mut();
            studio.flush_commit();
            if plan.epoch!=host::project_epoch() || plan.revision!=studio.edit_revision()
                || studio.session.is_none() {
                ui.set_shot_status(crate::i18n::t("openFilm.shotChanged").into()); return;
            }
            if plan.slots.iter().any(|slot|{
                let source=&plan.sources[slot.options[slot.selected].source];
                stamp(&plan.folder,Path::new(&source.media.path)).as_ref()!=Some(&source.stamp)
            }) {
                ui.set_shot_status(crate::i18n::t("openFilm.shotSourceChanged").into()); return;
            }
            let before=studio.project().timelines.len();
            studio.apply(plan.command());
            let created=studio.project().timelines.len()==before+1;
            if created {
                super::reference_compare::reset(&app);
                ui.set_shot_status(tf("openFilm.shotCreated", &[&plan.slots.len(), &plan.adopted]).into());
            } else {
                ui.set_shot_status(crate::i18n::t("openFilm.shotCreateFailed").into());
            }
            studio.publish(&app,&shell.models);
            // Free-lane projects append the opening above their empty starter rows.
            if created && studio.timeline().tracks.iter().all(|track|track.role.is_none()) {
                let editor=app.global::<crate::ui::Editor>();
                editor.set_opening_jump_token(editor.get_opening_jump_token().wrapping_add(1));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Samples {
        let black=Frame::black(8,8);
        let white=Frame::from_rgba(8,8,vec![255;8*8*4]).unwrap();
        Samples {images:vec![black.clone(),black,white.clone(),white],seconds:4.}
    }

    #[test]
    fn detected_boundary_separates_opposite_colours() {
        let frames=samples();
        assert_eq!(frames.edges(),[0.,2.,4.]);
        assert_eq!(difference(frames.frame(1.),frames.frame(3.)),255);
    }

    #[test]
    fn reject_files_outside_authorized_directory() {
        let root=tempfile::tempdir().unwrap();
        let outside=tempfile::tempdir().unwrap();
        let path=outside.path().join("private.mp4");
        fs::write(&path,[]).unwrap();
        assert!(stamp(&root.path().canonicalize().unwrap(),&path).is_none());
        let id=stamp(&outside.path().canonicalize().unwrap(),&path).unwrap();
        fs::write(&path,[0_u8]).unwrap();
        assert_ne!(stamp(&outside.path().canonicalize().unwrap(),&path).unwrap(),id);
    }

    #[test]
    fn match_reference_to_own_dialogue_and_undo_whole_opening() {
        let media=media::MediaSummary { path:"own.mp4".into(),duration:Some(4.),
            kind:MediaKind::Video,video:None,audio:None,audio_tracks:vec![] }.to_new_media();
        let source=Source {media,stamp:Stamp("own.mp4".into(),0,SystemTime::UNIX_EPOCH),
            frames:samples(),cues:vec![
                Cue{start:0.,end:2.,text:"第一句".into()},
                Cue{start:2.,end:4.,text:"我的开场".into()},
            ]};
        let mut slot=Slot{start:0.,end:2.,reference:Some(source.frames.frame(3.).clone()),
            timings:vec![(0.3,1.8)],options:Vec::new(),selected:0};
        let brief=Brief{goal:"开场".into(),duration:2.,reference:Some("reference.mov".into()),
            offset:9.,rhythm:true,composition:true,subtitles:Some("reference.srt".into())};
        slot.options=rank(&slot,&brief,std::slice::from_ref(&source));
        assert_eq!(slot.options.len(),2);
        assert_eq!(slot.options[0].from,2.);
        let mut plan=Plan {fill_canvas:None,folder:PathBuf::new(),sources:vec![source],slots:vec![slot],epoch:0,revision:0,
            summary:String::new(),adopted:"参考节奏和字幕时间".into()};
        let mut editor=concat_project::Editor::new();
        let original=editor.project().active().id.clone();
        editor.apply(plan.command()).unwrap();
        let project=editor.project();
        assert_ne!(project.active().id,original);
        assert_eq!(project.media.len(),1);
        assert_eq!(project.media[0].path,"own.mp4");
        let text=project.active().clips.iter().find(|c| c.kind==ClipKind::Text).unwrap();
        assert_eq!(text.start,0.3);
        assert_eq!(text.text.as_ref().unwrap().content,"我的开场");
        assert!(editor.undo());
        assert_eq!(editor.project().active().id,original);
        assert!(editor.project().media.is_empty());

        // Only new video clips follow the requested framing. A disabled option
        // retains Fit even when the input is wider than the target.
        plan.sources[0].media.width=Some(3840);
        plan.sources[0].media.height=Some(2160);
        for (canvas, expected) in [(None,1.),(Some((1080,1920)),3.160494),(Some((1920,1080)),1.)] {
            plan.fill_canvas=canvas;
            let Command::Batch { commands }=plan.command() else { panic!("batch") };
            let Command::InsertDesignClips { clips, .. }=&commands[1] else { panic!("clips") };
            assert_eq!(clips[0].clip.scale,expected);
            assert_eq!(clips[1].clip.scale,1.);
        }
    }
}
