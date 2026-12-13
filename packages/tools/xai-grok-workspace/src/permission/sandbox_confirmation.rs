//! Purpose: Keep sandbox confirmations inside the permission manager and preserve deny precedence.
//! Input: Runtime-derived proposals, the effective policy, and saved project decisions.
//! Output: Explicit scoped decisions and a nonblocking deny-only network check.

use super::persistent_denies::persistent_deny_pre_decision;
use super::policy::CompiledPolicy;
use super::state::{PermissionState, load_state_strict};
use super::types::{AccessKind, Decision, PatternMode, PermissionConfig, RuleAction, ToolFilter};
use crate::command_sandbox::permission::SandboxPermissionRequest;
use parking_lot::RwLock;
use std::collections::HashSet;
use std::sync::Arc;
use xai_grok_paths::AbsPathBuf;
use xai_grok_sandbox::WebsiteOrigin;
use xai_grok_sandbox::command::grants::GrantSubject;

/// Purpose: Check network denies without a queue behind an unrelated human prompt.
/// Input: Immutable effective policy and the manager's current deny snapshot.
/// Output: Deny-only checks. The default value refuses all requests.
#[derive(Default)]
pub struct SandboxPermissionGuard {
    context: Option<(AbsPathBuf, Option<String>, PermissionConfig)>,
    domains: RwLock<Option<HashSet<String>>>,
    ready: tokio::sync::Notify,
}

impl SandboxPermissionGuard {
    pub(super) fn new(
        cwd: AbsPathBuf,
        client: Option<String>,
        config: PermissionConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            context: Some((cwd, client, config)),
            domains: RwLock::new(None),
            ready: tokio::sync::Notify::new(),
        })
    }

    /// Purpose: Wait only for initial state publication, without joining the prompt queue.
    /// Input: The effective immutable policy and its readiness signal.
    /// Output: The policy, or a bounded refusal when the manager cannot initialize.
    pub(super) async fn filesystem_permissions(&self) -> Result<Option<PermissionConfig>, String> {
        let Some((_, _, config)) = &self.context else {
            return Err("permission policy is unavailable".into());
        };
        let wait = async {
            loop {
                let notified = self.ready.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.domains.read().is_some() {
                    return;
                }
                notified.await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), wait)
            .await
            .map_err(|_| "permission manager did not initialize".to_owned())?;
        Ok((!config.rules.is_empty()).then(|| config.clone()))
    }

    pub(super) fn publish(&self, state: &PermissionState) {
        *self.domains.write() = Some(state.disallowed_web_fetch_domains.clone());
        self.ready.notify_waiters();
    }

    /// Purpose: Recheck live and atomic saved denies before a proxy request resumes.
    /// Input: The exact origin and the actual owner's workspace.
    /// Output: True only when both project snapshots are readable and no deny matches.
    pub(super) async fn permits(&self, origin: &WebsiteOrigin, owner_cwd: &AbsPathBuf) -> bool {
        let Some((cwd, client, config)) = &self.context else {
            return false;
        };
        if network_policy_denies(config, origin) {
            return false;
        }
        let access = AccessKind::WebFetch(origin.to_string());
        for dir in [cwd, owner_cwd] {
            let Ok(state) = load_state_strict(dir, client.as_deref()).await else {
                return false;
            };
            if persistent_deny_pre_decision(&access, &state).is_some() {
                return false;
            }
        }
        let domains = self.domains.read();
        let Some(domains) = domains.as_ref() else {
            return false;
        };
        let state = PermissionState {
            disallowed_web_fetch_domains: domains.clone(),
            ..Default::default()
        };
        persistent_deny_pre_decision(&access, &state).is_none()
    }
}

