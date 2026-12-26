//! Purpose: Own the desktop and live applications of one Blade Runner session.
//! Input: User input, terminal output, and the session working directory.
//! Output: A composited desktop, or a chat rectangle for the existing agent view.

#[cfg(unix)]
mod control;
#[cfg(unix)]
mod files_app;
#[cfg(unix)]
pub use control::{DesktopArgs, run};
mod attention;
pub(crate) use attention::{Approval, ChildLink};
mod directory;
mod geometry;
#[cfg(unix)]
mod host;
mod selection;
#[cfg(not(unix))]
use super::terminal_pane::TerminalPane as DesktopPane;
#[cfg(unix)]
use host::DesktopPane;
#[cfg(unix)]
pub use host::maybe_run_host;
mod dock_animation;
mod input;
mod render;
mod state;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ratatui::layout::{Position, Rect};
use uuid::Uuid;

use directory::Directory;
use dock_animation::{Direction, DockAnimation};
use geometry::{ChatLayout, Drag, Geometry, Placement};
use state::{App, Layout, Pin, Preferences, WindowRecord};

const FIRST_PIN_ROW: usize = 6;

enum Surface {
    Terminal(DesktopPane),
    Files(Directory),
    Settings,
    Text(String),
    Results {
        rows: Vec<state::ViewRow>,
        selected: usize,
    },
    Stopped,
}

struct Window {
    record: WindowRecord,
    surface: Surface,
    approvals: Vec<Approval>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Hit {
    Canvas,
    File(Option<Uuid>, usize),
    Body(Uuid),
    Title(Uuid),
    Resize(Uuid),
    Grip(Uuid),
    ChatTitle,
    ChatResize,
    ChatGrip,
    RedockChat,
    ZoomChat,
    HideChat,
    Minimize(Uuid),
    Maximize(Uuid),
    Close(Uuid),
    Pin(usize),
    NewInstance(usize),
    Restore(Uuid),
    Avatar,
    Chat,
    Back,
    Dock,
    DockPage(usize),
    Parent(Option<Uuid>),
    SetFolder(Uuid),
    Location(Option<Uuid>),
    Complete(String),
    Shortcut(usize),
    ResultRow(Uuid, usize),
    Attention(Uuid, Option<Approval>),
    Setting(usize),
    Restart(Uuid),
}

enum Edit {
    Folder(Option<Uuid>),
    AddPin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dock {
    Hidden,
    Hovered,
    Focused,
}

pub(crate) enum Response {
    Consumed,
    Unchanged,
    Chat,
    PlayVideo(PathBuf),
    OpenVideo(PathBuf),
    Draft(String),
    Investigate(String),
}

pub(crate) struct Desktop {
    pub(crate) visible: bool,
    session: String,
    state_dir: PathBuf,
    _owner: File,
    #[cfg(unix)]
    control: control::Control,
    shortcuts: Vec<state::Shortcut>,
    selected_shortcut: Option<usize>,
    directory: Directory,
    preferences: Preferences,
    saved_preferences: Preferences,
    preferences_poll: std::time::Instant,
    windows: Vec<Window>,
    focused: Option<Uuid>,
    chat_open: bool,
    chat_layout: ChatLayout,
    chat_focus: bool,
    dock: Dock,
    dock_index: usize,
    dock_animation: Option<DockAnimation>,
    leader: bool,
    area: Rect,
    workspace: Rect,
    rail: Rect,
    hits: Vec<(Rect, Hit)>,
    pointer: Option<Position>,
    child_capture: Option<Uuid>,
    chat_capture: bool,
    commands: Vec<String>,
    command_index: usize,
    command_search: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    drag: Option<Drag>,
    selection: Option<selection::Selection>,
    file_drag: Option<PathBuf>,
    last_file_click: Option<(Option<Uuid>, PathBuf, std::time::Instant)>,
    edit: Option<(Edit, String)>,
    settings_row: usize,
    menu_index: Option<usize>,
    instances: Option<usize>,
    approval_poll: Option<std::time::Instant>,
    pub(crate) message: Option<String>,
    dirty: bool,
}

impl Desktop {
    /// Purpose: Restore the layout for this session and load user-wide preferences.
    /// Input: Stable session ID, project folder and user state directory.
    /// Output: A desktop whose restored commands wait for an explicit launch.
    pub(crate) fn open(session: &str, cwd: &Path, root: PathBuf) -> Result<Self> {
        let session = blake3::hash(session.as_bytes()).to_hex().to_string();
        let session_dir = root.join("sessions");
        std::fs::create_dir_all(&session_dir)?;
        let owner = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(session_dir.join(format!("{session}.lock")))?;
        owner
            .try_lock()
            .context("Another Blade Runner client owns this session's desktop")?;
        let layout: Layout =
            state::load(&root.join("sessions").join(&session))?.unwrap_or_else(|| Layout {
                version: state::layout_version(),
                folder: cwd.to_owned(),
                windows: vec![],
                shortcuts: vec![],
                chat: ChatLayout::default(),
            });
        anyhow::ensure!(
            layout.version == state::layout_version(),
            "Unsupported desktop layout version"
        );
        let pref_path = root.join("preferences.json");
        let preferences = match state::load(&pref_path)? {
            Some(prefs) => prefs,
            None => {
                let prefs = Preferences::default();
                state::update_preferences(&root, &prefs, &prefs)?
            }
        };
        let windows: Vec<_> = layout
            .windows
            .into_iter()
            .map(|record| {
                let surface = match &record.app {
                    App::Files => Surface::Files(Directory::new(record.cwd.clone())),
                    App::Settings => Surface::Settings,
                    App::Results(rows) => Surface::Results {
                        rows: rows.clone(),
                        selected: 0,
                    },
                    _ => {
                        #[cfg(unix)]
                        if let Some(instance) = record.instance
                            && let Ok(Some(pane)) = DesktopPane::restore(instance, &root)
                        {
                            Surface::Terminal(pane)
                        } else {
                            Surface::Stopped
                        }
                        #[cfg(not(unix))]
                        {
                            Surface::Stopped
                        }
                    }
                };
                Window {
                    record,
                    surface,
                    approvals: vec![],
                }
            })
            .collect();
        let focused = windows
            .iter()
            .rev()
            .find(|w| !w.record.minimized)
            .map(|w| w.record.id);
        Ok(Self {
            visible: true,
            session,
            state_dir: root,
            _owner: owner,
            shortcuts: layout.shortcuts,
            selected_shortcut: None,
            #[cfg(unix)]
            control: control::Control::new()?,
            directory: Directory::new(layout.folder),
            saved_preferences: preferences.clone(),
            preferences_poll: std::time::Instant::now(),
            preferences,
            windows,
            focused,
            chat_open: false,
            chat_layout: layout.chat,
            chat_focus: false,
            dock: Dock::Hidden,
            dock_index: 0,
            dock_animation: None,
            leader: false,
            area: Rect::default(),
            workspace: Rect::default(),
            rail: Rect::default(),
            hits: vec![],
            pointer: None,
            child_capture: None,
            chat_capture: false,
            commands: vec![],
            command_search: None,
            command_index: 0,
            drag: None,
            file_drag: None,
            selection: None,
            last_file_click: None,
            edit: None,
            settings_row: 0,
            menu_index: None,
            instances: None,
            approval_poll: None,
            message: None,
            dirty: false,
        })
    }

