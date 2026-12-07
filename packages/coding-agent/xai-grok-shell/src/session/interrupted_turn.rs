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
    let Some(directory) = updates_path.parent() else {
        return Ok(());
    };
    let events_path = directory.join("events.jsonl");
    let events_read = events_path.clone();
    let Some(open_turn) = recovery_io(move || find_open_turn(&events_read)).await? else {
        return Ok(());
    };
    // New records bind the promoted turn directly. Older logs use their legacy summary identity.
    let Some(prompt_id) = open_turn
        .prompt_id
        .as_deref()
        .or(summary.request_id.as_deref())
    else {
        return Ok(());
    };
    // This is a cold load before a resident actor exists. Flush its persistence queue before tail repair.
    let (respond_to, flushed) = tokio::sync::oneshot::channel();
    persistence
        .tx
        .send(crate::session::persistence::PersistenceMsg::FlushAndAck { respond_to })
        .map_err(|_| {
            acp::Error::internal_error().data("interrupted-turn persistence actor stopped")
        })?;
    flushed
        .await
        .map_err(|_| {
            acp::Error::internal_error().data("interrupted-turn flush acknowledgment lost")
        })?
        .map_err(io_error)?;
    let updates = updates_path.to_path_buf();
    let expected = prompt_id.to_string();
    let (already_terminal, max_event_seq) = recovery_io(move || {
        ensure_record_boundary(&updates)?;
        scan_transcript(&updates, &expected)
    })
    .await?;
    // The replay rail is authoritative if the process died between the two durable writes.
    if !already_terminal {
        if let Some(sequence) = max_event_seq {
            crate::util::event_id::ensure_event_counter_at_least(sequence.saturating_add(1));
        }
        persistence
            .append_update_durably(terminal(session_id, prompt_id))
            .await
            .map_err(|error| {
                acp::Error::internal_error()
                    .data(format!("failed to persist interrupted turn: {error}"))
            })?;
    }
    recovery_io(move || {
        ensure_record_boundary(&events_path)?;
        let mut events = OpenOptions::new()
            .create(true)
            .append(true)
            .open(events_path)?;
        let mut line = serde_json::to_vec(&serde_json::json!({
            "ts": chrono::Utc::now().to_rfc3339(), "type": "turn_ended", "outcome": "interrupted",
        }))
        .expect("interrupted turn event is serializable");
        line.push(b'\n');
        events.write_all(&line)?;
        events.sync_all()
    })
    .await?;
    tracing::warn!(%session_id, prompt_id, "recorded interrupted turn before session replay");
    Ok(())
}

/// Complete filesystem work on the blocking pool; session actors must remain responsive during fsync.
async fn recovery_io<T: Send + 'static>(
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, acp::Error> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| {
            acp::Error::internal_error().data(format!("interrupted-turn IO worker failed: {error}"))
        })?
        .map_err(io_error)
}

/// Preserve every old byte while separating a torn final JSON row from the next committed record.
fn ensure_record_boundary(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            file.write_all(b"\n")?;
            file.sync_all()?;
        }
    }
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
            "eventId": crate::util::event_id::generate_event_id(session_id.0.as_ref()),
            "agentTimestampMs": chrono::Utc::now().timestamp_millis(),
        })),
    }))
}

