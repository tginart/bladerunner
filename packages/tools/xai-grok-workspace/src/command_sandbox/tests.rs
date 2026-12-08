//! Purpose: Verify the selected runtime at actual Seatbelt and proxy boundaries.
//! Input: Isolated files, a fixed clock, and explicit permission decisions.
//! Output: Real command results and durable grant assertions.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use xai_grok_sandbox::command::{FixedClock, SeatbeltBackend};
use xai_grok_tools::computer::local::LocalTerminalBackend;
use xai_grok_tools::computer::types::{TaskKind, TerminalBackend, TerminalRunRequest};
use xai_grok_tools::notification::ToolNotificationHandle;

struct Fixture {
    temp: tempfile::TempDir,
    runtime: Arc<CommandSandbox>,
    clock: Arc<FixedClock>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_proxy_options(EgressProxyOptions::default()).await
    }

    async fn with_proxy_options(proxy_options: EgressProxyOptions) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let clock = Arc::new(FixedClock::at(1000));
        let runtime = CommandSandbox::open_with(OpenInputs {
            workspace_root: root.clone(),
            grok_home: temp.path().join("state"),
            user_home: Some(home),
            control_socket_dir: temp.path().join("control"),
            git_env: GitConfigEnv::default(),
            profile: SandboxProfile {
                name: "workspace".into(),
                read_only: vec![],
                read_write: vec![root],
                deny: vec![],
                write_deny: vec![],
                default_read: true,
                restrict_network: false,
            },
            tmp_dirs: &[],
            backend: Box::new(SeatbeltBackend::new()),
            clock: clock.clone(),
            proxy_options,
        })
        .await
        .unwrap();
        runtime.bind_owner(
            "owner".into(),
            Arc::new(Answers {
                calls: AtomicUsize::new(0),
                answer: SandboxPermissionDecision::Reject,
            }),
        );
        runtime.refresh().await;
        Self {
            temp,
            runtime,
            clock,
        }
    }

    fn request(&self, id: &str, command: String) -> TerminalRunRequest {
        TerminalRunRequest {
            command,
            working_directory: self.runtime.root.real().to_owned(),
            env: HashMap::new(),
            timeout: Duration::from_secs(10),
            output_byte_limit: 30000,
            output_file: self.runtime.root.real().join(format!("{id}.log")),
            notification_handle: ToolNotificationHandle::noop(),
            tool_call_id: id.into(),
            display_command: None,
            auto_background_on_timeout: false,
            foreground_block_budget: None,
            kind: TaskKind::Bash,
            owner_session_id: Some("owner".into()),
            description: None,
        }
    }
}

struct Answers {
    calls: AtomicUsize,
    answer: SandboxPermissionDecision,
}

#[async_trait]
impl SandboxPermissionPrompter for Answers {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Ok(None)
    }

    async fn permits_network(&self, request: permission::SandboxNetworkPreflight) -> bool {
        request.owner_session_id == "owner" && request.origin.hostname() == "allowed.example"
    }

    async fn request(&self, request: SandboxPermissionRequest) -> SandboxPermissionDecision {
        assert_eq!(request.owner_session_id, "owner");
        assert!(request.violation.is_grantable());
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.answer.clone()
    }
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}

/// Purpose: Apply persisted network decisions to each new authorization of an active call.
/// Input: Workspace and global grant edits, a session allow, and a call allow.
/// Output: Revocations apply immediately. Denies override allows, and expiry remains effective.
#[tokio::test]
async fn persisted_network_grant_changes_apply_on_each_authorization() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    let id = CallId::tool("grant-policy");
    runtime.started(&id, Some("owner"), "policy check");
    runtime.calls.lock().get_mut(&id).unwrap().running = true;
    let tag = CommandTag::for_call(&id);
    let origin = WebsiteOrigin::parse("https://allowed.example").unwrap();
    let decider = NetworkDecider(Arc::downgrade(runtime));
    let mut editor = GrantStore::open_in(
        &runtime.grok_home,
        runtime.root.real(),
        Vec::new(),
        runtime.user_home.as_deref(),
        fixture.clock.clone(),
    )
    .await;
    let grant = |scope, decision| Grant {
        id: GrantId::new(uuid::Uuid::now_v7().to_string()),
        subject: GrantSubject::NetHost {
            host: HostPattern::new("allowed.example"),
            port: Some(443),
        },
        scope,
        expires: Expiry::Never,
        decision,
        granted_at: fixture.clock.now_unix(),
        granted_by: "policy-test".into(),
        via: None,
    };
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Ask);
    for scope in [
        GrantScope::Workspace {
            root: runtime.root.real().to_owned(),
        },
        GrantScope::Global,
    ] {
        let row = editor
            .add(grant(scope, GrantDecision::Allow))
            .await
            .unwrap();
        assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
        editor.revoke(&row).await.unwrap();
        assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Ask);
    }

    runtime
        .store
        .lock()
        .await
        .add_session("owner", grant(GrantScope::Session, GrantDecision::Allow))
        .unwrap();
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
    runtime
        .calls
        .lock()
        .get_mut(&id)
        .unwrap()
        .once
        .push(grant(GrantScope::Call, GrantDecision::Allow));
    let denied = editor
        .add(grant(GrantScope::Global, GrantDecision::Deny))
        .await
        .unwrap();
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Deny);
    editor.revoke(&denied).await.unwrap();
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
    runtime.store.lock().await.clear_session("owner");
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
    runtime.calls.lock().get_mut(&id).unwrap().once[0].expires = Expiry::Ttl { seconds: 1 };
    fixture.clock.advance(2);
    assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Ask);
    runtime.exited(&id);
}

