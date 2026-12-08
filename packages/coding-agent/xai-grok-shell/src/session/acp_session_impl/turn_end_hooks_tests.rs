/*
Purpose: These tests exercise terminal-hook ownership, delivery, and teardown against a real session actor.
Input: Synthetic prompt tasks, client hooks, and cancellation options.
Output: One correctly classified report, without stale claims or retained actor cycles.
*/
use super::super::support::create_test_actor;
use super::super::turn_report_slot::TurnReportState;
use super::*;

async fn fixture() -> (
    Arc<SessionActor>,
    tokio::sync::mpsc::UnboundedReceiver<xai_acp_lib::AcpClientMessage>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (persistence, _persisted) = tokio::sync::mpsc::unbounded_channel();
    let actor = Arc::new(create_test_actor(0, 100_000, 85, tx, persistence).await);
    actor.client_hooks.borrow_mut().insert(
        event::HookEventName::StopCancelled,
        vec![crate::extensions::hooks::ClientHookGroup {
            matcher: None,
            callback_ids: vec!["terminal".into()],
            timeout: None,
        }],
    );
    (actor, rx)
}

fn cancelled() -> TurnEnd {
    TurnEnd::Cancelled {
        reason: StopCancelledReason::PermissionRejected,
        trigger: None,
        reason_details: Some("declined operation".into()),
        last_assistant_message: None,
    }
}

#[test]
fn cancellation_options_distinguish_stops_from_replacement_and_teardown() {
    use crate::session::{CancelOptions, CancelTrigger};
    for trigger in [
        CancelTrigger::Esc,
        CancelTrigger::CtrlC,
        CancelTrigger::Client("stop_button".into()),
    ] {
        assert_eq!(
            cancel_reason_for_options(&CancelOptions {
                trigger: Some(trigger),
                ..Default::default()
            }),
            Some(StopCancelledReason::UserInterrupt)
        );
    }
    for trigger in [
        CancelTrigger::SendNow,
        CancelTrigger::Shutdown,
        CancelTrigger::SessionClose,
        CancelTrigger::SessionDelete,
    ] {
        assert_eq!(
            cancel_reason_for_options(&CancelOptions {
                trigger: Some(trigger),
                user_initiated: true,
                ..Default::default()
            }),
            None
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn actual_user_cancel_delivers_one_classified_report() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, mut events) = fixture().await;
            let mut queue = TurnEndQueue::spawn(actor.clone());
            actor.turn_report.start_next_turn();
            *actor.current_prompt_id.lock().unwrap() = Some("active-prompt".into());
            let task = tokio::task::spawn_local(std::future::pending::<()>());
            actor.state.lock().await.running_task = Some(super::super::turn_task::AgentTask {
                prompt_id: "active-prompt".into(),
                handle: task.abort_handle(),
            });
            let options = crate::session::CancelOptions {
                trigger: Some(crate::session::CancelTrigger::Esc),
                user_initiated: true,
                ..Default::default()
            };
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                actor.cancel_running_task(options.clone()),
            )
            .await
            .expect("first cancel must remain bounded");
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                actor.cancel_running_task(options),
            )
            .await
            .expect("repeated cancel must remain bounded");
            queue.flush().await;
            let mut terminal = Vec::new();
            while let Ok(message) = events.try_recv() {
                if let xai_acp_lib::AcpClientMessage::ExtNotification(args) = message
                    && args.request.method.as_ref() == "x.ai/hooks/event"
                {
                    terminal.push(
                        serde_json::from_str::<serde_json::Value>(args.request.params.get())
                            .unwrap(),
                    );
                }
            }
            assert_eq!(terminal.len(), 1);
            assert_eq!(terminal[0]["hookEventName"], "stop_cancelled");
            assert_eq!(terminal[0]["reason"], "user_interrupt");
            assert_eq!(terminal[0]["cancelledBy"], "user");
            assert_eq!(terminal[0]["cancelTrigger"], "esc");
            assert_eq!(terminal[0]["promptId"], "active-prompt");
            queue.drain().await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn report_queue_releases_failed_claim_and_refuses_stale_epoch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _events) = fixture().await;
            let old = actor.turn_report.start_next_turn();
            assert_eq!(
                actor.claim_and_queue("old", old, cancelled()),
                ReportOutcome::QueueClosed
            );
            assert_eq!(actor.turn_report.state(), TurnReportState::Free);
            let mut queue = TurnEndQueue::spawn(actor.clone());
            assert_eq!(
                actor.claim_and_queue("old", old, cancelled()),
                ReportOutcome::Queued
            );
            assert_eq!(
                actor.claim_and_queue("old", old, cancelled()),
                ReportOutcome::AlreadyReported
            );
            actor.turn_report.start_next_turn();
            assert_eq!(
                actor.claim_and_queue("old", old, cancelled()),
                ReportOutcome::AlreadyReported
            );
            assert_eq!(actor.turn_report.state(), TurnReportState::Free);
            queue.flush().await;
            queue.drain().await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn queue_drop_releases_actor_during_a_pending_report() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _events) = fixture().await;
            let weak = Arc::downgrade(&actor);
            let queue = TurnEndQueue::spawn(actor.clone());
            let mut report = cancelled();
            if let TurnEnd::Cancelled { reason, .. } = &mut report {
                *reason = StopCancelledReason::UserInterrupt;
            }
            // A terminal claim cannot be repeated even while its worker waits to dispatch.
            assert_eq!(actor.report_turn_end("p", report), ReportOutcome::Queued);
            drop(queue);
            drop(actor);
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
            assert!(
                weak.upgrade().is_none(),
                "queue drop must not retain the session actor"
            );
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn inherited_child_interrupt_is_reported_only_by_the_parent() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (mut actor, _events) = fixture().await;
            Arc::get_mut(&mut actor).unwrap().startup_hints.is_subagent = true;
            let report = TurnEnd::Cancelled {
                reason: StopCancelledReason::UserInterrupt,
                trigger: Some("esc".into()),
                reason_details: None,
                last_assistant_message: None,
            };
            assert_eq!(
                actor.report_turn_end("child", report),
                ReportOutcome::InheritedInterrupt
            );
            assert_eq!(actor.turn_report.state(), TurnReportState::Free);
        })
        .await;
}

