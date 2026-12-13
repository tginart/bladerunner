//! Route typed desktop operations from the owning session to its pager.
//! A command launched by the agent inherits its shell tool's execution environment.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::host::{DesktopPane, read_packet, write_packet};
use super::{App, Desktop, Pin, Placement, Surface, Window, WindowRecord};

#[derive(Debug, Clone, Args)]
pub struct DesktopArgs {
    /// Connection supplied by the owning Blade Runner session.
    #[arg(long, env = "BLADERUNNER_DESKTOP_CONNECTION")]
    connection: Option<Uuid>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Subcommand)]
enum Command {
    /// Browse a folder in a stand-alone terminal window.
    Files { path: Option<PathBuf> },
    /// Inspect the desktop or the visible contents of one terminal.
    Inspect { window: Option<Uuid> },
    /// Place a window, change its focus, or hide it in the dock.
    Arrange {
        window: Uuid,
        #[arg(value_enum)]
        action: Arrangement,
        /// Floating bounds in terminal cells (x y width height).
        #[arg(long, num_args = 4)]
        rect: Vec<u16>,
    },
    /// Draw a clickable list. Read an array of label/detail objects from stdin.
    Draw { title: String },
    /// Start the executable in this shell's environment and attach it to the desktop.
    Run {
        #[arg(long)]
        title: Option<String>,
        #[arg(required = true, last = true)]
        argv: Vec<String>,
    },
    /// Add a command shortcut to the displayed folder.
    Shortcut {
        name: String,
        #[arg(required = true, last = true)]
        argv: Vec<String>,
    },
    /// Remove a command shortcut from the displayed folder.
    Unlink { name: String },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, clap::ValueEnum)]
enum Arrangement {
    Focus,
    Minimize,
    Maximize,
    Restore,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Float,
}

use super::state::ViewRow;

#[derive(Serialize, Deserialize)]
enum Operation {
    Inspect(Option<Uuid>),
    Arrange(Uuid, Arrangement, Vec<u16>),
    Draw(String, Vec<ViewRow>),
    Prepare(Pin, PathBuf),
    Attach(Uuid),
    Shortcut(Pin),
    Unlink(String),
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    connection: Uuid,
    id: Uuid,
    op: Operation,
}

struct Pending {
    request: Envelope,
    reply: mpsc::Sender<Result<Value, String>>,
    expires: Instant,
}

pub(super) struct Control {
    pub connection: Uuid,
    listener: UnixListener,
    directory: PathBuf,
    tx: mpsc::SyncSender<Pending>,
    rx: mpsc::Receiver<Pending>,
    reservations: HashMap<Uuid, (WindowRecord, Instant)>,
    recent: VecDeque<(Uuid, Result<Value, String>)>,
}

impl Control {
    pub fn new() -> Result<Self> {
        let connection = Uuid::new_v4();
        let directory = socket_dir(connection);
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let listener = UnixListener::bind(directory.join("control"))?;
        listener.set_nonblocking(true)?;
        let (tx, rx) = mpsc::sync_channel(32);
        Ok(Self {
            connection,
            directory,
            listener,
            tx,
            rx,
            reservations: HashMap::new(),
            recent: VecDeque::new(),
        })
    }

    fn accept(&self) -> Result<()> {
        for _ in 0..4 {
            let (mut stream, _) = match self.listener.accept() {
                Ok(peer) => peer,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            };
            let tx = self.tx.clone();
            let expected = self.connection;
            std::thread::Builder::new()
                .name("desktop-control".into())
                .spawn(move || {
                    let result = (|| -> Result<Value> {
                        stream.set_nonblocking(false)?;
                        let timeout = Duration::from_secs(5);
                        stream.set_read_timeout(Some(timeout))?;
                        stream.set_write_timeout(Some(timeout))?;
                        let request: Envelope = read_packet(&mut stream)?;
                        ensure!(request.connection == expected, "Unknown desktop connection");
                        let (reply, rx) = mpsc::channel();
                        tx.try_send(Pending {
                            request,
                            reply,
                            expires: Instant::now() + timeout,
                        })
                        .map_err(|_| anyhow::anyhow!("Desktop is busy"))?;
                        rx.recv_timeout(timeout)?.map_err(anyhow::Error::msg)
                    })()
                    .map_err(|e| format!("{e:#}"));
                    let _ = write_packet(stream, &result);
                })?;
        }
        Ok(())
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.directory.join("control"));
        let _ = fs::remove_dir(&self.directory);
    }
}

