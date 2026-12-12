//! Purpose: Find commits that no surviving repository reference protects.
//! Input: The worktree, its references, and an optional surviving repository.
//! Output: A keep reason for unique commits or uncertain reachability.
//! Note: Adapted from xai-org/grok-build 2bdd1d6, under Apache-2.0.

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::process::Command;

use gix::ObjectId;
use gix::refs::TargetRef;

use super::super::dirs::read_dir_if_present;
use super::super::probe::{oids_to_stdin, run_probe};
use super::refs::{RefsUnreadable, visit_refs};
use super::{KeepReason, Ownership, probe_command};

const RECOVERY_PSEUDOREFS: &[&str] = &[
    "ORIG_HEAD",
    "REBASE_HEAD",
    "AUTO_MERGE",
    "FETCH_HEAD",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_HEAD",
    "MERGE_AUTOSTASH",
];
const MAX_PSEUDOREF_BYTES: u64 = 1024 * 1024;

#[cfg(test)]
pub(super) fn find_reflog_only_commits(
    worktree: &Path,
    repo: &gix::Repository,
) -> Option<KeepReason> {
    let discarded = match reflog_tips_or_keep(repo, Ownership::Linked) {
        Ok(discarded) => discarded,
        Err(reason) => return Some(reason),
    };
    if discarded.is_empty() {
        return None;
    }
    let revisions = oids_to_stdin(discarded);
    let mut command = probe_command(worktree);
    command.args([
        "rev-list",
        "--max-count=1",
        "--ignore-missing",
        "--stdin",
        "--not",
        "--all",
        "--",
    ]);
    probe_reachability(worktree, command, revisions, KeepReason::Unpushed)
}

/// Purpose: Distinguish shared branch references from references that die with a standalone repository.
/// Input: A worktree and its repository ownership.
/// Output: A keep reason when commits have no surviving reference or the probe fails.
pub(super) fn find_unpushed_commits(worktree: &Path, ownership: Ownership) -> Option<KeepReason> {
    let mut include: Vec<&str> = vec!["HEAD"];
    let mut exclude: Vec<&str> = vec!["--remotes"];
    match ownership {
        Ownership::Linked => exclude.extend(["--branches", "--tags"]),
        Ownership::Standalone => include.extend(["--branches", "--tags", "--reflog"]),
    }
    let mut command = probe_command(worktree);
    command.args(["rev-list", "--max-count=1"]);
    command.args(&include);
    command.arg("--not");
    command.args(&exclude);
    command.arg("--");
    probe_reachability(worktree, command, Vec::new(), KeepReason::Unpushed)
}

pub(super) fn probe_reachability(
    dir: &Path,
    command: Command,
    revisions: Vec<u8>,
    found: KeepReason,
) -> Option<KeepReason> {
    match run_probe(dir, command, revisions, "rev-list") {
        Ok(output) => (!output.stdout.trim_ascii().is_empty()).then_some(found),
        Err(_) => Some(KeepReason::CheckFailed),
    }
}

/// Purpose: Verify a surviving repository retains every local reference and discarded tip.
/// Input: The candidate repository and a separate surviving repository.
/// Output: A keep reason for missing objects, unreachable commits, or uncertain reads.
pub(super) fn find_missing_objects(
    repo: &gix::Repository,
    surviving: &gix::Repository,
) -> Option<KeepReason> {
    // Equal tips do not prove that a shallow survivor retains the candidate's ancestors.
    match std::fs::symlink_metadata(surviving.common_dir().join("shallow")) {
        Ok(_) => return Some(KeepReason::OnlyCopy),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Some(KeepReason::CheckFailed),
    }
    if let Some(reason) = find_dependent_object_store(repo, surviving) {
        return Some(reason);
    }
    let (Ok(named), Ok(held)) = (find_ref_targets(repo), collect_ref_ids(surviving)) else {
        return Some(KeepReason::CheckFailed);
    };
    let mut discarded = match reflog_tips_or_keep(repo, Ownership::Standalone) {
        Ok(discarded) => discarded,
        Err(reason) => return Some(reason),
    };
    match collect_pseudoref_tips(repo.git_dir()) {
        Ok(tips) => discarded.extend(tips),
        Err(_) => return Some(KeepReason::CheckFailed),
    }
    let mut include: Vec<ObjectId> = Vec::new();
    let mut seen = HashSet::new();
    let tips = named
        .into_iter()
        .map(|(name, id)| (Some(name), id))
        .chain(discarded.into_iter().map(|id| (None, id)));
    for (name, id) in tips {
        if !seen.insert(id) {
            continue;
        }
        if !surviving.has_object(id) {
            match &name {
                Some(name) => tracing::info!(
                    git_dir = %repo.git_dir().display(),
                    ref_name = %name,
                    object = %id,
                    "surviving repo is missing an object this worktree names"
                ),
                None => tracing::info!(
                    git_dir = %repo.git_dir().display(),
                    object = %id,
                    "surviving repo is missing a reflog-only commit this worktree names"
                ),
            }
            return Some(KeepReason::OnlyCopy);
        }
        if held.contains(&id) {
            continue;
        }
        include.push(id);
    }
    if include.is_empty() {
        return None;
    }
    let revisions = oids_to_stdin(include.iter().copied());
    tracing::debug!(
        git_dir = %repo.git_dir().display(),
        surviving = %surviving.git_dir().display(),
        revisions = include.len(),
        "checking which objects the surviving repo cannot reach"
    );
    let surviving_dir = surviving.git_dir();
    let mut command = probe_command(surviving_dir);
    command.env("GIT_DIR", surviving_dir);
    command.env("GIT_WORK_TREE", surviving_dir);
    command.args([
        "rev-list",
        "--objects",
        "--max-count=1",
        "--stdin",
        "--not",
        "--all",
        "--reflog",
        "--",
    ]);
    probe_reachability(surviving_dir, command, revisions, KeepReason::OnlyCopy)
}

