//! Purpose: Route local videos to the requested player.
//! Input: A path from a command, Desktop, Files or a conversation.
//! Output: A native application or a terminal player in the current session.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::{AgentView, mpv::Player};
use crate::app::app_view::TickDemand;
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

    /// Purpose: Use the same video clock for an agent tab and a dashboard attachment.
    /// Input: The visible player and any pending file requests.
    /// Output: Fast ticks for decoded frames, slow ticks for mpv controls, or no ticks.
    pub(crate) fn video_tick_demand(&self) -> TickDemand {
        if self.video_request.is_some()
            || self.video_load_rx.is_some()
            || self.video_viewer.as_ref().is_some_and(|v| v.playing)
            || self.inline_video.as_ref().is_some_and(|v| !v.finished)
        {
            TickDemand::Fast
        } else if self.mpv.is_some() {
            TickDemand::Slow
        } else {
            TickDemand::None
        }
    }

    /// Purpose: Poll native launches and mpv, then advance any silent preview.
    /// Input: The visible session. Output: Whether the terminal must redraw.
    pub(crate) fn tick_video(&mut self) -> bool {
        let mut needs_redraw = self.tick_mpv();
        needs_redraw |= self.tick_video_request();
        if let Some(viewer) = &mut self.video_viewer {
            needs_redraw |= viewer.tick();
        }
        if let Some(ref rx) = self.video_load_rx
            && let Ok(result) = rx.try_recv()
        {
            self.video_load_rx = None;
            match result {
                Some(video) => {
                    self.replace_inline_video(video);
                    self.toast = None;
                }
                None => {
                    self.show_toast("Video playback requires ffmpeg");
                }
            }
            needs_redraw = true;
        }
        if let Some(ref mut video) = self.inline_video
            && !video.finished
            && !video.frames.is_empty()
        {
            let elapsed = video.last_frame_time.elapsed();
            let frame_dur = std::time::Duration::from_secs_f64(1.0 / video.fps);
            if elapsed >= frame_dur {
                if video.current_frame + 1 >= video.frames.len() {
                    video.finished = true;
                } else {
                    video.current_frame += 1;
                    video.last_frame_time = std::time::Instant::now();
                }
                needs_redraw = true;
            }
        }
        needs_redraw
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
    use crate::actions::ActionRegistry;
    use crate::app::agent_view::AgentPane;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn idle_dashboard_polls_native_launch_and_plays_the_attached_preview() {
        use crate::app::app_view::{ActiveView, tests::test_app_with_agent};
        use crate::views::dashboard::DashboardState;

        let mut app = test_app_with_agent();
        let id = app.visible_agent_id().unwrap();
        app.active_view = ActiveView::AgentDashboard;
        let mut dashboard = DashboardState::new();
        dashboard.attached_agent = Some(id);
        app.dashboard = Some(dashboard);
        assert_eq!(app.tick_demand(), TickDemand::None);

        let (tx, rx) = mpsc::channel();
        app.agents.get_mut(&id).unwrap().video_request =
            Some(VideoRequest::Native("clip.mp4".into(), rx));
        assert_eq!(app.tick_demand(), TickDemand::Fast);
        tx.send(true).unwrap();
        app.tick();
        assert!(app.agents[&id].video_request.is_none());
        assert_eq!(app.tick_demand(), TickDemand::None);

        let (tx, rx) = mpsc::channel();
        app.agents.get_mut(&id).unwrap().video_request = Some(VideoRequest::Preview(rx));
        assert_eq!(app.tick_demand(), TickDemand::Fast);
        let mut viewer = VideoViewerState::test_stub();
        viewer.playing = true;
        tx.send(Some(viewer)).unwrap();
        assert!(app.tick());
        assert!(app.agents[&id].video_request.is_none());
        assert_eq!(app.tick_demand(), TickDemand::Fast);
        app.agents
            .get_mut(&id)
            .unwrap()
            .video_viewer
            .as_mut()
            .unwrap()
            .toggle_play_pause();
        assert_eq!(app.tick_demand(), TickDemand::None);
    }

    #[test]
    fn close_key_dismisses_preview_before_dashboard_overlay() {
        use crate::app::actions::Action;
        use crate::app::app_view::{InputOutcome, tests::test_app_with_agent};
        use crate::views::dashboard::DashboardState;

        for code in [KeyCode::Esc, KeyCode::Char('q')] {
            let mut app = test_app_with_agent();
            let id = app.visible_agent_id().unwrap();
            let mut dashboard = DashboardState::new();
            dashboard.attached_agent = Some(id);
            app.dashboard = Some(dashboard);
            let (_tx, rx) = mpsc::channel();
            app.agents.get_mut(&id).unwrap().video_request = Some(VideoRequest::Preview(rx));

            let key = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
            assert!(matches!(app.handle_input(&key), InputOutcome::Changed));
            assert!(!app.agents[&id].video_popup_active());
            assert!(matches!(
                app.handle_input(&key),
                InputOutcome::Action(Action::DashboardOverlayExit)
            ));
        }
    }

    #[test]
    fn close_key_dismisses_preview_before_subagent() {
        let registry = ActionRegistry::defaults();
        for code in [KeyCode::Esc, KeyCode::Char('q')] {
            let mut parent = crate::test_util::make_agent_view(None, "/tmp");
            let mut child = crate::test_util::make_agent_view(None, "/tmp");
            child.set_active_pane(AgentPane::Scrollback, true);
            let (_tx, rx) = mpsc::channel();
            child.video_request = Some(VideoRequest::Preview(rx));
            parent
                .subagent_views
                .insert("child".into(), Box::new(child));
            parent.active_subagent = Some("child".into());

            let key = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
            parent.handle_input(&key, &registry);
            assert_eq!(parent.active_subagent.as_deref(), Some("child"));
            assert!(!parent.subagent_views["child"].video_popup_active());
            parent.handle_input(&key, &registry);
            assert!(parent.active_subagent.is_none());
        }
    }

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
