//! Session meta-information handlers.
//!
//! Router pattern: single `handle()` dispatches by method name.
//! Business logic delegates to pure functions or MvpAgent methods.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::{self as acp};
use serde::Deserialize;

use super::super::mvp_agent::MvpAgent;
use crate::session::persistence::{Summary, list_recent_summaries, list_summaries};
use crate::session::{
    AllSessionOverviewRequest, AllSessionOverviewResponse, ContextInfo, ExtMethodResult,
    SessionCommand, SessionInfoData, SessionInfoResponse, SessionListRequest, SessionListResponse,
};

/// Mirrors the display title (`generated_title`, else `session_summary`) into
/// `session_summary` so clients that only read that field show the same title
/// as `display_title()` — including after a `/rename` that updated only
/// `generated_title`. Mutates the response copy only; never persisted.
fn backfill_session_summary(summary: &mut Summary) {
    let display = summary.display_title().to_owned();
    if !display.is_empty() && display != summary.session_summary {
        summary.session_summary = display;
    }
}

/// Router for x.ai/session/* and x.ai/session_summaries/* methods.
pub(crate) async fn handle(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    match args.method.as_ref() {
        "x.ai/session/permission_mode" => handle_session_permission_mode(agent, args).await,
        crate::assistant::DEMOTE_METHOD => handle_demote_assistant(agent, args).await,
        "x.ai/session/info" => handle_session_info(agent, args).await,
        "x.ai/session/close" => handle_session_close(agent, args).await,
        "x.ai/session/list" => handle_session_list(agent, args).await,
        "x.ai/sessions/list" => handle_roster_list(agent, args).await,
        m if m.starts_with("x.ai/session_summaries/") => {
            handle_session_summaries(agent, args).await
        }
        _ => Err(acp::Error::method_not_found()),
    }
}

