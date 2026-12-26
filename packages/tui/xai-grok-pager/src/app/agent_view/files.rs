/*
Purpose: Connect the session file browser to the agent view.
Input: The session directory, input events, and file worker responses.
Output: Browser state changes and native file open requests.
*/

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::Rect;

use super::{AgentPane, AgentView};
use crate::app::app_view::InputOutcome;
use crate::views::agent::AgentViewLayout;
use crate::views::file_browser::{BrowserAction, FileBrowserState};

impl AgentView {
    /// Open the session's desktop, or return to its conversation.
    pub(crate) fn toggle_desktop(&mut self) {
        if self.ssh_host.is_some() {
            self.show_toast("Desktop is unavailable in SSH sessions");
            return;
        }
        if self.is_minimal_mode() {
            self.show_toast("Use /fullscreen to open Desktop");
            return;
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.toggle();
            return;
        }
        let Some(id) = self.session.session_id.as_ref() else {
            self.show_toast("Desktop needs a connected session");
            return;
        };
        match crate::views::desktop::Desktop::open(
            &id.0,
            &self.session.cwd,
            xai_grok_config::grok_home().join("desktop"),
        ) {
            Ok(desktop) => {
                #[cfg(unix)]
                {
                    let params =
                        serde_json::json!({"session_id":id,"connection":desktop.connection()});
                    let params = serde_json::value::to_raw_value(&params)
                        .expect("serializable desktop connection");
                    let request = agent_client_protocol::ExtRequest::new(
                        "x.ai/session/desktop_opened",
                        params.into(),
                    );
                    let tx = self.session.acp_tx.clone();
                    tokio::spawn(async move {
                        if let Err(error) = xai_acp_lib::acp_send(request, &tx).await {
                            tracing::warn!(%error,"could not notify session about desktop controls");
                        }
                    });
                }
                self.desktop = Some(desktop);
            }
            Err(error) => self.show_toast(&format!("Could not open Desktop: {error}")),
        }
    }

    pub(crate) fn desktop_input(&mut self, event: &Event) -> Option<InputOutcome> {
        use crate::views::desktop::Response;
        if !self.browser_area_available() {
            return None;
        }
        let desktop = self.desktop.as_mut().filter(|d| d.visible)?;
        match desktop.input(event) {
            Response::Chat => None,
            Response::Consumed => Some(InputOutcome::Changed),
            Response::Unchanged => Some(InputOutcome::Unchanged),
            Response::PlayVideo(path) => {
                self.play_terminal_video(&path);
                Some(InputOutcome::Changed)
            }
            Response::OpenVideo(path) => {
                self.open_video(&path);
                Some(InputOutcome::Changed)
            }
            Response::Draft(text) => {
                self.prompt.insert_replacing_selection(&text);
                self.set_active_pane(AgentPane::Prompt, true);
                Some(InputOutcome::Changed)
            }
            Response::Investigate(text) => Some(InputOutcome::Action(
                crate::app::actions::Action::SubmitFollowUp(text),
            )),
        }
    }

    /*
    Purpose: Open the browser for this session and retain a live editor.
    Input: The current session directory and screen mode.
    Output: A focused browser, or a notice when it cannot open.
    */
    pub(crate) fn open_file_browser(&mut self) {
        if self.ssh_host.is_some() {
            self.show_toast("Use /ssh local to browse files on this computer");
            return;
        }
        if self.is_minimal_mode() {
            self.show_toast("Use /fullscreen to browse files");
            return;
        }
        let needs_new = self
            .file_browser
            .as_ref()
            .is_none_or(|browser| browser.root() != self.session.cwd && !browser.has_editor());
        if needs_new {
            match FileBrowserState::new(&self.session.cwd) {
                Ok(browser) => self.file_browser = Some(browser),
                Err(error) => {
                    self.show_toast(&format!("Could not open Files: {error}"));
                    return;
                }
            }
        }
        if let Some(pr) = &mut self.pull_request
            && pr.in_column()
        {
            pr.set_display(crate::views::pull_request::summary::Display::Closed);
        }
        if let Some(browser) = &mut self.file_browser {
            browser.clear_pointer();
            browser.visible = true;
            browser.focused = true;
        }
    }

