//! Purpose: Exercise the data that automatic worktree removal must preserve.
//! Input: Synthetic linked and standalone repositories with local-only data.
//! Output: Decisions and surviving content that prove the deletion gate is conservative.

use super::*;
use crate::git::reclaimed::{Reclaim, prepare_within};
use std::path::PathBuf;
use xai_test_utils::git::run_git;

pub(crate) struct Fixture {
    pub(crate) root: tempfile::TempDir,
    pub(crate) source: PathBuf,
}

impl Fixture {
    pub(crate) fn new(ignore: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        run_git(&source, &["init", "--initial-branch=main"]);
        std::fs::write(source.join("tracked.txt"), "original\n").unwrap();
        std::fs::write(source.join(".gitignore"), ignore).unwrap();
        run_git(&source, &["add", "."]);
        run_git(&source, &["commit", "-m", "seed"]);
        let remote = root.path().join("remote.git");
        run_git(root.path(), &["init", "--bare", remote.to_str().unwrap()]);
        run_git(
            &source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git(&source, &["push", "origin", "HEAD:refs/heads/main"]);
        run_git(&source, &["fetch", "origin"]);
        Self { root, source }
    }

    pub(crate) fn linked(&self, name: &str) -> PathBuf {
        let path = self.root.path().join(name);
        run_git(
            &self.source,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().unwrap(),
                "HEAD",
            ],
        );
        path
    }

    fn standalone(&self, name: &str) -> PathBuf {
        let path = self.root.path().join(name);
        copy_tree(&self.source, &path);
        path
    }
}

/// Purpose: Provide a clean linked worktree for automatic cleanup policy tests.
/// Input: A new target path whose parent already exists.
/// Output: A source fixture that must stay alive until the test finishes.
#[cfg(feature = "metadata")]
pub(crate) fn reclaimable_linked_worktree(path: &Path) -> Fixture {
    let fixture = Fixture::new("");
    run_git(
        &fixture.source,
        &[
            "worktree",
            "add",
            "--detach",
            path.to_str().unwrap(),
            "HEAD",
        ],
    );
    fixture
}

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let dest = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn verdict(path: &Path, survivor: Option<&Path>) -> Safety {
    check_within(path, survivor, Duration::from_secs(10))
}

#[test]
fn tracked_staged_untracked_and_ignored_work_are_kept() {
    for shape in ["modified", "staged", "untracked", "ignored"] {
        let fixture = Fixture::new("private.env\n");
        let worktree = fixture.linked(shape);
        match shape {
            "modified" | "staged" => {
                std::fs::write(worktree.join("tracked.txt"), "only here\n").unwrap();
                if shape == "staged" {
                    run_git(&worktree, &["add", "tracked.txt"]);
                    std::fs::write(worktree.join("tracked.txt"), "original\n").unwrap();
                }
            }
            "untracked" => std::fs::write(worktree.join("notes.txt"), "only here").unwrap(),
            "ignored" => std::fs::write(worktree.join("private.env"), "synthetic secret").unwrap(),
            _ => unreachable!(),
        }
        assert!(
            matches!(verdict(&worktree, None), Safety::Keep(_)),
            "{shape}"
        );
        assert!(worktree.exists());
    }
}

#[test]
fn status_hiding_flags_do_not_authorize_deletion() {
    for flag in ["--skip-worktree", "--assume-unchanged"] {
        let fixture = Fixture::new("");
        let worktree = fixture.linked("hidden");
        run_git(&worktree, &["update-index", flag, "tracked.txt"]);
        std::fs::write(worktree.join("tracked.txt"), "hidden work").unwrap();
        assert_eq!(
            verdict(&worktree, None),
            Safety::Keep(KeepReason::HiddenFromStatus)
        );
    }
}

#[test]
fn only_repository_ignored_build_output_is_disposable() {
    let fixture = Fixture::new("target/\n");
    let worktree = fixture.linked("build-output");
    std::fs::create_dir(worktree.join("target")).unwrap();
    std::fs::write(worktree.join("target/cache"), "rebuildable").unwrap();
    assert_eq!(verdict(&worktree, None), Safety::Delete);

    let exclusions = fixture.root.path().join("global-ignore");
    std::fs::write(&exclusions, "node_modules/\n").unwrap();
    run_git(
        &worktree,
        &["config", "core.excludesFile", exclusions.to_str().unwrap()],
    );
    std::fs::create_dir(worktree.join("node_modules")).unwrap();
    std::fs::write(
        worktree.join("node_modules/notes"),
        "not repository-authorized",
    )
    .unwrap();
    assert!(matches!(verdict(&worktree, None), Safety::Keep(_)));
}

