// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The AI sheet: one round of cuts, from a sentence to a chosen cut.
//!
//! The work is split where the engine's own rules put it. The round itself -
//! the prompt, the call, the parse, the copy each answer is tried on - is
//! [`concat_autoedit::Session`], which knows nothing about a window. This
//! pane runs that round on a worker (the call blocks), draws its stage, and
//! turns an adopted candidate into one [`Command::Batch`], so the edit is
//! undoable like every other and the window updates the way it always does.
//!
//! Two outcomes are drawn as what they are, not as errors: a model that
//! names the material it is missing, and a candidate whose commands changed
//! nothing. Both are ordinary answers; a person who learns to dismiss them
//! will dismiss the one that matters.

use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};

mod vision;
mod ocr;
mod faces;
mod local_director;

use concat_agent::Flavour;
use concat_autoedit::{
    Brief, Change, ChangeAction, ChangeKind, Offered, Recipe, Session, Stage, Verdict,
};
use concat_project::Command;
use slint::{ModelRc, SharedString, VecModel};

use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{AiData, AiOffer, AiRecipe};

const LOCAL_ANALYSIS_CANCELLED: &str = "本地素材分析已取消。";

/// Everything that can happen to the AI sheet.
pub enum AiMsg {
    /// Open it.
    Open,
    /// Close it.
    Close,
    /// What the person typed.
    PromptEdited(String),
    /// A house style was chosen, by name; empty clears it.
    RecipePicked(String),
    /// Ask for one round.
    Ask,
    /// Local-only selection preparation, or a separate explicit upload action.
    PrepareVision,
    VisionPrepared(Arc<AtomicBool>, Result<vision::Prepared, String>),
    VisionConsent(bool),
    VisionAsk,
    VisionCapability(bool),
    OcrDone(Arc<AtomicBool>, ocr::Scope, Result<String, String>),
    FacesDone(Arc<AtomicBool>, faces::Scope, Result<String,String>),
    /// Probe a model list or the local MCP service.
    Diagnose(bool),
    /// Show or hide the desktop model settings.
    ModelSetup(bool),
    /// Save model settings without contacting the endpoint.
    SaveModel {
        base: String,
        model: String,
        key: String,
        key_env: String,
        protocol: i32,
    },
    /// The round came back, whatever it came to.
    Asked(Box<Session>),
    /// Take the candidate at this index.
    Adopt(usize),
    /// Play the candidate's tried project without adopting it.
    Preview(usize),
    /// Save the reviewed offer into a separate full-length or 15-second project.
    SaveVersion(usize, bool),
    /// Save or load a local plain-text goal, never executable commands.
    Template(bool),
    /// Drop it.
    Discard(usize),
}

// Written by hand rather than derived: a `Session` holds an endpoint and a
// whole timeline, and the activity log only ever wants to know which kind of
// message passed - printing either of those would put a model's address and
// a project's contents in a log line.
impl std::fmt::Debug for AiMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open => "AiMsg::Open",
            Self::Close => "AiMsg::Close",
            Self::PromptEdited(_) => "AiMsg::PromptEdited",
            Self::RecipePicked(_) => "AiMsg::RecipePicked",
            Self::Ask => "AiMsg::Ask",
            Self::PrepareVision => "AiMsg::PrepareVision",
            Self::VisionPrepared(..) => "AiMsg::VisionPrepared",
            Self::VisionConsent(_) => "AiMsg::VisionConsent",
            Self::VisionAsk => "AiMsg::VisionAsk",
            Self::VisionCapability(_) => "AiMsg::VisionCapability",
            Self::OcrDone(..) => "AiMsg::OcrDone",
            Self::FacesDone(..) => "AiMsg::FacesDone",
            Self::Diagnose(_) => "AiMsg::Diagnose",
            Self::ModelSetup(_) => "AiMsg::ModelSetup",
            Self::SaveModel { .. } => "AiMsg::SaveModel",
            Self::Asked(_) => "AiMsg::Asked",
            Self::Adopt(_) => "AiMsg::Adopt",
            Self::Preview(_) => "AiMsg::Preview",
            Self::SaveVersion(..) => "AiMsg::SaveVersion",
            Self::Template(_) => "AiMsg::Template",
            Self::Discard(_) => "AiMsg::Discard",
        })
    }
}

#[derive(Default)]
pub struct AiPane {
    open: bool,
    previewing: bool,
    restore_preview_focus: bool,
    prompt: String,
    busy: bool,
    local_analysis: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    vision_token: Option<Arc<AtomicBool>>,
    ocr_token: Option<Arc<AtomicBool>>,
    faces_token: Option<Arc<AtomicBool>>,
    vision: Option<vision::Prepared>,
    vision_rows: Vec<crate::ui::AiVisionFrame>,
    vision_request: bool,
    grade_request: bool,
    vision_approved: bool,
    vision_status: String,
    vision_destination: String,
    vision_endpoint: Option<concat_agent::Endpoint>,
    vision_capability: bool,
    session: Option<Session>,
    #[cfg(windows)]
    delivered: Option<crate::codex_chat::delivery::Pending>,
    proposal_revision: Option<u64>,
    /// The house style a round is made in, when one is chosen. Kept as the
    /// recipe itself rather than its name so the prompt can be built without
    /// looking anything up again.
    recipe: Option<Recipe>,
    /// A line under the prompt that is the pane's own: why a round could not
    /// start, or which cut was taken. A round's own outcome lives in its
    /// stage.
    notice: String,
    adoption_revision: Option<u64>,
    model_checking: bool,
    model_status: String,
    model_setup_open: bool,
    model_setup_base: String,
    model_setup_model: String,
    model_setup_protocol: i32,
    model_setup_error: String,
    mcp_checking: bool,
    mcp_status: String,
}

fn local_duration_notice(ducking: bool, pauses: bool, shorts: bool) -> &'static str {
    if ducking {
        "请输入 /口播压乐 后跟 1–300 之间的目标秒数。"
    } else if pauses {
        "请输入 /口播去停顿 后跟 1–300 之间的目标秒数。"
    } else if shorts {
        "请输入 /口播拆短 后跟 5–300 之间的最长秒数。"
    } else {
        "请输入 /镜头粗剪、/参考节奏粗剪（可加逐镜）、/口播粗剪、/口播配乐、/口播空镜 或 /口播成片 后跟 1–300 之间的秒数。"
    }
}

fn is_script(prompt: &str) -> bool {
    // Malformed JSON, arrays and pasted code fences must not fall through
    // to an external endpoint either.
    prompt.trim_start().starts_with(['{', '[', '`'])
}

fn plan_error_label(message: &str, lang: &str) -> String {
    if lang == "zh-Hans"
        && let Some(code) = message.strip_prefix("model endpoint returned HTTP ")
        && matches!(code.as_bytes(), [b'1'..=b'5', b'0'..=b'9', b'0'..=b'9'])
    {
        return format!("模型服务返回 HTTP {code}。");
    }
    message.to_owned()
}

// Translate the display label only. The recipe itself also supplies the model prompt.
fn recipe_title<'a>(recipe: &'a Recipe, lang: &str) -> &'a str {
    match (lang, recipe.name.as_str()) {
        ("zh-Hans", "clean-expert") => "简洁讲解",
        ("zh-Hans", "cinematic-vlog") => "电影感日记",
        ("zh-Hans", "energetic-vlog") => "轻快日记",
        _ if recipe.title.is_empty() => &recipe.name,
        _ => &recipe.title,
    }
}

