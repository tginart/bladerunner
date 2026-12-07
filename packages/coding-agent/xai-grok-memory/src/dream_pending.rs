//! Purpose: Keep deferred consolidation requests durable across process exits.
//! Input: A workspace directory and a unique session identity.
//! Output: Small request files removed only after successful consolidation.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = ".dream-pending";

/// Purpose: Persist one idempotent request without waiting for a model.
/// Input: A workspace directory and a session ID safe for a file name.
/// Output: A durable request or the filesystem error.
pub fn defer(workspace: &Path, session_id: &str) -> io::Result<()> {
    if session_id.is_empty() || session_id.contains(['/', '\\']) || matches!(session_id, "." | "..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid dream request identity",
        ));
    }
    let directory = workspace.join(DIRECTORY);
    fs::create_dir_all(&directory)?;
    let path = directory.join(session_id);
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(b"pending\n")?;
            file.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    sync_directory(&directory)?;
    sync_directory(workspace)
}

pub fn snapshot(workspace: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(workspace.join(DIRECTORY)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

/// Remove only the requests captured before the successful consolidation.
/// New sessions can add requests while the model works; those requests survive.
pub fn complete(requests: &[PathBuf]) -> io::Result<()> {
    for request in requests {
        match fs::remove_file(request) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(directory) = requests.first().and_then(|path| path.parent()) {
        sync_directory(directory)?;
    }
    Ok(())
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_requests_survive_restart_and_failed_attempts() {
        let workspace = tempfile::tempdir().unwrap();
        defer(workspace.path(), "session-a").unwrap();
        defer(workspace.path(), "session-a").unwrap();
        let retry = snapshot(workspace.path()).unwrap();
        assert_eq!(retry.len(), 1);
        assert_eq!(snapshot(workspace.path()).unwrap(), retry);
        complete(&retry).unwrap();
        assert!(snapshot(workspace.path()).unwrap().is_empty());
    }

    #[test]
    fn requests_added_during_consolidation_are_not_lost() {
        let workspace = tempfile::tempdir().unwrap();
        defer(workspace.path(), "first").unwrap();
        let started = snapshot(workspace.path()).unwrap();
        defer(workspace.path(), "later").unwrap();
        complete(&started).unwrap();
        assert_eq!(
            snapshot(workspace.path()).unwrap(),
            vec![workspace.path().join(DIRECTORY).join("later")]
        );
    }
}
