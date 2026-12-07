//! Purpose: Format PR metadata for the viewer and the review chat.
//! Input: Header text and the meaning of each field.
//! Output: Theme-colored terminal spans or plain text.

use std::fmt;

use ratatui::text::{Line, Span};

use crate::theme::Theme;

#[derive(Debug)]
pub enum Tone {
    Plain,
    Muted,
    Author,
    Branch,
    Merged,
    Success,
    Error,
    Warning,
}

/// Purpose: Keep header text and its color roles together.
/// Input: PR fields in display order.
/// Output: The same labels for terminal output and review chat context.
#[derive(Debug)]
pub struct HeaderLine(pub Vec<(Tone, String)>);

impl HeaderLine {
    pub fn diff_stats(files: usize, additions: usize, deletions: usize) -> Self {
        let noun = if files == 1 { "file" } else { "files" };
        Self(vec![
            (Tone::Plain, format!("{files} {noun} · ")),
            (Tone::Success, format!("+{additions}")),
            (Tone::Plain, " ".into()),
            (Tone::Error, format!("−{deletions}")),
        ])
    }

    pub fn open_threads(count: Option<usize>) -> Self {
        let Some(count) = count else {
            return Self(vec![(Tone::Muted, "Threads unavailable".into())]);
        };
        let noun = if count == 1 { "thread" } else { "threads" };
        let tone = if count == 0 {
            Tone::Success
        } else {
            Tone::Warning
        };
        Self(vec![(tone, format!("{count} open {noun}"))])
    }

    /// Resolve the colors when the viewer draws the header.
    pub fn styled(&self, theme: &Theme) -> Line<'_> {
        self.0
            .iter()
            .map(|(tone, text)| {
                let color = match tone {
                    Tone::Plain => return Span::raw(text.as_str()),
                    Tone::Muted => theme.text_secondary,
                    Tone::Author => theme.link_fg,
                    Tone::Branch => theme.md_code,
                    Tone::Merged => theme.accent_assistant,
                    Tone::Success => theme.accent_success,
                    Tone::Error => theme.accent_error,
                    Tone::Warning => theme.warning,
                };
                Span::styled(text.as_str(), color)
            })
            .collect()
    }
}

impl fmt::Display for HeaderLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (_, text) in &self.0 {
            f.write_str(text)?;
        }
        Ok(())
    }
}
