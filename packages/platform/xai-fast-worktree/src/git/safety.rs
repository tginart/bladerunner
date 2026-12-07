//! Purpose: Keep a worktree when automatic removal can discard its last copy of data.
//! Input: A worktree path, an optional surviving repository, and a time limit.
//! Output: A conservative delete or keep decision. Every uncertain result keeps the worktree.
//! Note: Adapted from xai-org/grok-build 2bdd1d6, under Apache-2.0.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub(crate) use super::reason::{KeepReason, Safety};

mod build_output;
mod git_dir;
mod reachability;
mod refs;
mod working_tree;

pub(super) use reachability::collect_reflog_tips;

use git_dir::{
    find_dying_stores, find_operation_in_progress, find_own_registration_state,
    find_registered_child, find_repo_local_files, find_repo_local_state,
};
use reachability::{find_missing_objects, find_unpushed_commits};
use working_tree::{find_gitlink_content, find_working_tree_content};

pub(crate) const GATE_TIMEOUT: Duration = Duration::from_secs(120);
const NO_SUCH_PATH: &str = "/nonexistent/xai-fast-worktree/no-such-file";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ownership {
    Linked,
    Standalone,
}

/// Purpose: Check a repository without an unbounded wait on its filesystem or Git commands.
/// Input: The worktree, the surviving repository, and the maximum wait.
/// Output: A delete decision, or a reason to keep the worktree.
pub(crate) fn check_within(worktree: &Path, surviving: Option<&Path>, timeout: Duration) -> Safety {
    let path = worktree.to_owned();
    let surviving = surviving.map(Path::to_owned);
    answer_within(worktree, timeout, move || {
        decide_safety(&path, surviving.as_deref())
    })
}

/// Purpose: Bound a safety check when a filesystem call cannot be cancelled.
/// Input: A path for diagnostics, a deadline, and a read-only check.
/// Output: The check result. Timeout, thread failure, and panic all keep the worktree.
fn answer_within(
    worktree: &Path,
    timeout: Duration,
    gate: impl FnOnce() -> Safety + Send + 'static,
) -> Safety {
    let (sent, answered) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .name("worktree-safety-gate".into())
        .spawn(move || {
            let _ = sent.send(gate());
        })
        .is_err()
    {
        tracing::warn!(path = %worktree.display(), "safety gate could not start; keeping worktree");
        return Safety::Keep(KeepReason::CheckFailed);
    }
    match answered.recv_timeout(timeout) {
        Ok(safety) => safety,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            tracing::warn!(path = %worktree.display(), ?timeout, "safety gate timed out; keeping worktree");
            Safety::Keep(KeepReason::GateTimedOut)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            tracing::warn!(path = %worktree.display(), "safety gate panicked; keeping worktree");
            Safety::Keep(KeepReason::CheckFailed)
        }
    }
}

/// Purpose: Establish that all data survives removal of this repository and its registration.
/// Input: A worktree path and its optional source repository.
/// Output: Delete only after content, references, and local repository state pass their checks.
fn decide_safety(worktree: &Path, surviving: Option<&Path>) -> Safety {
    let mut repo = match gix::open(worktree) {
        Ok(repo) => repo,
        Err(error) => {
            let reason = if git_entry_definitely_absent(worktree) {
                KeepReason::NoRepo
            } else {
                KeepReason::CheckFailed
            };
            if reason == KeepReason::NoRepo {
                return match super::dirs::has_any_file(worktree) {
                    Ok(false) => Safety::Delete,
                    Ok(true) => Safety::Keep(reason),
                    Err(_) => Safety::Keep(KeepReason::CheckFailed),
                };
            }
            tracing::warn!(path = %worktree.display(), %error, ?reason, "could not open the expired repository");
            return Safety::Keep(reason);
        }
    };
    let Some(workdir) = repo.workdir() else {
        return Safety::Keep(KeepReason::CheckFailed);
    };
    if !matches!((dunce::canonicalize(workdir), dunce::canonicalize(worktree)),
        (Ok(actual), Ok(expected)) if actual == expected)
        || neutralize_status_commands(&mut repo).is_err()
    {
        return Safety::Keep(KeepReason::CheckFailed);
    }
    if let Some(reason) = find_working_tree_content(&repo).or_else(|| find_gitlink_content(&repo)) {
        return Safety::Keep(reason);
    }
    let ownership = if repo.common_dir() == repo.git_dir() {
        Ownership::Standalone
    } else {
        Ownership::Linked
    };
    if ownership == Ownership::Linked
        && !matches!((dunce::canonicalize(repo.common_dir()), dunce::canonicalize(worktree)),
            (Ok(store), Ok(root)) if !store.starts_with(&root))
    {
        return Safety::Keep(KeepReason::OnlyCopy);
    }
    let reason = match ownership {
        Ownership::Linked => find_unpushed_commits(worktree, ownership)
            .or_else(|| find_own_registration_state(repo.git_dir())),
        Ownership::Standalone => match open_surviving_repo(worktree, &repo, surviving) {
            Ok(Some(survivor)) => find_missing_objects(&repo, &survivor)
                .or_else(|| find_dying_stores(&repo, Some(&survivor)))
                .or_else(|| find_registered_child(&repo))
                .or_else(|| find_repo_local_files(&repo, Some(&survivor)))
                .or_else(|| find_operation_in_progress(repo.git_dir())),
            Ok(None) => find_unpushed_commits(worktree, ownership)
                .or_else(|| find_dying_stores(&repo, None))
                .or_else(|| find_repo_local_state(&repo))
                .or_else(|| find_repo_local_files(&repo, None)),
            Err(reason) => Some(reason),
        },
    };
    match reason {
        Some(reason) => Safety::Keep(reason),
        None => Safety::Delete,
    }
}

