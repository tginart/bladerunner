# Automatic worktree cleanup

Age-based garbage collection first applies its existing age, kind, PID, CWD,
and protected-path checks. It then checks whether repository content survives
removal. `force` bypasses the existing liveness checks; it does not bypass the
content check. A dry run performs the content check without changing references
or metadata.

The content check keeps worktrees that contain staged or modified files,
untracked files, ignored user files, hidden index entries, populated submodules,
or commits and repository-local state that have no surviving copy. Known build
output is disposable only when the repository's own ignore rules authorize it,
or a valid cache tag identifies it. A global ignore rule cannot authorize removal
of a user's files.

An unreadable path, corrupt index or reflog, failed Git probe, or timeout keeps
the worktree. An age pass stops between candidates after its time budget expires.
Before each content check, it saves the next candidate in the supplied registry.
A slow or interrupted check therefore cannot make every pass start at the same
worktree. Dry runs read this continuation without changing it. These decisions
are reported as `kept_unsafe`,
`kept_reasons`, and `not_judged` in the metadata GC report. Metadata is removed
only after successful on-disk removal, from the registry supplied to the call.

A linked worktree shares its object store with its parent repository. Before
removal, commits that only its reflog names receive references under
`refs/grok/reclaimed/<worktree>/<timestamp>/<commit>`. Automatic cleanup does not
expire these references. To inspect recovered work in the surviving repository:

```sh
git for-each-ref refs/grok/reclaimed
git show <recovered-reference>
git branch recovered-work <recovered-reference>
```

Standalone worktrees remain when their source repository cannot be inspected or
does not retain their objects and references. A standalone parent with registered
child worktrees remains because the children depend on its indexes and object
store. Git-local files, including hooks, configuration, and local excludes, need
matching regular-file contents and permissions in the survivor. Symlinks, special
files, read errors, or a comparison beyond 100,000 entries, 8 MiB per file, or
64 MiB of candidate file contents keep the worktree.

A survivor with any alternate object database cannot authorize automatic
removal. Different canonical paths can name the same bind-mounted backing store,
so a matching reference or object lookup cannot prove independence. Materialize
the survivor's objects in its own primary store and remove its alternate
configuration before retry. The primary store must resolve outside the candidate;
unresolved storage also keeps the candidate. A target with no readable repository
remains, even when its mount directory is empty or absent: recovery metadata
elsewhere can still name a populated backing snapshot. Inspect or restore that
backing storage before explicit removal.

Recursive cleanup can unlink a definitively dangling symlink directly. That
operation removes only the link, without snapshot recovery, backing deletion,
unmount, or registration/metadata cleanup. Live or uncertain links still require
the content gate.

Recursive session cleanup and
Linux orphan snapshot cleanup apply the same conservative gate. An orphan
snapshot with content that cannot be proved recoverable remains on disk with
its metadata. Explicit `remove_worktree` calls retain their existing destructive
semantics for user-requested removal and failed creation rollback.

The implementation adapts the safety and reclaimed-reference code from
[xai-org/grok-build at 2bdd1d6](https://github.com/xai-org/grok-build/tree/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-fast-worktree/src/git),
licensed under Apache-2.0. It keeps Blade Runner's existing rebuild, n-shot,
process-liveness, and per-kind retention policies.
