// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit local face candidates for four source sample frames.

use super::{AiMsg, AiPane};
use crate::{host, panes::Msg, studio::Studio};
use concat_host::{
    face_detection::{self, FaceSample},
    material_index::{SourceIdentity, file_identity},
};
use concat_project::model::MediaKind;
use std::{path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}};

const SAMPLES: usize = 4;
const BOXES_PER_SAMPLE: usize = 5;

/// Reserve the entire prefix so invalid parameters never become a remote ask.
pub(super) fn command(prompt: &str) -> Option<&str> {
    prompt.trim().strip_prefix("/检测人脸").map(str::trim)
}

pub struct Scope {
    revision: u64,
    timeline: String,
    asset: String,
    source: PathBuf,
    identity: Option<SourceIdentity>,
}

impl Scope {
    fn current(&self, studio: &Studio) -> bool {
        self.revision == studio.edit_revision()
            && self.timeline == studio.timeline().id
            && studio.media.selected.len() == 1
            && studio.media.selected.contains(&self.asset)
            && studio.project().media_by_id(&self.asset).is_some_and(|media|
                !media.missing && !media.placeholder
                    && self.source.as_os_str() == Path::new(&media.path).as_os_str())
            && self.identity.as_ref().is_none_or(|identity|
                file_identity(&self.source).is_ok_and(|live| &live == identity))
    }
}

fn bundled_model() -> Result<PathBuf,String> {
    let exe=std::env::current_exe().map_err(|_|"无法确定 BobbyCat 模型目录。")?;
    let directory=exe.parent().ok_or("无法确定 BobbyCat 模型目录。")?;
    Ok(directory.join("resources/models/yunet/face_detection_yunet_2023mar.onnx"))
}

fn timestamps(duration: f64) -> Option<[u64;SAMPLES]> {
    if !duration.is_finite() || duration<=0.0 || duration>i64::MAX as f64/1_000_000.0 {
        return None;
    }
    let samples=std::array::from_fn(|index| {
        (duration * (index as f64+0.5) / SAMPLES as f64 * 1_000_000.0).round() as u64
    });
    (samples.windows(2).all(|pair|pair[0]<pair[1])
        && (samples[SAMPLES-1] as f64/1_000_000.0)<duration).then_some(samples)
}

