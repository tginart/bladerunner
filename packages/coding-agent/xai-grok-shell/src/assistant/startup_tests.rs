//! Purpose: Test login policy without access to the user's service manager.
//! Input: A disposable home and stand-ins for the OS commands.
//! Output: The job definition, command log and durable opt-out.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

#[test]
fn startup_follows_only_the_active_managed_binary() -> Result<()> {
    let home = tempfile::tempdir()?;
    let bin = home.path().join("bin");
    fs::create_dir(&bin)?;
    let managed = bin.join("bladerunner");
    let download = home.path().join("version-1");
    fs::write(&download, b"")?;
    symlink(&download, &managed)?;
    assert_eq!(startup_exe(home.path(), download.canonicalize()?), managed);
    let dev = home.path().join("dev");
    assert_eq!(startup_exe(home.path(), dev.clone()), dev);
    Ok(())
}

/// Purpose: Keep the home cache and PATH local to one test process.
/// Input: A temporary directory with no system executables in PATH.
/// Output: A login policy test that cannot call launchd or systemd.
#[test]
fn chief_login_policy() -> Result<()> {
    if let Some(dir) = std::env::var_os("BR_TEST_LOGIN_POLICY") {
        assert_eq!(std::env::var_os("PATH").as_ref(), Some(&dir));
        assert_eq!(std::env::var_os("HOME"), Some(dir));
        return check_policy();
    }
    let home = tempfile::tempdir()?;
    for name in ["launchctl", "systemctl"] {
        let cmd = home.path().join(name);
        fs::write(
            &cmd,
            r#"#!/bin/sh
echo "$@" >> "$HOME/commands"
case "$1" in
    print)
        if test -f "$HOME/live"; then echo 'pid = 123'; fi
        test -f "$HOME/loaded" ;;
    bootstrap) : > "$HOME/loaded" ;;
esac
"#,
        )?;
        fs::set_permissions(cmd, fs::Permissions::from_mode(0o700))?;
    }
    let result = Command::new(std::env::current_exe()?)
        .args(["--exact", std::thread::current().name().unwrap()])
        .env_clear()
        .env("BR_TEST_LOGIN_POLICY", home.path())
        .env("HOME", home.path())
        .env("PATH", home.path())
        .output()?;
    assert!(
        result.status.success() && home.path().join("commands").exists(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

/// Purpose: Exercise the first promotion, reactivation and manual override.
/// Input: An isolated user home. Output: One job and no forced restart.
fn check_policy() -> Result<()> {
    let home = dirs::home_dir().unwrap();
    let job = home.join(JOB);
    assert_eq!(ensure_login()?, None);
    assert!(!job.exists());
    let dir = crate::assistant::root();
    fs::create_dir_all(&dir)?;
    let chief = serde_json::json!([{
        "name":"Ada", "id":"ada", "original":home, "cwd":home, "generation":1,
        "active":true, "chief":true, "auto":false, "yolo":false
    }]);
    fs::write(dir.join("registry.json"), chief.to_string())?;
    assert_eq!(ensure_login()?, Some(ENABLED));
    let data = fs::read_to_string(&job)?;
    assert!(data.contains("BLADERUNNER_HOME") && data.contains("service"));
    assert_eq!(ensure_login()?, None);
    fs::write(home.join("live"), b"")?;
    configure("login")?;
    let log = fs::read_to_string(home.join("commands"))?;
    #[cfg(target_os = "macos")]
    {
        assert_eq!(log.matches("bootstrap").count(), 1);
        assert_eq!(log.matches("kickstart").count(), 1);
        assert!(!log.contains("bootout") && !log.contains("kickstart -k"));
    }
    #[cfg(target_os = "linux")]
    assert!(log.contains("enable --now") && !log.contains("restart"));
    configure("off")?;
    assert!(!job.exists());
    assert_eq!(ensure_login()?, None);
    assert!(!job.exists());
    configure("login")?;
    assert_eq!(fs::read_to_string(&job)?, data);
    fs::write(&job, "another home")?;
    assert!(ensure_login().is_err());
    assert_eq!(fs::read_to_string(job)?, "another home");
    Ok(())
}
