// SPDX-License-Identifier: AGPL-3.0-or-later

use concat_project::multicam::Sync;

use super::*;
use crate::ui::{EditorialMulticamAction, EditorialMulticamData, EditorialTab};

/// Decode the same short source window from the master and camera, with bounded
/// memory. A changed file invalidates the result.
fn sync_audio_samples(path: &str, start: f64, duration: f64, stream: Option<u32>) -> Result<Vec<f32>,String> {
    use concat_media::{AudioDecoder,AudioOptions,SampleFormat};
    let path_obj = std::path::Path::new(path);
    let identity = concat_host::material_index::file_identity(path_obj)?;
    let options = AudioOptions {start:Some(start),duration:Some(duration),stream:stream.map(|i|i as usize),
        rate:2000,channels:1,format:SampleFormat::F32,..Default::default()};
    let mut decoder = AudioDecoder::open(path,&options).map_err(|e|e.to_string())?;
    let mut samples = Vec::new();
    let limit = (duration*2000.0).ceil() as usize;
    while samples.len()<limit {
        let Some(packet) = decoder.next_f32().map_err(|e|e.to_string())? else {break;};
        samples.extend(packet.into_iter().take(limit-samples.len()));
    }
    if concat_host::material_index::file_identity(path_obj)? != identity {return Err("音源已发生变化".into());}
    Ok(samples)
}
impl Studio {
    fn multicam_selection(&self) -> Option<([&Clip; 2], &Clip)> {
        let selection: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.clip(id))
            .collect();
        let [_, _, _] = selection.as_slice() else {
            return None;
        };
        let mut cameras = selection
            .iter()
            .copied()
            .filter(|clip| clip.kind == model::ClipKind::Video);
        let angles = [cameras.next()?, cameras.next()?];
        let master = selection
            .iter()
            .copied()
            .find(|clip| clip.kind == model::ClipKind::Audio)?;
        Some((angles, master))
    }

    pub(crate) fn open_multicam(&mut self) {
        self.editorial_open();
        self.editorial_tab(EditorialTab::Multicam);
    }

    pub(super) fn editorial_multicam_data(&self) -> EditorialMulticamData {
        let [shortcut_a, shortcut_b] =
            ["camera-a", "camera-b"].map(|action| keymap::label(&self.prefs, action).into());
        if let Some(sync) = Sync::of(self.timeline()) {
            return EditorialMulticamData {
                ready: true,
                sync_busy: self.editorial.multicam_sync_busy,
                can_cut: !self.locked(&sync.picture_track)
                    && f64::from(self.playhead) < sync.duration,
                can_move_cut: self
                    .sole_selection()
                    .and_then(|id| self.clip(&id))
                    .is_some_and(|clip| clip.track_id == sync.picture_track && clip.start > 0.0)
                    && !self.locked(&sync.picture_track),
                angle_a: sync.angles[0].name.as_str().into(),
                angle_b: sync.angles[1].name.as_str().into(),
                sync_label: tf(
                    "multicam.currentB",
                    &[&format!("{:.3}", sync.angles[1].source_zero)],
                )
                .into(),
                shortcut_a,
                shortcut_b,
                ..Default::default()
            };
        }
        if let Some(([angle_a, angle_b], master)) = self.multicam_selection() {
            return EditorialMulticamData {
                can_create: true,
                angle_a: angle_a.name.as_str().into(),
                angle_b: angle_b.name.as_str().into(),
                master: master.name.as_str().into(),
                shortcut_a,
                shortcut_b,
                ..Default::default()
            };
        }
        EditorialMulticamData::default()
    }

    pub(crate) fn multicam_cut(&mut self, angle: usize) {
        if let Some(sync) = Sync::of(self.timeline())
            && !self.locked(&sync.picture_track)
        {
            self.apply(Command::CutMulticam {
                angle,
                at: f64::from(self.playhead),
            });
        }
    }

    pub(crate) fn auto_multicam_b(&mut self) {
        if self.editorial.multicam_sync_busy { return; }
        let Some(sync)=Sync::of(self.timeline()) else { return; };
        if self.locked(&sync.picture_track) { return; }
        let mut masters=self.timeline().clips.iter().filter(|clip| clip.kind==model::ClipKind::Audio
            && clip.start.abs()<1e-7 && clip.speed==1.0 && clip.speed_curve.is_none()
            && clip.duration>=sync.duration-1e-7);
        let Some(master)=masters.next() else {
            self.notify("无法定位完整的主音轨，请手动校正。",true);return;
        };
        if masters.next().is_some() {
            self.notify("存在多条可能的主音轨，请手动校正。",true);return;
        }
        let Some(master_media)=self.project().media_by_id(&master.media_id) else {return;};
        let Some(camera)=self.project().media_by_id(&sync.angles[1].media_id) else {return;};
        if !master_media.has_audio || !camera.has_audio || master_media.missing || camera.missing
            || camera.audio_tracks.len()>1 || (master.audio_stream.is_none() && master_media.audio_tracks.len()>1) {
            self.notify("缺少可用的单一音轨，请选择正确音源后手动校正。",true);return;
        }
        let duration=sync.duration.min(15.0);
        if !duration.is_finite() || duration<2.0 {
            self.notify("共同音频不足两秒，无法可靠自动对齐。",true);return;
        }
        let master_path=master_media.path.clone();
        let camera_path=camera.path.clone();
        let master_start=master.source_start;
        let master_stream=master.audio_stream;
        let camera_start=sync.angles[1].source_zero;
        let camera_stream=camera.audio_tracks.first().map(|track|track.index);
        let revision=self.edit_revision();
        let timeline=self.timeline().id.clone();
        self.pause();
        self.editorial.multicam_sync_busy=true;
        self.notify("正在对比主音轨和 B 机位声音…",false);
        crate::host::spawn_long_in_project(
            move || -> Result<Option<concat_host::multicam_audio_sync::Estimate>,String> {
                let master=sync_audio_samples(&master_path,master_start,duration,master_stream)?;
                let camera=sync_audio_samples(&camera_path,camera_start,duration,camera_stream)?;
                Ok(concat_host::multicam_audio_sync::estimate(&master,&camera,2000,3.0))
            },
            move |studio,_,_,result| {
                studio.editorial.multicam_sync_busy=false;
                if !studio.editorial.open || studio.edit_revision()!=revision || studio.timeline().id!=timeline {return;}
                let Some(current)=Sync::of(studio.timeline()) else {return;};
                if studio.locked(&current.picture_track) { return; }
                match result {
                    Ok(Some(estimate)) if estimate.offset_seconds.abs()<0.00025 => studio.notify("音频已对齐，无需修改。",false),
                    Ok(Some(estimate)) => {
                        if studio.apply(Command::CorrectMulticamB {offset:estimate.offset_seconds}).is_some() {
                            studio.notify(&format!("B 机位已校正 {:+.3}s · 波形相关 {:.2}",estimate.offset_seconds,estimate.confidence),false);
                        }
                    }
                    _ => studio.notify("未找到可靠的共同声音，请手动校正。",true),
                }
            },
        );
    }
    pub(crate) fn editorial_multicam_action(
        &mut self,
        action: EditorialMulticamAction,
        swap: bool,
        value: &str,
    ) {
        if !self.editorial.open {
            return;
        }
        match action {
            EditorialMulticamAction::Create => {
                let Some((angles, master)) = self.multicam_selection() else {
                    return;
                };
                let mut angle_ids = angles.map(|clip| clip.id.clone());
                if swap {
                    angle_ids.swap(0, 1);
                }
                let audio_id = master.id.clone();
                if self
                    .apply(Command::CreateMulticam {
                        angle_ids,
                        audio_id,
                        name: t("multicam.timelineName"),
                    })
                    .is_some()
                {
                    self.pause();
                    self.seek(0.0);
                }
            }
            EditorialMulticamAction::AngleA => self.multicam_cut(0),
            EditorialMulticamAction::AngleB => self.multicam_cut(1),
            EditorialMulticamAction::MoveCut => {
                if self.editorial_multicam_data().can_move_cut
                    && let Some(right_id) = self.sole_selection()
                {
                    self.apply(Command::MoveMulticamCut {
                        right_id,
                        at: f64::from(self.playhead),
                    });
                }
            }
            EditorialMulticamAction::Correct => {
                if value == "auto-audio" { self.auto_multicam_b(); return; }
                let Some(offset) = value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|offset| offset.is_finite())
                else {
                    self.notify(&t("multicam.invalidOffset"), true);
                    return;
                };
                if let Some(sync) = Sync::of(self.timeline())
                    && !self.locked(&sync.picture_track)
                {
                    self.apply(Command::CorrectMulticamB { offset });
                }
            }
        }
    }
}
