// SPDX-License-Identifier: AGPL-3.0-or-later
//! One locally previewed, explicitly approved frame-sharing operation.

use super::{AiMsg, AiPane, Brief, Session, active_model, is_script};
use concat_agent::{Endpoint, ImageAttachment, ImageConsent};
use concat_core::{frame::Frame, time::Rational};
use concat_media::{DecodeOptions, Decoder, FrameSource};
use concat_project::model::MediaKind;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use crate::{host, panes::Msg, studio::Studio, ui::AiVisionFrame};

struct Sample {
    preview: Frame,
    attachment: ImageAttachment,
    requested: f64,
    observed: Option<f64>,
}

pub struct Prepared {
    endpoint: Endpoint,
    epoch: u64,
    pub(super) revision: u64,
    timeline: String,
    asset: String,
    source: PathBuf,
    identity: concat_host::material_index::SourceIdentity,
    samples: Vec<Sample>,
}

impl Prepared {
    fn current(&self, studio: &Studio) -> bool {
        self.epoch == host::project_epoch() && self.revision == studio.edit_revision()
            && self.timeline == studio.timeline().id
            && studio.media.selected.len() == 1 && studio.media.selected.contains(&self.asset)
            && studio.project().media_by_id(&self.asset).is_some_and(|media|
                !media.missing && !media.placeholder && Path::new(&media.path) == self.source.as_path())
    }

    pub(super) fn preview_rows(&self) -> Vec<AiVisionFrame> {
        self.samples.iter().enumerate().map(|(index,sample)| {
            let time = sample.observed.unwrap_or(sample.requested);
            let label = if sample.observed.is_some() {
                format!("{} · {time:.2}s",index+1)
            } else {
                format!("{} · ~{time:.2}s",index+1)
            };
            AiVisionFrame { picture: host::image_of(&sample.preview), label: label.into() }
        }).collect()
    }

    fn still_current(&self) -> bool {
        self.epoch == host::project_epoch()
            && active_model().is_some_and(|endpoint| endpoint.accepts_images && self.endpoint.same_image_endpoint(&endpoint))
            && concat_host::material_index::file_identity(&self.source).is_ok_and(|identity| identity == self.identity)
    }

    // The remote model receives only selected media IDs and timing plus
    // explicitly approved pictures. No title names, subtitle text, or paths.
    fn context(&self, timeline: &str) -> Result<String,String> {
        let frames = self.samples.iter().enumerate().map(|(index,sample)| json!({
            "attachmentIndex":index+1,"mediaId":self.asset,"requestedSourceSeconds":sample.requested,
            "observedSourceSeconds":sample.observed
        })).collect::<Vec<_>>();
        selected_context(timeline, &self.asset, frames)
    }
}

fn selected_context(timeline: &str, asset: &str, frames: Vec<Value>) -> Result<String,String> {
    let value: Value = serde_json::from_str(timeline).map_err(|_|"invalid timeline")?;
    let media = value["media"].as_array().ok_or("missing media")?.iter()
        .find(|item| item["id"].as_str() == Some(asset)).ok_or("selected media missing")?;
    let active = value["timelines"][0].as_object().ok_or("missing timeline")?;
    let tracks: Vec<_> = active.get("tracks").and_then(Value::as_array).ok_or("missing tracks")?.iter()
        .map(|track|json!({"id":track["id"]})).collect();
    let clips: Vec<_> = active.get("clips").and_then(Value::as_array).ok_or("missing clips")?.iter()
        .filter(|clip|clip["mediaId"].as_str()==Some(asset))
        .map(|clip|json!({"id":clip["id"],"kind":clip["kind"],"trackId":clip["trackId"],
            "mediaId":clip["mediaId"],"start":clip["start"],"duration":clip["duration"],
            "sourceStart":clip["sourceStart"],"speed":clip["speed"]})).collect();
    Ok(json!({
        "activeTimelineId":value["activeTimelineId"],
        "timelines":[{"id":active["id"],"trackCount":tracks.len(),"tracks":tracks,"clipCount":clips.len(),"clips":clips}],
        "mediaCount":1,
        "media":[{"id":asset,"kind":media["kind"],"duration":media["duration"]}],
        "editScope":"Use only addClip (mediaId, trackId, start), trimClip, setClipSpeed, splitClips, setClipKey or setClipTransform on the listed source and clip IDs. No ripple, new tracks, changes to neighbours or other commands. Reply BLOCKED: if unsupported.",
        "materialContext":{
            "timeBase":"activeTimelineSeconds",
            "frameEvidence":"Only the attached RGB frames of the selected media are available; not the full video",
            "attachedFrames":frames,"sourceAudioEvidence":"unavailable",
            "localTextCount":0,"localText":[],"markerCount":0,"markers":[]
        }
    }).to_string())
}

