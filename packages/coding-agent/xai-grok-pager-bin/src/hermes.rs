//! Purpose: Launch the bundled Hermes runtime without a host Python installation.
//! Input: A release bundle and the arguments after "bladerunner hermes".
//! Output: The Hermes process or an error specific to this optional command.

use std::fs::{self, File};
use std::io::{self, BufReader, Seek};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

/// Purpose: Pin the interpreter and the adapter to the installed CLI version.
/// Input: The active installation home.
/// Output: Replace this process only after successful extraction.
pub fn launch() -> Result<()> {
    let home = xai_grok_config::grok_home();
    let bundle = home.join("bundled/hermes");
    let manifest = fs::read_to_string(bundle.join("manifest"))
        .context("missing Hermes bundle. Install the complete Bladerunner release")?;
    let mut fields = manifest.split_whitespace();
    ensure!(
        fields.next() == Some(env!("CARGO_PKG_VERSION")),
        "Hermes and Bladerunner versions differ"
    );
    let hash = fields.next().context("missing Hermes checksum")?;
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid Hermes checksum"
    );
    let cache = home.join("runtimes");
    let runtime = cache.join(hash);
    if !runtime.is_dir() {
        fs::create_dir_all(&cache)?;
        let stage = tempfile::tempdir_in(&cache)?;
        extract(&bundle.join("runtime.tar.gz"), hash, stage.path())?;
        if let Err(error) = fs::rename(stage.path(), &runtime)
            && !runtime.is_dir()
        {
            return Err(error.into());
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    check_linux_runtime(&runtime)?;
    let python = runtime.join("python/bin/python3.14");
    let mut cmd = Command::new(&python);
    cmd.args(["-I", "-B"])
        .arg(runtime.join("bootstrap.py"))
        .args(std::env::args_os().skip(2));
    cmd.env("BLADERUNNER_BIN", std::env::current_exe()?)
        .env("BLADERUNNER_HOME", &home)
        .env("BLADERUNNER_HERMES_NODE", runtime.join("node/bin/node"))
        .env("HERMES_DISABLE_LAZY_INSTALLS", "1");
    if std::env::var_os("HERMES_HOME").is_none() {
        cmd.env("HERMES_HOME", home.join("hermes"));
    }
    Err(cmd.exec()).context("cannot start the bundled Python runtime")
}

/// Purpose: Expand a verified release into a new owner-only directory.
/// Input: A regular-file archive, SHA-256 digest and empty directory.
/// Output: The runtime tree. Reject links, path traversal and excess data.
fn extract(path: &Path, expected: &str, dest: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    ensure!(
        format!("{:x}", digest.finalize()) == expected,
        "Hermes bundle checksum mismatch"
    );
    file.rewind()?;
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
    let mut remaining = 1024_u64 * 1024 * 1024;
    for (index, entry) in archive.entries()?.enumerate() {
        let mut entry = entry?;
        remaining = remaining
            .checked_sub(entry.size())
            .context("Hermes runtime exceeds 1 GiB")?;
        ensure!(
            index < 100_000
                && entry.header().entry_type().is_file()
                && entry
                    .path()?
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "invalid Hermes archive entry"
        );
        ensure!(entry.unpack_in(dest)?, "unsafe Hermes archive path");
    }
    ensure!(
        dest.join("bootstrap.py").is_file() && dest.join("python/bin/python3.14").is_file(),
        "incomplete Hermes runtime"
    );
    Ok(())
}

/// Purpose: Give an actionable error before the loader starts Python.
/// Input: The measured glibc versions from the signed release archive.
/// Output: A failure for this command only. Node has its own check.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn check_linux_runtime(runtime: &Path) -> Result<()> {
    fn version(value: &str) -> Result<(u32, u32)> {
        let (major, minor) = value.split_once('.').context("invalid glibc version")?;
        Ok((major.parse()?, minor.parse()?))
    }
    // SAFETY: The GNU C library returns a static NUL-terminated string.
    let host = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) }.to_str()?;
    let floors: std::collections::HashMap<String, String> =
        serde_json::from_slice(&fs::read(runtime.join("requirements.json"))?)?;
    for component in ["python", "app"] {
        let required = floors
            .get(component)
            .context("missing Hermes Linux requirement")?;
        ensure!(
            version(host)? >= version(required)?,
            "Hermes {component} requires glibc {required} or newer. Found {host}."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn only_complete_verified_runtime_archives_are_accepted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("bundle");
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for name in ["bootstrap.py", "python/bin/python3.14"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o700);
            header.set_cksum();
            tar.append_data(&mut header, name, &b"x"[..])?;
        }
        let bytes = tar.into_inner()?.finish()?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        fs::write(&file, bytes)?;
        assert!(extract(&file, "wrong", dir.path()).is_err());
        assert!(!dir.path().join("bootstrap.py").exists());
        extract(&file, &digest, dir.path())?;
        assert_eq!(fs::read(dir.path().join("bootstrap.py"))?, b"x");
        Ok(())
    }
}
