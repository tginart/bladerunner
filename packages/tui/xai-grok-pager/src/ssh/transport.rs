//! Purpose: Run the remote Bladerunner binary with the user's SSH configuration.
//! Input: A validated destination and a session operation.
//! Output: Status text, a new local session, or an imported conversation.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use xai_grok_shell::session::storage::jsonl::portal;

use super::credentials::Remedy;
use super::setup::{Probe, Setup, Source};
use super::{PROTOCOL, RemoteSession};

// Session data uses a separate stream. Only control replies use this buffer.
pub(super) const MAX_REPLY_BYTES: usize = 1024 * 1024;
const SETUP: &str = r#"set -eu
PATH="$PATH:$HOME/.bladerunner/bin:/opt/homebrew/bin:/usr/local/bin"
export PATH
enter_folder() {
    dir=$1
    case "$dir" in
        '~') dir=$HOME ;;
        '~/'*) dir=$HOME/${dir#??} ;;
        -*) dir=./$dir ;;
    esac
    CDPATH='' cd "$dir"
}
"#;
const LAUNCH: &str = r#"enter_folder "$1"
shift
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    Checking,
    CheckingModel,
    CopyingKey,
    Downloading,
    Installing(u8),
    Preparing,
    Copying { copied: u64, total: u64 },
    Opening(Uuid),
}

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub host: String,
    pub operation: Operation,
    pub remote_dir: Option<String>,
    pub local_dir: PathBuf,
    pub approved: Option<Source>,
    pub model_consent: Option<super::credentials::Consent>,
}

pub(crate) enum Outcome {
    Message(String),
    Sessions(Vec<RemoteSession>),
    NeedsSetup(Setup),
    NeedsCredential(super::credentials::Prompt),
    Login(Connection),
    Load(Uuid, PathBuf),
    Connect(Command, PathBuf, Option<Uuid>, Connection),
}

impl Request {
    /// Purpose: Check compatibility before any conversation leaves this computer.
    /// Input: The host, operation and both folders. Output: An action for the local UI.
    pub(crate) fn run(&self, progress: impl Fn(Progress) + Sync) -> Result<Outcome> {
        let host = &self.host;
        let mut ssh = Connection::new(host)?;
        // OpenSSH negotiates compression at the first probe on this control socket.
        ssh.compress = self.approved == Some(Source::Local)
            || matches!(self.operation, Operation::Portal(_) | Operation::Return(_));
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
                ssh.install(source, |p| progress(Progress::Installing(p)))?;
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
                let rows = ssh.exchange(LAUNCH, &[".", "ssh-portal", "list"], None)?;
                return Ok(Outcome::Sessions(parse_sessions(std::str::from_utf8(
                    &rows,
                )?)));
            }
            Operation::Login => return Ok(Outcome::Login(ssh)),
            _ => {}
        }
        let dir = self.remote_dir.as_deref();
        let mut directory = vec![dir.unwrap_or("."), "ssh-portal", "directory"];
        let copy = |copied, total| progress(Progress::Copying { copied, total });
        let resume_id;
        let id = match self.operation {
            Operation::Return(source) => {
                progress(Progress::Preparing);
                let file = ssh.stream(
                    LAUNCH,
                    &[".", "ssh-portal", "export", &source.to_string()],
                    |_| Ok(()),
                    |stdout| portal::receive(stdout, copy),
                )?;
                let id = portal::import(file, &self.local_dir)?;
                progress(Progress::Opening(id));
                return Ok(Outcome::Load(id, self.local_dir.clone()));
            }
            Operation::Portal(source) => {
                progress(Progress::Preparing);
                let (file, model) = portal::export_with_model(source)?;
                progress(Progress::CheckingModel);
                if let Some(mut prompt) = ssh.check_model(
                    dir.unwrap_or("."),
                    &model,
                    self.model_consent.as_ref(),
                    &progress,
                )? {
                    if matches!(prompt.action, Remedy::SignIn) && model.starts_with("openai-codex/")
                    {
                        prompt.action = Remedy::CodexLogin(ssh);
                    }
                    return Ok(Outcome::NeedsCredential(prompt));
                }
                let reply = ssh
                    .stream(
                        LAUNCH,
                        &[dir.unwrap_or("."), "ssh-portal", "import"],
                        move |stdin| portal::send(file, stdin, copy),
                        read_reply,
                    )
                    .context("Could not save the chat. Check the remote folder and free space")?;
                let id = std::str::from_utf8(&reply)?
                    .trim()
                    .parse()
                    .context("Invalid remote session ID")?;
                progress(Progress::Opening(id));
                Some(id)
            }
            Operation::Resume(id) => {
                resume_id = id.to_string();
                directory.push(&resume_id);
                Some(id)
            }
            Operation::New => None,
            _ => unreachable!(),
        };
        let folder = ssh.exchange(LAUNCH, &directory, None).with_context(|| {
            if let Some(dir) = dir {
                format!("Check that {dir} exists on {host}")
            } else {
                format!("Could not open the session folder on {host}")
            }
        })?;
        let cwd: PathBuf = serde_json::from_slice(&folder)?;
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