fn opaque_preview(frame: Frame, requested: f64, observed: Option<f64>) -> Result<Sample,String> {
    let (width,height) = (frame.width(), frame.height());
    let mut rgba = frame.into_pixels();
    if rgba.len() != width as usize * height as usize * 4 { return Err("unsupported frame depth".into()); }
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        for value in &mut pixel[..3] {
            *value = ((u16::from(*value)*alpha+127)/255) as u8;
            rgb.push(*value);
        }
        pixel[3] = 255;
    }
    let attachment = ImageAttachment::from_rgb(width,height,&rgb).map_err(|error| error.to_string())?;
    let preview = Frame::from_rgba(width,height,rgba).ok_or("invalid preview")?;
    Ok(Sample { preview, attachment, requested, observed })
}

fn prepare(endpoint: Endpoint, epoch: u64, revision: u64, timeline: String, asset: String,
    source: PathBuf, duration: f64, width: u32, height: u32, cancel: &AtomicBool) -> Result<Prepared,String> {
    if cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
    let identity = concat_host::material_index::file_identity(&source)?;
    // 192px maximum makes even an incompressible RGB image fit the 128KiB cap.
    let scale = (192.0 / f64::from(width.max(height))).min(1.0);
    let side = |n: u32| (((f64::from(n)*scale).round() as u32)& !1).max(2);
    let mut samples = Vec::new();
    for index in 0..4 {
        if cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
        let requested = duration*(index as f64+0.5)/4.0;
        let time = Rational::approximate(requested).ok_or("invalid source timestamp")?;
        let options = DecodeOptions::default().scaled_to(side(width),side(height)).starting_at(time);
        let mut decoder = Decoder::open(&source,&options).map_err(|error| error.to_string())?;
        let frame = decoder.next_frame().map_err(|error| error.to_string())?.ok_or("source frame unavailable")?;
        let observed = decoder.position().map(|time| time.as_f64());
        samples.push(opaque_preview(frame,requested,observed)?);
    }
    if cancel.load(Ordering::Relaxed) || concat_host::material_index::file_identity(&source)? != identity {
        return Err("source changed".into());
    }
    Ok(Prepared { endpoint, epoch, revision, timeline, asset, source, identity, samples })
}

// Bind approval to what was displayed, sampled and still configured.
fn send_endpoint(shown: &Endpoint, sampled: &Endpoint, live: &Endpoint) -> Option<Endpoint> {
    if !sampled.accepts_images || ![shown, live].into_iter().all(|other| {
        other.accepts_images && sampled.same_image_endpoint(other)
    }) {
        return None;
    }
    let mut endpoint = sampled.clone();
    endpoint.base = shown.image_destination()?;
    Some(endpoint)
}

impl AiPane {
    pub(super) fn clear_vision(&mut self) {
        if let Some(token) = self.vision_token.take() { token.store(true, Ordering::Relaxed); }
        self.vision = None;
        self.vision_rows.clear();
        self.vision_approved = false;
        self.vision_status.clear();
    }

    pub(super) fn refresh_vision_destination(&mut self) {
        if let Some(endpoint) = active_model().filter(|endpoint| endpoint.image_destination().is_some()) {
            let route = match endpoint.flavour {
                concat_agent::Flavour::OpenAi => "/chat/completions",
                concat_agent::Flavour::Anthropic => "/v1/messages",
            };
            self.vision_destination = format!("{}{} · {}", endpoint.image_destination().unwrap_or_default().trim_end_matches('/'), route, endpoint.model);
            self.vision_capability = endpoint.accepts_images;
            self.vision_endpoint = Some(endpoint);
        } else {
            self.vision_destination.clear();
            self.vision_endpoint = None;
            self.vision_capability = false;
        }
    }

    pub(super) fn vision_endpoint_for(&self, prepared: &Prepared, studio: &Studio) -> Option<Endpoint> {
        if !prepared.current(studio) { return None; }
        send_endpoint(self.vision_endpoint.as_ref()?, &prepared.endpoint, &active_model()?)
    }

    pub(super) fn prepare_vision(&mut self, studio: &Studio) {
        if self.busy || !self.open { return; }
        self.clear_vision();
        self.refresh_vision_destination();
        let Some(endpoint) = self.vision_endpoint.clone().filter(|endpoint| endpoint.accepts_images) else {
            self.vision_status = "请先确认当前模型支持图片输入。".into(); return;
        };
        let selected = &studio.media.selected;
        let Some(media) = studio.project().media.iter().find(|media| selected.contains(&media.id))
            .filter(|media| selected.len()==1 && media.kind==MediaKind::Video && !media.missing && !media.placeholder)
        else { self.vision_status = "请先在素材库中选中一条本地视频。".into(); return; };
        let (Some(duration),Some(width),Some(height)) = (media.duration,media.width,media.height) else {
            self.vision_status = "该视频的时长或尺寸未知。".into(); return;
        };
        if !duration.is_finite() || duration <= 0.0 || width==0 || height==0 {
            self.vision_status = "该视频的时长或尺寸无效。".into(); return;
        }
        let epoch=host::project_epoch(); let revision=studio.edit_revision();
        let timeline=studio.timeline().id.clone(); let asset=media.id.clone(); let source=PathBuf::from(&media.path);
        let token=Arc::new(AtomicBool::new(false));
        self.vision_token=Some(token.clone());
        self.vision_status="正在本机准备画面，尚未发送。".into();
        let worker=token.clone();
        host::spawn_long_in_project(
            move || prepare(endpoint,epoch,revision,timeline,asset,source,duration,width,height,&worker),
            move |studio,_,_,result| studio.handle(Msg::Ai(AiMsg::VisionPrepared(token,result))),
        );
    }