    pub(crate) fn file_browser_is_open(&self) -> bool {
        self.file_browser
            .as_ref()
            .is_some_and(|browser| browser.visible)
    }

    /*
    Purpose: Yield the browser area to surfaces that own higher-priority input.
    Input: The current agent overlay state.
    Output: True when browser input and frame content are available.
    */
    pub(crate) fn file_browser_can_draw(&self) -> bool {
        self.file_browser_is_open() && self.browser_area_available()
    }

    pub(super) fn browser_area_available(&self) -> bool {
        self.no_input_overlay_pending()
            && self.hub_browser.is_none()
            && self.active_modal.is_none()
            && self.extensions_modal.is_none()
            && self.agents_modal.is_none()
            && self.persona_detail.is_none()
            && self.line_viewer.is_none()
            && self.block_viewer.is_none()
            && self.image_viewer.is_none()
            && self.video_viewer.is_none()
            && !self.video_popup_active()
            && self.gboom.is_none()
            && self.inline_edit.is_none()
            && self.jump_state.is_none()
            && self.rewind_state.is_none()
            && self.scrollback_search.is_none()
            && !self.show_goal_detail
            && !self.show_workflows
    }

    /*
    Purpose: Give the browser its part of the conversation area for this frame.
    Input: The frame layout after the search rows are reserved.
    Output: The browser area, or None when the browser does not draw.
    Note: A split layout confines the conversation to the rest of the area.
    */
    pub(super) fn place_workspace_browser(&mut self, layout: &mut AgentViewLayout) -> Option<Rect> {
        let bounds = layout.scrollback;
        let gutter = layout.scrollbar_gutter();
        let (browser_area, conversation) = if self.pr_column_can_draw() {
            let viewer = self.pull_request.as_mut()?;
            viewer.place_column(bounds, gutter)
        } else if self.file_browser_can_draw() {
            let browser = self.file_browser.as_mut()?;
            browser.divider.place(browser.layout(), bounds, gutter)
        } else {
            if let Some(browser) = &mut self.file_browser {
                browser.divider.clear();
            }
            if let Some(pr) = &mut self.pull_request {
                pr.divider.clear();
            }
            return None;
        };
        if let Some(conversation) = conversation {
            layout.confine_scrollback(conversation);
        }
        Some(browser_area)
    }

    pub(crate) fn poll_file_browser(&mut self) -> bool {
        let desktop_changed = self.desktop.as_mut().is_some_and(|d| d.poll());
        if self
            .file_browser
            .as_ref()
            .is_some_and(|browser| browser.root() != self.session.cwd && !browser.has_editor())
        {
            self.file_browser = None;
            return true;
        }
        self.file_browser
            .as_mut()
            .is_some_and(FileBrowserState::poll)
            || desktop_changed
    }

    pub(crate) fn poll_copilot(&mut self, foreground: bool) -> bool {
        let visible = foreground && self.file_browser_can_draw();
        self.file_browser.as_mut().is_some_and(|browser| {
            browser.poll_review(
                self.session.session_id.as_ref(),
                &self.session.acp_tx,
                visible,
            )
        })
    }

    pub(crate) fn file_browser_needs_tick(&self) -> bool {
        self.desktop.as_ref().is_some_and(|d| d.needs_tick())
            || self
                .file_browser
                .as_ref()
                .is_some_and(|browser| browser.needs_tick() || browser.root() != self.session.cwd)
    }

