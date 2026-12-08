//! Purpose: Enforce the opt-in command sandbox without confine the host agent.
//! Input: The workspace, the immutable backend, and owner-mediated permission answers.
//! Output: Wrapped commands, bounded replay, and authenticated proxy requests.
//! Note: Existing process profiles and host inference or MCP connections stay independent.

pub mod permission;
mod permission_adapter;
pub use permission_adapter::AcpSandboxPermissionPrompter;
mod policy_floor;
mod router;
pub mod settings;
pub(crate) mod workspace_permission;
pub use router::{CommandSandboxRouter, OwnerRegistration};

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use xai_grok_egress_proxy::{
    Decider, Decision, EgressProxy, EgressProxyHandle, EgressProxyOptions,
};
use xai_grok_sandbox::command::backend::wrap_for_mode;
use xai_grok_sandbox::command::grants::{
    Clock, Expiry, Grant, GrantDecision, GrantId, GrantScope, GrantSubject, HostPattern,
    Provenance, SystemClock,
};
use xai_grok_sandbox::command::policy::{EnvPolicy, PolicyInputs, ProxyEndpoint, daemon_tmp_dirs};
use xai_grok_sandbox::command::protected::{FileOwner, HeldDir};
use xai_grok_sandbox::command::violation::{
    CommandExit, DecodeInput, ProposalBounds, bases_from_env,
};
use xai_grok_sandbox::command::{
    CallId, CallKind, CommandTag, GitConfigEnv, GrantStore, HostProbe, OriginalArgv,
    SandboxBackend, SandboxMode, SandboxPolicy, ServedRoot, allows_not_denied, decode,
    detect_backend,
};
use xai_grok_sandbox::{ProfileName, SandboxProfile, WebsiteAction, WebsiteOrigin, WebsitePolicy};
use xai_grok_tools::sandbox_launch::{
    CommandOutcome, Completion, LaunchReceipt, SandboxLaunch, SandboxLaunchError, child_env,
};

use permission::{
    SandboxNetworkPreflight, SandboxPermissionDecision, SandboxPermissionPrompter,
    SandboxPermissionRequest,
};

const MAX_CALLS: usize = 512;
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, thiserror::Error)]
pub enum CommandSandboxError {
    #[error("command sandbox enforcement is unavailable: {0}; no command ran")]
    Unavailable(String),
    #[error("command sandbox refused the launch: {0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Policy(#[from] xai_grok_sandbox::command::PolicyError),
    #[error(transparent)]
    Wrap(#[from] xai_grok_sandbox::command::SandboxCommandError),
    #[error(transparent)]
    Proxy(#[from] xai_grok_egress_proxy::ProxyError),
}

/// Purpose: Bind one command attempt to its real owner and immutable policy receipt.
/// Input: The backend request identity and the policy from the launch hook.
/// Output: The state for a permission answer, a replay, and credential cleanup.
struct Call {
    owner: Option<String>,
    command: String,
    epoch: u64,
    running: bool,
    replayed: bool,
    once: Vec<Grant>,
    policy: Option<SandboxPolicy>,
    original: Option<OriginalArgv>,
    bases: Vec<PathBuf>,
    cancel: CancellationToken,
}

/// Purpose: Keep grant rows and persisted-deny knowledge in one authorization snapshot.
/// Input: A grant store refresh. Unknown deny state withholds every allow scope.
/// Output: The rows and deny-state flag used by command and proxy decisions.
#[derive(Default)]
struct GrantRows {
    persisted_denies_known: bool,
    rows: Vec<(Option<String>, Grant)>,
}

/// Purpose: Own the command boundary, grants, and proxy for a workspace.
/// Input: Explicit activation and owner-specific permission adapters.
/// Output: A shared launch hook. No missing backend or proxy permits a bare command.
pub struct CommandSandbox {
    root: ServedRoot,
    profile: SandboxProfile,
    tmp_dirs: &'static [ServedRoot],
    grok_home: PathBuf,
    user_home: Option<PathBuf>,
    control_socket_dir: PathBuf,
    git_env: GitConfigEnv,
    backend: Box<dyn SandboxBackend>,
    clock: Arc<dyn Clock>,
    store: tokio::sync::Mutex<GrantStore>,
    rows: RwLock<GrantRows>,
    owners: RwLock<HashMap<String, Arc<dyn SandboxPermissionPrompter>>>,
    owner_profiles: RwLock<HashMap<String, Result<SandboxProfile, String>>>,
    calls: Mutex<HashMap<CallId, Call>>,
    proxy: OnceLock<Arc<EgressProxyHandle>>,
    tasks: Mutex<JoinSet<()>>,
    session_dir: HeldDir,
    command_dir: PathBuf,
}

struct OpenInputs {
    workspace_root: PathBuf,
    grok_home: PathBuf,
    user_home: Option<PathBuf>,
    control_socket_dir: PathBuf,
    git_env: GitConfigEnv,
    profile: SandboxProfile,
    tmp_dirs: &'static [ServedRoot],
    backend: Box<dyn SandboxBackend>,
    clock: Arc<dyn Clock>,
    proxy_options: EgressProxyOptions,
}

struct MintedCredential {
    proxy: Arc<EgressProxyHandle>,
    credential: xai_grok_egress_proxy::ProxyCredential,
    kept: bool,
}

impl Drop for MintedCredential {
    fn drop(&mut self) {
        if !self.kept {
            self.proxy.revoke_credential(&self.credential);
        }
    }
}

static HOST_PROBE: tokio::sync::OnceCell<HostProbe> = tokio::sync::OnceCell::const_new();

async fn host_backend() -> Result<Box<dyn SandboxBackend>, CommandSandboxError> {
    let probe = HOST_PROBE
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(HostProbe::run)
                .await
                .map_err(|error| CommandSandboxError::Unavailable(error.to_string()))
        })
        .await?;
    detect_backend(probe)
        .ok_or_else(|| CommandSandboxError::Unavailable(format!("{:?}", probe.preferred_backend())))
}

