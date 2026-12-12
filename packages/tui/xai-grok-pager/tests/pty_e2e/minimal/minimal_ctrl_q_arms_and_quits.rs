// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use crate::common::*;

/// Minimal mode puts the Ctrl+Q quit confirmation under the prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn minimal_ctrl_q_arms_and_quits() {
    let content = ContentController::start().await.expect("start content");
    let mut harness = spawn_minimal(&content);
    wait_minimal_ready(&mut harness);

    harness.inject_keys(keys::CTRL_C).expect("idle Ctrl+C");
    harness.update(Duration::from_millis(200));
    assert!(!harness.contains_text("again to quit"));

    harness.inject_keys(b"\x11").expect("inject Ctrl+Q");
    harness
        .wait_for_text("again to quit", Duration::from_secs(5))
        .unwrap_or_else(|e| {
            panic!(
                "quit-confirmation hint expected after first Ctrl+Q: {e}\nscreen:\n{}",
                harness.screen_contents()
            )
        });

    // Second Ctrl+Q within the confirm window exits the process.
    harness.inject_keys(b"\x11").expect("inject Ctrl+Q again");
    let exit = harness
        .wait_exit_code(Duration::from_secs(5))
        .expect("wait for minimal pager exit");
    assert!(
        matches!(exit, PtyExitPoll::Exited(_) | PtyExitPoll::PendingStatus),
        "second Ctrl+Q should quit minimal, got {exit:?}\nscreen:\n{}",
        harness.screen_contents()
    );
}
