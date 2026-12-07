/*
Purpose: These tests preserve MCP security limits and deferred OAuth behavior.
Input: Local HTTP servers and synthetic credentials in private temporary files.
Output: Bounded responses, safe discovery, and successful token recovery.
*/

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt as _;
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationMetadataSource, CredentialStore,
    StoredCredentials,
};
use rmcp::transport::streamable_http_client::{StreamableHttpClient, StreamableHttpResponseLimits};

use super::{
    HttpConfig, HttpOauthPrep, McpClient, OauthInteractivity, prepare_http_oauth,
    stored_token_disk_gate,
};
use crate::mcp_http_client::{McpHttpClient, WarnBudget};

/*
Purpose: This store isolates synthetic credentials from the user's credential file.
Input: A path within a private temporary directory.
Output: JSON credentials for the production OAuth adapter contract.
*/
#[derive(Clone)]
struct DiskCredentials(PathBuf);

#[async_trait::async_trait]
impl CredentialStore for DiskCredentials {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| AuthError::InternalError(error.to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(AuthError::InternalError(error.to_string())),
        }
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let bytes = serde_json::to_vec(&credentials)
            .map_err(|error| AuthError::InternalError(error.to_string()))?;
        std::fs::write(&self.0, bytes).map_err(|error| AuthError::InternalError(error.to_string()))
    }

    async fn clear(&self) -> Result<(), AuthError> {
        std::fs::remove_file(&self.0).map_err(|error| AuthError::InternalError(error.to_string()))
    }
}

/*
Purpose: This function creates a valid or expired synthetic token.
Input: The token text and the expiry state.
Output: SDK credentials with a synthetic refresh token.
*/
fn credentials(token: &str, expired: bool) -> StoredCredentials {
    let received_at = if expired {
        1
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    serde_json::from_value(serde_json::json!({
        "client_id": "fixture-client",
        "token_response": {
            "access_token": token,
            "token_type": "bearer",
            "expires_in": 3600,
            "refresh_token": "fixture-refresh"
        },
        "token_received_at": received_at,
        "granted_scopes": []
    }))
    .unwrap()
}

fn request() -> ClientJsonRpcMessage {
    serde_json::from_value(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list"
    }))
    .unwrap()
}

/*
Purpose: This function serves a fixed HTTP response on a private local port.
Input: The status, headers, and body.
Output: The MCP URL and an abortable server task.
*/
async fn serve_response(
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
) -> (Arc<str>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(move || {
        let headers = headers.clone();
        let body = body.clone();
        async move { (status, headers, body) }
    });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (uri.into(), task)
}

/*
Purpose: This function checks the wrapper's JSON response limit.
Input: An HTTP client and an oversized-response URL.
Output: An error that names the configured byte limit.
*/
async fn assert_json_limit<C: StreamableHttpClient + Sync>(client: C, uri: Arc<str>) {
    let mut limits = StreamableHttpResponseLimits::default();
    limits.max_json_response_size = 1024;
    let response = client
        .post_message_with_response_limits(uri, request(), None, None, HashMap::new(), limits)
        .await;
    let error = match response {
        Err(error) => error,
        Ok(_) => panic!("oversized JSON must fail before parse"),
    };
    assert!(error.to_string().contains("1024"), "{error}");
}

/*
Purpose: This test preserves response limits for plain and authenticated transports.
Input: A valid JSON response larger than the configured limit.
Output: Both transport paths refuse the response.
*/
#[tokio::test]
async fn response_limits_reach_plain_and_authenticated_http_clients() {
    let body = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"tools": [], "padding": "x".repeat(4096)}
    }))
    .unwrap();
    let headers =
        HeaderMap::from_iter([(header::CONTENT_TYPE, "application/json".parse().unwrap())]);
    let (uri, server) = serve_response(StatusCode::OK, headers, body).await;
    assert_json_limit(
        McpHttpClient::new(reqwest::Client::new(), "plain", WarnBudget::default()),
        uri.clone(),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store.save(credentials("healthy", false)).await.unwrap();
    let mut manager = AuthorizationManager::new(uri.as_ref()).await.unwrap();
    manager.set_credential_store(store);
    let auth = AuthClient::new(reqwest::Client::new(), manager);
    assert_json_limit(
        McpHttpClient::new(auth, "authenticated", WarnBudget::default()),
        uri,
    )
    .await;
    server.abort();
}

