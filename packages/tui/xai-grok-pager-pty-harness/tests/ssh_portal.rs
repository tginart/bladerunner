//! Purpose: Exercise the first prompt on each side of a portal in the real TUI.
//! Input: Two isolated profiles and two local model servers.
//! Output: The request history at each server and the reply in the terminal.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use xai_grok_pager_pty_harness::{ContentController, PtyHarness, keys, pager_binary};
use xai_grok_test_support::{
    InferenceEndpoint, InferenceRequestMatcher, ScriptedResponse, SseEvent, sse,
};

const WAIT: Duration = Duration::from_secs(15);

/// Purpose: Check model readiness without a provider call or disclosure of any key.
/// Input: An empty profile, then an environment key and a custom endpoint.
/// Output: One status code per probe.
#[test]
#[ignore = "starts the real CLI with an isolated profile"]
fn ssh_portal_checks_credentials_for_the_selected_model() -> Result<()> {
    let profile = tempfile::tempdir()?;
    let binary = pager_binary()?;
    let probe = |model: &str| {
        let mut command = std::process::Command::new(&binary);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", profile.path())
            .env("BLADERUNNER_HOME", profile.path())
            .current_dir(profile.path())
            .args(["ssh-portal", "model-access", "--", model]);
        command
    };
    let model = "xai-direct/grok-4.3";
    for (id, status) in [
        (model, "UnknownModel"),
        ("openai-codex/gpt-6.1-sol", "SignIn"),
        ("palantir-aip/claude-opus-5.5", "SignIn"),
        ("unknown/fixture", "UnknownModel"),
    ] {
        let output = probe(id).output()?;
        assert!(output.status.success());
        assert_eq!(serde_json::from_slice::<String>(&output.stdout)?, status);
    }
    let settings = "[models]\nallowed_models = []\ndisabled_models = []\n";
    fs::write(profile.path().join("config.toml"), settings)?;
    let output = probe(model).output()?;
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)?,
        serde_json::json!({"MissingKey":"platform/xai-direct"})
    );
    let output = probe(model)
        .env("XAI_API_KEY", "fixture-env-key")
        .output()?;
    assert!(output.status.success());
    assert_eq!(serde_json::from_slice::<String>(&output.stdout)?, "Ready");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-env-key"));
    fs::write(
        profile.path().join("config.toml"),
        format!(
            "{settings}[model.\"xai-direct/grok-4.3\"]\nbase_url = \"https://example.invalid/v1\"\n"
        ),
    )?;
    let output = probe(model).output()?;
    assert!(output.status.success());
    assert_eq!(serde_json::from_slice::<String>(&output.stdout)?, "SignIn");
    Ok(())
}

/// Purpose: Verify that a portal sends the next turn to the correct model.
/// Input: A conversation on the first profile. Output: A reply from each side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts the real CLI in a PTY and two loopback model servers"]
async fn ssh_portal_round_trip() -> Result<()> {
    let local = ContentController::start().await?;
    let remote = ContentController::start().await?;
    let tools = tempfile::tempdir()?;
    let mut pager = start_pager(&local, &remote, tools.path())?;
    local.set_response("LOCALREPLY");
    remote.set_response("REMOTEREPLY");
    let result = round_trip(&mut pager, &local, &remote);
    if result.is_err() {
        eprintln!("{}", pager.screen_contents());
        for side in [&local, &remote] {
            eprintln!("{}", side.server().request_log_summary());
        }
    }
    pager.inject_keys(keys::CTRL_C)?;
    result
}