/// Use a streaming scan so transcript size does not determine memory use.
/// The matching terminal also prevents duplicates after a crash during the event-file update.
fn scan_transcript(path: &Path, prompt_id: &str) -> io::Result<(bool, Option<u64>)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((false, None)),
        Err(error) => return Err(error),
    };
    let mut has_terminal = false;
    let mut max_event_seq = None;
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        let Ok(line) = std::str::from_utf8(&line) else {
            continue;
        };
        let Ok(update) = SessionUpdateEnvelope::from_str(line) else {
            continue;
        };
        let event_id = match &update {
            SessionUpdate::Acp(notification) => notification
                .meta
                .as_ref()
                .and_then(|meta| meta.get("eventId")),
            SessionUpdate::Xai(notification) => notification
                .meta
                .as_ref()
                .and_then(|meta| meta.get("eventId")),
        }
        .and_then(serde_json::Value::as_str);
        if let Some(sequence) = event_id.and_then(|id| id.rsplit('-').next()?.parse::<u64>().ok()) {
            max_event_seq = Some(max_event_seq.map_or(sequence, |max: u64| max.max(sequence)));
        }
        if let SessionUpdate::Xai(notification) = update
            && matches!(notification.update, crate::extensions::notification::SessionUpdate::TurnCompleted { prompt_id: id, .. } if id == prompt_id)
        {
            has_terminal = true;
        }
    }
    Ok((has_terminal, max_event_seq))
}

#[cfg(test)]
fn has_terminal(path: &Path, prompt_id: &str) -> io::Result<bool> {
    scan_transcript(path, prompt_id).map(|state| state.0)
}

struct OpenTurn {
    prompt_id: Option<String>,
}

/// Purpose: Find the latest turn boundary without a full history scan on ordinary resume.
/// Input: The event log path. A partial final JSON line is permitted after a crash.
/// Output: The open turn identity, or none when the latest turn ended.
/// Method: Read blocks backward until a turn boundary appears. Keep split lines between blocks.
fn find_open_turn(path: &Path) -> io::Result<Option<OpenTurn>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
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
                    Some("turn_started") => {
                        return Ok(Some(OpenTurn {
                            prompt_id: event
                                .get("prompt_id")
                                .or_else(|| event.get("promptId"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned),
                        }));
                    }
                    Some("turn_ended" | "turn_rewound") => return Ok(None),
                    _ => {}
                }
            }
        }
        suffix = block[..first_complete.saturating_sub(1)].to_vec();
        end = start;
    }
    Ok(None)
}

