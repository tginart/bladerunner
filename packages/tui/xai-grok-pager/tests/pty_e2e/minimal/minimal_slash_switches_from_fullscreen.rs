// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use crate::common::*;

/// Switch the same session to native scrollback without another startup or resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn minimal_slash_switches_from_fullscreen() {
    let content = ContentController::start().await.expect("start content");
    let sentinel = turn_sentinel(1);
    content.set_response(format!("{sentinel} fullscreen payload."));

    // Use one project directory for the complete live-session transition.
    let project = tempfile::tempdir().expect("create project dir");
    std::fs::create_dir_all(project.path().join(".git")).expect("create .git");

    let binary = pager_binary().expect("resolve pager binary");
    // Start fullscreen and answer the normal terminal capability probes.
    let mut harness = PtyHarness::spawn_with_content_in_dir(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &["--no-leader"],
        Some(project.path()),
    )
    .expect("spawn fullscreen pager");
    harness.set_respond_to_queries(true);

    harness
        .wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .expect("welcome text");

    // Establish a real session with content that the transition must preserve.
    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit turn");
    harness
        .wait_for_text(&sentinel, Duration::from_secs(30))
        .expect("mock response in fullscreen");

    // Pace the command so Enter accepts the slash action in the existing session.
    inject_keys_paced(&mut harness, b"/minimal");
    harness
        .wait_for_text(
            "Switch this session to minimal (scrollback-native) mode",
            Duration::from_secs(5),
        )
        .expect("slash dropdown offers /minimal");
    harness.update(Duration::from_millis(150));
    harness.inject_keys(b"\r").expect("submit /minimal");

    // The switch-back status proves that the same application reached minimal mode.
    harness
        .wait_for_text(MINIMAL_SWITCH_BACK_IDLE_SENTINEL, Duration::from_secs(45))
        .unwrap_or_else(|e| {
            panic!(
                "/minimal did not switch the live session: {e}\nscreen:\n{}",
                harness.screen_contents()
            )
        });
    harness
        .wait_for_full_text(&sentinel, Duration::from_secs(30))
        .unwrap_or_else(|e| {
            panic!(
                "prior turn must remain present after /minimal: {e}\nfull:\n{}",
                harness.full_text()
            )
        });

    let screen = harness.screen_contents();
    assert!(
        !screen.contains("Reopening session"),
        "a screen switch must not start a resume: {screen}"
    );
    assert!(harness.full_text().contains("Switched to minimal mode"));

    assert!(
        !harness.contains_text("panicked"),
        "pager panicked after /minimal\nscreen:\n{}",
        harness.screen_contents()
    );

    let continuation = turn_sentinel(2);
    content.set_response(format!("{continuation} still live after minimal switch."));
    harness
        .inject_keys(b"continue after minimal switch\r")
        .expect("submit second turn");
    harness
        .wait_for_full_text(&continuation, Duration::from_secs(30))
        .expect("same session answers after mode switch");

    let teardown_start = harness.raw_output().len();
    harness.inject_keys(b"\x11").expect("arm normal quit");
    harness.update(Duration::from_millis(200));
    harness.inject_keys(b"\x11").expect("confirm normal quit");
    let exit_code = harness
        .wait_for_exit_and_drain(Duration::from_secs(15), Duration::from_millis(500))
        .expect("normal exit and final terminal bytes");
    assert_eq!(exit_code, 0);
    let teardown = &harness.raw_output()[teardown_start..];
    let left_alternate = teardown
        .windows(b"\x1b[?1049l".len())
        .any(|bytes| bytes == b"\x1b[?1049l");
    assert!(
        !left_alternate,
        "normal minimal teardown must not restore the startup alternate screen"
    );
}