/// Purpose: Read the existing SSH v3 list without a change to the remote helper.
/// Input: One UUID, folder and title per line. Older titles can span lines.
/// Output: Selectable sessions. Only the UUID goes back to the remote host.
fn parse_sessions(rows: &str) -> Vec<RemoteSession> {
    let mut sessions = Vec::new();
    for line in rows.lines() {
        let Some((id, rest)) = line.split_once("  ") else {
            continue;
        };
        let Ok(id) = id.parse() else { continue };
        let (folder, title) = rest.split_once("  ").unwrap_or((rest, ""));
        sessions.push(RemoteSession {
            id,
            folder: folder.replace(char::is_control, " "),
            title: title.replace(char::is_control, " "),
        });
    }
    sessions
}

/// Keep the SSH control socket private for the lifetime of the stream.
pub(crate) struct Connection {
    pub(super) host: String,
    pub(super) private_backend: bool,
    compress: bool,
    #[cfg(unix)]
    pub(super) socket_dir: tempfile::TempDir,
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

    pub(crate) fn login(&self) -> Result<String> {
        let argv = [".", "login", "--openai", "--device-code"];
        let status = self
            .command("-t", LAUNCH, &argv)?
            .stdout(xai_tty_utils::dup_tui_stderr()?)
            .status()?;
        ensure!(status.success(), "Remote Bladerunner exited with {status}");
        Ok(format!("Signed in on {}", self.host))
    }

    pub(super) fn exchange(
        &self,
        script: &str,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        self.stream(
            script,
            args,
            |mut stdin| {
                if let Some(bytes) = input {
                    stdin.write_all(bytes)?;
                }
                Ok(())
            },
            read_reply,
        )
    }

    /// Purpose: Transfer session data on a separate SSH channel without a terminal.
    /// Input: A fixed script, its arguments and the two pipe handlers.
    /// Output: The response after both pipes and SSH finish successfully.
    #[allow(
        clippy::disallowed_methods,
        reason = "The caller waits for the SSH child on all paths"
    )]
    fn stream<T>(
        &self,
        script: &str,
        args: &[&str],
        send: impl FnOnce(ChildStdin) -> Result<()> + Send,
        receive: impl FnOnce(ChildStdout) -> Result<T>,
    ) -> Result<T> {
        let mut child = self
            .command("-T", script, args)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Cannot start ssh")?;
        // A login banner must not fill stdout while we send a large conversation.
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let transfer = std::thread::scope(|scope| {
            let writer = scope.spawn(move || send(stdin));
            let read = receive(stdout);
            if read.is_err() {
                let _ = child.kill();
            }
            let sent = writer.join().expect("SSH writer panicked");
            let reply = read?;
            sent?;
            Ok::<_, anyhow::Error>(reply)
        });
        let status = child.wait()?;
        if status.code() == Some(255) {
            anyhow::bail!(
                "SSH could not connect. Test access in a terminal with ssh -o BatchMode=yes {} hostname",
                self.host
            );
        }
        let reply = transfer?;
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

fn read_reply(stdout: ChildStdout) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stdout
        .take(MAX_REPLY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_REPLY_BYTES,
        "SSH control reply is too large"
    );
    Ok(bytes)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn ssh_session_rows_keep_only_valid_ids_and_literal_titles() {
        let id = Uuid::new_v4();
        let rows = parse_sessions(&format!(
            "login banner\n{id}  /my project  Title  with spaces\nmore text\n"
        ));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].folder, "/my project");
        assert_eq!(rows[0].title, "Title  with spaces");
        assert!(parse_sessions("").is_empty());
    }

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
