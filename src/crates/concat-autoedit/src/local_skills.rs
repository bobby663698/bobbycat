// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 BobbyCat contributors

//! Built-in editing guidance for the configured model. Only parse the user's
//! original Brief.goal, never timeline text, reference notes or other evidence.
//! No skill calls a model, reads media or applies an edit.

/// Both slash commands select the same editing task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Skill {
    pub zh: &'static str,
    pub en: &'static str,
    pub hint_zh: &'static str,
    pub hint_en: &'static str,
}

/// The built-in skills in display order.
pub static SKILLS: &[Skill] = &[
    Skill {
        zh: "/语义导演",
        en: "/semantic-director",
        hint_zh: "请输入 /语义导演 同意发送当前字幕 <目标>，仅使用已保存时间线文字并生成独立候选。",
        hint_en: "Type /semantic-director allow-current-caption-text <goal> to use saved timeline text for a separate candidate.",
    },
    Skill {
        zh: "/口播剪辑",
        en: "/talking-head",
        hint_zh: "对照带时间的原话，标出口误重说和重复句。只缩短有证据的停顿，保留否定词、限定语和自然换气。",
        hint_en: "Use timed speech to locate false starts and repeated lines. Trim only confirmed pauses. Keep negations, qualifiers and natural breaths.",
    },
    Skill {
        zh: "/探房剪辑",
        en: "/home-tour",
        hint_zh: "按已确认的房间和动线分组。先交代空间全貌，再接细节和环境空镜。没有依据时不要推断房间相邻或面积。",
        hint_en: "Group confirmed rooms along the documented route. Establish each space before details and cutaways. Never guess adjacency or floor area.",
    },
    Skill {
        zh: "/商品带货",
        en: "/product-promo",
        hint_zh: "将原话中的每个卖点对应到有依据的商品特写。价格花字须沿用明确给出的金额、单位和适用条件，不补优惠。",
        hint_en: "Pair each stated benefit with a supported product close-up. For price titles use the supplied amount, unit and conditions exactly. Invent no offers.",
    },
    Skill {
        zh: "/奢侈品展示",
        en: "/luxury-showcase",
        hint_zh: "从整体轮廓过渡到已确认的纹理和工艺细节。让细节镜头停留足够时间，少用转场，不推定材质、品牌或真伪。",
        hint_en: "Move from silhouette to documented texture and craftsmanship. Hold details long enough to inspect, use restrained cuts and avoid claims of authenticity.",
    },
    Skill {
        zh: "/旅行Vlog",
        en: "/travel-vlog",
        hint_zh: "按有标记的地点和行程先后组织段落。用现有音乐的节拍点安排转场，遇到重要对白让出空间，不虚构地名。",
        hint_en: "Group marked places in itinerary order. Use beat times from existing music for transitions, leaving room for speech. Do not guess locations.",
    },
    Skill {
        zh: "/访谈精剪",
        en: "/interview",
        hint_zh: "从带时间的问答选出核心问题，保留完整回应和影响原意的追问。按已有标注区分说话人，不跨人拼接一句话。",
        hint_en: "Select a central question from timed dialogue. Keep its full answer and qualifying follow-ups. Respect speaker labels and never splice a sentence across speakers.",
    },
    Skill {
        zh: "/爆款开头",
        en: "/hooks",
        hint_zh: "各候选用不同的真实提问、关键原话或已核实的动作开场，标明出处和接回正文的位置。保留语境，不承诺流量。",
        hint_en: "Open each alternative with a different documented question, quote or action. Cite the source and where the story resumes. Preserve context and avoid promises of virality.",
    },
    Skill {
        zh: "/参考片学习",
        en: "/reference-style",
        hint_zh: "根据已提供的参考片分析或明确描述，提取镜头时长、段落节奏和转场规律，映射到本项目。不要照搬台词或声称已记住风格。",
        hint_en: "Map shot lengths, pacing and transition patterns from supplied reference analysis or explicit notes to this project. Do not copy dialogue or claim to have saved a style.",
    },
    Skill {
        zh: "/字幕精修",
        en: "/polish-captions",
        hint_zh: "按带时间的字幕在语义停顿处断行，检查重叠与阅读时长。仅按明确的校对依据纠错，保留专名、数字和原意。",
        hint_en: "Break timed captions at phrase boundaries. Check overlaps and reading time. Correct text only against supplied corrections, preserving names, numbers and meaning.",
    },
    Skill {
        zh: "/自动包装",
        en: "/finishing",
        hint_zh: "以明确的段落切点或关键词为锚点安排花字、动效和转场。音效只选项目中确认可用的素材，避免遮挡字幕或盖住人声。",
        hint_en: "Anchor titles, motion and transitions to marked sections or keywords. Use only sounds confirmed available in the project. Keep captions visible and dialogue clear.",
    },
    Skill {
        zh: "/一键调色",
        en: "/color-match",
        hint_zh: "明确基准镜头，依据实际画面或用户给出的校色值，逐镜头比较曝光和白平衡。仅提出编辑器支持的调整，不凭指纹推断色偏。",
        hint_en: "Identify a reference shot. Compare exposure and white balance using visible frames or supplied correction values. Use supported adjustments only. Never infer tint from fingerprints.",
    },
    Skill {
        zh: "/成片质检",
        en: "/quality-check",
        hint_zh: "按时间码列出需复查的暗场、冻结、静音和字幕越界，注明依据与不确定处。暗场不等同黑帧，优先加复核标记，避免直接删片。",
        hint_en: "Flag suspect dark or frozen frames, silence and caption overflow by timecode with evidence and uncertainty. Darkness alone does not prove a black frame. Prefer review markers to deletion.",
    },
    Skill {
        zh: "/长片拆短",
        en: "/long-to-short",
        hint_zh: "依据带时间的章节或字幕，为不同主题分别选取有引入、展开和结论的区间。每个候选独立成篇，标出原始起止点，不截断句子。",
        hint_en: "Use timed chapters or captions to select distinct topics. Give each alternative a self-contained setup, development and conclusion. Cite source boundaries and keep sentences whole.",
    },
    Skill {
        zh: "/多平台适配",
        en: "/platform-versions",
        hint_zh: "按用户指定的宽高和安全区分别规划版本，检查主体裁切与字幕位置。保留原时间线，不猜平台规格，不执行导出或发布。",
        hint_en: "Plan separate versions for the requested dimensions and safe areas. Check subject cropping and subtitle placement. Preserve the source timeline. Never guess platform specs, export or publish.",
    },
];