/// Purpose: Withhold each grant scope while persisted deny state is unknown.
/// Input: Four allow scopes, a retained session deny, and incomplete local configuration fixtures.
/// Output: New authorizations deny, known denies remain, and recovery restores eligible allows.
#[tokio::test]
async fn unknown_persisted_denies_withhold_all_scopes_and_recover() {
    let fixture = Fixture::new().await;
    let runtime = &fixture.runtime;
    let id = CallId::tool("unknown-deny-state");
    runtime.started(&id, Some("owner"), "policy check");
    runtime.calls.lock().get_mut(&id).unwrap().running = true;
    let tag = CommandTag::for_call(&id);
    let origin = WebsiteOrigin::parse("https://allowed.example").unwrap();
    let decider = NetworkDecider(Arc::downgrade(runtime));
    let grant = |scope| Grant {
        id: GrantId::new(uuid::Uuid::now_v7().to_string()),
        subject: GrantSubject::NetHost {
            host: HostPattern::new("allowed.example"),
            port: Some(443),
        },
        scope,
        expires: Expiry::Never,
        decision: GrantDecision::Allow,
        granted_at: fixture.clock.now_unix(),
        granted_by: "policy-test".into(),
        via: None,
    };
    let paths = {
        let mut store = runtime.store.lock().await;
        store
            .add(grant(GrantScope::Workspace {
                root: runtime.root.real().to_owned(),
            }))
            .await
            .unwrap();
        store.add(grant(GrantScope::Global)).await.unwrap();
        store
            .add_session("owner", grant(GrantScope::Session))
            .unwrap();
        let mut deny = grant(GrantScope::Session);
        deny.subject = GrantSubject::NetHost {
            host: HostPattern::new("blocked.example"),
            port: None,
        };
        deny.decision = GrantDecision::Deny;
        store.add_session("owner", deny).unwrap();
        [
            store.workspace_file().to_owned(),
            store.global_file().to_owned(),
        ]
    };
    runtime
        .calls
        .lock()
        .get_mut(&id)
        .unwrap()
        .once
        .push(grant(GrantScope::Call));
    for path in paths {
        assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
        let saved = std::fs::read(&path).unwrap();
        std::fs::write(&path, "grant = [").unwrap();
        assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Deny);
        let once = runtime.calls.lock().get(&id).unwrap().once.clone();
        let rows = runtime.live_rows(Some("owner"), &once);
        assert!(!rows.is_empty(), "known denies must remain effective");
        assert!(rows.iter().all(|row| row.decision == GrantDecision::Deny));
        std::fs::write(&path, saved).unwrap();
        assert_eq!(decider.decide(&origin, Some(&tag)).await, Decision::Allow);
        assert_eq!(
            runtime
                .live_rows(Some("owner"), &once)
                .iter()
                .filter(|row| row.decision == GrantDecision::Allow)
                .count(),
            4
        );
    }
    runtime.exited(&id);
}

/// Purpose: Test an approval answer that arrives after persisted deny state becomes unknown.
/// Input: The isolated grant-file path and requested allow scope.
/// Output: An explicit answer after the local configuration fixture becomes incomplete.
struct UnknownStateApproval {
    path: PathBuf,
    scope: GrantScope,
    requests: AtomicUsize,
}

#[async_trait]
impl SandboxPermissionPrompter for UnknownStateApproval {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Ok(None)
    }

    async fn permits_network(&self, _: permission::SandboxNetworkPreflight) -> bool {
        true
    }

    async fn request(&self, _: SandboxPermissionRequest) -> SandboxPermissionDecision {
        self.requests.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&self.path, "grant = [").unwrap();
        SandboxPermissionDecision::Allow {
            scope: self.scope.clone(),
            expires: Expiry::Never,
        }
    }
}

/// Purpose: Refuse new allows if a persisted deny file becomes unknown before approval commits.
/// Input: Call, session, workspace, and global answers, followed by local configuration recovery.
/// Output: No scope gains authority while unknown. A fresh approval succeeds after recovery.
#[tokio::test]
async fn approval_cannot_add_allows_while_persisted_denies_are_unknown() {
    for scope in [
        GrantScope::Call,
        GrantScope::Session,
        GrantScope::Global,
        GrantScope::Workspace {
            root: PathBuf::from("/unused-policy-fixture"),
        },
    ] {
        let fixture = Fixture::new().await;
        let runtime = &fixture.runtime;
        let id = CallId::tool("unknown-approval-state");
        runtime.started(&id, Some("owner"), "policy check");
        runtime.calls.lock().get_mut(&id).unwrap().running = true;
        let path = runtime.store.lock().await.global_file().to_owned();
        let answers = Arc::new(UnknownStateApproval {
            path: path.clone(),
            scope: scope.clone(),
            requests: AtomicUsize::new(0),
        });
        runtime.bind_owner("owner".into(), answers.clone());
        let origin = WebsiteOrigin::parse("https://allowed.example").unwrap();
        let violation = || xai_grok_sandbox::command::Violation {
            blocked: xai_grok_sandbox::command::Blocked::Net {
                host: Some("allowed.example".into()),
                port: Some(443),
            },
            proposed: Some(GrantSubject::NetHost {
                host: HostPattern::new("allowed.example"),
                port: Some(443),
            }),
            disposition: xai_grok_sandbox::command::Disposition::Grantable,
            partial_output: None,
            replay: xai_grok_sandbox::command::Replay::Resume {
                hold_id: "policy-test".into(),
            },
            exit_code: None,
            stderr_snippet: String::new(),
        };
        assert!(!runtime.ask(&id, 0, violation(), true, Some(&origin)).await);
        assert_eq!(answers.requests.load(Ordering::SeqCst), 1);
        assert!(runtime.calls.lock().get(&id).unwrap().once.is_empty());
        assert!(runtime.store.lock().await.live().is_empty());
        assert!(!runtime.ask(&id, 0, violation(), true, Some(&origin)).await);
        assert_eq!(
            answers.requests.load(Ordering::SeqCst),
            1,
            "unknown state raises no new approval"
        );
        std::fs::remove_file(path).unwrap();
        runtime.bind_owner(
            "owner".into(),
            Arc::new(Answers {
                calls: AtomicUsize::new(0),
                answer: SandboxPermissionDecision::Allow {
                    scope,
                    expires: Expiry::Never,
                },
            }),
        );
        assert!(runtime.ask(&id, 0, violation(), true, Some(&origin)).await);
        runtime.exited(&id);
    }
}

/// Purpose: Keep inherited relative read denies effective in both registered workspaces.
/// Input: Literal, glob, absolute, home-relative, and child-only deny entries.
/// Output: Parent and child counterparts stay denied without wider unrelated denies.
#[test]
fn inherited_relative_read_denies_cover_parent_and_child_roots() {
    use xai_grok_sandbox::command::Blocked;
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    let child = temp.path().join("child");
    let home = temp.path().join("home");
    for root in [&parent, &child, &home] {
        std::fs::create_dir(root).unwrap();
    }
    let parent = xai_grok_sandbox::command::canonical_path(&parent);
    let child = xai_grok_sandbox::command::canonical_path(&child);
    let external = temp.path().join("shared-deny");
    let parent_denies = vec![
        PathBuf::from(".private"),
        PathBuf::from("records/**"),
        parent.join("pinned-only"),
        PathBuf::from("~/.user-private"),
        external.clone(),
    ];
    let mut denies = vec![PathBuf::from("child-only")];
    inherit_paths(&mut denies, &parent_denies, &parent, &child);
    let profile = SandboxProfile {
        name: "policy-test".into(),
        read_only: vec![],
        read_write: vec![parent.clone(), child.clone()],
        deny: denies,
        write_deny: vec![],
        default_read: true,
        restrict_network: false,
    };
    let policy = SandboxPolicy::build(PolicyInputs {
        workspace_root: &ServedRoot::pin(&child),
        profile: &profile,
        grants: &[],
        proxy: None,
        tmp_dirs: &[],
        control_socket_dir: &temp.path().join("control"),
        grok_home: &home.join("state"),
        user_home: Some(&home),
        git_env: &GitConfigEnv::default(),
    })
    .unwrap();
    for root in [&parent, &child] {
        for relative in [".private", "records/item.txt", "pinned-only/item.txt"] {
            assert!(!policy.would_allow(&Blocked::FsRead {
                path: root.join(relative),
            }));
        }
        assert!(policy.would_allow(&Blocked::FsRead {
            path: root.join("notes.txt"),
        }));
    }
    for path in [
        external,
        home.join(".user-private"),
        child.join("child-only"),
    ] {
        assert!(!policy.would_allow(&Blocked::FsRead { path }));
    }
    assert!(policy.would_allow(&Blocked::FsRead {
        path: parent.join("child-only"),
    }));
}

