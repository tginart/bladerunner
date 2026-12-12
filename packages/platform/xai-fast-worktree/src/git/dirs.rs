//! Purpose: Inspect repository-local files without an unsafe omission.
//! Input: A directory and optional surviving directory.
//! Output: An absent file, complete coverage, or an error that prevents removal.
//! Note: Adapted from xai-org/grok-build 2bdd1d6, under Apache-2.0.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Cap one `find_missing_file` scan. A fully-covered store walks everything;
/// exhausting the cap returns an error, which callers treat as "couldn't tell"
/// and keep — never a delete.
const MAX_ENTRIES_SCANNED: usize = 100_000;

/// The first file under `ours` (recursively) that `theirs` does not also hold at
/// the same relative path. `None` means the survivor covers everything here.
/// `Err` on any read error or when the scan exceeds `MAX_ENTRIES_SCANNED`.
pub(crate) fn find_missing_file(
    ours: &Path,
    theirs: Option<&Path>,
) -> std::io::Result<Option<PathBuf>> {
    let mut pending = vec![PathBuf::new()];
    let mut scanned = 0usize;
    while let Some(prefix) = pending.pop() {
        let Some(entries) = read_dir_if_present(&ours.join(&prefix))? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            scanned += 1;
            if scanned > MAX_ENTRIES_SCANNED {
                return Err(std::io::Error::other("store scan exceeded entry budget"));
            }
            let relative = prefix.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                pending.push(relative);
            } else if !theirs.is_some_and(|theirs| theirs.join(&relative).exists()) {
                return Ok(Some(relative));
            }
        }
    }
    Ok(None)
}

pub(crate) fn pruned_path_holds_something(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
        || has_any_file(path).unwrap_or(true)
}

/// Purpose: Read a tree without treating an unreadable directory as empty.
/// Input: A directory path.
/// Output: True for any file, false for an empty or absent tree, or a read error.
pub(crate) fn has_any_file(directory: &Path) -> std::io::Result<bool> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Some(entries) = read_dir_if_present(&directory)? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Purpose: Distinguish a missing directory from an unreadable directory.
/// Input: A directory path.
/// Output: An iterator, absence, or the original error.
pub(crate) fn read_dir_if_present(directory: &Path) -> std::io::Result<Option<std::fs::ReadDir>> {
    match std::fs::read_dir(directory) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Purpose: Detect local state outside an explicit disposable name list.
/// Input: A directory and permitted disposable names.
/// Output: True for extra state, false for no extra state, or a read error.
pub(crate) fn has_entry_outside(directory: &Path, removable: &[&str]) -> std::io::Result<bool> {
    let Some(entries) = read_dir_if_present(directory)? else {
        return Ok(false);
    };
    for entry in entries {
        let name = entry?.file_name();
        if !removable.contains(&name.to_string_lossy().as_ref()) {
            return Ok(true);
        }
    }
    Ok(false)
}
