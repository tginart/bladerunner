//! Purpose: Connect two independent Bladerunner terminals over OpenSSH.
//! Input: A slash command or a private request from the other terminal.
//! Output: A leader-backed remote session or a local conversation to open.

pub(crate) mod hosts;
mod transport;

use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use xai_grok_shell::session::persistence;
use xai_grok_shell::session::storage::jsonl::portal;
use xai_grok_shell::util::grok_home::{create_dir_all_owner_only, grok_home};

pub(crate) use transport::{Operation, Outcome, Request};

const PROTOCOL: &str = "bladerunner-ssh-v1";

/// Purpose: Keep the displayed SSH destination and the return channel together.
/// Input: The connection UUID and the host alias. Output: The remote terminal identity.
#[derive(Clone, Debug)]
pub struct Client {
    pub(crate) token: Uuid,
    pub(crate) host: String,
}

impl std::str::FromStr for Client {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (token, host) = value
            .split_once('@')
            .context("Expected a connection ID and host")?;
        validate_host(host)?;
        Ok(Self {
            token: token.parse()?,
            host: host.into(),
        })
    }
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
    Import,
    Collect { token: Uuid },
    List,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum ReturnRequest {
    New,
    Detach(Uuid),
    Portal(Uuid),
}

impl Helper {
    /// Purpose: Handle an SSH request without a model or an interactive sign-in.
    /// Input: The local session store and optional JSON on stdin.
    /// Output: A protocol version, session ID, saved conversation or recent session list.
    pub async fn run(&self) -> Result<()> {
        match self {
            Self::Probe => println!("{PROTOCOL} {}", xai_grok_version::VERSION),
            Self::Import => {
                let mut bytes = Vec::new();
                io::stdin()
                    .take(portal::MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                let id = portal::import(&bytes, &std::env::current_dir()?)?;
                println!("{id}");
            }
            Self::Collect { token } => {
                let path = return_path(*token);
                let request = match fs::read(&path) {
                    Ok(bytes) => serde_json::from_slice(&bytes)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                fs::remove_file(path)?;
                match request {
                    ReturnRequest::New => print!("new"),
                    ReturnRequest::Detach(id) => print!("detach {id}"),
                    ReturnRequest::Portal(id) => {
                        io::stdout().lock().write_all(&portal::export(id)?)?;
                    }
                }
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

/// Purpose: Match the user's return request to this SSH client even after a tab switch.
/// Input: A one-use connection token and the action for the local terminal.
/// Output: A private file with the action and optional session ID.
pub(crate) fn request_return(token: Uuid, request: ReturnRequest) -> Result<()> {
    let path = return_path(token);
    if let ReturnRequest::Portal(id) = request {
        portal::check_source(id)?;
    }
    create_dir_all_owner_only(path.parent().unwrap())?;
    serde_json::to_writer(fs::File::create_new(path)?, &request)
        .context("Cannot request local session")
}

fn return_path(token: Uuid) -> PathBuf {
    grok_home().join("ssh").join(token.to_string())
}
