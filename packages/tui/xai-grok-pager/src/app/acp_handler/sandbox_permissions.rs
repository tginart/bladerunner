//! Purpose: Display exact sandbox access and retract one cancelled permission card.
//! Input: Typed sandbox metadata and a withdrawal with matching owner and request identities.
//! Output: A reviewable card. Other owners and later requests keep their cards.

use super::*;
use xai_grok_workspace::sandbox_permission::{
    SANDBOX_PERMISSION_META_KEY, SandboxPermissionBlocked, SandboxPermissionPrompt,
    SandboxPermissionReplay, SandboxPermissionResource, SandboxPermissionWithdrawn,
};

pub(super) fn prompt(req: &acp::RequestPermissionRequest) -> Option<SandboxPermissionPrompt> {
    let value = req
        .tool_call
        .meta
        .as_ref()?
        .get(SANDBOX_PERMISSION_META_KEY)?;
    serde_json::from_value(value.clone()).ok()
}

/*
Purpose: This function rejects sandbox cards with incomplete identities or no explicit confirmation contract.
Input: The permission request and its typed sandbox metadata.
Output: True when a sandbox card cannot safely reach a manual choice.
*/
pub(super) fn has_invalid_prompt(req: &acp::RequestPermissionRequest) -> bool {
    req.tool_call
        .meta
        .as_ref()
        .is_some_and(|meta| meta.contains_key(SANDBOX_PERMISSION_META_KEY))
        && (xai_grok_workspace::permission::ForcedConfirmation::from_tool_call(&req.tool_call)
            .is_none()
            || prompt(req).is_none_or(|prompt| {
                prompt.request_id.is_empty()
                    || prompt.owner_session_id.is_empty()
                    || prompt.workspace.is_empty()
            }))
}

/*
Purpose: This function shows the proposed grant separately from the blocked operation.
Input: Exact resources, replay behavior, and the authenticated owner and workspace.
Output: Card description lines. Quotes preserve control characters in resource names.
*/
pub(super) fn description_lines(prompt: &SandboxPermissionPrompt) -> Vec<String> {
    let proposed = match &prompt.proposed {
        SandboxPermissionResource::Read { root } => format!("Read files under {}", quoted(root)),
        SandboxPermissionResource::Write { root } => format!("Write files under {}", quoted(root)),
        SandboxPermissionResource::Network { host, port } => network_label(host, *port),
        SandboxPermissionResource::BuildCaches => {
            "Write to all predefined build-cache trees".into()
        }
    };
    let blocked = match &prompt.blocked {
        SandboxPermissionBlocked::Read { path } => format!("Read {}", quoted(path)),
        SandboxPermissionBlocked::Write { path } => format!("Write {}", quoted(path)),
        SandboxPermissionBlocked::Network { host, port } => host.as_deref().map_or_else(
            || "A network connection with an unknown destination".into(),
            |host| network_label(host, *port),
        ),
        SandboxPermissionBlocked::Other { description } => quoted(description),
    };
    let replay = match prompt.replay {
        SandboxPermissionReplay::Rerun => {
            if prompt.partial_output == Some(true) {
                "The command runs again from the start. Some output was already shown."
            } else {
                "The command runs again from the start."
            }
        }
        SandboxPermissionReplay::ResumeConnection => {
            "The held network connection resumes. The command does not restart."
        }
    };
    vec![
        format!("Proposed access: {proposed}"),
        format!("Blocked operation: {blocked}"),
        format!("Owner session: {}", quoted(&prompt.owner_session_id)),
        format!("Workspace: {}", quoted(&prompt.workspace)),
        replay.into(),
    ]
}

/*
Purpose: This function retracts only the sandbox card named by a completed or cancelled request.
Input: A routed session, bound owner, unique tool-call identity, and unique request identity.
Output: The matching card is removed. Unrelated cards and their scope editors stay intact.
*/
pub(super) fn handle_withdrawal(notif: &acp::ExtNotification, app: &mut AppView) -> bool {
    let withdrawal: SandboxPermissionWithdrawn = match serde_json::from_str(notif.params.get()) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, "ignored malformed sandbox permission withdrawal");
            return false;
        }
    };
    let Some(matched) = find_session_match(app, &acp::SessionId::new(withdrawal.session_id)) else {
        return false;
    };
    let id = matched.agent_id();
    let is_active = is_matched_agent_active(app, id);
    let Some(agent) = app.agents.get_mut(&id) else {
        return false;
    };
    let Some(index) = agent.permission_queue.iter().position(|card| {
        card.request.request.tool_call.tool_call_id.0.as_ref() == withdrawal.tool_call_id
            && prompt(&card.request.request).is_some_and(|prompt| {
                prompt.request_id == withdrawal.request_id
                    && prompt.owner_session_id == withdrawal.owner_session_id
            })
    }) else {
        return false;
    };
    let card = agent
        .permission_queue
        .remove(index)
        .expect("the matching card index exists");
    card.request
        .response_tx
        .send(Ok(acp::RequestPermissionResponse::new(
            acp::RequestPermissionOutcome::Cancelled,
        )))
        .ok();
    if index == 0 {
        crate::app::dispatch::resolve_permission_queue_transition(agent);
    }
    is_active
}

