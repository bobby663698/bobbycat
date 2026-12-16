// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure caption line-break suggestions. Input and timeline remain untouched.

/// A proposed line and the checks the caller can surface for review.
#[derive(Debug, PartialEq, Eq)]
pub struct SuggestedLine<'a> {
    /// Verbatim slice of the input, excluding whitespace at the line edges.
    pub text: &'a str,
    /// The line exceeds the requested character limit.
    pub exceeds_limit: bool,
}

/// A proposed layout, with a separate vertical safe-area check.
#[derive(Debug, PartialEq, Eq)]
pub struct CaptionLayout<'a> {
    /// The proposed lines in reading order.
    pub lines: Vec<SuggestedLine<'a>>,
    /// More lines are needed than fit in the supplied safe height.
    pub exceeds_safe_height: bool,
}

/// Wraps mixed text without splitting a word or formatted number.
/// Geometry is in output pixels. The safe height excludes upper and lower
/// reserved areas, and line height includes the desired inter-line spacing.
pub fn suggest(
    text: &str,
    max_columns: usize,
    safe_height: u32,
    line_height: u32,
) -> CaptionLayout<'_> {
    suggest_with_terms(text, max_columns, safe_height, line_height, &[])
}

/// Keeps exact, registered terms intact even when they contain whitespace or
/// are wider than a line. In a shared prefix, prefer the longest term.
pub fn suggest_with_terms<'a>(
    text: &'a str,
    max_columns: usize,
    safe_height: u32,
    line_height: u32,
    protected_terms: &[String],
) -> CaptionLayout<'a> {
    let mut lines = Vec::new();
    let max_columns = max_columns.max(1);
    for paragraph in text.lines() {
        let mut start = None;
        let mut end = 0;
        let mut token_start = None;
        let mut push = |first: usize, last: usize| {
            let value = paragraph[first..last].trim();
            let columns = value
                .chars()
                .map(|ch| if is_wide(ch) { 2 } else { 1 })
                .sum::<usize>();
            if !value.is_empty() {
                lines.push(SuggestedLine {
                    text: value,
                    exceeds_limit: columns > max_columns,
                });
            }
        };
        let mut accept = |first: usize, last: usize| {
            if let Some(line_start) = start {
                let columns = paragraph[line_start..last]
                    .chars()
                    .map(|ch| if is_wide(ch) { 2 } else { 1 })
                    .sum::<usize>();
                if columns > max_columns {
                    push(line_start, end);
                    start = Some(first);
                }
            } else {
                start = Some(first);
            }
            end = last;
        };
        let mut index = 0;
        while index < paragraph.len() {
            let rest = &paragraph[index..];
            let ch = rest
                .chars()
                .next()
                .expect("the cursor is inside the paragraph");
            if let Some(length) = protected_terms
                .iter()
                .map(|term| term.trim())
                .filter(|term| registered_match(paragraph, index, term))
                .map(str::len)
                .max()
            {
                if let Some(first) = token_start.take() {
                    accept(first, index);
                }
                accept(index, index + length);
                index += length;
                continue;
            }
            if ch.is_numeric() {
                token_start.get_or_insert(index);
                index += number_len(rest);
                continue;
            }
            if ch.is_whitespace() || is_wide(ch) {
                if let Some(first) = token_start.take() {
                    accept(first, index);
                }
                if !ch.is_whitespace() {
                    accept(index, index + ch.len_utf8());
                }
            } else {
                token_start.get_or_insert(index);
            }
            index += ch.len_utf8();
        }
        if let Some(first) = token_start {
            accept(first, paragraph.len());
        }
        if let Some(first) = start {
            push(first, end);
        }
    }
    CaptionLayout {
        exceeds_safe_height: !lines.is_empty()
            && lines.len() > (safe_height / line_height.max(1)) as usize,
        lines,
    }
}

/// A reading estimate in seconds for the advice pane. Punctuation and
/// whitespace do not count. Use one second as the floor and count two
/// reading units per wide glyph, at 16 units per second.
pub fn recommended_hold(text: &str) -> Option<f64> {
    let units: usize = text
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .map(|ch| if is_wide(ch) { 2 } else { 1 })
        .sum();
    (units != 0).then(|| ((units as f64 / 16.0).max(1.0) * 10.0).ceil() / 10.0)
}