/// Purpose: Require explicit consent before the portal sends one saved key.
/// Input: Isolated profiles with different accounts and a local test conversation.
/// Output: Only the selected provider joins the destination's original account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts the real CLI in a PTY with isolated model servers"]
async fn ssh_portal_prompts_before_copy_of_one_key() -> Result<()> {
    let local = ContentController::start().await?;
    let remote = ContentController::start().await?;
    for profile in [&local, &remote] {
        let config = profile.sandbox().grok_home().join("config.toml");
        let settings = fs::read_to_string(&config)?;
        fs::write(
            config,
            settings.replace("[models]", "[models]\ndisabled_models = []"),
        )?;
    }
    let tools = tempfile::tempdir()?;
    let account = |key: &str| {
        serde_json::json!({
            "key": key, "auth_mode": "api_key",
            "create_time": "2026-01-01T00:00:00Z", "user_id": ""
        })
    };
    let source = serde_json::json!({
        "platform/xai-direct": account("fixture-selected"),
        "platform/other": account("fixture-unrelated"),
    });
    let dest = serde_json::json!({ "platform/other": account("fixture-preserved") });
    let remote_auth = remote.sandbox().grok_home().join("auth.json");
    fs::write(
        local.sandbox().grok_home().join("auth.json"),
        source.to_string(),
    )?;
    fs::write(&remote_auth, dest.to_string())?;
    let mut pager = start_pager(&local, &remote, tools.path())?;
    local.set_response("LOCALREPLY");
    pager.wait_for_text("Quit", WAIT)?;
    submit(&mut pager, "LOCALQUESTION", "LOCALREPLY")?;
    submit(
        &mut pager,
        "/model xai-direct/grok-4.3 high",
        "Switched to Grok 4.3",
    )?;
    submit(&mut pager, "/ssh portal studio", "Copy key via SCP")?;
    assert!(!pager.screen_contents().contains("fixture-selected"));
    assert_eq!(fs::read_to_string(&remote_auth)?, dest.to_string());
    pager.inject_keys(b"C")?;
    pager
        .wait_for_text("Connected to studio", WAIT)
        .inspect_err(|_| eprintln!("{}", pager.screen_contents()))?;
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&remote_auth)?)?;
    assert_eq!(saved.as_object().unwrap().len(), 2);
    assert_eq!(saved["platform/xai-direct"]["key"], "fixture-selected");
    assert_eq!(saved["platform/other"]["key"], "fixture-preserved");
    pager.inject_keys(keys::CTRL_C)?;
    Ok(())
}

/// Purpose: Bind a personal token to the same Foundry on both machines.
/// Input: Two isolated profiles with different Foundry hostnames, then the same one.
/// Output: The transfer requires a matching hostname and a separate confirmation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts the real CLI in a PTY with isolated model servers"]
async fn ssh_portal_binds_the_token_to_the_foundry() -> Result<()> {
    let local = ContentController::start().await?;
    let remote = ContentController::start().await?;
    let tools = tempfile::tempdir()?;
    let local_home = local.sandbox().grok_home();
    let remote_home = remote.sandbox().grok_home();
    let config = fs::read_to_string(local_home.join("config.toml"))?;
    let settings = format!("{config}\n[palantir_aip]\nhostname = \"demo.invalid\"\n");
    fs::write(local_home.join("config.toml"), &settings)?;
    fs::write(
        remote_home.join("config.toml"),
        settings.replace("demo.invalid", "other.invalid"),
    )?;
    let path = "credentials/foundry-aip.token";
    let token = serde_json::json!({"hostname": "demo.invalid", "token": "fixture-selected"});
    fs::create_dir_all(local_home.join("credentials"))?;
    fs::write(local_home.join(path), token.to_string())?;
    let mut pager = start_pager(&local, &remote, tools.path())?;
    local.set_response("LOCALREPLY");
    pager.wait_for_text("Quit", WAIT)?;
    submit(&mut pager, "LOCALQUESTION", "LOCALREPLY")?;
    submit(
        &mut pager,
        "/model palantir-aip/claude-sonnet-5.5 high",
        "Switched to Claude Sonnet",
    )?;
    submit(&mut pager, "/ssh portal studio", "Model sign-in required")?;
    assert!(!pager.screen_contents().contains("Copy key"));
    assert!(!remote_home.join(path).exists());
    fs::write(remote_home.join("config.toml"), &settings)?;
    submit(&mut pager, "", "Copy key via SCP")?;
    assert!(pager.screen_contents().contains("demo.invalid"));
    assert!(!pager.screen_contents().contains("fixture-selected"));
    assert!(!remote_home.join(path).exists());
    pager.inject_keys(b"C")?;
    pager.wait_for_text("Connected to studio", WAIT)?;
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(remote_home.join(path))?)?;
    assert_eq!(saved, token);
    pager.inject_keys(keys::CTRL_C)?;
    Ok(())
}

