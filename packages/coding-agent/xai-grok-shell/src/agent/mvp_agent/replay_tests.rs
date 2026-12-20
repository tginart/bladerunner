//! Replay of records earlier builds wrote, asserted on what reaches the client.

use std::io::Write;
use std::path::Path;

use agent_client_protocol as acp;
use serde_json::Value;

use super::MvpAgent;
use crate::session::info::Info;
use crate::session::{interrupted_turn, persistence};
use crate::tools::task_completed_frame::FRAME_MAX_BYTES;
use xai_acp_lib::{AcpAgentGatewaySender as GatewaySender, AcpClientMessage};
use xai_grok_paths::AbsPathBuf;

/*
Purpose: Verify that a partial UTF-8 write does not hide other transcript rows.
Input: A saved prompt, a partial reply, recovery, and a later turn.
Output: Both cold and delta replay deliver the correct messages in order.
*/
#[tokio::test]
async fn replay_survives_a_torn_utf8_row_across_cold_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let info = Info {
        id: acp::SessionId::new("s"),
        cwd: dir.path().to_string_lossy().into_owned(),
    };
    let model = acp::ModelId::new("test-model");
    let summary = persistence::Summary::new(&info, model.clone()).unwrap();
    let handle = persistence::new_with_explicit_dir(&info, dir.path().to_owned(), model)
        .await
        .unwrap();
    let path = dir.path().join("updates.jsonl");
    std::fs::write(
        dir.path().join("events.jsonl"),
        r#"{"type":"turn_started","prompt_id":"p1"}"#,
    )
    .unwrap();
    let prompt = message_line("user_message_chunk", "café");
    let reply = message_line("agent_message_chunk", "hello");
    let torn = message_line("agent_message_chunk", "🌎");
    let cut = torn.find('🌎').unwrap() + 2;
    let mut bytes = format!("{prompt}\n{reply}\n").into_bytes();
    bytes.extend_from_slice(&torn.as_bytes()[..cut]);
    std::fs::write(&path, &bytes).unwrap();
    interrupted_turn::record(&info.id, &summary, &path, &handle)
        .await
        .unwrap();

    let (offset, messages) = cold_replay(&info, &path).await;
    assert_eq!(messages, ["café", "hello", "interrupted"]);
    assert_eq!(offset, path.metadata().unwrap().len());

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{}", message_line("user_message_chunk", "retry")).unwrap();
    writeln!(file, "{}", message_line("agent_message_chunk", "done ✓")).unwrap();
    drop(file);

    let (agent, mut rx) = build_agent_with_gateway();
    let expected = ["café", "hello", "interrupted", "retry", "done ✓"];
    for (start, expected) in [(0, &expected[..]), (offset, &expected[3..])] {
        let completions = agent.replay_session_updates_from_offset_enqueue(
            &info.id,
            &Some(path.clone()),
            start,
            None,
            None,
            /*mark_replay*/ true,
        );
        let messages: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(replayed_message)
            .collect();
        assert_eq!(messages, expected);
        assert_eq!(completions.len(), expected.len());
    }

    let (end, messages) = cold_replay(&info, &path).await;
    assert_eq!(messages, expected);
    assert_eq!(end, path.metadata().unwrap().len());
    assert!(std::fs::read(&path).unwrap().starts_with(&bytes));
}

fn message_line(kind: &str, text: &str) -> String {
    serde_json::json!({
        "method": "session/update",
        "params": {"sessionId": "s", "update": {
            "sessionUpdate": kind, "content": {"type": "text", "text": text}
        }}
    })
    .to_string()
}

/*
Purpose: Read the transcript through a fresh agent and acknowledge each notification.
Input: The session and its transcript path.
Output: The byte offset for delta replay and the messages that reached the client.
*/
async fn cold_replay(info: &Info, path: &Path) -> (u64, Vec<String>) {
    let (agent, mut rx) = build_agent_with_gateway();
    let cwd = AbsPathBuf::new(info.cwd.as_str().into()).unwrap();
    let path = Some(path.to_owned());
    let replay = agent.replay_session_updates(&info.id, &cwd, &path, None, None, None);
    tokio::pin!(replay);
    let mut messages = Vec::new();
    loop {
        tokio::select! {
            result = &mut replay => return (result.unwrap().1, messages),
            Some(msg) = rx.recv() => messages.push(replayed_message(msg)),
        }
    }
}

