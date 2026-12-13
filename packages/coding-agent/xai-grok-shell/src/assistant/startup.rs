//! Purpose: Install an optional per-user startup job.
//! Input: The requested startup policy. Output: The OS service definition.

use anyhow::{Context, Result, bail, ensure};
use std::process::Command;

pub fn configure(mode: &str) -> Result<()> {
    ensure!(
        matches!(mode, "boot" | "login" | "off"),
        "Choose login, boot or off"
    );
    let home = dirs::home_dir().context("No user home")?;
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().context("The executable path is not UTF-8")?;
    let root = crate::util::grok_home::grok_home();
    let root = root.to_str().context("The home path is not UTF-8")?;
    #[cfg(target_os = "macos")]
    {
        ensure!(
            mode != "boot",
            "On macOS use startup login to access your user keychain"
        );
        let path = home.join("Library/LaunchAgents/com.bladerunner.assistants.plist");
        std::fs::create_dir_all(path.parent().unwrap())?;
        // SAFETY: getuid does not dereference any user pointers.
        let domain = format!("gui/{}", unsafe { libc::getuid() });
        if path.exists() {
            let target = format!("{domain}/com.bladerunner.assistants");
            if Command::new("launchctl")
                .args(["print", &target])
                .output()?
                .status
                .success()
            {
                checked(Command::new("launchctl").args(["bootout", &target]))?;
            }
            if mode == "off" {
                std::fs::remove_file(path)?;
                return Ok(());
            }
        }
        if mode == "off" {
            return Ok(());
        }
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let data = format!(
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
        );
        super::write(&path, data.as_bytes())?;
        checked(
            Command::new("launchctl")
                .args(["bootstrap", &domain])
                .arg(path),
        )
    }
    #[cfg(target_os = "linux")]
    {
        let path = home.join(".config/systemd/user/bladerunner-assistants.service");
        let unit = "bladerunner-assistants.service";
        if mode == "off" {
            if path.exists() {
                checked(Command::new("systemctl").args(["--user", "disable", "--now", unit]))?;
                std::fs::remove_file(path)?;
                checked(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
            }
            return Ok(());
        }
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
        let unit_text = format!(
            "[Unit]\nDescription=Blade Runner assistants\n[Service]\nEnvironment=\"BLADERUNNER_HOME={}\"\nExecStart=:\"{}\" assistant service\nRestart=on-failure\nRestartSec=10\n[Install]\nWantedBy=default.target\n",
            escape(root),
            escape(exe)
        );
        std::fs::create_dir_all(path.parent().unwrap())?;
        super::write(&path, unit_text.as_bytes())?;
        checked(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
        checked(Command::new("systemctl").args(["--user", "enable", "--now", unit]))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    bail!("Automatic startup requires macOS or Linux")
}

fn checked(cmd: &mut Command) -> Result<()> {
    if !cmd.status()?.success() {
        bail!("Startup command failed: {cmd:?}")
    }
    Ok(())
}