impl CommandSandbox {
    /// Purpose: Create the kernel boundary and proxy before any command can use this mode.
    /// Input: The served workspace and the actual control socket directory.
    /// Output: A ready runtime, or an error. Other platforms refuse enforcement explicitly.
    pub async fn open(
        workspace_root: PathBuf,
        control_socket_dir: PathBuf,
    ) -> Result<Arc<Self>, CommandSandboxError> {
        let permissions = crate::permission::resolution::resolve_permission_config_with_fallback(
            &workspace_root,
            true,
        )
        .await;
        Self::open_with_permissions(workspace_root, control_socket_dir, permissions).await
    }

    pub async fn open_with_permissions(
        workspace_root: PathBuf,
        control_socket_dir: PathBuf,
        permissions: Option<crate::permission::types::PermissionConfig>,
    ) -> Result<Arc<Self>, CommandSandboxError> {
        let backend = host_backend().await?;
        let mut profile = ProfileName::Workspace
            .resolve_profile(
                &workspace_root,
                &xai_grok_sandbox::load_sandbox_config(&workspace_root),
            )
            .map_err(|error| CommandSandboxError::Refused(error.to_string()))?;
        policy_floor::apply(&mut profile, &workspace_root, permissions.as_ref())?;
        Self::open_with(OpenInputs {
            workspace_root,
            grok_home: xai_grok_config::grok_home(),
            user_home: std::env::home_dir(),
            control_socket_dir,
            git_env: GitConfigEnv::from_host(),
            profile,
            tmp_dirs: daemon_tmp_dirs(),
            backend,
            clock: Arc::new(SystemClock),
            proxy_options: EgressProxyOptions::default(),
        })
        .await
    }

    /// Purpose: Bind a registered child worktree without weaken the parent's denied paths.
    /// Input: The actual child cwd from session registration, never a tool argument.
    /// Output: An independent runtime with the common protected floor and inherited denials.
    pub async fn open_child(
        &self,
        workspace_root: PathBuf,
    ) -> Result<Arc<Self>, CommandSandboxError> {
        let mut profile = ProfileName::Workspace
            .resolve_profile(
                &workspace_root,
                &xai_grok_sandbox::load_sandbox_config(&workspace_root),
            )
            .map_err(|error| CommandSandboxError::Refused(error.to_string()))?;
        let child_root = xai_grok_sandbox::command::canonical_path(&workspace_root);
        inherit_paths(
            &mut profile.deny,
            &self.profile.deny,
            self.root.real(),
            &child_root,
        );
        for source in &self.profile.write_deny {
            if !profile.write_deny.contains(source) {
                profile.write_deny.push(source.clone());
            }
            if let Ok(relative) = source.path.strip_prefix(self.root.real()) {
                let mut rebased = source.clone();
                rebased.path = child_root.join(relative);
                if !profile.write_deny.contains(&rebased) {
                    profile.write_deny.push(rebased);
                }
            }
        }
        let permissions = crate::permission::resolution::resolve_permission_config_with_fallback(
            &workspace_root,
            true,
        )
        .await;
        policy_floor::apply(&mut profile, &workspace_root, permissions.as_ref())?;
        profile.default_read &= self.profile.default_read;
        Self::open_with(OpenInputs {
            workspace_root,
            grok_home: self.grok_home.clone(),
            user_home: self.user_home.clone(),
            control_socket_dir: self.control_socket_dir.clone(),
            git_env: self.git_env.clone(),
            profile,
            tmp_dirs: self.tmp_dirs,
            backend: host_backend().await?,
            clock: self.clock.clone(),
            proxy_options: EgressProxyOptions::default(),
        })
        .await
    }

