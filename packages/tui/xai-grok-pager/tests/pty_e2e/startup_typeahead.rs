//! Prompt text typed during process launch must survive terminal initialization.

use super::common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real community binary; set PAGER_BINARY and run --ignored"]
async fn startup_typeahead_submits_the_complete_prompt() {
    let content = ContentController::start().await.expect("mock inference");
    content.set_response("STARTUPREPLAYOK");
    let binary = pager_binary().expect("current binary");
    let mut harness =
        PtyHarness::spawn_with_content(&binary, DEFAULT_ROWS, DEFAULT_COLS, &content, &[])
            .expect("spawn pager");
    harness
        .inject_keys(b"startup prompt\r")
        .expect("immediate prompt");
    harness
        .wait_for_text("STARTUPREPLAYOK", Duration::from_secs(45))
        .expect("startup input reaches inference without a second send");
    harness.quit().expect("clean terminal teardown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real community binary; set PAGER_BINARY and run --ignored"]
async fn startup_typeahead_and_fast_terminal_reply_stay_separate() {
    let content = ContentController::start().await.expect("mock inference");
    content.set_response("STARTUPPROBEREPLAYOK");
    let binary = pager_binary().expect("current binary");
    let mut harness = PtyHarness::spawn_with_content_env(
        &binary,
        DEFAULT_ROWS,
        DEFAULT_COLS,
        &content,
        &[],
        &[("TERM_PROGRAM", "WezTerm"), ("TERM_PROGRAM_VERSION", "")],
    )
    .expect("spawn pager");
    harness
        .inject_keys(b"startup probe prompt\r")
        .expect("early prompt");
    let deadline = Instant::now() + WELCOME_TIMEOUT;
    while !harness
        .raw_output()
        .windows(5)
        .any(|bytes| bytes == b"\x1b[>0q")
    {
        assert!(Instant::now() < deadline, "terminal probe was not sent");
        harness.update(Duration::from_millis(1));
    }
    harness
        .inject_keys(b"\x1bP>|PtyHarnessTerm 9.9\x1b\\")
        .expect("fast probe reply");
    harness
        .wait_for_text("STARTUPPROBEREPLAYOK", Duration::from_secs(45))
        .expect("startup prompt completes");
    let messages = all_user_messages(&content);
    assert!(
        messages
            .iter()
            .any(|text| text.contains("startup probe prompt"))
    );
    assert!(
        messages.iter().all(|text| !text.contains("PtyHarnessTerm")),
        "{messages:?}"
    );
    assert!(!harness.contains_text(">|PtyHarnessTerm"));
    harness.quit().expect("clean terminal teardown");
}
