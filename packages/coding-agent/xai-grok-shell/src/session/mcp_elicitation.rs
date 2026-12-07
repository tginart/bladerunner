// Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
/*
Purpose: This module connects MCP input requests to the session's interactive ACP client.
Input: Validated MCP jobs and the current attach policy.
Output: User answers or explicit cancellation, with pending-card cleanup.
*/
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use agent_client_protocol as acp;
use agent_client_protocol::Client as _;
use xai_acp_lib::AcpAgentGatewaySender as GatewaySender;
use xai_grok_mcp::elicitation::{
    ElicitationInbox, ElicitationJob, cancel_result, elicit_result_from_wire,
};
use xai_grok_mcp::wire::MCP_ELICIT;
use xai_grok_tools::mcp_elicitation::{McpElicitExtRequest, McpElicitExtResponse};

use crate::session::pending_interaction::{
    PendingInteractionGuard, PendingInteractions, PendingKind,
};

/*
Purpose: This guard owns the local coordinator and closes the inbox on session teardown.
Input: The shared job inbox and coordinator task.
Output: Cancellation of pending jobs and the local task when the guard leaves scope.
*/
pub(crate) struct ElicitationCoordinatorGuard {
    inbox: ElicitationInbox,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ElicitationCoordinatorGuard {
    fn drop(&mut self) {
        self.inbox.close();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/*
Purpose: This function starts one coordinator for a primary session.
Input: The inbox, ACP gateway, session identity, pending registry, and attach policy.
Output: A guard that retains the task for the session's lifetime.
*/
#[must_use]
pub(crate) fn spawn_elicitation_coordinator(
    job_rx: ElicitationInbox,
    gateway: GatewaySender,
    session_id: acp::SessionId,
    pending_interactions: PendingInteractions,
    non_interactive: Rc<Cell<bool>>,
) -> ElicitationCoordinatorGuard {
    let inbox = job_rx.clone();
    let task = tokio::task::spawn_local(async move {
        while let Some(job) = job_rx.recv().await {
            handle_one_job(
                job,
                &gateway,
                &session_id,
                &pending_interactions,
                non_interactive.get(),
            )
            .await;
        }
    });
    ElicitationCoordinatorGuard {
        inbox,
        task: Some(task),
    }
}

/*
Purpose: This function obtains one user answer and releases its pending interaction.
Input: A validated MCP job and the session's client connection.
Output: The exact user action, or cancel when the client cannot answer.
Note: A server cancellation closes the card before another job proceeds.
*/
async fn handle_one_job(
    job: ElicitationJob,
    gateway: &GatewaySender,
    session_id: &acp::SessionId,
    pending_interactions: &PendingInteractions,
    non_interactive: bool,
) {
    // `fields` was validated by `bridge_elicit` before the job was queued.
    let ElicitationJob {
        server_name,
        fields,
        mut response_tx,
    } = job;

    if non_interactive {
        tracing::info!(
            server = %server_name,
            "MCP elicitation in non-interactive session; cancelling"
        );
        let _ = response_tx.send(cancel_result());
        return;
    }

    let tool_call_id = format!("mcp-elicit-{}", uuid::Uuid::new_v4());

    let ext_req = McpElicitExtRequest {
        session_id: session_id.0.to_string(),
        tool_call_id: tool_call_id.clone(),
        server_name: server_name.clone(),
        message: fields.message,
        mode: fields.mode,
    };

    debug_assert!(
        !ext_req.session_id.is_empty(),
        "mcp elicit reverse-request must carry a non-empty sessionId"
    );

    let ext_request = match serde_json::value::to_raw_value(&ext_req) {
        Ok(raw) => acp::ExtRequest::new(MCP_ELICIT, raw.into()),
        Err(e) => {
            tracing::error!(
                server = %server_name,
                error = %e,
                "failed to serialize mcp elicit request; cancelling"
            );
            let _ = response_tx.send(cancel_result());
            return;
        }
    };

    let _pending_guard = PendingInteractionGuard::new(
        Arc::clone(pending_interactions),
        gateway.clone(),
        session_id.clone(),
        tool_call_id,
        PendingKind::McpElicitation,
    );

    // Race the user's answer against the MCP side abandoning the job:
    // when the server cancels `elicitation/create` (or the client is torn down), the bridge drops its receiver and `response_tx.closed()` fires
    // Returning drops `_pending_guard`, whose `InteractionResolved` broadcast dismisses the now-orphaned pager card
    let result = tokio::select! {
        response = gateway.ext_method(ext_request) => match response {
            Ok(raw) => match serde_json::from_str::<McpElicitExtResponse>(raw.0.get()) {
                Ok(typed) => elicit_result_from_wire(&typed),
                Err(e) => {
                    tracing::error!(
                        server = %server_name,
                        error = %e,
                        "malformed mcp elicit response; cancelling"
                    );
                    cancel_result()
                }
            },
            Err(e) => {
                tracing::warn!(
                    server = %server_name,
                    error = %e,
                    "mcp elicit ACP transport error; cancelling"
                );
                cancel_result()
            }
        },
        _ = response_tx.closed() => {
            tracing::info!(
                server = %server_name,
                "mcp elicit abandoned by server; dismissing HITL card"
            );
            return;
        }
    };

    let _ = response_tx.send(result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_grok_mcp::elicitation::wire_mode_and_fields;
    use xai_grok_mcp::rmcp::model::{
        ElicitRequestParams, ElicitationAction, ElicitationSchema, PrimitiveSchemaDefinition,
        StringSchema,
    };
    use xai_grok_tools::mcp_elicitation::McpElicitModeFields;

    #[test]
    fn wire_fields_form() {
        let schema = ElicitationSchema::builder()
            .required_property(
                "email",
                PrimitiveSchemaDefinition::String(StringSchema::email()),
            )
            .build()
            .unwrap();
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: "Need email".into(),
            requested_schema: schema,
        };
        let fields = wire_mode_and_fields(&params).expect("form mode is supported");
        assert_eq!(fields.message, "Need email");
        assert!(matches!(
            fields.mode,
            McpElicitModeFields::Form {
                requested_schema: Some(_)
            }
        ));
    }

    #[test]
    fn wire_response_maps() {
        let accept = elicit_result_from_wire(&McpElicitExtResponse::Accept {
            content: Some(serde_json::json!({"a": 1})),
        });
        assert_eq!(accept.action, ElicitationAction::Accept);
        assert!(accept.content.is_some());

        assert_eq!(
            elicit_result_from_wire(&McpElicitExtResponse::Decline).action,
            ElicitationAction::Decline
        );
        assert_eq!(
            elicit_result_from_wire(&McpElicitExtResponse::Cancel).action,
            ElicitationAction::Cancel
        );
    }

    #[test]
    fn cancel_helper() {
        assert_eq!(cancel_result().action, ElicitationAction::Cancel);
    }
}

#[cfg(test)]
mod coordinator_tests {
    use super::*;
    use xai_grok_mcp::rmcp::model::ElicitationAction;
    use xai_grok_tools::mcp_elicitation::{McpElicitExtResponse, McpElicitModeFields};

    fn job() -> (
        ElicitationJob,
        tokio::sync::oneshot::Receiver<xai_grok_mcp::rmcp::model::ElicitResult>,
    ) {
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        (
            ElicitationJob {
                server_name: "fixture".into(),
                fields: xai_grok_mcp::elicitation::WireElicitFields {
                    message: "Input".into(),
                    mode: McpElicitModeFields::Form {
                        requested_schema: None,
                    },
                },
                response_tx,
            },
            response_rx,
        )
    }

    #[tokio::test]
    async fn headless_job_cancels_without_an_acp_request() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let pending: PendingInteractions = Arc::default();
        let (job, response) = job();
        handle_one_job(
            job,
            &GatewaySender::new(tx),
            &acp::SessionId::new("fixture"),
            &pending,
            true,
        )
        .await;
        assert_eq!(response.await.unwrap().action, ElicitationAction::Cancel);
        assert!(rx.try_recv().is_err());
        assert!(pending.lock().unwrap().is_empty());
    }

    /*
    Purpose: This test exercises the reverse request and its pending-interaction lifecycle.
    Input: A synthetic ACP client that accepts or declines a form.
    Output: The MCP responder receives the exact action and the pending registry is empty.
    */
    #[tokio::test]
    async fn interactive_job_routes_the_answer_and_removes_pending_state() {
        for answer in [
            McpElicitExtResponse::Accept {
                content: Some(serde_json::json!({"ok": true})),
            },
            McpElicitExtResponse::Decline,
        ] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let pending: PendingInteractions = Arc::default();
            let (job, response) = job();
            let gateway = GatewaySender::new(tx);
            let session = acp::SessionId::new("fixture");
            let expected = elicit_result_from_wire(&answer).action;
            let client = async {
                while let Some(message) = rx.recv().await {
                    if let xai_acp_lib::AcpClientMessage::ExtMethod(args) = message {
                        assert_eq!(args.request.method.as_ref(), MCP_ELICIT);
                        assert_eq!(pending.lock().unwrap().len(), 1);
                        let raw = serde_json::value::to_raw_value(&answer).unwrap();
                        args.response_tx
                            .send(Ok(acp::ExtResponse::new(raw.into())))
                            .unwrap();
                        return;
                    }
                }
                panic!("client request missing");
            };
            tokio::join!(
                handle_one_job(job, &gateway, &session, &pending, false),
                client
            );
            assert_eq!(response.await.unwrap().action, expected);
            assert!(pending.lock().unwrap().is_empty());
        }
    }
    /*
    Purpose: This test removes an abandoned server request from the UI lifecycle.
    Input: A server response receiver that closes after the reverse request starts.
    Output: The coordinator returns and removes the pending-interaction entry.
    */
    #[tokio::test]
    async fn abandoned_server_job_releases_the_pending_interaction() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let pending: PendingInteractions = Arc::default();
        let (job, response) = job();
        let gateway = GatewaySender::new(tx);
        let session = acp::SessionId::new("fixture");
        let abandon = async {
            while let Some(message) = rx.recv().await {
                if let xai_acp_lib::AcpClientMessage::ExtMethod(_args) = message {
                    assert_eq!(pending.lock().unwrap().len(), 1);
                    drop(response);
                    return;
                }
            }
            panic!("request missing");
        };
        tokio::join!(
            handle_one_job(job, &gateway, &session, &pending, false),
            abandon
        );
        assert!(pending.lock().unwrap().is_empty());
    }
}
