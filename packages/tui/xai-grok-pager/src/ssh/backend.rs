//! Purpose: Connect one local tab to a headless agent through OpenSSH.
//! Input: A destination or a request to bring the conversation back.
//! Output: An initialized ACP session. The pager keeps ownership of the terminal.

use std::path::PathBuf;
use std::time::Duration;

use agent_client_protocol as acp;
use anyhow::{Context, Result, ensure};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;
use xai_acp_lib::{AcpAgentTx, AcpClientMessage, AcpClientRx, acp_send};

use super::{Operation, Outcome, Request};
use crate::acp::{ConnectFlags, leader_bridge, permission_mode_request};

pub(crate) enum Response {
    Message(String),
    Sessions(Vec<super::RemoteSession>),
    NeedsSetup(super::Setup),
    NeedsCredential(super::credentials::Prompt),
    Login(super::Connection),
    Attached(Box<Attached>),
}

/// Purpose: Publish the session only after the destination accepts it.
/// Input: A successful new or load response. Output: State for a single tab.
pub(crate) struct Attached {
    pub id: acp::SessionId,
    pub cwd: PathBuf,
    pub tx: AcpAgentTx,
    pub models: Option<acp::SessionModelState>,
    pub meta: Option<acp::Meta>,
    pub commands: Vec<acp::AvailableCommand>,
    pub stream: Option<Stream>,
}

pub(crate) struct Stream {
    pub guard: DropGuard,
    pub rx: AcpClientRx,
    pub replay: Vec<AcpClientMessage>,
}

impl Stream {
    /// Purpose: Keep interactive replies live if a request arrives with the load response.
    /// Input: One message from the SSH agent. Output: Ordered replay for the new tab.
    pub(crate) fn buffer_replay(&mut self, mut message: AcpClientMessage) -> Result<()> {
        // Notifications can block the load. Only the user can answer an interactive request.
        match &mut message {
            AcpClientMessage::SessionNotification(args) => {
                let old = std::mem::replace(&mut args.response_tx, oneshot::channel().0);
                let _ = old.send(Ok(()));
            }
            AcpClientMessage::ExtNotification(args) => {
                let old = std::mem::replace(&mut args.response_tx, oneshot::channel().0);
                let _ = old.send(Ok(()));
            }
            AcpClientMessage::RequestPermission(_) | AcpClientMessage::ExtMethod(_) => {}
            _ => anyhow::bail!("Unexpected file or terminal request during SSH setup"),
        }
        self.replay.push(message);
        Ok(())
    }
}

/// Purpose: Keep blocking SSH probes and file copies off the rendering thread.
/// Input: An SSH action and the local agent. Output: A ready session or a status message.
pub(crate) async fn open(
    request: Request,
    local: AcpAgentTx,
    progress: impl Fn(super::Progress) + Send + Sync + 'static,
) -> Result<Response> {
    let operation = request.operation;
    let host = request.host.clone();
    let prepared = tokio::task::spawn_blocking(move || request.run(progress)).await??;
    let (tx, mut stream, cwd, id) = match prepared {
        Outcome::Message(message) => return Ok(Response::Message(message)),
        Outcome::Sessions(rows) => return Ok(Response::Sessions(rows)),
        Outcome::NeedsSetup(setup) => return Ok(Response::NeedsSetup(setup)),
        Outcome::NeedsCredential(prompt) => return Ok(Response::NeedsCredential(prompt)),
        Outcome::Login(ssh) => return Ok(Response::Login(ssh)),
        Outcome::Load(id, cwd) => (local, None, cwd, Some(id)),
        Outcome::Connect(command, cwd, id, connection) => {
            let (tx, stream) = connect(command, connection)?;
            (tx, Some(stream), cwd, id)
        }
    };
    let remote = stream.is_some();
    let attach = async {
        let commands = if remote {
            authenticate(&tx, &host).await?
        } else {
            Vec::new()
        };
        let (id, models, meta) = attach(&tx, cwd.clone(), id, operation).await?;
        Ok::<_, anyhow::Error>((id, models, meta, commands))
    };
    let (id, models, meta, commands) = tokio::time::timeout(Duration::from_secs(60), async {
        let Some(stream) = &mut stream else {
            return attach.await;
        };
        tokio::pin!(attach);
        loop {
            tokio::select! {
                result = &mut attach => return result,
                message = stream.rx.recv() => {
                    let message = message.context("SSH agent disconnected during setup")?;
                    stream.buffer_replay(message)?;
                }
            }
        }
    })
    .await
    .context("SSH session setup timed out")??;
    Ok(Response::Attached(Box::new(Attached {
        id,
        cwd,
        tx,
        models,
        meta,
        commands,
        stream,
    })))
}

/// Purpose: Use the remote agent's own credentials, tools and settings.
/// Input: An ACP sender. Output: The remote command catalog.
async fn authenticate(tx: &AcpAgentTx, host: &str) -> Result<Vec<acp::AvailableCommand>> {
    let (_, _, methods, default_method, commands, _, _) =
        crate::acp::initialize(tx, &ConnectFlags::default()).await?;
    let (required, label, method, mode) = crate::acp::startup_auth_metadata(&methods);
    let (needs_login, ..) = crate::acp::bounded_eager_auth(
        tx,
        &methods,
        default_method.as_ref(),
        required,
        label,
        method,
        mode,
    )
    .await;
    ensure!(!needs_login, "Sign in with /ssh login {host} first");
    Ok(commands)
}