#[test]
fn unique_detached_commit_is_kept_until_a_surviving_branch_names_it() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("unique");
    std::fs::write(worktree.join("tracked.txt"), "unique work").unwrap();
    run_git(&worktree, &["commit", "-am", "unique"]);
    assert_eq!(verdict(&worktree, None), Safety::Keep(KeepReason::Unpushed));
    let saved = run_git(&worktree, &["rev-parse", "HEAD"]);
    run_git(&fixture.source, &["update-ref", "refs/heads/saved", &saved]);
    assert_eq!(verdict(&worktree, None), Safety::Delete);
}

#[test]
fn standalone_last_copy_requires_surviving_object_and_reachability() {
    let fixture = Fixture::new("");
    let worktree = fixture.standalone("standalone");
    std::fs::write(worktree.join("tracked.txt"), "unique standalone work").unwrap();
    run_git(&worktree, &["commit", "-am", "unique"]);
    let saved = run_git(&worktree, &["rev-parse", "HEAD"]);
    assert_eq!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
    run_git(
        &fixture.source,
        &["fetch", worktree.to_str().unwrap(), "HEAD"],
    );
    assert_eq!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
    run_git(&fixture.source, &["update-ref", "refs/heads/saved", &saved]);
    assert_eq!(verdict(&worktree, Some(&fixture.source)), Safety::Delete);
}

#[test]
fn standalone_parent_keeps_registered_child_indexes_and_repository_dependencies() {
    let fixture = Fixture::new("");
    let parent = fixture.standalone("standalone-parent");
    let child = fixture.root.path().join("external-child");
    run_git(
        &parent,
        &[
            "worktree",
            "add",
            "--detach",
            child.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::write(child.join("tracked.txt"), "only in the child index\n").unwrap();
    run_git(&child, &["add", "tracked.txt"]);
    std::fs::write(child.join("tracked.txt"), "original\n").unwrap();
    assert_eq!(
        run_git(&child, &["show", ":tracked.txt"]),
        "only in the child index"
    );
    assert!(matches!(
        verdict(&parent, Some(&fixture.source)),
        Safety::Keep(KeepReason::WorktreeLocalState(_))
    ));

    run_git(&child, &["reset", "--hard", "HEAD"]);
    assert!(matches!(
        verdict(&parent, Some(&fixture.source)),
        Safety::Keep(KeepReason::WorktreeLocalState(_))
    ));
    assert_eq!(run_git(&child, &["show", "HEAD:tracked.txt"]), "original");
}

#[test]
fn standalone_git_local_files_require_a_matching_surviving_copy() {
    for relative in [
        "hooks/pre-commit",
        "hooks/pre-commit.sample",
        "info/exclude",
        "description",
        "config",
        "custom-metadata",
    ] {
        let fixture = Fixture::new("");
        let worktree = fixture.standalone("standalone-local-files");
        let path = worktree.join(".git").join(relative);
        if relative == "config" {
            run_git(
                &worktree,
                &["config", "user.fixture", "only in this repository"],
            );
        } else {
            std::fs::write(&path, "only in this repository\n").unwrap();
        }
        assert!(
            matches!(
                verdict(&worktree, Some(&fixture.source)),
                Safety::Keep(KeepReason::WorktreeLocalState(_))
            ),
            "{relative}"
        );
        assert!(path.exists());
    }
}

#[cfg(unix)]
#[test]
fn standalone_hook_permissions_are_part_of_the_surviving_copy() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new("");
    let worktree = fixture.standalone("standalone-hook-mode");
    let path = worktree.join(".git/hooks/pre-commit.sample");
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(permissions.mode() ^ 0o100);
    std::fs::set_permissions(&path, permissions).unwrap();
    assert!(matches!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::WorktreeLocalState(_))
    ));
}

