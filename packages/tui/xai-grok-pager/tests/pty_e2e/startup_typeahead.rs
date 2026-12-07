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