fn quoted(value: &str) -> String {
    serde_json::to_string(value).expect("a string always serializes")
}

fn network_label(host: &str, port: Option<u16>) -> String {
    let host = if host == "*" {
        "any host".into()
    } else {
        quoted(host)
    };
    match port {
        Some(port) => format!("Connect to {host} on port {port}"),
        None => format!("Connect to {host} on all ports"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{insert_agent, make_app_with_agent};
    use super::*;

    fn details(owner: &str, request: &str) -> SandboxPermissionPrompt {
        SandboxPermissionPrompt {
            request_id: request.into(),
            call_id: "call".into(),
            owner_session_id: owner.into(),
            workspace: "/actual/child/workspace".into(),
            command: "python hidden_operation.py".into(),
            proposed: SandboxPermissionResource::Write {
                root: "/outside/parent".into(),
            },
            blocked: SandboxPermissionBlocked::Write {
                path: "/outside/parent/blocked.txt".into(),
            },
            replay: SandboxPermissionReplay::Rerun,
            partial_output: Some(true),
        }
    }

    /*
    Purpose: This helper passes a sandbox card through the real permission handler.
    Input: The application, routing session, and typed sandbox details.
    Output: The pending answer receiver after the card enters its owner queue.
    */
    fn enqueue(
        app: &mut AppView,
        route: &str,
        details: SandboxPermissionPrompt,
    ) -> tokio::sync::oneshot::Receiver<Result<acp::RequestPermissionResponse, acp::Error>> {
        let mut call = acp::ToolCallUpdate::new(
            "same-call",
            acp::ToolCallUpdateFields::new()
                .title("Hidden generic execute title")
                .kind(acp::ToolKind::Execute),
        );
        call.meta = Some(
            [(
                SANDBOX_PERMISSION_META_KEY.into(),
                serde_json::json!(details),
            )]
            .into_iter()
            .collect(),
        );
        xai_grok_workspace::permission::ForcedConfirmation::new().attach(&mut call);
        let request = acp::RequestPermissionRequest::new(
            acp::SessionId::new(route),
            call,
            vec![
                acp::PermissionOption::new(
                    "sandbox-call",
                    "Allow for this command",
                    acp::PermissionOptionKind::AllowOnce,
                ),
                acp::PermissionOption::new(
                    "sandbox-workspace-hour",
                    "Allow in this workspace for one hour",
                    acp::PermissionOptionKind::AllowAlways,
                ),
                acp::PermissionOption::new(
                    "sandbox-reject",
                    "Keep blocked",
                    acp::PermissionOptionKind::RejectOnce,
                ),
            ],
        );
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        super::super::handle(
            xai_acp_lib::AcpClientMessage::RequestPermission(xai_acp_lib::AcpArgs {
                request,
                response_tx,
            }),
            app,
        );
        response_rx
    }

    fn withdrawal(route: &str, owner: &str, request: &str) -> acp::ExtNotification {
        let value = SandboxPermissionWithdrawn {
            session_id: route.into(),
            owner_session_id: owner.into(),
            tool_call_id: "same-call".into(),
            request_id: request.into(),
        };
        acp::ExtNotification::new(
            xai_grok_workspace::sandbox_permission::SANDBOX_PERMISSION_WITHDRAW_METHOD,
            serde_json::value::to_raw_value(&value).unwrap().into(),
        )
    }

    #[test]
    fn sandbox_card_shows_exact_resources_owner_workspace_replay_and_scope_choices() {
        let mut app = make_app_with_agent("parent");
        app.agents.get_mut(&AgentId(0)).unwrap().session.yolo_mode = true;
        let mut response = enqueue(&mut app, "parent", details("child-a", "r1"));
        let card = app.agents[&AgentId(0)].permission_queue.front().unwrap();
        assert!(
            card.args_expanded,
            "sandbox grant details must be visible before a choice"
        );
        let area = ratatui::layout::Rect::new(0, 0, 140, 30);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        crate::views::permission_view::render_permission_view(
            &mut buffer,
            area,
            card,
            "",
            None,
            None,
            &crate::theme::Theme::current(),
            true,
        );
        let rendered: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        for text in [
            "/outside/parent",
            "blocked.txt",
            "child-a",
            "/actual/child/workspace",
            "runs again from the start",
            "one hour",
        ] {
            assert!(rendered.contains(text), "the actual card must show {text}");
        }
        assert_eq!(card.title, "Allow sandbox access?");
        assert_eq!(
            card.bash_command_raw.as_deref(),
            Some("python hidden_operation.py")
        );
        assert!(
            card.description
                .contains(&"Proposed access: Write files under \"/outside/parent\"".into())
        );
        assert!(
            card.description
                .contains(&"Blocked operation: Write \"/outside/parent/blocked.txt\"".into())
        );
        assert!(
            card.description
                .contains(&"Owner session: \"child-a\"".into())
        );
        assert!(
            card.description
                .contains(&"Workspace: \"/actual/child/workspace\"".into())
        );
        assert!(
            card.description
                .last()
                .unwrap()
                .contains("again from the start")
        );
        assert!(
            card.description
                .last()
                .unwrap()
                .contains("output was already shown")
        );
        assert_eq!(
            card.subagent_label.as_deref(),
            Some("Child session (untracked):")
        );
        assert_eq!(
            card.options
                .iter()
                .map(|option| (option.option_id.0.as_ref(), option.name.as_str()))
                .collect::<Vec<_>>(),
            [
                ("sandbox-call", "Allow for this command"),
                (
                    "sandbox-workspace-hour",
                    "Allow in this workspace for one hour"
                ),
                ("sandbox-reject", "Keep blocked")
            ]
        );
        assert!(
            matches!(
                response.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "YOLO cannot answer the sandbox card"
        );
    }

    #[test]
    fn sandbox_manual_scope_selection_acknowledges_only_its_card_without_ordinary_cursor_changes() {
        use crate::appearance::permission_cursor::{
            DefaultSelectedPermission, last_used_permission, set_last_used_permission,
        };
        let previous_cursor = last_used_permission();
        set_last_used_permission(DefaultSelectedPermission::AllowOnce);
        let mut app = make_app_with_agent("parent");
        let mut response = enqueue(&mut app, "parent", details("child", "scope"));
        let confirmation = xai_grok_workspace::permission::ForcedConfirmation::from_tool_call(
            &app.agents[&AgentId(0)]
                .permission_queue
                .front()
                .unwrap()
                .request
                .request
                .tool_call,
        )
        .unwrap();
        crate::app::dispatch::dispatch(
            crate::app::actions::Action::PermissionSelect(acp::PermissionOptionId::new(
                "sandbox-workspace-hour",
            )),
            &mut app,
        );
        let answer = response.try_recv().unwrap().unwrap();
        let acp::RequestPermissionOutcome::Selected(selected) = answer.outcome else {
            panic!("manual scoped choice")
        };
        assert_eq!(selected.option_id.0.as_ref(), "sandbox-workspace-hour");
        assert!(confirmation.accepts(answer.meta.as_ref()));
        assert_eq!(
            last_used_permission(),
            DefaultSelectedPermission::AllowOnce,
            "sandbox scopes must not steer future ordinary Bash grant defaults"
        );
        assert!(app.agents[&AgentId(0)].permission_queue.is_empty());
        set_last_used_permission(previous_cursor);
    }

    #[test]
    fn sandbox_display_distinguishes_read_network_and_connection_resume() {
        let mut read = details("owner", "read");
        read.proposed = SandboxPermissionResource::Read {
            root: "/outside/read\nroot".into(),
        };
        read.blocked = SandboxPermissionBlocked::Read {
            path: "/outside/read\nroot/key".into(),
        };
        let lines = description_lines(&read);
        assert_eq!(lines.len(), 5);
        assert!(
            lines[0].contains("read\\nroot"),
            "the exact path must keep its escaped newline"
        );
        let mut network = details("owner", "net");
        network.proposed = SandboxPermissionResource::Network {
            host: "api.example.test".into(),
            port: Some(8443),
        };
        network.blocked = SandboxPermissionBlocked::Network {
            host: Some("api.example.test".into()),
            port: Some(8443),
        };
        network.replay = SandboxPermissionReplay::ResumeConnection;
        let lines = description_lines(&network);
        assert!(lines[0].contains("\"api.example.test\" on port 8443"));
        assert!(lines[1].contains("\"api.example.test\" on port 8443"));
        assert!(lines[4].contains("connection resumes"));
        assert!(lines[4].contains("does not restart"));
        assert_eq!(network_label("*", None), "Connect to any host on all ports");
    }

    #[test]
    fn sandbox_withdrawal_cannot_remove_other_owners_retries_or_sessions() {
        let mut app = make_app_with_agent("parent");
        insert_agent(&mut app, AgentId(1), Some("other-session"));
        let mut first = enqueue(&mut app, "parent", details("child-a", "old"));
        let mut successor = enqueue(&mut app, "parent", details("child-a", "new"));
        let mut other_owner = enqueue(&mut app, "parent", details("child-b", "old"));
        let mut other_session = enqueue(&mut app, "other-session", details("child-a", "old"));
        assert!(!handle_withdrawal(
            &withdrawal("parent", "child-b", "missing"),
            &mut app
        ));
        assert!(super::super::handle_ext_notification(
            &withdrawal("parent", "child-a", "old"),
            &mut app
        ));
        assert!(matches!(
            first.try_recv().unwrap().unwrap().outcome,
            acp::RequestPermissionOutcome::Cancelled
        ));
        assert_eq!(app.agents[&AgentId(0)].permission_queue.len(), 2);
        assert_eq!(app.agents[&AgentId(1)].permission_queue.len(), 1);
        assert!(
            !handle_withdrawal(&withdrawal("parent", "child-a", "old"), &mut app),
            "a stale withdrawal must not remove the retry"
        );
        for receiver in [&mut successor, &mut other_owner, &mut other_session] {
            assert!(matches!(
                receiver.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn sandbox_nonfront_withdrawal_preserves_the_current_card_and_prompt() {
        let mut app = make_app_with_agent("parent");
        let _current = enqueue(&mut app, "parent", details("child-a", "current"));
        let _queued = enqueue(&mut app, "parent", details("child-b", "queued"));
        app.agents
            .get_mut(&AgentId(0))
            .unwrap()
            .prompt
            .set_text("current permission explanation");
        assert!(handle_withdrawal(
            &withdrawal("parent", "child-b", "queued"),
            &mut app
        ));
        let agent = &app.agents[&AgentId(0)];
        assert_eq!(agent.permission_queue.len(), 1);
        assert_eq!(
            prompt(&agent.permission_queue.front().unwrap().request.request)
                .unwrap()
                .request_id,
            "current"
        );
        assert_eq!(agent.prompt.text(), "current permission explanation");
    }

    #[test]
    fn sandbox_cancel_before_intake_and_malformed_metadata_cannot_leave_a_card() {
        let mut app = make_app_with_agent("parent");
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(rx);
        let request = acp::RequestPermissionRequest::new(
            acp::SessionId::new("parent"),
            acp::ToolCallUpdate::new("cancelled", acp::ToolCallUpdateFields::default()),
            vec![],
        );
        assert!(!super::super::handle(
            xai_acp_lib::AcpClientMessage::RequestPermission(xai_acp_lib::AcpArgs {
                request,
                response_tx: tx
            }),
            &mut app
        ));
        let mut call = acp::ToolCallUpdate::new("invalid", acp::ToolCallUpdateFields::default());
        call.meta = Some(
            [(
                SANDBOX_PERMISSION_META_KEY.into(),
                serde_json::json!({"requestId":"incomplete"}),
            )]
            .into_iter()
            .collect(),
        );
        let request =
            acp::RequestPermissionRequest::new(acp::SessionId::new("parent"), call, vec![]);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        super::super::handle(
            xai_acp_lib::AcpClientMessage::RequestPermission(xai_acp_lib::AcpArgs {
                request,
                response_tx: tx,
            }),
            &mut app,
        );
        assert!(matches!(
            rx.try_recv().unwrap().unwrap().outcome,
            acp::RequestPermissionOutcome::Cancelled
        ));
        assert!(app.agents[&AgentId(0)].permission_queue.is_empty());
        app.agents.get_mut(&AgentId(0)).unwrap().session.yolo_mode = true;
        let mut call =
            acp::ToolCallUpdate::new("missing-confirmation", acp::ToolCallUpdateFields::default());
        call.meta = Some(
            [(
                SANDBOX_PERMISSION_META_KEY.into(),
                serde_json::json!(details("owner", "missing-nonce")),
            )]
            .into_iter()
            .collect(),
        );
        let request = acp::RequestPermissionRequest::new(
            acp::SessionId::new("parent"),
            call,
            vec![acp::PermissionOption::new(
                "sandbox-call",
                "Allow",
                acp::PermissionOptionKind::AllowOnce,
            )],
        );
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        super::super::handle(
            xai_acp_lib::AcpClientMessage::RequestPermission(xai_acp_lib::AcpArgs {
                request,
                response_tx: tx,
            }),
            &mut app,
        );
        assert!(matches!(
            rx.try_recv().unwrap().unwrap().outcome,
            acp::RequestPermissionOutcome::Cancelled
        ));
        assert!(
            app.agents[&AgentId(0)].permission_queue.is_empty(),
            "a sandbox card without the explicit-confirmation contract must fail closed"
        );
    }
}