/*
Purpose: Acknowledge a replay notification and extract its visible text or stop reason.
Input: A message from the client gateway.
Output: The text or stop reason for the expected session update.
*/
fn replayed_message(message: AcpClientMessage) -> String {
    match message {
        AcpClientMessage::SessionNotification(args) => {
            args.response_tx.send(Ok(())).unwrap();
            let update = serde_json::to_value(args.request.update).unwrap();
            update["content"]["text"].as_str().unwrap().to_owned()
        }
        AcpClientMessage::ExtNotification(args) => {
            args.response_tx.send(Ok(())).unwrap();
            let params: Value = serde_json::from_str(args.request.params.get()).unwrap();
            assert_eq!(params["update"]["prompt_id"], "p1");
            params["update"]["stop_reason"].as_str().unwrap().to_owned()
        }
        other => panic!("unexpected replay notification: {other:?}"),
    }
}

/// The record is built from the real notification type, so renaming a field
/// the refit looks up by name fails this test rather than silently putting
/// oversized lines back on the wire.
#[tokio::test]
async fn replay_shrinks_an_oversized_completion() {
    let (agent, mut rx) = build_agent_with_gateway();
    let line = replay_line(&recorded_completion("Z".repeat(2 * 1024 * 1024)));

    agent.forward_raw_replay_line(
        &line,
        /*persist_data*/ None,
        /*target_client_id*/ None,
        /*mark_replay*/ false,
        &mut crate::session::storage::ReplayToolCollapser::new(),
    );

    let params = next_ext_notification_params(&mut rx).expect("the record must still be sent");
    assert!(
        params.len() <= FRAME_MAX_BYTES,
        "replayed {} bytes",
        params.len()
    );
    assert!(
        params.contains("/tmp/bg-old.log"),
        "the log pointer is kept"
    );
    assert!(
        params.contains("keep me"),
        "a field this build does not model must survive the refit"
    );
}

fn recorded_completion(output: String) -> Value {
    use crate::extensions::notification::{SessionNotification, SessionUpdate};

    let notification = SessionNotification {
        session_id: acp::SessionId::new("s"),
        update: SessionUpdate::TaskCompleted {
            task_snapshot: xai_grok_tools::types::TaskSnapshot {
                task_id: "bg-old".to_string(),
                command: "grep -r pattern .".to_string(),
                display_command: None,
                cwd: "/workspace".to_string(),
                start_time: std::time::SystemTime::now(),
                end_time: Some(std::time::SystemTime::now()),
                output,
                output_file: std::path::PathBuf::from("/tmp/bg-old.log"),
                truncated: false,
                output_total_bytes: 0,
                exit_code: Some(0),
                signal: None,
                completed: true,
                block_waited: false,
                explicitly_killed: false,
                kind: Default::default(),
                owner_session_id: None,
                description: None,
                is_backgrounded: true,
            },
            will_wake: false,
        },
        meta: None,
    };
    let mut record = serde_json::to_value(&notification).expect("serialize");
    record["update"]["task_snapshot"]["a_field_from_another_build"] =
        Value::String("keep me".to_string());
    record
}

fn replay_line(record: &Value) -> String {
    serde_json::json!({ "method": "_x.ai/session/update", "params": record }).to_string()
}

/// The branch a plain resume takes: `_meta` is added to the record, so the fit
/// has to happen after that and not before.
#[tokio::test]
async fn a_marked_replay_is_fitted_after_its_metadata_is_added() {
    let (agent, mut rx) = build_agent_with_gateway();
    let line = replay_line(&recorded_completion("Z".repeat(2 * 1024 * 1024)));
    let persist = serde_json::json!({ "padding": "p".repeat(8 * 1024) });

    agent.forward_raw_replay_line(
        &line,
        Some(&persist),
        /*target_client_id*/ None,
        /*mark_replay*/ true,
        &mut crate::session::storage::ReplayToolCollapser::new(),
    );

    let params = next_ext_notification_params(&mut rx).expect("the record must still be sent");
    assert!(
        params.len() <= FRAME_MAX_BYTES,
        "replayed {} bytes once the metadata was added",
        params.len()
    );
    assert!(params.contains("isReplay"));
}

/// A completion nothing can shrink is dropped, because sending it is what
/// closes the connection.
#[tokio::test]
async fn replay_drops_a_completion_nothing_can_shrink() {
    let (agent, mut rx) = build_agent_with_gateway();
    let mut record = recorded_completion(String::new());
    record["update"]["task_snapshot"]["task_id"] = Value::String("t".repeat(2 * FRAME_MAX_BYTES));
    let line = replay_line(&record);

    agent.forward_raw_replay_line(
        &line,
        /*persist_data*/ None,
        /*target_client_id*/ None,
        /*mark_replay*/ false,
        &mut crate::session::storage::ReplayToolCollapser::new(),
    );

    assert!(next_ext_notification_params(&mut rx).is_none());
}

