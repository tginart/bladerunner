//! Purpose: Route a shared terminal backend to each actual owner's pinned workspace boundary.
//! Input: Host-registered owner runtimes and backend request identities.
//! Output: Immutable per-call routes that survive background transfer and reject unknown owners.

use super::*;

/// Purpose: Identify one registration and serialize its final grant cleanup.
/// Input: A fresh host registration. Clones retain the same registration identity.
/// Output: A token that cannot withdraw or clear a later registration.
#[derive(Clone)]
pub struct OwnerRegistration(Arc<tokio::sync::OnceCell<()>>);

impl OwnerRegistration {
    fn new() -> Self {
        Self(Arc::new(tokio::sync::OnceCell::new()))
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

enum Owner {
    Ready(Arc<CommandSandbox>, OwnerRegistration),
    Pending(Arc<PendingOwner>),
    Withdrawn(Option<Arc<CommandSandbox>>, OwnerRegistration),
}

impl Owner {
    fn registration(&self) -> &OwnerRegistration {
        match self {
            Self::Ready(_, registration) | Self::Withdrawn(_, registration) => registration,
            Self::Pending(pending) => &pending.registration,
        }
    }
}

struct PendingOwner {
    cwd: PathBuf,
    prompter: Arc<dyn SandboxPermissionPrompter>,
    registration: OwnerRegistration,
}

struct Route {
    owner: String,
    runtime: Arc<CommandSandbox>,
    running: bool,
}

/// Purpose: Preserve a shared terminal actor while each owner retains its own served root.
/// Input: A fallback boundary for shell setup and explicitly registered owner runtimes.
/// Output: One launch hook. No tool call inherits the fallback owner's permission authority.
pub struct CommandSandboxRouter {
    setup: Arc<CommandSandbox>,
    owners: RwLock<HashMap<String, Owner>>,
    initialization: tokio::sync::Mutex<()>,
    calls: Mutex<HashMap<CallId, Route>>,
}

impl CommandSandboxRouter {
    pub fn new(setup: Arc<CommandSandbox>) -> Arc<Self> {
        Arc::new(Self {
            setup,
            owners: RwLock::new(HashMap::new()),
            initialization: tokio::sync::Mutex::new(()),
            calls: Mutex::new(HashMap::new()),
        })
    }

    /// Purpose: Register one actor without replacing another actor's authority.
    /// Input: The actual owner and its immutable workspace boundary.
    /// Output: A fresh rollback token, or a refusal until the prior actor completes teardown.
    pub fn register_owner(
        &self,
        owner: String,
        runtime: Arc<CommandSandbox>,
    ) -> Result<OwnerRegistration, CommandSandboxError> {
        let mut owners = self.owners.write();
        if owners.contains_key(&owner) {
            return Err(CommandSandboxError::Refused(
                "a registered sandbox owner must finish teardown before registration".into(),
            ));
        }
        let registration = OwnerRegistration::new();
        owners.insert(owner, Owner::Ready(runtime, registration.clone()));
        Ok(registration)
    }

    /// Purpose: Record a host-authorized workspace before an asynchronous boundary can open.
    /// Input: The actual owner, its registered cwd, and its owner-bound permission adapter.
    /// Output: A pending registration. No command can use it until refresh succeeds.
    pub fn register_pending_owner(
        &self,
        owner: String,
        cwd: PathBuf,
        prompter: Arc<dyn SandboxPermissionPrompter>,
    ) -> Result<(), CommandSandboxError> {
        let mut owners = self.owners.write();
        if owners.contains_key(&owner) {
            return Err(CommandSandboxError::Refused(
                "a registered sandbox owner cannot be registered again".into(),
            ));
        }
        owners.insert(
            owner,
            Owner::Pending(Arc::new(PendingOwner {
                cwd,
                prompter,
                registration: OwnerRegistration::new(),
            })),
        );
        Ok(())
    }

    /// Purpose: Revoke authority synchronously and prevent reuse until final cleanup completes.
    /// Input: The actual owner. Pending owners also retain a teardown tombstone.
    /// Output: The exact registration to use for asynchronous cleanup.
    pub fn withdraw_owner(&self, owner: &str) -> Option<OwnerRegistration> {
        let mut owners = self.owners.write();
        self.withdraw_locked(owner, &mut owners)
    }

    /// Withdraw only the actor that owns the expected runtime.
    pub fn withdraw_owner_for(
        &self,
        owner: &str,
        expected: &Arc<CommandSandbox>,
    ) -> Option<OwnerRegistration> {
        let mut owners = self.owners.write();
        if !matches!(owners.get(owner), Some(Owner::Ready(runtime, _) | Owner::Withdrawn(Some(runtime), _)) if Arc::ptr_eq(runtime, expected))
        {
            return None;
        }
        self.withdraw_locked(owner, &mut owners)
    }

    /// Withdraw only the exact actor registration, including when a runtime Arc is reused later.
    pub fn withdraw_registration(&self, owner: &str, registration: &OwnerRegistration) -> bool {
        let mut owners = self.owners.write();
        if !owners
            .get(owner)
            .is_some_and(|state| state.registration().matches(registration))
        {
            return false;
        }
        self.withdraw_locked(owner, &mut owners);
        true
    }

    fn withdraw_locked(
        &self,
        owner: &str,
        owners: &mut HashMap<String, Owner>,
    ) -> Option<OwnerRegistration> {
        let state = owners.remove(owner)?;
        let registration = state.registration().clone();
        let runtime = match state {
            Owner::Ready(runtime, _) | Owner::Withdrawn(Some(runtime), _) => Some(runtime),
            Owner::Pending(_) | Owner::Withdrawn(None, _) => None,
        };
        self.calls.lock().retain(|_, route| route.owner != owner);
        if let Some(runtime) = &runtime {
            runtime.withdraw_owner(owner);
        }
        owners.insert(
            owner.to_owned(),
            Owner::Withdrawn(runtime, registration.clone()),
        );
        Some(registration)
    }

    /// Purpose: Roll back startup without a task that can disappear with a failed actor runtime.
    /// Input: The fresh registration token. The actor has not accepted commands or grants.
    /// Output: Only that registration loses its authority and retained runtime.
    pub fn rollback_owner(&self, owner: &str, registration: &OwnerRegistration) {
        let mut owners = self.owners.write();
        if !matches!(owners.get(owner), Some(Owner::Ready(_, current)) if current.matches(registration))
        {
            return;
        }
        if let Some(Owner::Ready(runtime, _)) = owners.remove(owner) {
            self.calls.lock().retain(|_, route| route.owner != owner);
            runtime.withdraw_owner(owner);
        }
    }

    pub async fn unbind_owner(&self, owner: &str) {
        if let Some(registration) = self.withdraw_owner(owner) {
            self.unbind_registration(owner, &registration).await;
        }
    }

    /// Purpose: Clear grants once and keep the owner unavailable until cleanup completes.
    /// Input: The withdrawn registration from this actor's teardown.
    /// Output: Old cleanup cannot clear a replacement actor's grants or routes.
    pub async fn unbind_registration(&self, owner: &str, registration: &OwnerRegistration) {
        let runtime = match self.owners.read().get(owner) {
            Some(Owner::Withdrawn(runtime, current)) if current.matches(registration) => {
                runtime.clone()
            }
            _ => return,
        };
        registration
            .0
            .get_or_init(|| async {
                if let Some(runtime) = runtime {
                    runtime.unbind_owner(owner).await;
                }
            })
            .await;
        let mut owners = self.owners.write();
        if owners
            .get(owner)
            .is_some_and(|state| state.registration().matches(registration))
        {
            owners.remove(owner);
        }
    }

    /// Purpose: Open pending boundaries without a synchronous factory or permission wait.
    /// Input: The pending host registrations present when refresh begins.
    /// Output: Ready routes. Removal or replacement during an await prevents publication.
    async fn initialize_pending(&self) {
        let _initialization = self.initialization.lock().await;
        let pending: Vec<_> = self
            .owners
            .read()
            .iter()
            .filter_map(|(owner, state)| match state {
                Owner::Pending(pending) => Some((owner.clone(), pending.clone())),
                Owner::Ready(_, _) | Owner::Withdrawn(_, _) => None,
            })
            .collect();
        for (owner, pending) in pending {
            let runtime = match self.setup.open_child(pending.cwd.clone()).await {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::warn!(%owner, %error, "sandbox owner initialization refused");
                    continue;
                }
            };
            let mut owners = self.owners.write();
            if matches!(owners.get(&owner), Some(Owner::Pending(current)) if Arc::ptr_eq(current, &pending))
            {
                runtime.bind_owner(owner.clone(), pending.prompter.clone());
                owners.insert(owner, Owner::Ready(runtime, pending.registration.clone()));
            }
        }
    }

    pub(super) fn route(&self, id: &CallId) -> Result<Arc<CommandSandbox>, SandboxLaunchError> {
        if id.kind() == CallKind::ShellInit {
            return Ok(self.setup.clone());
        }
        self.calls
            .lock()
            .get(id)
            .map(|route| route.runtime.clone())
            .ok_or_else(|| {
                SandboxLaunchError::new(CommandSandboxError::Refused(
                    "no registered owner for this sandbox call".into(),
                ))
            })
    }
}

#[async_trait]
impl SandboxLaunch for CommandSandboxRouter {
    async fn refresh(&self) {
        self.initialize_pending().await;
        let mut runtimes: Vec<_> = self
            .owners
            .read()
            .values()
            .filter_map(|owner| match owner {
                Owner::Ready(runtime, _) => Some(runtime.clone()),
                Owner::Pending(_) | Owner::Withdrawn(_, _) => None,
            })
            .collect();
        runtimes.push(self.setup.clone());
        runtimes.sort_by_key(Arc::as_ptr);
        runtimes.dedup_by(|left, right| Arc::ptr_eq(left, right));
        for runtime in runtimes {
            runtime.refresh().await;
        }
    }