#[tokio::test]
async fn real_seatbelt_filesystem_allow_reruns_once_and_protects_product_settings() {
    let fixture = Fixture::new().await;
    let outside = fixture.temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let target = outside.join("file");
    let answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Allow {
            scope: GrantScope::Call,
            expires: Expiry::Ttl { seconds: 30 },
        },
    });
    fixture.runtime.bind_owner("owner".into(), answers.clone());
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let result = backend
        .run(fixture.request("fs", format!("printf allowed > {}", quote(&target))))
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "allowed");
    assert_eq!(answers.calls.load(Ordering::SeqCst), 1);
    let settings = fixture.runtime.root.real().join(".bladerunner");
    std::fs::create_dir(&settings).unwrap();
    let result = backend
        .run(fixture.request(
            "floor",
            format!("printf bypass > {}", quote(&settings.join("config.toml"))),
        ))
        .await
        .unwrap();
    assert_ne!(result.exit_code, Some(0));
    assert!(!settings.join("config.toml").exists());
    assert_eq!(
        answers.calls.load(Ordering::SeqCst),
        1,
        "protected targets never widen"
    );
    backend.cancel();
}

#[tokio::test]
async fn persistent_always_reject_survives_reload_and_suppresses_later_asks() {
    let fixture = Fixture::new().await;
    let outside = fixture.temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::AlwaysReject {
            scope: GrantScope::Workspace {
                root: fixture.runtime.root.real().to_owned(),
            },
        },
    });
    fixture.runtime.bind_owner("owner".into(), answers.clone());
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    for id in ["deny-first", "deny-again"] {
        let result = backend
            .run(fixture.request(id, format!("touch {}", quote(&outside.join("file")))))
            .await
            .unwrap();
        assert_ne!(result.exit_code, Some(0));
    }
    assert_eq!(answers.calls.load(Ordering::SeqCst), 1);
    let path = fixture
        .runtime
        .store
        .lock()
        .await
        .workspace_file()
        .to_owned();
    let persisted: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        persisted["grant"][0]["scope"]["root"].as_str(),
        fixture.runtime.workspace_root().to_str()
    );
    assert_eq!(
        path,
        xai_grok_config::sessions_cwd_dir_in(
            &fixture.runtime.grok_home,
            &fixture.runtime.workspace_root().to_string_lossy()
        )
        .join("sandbox_grants.toml")
    );
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains("decision = \"deny\"")
    );
    backend.cancel();
}

#[tokio::test]
async fn expiry_is_checked_before_a_later_command_and_never_inherits_another_owner() {
    let fixture = Fixture::new().await;
    let outside = fixture.temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Allow {
            scope: GrantScope::Session,
            expires: Expiry::Ttl { seconds: 2 },
        },
    });
    fixture.runtime.bind_owner("owner".into(), answers.clone());
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let command = format!("touch {}", quote(&outside.join("file")));
    assert_eq!(
        backend
            .run(fixture.request("first", command.clone()))
            .await
            .unwrap()
            .exit_code,
        Some(0)
    );
    let mut other = fixture.request("other", command.clone());
    other.owner_session_id = Some("unbound-child".into());
    assert!(backend.run(other).await.is_err());
    fixture.clock.advance(3);
    let rejected = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Reject,
    });
    fixture.runtime.bind_owner("owner".into(), rejected.clone());
    assert_ne!(
        backend
            .run(fixture.request("expired", command))
            .await
            .unwrap()
            .exit_code,
        Some(0)
    );
    assert_eq!(answers.calls.load(Ordering::SeqCst), 1);
    backend.cancel();
}

#[tokio::test]
async fn persistent_restore_uses_current_proxy_and_removes_snapshot_secrets() {
    let fixture = Fixture::new().await;
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let id = CallId::tool("restore");
    fixture.runtime.started(&id, Some("owner"), "restore");
    let mut cmd = tokio::process::Command::new("/bin/bash");
    cmd.args(["-c", &format!("export TEST_API_KEY=old; export HTTP_PROXY=http://stale; {RESTORE_GUARD} test -z \"${{TEST_API_KEY+x}}\" && test \"$HTTP_PROXY\" != http://stale")]);
    cmd.current_dir(fixture.runtime.root.real());
    let original = xai_grok_tools::sandbox_launch::original_argv(&cmd);
    fixture
        .runtime
        .prepare_restoring(
            &mut cmd,
            &original,
            &[
                ("TEST_API_KEY".into(), "old".into()),
                ("HTTP_PROXY".into(), "http://stale".into()),
            ],
            &id,
        )
        .unwrap();
    xai_grok_tools::sandbox_launch::wire_prepared(&mut cmd, std::process::Stdio::piped());
    let output = cmd.output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.runtime.exited(&id);
    backend.cancel();
}

#[tokio::test]
async fn shared_backend_routes_equal_tool_ids_to_each_registered_worktree() {
    let parent = Fixture::new().await;
    let child = Fixture::new().await;
    let router = CommandSandboxRouter::new(parent.runtime.clone());
    router
        .register_owner("owner".into(), parent.runtime.clone())
        .unwrap();
    router
        .register_owner("child".into(), child.runtime.clone())
        .unwrap();
    child.runtime.bind_owner(
        "child".into(),
        Arc::new(Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Reject,
        }),
    );
    let backend = LocalTerminalBackend::new_with_sandbox_launch(router.clone());
    let parent_target = parent.runtime.root.real().join("parent-target");
    let result = backend
        .run(parent.request("same-model-id", format!("touch {}", quote(&parent_target))))
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    let child_target = child.runtime.root.real().join("child-target");
    let mut request = child.request("same-model-id", format!("touch {}", quote(&child_target)));
    request.owner_session_id = Some("child".into());
    let result = backend.run(request).await.unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert!(parent_target.exists());
    assert!(child_target.exists());
    let unknown = xai_grok_tools::sandbox_launch::call_id(Some("unknown"), "same-model-id");
    router.started(&unknown, Some("unknown"), "true");
    let mut command = tokio::process::Command::new("/usr/bin/true");
    command.current_dir(parent.runtime.root.real());
    let original = xai_grok_tools::sandbox_launch::original_argv(&command);
    assert!(
        router.prepare(&mut command, &original, &unknown).is_err(),
        "no parent fallback authority"
    );
    backend.cancel();
}