/// Purpose: Read recovery objects that can outlive their last reflog entry.
/// Input: The Git directory whose pseudorefs disappear with the cleanup candidate.
/// Output: Parsed object IDs, or an error that prevents automatic removal.
/// Note: FETCH_HEAD can contain multiple tab-separated records. Other pseudorefs contain only object IDs.
pub(crate) fn collect_pseudoref_tips(git_dir: &Path) -> std::io::Result<HashSet<ObjectId>> {
    let mut tips = HashSet::new();
    for name in RECOVERY_PSEUDOREFS {
        let path = git_dir.join(name);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.len() > MAX_PSEUDOREF_BYTES {
            return Err(std::io::Error::other("uninspectable recovery pseudoref"));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_PSEUDOREF_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != metadata.len() {
            return Err(std::io::Error::other(
                "recovery pseudoref changed during inspection",
            ));
        }
        if bytes.is_empty() && *name != "FETCH_HEAD" {
            return Err(std::io::Error::other("empty recovery pseudoref"));
        }
        let mut has_record = false;
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let mut fields = line
                .split(|byte| byte.is_ascii_whitespace())
                .filter(|field| !field.is_empty());
            let id = fields
                .next()
                .and_then(|field| ObjectId::from_hex(field).ok())
                .filter(|id| !id.is_null())
                .ok_or_else(|| std::io::Error::other("invalid recovery pseudoref object ID"))?;
            if *name != "FETCH_HEAD" && fields.next().is_some() {
                return Err(std::io::Error::other("invalid recovery pseudoref record"));
            }
            tips.insert(id);
            has_record = true;
        }
        if !has_record && *name != "FETCH_HEAD" {
            return Err(std::io::Error::other("empty recovery pseudoref"));
        }
    }
    Ok(tips)
}

/// Purpose: Reject borrowed object storage before a survivor can authorize candidate removal.
/// Input: The candidate repository and its proposed survivor.
/// Output: A keep reason for alternate storage or an unresolved or dependent primary store.
/// Note: Bind mount aliases can give the same backing store different canonical path names.
fn find_dependent_object_store(
    repo: &gix::Repository,
    surviving: &gix::Repository,
) -> Option<KeepReason> {
    let Some(root) = repo
        .workdir()
        .and_then(|path| dunce::canonicalize(path).ok())
    else {
        return Some(KeepReason::CheckFailed);
    };
    let store = surviving.objects.store_ref();
    let alternates = match store.alternate_db_paths() {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(git_dir = %surviving.git_dir().display(), %error,
                "cannot establish surviving object-store independence");
            return Some(KeepReason::CheckFailed);
        }
    };
    if !alternates.is_empty() {
        tracing::info!(git_dir = %surviving.git_dir().display(),
            "cannot establish surviving object independence while alternates exist");
        return Some(KeepReason::OnlyCopy);
    }
    let resolved = match dunce::canonicalize(store.path()) {
        Ok(path) => path,
        Err(_) => return Some(KeepReason::CheckFailed),
    };
    if resolved.starts_with(&root) {
        tracing::info!(git_dir = %surviving.git_dir().display(), object_store = %resolved.display(),
            "surviving repository borrows objects from the cleanup candidate");
        return Some(KeepReason::OnlyCopy);
    }
    None
}