    /*
    Purpose: Route focused browser input and apply explicit host actions.
    Input: A host input event.
    Output: An input outcome, or no outcome when another surface owns the event.
    */
    pub(super) fn handle_file_browser_input(&mut self, event: &Event) -> Option<InputOutcome> {
        if !self.file_browser_can_draw() {
            return None;
        }
        let focus_browser = self.tab_focuses_workspace(event);
        let browser = self.file_browser.as_mut()?;
        let action = match event {
            Event::Key(key) if key.kind == KeyEventKind::Release => return None,
            Event::Key(key)
                if key.code == KeyCode::Char('q')
                    && key.modifiers == KeyModifiers::CONTROL
                    && !browser.terminal_has_focus() =>
            {
                return None;
            }
            Event::Key(key) if browser.focused => browser.handle_key(key),
            Event::Key(_) if focus_browser => {
                browser.focus_first_pane();
                return Some(InputOutcome::Changed);
            }
            Event::Mouse(mouse) if browser.handle_divider_mouse(mouse) => {
                return Some(InputOutcome::Changed);
            }
            Event::Mouse(mouse)
                if browser.contains(mouse.column, mouse.row)
                    || browser.has_mouse_capture()
                        && matches!(
                            mouse.kind,
                            MouseEventKind::Drag(_) | MouseEventKind::Up(_)
                        ) =>
            {
                if mouse.modifiers.contains(KeyModifiers::SHIFT)
                    && browser.handles_shift_wheel(mouse.column, mouse.row)
                    && matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    )
                {
                    browser.pan(if mouse.kind == MouseEventKind::ScrollUp {
                        -4
                    } else {
                        4
                    });
                    return Some(InputOutcome::Changed);
                }
                browser.handle_mouse(mouse.kind, mouse.column, mouse.row)
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Moved => {
                // The pointer left the browser, so no button keeps its hover style.
                if browser.clear_pointer() {
                    return Some(InputOutcome::Changed);
                }
                return None;
            }
            Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                browser.clear_pointer();
                browser.focused = false;
                return None;
            }
            Event::Paste(text) if browser.focused => {
                browser.handle_paste(text);
                return Some(InputOutcome::Changed);
            }
            _ => return None,
        };
        match action {
            BrowserAction::Changed => {}
            BrowserAction::Close => {
                browser.divider.clear();
                browser.visible = false;
                browser.focused = false;
            }
            BrowserAction::FocusPrompt => {
                if self.set_active_pane(AgentPane::Prompt, false)
                    && let Some(browser) = &mut self.file_browser
                {
                    browser.focused = false;
                }
            }
            BrowserAction::OpenDefault(path) if crate::prompt_images::is_video_path(&path) => {
                self.open_video(&path);
            }
            BrowserAction::OpenDefault(path) => {
                let opened = crate::link_opener::open_file_in_default_app(&path);
                browser.set_notice(if opened {
                    "Opening in default app…".into()
                } else {
                    format!("Could not open {} in its default app", path.display())
                });
            }
            BrowserAction::Edit { path, editor } => {
                if let Err(error) = browser.start_editor(&path, editor) {
                    browser.set_notice(format!("{error:#}"));
                }
            }
        }
        Some(InputOutcome::Changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::ActionRegistry;
    use crossterm::event::KeyEvent;

    fn event(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn file_browser_keeps_the_draft_and_cycles_focus_back_to_the_tree() {
        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent.prompt.set_text("draft");
        agent.open_file_browser();
        let registry = ActionRegistry::defaults();
        agent.handle_input(&Event::Paste("do not insert".into()), &registry);
        agent.handle_input(&event(KeyCode::Char('z')), &registry);
        assert_eq!(agent.prompt.text(), "draft");
        for _ in 0..2 {
            agent.handle_input(&event(KeyCode::Tab), &registry);
        }
        assert!(!agent.file_browser.as_ref().unwrap().focused);
        agent.handle_input(&event(KeyCode::Tab), &registry);
        assert!(agent.file_browser.as_ref().unwrap().focused);
        agent.handle_input(&event(KeyCode::Tab), &registry);
        assert!(agent.file_browser.as_ref().unwrap().focused);
        agent.handle_input(&event(KeyCode::Esc), &registry);
        assert!(!agent.file_browser_is_open());
        assert_eq!(agent.prompt.text(), "draft");
    }

    #[test]
    fn file_browser_yields_to_a_blocking_card_and_retargets_after_cd() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent.open_file_browser();
        agent.cancel_turn_view = Some(crate::views::modal::CancelTurnViewState {
            active_idx: 0,
            running_count: 1,
        });
        assert!(!agent.file_browser_can_draw());
        assert!(
            agent
                .handle_file_browser_input(&event(KeyCode::Esc))
                .is_none()
        );
        agent.cancel_turn_view = None;
        agent.session.cwd = other.path().to_path_buf();
        assert!(agent.poll_file_browser());
        assert!(agent.file_browser.is_none());
        agent.open_file_browser();
        assert_eq!(agent.file_browser.as_ref().unwrap().root(), other.path());
    }

    #[test]
    fn file_browser_replaces_the_conversation_area_and_restores_it_on_close() {
        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent.prompt.set_text("draft remains");
        agent
            .scrollback
            .push_block(crate::scrollback::block::RenderBlock::system(
                "conversation marker",
            ));
        agent.open_file_browser();
        let text = render_text(&mut agent);
        assert!(text.contains("Files —"), "{text}");
        assert!(text.contains("Tree"), "{text}");
        assert!(text.contains("draft remains"), "{text}");
        assert!(!text.contains("conversation marker"), "{text}");
        agent.handle_file_browser_input(&event(KeyCode::Esc));
        assert!(render_text(&mut agent).contains("conversation marker"));
    }

    #[test]
    fn a_click_on_a_files_footer_hint_presses_its_key() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent.open_file_browser();
        render_text(&mut agent);
        let close = agent
            .surface_hint_hits
            .iter()
            .find(|hit| hit.key == crate::key!(Esc))
            .copied()
            .expect("close hint");
        let mouse = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: close.rect.x,
                row: close.rect.y,
                modifiers: KeyModifiers::NONE,
            })
        };
        let registry = ActionRegistry::defaults();
        agent.handle_input(&mouse(MouseEventKind::Moved), &registry);
        assert_eq!(agent.surface_hint_hover, Some(close.index));
        agent.handle_input(&mouse(MouseEventKind::Down(MouseButton::Left)), &registry);
        assert!(!agent.file_browser_is_open());
    }

    /*
    Purpose: Verify that a mouse can select each position from the visible popup.
    Input: Mouse moves and clicks at the label positions in each agent frame.
    Output: The browser moves once and the popup closes after each click.
    */
    #[test]
    fn hovering_layout_then_clicking_a_direction_places_the_browser() {
        use crossterm::event::MouseEvent;

        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        let registry = ActionRegistry::defaults();
        agent.open_file_browser();
        let mouse = |kind, (column, row)| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        for (label, layout) in [
            ("Right →", "Right"),
            ("↓ Bottom", "Bottom"),
            ("↑ Top", "Top"),
            ("← Left", "Left"),
            ("Full", "Full"),
        ] {
            let text = render_text(&mut agent);
            let button = label_position(&text, "[Layout:");
            agent.handle_input(&mouse(MouseEventKind::Moved, button), &registry);
            assert!(render_text(&mut agent).contains("↓ Bottom"));
            let hint = agent.surface_hint_hits[0].rect;
            agent.handle_input(&mouse(MouseEventKind::Moved, (hint.x, hint.y)), &registry);
            assert!(!render_text(&mut agent).contains("↓ Bottom"));
            agent.handle_input(&mouse(MouseEventKind::Moved, button), &registry);
            let popup = render_text(&mut agent);
            let point = label_position(&popup, label);
            agent.handle_input(&mouse(MouseEventKind::Moved, point), &registry);
            assert!(render_text(&mut agent).contains("↓ Bottom"));
            agent.handle_input(
                &mouse(MouseEventKind::Down(MouseButton::Left), point),
                &registry,
            );
            let text = render_text(&mut agent);
            assert!(text.contains(&format!("[Layout: {layout}]")), "{text}");
            assert!(!text.contains("↓ Bottom"), "{text}");
        }
    }

    fn label_position(text: &str, label: &str) -> (u16, u16) {
        for (row, line) in text.lines().enumerate() {
            if let Some((before, _)) = line.split_once(label) {
                return (before.chars().count() as u16, row as u16);
            }
        }
        panic!("missing {label} in frame:\n{text}");
    }

    #[test]
    fn file_browser_layout_key_splits_the_area_and_keeps_the_conversation() {
        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent
            .scrollback
            .push_block(crate::scrollback::block::RenderBlock::system(
                "conversation marker",
            ));
        agent.open_file_browser();
        let layout_key = Event::Key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::SHIFT));
        for expected in ["Top", "Left", "Right", "Bottom"] {
            agent.handle_file_browser_input(&layout_key);
            let text = render_text(&mut agent);
            assert!(text.contains(&format!("[Layout: {expected}]")), "{text}");
            assert!(text.contains("Files —"), "{text}");
            assert!(text.contains("conversation marker"), "{expected}: {text}");
        }
        agent.handle_file_browser_input(&layout_key);
        let text = render_text(&mut agent);
        assert!(text.contains("[Layout: Full]"), "{text}");
        assert!(!text.contains("conversation marker"), "{text}");
    }

    #[test]
    fn file_browser_divider_captures_the_drag_across_chat_and_releases_outside() {
        use crossterm::event::MouseEvent;

        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        let registry = ActionRegistry::defaults();
        agent.prompt.set_text("draft");
        agent.open_file_browser();
        let layout_key = event(KeyCode::Char('L'));
        agent.handle_input(&layout_key, &registry);
        for right in [false, true] {
            agent.handle_input(&layout_key, &registry);
            let text = render_text(&mut agent);
            let (start, row) = label_position(&text, "┋");
            let mouse = |kind, column, row| {
                Event::Mouse(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                })
            };
            let end = if right { start - 5 } else { start + 5 };
            agent.handle_input(
                &mouse(MouseEventKind::Down(MouseButton::Left), start, row),
                &registry,
            );
            agent.handle_input(
                &mouse(MouseEventKind::Drag(MouseButton::Left), end, row),
                &registry,
            );
            assert_eq!(label_position(&render_text(&mut agent), "┋").0, end);
            agent.handle_input(
                &mouse(MouseEventKind::Up(MouseButton::Left), end, 29),
                &registry,
            );
            assert!(!agent.file_browser.as_ref().unwrap().divider.dragging);
            agent.handle_input(
                &mouse(MouseEventKind::Drag(MouseButton::Left), end + 2, row),
                &registry,
            );
            assert_eq!(label_position(&render_text(&mut agent), "┋").0, end);
            assert_eq!(agent.prompt.text(), "draft");
        }
        agent.handle_input(&layout_key, &registry);
        assert!(!render_text(&mut agent).contains('┋'));
    }

    #[test]
    fn a_modal_frame_leaves_no_stale_footer_hints() {
        let root = tempfile::tempdir().unwrap();
        let mut agent = crate::test_util::make_agent_view(None, root.path().to_str().unwrap());
        agent.open_file_browser();
        render_text(&mut agent);
        assert!(!agent.surface_hint_hits.is_empty());
        agent.active_modal = Some(crate::views::modal::ActiveModal::CommandPalette {
            entries: crate::views::modal::default_palette_entries(
                agent.sharing_enabled,
                &agent.prompt.slash_controller,
            ),
            state: crate::views::picker::PickerState::input_active(),
            window: crate::views::modal_window::ModalWindowState::new(),
        });
        render_text(&mut agent);
        assert!(agent.surface_hint_hits.is_empty());
    }

    fn render_text(agent: &mut AgentView) -> String {
        let area = ratatui::layout::Rect::new(0, 0, 100, 30);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        agent.draw(
            area,
            &mut buf,
            &ActionRegistry::defaults(),
            &mut crate::scrollback::render::ScratchBuffer::new(),
            None,
            false,
            crate::app::agent_view::BannerSlotParams::none(),
            &crate::app::bundle::BundleState::default(),
            false,
            false,
            &mut Vec::new(),
            crate::app::agent_view::AppRenderParams::default(),
        );
        let mut text = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }
}
