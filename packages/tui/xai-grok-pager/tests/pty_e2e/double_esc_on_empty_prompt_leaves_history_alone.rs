// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// After a turn, double Esc on an empty prompt leaves history alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn double_esc_on_empty_prompt_leaves_history_alone() {
    let content = start_mock_model().await;
    content.set_response(format!("{MOCK_RESPONSE_SENTINEL} done."));

    let mut harness = spawn_esc_double_press_pager(&content);

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");

    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("turn rendered (has a user turn)");
    harness
        .wait_for_turn_idle(Duration::from_secs(15))
        .expect("turn idle");

    for _ in 0..2 {
        harness.inject_keys(keys::ESC).expect("Esc");
        harness.update(Duration::from_millis(250));
    }
    assert!(!harness.contains_text("press again"));
    assert!(!harness.contains_text("Rewind to which turn?"));
    harness.inject_keys(b"/rewind\r").expect("explicit rewind");
    harness
        .wait_for_text("Rewind to which turn?", Duration::from_secs(10))
        .expect("the rewind command still works");
    harness.inject_keys(keys::ESC).expect("dismiss rewind");
    harness
        .wait_for_text_absent("Rewind to which turn?", Duration::from_secs(5))
        .expect("dismiss picker");
    harness.quit().expect("clean quit");
}
