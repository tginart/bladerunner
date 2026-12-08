#![allow(dead_code)] // Phase 1 internal helpers

use crate::permission::types::EditPolicy;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use xai_grok_paths::AbsPathBuf;
use xai_grok_tools::util::grok_home::grok_home;

const VALIDATED_MCP_SERVER_GRANTS_VERSION: i64 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionState {
    pub edit_policy: EditPolicy,
    pub allow_bash_execute: bool,
    pub allowed_bash_commands: HashSet<String>,
    pub disallowed_bash_commands: HashSet<String>,
    /// Glob patterns the user authored via the "Always allow" pattern editor
    /// (e.g. `gh api repos/owner/*`). Matched with glob semantics, unlike the
    /// literal-prefix [`Self::allowed_bash_commands`]; kept separate so a command
    /// grant that happens to contain shell metacharacters is never a wildcard.
    pub allowed_bash_globs: HashSet<String>,
    /// Domains the user has approved for `web_fetch` in this project store.
    pub allowed_web_fetch_domains: HashSet<String>,
    /// Exact MCP tool names (e.g. `"grok_com_notion__notion-fetch"`)
    /// the user has granted "always allow" for. Lookup is exact.
    pub allowed_mcp_tools: HashSet<String>,
    /// Server components of valid qualified MCP IDs (e.g. `"grok_com_notion"`)
    /// for which the user has granted "always allow" to every tool. Lookup
    /// validates and parses the complete qualified ID before matching.
    pub allowed_mcp_servers: HashSet<String>,
    /// Exact tool denies take precedence over tool and server grants.
    pub disallowed_mcp_tools: HashSet<String>,
    /// Exact host denies also cover subdomains, without broadening to parent hosts.
    pub disallowed_web_fetch_domains: HashSet<String>,
    /// Version proving server-wide grants were minted from validated qualified IDs.
    /// Missing or malformed markers are legacy; future integer versions are preserved.
    #[serde(
        default = "legacy_mcp_server_grants_version",
        deserialize_with = "deserialize_mcp_server_grants_version"
    )]
    pub(crate) validated_mcp_server_grants_version: i64,
}

fn legacy_mcp_server_grants_version() -> i64 {
    0
}

fn deserialize_mcp_server_grants_version<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = toml::Value::deserialize(deserializer)?;
    Ok(match value.as_integer() {
        Some(version) if version >= 0 => version,
        _ => 0,
    })
}

impl Default for PermissionState {
    fn default() -> Self {
        Self {
            edit_policy: EditPolicy::default(),
            allow_bash_execute: false,
            allowed_bash_commands: HashSet::new(),
            disallowed_bash_commands: HashSet::new(),
            allowed_bash_globs: HashSet::new(),
            allowed_web_fetch_domains: HashSet::new(),
            allowed_mcp_tools: HashSet::new(),
            allowed_mcp_servers: HashSet::new(),
            disallowed_mcp_tools: HashSet::new(),
            disallowed_web_fetch_domains: HashSet::new(),
            validated_mcp_server_grants_version: VALIDATED_MCP_SERVER_GRANTS_VERSION,
        }
    }
}

impl PermissionState {
    /// Union `other`'s grants/denies into `self`. Set-valued fields merge, and
    /// so does `allow_bash_execute` (`|=`): it is a persisted blanket *grant*,
    /// so it follows grant semantics — additive until an explicit reset.
    /// Scalar policy fields keep `self`'s values (the in-memory session is
    /// authoritative for them, and `edit_policy` is migrated to `Ask` at
    /// manager startup regardless).
    ///
    /// Merging is deliberately additive in both directions: denies persist
    /// like grants, so an accepted "never allow" holds until an explicit reset
    /// ([`replace_state_on_disk`], the non-merging path) — nothing removed only
    /// in one session's memory can win a merge. The flip side: a reset in one
    /// session does not reach other live sessions until they restart (see
    /// [`replace_state_on_disk`]).
    ///
    /// Exhaustive destructure: adding a `PermissionState` field breaks this
    /// fn until the merge decision for it is made explicitly.
    pub(crate) fn merge_grants_from(&mut self, other: PermissionState) {
        let PermissionState {
            edit_policy: _,
            allow_bash_execute,
            allowed_bash_commands,
            disallowed_bash_commands,
            allowed_bash_globs,
            allowed_web_fetch_domains,
            allowed_mcp_tools,
            allowed_mcp_servers,
            disallowed_mcp_tools,
            disallowed_web_fetch_domains,
            validated_mcp_server_grants_version: _,
        } = other;
        self.allow_bash_execute |= allow_bash_execute;
        self.allowed_bash_commands.extend(allowed_bash_commands);
        self.disallowed_bash_commands
            .extend(disallowed_bash_commands);
        self.allowed_bash_globs.extend(allowed_bash_globs);
        self.allowed_web_fetch_domains
            .extend(allowed_web_fetch_domains);
        self.allowed_mcp_tools.extend(allowed_mcp_tools);
        self.allowed_mcp_servers.extend(allowed_mcp_servers);
        self.disallowed_mcp_tools.extend(disallowed_mcp_tools);
        self.disallowed_web_fetch_domains
            .extend(disallowed_web_fetch_domains);
    }
}

fn state_dir_for_cwd(cwd: &AbsPathBuf) -> std::path::PathBuf {
    xai_grok_config::sessions_cwd_dir(cwd.as_str())
}