/// Purpose: Inspect status without executing repository-configured filter or fsmonitor commands.
/// Input: The repository used only by the safety check.
/// Output: In-memory config overrides, or an error that prevents removal. Disk config stays unchanged.
fn neutralize_status_commands(repo: &mut gix::Repository) -> anyhow::Result<()> {
    let drivers: Vec<_> = repo
        .config_snapshot()
        .sections_by_name("filter")
        .into_iter()
        .flatten()
        .filter_map(|section| section.header().subsection_name().map(ToOwned::to_owned))
        .collect();
    let mut config = repo.config_snapshot_mut();
    config.set_raw_value("core.fsmonitor", "false")?;
    for driver in drivers {
        for key in ["clean", "smudge", "process"] {
            config.set_raw_value_by("filter", Some(driver.as_ref()), key, "")?;
        }
    }
    config.commit()?;
    Ok(())
}

/// Purpose: Reject a source that cannot outlive the worktree under removal.
/// Input: The worktree, its repository, and an optional source path.
/// Output: A separate surviving repository, no configured source, or a keep reason.
fn open_surviving_repo(
    worktree: &Path,
    repo: &gix::Repository,
    surviving: Option<&Path>,
) -> Result<Option<gix::Repository>, KeepReason> {
    let Some(surviving) = surviving else {
        return Ok(None);
    };
    let (Ok(worktree), Ok(source)) = (
        dunce::canonicalize(worktree),
        dunce::canonicalize(surviving),
    ) else {
        return Err(KeepReason::CheckFailed);
    };
    if source.starts_with(&worktree) {
        return Err(KeepReason::OnlyCopy);
    }
    let source = gix::open(source).map_err(|_| KeepReason::CheckFailed)?;
    if source.common_dir() == repo.common_dir() {
        return Err(KeepReason::OnlyCopy);
    }
    Ok(Some(source))
}

/// True only when a missing `.git` entry can be established without a read error.
pub(super) fn git_entry_definitely_absent(worktree: &Path) -> bool {
    match worktree.join(".git").try_exists() {
        Ok(there) => !there,
        Err(error) => error.kind() == std::io::ErrorKind::NotADirectory,
    }
}

/// Purpose: Prevent ambient repository variables or Git hooks from changing a safety probe.
/// Input: The repository to inspect.
/// Output: A detached Git command with fixed repository selection and no hooks or fsmonitor.
pub(super) fn probe_command(worktree: &Path) -> Command {
    let mut command = super::checkout::git_command();
    super::probe::forget_inherited_git_environment(&mut command);
    command.current_dir(worktree);
    command.args([
        "--literal-pathspecs",
        "--no-replace-objects",
        "-c",
        "core.fsmonitor=false",
        "-c",
        &format!("core.hooksPath={NO_SUCH_PATH}"),
    ]);
    command.env("GIT_GRAFT_FILE", NO_SUCH_PATH);
    command
}

#[cfg(test)]
pub(crate) mod tests;