fn report(samples: &[FaceSample]) -> String {
    let hits=samples.iter().filter(|sample|!sample.boxes.is_empty()).count();
    let total=samples.iter().map(|sample|sample.boxes.len()).sum::<usize>();
    let mut lines=vec![format!("本地 YuNet · 观察 {} 个采样点，{} 个有候选人脸，共 {} 个候选框（非独立人数）。",
        samples.len(),hits,total)];
    for sample in samples {
        lines.push(format!("请求 {:.2}s / 实际 {:.2}s · {} 个候选框",
            sample.requested_us as f64/1_000_000.0,sample.observed_us as f64/1_000_000.0,sample.boxes.len()));
        for (i,b) in sample.boxes.iter().take(BOXES_PER_SAMPLE).enumerate() {
            lines.push(format!("  #{} 分数 {:.2} · 源画面归一化 x={:.3}, y={:.3}, 宽={:.3}, 高={:.3}",
                i+1,b.score,b.x,b.y,b.width,b.height));
        }
        if sample.boxes.len()>BOXES_PER_SAMPLE {
            lines.push(format!("  其余 {} 个候选框省略。",sample.boxes.len()-BOXES_PER_SAMPLE));
        }
    }
    lines.push("仅四个采样位置的检测证据，可能含插画或误检；不识别身份、未上传画面、未修改工程。".into());
    lines.join("
")
}

fn inspect(scope: &mut Scope, duration: f64, model: &Path, cancel: &AtomicBool) -> Result<String,String> {
    if cancel.load(Ordering::Relaxed) { return Err("人脸检测已取消。".into()); }
    scope.identity=Some(file_identity(&scope.source).map_err(|_|"无法读取本地素材。")?);
    let times=timestamps(duration).ok_or("视频时长不足或无效。")?;
    let mut detector=face_detection::load_yunet(model).map_err(|_|"内置人脸模型缺失、校验错误或无法启动。请确认软件资源安装完整。")?;
    let samples=face_detection::sample_source_faces(&mut detector,&scope.source,&times,cancel)
        .map_err(|_| if cancel.load(Ordering::Relaxed) {"人脸检测已取消。"} else {"本机抽帧或检测失败，请重新检查素材。"})?;
    if file_identity(&scope.source).ok()!=scope.identity {
        return Err("素材文件已变化，请重新检测。".into());
    }
    Ok(report(&samples))
}

impl AiPane {
    pub(super) fn cancel_faces(&mut self) {
        if let Some(token)=self.faces_token.take() {
            token.store(true, Ordering::Relaxed);
            self.busy=false;
            self.notice.clear();
        }
    }

    pub(super) fn ask_faces(&mut self, studio: &Studio, suffix: &str) {
        self.session=None;
        self.proposal_revision=None;
        self.adoption_revision=None;
        #[cfg(windows)]
        self.discard_delivery();
        if !suffix.is_empty() {
            self.notice="请输入 /检测人脸，然后选择一条素材视频。".into();
            return;
        }
        if studio.session.is_none() { self.notice="请先打开项目。".into(); return; }
        let selected=&studio.media.selected;
        let Some(media)=studio.project().media.iter().find(|media| selected.contains(&media.id))
            .filter(|media| selected.len()==1&&media.kind==MediaKind::Video&&!media.missing&&!media.placeholder)
        else { self.notice="请在素材库选中一条可用的本地视频。".into(); return; };
        let Some(duration)=media.duration.filter(|&d|timestamps(d).is_some())
        else { self.notice="该视频时长未知或无效。".into(); return; };
        let model=match bundled_model() {
            Ok(model)=>model,
            Err(why)=>{self.notice=why;return;}
        };
        let mut scope=Scope{
            revision:studio.edit_revision(),
            timeline:studio.timeline().id.clone(),
            asset:media.id.clone(),
            source:PathBuf::from(&media.path),
            identity:None,
        };
        let token=Arc::new(AtomicBool::new(false));
        self.faces_token=Some(token.clone());
        self.busy=true;
        self.notice="正在本地检测四个采样位置 · 可取消并关闭。".into();
        let worker=token.clone();
        host::spawn_long_in_project(move || {
            let result=inspect(&mut scope,duration,&model,&worker);
            (scope,result)
        },move |studio,_,_,(scope,result)|studio.handle(Msg::Ai(AiMsg::FacesDone(token,scope,result))));
    }

    pub(super) fn finish_faces(&mut self,token:Arc<AtomicBool>,scope:Scope,result:Result<String,String>,studio:&Studio) {
        if self.faces_token.as_ref().is_none_or(|current|!Arc::ptr_eq(current,&token)) {return;}
        self.faces_token=None;
        self.busy=false;
        if !self.open||token.load(Ordering::Relaxed) {return;}
        if !scope.current(studio) {
            self.notice="工程、素材或选中项已变化，请重新检测。".into();
            return;
        }
        self.notice=result.unwrap_or_else(|why|why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_vision::faces::FaceBox;

    #[test]
    fn face_report_and_command_are_local_and_bounded() {
        assert_eq!(command(" /检测人脸 "),Some(""));
        assert_eq!(command("/检测人脸 上传"),Some("上传"));
        assert_eq!(command("检测人脸"),None);
        assert_eq!(timestamps(8.0),Some([1_000_000,3_000_000,5_000_000,7_000_000]));
        assert_eq!(timestamps(f64::NAN),None);
        assert_eq!(timestamps(0.000000001),None);
        let b=FaceBox{x:0.1,y:0.2,width:0.3,height:0.4,score:0.8};
        let text=report(&[
            FaceSample{requested_us:1_000_000,observed_us:1_033_333,boxes:vec![b;7]},
            FaceSample{requested_us:3_000_000,observed_us:3_000_000,boxes:vec![]},
        ]);
        assert!(text.contains("观察 2 个采样点，1 个有候选人脸，共 7 个候选框"));
        assert!(text.contains("实际 1.03s"));
        assert!(text.contains("x=0.100, y=0.200, 宽=0.300, 高=0.400"));
        assert_eq!(text.matches("分数").count(),5);
        assert!(text.contains("其余 2 个候选框省略"));
        assert!(text.contains("未上传画面"));
    }

    #[test]
    fn face_cancel_invalidates_token_and_clears_busy_state() {
        let mut pane=AiPane::default();
        let token=Arc::new(AtomicBool::new(false));
        pane.faces_token=Some(token.clone());
        pane.busy=true;
        pane.cancel_faces();
        assert!(token.load(Ordering::Relaxed));
        assert!(!pane.busy);
        assert!(pane.faces_token.is_none());
    }
}
