//! Purpose: Retain shared references for objects whose worktree recovery pointers will disappear.
//! Input: A worktree that passes the conservative deletion gate.
//! Output: Durable references under refs/grok/reclaimed, or an error that prevents removal.
//! Note: Adapted from xai-org/grok-build 2bdd1d6, under Apache-2.0. Automatic cleanup never expires these references.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use gix::ObjectId;

use super::probe::{ProbeError, oids_to_stdin, run_probe};
use super::safety::{self, KeepReason, Safety};

const RECLAIMED: &str = "refs/grok/reclaimed";

#[must_use]
#[derive(Debug)]
pub enum Reclaim {
    Now { named: usize },
    Keep(KeepReason),
    Unnamed(std::io::Error),
}

/// Purpose: Preserve discarded commits before an automated removal can delete their reflog.
/// Input: A worktree, an optional surviving repository, and a maximum check time.
/// Output: Reclaim only after the safety gate passes and discarded tips have durable references.
pub(crate) fn prepare_within(
    worktree: &Path,
    surviving: Option<&Path>,
    timeout: Duration,
) -> Reclaim {
    let path = worktree.to_owned();
    let surviving = surviving.map(Path::to_owned);
    let (sent, answered) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .name("worktree-reclaim-refs".into())
        .spawn(move || {
            let result = prepare(&path, surviving.as_deref(), timeout);
            let _ = sent.send(result);
        })
        .is_err()
    {
        return Reclaim::Keep(KeepReason::CheckFailed);
    }
    match answered.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Reclaim::Keep(KeepReason::GateTimedOut),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Reclaim::Keep(KeepReason::CheckFailed)
        }
    }
}

fn prepare(worktree: &Path, surviving: Option<&Path>, timeout: Duration) -> Reclaim {
    match safety::check_within(worktree, surviving, timeout) {
        Safety::Keep(reason) => Reclaim::Keep(reason),
        Safety::Delete => match name_discarded_commits(worktree) {
            Ok(named) => Reclaim::Now { named },
            Err(error) => Reclaim::Unnamed(error),
        },
    }
}

/// Purpose: Protect objects that only a linked worktree reflog or pseudoref names.
/// Input: A worktree that passes the deletion gate.
/// Output: The number of shared recovery references, or a write or read error.
fn name_discarded_commits(worktree: &Path) -> std::io::Result<usize> {
    let repo = match gix::open(worktree) {
        Ok(repo) => repo,
        // Only a definitively-absent `.git` means "nothing to name"; a stat
        // error is "couldn't tell" and must surface as Err (caller keeps).
        Err(_) if safety::git_entry_definitely_absent(worktree) => return Ok(0),
        Err(error) => return Err(std::io::Error::other(error)),
    };
    if repo.common_dir() == repo.git_dir() {
        return Ok(0);
    }
    let discarded = safety::collect_reflog_tips(repo.git_dir(), safety::Ownership::Linked)?;
    let mut tips = unreachable_tips(worktree, &discarded)?;
    // A pseudoref can name a tree as well as a commit. A shared ref protects either object kind.
    tips.extend(safety::collect_pseudoref_tips(repo.git_dir())?);
    tips.sort_unstable();
    tips.dedup();
    if tips.is_empty() {
        return Ok(0);
    }
    let reclaimed_at = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX);
    let name = ref_name_for(worktree);
    let mut updates = Vec::new();
    for id in &tips {
        let _ = writeln!(
            updates,
            "update {RECLAIMED}/{name}/{reclaimed_at}/{id} {id}"
        );
    }
    run_git(worktree, &["update-ref", "--stdin"], updates)?;
    tracing::info!(
        path = %worktree.display(),
        named = tips.len(),
        "named recovery objects under refs/grok/reclaimed"
    );
    Ok(tips.len())
}

/// Purpose: Find minimal recovery tips whose ancestors also survive through those tips.
/// Input: A linked worktree and all discarded reflog object IDs.
/// Output: Unreferenced chain tips that need shared recovery references.
fn unreachable_tips(
    worktree: &Path,
    discarded: &HashSet<ObjectId>,
) -> std::io::Result<Vec<ObjectId>> {
    let revisions = oids_to_stdin(discarded.iter().copied());
    let output = run_git(
        worktree,
        &[
            "rev-list",
            "--parents",
            "--ignore-missing",
            "--stdin",
            "--not",
            "--all",
            "--",
        ],
        revisions,
    )?;
    let mut tips = Vec::new();
    let mut reached = HashSet::new();
    for line in output.split(|byte| *byte == b'\n') {
        let mut ids = line
            .split(|byte| *byte == b' ')
            .filter_map(|id| ObjectId::from_hex(id).ok());
        let Some(commit) = ids.next() else {
            continue;
        };
        reached.extend(ids);
        if discarded.contains(&commit) {
            tips.push(commit);
        }
    }
    tips.retain(|id| !reached.contains(id));
    Ok(tips)
}

fn ref_name_for(worktree: &Path) -> String {
    let name: String = worktree
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-');
    if name.is_empty() {
        "worktree".to_string()
    } else {
        name.to_string()
    }
}

/// Purpose: Run a bounded recovery-reference Git operation with checked status.
/// Input: A repository, Git arguments, and standard input bytes.
/// Output: Complete output bytes or an error that prevents removal.
fn run_git(at: &Path, args: &[&str], stdin: Vec<u8>) -> std::io::Result<Vec<u8>> {
    let what = args.first().copied().unwrap_or_default();
    let mut command = safety::probe_command(at);
    command.args(args);
    match run_probe(at, command, stdin, what) {
        Ok(output) => Ok(output.stdout),
        Err(ProbeError::DidNotRun(error)) => Err(error),
        Err(ProbeError::Failed { stderr }) => Err(std::io::Error::other(format!(
            "git {what} failed: {}",
            String::from_utf8_lossy(&stderr)
        ))),
    }
}