impl AiPane {
    /// The pane's state, as Slint reads it.
    pub fn data(&self, revision: u64, project: &concat_project::Project) -> AiData {
        let material_status = if !self.open {
            String::new()
        } else if matches!(self.prompt.trim(), "/技能" | "/skills") {
            let chinese = crate::i18n::current() == "zh-Hans";
            concat_autoedit::local_skills::SKILLS.iter()
                .map(|s| if chinese { s.zh } else { s.en }).collect::<Vec<_>>().join(" · ")
        } else if faces::command(&self.prompt).is_some() {
            "本地人脸候选检测 · 选中一条视频 · 四个采样点 · 不识别身份".into()
        } else if ocr::command(&self.prompt).is_some() {
            "本地画面文字识别 · 选一条素材库视频 · 抽取四帧 · 仅显示文字证据，不修改工程".into()
        } else if matches!(self.prompt.trim(), "/一键调色" | crate::grading::MATCH_PROMPT) {
            "输入 /一键调色 本地 · 同轨选两段视频 · 前段作参考，后段为目标".into()
        } else if self.prompt.trim().starts_with("/本地主题成片") {
            "本地主题成片 · 输入 /本地主题成片 30 关键词，或 /本地主题成片 画音 30 关键词 · 画音模式额外筛查画面 · 不上传素材".into()
        } else if self.prompt.trim().starts_with("/语义导演") {
            "本地语义导演 · 输入 /语义导演 目标描述 · 按画面/音频/字幕证据选段、贴节拍加转场 · 不上传素材".into()
        } else if self.prompt.trim().starts_with("/参考片学习") {
            "本地参考片学习 · 输入 /参考片学习 30 · 按参考节奏与镜头分布复作自有素材 · 不复制参考画面声音".into()
        } else if self.prompt.trim().starts_with("/参考风格粗剪") {
            "本地参考风格粗剪 · 按整体采样选自有素材；加 配色（例 /参考风格粗剪 配色 30）可逐段采用参考 SDR 中点曲线".into()
        } else if self.prompt.trim().starts_with("/口播压乐") {
            "本地口播压乐 · 选一首音乐 · 检测实际语音 · 仅调整底乐音量曲线".into()
        } else if self.prompt.trim().starts_with("/口播去停顿") {
            "本地口播去停顿 · 已分析词级时间 + 实际音频 · 保留完整文字与原声".into()
        } else if self.prompt.trim().starts_with("/口播拆短") {
            "本地口播拆短 · 完整口播段落 · 每条最长 5–300 秒 · 最多十条新时间线".into()
        } else if self.prompt.trim().starts_with("/口播成片") {
            "本地口播成片 · 原声和字幕 · 可选一条已分析空镜和一首已分析音乐，未选则只剪口播".into()
        } else if self.prompt.trim().starts_with("/口播空镜") {
            "本地口播空镜 · 保留原声 · 使用选中的空镜".into()
        } else if self.prompt.trim().starts_with("/口播配乐") {
            "本地口播配乐 · 保留原声 · 使用选中的音乐".into()
        } else if self.prompt.trim().starts_with("/口播粗剪") {
            "本地口播粗剪 · 保留原声 · 识别字幕".into()
        } else if self.prompt.trim().starts_with("/参考节奏粗剪") {
            "本地参考节奏粗剪 · 仅切镜节奏 · 静音 · 新建时间线".into()
        } else if self.prompt.trim().starts_with("/镜头粗剪") {
            "本地画面粗剪 · 静音 · 新建时间线".into()
        } else if is_script(&self.prompt) {
            t("ai.scriptMode")
        } else if self.prompt.trim().is_empty() {
            format!("{} · {}", t("ai.scriptHint"), if crate::i18n::current() == "zh-Hans" { "输入 /技能 查看技能，/我的技能 管理本地技能，/风格 管理个人风格" } else { "Type /skills for editing skills or /styles for personal styles" })
        } else if concat_autoedit::has_local_text(project) {
            t("ai.currentTimelineMaterial")
        } else {
            t("ai.localCaptionsNeeded")
        };
        let mut stage = 0;
        let mut status = if self
            .adoption_revision
            .is_none_or(|adopted| adopted == revision)
        {
            self.notice.clone()
        } else {
            String::new()
        };
        let lang = crate::i18n::current();
        let mut offers = Vec::new();
        if let Some(session) = &self.session {
            match session.stage() {
                Stage::Ready(list) => {
                    stage = 1;
                    let expired = self.proposal_revision != Some(revision);
                    if expired {
                        status = t("ai.proposalExpired");
                    }
                    offers = list
                        .iter()
                        .map(|item| {
                            let mut offer = offer_of(item);
                            offer.adoptable &= !expired;
                            offer
                        })
                        .collect();
                }
                Stage::Blocked(gap) => {
                    stage = 2;
                    status = gap.clone();
                }
                Stage::Failed(why) => {
                    stage = 3;
                    status = if why == concat_autoedit::director::INVALID_PLAN_NOTICE {
                        t("ai.invalidPlanRetry")
                    } else if why == concat_autoedit::session::INVALID_SCRIPT {
                        t("ai.scriptInvalid")
                    } else {
                        plan_error_label(why, &lang)
                    };
                }
                Stage::Idle => {}
            }
        }
        let mut recipe_list = Recipe::builtin();
        if let Some(recipe) = &self.recipe {
            if !recipe_list.iter().any(|item| item.name == recipe.name) {
                recipe_list.push(recipe.clone());
            }
        }
        let recipes = recipe_list
            .into_iter()
            .map(|one| AiRecipe {
                name: one.name.as_str().into(),
                title: recipe_title(&one, &lang).into(),
            })
            .collect::<Vec<_>>();
        AiData {
            open: self.open,
            previewing: self.previewing,
            restore_preview_focus: self.restore_preview_focus,
            prompt: self.prompt.as_str().into(),
            material_status: material_status.into(),
            style: self
                .recipe
                .as_ref()
                .map(|one| SharedString::from(recipe_title(one, &lang)))
                .unwrap_or_default(),
            recipes: ModelRc::new(VecModel::from(recipes)),
            recipe: self
                .recipe
                .as_ref()
                .map(|one| SharedString::from(one.name.as_str()))
                .unwrap_or_default(),
            busy: self.busy,
            local_analysis: self.local_analysis.is_some() || self.ocr_token.is_some() || self.faces_token.is_some(),
            vision_preparing: self.vision_token.is_some(),
            vision_destination: self.vision_destination.as_str().into(),
            vision_capability: self.vision_capability,
            vision_approved: self.vision_approved,
            vision_status: self.vision_status.as_str().into(),
            vision_frames: ModelRc::new(VecModel::from(
                self.vision.as_ref().filter(|prepared| prepared.revision == revision)
                    .map(|_| self.vision_rows.clone()).unwrap_or_default()
            )),
            model_checking: self.model_checking,
            model_status: self.model_status.as_str().into(),
            model_setup_open: self.model_setup_open,
            model_setup_base: self.model_setup_base.as_str().into(),
            model_setup_model: self.model_setup_model.as_str().into(),
            model_setup_protocol: self.model_setup_protocol,
            model_setup_error: self.model_setup_error.as_str().into(),
            model_setup_secure_key: cfg!(windows),
            mcp_checking: self.mcp_checking,
            mcp_status: self.mcp_status.as_str().into(),
            stage,
            status: status.as_str().into(),
            offers: ModelRc::new(VecModel::from(offers)),
        }
    }

    #[cfg(windows)]
    pub(crate) fn leave_delivery(&mut self, studio: &mut Studio) -> bool {
        if self.delivered.take().is_none() {
            return false;
        }
        if let Some(source) = studio.source.as_mut().filter(|s| s.return_to_ai) {
            source.return_to_ai = false;
            studio.close_source();
        }
        self.session = None;
        self.proposal_revision = None;
        self.open = false;
        self.previewing = false;
        self.notice.clear();
        true
    }

