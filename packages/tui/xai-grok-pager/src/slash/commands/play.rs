//! Purpose: Play a local video in the terminal.
//! Input: A session-relative, absolute or home-relative path.
//! Output: Path suggestions and a local playback action.

use std::path::PathBuf;

use super::export::list_path_completions;
use crate::app::actions::Action;
use crate::prompt_images::is_video_path;
use crate::slash::command::{AppCtx, ArgItem, CommandExecCtx, CommandResult, SlashCommand};
use crate::slash::{ModeSupport, Remedy};

pub struct PlayCommand;

impl SlashCommand for PlayCommand {
    fn name(&self) -> &str {
        "play"
    }

    fn description(&self) -> &str {
        "Play a local video in the terminal"
    }

    fn usage(&self) -> &str {
        "/play <path>"
    }

    fn session_scoped(&self) -> bool {
        true
    }

    fn mode_support(&self) -> ModeSupport {
        ModeSupport::FullscreenOnly(Remedy::SwitchMode {
            why: "video playback needs the fullscreen TUI",
        })
    }

    fn takes_args(&self) -> bool {
        true
    }

    fn args_required(&self) -> bool {
        true
    }

    fn arg_placeholder(&self) -> Option<&str> {
        Some("<path>")
    }

    fn suggest_args(&self, ctx: &AppCtx, query: &str) -> Option<Vec<ArgItem>> {
        let items = list_path_completions(ctx.cwd, query, is_video_path);
        (!items.is_empty()).then_some(items)
    }

    fn run(&self, _: &mut CommandExecCtx, args: &str) -> CommandResult {
        let path = video_path(args);
        if path.as_os_str().is_empty() {
            return CommandResult::Error(self.usage().into());
        }
        CommandResult::Action(Action::PlayVideo(path))
    }
}

/// Purpose: Accept pasted paths and filenames with spaces without invoking a shell.
/// Input: All text after the command. Output: One local path.
fn video_path(args: &str) -> PathBuf {
    let raw = args.trim();
    let path = ['"', '\'']
        .into_iter()
        .find_map(|quote| raw.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(raw);
    PathBuf::from(shellexpand::tilde(&path.replace("\\ ", " ")).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_one_argument_even_with_spaces() {
        for input in [
            r#""Lake Tahoe.mov""#,
            "'Lake Tahoe.mov'",
            r"Lake\ Tahoe.mov",
            "Lake Tahoe.mov",
        ] {
            assert_eq!(video_path(input), PathBuf::from("Lake Tahoe.mov"));
        }
        assert_eq!(
            video_path("~/test.mp4"),
            dirs::home_dir().unwrap().join("test.mp4")
        );
    }

    #[test]
    fn offers_folders_and_videos_from_the_session_directory() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path();
        std::fs::create_dir(cwd.join("My videos")).unwrap();
        for name in ["My videos/clip 1.MOV", "clip.m4v", "other.txt"] {
            std::fs::write(cwd.join(name), b"x").unwrap();
        }
        let paths = |query| {
            list_path_completions(cwd, query, is_video_path)
                .into_iter()
                .map(|item| item.insert_text)
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(""), ["My videos/", "clip.m4v"]);
        assert_eq!(paths("My videos/cl"), ["My videos/clip 1.MOV"]);
    }
}
