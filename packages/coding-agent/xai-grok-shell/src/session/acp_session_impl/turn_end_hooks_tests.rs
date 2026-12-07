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