/// A single invocation. Requirements stay in the original goal exactly once.
#[derive(Debug)]
pub struct SkillRequest<'a> {
    pub skill: &'static Skill,
    pub command: &'a str,
    pub requirements: &'a str,
    pub hint: &'static str,
}

/// Only an exact, case-sensitive first token selects a skill. The rest is prose.
pub fn parse(goal: &str) -> Option<SkillRequest<'_>> {
    let goal = goal.trim();
    let (command, rest) = goal.split_once(char::is_whitespace).unwrap_or((goal, ""));
    let skill = SKILLS.iter().find(|s| command == s.zh || command == s.en)?;
    let hint = if command == skill.zh {
        skill.hint_zh
    } else {
        skill.hint_en
    };
    Some(SkillRequest {
        skill,
        command,
        requirements: rest.trim_start(),
        hint,
    })
}

/// Insert after the recipe, before the director's rules. No user text is copied.
pub fn guidance(goal: &str) -> Option<String> {
    let request = parse(goal)?;
    let context = if request.command == request.skill.zh {
        "内置技能供已配置的模型参考。指令后的项目要求优先于剪辑偏好。仅依据已有证据，缺少必要信息时以 BLOCKED: 开头说明缺口。"
    } else {
        "Guidance for the configured model. Project requirements after the command take precedence over editing preferences. Use available evidence only. If essential evidence is missing, start with BLOCKED: and name the gap."
    };
    Some(format!("{context}\n{}\n\n", request.hint))
}

#[cfg(test)]
mod tests {
    use super::{SKILLS, guidance, parse};
    use std::collections::HashSet;

    #[test]
    fn all_fifteen_skills_have_distinct_commands_and_localized_guidance() {
        assert_eq!(SKILLS.len(), 15);
        let mut commands = HashSet::new();
        for skill in SKILLS {
            for (command, hint) in [(skill.zh, skill.hint_zh), (skill.en, skill.hint_en)] {
                assert!(commands.insert(command));
                let request = parse(command).unwrap();
                assert_eq!(request.skill, skill);
                assert_eq!(request.hint, hint);
                assert!(request.requirements.is_empty());
                let text = guidance(command).unwrap();
                assert!(!hint.is_empty() && text.contains(hint) && text.contains("BLOCKED:"));
            }
        }
    }

    #[test]
    fn only_the_first_complete_command_is_interpreted() {
        let goal = "  /访谈精剪　保留第一问  和回答。\n/字幕精修 保留原话  ";
        let request = parse(goal).unwrap();
        assert_eq!(request.command, "/访谈精剪");
        assert_eq!(
            request.requirements,
            "保留第一问  和回答。\n/字幕精修 保留原话"
        );
        assert_eq!(guidance(goal), guidance("/访谈精剪"));
        assert_eq!(
            parse("/hooks\nKeep  4 seconds").unwrap().requirements,
            "Keep  4 seconds"
        );
    }

    #[test]
    fn ordinary_text_scripts_paths_and_local_rough_cuts_are_not_skills() {
        for goal in [
            "",
            "请保留 /口播剪辑 这句原话",
            "“/访谈精剪”",
            "/口播剪辑师",
            "/字幕精修：校对",
            "/旅行vlog",
            "/Hooks",
            "//hooks",
            "/hooks.json",
            "/hooks/clip.mp4",
            "/镜头粗剪 30",
            r#"{"text":"/interview keep the question"}"#,
            "[\n/quality-check\n]",
        ] {
            assert_eq!(guidance(goal), None, "{goal}");
        }
    }
}
