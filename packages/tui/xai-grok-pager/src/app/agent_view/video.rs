//! Purpose: Route local videos to the requested player.
//! Input: A path from a command, Desktop, Files or a conversation.
//! Output: A native application or a terminal player in the current session.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::{AgentView, mpv::Player};
use crate::prompt_images::{VideoViewerState, is_video_path};

/// Purpose: Keep the application launch and preview decode off the input thread.
/// Input: The worker result. Output: A fallback only if the request is still current.
pub(crate) enum VideoRequest {
    Native(PathBuf, Receiver<bool>),
    Preview(Receiver<Option<VideoViewerState>>),
}

impl AgentView {
    /// Purpose: Open a video from Files or chat in the default Mac application.
    /// Input: A local video path. Output: An asynchronous launch or terminal playback.
    pub(crate) fn open_video(&mut self, path: &Path) {
        let path = self.session.cwd.join(path);
        if !path.is_file() {
            self.video_notice("Video file not found");
            return;
        }
        if !crate::link_opener::prefers_native_video() {
            self.fallback_video(&path);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.video_request = Some(VideoRequest::Native(path.clone(), rx));
        std::thread::spawn(move || {
            let _ = tx.send(crate::link_opener::open_video_on_mac(&path));
        });
    }

    /// Purpose: Give /play and Desktop a player independent of the transcript.
    /// Input: A session-relative or absolute path. Output: A terminal video surface.
    pub(crate) fn play_terminal_video(&mut self, path: &Path) {
        let path = self.session.cwd.join(path);
        if !path.is_file() {
            self.video_notice("Video file not found");
            return;
        }
        if !is_video_path(&path) {
            self.video_notice("Choose a local video file");
            return;
        }
        if self.is_minimal_mode() {
            self.video_notice("Use /fullscreen for terminal video playback");
            return;
        }
        self.video_request = None;
        if let Some(clear) = self.take_inline_media_clear_escapes() {
            crate::render::draw::with_queued_stderr(|out| out.extend(clear.as_bytes()));
        }
        if let Some(player) = Player::start_popup(&path) {
            self.mpv = Some(player);
        } else {
            self.load_video_preview(&path);
        }
    }

    /// Purpose: Use a visible poster for click fallback and a popup elsewhere.
    /// Input: A file the Mac could not open. Output: Terminal playback.
    fn fallback_video(&mut self, path: &Path) {
        if self.mpv.as_ref().is_some_and(|player| player.path == path) {
            return;
        }
        if self
            .inline_media_hits
            .video_play_areas
            .iter()
            .any(|(_, p)| p == path)
            && !self.file_browser_is_open()
            && !self.desktop.as_ref().is_some_and(|desktop| desktop.visible)
        {
            self.start_inline_video_playback(path);
        } else {
            self.play_terminal_video(path);
        }
    }

    /// Purpose: Decode a silent preview when the terminal cannot use mpv.
    /// Input: A local video path. Output: A cancellable preview request.
    pub(super) fn load_video_preview(&mut self, path: &Path) {
        if !crate::terminal::image::detect_graphics_protocol().supports_images()
            || !crate::inline_media_ffmpeg::ffmpeg_available()
        {
            self.video_notice(
                "Terminal video needs local Kitty with mpv or a graphics terminal with FFmpeg",
            );
            return;
        }
        let path = path.to_owned();
        let (tx, rx) = mpsc::channel();
        self.video_request = Some(VideoRequest::Preview(rx));
        std::thread::spawn(move || {
            let _ = tx.send(VideoViewerState::open_from_path(&path));
        });
    }

    /// Purpose: Distinguish a successful process launch from a successful file open.
    /// Input: The pending worker. Output: Whether the view needs a redraw.
    pub(crate) fn tick_video_request(&mut self) -> bool {
        match self.video_request.as_ref() {
            None => return false,
            Some(VideoRequest::Native(path, rx)) => {
                let opened = match rx.try_recv() {
                    Err(TryRecvError::Empty) => return false,
                    result => result.unwrap_or(false),
                };
                let path = path.clone();
                self.video_request = None;
                if !opened {
                    self.fallback_video(&path);
                } else if self.mpv.as_ref().is_some_and(|player| player.path == path) {
                    self.stop_mpv();
                }
            }
            Some(VideoRequest::Preview(rx)) => {
                let result = match rx.try_recv() {
                    Err(TryRecvError::Empty) => return false,
                    result => result.unwrap_or_default(),
                };
                self.video_request = None;
                if let Some(viewer) = result {
                    self.video_viewer = Some(viewer);
                } else {
                    self.video_notice("Could not decode this video");
                }
            }
        }
        true
    }

    pub(super) fn video_popup_active(&self) -> bool {
        self.mpv.as_ref().is_some_and(Player::is_popup)
            || matches!(self.video_request, Some(VideoRequest::Preview(_)))
    }

    fn video_notice(&mut self, message: &str) {
        if let Some(desktop) = self.desktop.as_mut().filter(|d| d.visible) {
            desktop.message = Some(message.into());
        } else if let Some(browser) = self.file_browser.as_mut().filter(|b| b.visible) {
            browser.set_notice(message.into());
        } else {
            self.show_toast(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_video_handoff_falls_back_and_success_stays_native() {
        use crate::terminal::image::{GraphicsProtocol, set_protocol_for_test};
        let _proto = set_protocol_for_test(GraphicsProtocol::Kitty);
        let _ffmpeg = crate::inline_media_ffmpeg::set_ffmpeg_available_for_test(true);
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("test file.mp4");
        std::fs::write(&clip, b"").unwrap();
        let mut agent = crate::test_util::make_agent_view(None, dir.path().to_str().unwrap());
        for opened in [true, false] {
            let (tx, rx) = mpsc::channel();
            agent.video_request = Some(VideoRequest::Native(clip.clone(), rx));
            assert!(!agent.tick_video_request());
            tx.send(opened).unwrap();
            assert!(agent.tick_video_request());
            assert_eq!(agent.video_popup_active(), !opened);
        }
    }
}
