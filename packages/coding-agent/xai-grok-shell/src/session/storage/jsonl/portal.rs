//! Purpose: Move a saved conversation between independent Bladerunner installations.
//! Input: A session UUID or a framed JSONL stream and a destination folder.
//! Output: A private snapshot or a new, resumable session on this host.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use agent_client_protocol as acp;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::JsonlStorageAdapter;
use crate::sampling::{ConversationItem, transform_conversation_cwd};
use crate::session::info::Info;
use crate::session::persistence::{Summary, find_persisted_session_dir_by_id_result};
use crate::session::storage::{
    CHAT_HISTORY_FILE, RewindTimeline, SUMMARY_FILE, SessionUpdate, SessionUpdateEnvelope,
    UPDATES_FILE, UpdatesIterator, rewind_step_for_update, sync_file_durable,
};
use crate::util::grok_home::{ensure_sessions_cwd_dir_in, grok_home};

// Bound one untrusted record, independent of the length of the conversation.
const MAX_RECORD_BYTES: u64 = 256 * 1024 * 1024;
const MAGIC: &[u8; 4] = b"BRP3";

/// Purpose: Separate portable session metadata from the host's permissions and tools.
/// Input: The source summary. Output: The first line of a snapshot.
#[derive(Serialize, Deserialize)]
struct Header {
    source: Uuid,
    cwd: String,
    model: String,
    title: Option<String>,
    manual_title: bool,
    command_sandbox: bool,
    history_len: usize,
}

pub fn export(id: Uuid) -> Result<File> {
    Ok(export_with_model(id)?.0)
}

/// Purpose: Check the exact model in the snapshot before a portal sends it.
/// Input: The saved session ID. Output: Its private snapshot and model ID.
pub fn export_with_model(id: Uuid) -> Result<(File, String)> {
    let dir = find_persisted_session_dir_by_id_result(&id.to_string())?
        .context("Send a message before you portal this session")?;
    export_from(&dir, id)
}

pub fn import(snapshot: File, cwd: &Path) -> Result<Uuid> {
    import_into(snapshot, cwd, &grok_home())
}

/// Purpose: Give the receiver an exact byte count before the first record.
/// Input: A complete, filtered snapshot, an SSH pipe and a progress callback.
/// Output: One frame. The caller closes the pipe after this function returns.
pub fn send(mut file: File, mut output: impl Write, progress: impl Fn(u64, u64)) -> Result<()> {
    let size = file.metadata()?.len();
    file.rewind()?;
    output.write_all(MAGIC)?;
    output.write_all(&size.to_be_bytes())?;
    copy_snapshot(file, output, size, progress)
}

/// Purpose: Keep partial transfers out of the session store.
/// Input: An SSH pipe and a progress callback. Output: A private file after an exact transfer.
/// Note: The caller must check the SSH exit status before import.
pub fn receive(mut input: impl Read, progress: impl Fn(u64, u64)) -> Result<File> {
    let mut magic = [0; 4];
    input
        .read_exact(&mut magic)
        .context("Missing SSH session header")?;
    ensure!(&magic == MAGIC, "Invalid SSH session header");
    let mut size = [0; 8];
    input.read_exact(&mut size)?;
    let size = u64::from_be_bytes(size);
    let dir = std::env::temp_dir();
    ensure!(size > 0, "Empty SSH session");
    ensure!(
        size <= fs2::available_space(&dir)?,
        "Not enough temporary disk space for the SSH session ({size} bytes)"
    );
    let mut file = tempfile::tempfile_in(dir)?;
    copy_snapshot(&mut input, &mut file, size, progress)?;
    ensure!(
        input.read(&mut [0])? == 0,
        "Unexpected data after SSH session"
    );
    file.rewind()?;
    Ok(file)
}

/// Purpose: Bound memory and send at most one progress event per percentage point.
/// Input: Two streams and the exact payload size. Output: All bytes or a transfer error.
fn copy_snapshot(
    mut input: impl Read,
    mut output: impl Write,
    size: u64,
    progress: impl Fn(u64, u64),
) -> Result<()> {
    let mut copied = 0;
    progress(0, size);
    while copied < size {
        let chunk = (size - copied).min(size.div_ceil(100));
        let n = io::copy(&mut input.by_ref().take(chunk), &mut output)?;
        ensure!(
            n == chunk,
            "SSH session transfer stopped at {} of {size} bytes",
            copied + n
        );
        copied += n;
        progress(copied, size);
    }
    output.flush()?;
    Ok(())
}

