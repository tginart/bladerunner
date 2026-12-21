//! Purpose: Run the remote Bladerunner binary with the user's SSH configuration.
//! Input: A validated destination and a session operation.
//! Output: Status text, a new local session, or an imported conversation.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use xai_grok_shell::session::storage::jsonl::portal;

use super::PROTOCOL;
use super::setup::{Probe, Setup, Source};

const SETUP: &str = r#"set -eu
PATH="$PATH:$HOME/.bladerunner/bin:/opt/homebrew/bin:/usr/local/bin"
export PATH
"#;
const LAUNCH: &str = r#"dir=$1
shift
case "$dir" in
    '~') dir=$HOME ;;
    '~/'*) dir=$HOME/${dir#??} ;;
    -*) dir=./$dir ;;
esac
CDPATH='' cd "$dir"
exec "$cli" "$@""#;

#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum Operation {
    Check,
    Install,
    Login,
    List,
    New,
    Portal(Uuid),
    Resume(Uuid),
    Return(Uuid),
}

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub host: String,
    pub operation: Operation,
    pub remote_dir: Option<String>,
    pub local_dir: PathBuf,
    pub approved: Option<Source>,
}

pub(crate) enum Outcome {
    Message(String),
    NeedsSetup(Setup),
    Login(Connection),
    Load(Uuid, PathBuf),
    Connect(Command, PathBuf, Option<Uuid>, Connection),
}

impl Request {
    /// Purpose: Check compatibility before any conversation leaves this computer.
    /// Input: The host, operation and both folders. Output: An action for the local UI.
    pub(crate) fn run(&self, progress: impl Fn(u8)) -> Result<Outcome> {
        let host = &self.host;
        let mut ssh = Connection::new(host)?;
        // OpenSSH negotiates compression at the first probe on this control socket.
        ssh.compress = self.approved == Some(Source::Local);
        let version = match ssh.probe()? {
            Probe::Ready(version) => version,
            Probe::NeedsSetup(setup) => {
                let Some(source) = self.approved else {
                    return Ok(Outcome::NeedsSetup(setup));
                };
                ensure!(
                    source == setup.source,
                    "Remote platform changed. Retry /ssh"
                );
                ssh.install(source, progress)?;
                let Probe::Ready(version) = ssh.probe()? else {
                    anyhow::bail!("SSH backend verification failed on {host}");
                };
                version
            }
        };
        match self.operation {
            Operation::Check | Operation::Install => {
                return Ok(Outcome::Message(format!("{host} · {version}")));
            }
            Operation::List => {
                let rows = ssh.helper(&["list"], None, None)?;
                let rows = String::from_utf8(rows)?;
                let rows = rows.trim();
                let rows = if rows.is_empty() {
                    "No recent sessions"
                } else {
                    rows
                };
                return Ok(Outcome::Message(format!(
                    "{host} · /ssh resume {host} ID\n{rows}"
                )));
            }
            Operation::Login => return Ok(Outcome::Login(ssh)),
            _ => {}
        }
        let dir = self.remote_dir.as_deref();
        let mut directory = vec!["directory"];
        let resume_id;
        let id = match self.operation {
            Operation::Return(source) => {
                let bytes = ssh.helper(&["export", &source.to_string()], None, None)?;
                return Ok(Outcome::Load(
                    portal::import(&bytes, &self.local_dir)?,
                    self.local_dir.clone(),
                ));
            }
            Operation::Portal(source) => {
                let bytes = portal::export(source)?;
                let reply = ssh.helper(&["import"], dir, Some(&bytes))?;
                Some(
                    std::str::from_utf8(&reply)?
                        .trim()
                        .parse()
                        .context("Invalid remote session ID")?,
                )
            }
            Operation::Resume(id) => {
                resume_id = id.to_string();
                directory.push(&resume_id);
                Some(id)
            }
            Operation::New => None,
            _ => unreachable!(),
        };
        let cwd: PathBuf = serde_json::from_slice(&ssh.helper(&directory, dir, None)?)?;
        ensure!(
            cwd.is_absolute(),
            "Expected an absolute remote working directory"
        );
        let command = ssh.command(
            "-T",
            LAUNCH,
            &[
                cwd.to_str().context("Invalid remote folder")?,
                "agent",
                "--leader",
                "stdio",
            ],
        )?;
        Ok(Outcome::Connect(command, cwd, id, ssh))
    }
}

/// Keep the SSH control socket private for the lifetime of the stream.
pub(crate) struct Connection {
    pub(super) host: String,
    pub(super) private_backend: bool,
    compress: bool,
    #[cfg(unix)]
    socket_dir: tempfile::TempDir,
}

impl Connection {
    pub(crate) fn new(host: &str) -> Result<Self> {
        super::validate_host(host)?;
        Ok(Self {
            host: host.into(),
            private_backend: false,
            compress: false,
            #[cfg(unix)]
            socket_dir: {
                use std::os::unix::fs::PermissionsExt;
                tempfile::Builder::new()
                    .prefix("br-ssh-")
                    .permissions(std::fs::Permissions::from_mode(0o700))
                    .tempdir_in("/tmp")?
            },
        })
    }

    fn helper(&self, args: &[&str], dir: Option<&str>, data: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut argv = vec![dir.unwrap_or("."), "ssh-portal"];
        argv.extend(args);
        self.exchange(LAUNCH, &argv, data)
    }

