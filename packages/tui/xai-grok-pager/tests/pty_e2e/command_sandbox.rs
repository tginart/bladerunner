//! Purpose: Verify the fresh and resumed CLI command boundary with the current binary.
//! Input: A synthetic home, project files, and a local mock inference server.
//! Output: A denied read proof and complete host inference responses.

use super::common::*;

const DONE: &str = "COMMAND_SANDBOX_HOST_INFERENCE_DONE";
const SECRET_MARKER: &str = "synthetic-command-sandbox-secret";

/*
Purpose: Verify that a saved command boundary survives a cold resume with the local default off.
Input: An isolated HOME, a protected fixture, and the selected community binary.
Output: A blocked-read proof with no captured fixture bytes and a complete model response.
*/
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "macOS PTY e2e; use the current PAGER_BINARY and --ignored"]
async fn opt_in_sandbox_blocks_command_reads_and_keeps_host_inference() {
    let content = ContentController::start().await.expect("start content");
    let project = content.home().join("sandbox project's workspace");
    let protected_dir = content.home().join(".ssh");
    std::fs::create_dir_all(&project).expect("create synthetic project");
    std::fs::create_dir_all(&protected_dir).expect("create synthetic protected directory");
    let protected = protected_dir.join("sandbox fixture");
    std::fs::write(&protected, SECRET_MARKER).expect("write synthetic protected fixture");
    let binary = pager_binary().expect("resolve current pager binary");
    let runs: [(&str, &str, &[&str]); 2] = [
        ("fresh", "1", &["--trust", "--always-approve"]),
        (
            "resumed",
            "0",
            &["--trust", "--always-approve", "--continue"],
        ),
    ];
    let mut previous_done: Option<String> = None;
    for (attempt, local_default, arguments) in runs {
        let capture = project.join(format!("{attempt} capture"));
        let proof = project.join(format!("{attempt} proof"));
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
            &format!("call_command_sandbox_read_{attempt}"),
            "run_terminal_cmd",
            json!({
                "command": command,
                "description": "Check the isolated command sandbox read boundary",
                "timeout": 10_000,
                "is_background": false,
            })
            .to_string(),
        );
        let done = format!("{DONE}_{attempt}");
        let mut done_turn =
            content.expect_agent_turn(format!("host inference after {attempt} denied read"), &done);
        let mut harness = PtyHarness::spawn_with_content_env_in_dir(
            &binary,
            DEFAULT_ROWS,
            DEFAULT_COLS,
            &content,
            arguments,
            &[("BLADERUNNER_COMMAND_SANDBOX", local_default)],
            Some(&project),
        )
        .expect("spawn command sandbox pager");
        if let Some(previous_done) = previous_done.as_deref() {
            harness
                .wait_for_full_text(previous_done, RESUME_TIMEOUT)
                .expect("cold --continue restores the first protected session");
        } else {
            harness
                .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
                .expect("welcome");
        }
        harness
            .inject_keys(b"check the isolated sandbox fixture\r")
            .expect("submit fixture prompt");
        harness
            .wait_for_full_text(&done, Duration::from_secs(60))
            .unwrap_or_else(|_| {
                panic!(
                    "host inference did not finish after the {attempt} sandbox command; screen:\n{}",
                    harness.screen_contents()
                )
            });
        tokio::time::timeout(Duration::from_secs(5), done_turn.wait_satisfied())
            .await
            .expect("host inference response completes within the deadline");
        tool_turn.assert_satisfied();
        done_turn.assert_satisfied();
        assert_eq!(
            std::fs::read(&proof).expect("the actual command writes its project proof"),
            b"blocked",
            "the {attempt} command must retain the opt-in kernel read boundary",
        );
        let captured = std::fs::read_to_string(&capture)
            .expect("the actual command creates its project capture through redirection");
        assert!(
            !captured.contains(SECRET_MARKER),
            "the protected synthetic fixture must not reach the {attempt} project capture",
        );
        harness
            .wait_for_turn_idle(Duration::from_secs(15))
            .expect("the completed tool turn becomes idle before quit");
        harness.inject_keys(b"\x11").expect("request clean quit");
        harness.update(Duration::from_millis(200));
        harness.inject_keys(b"\x11").expect("confirm clean quit");
        harness.quit().expect("reap the completed pager");
        previous_done = Some(done);
    }
    assert!(
        content.request_count() >= 4,
        "all model turns reached the host"
    );
}

fn quote_path(path: &Path) -> String {
    let path = path.to_str().expect("synthetic fixture path is UTF-8");
    format!("'{}'", path.replace('\'', "'\\''"))
}
