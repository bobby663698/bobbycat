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
        for (index, ch) in paragraph.char_indices() {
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

fn is_wide(ch: char) -> bool {
    matches!(ch as u32, 0x2E80..=0xA4CF | 0xF900..=0xFAFF | 0xFF01..=0xFF60 | 0x20000..=0x323AF)
}

#[cfg(test)]
mod tests {
    use super::*;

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
