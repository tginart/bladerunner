//! Purpose: Attach a local Bladerunner tab to a session over OpenSSH.
//! Input: A slash command or a private request from the other terminal.
//! Output: A leader-backed remote session or a local conversation to open.

pub(crate) mod backend;
pub(crate) mod hosts;
mod setup;
mod transport;

use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use xai_grok_shell::session::persistence;
use xai_grok_shell::session::storage::jsonl::portal;

pub(crate) use setup::{Setup, Source};
pub(crate) use transport::{Connection, Operation, Outcome, Request};

const PROTOCOL: &str = "bladerunner-ssh-v2";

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
    Import,
    Export { id: Uuid },
    Directory { id: Option<Uuid> },
    List,
}

impl Helper {
    /// Purpose: Handle an SSH request without a model or an interactive sign-in.
    /// Input: The local session store and optional JSON on stdin.
    /// Output: A protocol version, session ID, saved conversation or recent session list.
    pub async fn run(&self) -> Result<()> {
        match self {
            Self::Probe => println!("{PROTOCOL} {}", xai_grok_version::VERSION),
            Self::Export { id } => io::stdout().lock().write_all(&portal::export(*id)?)?,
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
                let mut bytes = Vec::new();
                io::stdin()
                    .take(portal::MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                let id = portal::import(&bytes, &std::env::current_dir()?)?;
                println!("{id}");
            }
            Self::List => {
                for session in persistence::list_recent_summaries(30).await? {
                    if !session.is_hidden() && !session.is_unused_optimistic_husk() {
                        println!(
                            "{}  {}  {}",
                            session.info.id,
                            session.info.cwd,
                            session.display_title()
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