/// Speech boundaries are measured by the recognizer. Only the cuts *inside*
/// one result are estimates. Never move words across a detected pause or
/// extend a short result into the next sentence to meet the reading target.
pub fn speech_cues(
    segments: impl IntoIterator<Item = (f64, f64, String)>,
    start: f64,
    speed: f64,
    duration: f64,
    protected_terms: &[String],
) -> Vec<crate::srt::Cue> {
    use crate::model::ranges::MIN_CLIP_DURATION;
    use crate::srt::Cue;

    let mut cues: Vec<Cue> = Vec::new();
    for (from, to, text) in segments {
        let from = start + (from / speed).clamp(0.0, duration);
        let to = start + (to / speed).clamp(0.0, duration);
        let text = text.trim();
        if text.is_empty() || to <= from {
            continue;
        }
        // Fit a clipped last syllable into the final frame, never into a
        // previous sentence separated from it by a pause.
        let from = from.min(start + duration - MIN_CLIP_DURATION).max(start);
        let to = to.max(from + MIN_CLIP_DURATION).min(start + duration);
        if let Some(previous) = cues.last_mut()
            && previous.end > from
        {
            if from - previous.start < MIN_CLIP_DURATION {
                previous.text.push_str(text);
                previous.end = previous.end.max(to);
                continue;
            }
            previous.end = from;
        }
        let mut parts = speech_parts(text, protected_terms);
        if to - from < parts.len() as f64 * MIN_CLIP_DURATION {
            parts = vec![text.to_owned()];
        }
        let count = parts.len();
        let holds: Vec<_> = parts
            .iter()
            .map(|part| recommended_hold(part).unwrap_or(1.0))
            .collect();
        let total: f64 = holds.iter().sum();
        let mut elapsed = 0.0;
        let mut at = from;
        for (index, (text, hold)) in parts.into_iter().zip(holds).enumerate() {
            elapsed += hold;
            let remaining = count - index - 1;
            let end = if remaining == 0 {
                to
            } else {
                (from + (to - from) * (elapsed / total))
                    .max(at + MIN_CLIP_DURATION)
                    .min(to - remaining as f64 * MIN_CLIP_DURATION)
            };
            cues.push(Cue { start: at, end, text });
            at = end;
        }
    }
    cues
}

/// A cue is a unit of speech, independent of the canvas. The renderer wraps
/// it at the actual font and safe width without putting soft breaks in SRT.
fn speech_parts(text: &str, protected_terms: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let next = chars.peek().map(|&(_, next)| next);
        let end = at + ch.len_utf8();
        let strong = matches!(ch, '。' | '！' | '？' | '!' | '?' | '；' | ';' | '\n')
            || (ch == '.' && next.is_none_or(|c| c.is_whitespace() || is_wide(c)));
        let pause = matches!(ch, '，' | ',')
            && !next.is_some_and(char::is_numeric)
            && text[start..at].chars().count() >= 6;
        if next.is_some() && !strong && !pause {
            continue;
        }
        let mut end = end;
        while let Some(&(at, closer)) = chars.peek()
            && matches!(closer, '。' | '！' | '？' | '!' | '?' | '”' | '’' | '」' | '』' | '》')
        {
            end = at + closer.len_utf8();
            chars.next();
        }
        // Fourteen wide glyphs fit two lines at the largest caption size
        // in a 9:16 frame. Keep complete names, English words and numbers.
        let sentence = &text[start..end];
        let mut layout = suggest_with_terms(sentence, 28, 2, 1, protected_terms);
        // Do not give a lone trailing syllable a whole cue. Reflow just
        // the last pair, respecting the same names, words and numbers.
        if let [.., first, last] = layout.lines.as_slice()
            && last.text.chars().filter(|c| c.is_alphanumeric()).count() == 1
            && last.text.chars().any(is_wide)
            && let Some(before) = sentence.trim_end().strip_suffix(last.text)
        {
            let start = before.trim_end().len() - first.text.len();
            let tail = &sentence[start..];
            let pair = suggest_with_terms(tail, 20, 2, 1, protected_terms);
            if let [left, right] = pair.lines.as_slice()
                && !left.exceeds_limit
                && !right.exceeds_limit
                && right.text.chars().filter(|c| c.is_alphanumeric()).count() > 1
            {
                layout.lines.truncate(layout.lines.len() - 2);
                layout.lines.extend(pair.lines);
            }
        }
        for line in layout.lines {
            if !line.text.chars().any(char::is_alphanumeric)
                && let Some(previous) = parts.last_mut()
            {
                previous.push_str(line.text);
            } else {
                parts.push(line.text.to_owned());
            }
        }
        start = end;
    }
    parts
}

fn registered_match(text: &str, index: usize, term: &str) -> bool {
    if term.is_empty() || !text[index..].starts_with(term) {
        return false;
    }
    let word = |ch: char| !is_wide(ch) && ch.is_alphanumeric();
    let before = term.chars().next().is_some_and(word)
        && text[..index].chars().next_back().is_some_and(word);
    let after = term.chars().next_back().is_some_and(word)
        && text[index + term.len()..].chars().next().is_some_and(word);
    !before && !after
}