    fn started(&self, id: &CallId, owner: Option<&str>, command: &str) {
        let Some(owner) = owner else {
            return;
        };
        let owners = self.owners.read();
        let runtime = match owners.get(owner) {
            Some(Owner::Ready(runtime, _)) => runtime.clone(),
            _ => return,
        };
        let mut calls = self.calls.lock();
        if let Some(route) = calls.get(id) {
            // Internal identities include this owner; an unexpected collision never changes its authority.
            if route.owner != owner {
                return;
            }
            route.runtime.started(id, Some(owner), command);
            return;
        }
        if calls.len() >= MAX_CALLS {
            let ended = calls
                .iter()
                .find(|(_, route)| !route.running)
                .map(|(id, _)| id.clone());
            if let Some(ended) = ended {
                calls.remove(&ended);
            }
        }
        if calls.len() >= MAX_CALLS {
            return;
        }
        runtime.started(id, Some(owner), command);
        calls.insert(
            id.clone(),
            Route {
                owner: owner.to_owned(),
                runtime,
                running: false,
            },
        );
    }

    fn prepare(
        &self,
        cmd: &mut tokio::process::Command,
        original: &OriginalArgv,
        id: &CallId,
    ) -> Result<Option<LaunchReceipt>, SandboxLaunchError> {
        self.prepare_restoring(cmd, original, &[], id)
    }

    fn prepare_restoring(
        &self,
        cmd: &mut tokio::process::Command,
        original: &OriginalArgv,
        restored: &[(OsString, OsString)],
        id: &CallId,
    ) -> Result<Option<LaunchReceipt>, SandboxLaunchError> {
        let runtime = self.route(id)?;
        let result = runtime.prepare_restoring(cmd, original, restored, id)?;
        if let Some(route) = self.calls.lock().get_mut(id) {
            route.running = true;
        }
        Ok(result)
    }

    fn exited(&self, id: &CallId) {
        let runtime = {
            let mut calls = self.calls.lock();
            calls.get_mut(id).map(|route| {
                route.running = false;
                route.runtime.clone()
            })
        };
        if let Some(runtime) = runtime {
            runtime.exited(id);
        }
    }

    async fn completed(&self, id: &CallId, outcome: CommandOutcome<'_>) -> Completion {
        let Ok(runtime) = self.route(id) else {
            return Completion::default();
        };
        let backgrounded = outcome.backgrounded;
        let result = runtime.completed(id, outcome).await;
        if !backgrounded && !result.retry {
            self.calls.lock().remove(id);
        }
        result
    }
}