    #[cfg(windows)]
    pub(crate) fn deliver(
        &mut self,
        studio: &mut Studio,
        pending: crate::codex_chat::delivery::Pending,
        session: Session,
    ) -> Result<String, &'static str> {
        if self.busy {
            return Err("AI 剪辑正在处理其他方案，请稍后重试");
        }
        self.leave_delivery(studio);
        self.clear_vision();
        let comparing = pending.comparing();
        let label = pending.label();
        self.prompt = pending.goal.clone();
        self.notice = label.clone();
        self.adoption_revision = None;
        self.proposal_revision = Some(studio.edit_revision());
        self.session = Some(session);
        self.delivered = Some(pending);
        // Tracking owns the monitor until the user leaves its preview and sheet.
        if studio.track.open || studio.source.as_ref().is_some_and(|s| s.return_to_tracking) {
            self.open = false;
            self.previewing = false;
            self.restore_preview_focus = false;
            let waiting = format!("{} → {} · {label}", t("titleBar.file"), t("studio.askForCut"));
            studio.notify(&waiting, false);
            return Ok(waiting);
        }
        self.open = true;
        if !comparing {
            self.preview(0, studio);
        }
        Ok(label)
    }

    #[cfg(windows)]
    fn discard_delivery(&mut self) {
        if let Some(pending) = self.delivered.take() {
            crate::codex_chat::activity::script(
                &pending,
                "script/discarded",
                "已放弃剪辑脚本".into(),
                None,
            );
        }
    }

    #[cfg(windows)]
    fn current_delivery(&mut self, studio: &Studio) -> bool {
        let Some(pending) = &self.delivered else {
            return true;
        };
        if let Err(why) = pending.check(studio).and_then(|_| {
            if self.proposal_revision == Some(studio.edit_revision()) {
                Ok(())
            } else {
                Err("工程修订不匹配，请重新生成脚本")
            }
        }) {
            self.notice = why.into();
            self.proposal_revision = None;
            self.session = None;
            crate::codex_chat::delivery::failed(why);
            return false;
        }
        true
    }

    /// Handles one message.
    pub fn update(&mut self, msg: AiMsg, studio: &mut Studio) {
        match msg {
            AiMsg::Open => {
                if let Some(source) = studio.source.as_mut().filter(|source| source.return_to_ai) {
                    source.return_to_ai = false;
                    studio.close_source();
                    self.return_from_preview();
                    return;
                }
                self.open_dialog();
                self.refresh_vision_destination();
            }
            AiMsg::Close => self.close_dialog(),
            AiMsg::PromptEdited(text) => {
                if self.prompt != text {
                    self.cancel_faces();
                    self.cancel_ocr();
                    self.vision_approved = false;
                    if ocr::command(&self.prompt).is_some() || faces::command(&self.prompt).is_some() { self.notice.clear(); }
                }
                #[cfg(windows)]
                if self.prompt != text && self.delivered.is_some() {
                    self.discard_delivery();
                    self.session = None;
                    self.proposal_revision = None;
                    self.notice.clear();
                }
                self.invalidate_round_for_prompt_edit(&text);
                self.prompt = text;
            }
            AiMsg::RecipePicked(name) => {
                self.vision_approved = false;
                self.recipe = if name.is_empty() {
                    None
                } else {
                    Recipe::builtin().into_iter().find(|one| one.name == name)
                };
            }
            AiMsg::Ask => { self.clear_vision(); self.ask(studio); }
            AiMsg::OcrDone(token, scope, result) => self.finish_ocr(token, scope, result, studio),
            AiMsg::FacesDone(token, scope, result) => self.finish_faces(token, scope, result, studio),
            AiMsg::PrepareVision => self.prepare_vision(studio),
            AiMsg::VisionPrepared(token, result) => {
                if self.vision_token.as_ref().is_none_or(|current| !Arc::ptr_eq(current,&token)) { return; }
                self.vision_token = None;
                if !self.open { return; }
                match result {
                    Ok(prepared) if self.vision_endpoint_for(&prepared, studio).is_some() => {
                        self.vision_rows = prepared.preview_rows();
                        self.vision = Some(prepared);
                        self.vision_approved = false;
                        self.vision_status = "已在本机准备预览，尚未发送任何图像。".into();
                    }
                    Ok(_) => self.vision_status = "工程、选择或模型已变化，请重新准备。".into(),
                    Err(_) => self.vision_status = "无法准备所选素材的画面，请重新选择有效视频。".into(),
                }
            }
            AiMsg::VisionConsent(on) => {
                self.vision_approved = on && self.vision.as_ref().is_some_and(|prepared|
                    self.vision_endpoint_for(prepared, studio).is_some());
            }
            AiMsg::VisionAsk => self.ask_vision(studio),
            AiMsg::VisionCapability(on) => {
                if self.busy { return; }
                self.clear_vision();
                if let Some(endpoint) = active_model().filter(|endpoint| self.vision_endpoint.as_ref()
                    .is_some_and(|shown| shown.same_image_endpoint(endpoint))) {
                    if concat_agent::Config::set_desktop_image_capability(&endpoint,on).is_err() {
                        self.vision_status = "模型地址或配置发生变化，无法保存图像能力。".into();
                    }
                } else {
                    self.vision_status = "当前模型已变化，请重新确认图像能力。".into();
                }
                self.refresh_vision_destination();
            }
            AiMsg::Diagnose(model) => self.diagnose(model),
            AiMsg::ModelSetup(open) => self.model_setup(open),
            AiMsg::SaveModel { base, model, key, key_env, protocol } => {
                self.save_model(&base, &model, &key, &key_env, protocol);
            }
            AiMsg::Asked(session) => {
                self.grade_request = false;
                if std::mem::take(&mut self.vision_request) {
                    self.vision_status = "本次图片共享授权已结束，下次需重新预览并确认。".into();
                }
                self.busy = false;
                self.session = Some(*session);
            }
            AiMsg::Adopt(index) => self.adopt(index, studio),
            AiMsg::Preview(index) => self.preview(index, studio),
            AiMsg::SaveVersion(index, short) => self.save_version(index, short, studio),
            AiMsg::Template(save) => self.template(save),
            AiMsg::Discard(index) => {
                let Some(session) = &mut self.session else { return };
                if session.discard(index).is_err() { return; }
                #[cfg(windows)]
                if let Some(pending) = &mut self.delivered {
                    if pending.keep_other(index) {
                        self.notice = pending.label();
                        crate::codex_chat::activity::script(
                            pending, "script/received", self.notice.clone(), None,
                        );
                    } else {
                        self.discard_delivery();
                        self.notice.clear();
                    }
                }
            }
        }
    }

    fn invalidate_round_for_prompt_edit(&mut self, text: &str) {
        if self.prompt != text
            && (self.session.is_some() || is_script(&self.prompt) || is_script(text))
        {
            self.session = None;
            self.proposal_revision = None;
            self.notice.clear();
        }
    }

    fn open_dialog(&mut self) {
        self.open = true;
        self.previewing = false;
        self.restore_preview_focus = false;
        self.adoption_revision = None;
        if self.notice != LOCAL_ANALYSIS_CANCELLED {
            self.notice.clear();
        }
    }

    fn finish_cancelled_local_analysis(&mut self) {
        self.busy = false;
        self.session = None;
        self.proposal_revision = None;
        self.notice = LOCAL_ANALYSIS_CANCELLED.into();
    }

    fn owns_local_analysis(&self, token: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> bool {
        self.local_analysis.as_ref().is_some_and(|active| std::sync::Arc::ptr_eq(active, token))
    }

    /// Project release drops later UI delivery, so clear the local pane now.
    pub(crate) fn release_local_analysis(&mut self) {
        self.cancel_faces();
        self.cancel_ocr();
        self.clear_vision();
        if self.vision_request || self.grade_request {
            self.vision_request = false;
            self.grade_request = false;
            self.adoption_revision = None;
            self.notice.clear();
            self.busy = false;
            self.session = None;
            self.proposal_revision = None;
        }
        if let Some(cancel) = self.local_analysis.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.busy = false;
            self.session = None;
            self.proposal_revision = None;
            self.adoption_revision = None;
            self.notice.clear();
        }
    }

    /// Local deterministic director and reference remake. Both build a
    /// separate candidate from already-computed caches: no endpoint, no upload.
    fn local_director_command(&mut self, studio: &mut Studio) {
        let text = self.prompt.trim();
        let semantic = text.starts_with("/语义导演");
        let rest = if semantic {
            text.strip_prefix("/语义导演").unwrap_or("").trim()
        } else {
            text.strip_prefix("/参考片学习").unwrap_or("").trim()
        }.to_owned();
        let Some(path) = studio.session.as_ref().map(|one| one.path().to_owned()) else {
            self.adoption_revision = None;
            self.notice = t("ai.noProject");
            return;
        };
        studio.flush_commit();
        if studio.has_unsaved_edits() {
            self.adoption_revision = None;
            self.notice = t("ai.saveBeforeAsk");
            return;
        }
        let project = studio.project().clone();
        let dirs = studio.host.dirs.clone();
        let recipe = self.recipe.clone();
        self.session = None;
        self.proposal_revision = Some(studio.edit_revision());
        self.busy = true;
        self.adoption_revision = None;
        self.notice = "本地证据计算中 · 不上传素材".into();
        let then_path = path.clone();
        crate::host::spawn_long_in_project(
            move || {
                let folder = Path::new(&path);
                let candidate = if semantic {
                    let cues = crate::material_audio::indexed_dialogue_cues(folder, &project.media, &dirs);
                    let goal = if rest.is_empty() {
                        "按本地画面、音频与字幕证据组织完整叙事".to_owned()
                    } else {
                        rest.to_owned()
                    };
                    let evidence = local_director::semantic_evidence(&project, folder, &cues, &goal)?;
                    let plan = concat_autoedit::multimodal_director::plan(&project, &evidence, recipe.as_ref())?;
                    plan.candidate
                } else {
                    let (profile, sources, beats) = local_director::remake_inputs(&project, folder)?;
                    let mut words = rest.split_whitespace();
                    let target = words.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(30.0);
                    let transition = words.collect::<Vec<_>>().join(" ");
                    let options = concat_autoedit::reference_remake::RemakeOptions {
                        target_seconds: target,
                        transition: (!transition.is_empty()).then_some(transition),
                        recipe,
                        beats,
                    };
                    let report = concat_autoedit::reference_remake::remake(&profile, &project, &sources, &options)?;
                    report.candidate
                };
                Ok::<_, String>(candidate)
            },
            move |studio, _, _, result| {
                let session = Session::local_rough_cut(Path::new(&then_path), result);
                studio.handle(crate::panes::Msg::Ai(AiMsg::Asked(Box::new(session))));
            },
        );
    }

    /// Starts one round on a worker: the call blocks for as long as the
    /// endpoint takes.
    fn ask(&mut self, studio: &mut Studio) {
        if self.busy {
            return;
        }
        if self.prompt.trim().is_empty() {
            self.adoption_revision = None;
            self.notice = t("ai.emptyPrompt");
            return;
        }
        if let Some(suffix) = faces::command(&self.prompt).map(str::to_owned) {
            self.ask_faces(studio, &suffix);
            return;
        }
        if let Some(language) = ocr::command(&self.prompt).map(str::to_owned) {
            self.ask_ocr(studio, &language);
            return;
        }
        if self.user_skill_command(&studio.host.dirs.config) { return; }
        if self.user_recipe_command(&studio.host.dirs.config) {
            return;
        }
        if matches!(self.prompt.trim(), "/技能" | "/skills") {
            return;
        }
        if self.prompt.trim().starts_with("/语义导演")
            || self.prompt.trim().starts_with("/参考片学习")
        {
            self.local_director_command(studio);
            return;
        }
        let Some(path) = studio.session.as_ref().map(|one| one.path().to_owned()) else {
            self.adoption_revision = None;
            self.notice = t("ai.noProject");
            return;
        };
        studio.flush_commit();
        if studio.has_unsaved_edits() {
            self.adoption_revision = None;
            self.notice = t("ai.saveBeforeAsk");
            return;
        }
        if self.prompt.trim() == crate::grading::MATCH_PROMPT {
            self.session = None;
            self.adoption_revision = None;
            let ids = studio.selection.clone();
            if ids.iter().any(|id| studio.clip(id).is_some_and(|clip| studio.locked(&clip.track_id))) {
                self.notice = "请先解锁所选视频轨道。".into();
                return;
            }
            let project = studio.project().clone();
            self.proposal_revision = Some(studio.edit_revision());
            self.busy = true;
            self.grade_request = true;
            self.notice.clear();
            crate::host::spawn_long_in_project(
                move || Box::new(Session::local_rough_cut(
                    Path::new(&path), crate::grading::shot_match(&project, &ids),
                )),
                |studio, _, _, session| studio.handle(crate::panes::Msg::Ai(AiMsg::Asked(session))),
            );
            return;
        }
        let local_topic = self.prompt.trim().starts_with("/本地主题成片");
        let local_duck = self.prompt.trim().starts_with("/口播压乐");
        let local_music = self.prompt.trim().starts_with("/口播配乐") || local_duck;
        let local_b_roll = self.prompt.trim().starts_with("/口播空镜");
        let local_full = self.prompt.trim().starts_with("/口播成片") || local_duck || local_topic;
        let local_shorts = self.prompt.trim().starts_with("/口播拆短");
        let local_pauses = self.prompt.trim().starts_with("/口播去停顿");
        let local_dialogue = self.prompt.trim().starts_with("/口播粗剪") || local_music || local_b_roll || local_full || local_shorts || local_pauses;
        let reference_tone = self.prompt.trim().starts_with("/参考风格粗剪");
        let local_reference = self.prompt.trim().starts_with("/参考节奏粗剪") || reference_tone;
        if let Some(seconds) = self.prompt.trim().strip_prefix("/镜头粗剪")
            .or_else(|| self.prompt.trim().strip_prefix("/参考节奏粗剪"))
            .or_else(|| self.prompt.trim().strip_prefix("/参考风格粗剪"))
            .or_else(|| self.prompt.trim().strip_prefix("/本地主题成片"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播粗剪"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播配乐"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播压乐"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播空镜"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播成片"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播拆短"))
            .or_else(|| self.prompt.trim().strip_prefix("/口播去停顿"))
        {
            let grade_reference = reference_tone && seconds.trim().starts_with("配色");
            let rhythm_pattern = local_reference && !reference_tone && seconds.trim().starts_with("逐镜");
            let seconds = if grade_reference {
                seconds.trim().strip_prefix("配色").unwrap()
            } else if rhythm_pattern {
                seconds.trim().strip_prefix("逐镜").unwrap()
            } else { seconds };
            let visual_topic = local_topic && seconds.trim().strip_prefix("画音")
                .is_some_and(|suffix| suffix.starts_with(char::is_whitespace));
            let seconds = if visual_topic { seconds.trim().strip_prefix("画音").unwrap() } else { seconds };
            let (duration_text, topic) = if local_topic {
                let Some((duration, topic)) = seconds.trim().split_once(char::is_whitespace) else {
                    self.notice = "请输入 /本地主题成片 30 关键词，或 /本地主题成片 画音 30 关键词。".into();
                    self.adoption_revision = None;
                    return;
                };
                let topic = topic.trim();
                if topic.is_empty() || topic.chars().count() > 100 || topic.chars().any(char::is_control) {
                    self.notice = "请输入 1–100 字的主题关键词。".into();
                    self.adoption_revision = None;
                    return;
                }
                (duration, Some(topic.to_owned()))
            } else { (seconds, None) };
            let target = if duration_text.trim().is_empty() {
                Some(30.0)
            } else {
                duration_text.trim().parse::<f64>().ok()
            };
            let minimum = if local_shorts { 5.0 } else { 1.0 };
            let Some(target) = target.filter(|v| (minimum..=300.0).contains(v)) else {
                self.notice = if local_topic {
                    "请输入 /本地主题成片 后跟 1–300 之间的秒数及关键词。"
                } else if reference_tone {
                    "请输入 /参考风格粗剪 30 或 /参考风格粗剪 配色 30（配色最多12个片段）。"
                } else { local_duration_notice(local_duck, local_pauses, local_shorts) }.into();
                self.adoption_revision = None;
                return;
            };
            let reference = if local_reference {
                let Some(reference) = crate::openfilm::reference_compare::local_reference() else {
                    self.notice = "请先在当前工程分析完整参考片。".into();
                    self.adoption_revision = None;
                    return;
                };
                Some(reference)
            } else { None };
            let project = studio.project().clone();
            if local_full && studio.media.selected.iter().any(|id| {
                !project.media_by_id(id).is_some_and(|item| {
                    !item.missing && !item.placeholder
                        && matches!(item.kind, concat_project::model::MediaKind::Audio | concat_project::model::MediaKind::Video)
                })
            }) {
                self.notice = "口播成片只能选可用的音乐或空镜视频，请取消其他素材的选择。".into();
                self.adoption_revision = None;
                return;
            }
            let music = if local_music || local_full {
                let mut selected = project.media.iter().filter(|item| {
                    studio.media.selected.contains(&item.id) && item.kind == concat_project::model::MediaKind::Audio
                });
                let item = selected.next();
                if local_music && item.is_none() {
                    self.notice = "请先在素材库选中一首已分析的音乐。".into();
                    self.adoption_revision = None;
                    return;
                }
                if selected.next().is_some() {
                    self.notice = "一次请选择一首背景音乐。".into();
                    self.adoption_revision = None;
                    return;
                }
                item.map(|item| (*item).clone())
            } else { None };
            let b_roll = if local_b_roll || local_full {
                let mut selected = project.media.iter().filter(|item| {
                    studio.media.selected.contains(&item.id) && item.kind == concat_project::model::MediaKind::Video
                });
                let item = selected.next();
                if local_b_roll && item.is_none() {
                    self.notice = "请在素材库选中一条已分析的空镜视频。".into();
                    self.adoption_revision = None;
                    return;
                }
                if selected.next().is_some() {
                    self.notice = "一次请选择一条空镜视频。".into();
                    self.adoption_revision = None;
                    return;
                }
                item.map(|item| (item.id.clone(), item.path.clone()))
            } else { None };
            if local_full && music.as_ref().zip(b_roll.as_ref()).is_some_and(|(music, (_, path))| &music.path == path) {
                self.notice = "空镜与配乐必须来自不同的源文件。".into();
                self.adoption_revision = None;
                return;
            }
            let preparation = if local_full {
                if studio.media.analysis_cancel.is_some() || studio.captions.running {
                    self.notice = "已有素材或字幕分析任务，请等待或取消后重试。".into();
                    self.adoption_revision = None;
                    return;
                }
                let jobs = match crate::material_audio::dialogue_analysis_jobs(
                    &project, b_roll.as_ref().map(|(id, _)| id.as_str()),
                    music.as_ref().map(|item| item.id.as_str()),
                ) {
                    Ok(jobs) => jobs,
                    Err(why) => { self.adoption_revision = None; self.notice = why; return; }
                };
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                studio.media.begin_batch(cancel.clone());
                studio.media.analysis_status = format!("0/{}", jobs.len());
                self.local_analysis = Some(cancel.clone());
                Some((jobs, cancel, studio.host.transcriber.clone(), studio.prefs.transcriber_model.clone(),
                    studio.prefs.caption_language.clone(), crate::host::project_epoch()))
            } else { None };
            let pause_work = if local_pauses {
                if studio.media.analysis_cancel.is_some() || studio.captions.running {
                    self.notice = "已有素材或字幕分析任务，请等待或取消后重试。".into();
                    self.adoption_revision = None;
                    return;
                }
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                studio.media.begin_batch(cancel.clone());
                studio.media.analysis_status = "检查词间停顿".into();
                self.local_analysis = Some(cancel.clone());
                Some((cancel,crate::host::project_epoch()))
            } else { None };
            let duck_token = local_duck.then(||preparation.as_ref().map(|(_,token,_,_,_,_)|token.clone())).flatten();
            let visual_token = visual_topic.then(||preparation.as_ref().map(|(_,token,_,_,_,_)|token.clone())).flatten();
            let completion = preparation.as_ref().map(|(_, token, _, _, _, _)| token.clone())
                .or_else(||pause_work.as_ref().map(|(token,_)|token.clone()));
            let dirs = studio.host.dirs.clone();
            self.session = None;
            self.proposal_revision = Some(studio.edit_revision());
            self.busy = true;
            self.adoption_revision = None;
            self.notice.clear();
            if let Some((jobs, _, _, _, _, _)) = &preparation {
                self.notice = format!("本地素材分析 0/{} · 可取消并关闭", jobs.len());
            } else if pause_work.is_some() {
                self.notice = "检查词间停顿 · 可取消并关闭".into();
            }
            crate::host::spawn_long_in_project(
                move || {
                    let mut prepared_voice_ids = None;
                    if let Some((jobs, token, transcriber, model, language, epoch)) = preparation {
                        prepared_voice_ids = Some(jobs.iter().filter(|job| !job.visual
                            && job.item.kind == concat_project::model::MediaKind::Video)
                            .map(|job| job.item.id.clone()).collect::<Vec<_>>());
                        let result = crate::material_audio::prepare_dialogue_analysis(
                            Path::new(&path), &jobs, &dirs, &transcriber, model.as_deref(),
                            language, &token, |done, total, name, cached| {
                                let status = format!("本地素材分析 {done}/{total} · {name} · {}",
                                    if cached { "复用缓存" } else { "分析中" });
                                let progress_token = token.clone();
                                crate::host::on_ui_in_project(epoch, move |studio, _, _| {
                                    if studio.ai.owns_local_analysis(&progress_token)
                                        && !progress_token.load(std::sync::atomic::Ordering::Relaxed) {
                                        studio.media.analysis_status = status.clone();
                                        studio.ai.notice = status;
                                    }
                                });
                            },
                        );
                        if let Err(why) = result {
                            return Box::new(Session::local_rough_cut(Path::new(&path), Err(why)));
                        }
                    }
                    if local_dialogue {
                        let mut cues = crate::material_audio::indexed_dialogue_cues(Path::new(&path), &project.media, &dirs);
                        if let Some(ids) = prepared_voice_ids {
                            cues.retain(|cue| ids.contains(&cue.media_id));
                        }
                        if let Some((_, selected_path)) = &b_roll {
                            cues.retain(|cue| project.media_by_id(&cue.media_id)
                                .is_some_and(|item| &item.path != selected_path));
                        }
                        if let Some((token,epoch))=pause_work {
                            let mut checked=0;
                            let candidate=concat_autoedit::highlights::indexed_dialogue_pause_cut(&project,&cues,target,|cue|{
                                use std::sync::atomic::Ordering;
                                if token.load(Ordering::Relaxed) {return Err("停顿检查已取消".into());}
                                let item=project.media_by_id(&cue.media_id).ok_or("素材不可用")?;
                                let source=Path::new(&item.path);
                                let probe=concat_host::material_index::cached_probe(Path::new(&path),&item.id,source)
                                    .ok_or("素材分析已过期，请重新分析")?;
                                checked+=1;
                                let status=format!("检查词间停顿 {checked} · {}",item.name);
                                let progress_token=token.clone();
                                crate::host::on_ui_in_project(epoch,move |studio,_,_| {
                                    if studio.ai.owns_local_analysis(&progress_token) && !progress_token.load(Ordering::Relaxed) {
                                        studio.media.analysis_status=status.clone();
                                        studio.ai.notice=status;
                                    }
                                });
                                let spans=concat_speech::pauses::detect_with_margin(&dirs,&item.path,cue.start,
                                    cue.end-cue.start,Some(cue.audio_stream),1.0,0.15)?;
                                if token.load(Ordering::Relaxed) {return Err("停顿检查已取消".into());}
                                let current=concat_host::material_index::cached_probe(Path::new(&path),&item.id,source)
                                    .ok_or("素材在停顿检测时变化，请重新分析")?;
                                if current.identity!=probe.identity || current.source_sha256!=probe.source_sha256 {
                                    return Err("素材在停顿检测时变化，请重新分析".into());
                                }
                                Ok(spans.into_iter().map(|(start,end)|(cue.start+start,cue.start+end)).collect())
                            });
                            return Box::new(Session::local_rough_cut(Path::new(&path),candidate));
                        }
                        if local_shorts {
                            let candidate = concat_autoedit::highlights::indexed_dialogue_shorts(&project, &cues, target);
                            return Box::new(Session::local_rough_cut(Path::new(&path), candidate));
                        }
                        let visual_screened = if visual_topic {
                            let result = visual_token.as_ref().ok_or_else(|| "画音分析任务已失效".to_owned())
                                .and_then(|token| crate::material_audio::filter_visual_topic_cues(
                                    Path::new(&path), &project.media, &mut cues,
                                    topic.as_deref().unwrap_or_default(), token,
                                ));
                            match result {
                                Ok(counts) => Some(counts),
                                Err(why) => return Box::new(Session::local_rough_cut(Path::new(&path), Err(why))),
                            }
                        } else { None };
                        let candidate = if let Some(topic) = topic.as_deref() {
                            concat_autoedit::highlights::indexed_topic_dialogue_cut(&project,&cues,target,topic)
                        } else {
                            concat_autoedit::highlights::indexed_dialogue_cut(&project,&cues,target)
                        }.and_then(|mut candidate| {
                                if let Some((selected_id, _)) = b_roll {
                                    let mut evidence = concat_autoedit::active_material(&project);
                                    let clips: Vec<_> = project.active().clips.iter().map(|clip| clip.as_ref()).collect();
                                    concat_host::material_index::attach_director_evidence(
                                        Path::new(&path), &project.media, &clips, &mut evidence,
                                    );
                                    candidate = concat_autoedit::highlights::add_dialogue_b_roll(
                                        &project, &evidence, candidate, &selected_id,
                                    )?;
                                }
                                let Some(item) = music else { return Ok(candidate); };
                                let (audio,speech) = crate::material_audio::cached_music_bed(Path::new(&path),&item,&dirs)?;
                                let media = concat_autoedit::highlights::media(&project,&item.id)?;
                                let analysis = concat_autoedit::music_bed::MusicAnalysis {
                                    media_id: &item.id, stream:speech.stream,
                                    duration_us:audio.duration_us.ok_or("无法确认音乐时长。")?,
                                    integrated_lufs:audio.integrated_lufs.ok_or("无法确认音乐响度。")?,
                                    bpm:audio.bpm, speech_detected:!speech.segments.is_empty()
                                };
                                let candidate=concat_autoedit::music_bed::add_music_bed(&project,candidate,media,analysis)?;
                                if !local_duck {return Ok(candidate);}
                                let token=duck_token.as_ref().ok_or("压乐任务已失效")?;
                                concat_autoedit::music_bed::add_verified_speech_ducking(candidate, |voice|
                                    crate::material_audio::detect_verified_voice_activity(
                                        Path::new(&path), &project, &dirs, voice, token,
                                    )
                                )
                            })
                            .map(|mut candidate| {
                                if let Some((matched, accepted)) = visual_screened {
                                    candidate.title = "本地画音主题成片".into();
                                    candidate.rationale.push_str(&format!(" 原声主题匹配 {matched} 条，其中 {accepted} 条具有连续采样覆盖且未命中暗画面、亮度或静止候选区间；保留完整语句，画面内容仍需预演核对。"));
                                }
                                if local_full && !local_duck && !local_topic {
                                    candidate.title = "本地口播成片".into();
                                    candidate.rationale.push_str("请预演核对选镜、原声、字幕及选配素材后一次采用。");
                                }
                                candidate
                            });
                        return Box::new(Session::local_rough_cut(Path::new(&path), candidate));
                    }
                    let mut evidence = concat_autoedit::active_material(&project);
                    let clips: Vec<_> = project.active().clips.iter().map(|clip| clip.as_ref()).collect();
                    concat_host::material_index::attach_director_evidence(
                        Path::new(&path), &project.media, &clips, &mut evidence,
                    );
                    let candidate = if let Some(reference) = reference {
                        reference.rough_cut(Path::new(&path), &project, evidence, target, reference_tone, grade_reference, rhythm_pattern)
                    } else {
                        concat_autoedit::highlights::indexed_rough_cut(&project, &evidence, target)
                    };
                    Box::new(Session::local_rough_cut(Path::new(&path), candidate))
                },
                move |studio, _, _, session| {
                    if let Some(token) = completion {
                        if !studio.ai.owns_local_analysis(&token) { return; }
                        let owns_batch = studio.media.analysis_cancel.as_ref()
                            .is_some_and(|active| std::sync::Arc::ptr_eq(active, &token));
                        let cancelled = token.load(std::sync::atomic::Ordering::Relaxed) || !owns_batch;
                        studio.ai.local_analysis = None;
                        if owns_batch {
                            studio.media.analysis_cancel = None;
                            studio.media.analysis_status = if cancelled { "已取消".into() } else { "口播分析已结束".into() };
                        }
                        if cancelled {
                            studio.ai.finish_cancelled_local_analysis();
                            return;
                        }
                        studio.ai.notice.clear();
                    }
                    studio.handle(crate::panes::Msg::Ai(AiMsg::Asked(session)));
                },
            );
            return;
        }        let mut context = None;
        let mut session = if is_script(&self.prompt) {
            let text = self.prompt.trim();
            let json = text
                .strip_prefix("```json")
                .and_then(|body| body.strip_suffix("```"))
                .unwrap_or(text);
            Session::script(json.to_owned())
        } else {
            let Some(endpoint) = active_model() else {
                self.adoption_revision = None;
                self.notice = t("ai.noEndpoint");
                return;
            };
            let Ok(timeline) =
                concat_autoedit::active_material_of(Path::new(&path), &studio.timeline().id)
            else {
                self.adoption_revision = None;
                self.notice = t("ai.noProject");
                return;
            };
            let user_skill_guidance = match concat_autoedit::user_skills::guidance(&studio.host.dirs.config,&self.prompt) {
                Ok(value) => value,
                Err(_) => {
                    self.adoption_revision = None;
                    self.notice = "无法读取本地技能库，请检查后重试。".into();
                    return;
                }
            };
            let brief = Brief {
                user_skill_guidance,
                goal: self.prompt.clone(),
                recipe: self.recipe.clone(),
                ..Brief::default()
            };
            let reference = concat_autoedit::local_skills::parse(&self.prompt)
                .filter(|request| request.skill.zh == "/参考片学习")
                .and_then(|_| crate::openfilm::reference_compare::current_profile());
            context = Some((timeline.clone(), studio.project().media.clone(), studio.timeline().clips.clone(),reference));
            Session::new(endpoint, brief, timeline)
        };
        self.session = None;
        self.proposal_revision = Some(studio.edit_revision());
        self.busy = true;
        self.adoption_revision = None;
        self.notice.clear();
        crate::host::spawn_long_in_project(
            move || {
                if let Some((timeline, media, clips, reference)) = context {
                    if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&timeline) {
                        let clips: Vec<_> = clips.iter().map(|clip| clip.as_ref()).collect();
                        concat_host::material_index::attach_director_evidence(
                            Path::new(&path), &media, &clips, &mut value,
                        );
                        if let Some(profile) = reference { value["materialContext"]["referenceProfile"] = profile; }
                        session.set_timeline(value.to_string());
                    }
                }
                session.ask(Path::new(&path));
                Box::new(session)
            },
            |studio, _, _, session| {
                studio.handle(crate::panes::Msg::Ai(AiMsg::Asked(session)));
            },
        );
    }

    /// Local skill definition management. Only a selected skill's prompt
    /// guidance is later passed to the configured model.
    fn user_skill_command(&mut self, dir: &Path) -> bool {
        use concat_autoedit::user_skills as skills;
        let text = self.prompt.trim();
        let boundary = text.find(char::is_whitespace).unwrap_or(text.len());
        let (command, rest) = text.split_at(boundary);
        let value = rest.trim();
        let result: Result<String,skills::Error> = match command {
            "/我的技能" | "/my-skills" => skills::list(dir).map(|items| {
                if items.is_empty() {
                    "没有个人技能。输入 /导入技能 后跟技能 JSON 可建立本地技能。".into()
                } else {
                    items.iter().map(|item|format!("{} · {}",item.command,item.title)).collect::<Vec<_>>().join(" | ")
                }
            }),
            "/导入技能" | "/import-skill" => skills::import(dir,value).map(|skill| format!("已导入技能 {}",skill.command)),
            "/导出技能" | "/export-skill" => match skills::export(dir,value) {
                Ok(json) => {
                    self.prompt = json;
                    Ok("技能 JSON 已放入输入框，可复制分享。".into())
                }
                Err(error) => Err(error),
            },
            "/删除技能" | "/delete-skill" => skills::delete(dir,value).map(|_| "已删除本地技能。".into()),
            _ => return false,
        };
        self.session = None;
        self.proposal_revision = None;
        self.adoption_revision = None;
        self.notice = match result {
            Ok(value) => value,
            Err(skills::Error::Invalid) => "技能名称、内容或 JSON 无效。".into(),
            Err(skills::Error::Reserved) => "该命令为内置或保留命令。".into(),
            Err(skills::Error::Duplicate) => "已有同名技能。".into(),
            Err(skills::Error::NotFound) => "没有找到该本地技能。".into(),
            Err(skills::Error::Corrupt) => "本地技能库已损坏，请保留原文件。".into(),
            Err(skills::Error::Io(_)) => "无法读取或保存技能库。".into(),
        };
        true
    }
    /// Explicit local recipe management commands. JSON is data and is never
    /// sent to an endpoint by this route.
    fn user_recipe_command(&mut self, dir: &Path) -> bool {
        use concat_autoedit::user_recipes as recipes;
        let text = self.prompt.trim();
        let boundary = text.find(char::is_whitespace).unwrap_or(text.len());
        let (command, rest) = text.split_at(boundary);
        let name = rest.trim();
        let result: Result<String, recipes::Error> = match command {
            "/风格" | "/styles" => recipes::list(dir).map(|items| {
                if items.is_empty() {
                    "尚未保存个人风格。选择已有预设后输入 /保存风格 客户名，或 /导入风格 后跟 JSON。".into()
                } else {
                    format!("个人风格：{}",items.iter().map(|item| item.name.as_str()).collect::<Vec<_>>().join(" · "))
                }
            }),
            "/保存风格" | "/save-style" => {
                let Some(mut recipe) = self.recipe.clone() else {
                    self.notice = "请先选择一个剪辑风格，再按客户名保存。".into();
                    return true;
                };
                recipe.name = name.into();
                recipe.title = name.into();
                recipes::save(dir,&recipe).map(|_| {
                    self.recipe = Some(recipe);
                    format!("已保存并使用风格 {}",name)
                })
            }
            "/使用风格" | "/use-style" => recipes::load(dir,name).and_then(|found| {
                let recipe = found.ok_or(recipes::Error::NotFound)?;
                self.recipe = Some(recipe);
                Ok(format!("已使用风格 {}",name))
            }),
            "/导入风格" | "/import-style" => recipes::import(dir,name).map(|recipe| {
                let title = recipe.name.clone();
                self.recipe = Some(recipe);
                format!("已导入并使用风格 {}",title)
            }),
            "/导出风格" | "/export-style" => {
                let found = recipes::load(dir,name);
                match found {
                    Ok(Some(recipe)) => match serde_json::to_string_pretty(&recipe) {
                        Ok(json) => {
                            self.prompt = json;
                            Ok("风格 JSON 已放入输入框，可复制给另一位用户。".into())
                        }
                        Err(_) => Err(recipes::Error::Corrupt),
                    },
                    Ok(None) => Err(recipes::Error::NotFound),
                    Err(error) => Err(error),
                }
            }
            "/删除风格" | "/delete-style" => recipes::delete(dir,name).map(|_| {
                if self.recipe.as_ref().is_some_and(|item| item.name == name) { self.recipe = None; }
                format!("已删除风格 {}",name)
            }),
            _ => return false,
        };
        self.session = None;
        self.proposal_revision = None;
        self.adoption_revision = None;
        self.notice = match result {
            Ok(message) => message,
            Err(recipes::Error::Invalid) => "风格名称或 JSON 无效。".into(),
            Err(recipes::Error::BuiltIn) => "内置风格不能覆盖或删除。".into(),
            Err(recipes::Error::Duplicate) => "已存在同名个人风格。".into(),
            Err(recipes::Error::NotFound) => "未找到对应个人风格。".into(),
            Err(recipes::Error::Corrupt) => "风格存储已损坏，请保留原文件并检查。".into(),
            Err(recipes::Error::Io(_)) => "无法读取或保存风格文件。".into(),
        };
        true
    }
    fn model_setup(&mut self, open: bool) {
        self.clear_vision();
        if self.busy || self.model_checking {
            return;
        }
        self.model_setup_open = open;
        self.model_setup_error.clear();
        if open {
            match concat_agent::Config::load() {
                Ok(config) => {
                    let active = config.active_endpoint();
                    self.model_setup_base = active.map_or(String::new(), |ep| ep.base.clone());
                    self.model_setup_model = active.map_or(String::new(), |ep| ep.model.clone());
                    self.model_setup_protocol = match active.map(|ep| ep.flavour) {
                        Some(Flavour::Anthropic) => 1,
                        Some(Flavour::OpenAi) | None => 0,
                    };
                }
                Err(_) => {
                    self.model_setup_base.clear();
                    self.model_setup_model.clear();
                    self.model_setup_protocol = 0;
                    self.model_setup_error = t("ai.modelSetupConfigError");
                }
            }
        }
    }

    fn save_model(&mut self, base: &str, model: &str, key: &str, key_env: &str, protocol: i32) {
        use concat_agent::DesktopEndpointError;
        if !self.model_setup_open || self.busy || self.model_checking {
            return;
        }
        let flavour = match protocol {
            0 => Flavour::OpenAi,
            1 => Flavour::Anthropic,
            _ => {
                self.model_setup_error = t("ai.modelSetupConfigError");
                return;
            }
        };
        match concat_agent::Config::save_desktop_endpoint(base, model, key, key_env, flavour) {
            Ok(()) => {
                self.model_setup_open = false;
                self.model_setup_error.clear();
                self.model_status = t("ai.modelSetupSaved");
                self.refresh_vision_destination();
            }
            Err(error) => {
                let message = match error {
                    DesktopEndpointError::InvalidAddress => "ai.modelSetupAddressError",
                    DesktopEndpointError::MissingModel => "ai.modelSetupModelError",
                    DesktopEndpointError::InvalidEnv => "ai.modelSetupEnvError",
                    DesktopEndpointError::ConflictingKey => "ai.modelSetupConflict",
                    DesktopEndpointError::InvalidKey => "ai.modelSetupKeyError",
                    DesktopEndpointError::CredentialStore => "ai.modelSetupStoreError",
                    DesktopEndpointError::Config => "ai.modelSetupConfigError",
                };
                self.model_setup_error = t(message);
            }
        }
    }

    fn diagnose(&mut self, model: bool) {
        if model {
            if self.model_checking {
                return;
            }
            let Some(endpoint) = active_model() else {
                self.model_status = t("ai.noEndpoint");
                return;
            };
            self.model_checking = true;
            crate::host::spawn_long(
                move || {
                    let result = concat_agent::diagnose_model(&endpoint);
                    (endpoint, result)
                },
                |studio, _, _, (endpoint, result)| {
                    studio.ai.model_checking = false;
                    studio.ai.model_status = if active_model().is_some_and(|current| {
                        current.base == endpoint.base
                            && current.model == endpoint.model
                            && current.flavour == endpoint.flavour
                            && current.key == endpoint.key
                            && current.key_env == endpoint.key_env
                            && current.credential_ref == endpoint.credential_ref
                    }) {
                        model_diagnostic_status(result)
                    } else {
                        t("ai.diagnosticChanged")
                    };
                },
            );
        } else if !self.mcp_checking {
            self.mcp_checking = true;
            crate::host::spawn_long(check_local_mcp, |studio, _, _, result| {
                studio.ai.mcp_checking = false;
                studio.ai.mcp_status = match result {
                    Ok(count) => tf("ai.mcpPassed", &[&count]),
                    Err(key) => t(key),
                };
            });
        }
    }

    fn close_dialog(&mut self) {
        let cancelled_evidence = self.faces_token.is_some() || self.ocr_token.is_some();
        self.cancel_faces();
        self.cancel_ocr();
        self.clear_vision();
        if let Some(cancel) = &self.local_analysis {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if cancelled_evidence {
            self.notice = LOCAL_ANALYSIS_CANCELLED.into();
        }
        self.open = false;
        self.restore_preview_focus = false;
        self.model_setup_open = false;
    }

    pub(crate) fn return_from_preview(&mut self) {
        self.previewing = false;
        self.restore_preview_focus = true;
        self.open = true;
    }

    fn template(&mut self, save: bool) {
        use crate::{host, platform};
        if self.busy { return; }
        let epoch = host::project_epoch();
        let text = self.prompt.trim().to_owned();
        let filter = ("BobbyCat", &["txt"][..]);
        if save && !valid_task(&text) {
            self.notice = "请先输入任务描述，模板只保存文字。".into();
            return;
        }
        host::after_dialog(
            move || if save {
                platform::save_file("另存任务模板", Path::new(""), "BobbyCat.txt", filter)
            } else {
                platform::pick_files("载入任务模板", Some(filter))?.into_iter().next()
            },
            move |studio, _, _, path| {
                if host::project_epoch() != epoch || studio.ai.busy { return; }
                if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("txt")) {
                    studio.ai.notice = "请选择 .txt 任务模板。".into();
                    return;
                }
                if save {
                    use std::io::Write;
                    studio.ai.notice = match std::fs::File::create_new(path)
                        .and_then(|mut file| file.write_all(text.as_bytes()))
                    {
                        Ok(()) => "任务模板已保存。".into(),
                        Err(err) => format!("无法另存，请换个新文件名。{err}"),
                    };
                    return;
                }
                let goal = std::fs::metadata(&path).ok().filter(|m| m.len() <= 65536)
                    .and_then(|_| std::fs::read_to_string(path).ok())
                    .filter(|goal| valid_task(goal.trim()));
                let Some(goal) = goal else {
                    studio.ai.notice = "模板需要是 64 KB 以内的纯文字任务。".into();
                    return;
                };
                studio.handle(crate::panes::Msg::Ai(AiMsg::PromptEdited(goal.trim().to_owned())));
                studio.ai.session = None;
                studio.ai.proposal_revision = None;
                studio.ai.notice = "已载入任务，可修改后再生成。".into();
            },
        );
    }

    fn reviewed(&mut self, index: usize, studio: &mut Studio) -> Option<(concat_project::Project, String)> {
        studio.flush_commit();
        #[cfg(windows)]
        if !self.current_delivery(studio) { return None; }
        if self.proposal_revision != Some(studio.edit_revision()) {
            self.session = None;
            self.adoption_revision = None;
            self.notice = t("ai.proposalExpired");
            return None;
        }
        let Stage::Ready(list) = self.session.as_ref()?.stage() else { return None };
        let offer = list.get(index)?;
        let Verdict::Clean(attempt) = &offer.verdict else { return None };
        let Some(project) = concat_project::from_document(attempt.diff.document()) else {
            self.notice = t("ai.previewUnavailable");
            return None;
        };
        Some((project, offer.candidate.title.clone()))
    }

    fn save_version(&mut self, index: usize, short: bool, studio: &mut Studio) {
        if self.is_dialogue_shorts(index) {
            self.notice = "请先采用整组短片，再从各时间线分别保存版本。".into();
            return;
        }
        let Some((project, _)) = self.reviewed(index, studio) else { return };
        let Some(session) = &studio.session else { return };
        let version = match version_cut(project, short) {
            Ok(version) => version,
            Err(err) => { self.notice = err; return; }
        };
        let source = std::path::PathBuf::from(session.path());
        let parent = source.parent().unwrap_or(&source).to_string_lossy().into_owned();
        let settings = session.settings();
        let epoch = crate::host::project_epoch();
        let revision = studio.edit_revision();
        crate::host::after_dialog(
            move || crate::platform::pick_folder("选择独立版本的存放目录", &parent),
            move |studio, _, _, parent| {
                if crate::host::project_epoch() != epoch { return; }
                if revision != studio.edit_revision() {
                    studio.ai.notice = t("ai.proposalExpired");
                    return;
                }
                let name = format!("BobbyCat-{}-{:.2}s", index + 1, version.span.end);
                let mut path = parent.join(&name);
                let mut n = 1;
                while path.exists() {
                    n += 1;
                    path = parent.join(format!("{name}-{n}"));
                }
                studio.ai.notice = match crate::short_project::save(&version, &source, &path, settings) {
                    Ok(_) => format!("已另存可编辑工程 · {}", path.display()),
                    Err(err) => format!("另存失败 · {err}"),
                };
            },
        );
    }

    fn is_dialogue_shorts(&self, index: usize) -> bool {
        let Some(session) = self.session.as_ref() else { return false };
        let Stage::Ready(list) = session.stage() else { return false };
        list.get(index).is_some_and(|offer| offer.candidate.id == "local-dialogue-shorts")
    }

    fn preview(&mut self, index: usize, studio: &mut Studio) {
        let shorts = self.is_dialogue_shorts(index);
        let Some((mut project, title)) = self.reviewed(index, studio) else { return };
        if shorts {
            let Some(montage) = concat_autoedit::highlights::dialogue_shorts_preview(
                &project, studio.project().timelines.len()
            ) else {
                self.notice = "无法连续预演全部短片，请重新生成。".into();
                return;
            };
            project = montage;
        }
        let name = tf("ai.previewName", &[&title]);
        if studio.preview_scratch(&concat_project::overrides::visible(&project), name) {
            if let Some(source) = studio.source.as_mut() {
                source.return_to_ai = true;
            }
            self.previewing = true;
            self.restore_preview_focus = false;
            self.open = false;
        } else {
            self.adoption_revision = None;
            self.notice = t("ai.previewUnavailable");
        }
    }

    /// Applies one candidate as a single undoable edit.
    ///
    /// The commands go through [`Studio::apply`] rather than being written
    /// to the project file: the round was tried on a copy of the file, but
    /// the edit belongs to the window's own history, with its undo, its
    /// dirty flag and its redraw.
    fn adopt(&mut self, index: usize, studio: &mut Studio) {
        studio.flush_commit();
        #[cfg(windows)]
        if !self.current_delivery(studio) { return; }
        if self.proposal_revision != Some(studio.edit_revision()) {
            self.session = None;
            self.adoption_revision = None;
            self.notice = t("ai.proposalExpired");
            return;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        let (commands, title) = {
            let Stage::Ready(list) = session.stage() else {
                return;
            };
            let Some(one) = list.get(index) else {
                return;
            };
            if !matches!(one.verdict, Verdict::Clean(_)) {
                return;
            }
            if one.candidate.id == crate::grading::MATCH_ID
                && let [Command::UpdateClip { clip_id, .. }] = one.candidate.commands.as_slice()
                && studio.clip(clip_id).is_none_or(|clip| studio.locked(&clip.track_id))
            {
                self.notice = "目标已不可编辑，请检查轨道锁定状态。".into();
                return;
            }
            (one.candidate.commands.clone(), one.candidate.title.clone())
        };
        #[cfg(windows)]
        let original = self.delivered.as_ref()
            .and_then(|_| studio.session.as_ref().map(|s| s.base_project().clone()));
        #[cfg(windows)]
        let count = commands.len();
        // Only local picks supply design clips. Ordinary scripts keep autosaving.
        #[cfg(windows)]
        let cut = (self.delivered.is_some()
            && commands.iter().any(|c| matches!(c, Command::InsertDesignClips { .. })))
            .then(|| (Box::new(studio.project().clone()), studio.has_unsaved_edits()));
        let before = studio.edit_revision();
        studio.apply(Command::Batch { commands });
        if studio.edit_revision() != before {
            #[cfg(windows)]
            if let Some((source, was_dirty)) = cut {
                studio.hold_cut_until_save(source, was_dirty);
            }
            #[cfg(windows)]
            if let (Some(pending), Some(original), Some(current)) =
                (self.delivered.take(), original, studio.session.as_ref())
            {
                crate::codex_chat::activity::script(&pending, "item/completed",
                    format!("整组脚本采用 · {count} 条"),
                    Some((&original, current.base_project())));
            }
            self.session = None;
            self.proposal_revision = None;
            self.notice = tf("ai.adopted", &[&title]);
            self.adoption_revision = Some(studio.edit_revision());
        }
    }
}

