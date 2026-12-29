//! Purpose: Attach a local Bladerunner tab to a session over OpenSSH.
//! Input: A slash command or a private request from the other terminal.
//! Output: A leader-backed remote session or a local conversation to open.

pub(crate) mod backend;
pub(crate) mod credentials;
pub(crate) mod folders;
pub(crate) mod hosts;
mod setup;
mod transport;

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use xai_grok_shell::session::persistence;
use xai_grok_shell::session::storage::jsonl::portal;

pub(crate) use setup::{Setup, Source};
pub(crate) use transport::{Connection, Operation, Outcome, Progress, Request};

const PROTOCOL: &str = "bladerunner-ssh-v3";

pub(crate) struct RemoteSession {
    pub id: Uuid,
    pub folder: String,
    pub title: String,
}

pub(crate) fn validate_host(host: &str) -> Result<()> {
    ensure!(
        !host.is_empty()
            && host.len() <= 512
            && !host.starts_with('-')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._-:[]%".contains(&b)),
        "Use an SSH host alias or user@host"
    );
    Ok(())
}

/// Purpose: Separate the binary transfer from the interactive terminal.
/// Input: A command on a non-PTY channel. Output: One response on stdout.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Helper {
    Probe,
    ModelAccess { model: String },
    InstallKey { model: String, scope: String },
    Import,
    Export { id: Uuid },
    Directory { id: Option<Uuid> },
    List,
}

impl Helper {
    /// Purpose: Handle an SSH request without a model or an interactive sign-in.
    /// Input: The local session store and an optional framed conversation on stdin.
    /// Output: A protocol version, session ID, saved conversation or recent session list.
    pub async fn run(&self) -> Result<()> {
        match self {
            Self::Probe => println!("{PROTOCOL} {}", xai_grok_version::VERSION),
            Self::ModelAccess { model } => {
                let status = xai_grok_shell::auth::portal::access(model)
                    .map_err(|_| anyhow::anyhow!("Cannot check model access"))?;
                serde_json::to_writer(io::stdout().lock(), &status)?;
            }
            Self::InstallKey { model, scope } => {
                credentials::receive_key(model, scope, io::stdin().lock())?
            }
            Self::Export { id } => {
                portal::send(portal::export(*id)?, io::stdout().lock(), |_, _| {})?
            }
            Self::Directory { id } => {
                ensure!(
                    xai_grok_sandbox::requested_confinement_profile().is_none(),
                    "SSH sessions need a background leader on the host"
                );
                let cwd: PathBuf = match id {
                    Some(id) => persistence::resolve_local_session_any_cwd(&id.to_string())
                        .context("Session not found on this SSH host")?
                        .into(),
                    None => std::env::current_dir()?,
                };
                serde_json::to_writer(io::stdout().lock(), &cwd)?;
            }
            Self::Import => {
                let file = portal::receive(io::stdin().lock(), |_, _| {})?;
                let id = portal::import(file, &std::env::current_dir()?)?;
                println!("{id}");
            }
            Self::List => {
                for session in persistence::list_recent_summaries(30).await? {
                    if !session.is_hidden() && !session.is_unused_optimistic_husk() {
                        println!(
                            "{}  {}  {}",
                            session.info.id,
                            session.info.cwd.replace(char::is_control, " "),
                            session.display_title().replace(char::is_control, " ")
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
