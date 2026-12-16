// SPDX-License-Identifier: AGPL-3.0-or-later

//! Local editorial rules. All quotes come from timed captions. A duration
//! preference can rank or group sentences, never slice through a cue.

use concat_project::srt::Cue;
use serde::{Deserialize, Serialize};

use crate::candidate::{ClipCandidate, ClosureVerdict};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Genre {
    InterviewQa,
    PanelDebate,
    MonologueInsight,
    IrlStream,
    DocumentaryNarrative,
}

#[derive(Clone, Copy, Debug)]
pub struct Brief {
    pub genre: Genre,
    pub soft_min: f64,
    pub safety_max: f64,
    pub target_seconds: f64,
}

impl Genre {
    fn dialogue(self) -> bool {
        matches!(self, Self::InterviewQa | Self::PanelDebate)
    }

    fn reason(self) -> &'static str {
        match self {
            Self::InterviewQa => "从核心提问开始，保留回答，避开下一次追问",
            Self::PanelDebate => "保留议题与回应，在下一轮提问前收束",
            Self::MonologueInsight => "依字幕停顿和句末标点选取连续口播",
            Self::IrlStream => "保留现场互动，跳过试麦和求关注段落",
            Self::DocumentaryNarrative => "沿叙述段落取材，避开片头导语和片尾鸣谢",
        }
    }

    fn skip(self, text: &str) -> bool {
        let phrases: &[&str] = match self {
            Self::IrlStream => &[
                "试麦",
                "试音",
                "求赞",
                "求关注",
                "点个赞",
                "点点关注",
                "关注主播",
                "mic check",
                "follow me",
            ],
            Self::DocumentaryNarrative => &[
                "片头",
                "片尾",
                "特别鸣谢",
                "感谢收看",
                "感谢观看",
                "本期导语",
                "opening credits",
                "special thanks",
                "thanks for watching",
            ],
            _ => return false,
        };
        let text = text.to_ascii_lowercase();
        phrases.iter().any(|phrase| text.contains(phrase))
    }
}

fn question(cue: &Cue) -> bool {
    let text = cue.text.trim_end_matches([' ', '”', '」', '"']);
    text.ends_with(['?', '？', '吗', '呢']) || text.starts_with("Q:") || text.starts_with("问：")
}

fn unfinished(cue: &Cue) -> bool {
    cue.text
        .trim_end()
        .ends_with([',', '，', '、', ':', '：', '—'])
}

impl Brief {
    pub(crate) fn candidates(self, cues: &[Cue]) -> Vec<ClipCandidate> {
        let mut candidates = Vec::new();
        if self.genre.dialogue() {
            // Ignore setup before the actual question. A second question
            // anchors the next exchange and cannot be this one's payoff.
            let mut questions = cues
                .iter()
                .enumerate()
                .filter_map(|(i, cue)| question(cue).then_some(i))
                .peekable();
            while let Some(first) = questions.next() {
                let stop = questions.peek().map_or(cues.len(), |i| *i + 1);
                if let Some(cut) = self.check(&cues[first..stop]) {
                    candidates.push(cut);
                }
            }
        } else {
            for run in cues.split(|cue| self.genre.skip(&cue.text)) {
                self.narrative(run, &mut candidates);
            }
        }
        candidates
    }

    fn narrative(self, cues: &[Cue], out: &mut Vec<ClipCandidate>) {
        let mut first = 0;
        for (i, cue) in cues.iter().enumerate() {
            let next = cues.get(i + 1);
            let pause = next.is_none_or(|line| line.start - cue.end >= 1.25);
            let span = cue.end - cues[first].start;
            let sentence_end = cue
                .text
                .trim_end()
                .ends_with(['。', '.', '！', '!', '?', '？', '…']);
            let near_target = span >= self.target_seconds
                || next.is_some_and(|line| {
                    line.end - cues[first].start > self.safety_max
                        || (line.end - cues[first].start - self.target_seconds).abs()
                            > (span - self.target_seconds).abs()
                });
            if !pause && !(span >= self.soft_min && sentence_end && near_target) {
                continue;
            }
            if let Some(cut) = self.check(&cues[first..=i]) {
                out.push(cut);
            }
            first = i + 1;
        }
    }

    fn closure(self, lines: &[Cue]) -> ClosureVerdict {
        let Some((first, rest)) = lines.split_first() else {
            return ClosureVerdict::Reject;
        };
        if self.genre.dialogue() {
            if rest.is_empty() || question(&rest[0]) {
                return ClosureVerdict::Reject;
            }
            if let Some(i) = rest.iter().position(question) {
                return ClosureVerdict::RollbackTrailingLeak { end: lines[i].end };
            }
        }
        let last = lines.last().unwrap();
        if unfinished(last) || question(last) {
            return ClosureVerdict::Reject;
        }
        ClosureVerdict::KeepOrPolish {
            start: first.start,
            end: last.end,
        }
    }

    fn check(self, lines: &[Cue]) -> Option<ClipCandidate> {
        let lines = match self.closure(lines) {
            ClosureVerdict::Reject => return None,
            ClosureVerdict::RollbackTrailingLeak { end } => {
                let last = lines.last()?;
                if last.start < end {
                    return None;
                }
                &lines[..lines.len() - 1]
            }
            ClosureVerdict::KeepOrPolish { .. } => lines,
        };
        let ClosureVerdict::KeepOrPolish { start, end } = self.closure(lines) else {
            return None;
        };
        let duration = end - start;
        if duration < self.soft_min || duration > self.safety_max || duration <= 0.0 {
            return None;
        }
        let first = lines.first()?;
        let payoff = lines.last()?;
        if payoff.start < start || payoff.text.trim().is_empty() {
            return None;
        }
        let fit = duration.min(self.target_seconds) / duration.max(self.target_seconds);
        let depth = lines.len().min(4) as u8;
        let score = 50 + (fit * 30.0).round() as u8 + 5 * depth;
        Some(ClipCandidate {
            id: String::new(),
            start,
            end,
            span: (start, end),
            score,
            reason: format!("{}，共 {} 条字幕。", self.genre.reason(), lines.len()),
            thesis: first.text.clone(),
            start_quote: first.text.clone(),
            end_quote: payoff.text.clone(),
            payoff_quote: payoff.text.clone(),
            payoff_span: (payoff.start, payoff.end),
        })
    }
}