/*
Purpose: This test bounds decoded JSON bytes instead of compressed wire bytes.
Input: A small gzip response with a large decoded body.
Output: The transport refuses the decoded body.
*/
#[tokio::test]
async fn json_limit_counts_decompressed_bytes() {
    let body = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"tools": [], "padding": "x".repeat(8192)}
    }))
    .unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&body).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 1024);
    let headers = HeaderMap::from_iter([
        (header::CONTENT_TYPE, "application/json".parse().unwrap()),
        (header::CONTENT_ENCODING, "gzip".parse().unwrap()),
    ]);
    let (uri, server) = serve_response(StatusCode::OK, headers, compressed).await;
    let inner = reqwest::Client::builder().gzip(true).build().unwrap();
    assert_json_limit(
        McpHttpClient::new(inner, "compressed", WarnBudget::default()),
        uri,
    )
    .await;
    server.abort();
}

/*
Purpose: This test bounds the diagnostic text from an HTTP failure.
Input: A large error response and a small diagnostic limit.
Output: The error contains only a bounded prefix.
*/
#[tokio::test]
async fn diagnostic_body_is_truncated_before_it_reaches_the_error() {
    let headers = HeaderMap::from_iter([(header::CONTENT_TYPE, "text/plain".parse().unwrap())]);
    let (uri, server) = serve_response(StatusCode::BAD_REQUEST, headers, vec![b'x'; 8192]).await;
    let client = McpHttpClient::new(reqwest::Client::new(), "error", WarnBudget::default());
    let mut limits = StreamableHttpResponseLimits::default();
    limits.max_error_response_size = 128;
    let response = client
        .post_message_with_response_limits(uri, request(), None, None, HashMap::new(), limits)
        .await;
    let error = match response {
        Err(error) => error,
        Ok(_) => panic!("HTTP failure"),
    };
    assert!(error.to_string().len() < 256, "unbounded diagnostic");
    server.abort();
}

/*
Purpose: This test preserves the SSE event limit through the wrapper.
Input: One event larger than the configured limit.
Output: The stream reports a bounded-read error.
*/
#[tokio::test]
async fn sse_event_limit_reaches_the_wrapped_get_stream() {
    let headers =
        HeaderMap::from_iter([(header::CONTENT_TYPE, "text/event-stream".parse().unwrap())]);
    let body = format!("data: {}\n\n", "x".repeat(4096)).into_bytes();
    let (uri, server) = serve_response(StatusCode::OK, headers, body).await;
    let client = McpHttpClient::new(reqwest::Client::new(), "sse", WarnBudget::default());
    let mut stream = client
        .get_stream_with_max_sse_event_size(uri, None, None, None, HashMap::new(), 128)
        .await
        .unwrap();
    assert!(stream.next().await.unwrap().is_err());
    server.abort();
}

/*
Purpose: This fixture records metadata, refresh, and rejected-token requests.
Input: A local origin and atomic counters.
Output: Evidence that each auth path makes only the required requests.
*/
struct OAuthFixture {
    origin: String,
    metadata: AtomicUsize,
    refreshes: AtomicUsize,
    rejected_tokens: AtomicUsize,
    metadata_available: AtomicBool,
}

