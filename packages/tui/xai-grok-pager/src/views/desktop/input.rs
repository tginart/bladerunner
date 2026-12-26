//! Purpose: Route desktop gestures to window chrome, child programs, or the session chat.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use uuid::Uuid;

use super::geometry::DragKind;
use super::{App, Desktop, Dock, Drag, Edit, Geometry, Hit, Pin, Placement, Response, Surface};
use super::{Direction, FIRST_PIN_ROW};

impl Desktop {
    pub(crate) fn input(&mut self, event: &Event) -> Response {
        let animating = self.dock_animation.is_some();
        match self.route(event) {
            // Replace the last animation frame even if the app ignored the key.
            Ok(Response::Unchanged) if animating && self.dock_animation.is_none() => {
                Response::Consumed
            }
            Ok(outcome) => outcome,
            Err(err) => {
                self.message = Some(format!("{err:#}"));
                Response::Consumed
            }
        }
    }

    fn route(&mut self, event: &Event) -> Result<Response> {
        if matches!(event, Event::FocusLost) {
            self.drag = None;
            self.pointer = None;
            self.child_capture = None;
            self.chat_capture = false;
            self.file_drag = None;
            self.last_file_click = None;
            if let Some(selection) = &mut self.selection {
                selection.dragging = false;
            }
        }
        if matches!(event, Event::FocusLost | Event::FocusGained) {
            if !self.chat_focus
                && let Some(window) = self.focused.and_then(|id| self.window_mut(id))
                && !window.record.minimized
                && let Surface::Terminal(pane) = &mut window.surface
            {
                pane.handle_input(event)?;
            }
            return Ok(Response::Consumed);
        }
        if self.drag.is_some()
            && matches!(event, Event::Key(k) if k.code == KeyCode::Esc && k.kind != KeyEventKind::Release)
        {
            self.drag = None;
            return Ok(Response::Consumed);
        }
        if let Some(index) = self.menu_index {
            let items = self.menu_items();
            if items.is_empty() {
                self.menu_index = None;
            } else {
                let index = index.min(items.len() - 1);
                match event {
                    Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                        KeyCode::Esc => self.menu_index = None,
                        KeyCode::Down | KeyCode::Tab => {
                            self.menu_index = Some((index + 1) % items.len())
                        }
                        KeyCode::Up => {
                            self.menu_index = Some(index.checked_sub(1).unwrap_or(items.len() - 1))
                        }
                        KeyCode::Enter => return self.activate(items[index].1.clone()),
                        _ => {}
                    },
                    Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                        let pos = Position::new(m.column, m.row);
                        if let Some((_, hit)) =
                            self.hits.iter().rev().find(|(r, _)| r.contains(pos))
                            && items.iter().any(|(_, action)| action == hit)
                        {
                            return self.activate(hit.clone());
                        }
                        self.menu_index = None;
                    }
                    _ => {}
                }
                return Ok(Response::Consumed);
            }
        }
        if self.edit.is_some() {
            return self.edit_input(event);
        }
        if let Event::Mouse(mouse) = event {
            return self.mouse(*mouse);
        }
        if matches!(event,Event::Key(k) if k.kind==KeyEventKind::Release) {
            return Ok(Response::Unchanged);
        }
        if matches!(event, Event::Key(_) | Event::Paste(_))
            && self
                .dock_animation
                .as_ref()
                .is_some_and(|a| a.direction == Direction::Restore)
        {
            self.dock_animation = None;
        }
        if let Event::Key(key) = event {
            if key.code == KeyCode::F(self.preferences.prefix) && self.leader {
                self.leader = false;
                if let Some(w) = self.focused.and_then(|id| self.window_mut(id))
                    && let Surface::Terminal(p) = &mut w.surface
                {
                    p.handle_input(event)?;
                }
                return Ok(Response::Consumed);
            }
            if key.code == KeyCode::F(self.preferences.prefix) {
                self.dock_animation = None;
                self.leader = !self.leader;
                self.message = None;
                return Ok(Response::Consumed);
            }
            if self.leader {
                self.leader = false;
                return self.shortcut(key.code);
            }
            if self.dock == Dock::Focused && !self.chat_focus {
                return self.dock_key(key);
            }
            if (self.focused.is_some() || self.chat_has_focus())
                && self.drag.is_none()
                && let Some((modifiers, _)) = self.preferences.snap_keys.chord()
                && modifiers == key.modifiers
                && matches!(
                    key.code,
                    KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
                )
            {
                self.dock_animation = None;
                return self.shortcut(key.code);
            }
        }
        if self.chat_focus && self.chat_open {
            return Ok(Response::Chat);
        }
        if let Some(id) = self.focused {
            if let Some(w) = self.window_mut(id)
                && let Surface::Terminal(p) = &mut w.surface
            {
                p.handle_input(event)?;
                return Ok(Response::Consumed);
            }
            if let Event::Key(k) = event {
                if let Some(w) = self.window_mut(id)
                    && let Surface::Results { rows, selected } = &mut w.surface
                {
                    match k.code {
                        KeyCode::Up => *selected = selected.saturating_sub(1),
                        KeyCode::Down => {
                            *selected = (*selected + 1).min(rows.len().saturating_sub(1))
                        }
                        KeyCode::Enter => {
                            if let Some(row) = rows.get(*selected) {
                                let text = format!("{}\n{}", row.label, row.detail);
                                self.chat_open = true;
                                self.chat_focus = true;
                                return Ok(Response::Draft(text));
                            }
                        }
                        _ => {}
                    }
                    return Ok(Response::Consumed);
                }
                match self.window(id).map(|w| &w.surface) {
                    Some(Surface::Settings) => return self.settings_key(k),
                    Some(Surface::Files(_)) => return self.files_key(Some(id), k),
                    Some(Surface::Stopped) if k.code == KeyCode::Enter => {
                        return self.activate(Hit::Restart(id));
                    }
                    _ => {}
                }
            }
        } else if let Event::Key(k) = event {
            return self.files_key(None, k);
        }
        Ok(Response::Unchanged)
    }

    fn shortcut(&mut self, key: KeyCode) -> Result<Response> {
        use KeyCode::*;
        match key {
            Esc | Char('q') => self.toggle(),
            Char('d') => {
                self.dock = match self.dock {
                    Dock::Focused => Dock::Hidden,
                    Dock::Hovered | Dock::Hidden => Dock::Focused,
                };
                self.chat_focus = false;
            }
            Char('a') => return self.activate(Hit::Avatar),
            Char('y') => {
                if let Some(selection) = &self.selection {
                    let value = selection.text();
                    if !value.is_empty() {
                        let name = self
                            .window(selection.window)
                            .map(|w| w.record.name.as_str())
                            .unwrap_or("Terminal");
                        let draft = format!("{name} (selected terminal output)\n{value}");
                        self.chat_open = true;
                        self.chat_focus = true;
                        return Ok(Response::Draft(draft));
                    }
                }
            }
            Char('t') => self.launch(Pin {
                name: "Terminal".into(),
                app: App::Shell,
            })?,
            Char('f') => self.launch(Pin {
                name: "Files".into(),
                app: App::Files,
            })?,
            Char('n') => self.launch(Pin {
                name: "New Agent".into(),
                app: App::Agent,
            })?,
            Char('s') => self.launch(Pin {
                name: "Settings".into(),
                app: App::Settings,
            })?,
            Tab => {
                if let Some(w) = self.windows.iter().find(|w| !w.record.minimized) {
                    self.focus(w.record.id);
                }
            }
            _ => {
                let chat = self.chat_open && self.chat_focus;
                match key {
                    Char('-' | 'x') if chat => return self.activate(Hit::HideChat),
                    Char('m') if chat => return self.activate(Hit::ZoomChat),
                    Char('-' | 'm' | 'x') => {
                        if let Some(id) = self.focused {
                            return self.activate(match key {
                                Char('-') => Hit::Minimize(id),
                                Char('m') => Hit::Maximize(id),
                                _ => Hit::Close(id),
                            });
                        }
                    }
                    _ => {
                        let placement = match key {
                            Left => Placement::Left,
                            Right => Placement::Right,
                            Up => Placement::Top,
                            Down => Placement::Bottom,
                            Char('7') => Placement::TopLeft,
                            Char('9') => Placement::TopRight,
                            Char('1') => Placement::BottomLeft,
                            Char('3') => Placement::BottomRight,
                            Char('0') => Placement::Floating,
                            _ => return Ok(Response::Consumed),
                        };
                        if chat {
                            self.chat_layout.float(self.area).placement = placement;
                        } else if let Some(w) = self.focused.and_then(|id| self.window_mut(id)) {
                            w.record.geometry.placement = placement;
                        }
                        self.dirty = true;
                    }
                }
            }
        }
        Ok(Response::Consumed)
    }

    fn files_key(&mut self, id: Option<Uuid>, key: &KeyEvent) -> Result<Response> {
        let cols = if id.is_some() {
            1
        } else {
            super::render::icon_columns(self.workspace.width) as isize
        };
        let step = match key.code {
            KeyCode::Up => Some(-cols),
            KeyCode::Down => Some(cols),
            KeyCode::Left => Some(-1),
            KeyCode::Right => Some(1),
            KeyCode::PageUp => Some(-10 * cols),
            KeyCode::PageDown => Some(10 * cols),
            _ => None,
        };
        if let Some(step) = step {
            self.step_files(id, step);
            return Ok(Response::Consumed);
        }
        match key.code {
            KeyCode::Enter => {
                if id.is_none()
                    && let Some(index) = self.selected_shortcut
                {
                    return self.activate(Hit::Shortcut(index));
                }
                if let Some(dir) = self.directory_for(id) {
                    let index = dir.selected;
                    return self.open_entry(id, index);
                }
            }
            KeyCode::Backspace => return self.activate(Hit::Parent(id)),
            KeyCode::Char('g') => return self.activate(Hit::Location(id)),
            KeyCode::Char('d') if id.is_some() => {
                return self.activate(Hit::SetFolder(id.unwrap()));
            }
            KeyCode::Esc if id.is_none() => self.toggle(),
            _ => return Ok(Response::Unchanged),
        }
        Ok(Response::Consumed)
    }

    fn step_files(&mut self, owner: Option<Uuid>, amount: isize) {
        if owner.is_some() {
            if let Some(dir) = self.directory_for(owner) {
                dir.step(amount);
            }
            return;
        }
        let shortcuts: Vec<_> = self
            .shortcuts
            .iter()
            .enumerate()
            .filter_map(|(index, s)| (s.folder == self.directory.path).then_some(index))
            .collect();
        let current = self
            .selected_shortcut
            .and_then(|id| shortcuts.iter().position(|index| *index == id))
            .unwrap_or(shortcuts.len() + self.directory.selected);
        let next = current
            .saturating_add_signed(amount)
            .min((shortcuts.len() + self.directory.entries.len()).saturating_sub(1));
        self.selected_shortcut = shortcuts.get(next).copied();
        if self.selected_shortcut.is_none() {
            self.directory.selected = next.saturating_sub(shortcuts.len());
        }
    }

    fn open_entry(&mut self, id: Option<Uuid>, idx: usize) -> Result<Response> {
        let Some(entry) = self
            .directory_for(id)
            .and_then(|dir| dir.entries.get(idx).cloned())
        else {
            return Ok(Response::Unchanged);
        };
        if entry.directory {
            self.navigate(id, entry.path)?;
        } else if crate::prompt_images::is_video_path(&entry.path) {
            // The desktop canvas owns playback. A Files window uses the OS association.
            return Ok(if id.is_none() {
                Response::PlayVideo(entry.path)
            } else {
                Response::OpenVideo(entry.path)
            });
        } else {
            let path = entry.path;
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let cwd = path.parent().unwrap_or(Path::new(".")).to_owned();
            let app = if super::state::is_executable(&path) {
                App::Command {
                    program: path.to_string_lossy().into_owned(),
                    args: vec![],
                    cwd: Some(cwd.clone()),
                }
            } else {
                App::Preview(path)
            };
            self.open_window(Pin { name, app }, cwd)?;
        }
        Ok(Response::Consumed)
    }

    fn dock_key(&mut self, key: &KeyEvent) -> Result<Response> {
        let n = self.preferences.pins.len()
            + self.windows.iter().filter(|w| w.record.minimized).count();
        match key.code {
            KeyCode::Left => self.dock_index = self.dock_index.saturating_sub(1),
            KeyCode::Right | KeyCode::Tab => self.dock_index = (self.dock_index + 1) % n.max(1),
            KeyCode::Esc => self.dock = Dock::Hidden,
            KeyCode::Enter if self.dock_index < self.preferences.pins.len() => {
                return self.activate(if key.modifiers.contains(KeyModifiers::SHIFT) {
                    Hit::NewInstance(self.dock_index)
                } else {
                    Hit::Pin(self.dock_index)
                });
            }
            KeyCode::Enter => {
                if let Some(w) = self
                    .windows
                    .iter()
                    .filter(|w| w.record.minimized)
                    .nth(self.dock_index - self.preferences.pins.len())
                {
                    return self.activate(Hit::Restore(w.record.id));
                }
            }
            _ => {}
        }
        Ok(Response::Consumed)
    }

    fn settings_key(&mut self, key: &KeyEvent) -> Result<Response> {
        let count = FIRST_PIN_ROW + self.preferences.pins.len();
        let pin = self.settings_row.checked_sub(FIRST_PIN_ROW);
        match (key.code, pin) {
            (KeyCode::Up, _) => self.settings_row = self.settings_row.saturating_sub(1),
            (KeyCode::Down, _) => self.settings_row = (self.settings_row + 1).min(count - 1),
            (KeyCode::Enter, _) => return self.activate(Hit::Setting(self.settings_row)),
            (KeyCode::Delete, Some(i)) if i < self.preferences.pins.len() => {
                self.preferences.pins.remove(i);
                self.settings_row = self.settings_row.min(count - 2);
                self.save_preferences();
            }
            (KeyCode::Char('+' | '-'), Some(i)) if i < self.preferences.pins.len() => {
                let j = if key.code == KeyCode::Char('+') {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(self.preferences.pins.len() - 1)
                };
                self.preferences.pins.swap(i, j);
                self.settings_row = FIRST_PIN_ROW + j;
                self.save_preferences();
            }
            _ => {}
        }
        Ok(Response::Consumed)
    }

    fn edit_input(&mut self, event: &Event) -> Result<Response> {
        let suggestions = self.command_choices();
        if let Some((Edit::AddPin, text)) = &mut self.edit {
            match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Down | KeyCode::Up => {
                        self.command_index = if key.code == KeyCode::Down {
                            (self.command_index + 1).min(suggestions.len().saturating_sub(1))
                        } else {
                            self.command_index.saturating_sub(1)
                        };
                        return Ok(Response::Consumed);
                    }
                    KeyCode::Tab if !suggestions.is_empty() => {
                        *text = suggestions[self.command_index.min(suggestions.len() - 1)].clone();
                        self.command_index = 0;
                        return Ok(Response::Consumed);
                    }
                    _ => self.command_index = 0,
                },
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    let pos = Position::new(m.column, m.row);
                    if let Some((_, Hit::Complete(cmd))) =
                        self.hits.iter().rev().find(|(r, _)| r.contains(pos))
                    {
                        *text = cmd.clone();
                        self.command_index = 0;
                    }
                    return Ok(Response::Consumed);
                }
                _ => {}
            }
        }
        let (kind, text) = self.edit.as_mut().expect("entry field open");
        match event {
            Event::Paste(value) => text.push_str(value.trim()),
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => self.edit = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => text.clear(),
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) =>
                {
                    text.push(c)
                }
                KeyCode::Enter => match kind {
                    Edit::Folder(id) => {
                        let target = *id;
                        let input = PathBuf::from(&*text);
                        let path = if let Ok(rest) = input.strip_prefix("~") {
                            std::env::home_dir()
                                .context("Home directory unavailable")?
                                .join(rest)
                        } else {
                            self.directory_for(target)
                                .context("Folder window closed")?
                                .path
                                .join(input)
                        };
                        self.navigate(target, dunce::canonicalize(path)?)?;
                        self.edit = None;
                    }
                    Edit::AddPin => {
                        let words = shlex::split(text).context("Unclosed quote in command")?;
                        let (program, args) =
                            words.split_first().context("Enter a command to pin")?;
                        self.preferences.pins.push(Pin {
                            name: program.clone(),
                            app: App::Command {
                                program: program.clone(),
                                args: args.to_vec(),
                                cwd: Some(self.directory.path.clone()),
                            },
                        });
                        self.edit = None;
                        self.save_preferences();
                    }
                },
                _ => {}
            },
            _ => {}
        }
        Ok(Response::Consumed)
    }

    pub(super) fn activate(&mut self, hit: Hit) -> Result<Response> {
        match hit {
            Hit::Complete(_) => {}
            Hit::Shortcut(i) => {
                self.selected_shortcut = Some(i);
                if let Some(s) = self.shortcuts.get(i) {
                    self.launch(s.pin.clone())?;
                }
            }
            Hit::ResultRow(id, index) => {
                self.focus(id);
                if let Some(w) = self.window_mut(id)
                    && let Surface::Results { selected, .. } = &mut w.surface
                {
                    *selected = index;
                }
            }
            Hit::Back => self.toggle(),
            Hit::Avatar => {
                // Another child may have published a request since the last frame.
                for window in &mut self.windows {
                    if window.record.minimized
                        && window.record.app == App::Agent
                        && matches!(&window.surface, Surface::Terminal(pane) if pane.is_running())
                    {
                        window.approvals =
                            super::attention::pending(&self.state_dir, window.record.id);
                    }
                }
                let pending = self.attention_items();
                if let [(_, action)] = pending.as_slice() {
                    return self.activate(action.clone());
                }
                if pending.len() > 1 {
                    self.instances = None;
                    self.menu_index = Some(0);
                    return Ok(Response::Consumed);
                }
                self.chat_open = !self.chat_open;
                self.chat_focus = self.chat_open;
            }
            Hit::Attention(id, approval) => {
                self.menu_index = None;
                if let Some(request) = approval {
                    if self
                        .window(id)
                        .is_some_and(|w| w.approvals.contains(&request))
                    {
                        super::attention::jump(&self.state_dir, id, &request)?;
                        self.focus(id);
                        self.chat_open = false;
                    }
                } else if let Some(w) = self.window_mut(id)
                    && let Some(snapshot) = w.record.failure.take()
                {
                    let name = w.record.name.clone();
                    self.dirty = true;
                    self.chat_focus = true;
                    self.chat_open = true;
                    return Ok(Response::Investigate(format!(
                        "Please investigate the failure in desktop window {name}. The following is terminal output:\n\n{snapshot}"
                    )));
                }
            }
            Hit::ZoomChat => {
                self.chat_layout.float(self.area).maximize();
                self.chat_focus = true;
                self.dirty = true;
            }
            Hit::RedockChat => {
                self.chat_layout.floating = None;
                self.chat_focus = true;
                self.dirty = true;
            }
            Hit::HideChat => {
                self.chat_open = false;
                self.chat_focus = false;
            }
            Hit::ChatTitle | Hit::ChatResize | Hit::ChatGrip => self.chat_focus = true,
            Hit::DockPage(index) => self.dock_index = index,
            Hit::Chat => {
                self.chat_focus = true;
                return Ok(Response::Chat);
            }
            Hit::Restore(id) => {
                let source = self
                    .menu_index
                    .and(self.instances)
                    .map_or(Hit::Restore(id), Hit::Pin);
                self.restore_from_dock(id, source);
            }
            Hit::Dock => {
                self.dock = Dock::Focused;
                self.chat_focus = false;
            }
            Hit::Pin(i) => {
                if let Some(pin) = self.preferences.pins.get(i).cloned() {
                    let mut instances = self
                        .windows
                        .iter()
                        .filter(|w| w.record.app == pin.app)
                        .map(|w| w.record.id);
                    match (instances.next(), instances.next()) {
                        (None, _) => self.launch(pin)?,
                        (Some(id), None) => self.restore_from_dock(id, Hit::Pin(i)),
                        _ => {
                            self.instances = Some(i);
                            self.menu_index = Some(0);
                        }
                    }
                }
            }
            Hit::NewInstance(i) => {
                self.menu_index = None;
                if let Some(pin) = self.preferences.pins.get(i).cloned() {
                    self.launch(pin)?;
                }
            }
            Hit::Title(id) | Hit::Body(id) | Hit::Resize(id) | Hit::Grip(id) => self.focus(id),
            Hit::Maximize(id) => {
                self.focus(id);
                if let Some(w) = self.window_mut(id) {
                    w.record.geometry.maximize();
                }
            }
            Hit::Minimize(id) => self.minimize(id),
            Hit::Close(id) => {
                #[cfg(unix)]
                if let Some(w) = self.window_mut(id)
                    && let Surface::Terminal(pane) = &mut w.surface
                {
                    pane.close()?;
                }
                self.windows.retain(|w| w.record.id != id);
                self.focus_after_removal(id);
                self.dirty = true;
            }
            Hit::Location(id) => {
                if let Some(dir) = self.directory_for(id) {
                    self.edit = Some((Edit::Folder(id), dir.path.display().to_string()));
                }
            }
            Hit::Parent(id) => {
                if let Some(path) = self
                    .directory_for(id)
                    .and_then(|d| d.path.parent().map(Path::to_owned))
                {
                    self.navigate(id, path)?;
                }
            }
            Hit::SetFolder(id) => {
                if let Some(dir) = self.directory_for(Some(id)) {
                    let path = dir.path.clone();
                    self.navigate(None, path)?;
                }
            }
            Hit::Setting(i) => {
                self.settings_row = i;
                match i {
                    0 => self.preferences.avatar = (self.preferences.avatar + 1) % 4,
                    1 => self.preferences.corner = (self.preferences.corner + 1) % 4,
                    2 => self.preferences.reconnect = !self.preferences.reconnect,
                    3 => {
                        self.preferences.prefix = match self.preferences.prefix {
                            12 => 10,
                            10 => 9,
                            _ => 12,
                        }
                    }
                    4 => self.preferences.snap_keys = self.preferences.snap_keys.next(),
                    5 => {
                        self.edit = Some((Edit::AddPin, String::new()));
                        self.command_index = 0;
                        let (tx, rx) = std::sync::mpsc::channel();
                        std::thread::Builder::new()
                            .name("desktop-command-search".into())
                            .spawn(move || {
                                let _ = tx.send(super::state::installed_commands());
                            })?;
                        self.command_search = Some(rx);
                        return Ok(Response::Consumed);
                    }
                    _ => return Ok(Response::Consumed),
                }
                self.save_preferences();
            }
            Hit::Restart(id) => {
                let Some(mut record) = self.window(id).map(|w| w.record.clone()) else {
                    return Ok(Response::Unchanged);
                };
                record.instance = Some(Uuid::new_v4());
                record.seen_failure = 0;
                record.exit_observed = false;
                record.failure = None;
                let surface = self.start(&record)?;
                if let Some(w) = self.window_mut(id) {
                    #[cfg(unix)]
                    if let Surface::Terminal(pane) = &mut w.surface {
                        pane.close()?;
                    }
                    w.record = record;
                    w.surface = surface;
                }
                self.focus(id);
            }
            Hit::Canvas => {
                self.chat_focus = false;
                self.focused = None;
            }
            Hit::File(..) => {}
        }
        Ok(Response::Consumed)
    }

    /// Capture the frame under the press. A child application continues to own
    /// mouse gestures that begin inside its terminal.
    fn begin_frame_drag(&mut self, hit: &Hit, pos: Position) -> bool {
        let (window, rect, restore_size) = match *hit {
            Hit::Title(id) | Hit::Resize(id) | Hit::Grip(id) => {
                let Some(w) = self.window(id).filter(|w| !w.record.minimized) else {
                    return false;
                };
                let g = w.record.geometry;
                let rect = g.rect(self.workspace);
                if !rect.contains(pos) {
                    return false;
                }
                self.focus(id);
                (
                    Some(id),
                    rect,
                    (g.placement != Placement::Floating).then_some((g.width, g.height)),
                )
            }
            Hit::ChatTitle | Hit::ChatResize | Hit::ChatGrip if self.chat_open => {
                self.chat_focus = true;
                let restored = match self.chat_layout.floating {
                    Some(g) if g.placement == Placement::Floating => None,
                    Some(g) => Some((g.width, g.height)),
                    None => Some((
                        self.rail.width.max(40),
                        ((u32::from(self.rail.height) * 2 / 3) as u16).max(12),
                    )),
                };
                (None, self.rail, restored)
            }
            _ => return false,
        };
        let kind = match hit {
            Hit::Title(_) | Hit::ChatTitle => DragKind::Move,
            Hit::ChatResize if self.chat_layout.floating.is_none() => DragKind::Divider,
            _ => {
                let corner = matches!(hit, Hit::Grip(_) | Hit::ChatGrip);
                DragKind::Resize {
                    left: !corner && pos.x == rect.x,
                    right: corner || pos.x == rect.right().saturating_sub(1),
                    top: !corner && pos.y == rect.y,
                    bottom: corner || pos.y == rect.bottom().saturating_sub(1),
                }
            }
        };
        self.drag = Some(Drag {
            window,
            kind,
            start: pos,
            initial: rect,
            restore_size,
            last: pos,
        });
        true
    }

    fn update_frame_drag(&mut self, drag: Drag, pos: Position) {
        if matches!(drag.kind, DragKind::Divider) {
            self.chat_layout.width = Some(self.area.right().saturating_sub(pos.x));
        } else {
            let (bounds, minimum) = if drag.window.is_some() {
                (self.workspace, (16, 4))
            } else {
                (self.area, (36, 12))
            };
            let rect = drag.rect(bounds, pos, minimum);
            let geometry = Geometry {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                placement: Placement::Floating,
                restore: Placement::Floating,
            };
            if let Some(id) = drag.window {
                if let Some(w) = self.window_mut(id) {
                    w.record.geometry = geometry;
                }
            } else {
                self.chat_layout.floating = Some(geometry);
            }
        }
        self.dirty = true;
    }

    fn mouse(&mut self, mouse: MouseEvent) -> Result<Response> {
        let pos = Position::new(mouse.column, mouse.row);
        self.pointer = Some(pos);
        // The frame owns motion from the initial press until release. Some input
        // streams report positions without repeating the held button.
        if let Some(drag) = self.drag
            && matches!(
                mouse.kind,
                MouseEventKind::Moved
                    | MouseEventKind::Drag(MouseButton::Left)
                    | MouseEventKind::Up(MouseButton::Left)
            )
        {
            if drag.last != pos {
                self.update_frame_drag(drag, pos);
                self.drag = Some(Drag { last: pos, ..drag });
            }
            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                self.drag = None;
            }
            return Ok(Response::Consumed);
        }
        let hit = if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            super::render::dock_hit(self, pos)
        } else {
            None
        }
        .or_else(|| {
            self.hits
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(pos))
                .map(|(_, hit)| hit.clone())
        })
        .unwrap_or(Hit::Canvas);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if !matches!(hit, Hit::Restore(_)) {
                self.dock_animation = None;
            }
            self.drag = None;
            self.child_capture = None;
            self.chat_capture = false;
            if !matches!(
                hit,
                Hit::Dock | Hit::Pin(_) | Hit::Restore(_) | Hit::DockPage(_)
            ) {
                self.dock = Dock::Hidden;
            }
            if mouse.modifiers.contains(KeyModifiers::SHIFT)
                && let Hit::Pin(i) = hit
            {
                return self.activate(Hit::NewInstance(i));
            }
            if !matches!(hit, Hit::File(..)) {
                self.last_file_click = None;
            }
            if self.begin_frame_drag(&hit, pos) {
                return Ok(Response::Consumed);
            }
        }
        if self.chat_capture
            && matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            if matches!(mouse.kind, MouseEventKind::Up(_)) {
                self.chat_capture = false;
            }
            return Ok(Response::Chat);
        }
        if matches!(mouse.kind, MouseEventKind::Drag(_)) {
            self.last_file_click = None;
        }
        if let Some(id) = self.child_capture
            && matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            if matches!(mouse.kind, MouseEventKind::Up(_)) {
                self.child_capture = None;
            }
            let bounds = self.workspace;
            if let Some(w) = self.window_mut(id)
                && let Surface::Terminal(p) = &mut w.surface
            {
                let body = w.record.body(bounds);
                let mut local = mouse;
                local.column = pos
                    .x
                    .saturating_sub(body.x)
                    .min(body.width.saturating_sub(1));
                local.row = pos
                    .y
                    .saturating_sub(body.y)
                    .min(body.height.saturating_sub(1));
                p.handle_input(&Event::Mouse(local))?;
            }
            return Ok(Response::Consumed);
        }
        if let Some(selection) = &self.selection
            && selection.dragging
        {
            let id = selection.window;
            if matches!(
                mouse.kind,
                MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
            ) {
                let body = self.window(id).map(|w| w.record.body(self.workspace));
                let selected = self.selection.as_mut().unwrap();
                if !selected.moving
                    && let Some(body) = body.filter(|b| b.contains(pos))
                {
                    selected.head = Position::new(pos.x - body.x, pos.y - body.y);
                }
                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    selected.dragging = false;
                    if matches!(hit, Hit::Chat | Hit::Avatar) {
                        return self.shortcut(KeyCode::Char('y'));
                    }
                }
                return Ok(Response::Consumed);
            }
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && let Hit::Body(id) = hit
        {
            let Some(body) = self
                .window(id)
                .filter(|w| !w.record.minimized)
                .map(|w| w.record.body(self.workspace))
                .filter(|body| body.contains(pos))
            else {
                return Ok(Response::Unchanged);
            };
            let local = Position::new(pos.x - body.x, pos.y - body.y);
            if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                self.focus(id);
                if let Some(w) = self.window(id)
                    && let Surface::Terminal(p) = &w.surface
                {
                    self.selection = Some(super::selection::Selection {
                        window: id,
                        anchor: local,
                        head: local,
                        dragging: true,
                        moving: false,
                        snapshot: p.snapshot(),
                    });
                    return Ok(Response::Consumed);
                }
            } else if let Some(s) = &mut self.selection
                && s.window == id
                && s.contains(local)
            {
                s.dragging = true;
                s.moving = true;
                return Ok(Response::Consumed);
            } else {
                self.selection = None;
            }
        }
        if mouse.kind == MouseEventKind::Moved {
            if !self.workspace.contains(pos) || pos.y != self.workspace.bottom() - 1 {
                self.dock = Dock::Hidden;
            } else if self.dock == Dock::Hidden {
                self.dock = Dock::Hovered;
            }
        }
        if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            if let Some(path) = self.file_drag.take()
                && matches!(hit, Hit::Chat | Hit::Avatar)
            {
                self.chat_open = true;
                self.chat_focus = true;
                return Ok(Response::Draft(path.display().to_string()));
            }
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            if matches!(
                hit,
                Hit::Setting(_) | Hit::Location(Some(_)) | Hit::Parent(Some(_)) | Hit::SetFolder(_)
            ) && let Some(id) = self
                .windows
                .iter()
                .rev()
                .find(|w| {
                    !w.record.minimized && w.record.geometry.rect(self.workspace).contains(pos)
                })
                .map(|w| w.record.id)
            {
                self.focus(id);
            }
            if let Hit::File(id, index) = hit {
                if let Some(id) = id {
                    self.focus(id);
                } else {
                    self.focused = None;
                    self.chat_focus = false;
                    self.selected_shortcut = None;
                }
                if let Some(dir) = self.directory_for(id) {
                    dir.selected = index;
                    self.file_drag = dir.entries.get(index).map(|e| e.path.clone());
                }
                let Some(path) = self.file_drag.clone() else {
                    return Ok(Response::Consumed);
                };
                let now = Instant::now();
                let twice = self
                    .last_file_click
                    .as_ref()
                    .is_some_and(|(owner, previous, t)| {
                        *owner == id
                            && *previous == path
                            && now.duration_since(*t) < Duration::from_millis(500)
                    });
                self.last_file_click = Some((id, path, now));
                if twice {
                    self.file_drag = None;
                    self.last_file_click = None;
                    return self.open_entry(id, index);
                }
                return Ok(Response::Consumed);
            }
            if let Hit::Body(id) = hit {
                self.focus(id);
            } else {
                self.chat_capture = hit == Hit::Chat;
                return self.activate(hit);
            }
        }
        if matches!(hit, Hit::Chat) {
            return Ok(Response::Chat);
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            let direction = if mouse.kind == MouseEventKind::ScrollUp {
                -1
            } else {
                1
            };
            match hit {
                Hit::File(None, _) | Hit::Shortcut(_) | Hit::Canvas => self.step_files(
                    None,
                    direction * super::render::icon_columns(self.workspace.width) as isize,
                ),
                Hit::File(Some(id), _) | Hit::Parent(Some(id)) | Hit::Body(id)
                    if self
                        .window(id)
                        .is_some_and(|w| matches!(w.surface, Surface::Files(_))) =>
                {
                    self.step_files(Some(id), direction * 3)
                }
                _ => {}
            }
        }
        if matches!(mouse.kind, MouseEventKind::Up(_) | MouseEventKind::Drag(_)) {
            return Ok(Response::Consumed);
        }
        if let Hit::Body(id) = hit {
            if matches!(mouse.kind, MouseEventKind::Down(_))
                && self
                    .window(id)
                    .is_some_and(|w| matches!(w.surface, Surface::Terminal(_)))
            {
                self.child_capture = Some(id);
            }
            let bounds = self.workspace;
            if let Some(w) = self.window_mut(id)
                && let Surface::Terminal(p) = &mut w.surface
            {
                let rect = w.record.body(bounds);
                if !rect.contains(pos) {
                    return Ok(Response::Unchanged);
                }
                let mut local = mouse;
                local.column -= rect.x;
                local.row -= rect.y;
                p.handle_input(&Event::Mouse(local))?;
            }
        }
        Ok(Response::Consumed)
    }
}