fn socket_dir(connection: Uuid) -> PathBuf {
    let key = blake3::hash(connection.as_bytes()).to_hex();
    Path::new("/tmp").join(format!("br-desk-{}", &key[..32]))
}

pub fn run(args: DesktopArgs) -> Result<()> {
    use std::io::Read;
    if let Command::Files { path } = args.command {
        return super::files_app::run(path.unwrap_or(std::env::current_dir()?));
    }
    let connection = args
        .connection
        .context("The owning session supplies --connection when /desktop opens")?;
    let cwd = std::env::current_dir()?;
    let request = |op| -> Result<Value> {
        let mut stream = UnixStream::connect(socket_dir(connection).join("control"))
            .context("The desktop owner is unavailable")?;
        stream.set_read_timeout(Some(Duration::from_secs(7)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        write_packet(
            &mut stream,
            &Envelope {
                connection,
                id: Uuid::new_v4(),
                op,
            },
        )?;
        read_packet::<Result<Value, String>>(stream)?.map_err(anyhow::Error::msg)
    };
    let response = match args.command {
        Command::Files { .. } => unreachable!(),
        Command::Inspect { window } => request(Operation::Inspect(window))?,
        Command::Arrange {
            window,
            action,
            rect,
        } => request(Operation::Arrange(window, action, rect))?,
        Command::Draw { title } => {
            let mut data = Vec::new();
            std::io::stdin()
                .take(128 * 1024 + 1)
                .read_to_end(&mut data)?;
            ensure!(data.len() <= 128 * 1024, "Result list exceeds 128 KiB");
            request(Operation::Draw(title, serde_json::from_slice(&data)?))?
        }
        Command::Shortcut { name, argv } => {
            request(Operation::Shortcut(command_pin(name, &cwd, &argv)?))?
        }
        Command::Unlink { name } => request(Operation::Unlink(name))?,
        Command::Run { title, argv } => {
            let pin = command_pin(title.unwrap_or_else(|| argv[0].clone()), &cwd, &argv)?;
            let prepared = request(Operation::Prepare(pin, cwd.clone()))?;
            let id: Uuid = serde_json::from_value(prepared["instance"].clone())?;
            let root = xai_grok_config::grok_home().join("desktop");
            let mut pane = DesktopPane::launch(
                id,
                &root,
                argv[0].clone(),
                argv[1..].to_vec(),
                cwd,
                (80, 24),
            )?;
            match request(Operation::Attach(id)) {
                Ok(value) => value,
                Err(error) => {
                    pane.close()?;
                    return Err(error);
                }
            }
        }
    };
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

fn command_pin(name: String, cwd: &Path, argv: &[String]) -> Result<Pin> {
    let (program, args) = argv.split_first().context("Missing executable")?;
    ensure!(
        !program.is_empty() && !name.is_empty(),
        "Name and executable are required"
    );
    Ok(Pin {
        name,
        app: App::Command {
            program: program.clone(),
            args: args.to_vec(),
            cwd: Some(cwd.to_owned()),
        },
    })
}

impl Desktop {
    pub(crate) fn connection(&self) -> Uuid {
        self.control.connection
    }

    pub(super) fn poll_control(&mut self) -> bool {
        if let Err(error) = self.control.accept() {
            self.message = Some(error.to_string());
            return true;
        }
        if self.drag.is_some() {
            return false;
        }
        let mut changed = false;
        while let Ok(pending) = self.control.rx.try_recv() {
            let result = if let Some((_, result)) = self
                .control
                .recent
                .iter()
                .find(|(id, _)| *id == pending.request.id)
            {
                result.clone()
            } else if Instant::now() >= pending.expires {
                Err("Request expired".into())
            } else {
                changed |= !matches!(pending.request.op, Operation::Inspect(_));
                let result = self
                    .operate(pending.request.op)
                    .map_err(|error| format!("{error:#}"));
                if self.control.recent.len() == 16 {
                    self.control.recent.pop_front();
                }
                self.control
                    .recent
                    .push_back((pending.request.id, result.clone()));
                result
            };
            let _ = pending.reply.send(result);
        }
        changed
    }

    fn operate(&mut self, op: Operation) -> Result<Value> {
        match op {
            Operation::Inspect(None) => {
                Ok(json!({"folder":self.directory.path,"focus":self.focused,
                "chat_focused":self.chat_focus,"visible":self.visible,
                "selected_file":self.directory.entries.get(self.directory.selected).map(|e|&e.path),
                "pins":self.preferences.pins,"shortcuts":self.shortcuts,
                "windows":self.windows.iter().map(|w|self.window_info(w)).collect::<Vec<_>>()}))
            }
            Operation::Inspect(Some(id)) => {
                let w = self.window(id).context("Window has closed")?;
                let text = match &w.surface {
                    Surface::Terminal(p) => p.snapshot(),
                    Surface::Text(text) => text.clone(),
                    Surface::Files(dir) => dir
                        .entries
                        .iter()
                        .take(200)
                        .map(|e| e.path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    Surface::Settings => serde_json::to_string(&self.preferences)?,
                    Surface::Results { rows, selected } => {
                        serde_json::to_string(&json!({"rows":rows,"selected":selected}))?
                    }
                    Surface::Stopped => "Stopped".into(),
                };
                let mut info = self.window_info(w);
                let mut end = text.len().min(16 * 1024);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                info["screen"] = json!(&text[..end]);
                info["truncated"] = json!(end < text.len());
                Ok(info)
            }
            Operation::Arrange(id, action, rect) => {
                ensure!(self.window(id).is_some(), "Window has closed");
                match action {
                    Arrangement::Focus => self.focus(id),
                    Arrangement::Minimize => {
                        self.window_mut(id).unwrap().record.minimized = true;
                        if self.focused == Some(id) {
                            self.focused = self
                                .windows
                                .iter()
                                .rev()
                                .find(|w| !w.record.minimized)
                                .map(|w| w.record.id);
                        }
                    }
                    _ => {
                        let w = self.window_mut(id).unwrap();
                        w.record.minimized = false;
                        let g = &mut w.record.geometry;
                        match action {
                            Arrangement::Maximize => {
                                if g.placement != Placement::Maximized {
                                    g.maximize();
                                }
                            }
                            Arrangement::Restore => {
                                if g.placement == Placement::Maximized {
                                    g.maximize();
                                }
                            }
                            Arrangement::Float => {
                                let [x, y, width, height] = rect.as_slice() else {
                                    bail!("Float requires --rect X Y WIDTH HEIGHT");
                                };
                                g.x = *x;
                                g.y = *y;
                                g.width = *width;
                                g.height = *height;
                                g.placement = Placement::Floating;
                            }
                            Arrangement::Left => g.placement = Placement::Left,
                            Arrangement::Right => g.placement = Placement::Right,
                            Arrangement::Top => g.placement = Placement::Top,
                            Arrangement::Bottom => g.placement = Placement::Bottom,
                            Arrangement::TopLeft => g.placement = Placement::TopLeft,
                            Arrangement::TopRight => g.placement = Placement::TopRight,
                            Arrangement::BottomLeft => g.placement = Placement::BottomLeft,
                            Arrangement::BottomRight => g.placement = Placement::BottomRight,
                            _ => unreachable!(),
                        }
                    }
                }
                self.dirty = true;
                Ok(self.window_info(self.window(id).unwrap()))
            }
            Operation::Draw(title, rows) => {
                ensure!(
                    rows.len() <= 256
                        && rows
                            .iter()
                            .all(|r| r.label.len() <= 512 && r.detail.len() <= 4096),
                    "Result list is too large"
                );
                let pin = Pin {
                    name: title,
                    app: App::Results(rows.clone()),
                };
                let record = self.record(pin, self.directory.path.clone());
                let id = record.id;
                self.add_background(record, Surface::Results { rows, selected: 0 });
                Ok(json!({"window":id}))
            }
            Operation::Prepare(pin, cwd) => {
                ensure!(
                    matches!(pin.app, App::Command { .. }),
                    "Expected terminal command"
                );
                self.control
                    .reservations
                    .retain(|_, (_, time)| time.elapsed() < Duration::from_secs(30));
                ensure!(
                    self.control.reservations.len() < 32,
                    "Too many pending launches"
                );
                let record = self.record(pin, cwd);
                let id = record.instance.unwrap();
                self.control
                    .reservations
                    .insert(id, (record, Instant::now()));
                Ok(json!({"instance":id}))
            }
            Operation::Attach(instance) => {
                let (record, time) = self
                    .control
                    .reservations
                    .remove(&instance)
                    .context("Unknown launch reservation")?;
                ensure!(
                    time.elapsed() < Duration::from_secs(30),
                    "Launch reservation expired"
                );
                let pane = DesktopPane::restore(instance, &self.state_dir)?
                    .context("Terminal is unavailable")?;
                let id = record.id;
                self.add_background(record, Surface::Terminal(pane));
                Ok(json!({"window":id}))
            }
            Operation::Shortcut(pin) => {
                ensure!(
                    matches!(&pin.app, App::Command { .. }),
                    "Expected terminal command"
                );
                let folder = self.directory.path.clone();
                self.shortcuts
                    .retain(|s| s.folder != folder || s.pin.name != pin.name);
                self.shortcuts.push(super::state::Shortcut { folder, pin });
                self.dirty = true;
                Ok(json!({"saved":true}))
            }
            Operation::Unlink(name) => {
                self.shortcuts
                    .retain(|s| s.folder != self.directory.path || s.pin.name != name);
                self.dirty = true;
                Ok(json!({"removed":true}))
            }
        }
    }

    fn window_info(&self, w: &Window) -> Value {
        let rect = w.record.geometry.rect(self.workspace);
        json!({"id":w.record.id,"title":w.record.name,"cwd":w.record.cwd,"minimized":w.record.minimized,
            "placement":w.record.geometry.placement,"rect":[rect.x,rect.y,rect.width,rect.height],
            "status":match &w.surface {Surface::Stopped=>json!("stopped"),Surface::Terminal(p)=>json!({"exit_code":p.exit_code,"error":p.error}),_=>json!("open")}})
    }

    fn add_background(&mut self, record: WindowRecord, surface: Surface) {
        let at = self
            .focused
            .and_then(|id| self.windows.iter().position(|w| w.record.id == id))
            .unwrap_or(self.windows.len());
        self.windows.insert(
            at,
            Window {
                record,
                surface,
                approvals: vec![],
            },
        );
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawn_results_and_shortcuts_follow_the_folder_and_keep_typing_focus() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let downloads = temp.path().join("downloads");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&downloads).unwrap();
        let mut desktop = Desktop::open("session", &project, temp.path().join("profile")).unwrap();
        desktop
            .launch(Pin {
                name: "Files".into(),
                app: App::Files,
            })
            .unwrap();
        let focused = desktop.focused.unwrap();
        desktop.navigate(None, downloads.clone()).unwrap();
        let rows = vec![ViewRow {
            label: "Failing test".into(),
            detail: "Expected 4, got 3".into(),
        }];
        let created = desktop
            .operate(Operation::Draw("Test results".into(), rows))
            .unwrap();
        let id: Uuid = serde_json::from_value(created["window"].clone()).unwrap();
        assert_eq!(desktop.focused, Some(focused));
        assert!(
            desktop.operate(Operation::Inspect(Some(id))).unwrap()["screen"]
                .as_str()
                .unwrap()
                .contains("Expected 4")
        );
        let pin = command_pin(
            "Test dashboard".into(),
            &project,
            &["./bin/test-dashboard".into()],
        )
        .unwrap();
        desktop.operate(Operation::Shortcut(pin.clone())).unwrap();
        assert_eq!(desktop.shortcuts[0].folder, downloads);
        assert_eq!(desktop.shortcuts[0].pin, pin);
        desktop
            .operate(Operation::Unlink("Test dashboard".into()))
            .unwrap();
        assert!(desktop.shortcuts.is_empty());
        desktop.activate(super::super::Hit::Close(id)).unwrap();
        assert!(desktop.operate(Operation::Inspect(Some(id))).is_err());
    }
}
