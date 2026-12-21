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

const INSTALLER: &[u8] = include_bytes!("../../../../../install.sh");
const SETUP: &str = r#"set -eu
PATH="$PATH:$HOME/.bladerunner/bin:/opt/homebrew/bin:/usr/local/bin"
export PATH
"#;
const PROBE: &str = r#"if command -v bladerunner >/dev/null; then
    if ! bladerunner ssh-portal probe 2>/dev/null; then
        printf 'unsupported '
        exec bladerunner --version
    fi
else
    echo missing
fi"#;

const LAUNCH: &str = r#"dir=$1
shift
case "$dir" in
    '~') dir=$HOME ;;
    '~/'*) dir=$HOME/${dir#??} ;;
    -*) dir=./$dir ;;
esac
CDPATH='' cd "$dir"
exec bladerunner "$@""#;

#[derive(Debug, PartialEq)]
pub(crate) enum Operation {
    Check,
    Install,
    Login,
    List,
    New,
    Portal(Uuid),
    Resume(Uuid),
}

#[derive(Debug)]
pub(crate) struct Request {
    pub host: String,
    pub operation: Operation,
    pub remote_dir: Option<String>,
    pub local_dir: PathBuf,
}

pub(crate) enum Outcome {
    Message(String),
    New,
    Load(Uuid, PathBuf),
}

impl Request {
    /// Purpose: Check compatibility before any conversation leaves this computer.
    /// Input: The host, operation and both folders. Output: An action for the local UI.
    pub(crate) fn run(&self) -> Result<Outcome> {
        let host = &self.host;
        let ssh = Connection::new(host)?;
        writeln!(xai_tty_utils::dup_tui_stderr()?, "Connecting to {host}…")?;
        let version = ssh.prepare(&self.operation)?;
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
            Operation::Login => {
                ssh.interactive(&["login", "--openai", "--device-code"], None)?;
                return Ok(Outcome::Message(format!("Signed in on {host}")));
            }
            _ => {}
        }
        let dir = self.remote_dir.as_deref();
        let id = match self.operation {
            Operation::Portal(source) => {
                let bytes = portal::export(source)?;
                let reply = ssh.helper(&["import"], dir, Some(&bytes))?;
                std::str::from_utf8(&reply)?
                    .trim()
                    .parse()
                    .context("Invalid remote session ID")?
            }
            Operation::Resume(id) => id,
            Operation::New => Uuid::new_v4(),
            _ => unreachable!(),
        };
        let token = Uuid::new_v4().to_string();
        let mode = if self.operation == Operation::New {
            "--session-id"
        } else {
            "--resume"
        };
        let reconnect = format!("/ssh resume {host} {id}");
        writeln!(
            xai_tty_utils::dup_tui_stderr()?,
            "Remote session · {reconnect}"
        )?;
        ssh.interactive(
            &[
                "--leader",
                &format!("--ssh-client={token}@{host}"),
                mode,
                &id.to_string(),
            ],
            dir,
        )
        .with_context(|| format!("Disconnected. Reconnect with {reconnect}"))?;
        let reply = ssh
            .helper(&["collect", &token], None, None)
            .with_context(|| format!("Could not check the return request. Try {reconnect}"))?;
        self.handle_return(&reply, id)
    }

    /// Purpose: Use the last active remote tab for the reconnect hint.
    /// Input: The return message and the initial ID for a normal quit.
    /// Output: The next local action or a reconnect command.
    fn handle_return(&self, reply: &[u8], initial: Uuid) -> Result<Outcome> {
        let host = &self.host;
        if reply.is_empty() || reply.starts_with(b"detach ") {
            let id = match reply.strip_prefix(b"detach ") {
                Some(bytes) => std::str::from_utf8(bytes)?.parse()?,
                None => initial,
            };
            return Ok(Outcome::Message(format!(
                "Detached. Reconnect with /ssh resume {host} {id}"
            )));
        }
        match reply {
            b"new" => Ok(Outcome::New),
            _ => {
                let id = portal::import(reply, &self.local_dir).with_context(|| {
                    format!("Could not import the conversation. Try /ssh resume {host} {initial}")
                })?;
                Ok(Outcome::Load(id, self.local_dir.clone()))
            }
        }
    }
}

