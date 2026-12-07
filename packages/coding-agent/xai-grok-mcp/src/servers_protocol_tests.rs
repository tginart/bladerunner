/*
Purpose: These fixtures test modern discovery, legacy fallback, and elicitation across real HTTP requests.
Input: Synthetic MCP servers and in-memory user responses.
Output: Negotiated sessions, preserved state, and bounded tool-call behavior.
Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
*/
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy)]
enum CallToolBehavior {
    ErrorThenOk {
        code: i32,
    },
    AlwaysError {
        code: i32,
    },
    HangThenOk {
        hang_ms: u64,
    },
    /// SEP-2322: first `tools/call` returns `input_required` with a form
    /// elicitation and a `requestState`; the retry completes.
    FormElicitThenOk,
    FormElicitLoop,
    /// SEP-2322 + transport recovery: round 0 returns `input_required`, the
    /// retry fails with a recoverable JSON-RPC error, and the post-recovery
    /// retry completes.
    FormElicitThenErrorThenOk,
    /// SEP-2322 URL mode: round 0 returns a URL elicitation + `requestState`,
    /// round 1 returns a `requestState`-only `input_required` (out-of-band
    /// interaction still pending), round 2 completes.
    UrlElicitThenStateOnlyThenOk,
    /// Structured-first: summary in `content`, payload in `structuredContent`.
    StructuredOk,
    /// A stateless 2026-07-28 server (C# SDK default): answers `initialize`, but each POST is a
    /// fresh instance, so `tools/call` fails with `code` unless `_meta` carries the elicitation
    /// capability. Real servers send -32021 (missing capability) or -32022 (unsupported version).
    RequiresPerRequestCapabilities {
        code: i32,
    },
}

#[derive(Clone)]
struct FakeMcpHandles {
    inits: Arc<AtomicUsize>,
    discovers: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    init_version: Arc<parking_lot::Mutex<Option<String>>>,
    init_user_agents: Arc<parking_lot::Mutex<Vec<String>>>,
    /// `capabilities` object from the last `initialize` request.
    init_capabilities: Arc<parking_lot::Mutex<Option<serde_json::Value>>>,
    /// Raw `tools/call` request bodies, for asserting MRTR retry wire shapes.
    call_bodies: Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
    /// `MCP-Protocol-Version` header of each `tools/call`, parallel to `call_bodies`.
    call_version_headers: Arc<parking_lot::Mutex<Vec<Vec<String>>>>,
    /// When set, replaces `FakeMcpOptions::discover` for later probes, so a test can turn a
    /// legacy server modern between a handshake and a recovery.
    discover_override: Arc<parking_lot::Mutex<Option<DiscoverBehavior>>>,
    /// `Authorization` header of every POST, in arrival order.
    authorizations: Arc<parking_lot::Mutex<Vec<String>>>,
}

fn header_values(
    headers: &axum::http::HeaderMap,
    name: axum::http::header::HeaderName,
) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .collect()
}

/// How the fake reacts to the SEP-2575 `server/discover` probe.
#[derive(Clone, Copy, Default)]
enum DiscoverBehavior {
    /// JSON-RPC method-not-found — the typical legacy SDK reaction.
    #[default]
    MethodNotFound,
    /// A modern server: discover succeeds with 2026-07-28.
    Modern,
    /// Legacy middleware that 500s the probe with a non-JSON body — one of the
    /// malformed shapes that must still fall back to `initialize`.
    NonJsonServerError,
}

#[derive(Clone, Default)]
struct FakeMcpOptions {
    discover: DiscoverBehavior,
    /// When set, `initialize` is rejected with an "Unauthorized" JSON-RPC
    /// error, for asserting that fallback errors keep their auth classification.
    init_unauthorized: bool,
    /// When set, `tools/list` never answers: the server connects, then stalls.
    list_tools_hangs: bool,
    hold_initialize: Option<Arc<tokio::sync::Notify>>,
}

#[derive(Clone)]
struct FakeMcpState {
    behavior: CallToolBehavior,
    options: FakeMcpOptions,
    handles: FakeMcpHandles,
}