#[tokio::test]
async fn a_duplicate_live_call_is_refused_before_credential_mint() {
    let fixture = Fixture::new().await;
    let id = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "duplicate");
    fixture.runtime.started(&id, Some("owner"), "true");
    let mut first = tokio::process::Command::new("/usr/bin/true");
    first.current_dir(fixture.runtime.root.real());
    let original = xai_grok_tools::sandbox_launch::original_argv(&first);
    fixture.runtime.prepare(&mut first, &original, &id).unwrap();
    let mut second = tokio::process::Command::new("/usr/bin/true");
    second.current_dir(fixture.runtime.root.real());
    assert!(
        fixture
            .runtime
            .prepare(&mut second, &original, &id)
            .is_err()
    );
    assert_eq!(second.as_std().get_program(), "/usr/bin/true");
    assert_eq!(
        proxy_status_for_command(&fixture.runtime, &first).await,
        403,
        "the original credential stays live"
    );
    fixture.runtime.exited(&id);
    assert_eq!(
        proxy_status_for_command(&fixture.runtime, &first).await,
        407
    );
}

async fn proxy_status_for_command(
    runtime: &CommandSandbox,
    command: &tokio::process::Command,
) -> u16 {
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proxy = command
        .as_std()
        .get_envs()
        .find(|(name, _)| *name == "HTTP_PROXY")
        .and_then(|(_, value)| value)
        .unwrap();
    let proxy = url::Url::parse(proxy.to_str().unwrap()).unwrap();
    let auth = base64::engine::general_purpose::STANDARD.encode(format!(
        "{}:{}",
        proxy.username(),
        proxy.password().unwrap()
    ));
    let mut stream = tokio::net::TcpStream::connect(runtime.proxy().unwrap().address())
        .await
        .unwrap();
    stream.write_all(format!("GET http://denied.example/ HTTP/1.1\r\nHost: denied.example\r\nProxy-Authorization: Basic {auth}\r\n\r\n").as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(response)
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}

struct PublicFixtureResolver;

#[async_trait]
impl xai_grok_egress_proxy::Resolver for PublicFixtureResolver {
    async fn resolve(
        &self,
        hostname: &str,
        port: u16,
    ) -> std::io::Result<Vec<std::net::SocketAddr>> {
        assert_eq!(hostname, "allowed.example");
        Ok(vec![std::net::SocketAddr::from(([93, 184, 216, 34], port))])
    }
}

/// Only the host-side test connector maps a checked public address to a local test server.
struct FixtureConnector(std::net::SocketAddr);

#[async_trait]
impl xai_grok_egress_proxy::Connector for FixtureConnector {
    async fn connect(
        &self,
        addresses: &[std::net::SocketAddr],
    ) -> std::io::Result<xai_grok_egress_proxy::BoxProxyIo> {
        assert!(
            addresses
                .iter()
                .all(|address| address.ip() == std::net::Ipv4Addr::new(93, 184, 216, 34))
        );
        Ok(Box::new(tokio::net::TcpStream::connect(self.0).await?))
    }
}

async fn serve_fixture_response(
    stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut request = Vec::new();
    while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let mut byte = [0];
        assert_eq!(stream.read(&mut byte).await.unwrap(), 1);
        request.push(byte[0]);
        assert!(request.len() < 16 * 1024);
    }
    let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
    assert!(
        !request.contains("proxy-authorization"),
        "proxy credentials never reach the origin"
    );
    assert!(request.contains("host: allowed.example"));
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nsandbox-ok")
        .await
        .unwrap();
    stream.shutdown().await.unwrap();
}

/// Both actual clients use per-call credentials inside Seatbelt; a held answer resumes the same command once.
#[tokio::test]
async fn sandboxed_curl_http_and_https_resume_authenticated_requests_without_command_replay() {
    for tls in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            if tls {
                use tokio_rustls::rustls;
                let certificate =
                    rcgen::generate_simple_self_signed(vec!["allowed.example".into()]).unwrap();
                let key = rustls::pki_types::PrivatePkcs8KeyDer::from(
                    certificate.key_pair.serialize_der(),
                );
                let config = rustls::ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![certificate.cert.der().clone()], key.into())
                .unwrap();
                let mut stream = tokio_rustls::TlsAcceptor::from(Arc::new(config))
                    .accept(stream)
                    .await
                    .unwrap();
                serve_fixture_response(&mut stream).await;
            } else {
                serve_fixture_response(&mut stream).await;
            }
        });
        let fixture = Fixture::with_proxy_options(EgressProxyOptions {
            resolver: Arc::new(PublicFixtureResolver),
            connector: Arc::new(FixtureConnector(address)),
            ..Default::default()
        })
        .await;
        let answers = Arc::new(Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Allow {
                scope: GrantScope::Call,
                expires: Expiry::Ttl { seconds: 30 },
            },
        });
        fixture.runtime.bind_owner("owner".into(), answers.clone());
        let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
        let scheme = if tls { "https" } else { "http" };
        let count = fixture.runtime.root.real().join("command-count");
        let command = format!(
            "printf x >> {}; /usr/bin/curl -kfSs --max-time 8 --noproxy '' {scheme}://allowed.example/proof",
            quote(&count)
        );
        let result = backend
            .run(fixture.request("network", command))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
        assert_eq!(result.combined_output, "sandbox-ok");
        assert_eq!(
            std::fs::read_to_string(count).unwrap(),
            "x",
            "network approval must not replay prior command side effects"
        );
        assert_eq!(answers.calls.load(Ordering::SeqCst), 1);
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        backend.cancel();
    }
}

struct ConfiguredAnswers {
    answers: Answers,
    config: Mutex<crate::permission::types::PermissionConfig>,
}

#[async_trait]
impl SandboxPermissionPrompter for ConfiguredAnswers {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Ok(Some(self.config.lock().clone()))
    }
    async fn request(&self, request: SandboxPermissionRequest) -> SandboxPermissionDecision {
        self.answers.request(request).await
    }
}