    /// Purpose: Refuse a model cwd that expands its confined parent's workspace authority.
    /// Input: The execution cwd and an optional host-validated worktree path.
    /// Output: One canonical served root. The saved child cwd must use this same root.
    pub fn authorize_child_workspace(
        &self,
        cwd: &Path,
        registered_worktree: Option<&Path>,
    ) -> Result<PathBuf, CommandSandboxError> {
        let refused = |error: std::io::Error| CommandSandboxError::Refused(error.to_string());
        let root = dunce::canonicalize(cwd).map_err(refused)?;
        if !root.is_dir() {
            return Err(CommandSandboxError::Refused(
                "child workspace is not a directory".into(),
            ));
        }
        if let Some(worktree) = registered_worktree {
            if std::fs::symlink_metadata(worktree)
                .map_err(refused)?
                .file_type()
                .is_symlink()
                || root != dunce::canonicalize(worktree).map_err(refused)?
            {
                return Err(CommandSandboxError::Refused(
                    "child cwd does not match its registered worktree".into(),
                ));
            }
        } else if !root.starts_with(self.workspace_root()) {
            return Err(CommandSandboxError::Refused("child cwd is outside its parent's command sandbox workspace; use an authorized worktree or a cwd within that workspace".into()));
        }
        Ok(root)
    }

    /// Purpose: Keep the saved cwd and the actual child boundary at the same authorized root.
    /// Input: The execution cwd and an optional host-validated worktree path.
    /// Output: A narrower child boundary, or a refusal before the child accepts commands.
    pub async fn open_child_for_registered_worktree(
        &self,
        cwd: &Path,
        registered_worktree: Option<&Path>,
    ) -> Result<Arc<Self>, CommandSandboxError> {
        let root = self.authorize_child_workspace(cwd, registered_worktree)?;
        let child = self.open_child(root.clone()).await?;
        if child.workspace_root() != root.as_path() {
            return Err(CommandSandboxError::Refused(
                "child workspace changed while its boundary opened".into(),
            ));
        }
        Ok(child)
    }

    /// Purpose: Construct the same runtime with injected host facts for integration tests.
    /// Input: Explicit paths, policy, backend, clock, and proxy resolver or connector.
    /// Output: A ready runtime with no process-global environment mutation.
    async fn open_with(inputs: OpenInputs) -> Result<Arc<Self>, CommandSandboxError> {
        let OpenInputs {
            workspace_root,
            grok_home,
            user_home,
            control_socket_dir,
            git_env,
            profile,
            tmp_dirs,
            backend,
            clock,
            proxy_options,
        } = inputs;
        let root = ServedRoot::pin(workspace_root);
        let grok_home = xai_grok_sandbox::command::canonical_path(&grok_home);
        let protected_inputs = xai_grok_sandbox::command::protected::ProtectedInputs {
            workspace_root: &root,
            grok_home: &grok_home,
            user_home: user_home.as_deref(),
            control_socket_dir: &control_socket_dir,
            git_env: &git_env,
        };
        let command_dir =
            xai_grok_sandbox::command::protected::session_command_dir(&protected_inputs);
        let anchor = grok_home.clone();
        let create = command_dir.clone();
        let session_dir = tokio::task::spawn_blocking(move || {
            HeldDir::open(&anchor, &create, FileOwner::Daemon, true)
        })
        .await
        .map_err(|error| CommandSandboxError::Refused(error.to_string()))??;
        let initial = SandboxPolicy::build(PolicyInputs {
            workspace_root: &root,
            profile: &profile,
            grants: &[],
            proxy: None,
            tmp_dirs,
            control_socket_dir: &control_socket_dir,
            grok_home: &grok_home,
            user_home: user_home.as_deref(),
            git_env: &git_env,
        })?;
        if !initial.is_protected(&control_socket_dir) {
            return Err(CommandSandboxError::Refused(
                "control socket directory is not protected".into(),
            ));
        }
        let store = GrantStore::open_in(
            &grok_home,
            root.real(),
            initial.protected.clone(),
            user_home.as_deref(),
            clock.clone(),
        )
        .await;
        let runtime = Arc::new(Self {
            root,
            profile,
            tmp_dirs,
            grok_home,
            user_home,
            control_socket_dir,
            git_env,
            backend,
            clock,
            store: tokio::sync::Mutex::new(store),
            rows: RwLock::new(GrantRows::default()),
            owners: RwLock::new(HashMap::new()),
            owner_profiles: RwLock::new(HashMap::new()),
            calls: Mutex::new(HashMap::new()),
            proxy: OnceLock::new(),
            tasks: Mutex::new(JoinSet::new()),
            session_dir,
            command_dir,
        });
        runtime.refresh_rows().await;
        let proxy = EgressProxy::start_with(
            WebsitePolicy::new(WebsiteAction::Allow, [], []),
            Arc::new(NetworkDecider(Arc::downgrade(&runtime))),
            proxy_options,
        )
        .await?;
        runtime
            .proxy
            .set(Arc::new(proxy))
            .map_err(|_| CommandSandboxError::Refused("proxy already started".into()))?;
        Ok(runtime)
    }

    /// The canonical workspace root that bounds persisted workspace grants.
    pub fn workspace_root(&self) -> &Path {
        self.root.real()
    }

    pub fn bind_owner(&self, session_id: String, prompter: Arc<dyn SandboxPermissionPrompter>) {
        self.owners.write().insert(session_id, prompter);
    }