fn valid_task(text: &str) -> bool {
    !text.is_empty() && text.len() <= 65536 && !is_script(text) && !text.contains('\0')
}

fn version_cut(project: concat_project::Project, short: bool) -> Result<concat_project::shorts::Short, String> {
    use concat_project::shorts::{Selection, Short, Span};
    let end = project.active().duration();
    if !short {
        return Ok(Short { project, span: Span { start: 0., end } });
    }
    if end < 15. {
        return Err("当前方案不足 15 秒，请另存完整版本。".into());
    }
    let span = Span { start: 0., end: 15. };
    crate::short_project::extract(&project, &project, Selection::Range(span))
        .map_err(|err| err.to_string())
}

fn active_model() -> Option<concat_agent::Endpoint> {
    concat_agent::Config::load()
        .ok()?
        .active_endpoint()
        .cloned()
}

fn model_diagnostic_status(
    result: Result<concat_agent::ModelDiagnostic, concat_agent::ModelDiagnosticError>,
) -> String {
    use concat_agent::{ModelDiagnostic as Outcome, ModelDiagnosticError as Error};
    let key = match result {
        Ok(Outcome::Listed) => "ai.modelListed",
        Ok(Outcome::NotListed) => "ai.modelNotListed",
        Err(Error::Http(401 | 403)) => "ai.modelAuth",
        Err(Error::Http(code)) => return tf("ai.modelHttp", &[&code]),
        Err(Error::Transport) => "ai.modelTransport",
        Err(Error::InvalidResponse) => "ai.modelInvalid",
    };
    t(key)
}