/// Purpose: Export the current conversation without system prompts or live task state.
/// Input: A saved session directory and its expected ID.
/// Output: A private file with a header, model history and the visible transcript.
fn export_from(dir: &Path, id: Uuid) -> Result<(File, String)> {
    let summary: Summary = serde_json::from_slice(&fs::read(dir.join(SUMMARY_FILE))?)?;
    ensure!(
        summary.info.id.to_string() == id.to_string(),
        "Session ID changed"
    );
    ensure!(
        summary
            .sandbox_profile
            .as_deref()
            .is_none_or(|p| p == "off"),
        "SSH cannot preserve an OS sandbox profile across hosts"
    );
    let storage = JsonlStorageAdapter::with_explicit_session_dir(dir.to_owned());
    let mut history =
        storage.read_chat_history_sync(dir.join(CHAT_HISTORY_FILE), summary.chat_format_version)?;
    history.retain_mut(clean_item);
    let missing = "Send a message before you portal this session";
    ensure!(!history.is_empty(), missing);
    let updates = UpdatesIterator::open(&dir.join(UPDATES_FILE))?.context(missing)?;
    let header = Header {
        source: id,
        title: summary.display_title_opt(),
        manual_title: summary.title_is_manual,
        command_sandbox: summary.command_sandbox,
        model: summary.current_model_id.0.to_string(),
        cwd: summary.info.cwd,
        history_len: history.len(),
    };
    let mut file = BufWriter::new(tempfile::tempfile()?);
    write_record(&mut file, &header)?;
    for item in history {
        write_record(&mut file, &item)?;
    }
    write_transcript(&mut file, updates)?;
    file.rewind()?;
    Ok((file.into_inner().map_err(|e| e.into_error())?, header.model))
}

/// Purpose: Omit old branches without a second in-memory copy of the event log.
/// Input: The snapshot file and the saved updates. Output: Only the surviving ACP rows.
fn write_transcript(file: &mut BufWriter<File>, updates: UpdatesIterator) -> Result<()> {
    let mut timeline = RewindTimeline::new();
    let start = file.stream_position()?;
    let mut offset = start;
    for update in updates {
        let update = update?;
        if let Some(target) = timeline.step(rewind_step_for_update(&update), offset) {
            file.seek(SeekFrom::Start(target))?;
            file.get_ref().set_len(target)?;
            offset = target;
        } else if let SessionUpdate::Acp(notification) = update {
            offset += write_record(file, &notification)?;
        }
    }
    ensure!(offset > start, "No saved conversation yet");
    Ok(())
}

fn write_record(file: &mut BufWriter<File>, item: &impl Serialize) -> Result<u64> {
    let mut line = serde_json::to_vec(item)?;
    line.push(b'\n');
    ensure!(
        line.len() as u64 <= MAX_RECORD_BYTES,
        "A single SSH record exceeds 256 MiB"
    );
    file.write_all(&line)?;
    Ok(line.len() as u64)
}

/// Purpose: Remove instructions and evidence references that belong to the source host.
/// Input: One model message. Output: Whether to keep the sanitized message.
fn clean_item(item: &mut ConversationItem) -> bool {
    if matches!(item, ConversationItem::System(_)) {
        return false;
    }
    JsonlStorageAdapter::strip_fork_image_metadata(std::slice::from_mut(item));
    if let ConversationItem::Assistant(item) = item {
        item.tools_sha256 = None;
        item.system_sha256 = None;
    }
    true
}

/// Purpose: Publish only a complete conversation under a fresh ID.
/// Input: A received file, the destination directory and the local storage root.
/// Output: A session ID after the history, transcript and summary reach disk.
fn import_into(snapshot: File, cwd: &Path, root: &Path) -> Result<Uuid> {
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "Destination folder unavailable"
    );
    let cwd = cwd.to_str().context("Destination path must be UTF-8")?;
    let mut input = BufReader::new(snapshot);
    let mut line = Vec::new();
    let header: Header =
        read_record(&mut input, &mut line)?.context("Missing SSH session header")?;
    let id = Uuid::now_v7();
    let info = Info {
        id: acp::SessionId::new(id.to_string()),
        cwd: cwd.to_owned(),
    };
    let mut summary = Summary::new(&info, acp::ModelId::new(header.model))?;
    summary.command_sandbox = header.command_sandbox;
    summary.generated_title = header.title;
    summary.title_is_manual = header.manual_title;
    summary.parent_session_id = Some(header.source.to_string());
    summary.forked_at = Some(summary.created_at);
    let parent = ensure_sessions_cwd_dir_in(root, cwd)?;
    let stage = tempfile::tempdir_in(&parent)?;
    crate::util::grok_home::set_dir_owner_only(stage.path());
    // A root folder rewrite would replace every path separator.
    let rewrite = header.cwd != cwd
        && Path::new(&header.cwd)
            .parent()
            .is_some_and(Path::is_absolute);
    let mut chat = BufWriter::new(File::create(stage.path().join(CHAT_HISTORY_FILE))?);
    for _ in 0..header.history_len {
        let mut item: ConversationItem =
            read_record(&mut input, &mut line)?.context("Incomplete SSH history")?;
        if !clean_item(&mut item) {
            continue;
        }
        if rewrite {
            transform_conversation_cwd(std::slice::from_mut(&mut item), &header.cwd, cwd);
        }
        write_record(&mut chat, &item)?;
        summary.num_chat_messages += 1;
    }
    let mut updates = BufWriter::new(File::create(stage.path().join(UPDATES_FILE))?);
    while let Some(mut notification) =
        read_record::<acp::SessionNotification>(&mut input, &mut line)?
    {
        notification.session_id = info.id.clone();
        let envelope =
            SessionUpdateEnvelope::from_update(&SessionUpdate::Acp(Box::new(notification)))?;
        write_record(&mut updates, &envelope)?;
        summary.num_messages += 1;
    }
    ensure!(
        summary.num_chat_messages > 0 && summary.num_messages > 0,
        "Empty SSH snapshot"
    );
    for mut output in [chat, updates] {
        output.flush()?;
        sync_file_durable(output.get_ref())?;
    }
    JsonlStorageAdapter::with_explicit_session_dir(stage.path().to_owned())
        .write_summary_sync(&info, &summary)?;
    fs::rename(stage.path(), parent.join(id.to_string()))?;
    Ok(id)
}

