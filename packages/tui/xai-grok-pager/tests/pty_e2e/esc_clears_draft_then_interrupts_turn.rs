// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// Purpose: Verify the prompt shortcuts while the agent streams a response.
/// Input: A draft, two separate Esc presses, and Ctrl+C.
/// Output: The first Esc clears the draft. The second stops the turn. Ctrl+C quits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn esc_clears_draft_then_interrupts_turn() {
    let content = start_mock_model().await;
    // Long paced stream so the turn is still visibly running when Esc lands.
    let long_response = format!(
        "{MOCK_RESPONSE_SENTINEL} {}",
        "streaming filler words for the cancellation window. ".repeat(120)
    );
    content.set_response(long_response);
    content.set_chunk_delay(Some(Duration::from_millis(50)));

    let mut harness = spawn_esc_double_press_pager(&content);

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");

    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("stream started");

    harness.inject_keys(b"CLEARME").expect("type first draft");
    harness
        .wait_for_text("CLEARME", Duration::from_secs(5))
        .expect("draft");
    harness.inject_keys(keys::ESC).expect("first Esc");
    harness
        .wait_for_text_absent("CLEARME", Duration::from_secs(5))
        .expect("one Esc must clear the draft");
    harness
        .wait_for_text("again to cancel", Duration::from_secs(5))
        .expect("turn still active");
    assert!(!harness.contains_text("Turn cancelled by user"));
    harness.inject_keys(keys::ESC).expect("second Esc");
    harness
        .wait_for_text("Turn cancelled by user", Duration::from_secs(15))
        .expect("cancel marker");
    quit_with_ctrl_c(&mut harness);
}
