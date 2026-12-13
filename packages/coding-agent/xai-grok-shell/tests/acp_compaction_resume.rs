//! Check the model context across a manual compaction and a cold session load.

mod acp_harness;

use acp_harness::{
    AutoApproveClient, connect_and_auth, ext_method, new_session, prompt_turn, run_agent_test,
};
use agent_client_protocol::{self as acp, Agent as _};
use serde_json::json;
use xai_grok_shell::session::{info::Info, persistence::session_dir};

#[test]
fn compact_close_and_reopen() {
    run_agent_test(|cwd, mock| async move {
        let (conn, _) = connect_and_auth(AutoApproveClient, "compaction-resume-test").await;
        let id = new_session(&conn, &cwd).await;
        let info = || ext_method(&conn, "x.ai/session/info", json!({ "sessionId": id }));
        let original = "Detailed working notes from before compaction.";
        mock.set_response(original.repeat(180));
        prompt_turn(&conn, &id, "Write the working notes.").await;
        let before = info().await;
        let signals = session_dir(&Info {
            id: id.clone(),
            cwd: before["result"]["cwd"].as_str().unwrap().to_owned(),
        })
        .join("signals.json");
        let old_signals = std::fs::read(&signals).unwrap();

        let summary = "Retain the decision to use the western entrance.";
        mock.set_response(summary.repeat(16));
        prompt_turn(&conn, &id, "/compact").await;
        let compacted = info().await["result"]["context"].clone();
        assert_eq!(compacted["compactionCount"], 1);
        assert!(compacted["used"].as_u64().unwrap() > 0);

        conn.close_session(acp::CloseSessionRequest::new(id.clone()))
            .await
            .unwrap();
        let transcript = std::fs::read_to_string(signals.with_file_name("updates.jsonl")).unwrap();
        let mut compact_events = Vec::new();
        for line in transcript.lines() {
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            let update = &record["params"]["update"];
            if update["sessionUpdate"] == "user_message_chunk"
                && update["content"]["text"] == "/compact"
            {
                compact_events.push("command");
            } else if update["sessionUpdate"] == "auto_compact_completed" {
                compact_events.push("completed");
            }
        }
        assert_eq!(compact_events, ["command", "completed"]);
        conn.load_session(acp::LoadSessionRequest::new(id.clone(), cwd.clone()))
            .await
            .unwrap();
        let loaded = info().await["result"]["context"].clone();
        conn.close_session(acp::CloseSessionRequest::new(id.clone()))
            .await
            .unwrap();
        // Older versions left the previous turn's statistics on disk after /compact.
        std::fs::write(signals, old_signals).unwrap();
        conn.resume_session(acp::ResumeSessionRequest::new(id.clone(), cwd))
            .await
            .unwrap();
        let resumed = info().await["result"]["context"].clone();

        mock.set_response("Done.");
        prompt_turn(&conn, &id, "Continue after reopening.").await;
        let request = mock
            .request_bodies()
            .into_iter()
            .rev()
            .map(|body| body.to_string())
            .find(|body| body.contains("Continue after reopening."))
            .expect("follow-up model request");
        assert!(request.contains(summary));
        assert!(!request.contains(original));
        for context in [loaded, resumed] {
            assert_eq!(context["used"], compacted["used"]);
            assert_eq!(context["compactionCount"], compacted["compactionCount"]);
        }
    });
}
