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
    matches!(ch as u32, 0x2E80..=0xA4CF | 0xF900..=0xFAFF | 0xFF01..=0xFF60 | 0x20000..=0x323AF)
}

#[cfg(test)]
mod tests {
    use super::*;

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