/// Purpose: Reuse one authenticated SSH connection for the probe, transfer and TUI.
/// Input: A host alias. Output: Commands with a private, short-lived control socket.
struct Connection<'a> {
    host: &'a str,
    #[cfg(unix)]
    socket_dir: tempfile::TempDir,
}

impl<'a> Connection<'a> {
    fn new(host: &'a str) -> Result<Self> {
        super::validate_host(host)?;
        Ok(Self {
            host,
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

    /// Purpose: Use the bundled release installer only when the binary is absent.
    /// Input: The requested operation. Output: A compatible remote version or a setup hint.
    fn prepare(&self, operation: &Operation) -> Result<String> {
        let mut reply = self
            .exchange(PROBE, &[], None)
            .context("Check SSH access and update Bladerunner on the host if needed")?;
        if reply == b"missing\n" {
            if *operation == Operation::Check {
                return Ok(format!("Not installed. Run /ssh install {}", self.host));
            }
            writeln!(
                xai_tty_utils::dup_tui_stderr()?,
                "Installing Bladerunner on {}…",
                self.host
            )?;
            self.exchange("exec sh -s >&2", &[], Some(INSTALLER))
                .context("Remote Bladerunner installation failed")?;
            reply = self.exchange(PROBE, &[], None)?;
        }
        let response = std::str::from_utf8(&reply)?.trim();
        if let Some(version) = response.strip_prefix("unsupported ") {
            let message = format!(
                "{version} is installed but lacks /ssh support. Update Bladerunner on {}.",
                self.host
            );
            if *operation == Operation::Check {
                return Ok(message);
            }
            anyhow::bail!(message);
        }
        let version = response
            .strip_prefix(PROTOCOL)
            .and_then(|value| value.strip_prefix(' '))
            .context("Incompatible remote Bladerunner. Update it and retry")?;
        Ok(format!("Bladerunner {}", version.trim()))
    }

    fn helper(&self, args: &[&str], dir: Option<&str>, data: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut argv = vec![dir.unwrap_or("."), "ssh-portal"];
        argv.extend(args);
        self.exchange(LAUNCH, &argv, data)
    }

    fn interactive(&self, args: &[&str], dir: Option<&str>) -> Result<()> {
        let mut argv = vec![dir.unwrap_or(".")];
        argv.extend(args);
        let status = self
            .command("-t", LAUNCH, &argv)?
            .stdout(xai_tty_utils::dup_tui_stderr()?)
            .status()?;
        ensure!(status.success(), "Remote Bladerunner exited with {status}");
        Ok(())
    }

    /// Purpose: Keep terminal escapes and prompts out of the data channel.
    /// Input: A fixed script and optional snapshot or installer bytes.
    /// Output: Bounded stdout only after SSH confirms success.
    #[allow(
        clippy::disallowed_methods,
        reason = "The caller waits for the SSH child on all paths"
    )]
    fn exchange(&self, script: &str, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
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
    fn command(&self, tty: &str, script: &str, args: &[&str]) -> Result<Command> {
        let script = format!("{SETUP}{script}");
        let mut argv = vec!["sh", "-c", &script, "bladerunner"];
        argv.extend(args);
        let remote = shlex::try_join(argv).context("Invalid SSH argument")?;
        let mut cmd = Command::new("ssh");
        #[cfg(unix)]
        cmd.arg("-S")
            .arg(self.socket_dir.path().join("socket"))
            .args(["-o", "ControlMaster=auto", "-o", "ControlPersist=10"]);
        cmd.args([tty, "-o", "ConnectTimeout=15", "--", self.host, &remote])
            .stderr(xai_tty_utils::dup_tui_stderr()?);
        Ok(cmd)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn detach_reconnects_to_the_active_remote_tab() -> Result<()> {
        let request = Request {
            host: "dev".into(),
            operation: Operation::New,
            remote_dir: None,
            local_dir: PathBuf::new(),
        };
        let initial = Uuid::new_v4();
        let active = Uuid::new_v4();
        let message = format!("detach {active}");
        for (reply, expected) in [("", initial), (message.as_str(), active)] {
            let result = request.handle_return(reply.as_bytes(), initial)?;
            assert!(matches!(result, Outcome::Message(text)
                if text.ends_with(&format!("/ssh resume dev {expected}"))));
        }
        assert!(request.handle_return(b"detach invalid", initial).is_err());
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
