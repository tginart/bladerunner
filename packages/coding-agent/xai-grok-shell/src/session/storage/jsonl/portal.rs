//! Purpose: Move a saved conversation between independent Bladerunner installations.
//! Input: A session UUID or a versioned JSON snapshot and a destination folder.
//! Output: A portable snapshot or a new, resumable session on this host.

use std::fs;
use std::path::{Path, PathBuf};

use agent_client_protocol as acp;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::JsonlStorageAdapter;
use crate::sampling::{ConversationItem, transform_conversation_cwd};
use crate::session::info::Info;
use crate::session::persistence::{Summary, find_persisted_session_dir_by_id_result};
use crate::session::storage::{
    CHAT_HISTORY_FILE, SUMMARY_FILE, SessionUpdate, SessionUpdateEnvelope, UPDATES_FILE,
    UpdatesIterator, filter_rewind_updates, write_jsonl_atomic,
};
use crate::util::grok_home::{ensure_sessions_cwd_dir_in, grok_home};

pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Purpose: Limit transfer to conversation data. Each host owns its permissions and tools.
/// Input: The visible transcript and the model context, which can differ after compaction.
/// Output: A snapshot with no path for the receiver to create.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u8,
    source: Uuid,
    cwd: String,
    model: String,
    title: Option<String>,
    manual_title: bool,
    command_sandbox: bool,
    history: Vec<ConversationItem>,
    transcript: Vec<acp::SessionNotification>,
}

/// Purpose: Detect an empty or oversized conversation before the remote terminal closes.
/// Input: A session ID. Output: Its saved directory or a user-visible error.
pub fn check_source(id: Uuid) -> Result<PathBuf> {
    let missing = "Send a message before you portal this session";
    let dir = find_persisted_session_dir_by_id_result(&id.to_string())?.context(missing)?;
    let chat = dir
        .join(CHAT_HISTORY_FILE)
        .metadata()
        .context(missing)?
        .len();
    let updates = dir.join(UPDATES_FILE).metadata().context(missing)?.len();
    ensure!(chat > 0 && updates > 0, missing);
    ensure!(
        chat.saturating_add(updates) <= MAX_BYTES as u64,
        "Conversation exceeds the 64 MiB SSH transfer limit"
    );
    Ok(dir)
}

pub fn export(id: Uuid) -> Result<Vec<u8>> {
    export_from(&check_source(id)?, id)
}

pub fn import(bytes: &[u8], cwd: &Path) -> Result<Uuid> {
    import_into(bytes, cwd, &grok_home())
}

/// Purpose: Export only the current branch of a conversation.
/// Input: A saved session directory and its expected ID.
/// Output: JSON without local tool definitions, system prompts or live task state.
fn export_from(dir: &Path, id: Uuid) -> Result<Vec<u8>> {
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
    let chat = dir.join(CHAT_HISTORY_FILE);
    let updates = dir.join(UPDATES_FILE);
    let storage = JsonlStorageAdapter::with_explicit_session_dir(dir.to_owned());
    let mut history = storage.read_chat_history_sync(chat, summary.chat_format_version)?;
    clean_history(&mut history);
    let updates = UpdatesIterator::open(&updates)?
        .context("Missing session transcript")?
        .collect::<std::io::Result<Vec<_>>>()?;
    let transcript = filter_rewind_updates(updates)
        .into_iter()
        .filter_map(|update| match update {
            SessionUpdate::Acp(notification) => Some(*notification),
            SessionUpdate::Xai(_) => None,
        })
        .collect::<Vec<_>>();
    ensure!(
        !history.is_empty() && !transcript.is_empty(),
        "No saved conversation yet"
    );
    let bytes = serde_json::to_vec(&Snapshot {
        version: 1,
        source: id,
        title: summary.display_title_opt(),
        manual_title: summary.title_is_manual,
        command_sandbox: summary.command_sandbox,
        model: summary.current_model_id.0.to_string(),
        cwd: summary.info.cwd,
        history,
        transcript,
    })?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "Conversation exceeds the 64 MiB SSH transfer limit"
    );
    Ok(bytes)
}