fn check_local_mcp() -> Result<usize, &'static str> {
    use std::io::BufReader;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let init_error = "ai.mcpInitFailed";
    let mut command = Command::new(std::env::current_exe().map_err(|_| init_error)?);
    command
        .args(["--mcp", "headless"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|_| init_error)?;
    let input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    let (handshake, initialized) = std::sync::mpsc::channel();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(probe_mcp(input, BufReader::new(output), || {
            let _ = handshake.send(());
        }));
    });
    let timeout = Duration::from_secs(5);
    let result = if initialized.recv_timeout(timeout).is_ok() {
        receive
            .recv_timeout(timeout)
            .unwrap_or(Err("ai.mcpToolsFailed"))
    } else {
        Err(init_error)
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn probe_mcp(
    mut input: impl std::io::Write,
    mut output: impl std::io::BufRead,
    initialized: impl FnOnce(),
) -> Result<usize, &'static str> {
    let init_error = "ai.mcpInitFailed";
    let tools_error = "ai.mcpToolsFailed";
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": { "name": "bobbycat-diagnostic", "version": "1" }
            }
        })
    )
    .map_err(|_| init_error)?;
    let mut line = String::new();
    output.read_line(&mut line).map_err(|_| init_error)?;
    let reply: serde_json::Value = serde_json::from_str(&line).map_err(|_| init_error)?;
    if reply["id"] != 1 || !reply["result"]["protocolVersion"].is_string() {
        return Err(init_error);
    }
    initialized();
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "method": "notifications/initialized"
        })
    )
    .map_err(|_| tools_error)?;
    writeln!(
        input,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list"
        })
    )
    .map_err(|_| tools_error)?;
    line.clear();
    output.read_line(&mut line).map_err(|_| tools_error)?;
    let reply: serde_json::Value = serde_json::from_str(&line).map_err(|_| tools_error)?;
    if reply["id"] != 2 {
        return Err(tools_error);
    }
    reply["result"]["tools"]
        .as_array()
        .map(Vec::len)
        .ok_or(tools_error)
}