fn read_record<T: serde::de::DeserializeOwned>(
    input: &mut BufReader<File>,
    line: &mut Vec<u8>,
) -> Result<Option<T>> {
    line.clear();
    let n = input.take(MAX_RECORD_BYTES + 1).read_until(b'\n', line)?;
    if n == 0 {
        return Ok(None);
    }
    ensure!(
        n as u64 <= MAX_RECORD_BYTES,
        "A single SSH record exceeds 256 MiB"
    );
    ensure!(line.last() == Some(&b'\n'), "Incomplete SSH record");
    Ok(Some(
        serde_json::from_slice(line).context("Invalid SSH record")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::storage::StorageAdapter;
    use crate::util::grok_home::sessions_cwd_dir_in;

    /// Purpose: Exercise the ordinary session loader after both directions of a portal.
    /// Input: Separate home directories and a chat with private host state.
    /// Output: Three distinct sessions with the same transcript and the correct paths.
    #[tokio::test]
    async fn round_trip_preserves_context_without_copying_host_state() -> Result<()> {
        let home = tempfile::tempdir()?;
        let remote = tempfile::tempdir()?;
        let local = JsonlStorageAdapter::with_root(home.path().into());
        let server = JsonlStorageAdapter::with_root(remote.path().into());
        let id = Uuid::new_v4();
        let original = Info {
            id: acp::SessionId::new(id.to_string()),
            cwd: home.path().to_string_lossy().into_owned(),
        };
        let mut summary = local
            .init_session(&original, acp::ModelId::new("model"))
            .await?;
        summary.command_sandbox = true;
        summary.generated_title = Some("My session".into());
        summary.title_is_manual = true;
        local.write_summary_sync(&original, &summary)?;
        let text = format!("Inspect {}/src", original.cwd);
        let mut answer = ConversationItem::assistant("ok");
        if let ConversationItem::Assistant(item) = &mut answer {
            item.record_request(Some("tool-hash"), Some("system-hash"), None);
        }
        for message in [
            ConversationItem::system("private system prompt"),
            ConversationItem::user(text.clone()),
            answer,
        ] {
            local.append_chat_message(&original, &message).await?;
        }
        let update = acp::SessionUpdate::UserMessageChunk(acp::ContentChunk::new(
            acp::ContentBlock::Text(acp::TextContent::new(text.clone())),
        ));
        let notification = acp::SessionNotification::new(original.id.clone(), update);
        local
            .append_update(&original, &SessionUpdate::Acp(Box::new(notification)))
            .await?;
        let source = local.session_dir(&original);
        fs::write(source.join("auth.json"), "secret")?;
        let (mut snapshot, model) = export_from(&source, id)?;
        assert_eq!(model, "model");
        let mut wire = String::new();
        snapshot.read_to_string(&mut wire)?;
        snapshot.rewind()?;
        for excluded in [
            "secret",
            "private system prompt",
            "tool-hash",
            "system-hash",
        ] {
            assert!(!wire.contains(excluded));
        }
        let mut frame = Vec::new();
        send(snapshot, &mut frame, |_, _| {})?;
        let snapshot = receive(frame.as_slice(), |_, _| {})?;
        let other_id = import_into(snapshot, remote.path(), remote.path())?;
        let other = Info {
            id: acp::SessionId::new(other_id.to_string()),
            cwd: remote.path().to_string_lossy().into_owned(),
        };
        let data = server.load_session(&other).await?;
        assert_eq!(data.summary.info.id, other.id);
        assert_eq!(data.summary.info.cwd, other.cwd);
        assert_eq!(data.summary.display_title(), "My session");
        assert!(data.summary.command_sandbox);
        assert_eq!(data.summary.current_model_id.0.as_ref(), "model");
        assert_eq!(data.chat_history.len(), 2);
        assert!(serde_json::to_string(&data.chat_history)?.contains(&other.cwd));
        assert!(matches!(&data.updates[0], SessionUpdate::Acp(n) if n.session_id == other.id));
        let (reply, _) = export_from(&server.session_dir(&other), other_id)?;
        let back = import_into(reply, home.path(), home.path())?;
        assert_ne!(back, id);
        assert_ne!(back, other_id);
        let returned = sessions_cwd_dir_in(home.path(), &original.cwd).join(back.to_string());
        assert!(fs::read_to_string(returned.join(CHAT_HISTORY_FILE))?.contains(&text));
        assert_eq!(fs::read_to_string(source.join("auth.json"))?, "secret");
        Ok(())
    }

    #[test]
    fn large_session_progress_matches_the_actual_payload_in_both_directions() -> Result<()> {
        use std::cell::RefCell;
        let size = 65 * 1024 * 1024;
        let file = tempfile::tempfile()?;
        file.set_len(size)?;
        let mut wire = tempfile::tempfile()?;
        let sent = RefCell::new(Vec::new());
        let received = RefCell::new(Vec::new());
        send(file, &mut wire, |n, total| {
            sent.borrow_mut().push((n, total))
        })?;
        wire.rewind()?;
        let copy = receive(wire, |n, total| received.borrow_mut().push((n, total)))?;
        assert_eq!(copy.metadata()?.len(), size);
        let events = sent.into_inner();
        assert_eq!(events, received.into_inner());
        assert_eq!(events.first(), Some(&(0, size)));
        assert_eq!(events.last(), Some(&(size, size)));
        assert!(events.len() > 2 && events.len() <= 101);
        assert!(events.windows(2).all(|pair| pair[0].0 < pair[1].0));
        Ok(())
    }

    #[test]
    fn interrupted_and_overlong_frames_are_rejected_before_import() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"complete record\nnext record\n")?;
        let mut wire = Vec::new();
        send(file, &mut wire, |_, _| {})?;
        for end in [0, 3, 9, 12, wire.len() - 12, wire.len() - 1] {
            assert!(receive(&wire[..end], |_, _| {}).is_err());
        }
        wire.push(0);
        assert!(receive(wire.as_slice(), |_, _| {}).is_err());
        Ok(())
    }

    #[test]
    fn rewind_removes_discarded_text_before_the_session_leaves_the_host() -> Result<()> {
        use crate::extensions::notification as xai;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(UPDATES_FILE);
        let user = |text: &str| {
            let chunk = acp::ContentChunk::new(acp::ContentBlock::Text(acp::TextContent::new(
                text.to_owned(),
            )));
            SessionUpdate::Acp(Box::new(acp::SessionNotification::new(
                "s",
                acp::SessionUpdate::UserMessageChunk(chunk),
            )))
        };
        let rewind = SessionUpdate::Xai(Box::new(xai::SessionNotification {
            session_id: "s".into(),
            update: xai::SessionUpdate::RewindMarker {
                target_prompt_index: 0,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            meta: None,
        }));
        let mut source = BufWriter::new(File::create(&path)?);
        for update in [user("discarded secret"), rewind, user("kept")] {
            write_record(&mut source, &SessionUpdateEnvelope::from_update(&update)?)?;
        }
        source.flush()?;
        let mut output = BufWriter::new(tempfile::tempfile()?);
        output.write_all(b"prefix\n")?;
        write_transcript(&mut output, UpdatesIterator::open(&path)?.unwrap())?;
        output.rewind()?;
        let mut text = String::new();
        output.get_ref().read_to_string(&mut text)?;
        assert!(text.starts_with("prefix\n"));
        assert!(text.contains("kept"));
        assert!(!text.contains("secret"));
        assert_eq!(text.lines().count(), 2);
        Ok(())
    }

    #[test]
    fn incomplete_snapshot_does_not_create_a_session() {
        let home = tempfile::tempdir().unwrap();
        let mut snapshot = tempfile::tempfile().unwrap();
        snapshot.write_all(b"{\"source\":").unwrap();
        snapshot.rewind().unwrap();
        assert!(import_into(snapshot, home.path(), home.path()).is_err());
        assert!(!home.path().join("sessions").exists());
    }
}