fn sanitize_client_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn state_file_path(dir: &std::path::Path, client_identifier: Option<&str>) -> std::path::PathBuf {
    match client_identifier {
        Some(id) => dir.join(format!("permission_{}.toml", sanitize_client_id(id))),
        None => dir.join("permission.toml"),
    }
}

/// Purpose: Read the atomic snapshot and migrate legacy grants without a broader fallback.
/// Input: The state path and the atomic migration writer.
/// Output: The stored state, or None only when the state file does not exist.
async fn try_load_state_with_writer<F>(path: &std::path::Path, writer: F) -> Option<PermissionState>
where
    F: FnOnce(&std::path::Path, &str) -> std::io::Result<()> + Send + 'static,
{
    let contents = match tokio::fs::read_to_string(path).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(?error, path = %path.display(), "permission state unreadable; saved grants are unavailable");
            return Some(PermissionState::default());
        }
    };
    let mut snapshot: PermissionState = match toml::from_str(&contents) {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(?error, path = %path.display(), "permission state invalid; saved grants are unavailable");
            return Some(PermissionState::default());
        }
    };
    if snapshot.validated_mcp_server_grants_version >= VALIDATED_MCP_SERVER_GRANTS_VERSION {
        return Some(snapshot);
    }
    snapshot.allowed_mcp_servers.clear();
    snapshot.validated_mcp_server_grants_version = VALIDATED_MCP_SERVER_GRANTS_VERSION;
    let path = path.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        with_state_file_lock(&path, || {
            let contents = std::fs::read_to_string(&path)?;
            let mut state: PermissionState = toml::from_str(&contents)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            if state.validated_mcp_server_grants_version < VALIDATED_MCP_SERVER_GRANTS_VERSION {
                state.allowed_mcp_servers.clear();
                state.validated_mcp_server_grants_version = VALIDATED_MCP_SERVER_GRANTS_VERSION;
                let contents = toml::to_string_pretty(&state).map_err(std::io::Error::other)?;
                if let Err(error) = writer(&path, &contents) {
                    tracing::warn!(?error, path = %path.display(), "failed writing migrated permission state");
                }
            }
            Ok(state)
        })
    }).await;
    match result {
        Ok(Ok(state)) => Some(state),
        result => {
            tracing::warn!(
                ?result,
                "permission migration unavailable; use the sanitized atomic snapshot"
            );
            Some(snapshot)
        }
    }
}

/// Purpose: This function holds one cross-process lock for a complete state transaction.
/// Input: The state path and a synchronous read or write operation.
/// Output: The operation result, or an error after a bounded lock wait.
/// Note: The stable sidecar remains present across atomic state-file replacement.
fn with_state_file_lock<T>(
    path: &std::path::Path,
    operation: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("permission path has no parent"))?;
    xai_grok_config::create_dir_all_owner_only(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = options.open(path.with_extension("lock"))?;
    if !lock.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "permission lock is not a regular file",
        ));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "permission state lock timed out",
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    operation()
}

async fn try_load_state(path: &std::path::Path) -> Option<PermissionState> {
    try_load_state_with_writer(path, |path, contents| {
        xai_grok_config::fs_atomic::write_atomically(path, contents, None)
    })
    .await
}

async fn load_state_from_dir(
    dir: &std::path::Path,
    client_identifier: Option<&str>,
) -> PermissionState {
    if let Some(id) = client_identifier {
        let per_client = state_file_path(dir, Some(id));
        if let Some(state) = try_load_state(&per_client).await {
            return state;
        }
    }
    try_load_state(&state_file_path(dir, None))
        .await
        .unwrap_or_default()
}