/// One candidate, as the sheet draws it.
fn offer_of(one: &Offered) -> AiOffer {
    let (state, details, note) = match &one.verdict {
        Verdict::Clean(attempt) => (
            0,
            attempt
                .diff
                .changes
                .iter()
                .map(change_line)
                .collect::<Vec<_>>(),
            String::new(),
        ),
        Verdict::Inert(_) => (1, Vec::new(), t("ai.inert")),
        Verdict::Rejected(rejection) if rejection.why == concat_autoedit::session::IMAGE_SCOPE_NOTICE
            && crate::i18n::current() == "zh-Hans" => (
                2, Vec::new(), "画面方案仅支持在当前时间线添加、修剪、分割、变速或调整所选素材的画面，不能改动其他素材、轨道或工程设置。".into(),
            ),
        Verdict::Rejected(rejection) => (2, Vec::new(), rejection.why.clone()),
    };
    let changes = if details.is_empty() {
        t("ai.noChange")
    } else {
        tf("ai.changes", &[&details.len()])
    };
    AiOffer {
        id: at_most(&one.candidate.id),
        title: at_most(&one.candidate.title),
        rationale: at_most(&one.candidate.rationale),
        changes: changes.into(),
        details: ModelRc::new(VecModel::from(details)),
        state,
        note: at_most(&note),
        adoptable: state == 0,
    }
}

