//! Purpose: Close a crashed turn once, before the next transcript replay.
//! Input: The persisted turn identity, events, and transcript.
//! Output: A durable terminal marker. Committed messages and tool results stay intact.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use agent_client_protocol as acp;

use crate::extensions::notification::SessionNotification;
use crate::session::persistence::{PersistenceHandle, Summary};
use crate::session::storage::{SessionUpdate, SessionUpdateEnvelope};

pub const INTERRUPTED_MESSAGE: &str = "Blade Runner stopped before this turn finished (the process exited or restarted). Committed tool results were kept.";

/// Purpose: Persist a crash marker before replay, with a retry after an interrupted append acknowledgment.
/// Input: A cold session's summary and persistence handle.
/// Output: An error if the marker cannot be durable; the caller must not resume that session yet.
pub(crate) async fn record(
    session_id: &acp::SessionId,
    summary: &Summary,
    updates_path: &Path,
    persistence: &PersistenceHandle,
) -> Result<(), acp::Error> {
    let Some(prompt_id) = summary.request_id.as_deref() else {
        return Ok(());
    };
    let Some(directory) = updates_path.parent() else {
        return Ok(());
    };
    if !has_open_turn(&directory.join("events.jsonl")).map_err(io_error)? {
        return Ok(());
    }
    // The replay rail is authoritative if the process died between the two durable writes.
    if !has_terminal(updates_path, prompt_id).map_err(io_error)? {
        persistence
            .append_update_durably(terminal(session_id, prompt_id))
            .await
            .map_err(|error| {
                acp::Error::internal_error()
                    .data(format!("failed to persist interrupted turn: {error}"))
            })?;
    }
    let mut events = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("events.jsonl"))
        .map_err(io_error)?;
    let mut line = serde_json::to_vec(&serde_json::json!({
        "ts": chrono::Utc::now().to_rfc3339(), "type": "turn_ended", "outcome": "interrupted",
    }))
    .expect("interrupted turn event is serializable");
    line.push(b'\n');
    events.write_all(&line).map_err(io_error)?;
    events.sync_all().map_err(io_error)?;
    tracing::warn!(%session_id, prompt_id, "recorded interrupted turn before session replay");
    Ok(())
}

fn terminal(session_id: &acp::SessionId, prompt_id: &str) -> SessionUpdate {
    SessionUpdate::Xai(Box::new(SessionNotification {
        session_id: session_id.clone(),
        update: crate::session::turn_completion::build_turn_completed(
            prompt_id.to_string(),
            serde_json::json!("interrupted"),
            serde_json::json!(INTERRUPTED_MESSAGE),
            None,
        ),
        meta: Some(serde_json::json!({
            "eventId": format!("interrupted:{prompt_id}"),
            "agentTimestampMs": chrono::Utc::now().timestamp_millis(),
        })),
    }))
}

/// Use a streaming scan so transcript size does not determine memory use.
/// The matching terminal also prevents duplicates after a crash during the event-file update.
fn has_terminal(path: &Path, prompt_id: &str) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for line in BufReader::new(file).lines() {
        let line = line?;
        if let Ok(SessionUpdate::Xai(notification)) = SessionUpdateEnvelope::from_str(&line)
            && let crate::extensions::notification::SessionUpdate::TurnCompleted {
                prompt_id: id,
                ..
            } = notification.update
            && id == prompt_id
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Purpose: Find the latest turn boundary without a full history scan on ordinary resume.
/// Input: The event log path. A partial final JSON line is permitted after a crash.
/// Output: True only when the latest complete turn boundary starts a turn.
/// Method: Read blocks backward until a turn boundary appears. Keep split lines between blocks.
fn has_open_turn(path: &Path) -> io::Result<bool> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut end = file.metadata()?.len();
    let mut suffix = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(64 * 1024);
        file.seek(SeekFrom::Start(start))?;
        let mut block = vec![0; (end - start) as usize];
        file.read_exact(&mut block)?;
        block.extend_from_slice(&suffix);
        let first_complete = if start == 0 {
            0
        } else if let Some(newline) = block.iter().position(|byte| *byte == b'\n') {
            newline + 1
        } else {
            suffix = block;
            end = start;
            continue;
        };
        for line in block[first_complete..].split(|byte| *byte == b'\n').rev() {
            if let Ok(event) = serde_json::from_slice::<serde_json::Value>(line) {
                match event.get("type").and_then(serde_json::Value::as_str) {
                    Some("turn_started") => return Ok(true),
                    Some("turn_ended") => return Ok(false),
                    _ => {}
                }
            }
        }
        suffix = block[..first_complete.saturating_sub(1)].to_vec();
        end = start;
    }
    Ok(false)
}

