// Per-test-case module for the `pty_e2e` integration test crate.
#[allow(unused_imports)]
use crate::common::*;

/// Switch a live minimal session to fullscreen, preserve its history, and send another turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn minimal_slash_switches_to_fullscreen() {
    let content = ContentController::start().await.expect("start content");
    let sentinel = turn_sentinel(1);
    content.set_response(format!("{sentinel} minimal payload."));

    let project = tempfile::tempdir().expect("create project dir");
    std::fs::create_dir_all(project.path().join(".git")).expect("create .git");

    let mut harness =
        spawn_minimal_in_dir(&content, DEFAULT_ROWS, DEFAULT_COLS, &[], project.path());
    wait_minimal_ready(&mut harness);

    harness
        .inject_keys(format!("{PROMPT}\r").as_bytes())
        .expect("submit turn");
    harness
        .wait_for_full_text(&sentinel, Duration::from_secs(30))
        .expect("turn committed in minimal");

    // Switch back to fullscreen. Wait for the dropdown row so Enter confirms
    // the command (not a bare paste of the text).
    inject_keys_paced(&mut harness, b"/fullscreen");
    harness
        .wait_for_text(
            "Switch this session to fullscreen mode",
            Duration::from_secs(5),
        )
        .expect("slash dropdown offers /fullscreen");
    harness.update(Duration::from_millis(150));
    harness.inject_keys(b"\r").expect("submit /fullscreen");

    // Prior turn content is already on the minimal screen, so we cannot use
    // `wait_for_text(sentinel)` as the transition signal — it would return
    // immediately. Wait until the minimal idle status line is gone (proves we
    // left scrollback-native mode) while the prior turn remains visible.
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        harness.update(Duration::from_millis(100));
        let screen = harness.screen_contents();
        let left_minimal = !screen.contains(MINIMAL_IDLE_SENTINEL)
            && !screen.contains(MINIMAL_SWITCH_BACK_IDLE_SENTINEL)
            && !screen.contains("Switch this session to fullscreen mode");
        let history_present = screen.contains(&sentinel) || harness.full_text().contains(&sentinel);
        if left_minimal && history_present {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "/fullscreen did not leave minimal mode with history intact\nscreen:\n{}\nfull:\n{}",
                harness.screen_contents(),
                harness.full_text()
            );
        }
    }

    assert!(
        !harness.contains_text("panicked"),
        "pager panicked after /fullscreen\nscreen:\n{}",
        harness.screen_contents()
    );

    // A session-scoped switch must not persist the global screen mode.
    let config_path = content.home().join(".grok").join("config.toml");
    // Brief settle so a fire-and-forget write would have landed if still present.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        harness.update(Duration::from_millis(100));
    }
    let body = std::fs::read_to_string(&config_path).unwrap_or_default();
    assert!(
        !body.contains("screen_mode"),
        "/fullscreen must not persist [ui] screen_mode; config.toml:\n{body}"
    );

    let screen = harness.screen_contents();
    assert!(
        !screen.contains("Reopening session"),
        "a live switch must not resume: {screen}"
    );
    let continuation = turn_sentinel(2);
    content.set_response(format!(
        "{continuation} still live after fullscreen switch."
    ));
    harness
        .inject_keys(b"continue after fullscreen switch\r")
        .expect("submit second turn");
    harness
        .wait_for_text(&continuation, Duration::from_secs(30))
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
        left_alternate,
        "normal fullscreen teardown must leave the alternate screen"
    );
}
