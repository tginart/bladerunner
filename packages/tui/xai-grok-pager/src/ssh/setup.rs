//! Purpose: Install a compatible backend without a change to the host's default CLI.
//! Input: A probe from the host and the user's choice of install source.
//! Output: A verified executable for the SSH protocol.

use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{self, Read};
use std::process::Stdio;

use super::PROTOCOL;
use super::transport::Connection;

const INSTALLER: &[u8] = include_bytes!("../../../../../install.sh");

// Check the normal CLI first so a future compatible upgrade takes precedence.
const PROBE: &str = r#"reply=missing
if command -v bladerunner >/dev/null; then
    if ! reply=$(bladerunner ssh-portal probe 2>/dev/null); then
        version=$(bladerunner --version)
        reply="unsupported $version"
    fi
    case "$reply" in "$protocol "*) echo "$reply"; exit 0 ;; esac
fi
if [ -x "$backend" ] && probe=$("$backend" ssh-portal probe 2>/dev/null); then
    case "$probe" in "$protocol "*) echo "private $probe"; exit 0 ;; esac
fi
printf '%s\n' "$reply"
"#;

// Keep the staged file on the destination volume. A disconnect must not replace a working backend.
const INSTALL: &str = r#"umask 077
root=${backend%/*}
mkdir -p "$root"
stage=$(mktemp "$root/.stage.XXXXXX")
trap 'rm -f "$stage"' EXIT
trap 'exit 1' HUP INT TERM
if [ "$1" = release ]; then
    export BLADERUNNER_SHARE_DIR="$root/release"
    PATH="$BLADERUNNER_SHARE_DIR/bin:$PATH" sh -s >&2
    cp "$BLADERUNNER_SHARE_DIR/bin/bladerunner" "$stage"
else
    cat > "$stage"
    test "$(wc -c < "$stage")" -eq "$1"
fi
chmod 700 "$stage"
probe=$("$stage" ssh-portal probe)
case "$probe" in "$protocol "*) ;; *) exit 1 ;; esac
mv -f "$stage" "$backend"
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Local,
    Release,
}

#[derive(Debug, Clone)]
pub(crate) struct Setup {
    pub installed: Option<String>,
    pub source: Source,
}

pub(super) enum Probe {
    Ready(String),
    NeedsSetup(Setup),
}

impl Connection {
    /// Purpose: Ask for consent only after a valid response from the host.
    /// Input: An open SSH connection. Output: The selected CLI or an install plan.
    pub(super) fn probe(&mut self) -> Result<Probe> {
        let reply = self
            .exchange(PROBE, &[], None)
            .context("Check SSH access")?;
        let response = std::str::from_utf8(&reply)?.trim();
        let version = response.strip_prefix("private ").unwrap_or(response);
        if let Some(version) = version
            .strip_prefix(PROTOCOL)
            .and_then(|s| s.strip_prefix(' '))
        {
            ensure!(
                !version.is_empty() && !version.contains(char::is_control),
                "Invalid SSH version"
            );
            self.private_backend = response.starts_with("private ");
            return Ok(Probe::Ready(format!("Bladerunner {version} · SSH v2")));
        }
        let installed = installed_version(response)?;
        let platform = self.exchange("uname -sm", &[], None)?;
        let source = Source::for_platform(std::str::from_utf8(&platform)?.trim());
        Ok(Probe::NeedsSetup(Setup { installed, source }))
    }

    /// Purpose: Stream only the executable through SSH. The host verifies it before activation.
    /// Input: The approved source. Output: Success after the protocol check and atomic rename.
    pub(super) fn install(&self, source: Source, progress: impl Fn(u8)) -> Result<()> {
        match source {
            Source::Local => {
                let mut binary = File::open(std::env::current_exe()?)?;
                let size = binary.metadata()?.len();
                let mut child = self
                    .command("-T", INSTALL, &[&size.to_string()])?
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()?;
                let transfer = upload(&mut binary, child.stdin.take().unwrap(), size, progress);
                let status = child.wait()?;
                transfer.context("SSH backend upload interrupted")?;
                ensure!(
                    status.success(),
                    "Could not copy or verify the SSH backend on {} ({status})",
                    self.host
                );
            }
            Source::Release => {
                self.exchange(INSTALL, &["release"], Some(INSTALLER))
                    .context(
                        "Could not install a release with SSH v2 support for the remote platform",
                    )?;
            }
        }
        Ok(())
    }
}

/// Purpose: Bound memory use and report at most one event per percentage point.
/// Input: The local executable and the SSH pipe. Output: The exact number of bytes requested.
fn upload(
    binary: &mut File,
    mut pipe: impl io::Write,
    size: u64,
    progress: impl Fn(u8),
) -> Result<()> {
    ensure!(size > 0, "Empty Bladerunner executable");
    let mut sent = 0;
    while sent < size {
        let chunk = (size - sent).min(size.div_ceil(100));
        let count = io::copy(&mut binary.take(chunk), &mut pipe)?;
        ensure!(count == chunk, "Local executable changed during upload");
        sent += count;
        progress((sent * 100 / size) as u8);
    }
    Ok(())
}

impl Source {
    fn for_platform(platform: &str) -> Self {
        let local = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "Darwin arm64",
            ("macos", "x86_64") => "Darwin x86_64",
            ("linux", "aarch64") => "Linux aarch64",
            ("linux", "x86_64") => "Linux x86_64",
            _ => return Self::Release,
        };
        if platform == local {
            Self::Local
        } else {
            Self::Release
        }
    }
}

fn installed_version(response: &str) -> Result<Option<String>> {
    if response == "missing" {
        return Ok(None);
    }
    if let Some((protocol, version)) = response.split_once(' ')
        && (protocol == "unsupported"
            || protocol
                .strip_prefix("bladerunner-ssh-v")
                .is_some_and(|v| v.parse::<u32>().is_ok()))
        && !version.is_empty()
        && !version.contains(char::is_control)
    {
        return Ok(Some(version.trim_start_matches("bladerunner ").to_owned()));
    }
    bail!("Unexpected SSH probe response. Check the remote login shell")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_prompts_only_for_known_probe_replies() {
        assert_eq!(installed_version("missing").unwrap(), None);
        for (response, version) in [
            ("unsupported bladerunner 1.2.0 (08de7f8)", "1.2.0 (08de7f8)"),
            ("bladerunner-ssh-v1 1.2.0", "1.2.0"),
        ] {
            assert_eq!(
                installed_version(response).unwrap().as_deref(),
                Some(version)
            );
        }
        for reply in [
            "",
            "motd\nmissing",
            "unsupported 1.0\nfoo",
            "unsupported \x1b[0m",
            "wrong v1",
        ] {
            assert!(installed_version(reply).is_err(), "{reply:?}");
        }
        assert_eq!(Source::for_platform("Linux unknown"), Source::Release);
    }

    #[cfg(unix)]
    fn run_script(
        home: &std::path::Path,
        script: &str,
        bytes: &[u8],
        arg: &str,
    ) -> Result<std::process::Output> {
        use std::io::Write;
        use std::process::Command;
        let ssh = Connection::new("mini")?;
        let command = ssh.command("-T", script, &[arg])?;
        let mut process = Command::new("sh")
            .arg("-c")
            .arg(command.get_args().last().unwrap())
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        process.stdin.take().unwrap().write_all(bytes)?;
        Ok(process.wait_with_output()?)
    }

    #[cfg(unix)]
    #[test]
    fn ssh_setup_verifies_before_activation_and_preserves_the_default_cli() -> Result<()> {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home with spaces");
        let bin = home.join(".bladerunner/bin");
        fs::create_dir_all(&bin)?;
        let cli = bin.join("bladerunner");
        let old =
            b"#!/bin/sh\n[ \"$1\" = --version ] || exit 1\necho 'bladerunner 1.2.0 (08de7f8)'\n";
        let new = b"#!/bin/sh\necho 'bladerunner-ssh-v2 1.2.0'\n";
        fs::write(&cli, old)?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
        let probe = || -> Result<String> {
            let out = run_script(&home, PROBE, &[], "")?;
            assert!(out.status.success());
            Ok(String::from_utf8(out.stdout)?.trim().to_string())
        };
        assert_eq!(probe()?, "unsupported bladerunner 1.2.0 (08de7f8)");
        let install =
            |bytes: &[u8], size: usize| run_script(&home, INSTALL, bytes, &size.to_string());
        let result = install(new, new.len())?;
        assert!(
            result.status.success(),
            "{:?}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(probe()?, "private bladerunner-ssh-v2 1.2.0");
        assert_eq!(fs::read(&cli)?, old);
        assert!(!install(old, old.len())?.status.success());
        assert!(!install(new, new.len() + 1)?.status.success());
        assert_eq!(probe()?, "private bladerunner-ssh-v2 1.2.0");
        fs::write(&cli, new)?;
        assert_eq!(probe()?, "bladerunner-ssh-v2 1.2.0");
        Ok(())
    }
}
