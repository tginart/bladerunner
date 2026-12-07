//! Purpose: Display the captured GitHub hunk in the Files source viewer.
//! Input: A filename and its unified diff. Output: Read-only, numbered source rows.

use std::path::Path;

use crate::views::file_search::line_viewer::{LineViewerState, SourceLine};

/// Purpose: Assign old positions to removals and new positions to context and additions.
/// Input: One captured hunk or a GitHub patch notice. Output: A file preview.
pub(super) fn preview(path: &str, patch: &str) -> LineViewerState {
    let mut positions = patch.lines().next().and_then(hunk_positions);
    let digits = positions.map_or(1, |(old, new)| {
        old.max(new)
            .saturating_add(patch.lines().count())
            .to_string()
            .len()
    });
    let mut rows = Vec::new();
    for (index, text) in patch.lines().enumerate() {
        let row = match (&mut positions, text.as_bytes().first()) {
            (Some((old, new)), Some(prefix @ (b'+' | b'-' | b' '))) => {
                let number = if *prefix == b'-' { *old } else { *new };
                if *prefix != b'+' {
                    *old = old.saturating_add(1);
                }
                if *prefix != b'-' {
                    *new = new.saturating_add(1);
                }
                let marker = if *prefix == b'-' {
                    '−'
                } else {
                    char::from(*prefix)
                };
                let mut row = SourceLine::plain_source(number, &text[1..], digits);
                row.browser_row(index, Some(marker));
                row
            }
            _ => SourceLine::patch_note(index, text),
        };
        rows.push(row);
    }
    LineViewerState::from_source_lines(Path::new(path), rows, None)
}

fn hunk_positions(header: &str) -> Option<(usize, usize)> {
    let mut fields = header.strip_prefix("@@ ")?.split_ascii_whitespace();
    let start = |range: &str| range.split(',').next()?.parse::<usize>().ok();
    Some((
        start(fields.next()?.strip_prefix('-')?)?,
        start(fields.next()?.strip_prefix('+')?)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::list_pane::ListItem;

    #[test]
    fn patch_rows_follow_old_and_new_source_positions() {
        let view = preview(
            "missing.rs",
            "@@ -12,2 +19,3 @@\n unchanged\n-removed\n+added\n+also added\n\\ No newline at end of file",
        );
        let prefixes: Vec<_> = view
            .lines
            .iter()
            .map(|row| row.prefix().unwrap().to_string())
            .collect();
        assert_eq!(prefixes, ["", "19   ", "13 − ", "20 + ", "21 + ", ""]);
        assert_eq!(view.lines[0].search_text(), "@@ -12,2 +19,3 @@");
        assert_eq!(view.lines[5].search_text(), "\\ No newline at end of file");
    }
}