/*
Purpose: This fixture serves OAuth metadata and a legacy MCP handshake.
Input: Local HTTP requests with synthetic bearer tokens.
Output: Metadata, one refreshed token, or a legacy protocol response.
*/
async fn oauth_fixture(
    axum::extract::State(state): axum::extract::State<Arc<OAuthFixture>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if uri.path() == "/.well-known/oauth-authorization-server" {
        state.metadata.fetch_add(1, Ordering::Relaxed);
        if !state.metadata_available.load(Ordering::Relaxed) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return axum::Json(serde_json::json!({
            "issuer": state.origin,
            "authorization_endpoint": format!("{}/authorize", state.origin),
            "token_endpoint": format!("{}/token", state.origin),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"]
        }))
        .into_response();
    }
    if uri.path() == "/token" {
        state.refreshes.fetch_add(1, Ordering::Relaxed);
        return axum::Json(serde_json::json!({
            "access_token": "fresh", "token_type": "bearer", "expires_in": 3600,
            "refresh_token": "fixture-refresh"
        }))
        .into_response();
    }
    if uri.path() != "/mcp" {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if headers
        .get(header::AUTHORIZATION)
        .map(|value| value.as_bytes())
        == Some(b"Bearer revoked")
    {
        state.rejected_tokens.fetch_add(1, Ordering::Relaxed);
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let Some(id) = request.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    axum::Json(serde_json::json!({
        "jsonrpc": "2.0", "id": id,
        "result": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "serverInfo": {"name": "fixture", "version": "1"}
        }
    }))
    .into_response()
}

/*
Purpose: This function starts the synthetic OAuth and MCP server.
Input: None.
Output: A server URL, request counters, and an abortable task.
*/
async fn serve_oauth() -> (String, Arc<OAuthFixture>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(OAuthFixture {
        origin: origin.clone(),
        metadata: AtomicUsize::new(0),
        refreshes: AtomicUsize::new(0),
        rejected_tokens: AtomicUsize::new(0),
        metadata_available: AtomicBool::new(true),
    });
    let app = axum::Router::new()
        .fallback(oauth_fixture)
        .with_state(state.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("{origin}/mcp"), state, task)
}

/*
Purpose: This test exercises the real auth and transport path with a disk token.
Input: A healthy, expired, or revoked synthetic token in a private file.
Output: A legacy handshake succeeds, with metadata deferred until necessary.
*/
async fn assert_stored_token_recovers(token: &str, expired: bool) {
    let (url, state, server) = serve_oauth().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store.save(credentials(token, expired)).await.unwrap();
    let prepared =
        prepare_http_oauth("fixture", &url, OauthInteractivity::NonInteractive, store).await;
    let HttpOauthPrep::ManagerReady(manager) = prepared else {
        panic!("stored {token} token did not yield a usable manager");
    };
    if !expired {
        assert_eq!(state.metadata.load(Ordering::Relaxed), 0);
    }
    let client = McpClient::new_http_auth(
        "fixture".into(),
        HttpConfig {
            url,
            headers: Vec::new(),
            bearer_token_file: None,
        },
        manager,
        None,
        None,
        None,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client.ensure_initialized(),
    )
    .await
    .expect("auth recovery must remain bounded")
    .unwrap();
    if token == "healthy" && !expired {
        assert_eq!(state.metadata.load(Ordering::Relaxed), 0);
        assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
    } else {
        assert!(state.metadata.load(Ordering::Relaxed) > 0);
        assert_eq!(state.refreshes.load(Ordering::Relaxed), 1);
    }
    server.abort();
}

#[tokio::test]
async fn healthy_disk_token_avoids_metadata_through_the_handshake() {
    assert_stored_token_recovers("healthy", false).await;
}

#[tokio::test]
async fn expired_disk_token_hydrates_metadata_then_refreshes() {
    assert_stored_token_recovers("expired", true).await;
}

#[tokio::test]
async fn revoked_disk_token_hydrates_once_after_the_server_refuses_it() {
    assert_stored_token_recovers("revoked", false).await;
}

/*
Purpose: This test recovers an unhydrated manager after another process replaces its token.
Input: Failed metadata, a refused token, and a usable replacement without a refresh token.
Output: Silent and forced recovery reset the transport without refresh or browser login.
*/
#[tokio::test]
async fn deferred_recovery_accepts_a_replacement_token_without_refresh() {
    for forced in [false, true] {
        let (url, state, server) = serve_oauth().await;
        let dir = tempfile::tempdir().unwrap();
        let store = DiskCredentials(dir.path().join("credentials.json"));
        store
            .save(credentials_without_refresh("revoked"))
            .await
            .unwrap();
        let Some(HttpOauthPrep::ManagerReady(manager)) =
            stored_token_disk_gate("fixture", &url, store.clone()).await
        else {
            panic!("the usable disk token must defer metadata");
        };
        state.metadata_available.store(false, Ordering::Relaxed);
        let client = McpClient::new_http_auth(
            "fixture".into(),
            HttpConfig {
                url,
                headers: Vec::new(),
                bearer_token_file: None,
            },
            manager.clone(),
            None,
            None,
            None,
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                client.ensure_initialized()
            )
            .await
            .expect("failed discovery must remain bounded")
            .is_err()
        );
        assert!(manager.lock().await.get_credentials().await.is_err());
        state.metadata_available.store(true, Ordering::Relaxed);
        store
            .save(credentials_without_refresh("replacement"))
            .await
            .unwrap();
        let recovered = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            if forced {
                client.force_reauth(true).await
            } else {
                client.try_reauth_from_disk().await
            }
        })
        .await
        .expect("replacement recovery must not open a browser");
        assert!(recovered, "forced={forced}");
        client.ensure_initialized().await.unwrap();
        assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
        server.abort();
    }
}

