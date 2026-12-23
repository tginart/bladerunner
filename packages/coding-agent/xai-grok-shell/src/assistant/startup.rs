//! Purpose: Restore the Chief and the active team at user login.
//! Input: The local roster and the user's startup choice.
//! Output: One per-user job. A manual opt-out survives later promotions.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

#[cfg(target_os = "macos")]
const JOB: &str = "Library/LaunchAgents/com.bladerunner.assistants.plist";
#[cfg(target_os = "linux")]
const JOB: &str = ".config/systemd/user/bladerunner-assistants.service";
#[cfg(target_os = "linux")]
const UNIT: &str = "bladerunner-assistants.service";

const ENABLED: &str = "Assistants start at login. If a service is already active, \
                       the login job takes over when it exits.";
const DISABLED: &str = "Assistant startup is off.";

/// Purpose: Apply the default once a Chief exists, including after an upgrade.
/// Input: The active roster. Output: A notice only for a change or failure.
/// Note: A service manager error must not undo a successful promotion.
pub fn ensure_for_chief() -> Option<String> {
    if !cfg!(any(target_os = "macos", target_os = "linux"))
        || xai_grok_sandbox::requested_confinement_profile().is_some()
    {
        return None;
    }
    match ensure_login() {
        Ok(notice) => notice.map(str::to_owned),
        Err(error) => Some(format!(
            "Could not enable assistant startup. {error:#}. Retry with 'bladerunner assistant startup login'."
        )),
    }
}

fn ensure_login() -> Result<Option<&'static str>> {
    if !super::list()?.iter().any(|a| a.active && a.chief) {
        return Ok(None);
    }
    apply("auto")
}

pub fn configure(mode: &str) -> Result<&'static str> {
    ensure!(
        matches!(mode, "boot" | "login" | "off"),
        "Choose login, boot or off"
    );
    apply(mode)?.context("Startup mode unavailable")
}

/// Purpose: Serialize login policy changes across terminals.
/// Input: An explicit choice or the automatic default.
/// Output: The job status. Only an explicit choice can replace a different job.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn apply(mode: &str) -> Result<Option<&'static str>> {
    let home = dirs::home_dir().context("No user home")?;
    let root = crate::util::grok_home::grok_home();
    let default_root = xai_grok_config::default_grok_home();
    let path = home.join(JOB);
    // A temporary or custom home must never claim the user's login job.
    if mode == "auto" && root != default_root && !path.try_exists()? {
        return Ok(None);
    }
    let policy = default_root.join("assistants");
    let lock = super::lock_file(&policy, "startup.lock")?;
    lock.lock()?;
    let off = policy.join("startup.off");
    if mode == "off" {
        super::write(&off, b"")?;
        if path.try_exists()? {
            disable(&path)?;
        }
        return Ok(Some(DISABLED));
    }
    if mode == "auto" && off.try_exists()? {
        return Ok(None);
    }
    let data = job_definition(mode, &home, &root)?;
    let exists = path.try_exists()?;
    let matches = exists && fs::read(&path)? == data.as_bytes();
    if mode == "auto" && !matches {
        if root != default_root {
            return Ok(None);
        }
        ensure!(!exists, "Another home or executable has a startup job");
    }
    if !matches {
        fs::create_dir_all(path.parent().unwrap())?;
        super::write(&path, data.as_bytes())?;
    }
    let notice = enable(&path, matches)?;
    if off.try_exists()? {
        fs::remove_file(off)?;
    }
    Ok((mode != "auto" || !matches).then_some(notice))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn apply(_mode: &str) -> Result<Option<&'static str>> {
    bail!("Automatic startup requires macOS or Linux")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn job_definition(mode: &str, home: &Path, root: &Path) -> Result<String> {
    let install = std::env::var_os("BLADERUNNER_SHARE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".bladerunner"));
    let exe = startup_exe(&install, std::env::current_exe()?);
    definition(
        mode,
        exe.to_str().context("The executable path is not UTF-8")?,
        root.to_str().context("The home path is not UTF-8")?,
    )
}

// The updater replaces the link and can remove the versioned download.
fn startup_exe(install: &Path, exe: PathBuf) -> PathBuf {
    let managed = install.join("bin/bladerunner");
    if managed.canonicalize().is_ok_and(|target| target == exe) {
        return managed;
    }
    exe
}

#[cfg(target_os = "macos")]
fn definition(mode: &str, exe: &str, root: &str) -> Result<String> {
    ensure!(
        mode != "boot",
        "On macOS use startup login to access your user keychain"
    );
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>com.bladerunner.assistants</string>
<key>ProgramArguments</key><array><string>{}</string><string>assistant</string><string>service</string></array>
<key>EnvironmentVariables</key><dict><key>BLADERUNNER_HOME</key><string>{}</string></dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>"#,
        escape(exe),
        escape(root)
    ))
}

