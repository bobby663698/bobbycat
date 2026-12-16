// SPDX-License-Identifier: AGPL-3.0-or-later

//! Display-only blocks. Keep the original Markdown intact for Copy and for
//! session history. Tool events and their arguments stay in the event log.

use crate::ui::{ChatBodyPart, ChatTableRow};
use slint::{ModelRc, SharedString, VecModel};

fn cells(line: &str) -> Vec<SharedString> {
    let mut cells = Vec::new();
    let mut value = String::new();
    let line = line.trim();
    let mut chars = line.strip_prefix('|').unwrap_or(line).chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '|' {
            cells.push(value.trim().into());
            value.clear();
        } else if ch == '\\' && chars.peek() == Some(&'|') {
            value.push('|');
            chars.next();
        } else {
            value.push(ch);
        }
    }
    if !value.is_empty() {
        cells.push(value.trim().into());
    }
    cells
}

fn header(line: &str, rule: &str) -> Option<Vec<SharedString>> {
    if !line.contains('|') || !rule.contains('|') {
        return None;
    }
    let titles = cells(line);
    let rules = cells(rule);
    (titles.len() >= 2 && titles.len() == rules.len() && rules.iter().all(|cell| {
        let dash = cell.trim_matches(':');
        !dash.is_empty() && dash.chars().all(|ch| ch == '-')
    })).then_some(titles)
}

pub(super) fn parts(text: &str) -> Vec<ChatBodyPart> {
    let mut result = Vec::new();
    let mut lines = text.lines().peekable();
    let mut plain = Vec::new();
    let mut fenced = false;
    let flush = |plain: &mut Vec<&str>, result: &mut Vec<ChatBodyPart>| {
        if !plain.is_empty() {
            result.push(ChatBodyPart { text: plain.join("\n").into(), ..Default::default() });
            plain.clear();
        }
    };
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            plain.push(line);
            continue;
        }
        if !fenced && let Some(titles) = lines.peek().and_then(|next| header(line, next)) {
            flush(&mut plain, &mut result);
            lines.next();
            let columns = titles.len();
            let row = |values: Vec<SharedString>| ChatTableRow { cells: ModelRc::new(VecModel::from(values)) };
            let mut rows = vec![row(titles)];
            while let Some(next) = lines.peek().filter(|line| line.contains('|')) {
                let values = cells(next);
                if values.len() != columns { break; }
                rows.push(row(values));
                lines.next();
            }
            result.push(ChatBodyPart {
                columns: columns as i32,
                rows: ModelRc::new(VecModel::from(rows)),
                ..Default::default()
            });
        } else if !fenced && std::path::Path::new(trimmed.trim_matches('"')).is_absolute() {
            flush(&mut plain, &mut result);
            result.push(ChatBodyPart { text: trimmed.into(), file: true, ..Default::default() });
        } else {
            plain.push(line);
        }
    }
    flush(&mut plain, &mut result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn separates_file_rows_and_tables_without_rewriting_the_reply() {
        let text = "按句调整\n| 字幕 | 时间 |\n| :--- | ---: |\n| 甲 \\| 乙 | 4s |\nC:\\访谈 素材\\片段.mp4\n继续";
        let parts = parts(text);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0].text, "按句调整");
        assert_eq!(parts[1].columns, 2);
        assert_eq!(parts[1].rows.row_count(), 2);
        assert_eq!(parts[1].rows.row_data(1).unwrap().cells.row_data(0).unwrap(), "甲 | 乙");
        assert!(parts[2].file);
        assert_eq!(parts[3].text, "继续");
    }

    #[test]
    fn pipes_without_a_rule_and_fenced_examples_remain_plain_text() {
        let text = "甲 | 乙\n~~~\n甲 | 乙\n--- | ---\n~~~";
        let parts = parts(text);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].text.as_str(), text);
    }
}
