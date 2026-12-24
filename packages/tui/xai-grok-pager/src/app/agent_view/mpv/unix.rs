//! Purpose: Transfer mpv frames through Kitty shared memory and control mpv over IPC.
//! Input: A local clip and playback commands. Output: Ordered, scoped image updates.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::{HEIGHT, Output, Status, WIDTH};
use crate::render::draw::EscapeWriter;

/// Purpose: Let mpv control the audio clock independently of the TUI tick rate.
/// Input: A video file, a placement and a private command channel.
/// Output: Kitty frames and player status until playback ends or the owner exits.
pub(super) async fn play(
    path: &Path,
    id: u32,
    output: &Mutex<Output>,
    writer: EscapeWriter,
    mut commands: mpsc::UnboundedReceiver<Value>,
) -> io::Result<()> {
    let (socket, client) = UnixStream::pair()?;
    socket.set_nonblocking(true)?;
    let socket = tokio::net::UnixStream::from_std(socket)?;
    let mut child = spawn(path, client)?;
    let mut frames = BufReader::new(child.stdout.take().expect("mpv stdout pipe"));
    let (read, mut write) = socket.into_split();
    let mut events = BufReader::new(read).lines();
    for (index, name) in ["time-pos", "duration", "pause", "mute"].iter().enumerate() {
        let request = json!({"command": ["observe_property", index, name]});
        write.write_all(format!("{request}\n").as_bytes()).await?;
    }

    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    let mut packet = Vec::new();
    let mut started = false;
    loop {
        tokio::select! {
            n = frames.read_until(b'\\', &mut packet) => {
                if n? == 0 {
                    break;
                }
                if let Some(name) = shared_frame(&packet) {
                    let mut target = output.lock();
                    if target.closed {
                        break;
                    }
                    let bytes = frame_bytes(id, name, &target.placement);
                    writer.emit(bytes)?;
                    target.has_frame = true;
                    started = true;
                }
                packet.clear();
            }
            event = events.next_line() => {
                let Some(line) = event? else { break };
                let event = serde_json::from_str(&line)?;
                update_status(&mut output.lock().status, &event);
            }
            command = commands.recv() => {
                let Some(command) = command else { break };
                let request = json!({"command": command});
                write.write_all(format!("{request}\n").as_bytes()).await?;
            }
            _ = &mut deadline, if !started => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no Kitty frames"));
            }
        }
    }
    Ok(())
}

/// Purpose: Prevent mpv from reading the user's keyboard or writing to the console.
/// Input: A local video and the private socket. Output: A child bound to this task.
fn spawn(path: &Path, client: UnixStream) -> io::Result<tokio::process::Child> {
    let mut cmd = tokio::process::Command::new("mpv");
    cmd.args([
        "--no-config",
        "--no-terminal",
        "--no-input-terminal",
        "--no-osc",
        "--load-scripts=no",
        "--ytdl=no",
        "--autoload-files=no",
        "--access-references=no",
        "--audio-display=no",
        "--input-ipc-client=fd://0",
        "--profile=sw-fast",
        "--vo=kitty",
        // mpv reuses the shared memory name. Give Kitty time to unlink the
        // previous frame before mpv prepares the next one on macOS.
        "--video-timing-offset=0.005",
        "--vo-kitty-use-shm=yes",
        "--vo-kitty-alt-screen=no",
        "--vo-kitty-config-clear=no",
    ])
    .arg(format!("--vo-kitty-width={WIDTH}"))
    .arg(format!("--vo-kitty-height={HEIGHT}"))
    .arg("--")
    .arg(path)
    .stdin(Stdio::from(OwnedFd::from(client)))
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    xai_tty_utils::detach_command(&mut cmd);
    cmd.spawn()
}

/// Purpose: Ignore mpv cursor, mouse and global delete commands.
/// Input: One graphics packet. Output: Only a valid mpv shared memory name.
pub(super) fn shared_frame(packet: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(packet).ok()?.strip_suffix("\x1b\\")?;
    let (_, cmd) = text.rsplit_once("\x1b_G")?;
    let (header, name) = cmd.split_once(';')?;
    if !header.split(',').any(|field| field == "t=s") || name.len() > 128 {
        return None;
    }
    let decoded = STANDARD.decode(name).ok()?;
    let suffix = decoded.strip_prefix(b"/mpv-kitty-")?;
    if suffix.is_empty()
        || !suffix
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        return None;
    }
    Some(name)
}

pub(super) fn frame_bytes(id: u32, name: &str, placement: &str) -> Vec<u8> {
    // Save the prompt cursor and present the upload and crop as one update.
    format!(
        "\x1b[?2026h\x1b7\x1b_Ga=t,t=s,f=24,s={WIDTH},v={HEIGHT},i={id},q=2;{name}\x1b\\{placement}\x1b8\x1b[?2026l"
    ).into_bytes()
}

/// Purpose: Track the media clock even after a seek or pause.
/// Input: A JSON IPC event. Output: The latest values for the control row.
pub(super) fn update_status(status: &mut Status, event: &Value) {
    if event["event"] != "property-change" {
        return;
    }
    let value = &event["data"];
    match event["name"].as_str() {
        Some("time-pos") => status.position_s = value.as_f64().unwrap_or_default(),
        Some("duration") => status.duration_s = value.as_f64().unwrap_or_default(),
        Some("pause") => status.paused = value == true,
        Some("mute") => status.muted = value == true,
        _ => {}
    }
}