#[test]
fn oversized_git_local_files_keep_when_the_comparison_is_bounded() {
    let fixture = Fixture::new("");
    std::fs::File::create(fixture.source.join(".git/local-large-file"))
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let worktree = fixture.standalone("standalone-large-local-file");
    assert_eq!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::CheckFailed)
    );
}

#[test]
fn missing_or_nested_surviving_repository_does_not_authorize_deletion() {
    let fixture = Fixture::new("");
    let worktree = fixture.standalone("standalone");
    assert_eq!(
        verdict(&worktree, Some(&fixture.root.path().join("missing"))),
        Safety::Keep(KeepReason::CheckFailed)
    );
    assert_eq!(
        verdict(&worktree, Some(&worktree)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
}

#[test]
fn discarded_reflog_tip_survives_worktree_removal_and_prune() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("reflog");
    std::fs::write(worktree.join("tracked.txt"), "recover this work").unwrap();
    run_git(&worktree, &["commit", "-am", "discarded"]);
    let saved = run_git(&worktree, &["rev-parse", "HEAD"]);
    run_git(&worktree, &["reset", "--hard", "HEAD~1"]);
    assert_eq!(
        super::reachability::find_reflog_only_commits(&worktree, &gix::open(&worktree).unwrap()),
        Some(KeepReason::Unpushed)
    );
    assert!(matches!(
        prepare_within(&worktree, None, Duration::from_secs(10)),
        Reclaim::Now { named: 1 }
    ));
    crate::remove_worktree(&worktree).unwrap();
    run_git(&fixture.source, &["gc", "--prune=now"]);
    assert_eq!(
        run_git(&fixture.source, &["show", &format!("{saved}:tracked.txt")]),
        "recover this work"
    );
    assert!(run_git(&fixture.source, &["for-each-ref", "refs/grok/reclaimed"]).contains(&saved));
}

#[test]
fn standalone_reflog_only_commit_keeps_the_only_repository_copy() {
    let fixture = Fixture::new("");
    let worktree = fixture.standalone("standalone-reflog");
    std::fs::write(worktree.join("tracked.txt"), "recover this work").unwrap();
    run_git(&worktree, &["commit", "-am", "discarded"]);
    run_git(&worktree, &["reset", "--hard", "HEAD~1"]);
    assert_eq!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
}

/// Purpose: Keep the last recoverable fetched revision after a publisher replaces its branch.
/// Input: Matching standalone repositories and one candidate-only remote-tracking reflog revision.
/// Output: Cleanup keeps the candidate until a surviving branch retains an independent copy.
#[test]
fn standalone_remote_tracking_reflog_preserves_last_recovery_copy() {
    let fixture = Fixture::new("");
    let candidate = fixture.standalone("remote-log-candidate");
    let publisher = fixture.standalone("publisher");
    let baseline = run_git(&fixture.source, &["rev-parse", "HEAD"]);
    std::fs::write(
        publisher.join("tracked.txt"),
        "recover the old published revision\n",
    )
    .unwrap();
    run_git(&publisher, &["commit", "-am", "published revision"]);
    let discarded = run_git(&publisher, &["rev-parse", "HEAD"]);
    run_git(&publisher, &["push", "origin", "HEAD:refs/heads/main"]);
    run_git(&candidate, &["fetch", "origin"]);
    assert_eq!(
        run_git(&candidate, &["rev-parse", "refs/remotes/origin/main"]),
        discarded
    );
    run_git(
        &publisher,
        &[
            "push",
            "--force",
            "origin",
            &format!("{baseline}:refs/heads/main"),
        ],
    );
    run_git(&candidate, &["fetch", "origin"]);
    // Neither the publisher nor its bare remote must serve as an accidental recovery copy.
    std::fs::remove_dir_all(&publisher).unwrap();
    let remote = fixture.root.path().join("remote.git");
    run_git(&remote, &["reflog", "expire", "--expire=now", "--all"]);
    run_git(&remote, &["gc", "--prune=now"]);
    assert_eq!(run_git(&candidate, &["rev-parse", "HEAD"]), baseline);
    assert_eq!(
        run_git(
            &candidate,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        run_git(
            &fixture.source,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        )
    );
    for repository in [&candidate, &fixture.source] {
        assert!(run_git(repository, &["status", "--porcelain"]).is_empty());
        assert_eq!(
            std::fs::read(repository.join("tracked.txt")).unwrap(),
            b"original\n"
        );
    }
    let git_dir = candidate.join(".git");
    for name in ["logs/HEAD", "logs/refs/heads/main", "FETCH_HEAD"] {
        assert!(
            !std::fs::read_to_string(git_dir.join(name))
                .unwrap()
                .contains(&discarded),
            "{name} must not protect the old revision"
        );
    }
    assert!(
        std::fs::read_to_string(git_dir.join("logs/refs/remotes/origin/main"))
            .unwrap()
            .contains(&discarded)
    );
    let id = gix::ObjectId::from_hex(discarded.as_bytes()).unwrap();
    assert!(
        super::reachability::collect_reflog_tips(&git_dir, Ownership::Standalone)
            .unwrap()
            .contains(&id)
    );
    assert!(
        !super::reachability::collect_reflog_tips(&git_dir, Ownership::Linked)
            .unwrap()
            .contains(&id)
    );
    for repository in [&fixture.source, &remote] {
        assert!(
            !probe_command(repository)
                .args(["cat-file", "-e", &discarded])
                .output()
                .unwrap()
                .status
                .success(),
            "the survivor and replaced publisher remote must lack the old object"
        );
    }
    assert_eq!(
        verdict(&candidate, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
    assert!(candidate.exists());
    assert_eq!(
        run_git(&candidate, &["show", &format!("{discarded}:tracked.txt")]),
        "recover the old published revision"
    );
    // Advertise the recovery object only long enough to transfer an independent durable branch.
    run_git(
        &candidate,
        &["update-ref", "refs/heads/export-recovery", &discarded],
    );
    run_git(
        &fixture.source,
        &[
            "fetch",
            candidate.to_str().unwrap(),
            "refs/heads/export-recovery:refs/heads/recovery",
        ],
    );
    run_git(
        &candidate,
        &["update-ref", "-d", "refs/heads/export-recovery"],
    );
    run_git(
        &fixture.source,
        &["reflog", "expire", "--expire=now", "--all"],
    );
    run_git(&fixture.source, &["gc", "--prune=now"]);
    assert!(!fixture.source.join(".git/objects/info/alternates").exists());
    assert_eq!(
        run_git(
            &fixture.source,
            &["show", "refs/heads/recovery:tracked.txt"]
        ),
        "recover the old published revision"
    );
    assert_eq!(verdict(&candidate, Some(&fixture.source)), Safety::Delete);
}

#[test]
fn recovery_pseudoref_objects_survive_linked_removal_and_prune() {
    for name in ["ORIG_HEAD", "REBASE_HEAD", "AUTO_MERGE", "FETCH_HEAD"] {
        let fixture = Fixture::new("");
        let worktree = fixture.linked("pseudoref-only");
        std::fs::write(worktree.join("tracked.txt"), "recover the pseudoref work").unwrap();
        run_git(&worktree, &["commit", "-am", "recovery object"]);
        let target = run_git(
            &worktree,
            &[
                "rev-parse",
                if name == "AUTO_MERGE" {
                    "HEAD^{tree}"
                } else {
                    "HEAD"
                },
            ],
        );
        run_git(&worktree, &["reset", "--hard", "HEAD~1"]);
        run_git(&worktree, &["reflog", "expire", "--expire=now", "--all"]);
        let git_dir = gix::open(&worktree).unwrap().git_dir().to_owned();
        std::fs::remove_file(git_dir.join("ORIG_HEAD")).unwrap();
        let record = if name == "FETCH_HEAD" {
            format!("{target}\t\trecovery fixture\n")
        } else {
            format!("{target}\n")
        };
        std::fs::write(git_dir.join(name), record).unwrap();
        assert!(
            super::reachability::collect_reflog_tips(&git_dir, Ownership::Linked)
                .unwrap()
                .is_empty()
        );
        assert!(
            matches!(
                prepare_within(&worktree, None, Duration::from_secs(10)),
                Reclaim::Now { named: 1 }
            ),
            "{name}"
        );
        crate::remove_worktree(&worktree).unwrap();
        run_git(&fixture.source, &["gc", "--prune=now"]);
        assert_eq!(
            run_git(&fixture.source, &["show", &format!("{target}:tracked.txt")]),
            "recover the pseudoref work",
            "{name}"
        );
        assert!(
            run_git(&fixture.source, &["for-each-ref", "refs/grok/reclaimed"]).contains(&target)
        );
    }
}

#[test]
fn matching_pseudorefs_do_not_hide_missing_survivor_objects() {
    for name in ["ORIG_HEAD", "AUTO_MERGE", "FETCH_HEAD"] {
        let fixture = Fixture::new("");
        let candidate = fixture.standalone("pseudoref-only");
        std::fs::write(
            candidate.join("tracked.txt"),
            "only the candidate retains this",
        )
        .unwrap();
        run_git(&candidate, &["commit", "-am", "discarded recovery object"]);
        let target = run_git(
            &candidate,
            &[
                "rev-parse",
                if name == "AUTO_MERGE" {
                    "HEAD^{tree}"
                } else {
                    "HEAD"
                },
            ],
        );
        run_git(&candidate, &["reset", "--hard", "HEAD~1"]);
        run_git(&candidate, &["reflog", "expire", "--expire=now", "--all"]);
        std::fs::remove_file(candidate.join(".git/ORIG_HEAD")).unwrap();
        let record = if name == "FETCH_HEAD" {
            format!("{target}\tnot-for-merge\trecovery fixture\n")
        } else {
            format!("{target}\n")
        };
        for repository in [&candidate, &fixture.source] {
            std::fs::write(repository.join(".git").join(name), &record).unwrap();
        }
        let absent = probe_command(&fixture.source)
            .args(["cat-file", "-e", &target])
            .output()
            .unwrap();
        assert!(
            !absent.status.success(),
            "fixture survivor must lack {name}'s object"
        );
        assert_eq!(
            verdict(&candidate, Some(&fixture.source)),
            Safety::Keep(KeepReason::OnlyCopy),
            "matching {name} bytes must not prove object retention"
        );
    }
}

#[test]
fn malformed_recovery_pseudorefs_prevent_linked_reclamation() {
    for record in ["", "not-an-object-id\n", "\n"] {
        let fixture = Fixture::new("");
        let worktree = fixture.linked("malformed-pseudoref");
        let git_dir = gix::open(&worktree).unwrap().git_dir().to_owned();
        std::fs::write(git_dir.join("ORIG_HEAD"), record).unwrap();
        assert!(matches!(
            prepare_within(&worktree, None, Duration::from_secs(10)),
            Reclaim::Keep(_) | Reclaim::Unnamed(_)
        ));
        assert!(worktree.exists());
    }
}

#[test]
fn standalone_fetch_pseudoref_requires_a_surviving_copy() {
    let fixture = Fixture::new("");
    let candidate = fixture.standalone("fetch-recovery");
    assert_eq!(verdict(&candidate, Some(&fixture.source)), Safety::Delete);
    std::fs::write(candidate.join("tracked.txt"), "recover fetched work").unwrap();
    run_git(&candidate, &["commit", "-am", "fetched recovery object"]);
    let target = run_git(&candidate, &["rev-parse", "HEAD"]);
    run_git(
        &fixture.source,
        &["fetch", candidate.to_str().unwrap(), "HEAD"],
    );
    run_git(&candidate, &["reset", "--hard", "HEAD~1"]);
    run_git(&candidate, &["reflog", "expire", "--expire=now", "--all"]);
    std::fs::remove_file(candidate.join(".git/ORIG_HEAD")).unwrap();
    std::fs::write(
        candidate.join(".git/FETCH_HEAD"),
        format!("{target}\tnot-for-merge\tcandidate recovery description\n"),
    )
    .unwrap();
    assert!(
        probe_command(&fixture.source)
            .args(["cat-file", "-e", &target])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        verdict(&candidate, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
    run_git(
        &fixture.source,
        &["update-ref", "refs/heads/recovery", &target],
    );
    assert_eq!(verdict(&candidate, Some(&fixture.source)), Safety::Delete);
}

#[test]
fn equal_reference_tips_do_not_make_a_shallow_survivor_complete() {
    let fixture = Fixture::new("");
    let ancestor = run_git(&fixture.source, &["rev-parse", "HEAD"]);
    std::fs::write(fixture.source.join("tracked.txt"), "new tip\n").unwrap();
    run_git(&fixture.source, &["commit", "-am", "second commit"]);
    run_git(&fixture.source, &["push", "origin", "HEAD:refs/heads/main"]);
    run_git(&fixture.source, &["fetch", "origin"]);
    let candidate = fixture.standalone("complete-candidate");
    run_git(&candidate, &["reflog", "expire", "--expire=now", "--all"]);
    let complete = fixture.root.path().join("complete-survivor");
    copy_tree(&candidate, &complete);
    assert_eq!(verdict(&candidate, Some(&complete)), Safety::Delete);
    let shallow = fixture.root.path().join("shallow-survivor");
    run_git(
        fixture.root.path(),
        &[
            "clone",
            "--no-local",
            "--depth",
            "1",
            candidate.to_str().unwrap(),
            shallow.to_str().unwrap(),
        ],
    );
    for name in ["config", "FETCH_HEAD"] {
        std::fs::copy(
            candidate.join(".git").join(name),
            shallow.join(".git").join(name),
        )
        .unwrap();
    }
    assert_eq!(
        run_git(&candidate, &["rev-parse", "HEAD"]),
        run_git(&shallow, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        run_git(&shallow, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );
    assert!(
        super::reachability::collect_reflog_tips(&candidate.join(".git"), Ownership::Linked)
            .unwrap()
            .is_empty()
    );
    let missing = probe_command(&shallow)
        .args(["cat-file", "-e", &ancestor])
        .output()
        .unwrap();
    assert!(
        !missing.status.success(),
        "the matching shallow tip must lack the candidate ancestor"
    );
    assert_eq!(
        verdict(&candidate, Some(&shallow)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
    assert!(candidate.exists());
    assert!(
        probe_command(&candidate)
            .args(["cat-file", "-e", &ancestor])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn submodule_content_is_kept_and_an_uninitialized_gitlink_can_clear() {
    let fixture = Fixture::new("");
    let commit = run_git(&fixture.source, &["rev-parse", "HEAD"]);
    run_git(
        &fixture.source,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{commit},vendor"),
        ],
    );
    run_git(&fixture.source, &["commit", "-m", "gitlink"]);
    let worktree = fixture.linked("with-submodule");
    assert_eq!(verdict(&worktree, None), Safety::Delete);
    std::fs::create_dir_all(worktree.join("vendor")).unwrap();
    std::fs::write(worktree.join("vendor/local.txt"), "local submodule work").unwrap();
    assert!(matches!(verdict(&worktree, None), Safety::Keep(_)));
}

#[test]
fn repository_local_state_and_corrupt_index_keep_the_worktree() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("local-state");
    let repo = gix::open(&worktree).unwrap();
    std::fs::write(repo.git_dir().join("MERGE_HEAD"), "state").unwrap();
    assert!(matches!(
        verdict(&worktree, None),
        Safety::Keep(KeepReason::WorktreeLocalState(_))
    ));
    std::fs::remove_file(repo.git_dir().join("MERGE_HEAD")).unwrap();
    std::fs::write(repo.git_dir().join("index"), "not an index").unwrap();
    assert_eq!(
        verdict(&worktree, None),
        Safety::Keep(KeepReason::CheckFailed)
    );
}

#[test]
fn standalone_lfs_store_without_surviving_copy_is_kept() {
    let fixture = Fixture::new("");
    let worktree = fixture.standalone("lfs");
    std::fs::create_dir_all(worktree.join(".git/lfs/objects")).unwrap();
    std::fs::write(worktree.join(".git/lfs/objects/local"), "unique lfs bytes").unwrap();
    assert!(matches!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::WorktreeLocalState(_))
    ));
}

#[test]
fn unknown_nonrepository_targets_stay_until_backing_storage_is_known() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("orphan");
    std::fs::create_dir(&path).unwrap();
    assert_eq!(verdict(&path, None), Safety::Keep(KeepReason::NoRepo));
    std::fs::write(path.join("only-copy"), "work").unwrap();
    assert_eq!(verdict(&path, None), Safety::Keep(KeepReason::NoRepo));
}

#[test]
fn timeout_and_panicked_probe_keep_the_worktree() {
    assert_eq!(
        answer_within(Path::new("synthetic"), Duration::from_millis(1), || {
            std::thread::sleep(Duration::from_millis(25));
            Safety::Delete
        }),
        Safety::Keep(KeepReason::GateTimedOut)
    );
    assert_eq!(
        answer_within(Path::new("synthetic"), Duration::from_secs(1), || panic!(
            "synthetic probe failure"
        )),
        Safety::Keep(KeepReason::CheckFailed)
    );
}

#[test]
fn malformed_reflog_keeps_the_worktree_instead_of_losing_recovery_information() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("malformed-log");
    let repo = gix::open(&worktree).unwrap();
    std::fs::write(
        repo.git_dir().join("logs/HEAD"),
        "unreadable recovery record\n",
    )
    .unwrap();
    assert!(matches!(
        prepare_within(&worktree, None, Duration::from_secs(10)),
        Reclaim::Unnamed(_)
    ));
    assert!(worktree.exists());
}

#[test]
fn complete_reclamation_preparation_is_bounded_and_never_removes_the_worktree() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("zero-budget");
    assert!(matches!(
        prepare_within(&worktree, None, Duration::ZERO),
        Reclaim::Keep(KeepReason::GateTimedOut)
    ));
    assert!(worktree.exists());
}

#[test]
fn configured_worktree_redirection_cannot_hide_local_work() {
    let fixture = Fixture::new("");
    let worktree = fixture.standalone("redirected");
    std::fs::write(worktree.join("tracked.txt"), "only local work").unwrap();
    run_git(
        &worktree,
        &["config", "core.worktree", fixture.source.to_str().unwrap()],
    );
    assert_eq!(
        verdict(&worktree, Some(&fixture.source)),
        Safety::Keep(KeepReason::CheckFailed)
    );
    assert_eq!(
        std::fs::read(worktree.join("tracked.txt")).unwrap(),
        b"only local work"
    );
}

#[cfg(unix)]
#[test]
fn status_does_not_execute_configured_filters_or_change_disk_configuration() {
    let fixture = Fixture::new("");
    let worktree = fixture.linked("filter-command");
    std::fs::write(
        worktree.join(".gitattributes"),
        "tracked.txt filter=probe\n",
    )
    .unwrap();
    run_git(&worktree, &["add", ".gitattributes"]);
    run_git(&worktree, &["commit", "-m", "attributes"]);
    let marker = fixture.root.path().join("filter-executed");
    let command = format!("touch '{}'; cat", marker.display());
    run_git(&worktree, &["config", "filter.probe.clean", &command]);
    std::fs::write(worktree.join("tracked.txt"), "changed!\n").unwrap();
    assert!(matches!(verdict(&worktree, None), Safety::Keep(_)));
    assert!(!marker.exists());
    assert_eq!(
        run_git(&worktree, &["config", "filter.probe.clean"]),
        command
    );
}

#[test]
fn a_linked_worktree_cannot_delete_the_shared_store_inside_it() {
    let fixture = Fixture::new("target/\n");
    let worktree = fixture.linked("embedded-common");
    std::fs::create_dir(worktree.join("target")).unwrap();
    let common = worktree.join("target/store.git");
    std::fs::rename(fixture.source.join(".git"), &common).unwrap();
    std::fs::write(
        worktree.join(".git"),
        format!(
            "gitdir: {}\n",
            common.join("worktrees/embedded-common").display()
        ),
    )
    .unwrap();
    assert!(matches!(verdict(&worktree, None), Safety::Keep(_)));
    assert!(common.join("objects").exists());
}

#[test]
fn survivor_objects_borrowed_from_the_candidate_do_not_authorize_removal() {
    for alternate in ["absolute", "relative", "recursive"] {
        let fixture = Fixture::new("");
        let candidate = fixture.standalone("borrowed-candidate");
        let objects = fixture.source.join(".git/objects");
        std::fs::remove_dir_all(&objects).unwrap();
        std::fs::create_dir_all(objects.join("info")).unwrap();
        let borrowed = candidate.join(".git/objects");
        let path = match alternate {
            "relative" => PathBuf::from("../../../borrowed-candidate/.git/objects"),
            "recursive" => {
                let bridge = fixture.root.path().join("bridge-objects");
                std::fs::create_dir_all(bridge.join("info")).unwrap();
                std::fs::write(
                    bridge.join("info/alternates"),
                    format!("{}\n", borrowed.display()),
                )
                .unwrap();
                bridge
            }
            _ => borrowed,
        };
        std::fs::write(
            objects.join("info/alternates"),
            format!("{}\n", path.display()),
        )
        .unwrap();
        assert_eq!(
            run_git(&fixture.source, &["show", "HEAD:tracked.txt"]),
            "original"
        );
        assert_eq!(
            verdict(&candidate, Some(&fixture.source)),
            Safety::Keep(KeepReason::OnlyCopy),
            "{alternate}"
        );
        let hidden = fixture.root.path().join("temporarily-hidden-candidate");
        std::fs::rename(&candidate, &hidden).unwrap();
        let output = probe_command(&fixture.source)
            .args(["show", "HEAD:tracked.txt"])
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "the fixture survivor must depend on the candidate: {alternate}"
        );
        std::fs::rename(&hidden, &candidate).unwrap();
    }
}

#[test]
fn survivor_alternates_keep_when_path_independence_cannot_be_proved() {
    let fixture = Fixture::new("");
    let candidate = fixture.standalone("independent-candidate");
    assert_eq!(verdict(&candidate, Some(&fixture.source)), Safety::Delete);
    let external = fixture.root.path().join("independent-objects");
    std::fs::create_dir_all(external.join("info")).unwrap();
    std::fs::write(
        fixture.source.join(".git/objects/info/alternates"),
        format!("{}\n", external.display()),
    )
    .unwrap();
    assert_eq!(
        verdict(&candidate, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
}

#[cfg(unix)]
#[test]
fn survivor_primary_object_symlink_into_candidate_is_not_independent() {
    let fixture = Fixture::new("");
    let candidate = fixture.standalone("object-symlink-candidate");
    let objects = fixture.source.join(".git/objects");
    std::fs::remove_dir_all(&objects).unwrap();
    std::os::unix::fs::symlink(candidate.join(".git/objects"), &objects).unwrap();
    assert_eq!(
        run_git(&fixture.source, &["show", "HEAD:tracked.txt"]),
        "original"
    );
    assert_eq!(
        verdict(&candidate, Some(&fixture.source)),
        Safety::Keep(KeepReason::OnlyCopy)
    );
}

#[cfg(feature = "metadata")]
#[test]
fn metadata_gc_keeps_an_empty_target_and_its_uninspected_backing_snapshot() {
    use crate::db::{WorktreeDb, WorktreeKind, WorktreeRecord, WorktreeStatus};
    use crate::{GcOptions, gc_worktrees};

    for kind in ["btrfs", "overlay"] {
        let fixture = Fixture::new("");
        std::fs::write(
            fixture.source.join("tracked.txt"),
            "only in backing snapshot",
        )
        .unwrap();
        let target = fixture.root.path().join("detached-mount-target");
        std::fs::create_dir(&target).unwrap();
        let metadata = fixture.root.path().join(format!("{kind}-recovery.json"));
        std::fs::write(
            &metadata,
            serde_json::to_vec(&serde_json::json!({
                "type": kind,
                "mount_target": target,
                "snapshot_path": fixture.source,
                "snapshot_root": fixture.source
            }))
            .unwrap(),
        )
        .unwrap();
        let registry = WorktreeDb::open(&fixture.root.path().join("registry")).unwrap();
        registry
            .register(&WorktreeRecord {
                id: "detached".into(),
                path: target.clone(),
                source_repo: fixture.source.clone(),
                repo_name: "fixture".into(),
                kind: WorktreeKind::Session,
                creation_mode: "linked".into(),
                git_ref: None,
                head_commit: None,
                session_id: None,
                creator_pid: None,
                created_at: 0,
                last_accessed_at: None,
                status: WorktreeStatus::Alive,
                metadata: None,
            })
            .unwrap();
        for dry_run in [true, false] {
            let report = gc_worktrees(
                &registry,
                &GcOptions {
                    max_age_secs: Some(0),
                    force: true,
                    dry_run,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(report.expired_removed, 0, "{kind}, preview={dry_run}");
            assert_eq!(report.kept_unsafe, 1, "{kind}, preview={dry_run}");
            assert!(registry.get_by_id("detached").unwrap().is_some());
            assert!(target.is_dir() && metadata.is_file());
            assert_eq!(
                std::fs::read_to_string(fixture.source.join("tracked.txt")).unwrap(),
                "only in backing snapshot"
            );
        }
    }
}
