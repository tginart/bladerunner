// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use super::common::*;

/// Idle-input regression (enterprise deploy report): after a turn completes and the
/// session goes idle, a keystroke must echo promptly. The pager used to rely on
/// an always-on `tracing_rx` animation tick to wake the parked event loop;
/// removing it exposed that crossterm's
/// `EventStream` strands its waker when its `next()` future is dropped by a
/// losing `select!` arm (crossterm #936), so idle input was not serviced until
/// an unrelated poll timer fired. Reading input on a dedicated thread behind a
/// cancellation-safe channel fixes the wake; this test FAILS without that fix.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn input_echoes_at_idle_prompt() {
    let content = start_mock_model().await;
    content.set_response(format!("{MOCK_RESPONSE_SENTINEL} short idle reply."));

    let binary = pager_binary().expect("resolve pager binary");
    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &[])
            .expect("spawn pager with content");

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");

    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit prompt");
    harness
        .wait_for_text(MOCK_RESPONSE_SENTINEL, Duration::from_secs(30))
        .expect("response on screen");

    // Let the turn finish and post-turn animation settle so the loop goes fully
    // idle (needs_animation() == false) and parks. 3s reliably reaches true idle
    // here — the guard was empirically red->green at this settle.
    harness.update(Duration::from_secs(3));

    // Type a distinctive marker at the idle prompt (no Enter): it must echo.
    const TYPED: &str = "ZZIDLEKEYSTROKEZZ";
    harness.inject_keys(TYPED.as_bytes()).expect("type at idle");

    if harness
        .wait_for_text(TYPED, Duration::from_secs(2))
        .is_err()
    {
        panic!(
            "typed text did not echo at an idle prompt within 2s: the parked event loop \
             was not woken by input (idle wake regression).\nscreen:\n{}",
            harness.screen_contents()
        );
    }

    quit_with_ctrl_c(&mut harness);
}

/// Ctrl+C must exit without a second key while the server still has work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn ctrl_c_quits_during_stream() {
    let content = start_mock_model().await;
    let _turn = content.expect_agent_turn_blocked("active turn", "QUITWHILEBUSY");
    let binary = pager_binary().expect("current binary");
    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &[])
            .expect("spawn pager");
    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome");
    harness.inject_keys(b"go\r").expect("submit prompt");
    harness
        .wait_for_text("QUITWHILEBUSY", Duration::from_secs(30))
        .expect("active turn");
    quit_with_ctrl_c(&mut harness);
}