async fn fake_handle_post(
    axum::extract::State(state): axum::extract::State<FakeMcpState>,
    headers: axum::http::HeaderMap,
    axum::Json(req): axum::Json<serde_json::Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    state
        .handles
        .authorizations
        .lock()
        .extend(header_values(&headers, axum::http::header::AUTHORIZATION));
    let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let params = req.get("params");
    let ok = || {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id.clone(),
            "result": {"content": [{"type": "text", "text": "ok"}], "isError": false},
        })
    };
    let err = |code: i32, msg: String| {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": id.clone(),
            "error": {"code": code, "message": msg},
        })
    };
    match req.get("method").and_then(|m| m.as_str()) {
        Some("initialize") => {
            if let Some(release) = &state.options.hold_initialize {
                let notified = release.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                state.handles.inits.fetch_add(1, Ordering::Relaxed);
                notified.await;
            } else {
                state.handles.inits.fetch_add(1, Ordering::Relaxed);
            }
            *state.handles.init_version.lock() = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            *state.handles.init_capabilities.lock() =
                params.and_then(|p| p.get("capabilities")).cloned();
            state
                .handles
                .init_user_agents
                .lock()
                .extend(header_values(&headers, axum::http::header::USER_AGENT));
            let requested = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            // Version-strict servers (e.g. the C# SDK 2.x) reject an `initialize`
            // naming a post-handshake revision instead of counter-offering.
            // Mimic that so a reintroduced 2026-07-28 pin fails every test here.
            if requested == "2026-07-28" {
                return axum::Json(err(
                    -32602,
                    format!(
                        "Protocol version '{requested}' is not available through the initialize handshake."
                    ),
                ))
                .into_response();
            }
            if state.options.init_unauthorized {
                return axum::Json(err(-32001, "Unauthorized: token expired".to_string()))
                    .into_response();
            }
            let result = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id.clone(),
                "result": {
                    "protocolVersion": params
                        .and_then(|p| p.get("protocolVersion"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    "capabilities": {},
                    "serverInfo": {"name": "fake", "version": "0.0.0"},
                },
            });
            ([("mcp-session-id", "fake-session")], axum::Json(result)).into_response()
        }
        Some("server/discover") => {
            state.handles.discovers.fetch_add(1, Ordering::Relaxed);
            let discover = state
                .handles
                .discover_override
                .lock()
                .unwrap_or(state.options.discover);
            match discover {
                DiscoverBehavior::Modern => axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "result": {
                        "resultType": "complete",
                        "supportedVersions": ["2026-07-28"],
                        "capabilities": {"tools": {}},
                        "ttlMs": 0,
                        "cacheScope": "private",
                        "_meta": {
                            "io.modelcontextprotocol/serverInfo": {"name": "fake", "version": "0.0.0"}
                        },
                    },
                }))
                .into_response(),
                // A legacy server: the SEP-2575 probe reaches JSON-RPC dispatch
                // and gets method-not-found.
                DiscoverBehavior::MethodNotFound => {
                    axum::Json(err(-32601, "Method not found".to_string())).into_response()
                }
                DiscoverBehavior::NonJsonServerError => (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "middleware exploded",
                )
                    .into_response(),
            }
        }
        Some("tools/list") => {
            if state.options.list_tools_hangs {
                std::future::pending::<()>().await;
            }
            axum::Json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": id.clone(),
                "result": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]},
            }))
            .into_response()
        }
        Some("tools/call") => {
            let n = state.handles.calls.fetch_add(1, Ordering::Relaxed);
            state.handles.call_bodies.lock().push(req.clone());
            state
                .handles
                .call_version_headers
                .lock()
                .push(header_values(
                    &headers,
                    axum::http::header::HeaderName::from_static("mcp-protocol-version"),
                ));
            let meta_version = meta_protocol_version(&req);
            // A legacy revision in the reserved `_meta` keys is -32022 on the C# and TypeScript
            // SDKs (this is the C# text), -32600 on Python; a reintroduced legacy-session stamp
            // must fail every legacy test here.
            if let Some(version) = meta_version
                && version < "2026-07-28"
            {
                return axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "error": {
                        "code": -32022,
                        "message": format!(
                            "Protocol version '{version}' requires the initialize handshake and cannot be selected through per-request metadata."
                        ),
                        "data": {"supported": ["2026-07-28"], "requested": version},
                    },
                }))
                .into_response();
            }
            let input_required = |result: serde_json::Value| {
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "result": result,
                })
            };
            match state.behavior {
                CallToolBehavior::ErrorThenOk { code } => {
                    if n == 0 {
                        axum::Json(err(code, "session expired".to_string())).into_response()
                    } else {
                        axum::Json(ok()).into_response()
                    }
                }
                CallToolBehavior::AlwaysError { code } => {
                    axum::Json(err(code, format!("attempt {}", n + 1))).into_response()
                }
                CallToolBehavior::HangThenOk { hang_ms } => {
                    if n == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(hang_ms)).await;
                    }
                    axum::Json(ok()).into_response()
                }
                CallToolBehavior::StructuredOk => axum::Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "result": {
                        "content": [{"type": "text", "text": FOLDERS_SUMMARY}],
                        "structuredContent": folders_payload(),
                    },
                }))
                .into_response(),
                CallToolBehavior::FormElicitThenOk | CallToolBehavior::FormElicitLoop => {
                    if n == 0 || matches!(state.behavior, CallToolBehavior::FormElicitLoop) {
                        axum::Json(input_required(serde_json::json!({
                            "resultType": "input_required",
                            "inputRequests": {
                                "user_email": {
                                    "method": "elicitation/create",
                                    "params": {
                                        "mode": "form",
                                        "message": "Please provide your email",
                                        "requestedSchema": {
                                            "type": "object",
                                            "properties": {
                                                "email": {"type": "string", "format": "email"}
                                            },
                                            "required": ["email"]
                                        }
                                    }
                                }
                            },
                            "requestState": "sealed-round-1",
                        })))
                        .into_response()
                    } else {
                        axum::Json(ok()).into_response()
                    }
                }
                CallToolBehavior::FormElicitThenErrorThenOk => match n {
                    0 => axum::Json(input_required(serde_json::json!({
                        "resultType": "input_required",
                        "inputRequests": {
                            "user_email": {
                                "method": "elicitation/create",
                                "params": {
                                    "mode": "form",
                                    "message": "Please provide your email",
                                    "requestedSchema": {
                                        "type": "object",
                                        "properties": {
                                            "email": {"type": "string", "format": "email"}
                                        },
                                        "required": ["email"]
                                    }
                                }
                            }
                        },
                        "requestState": "sealed-round-1",
                    })))
                    .into_response(),
                    1 => axum::Json(err(-32603, "session expired".to_string())).into_response(),
                    _ => axum::Json(ok()).into_response(),
                },
                CallToolBehavior::UrlElicitThenStateOnlyThenOk => match n {
                    0 => axum::Json(input_required(serde_json::json!({
                        "resultType": "input_required",
                        "inputRequests": {
                            "user_auth": {
                                "method": "elicitation/create",
                                "params": {
                                    "mode": "url",
                                    "message": "Connect your account",
                                    "url": "https://example.com/connect",
                                    "elicitationId": "e-42"
                                }
                            }
                        },
                        "requestState": "sealed-url-1",
                    })))
                    .into_response(),
                    1 => axum::Json(input_required(serde_json::json!({
                        "resultType": "input_required",
                        "requestState": "sealed-url-2",
                    })))
                    .into_response(),
                    _ => axum::Json(ok()).into_response(),
                },
                CallToolBehavior::RequiresPerRequestCapabilities { code } => {
                    let has_elicitation = req
                        .pointer(
                            "/params/_meta/io.modelcontextprotocol~1clientCapabilities/elicitation",
                        )
                        .is_some_and(serde_json::Value::is_object);
                    if meta_version == Some("2026-07-28") && has_elicitation {
                        axum::Json(ok()).into_response()
                    } else {
                        axum::Json(err(code, "per-request client context required".to_string()))
                            .into_response()
                    }
                }
            }
        }
        _ => axum::http::StatusCode::ACCEPTED.into_response(),
    }
}