fn change_line(change: &Change) -> SharedString {
    let action = t(match change.action {
        ChangeAction::Added => "ai.changeAdded",
        ChangeAction::Removed => "ai.changeRemoved",
        ChangeAction::Modified => "ai.changeModified",
    });
    let kind = t(match change.kind {
        ChangeKind::Clip => "ai.changeClip",
        ChangeKind::Media => "ai.changeMedia",
        ChangeKind::Track => "ai.changeTrack",
        ChangeKind::Timeline => "ai.changeTimeline",
    });
    let object = change.after.as_ref().or(change.before.as_ref());
    let name = object
        .and_then(|item| item.get("name"))
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&change.id);
    let mut line = tf("ai.changeRow", &[&action, &kind, &at_most(name)]);
    match (
        track_id(change.before.as_ref()),
        track_id(change.after.as_ref()),
    ) {
        (Some(before), Some(after)) if before != after => {
            line.push_str(&tf("ai.changeTrackMove", &[&before, &after]));
        }
        (Some(track), _) | (_, Some(track)) => {
            line.push_str(&tf("ai.changeTrackContext", &[&track]));
        }
        _ => {}
    }
    if let Some(timeline) = &change.timeline_id {
        line.push_str(&tf("ai.changeTimelineContext", &[timeline]));
    }
    line.into()
}

fn track_id(object: Option<&serde_json::Value>) -> Option<&str> {
    object?.get("trackId")?.as_str()
}