fn collect_ref_ids(repo: &gix::Repository) -> Result<HashSet<ObjectId>, RefsUnreadable> {
    let mut ids = HashSet::new();
    visit_refs(repo, |reference| {
        if let TargetRef::Object(id) = reference.target() {
            ids.insert(id.to_owned());
        }
    })?;
    Ok(ids)
}

fn find_ref_targets(repo: &gix::Repository) -> Result<Vec<(String, ObjectId)>, RefsUnreadable> {
    let mut targets = Vec::new();
    visit_refs(repo, |reference| {
        if let TargetRef::Object(id) = reference.target() {
            targets.push((reference.name().as_bstr().to_string(), id.to_owned()));
        }
    })?;
    targets.extend(collect_child_worktree_heads(repo)?);
    if let Ok(head) = repo.head_id() {
        targets.push(("HEAD".to_string(), head.detach()));
    } else if let Err(error) = repo.head() {
        tracing::warn!(git_dir = %repo.git_dir().display(), %error, "failed to read HEAD");
        return Err(RefsUnreadable);
    }
    Ok(targets)
}

fn reflog_tips_or_keep(
    repo: &gix::Repository,
    ownership: Ownership,
) -> Result<HashSet<ObjectId>, KeepReason> {
    collect_reflog_tips(repo.git_dir(), ownership).map_err(|error| {
        tracing::warn!(git_dir = %repo.git_dir().display(), %error, "failed to read reflogs");
        KeepReason::CheckFailed
    })
}

/// Purpose: Read recovery tips without silently accepting malformed or unreadable logs.
/// Input: A Git directory and its repository ownership.
/// Output: Recovery object IDs that disappear with the candidate, or an error.
pub(crate) fn collect_reflog_tips(
    git_dir: &Path,
    ownership: Ownership,
) -> std::io::Result<HashSet<ObjectId>> {
    if git_dir.join("reftable").try_exists()? {
        return Err(std::io::Error::other(
            "reftable repositories store reflogs in a format this reader does not support",
        ));
    }
    let mut tips = HashSet::new();
    let mut pending = vec![git_dir.join("logs")];
    if let Some(entries) = read_dir_if_present(&git_dir.join("worktrees"))? {
        for entry in entries {
            pending.push(entry?.path().join("logs"));
        }
    }
    while let Some(path) = pending.pop() {
        // Shared remote logs survive linked removal. Standalone removal deletes those logs too.
        if ownership == Ownership::Linked && path.ends_with("refs/remotes") {
            continue;
        }
        if path.is_dir() {
            let Some(entries) = read_dir_if_present(&path)? else {
                continue;
            };
            for entry in entries {
                pending.push(entry?.path());
            }
            continue;
        }
        let log = match std::fs::read(&path) {
            Ok(log) => log,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for line in log
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let mut fields = line.split(|byte| *byte == b' ');
            for _ in 0..2 {
                let oid = fields.next().ok_or_else(|| {
                    std::io::Error::new(ErrorKind::InvalidData, "reflog entry has no object id")
                })?;
                let id = ObjectId::from_hex(oid)
                    .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
                if !id.is_null() {
                    tips.insert(id);
                }
            }
        }
    }
    Ok(tips)
}

/// Child-worktree HEADs, so a linked worktree's tip is compared against the
/// surviving repo. An unreadable registration is "couldn't tell" and fails
/// toward keep (`RefsUnreadable`); a missing `HEAD`/dir is skipped.
/// Purpose: Include child worktree tips when a standalone repository will disappear.
/// Input: A standalone repository.
/// Output: Child HEAD object IDs or an unreadable-registration error.
fn collect_child_worktree_heads(
    repo: &gix::Repository,
) -> Result<Vec<(String, ObjectId)>, RefsUnreadable> {
    let registrations = repo.git_dir().join("worktrees");
    let entries = match read_dir_if_present(&registrations) {
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(entries)) => entries,
        Err(error) => {
            tracing::warn!(path = %registrations.display(), %error, "failed to read worktrees registrations");
            return Err(RefsUnreadable);
        }
    };
    let mut heads = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            tracing::warn!(path = %registrations.display(), %error, "failed to read a worktree registration entry");
            RefsUnreadable
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        match std::fs::read_to_string(entry.path().join("HEAD")) {
            Ok(head) => {
                if let Ok(id) = ObjectId::from_hex(head.trim().as_bytes()) {
                    heads.push((format!("worktrees/{name}/HEAD"), id));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %entry.path().display(), %error, "failed to read a child worktree HEAD");
                return Err(RefsUnreadable);
            }
        }
    }
    Ok(heads)
}