#[cfg(target_os = "macos")]
fn domain() -> String {
    // SAFETY: getuid does not dereference any user pointers.
    format!("gui/{}", unsafe { libc::getuid() })
}

#[cfg(target_os = "macos")]
fn disable(path: &Path) -> Result<()> {
    let target = format!("{}/com.bladerunner.assistants", domain());
    if Command::new("launchctl")
        .args(["print", &target])
        .output()?
        .status
        .success()
    {
        checked(Command::new("launchctl").args(["bootout", &target]))?;
    }
    fs::remove_file(path)?;
    Ok(())
}

/// Purpose: Wake an idle job after the last demotion without killing a live owner.
/// Input: The installed plist and whether the previous definition matches.
/// Output: The time at which the new job can take ownership.
#[cfg(target_os = "macos")]
fn enable(path: &Path, unchanged: bool) -> Result<&'static str> {
    let domain = domain();
    let target = format!("{domain}/com.bladerunner.assistants");
    let job = Command::new("launchctl")
        .args(["print", &target])
        .output()?;
    if job.status.success() {
        let running = String::from_utf8_lossy(&job.stdout)
            .lines()
            .any(|line| line.trim_start().starts_with("pid = "));
        if unchanged {
            if !running {
                checked(Command::new("launchctl").args(["kickstart", &target]))?;
            }
            return Ok(ENABLED);
        }
        if running {
            return Ok(
                "The current service stays active. The new startup job takes effect at the next login.",
            );
        }
        checked(Command::new("launchctl").args(["bootout", &target]))?;
    }
    checked(
        Command::new("launchctl")
            .args(["bootstrap", &domain])
            .arg(path),
    )?;
    Ok(ENABLED)
}

#[cfg(target_os = "linux")]
fn definition(mode: &str, exe: &str, root: &str) -> Result<String> {
    if mode == "boot" {
        let linger = Command::new("loginctl")
            .args(["show-user", "--property=Linger", "--value"])
            .output()?;
        ensure!(
            linger.status.success() && linger.stdout.starts_with(b"yes"),
            "Boot needs user lingering enabled. Use startup login for a login job."
        );
    }
    ensure!(
        !exe.contains(['\n', '\r']) && !root.contains(['\n', '\r']),
        "Invalid path"
    );
    let escape = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    };
    Ok(format!(
        "[Unit]\nDescription=Blade Runner assistants\n[Service]\nEnvironment=\"BLADERUNNER_HOME={}\"\nExecStart=:\"{}\" assistant service\nRestart=on-failure\nRestartSec=10\n[Install]\nWantedBy=default.target\n",
        escape(root),
        escape(exe)
    ))
}

#[cfg(target_os = "linux")]
fn disable(path: &Path) -> Result<()> {
    checked(Command::new("systemctl").args(["--user", "disable", "--now", UNIT]))?;
    fs::remove_file(path)?;
    checked(Command::new("systemctl").args(["--user", "daemon-reload"]))
}

#[cfg(target_os = "linux")]
fn enable(_path: &Path, unchanged: bool) -> Result<&'static str> {
    if unchanged
        && Command::new("systemctl")
            .args(["--user", "is-enabled", "--quiet", UNIT])
            .output()?
            .status
            .success()
    {
        checked(Command::new("systemctl").args(["--user", "start", UNIT]))?;
        return Ok(ENABLED);
    }
    checked(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
    checked(Command::new("systemctl").args(["--user", "enable", "--now", UNIT]))?;
    Ok(ENABLED)
}

fn checked(cmd: &mut Command) -> Result<()> {
    let result = cmd
        .output()
        .with_context(|| format!("Cannot run {cmd:?}"))?;
    if !result.status.success() {
        bail!(
            "Startup command failed: {cmd:?} ({})",
            String::from_utf8_lossy(&result.stderr).trim()
        )
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[path = "startup_tests.rs"]
mod tests;