/// Purpose: Check that a portal can recover from a rejected history item.
/// Input: Two profiles that use the same model endpoint, with different credentials.
/// Output: A remote reply after one retry with portable chat history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts the real CLI in a PTY and a loopback model server"]
async fn ssh_portal_recovers_rejected_history() -> Result<()> {
    let local = ContentController::start().await?;
    let remote = ContentController::start().await?;
    configure_shared_model(&local, &remote)?;
    let foreground = InferenceRequestMatcher::foreground(InferenceEndpoint::Responses);
    let first = local.expect_response("local answer", foreground, answer_with_history());
    let tools = tempfile::tempdir()?;
    let mut pager = start_pager(&local, &remote, tools.path())?;
    pager.wait_for_text("Quit", WAIT)?;
    submit(&mut pager, "LOCALQUESTION", "LOCALREPLY")?;
    first.assert_satisfied();
    submit(&mut pager, "/ssh portal studio", "Connected to studio")?;
    let rejection = SseEvent::data(
        r#"{"error":{"type":"invalid_request_error","code":"invalid_encrypted_content","message":"Cannot use this reasoning item."}}"#,
    );
    let failure = local.expect_response(
        "reject history",
        foreground,
        ScriptedResponse::sse(vec![rejection]),
    );
    local.set_response("REMOTEREPLY");
    submit(&mut pager, "REMOTEQUESTION", "REMOTEREPLY")?;
    let turns: Vec<_> = local
        .request_bodies()
        .into_iter()
        .filter(|body| body["input"].to_string().contains("REMOTEQUESTION"))
        .collect();
    failure.assert_satisfied();
    assert_eq!(turns.len(), 2);
    assert!(turns[0].to_string().contains("opaque-state"));
    let retry = turns[1]["input"].to_string();
    assert!(!retry.contains("opaque-state"));
    assert!(retry.contains("LOCALQUESTION") && retry.contains("LOCALREPLY"));
    pager.inject_keys(keys::CTRL_C)?;
    Ok(())
}

/// Purpose: Keep the route identical so the sampler attempts to reuse host-specific history.
/// Input: Two temporary profiles. Output: Two keys for the same test endpoint.
fn configure_shared_model(local: &ContentController, remote: &ContentController) -> Result<()> {
    for (side, key) in [(&local, "first-key"), (&remote, "second-key")] {
        let config = format!(
            r#"[ui]
language = "en"
[models]
default = "test-model"
allowed_models = []
[model.test-model]
model = "test-model"
api_backend = "responses"
api_key = "{key}"
base_url = "{}"
"#,
            local.url()
        );
        fs::write(side.sandbox().grok_home().join("config.toml"), config)?;
    }
    Ok(())
}

/// Purpose: Add a synthetic opaque item to an otherwise normal reply.
/// Input: A test model response. Output: A stream that saves the item with the chat.
fn answer_with_history() -> ScriptedResponse {
    let mut events =
        sse::responses_api_reasoning_and_text_events("summary", "LOCALREPLY", "test-model");
    for event in &mut events {
        if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&event.data)
            && value["type"] == "response.completed"
        {
            let item = &mut value["response"]["output"][0];
            item["id"] = "rs_prior".into();
            item["encrypted_content"] = "opaque-state".into();
            event.data = value.to_string();
        }
    }
    ScriptedResponse::sse(events)
}

/// Purpose: Run the real CLI with isolated state and no generic transport retries.
/// Input: The two profiles and a temporary tool directory. Output: The active terminal.
fn start_pager(
    local: &ContentController,
    remote: &ContentController,
    tools: &Path,
) -> Result<PtyHarness> {
    let binary = pager_binary()?;
    install_test_transport(tools, &binary)?;
    let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", tools.display());
    let remote_url = remote.url();
    let overrides = [
        ("PATH", path.as_str()),
        ("XAI_API_KEY", ""),
        ("GROK_MAX_RETRIES", "0"),
        ("GROK_TURN_TRANSIENT_RETRY", "0"),
        ("REMOTE_HOME", remote.home().to_str().unwrap()),
        (
            "REMOTE_STATE",
            remote.sandbox().grok_home().to_str().unwrap(),
        ),
        ("REMOTE_URL", remote_url.as_str()),
    ];
    PtyHarness::spawn_with_content_env_in_dir(
        &binary,
        40,
        110,
        local,
        &[],
        &overrides,
        Some(local.sandbox().workspace()),
    )
}

