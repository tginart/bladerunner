// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// One Esc clears the draft. Up recalls the cleared text from history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn esc_clears_idle_prompt_and_records_history() {
    let content = start_mock_model().await;
    content.set_response(format!("{MOCK_RESPONSE_SENTINEL} done."));

    let mut harness = spawn_esc_double_press_pager(&content);

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");

    // Establish a real idle session first (so Esc runs the agent policy, not
    // welcome-screen handling), then type a fresh draft to clear.
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("first turn rendered");
    harness
        .wait_for_turn_idle(Duration::from_secs(15))
        .expect("turn idle");

    let draft = "ZZCLEARDRAFT";
    harness.inject_keys(draft.as_bytes()).expect("type draft");
    harness
        .wait_for_text(draft, Duration::from_secs(10))
        .expect("draft renders in the composer");

    harness.inject_keys(keys::ESC).expect("clear draft");
    wait_for_labels_absent(&mut harness, &[draft], Duration::from_secs(5));
    assert!(
        !harness.contains_text(draft),
        "one Esc must clear the draft\nscreen:\n{}",
        harness.screen_contents()
    );
    // The cleared text was recorded into prompt history: Up on the now-empty
    // prompt opens the history panel, whose list surfaces the cleared draft.
    harness.inject_keys(keys::UP).expect("open history panel");
    harness
        .wait_for_text(draft, Duration::from_secs(10))
        .expect("cleared draft recorded in prompt history");

    assert!(
        !harness.contains_text("panicked"),
        "pager panicked\nscreen:\n{}",
        harness.screen_contents()
    );

    quit_with_ctrl_c(&mut harness);
}