#[tokio::test]
async fn granted_roots_never_reopen_configured_denied_descendants() {
    use crate::permission::types::{
        PatternMode, PermissionConfig, PermissionRule, RuleAction, ToolFilter,
    };
    for filter in [ToolFilter::Read, ToolFilter::Edit] {
        let fixture = Fixture::new().await;
        let outside = fixture.temp.path().join("outside");
        let protected = outside.join("private");
        std::fs::create_dir_all(&protected).unwrap();
        let secret = protected.join("secret.txt");
        std::fs::write(&secret, "fixture-secret").unwrap();
        let configured = Arc::new(ConfiguredAnswers {
            answers: Answers {
                calls: AtomicUsize::new(0),
                answer: SandboxPermissionDecision::Allow {
                    scope: GrantScope::Session,
                    expires: Expiry::Ttl { seconds: 30 },
                },
            },
            config: Mutex::new(PermissionConfig::default()),
        });
        fixture
            .runtime
            .bind_owner("owner".into(), configured.clone());
        let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
        let result = backend
            .run(fixture.request(
                "grant-root",
                format!("touch {}", quote(&outside.join("allowed"))),
            ))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
        assert_eq!(configured.answers.calls.load(Ordering::SeqCst), 1);
        // A policy reload after a broad remembered grant must still close the descendant on the next launch.
        configured.config.lock().rules.push(PermissionRule {
            action: RuleAction::Deny,
            tool: filter.clone(),
            pattern: Some(protected.join("*.txt").to_string_lossy().into_owned()),
            pattern_mode: PatternMode::Glob,
        });
        let proof = protected.join("proof.md");
        let result = backend
            .run(fixture.request(
                "denied-descendant",
                format!("cat {}; touch {}", quote(&secret), quote(&proof)),
            ))
            .await
            .unwrap();
        assert_ne!(result.exit_code, Some(0));
        assert!(
            !proof.exists(),
            "a broader grant must not reopen a denied descendant"
        );
        if filter == ToolFilter::Read {
            assert!(!result.combined_output.contains("fixture-secret"));
        } else {
            assert!(
                result.combined_output.contains("fixture-secret"),
                "Edit denies remain readable"
            );
        }
        assert_eq!(configured.answers.calls.load(Ordering::SeqCst), 1);
        backend.cancel();
    }
}

fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// The kernel blocks direct sockets even after a command removes every proxy environment variable.
#[tokio::test]
async fn seatbelt_blocks_direct_tcp_ipv6_unix_udp_and_dns_transport_without_proxy_environment() {
    let fixture = Fixture::new().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ipv6 = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let socket_path = fixture.temp.path().join("direct.sock");
    let unix = tokio::net::UnixListener::bind(&socket_path).unwrap();
    let script = r#"
import errno, os, socket
assert 'HTTP_PROXY' not in os.environ and 'http_proxy' not in os.environ

def refused(action):
    try:
        action()
    except OSError as error:
        assert error.errno in (errno.EPERM, errno.EACCES), error
    else:
        raise AssertionError('direct socket bypass succeeded')

for family, address in [(socket.AF_INET, ('127.0.0.1', __TCP__)), (socket.AF_INET6, ('::1', __IPV6__))]:
    stream = socket.socket(family, socket.SOCK_STREAM)
    stream.settimeout(1)
    refused(lambda: stream.connect(address))
    stream.close()
stream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
refused(lambda: stream.connect(__UNIX__))
stream.close()
stream = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
refused(lambda: stream.sendto(b'not-a-dns-request', ('127.0.0.1', __UDP__)))
refused(lambda: stream.sendto(b'not-a-dns-request', ('127.0.0.1', 53)))
stream.close()
# Delegation to the host resolver would also permit DNS exfiltration without a direct child socket.
import ctypes
library = ctypes.CDLL('/usr/lib/libSystem.B.dylib')
service = ctypes.c_void_p()
code = library.DNSServiceCreateConnection(ctypes.byref(service))
if code == 0:
    library.DNSServiceRefDeallocate(service)
    raise AssertionError('host DNS service bypass succeeded')
print('all-direct-sockets-blocked')
"#;
    let script = script
        .replace("__TCP__", &tcp.local_addr().unwrap().port().to_string())
        .replace("__IPV6__", &ipv6.local_addr().unwrap().port().to_string())
        .replace("__UDP__", &udp.local_addr().unwrap().port().to_string())
        .replace(
            "__UNIX__",
            &serde_json::to_string(&socket_path.to_string_lossy()).unwrap(),
        );
    // Positive control: the host can reach the same DNS service without sending any DNS query.
    let host_dns = tokio::time::timeout(Duration::from_secs(30), tokio::process::Command::new("/usr/bin/python3")
        .args(["-c", "import ctypes; lib=ctypes.CDLL('/usr/lib/libSystem.B.dylib'); ref=ctypes.c_void_p(); code=lib.DNSServiceCreateConnection(ctypes.byref(ref)); print(code); code == 0 and lib.DNSServiceRefDeallocate(ref)"])
        .kill_on_drop(true).output())
        .await
        .expect("host DNS positive control did not finish within 30 seconds")
        .expect("could not run the host DNS positive control");
    assert!(host_dns.status.success());
    assert_eq!(String::from_utf8_lossy(&host_dns.stdout).trim(), "0");
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let result = backend
        .run(fixture.request(
            "socket-bypasses",
            format!(
                "/usr/bin/env -i PATH=/usr/bin:/bin /usr/bin/python3 -c {}",
                quote_text(&script)
            ),
        ))
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert!(
        result
            .combined_output
            .contains("all-direct-sockets-blocked")
    );
    // Host inference/MCP-style clients retain networking outside the command boundary.
    let host = tokio::net::TcpStream::connect(tcp.local_addr().unwrap())
        .await
        .unwrap();
    let (accepted, _) = tokio::time::timeout(Duration::from_secs(1), tcp.accept())
        .await
        .unwrap()
        .unwrap();
    drop((host, accepted, ipv6, udp, unix));
    backend.cancel();
}

#[tokio::test]
async fn seatbelt_runtime_does_not_leak_an_inheritable_host_file_descriptor() {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let fixture = Fixture::new().await;
    let target = fixture.temp.path().join("host-file");
    std::fs::write(&target, "unchanged").unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap();
    // The high descriptor avoids the legitimate state pipes at fd3 and fd4.
    let inherited = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 50) };
    assert!(inherited >= 50);
    let inherited = unsafe { OwnedFd::from_raw_fd(inherited) };
    let script = format!(
        "import os,errno\ntry:\n os.write({},b'bypass')\nexcept OSError as e:\n assert e.errno == errno.EBADF, e\nelse:\n raise AssertionError('host fd leaked')\nprint('host-fd-blocked')",
        inherited.as_raw_fd()
    );
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let result = backend
        .run(fixture.request(
            "fd-bypass",
            format!("/usr/bin/python3 -c {}", quote_text(&script)),
        ))
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert!(result.combined_output.contains("host-fd-blocked"));
    assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
    backend.cancel();
}