    /// Purpose: Revoke the owner's live authority before asynchronous teardown can yield.
    /// Input: The session that has ended. Other owners retain their own calls and credentials.
    /// Output: Pending requests and active proxy relays cancel immediately.
    pub fn withdraw_owner(&self, session_id: &str) {
        self.owners.write().remove(session_id);
        self.owner_profiles.write().remove(session_id);
        let ids: Vec<CallId> = self
            .calls
            .lock()
            .iter()
            .filter(|(_, call)| call.owner.as_deref() == Some(session_id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.release(&id);
        }
    }

    /// Purpose: Finish owner teardown after its authority has been withdrawn.
    /// Input: The ended session. The host also stops the owner's command processes.
    /// Output: Session grants are discarded. Persistent decisions remain available to later sessions.
    pub async fn unbind_owner(&self, session_id: &str) {
        self.withdraw_owner(session_id);
        self.store.lock().await.clear_session(session_id);
        self.refresh_rows().await;
    }

    /// Purpose: Refresh persisted grants without a filesystem permission query.
    /// Input: The current workspace and global stores, plus owner-specific session grants.
    /// Output: A grant snapshot with persisted-deny knowledge for the next authorization.
    async fn refresh_grant_rows(&self) {
        let mut store = self.store.lock().await;
        store.reload_if_changed().await;
        let mut rows: Vec<_> = store
            .live_shared()
            .into_iter()
            .map(|row| (None, row))
            .collect();
        rows.extend(
            store
                .live_session_rows()
                .into_iter()
                .map(|(owner, row)| (Some(owner), row)),
        );
        *self.rows.write() = GrantRows {
            persisted_denies_known: store.persisted_denies_known(),
            rows,
        };
    }

    /// Purpose: Refresh grant rows and each owner's filesystem policy before a command launch.
    /// Input: The live grant stores and registered permission adapters.
    /// Output: Current grant rows and owner profiles, including refused policy queries.
    async fn refresh_rows(&self) {
        self.refresh_grant_rows().await;
        let owners: Vec<_> = self
            .owners
            .read()
            .iter()
            .map(|(owner, prompter)| (owner.clone(), prompter.clone()))
            .collect();
        for (owner, prompter) in owners {
            let profile = match tokio::time::timeout(
                Duration::from_secs(5),
                prompter.filesystem_permissions(),
            )
            .await
            {
                Ok(Ok(config)) => {
                    let mut profile = self.profile.clone();
                    policy_floor::apply(&mut profile, self.root.real(), config.as_ref())
                        .map(|()| profile)
                        .map_err(|error| error.to_string())
                }
                Ok(Err(error)) => Err(error),
                Err(_) => Err("filesystem permission policy query timed out".into()),
            };
            if self
                .owners
                .read()
                .get(&owner)
                .is_some_and(|current| Arc::ptr_eq(current, &prompter))
            {
                self.owner_profiles.write().insert(owner, profile);
            }
        }
    }

    /// Purpose: Select owner-specific live rows without allows when persisted denies are unknown.
    /// Input: The owner, call rows, and the last grant snapshot.
    /// Output: Known denies and only those allows whose persisted deny state is known.
    fn live_rows(&self, owner: Option<&str>, once: &[Grant]) -> Vec<Grant> {
        let now = self.clock.now_unix();
        let snapshot = self.rows.read();
        let mut rows: Vec<Grant> = snapshot
            .rows
            .iter()
            .filter(|(session, row)| {
                row.is_live(now) && (session.is_none() || session.as_deref() == owner)
            })
            .map(|(_, row)| row.clone())
            .collect();
        rows.extend(once.iter().filter(|row| row.is_live(now)).cloned());
        if !snapshot.persisted_denies_known {
            rows.retain(|row| row.decision == GrantDecision::Deny);
        }
        rows
    }

    fn profile_for_owner(
        &self,
        owner: Option<&str>,
    ) -> Result<SandboxProfile, CommandSandboxError> {
        let Some(owner) = owner else {
            return Ok(self.profile.clone());
        };
        self.owner_profiles
            .read()
            .get(owner)
            .cloned()
            .unwrap_or_else(|| Err("no filesystem policy for this sandbox owner".into()))
            .map_err(CommandSandboxError::Refused)
    }

    fn subject_permitted(&self, owner: &str, grant: &Grant) -> bool {
        let Ok(profile) = self.profile_for_owner(Some(owner)) else {
            return false;
        };
        let policy = SandboxPolicy::build(PolicyInputs {
            workspace_root: &self.root,
            profile: &profile,
            grants: &[],
            proxy: None,
            tmp_dirs: self.tmp_dirs,
            control_socket_dir: &self.control_socket_dir,
            grok_home: &self.grok_home,
            user_home: self.user_home.as_deref(),
            git_env: &self.git_env,
        });
        policy.is_ok_and(|mut policy| policy.apply_grant(grant).is_ok())
    }

    fn proxy(&self) -> Result<&Arc<EgressProxyHandle>, CommandSandboxError> {
        self.proxy
            .get()
            .filter(|proxy| proxy.is_running())
            .ok_or_else(|| {
                CommandSandboxError::Refused("authenticated egress proxy is unavailable".into())
            })
    }

    fn release(&self, id: &CallId) {
        if let Some(call) = self.calls.lock().remove(id) {
            call.cancel.cancel();
        }
        if let Some(proxy) = self.proxy.get() {
            proxy.revoke_call_credential(&CommandTag::for_call(id));
        }
    }

    fn same_attempt(&self, id: &CallId, epoch: u64, owner: &str, must_run: bool) -> bool {
        let same = self.calls.lock().get(id).is_some_and(|call| {
            call.epoch == epoch
                && call.owner.as_deref() == Some(owner)
                && (!must_run || call.running)
        });
        same && self.owners.read().contains_key(owner)
    }

    async fn network_permitted(&self, id: &CallId, origin: &WebsiteOrigin) -> bool {
        let Some(owner) = self
            .calls
            .lock()
            .get(id)
            .filter(|call| call.running)
            .and_then(|call| call.owner.clone())
        else {
            return false;
        };
        let Some(prompter) = self.owners.read().get(&owner).cloned() else {
            return false;
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            prompter.permits_network(SandboxNetworkPreflight {
                call_id: id.clone(),
                owner_session_id: owner,
                origin: origin.clone(),
            }),
        )
        .await
        .unwrap_or(false)
    }

    /// Purpose: Apply an explicit answer only to the call and policy that raised it.
    /// Input: A bounded violation, owner, and attempt epoch.
    /// Output: True only after a valid grant exists and all current deny rows permit it.
    async fn ask(
        &self,
        id: &CallId,
        epoch: u64,
        violation: xai_grok_sandbox::command::Violation,
        must_run: bool,
        origin: Option<&WebsiteOrigin>,
    ) -> bool {
        let Some((owner, command)) = self.calls.lock().get(id).and_then(|call| {
            call.owner
                .clone()
                .map(|owner| (owner, call.command.clone()))
        }) else {
            return false;
        };
        let Some(prompter) = self.owners.read().get(&owner).cloned() else {
            return false;
        };
        if let Some(origin) = origin
            && !self.network_permitted(id, origin).await
        {
            return false;
        }
        let Some(subject) = violation
            .proposed
            .clone()
            .filter(|_| violation.is_grantable())
        else {
            return false;
        };
        if !self.same_attempt(id, epoch, &owner, must_run) {
            return false;
        }
        self.refresh_rows().await;
        if !self.rows.read().persisted_denies_known {
            return false;
        }
        let once = self
            .calls
            .lock()
            .get(id)
            .map(|call| call.once.clone())
            .unwrap_or_default();
        let candidate = Grant {
            id: GrantId::new(uuid::Uuid::now_v7().to_string()),
            subject: subject.clone(),
            scope: GrantScope::Call,
            expires: Expiry::Never,
            decision: GrantDecision::Allow,
            granted_at: self.clock.now_unix(),
            granted_by: String::new(),
            via: None,
        };
        if !self.subject_permitted(&owner, &candidate) {
            return false;
        }
        let mut proposed = self.live_rows(Some(&owner), &once);
        proposed.push(candidate.clone());
        if !allows_not_denied(&proposed)
            .iter()
            .any(|row| row.id == candidate.id)
        {
            return false;
        }
        let decision = tokio::time::timeout(
            PERMISSION_TIMEOUT,
            prompter.request(SandboxPermissionRequest {
                call_id: id.clone(),
                owner_session_id: owner.clone(),
                command: command.clone(),
                violation,
            }),
        )
        .await
        .unwrap_or(SandboxPermissionDecision::Reject);
        if !self.same_attempt(id, epoch, &owner, must_run) {
            return false;
        }
        let (scope, expires, decision) = match decision {
            SandboxPermissionDecision::Reject => return false,
            SandboxPermissionDecision::Allow { scope, expires } => {
                (scope, expires, GrantDecision::Allow)
            }
            SandboxPermissionDecision::AlwaysReject { scope } => {
                (scope, Expiry::Never, GrantDecision::Deny)
            }
        };
        // Workspace identity is fixed here, never accepted from a remote card.
        let scope = match scope {
            GrantScope::Workspace { .. } => GrantScope::Workspace {
                root: self.root.real().to_owned(),
            },
            other => other,
        };
        let grant = Grant {
            id: GrantId::new(uuid::Uuid::now_v7().to_string()),
            subject: subject.clone(),
            scope: scope.clone(),
            expires,
            decision,
            granted_at: self.clock.now_unix(),
            granted_by: format!("session:{owner}"),
            via: Some(Provenance {
                command: command.chars().take(200).collect(),
                tool_call_id: id.as_str().to_owned(),
            }),
        };
        let mut store = self.store.lock().await;
        store.reload_if_changed().await;
        if decision == GrantDecision::Allow && !store.persisted_denies_known() {
            return false;
        }
        if store.check_subject(&subject).is_err() {
            return false;
        }
        let persisted = match scope {
            GrantScope::Call => {
                let mut calls = self.calls.lock();
                let Some(call) = calls.get_mut(id).filter(|call| {
                    call.epoch == epoch
                        && call.owner.as_deref() == Some(&owner)
                        && (!must_run || call.running)
                }) else {
                    return false;
                };
                call.once.push(grant.clone());
                Ok(grant.id.clone())
            }
            GrantScope::Session => store.add_session(&owner, grant.clone()),
            GrantScope::Workspace { .. } | GrantScope::Global => store.add(grant.clone()).await,
        };
        drop(store);
        if let Err(error) = persisted {
            tracing::warn!(%error, %id, "sandbox grant did not commit");
            return false;
        }
        self.refresh_rows().await;
        if decision == GrantDecision::Deny || !self.same_attempt(id, epoch, &owner, must_run) {
            return false;
        }
        if !self.subject_permitted(&owner, &grant) {
            return false;
        }
        if let Some(origin) = origin
            && !self.network_permitted(id, origin).await
        {
            return false;
        }
        let once = self
            .calls
            .lock()
            .get(id)
            .map(|call| call.once.clone())
            .unwrap_or_default();
        allows_not_denied(&self.live_rows(Some(&owner), &once))
            .iter()
            .any(|row| row.decision == GrantDecision::Allow && row.id == grant.id)
    }

    /// Purpose: Wrap one fully prepared argv and record its exact policy before spawn.
    /// Input: The command environment, restored snapshot exports, and typed call identity.
    /// Output: A Seatbelt launch receipt, or a refusal that leaves no child process.
    fn prepare_inner(
        &self,
        cmd: &mut tokio::process::Command,
        original: &OriginalArgv,
        restored: &[(OsString, OsString)],
        id: &CallId,
    ) -> Result<Option<LaunchReceipt>, CommandSandboxError> {
        if !self.session_dir.is(&self.command_dir)? {
            return Err(CommandSandboxError::Refused(
                "private command directory changed".into(),
            ));
        }
        let (owner, once, prior_epoch) = match id.kind() {
            CallKind::ShellInit => (None, Vec::new(), 0),
            CallKind::Tool => {
                let calls = self.calls.lock();
                let call = calls
                    .get(id)
                    .filter(|call| call.owner.is_some())
                    .ok_or_else(|| {
                        CommandSandboxError::Refused("no actual owner for this sandbox call".into())
                    })?;
                if call.running {
                    return Err(CommandSandboxError::Refused(
                        "the sandbox call already has a live command".into(),
                    ));
                }
                (call.owner.clone(), call.once.clone(), call.epoch)
            }
        };
        let proxy = self.proxy()?;
        let profile = self.profile_for_owner(owner.as_deref())?;
        let grants = allows_not_denied(&self.live_rows(owner.as_deref(), &once));
        let mut policy = SandboxPolicy::build(PolicyInputs {
            workspace_root: &self.root,
            profile: &profile,
            grants: &grants,
            proxy: (id.kind() == CallKind::Tool).then_some(ProxyEndpoint {
                port: proxy.address().port(),
            }),
            tmp_dirs: self.tmp_dirs,
            control_socket_dir: &self.control_socket_dir,
            grok_home: &self.grok_home,
            user_home: self.user_home.as_deref(),
            git_env: &self.git_env,
        })?;
        policy.env.set.clear();
        let mut credential = if id.kind() == CallKind::Tool {
            let credential = proxy.mint_call_credential(&CommandTag::for_call(id))?;
            policy.env.set = EnvPolicy::proxy_vars_at(&credential.proxy_url(proxy.address()));
            Some(MintedCredential {
                proxy: proxy.clone(),
                credential,
                kept: false,
            })
        } else {
            None
        };
        let mut guarded = original.clone();
        for arg in &mut guarded.args {
            let Some(script) = arg.to_str() else {
                continue;
            };
            if script.contains(RESTORE_GUARD) {
                *arg = OsString::from(script.replacen(
                    RESTORE_GUARD,
                    &restore_guard(&policy.env, restored)?,
                    1,
                ));
                break;
            }
        }
        let prepared = wrap_for_mode(
            SandboxMode::Enforce,
            Some(self.backend.as_ref()),
            cmd,
            &guarded,
            &policy,
            &CommandTag::for_call(id),
        );
        if let Err(error) = prepared {
            return Err(error.into());
        }
        if id.kind() == CallKind::Tool {
            let mut calls = self.calls.lock();
            let owners = self.owners.read();
            let call = calls
                .get_mut(id)
                .filter(|call| {
                    !call.running
                        && call.epoch == prior_epoch
                        && call.owner == owner
                        && call
                            .owner
                            .as_ref()
                            .is_some_and(|owner| owners.contains_key(owner))
                })
                .ok_or_else(|| {
                    CommandSandboxError::Refused(
                        "the sandbox owner or command attempt ended before launch".into(),
                    )
                })?;
            call.epoch = call
                .epoch
                .checked_add(1)
                .ok_or_else(|| CommandSandboxError::Refused("attempt identity exhausted".into()))?;
            call.running = true;
            call.cancel = CancellationToken::new();
            call.policy = Some(policy);
            call.original = Some(original.clone());
            call.bases = bases_from_env(child_env(cmd, restored.iter().cloned()));
        }
        if let Some(credential) = &mut credential {
            credential.kept = true;
        }
        Ok(Some(LaunchReceipt {
            sandboxed: true,
            backend: Some(self.backend.name()),
        }))
    }
}

#[async_trait]
impl SandboxLaunch for CommandSandbox {
    async fn refresh(&self) {
        self.refresh_rows().await;
    }
    fn started(&self, id: &CallId, owner_session_id: Option<&str>, command: &str) {
        let mut calls = self.calls.lock();
        if calls.contains_key(id) {
            return;
        }
        if calls.len() >= MAX_CALLS {
            let ended = calls
                .iter()
                .find(|(_, call)| !call.running)
                .map(|(id, _)| id.clone());
            if let Some(ended) = ended {
                if let Some(call) = calls.remove(&ended) {
                    call.cancel.cancel();
                }
                if let Some(proxy) = self.proxy.get() {
                    proxy.revoke_call_credential(&CommandTag::for_call(&ended));
                }
            }
        }
        if calls.len() >= MAX_CALLS {
            return;
        }
        calls.insert(
            id.clone(),
            Call {
                owner: owner_session_id.map(str::to_owned),
                command: command.to_owned(),
                epoch: 0,
                running: false,
                replayed: false,
                once: Vec::new(),
                policy: None,
                original: None,
                bases: Vec::new(),
                cancel: CancellationToken::new(),
            },
        );
    }

