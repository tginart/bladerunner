//! Purpose: Route a shared terminal backend to each actual owner's pinned workspace boundary.
//! Input: Host-registered owner runtimes and backend request identities.
//! Output: Immutable per-call routes that survive background transfer and reject unknown owners.

use super::*;

enum Owner {
    Ready(Arc<CommandSandbox>),
    Pending(Arc<PendingOwner>),
    Withdrawn(Arc<CommandSandbox>),
}

struct PendingOwner {
    cwd: PathBuf,
    prompter: Arc<dyn SandboxPermissionPrompter>,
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

    /// A registered session's cwd, never a path from tool arguments, selects its runtime.
    pub fn register_owner(
        &self,
        owner: String,
        runtime: Arc<CommandSandbox>,
    ) -> Result<(), CommandSandboxError> {
        let calls = self.calls.lock();
        if calls.values().any(|route| {
            route.owner == owner && route.running && !Arc::ptr_eq(&route.runtime, &runtime)
        }) {
            return Err(CommandSandboxError::Refused(
                "an owner's live sandbox route cannot be replaced".into(),
            ));
        }
        let mut owners = self.owners.write();
        if matches!(owners.get(&owner), Some(Owner::Withdrawn(_))) {
            return Err(CommandSandboxError::Refused(
                "a withdrawn sandbox owner must finish teardown before registration".into(),
            ));
        }
        owners.insert(owner, Owner::Ready(runtime));
        Ok(())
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
            Owner::Pending(Arc::new(PendingOwner { cwd, prompter })),
        );
        Ok(())
    }

    /// Purpose: Remove command authority synchronously when an owner begins to close.
    /// Input: The actual owner. Async unbind later clears only that owner's session grants.
    /// Output: No pending initialization, permission request, or credential can survive this removal.
    pub fn withdraw_owner(&self, owner: &str) {
        let runtime = {
            let mut owners = self.owners.write();
            match owners.remove(owner) {
                Some(Owner::Ready(runtime) | Owner::Withdrawn(runtime)) => {
                    owners.insert(owner.to_owned(), Owner::Withdrawn(runtime.clone()));
                    Some(runtime)
                }
                _ => None,
            }
        };
        self.calls.lock().retain(|_, route| route.owner != owner);
        if let Some(runtime) = runtime {
            runtime.withdraw_owner(owner);
        }
    }

    pub async fn unbind_owner(&self, owner: &str) {
        let runtime = self.owners.write().remove(owner);
        self.calls.lock().retain(|_, route| route.owner != owner);
        if let Some(Owner::Ready(runtime) | Owner::Withdrawn(runtime)) = runtime {
            runtime.unbind_owner(owner).await;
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
                Owner::Ready(_) | Owner::Withdrawn(_) => None,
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
                owners.insert(owner, Owner::Ready(runtime));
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
                Owner::Ready(runtime) => Some(runtime.clone()),
                Owner::Pending(_) | Owner::Withdrawn(_) => None,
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
        let runtime = match self.owners.read().get(owner) {
            Some(Owner::Ready(runtime)) => runtime.clone(),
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
