//! Purpose: Detect repository-local state that a worktree removal would destroy.
//! Input: Git directories, local references, and optional surviving object stores.
//! Output: A keep reason when state has no surviving copy or cannot be inspected.
//! Note: Adapted from xai-org/grok-build 2bdd1d6, under Apache-2.0.

use std::io::Read;
use std::path::{Path, PathBuf};

use super::super::dirs::{find_missing_file, has_any_file, has_entry_outside, read_dir_if_present};
use super::KeepReason;
use super::refs::visit_refs;

const REMOVABLE_REGISTRATION_ENTRIES: &[&str] = &[
    "HEAD",
    "ORIG_HEAD",
    "REBASE_HEAD",
    "AUTO_MERGE",
    "index",
    "commondir",
    "gitdir",
    "logs",
    "FETCH_HEAD",
    "COMMIT_EDITMSG",
    "MERGE_RR",
    "fsmonitor--daemon",
    "fsmonitor--daemon.ipc",
];

const REMOVABLE_REGISTRATION_PREFIX: &str = "sharedindex.";

const REMOVABLE_INFO_ENTRIES: &[&str] = &["sparse-checkout"];

const CHECKOUT_SHAPE_KEYS: &[&str] = &[
    "core.sparsecheckout",
    "core.sparsecheckoutcone",
    "index.sparse",
];

const OPERATION_IN_PROGRESS: &[&str] = &[
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "BISECT_START",
];

const RECONSTRUCTIBLE_GIT_ENTRIES: &[&str] = &[
    "HEAD",
    "index",
    "objects",
    "refs",
    "logs",
    "packed-refs",
    "FETCH_HEAD",
    "COMMIT_EDITMSG",
    "fsmonitor--daemon",
    "fsmonitor--daemon.ipc",
];
const MAX_LOCAL_ENTRIES: usize = 100_000;
const MAX_LOCAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LOCAL_FILE_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn find_own_registration_state(git_dir: &Path) -> Option<KeepReason> {
    match read_state_entry(git_dir) {
        Ok(None) => None,
        Ok(Some(name)) => {
            tracing::info!(git_dir = %git_dir.display(), entry = %name, "keeping worktree: registration holds local state");
            Some(KeepReason::WorktreeLocalState(name))
        }
        Err(error) => keep_on_unreadable(git_dir, &error),
    }
}

/// A git directory that could not be read fails toward keep.
fn keep_on_unreadable(git_dir: &Path, error: &std::io::Error) -> Option<KeepReason> {
    tracing::warn!(git_dir = %git_dir.display(), %error, "failed to read git directory");
    Some(KeepReason::CheckFailed)
}

pub(super) fn find_repo_local_state(repo: &gix::Repository) -> Option<KeepReason> {
    find_local_refs(repo)
        .or_else(|| find_registered_child(repo))
        .or_else(|| find_operation_in_progress(repo.git_dir()))
}