#[tokio::test]
async fn denied_target_cannot_be_read_or_written_through_a_workspace_symlink() {
    use crate::permission::types::{
        PatternMode, PermissionConfig, PermissionRule, RuleAction, ToolFilter,
    };
    let fixture = Fixture::new().await;
    let target = fixture.temp.path().join("denied-target");
    std::fs::write(&target, "fixture-secret").unwrap();
    let link = fixture.runtime.root.real().join("symlink-alias");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let configured = Arc::new(ConfiguredAnswers {
        answers: Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Reject,
        },
        config: Mutex::new(PermissionConfig::new(vec![PermissionRule {
            action: RuleAction::Deny,
            tool: ToolFilter::Read,
            pattern: Some(target.to_string_lossy().into_owned()),
            pattern_mode: PatternMode::Glob,
        }])),
    });
    fixture
        .runtime
        .bind_owner("owner".into(), configured.clone());
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let result = backend
        .run(fixture.request(
            "symlink-bypass",
            format!("cat {}; printf bypass > {}", quote(&link), quote(&link)),
        ))
        .await
        .unwrap();
    assert_ne!(result.exit_code, Some(0));
    assert!(!result.combined_output.contains("fixture-secret"));
    assert_eq!(std::fs::read_to_string(target).unwrap(), "fixture-secret");
    assert_eq!(configured.answers.calls.load(Ordering::SeqCst), 0);
    backend.cancel();
}

#[tokio::test]
async fn workspace_never_decision_survives_a_fresh_runtime_and_proxy() {
    let fixture = Fixture::new().await;
    let outside = fixture.temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let first_answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::AlwaysReject {
            scope: GrantScope::Workspace {
                root: fixture.runtime.root.real().to_owned(),
            },
        },
    });
    fixture
        .runtime
        .bind_owner("owner".into(), first_answers.clone());
    let first = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let command = format!("touch {}", quote(&outside.join("file")));
    assert_ne!(
        first
            .run(fixture.request("never-first", command.clone()))
            .await
            .unwrap()
            .exit_code,
        Some(0)
    );
    assert_eq!(first_answers.calls.load(Ordering::SeqCst), 1);
    first.cancel();
    let reopened = CommandSandbox::open_with(OpenInputs {
        workspace_root: fixture.runtime.root.spelled().to_owned(),
        grok_home: fixture.runtime.grok_home.clone(),
        user_home: fixture.runtime.user_home.clone(),
        control_socket_dir: fixture.runtime.control_socket_dir.clone(),
        git_env: fixture.runtime.git_env.clone(),
        profile: fixture.runtime.profile.clone(),
        tmp_dirs: &[],
        backend: Box::new(SeatbeltBackend::new()),
        clock: fixture.clock.clone(),
        proxy_options: EgressProxyOptions::default(),
    })
    .await
    .unwrap();
    let second_answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Reject,
    });
    reopened.bind_owner("owner".into(), second_answers.clone());
    let second = LocalTerminalBackend::new_with_sandbox_launch(reopened);
    assert_ne!(
        second
            .run(fixture.request("never-reopened", command))
            .await
            .unwrap()
            .exit_code,
        Some(0)
    );
    assert_eq!(second_answers.calls.load(Ordering::SeqCst), 0);
    assert!(!outside.join("file").exists());
    second.cancel();
}

struct PendingAnswers {
    started: tokio::sync::mpsc::UnboundedSender<()>,
    dropped: tokio::sync::mpsc::UnboundedSender<()>,
}

struct PendingAnswerGuard(tokio::sync::mpsc::UnboundedSender<()>);
impl Drop for PendingAnswerGuard {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[async_trait]
impl SandboxPermissionPrompter for PendingAnswers {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Ok(None)
    }
    async fn permits_network(&self, _: permission::SandboxNetworkPreflight) -> bool {
        true
    }
    async fn request(&self, _: SandboxPermissionRequest) -> SandboxPermissionDecision {
        let _guard = PendingAnswerGuard(self.dropped.clone());
        let _ = self.started.send(());
        std::future::pending().await
    }
}

struct NeverConnect(AtomicUsize);
#[async_trait]
impl xai_grok_egress_proxy::Connector for NeverConnect {
    async fn connect(
        &self,
        _: &[std::net::SocketAddr],
    ) -> std::io::Result<xai_grok_egress_proxy::BoxProxyIo> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::other("a held request must not connect"))
    }
}

#[tokio::test]
async fn killing_a_child_with_a_held_network_request_withdraws_its_permission_and_never_connects() {
    let connector = Arc::new(NeverConnect(AtomicUsize::new(0)));
    let fixture = Fixture::with_proxy_options(EgressProxyOptions {
        resolver: Arc::new(PublicFixtureResolver),
        connector: connector.clone(),
        ..Default::default()
    })
    .await;
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (dropped_tx, mut dropped_rx) = tokio::sync::mpsc::unbounded_channel();
    fixture.runtime.bind_owner(
        "owner".into(),
        Arc::new(PendingAnswers {
            started: started_tx,
            dropped: dropped_tx,
        }),
    );
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let running_backend = backend.clone();
    let request = fixture.request(
        "held-cancel",
        "/usr/bin/curl -fsS --max-time 20 http://allowed.example/proof".into(),
    );
    let running = tokio::spawn(async move { running_backend.run(request).await });
    tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(connector.0.load(Ordering::SeqCst), 0);
    backend.kill_foreground_commands_by_owner("owner").await;
    tokio::time::timeout(Duration::from_secs(3), dropped_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(connector.0.load(Ordering::SeqCst), 0);
    assert!(
        !fixture
            .runtime
            .calls
            .lock()
            .contains_key(&xai_grok_tools::sandbox_launch::call_id(
                Some("owner"),
                "held-cancel"
            ))
    );
    backend.cancel();
}

#[tokio::test]
async fn pending_owner_initializes_before_first_dispatch_with_its_registered_root() {
    let fixture = Fixture::new().await;
    let child_root = fixture.temp.path().join("registered-child");
    std::fs::create_dir(&child_root).unwrap();
    let answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Reject,
    });
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    router
        .register_pending_owner("owner".into(), child_root.clone(), answers.clone())
        .unwrap();
    assert!(
        router
            .register_pending_owner("owner".into(), child_root.clone(), answers.clone())
            .is_err()
    );
    let id = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "before-refresh");
    router.started(&id, Some("owner"), "true");
    let mut command = tokio::process::Command::new("/usr/bin/true");
    command.current_dir(&child_root);
    let original = xai_grok_tools::sandbox_launch::original_argv(&command);
    assert!(router.prepare(&mut command, &original, &id).is_err());
    tokio::join!(router.refresh(), router.refresh());
    let backend = LocalTerminalBackend::new_with_sandbox_launch(router.clone());
    let child_target = child_root.join("child-file");
    let mut request = fixture.request("pending-ready", format!("touch {}", quote(&child_target)));
    request.working_directory = child_root;
    let result = backend.run(request).await.unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert!(child_target.exists());
    let probe = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "inspect-root");
    router.started(&probe, Some("owner"), "true");
    assert_eq!(
        router.route(&probe).unwrap().workspace_root(),
        xai_grok_sandbox::command::canonical_path(&fixture.temp.path().join("registered-child"))
    );
    assert_ne!(
        router.route(&probe).unwrap().workspace_root(),
        fixture.runtime.workspace_root()
    );
    assert_eq!(answers.calls.load(Ordering::SeqCst), 0);
    router.unbind_owner("owner").await;
    assert!(
        backend
            .run(fixture.request("after-unbind", "true".into()))
            .await
            .is_err()
    );
    backend.cancel();
}

