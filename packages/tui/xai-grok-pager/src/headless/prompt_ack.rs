//! Purpose: Bound an unacknowledged headless prompt without a deadline on accepted work.
//! Input: The prompt identity and inbound ACP messages.
//! Output: A matching acknowledgment or a bounded cancellation error.

use std::time::Duration;

use agent_client_protocol as acp;
use xai_acp_lib::{AcpAgentTx, AcpClientMessageBox, acp_send};

pub(super) const ABORT_SEND_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn ack_timeout() -> Duration {
    timeout_from_env(xai_grok_config::env_string("GROK_PROMPT_ACK_TIMEOUT_SECS").as_deref())
}

fn timeout_from_env(value: Option<&str>) -> Duration {
    let seconds = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0);
    Duration::from_secs(seconds.map_or(120, |v| v.clamp(5, 3600)))
}

/// Purpose: Accept only a live notification for this session and prompt.
/// Input: One ACP message and the expected identities.
/// Output: True after the shell accepts or starts the prompt.
pub(super) fn acknowledges(
    msg: &AcpClientMessageBox,
    session_id: &acp::SessionId,
    prompt_id: &str,
) -> bool {
    match msg {
        AcpClientMessageBox::SessionNotification(notif) => {
            let meta = crate::acp::meta::NotificationMeta::from_json(notif.request.meta.as_ref());
            notif.request.session_id == *session_id
                && !meta.is_replay
                && meta.prompt_id.as_deref() == Some(prompt_id)
        }
        AcpClientMessageBox::ExtNotification(notif)
            if notif.request.method.as_ref()
                == xai_grok_shell::session::prompt_queue::QUEUE_CHANGED_METHOD =>
        {
            serde_json::from_str::<xai_grok_shell::session::prompt_queue::QueueChanged>(
                notif.request.params.get(),
            )
            .is_ok_and(|changed| {
                changed.session_id == session_id.0.as_ref()
                    && (changed.running_prompt_id.as_deref() == Some(prompt_id)
                        || changed.entries.iter().any(|entry| entry.id == prompt_id))
            })
        }
        _ => false,
    }
}

/// Purpose: Stop a missing acknowledgment without an unbounded cancel send.
/// Input: The shell channel and the original prompt identity.
/// Output: A machine-readable ACP error after at most the cancel-send budget.
pub(super) async fn abort(
    acp_tx: &AcpAgentTx,
    session_id: &acp::SessionId,
    prompt_id: &str,
    timeout: Duration,
) -> acp::Error {
    tracing::error!(%session_id, prompt_id, ?timeout, "headless: prompt acknowledgment timed out");
    let cancel = acp::CancelNotification::new(session_id.clone()).meta(
        serde_json::json!({
            "cancelSubagents": false,
            "rewindIfNoOutput": true,
            "rewindPromptId": prompt_id,
        })
        .as_object()
        .cloned(),
    );
    match tokio::time::timeout(ABORT_SEND_TIMEOUT, acp_send(cancel, acp_tx)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "headless: prompt timeout cancel failed"),
        Err(_) => tracing::warn!("headless: prompt timeout cancel send timed out"),
    }
    xai_acp_lib::acp_internal_error(format!(
        "prompt_ack_timeout: the agent did not acknowledge the prompt within {}s",
        timeout.as_secs()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_cannot_be_disabled_or_overflow() {
        for input in [None, Some("0"), Some("garbage")] {
            assert_eq!(timeout_from_env(input), Duration::from_secs(120));
        }
        assert_eq!(timeout_from_env(Some("1")), Duration::from_secs(5));
        assert_eq!(
            timeout_from_env(Some("18446744073709551615")),
            Duration::from_secs(3600)
        );
    }

    fn update(session: &str, prompt: &str, replay: bool) -> AcpClientMessageBox {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        AcpClientMessageBox::SessionNotification(xai_acp_lib::AcpArgsBox {
            request: Box::new(
                acp::SessionNotification::new(
                    acp::SessionId::new(session.to_string()),
                    acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                        acp::ContentBlock::Text(acp::TextContent::new("accepted")),
                    )),
                )
                .meta(
                    serde_json::json!({"promptId": prompt, "isReplay": replay})
                        .as_object()
                        .cloned(),
                ),
            ),
            response_tx: tx,
        })
    }

    #[test]
    fn only_matching_live_updates_acknowledge_long_work() {
        let session = acp::SessionId::new("s");
        assert!(acknowledges(&update("s", "p", false), &session, "p"));
        assert!(!acknowledges(&update("s", "p", true), &session, "p"));
        assert!(!acknowledges(&update("s", "other", false), &session, "p"));
        assert!(!acknowledges(&update("other", "p", false), &session, "p"));
    }
    #[test]
    fn queue_acceptance_matches_running_or_queued_identity() {
        let sid = acp::SessionId::new("s");
        for (session, running, entries, expected) in [
            ("s", Some("p"), serde_json::json!([]), true),
            ("s", None, serde_json::json!([{"id":"p"}]), true),
            ("other", Some("p"), serde_json::json!([]), false),
            ("s", Some("other"), serde_json::json!([]), false),
        ] {
            let (response_tx, _rx) = tokio::sync::oneshot::channel();
            let request = acp::ExtNotification::new(
                xai_grok_shell::session::prompt_queue::QUEUE_CHANGED_METHOD,
                serde_json::value::to_raw_value(&serde_json::json!({
                    "sessionId": session, "runningPromptId": running, "entries": entries,
                }))
                .unwrap()
                .into(),
            );
            let message = AcpClientMessageBox::ExtNotification(xai_acp_lib::AcpArgsBox {
                request: Box::new(request),
                response_tx,
            });
            assert_eq!(acknowledges(&message, &sid, "p"), expected);
        }
    }
    #[tokio::test]
    async fn wedged_cancel_dispatch_is_bounded() {
        let (client, _unserviced_agent) = xai_acp_lib::acp_channels();
        let started = std::time::Instant::now();
        let error = abort(
            &client.tx,
            &acp::SessionId::new("s"),
            "p",
            Duration::from_secs(5),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(error.to_string().contains("prompt_ack_timeout"));
    }
}
