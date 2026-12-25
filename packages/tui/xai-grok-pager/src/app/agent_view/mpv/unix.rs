//! Purpose: Transfer complete Kitty frames from mpv and control mpv over IPC.
//! Input: A local clip and playback commands. Output: Ordered, scoped image updates.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::{HEIGHT, Output, Status, WIDTH};
use crate::render::draw::EscapeWriter;

const CHUNK_SIZE: usize = 4096;
const PACKET_LIMIT: usize = CHUNK_SIZE + 256;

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
    let frames =
        BufReader::with_capacity(128 * 1024, child.stdout.take().expect("mpv stdout pipe"));
    let (read, mut write) = socket.into_split();
    let mut events = BufReader::new(read).lines();
    for (index, name) in ["time-pos", "duration", "pause", "mute"].iter().enumerate() {
        let request = json!({"command": ["observe_property", index, name]});
        write.write_all(format!("{request}\n").as_bytes()).await?;
    }

    let video = forward_frames(frames, id, output, writer);
    tokio::pin!(video);
    loop {
        tokio::select! {
            result = &mut video => return result,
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
        // A queued upload must own its pixels. mpv reuses a single shared memory name.
        "--vo-kitty-use-shm=no",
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

/// Purpose: Keep at most one frame in the terminal queue while IPC stays responsive.
/// Input: The mpv output pipe, image ID, current placement and terminal writer.
/// Output: One atomic upload and placement per complete frame.
pub(super) async fn forward_frames(
    mut frames: impl AsyncBufRead + Unpin,
    id: u32,
    output: &Mutex<Output>,
    writer: EscapeWriter,
) -> io::Result<()> {
    let mut frame = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut frames, id))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no Kitty frames"))??;
    while let Some(mut bytes) = frame {
        let receipt = {
            let mut target = output.lock();
            if target.closed {
                break;
            }
            bytes.extend_from_slice(target.placement.as_bytes());
            bytes.extend_from_slice(b"\x1b8\x1b[?2026l");
            let receipt = writer.emit_frame(bytes)?;
            target.has_frame = true;
            receipt
        };
        receipt
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "terminal writer stopped"))?;
        frame = read_frame(&mut frames, id).await?;
    }
    Ok(())
}

/// Purpose: Accept only RGB data from mpv. Discard cursor and global image commands.
/// Input: Direct Kitty packets and the image ID for this player.
/// Output: An owned upload with a fixed upper bound of four base64 bytes per pixel.
pub(super) async fn read_frame(
    frames: &mut (impl AsyncBufRead + Unpin),
    id: u32,
) -> io::Result<Option<Vec<u8>>> {
    let mut packet = Vec::with_capacity(PACKET_LIMIT);
    let mut bytes = Vec::new();
    let mut remaining = 0;
    while let Some((header, data)) = read_packet(frames, &mut packet).await? {
        if remaining == 0 {
            let Some((width, height)) = frame_size(header) else {
                continue;
            };
            remaining = 4 * width * height;
            bytes.reserve(remaining + 12 * remaining.div_ceil(CHUNK_SIZE) + 128);
            bytes.extend_from_slice(
                format!("\x1b[?2026h\x1b7\x1b_Ga=t,f=24,s={width},v={height},i={id},q=2,")
                    .as_bytes(),
            );
        } else if !matches!(header, "m=1" | "m=0") {
            return Err(io::ErrorKind::InvalidData.into());
        } else {
            bytes.extend_from_slice(b"\x1b_G");
        }
        // Older mpv versions include the base64 buffer's final NUL.
        let data = data.strip_suffix('\0').unwrap_or(data);
        if data.len() != remaining.min(CHUNK_SIZE)
            || (header == "m=0" && data.len() != remaining)
            || !data
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        remaining -= data.len();
        bytes.extend_from_slice(if remaining == 0 { b"m=0;" } else { b"m=1;" });
        bytes.extend_from_slice(data.as_bytes());
        bytes.extend_from_slice(b"\x1b\\");
        if remaining == 0 {
            return Ok(Some(bytes));
        }
    }
    if remaining != 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(None)
}

/// Purpose: Bound each read and ignore terminal controls before the graphics command.
/// Input: The mpv output pipe and a reusable packet buffer.
/// Output: The last header and payload, or None at end of stream.
async fn read_packet<'a>(
    frames: &mut (impl AsyncBufRead + Unpin),
    packet: &'a mut Vec<u8>,
) -> io::Result<Option<(&'a str, &'a str)>> {
    packet.clear();
    let mut reader = frames.take(PACKET_LIMIT as u64);
    if reader.read_until(b'\\', packet).await? == 0 {
        return Ok(None);
    }
    let command = std::str::from_utf8(packet)
        .ok()
        .and_then(|s| s.strip_suffix("\x1b\\"))
        .and_then(|s| s.rsplit_once("\x1b_G"))
        .and_then(|(_, cmd)| cmd.split_once(';'))
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(Some(command))
}

fn frame_size(header: &str) -> Option<(usize, usize)> {
    let (width, height) = header
        .strip_prefix("a=T,f=24,s=")?
        .strip_suffix(",C=1,q=2,m=1")?
        .split_once(",v=")?;
    let width = width.parse().ok()?;
    let height = height.parse().ok()?;
    ((1..=WIDTH as usize).contains(&width) && (1..=HEIGHT as usize).contains(&height))
        .then_some((width, height))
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