fn number_len(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    let mut end = 0;
    while let Some((index, ch)) = chars.next() {
        if ch.is_numeric()
            || (matches!(
                ch,
                ',' | '.' | ':' | '/' | '-' | '，' | '．' | '：' | '／' | '－'
            ) && chars.peek().is_some_and(|(_, next)| next.is_numeric()))
        {
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn is_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFF01..=0xFF60 | 0x20000..=0x323AF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_preserves_gaps_punctuation_and_trimmed_time() {
        let cues = speech_cues(
            [
                (0.5, 4.5, " 他说：“你好！”第二句。 ".into()),
                (6.0, 10.0, "版本 3.5，价格 1,234.56 元。".into()),
            ],
            10.0,
            2.0,
            4.0,
            &[],
        );
        assert_eq!(cues[0].text, "他说：“你好！”");
        assert_eq!(cues[1].text, "第二句。");
        assert_eq!(cues[0].start, 10.25);
        assert_eq!(cues[0].end, cues[1].start);
        assert_eq!(cues[1].end, 12.25);
        assert_eq!(cues[2].start, 13.0);
        assert_eq!(cues.last().unwrap().end, 14.0);
        assert!(cues.iter().any(|cue| cue.text.contains("1,234.56")));
        assert!(cues.windows(2).all(|pair| pair[0].end <= pair[1].start));
    }

    #[test]
    fn speech_keeps_names_and_every_glyph_without_spaces() {
        let text = "在海边的傍晚我们终于见到了李小龙一起沿着沙滩散步今日は晴れです안녕하세요";
        let cues = speech_cues([(0.0, 6.0, text.into())], 0.0, 1.0, 6.0, &["李小龙".into()]);
        assert!(cues.len() >= 3);
        assert!(cues.iter().any(|cue| cue.text.contains("李小龙")));
        assert_eq!(cues.iter().map(|c| c.text.as_str()).collect::<String>(), text);
        assert!(cues.iter().all(|cue| cue.end > cue.start));
        assert_eq!(cues.last().unwrap().end, 6.0);
    }

    #[test]
    fn speech_does_not_isolate_the_last_syllable_after_a_speed_change() {
        let text = "然后晚上我就做做有氧跑了10公里";
        let cues = speech_cues([(0.23, 3.0, text.into())], 10.0, 2.0, 9.15, &[]);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[1].text, "跑了10公里");
        assert_eq!(cues[0].text.clone() + &cues[1].text, text);
        assert_eq!(cues[0].start, 10.115);
        assert_eq!(cues[0].end, cues[1].start);
        assert_eq!(cues[1].end, 11.5);
    }

    #[test]
    fn speech_keeps_a_clipped_tail_after_the_pause() {
        let cues = speech_cues(
            [(0.0, 1.0, "前句".into()), (6.999, 7.1, "尾音".into())],
            2.0,
            1.0,
            7.0,
            &[],
        );
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].end, 3.0);
        assert_eq!(cues[1].text, "尾音");
        assert_eq!(cues[1].start, 9.0 - crate::model::ranges::MIN_CLIP_DURATION);
        assert_eq!(cues[1].end, 9.0);
    }

    #[test]
    fn speech_never_expands_a_short_sentence_over_its_neighbour() {
        let cues = speech_cues(
            [(0.0, 0.1, "嗯。".into()), (0.1, 0.3, "好！".into())],
            3.0,
            1.0,
            0.3,
            &[],
        );
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].end, 3.1);
        assert_eq!(cues[1].start, 3.1);
        assert_eq!(cues[1].end, 3.3);
    }

    #[test]
    fn keeps_registered_names_and_formatted_wide_digits_whole() {
        let protected = [
            "李".into(),
            "李小龙".into(),
            "Mary Jane".into(),
            "Will".into(),
        ];
        let layout = suggest_with_terms(
            "请李小龙联系 Mary Jane，金额１，２３４．５６元",
            4,
            230,
            30,
            &protected,
        );
        let lines: Vec<_> = layout.lines.iter().map(|line| line.text).collect();
        assert!(lines.contains(&"李小龙"));
        assert!(lines.contains(&"Mary Jane"));
        assert!(lines.contains(&"１，２３４．５６"));
        let registered = layout
            .lines
            .iter()
            .find(|line| line.text == "李小龙")
            .unwrap();
        assert!(registered.exceeds_limit);
        assert!(layout.exceeds_safe_height);
        assert_eq!(suggest("请李小龙", 4, 70, 30).lines[0].text, "请李");
        let english = suggest_with_terms("William", 4, 200, 30, &protected);
        assert_eq!(english.lines[0].text, "William");
    }

    #[test]
    fn estimates_a_display_floor_and_scales_for_long_text() {
        assert_eq!(recommended_hold("。 !"), None);
        assert_eq!(recommended_hold("你好"), Some(1.0));
        assert_eq!(recommended_hold("一二三四五六七八九十"), Some(1.3));
        assert_eq!(recommended_hold("one two three four five"), Some(1.2));
    }

    #[test]
    fn keeps_english_words_and_numbers_whole_and_flags_portrait_height() {
        let layout = suggest("中文 hello 1,234.50", 8, 70, 30);
        assert_eq!(
            layout
                .lines
                .iter()
                .map(|line| line.text)
                .collect::<Vec<_>>(),
            ["中文", "hello", "1,234.50"]
        );
        assert!(layout.exceeds_safe_height);
        assert!(layout.lines.iter().all(|line| !line.exceeds_limit));
        let long = suggest("supercalifragilistic", 4, 192, 30);
        assert_eq!(long.lines[0].text, "supercalifragilistic");
        assert!(long.lines[0].exceeds_limit);
    }
}