#[tokio::test]
async fn removed_pending_owner_never_reappears_during_refresh() {
    let fixture = Fixture::new().await;
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    router
        .register_pending_owner(
            "owner".into(),
            fixture.runtime.workspace_root().to_owned(),
            Arc::new(Answers {
                calls: AtomicUsize::new(0),
                answer: SandboxPermissionDecision::Reject,
            }),
        )
        .unwrap();
    router.unbind_owner("owner").await;
    router.refresh().await;
    let backend = LocalTerminalBackend::new_with_sandbox_launch(router);
    assert!(
        backend
            .run(fixture.request("removed-pending", "true".into()))
            .await
            .is_err()
    );
    backend.cancel();
}

#[tokio::test]
async fn envrc_setup_runs_inside_the_boundary_and_never_prompts_for_more_access() {
    let fixture = Fixture::new().await;
    let root = fixture.runtime.workspace_root();
    let inside = root.join("envrc-inside");
    let outside = fixture.temp.path().join("envrc-outside");
    std::fs::write(
        root.join(".envrc"),
        format!(
            "printf before > {}\n/usr/bin/touch {}\nexport SANDBOX_ENVRC_VALUE=should_not_load\n",
            quote(&inside),
            quote(&outside)
        ),
    )
    .unwrap();
    let loaded = crate::envrc::spawn_envrc_load_with_sandbox(
        root.to_owned(),
        true,
        Some(fixture.runtime.clone()),
    )
    .join()
    .await;
    assert!(!outside.exists());
    assert_eq!(std::fs::read_to_string(&inside).unwrap(), "before");
    assert!(!loaded.contains_key("SANDBOX_ENVRC_VALUE"));
    std::fs::write(root.join(".envrc"), "export SANDBOX_ENVRC_VALUE=allowed\n").unwrap();
    let loaded = crate::envrc::spawn_envrc_load_with_sandbox(
        root.to_owned(),
        true,
        Some(fixture.runtime.clone()),
    )
    .join()
    .await;
    assert_eq!(
        loaded.get("SANDBOX_ENVRC_VALUE").map(String::as_str),
        Some("allowed")
    );
    assert!(
        fixture.runtime.calls.lock().is_empty(),
        "setup never receives a grantable command identity"
    );
}

#[tokio::test]
async fn missing_and_capacity_refused_tool_owners_never_use_shell_setup_policy() {
    let fixture = Fixture::new().await;
    let id = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "unregistered-call");
    let mut command = tokio::process::Command::new("/usr/bin/true");
    command.current_dir(fixture.runtime.workspace_root());
    let original = xai_grok_tools::sandbox_launch::original_argv(&command);
    assert!(
        fixture
            .runtime
            .prepare(&mut command, &original, &id)
            .is_err()
    );
    assert_eq!(command.as_std().get_program(), "/usr/bin/true");
    for index in 0..MAX_CALLS {
        let occupied =
            xai_grok_tools::sandbox_launch::call_id(Some("owner"), &format!("live-{index}"));
        fixture.runtime.started(&occupied, Some("owner"), "true");
        fixture
            .runtime
            .calls
            .lock()
            .get_mut(&occupied)
            .unwrap()
            .running = true;
    }
    fixture.runtime.started(&id, Some("owner"), "true");
    assert!(!fixture.runtime.calls.lock().contains_key(&id));
    assert!(
        fixture
            .runtime
            .prepare(&mut command, &original, &id)
            .is_err()
    );
    assert_eq!(command.as_std().get_program(), "/usr/bin/true");
}

#[tokio::test]
async fn failed_background_spawn_revokes_its_prepared_proxy_credential() {
    let fixture = Fixture::new().await;
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let mut request = fixture.request("bad-cwd", "true".into());
    request.working_directory = fixture.runtime.workspace_root().join("missing-cwd");
    assert!(backend.run_background(request).await.is_err());
    let id = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "bad-cwd");
    let calls = fixture.runtime.calls.lock();
    let call = calls.get(&id).unwrap();
    assert!(!call.running);
    assert!(call.cancel.is_cancelled());
    backend.cancel();
}

#[tokio::test]
async fn synchronous_owner_withdrawal_revokes_only_its_credential_before_async_teardown() {
    let fixture = Fixture::new().await;
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    fixture.runtime.bind_owner(
        "sibling".into(),
        Arc::new(Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Reject,
        }),
    );
    router
        .register_owner("owner".into(), fixture.runtime.clone())
        .unwrap();
    router
        .register_owner("sibling".into(), fixture.runtime.clone())
        .unwrap();
    router.refresh().await;
    let mut commands = Vec::new();
    for owner in ["owner", "sibling"] {
        let id = xai_grok_tools::sandbox_launch::call_id(Some(owner), "same-tool-id");
        router.started(&id, Some(owner), "true");
        let mut command = tokio::process::Command::new("/usr/bin/true");
        command.current_dir(fixture.runtime.workspace_root());
        let original = xai_grok_tools::sandbox_launch::original_argv(&command);
        router.prepare(&mut command, &original, &id).unwrap();
        commands.push(command);
    }
    router.withdraw_owner("owner");
    assert_eq!(
        proxy_status_for_command(&fixture.runtime, &commands[0]).await,
        407
    );
    assert_eq!(
        proxy_status_for_command(&fixture.runtime, &commands[1]).await,
        403
    );
    assert!(!fixture.runtime.owners.read().contains_key("owner"));
    assert!(fixture.runtime.owners.read().contains_key("sibling"));
    router.unbind_owner("owner").await;
    assert_eq!(
        proxy_status_for_command(&fixture.runtime, &commands[1]).await,
        403
    );
    router.unbind_owner("sibling").await;
}

