//! Purpose: Prove automatic deletion paths use the last-copy gate.
//! Input: Synthetic metadata, repositories, and local-only files or commits.
//! Output: Safe reclamation, conservative retention, and read-only previews.

use std::path::Path;

use crate::db::{ListFilter, WorktreeDb, WorktreeKind, WorktreeRecord, WorktreeStatus};
use crate::git::safety::tests::Fixture;
use crate::{GcOptions, cleanup_worktrees_in, gc_worktrees};
use xai_test_utils::git::run_git;

fn record_worktree(db: &WorktreeDb, path: &Path, source: &Path) -> String {
    let id = path.file_name().unwrap().to_string_lossy().into_owned();
    db.register(&WorktreeRecord {
        id: id.clone(),
        path: path.to_owned(),
        source_repo: source.to_owned(),
        repo_name: "synthetic".into(),
        kind: WorktreeKind::Session,
        creation_mode: "linked".into(),
        git_ref: None,
        head_commit: None,
        session_id: None,
        creator_pid: None,
        created_at: 1,
        last_accessed_at: None,
        status: WorktreeStatus::Alive,
        metadata: None,
    })
    .unwrap();
    id
}

fn forced_options() -> GcOptions {
    GcOptions {
        max_age_secs: Some(0),
        force: true,
        ..Default::default()
    }
}

#[test]
fn even_forced_gc_keeps_dirty_untracked_and_unique_committed_work() {
    for shape in ["dirty", "untracked", "committed"] {
        let fixture = Fixture::new("");
        let db = WorktreeDb::open(&fixture.root.path().join("registry")).unwrap();
        let path = fixture.linked(shape);
        if shape == "untracked" {
            std::fs::write(path.join("notes.txt"), "only copy").unwrap();
        } else {
            std::fs::write(path.join("tracked.txt"), "only copy").unwrap();
            if shape == "committed" {
                run_git(&path, &["commit", "-am", "only copy"]);
            }
        }
        let id = record_worktree(&db, &path, &fixture.source);
        let report = gc_worktrees(&db, &forced_options()).unwrap();
        assert_eq!(report.expired_removed, 0, "{shape}");
        assert_eq!(report.kept_unsafe, 1, "{shape}");
        assert!(path.exists());
        assert!(db.get_by_id(&id).unwrap().is_some());
    }
}

#[test]
fn gc_reclaims_clean_shared_worktree_and_updates_the_provided_registry() {
    let fixture = Fixture::new("");
    let db = WorktreeDb::open(&fixture.root.path().join("registry")).unwrap();
    let path = fixture.linked("reclaimable");
    let id = record_worktree(&db, &path, &fixture.source);
    let report = gc_worktrees(&db, &forced_options()).unwrap();
    assert_eq!(report.expired_removed, 1);
    assert!(!path.exists());
    assert!(db.get_by_id(&id).unwrap().is_none());
}

#[test]
fn dry_run_does_not_name_reflog_commits_or_mutate_the_registry() {
    let fixture = Fixture::new("");
    let db = WorktreeDb::open(&fixture.root.path().join("registry")).unwrap();
    let path = fixture.linked("preview");
    std::fs::write(path.join("tracked.txt"), "discarded work").unwrap();
    run_git(&path, &["commit", "-am", "discarded"]);
    let saved = run_git(&path, &["rev-parse", "HEAD"]);
    run_git(&path, &["reset", "--hard", "HEAD~1"]);
    record_worktree(&db, &path, &fixture.source);
    let before = db.list(&ListFilter::default()).unwrap();
    let preview = gc_worktrees(
        &db,
        &GcOptions {
            dry_run: true,
            ..forced_options()
        },
    )
    .unwrap();
    assert_eq!(preview.expired_removed, 1);
    assert_eq!(preview.commits_preserved, 0);
    assert!(path.exists());
    assert_eq!(db.list(&ListFilter::default()).unwrap().len(), before.len());
    assert!(run_git(&fixture.source, &["for-each-ref", "refs/grok/reclaimed"]).is_empty());

    let real = gc_worktrees(&db, &forced_options()).unwrap();
    assert_eq!(real.expired_removed, 1);
    assert_eq!(real.commits_preserved, 1);
    run_git(&fixture.source, &["gc", "--prune=now"]);
    assert_eq!(
        run_git(&fixture.source, &["show", &format!("{saved}:tracked.txt")]),
        "discarded work"
    );
}

#[test]
fn recursive_cleanup_keeps_local_only_data_and_unknown_files() {
    let fixture = Fixture::new("");
    let managed = fixture.root.path().join("managed");
    std::fs::create_dir(&managed).unwrap();
    let clean = managed.join("clean");
    let dirty = managed.join("dirty");
    for path in [&clean, &dirty] {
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
    }
    std::fs::write(dirty.join("notes.txt"), "only copy").unwrap();
    let unknown = managed.join("bucket/orphan");
    std::fs::create_dir_all(&unknown).unwrap();
    std::fs::write(unknown.join("only-copy"), "unknown work").unwrap();

    let report = cleanup_worktrees_in(&managed);
    assert_eq!(report.removed, 1);
    assert_eq!(report.kept_unsafe, 2);
    assert!(!clean.exists());
    assert!(dirty.join("notes.txt").exists());
    assert!(unknown.join("only-copy").exists());
}

#[test]
fn cleanup_keeps_a_worktree_when_discarded_commits_cannot_be_named() {
    let fixture = Fixture::new("");
    let managed = fixture.root.path().join("managed");
    std::fs::create_dir(&managed).unwrap();
    let path = managed.join("discarded");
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
    std::fs::write(path.join("tracked.txt"), "discarded work").unwrap();
    run_git(&path, &["commit", "-am", "discarded"]);
    run_git(&path, &["reset", "--hard", "HEAD~1"]);
    std::fs::create_dir_all(fixture.source.join(".git/refs/grok")).unwrap();
    std::fs::write(
        fixture.source.join(".git/refs/grok/reclaimed"),
        "blocks the required namespace",
    )
    .unwrap();

    let report = cleanup_worktrees_in(&managed);
    assert_eq!(report.removed, 0);
    assert_eq!(report.kept_unsafe, 1);
    assert!(path.exists());
}