async fn handle_demote_assistant(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    let req: crate::assistant::DemoteRequest = serde_json::from_str(args.params.get())
        .map_err(|e| acp::Error::invalid_params().data(e.to_string()))?;
    let id = acp::SessionId::new(req.session_id);
    let profile = agent
        .demote_assistant(&id, req.generation, &req.successor)
        .await?;
    ExtMethodResult::success(profile)
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

/// `x.ai/sessions/list` — the FleetView roster. Returns every
/// resident session plus recently-touched on-disk `Dormant` sessions. Clients
/// poll this while the dashboard is open and reconcile against the
/// `x.ai/sessions/changed` broadcast.
async fn handle_roster_list(
    agent: &MvpAgent,
    _args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    let sessions = agent.build_roster().await;
    ExtMethodResult::success(crate::agent::roster::RosterListResponse { sessions })
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfoRequest {
    session_id: Option<String>,
    #[serde(default)]
    probe_only: bool,
}

#[derive(Deserialize)]
struct RecentSessionsRequest {
    limit: usize,
}

async fn handle_session_info(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    let req: SessionInfoRequest = serde_json::from_str(args.params.get())
        .map_err(|e| acp::Error::invalid_params().data(format!("invalid params: {e}")))?;

    let session_id = req.session_id.or_else(|| {
        agent
            .resident_ids()
            .into_iter()
            .next()
            .map(|id| id.0.to_string())
    });

    let Some(session_id) = session_id else {
        return ExtMethodResult::success(serde_json::json!({}))
            .to_ext_response()
            .map_err(|e| acp::Error::internal_error().data(e.to_string()));
    };

    let sid = acp::SessionId::new(session_id.clone());
    let Some(session) = agent.resident_handle(&sid) else {
        return ExtMethodResult::success(serde_json::json!({}))
            .to_ext_response()
            .map_err(|e| acp::Error::internal_error().data(e.to_string()));
    };

    if req.probe_only {
        // A heartbeat needs the actor's reply, without a full tool and token inventory.
        wait_for_session_actor(&session.cmd_tx).await?;
        return ExtMethodResult::success(serde_json::json!({"sessionId": session_id}))
            .to_ext_response()
            .map_err(|e| acp::Error::internal_error().data(e.to_string()));
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    let _ = session
        .cmd_tx
        .send(SessionCommand::GetSessionInfo { responds_to: tx });
    let info = rx.await.ok();

    // Construct display data for `/session-info`.
    let mut data = info.unwrap_or_else(|| SessionInfoData {
        agent_name: None,
        model: None,
        model_display_name: None,
        resolved_model_id: None,
        model_fingerprint: None,
        show_model_fingerprint: false,
        api_backend: None,
        conversation_id: None,
        turns: 0,
        turn_index: 0,
        context: ContextInfo {
            auto_compact_threshold_percent:
                crate::util::config::DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT,
            ..ContextInfo::default()
        },
    });

    // Calculate the model's display name.
    data.model_display_name = agent
        .models_manager
        .models()
        .get(session.model_id.0.as_ref())
        .and_then(|entry| entry.info.name.clone());

    // Construct `SessionInfoResponse`.
    let response = SessionInfoResponse {
        session_id,
        cwd: session.info.cwd.clone(),
        data,
    };

    // Wrap `SessionInfoResponse` in `ExtMethodResult` and return it.
    ExtMethodResult::success(serde_json::to_value(&response).unwrap_or_default())
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

async fn handle_session_close(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CloseRequest {
        session_id: String,
    }

    let req: CloseRequest = serde_json::from_str(args.params.get())
        .map_err(|e| acp::Error::invalid_params().data(format!("invalid params: {e}")))?;

    let sid = acp::SessionId::new(req.session_id);
    let outcome = agent.close_active_session(&sid).await;
    tracing::info!(
        session_id = %sid.0,
        ?outcome,
        "x.ai/session/close"
    );

    // `success` stays for existing callers; `outcome` says what the close
    // actually did (`closed` / `notResident` / `superseded`).
    ExtMethodResult::success(serde_json::json!({
        "success": true,
        "outcome": outcome.wire_str(),
    }))
    .to_ext_response()
    .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

async fn handle_session_summaries(
    _agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    match args.method.as_ref() {
        "x.ai/session_summaries/session_list" => {
            let req = serde_json::from_str::<SessionListRequest>(args.params.get())?;
            let cwd = req.workspace_directory.to_string_lossy().to_string();

            let _timer = crate::instrumentation_timer!("session.list_sessions_for_workspace");

            let mut summaries = list_summaries(Some(&cwd)).await.map_err(|e| {
                acp::Error::internal_error().data(format!("failed to list sessions: {e}"))
            })?;
            for s in &mut summaries {
                backfill_session_summary(s);
            }

            let value = serde_json::to_value(SessionListResponse {
                session_summaries: summaries,
            })
            .map(|v| serde_json::value::to_raw_value(&v).map(Arc::from))
            .expect("to work")
            .expect("to work");

            Ok(acp::ExtResponse::new(value))
        }
        "x.ai/session_summaries/workspace_list" => {
            tracing::debug!("xai/session_summaries/workspace_list is working");
            let _req = serde_json::from_str::<AllSessionOverviewRequest>(args.params.get())?;

            let _timer = crate::instrumentation_timer!("session.list_sessions_for_load");

            let summaries = list_summaries(None).await.map_err(|e| {
                acp::Error::internal_error().data(format!("failed to list workspaces: {e}"))
            })?;

            summaries_to_overview_response(summaries)
        }
        "x.ai/session_summaries/workspace_list_recent" => {
            let req = serde_json::from_str::<RecentSessionsRequest>(args.params.get())?;

            let _timer = crate::instrumentation_timer!("session.list_sessions_recent");

            let limit = req.limit.min(10_000);
            let mut summaries = list_recent_summaries(limit).await.map_err(|e| {
                acp::Error::internal_error().data(format!("failed to list workspaces: {e}"))
            })?;
            for s in &mut summaries {
                backfill_session_summary(s);
            }

            let value = serde_json::to_value(&summaries)
                .map(|v| serde_json::value::to_raw_value(&v).map(Arc::from))
                .expect("to work")
                .expect("to work");

            Ok(acp::ExtResponse::new(value))
        }
        _ => Err(acp::Error::method_not_found()),
    }
}

/// Group summaries by cwd and serialize into an [`AllSessionOverviewResponse`].
fn summaries_to_overview_response(summaries: Vec<Summary>) -> Result<acp::ExtResponse, acp::Error> {
    let mut by_cwd: BTreeMap<String, Vec<Summary>> = Default::default();
    for mut s in summaries {
        backfill_session_summary(&mut s);
        by_cwd.entry(s.info.cwd.clone()).or_default().push(s);
    }

    let value = serde_json::to_value(AllSessionOverviewResponse {
        all_sessions: by_cwd
            .into_iter()
            .map(|(k, v)| (PathBuf::from(k), v))
            .collect(),
    })
    .map(|v| serde_json::value::to_raw_value(&v).map(Arc::from))
    .expect("to work")
    .expect("to work");

    Ok(acp::ExtResponse::new(value))
}
// ── Merged session list (local + remote) ─────────────────────────────

async fn handle_session_list(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    use crate::session::unified_list;

    // Under chat mode `parse_list_req` force-rewrites `kind` to conversations
    // unless `local-workspace` is compiled in and the client sent chat/build.
    let req = unified_list::parse_list_req(args.params.get())
        .map_err(|e| acp::Error::invalid_params().data(format!("invalid params: {e}")))?;
    tracing::debug!(
        chat_mode_forced_kind = crate::agent::chat_modes::process_chat_mode_enabled(),
        "session/list"
    );

    let registry_client = agent.session_registry_client();
    let conversations_client = agent.conversations_client();
    let result = unified_list::build_unified_list(
        registry_client.as_ref(),
        conversations_client.as_ref(),
        req,
    )
    .await;

    ExtMethodResult::success(unified_list::ext_list_response(result))
        .to_ext_response()
        .map_err(|e| acp::Error::internal_error().data(e.to_string()))
}

/// Build sessions in exactly the requested directory. A page walk cannot reach
/// past `over_fetch(limit)` rows per cwd: the local lane re-scans that window
/// each page instead of seeking to the cursor.
pub(crate) async fn handle_list_sessions(
    agent: &MvpAgent,
    args: acp::ListSessionsRequest,
) -> Result<acp::ListSessionsResponse, acp::Error> {
    use crate::session::unified_list;

    // Kept in step with the capability, withheld under chat mode.
    if crate::agent::chat_modes::process_chat_mode_enabled() {
        return Err(acp::Error::method_not_found());
    }

    let additional_directories = args.additional_directories.len();
    let cwd = args.cwd.map(|p| p.to_string_lossy().into_owned());
    let mut req = unified_list::ListReq {
        cwd: cwd.clone(),
        cursor: args.cursor,
        meta: args.meta.map(serde_json::Value::Object),
        cwd_scope: unified_list::CwdScope::Only,
        ..Default::default()
    };
    unified_list::force_kind(&mut req, unified_list::SessionKind::Build);

    let registry_client = agent.session_registry_client();
    let conversations_client = agent.conversations_client();
    let result = unified_list::build_unified_list(
        registry_client.as_ref(),
        conversations_client.as_ref(),
        req,
    )
    .await;

    let meta = unified_list::acp_response_meta(&result);
    // `CwdScope::Only` already dropped rows the schema cannot represent, so this
    // conversion discards nothing and the page keeps the size it was given.
    let sessions: Vec<acp::SessionInfo> = result
        .rows
        .into_iter()
        .filter_map(|row| row.into_session_info().try_into().ok())
        .collect();

    tracing::debug!(
        cwd = cwd.as_deref().unwrap_or("<all>"),
        paged = result.next_cursor.is_some(),
        returned = sessions.len(),
        additional_directories,
        "session/list"
    );

    Ok(acp::ListSessionsResponse::new(sessions)
        .next_cursor(result.next_cursor)
        .meta(meta))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionPermissionModeRequest {
    session_id: String,
    permission_mode: String,
}

/// Purpose: This function applies one session's permission mode with an actor barrier.
/// Input: The target session identity and canonical permission choice.
/// Output: An acknowledgement after the actor applies the permission commands.
/// Note: Managed locks and the auto-mode gate still control the effective mode.
async fn handle_session_permission_mode(
    agent: &MvpAgent,
    args: &acp::ExtRequest,
) -> Result<acp::ExtResponse, acp::Error> {
    let request: SessionPermissionModeRequest = serde_json::from_str(args.params.get())
        .map_err(|error| acp::Error::invalid_params().data(error.to_string()))?;
    if !matches!(
        request.permission_mode.as_str(),
        "ask" | "default" | "always-approve" | "auto"
    ) {
        return Err(acp::Error::invalid_params().data("Unknown permission mode"));
    }
    let session_id = acp::SessionId::new(request.session_id);
    let session = agent
        .resident_handle(&session_id)
        .ok_or_else(|| acp::Error::invalid_params().data("Session does not exist"))?;
    let yolo = request.permission_mode == "always-approve";
    let auto = request.permission_mode == "auto";
    apply_permission_mode_to_actor(&session.cmd_tx, &request.permission_mode).await?;
    let actual_yolo = session.permission_handle.is_yolo_mode();
    let actual_auto = session.permission_handle.is_auto_mode();
    agent.with_resident_mut(&session_id, |handle| handle.yolo_mode = actual_yolo);
    if session.assistant_generation.is_some() {
        crate::assistant::remember_mode(&session_id.0, actual_yolo, actual_auto)
            .map_err(|e| acp::Error::internal_error().data(e.to_string()))?;
    }
    if actual_yolo != yolo || actual_auto != auto {
        return Err(acp::Error::invalid_request()
            .data("The requested permission mode is disabled by policy"));
    }
    ExtMethodResult::success(serde_json::json!({ "permissionMode": request.permission_mode }))
        .to_ext_response()
        .map_err(|error| acp::Error::internal_error().data(error.to_string()))
}

/// Purpose: This function places permission commands and a barrier on one actor queue.
/// Input: The target actor sender and canonical permission mode.
/// Output: Success after the actor processes both permission commands.
async fn apply_permission_mode_to_actor(
    sender: &tokio::sync::mpsc::UnboundedSender<SessionCommand>,
    permission_mode: &str,
) -> Result<(), acp::Error> {
    let unavailable =
        || acp::Error::internal_error().data("Session permission actor is unavailable");
    sender
        .send(SessionCommand::SetYoloMode {
            enabled: permission_mode == "always-approve",
        })
        .map_err(|_| unavailable())?;
    sender
        .send(SessionCommand::SetAutoMode {
            enabled: permission_mode == "auto",
        })
        .map_err(|_| unavailable())?;
    wait_for_session_actor(sender).await
}

/// Purpose: Confirm the actor can process commands after all previous requests.
/// Input: The actor queue. Output: Success or a bounded failure.
async fn wait_for_session_actor(
    sender: &tokio::sync::mpsc::UnboundedSender<SessionCommand>,
) -> Result<(), acp::Error> {
    let unavailable = || acp::Error::internal_error().data("Session actor is unavailable");
    let (response, receiver) = tokio::sync::oneshot::channel();
    sender
        .send(SessionCommand::GetCurrentPromptMode {
            responds_to: response,
        })
        .map_err(|_| unavailable())?;
    tokio::time::timeout(std::time::Duration::from_secs(10), receiver)
        .await
        .map_err(|_| acp::Error::internal_error().data("Session actor timed out"))?
        .map_err(|_| unavailable())?;
    Ok(())
}

#[cfg(test)]
mod permission_replay_tests {
    use super::*;

    #[tokio::test]
    async fn permission_replay_ack_waits_for_both_actor_commands() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut apply =
            tokio::spawn(async move { apply_permission_mode_to_actor(&sender, "ask").await });
        assert!(matches!(
            receiver.recv().await,
            Some(SessionCommand::SetYoloMode { enabled: false })
        ));
        assert!(matches!(
            receiver.recv().await,
            Some(SessionCommand::SetAutoMode { enabled: false })
        ));
        let Some(SessionCommand::GetCurrentPromptMode { responds_to }) = receiver.recv().await
        else {
            panic!("actor barrier");
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut apply)
                .await
                .is_err()
        );
        responds_to
            .send(crate::session::plan_mode::PromptMode::Agent)
            .unwrap();
        apply.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn permission_replay_does_not_ack_a_missing_actor() {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        drop(receiver);
        assert!(
            apply_permission_mode_to_actor(&sender, "ask")
                .await
                .is_err()
        );
    }
}