    fn prepare(
        &self,
        cmd: &mut tokio::process::Command,
        original: &OriginalArgv,
        call: &CallId,
    ) -> Result<Option<LaunchReceipt>, SandboxLaunchError> {
        self.prepare_inner(cmd, original, &[], call)
            .map_err(SandboxLaunchError::new)
    }

    fn prepare_restoring(
        &self,
        cmd: &mut tokio::process::Command,
        original: &OriginalArgv,
        restored: &[(OsString, OsString)],
        call: &CallId,
    ) -> Result<Option<LaunchReceipt>, SandboxLaunchError> {
        self.prepare_inner(cmd, original, restored, call)
            .map_err(SandboxLaunchError::new)
    }

    fn exited(&self, id: &CallId) {
        if let Some(call) = self.calls.lock().get_mut(id) {
            call.running = false;
            call.cancel.cancel();
        }
        if let Some(proxy) = self.proxy.get() {
            proxy.revoke_call_credential(&CommandTag::for_call(id));
        }
    }

    async fn completed(&self, id: &CallId, outcome: CommandOutcome<'_>) -> Completion {
        if outcome.backgrounded {
            return Completion::default();
        }
        self.exited(id);
        let receipt = self.calls.lock().get(id).and_then(|call| {
            Some((
                call.epoch,
                call.replayed,
                call.policy.clone()?,
                call.original.clone()?,
                call.bases.clone(),
            ))
        });
        let Some((epoch, replayed, policy, original, bases)) = receipt else {
            return Completion::default();
        };
        let violation = decode(DecodeInput {
            exit: CommandExit {
                code: outcome.exit_code,
                signal: None,
            },
            output: outcome.output.as_bytes(),
            partial_output: Some(!outcome.output.is_empty()),
            cwd: &original.cwd,
            argv: &original.args,
            policy: &policy,
            ran_sandboxed: true,
            bounds: ProposalBounds {
                workspace_root: self.root.real(),
                user_home: self.user_home.as_deref(),
                extra_bases: &bases,
            },
        });
        let Some(violation) = violation.filter(|violation| violation.produces_card()) else {
            self.release(id);
            return Completion::default();
        };
        if !replayed
            && violation.is_grantable()
            && self.ask(id, epoch, violation.clone(), false, None).await
        {
            if let Some(call) = self.calls.lock().get_mut(id) {
                call.replayed = true;
            }
            return Completion {
                retry: true,
                note: None,
            };
        }
        self.release(id);
        Completion {
            retry: false,
            note: Some(violation.kept_blocked_text()),
        }
    }
}

/// Purpose: Preserve parent read denies at both registered workspace roots.
/// Input: The child deny list, parent deny list, and the two canonical roots.
/// Output: Absolute parent and child paths. Home-relative and external paths retain their scope.
fn inherit_paths(
    child: &mut Vec<PathBuf>,
    parent: &[PathBuf],
    parent_root: &Path,
    child_root: &Path,
) {
    for path in parent {
        let anchored = if path.is_absolute() || path.starts_with("~") {
            path.clone()
        } else {
            parent_root.join(path)
        };
        child.push(anchored.clone());
        if let Ok(relative) = anchored.strip_prefix(parent_root) {
            child.push(child_root.join(relative));
        }
    }
    child.sort();
    child.dedup();
}

const RESTORE_GUARD: &str = ": __BLADERUNNER_SANDBOX_RESTORE_GUARD__;";

/// Purpose: Reapply sandbox environment controls after a persistent snapshot restores old exports.
/// Input: The current environment policy and the snapshot's exported names.
/// Output: Literal shell statements. A read-only conflicting variable refuses the command.
fn restore_guard(
    policy: &EnvPolicy,
    restored: &[(OsString, OsString)],
) -> Result<String, CommandSandboxError> {
    let mut script = String::new();
    for (name, _) in restored {
        let Some(name) = name.to_str() else {
            continue;
        };
        if policy.excludes(name) {
            if !shell_name(name) {
                return Err(CommandSandboxError::Refused(
                    "invalid snapshot environment name".into(),
                ));
            }
            script.push_str(&format!(
                "builtin unset -v {name} 2>/dev/null || builtin exit 125; "
            ));
        }
    }
    for (name, value) in &policy.set {
        if !shell_name(name) {
            return Err(CommandSandboxError::Refused(
                "invalid proxy environment name".into(),
            ));
        }
        let assignment = format!("{name}={value}").replace('\'', "'\"'\"'");
        script.push_str(&format!(
            "builtin export '{assignment}' || builtin exit 125; "
        ));
    }
    Ok(script)
}

fn shell_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

struct NetworkDecider(Weak<CommandSandbox>);

#[async_trait]
impl Decider for NetworkDecider {
    /// Purpose: Authorize a proxy request with current grants and its owner's policy.
    /// Input: The requested origin and authenticated call tag.
    /// Output: Allow, deny, or a request for an explicit decision.
    async fn decide(&self, origin: &WebsiteOrigin, tag: Option<&CommandTag>) -> Decision {
        let Some(runtime) = self.0.upgrade() else {
            return Decision::Deny;
        };
        let Some(id) = tag.and_then(CommandTag::call_id) else {
            return Decision::Deny;
        };
        runtime.refresh_grant_rows().await;
        let Some((owner, once)) = runtime
            .calls
            .lock()
            .get(&id)
            .filter(|call| call.running)
            .map(|call| (call.owner.clone(), call.once.clone()))
        else {
            return Decision::Deny;
        };
        if !runtime.rows.read().persisted_denies_known {
            return Decision::Deny;
        }
        if !runtime.network_permitted(&id, origin).await {
            return Decision::Deny;
        }
        let rows = runtime.live_rows(owner.as_deref(), &once);
        let matches = |row: &&Grant| match &row.subject {
            GrantSubject::NetHost { host, port } => {
                host.matches(origin.hostname()) && port.is_none_or(|port| port == origin.port())
            }
            _ => false,
        };
        if rows
            .iter()
            .filter(|row| row.decision == GrantDecision::Deny)
            .any(|row| matches(&row))
        {
            return Decision::Deny;
        }
        if rows
            .iter()
            .filter(|row| row.decision == GrantDecision::Allow)
            .any(|row| matches(&row))
        {
            return Decision::Allow;
        }
        if owner
            .as_ref()
            .is_some_and(|owner| runtime.owners.read().contains_key(owner))
        {
            Decision::Ask
        } else {
            Decision::Deny
        }
    }

