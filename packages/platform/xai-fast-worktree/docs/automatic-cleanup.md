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
the worktree. A cleanup pass has a wall-clock budget and leaves remaining
candidates for a later pass. These decisions are reported as `kept_unsafe`,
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
does not retain their objects and references. Recursive session cleanup and
Linux orphan snapshot cleanup apply the same conservative gate. An orphan
snapshot with content that cannot be proved recoverable remains on disk with
its metadata. Explicit `remove_worktree` calls retain their existing destructive
semantics for user-requested removal and failed creation rollback.

The implementation adapts the safety and reclaimed-reference code from
[xai-org/grok-build at 2bdd1d6](https://github.com/xai-org/grok-build/tree/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-fast-worktree/src/git),
licensed under Apache-2.0. It keeps Blade Runner's existing rebuild, n-shot,
process-liveness, and per-kind retention policies.