/// Purpose: Remove host instructions and references to evidence files that stay on the source.
/// Input: The model context. Output: Context suitable for a new host and subsequent forks.
fn clean_history(history: &mut Vec<ConversationItem>) {
    history.retain(|item| !matches!(item, ConversationItem::System(_)));
    JsonlStorageAdapter::strip_fork_image_metadata(history);
    for item in history {
        if let ConversationItem::Assistant(item) = item {
            item.tools_sha256 = None;
            item.system_sha256 = None;
        }
    }
}

/// Purpose: Publish a complete conversation under a fresh ID. Keep both source sessions intact.
/// Input: A snapshot, the caller's destination folder and the local storage root.
/// Output: The new ID only after all three files reach disk.
fn import_into(bytes: &[u8], cwd: &Path, root: &Path) -> Result<Uuid> {
    ensure!(bytes.len() <= MAX_BYTES, "SSH snapshot exceeds 64 MiB");
    let mut snapshot: Snapshot = serde_json::from_slice(bytes).context("Invalid SSH snapshot")?;
    ensure!(snapshot.version == 1, "Unsupported SSH snapshot version");
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "Destination folder unavailable"
    );
    let cwd = cwd.to_str().context("Destination path must be UTF-8")?;
    let id = Uuid::now_v7();
    let info = Info {
        id: acp::SessionId::new(id.to_string()),
        cwd: cwd.to_owned(),
    };
    clean_history(&mut snapshot.history);
    ensure!(
        !snapshot.history.is_empty() && !snapshot.transcript.is_empty(),
        "Empty SSH snapshot"
    );
    // A root folder rewrite would replace every path separator.
    if snapshot.cwd != cwd
        && Path::new(&snapshot.cwd)
            .parent()
            .is_some_and(Path::is_absolute)
    {
        transform_conversation_cwd(&mut snapshot.history, &snapshot.cwd, cwd);
    }
    let mut summary = Summary::new(&info, acp::ModelId::new(snapshot.model))?;
    summary.command_sandbox = snapshot.command_sandbox;
    summary.generated_title = snapshot.title;
    summary.title_is_manual = snapshot.manual_title;
    summary.parent_session_id = Some(snapshot.source.to_string());
    summary.forked_at = Some(summary.created_at);
    summary.num_chat_messages = snapshot.history.len();
    summary.num_messages = snapshot.transcript.len();
    let mut updates = Vec::with_capacity(snapshot.transcript.len());
    for mut notification in snapshot.transcript {
        notification.session_id = info.id.clone();
        updates.push(SessionUpdateEnvelope::from_update(&SessionUpdate::Acp(
            Box::new(notification),
        ))?);
    }
    let parent = ensure_sessions_cwd_dir_in(root, cwd)?;
    let stage = tempfile::tempdir_in(&parent)?;
    crate::util::grok_home::set_dir_owner_only(stage.path());
    write_jsonl_atomic(&stage.path().join(CHAT_HISTORY_FILE), &snapshot.history)?;
    write_jsonl_atomic(&stage.path().join(UPDATES_FILE), &updates)?;
    JsonlStorageAdapter::with_explicit_session_dir(stage.path().to_owned())
        .write_summary_sync(&info, &summary)?;
    fs::rename(stage.path(), parent.join(id.to_string()))?;
    Ok(id)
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
        let bytes = export_from(&source, id)?;
        let wire = std::str::from_utf8(&bytes)?;
        for excluded in [
            "secret",
            "private system prompt",
            "tool-hash",
            "system-hash",
        ] {
            assert!(!wire.contains(excluded));
        }
        let other_id = import_into(&bytes, remote.path(), remote.path())?;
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
        let reply = export_from(&server.session_dir(&other), other_id)?;
        let back = import_into(&reply, home.path(), home.path())?;
        assert_ne!(back, id);
        assert_ne!(back, other_id);
        let returned = sessions_cwd_dir_in(home.path(), &original.cwd).join(back.to_string());
        assert!(fs::read_to_string(returned.join(CHAT_HISTORY_FILE))?.contains(&text));
        assert_eq!(fs::read_to_string(source.join("auth.json"))?, "secret");
        Ok(())
    }

    #[test]
    fn incomplete_snapshot_does_not_create_a_session() {
        let home = tempfile::tempdir().unwrap();
        assert!(import_into(br#"{"version":1,"history":["#, home.path(), home.path()).is_err());
        assert!(!home.path().join("sessions").exists());
    }
}
