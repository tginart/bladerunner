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