/*
Purpose: This test rejects the same refused token after successful delayed metadata hydration.
Input: A failed handshake and an unchanged disk token without a refresh token.
Output: Silent recovery returns false and does not claim a fresh token.
*/
#[tokio::test]
async fn deferred_recovery_does_not_reuse_the_unchanged_refused_token() {
    let (url, state, server) = serve_oauth().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store
        .save(credentials_without_refresh("revoked"))
        .await
        .unwrap();
    let Some(HttpOauthPrep::ManagerReady(manager)) =
        stored_token_disk_gate("fixture", &url, store).await
    else {
        panic!("the usable disk token must defer metadata");
    };
    state.metadata_available.store(false, Ordering::Relaxed);
    let client = McpClient::new_http_auth(
        "fixture".into(),
        HttpConfig {
            url,
            headers: Vec::new(),
            bearer_token_file: None,
        },
        manager,
        None,
        None,
        None,
    );
    assert!(client.ensure_initialized().await.is_err());
    state.metadata_available.store(true, Ordering::Relaxed);
    assert!(!client.try_reauth_from_disk().await);
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
    server.abort();
}

fn credentials_without_refresh(token: &str) -> StoredCredentials {
    let mut saved = serde_json::to_value(credentials(token, false)).unwrap();
    saved["token_response"]
        .as_object_mut()
        .unwrap()
        .remove("refresh_token");
    serde_json::from_value(saved).unwrap()
}

#[tokio::test]
async fn stale_credentials_do_not_invent_oauth_support_for_a_plain_server() {
    let (url, server) = serve_response(StatusCode::NOT_FOUND, HeaderMap::new(), Vec::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store.save(credentials("expired", true)).await.unwrap();
    let prepared =
        prepare_http_oauth("plain", &url, OauthInteractivity::NonInteractive, store).await;
    assert!(matches!(prepared, HttpOauthPrep::NoOauthSupport));
    server.abort();
}

/*
Purpose: This test requires login when an expired token has no refresh token.
Input: Expired credentials without a refresh token.
Output: Headless setup requires login and sends no refresh request.
*/
#[tokio::test]
async fn expired_token_without_refresh_requires_login_without_a_refresh_request() {
    let (url, state, server) = serve_oauth().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    let mut saved = serde_json::to_value(credentials("expired", true)).unwrap();
    saved["token_response"]
        .as_object_mut()
        .unwrap()
        .remove("refresh_token");
    store
        .save(serde_json::from_value(saved).unwrap())
        .await
        .unwrap();
    let prepared =
        prepare_http_oauth("fixture", &url, OauthInteractivity::NonInteractive, store).await;
    assert!(matches!(prepared, HttpOauthPrep::NeedsInteractiveLogin));
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
    server.abort();
}

/*
Purpose: This test keeps deferred hydration subject to issuer checks.
Input: A rejected disk token from a different authorization server.
Output: The client refuses the handshake and clears the mismatched credential.
*/
#[tokio::test]
async fn deferred_auth_does_not_refresh_credentials_from_another_issuer() {
    let (url, state, server) = serve_oauth().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store
        .save(credentials("revoked", false).with_issuer(Some("https://old.invalid".into())))
        .await
        .unwrap();
    let prepared = prepare_http_oauth(
        "fixture",
        &url,
        OauthInteractivity::NonInteractive,
        store.clone(),
    )
    .await;
    let HttpOauthPrep::ManagerReady(manager) = prepared else {
        panic!("disk token should defer metadata");
    };
    let client = McpClient::new_http_auth(
        "fixture".into(),
        HttpConfig {
            url,
            headers: Vec::new(),
            bearer_token_file: None,
        },
        manager,
        None,
        None,
        None,
    );
    assert!(client.ensure_initialized().await.is_err());
    assert!(store.load().await.unwrap().is_none());
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
    server.abort();
}

/*
Purpose: This test prevents OAuth metadata redirects from crossing origins.
Input: A metadata redirect and a second local origin with a request counter.
Output: The second origin receives no request.
*/
#[tokio::test]
async fn oauth_metadata_redirect_cannot_reach_another_origin() {
    let reached = Arc::new(AtomicUsize::new(0));
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_url = format!("http://{}/capture", target_listener.local_addr().unwrap());
    let captured = reached.clone();
    let target = tokio::spawn(async move {
        let app = axum::Router::new().fallback(move || {
            captured.fetch_add(1, Ordering::Relaxed);
            async { StatusCode::OK }
        });
        axum::serve(target_listener, app).await.unwrap();
    });
    let headers = HeaderMap::from_iter([(header::LOCATION, target_url.parse().unwrap())]);
    let (url, server) = serve_response(StatusCode::FOUND, headers, Vec::new()).await;
    let manager = AuthorizationManager::new(url.as_ref()).await.unwrap();
    let resolved = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        manager.resolve_metadata(),
    )
    .await
    .expect("cross-origin redirect must not stall");
    if let Ok(resolved) = resolved {
        assert_eq!(
            resolved.source,
            AuthorizationMetadataSource::LegacyEndpointFallback
        );
    }
    assert_eq!(reached.load(Ordering::Relaxed), 0);
    target.abort();
    server.abort();
}