/// A string Slint can hold, cut if it is absurdly long rather than refused.
fn at_most(text: &str) -> SharedString {
    SharedString::from(text.chars().take(400).collect::<String>())
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_ducking_duration_names_the_command_and_range() {
        assert_eq!(
            super::local_duration_notice(true, false, false),
            "请输入 /口播压乐 后跟 1–300 之间的目标秒数。"
        );
        assert!(super::local_duration_notice(false, true, false).contains("/口播去停顿"));
        assert!(super::local_duration_notice(false, false, true).contains("5–300"));
    }

    #[test]
    fn explicit_close_keeps_cancelled_evidence_status_but_project_release_does_not() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let project = concat_project::Project::new();
        for faces in [true, false] {
            let token = Arc::new(AtomicBool::new(false));
            let mut pane = super::AiPane {
                open: true,
                busy: true,
                faces_token: faces.then(|| token.clone()),
                ocr_token: (!faces).then(|| token.clone()),
                ..super::AiPane::default()
            };
            pane.close_dialog();
            pane.open_dialog();
            assert!(token.load(Ordering::Relaxed));
            let data = pane.data(7, &project);
            assert!(data.open && !data.busy && !data.local_analysis);
            assert_eq!(data.status.as_str(), super::LOCAL_ANALYSIS_CANCELLED);

            let old = Arc::new(AtomicBool::new(false));
            let mut other = super::AiPane {
                busy: true,
                faces_token: faces.then(|| old.clone()),
                ocr_token: (!faces).then(|| old.clone()),
                ..super::AiPane::default()
            };
            other.release_local_analysis();
            assert!(old.load(Ordering::Relaxed));
            assert!(other.data(7, &project).status.is_empty());
        }
    }

    #[test]
    fn project_release_frees_vision_and_grade_workers_without_cancelling_other_asks() {
        for vision in [true, false] {
            let mut pane = super::AiPane::default();
            pane.busy = true;
            pane.vision_request = vision;
            pane.grade_request = !vision;
            pane.proposal_revision = Some(42);
            pane.vision_approved = true;
            pane.release_local_analysis();
            assert!(!pane.busy && !pane.vision_request && !pane.grade_request);
            assert!(!pane.vision_approved && pane.proposal_revision.is_none());
        }
        let mut other = super::AiPane::default();
        other.busy = true;
        other.release_local_analysis();
        assert!(other.busy);
    }

    #[test]
    fn local_dialogue_analysis_token_cannot_survive_project_release() {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let mut pane = super::AiPane::default();
        let old = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        pane.local_analysis = Some(old.clone());
        pane.busy = true;
        assert!(pane.owns_local_analysis(&old));
        assert!(!pane.owns_local_analysis(&other));
        pane.release_local_analysis();
        assert!(old.load(Ordering::Relaxed));
        assert!(!pane.owns_local_analysis(&old));
        assert!(!pane.busy);
    }

    use super::{AiPane, change_line};
    use concat_autoedit::{Change, ChangeAction, ChangeKind};

    #[test]
    fn plan_http_status_is_localized_only_in_simplified_chinese() {
        for code in [400, 401, 429, 503] {
            let message = format!("model endpoint returned HTTP {code}");
            assert_eq!(
                super::plan_error_label(&message, "zh-Hans"),
                format!("模型服务返回 HTTP {code}。")
            );
            assert_eq!(super::plan_error_label(&message, "en"), message);
        }
        for message in [
            "transport: timeout",
            "model endpoint returned HTTP 40X",
            "model endpoint returned HTTP 400 details",
        ] {
            assert_eq!(super::plan_error_label(message, "zh-Hans"), message);
        }
    }

    #[test]
    fn built_in_recipe_labels_keep_the_model_titles() {
        let recipes = super::Recipe::builtin();
        for (name, title, label) in [
            ("clean-expert", "Clean Expert", "简洁讲解"),
            ("cinematic-vlog", "Cinematic Vlog", "电影感日记"),
            ("energetic-vlog", "Energetic Vlog", "轻快日记"),
        ] {
            let recipe = recipes.iter().find(|one| one.name == name).unwrap();
            assert_eq!(super::recipe_title(recipe, "zh-Hans"), label);
            assert_eq!(super::recipe_title(recipe, "en"), title);
            assert!(recipe.render().contains(title));
        }
    }

    #[test]
    fn mcp_probe_distinguishes_initialization_and_tool_list_results() {
        use super::probe_mcp;
        let init = r#"{"id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
        let tools = r#"{"id":2,"result":{"tools":[]}}"#;
        assert_eq!(
            probe_mcp(Vec::new(), &b""[..], || {}),
            Err("ai.mcpInitFailed")
        );
        assert_eq!(
            probe_mcp(Vec::new(), init.as_bytes(), || {}),
            Err("ai.mcpToolsFailed")
        );
        let replies = format!("{init}\n{tools}\n");
        let mut requests = Vec::new();
        assert_eq!(probe_mcp(&mut requests, replies.as_bytes(), || {}), Ok(0));
        let methods: Vec<_> = String::from_utf8(requests)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["method"].clone())
            .collect();
        assert_eq!(
            methods,
            ["initialize", "notifications/initialized", "tools/list"]
        );
    }

    #[test]
    fn change_row_shows_the_object_and_both_tracks_on_a_move() {
        let change = Change {
            action: ChangeAction::Modified,
            kind: ChangeKind::Clip,
            timeline_id: Some("timeline-test".into()),
            id: "clip-test".into(),
            before: Some(serde_json::json!({"trackId": "track-before"})),
            after: Some(serde_json::json!({"trackId": "track-after"})),
            timeline_order: None,
        };
        let line = change_line(&change);
        let action = crate::i18n::t("ai.changeModified");
        let kind = crate::i18n::t("ai.changeClip");
        for expected in [
            action.as_str(),
            kind.as_str(),
            "clip-test",
            "track-before",
            "track-after",
            "timeline-test",
        ] {
            assert!(line.as_str().contains(expected), "{line}");
        }
    }

    #[test]
    fn task_templates_only_accept_editable_goals() {
        assert!(super::valid_task("生成两版片头，保留原声"));
        for text in ["", "{指令}", "[1]", "```json", "a\0b"] {
            assert!(!super::valid_task(text));
        }
        assert!(!super::valid_task(&"z".repeat(65537)));
    }

    #[test]
    fn saved_versions_keep_independent_timelines_and_refuse_overwrite() {
        let mut doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../concat-project/tests/fixtures/minimal-project.json"
        )).unwrap();
        doc["media"][0]["duration"] = 40.into();
        doc["timelines"][0]["clips"][0]["duration"] = 40.into();
        let original = concat_project::from_document(&doc).unwrap();
        let full = super::version_cut(original.clone(), false).unwrap();
        let mut short = super::version_cut(original.clone(), true).unwrap();
        short.project.active_mut().clip_mut("c1").unwrap().name = "short".to_owned();
        assert_eq!(original, full.project);
        assert_eq!(full.project.active().duration(), 40.);
        assert_eq!(short.project.active().duration(), 15.);
        let parent = tempfile::tempdir().unwrap();
        let source = parent.path().join("original");
        std::fs::create_dir(&source).unwrap();
        let settings = concat_project::DocumentSettings {
            name: "source".into(), width: 1920, height: 1080, rate_num: 30, rate_den: 1,
            canvas: [0, 0, 0, 255],
        };
        for (name, version) in [("forty", &full), ("fifteen", &short)] {
            let path = parent.path().join(name);
            crate::short_project::save(version, &source, &path, settings.clone()).unwrap();
            let file = path.join("concat.json");
            let saved = std::fs::read(&file).unwrap();
            assert!(crate::short_project::save(&short, &source, &path, settings.clone()).is_err());
            assert_eq!(std::fs::read(file).unwrap(), saved);
            let reopened = concat_project::from_document(&serde_json::from_slice(&saved).unwrap()).unwrap();
            assert_eq!(reopened.active().duration(), version.span.end);
            assert_eq!(reopened.active().clip("c1").unwrap().name == "short", name == "fifteen");
        }
        assert!(!source.join("concat.json").exists());
    }

    #[test]
    fn reopening_after_local_cancel_keeps_the_result_visible() {
        let project = concat_project::Project::new();
        let mut pane = AiPane {
            busy: true,
            proposal_revision: Some(7),
            ..AiPane::default()
        };
        pane.finish_cancelled_local_analysis();
        pane.open_dialog();

        let data = pane.data(7, &project);
        assert!(data.open);
        assert!(!data.busy && !data.local_analysis);
        assert_eq!(data.status.as_str(), super::LOCAL_ANALYSIS_CANCELLED);
        assert!(pane.session.is_none() && pane.proposal_revision.is_none());

        pane.notice = "Previous ordinary notice".into();
        pane.open_dialog();
        assert!(pane.data(7, &project).status.is_empty());
    }

    #[test]
    fn changing_natural_language_prompt_invalidates_the_previous_offer() {
        let initial = include_str!("../../../concat-project/tests/fixtures/minimal-project.json");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("concat.json");
        std::fs::write(&path, initial).unwrap();
        let mut session = super::Session::script(r#"{"id":"trim","title":"Trim clip","commands":[
            {"op":"trimClip","clipId":"c1","edge":"end","delta":-0.5,"ripple":false}
        ]}"#.to_owned());
        assert!(matches!(session.ask(dir.path()), super::Stage::Ready(_)));
        assert_eq!(session.adoptable(), 1);

        let project = concat_project::from_document(&serde_json::from_str(initial).unwrap()).unwrap();
        let mut pane = AiPane {
            prompt: "/镜头粗剪 30".into(),
            session: Some(session),
            proposal_revision: Some(7),
            ..AiPane::default()
        };
        pane.invalidate_round_for_prompt_edit("/镜头粗剪 30");
        assert_eq!(pane.data(7, &project).stage, 1);

        pane.invalidate_round_for_prompt_edit("/口播粗剪 60");
        assert_eq!(pane.data(7, &project).stage, 0);
        assert!(pane.session.is_none() && pane.proposal_revision.is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
    }

    #[test]
    fn undo_revision_hides_adoption_notice() {
        let project = concat_project::Project::new();
        let mut pane = AiPane {
            notice: "Adopted candidate".to_owned(),
            adoption_revision: Some(7),
            ..AiPane::default()
        };

        assert_eq!(pane.data(7, &project).status.as_str(), "Adopted candidate");
        assert!(pane.data(8, &project).status.is_empty());

        pane.adoption_revision = None;
        pane.notice = "Candidate expired".to_owned();
        assert_eq!(pane.data(8, &project).status.as_str(), "Candidate expired");
    }
}