    async fn hold(
        &self,
        origin: &WebsiteOrigin,
        tag: Option<&CommandTag>,
    ) -> oneshot::Receiver<bool> {
        let (mut answer, receiver) = oneshot::channel();
        let Some(runtime) = self.0.upgrade() else {
            return receiver;
        };
        let Some(id) = tag.and_then(CommandTag::call_id) else {
            return receiver;
        };
        let Some((epoch, cancel)) = runtime
            .calls
            .lock()
            .get(&id)
            .filter(|call| call.running)
            .map(|call| (call.epoch, call.cancel.clone()))
        else {
            return receiver;
        };
        let violation = xai_grok_sandbox::command::Violation {
            blocked: xai_grok_sandbox::command::Blocked::Net {
                host: Some(origin.hostname().to_owned()),
                port: Some(origin.port()),
            },
            proposed: Some(GrantSubject::NetHost {
                host: HostPattern::new(origin.hostname()),
                port: Some(origin.port()),
            }),
            disposition: xai_grok_sandbox::command::Disposition::Grantable,
            partial_output: None,
            replay: xai_grok_sandbox::command::Replay::Resume {
                hold_id: uuid::Uuid::now_v7().to_string(),
            },
            exit_code: None,
            stderr_snippet: String::new(),
        };
        let origin = origin.clone();
        let weak = Arc::downgrade(&runtime);
        let mut tasks = runtime.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            let allowed = tokio::select! {
                biased;
                () = cancel.cancelled() => false,
                () = answer.closed() => false,
                allowed = runtime.ask(&id, epoch, violation, true, Some(&origin)) => allowed,
            };
            let _ = answer.send(allowed);
        });
        receiver
    }

    fn stopping(&self) {
        if let Some(runtime) = self.0.upgrade() {
            for call in runtime.calls.lock().values() {
                call.cancel.cancel();
            }
            runtime.tasks.lock().abort_all();
        }
    }
}

impl Drop for CommandSandbox {
    fn drop(&mut self) {
        for call in self.calls.get_mut().values() {
            call.cancel.cancel();
        }
        self.tasks.get_mut().abort_all();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(all(test, not(target_os = "macos")))]
mod unsupported_host_tests {
    use super::*;
    #[tokio::test]
    async fn explicit_enforcement_refuses_a_host_without_a_command_backend() {
        let directory = tempfile::tempdir().unwrap();
        let result = CommandSandbox::open_with_permissions(
            directory.path().to_owned(),
            directory.path().join("control"),
            None,
        )
        .await;
        assert!(matches!(result, Err(CommandSandboxError::Unavailable(_))));
    }
}