/// Purpose: Read deny decisions without migration, locks, or malformed-file fallback.
/// Input: The project directory and optional client identity.
/// Output: The atomic snapshot, or an error that callers must treat as a refusal.
pub(super) async fn load_state_strict(
    cwd: &AbsPathBuf,
    client_identifier: Option<&str>,
) -> std::io::Result<PermissionState> {
    let dir = state_dir_for_cwd(cwd);
    let path = state_file_path(&dir, client_identifier);
    let contents = match tokio::fs::read_to_string(path).await {
        Ok(contents) => contents,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && client_identifier.is_some() =>
        {
            match tokio::fs::read_to_string(state_file_path(&dir, None)).await {
                Ok(contents) => contents,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(PermissionState::default());
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PermissionState::default());
        }
        Err(error) => return Err(error),
    };
    toml::from_str(&contents)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub(crate) async fn load_state_from_disk(
    cwd: &AbsPathBuf,
    client_identifier: Option<&str>,
) -> PermissionState {
    load_state_from_dir(&state_dir_for_cwd(cwd), client_identifier).await
}

async fn persist_state_to_path_with_writer<F>(
    path: &std::path::Path,
    state: &PermissionState,
    writer: F,
) -> std::io::Result<()>
where
    F: FnOnce(&std::path::Path, &str) -> std::io::Result<()> + Send + 'static,
{
    let contents = toml::to_string_pretty(state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || writer(&path, &contents))
        .await
        .map_err(std::io::Error::other)?
}

async fn persist_state_to_dir(
    dir: &std::path::Path,
    state: &PermissionState,
    client_identifier: Option<&str>,
) {
    let path = state_file_path(dir, client_identifier);
    let result = persist_state_to_path_with_writer(&path, state, |path, contents| {
        with_state_file_lock(path, || {
            xai_grok_config::fs_atomic::write_atomically(path, contents, None)
        })
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(?error, path = %path.display(), "failed persisting permission state");
    }
}

/// Purpose: This function merges saved decisions under a cross-process lock.
/// Input: The target directory, current snapshot, and optional client identity.
/// Output: An atomic file update, or a visible diagnostic on failure.
/// Note: Concurrent stale snapshots cannot erase saved grants or denies.
async fn persist_state_merging_to_dir(
    dir: &std::path::Path,
    state: &PermissionState,
    client_identifier: Option<&str>,
) {
    let path = state_file_path(dir, client_identifier);
    let mut merged = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        with_state_file_lock(&path, || {
            match std::fs::read_to_string(&path) {
                Ok(contents) => {
                    let mut saved: PermissionState =
                        toml::from_str(&contents).map_err(|error| {
                            std::io::Error::new(std::io::ErrorKind::InvalidData, error)
                        })?;
                    if saved.validated_mcp_server_grants_version
                        < VALIDATED_MCP_SERVER_GRANTS_VERSION
                    {
                        saved.allowed_mcp_servers.clear();
                    }
                    merged.merge_grants_from(saved);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let contents = toml::to_string_pretty(&merged).map_err(std::io::Error::other)?;
            xai_grok_config::fs_atomic::write_atomically(&path, &contents, None)
        })
    })
    .await;
    if !matches!(&result, Ok(Ok(()))) {
        tracing::warn!(?result, "failed merging permission state");
    }
}

/// Persist `state`, merging grants/denies already on disk (see
/// [`persist_state_merging_to_dir`]). Use [`replace_state_on_disk`] for an
/// explicit reset.
pub(crate) async fn persist_state(
    cwd: &AbsPathBuf,
    state: &PermissionState,
    client_identifier: Option<&str>,
) {
    let dir = ensure_state_dir(cwd).await;
    persist_state_merging_to_dir(&dir, state, client_identifier).await
}

/// Replace the on-disk state without merging — reset semantics, where the
/// whole point is discarding grants.
///
/// Limitation: a reset clears only the file and the resetting session.
/// Another live session in the same project keeps its in-memory snapshot,
/// still honors the pre-reset grants, and writes them back to disk on its
/// next save (merge-on-write cannot tell a reset-removed grant from one this
/// file never saw). The reset takes full effect once those sessions restart.
pub(crate) async fn replace_state_on_disk(
    cwd: &AbsPathBuf,
    state: &PermissionState,
    client_identifier: Option<&str>,
) {
    let dir = ensure_state_dir(cwd).await;
    persist_state_to_dir(&dir, state, client_identifier).await
}

async fn ensure_state_dir(cwd: &AbsPathBuf) -> std::path::PathBuf {
    // Canonical creator: also tightens the sessions root this write may create,
    // on the blocking pool (mkdir + chmod can stall on slow filesystems). Falls
    // back to the computed path (persist_state_to_dir re-creates it) so a
    // failed ensure still gets a write attempt.
    let cwd_str = cwd.as_str().to_owned();
    let ensured =
        tokio::task::spawn_blocking(move || xai_grok_config::ensure_sessions_cwd_dir(&cwd_str))
            .await
            .map_err(std::io::Error::other)
            .and_then(|r| r);
    match ensured {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!(?e, "failed ensuring sessions cwd dir for permission state");
            state_dir_for_cwd(cwd)
        }
    }
}

pub async fn cleanup_stale_permission_state(max_age: std::time::Duration) {
    let sessions_dir = grok_home().join("sessions");
    let Ok(mut entries) = tokio::fs::read_dir(&sessions_dir).await else {
        return;
    };
    while let Ok(Some(session_entry)) = entries.next_entry().await {
        let Ok(ft) = session_entry.file_type().await else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let session_dir = session_entry.path();
        let Ok(mut files) = tokio::fs::read_dir(&session_dir).await else {
            continue;
        };
        while let Ok(Some(file_entry)) = files.next_entry().await {
            let path = file_entry.path();
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !file_name.starts_with("permission") || !file_name.ends_with(".toml") {
                continue;
            }
            let result = tokio::task::spawn_blocking(move || {
                with_state_file_lock(&path, || {
                    if let Ok(metadata) = std::fs::metadata(&path)
                        && let Ok(modified) = metadata.modified()
                        && let Ok(age) = modified.elapsed()
                        && age > max_age
                    {
                        std::fs::remove_file(&path)?;
                    }
                    Ok(())
                })
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                tracing::warn!(?result, "failed removing stale permission state");
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    // ── PermissionState serialization roundtrip tests ─────────────

    #[test]
    fn default_state_serialization() {
        let state = PermissionState::default();
        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();
        assert!(!restored.allow_bash_execute);
        assert!(restored.allowed_bash_commands.is_empty());
        assert!(restored.disallowed_bash_commands.is_empty());
        assert_eq!(
            restored.validated_mcp_server_grants_version,
            VALIDATED_MCP_SERVER_GRANTS_VERSION
        );
    }

    #[test]
    fn roundtrip_with_allowed_commands() {
        let mut state = PermissionState::default();
        state.allow_bash_execute = true;
        state.allowed_bash_commands.insert("cargo test".to_string());
        state
            .allowed_bash_commands
            .insert("npm run build".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert!(restored.allow_bash_execute);
        assert!(restored.allowed_bash_commands.contains("cargo test"));
        assert!(restored.allowed_bash_commands.contains("npm run build"));
        assert_eq!(restored.allowed_bash_commands.len(), 2);
    }

    #[test]
    fn roundtrip_with_disallowed_commands() {
        let mut state = PermissionState::default();
        state.disallowed_bash_commands.insert("rm -rf".to_string());
        state
            .disallowed_bash_commands
            .insert("git push --force".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        let denied = &restored.disallowed_bash_commands;
        assert!(denied.contains("rm -rf"));
        assert!(denied.contains("git push --force"));
        assert_eq!(denied.len(), 2);
    }

    #[test]
    fn roundtrip_with_both_allowed_and_disallowed() {
        // Simulate a real scenario: some commands explicitly allowed,
        // others explicitly denied.
        let mut state = PermissionState::default();
        state.allow_bash_execute = false;
        state.allowed_bash_commands.insert("cargo test".to_string());
        state.allowed_bash_commands.insert("git status".to_string());
        state
            .disallowed_bash_commands
            .insert("rm -rf /".to_string());
        state.disallowed_bash_commands.insert("curl".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert!(!restored.allow_bash_execute);
        assert_eq!(restored.allowed_bash_commands.len(), 2);
        assert_eq!(restored.disallowed_bash_commands.len(), 2);
        assert!(restored.allowed_bash_commands.contains("cargo test"));
        assert!(restored.disallowed_bash_commands.contains("curl"));
    }

    #[test]
    fn edit_policy_is_persisted() {
        let mut state = PermissionState::default();
        state.edit_policy = EditPolicy::Allow;

        let toml_str = toml::to_string_pretty(&state).unwrap();
        assert!(toml_str.contains("edit_policy"));

        let restored: PermissionState = toml::from_str(&toml_str).unwrap();
        assert_eq!(restored.edit_policy, EditPolicy::Allow);
    }

    #[test]
    fn edit_policy_reject_roundtrip() {
        let mut state = PermissionState::default();
        state.edit_policy = EditPolicy::Reject;

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();
        assert_eq!(restored.edit_policy, EditPolicy::Reject);
    }

    #[test]
    fn missing_edit_policy_defaults_to_ask() {
        let toml_str = r#"allow_bash_execute = false"#;
        let state: PermissionState = toml::from_str(toml_str).unwrap();
        assert_eq!(state.edit_policy, EditPolicy::Ask);
    }

    #[test]
    fn deserialize_from_empty_toml_is_legacy() {
        let state: PermissionState = toml::from_str("").unwrap();
        assert!(!state.allow_bash_execute);
        assert!(state.allowed_bash_commands.is_empty());
        assert!(state.disallowed_bash_commands.is_empty());
        assert_eq!(state.validated_mcp_server_grants_version, 0);
    }

    #[test]
    fn deserialize_partial_toml() {
        // Only some fields present — others should default.
        let toml_str = r#"allow_bash_execute = true"#;
        let state: PermissionState = toml::from_str(toml_str).unwrap();
        assert!(state.allow_bash_execute);
        assert!(state.allowed_bash_commands.is_empty());
        assert!(state.disallowed_bash_commands.is_empty());
    }

    #[test]
    fn roundtrip_with_allowed_web_fetch_domains() {
        let mut state = PermissionState::default();
        state
            .allowed_web_fetch_domains
            .insert("stackoverflow.com".to_string());
        state
            .allowed_web_fetch_domains
            .insert("custom.example.com".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert_eq!(restored.allowed_web_fetch_domains.len(), 2);
        assert!(
            restored
                .allowed_web_fetch_domains
                .contains("stackoverflow.com")
        );
        assert!(
            restored
                .allowed_web_fetch_domains
                .contains("custom.example.com")
        );
    }

    #[test]
    fn roundtrip_with_allowed_mcp_tools() {
        let mut state = PermissionState::default();
        state
            .allowed_mcp_tools
            .insert("grok_com_notion__notion-fetch".to_string());
        state
            .allowed_mcp_tools
            .insert("linear__list_issues".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert_eq!(restored.allowed_mcp_tools.len(), 2);
        assert!(
            restored
                .allowed_mcp_tools
                .contains("grok_com_notion__notion-fetch")
        );
        assert!(restored.allowed_mcp_tools.contains("linear__list_issues"));
        assert!(restored.allowed_mcp_servers.is_empty());
    }

    #[test]
    fn roundtrip_with_allowed_mcp_servers() {
        let mut state = PermissionState::default();
        state
            .allowed_mcp_servers
            .insert("grok_com_slack".to_string());
        state.allowed_mcp_servers.insert("linear".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert_eq!(restored.allowed_mcp_servers.len(), 2);
        assert!(restored.allowed_mcp_servers.contains("grok_com_slack"));
        assert!(restored.allowed_mcp_servers.contains("linear"));
        assert!(restored.allowed_mcp_tools.is_empty());
    }

    #[test]
    fn roundtrip_with_both_mcp_sets() {
        let mut state = PermissionState::default();
        state.allowed_mcp_tools.insert("notion__fetch".to_string());
        state.allowed_mcp_servers.insert("linear".to_string());

        let toml_str = toml::to_string_pretty(&state).unwrap();
        let restored: PermissionState = toml::from_str(&toml_str).unwrap();

        assert_eq!(restored.allowed_mcp_tools.len(), 1);
        assert_eq!(restored.allowed_mcp_servers.len(), 1);
        assert!(restored.allowed_mcp_tools.contains("notion__fetch"));
        assert!(restored.allowed_mcp_servers.contains("linear"));
    }

    #[test]
    fn deserialize_old_state_without_mcp_fields() {
        // A state file from a binary that predates this design has
        // neither MCP field. #[serde(default)] should yield empty sets.
        let toml_str = r#"
allow_bash_execute = true
allowed_bash_commands = ["cargo test"]
allowed_web_fetch_domains = ["github.com"]
"#;
        let state: PermissionState = toml::from_str(toml_str).unwrap();
        assert!(state.allow_bash_execute);
        assert!(state.allowed_bash_commands.contains("cargo test"));
        assert!(state.allowed_web_fetch_domains.contains("github.com"));
        assert!(state.allowed_mcp_tools.is_empty());
        assert!(state.allowed_mcp_servers.is_empty());
        assert_eq!(state.validated_mcp_server_grants_version, 0);
    }

    #[test]
    fn malformed_mcp_server_grants_version_is_legacy() {
        for marker in ["-1", "\"invalid\""] {
            let state: PermissionState =
                toml::from_str(&format!("validated_mcp_server_grants_version = {marker}")).unwrap();
            assert_eq!(state.validated_mcp_server_grants_version, 0);
        }
    }

    #[test]
    fn deserialize_unknown_fields_tolerated() {
        // PermissionState uses #[serde(default)] which provides defaults for
        // missing fields. It does NOT use #[serde(deny_unknown_fields)], so
        // unknown keys in TOML are silently ignored. This is important for
        // forward compatibility: older versions of the binary should be able
        // to read state files written by newer versions that may have added
        // new fields.
        let toml_str = r#"
allow_bash_execute = false
unknown_field = "should be ignored"
allowed_bash_commands = ["ls"]
"#;
        let state: PermissionState = toml::from_str(toml_str).unwrap();
        assert!(!state.allow_bash_execute);
        assert!(state.allowed_bash_commands.contains("ls"));
        assert!(state.disallowed_bash_commands.is_empty());
    }

    // ── Disk persistence roundtrip tests ─────────────────────────

    async fn write_legacy_mcp_state(path: &std::path::Path) {
        tokio::fs::write(
            path,
            r#"
edit_policy = "reject"
allow_bash_execute = true
allowed_bash_commands = ["cargo test"]
disallowed_bash_commands = ["rm"]
allowed_web_fetch_domains = ["example.com"]
allowed_mcp_tools = ["a__b__c"]
allowed_mcp_servers = ["a"]
"#,
        )
        .await
        .unwrap();
    }

    fn assert_legacy_mcp_state_migrated(state: &PermissionState) {
        assert!(state.allowed_mcp_servers.is_empty());
        assert!(state.allowed_mcp_tools.contains("a__b__c"));
        assert!(state.allow_bash_execute);
        assert!(state.allowed_bash_commands.contains("cargo test"));
        assert!(state.disallowed_bash_commands.contains("rm"));
        assert!(state.allowed_web_fetch_domains.contains("example.com"));
        assert_eq!(state.edit_policy, EditPolicy::Reject);
        assert_eq!(
            state.validated_mcp_server_grants_version,
            VALIDATED_MCP_SERVER_GRANTS_VERSION
        );
    }

    #[tokio::test]
    async fn legacy_shared_mcp_server_grants_migrate_and_rewrite() {
        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), None);
        write_legacy_mcp_state(&path).await;

        assert_legacy_mcp_state_migrated(&load_state_from_dir(tmp.path(), None).await);
        let rewritten: PermissionState =
            toml::from_str(&tokio::fs::read_to_string(&path).await.unwrap()).unwrap();
        assert_legacy_mcp_state_migrated(&rewritten);
    }

    #[tokio::test]
    async fn failed_migration_rewrite_preserves_legacy_file_for_retry() {
        fn fail_write(_: &std::path::Path, _: &str) -> std::io::Result<()> {
            Err(std::io::Error::other("injected write failure"))
        }

        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), None);
        write_legacy_mcp_state(&path).await;
        let legacy_contents = tokio::fs::read_to_string(&path).await.unwrap();

        let in_memory = try_load_state_with_writer(&path, fail_write).await.unwrap();
        assert_legacy_mcp_state_migrated(&in_memory);
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            legacy_contents
        );
        let still_legacy: PermissionState = toml::from_str(&legacy_contents).unwrap();
        assert_eq!(still_legacy.validated_mcp_server_grants_version, 0);
        assert!(still_legacy.allowed_mcp_servers.contains("a"));

        assert_legacy_mcp_state_migrated(&try_load_state(&path).await.unwrap());
        let rewritten: PermissionState =
            toml::from_str(&tokio::fs::read_to_string(&path).await.unwrap()).unwrap();
        assert_legacy_mcp_state_migrated(&rewritten);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn persist_state_to_dir_creates_owner_only_dir() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sessions").join("%2Fsome%2Fcwd");

        persist_state_to_dir(&dir, &PermissionState::default(), None).await;

        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[tokio::test]
    async fn current_and_future_mcp_server_grants_are_retained_exactly() {
        for version in [
            VALIDATED_MCP_SERVER_GRANTS_VERSION,
            VALIDATED_MCP_SERVER_GRANTS_VERSION + 1,
            4_294_967_296,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let mut state = PermissionState::default();
            state.validated_mcp_server_grants_version = version;
            state.allowed_mcp_servers.insert("linear".to_owned());
            persist_state_to_dir(tmp.path(), &state, None).await;

            let loaded = load_state_from_dir(tmp.path(), None).await;
            assert!(loaded.allowed_mcp_servers.contains("linear"));
            assert_eq!(loaded.validated_mcp_server_grants_version, version);
            let persisted: PermissionState = toml::from_str(
                &tokio::fs::read_to_string(state_file_path(tmp.path(), None))
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(persisted.validated_mcp_server_grants_version, version);
        }
    }

    #[tokio::test]
    async fn per_client_legacy_migration_rewrites_only_loaded_file() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = state_file_path(tmp.path(), None);
        let per_client = state_file_path(tmp.path(), Some("desktop"));
        let mut shared_state = PermissionState::default();
        shared_state.allowed_mcp_servers.insert("shared".to_owned());
        persist_state_to_dir(tmp.path(), &shared_state, None).await;
        write_legacy_mcp_state(&per_client).await;

        assert_legacy_mcp_state_migrated(&load_state_from_dir(tmp.path(), Some("desktop")).await);
        let shared_after: PermissionState =
            toml::from_str(&tokio::fs::read_to_string(shared).await.unwrap()).unwrap();
        assert!(shared_after.allowed_mcp_servers.contains("shared"));
        let client_after: PermissionState =
            toml::from_str(&tokio::fs::read_to_string(per_client).await.unwrap()).unwrap();
        assert_legacy_mcp_state_migrated(&client_after);
    }

    #[tokio::test]
    async fn per_client_fallback_migrates_shared_file() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = state_file_path(tmp.path(), None);
        write_legacy_mcp_state(&shared).await;

        assert_legacy_mcp_state_migrated(
            &load_state_from_dir(tmp.path(), Some("missing-client")).await,
        );
        let shared_after: PermissionState =
            toml::from_str(&tokio::fs::read_to_string(shared).await.unwrap()).unwrap();
        assert_legacy_mcp_state_migrated(&shared_after);
        assert!(!state_file_path(tmp.path(), Some("missing-client")).exists());
    }

    #[tokio::test]
    async fn persist_and_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut state = PermissionState::default();
        state.allow_bash_execute = true;
        state
            .allowed_bash_commands
            .insert("cargo build".to_string());
        state.disallowed_bash_commands.insert("rm -rf".to_string());

        persist_state_to_dir(tmp.path(), &state, None).await;
        let restored = load_state_from_dir(tmp.path(), None).await;
        assert!(restored.allow_bash_execute);
        assert!(restored.allowed_bash_commands.contains("cargo build"));
        assert!(restored.disallowed_bash_commands.contains("rm -rf"));
    }

    #[tokio::test]
    async fn load_missing_file_returns_default() {
        // Simulates load_state_from_disk behavior for a missing file.
        let path = std::path::Path::new("/nonexistent/permission.toml");
        let result = tokio::fs::read_to_string(path).await;
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let state = PermissionState::default();
                assert!(!state.allow_bash_execute);
            }
            _ => panic!("expected NotFound error"),
        }
    }

    #[tokio::test]
    async fn load_corrupt_file_returns_default() {
        // Simulates load_state_from_disk behavior for corrupt TOML.
        let corrupt = "this is not valid toml {{{{";
        let state: PermissionState = toml::from_str(corrupt).unwrap_or_default();
        assert!(!state.allow_bash_execute);
        assert!(state.allowed_bash_commands.is_empty());
    }

    // ── Per-client state file path tests ──────────────────────────

    #[test]
    fn state_file_path_without_client_id() {
        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), None);
        assert_eq!(path.file_name().unwrap(), "permission.toml");
    }

    #[test]
    fn state_file_path_with_client_id() {
        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), Some("vscode-ext"));
        assert_eq!(path.file_name().unwrap(), "permission_vscode-ext.toml");
    }

    #[test]
    fn state_file_path_empty_client_id() {
        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), Some(""));
        assert_eq!(path.file_name().unwrap(), "permission_.toml");
    }

    #[test]
    fn state_file_path_sanitizes_path_separators() {
        let tmp = tempfile::tempdir().unwrap();
        let path = state_file_path(tmp.path(), Some("foo/bar"));
        assert_eq!(path.file_name().unwrap(), "permission_foo_bar.toml");

        let path = state_file_path(tmp.path(), Some("foo\\bar"));
        assert_eq!(path.file_name().unwrap(), "permission_foo_bar.toml");
    }

    #[test]
    fn sanitize_client_id_prevents_traversal() {
        assert_eq!(sanitize_client_id("foo/../../attack"), "foo_______attack");
        assert_eq!(sanitize_client_id("normal-id"), "normal-id");
        assert_eq!(sanitize_client_id("has\0null"), "has_null");
        assert_eq!(sanitize_client_id("back\\slash"), "back_slash");
    }

    #[tokio::test]
    async fn try_load_state_missing_returns_none() {
        let result = try_load_state(std::path::Path::new("/nonexistent/permission.toml")).await;
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn try_load_state_valid_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("permission.toml");
        let mut expected = PermissionState::default();
        expected.allow_bash_execute = true;
        tokio::fs::write(&path, toml::to_string_pretty(&expected).unwrap())
            .await
            .unwrap();
        let state = try_load_state(&path).await.unwrap();
        assert!(state.allow_bash_execute);
        assert_eq!(
            state.validated_mcp_server_grants_version,
            VALIDATED_MCP_SERVER_GRANTS_VERSION
        );
    }

    #[tokio::test]
    async fn per_client_persist_and_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut state = PermissionState::default();
        state.allow_bash_execute = true;
        state.allowed_bash_commands.insert("cargo test".to_string());

        persist_state_to_dir(dir, &state, Some("client_a")).await;

        let loaded = load_state_from_dir(dir, Some("client_a")).await;
        assert!(loaded.allow_bash_execute);
        assert!(loaded.allowed_bash_commands.contains("cargo test"));
    }

    #[tokio::test]
    async fn held_client_lock_preserves_denies_instead_of_shared_grants() {
        let directory = tempfile::tempdir().unwrap();
        let mut shared = PermissionState::default();
        shared.allowed_mcp_tools.insert("server__tool".into());
        persist_state_to_dir(directory.path(), &shared, None).await;
        let mut client = PermissionState::default();
        client.disallowed_mcp_tools.insert("server__tool".into());
        // Exercise migration as well as the current-format snapshot path.
        client.validated_mcp_server_grants_version = 0;
        let path = state_file_path(directory.path(), Some("desktop"));
        std::fs::write(&path, toml::to_string(&client).unwrap()).unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .unwrap();
        lock.try_lock().unwrap();

        let loaded = tokio::time::timeout(
            std::time::Duration::from_secs(7),
            load_state_from_dir(directory.path(), Some("desktop")),
        )
        .await
        .unwrap();
        assert!(loaded.disallowed_mcp_tools.contains("server__tool"));
        assert!(!loaded.allowed_mcp_tools.contains("server__tool"));
        assert_eq!(
            loaded.validated_mcp_server_grants_version,
            VALIDATED_MCP_SERVER_GRANTS_VERSION
        );
        client.validated_mcp_server_grants_version = VALIDATED_MCP_SERVER_GRANTS_VERSION;
        std::fs::write(&path, toml::to_string(&client).unwrap()).unwrap();
        let current = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            load_state_from_dir(directory.path(), Some("desktop")),
        )
        .await
        .unwrap();
        assert!(current.disallowed_mcp_tools.contains("server__tool"));
        assert!(!current.allowed_mcp_tools.contains("server__tool"));
    }

    #[tokio::test]
    async fn malformed_client_state_does_not_inherit_shared_grants() {
        let directory = tempfile::tempdir().unwrap();
        let mut shared = PermissionState::default();
        shared.allowed_mcp_tools.insert("server__tool".into());
        persist_state_to_dir(directory.path(), &shared, None).await;
        std::fs::write(
            state_file_path(directory.path(), Some("desktop")),
            "invalid = [",
        )
        .unwrap();
        let loaded = load_state_from_dir(directory.path(), Some("desktop")).await;
        assert!(loaded.allowed_mcp_tools.is_empty());
    }

    #[tokio::test]
    async fn per_client_load_falls_back_to_shared() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut shared_state = PermissionState::default();
        shared_state.allow_bash_execute = true;
        shared_state
            .allowed_bash_commands
            .insert("cargo test".to_string());
        persist_state_to_dir(dir, &shared_state, None).await;

        let loaded = load_state_from_dir(dir, Some("new_client")).await;
        assert!(loaded.allow_bash_execute);
        assert!(loaded.allowed_bash_commands.contains("cargo test"));
    }

    #[tokio::test]
    async fn per_client_file_takes_priority_over_shared() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut shared_state = PermissionState::default();
        shared_state.allow_bash_execute = true;
        persist_state_to_dir(dir, &shared_state, None).await;

        let mut client_state = PermissionState::default();
        client_state.allow_bash_execute = false;
        client_state
            .allowed_bash_commands
            .insert("npm test".to_string());
        persist_state_to_dir(dir, &client_state, Some("my-client")).await;

        let loaded = load_state_from_dir(dir, Some("my-client")).await;
        assert!(!loaded.allow_bash_execute);
        assert!(loaded.allowed_bash_commands.contains("npm test"));

        let shared_loaded = load_state_from_dir(dir, None).await;
        assert!(shared_loaded.allow_bash_execute);
    }

    #[tokio::test]
    async fn load_none_client_returns_default_when_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        let loaded = load_state_from_dir(tmp.path(), None).await;
        assert!(!loaded.allow_bash_execute);
        assert!(loaded.allowed_bash_commands.is_empty());
    }

    #[tokio::test]
    async fn per_client_isolation_between_clients() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut state_a = PermissionState::default();
        state_a
            .allowed_bash_commands
            .insert("cargo test".to_string());
        persist_state_to_dir(dir, &state_a, Some("client_a")).await;

        let mut state_b = PermissionState::default();
        state_b.allowed_bash_commands.insert("npm test".to_string());
        persist_state_to_dir(dir, &state_b, Some("client_b")).await;

        let loaded_a = load_state_from_dir(dir, Some("client_a")).await;
        assert!(loaded_a.allowed_bash_commands.contains("cargo test"));
        assert!(!loaded_a.allowed_bash_commands.contains("npm test"));

        let loaded_b = load_state_from_dir(dir, Some("client_b")).await;
        assert!(loaded_b.allowed_bash_commands.contains("npm test"));
        assert!(!loaded_b.allowed_bash_commands.contains("cargo test"));
    }

    // ── merge-on-write / concurrent sessions ─────────────────────

    /// Two sessions in the same project persist independently; the second
    /// write must not erase grants or "never allow" denies the first one saved
    /// (last-writer-wins).
    #[tokio::test]
    async fn persist_merges_grants_and_denies_already_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut session_a = PermissionState::default();
        session_a
            .allowed_bash_commands
            .insert("cargo test".to_string());
        session_a
            .disallowed_bash_commands
            .insert("git push".to_string());
        session_a
            .allowed_web_fetch_domains
            .insert("docs.rs".to_string());
        session_a
            .disallowed_mcp_tools
            .insert("server__delete".into());
        session_a
            .disallowed_web_fetch_domains
            .insert("denied.test".into());
        persist_state_merging_to_dir(dir, &session_a, None).await;

        // Session B loaded before A persisted, so its snapshot lacks A's state.
        let mut session_b = PermissionState::default();
        session_b
            .allowed_bash_commands
            .insert("npm test".to_string());
        persist_state_merging_to_dir(dir, &session_b, None).await;

        let loaded = load_state_from_dir(dir, None).await;
        assert!(loaded.allowed_bash_commands.contains("cargo test"));
        assert!(loaded.allowed_bash_commands.contains("npm test"));
        assert!(loaded.disallowed_bash_commands.contains("git push"));
        assert!(loaded.allowed_web_fetch_domains.contains("docs.rs"));
        assert!(loaded.disallowed_mcp_tools.contains("server__delete"));
        assert!(loaded.disallowed_web_fetch_domains.contains("denied.test"));

        // An explicit reset replaces instead of merging.
        persist_state_to_dir(dir, &PermissionState::default(), None).await;
        let reset = load_state_from_dir(dir, None).await;
        assert!(reset.allowed_bash_commands.is_empty());
        assert!(reset.disallowed_bash_commands.is_empty());
        assert!(reset.disallowed_mcp_tools.is_empty());
        assert!(reset.disallowed_web_fetch_domains.is_empty());
    }

    #[test]
    fn merge_grants_unions_sets_and_keeps_scalars() {
        let mut a = PermissionState::default();
        a.allowed_bash_commands.insert("cargo test".to_string());
        a.edit_policy = EditPolicy::Ask;

        let mut b = PermissionState::default();
        b.allowed_bash_commands.insert("npm test".to_string());
        b.disallowed_bash_commands.insert("rm -rf".to_string());
        b.allowed_mcp_tools.insert("linear__get_issue".to_string());
        b.disallowed_mcp_tools.insert("linear__delete".into());
        b.disallowed_web_fetch_domains.insert("example.test".into());
        b.allow_bash_execute = true;
        b.edit_policy = EditPolicy::Allow;

        a.merge_grants_from(b);
        assert!(a.allowed_bash_commands.contains("cargo test"));
        assert!(a.allowed_bash_commands.contains("npm test"));
        assert!(a.disallowed_bash_commands.contains("rm -rf"));
        assert!(a.allowed_mcp_tools.contains("linear__get_issue"));
        assert!(a.disallowed_mcp_tools.contains("linear__delete"));
        assert!(a.disallowed_web_fetch_domains.contains("example.test"));
        assert!(a.allow_bash_execute);
        // Scalar policy keeps the in-memory session's value.
        assert_eq!(a.edit_policy, EditPolicy::Ask);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_stale_writers_keep_every_saved_deny() {
        let directory = tempfile::tempdir().unwrap();
        let mut tasks = Vec::new();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(24));
        for index in 0..24 {
            let path = directory.path().to_path_buf();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                let mut state = PermissionState::default();
                state
                    .disallowed_mcp_tools
                    .insert(format!("server__tool{index}"));
                state
                    .disallowed_web_fetch_domains
                    .insert(format!("host{index}.test"));
                barrier.wait().await;
                persist_state_merging_to_dir(&path, &state, None).await;
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        let saved = load_state_from_dir(directory.path(), None).await;
        assert_eq!(saved.disallowed_mcp_tools.len(), 24);
        assert_eq!(saved.disallowed_web_fetch_domains.len(), 24);
    }

    #[test]
    fn independent_state_lock_handles_exclude_each_other() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("permission.toml");
        with_state_file_lock(&path, || {
            let second = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path.with_extension("lock"))?;
            assert!(matches!(
                second.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            Ok(())
        })
        .unwrap();
        with_state_file_lock(&path, || Ok(())).unwrap();
    }
    #[tokio::test]
    async fn subprocess_state_writer() {
        let Some(directory) = std::env::var_os("BLADERUNNER_TEST_PERMISSION_DIR") else {
            return;
        };
        let index = std::env::var("BLADERUNNER_TEST_PERMISSION_INDEX").unwrap();
        let directory = std::path::PathBuf::from(directory);
        std::fs::write(directory.join(format!("ready-{index}")), "ready").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !directory.join("start").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "writer start deadline"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let mut state = PermissionState::default();
        state
            .disallowed_mcp_tools
            .insert(format!("server__tool{index}"));
        state
            .disallowed_web_fetch_domains
            .insert(format!("host{index}.test"));
        persist_state_merging_to_dir(&directory, &state, None).await;
    }

    #[test]
    fn separate_processes_keep_each_saved_deny() {
        let directory = tempfile::tempdir().unwrap();
        let mut children = Vec::new();
        for index in 0..8 {
            children.push(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "permission::state::tests::subprocess_state_writer",
                        "--nocapture",
                    ])
                    .env("BLADERUNNER_TEST_PERMISSION_DIR", directory.path())
                    .env("BLADERUNNER_TEST_PERMISSION_INDEX", index.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !(0..8).all(|index| directory.path().join(format!("ready-{index}")).exists()) {
            assert!(
                std::time::Instant::now() < deadline,
                "all writer processes must start"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::fs::write(directory.path().join("start"), "start").unwrap();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let contents = std::fs::read_to_string(directory.path().join("permission.toml")).unwrap();
        let saved: PermissionState = toml::from_str(&contents).unwrap();
        assert_eq!(saved.disallowed_mcp_tools.len(), 8);
        assert_eq!(saved.disallowed_web_fetch_domains.len(), 8);
    }
}