async fn fake_handle_get() -> axum::response::Response {
    use axum::response::IntoResponse;
    let body =
        axum::body::Body::from_stream(futures::stream::pending::<Result<String, std::io::Error>>());
    (
        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
        .into_response()
}

async fn spawn_test_http_server(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("test server addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

async fn spawn_fake_mcp(behavior: CallToolBehavior) -> (String, FakeMcpHandles) {
    spawn_fake_mcp_with(behavior, FakeMcpOptions::default()).await
}

/// A SEP-2575 modern server: `server/discover` succeeds and `initialize` is
/// never expected on the wire.
async fn spawn_fake_mcp_modern(behavior: CallToolBehavior) -> (String, FakeMcpHandles) {
    spawn_fake_mcp_with(
        behavior,
        FakeMcpOptions {
            discover: DiscoverBehavior::Modern,
            ..Default::default()
        },
    )
    .await
}

async fn spawn_fake_mcp_with(
    behavior: CallToolBehavior,
    options: FakeMcpOptions,
) -> (String, FakeMcpHandles) {
    let handles = FakeMcpHandles {
        inits: Arc::new(AtomicUsize::new(0)),
        discovers: Arc::new(AtomicUsize::new(0)),
        calls: Arc::new(AtomicUsize::new(0)),
        init_version: Arc::new(parking_lot::Mutex::new(None)),
        init_user_agents: Arc::new(parking_lot::Mutex::new(Vec::new())),
        init_capabilities: Arc::new(parking_lot::Mutex::new(None)),
        call_bodies: Arc::new(parking_lot::Mutex::new(Vec::new())),
        call_version_headers: Arc::new(parking_lot::Mutex::new(Vec::new())),
        discover_override: Arc::new(parking_lot::Mutex::new(None)),
        authorizations: Arc::new(parking_lot::Mutex::new(Vec::new())),
    };
    let app = axum::Router::new()
        .route(
            "/mcp",
            axum::routing::get(fake_handle_get).post(fake_handle_post),
        )
        .with_state(FakeMcpState {
            behavior,
            options,
            handles: handles.clone(),
        });
    (spawn_test_http_server(app).await, handles)
}

/// A client whose startup budget exceeds the `server/discover` probe timeout,
/// so the handshake runs the probe phase before any legacy fallback.
fn fake_http_client_probing(url: &str, tool_timeout_sec: u64) -> Arc<McpClient> {
    fake_http_client_with_startup(
        url,
        McpClient::DISCOVER_PROBE_TIMEOUT_SECS + 5,
        tool_timeout_sec,
    )
}

fn fake_http_client_with_startup(
    url: &str,
    startup_timeout_sec: u64,
    tool_timeout_sec: u64,
) -> Arc<McpClient> {
    let overrides = McpClientTimeoutOverrides {
        startup_timeout_sec: Some(startup_timeout_sec),
        tool_timeout_sec: Some(tool_timeout_sec),
        ..Default::default()
    };
    fake_http_client_with_overrides(url, overrides)
}

fn fake_http_client(url: &str, tool_timeout_sec: u64) -> Arc<McpClient> {
    let overrides = McpClientTimeoutOverrides {
        startup_timeout_sec: Some(5),
        tool_timeout_sec: Some(tool_timeout_sec),
        ..Default::default()
    };
    fake_http_client_with_overrides(url, overrides)
}

fn fake_http_client_with_overrides(
    url: &str,
    overrides: McpClientTimeoutOverrides,
) -> Arc<McpClient> {
    Arc::new(McpClient::new_http(
        "fake".to_string(),
        HttpConfig {
            url: url.to_string(),
            headers: vec![],
            bearer_token_file: None,
        },
        Some(&overrides),
        None,
    ))
}

fn fake_echo_tool() -> McpErasedTool {
    McpErasedTool {
        tool: McpTool::new(
            "echo".to_string(),
            "echo desc".to_string(),
            "fake".to_string(),
            Arc::new(Mutex::new(McpState::new(vec![]))),
            serde_json::json!({"type": "object"}),
            None,
        ),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn overlapping_ensure_initialized_sends_one_initialize() {
    let release = Arc::new(tokio::sync::Notify::new());
    let (url, handles) = spawn_fake_mcp_with(
        CallToolBehavior::HangThenOk { hang_ms: 0 },
        FakeMcpOptions {
            hold_initialize: Some(Arc::clone(&release)),
            ..FakeMcpOptions::default()
        },
    )
    .await;
    let client = fake_http_client(&url, 5);
    let entered = Arc::new(AtomicUsize::new(0));
    let first_client = Arc::clone(&client);
    let second_client = Arc::clone(&client);
    let first_entered = Arc::clone(&entered);
    let second_entered = Arc::clone(&entered);
    let first = tokio::spawn(async move {
        first_entered.fetch_add(1, Ordering::Relaxed);
        first_client.ensure_initialized().await
    });
    let second = tokio::spawn(async move {
        second_entered.fetch_add(1, Ordering::Relaxed);
        second_client.ensure_initialized().await
    });
    let inits = Arc::clone(&handles.inits);
    let releaser = tokio::spawn(async move {
        loop {
            if entered.load(Ordering::Relaxed) == 2 && inits.load(Ordering::Relaxed) >= 1 {
                for _ in 0..64 {
                    tokio::task::yield_now().await;
                }
                release.notify_waiters();
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    let first = first.await.expect("first task");
    let second = second.await.expect("second task");
    releaser.await.expect("releaser");
    assert_eq!(1, handles.inits.load(Ordering::Relaxed));
    first.expect("first handshake");
    second.expect("second handshake");
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_falls_back_to_initialize_era_version_on_legacy_server() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::AlwaysError { code: -32603 }).await;
    let client = fake_http_client_probing(&url, 5);

    client.ensure_initialized().await.expect("handshake");

    assert_eq!(
        handles.discovers.load(Ordering::Relaxed),
        1,
        "startup must probe server/discover once"
    );
    assert_eq!(
        handles.inits.load(Ordering::Relaxed),
        1,
        "legacy classification must fall back to one initialize"
    );
    assert_eq!(
        handles.init_version.lock().as_deref(),
        Some("2025-11-25"),
        "the fallback initialize must name the newest initialize-era protocolVersion"
    );
}

#[test]
fn handshake_budget_covers_the_probe_phase() {
    let url = "http://127.0.0.1:1/mcp";
    assert_eq!(
        fake_http_client_with_startup(url, 5, 5).handshake_budget_secs(),
        10
    );
    let long = McpClient::DISCOVER_PROBE_TIMEOUT_SECS + 5;
    assert_eq!(
        fake_http_client_with_startup(url, long, 5).handshake_budget_secs(),
        long + McpClient::DISCOVER_PROBE_TIMEOUT_SECS
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn short_startup_budget_still_negotiates_modern_servers() {
    let (url, handles) = spawn_fake_mcp_modern(CallToolBehavior::HangThenOk { hang_ms: 0 }).await;
    let client = fake_http_client(&url, 5);

    client.ensure_initialized().await.expect("handshake");

    assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
    assert_eq!(
        handles.inits.load(Ordering::Relaxed),
        0,
        "a short-budget client must still reach the modern session"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn short_startup_budget_probes_then_falls_back_to_initialize() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::AlwaysError { code: -32603 }).await;
    let client = fake_http_client(&url, 5);

    client.ensure_initialized().await.expect("handshake");

    assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
    assert_eq!(handles.inits.load(Ordering::Relaxed), 1);
    assert_eq!(
        handles.init_version.lock().as_deref(),
        Some("2025-11-25"),
        "the fallback initialize must name the newest initialize-era protocolVersion"
    );
}

/*
Purpose: This test preserves OAuth tokens across modern discovery and legacy fallback.
Input: Synthetic HTTP servers and a usable credential without metadata or a refresh token.
Output: Both negotiated sessions keep the bearer and the attempted-token snapshot.
*/
#[tokio::test(flavor = "multi_thread")]
async fn oauth_handshake_preserves_discovery_fallback_and_token_snapshot() {
    use rmcp::transport::auth::{AuthorizationManager, CredentialStore, InMemoryCredentialStore};

    for modern in [false, true] {
        let (url, handles) = spawn_fake_mcp_with(
            CallToolBehavior::HangThenOk { hang_ms: 0 },
            FakeMcpOptions {
                discover: if modern {
                    DiscoverBehavior::Modern
                } else {
                    DiscoverBehavior::MethodNotFound
                },
                ..Default::default()
            },
        )
        .await;
        let store = InMemoryCredentialStore::new();
        store
            .save(
                serde_json::from_value(serde_json::json!({
                    "client_id": "fixture-client",
                    "token_response": {"access_token": "fixture-token", "token_type": "bearer"},
                    "granted_scopes": []
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let mut manager = AuthorizationManager::new(url.as_str()).await.unwrap();
        manager.set_credential_store(store);
        let client = McpClient::new_http_auth(
            "fixture".into(),
            HttpConfig {
                url,
                headers: vec![],
                bearer_token_file: None,
            },
            Arc::new(tokio::sync::Mutex::new(manager)),
            None,
            Some(&McpClientTimeoutOverrides {
                startup_timeout_sec: Some(1),
                ..Default::default()
            }),
            None,
        );
        client.ensure_initialized().await.expect("OAuth handshake");
        assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
        assert_eq!(handles.inits.load(Ordering::Relaxed), usize::from(!modern));
        let authorizations = handles.authorizations.lock().clone();
        assert!(!authorizations.is_empty());
        assert!(
            authorizations
                .iter()
                .all(|header| header == "Bearer fixture-token")
        );
        assert_eq!(
            *client.attempted_access_token.lock(),
            Some(Some("fixture-token".into()))
        );
        client.shutdown().await;
    }
}

/*
Purpose: This test includes a blocked credential read in the complete OAuth handshake deadline.
Input: A credential store that never completes its read and a one-second phase budget.
Output: The handshake returns its typed timeout within the combined two-second budget.
*/
#[tokio::test]
async fn oauth_handshake_budget_includes_the_attempted_token_snapshot() {
    use rmcp::transport::auth::{
        AuthError, AuthorizationManager, CredentialStore, StoredCredentials,
    };

    struct BlockedCredentials;
    #[async_trait::async_trait]
    impl CredentialStore for BlockedCredentials {
        async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
            std::future::pending().await
        }
        async fn save(&self, _credentials: StoredCredentials) -> Result<(), AuthError> {
            panic!("the snapshot must not save credentials");
        }
        async fn clear(&self) -> Result<(), AuthError> {
            panic!("the snapshot must not clear credentials");
        }
    }
    let config = HttpConfig {
        url: "http://127.0.0.1:1/mcp".into(),
        headers: vec![],
        bearer_token_file: None,
    };
    let mut manager = AuthorizationManager::new(config.url.as_str())
        .await
        .unwrap();
    manager.set_credential_store(BlockedCredentials);
    let manager = Arc::new(tokio::sync::Mutex::new(manager));
    let client = McpClient::new_http_auth(
        "fixture".into(),
        config.clone(),
        manager.clone(),
        None,
        Some(&McpClientTimeoutOverrides {
            startup_timeout_sec: Some(1),
            ..Default::default()
        }),
        None,
    );
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.try_handshake(PendingTransport::HttpAuth {
            config,
            auth_manager: manager,
        }),
    )
    .await
    .expect("the inner handshake budget must fire first");
    assert!(matches!(result, Err(McpError::Timeout { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn junk_discover_response_still_handshakes_via_initialize() {
    let (url, handles) = spawn_fake_mcp_with(
        CallToolBehavior::AlwaysError { code: -32603 },
        FakeMcpOptions {
            discover: DiscoverBehavior::NonJsonServerError,
            ..Default::default()
        },
    )
    .await;
    let client = fake_http_client_probing(&url, 5);

    client.ensure_initialized().await.expect("handshake");

    assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
    assert_eq!(
        handles.inits.load(Ordering::Relaxed),
        1,
        "a malformed probe reaction must still reach the initialize fallback"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_fallback_surfaces_the_initialize_error_for_classification() {
    let (url, handles) = spawn_fake_mcp_with(
        CallToolBehavior::AlwaysError { code: -32603 },
        FakeMcpOptions {
            init_unauthorized: true,
            ..Default::default()
        },
    )
    .await;
    let client = fake_http_client_probing(&url, 5);

    let err = client
        .ensure_initialized()
        .await
        .expect_err("initialize is rejected");

    assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
    assert_eq!(handles.inits.load(Ordering::Relaxed), 1);
    assert!(
        err.is_auth_rejection(),
        "the initialize rejection must keep its auth classification: {err}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("Unauthorized"),
        "the initialize error text must surface to the user: {msg}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn handshake_negotiates_modern_discover_without_initialize() {
    let (url, handles) = spawn_fake_mcp_modern(CallToolBehavior::HangThenOk { hang_ms: 0 }).await;
    let client = fake_http_client_probing(&url, 5);
    client.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));

    client.ensure_initialized().await.expect("handshake");

    assert_eq!(
        handles.discovers.load(Ordering::Relaxed),
        1,
        "startup must negotiate via server/discover"
    );
    assert_eq!(
        handles.inits.load(Ordering::Relaxed),
        0,
        "a modern server must never receive initialize"
    );

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = tool
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tools/call succeeds over the modern session");
    assert!(!out.is_error.unwrap_or(false));
    let bodies = handles.call_bodies.lock().clone();
    assert!(!bodies.is_empty(), "tools/call must reach the server");
    assert_eq!(
        bodies
            .first()
            .and_then(|b| b.get("params"))
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get("io.modelcontextprotocol/protocolVersion"))
            .and_then(|v| v.as_str()),
        Some("2026-07-28"),
        "modern-era requests must carry the negotiated protocolVersion in _meta: {:?}",
        bodies.first()
    );
    assert!(
        bodies
            .first()
            .and_then(|body| body.pointer(
                "/params/_meta/io.modelcontextprotocol~1clientCapabilities/elicitation/form"
            ))
            .is_some_and(serde_json::Value::is_object),
        "modern-era requests carry the elicitation capability rmcp stamps: {:?}",
        bodies.first()
    );
    assert_eq!(
        handles.call_version_headers.lock().first(),
        Some(&vec!["2026-07-28".to_owned()]),
        "the header must name the negotiated modern version"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_tools_call_never_carries_reserved_meta_keys() {
    for bridged in [true, false] {
        let (url, handles) = spawn_fake_mcp(CallToolBehavior::HangThenOk { hang_ms: 0 }).await;
        let client = fake_http_client(&url, 5);
        if bridged {
            client.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));
        }

        let tool = fake_echo_tool();
        let ew = xai_file_utils::events::EventWriter::noop();
        let mut reconnect = false;
        let mut is_timeout = false;
        tool.try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tools/call succeeds over the legacy session");

        assert_eq!(handles.init_version.lock().as_deref(), Some("2025-11-25"));
        assert!(!reconnect, "bridged={bridged}: no recovery on a clean call");
        let bodies = handles.call_bodies.lock().clone();
        assert_eq!(
            bodies.iter().map(reserved_meta_keys).collect::<Vec<_>>(),
            vec![Vec::<String>::new()],
            "bridged={bridged}: legacy session must not stamp client context: {bodies:?}"
        );
        assert_eq!(
            handles.call_version_headers.lock().clone(),
            vec![vec!["2025-11-25".to_owned()]]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_session_rejected_by_modern_server_upgrades_via_recovery() {
    for code in [-32021, -32022] {
        let (url, handles) =
            spawn_fake_mcp(CallToolBehavior::RequiresPerRequestCapabilities { code }).await;
        let client = fake_http_client(&url, 5);
        client.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));
        client.ensure_initialized().await.expect("legacy handshake");
        assert_eq!(handles.discovers.load(Ordering::Relaxed), 1);
        assert_eq!(handles.init_version.lock().as_deref(), Some("2025-11-25"));
        *handles.discover_override.lock() = Some(DiscoverBehavior::Modern);

        let tool = fake_echo_tool();
        let ew = xai_file_utils::events::EventWriter::noop();
        let mut reconnect = false;
        let mut is_timeout = false;
        let out = tool
            .try_call_tool(
                &client,
                &serde_json::json!({}),
                &mut reconnect,
                &mut is_timeout,
                &ew,
            )
            .await
            .unwrap_or_else(|e| panic!("code {code}: tools/call succeeds after upgrading: {e}"));

        assert!(!out.is_error.unwrap_or(false));
        assert!(
            reconnect,
            "code {code}: the rejection must trigger recovery"
        );
        assert_eq!(handles.discovers.load(Ordering::Relaxed), 2);
        assert_eq!(
            handles.inits.load(Ordering::Relaxed),
            1,
            "code {code}: the recovery handshake must not fall back to initialize again"
        );
        let bodies = handles.call_bodies.lock().clone();
        assert_eq!(
            bodies.iter().map(meta_protocol_version).collect::<Vec<_>>(),
            vec![None, Some("2026-07-28")],
            "code {code}: one bare legacy call, then one upgraded call: {bodies:?}"
        );
        assert!(
            bodies
                .first()
                .is_some_and(|b| reserved_meta_keys(b).is_empty()),
            "code {code}: the legacy call stays bare: {bodies:?}"
        );
        assert!(
            bodies
                .get(1)
                .and_then(|b| b.pointer(
                    "/params/_meta/io.modelcontextprotocol~1clientCapabilities/elicitation"
                ))
                .is_some_and(serde_json::Value::is_object),
            "code {code}: the upgraded call carries the rmcp-stamped elicitation capability: {bodies:?}"
        );
        assert_eq!(
            handles.call_version_headers.lock().clone(),
            vec![vec!["2025-11-25".to_owned()], vec!["2026-07-28".to_owned()]]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn modern_server_requiring_per_request_capabilities_works_first_try() {
    let (url, handles) =
        spawn_fake_mcp_modern(CallToolBehavior::RequiresPerRequestCapabilities { code: -32021 })
            .await;
    let client = fake_http_client(&url, 5);
    client.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    tool.try_call_tool(
        &client,
        &serde_json::json!({}),
        &mut reconnect,
        &mut is_timeout,
        &ew,
    )
    .await
    .expect("tools/call succeeds over the modern session");

    assert!(!reconnect);
    assert_eq!(handles.inits.load(Ordering::Relaxed), 0);
    assert_eq!(handles.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_onto_modern_session_adopts_modern_client_context() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::ErrorThenOk { code: -32603 }).await;
    let client = fake_http_client_probing(&url, 5);
    client.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));
    client.ensure_initialized().await.expect("legacy handshake");
    assert_eq!(handles.init_version.lock().as_deref(), Some("2025-11-25"));
    *handles.discover_override.lock() = Some(DiscoverBehavior::Modern);

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    tool.try_call_tool(
        &client,
        &serde_json::json!({}),
        &mut reconnect,
        &mut is_timeout,
        &ew,
    )
    .await
    .expect("tools/call succeeds after recovery");

    assert!(reconnect, "the first call's error must trigger recovery");
    assert_eq!(handles.inits.load(Ordering::Relaxed), 1);
    let bodies = handles.call_bodies.lock().clone();
    let reserved: Vec<Vec<String>> = bodies.iter().map(reserved_meta_keys).collect();
    assert_eq!(
        reserved,
        vec![
            vec![],
            vec![
                "io.modelcontextprotocol/clientCapabilities".to_owned(),
                "io.modelcontextprotocol/clientInfo".to_owned(),
                "io.modelcontextprotocol/protocolVersion".to_owned(),
            ],
        ],
        "the legacy call stays bare; the recovered retry carries the modern envelope: {bodies:?}"
    );
    assert_eq!(
        bodies.iter().map(meta_protocol_version).collect::<Vec<_>>(),
        vec![None, Some("2026-07-28")],
        "the recovered retry must carry the modern session's version: {bodies:?}"
    );
    assert_eq!(
        handles.call_version_headers.lock().clone(),
        vec![vec!["2025-11-25".to_owned()], vec!["2026-07-28".to_owned()]]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_connect_failure_surfaces_instead_of_legacy_fallback() {
    // A port that just stopped listening: connection refused at connect phase.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    drop(listener);

    let client = fake_http_client_probing(&url, 5);
    let config = HttpConfig {
        url: url.clone(),
        headers: vec![],
        bearer_token_file: None,
    };
    let http_client = McpClient::build_http_client(
        &config,
        "fake",
        crate::mcp_http_client::WarnBudget::default(),
    )
    .expect("client builds");
    let transport = StreamableHttpClientTransport::with_client(
        http_client,
        StreamableHttpClientTransportConfig::with_uri(url.as_str()),
    );

    let err = match client.probe_modern(transport).await {
        Err(err) => err,
        Ok(ProbeVerdict::Modern(_)) => panic!("no server is listening"),
        Ok(ProbeVerdict::Legacy { probe_error }) => {
            panic!("connect failures must not become a legacy verdict: {probe_error}")
        }
    };
    assert!(
        err.is_connect_failure(),
        "the surfaced error must classify as a connect failure: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mrtr_declined_elicitation_is_noted_ahead_of_the_call_result() {
    use crate::elicitation::{ElicitationRefusal, decline_result, refusal_note};
    use rmcp::model::ContentBlock;
    let (url, _handles) = spawn_fake_mcp(CallToolBehavior::FormElicitThenOk).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));

    let decline = tokio::spawn(async move {
        let job = inbox
            .recv()
            .await
            .expect("elicitation job reaches the inbox");
        let _ = job.response_tx.send(decline_result());
    });
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = fake_echo_tool()
        .try_call_tool(
            &client,
            &serde_json::json!({"q": 1}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tool call completes after the MRTR round");
    decline.await.unwrap();

    assert_eq!(
        vec![
            ContentBlock::text(refusal_note("fake", ElicitationRefusal::Declined)),
            ContentBlock::text("ok"),
        ],
        out.content
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn try_call_tool_mrtr_form_elicitation_round_trip() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::FormElicitThenOk).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));

    let answer = tokio::spawn(async move {
        let job = inbox
            .recv()
            .await
            .expect("elicitation job reaches the inbox");
        assert_eq!(job.server_name, "fake");
        assert_eq!(job.fields.message, "Please provide your email");
        assert!(
            matches!(
                job.fields.mode,
                xai_grok_tools::mcp_elicitation::McpElicitModeFields::Form {
                    requested_schema: Some(_)
                }
            ),
            "form schema must survive the bridge"
        );
        let _ = job.response_tx.send(crate::elicitation::accept_result(Some(
            serde_json::json!({"email": "user@example.com"}),
        )));
    });

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = tool
        .try_call_tool(
            &client,
            &serde_json::json!({"q": 1}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tool call completes after the MRTR round");
    answer.await.unwrap();

    assert!(!out.is_error.unwrap_or(false));
    assert!(!reconnect, "MRTR rounds are not transport recovery");
    assert!(!is_timeout);
    assert_eq!(
        handles.calls.load(Ordering::Relaxed),
        2,
        "initial call + one retry"
    );

    let bodies = handles.call_bodies.lock().clone();
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        handles.init_version.lock().as_deref(),
        Some("2025-11-25"),
        "the legacy fallback must offer the newest initialize-era protocolVersion"
    );
    let init_caps = handles
        .init_capabilities
        .lock()
        .clone()
        .expect("initialize captured");
    assert!(
        init_caps
            .get("elicitation")
            .and_then(|e| e.get("form"))
            .is_some_and(|f| f.is_object())
            && init_caps
                .get("elicitation")
                .and_then(|e| e.get("url"))
                .is_some_and(|u| u.is_object()),
        "initialize must declare form+url elicitation: {init_caps}"
    );
    for body in &bodies {
        assert!(
            reserved_meta_keys(body).is_empty(),
            "legacy-session rounds carry no reserved _meta keys: {body}"
        );
    }
    assert!(
        bodies
            .first()
            .and_then(|b| b.get("params"))
            .and_then(|p| p.get("requestState"))
            .is_none(),
        "fresh call must not carry requestState"
    );
    let Some(retry) = bodies.get(1).and_then(|b| b.get("params")) else {
        panic!("expected retry params: {bodies:?}");
    };
    assert_eq!(
        retry.get("requestState").and_then(|v| v.as_str()),
        Some("sealed-round-1"),
        "requestState must be echoed verbatim"
    );
    assert_eq!(
        retry
            .get("inputResponses")
            .and_then(|r| r.get("user_email"))
            .and_then(|e| e.get("action"))
            .and_then(|a| a.as_str()),
        Some("accept")
    );
    assert_eq!(
        retry
            .get("inputResponses")
            .and_then(|r| r.get("user_email"))
            .and_then(|e| e.get("content"))
            .and_then(|c| c.get("email"))
            .and_then(|e| e.as_str()),
        Some("user@example.com")
    );
    assert_eq!(
        retry
            .get("arguments")
            .and_then(|a| a.get("q"))
            .and_then(|q| q.as_i64()),
        Some(1),
        "retry must re-send the original arguments"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mrtr_declined_elicitation_is_noted_after_transport_recovery() {
    use crate::elicitation::{ElicitationRefusal, decline_result, refusal_note};
    use rmcp::model::ContentBlock;
    let (url, _handles) = spawn_fake_mcp(CallToolBehavior::FormElicitThenErrorThenOk).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));

    let decline = tokio::spawn(async move {
        let job = inbox
            .recv()
            .await
            .expect("elicitation job reaches the inbox");
        let _ = job.response_tx.send(decline_result());
    });
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = fake_echo_tool()
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tool call completes after recovery");
    decline.await.unwrap();

    assert!(reconnect, "the failed retry must trigger recovery");
    assert_eq!(
        vec![
            ContentBlock::text(refusal_note("fake", ElicitationRefusal::Declined)),
            ContentBlock::text("ok"),
        ],
        out.content
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn try_call_tool_mrtr_round_survives_transport_recovery() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::FormElicitThenErrorThenOk).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));

    let answer = tokio::spawn(async move {
        let job = inbox
            .recv()
            .await
            .expect("elicitation job reaches the inbox");
        let _ = job.response_tx.send(crate::elicitation::accept_result(Some(
            serde_json::json!({"email": "user@example.com"}),
        )));
    });

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = tool
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tool call completes after recovery");
    answer.await.unwrap();

    assert!(!out.is_error.unwrap_or(false));
    assert!(reconnect, "the failed retry must trigger recovery");
    assert!(!is_timeout);
    assert_eq!(
        handles.calls.load(Ordering::Relaxed),
        3,
        "initial call + failed retry + recovered retry"
    );
    assert_eq!(
        handles.inits.load(Ordering::Relaxed),
        2,
        "initial handshake + one recovery re-init"
    );
    let bodies = handles.call_bodies.lock().clone();
    let Some(recovered_retry) = bodies.get(2).and_then(|b| b.get("params")) else {
        panic!("expected recovered retry params: {bodies:?}");
    };
    assert_eq!(
        recovered_retry.get("requestState").and_then(|v| v.as_str()),
        Some("sealed-round-1"),
        "the recovered retry must still echo requestState"
    );
    assert_eq!(
        recovered_retry
            .get("inputResponses")
            .and_then(|r| r.get("user_email"))
            .and_then(|e| e.get("action"))
            .and_then(|a| a.as_str()),
        Some("accept")
    );
    assert!(
        bodies
            .get(2)
            .is_some_and(|b| reserved_meta_keys(b).is_empty()),
        "the retry on the re-initialized legacy session stays bare: {recovered_retry}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn try_call_tool_mrtr_url_elicitation_with_state_only_round() {
    let (url, handles) = spawn_fake_mcp(CallToolBehavior::UrlElicitThenStateOnlyThenOk).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));

    let answer = tokio::spawn(async move {
        let job = inbox
            .recv()
            .await
            .expect("elicitation job reaches the inbox");
        let xai_grok_tools::mcp_elicitation::McpElicitModeFields::Url {
            url,
            elicitation_id,
        } = &job.fields.mode
        else {
            panic!("expected url mode, got {:?}", job.fields.mode);
        };
        assert_eq!(url, "https://example.com/connect");
        assert_eq!(elicitation_id, "e-42");
        // URL-mode accept means "user consented to open the URL"; no content.
        let _ = job
            .response_tx
            .send(crate::elicitation::accept_result(None));
    });

    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();
    let mut reconnect = false;
    let mut is_timeout = false;
    let out = tool
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("tool call completes after the pending round resolves");
    answer.await.unwrap();

    assert!(!out.is_error.unwrap_or(false));
    assert_eq!(
        handles.calls.load(Ordering::Relaxed),
        3,
        "initial call + consent retry + state-only retry"
    );

    let bodies = handles.call_bodies.lock().clone();
    let Some(consent_retry) = bodies.get(1).and_then(|b| b.get("params")) else {
        panic!("expected consent retry params: {bodies:?}");
    };
    assert_eq!(
        consent_retry.get("requestState").and_then(|v| v.as_str()),
        Some("sealed-url-1")
    );
    assert_eq!(
        consent_retry
            .get("inputResponses")
            .and_then(|r| r.get("user_auth"))
            .and_then(|e| e.get("action"))
            .and_then(|a| a.as_str()),
        Some("accept")
    );
    assert!(
        consent_retry
            .get("inputResponses")
            .and_then(|r| r.get("user_auth"))
            .and_then(|e| e.get("content"))
            .is_none_or(|c| c.is_null()),
        "url-mode accept carries no content"
    );
    let Some(state_only_retry) = bodies.get(2).and_then(|b| b.get("params")) else {
        panic!("expected state-only retry params: {bodies:?}");
    };
    assert_eq!(
        state_only_retry
            .get("requestState")
            .and_then(|v| v.as_str()),
        Some("sealed-url-2")
    );
    assert!(
        state_only_retry.get("inputResponses").is_none(),
        "state-only rounds retry without inputResponses"
    );
}

#[test]
fn make_client_info_advertises_form_and_url_elicitation() {
    let info = McpClient::make_client_info("test-srv", /* advertise_elicitation */ true);
    let elicitation = info
        .capabilities
        .elicitation
        .as_ref()
        .expect("elicitation capability advertised");
    assert!(
        elicitation.form.is_some(),
        "form elicitation must be advertised"
    );
    assert!(
        elicitation.url.is_some(),
        "url elicitation must be advertised"
    );
    assert_eq!(
        elicitation.form.as_ref().and_then(|f| f.schema_validation),
        Some(true),
        "client validates form content before Accept"
    );
}

#[test]
fn acp_zero_ipc_client_info_does_not_advertise_elicitation() {
    use crate::acp_transport::AcpReverseInvoker;
    use std::time::Duration;

    struct NoopInvoker;
    #[async_trait::async_trait]
    impl AcpReverseInvoker for NoopInvoker {
        async fn invoke(
            &self,
            _server_id: &str,
            _message: serde_json::Value,
            _timeout: Duration,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::Value::Null)
        }
    }

    let acp = McpClient::new_acp(
        "sdk".to_string(),
        "srv_0".to_string(),
        Arc::new(NoopInvoker),
        None,
        None,
    );
    let acp_info = acp.make_client_handler().get_info();
    assert!(
        acp_info.capabilities.elicitation.is_none(),
        "ACP zero-IPC cannot deliver elicitation/create"
    );

    let no_bridge = McpClient::stub("stdio");
    assert!(
        no_bridge
            .make_client_handler()
            .get_info()
            .capabilities
            .elicitation
            .is_none(),
        "stdio without an elicitation inbox must not advertise"
    );

    let hitl = McpClient::stub("stdio");
    hitl.set_elicitation_tx(Some(crate::elicitation::ElicitationInbox::new()));
    assert!(
        hitl.make_client_handler()
            .get_info()
            .capabilities
            .elicitation
            .is_some(),
        "stdio/HITL path with an inbox must still advertise elicitation"
    );
}

fn reserved_meta_keys(body: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = body
        .pointer("/params/_meta")
        .and_then(serde_json::Value::as_object)
        .map(|meta| {
            meta.keys()
                .filter(|key| key.starts_with("io.modelcontextprotocol/"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    keys.sort();
    keys
}

fn meta_protocol_version(body: &serde_json::Value) -> Option<&str> {
    body.pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(serde_json::Value::as_str)
}

fn folders_payload() -> serde_json::Value {
    serde_json::json!({
        "folders": [
            {"id": "p1", "name": "Alpha"},
            {"id": "p2", "name": "Beta"},
            {"id": "c1", "name": "Custom One"},
        ]
    })
}

const FOLDERS_SUMMARY: &str = "7 product folders, 2 custom folders";

/*
Purpose: This test bounds a server that repeatedly requests interactive input.
Input: One form request on every tool-call round.
Output: The call stops at the SDK round cap and sends no further round.
*/
#[tokio::test]
async fn mrtr_interactive_round_cap_stops_a_repeated_form() {
    let (url, handles) = spawn_fake_mcp_modern(CallToolBehavior::FormElicitLoop).await;
    let client = fake_http_client(&url, 5);
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));
    let answers = tokio::spawn(async move {
        while let Some(job) = inbox.recv().await {
            let _ = job.response_tx.send(crate::elicitation::decline_result());
        }
    });
    let mut reconnect = false;
    let mut timed_out = false;
    let error = fake_echo_tool()
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut timed_out,
            &xai_file_utils::events::EventWriter::noop(),
        )
        .await
        .expect_err("repeated input must stop");
    assert!(error.to_string().contains("beyond 10 rounds"));
    assert_eq!(
        handles.calls.load(Ordering::Relaxed),
        rmcp::model::DEFAULT_MRTR_MAX_ROUNDS + 1
    );
    answers.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn try_call_tool_http_structured_content_reaches_the_result() {
    let (url, _handles) = spawn_fake_mcp(CallToolBehavior::StructuredOk).await;
    let client = fake_http_client(&url, 5);
    let tool = fake_echo_tool();
    let ew = xai_file_utils::events::EventWriter::noop();

    let mut reconnect = false;
    let mut is_timeout = false;
    let result = tool
        .try_call_tool(
            &client,
            &serde_json::json!({}),
            &mut reconnect,
            &mut is_timeout,
            &ew,
        )
        .await
        .expect("structured call should succeed");

    assert_eq!(Some(folders_payload()), result.structured_content);
}

/*
Purpose: This test exercises server cancellation over a real legacy stdio protocol stream.
Input: A server elicitation request followed by its cancellation notification.
Output: The client abandons the UI responder and the stdio lifecycle stays legacy.
*/
#[tokio::test]
async fn stdio_server_cancel_abandons_the_open_elicitation() {
    let client = McpClient::stub("stdio-fixture");
    let inbox = crate::elicitation::ElicitationInbox::new();
    client.set_elicitation_tx(Some(inbox.clone()));
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (server_read, mut server_write) = tokio::io::split(server_io);
    let (commands, mut messages) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let server = tokio::spawn(async move {
        let mut lines = BufReader::new(server_read).lines();
        loop {
            let response = tokio::select! {
                line = lines.next_line() => {
                    let Some(line) = line.unwrap() else { return };
                    let message: serde_json::Value = serde_json::from_str(&line).unwrap();
                    match message["method"].as_str() {
                        Some("initialize") => serde_json::json!({
                            "jsonrpc": "2.0", "id": message["id"],
                            "result": {"protocolVersion": "2025-11-25", "capabilities": {},
                                "serverInfo": {"name": "fixture", "version": "1"}}
                        }),
                        Some("server/discover") => panic!("stdio must not probe modern discovery"),
                        _ => continue,
                    }
                },
                message = messages.recv() => match message { Some(value) => value, None => return },
            };
            let mut wire = serde_json::to_vec(&response).unwrap();
            wire.push(b'\n');
            server_write.write_all(&wire).await.unwrap();
        }
    });
    let service = client
        .make_client_handler()
        .serve(rmcp::transport::async_rw::AsyncRwTransport::<
            RoleClient,
            _,
            _,
        >::new(client_read, client_write))
        .await
        .unwrap();
    commands.send(serde_json::json!({
        "jsonrpc": "2.0", "id": "elicit-1", "method": "elicitation/create",
        "params": {"mode": "form", "message": "Input", "requestedSchema": {"type": "object", "properties": {}}}
    })).unwrap();
    let mut job = tokio::time::timeout(std::time::Duration::from_secs(2), inbox.recv())
        .await
        .unwrap()
        .unwrap();
    commands.send(serde_json::json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "elicit-1"}
    })).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), job.response_tx.closed())
        .await
        .expect("cancel closes the UI responder");
    service.cancellation_token().cancel();
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn mrtr_state_only_poll_has_a_deadline() {
    let mut pending_since = None;
    let mut polls = 0;
    wait_for_mrtr_pending_state("fixture", &mut pending_since, &mut polls)
        .await
        .unwrap();
    assert_eq!(polls, 1);
    tokio::time::advance(MRTR_PENDING_STATE_TIMEOUT).await;
    let error = wait_for_mrtr_pending_state("fixture", &mut pending_since, &mut polls)
        .await
        .expect_err("state-only poll must stop");
    assert!(error.to_string().contains("600s"));
    assert_eq!(polls, 1, "deadline must prevent another backoff");
}

/*
Purpose: This test preserves the polling opt-out while URL completion events remain available.
Input: A negotiated HTTP client with a live event sender and polling disabled.
Output: The sender remains installed, and only an explicit enable permits a poller.
*/
#[tokio::test]
async fn completion_sender_does_not_override_disabled_liveness_watchers() {
    let (url, _) = spawn_fake_mcp_modern(CallToolBehavior::HangThenOk { hang_ms: 0 }).await;
    let client = fake_http_client_probing(&url, 5);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    client.set_event_tx(Some(tx));
    client.set_liveness_watchers_enabled(false);
    client.ensure_initialized().await.expect("handshake");
    assert!(client.event_tx_clone().is_some());
    assert!(
        !client
            .arm_liveness_watcher(std::time::Duration::from_secs(30))
            .await
    );
    client.set_liveness_watchers_enabled(true);
    assert!(
        client
            .arm_liveness_watcher(std::time::Duration::from_secs(30))
            .await
    );
    client.set_liveness_watchers_enabled(false);
    assert!(client.liveness_handle.lock().is_none());
    assert!(client.event_tx_clone().is_some());
    client.discard();
}

/*
Purpose: This fixture exercises tool deadlines through the production legacy stdio request path.
Input: JSON-RPC server commands and a real client handler with an interactive inbox.
Output: Client wire messages, visible input jobs, and a cancellable tool call.
*/
struct LegacyTimeoutFixture {
    client: Arc<McpClient>,
    service: McpService,
    inbox: crate::elicitation::ElicitationInbox,
    commands: tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
    received: tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
    server: tokio::task::JoinHandle<()>,
}

impl LegacyTimeoutFixture {
    async fn new() -> Self {
        let client = Arc::new(McpClient::stub("legacy-timeout"));
        let inbox = crate::elicitation::ElicitationInbox::new();
        client.set_elicitation_tx(Some(inbox.clone()));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);
        let (commands, mut messages) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
        let (received_tx, received) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            loop {
                let response = tokio::select! {
                    line = lines.next_line() => {
                        let Some(line) = line.unwrap() else { return };
                        let message: serde_json::Value = serde_json::from_str(&line).unwrap();
                        if message["method"] == "initialize" {
                            serde_json::json!({
                                "jsonrpc": "2.0", "id": message["id"],
                                "result": {"protocolVersion": "2025-11-25", "capabilities": {},
                                    "serverInfo": {"name": "fixture", "version": "1"}}
                            })
                        } else {
                            received_tx.send(message).unwrap();
                            continue;
                        }
                    },
                    message = messages.recv() => match message { Some(value) => value, None => return },
                };
                let mut wire = serde_json::to_vec(&response).unwrap();
                wire.push(b'\n');
                server_write.write_all(&wire).await.unwrap();
            }
        });
        let service = Arc::new(
            client
                .make_client_handler()
                .serve(rmcp::transport::async_rw::AsyncRwTransport::<
                    RoleClient,
                    _,
                    _,
                >::new(client_read, client_write))
                .await
                .unwrap(),
        );
        Self {
            client,
            service,
            inbox,
            commands,
            received,
            server,
        }
    }

    async fn receive(&mut self, method: &str) -> serde_json::Value {
        loop {
            let message = self.received.recv().await.expect("client wire message");
            if message["method"] == method || message["id"] == method {
                return message;
            }
        }
    }

    async fn start_call(
        &mut self,
    ) -> (
        tokio::task::JoinHandle<Result<rmcp::model::CallToolResponse, ServiceError>>,
        serde_json::Value,
    ) {
        let call = self.client.request_tracker.begin_request();
        call.begin_send();
        let service = self.service.clone();
        let task = tokio::spawn(async move {
            send_tool_call(
                &service,
                CallToolRequestParams::new("echo"),
                std::time::Duration::from_secs(60),
                &call,
            )
            .await
        });
        let request = self.receive("tools/call").await;
        (task, request)
    }

    async fn ask_user(&mut self) -> crate::elicitation::ElicitationJob {
        self.commands.send(serde_json::json!({
            "jsonrpc": "2.0", "id": "manual-input", "method": "elicitation/create",
            "params": {"mode": "form", "message": "Input", "requestedSchema": {"type": "object", "properties": {}}}
        })).unwrap();
        self.inbox.recv().await.expect("owned legacy input job")
    }
}

impl Drop for LegacyTimeoutFixture {
    fn drop(&mut self) {
        self.service.cancellation_token().cancel();
        self.server.abort();
    }
}

/*
Purpose: This test withdraws a legacy input when its owning tool is cancelled.
Input: A real stdio server that ignores the tool cancellation and never cancels its input request.
Output: The old input closes promptly and the next tool can obtain and submit fresh input.
*/
#[tokio::test(start_paused = true)]
async fn legacy_stdio_tool_cancel_withdraws_owned_input_and_allows_next_call() {
    let mut fixture = LegacyTimeoutFixture::new().await;
    let (task, request) = fixture.start_call().await;
    let mut job = fixture.ask_user().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(std::time::Duration::from_secs(1), job.response_tx.closed())
        .await
        .expect("tool cancellation must promptly withdraw its owned input");

    let mut saw_tool_cancel = false;
    let mut saw_input_cancel = false;
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while !saw_tool_cancel || !saw_input_cancel {
            let message = fixture.received.recv().await.unwrap();
            if message["method"] == "notifications/cancelled" {
                assert_eq!(message["params"]["requestId"], request["id"]);
                saw_tool_cancel = true;
            } else if message["id"] == "manual-input" {
                assert_eq!(message["result"]["action"], "cancel");
                saw_input_cancel = true;
            }
        }
    })
    .await
    .expect("both cancellation messages must reach the uncooperative server");

    let (next_task, next_request) = fixture.start_call().await;
    let next_job = fixture.ask_user().await;
    next_job
        .response_tx
        .send(crate::elicitation::accept_result(None))
        .unwrap();
    assert_eq!(
        fixture.receive("manual-input").await["result"]["action"],
        "accept"
    );
    fixture
        .commands
        .send(serde_json::json!({
            "jsonrpc": "2.0", "id": next_request["id"],
            "result": {"content": [{"type": "text", "text": "next call completed"}]}
        }))
        .unwrap();
    assert!(matches!(
        next_task.await.unwrap().unwrap(),
        rmcp::model::CallToolResponse::Complete(_)
    ));
}

/*
Purpose: This test keeps a legacy tool alive throughout the separate user-response window.
Input: Ten seconds of tool work and a two-minute user wait with a one-minute tool budget.
Output: The user answer reaches the server and the tool completes without a timeout.
*/
#[tokio::test(start_paused = true)]
async fn legacy_stdio_manual_wait_does_not_burn_tool_timeout() {
    let mut fixture = LegacyTimeoutFixture::new().await;
    let (task, request) = fixture.start_call().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let job = fixture.ask_user().await;
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    assert!(
        !task.is_finished(),
        "manual input must not consume active tool time"
    );
    job.response_tx
        .send(crate::elicitation::accept_result(None))
        .unwrap();
    let response = fixture.receive("manual-input").await;
    assert_eq!(response["result"]["action"], "accept");
    fixture.commands.send(serde_json::json!({
        "jsonrpc": "2.0", "id": request["id"], "result": {"content": [{"type": "text", "text": "done"}]}
    })).unwrap();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        rmcp::model::CallToolResponse::Complete(_)
    ));
}

/*
Purpose: This test resumes the remaining active tool budget after the user answers.
Input: Ten active seconds, a two-minute user wait, and a server that then stalls.
Output: The original remaining fifty seconds expire and the client sends cancellation.
*/
#[tokio::test(start_paused = true)]
async fn legacy_stdio_tool_timeout_resumes_remaining_budget_after_answer() {
    let mut fixture = LegacyTimeoutFixture::new().await;
    let (task, request) = fixture.start_call().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let job = fixture.ask_user().await;
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    assert!(!task.is_finished());
    job.response_tx
        .send(crate::elicitation::accept_result(None))
        .unwrap();
    fixture.receive("manual-input").await;
    tokio::time::advance(std::time::Duration::from_secs(49)).await;
    tokio::task::yield_now().await;
    assert!(
        !task.is_finished(),
        "the remaining budget must survive the manual wait"
    );
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    assert!(matches!(
        task.await.unwrap(),
        Err(ServiceError::Timeout { .. })
    ));
    let cancel = fixture.receive("notifications/cancelled").await;
    assert_eq!(cancel["params"]["requestId"], request["id"]);
}

#[tokio::test(start_paused = true)]
async fn legacy_stdio_noneliciting_hung_tool_keeps_timeout_and_cancel() {
    let mut fixture = LegacyTimeoutFixture::new().await;
    let (task, request) = fixture.start_call().await;
    tokio::time::advance(std::time::Duration::from_secs(59)).await;
    tokio::task::yield_now().await;
    assert!(!task.is_finished());
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    assert!(matches!(
        task.await.unwrap(),
        Err(ServiceError::Timeout { .. })
    ));
    let cancel = fixture.receive("notifications/cancelled").await;
    assert_eq!(cancel["params"]["requestId"], request["id"]);
}
