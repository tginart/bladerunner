//! Purpose: Check one model before a portal sends a chat.
//! Input: The saved model ID and optional consent from the local terminal.
//! Output: A prompt, a verified sign-in, or a single approved SCP transfer.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use uuid::Uuid;
use wait_timeout::ChildExt;
use xai_grok_shell::auth::portal::{self, Access};

use super::{Connection, Progress};

// Early SSH v3 helpers have no model-access subcommand. A CLI usage error
// permits an explicit unchecked transfer, never a credential transfer.
const CHECK: &str = r#"enter_folder "$1"
"$cli" ssh-portal model-access -- "$2" || {
    code=$?
    [ "$code" = 2 ] || exit "$code"
    printf 'unsupported'
}"#;

// Keep this SSH channel open during SCP. EOF cancels the import and runs
// the same cleanup as success. Neither side takes a file name from the peer.
const RECEIVE: &str = r#"enter_folder "$1"
umask 077
mkdir "$3"
trap 'rm -f "$3/key"; rmdir "$3"' EXIT
trap 'exit 1' HUP INT TERM
printf 'ready\n'
read -r decision
[ "$decision" = install ]
"$cli" ssh-portal install-key -- "$2" "$4" < "$3/key" >/dev/null"#;

pub(crate) struct Prompt {
    pub model: String,
    pub action: Remedy,
}

pub(crate) enum Remedy {
    Copy(Consent),
    CodexLogin(Connection),
    SignIn,
    Unverified,
}

// A request may live in the UI and be cloned for progress. Never retain the key.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Consent {
    model: String,
    host: String,
    pub(crate) scope: String,
    fingerprint: Option<blake3::Hash>,
}

impl Consent {
    pub(crate) fn for_key(host: &str, model: &str, scope: &str, key: &str) -> Self {
        Self {
            host: host.into(),
            model: model.into(),
            scope: scope.into(),
            fingerprint: Some(blake3::hash(key.as_bytes())),
        }
    }

    pub(crate) fn unchecked(host: &str, model: String) -> Self {
        Self {
            host: host.to_owned(),
            model,
            scope: String::new(),
            fingerprint: None,
        }
    }
}

impl std::fmt::Debug for Consent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SCP consent")
    }
}

impl Connection {
    /// Purpose: Check the target with its effective model settings before export.
    /// Input: The destination, model and a possible one-use approval.
    /// Output: No action when ready. Only a fresh, matching approval permits SCP.
    pub(super) fn check_model(
        &self,
        dir: &str,
        model: &str,
        consent: Option<&Consent>,
        progress: impl Fn(Progress),
    ) -> Result<Option<Prompt>> {
        ensure!(
            !model.is_empty() && model.len() <= 512 && !model.contains(char::is_control),
            "Invalid session model"
        );
        let status = self.model_access(dir, model)?;
        let action = match status {
            Some(Access::Ready) => return Ok(None),
            Some(Access::MissingKey(scope)) if !self.host.contains(':') => {
                if let Some(key) = portal::saved_key(model, &scope)? {
                    let expected = Consent::for_key(&self.host, model, &scope, &key);
                    if let Some(approved) = consent.filter(|c| c.fingerprint.is_some()) {
                        ensure!(
                            approved == &expected,
                            "The model, host or key changed. Retry the portal."
                        );
                        progress(Progress::CopyingKey);
                        self.copy_key(dir, model, &scope, &key)?;
                        ensure!(
                            self.model_access(dir, model)? == Some(Access::Ready),
                            "The host still needs a login for this model. Check /providers on the host."
                        );
                        return Ok(None);
                    }
                    Remedy::Copy(expected)
                } else {
                    Remedy::SignIn
                }
            }
            Some(Access::SignIn | Access::MissingKey(_)) => Remedy::SignIn,
            None | Some(Access::UnknownModel) => {
                if consent.is_some_and(|c| {
                    c.host == self.host && c.model == model && c.fingerprint.is_none()
                }) {
                    return Ok(None);
                }
                Remedy::Unverified
            }
        };
        Ok(Some(Prompt {
            model: model.into(),
            action,
        }))
    }

    fn model_access(&self, dir: &str, model: &str) -> Result<Option<Access>> {
        let reply = self
            .exchange(CHECK, &[dir, model], None)
            .context("Cannot check model access. Check the remote folder and configuration")?;
        if reply == b"unsupported" {
            return Ok(None);
        }
        let status = serde_json::from_slice(&reply)
            .map_err(|_| anyhow::anyhow!("Invalid model access reply"))?;
        Ok(Some(status))
    }

    /// Purpose: Stage just one provider key in private files for the duration of SCP.
    /// Input: The host, model, and approved key. Output: A completed host-side merge.
    #[allow(
        clippy::disallowed_methods,
        reason = "Both children are waited on before return"
    )]
    fn copy_key(&self, dir: &str, model: &str, scope: &str, key: &str) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(key.as_bytes())?;
        file.flush()?;
        let stage = format!("/tmp/bladerunner-{}", Uuid::new_v4());
        let mut child = self
            .command("-T", RECEIVE, &[dir, model, &stage, scope])?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let transfer = (|| -> Result<()> {
            let mut ready = [0; 6];
            output
                .read_exact(&mut ready)
                .context("Could not create a private folder for SCP")?;
            ensure!(&ready == b"ready\n", "Invalid SCP setup reply");
            let mut scp = Command::new("scp");
            scp.args([
                "-B",
                "-q",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=15",
            ]);
            #[cfg(unix)]
            scp.arg("-o").arg(format!(
                "ControlPath={}",
                self.socket_dir.path().join("socket").display()
            ));
            let mut copy = scp
                .arg("--")
                .arg(file.path())
                .arg(format!("{}:{stage}/key", self.host))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("Cannot start scp")?;
            let status = copy.wait_timeout(Duration::from_secs(30));
            if !matches!(status, Ok(Some(_))) {
                let _ = copy.kill();
                copy.wait()?;
            }
            ensure!(
                status?.context("SCP timed out")?.success(),
                "SCP failed. Check SFTP access or sign in on the host."
            );
            input.write_all(b"install\n")?;
            Ok(())
        })();
        drop(input);
        drop(output);
        let status = child.wait()?;
        transfer?;
        ensure!(
            status.success(),
            "The host did not accept the key. Check its login and file permissions."
        );
        Ok(())
    }
}

/// Purpose: Keep secret values out of arguments, output, and error messages.
/// Input: One private SCP file on stdin. Output: An insert into an empty scope.
pub(super) fn receive_key(model: &str, scope: &str, input: impl Read) -> Result<()> {
    let mut key = String::new();
    input
        .take(portal::MAX_KEY_BYTES as u64 + 1)
        .read_to_string(&mut key)?;
    portal::install_key(model, scope, &key)
        .map_err(|_| anyhow::anyhow!("Cannot install the provider key"))
}