    pub(crate) fn login(&self) -> Result<String> {
        let argv = [".", "login", "--openai", "--device-code"];
        let status = self
            .command("-t", LAUNCH, &argv)?
            .stdout(xai_tty_utils::dup_tui_stderr()?)
            .status()?;
        ensure!(status.success(), "Remote Bladerunner exited with {status}");
        Ok(format!("Signed in on {}", self.host))
    }

    /// Purpose: Keep terminal escapes and prompts out of the data channel.
    /// Input: A fixed script and optional snapshot or installer bytes.
    /// Output: Bounded stdout only after SSH confirms success.
    #[allow(
        clippy::disallowed_methods,
        reason = "The caller waits for the SSH child on all paths"
    )]
    pub(super) fn exchange(
        &self,
        script: &str,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let mut child = self
            .command("-T", script, args)?
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .spawn()
            .context("Cannot start ssh")?;
        let mut reply = Vec::new();
        // A login banner must not fill stdout while we send a large conversation.
        let mut stdout = child
            .stdout
            .take()
            .unwrap()
            .take(portal::MAX_BYTES as u64 + 1);
        let transfer = std::thread::scope(|scope| -> Result<()> {
            let writer = input.map(|bytes| {
                let mut stdin = child.stdin.take().unwrap();
                scope.spawn(move || stdin.write_all(bytes))
            });
            let read = stdout.read_to_end(&mut reply);
            if read.is_err() || reply.len() > portal::MAX_BYTES {
                let _ = child.kill();
            }
            read?;
            ensure!(reply.len() <= portal::MAX_BYTES, "SSH reply exceeds 64 MiB");
            if let Some(writer) = writer {
                writer.join().expect("SSH writer panicked")?;
            }
            Ok(())
        });
        let status = child.wait()?;
        transfer?;
        ensure!(
            status.success(),
            "SSH to {} failed with {status}",
            self.host
        );
        Ok(reply)
    }

    /// Purpose: Pass directories as literal positional arguments through the remote login shell.
    /// Input: A PTY switch, a fixed POSIX script and arguments. Output: One OpenSSH command.
    pub(super) fn command(&self, tty: &str, script: &str, args: &[&str]) -> Result<Command> {
        let cli = if self.private_backend {
            "$backend"
        } else {
            "bladerunner"
        };
        let script = format!(
            "{SETUP}protocol={PROTOCOL}\nbackend=\"$HOME/.bladerunner/ssh/$protocol/bladerunner\"\ncli=\"{cli}\"\n{script}"
        );
        let mut argv = vec!["sh", "-c", &script, "bladerunner"];
        argv.extend(args);
        let remote = shlex::try_join(argv).context("Invalid SSH argument")?;
        let mut cmd = Command::new("ssh");
        #[cfg(unix)]
        cmd.arg("-S")
            .arg(self.socket_dir.path().join("socket"))
            .args(["-o", "ControlMaster=auto", "-o", "ControlPersist=10"]);
        if self.compress {
            cmd.arg("-C");
        }
        if tty == "-T" {
            // Background SSH must never read the TUI keyboard or print over the prompt.
            cmd.args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=3",
            ])
            .stderr(Stdio::null());
        } else {
            cmd.stderr(xai_tty_utils::dup_tui_stderr()?);
        }
        cmd.args([tty, "-o", "ConnectTimeout=15", "--", &self.host, &remote]);
        Ok(cmd)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn ssh_backend_never_requests_a_terminal() -> Result<()> {
        let ssh = Connection::new("dev")?;
        let cmd = ssh.command("-T", LAUNCH, &[".", "agent", "--leader", "stdio"])?;
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert!(args.contains(&"-T") && args.contains(&"BatchMode=yes"));
        assert!(args.last().unwrap().ends_with("agent --leader stdio"));
        Ok(())
    }

    #[test]
    fn rejects_ssh_options_and_shell_syntax_as_hosts() {
        for host in [
            "",
            "-oProxyCommand=cmd",
            "-V",
            "host foo",
            "host;cmd",
            "host\n",
        ] {
            assert!(Connection::new(host).is_err());
        }
        for host in ["dev", "me@dev.example", "user@2001:db8::1"] {
            assert!(Connection::new(host).is_ok());
        }
    }

    /// Purpose: Pass the final command through a login shell without a network.
    /// Input: A host with a non-login PATH and a directory with shell metacharacters.
    /// Output: The exact requested folder and literal arguments.
    #[test]
    fn launch_preserves_literal_arguments_and_finds_the_default_install() -> Result<()> {
        let home = tempfile::tempdir()?;
        let bin = home.path().join(".bladerunner/bin");
        fs::create_dir_all(&bin)?;
        let program = bin.join("bladerunner");
        fs::write(&program, "#!/bin/sh\npwd\nprintf '%s\\n' \"$@\"\n")?;
        fs::set_permissions(program, fs::Permissions::from_mode(0o700))?;
        let dir = "repo's $(echo bad); $HOME";
        fs::create_dir(home.path().join(dir))?;
        let ssh = Connection::new("user@dev")?;
        let cmd = ssh.command("-t", LAUNCH, &[&format!("~/{dir}"), "--leader", "a b"])?;
        let output = Command::new("sh")
            .arg("-c")
            .arg(cmd.get_args().last().unwrap())
            .env("HOME", home.path())
            .env("PATH", "/bin:/usr/bin")
            .output()?;
        assert!(output.status.success(), "{:?}", output.stderr);
        let result = String::from_utf8(output.stdout)?;
        assert!(
            result.ends_with(&format!("/{dir}\n--leader\na b\n")),
            "{result}"
        );
        Ok(())
    }
}