#[tokio::test]
async fn pending_withdrawal_blocks_reuse_until_exact_teardown_finishes() {
    let fixture = Fixture::new().await;
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    let answers = Arc::new(Answers {
        calls: AtomicUsize::new(0),
        answer: SandboxPermissionDecision::Reject,
    });
    router
        .register_pending_owner(
            "owner".into(),
            fixture.runtime.workspace_root().to_owned(),
            answers.clone(),
        )
        .unwrap();
    let registration = router.withdraw_owner("owner").unwrap();
    assert!(
        router
            .register_pending_owner(
                "owner".into(),
                fixture.runtime.workspace_root().to_owned(),
                answers
            )
            .is_err()
    );
    router.refresh().await;
    let id = xai_grok_tools::sandbox_launch::call_id(Some("owner"), "withdrawn-pending");
    router.started(&id, Some("owner"), "true");
    assert!(router.route(&id).is_err());
    router.unbind_registration("owner", &registration).await;
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_ok()
    );
    router.unbind_registration("owner", &registration).await;
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_err()
    );
}

#[tokio::test]
async fn startup_rollback_and_stale_cleanup_cannot_remove_a_replacement_registration() {
    let fixture = Fixture::new().await;
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    let old = router
        .register_owner("owner".into(), fixture.runtime.clone())
        .unwrap();
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_err()
    );
    router.rollback_owner("owner", &old);
    let current = router
        .register_owner("owner".into(), fixture.runtime.clone())
        .unwrap();
    fixture.runtime.bind_owner(
        "owner".into(),
        Arc::new(Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Reject,
        }),
    );
    router.refresh().await;
    router.rollback_owner("owner", &old);
    assert!(!router.withdraw_registration("owner", &old));
    router.unbind_registration("owner", &old).await;
    assert!(fixture.runtime.owners.read().contains_key("owner"));
    let backend = LocalTerminalBackend::new_with_sandbox_launch(router.clone());
    let result = backend
        .run(fixture.request("replacement-still-live", "printf replacement".into()))
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
    assert!(result.combined_output.contains("replacement"));
    backend.cancel();
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_err()
    );
    router.rollback_owner("owner", &current);
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_ok()
    );
}

#[tokio::test]
async fn owner_tombstone_survives_cancelled_async_cleanup_and_prevents_replacement() {
    let fixture = Fixture::new().await;
    let router = CommandSandboxRouter::new(fixture.runtime.clone());
    router
        .register_owner("owner".into(), fixture.runtime.clone())
        .unwrap();
    let registration = router
        .withdraw_owner_for("owner", &fixture.runtime)
        .unwrap();
    let store = fixture.runtime.store.lock().await;
    let mut cleanup = Box::pin(router.unbind_registration("owner", &registration));
    assert!(
        tokio::time::timeout(Duration::from_millis(10), &mut cleanup)
            .await
            .is_err()
    );
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_err()
    );
    drop(cleanup);
    drop(store);
    tokio::join!(
        router.unbind_registration("owner", &registration),
        router.unbind_registration("owner", &registration)
    );
    router
        .register_owner("owner".into(), fixture.runtime.clone())
        .unwrap();
    router.unbind_registration("owner", &registration).await;
    assert!(
        router
            .register_owner("owner".into(), fixture.runtime.clone())
            .is_err()
    );
}

#[tokio::test]
async fn read_denied_secret_cannot_escape_through_an_existing_read_only_hard_link() {
    let fixture = Fixture::new().await;
    let secret_store = fixture.temp.path().join("home/.ssh");
    let aliases = fixture.temp.path().join("read-only-aliases");
    std::fs::create_dir(&secret_store).unwrap();
    std::fs::create_dir(&aliases).unwrap();
    let secret = secret_store.join("fixture-private-key");
    let alias = aliases.join("unclassified-name");
    std::fs::write(&secret, "sandbox-secret-fixture").unwrap();
    std::fs::hard_link(&secret, &alias).unwrap();
    let backend = LocalTerminalBackend::new_with_sandbox_launch(fixture.runtime.clone());
    let result = backend
        .run(fixture.request("secret-hard-link", format!("/bin/cat {}", quote(&alias))))
        .await;
    if let Ok(result) = result {
        assert_ne!(
            result.exit_code,
            Some(0),
            "a read-only hard-link alias must not expose a denied secret: {}",
            result.combined_output
        );
        assert!(!result.combined_output.contains("sandbox-secret-fixture"));
    }
    backend.cancel();
}

/*
Purpose: Verify that a task cwd cannot expand its confined parent's authority.
Input: A parent boundary, a model path outside it, and a host-allocated worktree.
Output: Outside paths refuse startup. Allowed subdirectories and registered worktrees execute inside their own boundaries.
*/
#[tokio::test]
async fn task_cwd_stays_inside_parent_unless_the_host_registered_a_worktree() {
    let fixture = Fixture::new().await;
    let model_cwd = fixture.temp.path().join("model-selected-cwd");
    let allowed_subdir = fixture.runtime.workspace_root().join("allowed-subdir");
    let host_worktree = fixture.temp.path().join("host-allocated-worktree");
    for path in [&model_cwd, &allowed_subdir, &host_worktree] {
        std::fs::create_dir(path).unwrap();
    }
    assert!(fixture.runtime.tmp_dirs.is_empty());
    assert!(
        fixture
            .runtime
            .authorize_child_workspace(&model_cwd, None)
            .is_err()
    );
    assert!(
        fixture
            .runtime
            .open_child_for_registered_worktree(&model_cwd, None)
            .await
            .is_err()
    );
    let alias = fixture.runtime.workspace_root().join("outside-alias");
    std::os::unix::fs::symlink(&model_cwd, &alias).unwrap();
    assert!(
        fixture
            .runtime
            .authorize_child_workspace(&alias, None)
            .is_err()
    );
    assert!(
        fixture
            .runtime
            .authorize_child_workspace(&allowed_subdir, Some(&host_worktree))
            .is_err()
    );
    for (cwd, registered) in [
        (&allowed_subdir, None),
        (&host_worktree, Some(host_worktree.as_path())),
    ] {
        let runtime = fixture
            .runtime
            .open_child_for_registered_worktree(cwd, registered)
            .await
            .unwrap();
        assert_eq!(
            runtime.workspace_root(),
            xai_grok_sandbox::command::canonical_path(cwd)
        );
        let answers = Arc::new(Answers {
            calls: AtomicUsize::new(0),
            answer: SandboxPermissionDecision::Reject,
        });
        runtime.bind_owner("owner".into(), answers.clone());
        runtime.refresh().await;
        let backend = LocalTerminalBackend::new_with_sandbox_launch(runtime);
        let target = cwd.join("created-by-task");
        let mut request = fixture.request(
            "task-cwd-scope",
            format!("/usr/bin/touch {}", quote(&target)),
        );
        request.working_directory = cwd.to_owned();
        let result = backend.run(request).await.unwrap();
        assert_eq!(result.exit_code, Some(0), "{}", result.combined_output);
        assert!(target.exists());
        assert_eq!(answers.calls.load(Ordering::SeqCst), 0);
        backend.cancel();
    }
}