/// Stores that die with `git_dir` and that no ref covers: `.git/modules` and LFS
/// objects. Standalone only; keep when `surviving` lacks a file. Path-matched, so
/// it over-keeps rather than risk dropping a last copy.
pub(super) fn find_dying_stores(
    repo: &gix::Repository,
    surviving: Option<&gix::Repository>,
) -> Option<KeepReason> {
    for store in DyingStore::ALL {
        // Both sides resolve from the same variant, so a store can never be
        // compared against the survivor's other store.
        let ours = store.path_in(repo);
        let theirs = surviving.map(|survivor| store.path_in(survivor));
        match find_missing_file(&ours, theirs.as_deref()) {
            Ok(None) => {}
            Ok(Some(missing)) => {
                let held = format!("{}/{}", store.label(), missing.display());
                tracing::info!(git_dir = %repo.git_dir().display(), held, "keeping worktree: a store dies with it");
                return Some(KeepReason::WorktreeLocalState(held));
            }
            Err(error) => {
                tracing::warn!(git_dir = %repo.git_dir().display(), store = store.label(), %error, "failed to read a store");
                return Some(KeepReason::CheckFailed);
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
enum DyingStore {
    /// Submodule object stores under `.git/modules`.
    Submodules,
    /// The LFS objects a pointer stands for.
    LfsObjects,
}

impl DyingStore {
    const ALL: [DyingStore; 2] = [DyingStore::Submodules, DyingStore::LfsObjects];

    fn path_in(self, repo: &gix::Repository) -> PathBuf {
        match self {
            DyingStore::Submodules => repo.git_dir().join("modules"),
            DyingStore::LfsObjects => lfs_objects_dir(repo),
        }
    }

    /// Prefix for the kept-path report string.
    fn label(self) -> &'static str {
        match self {
            DyingStore::Submodules => "modules",
            DyingStore::LfsObjects => "lfs/objects",
        }
    }
}

/// Where git-lfs keeps the bytes its pointers stand for. `lfs.storage` moves it;
/// a relative value is read against the common directory.
fn lfs_objects_dir(repo: &gix::Repository) -> PathBuf {
    let config = repo.config_snapshot();
    let configured = config
        .string("lfs.storage")
        .map(|storage| gix::path::from_bstr(storage.as_ref()).into_owned());
    match configured {
        Some(storage) if storage.is_absolute() => storage.join("objects"),
        Some(storage) => repo.common_dir().join(storage).join("objects"),
        None => repo.common_dir().join("lfs").join("objects"),
    }
}

/// Purpose: Detect local-only references outside ordinary branch, tag, and remote namespaces.
/// Input: A standalone repository.
/// Output: A keep reason for extra references or unreadable reference storage.
pub(super) fn find_local_refs(repo: &gix::Repository) -> Option<KeepReason> {
    const REACHABILITY_NAMESPACES: &[&[u8]] = &[b"refs/heads/", b"refs/tags/", b"refs/remotes/"];
    let mut outside = None;
    if visit_refs(repo, |reference| {
        let name = reference.name().as_bstr();
        if outside.is_none()
            && !REACHABILITY_NAMESPACES
                .iter()
                .any(|namespace| name.starts_with(namespace))
        {
            outside = Some(name.to_string());
        }
    })
    .is_err()
    {
        return Some(KeepReason::CheckFailed);
    }
    let name = outside?;
    tracing::info!(
        git_dir = %repo.git_dir().display(),
        ref_name = %name,
        "keeping worktree: ref exists only in this repo"
    );
    Some(KeepReason::WorktreeLocalState(name))
}

pub(super) fn find_registered_child(repo: &gix::Repository) -> Option<KeepReason> {
    match has_entry_outside(&repo.git_dir().join("worktrees"), &[]) {
        Ok(false) => None,
        Ok(true) => {
            tracing::info!(
                git_dir = %repo.git_dir().display(),
                "keeping worktree: child worktree registered only here"
            );
            Some(KeepReason::WorktreeLocalState("worktrees".to_string()))
        }
        Err(error) => {
            tracing::warn!(git_dir = %repo.git_dir().display(), %error, "failed to read worktrees registrations");
            Some(KeepReason::CheckFailed)
        }
    }
}

/// Purpose: Preserve Git-local files unless an identical surviving copy exists.
/// Input: A standalone repository and its optional surviving repository.
/// Output: A keep reason for unique files, special files, or an incomplete comparison.
pub(super) fn find_repo_local_files(
    repo: &gix::Repository,
    survivor: Option<&gix::Repository>,
) -> Option<KeepReason> {
    match first_local_difference(repo.git_dir(), survivor.map(gix::Repository::git_dir)) {
        Ok(None) => None,
        Ok(Some(path)) => Some(KeepReason::WorktreeLocalState(path.display().to_string())),
        Err(error) => keep_on_unreadable(repo.git_dir(), &error),
    }
}

/// Purpose: Compare bounded local metadata without traversing a symlink or special file.
/// Input: Candidate and survivor Git directories.
/// Output: The first unmatched local entry, no difference, or an inspection error.
fn first_local_difference(ours: &Path, theirs: Option<&Path>) -> std::io::Result<Option<PathBuf>> {
    let mut pending = vec![PathBuf::new()];
    let mut entries_scanned = 0;
    let mut remaining_bytes = MAX_LOCAL_BYTES;
    while let Some(prefix) = pending.pop() {
        let Some(entries) = read_dir_if_present(&ours.join(&prefix))? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            entries_scanned += 1;
            if entries_scanned > MAX_LOCAL_ENTRIES {
                return Err(std::io::Error::other(
                    "Git-local comparison exceeded its entry budget",
                ));
            }
            let name = entry.file_name();
            if prefix.as_os_str().is_empty()
                && (RECONSTRUCTIBLE_GIT_ENTRIES.contains(&name.to_string_lossy().as_ref())
                    || name
                        .to_string_lossy()
                        .starts_with(REMOVABLE_REGISTRATION_PREFIX))
            {
                continue;
            }
            let relative = prefix.join(name);
            if entry.file_type()?.is_dir() {
                pending.push(relative);
                continue;
            }
            let counterpart = theirs.map(|root| root.join(&relative));
            if !same_local_file(&entry.path(), counterpart.as_deref(), &mut remaining_bytes)? {
                return Ok(Some(relative));
            }
        }
    }
    Ok(None)
}

/// Purpose: Compare file bytes and permissions within a shared byte budget.
/// Input: A candidate file, its possible surviving file, and the remaining byte allowance.
/// Output: True for identical regular files. Unknown file types do not pass.
fn same_local_file(
    ours: &Path,
    theirs: Option<&Path>,
    remaining_bytes: &mut u64,
) -> std::io::Result<bool> {
    let Some(theirs) = theirs else {
        return Ok(false);
    };
    let ours_meta = std::fs::symlink_metadata(ours)?;
    let theirs_meta = match std::fs::symlink_metadata(theirs) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !ours_meta.is_file()
        || !theirs_meta.is_file()
        || ours_meta.len() != theirs_meta.len()
        || !same_file_permissions(&ours_meta, &theirs_meta)
    {
        return Ok(false);
    }
    let size = ours_meta.len();
    if size > MAX_LOCAL_FILE_BYTES || size > *remaining_bytes {
        return Err(std::io::Error::other(
            "Git-local comparison exceeded its byte budget",
        ));
    }
    *remaining_bytes -= size;
    let mut ours_bytes = Vec::new();
    let mut theirs_bytes = Vec::new();
    std::fs::File::open(ours)?
        .take(size + 1)
        .read_to_end(&mut ours_bytes)?;
    std::fs::File::open(theirs)?
        .take(size + 1)
        .read_to_end(&mut theirs_bytes)?;
    Ok(ours_bytes.len() as u64 == size && ours_bytes == theirs_bytes)
}

fn same_file_permissions(ours: &std::fs::Metadata, theirs: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ours.permissions().mode() == theirs.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        ours.permissions().readonly() == theirs.permissions().readonly()
    }
}

pub(super) fn find_operation_in_progress(git_dir: &Path) -> Option<KeepReason> {
    match read_operation_in_progress(git_dir) {
        Ok(None) => None,
        Ok(Some(name)) => {
            tracing::info!(git_dir = %git_dir.display(), entry = %name, "keeping worktree: operation in progress");
            Some(KeepReason::WorktreeLocalState(name))
        }
        Err(error) => keep_on_unreadable(git_dir, &error),
    }
}

fn read_operation_in_progress(git_dir: &Path) -> std::io::Result<Option<String>> {
    let Some(entries) = read_dir_if_present(git_dir)? else {
        return Ok(None);
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if OPERATION_IN_PROGRESS.contains(&name.as_str()) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Purpose: Separate disposable registration files from worktree-specific state.
/// Input: A Git registration directory.
/// Output: The first retained state name, no retained state, or a read error.
fn read_state_entry(git_dir: &Path) -> std::io::Result<Option<String>> {
    let Some(entries) = read_dir_if_present(git_dir)? else {
        return Ok(None);
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let holds_state = match name.as_str() {
            "refs" => has_any_file(&entry.path())?,
            "info" => has_entry_outside(&entry.path(), REMOVABLE_INFO_ENTRIES)?,
            "config.worktree" => !is_checkout_shape_only(&entry.path()),
            name => {
                !REMOVABLE_REGISTRATION_ENTRIES.contains(&name)
                    && !name.starts_with(REMOVABLE_REGISTRATION_PREFIX)
            }
        };
        if holds_state {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Purpose: Allow worktree config deletion only when every key describes checkout shape.
/// Input: A worktree config file.
/// Output: True for known shape-only keys; false for extra state or an unreadable file.
fn is_checkout_shape_only(config: &Path) -> bool {
    let Ok(file) =
        gix::config::File::from_path_no_includes(config.to_owned(), gix::config::Source::Worktree)
    else {
        tracing::warn!(path = %config.display(), "failed to read worktree config");
        return false;
    };
    file.sections().all(|section| {
        let header = section.header();
        header.subsection_name().is_none()
            && section.value_names().all(|key| {
                let full = format!("{}.{key}", header.name()).to_lowercase();
                CHECKOUT_SHAPE_KEYS.contains(&full.as_str())
            })
    })
}
