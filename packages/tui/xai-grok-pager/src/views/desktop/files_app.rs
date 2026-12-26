//! Run the pager's file browser as an ordinary terminal command.
use std::path::PathBuf;
use std::time::Duration;

use crate::views::file_browser::{BrowserAction, FileBrowserState};
use anyhow::Result;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyEventKind,
};

pub(super) fn run(path: PathBuf) -> Result<()> {
    let mut files = FileBrowserState::new(&dunce::canonicalize(path)?)?;
    files.visible = true;
    files.focus_first_pane();
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> Result<()> {
        crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
        let mut changed = true;
        loop {
            changed |= files.poll();
            if changed {
                terminal.draw(|f| {
                    let area = f.area();
                    files.render(f.buffer_mut(), area);
                })?;
                changed = false;
            }
            if !event::poll(Duration::from_millis(40))? {
                continue;
            }
            let action = match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => files.handle_key(&k),
                Event::Mouse(m) => files.handle_mouse(m.kind, m.column, m.row),
                Event::Paste(text) => {
                    files.handle_paste(&text);
                    BrowserAction::Changed
                }
                Event::Resize(..) => BrowserAction::Changed,
                _ => continue,
            };
            match action {
                BrowserAction::Close => return Ok(()),
                BrowserAction::FocusPrompt => files.focus_first_pane(),
                BrowserAction::Edit { path, editor } => {
                    if let Err(e) = files.start_editor(&path, editor) {
                        files.set_notice(e.to_string());
                    }
                }
                BrowserAction::OpenDefault(path) if crate::prompt_images::is_video_path(&path) => {
                    if crate::link_opener::prefers_native_video()
                        && crate::link_opener::open_video_on_mac(&path)
                    {
                        changed = true;
                        continue;
                    }
                    if crate::inline_media_ffmpeg::can_play_with_mpv() {
                        let result = play_in_terminal(&path);
                        terminal.clear()?;
                        if let Err(error) = result {
                            files.set_notice(format!("Could not play video: {error}"));
                        }
                    } else {
                        files.set_notice("Terminal playback requires local Kitty and mpv".into());
                    }
                }
                BrowserAction::OpenDefault(path) => {
                    if !crate::link_opener::open_file_in_default_app(&path) {
                        files.set_notice(format!("Could not open {}", path.display()));
                    }
                }
                BrowserAction::Changed => {}
            }
            changed = true;
        }
    })();
    let mouse = crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    let restore = ratatui::try_restore();
    result?;
    mouse?;
    Ok(restore?)
}

/// Purpose: Hand the standalone Files terminal to mpv for one video.
/// Input: A local file. Output: The Files terminal with its input modes restored.
fn play_in_terminal(path: &std::path::Path) -> Result<()> {
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    disable_raw_mode()?;
    let status = std::process::Command::new("mpv")
        .args([
            "--no-config",
            "--vo=kitty",
            "--vo-kitty-use-shm=yes",
            "--video-timing-offset=0.005",
            "--vo-kitty-alt-screen=no",
            "--load-scripts=no",
            "--ytdl=no",
            "--access-references=no",
            "--",
        ])
        .arg(path)
        .status();
    enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
    anyhow::ensure!(status?.success(), "mpv exited with an error");
    Ok(())
}