/// Purpose: Verify that both profiles can send a prompt after the transfer.
/// Input: The terminal and the test servers. Output: A conversation with three replies.
fn round_trip(
    pager: &mut PtyHarness,
    local: &ContentController,
    remote: &ContentController,
) -> Result<()> {
    pager.wait_for_text("Quit", WAIT)?;
    submit(pager, "LOCALQUESTION", "LOCALREPLY")?;
    fs::create_dir_all(remote.home().join("Projects/Atlas team's repo/.git"))?;
    submit(pager, "/ssh portal", "Host")?;
    submit(pager, "studio", "Copy & connect")?;
    pager.inject_keys(b"\t")?;
    pager.wait_for_text("Projects", WAIT)?;
    pager.wait_for_text("Access", WAIT)?;
    pager.inject_keys(b"Proj")?;
    pager.wait_for_text("Filter  Proj", WAIT)?;
    pager.inject_keys(b"\t")?;
    pager.wait_for_text("Places", WAIT)?;
    pager.inject_keys(keys::RIGHT)?;
    pager.wait_for_text("Atlas team's repo", WAIT)?;
    pager.inject_keys(keys::DOWN)?;
    submit(pager, "", "Copy & connect")?;
    pager.wait_for_text("Atlas team's repo", WAIT)?;
    submit(pager, "", "Connected to studio")?;
    submit(pager, "REMOTEQUESTION", "REMOTEREPLY")?;
    assert!(remote.request_bodies().iter().any(|body| {
        let body = body.to_string();
        body.contains("LOCALQUESTION")
            && body.contains("LOCALREPLY")
            && body.contains("REMOTEQUESTION")
    }));
    local.set_response("RETURNREPLY");
    submit(pager, "/ssh local", "Back on this computer")?;
    submit(pager, "RETURNQUESTION", "RETURNREPLY")?;
    assert!(local.request_bodies().iter().any(|body| {
        let body = body.to_string();
        body.contains("REMOTEREPLY") && body.contains("RETURNQUESTION")
    }));
    Ok(())
}

fn submit(pager: &mut PtyHarness, text: &str, reply: &str) -> Result<()> {
    if !text.is_empty() {
        pager.inject_keys(text.as_bytes())?;
    }
    pager.inject_keys(keys::ENTER)?;
    pager
        .wait_for_text(reply, WAIT)
        .inspect_err(|_| eprintln!("{}", pager.screen_contents()))?;
    eprintln!("observed {reply}");
    pager.wait_for_turn_idle(WAIT)
}

/// Purpose: Execute the exact remote shell command without access to an SSH account.
/// Input: The CLI binary. Output: An ssh stand-in that accepts only the test host.
fn install_test_transport(dir: &Path, binary: &Path) -> Result<()> {
    std::os::unix::fs::symlink(binary, dir.join("bladerunner"))?;
    let ssh = dir.join("ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
set -eu
while [ "$1" != "--" ]; do shift; done
[ "$2" = studio ] && [ "$#" = 3 ] || exit 255
export HOME="$REMOTE_HOME" BLADERUNNER_HOME="$REMOTE_STATE"
export GROK_AUTH_PATH="$REMOTE_STATE/auth.json"
export GROK_CLI_CHAT_PROXY_BASE_URL="$REMOTE_URL" GROK_XAI_API_BASE_URL="$REMOTE_URL"
export GROK_MODELS_BASE_URL="$REMOTE_URL"
cd "$HOME"
exec /bin/sh -c "$3"
"#,
    )?;
    fs::set_permissions(ssh, fs::Permissions::from_mode(0o700))?;
    let scp = dir.join("scp");
    fs::write(
        &scp,
        r#"#!/bin/sh
set -eu
while [ "$1" != "--" ]; do shift; done
[ "$#" = 3 ] || exit 1
case "$3" in
    studio:/tmp/bladerunner-*/key) exec cp "$2" "${3#studio:}" ;;
    *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(scp, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
