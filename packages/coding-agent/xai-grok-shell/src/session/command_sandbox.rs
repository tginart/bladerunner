//! Purpose: Establish the complete local command boundary before setup or tool subprocesses start.
//! Input: The local opt-in, durable session pin, actual workspace, and CLI permission rules.
//! Output: An immutable runtime and router. Unsupported hosts or storage errors refuse the session.

use super::persistence::PersistenceHandle;
use agent_client_protocol as acp;
use std::sync::Arc;
use xai_grok_paths::AbsPathBuf;
use xai_grok_workspace::command_sandbox::{
    CommandSandbox, CommandSandboxRouter, OwnerRegistration,
};
use xai_grok_workspace::permission::types::PermissionRule;

pub(crate) type Boundary = (Arc<CommandSandbox>, Arc<CommandSandboxRouter>);

pub(crate) fn error(error: impl std::fmt::Display) -> acp::Error {
    acp::Error::internal_error().data(format!("Command sandbox refused: {error}"))
}

/// Purpose: Open the complete opt-in boundary after the durable session mode is known.
/// Input: The session persistence actor, actual workspace, and explicit CLI rules.
/// Output: The runtime and owner router, or a fail-closed initialization error.
pub(crate) async fn open(
    persistence: &PersistenceHandle,
    cwd: &AbsPathBuf,
    cli_rules: Vec<PermissionRule>,
    pinned: bool,
) -> Result<Option<(Arc<CommandSandbox>, Arc<CommandSandboxRouter>)>, acp::Error> {
    if !effective_mode(persistence, pinned).await? {
        return Ok(None);
    }
    let trusted = crate::agent::folder_trust::project_scope_allowed(cwd.as_path());
    let mut config =
        xai_grok_workspace::permission::resolution::resolve_permission_config_with_fallback(
            cwd.as_path(),
            trusted,
        )
        .await
        .unwrap_or_default();
    config.rules.extend(cli_rules);
    let control_dir = std::env::var_os("GROK_LEADER_SOCKET")
        .map(std::path::PathBuf::from)
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| xai_grok_config::grok_home().join("leaders"));
    let runtime = CommandSandbox::open_with_permissions(
        cwd.as_path().to_path_buf(),
        control_dir,
        Some(config),
    )
    .await
    .map_err(error)?;
    let router = CommandSandboxRouter::new(runtime.clone());
    Ok(Some((runtime, router)))
}

/*
Purpose: This function checks the authoritative pin before any startup subprocess can run.
Input: The persistence actor, local opt-in, and a previously observed saved pin.
Output: The current mode. Storage failures and unsupported pin operations refuse startup.
*/
pub(crate) async fn effective_mode(
    persistence: &PersistenceHandle,
    pinned: bool,
) -> Result<bool, acp::Error> {
    let requested = xai_grok_workspace::command_sandbox::settings::requested().map_err(error)?;
    read_effective_mode(persistence, requested, pinned).await
}

async fn read_effective_mode(
    persistence: &PersistenceHandle,
    requested: bool,
    pinned: bool,
) -> Result<bool, acp::Error> {
    persistence
        .command_sandbox_mode(requested || pinned)
        .await
        .map_err(error)
}

/*
Purpose: This function opens a child's own pinned boundary even when its parent is unconfined.
Input: The copied child persistence, saved or authorized cwd, optional host worktree, and confined parent.
Output: A boundary at the saved cwd. A model cwd cannot expand a confined parent's root.
Note: An initialized empty parent policy contributes no rules. Permission lookup errors refuse startup.
*/
pub(crate) async fn open_child(
    persistence: &PersistenceHandle,
    cwd: &AbsPathBuf,
    registered_worktree: Option<&std::path::Path>,
    parent: Option<&Boundary>,
    inherited_permissions: Option<&xai_grok_workspace::permission::PermissionHandle>,
) -> Result<Option<Boundary>, acp::Error> {
    let pinned = effective_mode(persistence, parent.is_some()).await?;
    if !pinned {
        return Ok(None);
    }
    if let Some((runtime, router)) = parent {
        let child = runtime
            .open_child_for_registered_worktree(cwd.as_path(), registered_worktree)
            .await
            .map_err(error)?;
        return Ok(Some((child, router.clone())));
    }
    let rules = match inherited_permissions {
        Some(permissions) => {
            permissions
                .sandbox_filesystem_permissions()
                .await
                .map_err(error)?
                .unwrap_or_default()
                .rules
        }
        None => Vec::new(),
    };
    open(persistence, cwd, rules, pinned).await
}

/*
Purpose: This function blocks code restore until its subprocess path supports the active boundary.
Input: The authoritative mode, requested restore action, and deferred restore future.
Output: Restore metadata for an unconfined session, or an explicit refusal before the future executes.
*/
pub(crate) async fn restore_code(
    enforced: bool,
    requested: bool,
    restore: impl std::future::Future<Output = Option<serde_json::Value>>,
) -> Result<Option<serde_json::Value>, acp::Error> {
    if enforced && requested {
        return Err(error(
            "restore_code is unavailable with command sandbox enforcement; no restore command ran",
        ));
    }
    if !requested {
        return Ok(None);
    }
    Ok(restore.await)
}

/*
Purpose: This guard revokes a registration if actor setup fails or its task drops before normal teardown.
Input: The router, actual owner, and exact registration token from actor setup.
Output: Synchronous fallback cleanup. Completed normal teardown makes the guard a no-op.
*/
pub(crate) struct StartupRegistration {
    router: Arc<CommandSandboxRouter>,
    owner: String,
    registration: Option<OwnerRegistration>,
}

impl StartupRegistration {
    pub(crate) fn new(
        router: Arc<CommandSandboxRouter>,
        owner: String,
        registration: OwnerRegistration,
    ) -> Self {
        Self {
            router,
            owner,
            registration: Some(registration),
        }
    }

    pub(crate) fn registration(&self) -> OwnerRegistration {
        self.registration
            .as_ref()
            .expect("startup has not committed")
            .clone()
    }
}

impl Drop for StartupRegistration {
    fn drop(&mut self) {
        if let Some(registration) = &self.registration {
            self.router.rollback_owner(&self.owner, registration);
        }
    }
}

#[cfg(test)]
#[path = "command_sandbox_tests.rs"]
mod tests;