    pub(crate) fn toggle(&mut self) {
        self.visible = !self.visible;
        self.drag = None;
        self.child_capture = None;
        self.chat_capture = false;
        self.file_drag = None;
        self.leader = false;
        self.dock = Dock::Hidden;
        self.dock_animation = None;
        if !self.visible {
            self.flush();
        }
    }

    pub(crate) fn needs_tick(&self) -> bool {
        self.dirty
            || self.dock_animation.is_some()
            || self
                .windows
                .iter()
                .any(|w| matches!(&w.surface, Surface::Terminal(p) if p.is_running()))
    }

    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = self.directory.poll(self.visible);
        #[cfg(unix)]
        {
            changed |= self.poll_control();
        }
        if let Some(rx) = &self.command_search
            && let Ok(commands) = rx.try_recv()
        {
            self.commands = commands;
            self.command_search = None;
            changed = true;
        }
        let now = std::time::Instant::now();
        if let Some(animation) = &self.dock_animation {
            // Request one last frame for the live window or the hidden dock.
            changed = true;
            if animation.finished(now) {
                self.dock_animation = None;
            }
        }
        if self.visible && now.duration_since(self.preferences_poll).as_secs() >= 1 {
            self.preferences_poll = now;
            if let Ok(Some(prefs)) =
                state::load::<Preferences>(&self.state_dir.join("preferences.json"))
                && self.saved_preferences != prefs
            {
                self.saved_preferences = prefs.clone();
                self.preferences = prefs;
                self.settings_row = self
                    .settings_row
                    .min(FIRST_PIN_ROW + self.preferences.pins.len() - 1);
                self.dock_index = 0;
                changed = true;
            }
        }
        let check_approvals = self
            .approval_poll
            .is_none_or(|t| now.duration_since(t).as_millis() >= 200);
        if check_approvals {
            self.approval_poll = Some(now);
        }
        for window in &mut self.windows {
            match &mut window.surface {
                Surface::Files(dir) => {
                    changed |= dir.poll(self.visible && !window.record.minimized)
                }
                Surface::Terminal(pane) => {
                    let output = pane.poll();
                    if window.record.app == App::Agent && check_approvals {
                        let pending = if pane.is_running() {
                            attention::pending(&self.state_dir, window.record.id)
                        } else {
                            vec![]
                        };
                        changed |= pending != window.approvals;
                        window.approvals = pending;
                    }
                    changed |= output && !window.record.minimized;
                    let hidden = window.record.minimized || !self.visible;
                    if pane.failure.revision > window.record.seen_failure {
                        window.record.seen_failure = pane.failure.revision;
                        self.dirty = true;
                        if hidden {
                            window.record.failure = Some(pane.failure.output.clone());
                            changed = true;
                        }
                    }
                    if !window.record.exit_observed
                        && pane.finished_output()
                        && let Some(code) = pane.exit_code
                    {
                        window.record.exit_observed = true;
                        self.dirty = true;
                        if code != 0 && hidden {
                            let snapshot = pane.snapshot();
                            let start = snapshot
                                .ceil_char_boundary(snapshot.len().saturating_sub(16 * 1024));
                            window.record.failure =
                                Some(format!("Exit status {code}\n{}", &snapshot[start..]));
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if self.dirty && self.drag.is_none() {
            self.flush();
        }
        changed && self.visible
    }

    fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        let layout = Layout {
            version: state::layout_version(),
            folder: self.directory.path.clone(),
            chat: self.chat_layout,
            shortcuts: self.shortcuts.clone(),
            windows: self.windows.iter().map(|w| w.record.clone()).collect(),
        };
        if let Err(e) = state::save(
            &self.state_dir.join("sessions").join(&self.session),
            &layout,
        ) {
            self.message = Some(format!("Could not save desktop: {e}"));
        }
        self.dirty = false;
    }

    fn save_preferences(&mut self) {
        match state::update_preferences(&self.state_dir, &self.saved_preferences, &self.preferences)
        {
            Ok(prefs) => {
                self.saved_preferences = prefs.clone();
                self.preferences = prefs;
            }
            Err(error) => {
                self.preferences = self.saved_preferences.clone();
                self.message = Some(format!("Could not save settings: {error}"));
            }
        }
    }

    fn launch(&mut self, pin: Pin) -> Result<()> {
        let cwd = match &pin.app {
            App::Command {
                cwd: Some(path), ..
            } => path.clone(),
            _ => self.directory.path.clone(),
        };
        self.open_window(pin, cwd)
    }

    fn open_window(&mut self, pin: Pin, cwd: PathBuf) -> Result<()> {
        let record = self.record(pin, cwd);
        let surface = self.start(&record)?;
        self.focused = Some(record.id);
        self.windows.push(Window {
            record,
            surface,
            approvals: vec![],
        });
        self.chat_focus = false;
        self.dock = Dock::Hidden;
        self.dirty = true;
        Ok(())
    }

    fn record(&self, pin: Pin, cwd: PathBuf) -> WindowRecord {
        WindowRecord {
            id: Uuid::new_v4(),
            name: pin.name,
            app: pin.app,
            cwd,
            geometry: Geometry::new(self.workspace, self.windows.len()),
            minimized: false,
            seen_failure: 0,
            exit_observed: false,
            failure: None,
            instance: Some(Uuid::new_v4()),
        }
    }

    fn start(&self, record: &WindowRecord) -> Result<Surface> {
        let (program, args) = match &record.app {
            App::Files => return Ok(Surface::Files(Directory::new(record.cwd.clone()))),
            App::Settings => return Ok(Surface::Settings),
            App::Results(rows) => {
                return Ok(Surface::Results {
                    rows: rows.clone(),
                    selected: 0,
                });
            }
            App::Preview(path) => {
                anyhow::ensure!(path.is_file(), "A regular file is required for preview");
                let mut bytes = Vec::new();
                File::open(path)?.take(128 * 1024).read_to_end(&mut bytes)?;
                return Ok(Surface::Text(String::from_utf8_lossy(&bytes).into_owned()));
            }
            App::Agent => {
                attention::clear(&self.state_dir, record.id)?;
                (
                    std::env::current_exe()?.to_string_lossy().into_owned(),
                    vec![
                        "--fullscreen".into(),
                        "--desktop-parent-window".into(),
                        record.id.to_string(),
                        "--session-id".into(),
                        Uuid::new_v4().to_string(),
                    ],
                )
            }
            App::Shell => (
                std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
                vec![],
            ),
            App::Command { program, args, .. } => (program.clone(), args.clone()),
        };
        let rect = record.geometry.rect(self.workspace);
        #[cfg(unix)]
        let pane = DesktopPane::launch(
            record.instance.context("Missing terminal instance")?,
            &self.state_dir,
            program,
            args,
            record.cwd.clone(),
            (rect.width.saturating_sub(2), rect.height.saturating_sub(2)),
        )
        .with_context(|| format!("Could not open {}", record.name))?;
        #[cfg(not(unix))]
        let argv = args.iter().map(std::ffi::OsStr::new).collect::<Vec<_>>();
        #[cfg(not(unix))]
        let pane = DesktopPane::spawn(
            &program,
            &argv,
            &record.cwd,
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(2),
        )
        .with_context(|| format!("Could not open {}", record.name))?;
        Ok(Surface::Terminal(pane))
    }

    fn command_choices(&self) -> Vec<String> {
        let Some((Edit::AddPin, query)) = &self.edit else {
            return vec![];
        };
        self.commands
            .iter()
            .filter(|name| name.starts_with(query.as_str()))
            .take(64)
            .cloned()
            .collect()
    }

    fn window(&self, id: Uuid) -> Option<&Window> {
        self.windows.iter().find(|w| w.record.id == id)
    }

    fn window_mut(&mut self, id: Uuid) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.record.id == id)
    }

    fn focus(&mut self, id: Uuid) {
        let Some(index) = self.windows.iter().position(|w| w.record.id == id) else {
            return;
        };
        self.dock_animation = None;
        let mut window = self.windows.remove(index);
        if window.record.minimized {
            self.dock_index = 0;
        }
        window.record.minimized = false;
        self.windows.push(window);
        self.focused = Some(id);
        self.chat_focus = false;
        self.dock = Dock::Hidden;
        self.dirty = true;
    }

    /// Purpose: Hide the window immediately and show its path to the dock.
    /// Input: The window ID from the title bar, keyboard, or desktop command.
    /// Output: The desktop transfers focus and saves only the final placement.
    fn minimize(&mut self, id: Uuid) {
        let Some(index) = self
            .windows
            .iter()
            .position(|w| w.record.id == id && !w.record.minimized)
        else {
            return;
        };
        self.windows[index].record.minimized = true;
        if self.visible && !self.workspace.is_empty() {
            // Reveal the destination even when the dock spans several pages.
            self.dock_index = self.preferences.pins.len()
                + self.windows[..index]
                    .iter()
                    .filter(|w| w.record.minimized)
                    .count();
            self.dock_animation =
                self.window_animation(index, Hit::Restore(id), Direction::Minimize);
        }
        self.focus_after_removal(id);
        self.dirty = true;
    }

    /// Purpose: Restore a minimized window from its dock entry or app pin.
    /// Input: The window ID and the dock item that the user chose.
    /// Output: The window has focus immediately. Only the image moves.
    fn restore_from_dock(&mut self, id: Uuid, source: Hit) {
        self.menu_index = None;
        let Some(index) = self
            .windows
            .iter()
            .position(|w| w.record.id == id && w.record.minimized)
        else {
            self.focus(id);
            return;
        };
        // Capture the page before focus removes the dock entry and changes the window order.
        let animation = match self.dock_animation.take() {
            Some(mut animation) if animation.window == id && source == Hit::Restore(id) => {
                animation.reverse(std::time::Instant::now());
                Some(animation)
            }
            _ => self.window_animation(index, source, Direction::Restore),
        };
        self.focus(id);
        self.dock_animation = animation;
    }

    fn focus_after_removal(&mut self, id: Uuid) {
        if self.focused == Some(id) {
            self.focused = self
                .windows
                .iter()
                .rev()
                .find(|w| !w.record.minimized)
                .map(|w| w.record.id);
        }
    }

    fn directory_for(&mut self, id: Option<Uuid>) -> Option<&mut Directory> {
        match id {
            None => Some(&mut self.directory),
            Some(id) => match &mut self.window_mut(id)?.surface {
                Surface::Files(dir) => Some(dir),
                _ => None,
            },
        }
    }

    fn navigate(&mut self, id: Option<Uuid>, path: PathBuf) -> Result<()> {
        anyhow::ensure!(path.is_dir(), "Folder unavailable: {}", path.display());
        if id.is_none() {
            self.selected_shortcut = None;
        }
        if let Some(dir) = self.directory_for(id) {
            *dir = Directory::new(path.clone());
            if let Some(id) = id
                && let Some(w) = self.window_mut(id)
            {
                w.record.cwd = path;
            }
            self.dirty = true;
        }
        Ok(())
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !state::load::<Preferences>(&self.state_dir.join("preferences.json"))
            .ok()
            .flatten()
            .map_or(self.preferences.reconnect, |p| p.reconnect)
        {
            for window in &mut self.windows {
                if let Surface::Terminal(pane) = &mut window.surface {
                    if let Err(error) = pane.close() {
                        tracing::warn!(%error,"could not stop desktop app");
                    }
                    window.record.instance = None;
                    self.dirty = true;
                }
            }
        }
        self.flush();
    }
}

#[cfg(test)]
mod tests;