/*
Purpose: This test keeps a delayed terminal hook from consuming a successor's rewind window.
Input: A real file-backed hook blocked until a new unanswered prompt becomes active.
Output: The old report is delivered. Cancellation returns the successor input through the rewind path.
*/
#[tokio::test(flavor = "current_thread")]
async fn delayed_terminal_hook_preserves_successor_rewind_and_returns_its_input() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let started = directory.path().join("hook-started");
            let release = directory.path().join("hook-release");
            let script = format!(
                "printf started > '{}'; while [ ! -f '{}' ]; do sleep 0.01; done",
                started.display(),
                release.display(),
            );
            let (mut actor, mut events) = fixture().await;
            let actor_config = Arc::get_mut(&mut actor).unwrap();
            actor_config.events = crate::session::events::EventTracker::new(directory.path());
            actor_config.hook_resolved_workspace_root =
                directory.path().to_string_lossy().into_owned();
            let mut registry = xai_grok_hooks::discovery::HookRegistry::default();
            registry.append_specs(vec![xai_grok_hooks::config::HookSpec {
                name: "test/delayed-terminal".into(),
                event: event::HookEventName::StopCancelled,
                handler_type: xai_grok_hooks::config::HandlerType::Command,
                configured_matcher: None,
                matcher: None,
                enabled: true,
                command: Some(std::path::PathBuf::from(&script)),
                command_raw: Some(script),
                url: None,
                url_raw: None,
                timeout_ms: 5000,
                source_dir: directory.path().to_path_buf(),
                extra_env: std::collections::HashMap::new(),
                layer: xai_grok_hooks::config::HookProvenance::File,
            }]);
            *actor.hook_registry.borrow_mut() = Some(Arc::new(registry));
            let queue = TurnEndQueue::spawn(actor.clone());
            actor.turn_report.start_next_turn();
            assert_eq!(
                actor.report_turn_end("old-prompt", cancelled()),
                ReportOutcome::Queued
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !started.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the real terminal hook must start before the successor");

            actor.turn_report.start_next_turn();
            *actor.current_prompt_id.lock().unwrap() = Some("new-prompt".into());
            let task = tokio::task::spawn_local(std::future::pending::<()>());
            let (respond_to, response) = tokio::sync::oneshot::channel();
            {
                let mut state = actor.state.lock().await;
                state.running_task = Some(super::super::turn_task::AgentTask {
                    prompt_id: "new-prompt".into(),
                    handle: task.abort_handle(),
                });
                state.rewindable = true;
                state.pending_inputs.push_back(InputItem {
                    prompt_id: "new-prompt".into(),
                    prompt_blocks: vec![],
                    prompt_mode: PromptMode::Agent,
                    trace_gcs_config: None,
                    artifact_tracker: None,
                    client_identifier: None,
                    screen_mode: None,
                    verbatim: false,
                    json_schema: None,
                    origin: crate::session::PromptOrigin::User,
                    task_wake_fallback: None,
                    tool_overrides_update: None,
                    respond_to,
                    persist_ack: None,
                    parsed_prompt_tx: None,
                    queue_meta: None,
                    send_now: false,
                });
            }
            std::fs::write(&release, "continue").unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let xai_acp_lib::AcpClientMessage::ExtNotification(args) =
                        events.recv().await.unwrap()
                        && args.request.method.as_ref() == "x.ai/session_notification"
                    {
                        let notification: XaiSessionNotification =
                            serde_json::from_str(args.request.params.get()).unwrap();
                        if let XaiSessionUpdate::HookExecution {
                            prompt_id, runs, ..
                        } = notification.update
                        {
                            assert_eq!(prompt_id.as_deref(), Some("old-prompt"));
                            assert_eq!(runs.len(), 1);
                            break;
                        }
                    }
                }
            })
            .await
            .expect("the delayed hook must still reach the client");
            assert!(
                actor.state.lock().await.rewindable,
                "old output must not close the successor window"
            );
            actor
                .cancel_running_task(crate::session::CancelOptions {
                    expected_prompt_id: Some("new-prompt".into()),
                    rewind_if_no_output: true,
                    user_initiated: true,
                    trigger: Some(crate::session::CancelTrigger::CtrlC),
                    ..Default::default()
                })
                .await;
            let reply = response.await.unwrap().unwrap();
            assert!(matches!(
                reply.completion_kind,
                PromptCompletionKind::Rewound
            ));
            assert!(task.await.unwrap_err().is_cancelled());
            queue.drain().await;
        })
        .await;
}

/*
Purpose: This test retains first-output rewind behavior for a hook owned by the active prompt.
Input: A healthy hook report with the active prompt identity.
Output: The active prompt can no longer use the no-output rewind path.
*/
#[tokio::test(flavor = "current_thread")]
async fn current_prompt_hook_execution_closes_its_rewind_window() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (actor, _events) = fixture().await;
            let task = tokio::task::spawn_local(std::future::pending::<()>());
            {
                let mut state = actor.state.lock().await;
                state.running_task = Some(super::super::turn_task::AgentTask {
                    prompt_id: "active".into(),
                    handle: task.abort_handle(),
                });
                state.rewindable = true;
            }
            actor
                .send_hook_execution(
                    "stop_cancelled",
                    None,
                    Some("active"),
                    &[xai_grok_hooks::result::HookRunResult::Success {
                        hook_name: "active-hook".into(),
                        elapsed: std::time::Duration::ZERO,
                        http_info: None,
                    }],
                )
                .await;
            assert!(!actor.state.lock().await.rewindable);
            task.abort();
        })
        .await;
}