/// Purpose: Apply URL denies to the complete origin because CONNECT hides the request path.
/// Input: The effective rules and one exact proxy origin.
/// Output: True when a deny can apply. Unscoped or invalid URL globs fail closed.
fn network_policy_denies(config: &PermissionConfig, origin: &WebsiteOrigin) -> bool {
    config.rules.iter().any(|rule| {
        if rule.action != RuleAction::Deny
            || !matches!(rule.tool, ToolFilter::WebFetch | ToolFilter::Any)
        {
            return false;
        }
        let Some(pattern) = rule.pattern.as_deref().filter(|p| *p != "*") else {
            return true;
        };
        if rule.pattern_mode == PatternMode::Domain {
            return matches!(
                CompiledPolicy::new(PermissionConfig::new(vec![rule.clone()]))
                    .evaluate(&AccessKind::WebFetch(origin.to_string())),
                Some(Decision::Reject(_) | Decision::PolicyDeny(_))
            );
        }
        let Some((scheme, rest)) = pattern.split_once("://") else {
            return true;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let Ok(pattern) = glob::Pattern::new(&format!("{scheme}://{authority}")) else {
            return true;
        };
        pattern.matches(&format!("{}://{}", origin.scheme(), origin.hostname()))
            || pattern.matches(&origin.to_string())
            || pattern.matches(&format!(
                "{}://{}:{}",
                origin.scheme(),
                origin.hostname(),
                origin.port()
            ))
    })
}

/// Purpose: Apply managed denies to the command and its exact proposed access.
/// Input: The effective compiled policy, proposal, and actual workspace.
/// Output: True when a policy deny blocks confirmation.
pub(super) fn policy_denies(
    policy: Option<&CompiledPolicy>,
    request: &SandboxPermissionRequest,
    cwd: &AbsPathBuf,
) -> bool {
    let Some(policy) = policy else {
        return false;
    };
    let command = AccessKind::Bash(request.command.clone());
    let mut decisions = vec![
        policy.evaluate_with_cwd(&command, Some(cwd.as_ref())),
        policy.evaluate_bash_command_policy(&request.command),
        policy.evaluate_shell_file_access(&request.command, cwd.as_ref()),
    ];
    // The proposed grant can be a parent directory. Check the denied operation itself too.
    let blocked_access = match &request.violation.blocked {
        xai_grok_sandbox::command::Blocked::FsRead { path } => {
            Some(AccessKind::Read(Some(path.to_string_lossy().into_owned())))
        }
        xai_grok_sandbox::command::Blocked::FsWrite { path } => {
            Some(AccessKind::Edit(path.to_string_lossy().into_owned()))
        }
        _ => None,
    };
    if let Some(access) = blocked_access {
        decisions.push(policy.evaluate_with_cwd(&access, Some(cwd.as_ref())));
    }
    let access = match request.violation.proposed.as_ref() {
        Some(GrantSubject::FsRead { root }) => {
            Some(AccessKind::Read(Some(root.to_string_lossy().into_owned())))
        }
        Some(GrantSubject::FsWriteRoot { root }) => {
            Some(AccessKind::Edit(root.to_string_lossy().into_owned()))
        }
        _ => None,
    };
    if let Some(access) = access {
        decisions.push(policy.evaluate_with_cwd(&access, Some(cwd.as_ref())));
    }
    decisions
        .into_iter()
        .any(|d| matches!(d, Some(Decision::Reject(_) | Decision::PolicyDeny(_))))
}

#[cfg(test)]
mod tests {
    use super::super::types::PermissionRule;
    use super::*;

    #[test]
    fn origin_checks_preserve_domain_and_hidden_path_denies() {
        let rule = |pattern: &str, pattern_mode| {
            PermissionConfig::new(vec![PermissionRule {
                action: RuleAction::Deny,
                tool: ToolFilter::WebFetch,
                pattern: Some(pattern.into()),
                pattern_mode,
            }])
        };
        for (pattern, mode, denied, allowed) in [
            (
                "example.test",
                PatternMode::Domain,
                "https://child.example.test",
                "https://notexample.test",
            ),
            (
                "https://example.test/private/*",
                PatternMode::Glob,
                "https://example.test",
                "https://other.test",
            ),
            (
                "https://*.example.test/private/*",
                PatternMode::Glob,
                "https://api.example.test",
                "http://api.example.test",
            ),
            (
                "https://example.test:8443/private/*",
                PatternMode::Glob,
                "https://example.test:8443",
                "https://example.test:443",
            ),
        ] {
            let config = rule(pattern, mode);
            assert!(
                network_policy_denies(&config, &WebsiteOrigin::parse(denied).unwrap()),
                "{pattern}: {denied}"
            );
            assert!(
                !network_policy_denies(&config, &WebsiteOrigin::parse(allowed).unwrap()),
                "{pattern}: {allowed}"
            );
        }
        assert!(network_policy_denies(
            &rule("*private*", PatternMode::Glob),
            &WebsiteOrigin::parse("https://example.test").unwrap()
        ));
    }

    #[tokio::test]
    async fn live_denies_apply_without_a_permission_actor_queue() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = AbsPathBuf::new(temp.path().to_path_buf()).unwrap();
        let guard = SandboxPermissionGuard::new(cwd.clone(), None, PermissionConfig::default());
        let origin = WebsiteOrigin::parse("https://child.example.test").unwrap();
        assert!(
            !guard.permits(&origin, &cwd).await,
            "uninitialized state must refuse"
        );
        guard.publish(&PermissionState::default());
        assert!(guard.permits(&origin, &cwd).await);
        let state = PermissionState {
            disallowed_web_fetch_domains: HashSet::from(["example.test".into()]),
            ..Default::default()
        };
        guard.publish(&state);
        assert!(
            !guard.permits(&origin, &cwd).await,
            "in-memory Never must hold even before persistence"
        );
    }
    #[test]
    fn hidden_operation_cannot_override_a_narrower_file_deny() {
        use xai_grok_sandbox::command::{Blocked, CallId, Disposition, Replay, Violation};
        let dir = tempfile::tempdir().unwrap();
        let cwd = AbsPathBuf::new(dir.path().to_path_buf()).unwrap();
        for (tool, blocked, proposed) in [
            (
                ToolFilter::Read,
                Blocked::FsRead {
                    path: "/outside/secret.txt".into(),
                },
                GrantSubject::FsRead {
                    root: "/outside".into(),
                },
            ),
            (
                ToolFilter::Edit,
                Blocked::FsWrite {
                    path: "/outside/secret.txt".into(),
                },
                GrantSubject::FsWriteRoot {
                    root: "/outside".into(),
                },
            ),
        ] {
            let policy = CompiledPolicy::new(PermissionConfig::new(vec![PermissionRule {
                action: RuleAction::Deny,
                tool,
                pattern: Some("/outside/secret.txt".into()),
                pattern_mode: PatternMode::Glob,
            }]));
            let request = SandboxPermissionRequest {
                call_id: CallId::tool("hidden"),
                owner_session_id: "owner".into(),
                command: "python worker.py".into(),
                violation: Violation {
                    blocked,
                    proposed: Some(proposed),
                    disposition: Disposition::Grantable,
                    partial_output: None,
                    replay: Replay::Rerun,
                    exit_code: Some(1),
                    stderr_snippet: String::new(),
                },
            };
            assert!(policy_denies(Some(&policy), &request, &cwd));
        }
    }
    #[tokio::test]
    async fn filesystem_snapshot_waits_for_initial_state_without_a_prompt_queue() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = AbsPathBuf::new(dir.path().to_path_buf()).unwrap();
        let rule = PermissionRule {
            action: RuleAction::Deny,
            tool: ToolFilter::Read,
            pattern: Some("/outside/secret".into()),
            pattern_mode: PatternMode::Glob,
        };
        let guard = SandboxPermissionGuard::new(cwd, None, PermissionConfig::new(vec![rule]));
        let waiting = guard.filesystem_permissions();
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(1), &mut waiting)
                .await
                .is_err()
        );
        guard.publish(&PermissionState::default());
        let config = waiting.await.unwrap().unwrap();
        assert_eq!(config.rules.len(), 1);
        assert!(
            SandboxPermissionGuard::default()
                .filesystem_permissions()
                .await
                .is_err()
        );
    }
}