/*
Purpose: This test preserves DNS address filters in both OAuth manager paths.
Input: Published metadata with a token endpoint whose hostname resolves to loopback.
Output: The SDK refuses the refresh before the local endpoint receives a request.
Note: Synthetic metadata avoids external discovery and isolates the request resolver.
*/
#[tokio::test]
async fn normal_and_deferred_managers_reject_dns_resolved_loopback_endpoints() {
    let (url, state, server) = serve_oauth().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DiskCredentials(dir.path().join("credentials.json"));
    store.save(credentials("healthy", false)).await.unwrap();
    let base_url = "https://public.invalid/mcp";
    let mut normal = AuthorizationManager::new(base_url).await.unwrap();
    normal.set_credential_store(store.clone());
    let Some(HttpOauthPrep::ManagerReady(deferred)) =
        stored_token_disk_gate("fixture", base_url, store).await
    else {
        panic!("healthy token must defer discovery");
    };
    let token_url =
        format!("{}/token", url.trim_end_matches("/mcp")).replace("127.0.0.1", "localhost");
    for manager in [Arc::new(tokio::sync::Mutex::new(normal)), deferred] {
        let mut manager = manager.lock().await;
        manager.set_metadata(
            serde_json::from_value(serde_json::json!({
                "issuer": "https://public.invalid",
                "authorization_endpoint": "https://public.invalid/authorize",
                "token_endpoint": token_url
            }))
            .unwrap(),
        );
        assert!(manager.initialize_from_store().await.unwrap());
        let refreshed =
            tokio::time::timeout(std::time::Duration::from_secs(2), manager.refresh_token())
                .await
                .expect("DNS refusal must remain bounded");
        assert!(matches!(refreshed, Err(AuthError::TokenRefreshFailed(_))));
    }
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 0);
    server.abort();
}

/*
Purpose: This test keeps OAuth discovery bodies bounded after decompression.
Input: Compressed metadata whose decoded JSON exceeds the SDK's one MiB limit.
Output: Discovery refuses the oversized metadata instead of accepting its endpoints.
*/
#[tokio::test]
async fn oauth_metadata_limit_counts_decompressed_bytes() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = serde_json::to_vec(&serde_json::json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"),
        "padding": "x".repeat(2 * 1024 * 1024)
    }))
    .unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&body).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 1024 * 1024);
    let app = axum::Router::new().fallback(move || {
        let compressed = compressed.clone();
        async move {
            (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CONTENT_ENCODING, "gzip"),
                ],
                compressed,
            )
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let manager = AuthorizationManager::new(format!("{origin}/mcp"))
        .await
        .unwrap();
    let resolution = manager.resolve_metadata().await;
    assert!(matches!(
        resolution,
        Err(AuthError::DiscoveryRequestFailed { .. })
    ));
    server.abort();
}