#[tokio::test]
async fn replay_forwards_records_within_the_limit_untouched() {
    let (agent, mut rx) = build_agent_with_gateway();
    let record = recorded_completion("hi\n".to_string());
    let line = replay_line(&record);

    agent.forward_raw_replay_line(
        &line,
        /*persist_data*/ None,
        /*target_client_id*/ None,
        /*mark_replay*/ false,
        &mut crate::session::storage::ReplayToolCollapser::new(),
    );

    let params = next_ext_notification_params(&mut rx).expect("forwarded");
    assert_eq!(params, serde_json::to_string(&record).unwrap());
}

#[tokio::test]
async fn replay_leaves_other_oversized_records_alone() {
    let (agent, mut rx) = build_agent_with_gateway();

    let recorded = format!(
        r#"{{"sessionId":"s","update":{{"sessionUpdate":"subagent_spawned","subagent_id":"{}"}}}}"#,
        "x".repeat(64 * 1024)
    );
    let line = format!(r#"{{"method":"_x.ai/session/update","params":{recorded}}}"#);
    agent.forward_raw_replay_line(
        &line,
        /*persist_data*/ None,
        /*target_client_id*/ None,
        /*mark_replay*/ false,
        &mut crate::session::storage::ReplayToolCollapser::new(),
    );

    let params = next_ext_notification_params(&mut rx).expect("forwarded");
    assert_eq!(params, recorded);
}

#[tokio::test]
async fn parent_replay_does_not_emit_meta_less_unfinished_tool_call() {
    let (agent, mut rx) = build_agent_with_gateway();
    let mut collapser = crate::session::storage::ReplayToolCollapser::new();
    let tool = r#"{"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"bash","status":"pending"},"_meta":{"eventId":"s-1"}}}"#;
    let start = r#"{"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"ls"},"_meta":{"eventId":"s-2"}}}"#;
    agent.forward_raw_replay_line(tool, None, None, false, &mut collapser);
    agent.forward_raw_replay_line(start, None, None, false, &mut collapser);
    assert_eq!(collapser.pending_len(), 1);
    assert!(
        rx.try_recv().is_err(),
        "parent must not synthesize a meta-less ToolCall at EOF"
    );
}

/// Stale-task reconciliation on a cold load builds its completion from a
/// recorded command of any size, so its line is measured like the rest.
#[tokio::test]
async fn a_stale_task_completion_is_frame_bounded() {
    let (agent, mut rx) = build_agent_with_gateway();
    let dir = tempfile::tempdir().unwrap();
    let line = format!(
        r#"{{"timestamp":1,"method":"_x.ai/session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"task_backgrounded","task_id":"stale-1","command":"{}","cwd":"/tmp"}}}}}}"#,
        "c".repeat(64 * 1024)
    );
    let path = dir.path().join("updates.jsonl");
    std::fs::write(&path, line).unwrap();

    agent.reconcile_stale_background_tasks(&acp::SessionId::new("s"), &Some(path));

    let params = next_ext_notification_params(&mut rx).expect("the stale task must be reported");
    assert!(
        params.len() <= FRAME_MAX_BYTES,
        "reconciliation emitted {} bytes",
        params.len()
    );
    assert!(params.contains("session_restart"));
}

fn build_agent_with_gateway() -> (
    MvpAgent,
    tokio::sync::mpsc::UnboundedReceiver<AcpClientMessage>,
) {
    use crate::agent::config::Config as AgentConfig;
    use crate::auth::{AuthManager, GrokComConfig};

    let temp_dir = tempfile::tempdir().unwrap();
    let auth_manager =
        std::sync::Arc::new(AuthManager::new(temp_dir.path(), GrokComConfig::default()));
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let agent = MvpAgent::new(
        GatewaySender::new(tx),
        &AgentConfig::default(),
        auth_manager,
        None,
    )
    .expect("valid test config");
    (agent, rx)
}

fn next_ext_notification_params(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AcpClientMessage>,
) -> Option<String> {
    let mut params = None;
    while let Ok(msg) = rx.try_recv() {
        if let AcpClientMessage::ExtNotification(args) = msg {
            params.get_or_insert_with(|| args.request.params.get().to_string());
            let _ = args.response_tx.send(Ok(()));
        }
    }
    params
}
