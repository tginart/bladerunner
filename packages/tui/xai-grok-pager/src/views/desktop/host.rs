//! Keep a PTY and its emulator in a small local process. Clients attach through a
//! private Unix socket. The last client applies the saved quit preference.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use crossterm::event::Event;
use ratatui::{
    buffer::{Buffer, Cell},
    layout::Rect,
    style::Modifier,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use super::{Preferences, state};
use crate::views::terminal_pane::{ReportedFailure, TerminalPane};

const INTERVAL: Duration = Duration::from_millis(25);
const MAX_PACKET: usize = 32 * 1024 * 1024;
const WORKER_ARG: &str = "--desktop-pty-host";

#[derive(Deserialize, Serialize)]
struct Launch {
    instance: Uuid,
    root: PathBuf,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    size: (u16, u16),
}

#[derive(Serialize, Deserialize)]
enum Request {
    Update {
        revision: u64,
        events: Vec<Event>,
        size: Option<(u16, u16)>,
    },
    Close,
}

#[derive(Clone, Serialize, Deserialize)]
struct Screen {
    revision: u64,
    size: (u16, u16),
    cursor: Option<(u16, u16)>,
    cells: Vec<(u32, Cell)>,
    status: Option<u32>,
    #[serde(default)]
    output_pending: bool,
    #[serde(default)]
    failure: ReportedFailure,
    error: Option<String>,
}

impl Screen {
    fn capture(pane: &TerminalPane, size: (u16, u16), revision: u64) -> Self {
        let area = Rect::new(0, 0, size.0, size.1);
        let mut buf = Buffer::empty(area);
        pane.render(&mut buf, area, false);
        let mut cells = Vec::<(u32, Cell)>::new();
        for cell in buf.content {
            if let Some((count, previous)) = cells.last_mut()
                && *previous == cell
            {
                *count += 1;
            } else {
                cells.push((1, cell));
            }
        }
        Self {
            revision,
            size,
            cursor: pane.cursor(),
            cells,
            failure: pane.failure.clone(),
            status: pane.exit_code,
            output_pending: !pane.finished_output(),
            error: pane.error.clone(),
        }
    }

    fn buffer(&self) -> Result<Buffer> {
        let size = limited_size(self.size);
        ensure!(self.size == size, "Invalid terminal dimensions");
        let area = Rect::new(0, 0, size.0, size.1);
        let mut buf = Buffer::empty(area);
        let mut index = 0usize;
        for (count, cell) in &self.cells {
            let end = index
                .checked_add(*count as usize)
                .context("Invalid screen")?;
            buf.content
                .get_mut(index..end)
                .context("Invalid terminal screen")?
                .fill(cell.clone());
            index = end;
        }
        ensure!(index == buf.content.len(), "Incomplete terminal screen");
        Ok(buf)
    }
}

enum Input {
    Event(Event),
    Resize(u16, u16),
}

pub(super) struct DesktopPane {
    input: Option<mpsc::SyncSender<Input>>,
    updates: mpsc::Receiver<Result<Screen>>,
    buffer: Buffer,
    cursor: Option<(u16, u16)>,
    size: (u16, u16),
    pub exit_code: Option<u32>,
    output_pending: bool,
    pub failure: ReportedFailure,
    pub error: Option<String>,
    instance: Uuid,
    root: PathBuf,
}

impl DesktopPane {
    /// Start one process host and wait until it has successfully opened the child.
    pub(super) fn launch(
        instance: Uuid,
        root: &Path,
        program: String,
        args: Vec<String>,
        cwd: PathBuf,
        size: (u16, u16),
    ) -> Result<Self> {
        let launch = Launch {
            instance,
            root: root.to_owned(),
            program,
            args,
            cwd,
            size: limited_size(size),
        };
        let mut command = Command::new(std::env::current_exe()?);
        // A nested shell owns a new PTY even when the outer pager runs in tmux.
        command
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .arg(WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        // A desktop host can outlive the UI. Its own ProcessScope owns the terminal child.
        #[allow(clippy::disallowed_methods)]
        let mut child = command.spawn()?;
        let result = (|| -> Result<Self> {
            write_packet(
                child.stdin.take().context("Host input unavailable")?,
                &launch,
            )?;
            let ready: Result<(), String> =
                read_packet(child.stdout.take().context("Host output unavailable")?)?;
            ready.map_err(anyhow::Error::msg)?;
            Self::connect(instance, root)
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        thread::Builder::new()
            .name("desktop-host-reap".into())
            .spawn(move || {
                if let Err(error) = child.wait() {
                    tracing::warn!(%error,"could not reap desktop host");
                }
            })?;
        result
    }

    pub(super) fn restore(instance: Uuid, root: &Path) -> Result<Option<Self>> {
        match Self::connect(instance, root) {
            Ok(pane) => Ok(Some(pane)),
            Err(error) => {
                if let Some(screen) = state::load::<Screen>(&final_path(root, instance))? {
                    let (_, rx) = mpsc::channel();
                    let mut pane = Self::new(instance, root, None, rx);
                    pane.apply(screen)?;
                    return Ok(Some(pane));
                }
                tracing::debug!(%error,%instance,"desktop process is no longer live");
                Ok(None)
            }
        }
    }

    fn connect(instance: Uuid, root: &Path) -> Result<Self> {
        let mut stream = UnixStream::connect(socket_dir(instance).join("pty"))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        write_packet(&mut stream, &instance)?;
        let (tx, rx) = mpsc::sync_channel(256);
        let (frames, updates) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("desktop-terminal-client".into())
            .spawn(move || {
                if let Err(error) = exchange(stream, rx, &frames) {
                    let _ = frames.send(Err(error));
                }
            })?;
        Ok(Self::new(instance, root, Some(tx), updates))
    }

    fn new(
        instance: Uuid,
        root: &Path,
        input: Option<mpsc::SyncSender<Input>>,
        updates: mpsc::Receiver<Result<Screen>>,
    ) -> Self {
        Self {
            instance,
            root: root.to_owned(),
            input,
            updates,
            buffer: Buffer::empty(Rect::default()),
            cursor: None,
            size: (0, 0),
            failure: Default::default(),
            exit_code: None,
            output_pending: false,
            error: None,
        }
    }

    fn apply(&mut self, screen: Screen) -> Result<()> {
        self.buffer = screen.buffer()?;
        self.cursor = screen.cursor;
        self.failure = screen.failure;
        self.exit_code = screen.status;
        self.output_pending = screen.output_pending;
        self.error = screen.error;
        Ok(())
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(result) = self.updates.try_recv() {
            if let Err(error) = result.and_then(|screen| self.apply(screen)) {
                self.error = Some(format!("{error:#}"));
                self.input = None;
            }
            changed = true;
        }
        changed
    }

    pub(super) fn handle_input(&self, event: &Event) -> Result<()> {
        if let Some(tx) = &self.input
            && self.exit_code.is_none()
        {
            tx.try_send(Input::Event(event.clone()))
                .context("Terminal input queue unavailable")?;
        }
        Ok(())
    }

    pub(super) fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        let size = limited_size((cols, rows));
        if self.size != size {
            if let Some(tx) = &self.input {
                tx.try_send(Input::Resize(size.0, size.1))
                    .context("Resize queue unavailable")?;
            }
            self.size = size;
        }
        Ok(())
    }

    pub(super) fn render(&self, buf: &mut Buffer, area: Rect, focused: bool) {
        for y in 0..area.height.min(self.buffer.area.height) {
            for x in 0..area.width.min(self.buffer.area.width) {
                buf[(area.x + x, area.y + y)] = self.buffer[(x, y)].clone();
            }
        }
        if focused
            && let Some((x, y)) = self.cursor
            && x < area.width
            && y < area.height
        {
            buf[(area.x + x, area.y + y)]
                .modifier
                .toggle(Modifier::REVERSED);
        }
    }

    pub(super) fn snapshot(&self) -> String {
        let mut rows = Vec::new();
        for y in 0..self.buffer.area.height {
            let mut row = String::new();
            let mut x = 0;
            while x < self.buffer.area.width {
                let symbol = self.buffer[(x, y)].symbol();
                row.push_str(symbol);
                x += unicode_width::UnicodeWidthStr::width(symbol).clamp(1, 2) as u16;
            }
            rows.push(row.trim_end().to_owned());
        }
        rows.join("\n").trim_end().to_owned()
    }

    pub(super) fn finished_output(&self) -> bool {
        self.exit_code.is_some() && !self.output_pending
    }

    pub(super) fn is_running(&self) -> bool {
        self.input.is_some() && self.exit_code.is_none()
    }

    pub(super) fn close(&mut self) -> Result<()> {
        if self.input.take().is_some()
            && let Ok(mut stream) = UnixStream::connect(socket_dir(self.instance).join("pty"))
        {
            stream.set_write_timeout(Some(Duration::from_secs(1)))?;
            write_packet(&mut stream, &self.instance)?;
            write_packet(stream, &Request::Close)?;
        }
        match fs::remove_file(final_path(&self.root, self.instance)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn exchange(
    mut stream: UnixStream,
    rx: mpsc::Receiver<Input>,
    frames: &mpsc::SyncSender<Result<Screen>>,
) -> Result<()> {
    let mut revision = 0;
    let mut pending = None;
    let mut idle_frames = 0u8;
    loop {
        let mut events = Vec::new();
        let mut size = None;
        for input in pending.take().into_iter().chain(rx.try_iter()).take(128) {
            match input {
                Input::Event(event) => events.push(event),
                Input::Resize(cols, rows) => size = Some((cols, rows)),
            }
        }
        if !events.is_empty() || size.is_some() {
            idle_frames = 0;
        }
        write_packet(
            &mut stream,
            &Request::Update {
                revision,
                events,
                size,
            },
        )?;
        let response: Result<Option<Screen>, String> = read_packet(&mut stream)?;
        if let Some(screen) = response.map_err(anyhow::Error::msg)? {
            idle_frames = 0;
            revision = screen.revision;
            // Closing the view drops its frame receiver first. Flush any input
            // already accepted from the user before releasing the connection.
            let _ = frames.send(Ok(screen));
        }
        idle_frames = idle_frames.saturating_add(1);
        let delay = if idle_frames < 8 {
            INTERVAL
        } else {
            Duration::from_millis(100)
        };
        match rx.recv_timeout(delay) {
            Ok(input) => pending = Some(input),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Enter the private host before the usual pager startup touches the terminal.
pub fn maybe_run_host() -> Option<i32> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(WORKER_ARG)) {
        return None;
    }
    let result = read_packet(std::io::stdin().lock()).and_then(run_host);
    Some(if let Err(error) = result {
        let _ = write_packet(
            std::io::stdout().lock(),
            &Result::<(), String>::Err(format!("{error:#}")),
        );
        1
    } else {
        0
    })
}

struct Runtime {
    pane: TerminalPane,
    size: (u16, u16),
    revision: u64,
    clients: usize,
    attached: bool,
    closed: bool,
}

fn run_host(launch: Launch) -> Result<()> {
    let dir = socket_dir(launch.instance);
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let result = serve(&launch, &dir);
    let _ = fs::remove_file(dir.join("pty"));
    let _ = fs::remove_dir(dir);
    result
}

fn serve(launch: &Launch, dir: &Path) -> Result<()> {
    let listener = UnixListener::bind(dir.join("pty"))?;
    listener.set_nonblocking(true)?;
    let size = limited_size(launch.size);
    let args = launch
        .args
        .iter()
        .map(std::ffi::OsStr::new)
        .collect::<Vec<_>>();
    let mut pane = TerminalPane::spawn(&launch.program, &args, &launch.cwd, size.0, size.1)?;
    pane.observe_command_status();
    let runtime = Arc::new(Mutex::new(Runtime {
        pane,
        size,
        revision: 1,
        clients: 0,
        attached: false,
        closed: false,
    }));
    write_packet(std::io::stdout().lock(), &Result::<(), String>::Ok(()))?;
    let started = Instant::now();
    let mut detached_since = None;
    let mut keep_detached = false;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = runtime.clone();
                let instance = launch.instance;
                thread::Builder::new()
                    .name("desktop-pty-connection".into())
                    .spawn(move || {
                        if let Err(error) = serve_lease(stream, &shared, instance) {
                            tracing::debug!(%error,"desktop terminal client disconnected");
                        }
                    })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
        let mut rt = runtime.lock().expect("terminal host lock");
        if rt.closed {
            rt.pane.stop();
            return Ok(());
        }
        if rt.pane.poll() {
            rt.revision = rt.revision.wrapping_add(1).max(1);
        }
        if !rt.attached && started.elapsed() > Duration::from_secs(10) {
            return Ok(());
        }
        if rt.clients == 0 && rt.attached {
            let since = detached_since.get_or_insert_with(Instant::now);
            // Allow a reconnect already in the listen backlog to acquire its lease.
            if !keep_detached && since.elapsed() >= Duration::from_millis(150) {
                keep_detached = state::load::<Preferences>(&launch.root.join("preferences.json"))?
                    .is_some_and(|p| p.reconnect);
                if !keep_detached {
                    rt.pane.stop();
                    return Ok(());
                }
            }
            if keep_detached && rt.pane.finished_output() {
                state::save(
                    &final_path(&launch.root, launch.instance),
                    &Screen::capture(&rt.pane, rt.size, rt.revision),
                )?;
                return Ok(());
            }
        } else {
            detached_since = None;
            keep_detached = false;
        }
        let wait = if rt.clients == 0 {
            Duration::from_millis(45)
        } else {
            INTERVAL
        };
        drop(rt);
        thread::sleep(wait);
    }
}

/// Authenticate a client before it can keep the process alive or send input.
fn serve_lease(mut stream: UnixStream, runtime: &Mutex<Runtime>, instance: Uuid) -> Result<()> {
    // Darwin inherits the listener's nonblocking mode on accept.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    ensure!(
        read_packet::<Uuid>(&mut stream)? == instance,
        "Unknown terminal instance"
    );
    stream.set_read_timeout(None)?;
    {
        let mut rt = runtime.lock().expect("terminal host lock");
        rt.clients += 1;
        rt.attached = true;
    }
    let outcome = handle_client(stream, runtime);
    runtime.lock().expect("terminal host lock").clients -= 1;
    outcome
}

fn handle_client(mut stream: UnixStream, runtime: &Mutex<Runtime>) -> Result<()> {
    stream.set_write_timeout(Some(Duration::from_secs(4)))?;
    loop {
        let request: Request = read_packet(&mut stream)?;
        let mut rt = runtime.lock().expect("terminal host lock");
        let Request::Update {
            revision,
            events,
            size,
        } = request
        else {
            rt.closed = true;
            return Ok(());
        };
        let response = (|| -> Result<Option<Screen>> {
            if let Some(size) = size {
                let size = limited_size(size);
                if rt.size != size {
                    rt.pane.resize(size.0, size.1)?;
                    rt.size = size;
                    rt.revision = rt.revision.wrapping_add(1).max(1);
                }
            }
            if rt.pane.is_running() {
                for event in events {
                    rt.pane.handle_input(&event)?;
                }
            }
            Ok((rt.revision != revision).then(|| Screen::capture(&rt.pane, rt.size, rt.revision)))
        })()
        .map_err(|error| format!("{error:#}"));
        drop(rt);
        write_packet(&mut stream, &response)?;
    }
}

fn socket_dir(instance: Uuid) -> PathBuf {
    Path::new("/tmp").join(format!(
        "br-pty-{}",
        &blake3::hash(instance.as_bytes()).to_hex()[..32]
    ))
}
fn final_path(root: &Path, instance: Uuid) -> PathBuf {
    root.join("finished").join(instance.to_string())
}
fn limited_size(size: (u16, u16)) -> (u16, u16) {
    (size.0.clamp(1, 512), size.1.clamp(1, 256))
}

pub(super) fn write_packet(mut writer: impl Write, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_PACKET, "Desktop message is too large");
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

pub(super) fn read_packet<T: DeserializeOwned>(mut reader: impl Read) -> Result<T> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= MAX_PACKET, "Desktop message is too large");
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /*
    Purpose: Check focus delivery and the final error snapshot without a live shell.
    Input: A desktop with a synthetic terminal and two exit frames.
    Output: Both focus events and the final frame in the failure record.
    */
    #[test]
    fn focused_terminal_receives_focus_and_reports_only_complete_output() {
        use super::super::{App, Desktop, Pin, Surface, Window};

        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::open("focus", root.path(), root.path().join("profile")).unwrap();
        let record = desktop.record(
            Pin {
                name: "Shell".into(),
                app: App::Shell,
            },
            root.path().into(),
        );
        let (tx, rx) = mpsc::sync_channel(4);
        let (frames, updates) = mpsc::channel();
        let pane = DesktopPane::new(record.id, root.path(), Some(tx), updates);
        desktop.focused = Some(record.id);
        desktop.chat_focus = false;
        desktop.windows.push(Window {
            record,
            surface: Surface::Terminal(pane),
            approvals: vec![],
        });
        for event in [Event::FocusLost, Event::FocusGained] {
            desktop.input(&event);
            assert!(matches!(rx.try_recv(), Ok(Input::Event(value)) if value == event));
        }
        desktop.windows[0].record.minimized = true;
        for (revision, output_pending, text) in [(1, true, "a"), (2, false, "b")] {
            let mut cell = Cell::default();
            cell.set_symbol(text);
            frames
                .send(Ok(Screen {
                    revision,
                    size: (1, 1),
                    cells: vec![(1, cell)],
                    cursor: None,
                    status: Some(7),
                    output_pending,
                    failure: Default::default(),
                    error: None,
                }))
                .unwrap();
            desktop.poll();
            assert_eq!(desktop.windows[0].record.exit_observed, !output_pending);
        }
        assert_eq!(
            desktop.windows[0].record.failure.as_deref(),
            Some("Exit status 7\nb")
        );
    }

    // Exercise the shipping host process. Its stdout readiness packet arrives
    // only after the child owns a real PTY and the socket accepts connections.
    fn start(binary: &Path, root: &Path, script: &str) -> (Uuid, std::process::Child, DesktopPane) {
        let id = Uuid::new_v4();
        #[allow(clippy::disallowed_methods)]
        let mut child = Command::new(binary)
            .arg(WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        write_packet(
            child.stdin.take().unwrap(),
            &Launch {
                instance: id,
                root: root.into(),
                cwd: root.into(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                size: (60, 12),
            },
        )
        .unwrap();
        read_packet::<Result<(), String>>(child.stdout.take().unwrap())
            .unwrap()
            .unwrap();
        let pane = DesktopPane::connect(id, root).unwrap();
        (id, child, pane)
    }

    #[track_caller]
    fn until(mut condition: impl FnMut() -> bool) {
        let started = Instant::now();
        while !condition() {
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "Timed out waiting for PTY"
            );
            thread::sleep(INTERVAL);
        }
    }

    #[test]
    #[ignore = "requires the packaged pager in PAGER_BINARY and local PTYs"]
    fn host_stops_or_reconnects_and_preserves_finished_output() {
        let binary = PathBuf::from(std::env::var_os("PAGER_BINARY").expect("set PAGER_BINARY"));
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (_, mut host, mut pane) =
            start(&binary, root, "echo $$ > pid; echo started; exec sleep 15");
        until(|| {
            pane.poll();
            pane.snapshot().contains("started")
        });
        let pid: i32 = std::fs::read_to_string(root.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        drop(pane);
        until(|| host.try_wait().unwrap().is_some());
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );

        let prefs = Preferences {
            reconnect: true,
            ..Preferences::default()
        };
        state::save(&root.join("preferences.json"), &prefs).unwrap();
        let (id, mut host, mut pane) = start(
            &binary,
            root,
            "echo $$ > pid; echo ready; read reply; stty size > size; echo \"$$ $reply\"; exit 7",
        );
        until(|| {
            pane.poll();
            pane.snapshot().contains("ready")
        });
        let pid = std::fs::read_to_string(root.join("pid")).unwrap();
        drop(pane);
        thread::sleep(Duration::from_millis(350));
        let mut reconnected = DesktopPane::restore(id, root).unwrap().unwrap();
        reconnected.resize(42, 10).unwrap();
        reconnected
            .handle_input(&Event::Paste("restored\n".into()))
            .unwrap();
        drop(reconnected);
        until(|| host.try_wait().unwrap().is_some());
        let finished = DesktopPane::restore(id, root).unwrap().unwrap();
        assert_eq!(finished.exit_code, Some(7));
        assert!(
            finished
                .snapshot()
                .contains(&format!("{} restored", pid.trim()))
        );
        assert_eq!(
            fs::read_to_string(root.join("size")).unwrap().trim(),
            "10 42"
        );
    }
}