    pub(super) fn ask_vision(&mut self, studio: &mut Studio) {
        if self.busy || !self.open { return; }
        let approved = std::mem::take(&mut self.vision_approved);
        let prepared=self.vision.take();
        self.clear_vision();
        let Some(prepared)=prepared.filter(|_|approved) else {
            self.vision_status="请先预览图片并明确同意本次发送。".into(); return;
        };
        if self.prompt.trim().is_empty() || is_script(&self.prompt) || self.prompt.trim_start().starts_with('/') {
            self.vision_status="请输入一段普通剪辑要求，不能使用本地脚本或斜杠指令上传画面。".into(); return;
        }
        if !prepared.current(studio) {
            self.vision_status="工程、素材或模型已变化，请重新准备图片。".into(); return;
        }
        let Some(path)=studio.session.as_ref().map(|one|one.path().to_owned()) else{return;};
        studio.flush_commit();
        let Some(endpoint) = self.vision_endpoint_for(&prepared, studio) else {
            self.vision_status="工程、素材或模型已变化，请重新准备图片。".into(); return;
        };
        if studio.has_unsaved_edits() {
            self.vision_status="请先保存当前工程并重新准备图片。".into(); return;
        }
        let Ok(saved)=concat_autoedit::active_material_of(Path::new(&path),&prepared.timeline) else {
            self.vision_status="当前工程无法读取。".into();return;
        };
        let Ok(context)=prepared.context(&saved) else {
            self.vision_status="所选素材尚不在保存的工程中。".into();return;
        };
        let brief = Brief { goal:self.prompt.clone(), ..Brief::default() };
        #[cfg(windows)]
        self.discard_delivery();
        self.busy=true;
        self.vision_request=true;
        self.session=None;
        self.proposal_revision=Some(studio.edit_revision());
        self.adoption_revision=None;
        self.notice.clear();
        self.vision_status="正在发送本次输入、已确认的图片和必要的素材类型、编号与时间信息。".into();
        host::spawn_long_in_project(
            move || {
                if !prepared.still_current()
                    || concat_autoedit::active_material_of(Path::new(&path), &prepared.timeline).ok().as_ref() != Some(&saved)
                {
                    let blocked=Session::local_rough_cut(Path::new(&path),Err("工程、素材或模型已变化，未发送图片。".into()));
                    return Box::new(blocked);
                }
                let images:Vec<_>=prepared.samples.into_iter().map(|sample|sample.attachment).collect();
                let mut session=Session::new(endpoint, brief, context);
                session.ask_with_images(Path::new(&path), &images, ImageConsent::ApprovedForThisRequest);
                Box::new(session)
            },
            |studio,_,_,session| studio.handle(Msg::Ai(AiMsg::Asked(session))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vision_endpoint_must_match_at_display_sampling_and_send() {
        let mut a = Endpoint::custom("stub", " https://one.invalid/v1/ ", "demo");
        a.accepts_images = true;
        assert_eq!(send_endpoint(&a, &a, &a).unwrap().base, "https://one.invalid/v1");
        let mut b = a.clone();
        b.base = "https://two.invalid/v1".into();
        assert!(send_endpoint(&a, &b, &b).is_none());
        assert!(send_endpoint(&a, &a, &b).is_none());
        b = a.clone();
        b.accepts_images = false;
        assert!(send_endpoint(&a, &a, &b).is_none());
    }

    #[test]
    fn vision_preview_composites_only_the_rgb_that_is_shared() {
        let source=Frame::from_rgba(2,1,vec![255,0,0,128, 255,255,255,0]).unwrap();
        let sample=opaque_preview(source,0.0,None).unwrap();
        assert_eq!(sample.preview.pixels(), &[128,0,0,255, 0,0,0,255]);
    }

    #[test]
    fn vision_context_keeps_selected_ids_and_hides_automatic_private_text() {
        let timeline = json!({
            "activeTimelineId":"t1","timelines":[{"id":"t1","name":"private-label",
                "tracks":[{"id":"t2","name":"private-label","visible":true,"muted":false}],
                "clips":[{"id":"c1","mediaId":"m1","name":"private-label","trackId":"t2","start":0},
                         {"id":"c2","mediaId":"m2","name":"other-clip"}]
            }],"media":[{"id":"m1","path":"private-path","name":"private-label"},
                        {"id":"m2","path":"private-path"}],
            "materialContext":{"localText":[{"text":"private-words"}]},
            "overrides":[{"text":"private-words"}]
        });
        let result=selected_context(&timeline.to_string(),"m1",vec![]).unwrap();
        assert!(result.contains("c1") && result.contains("m1"));
        assert!(!result.contains("visible") && !result.contains("muted") && !result.contains("frameRate"));
        assert!(!result.contains("c2") && !result.contains("m2") && !result.contains("private"));
    }
}