fn io_error(error: io::Error) -> acp::Error {
    acp::Error::internal_error().data(format!("failed to recover interrupted turn: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_between_marker_and_event_close_does_not_duplicate_or_discard_tool_results() {
        let directory = tempfile::tempdir().unwrap();
        let events = directory.path().join("events.jsonl");
        let updates = directory.path().join("updates.jsonl");
        std::fs::write(&events, "{\"type\":\"turn_started\"}\n{broken\n").unwrap();
        assert!(has_open_turn(&events).unwrap());
        let tool = "{\"committed_tool_result\":\"KEEP\"}\n";
        let marker = serde_json::to_string(&terminal(&acp::SessionId::new("s"), "p")).unwrap();
        std::fs::write(&updates, format!("{tool}{marker}\n")).unwrap();
        assert!(has_terminal(&updates, "p").unwrap());
        assert!(!has_terminal(&updates, "replacement").unwrap());
        let mut file = OpenOptions::new().append(true).open(&events).unwrap();
        writeln!(
            file,
            "{{\"type\":\"turn_ended\",\"outcome\":\"interrupted\"}}"
        )
        .unwrap();
        assert!(!has_open_turn(&events).unwrap());
        assert!(std::fs::read_to_string(updates).unwrap().starts_with(tool));
    }

    #[test]
    fn a_finished_turn_and_an_empty_session_need_no_marker() {
        let directory = tempfile::tempdir().unwrap();
        let events = directory.path().join("events.jsonl");
        assert!(!has_open_turn(&events).unwrap());
        std::fs::write(
            &events,
            "{\"type\":\"turn_started\"}\n{\"type\":\"turn_ended\"}\n",
        )
        .unwrap();
        assert!(!has_open_turn(&events).unwrap());
    }
    #[tokio::test]
    async fn repeated_cold_load_after_partial_recovery_writes_one_durable_terminal() {
        let directory = tempfile::tempdir().unwrap();
        let info = crate::session::info::Info {
            id: acp::SessionId::new("interrupted-test"),
            cwd: directory.path().to_string_lossy().into_owned(),
        };
        let persistence = crate::session::persistence::new_with_explicit_dir(
            &info,
            directory.path().to_path_buf(),
            acp::ModelId::new("test-model"),
        )
        .await
        .unwrap();
        let mut summary = Summary::new(&info, acp::ModelId::new("test-model")).unwrap();
        summary.request_id = Some("lost-prompt".into());
        summary.next_trace_turn = 1;
        let events = directory.path().join("events.jsonl");
        let updates = directory.path().join("updates.jsonl");
        std::fs::write(&events, "{\"type\":\"turn_started\"}\n").unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        // Simulate a crash after the replay append but before the event close reached disk.
        std::fs::write(&events, "{\"type\":\"turn_started\"}\n").unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        let rows = std::fs::read_to_string(&updates).unwrap();
        assert_eq!(
            rows.lines()
                .filter(|line| line.contains("lost-prompt"))
                .count(),
            1
        );
        assert!(!has_open_turn(&events).unwrap());
    }
    #[test]
    fn a_long_unfinished_turn_and_block_split_lines_remain_detectable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let event = format!(
            "{{\"type\":\"tool_output\",\"text\":\"{}\"}}\n",
            "a".repeat(90_000)
        );
        std::fs::write(
            &path,
            format!("{{\"type\":\"turn_started\"}}\n{}", event.repeat(4)),
        )
        .unwrap();
        assert!(has_open_turn(&path).unwrap());
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{{\"type\":\"turn_ended\"}}").unwrap();
        assert!(!has_open_turn(&path).unwrap());
    }
}