#[cfg(test)]
fn has_open_turn(path: &Path) -> io::Result<bool> {
    find_open_turn(path).map(|turn| turn.is_some())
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

    /*
    Purpose: This test closes a withdrawn turn without hiding a later unfinished turn.
    Input: A real event writer and two synthetic prompt identities.
    Output: Recovery ignores the withdrawn turn and detects the later turn.
    */
    #[test]
    fn a_recorded_rewind_closes_recovery_but_does_not_hide_a_later_turn() {
        let directory = tempfile::tempdir().unwrap();
        let events = directory.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"type\":\"turn_started\",\"prompt_id\":\"unsent\"}\n",
        )
        .unwrap();
        xai_file_utils::events::EventWriter::open(directory.path()).emit(
            crate::session::events::Event::TurnRewound {
                prompt_id: "unsent".into(),
            },
        );
        assert!(!has_open_turn(&events).unwrap());
        let mut log = OpenOptions::new().append(true).open(&events).unwrap();
        writeln!(log, "{{\"type\":\"turn_started\",\"prompt_id\":\"later\"}}").unwrap();
        let open = find_open_turn(&events).unwrap().unwrap();
        assert_eq!(open.prompt_id.as_deref(), Some("later"));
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
    #[tokio::test]
    async fn torn_transcript_and_event_tails_recover_one_visible_terminal() {
        let directory = tempfile::tempdir().unwrap();
        let info = crate::session::info::Info {
            id: acp::SessionId::new("torn-tail"),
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
        summary.request_id = Some("torn-prompt".into());
        summary.next_trace_turn = 1;
        let events = directory.path().join("events.jsonl");
        let updates = directory.path().join("updates.jsonl");
        let committed = "{\"committed_tool_result\":\"KEEP\"}\n";
        std::fs::write(&events, "{\"type\":\"turn_started\"}\n{\"type\":\"tool_sta").unwrap();
        std::fs::write(
            &updates,
            format!("{committed}{{\"params\":{{\"sessionUpdate\":\"turn_comp"),
        )
        .unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        // A second process crash during event close must still find the intact terminal.
        std::fs::write(&events, "{\"type\":\"turn_started\"}\n{\"type\":\"turn_en").unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        let rows = std::fs::read_to_string(&updates).unwrap();
        assert!(rows.starts_with(committed));
        let terminals = rows.lines().filter_map(|line| SessionUpdateEnvelope::from_str(line).ok())
            .filter(|update| matches!(update, SessionUpdate::Xai(notification)
                if matches!(&notification.update, crate::extensions::notification::SessionUpdate::TurnCompleted { prompt_id, .. } if prompt_id == "torn-prompt"))).count();
        assert_eq!(terminals, 1);
        assert!(!has_open_turn(&events).unwrap());
    }
    /*
    Purpose: This test preserves a torn multibyte transcript and appends one crash marker.
    Input: Synthetic committed bytes, an invalid UTF-8 tail, and repeated cold recovery.
    Output: The original bytes remain intact and the marker appears once.
    */
    #[tokio::test]
    async fn invalid_utf8_transcript_tail_recovers_without_removing_original_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let info = crate::session::info::Info {
            id: acp::SessionId::new("invalid-utf8-tail"),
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
        summary.request_id = Some("torn-unicode".into());
        let events = directory.path().join("events.jsonl");
        let updates = directory.path().join("updates.jsonl");
        let original = b"{\"committed_tool_result\":\"KEEP\"}\n{\"text\":\"\xf0\x9f";
        std::fs::write(&updates, original).unwrap();
        for _ in 0..2 {
            std::fs::write(&events, "{\"type\":\"turn_started\"}\n").unwrap();
            record(&info.id, &summary, &updates, &persistence)
                .await
                .unwrap();
        }
        let rows = std::fs::read(&updates).unwrap();
        assert!(rows.starts_with(original));
        let terminals = rows.split(|byte| *byte == b'\n')
            .filter_map(|line| std::str::from_utf8(line).ok())
            .filter_map(|line| SessionUpdateEnvelope::from_str(line).ok())
            .filter(|update| matches!(update, SessionUpdate::Xai(notification)
                if matches!(&notification.update, crate::extensions::notification::SessionUpdate::TurnCompleted { prompt_id, .. } if prompt_id == "torn-unicode")))
            .count();
        assert_eq!(terminals, 1);
        assert!(!has_open_turn(&events).unwrap());
    }

    #[tokio::test]
    async fn promoted_event_identity_wins_over_a_later_queued_summary() {
        let directory = tempfile::tempdir().unwrap();
        let info = crate::session::info::Info {
            id: acp::SessionId::new("queued-summary"),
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
        summary.request_id = Some("queued-later".into());
        std::fs::write(
            directory.path().join("events.jsonl"),
            "{\"type\":\"turn_started\",\"prompt_id\":\"active-turn\"}\n",
        )
        .unwrap();
        let updates = directory.path().join("updates.jsonl");
        let mut previous = terminal(&info.id, "previous-turn");
        if let SessionUpdate::Xai(notification) = &mut previous {
            notification.meta =
                Some(serde_json::json!({"eventId": format!("{}-5000000", info.id.0)}));
        }
        std::fs::write(
            &updates,
            format!("{}\n", serde_json::to_string(&previous).unwrap()),
        )
        .unwrap();
        record(&info.id, &summary, &updates, &persistence)
            .await
            .unwrap();
        let rows = std::fs::read_to_string(&updates).unwrap();
        let marker =
            serde_json::from_str::<serde_json::Value>(rows.lines().last().unwrap()).unwrap();
        let event_id = marker["params"]["_meta"]["eventId"]
            .as_str()
            .expect("cursor-addressable terminal");
        assert!(event_id.starts_with(&format!("{}-", info.id.0)));
        assert!(event_id.rsplit('-').next().unwrap().parse::<u64>().unwrap() > 5_000_000);
        assert!(has_terminal(&updates, "active-turn").unwrap());
        assert!(!has_terminal(&updates, "queued-later").unwrap());
    }
}