type SessionInfo = (
    acp::SessionId,
    Option<acp::SessionModelState>,
    Option<acp::Meta>,
);

/// Purpose: Keep the visible transcript on a portal, and replay it on explicit resume.
/// Input: A destination directory, optional saved ID and SSH operation.
/// Output: The session metadata after the resident actor confirms Ask on resume.
async fn attach(
    tx: &AcpAgentTx,
    cwd: PathBuf,
    id: Option<Uuid>,
    operation: Operation,
) -> Result<SessionInfo> {
    let transfer = matches!(operation, Operation::Portal(_) | Operation::Return(_));
    let meta = serde_json::json!({
        "noReplay": transfer, "x.ai/restore_code": false,
        "yoloMode": false, "autoMode": false,
    })
    .as_object()
    .cloned();
    if let Some(id) = id {
        let id = acp::SessionId::new(id.to_string());
        let req = acp::LoadSessionRequest::new(id.clone(), cwd).meta(meta);
        let resp = acp_send(req, tx).await?;
        if matches!(operation, Operation::Resume(_)) {
            // A resident actor can retain Auto or always-approve despite the load metadata.
            let ack = acp_send(permission_mode_request(&id, "ask"), tx)
                .await
                .context("Could not set the remote session to Ask")?;
            let ack: serde_json::Value = serde_json::from_str(ack.0.get())?;
            ensure!(
                ack["error"].is_null() && ack["result"]["permissionMode"] == "ask",
                "The remote session did not confirm Ask mode"
            );
        }
        return Ok((id, resp.models, resp.meta));
    }
    let resp = acp_send(acp::NewSessionRequest::new(cwd).meta(meta), tx).await?;
    Ok((resp.session_id, resp.models, resp.meta))
}

/// Purpose: Transport ACP JSON lines over two pipes without a PTY.
/// Input: A prepared OpenSSH command and the private connection socket.
/// Output: A typed sender and a stream that owns the SSH child.
fn connect(
    command: std::process::Command,
    socket: super::transport::Connection,
) -> Result<(AcpAgentTx, Stream)> {
    let mut child = tokio::process::Command::from(command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Cannot start SSH agent")?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (in_tx, in_rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let bridge = leader_bridge::bridge_channels(
        out_tx,
        in_rx,
        cancel.clone(),
        None,
        xai_grok_shell::leader::ReconnectPolicy::bounded(),
    )?;
    tokio::spawn(async move {
        let _socket = socket;
        let read = async {
            while let Some(line) = output.next_line().await? {
                if in_tx.send(line).is_err() {
                    break;
                }
            }
            Ok::<_, std::io::Error>(())
        };
        let write = async {
            while let Some(line) = out_rx.recv().await {
                input.write_all(line.as_bytes()).await?;
                input.write_all(b"\n").await?;
            }
            Ok::<_, std::io::Error>(())
        };
        let result = tokio::select! {
            () = cancel.cancelled() => Ok(()),
            result = read => result,
            result = write => result,
        };
        if let Err(error) = result {
            tracing::warn!(%error, "SSH stream closed");
        }
        cancel.cancel();
        let _ = child.kill().await;
    });
    Ok((
        bridge.channel.tx,
        Stream {
            guard,
            rx: bridge.channel.rx,
            replay: Vec::new(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xai_acp_lib::AcpAgentMessage;
    use xai_grok_shell::session::ExtMethodResult;

    #[tokio::test]
    async fn resume_requires_an_ask_acknowledgement_from_the_loaded_actor() {
        let success = |mode: &str| {
            ExtMethodResult::success(serde_json::json!({ "permissionMode": mode }))
                .to_ext_response()
                .unwrap()
        };
        for (reply, accepted) in [
            (Ok(success("ask")), true),
            (Ok(success("auto")), false),
            (Err(acp::Error::invalid_request()), false),
        ] {
            let id = Uuid::new_v4();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                attach(&tx, "/remote".into(), Some(id), Operation::Resume(id)).await
            });
            let Some(AcpAgentMessage::LoadSession(load)) = rx.recv().await else {
                panic!("expected a session load");
            };
            assert_eq!(load.request.session_id.to_string(), id.to_string());
            load.response_tx
                .send(Ok(acp::LoadSessionResponse::new()))
                .unwrap();
            let Some(AcpAgentMessage::ExtMethod(change)) = rx.recv().await else {
                panic!("expected a permission request before attach");
            };
            assert_eq!(
                change.request.method.as_ref(),
                "x.ai/session/permission_mode"
            );
            let params: serde_json::Value =
                serde_json::from_str(change.request.params.get()).unwrap();
            assert_eq!(
                params,
                serde_json::json!({ "sessionId": id.to_string(), "permissionMode": "ask" })
            );
            assert!(!task.is_finished());
            change.response_tx.send(reply).unwrap();
            assert_eq!(task.await.unwrap().is_ok(), accepted);
        }
    }
}
