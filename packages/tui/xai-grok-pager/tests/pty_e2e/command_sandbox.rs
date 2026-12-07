//! Purpose: Verify the opt-in CLI command boundary with the selected current binary.
//! Input: A synthetic home, project files, and a local mock inference server.
//! Output: A denied read proof and complete host inference responses.

use super::common::*;

const DONE: &str = "COMMAND_SANDBOX_HOST_INFERENCE_DONE";
const SECRET_MARKER: &str = "synthetic-command-sandbox-secret";

/*
Purpose: Verify that command enforcement preserves host inference under automatic approval.
Input: An isolated HOME, a protected fixture, and the selected community binary.
Output: A blocked-read proof with no captured fixture bytes and a complete model response.
*/
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "macOS PTY e2e; use the current PAGER_BINARY and --ignored"]
async fn opt_in_sandbox_blocks_command_reads_and_keeps_host_inference() {
    let content = ContentController::start().await.expect("start content");
    let project = content.home().join("sandbox project");
    let protected_dir = content.home().join(".ssh");
    std::fs::create_dir_all(&project).expect("create synthetic project");
    std::fs::create_dir_all(&protected_dir).expect("create synthetic protected directory");
    let protected = protected_dir.join("sandbox fixture");
    std::fs::write(&protected, SECRET_MARKER).expect("write synthetic protected fixture");
    let capture = project.join("capture");
    let proof = project.join("proof");
    let command = format!(
        "if /bin/cat {} > {}; then printf '%s' escaped > {}; \
         else printf '%s' blocked > {}; fi",
        quote_path(&protected),
        quote_path(&capture),
        quote_path(&proof),
        quote_path(&proof),
    );
    let tool_turn = expect_tool_turn(
        &content,
        "call_command_sandbox_read",
        "run_terminal_cmd",
        json!({
            "command": command,
            "description": "Check the isolated command sandbox read boundary",
            "timeout": 10_000,
            "is_background": false,
        })
        .to_string(),
    );
    let mut done_turn = content.expect_agent_turn("host inference after denied read", DONE);

    let binary = pager_binary().expect("resolve current pager binary");
    let mut harness = PtyHarness::spawn_with_content_env_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--trust", "--always-approve"],
        &[("BLADERUNNER_COMMAND_SANDBOX", "1")],
        Some(&project),
    )
    .expect("spawn opt-in command sandbox pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness
        .inject_keys(b"check the isolated sandbox fixture\r")
        .expect("submit fixture prompt");
    harness
        .wait_for_text(DONE, Duration::from_secs(60))
        .unwrap_or_else(|_| {
            panic!(
                "host inference did not finish after the sandbox command; screen:\n{}",
                harness.screen_contents()
            )
        });
    tokio::time::timeout(Duration::from_secs(5), done_turn.wait_satisfied())
        .await
        .expect("host inference response completes within the deadline");
    tool_turn.assert_satisfied();
    done_turn.assert_satisfied();
    assert!(
        content.request_count() >= 2,
        "both model turns reached the host"
    );
    assert_eq!(
        std::fs::read(&proof).expect("the actual command writes its project proof"),
        b"blocked",
        "the selected binary must enforce the opt-in kernel read boundary",
    );
    let captured = std::fs::read_to_string(&capture)
        .expect("the actual command creates its project capture through redirection");
    assert!(
        !captured.contains(SECRET_MARKER),
        "the protected synthetic fixture must not reach the project capture",
    );
    harness.quit().expect("clean quit");
}

fn quote_path(path: &Path) -> String {
    let path = path.to_str().expect("synthetic fixture path is UTF-8");
    format!("'{}'", path.replace('\'', "'\\''"))
}
