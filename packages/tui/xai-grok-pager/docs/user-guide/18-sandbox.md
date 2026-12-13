# Sandbox Mode

Blade Runner has two independent sandbox controls. Both are off by default.

- **Command sandbox**: an opt-in macOS boundary around agent command subprocesses, with scoped approvals and an authenticated HTTP/HTTPS proxy.
- **Process profiles**: the existing `--sandbox <profile>` control, applied to the whole agent process. Their behavior is unchanged.

## Command Sandbox (macOS)

Enable it in your **user** `~/.bladerunner/config.toml` (or `$BLADERUNNER_HOME/config.toml`):

```toml
[sandbox]
commands = true
```

Or enable it for a launch:

```bash
BLADERUNNER_COMMAND_SANDBOX=1 bladerunner
```

The environment override accepts `1`, `true`, or `enforce`; `0`, `false`, or `off` disables it for new sessions. Invalid values are errors. Project and remote settings cannot enable it. A session that records this boundary keeps it on resume and fork even if the local default later changes; start a new session to change that choice.

This mode requires a working macOS Seatbelt backend. Unsupported hosts, failed policy checks, and failed proxy initialization refuse command execution. There is no fallback to an unwrapped command. Linux and Windows can continue to use the existing process profiles, but cannot enable this command mode.

### Boundary and approvals

The boundary covers Bash tool commands, agent terminal runners, their subprocesses, login/persistent shell setup, and trusted `.envrc` evaluation. Each session uses its registered workspace root, including child worktrees. Shell setup and `.envrc` cannot request wider access; a denied evaluator contributes no environment.

A child task must start inside its parent's workspace, unless Blade Runner allocates a separate worktree. The child's canonical start directory becomes its saved boundary. A model-supplied `cwd` outside that authority refuses startup. A resumed confined child refuses startup if its saved boundary no longer exists. Code restoration on resume is unavailable in command sandbox mode; resume without code restoration instead.

Commands can normally write to that workspace and permitted temporary directories. Read access excludes protected secrets, control endpoints, and configured deny paths. Product configuration, trust files, grant files, and the served repository's protected Git metadata stay protected after an approval. The mode also removes secret-like environment names and loader injection variables, including names matching `*KEY*`, `*SECRET*`, `*TOKEN*`, `*PASSWORD*`, `*CREDENTIAL*`, and `DYLD_*`.

Direct command network access is blocked, including loopback services, Unix sockets, and direct DNS transport. HTTP/HTTPS clients use a per-command proxy credential. Only approved public destinations can pass the proxy; an approval cannot expose local, private, or metadata endpoints. Programs that ignore the HTTP proxy or require another network protocol remain blocked.

A grantable denial presents the command, proposed access, and approval scope. Choices include this command, this session, this workspace, or all workspaces. Persistent approvals can last one hour or have no expiry. **Keep blocked** rejects once; **Never allow** persists a workspace or global rejection. Existing permission denies and hook rejections still win. YOLO does not authorize a new sandbox grant. If the client cannot show the required manual confirmation, the request stays blocked.

After an approved filesystem denial, Blade Runner can rerun the command **once**. Effects from its first attempt may already exist. An approved proxy request resumes that held request without rerunning the command. A cancelled command withdraws its pending request; an ended command loses its proxy credential. Background commands retain their own boundary until they exit. Filesystem permissions belong to that launched process and remain fixed until it exits. Owner teardown revokes proxy credentials and pending approvals; a transferred background task cannot obtain a new grant through its ended owner.

Configured Read/Edit deny rules remain below any broader grant. Scoped patterns can conservatively protect their whole literal parent directory. A rule with no safe scoped kernel representation, such as an unscoped `**/.env` permission rule, refuses this mode instead of exposing the denied files.

Before a command starts, read-denied regular files receive metadata-only hard-link verification. Every link must have a verified read-denied name. An unaccounted link, unreadable directory, or incomplete scan refuses the command. The scan inspects at most 65,536 entries and checks a 500 ms cooperative work budget between filesystem operations; this is not a timeout for an individual operating-system call. Large protected browser or transcript trees can therefore require a smaller verified state layout before this opt-in mode can run. Existing process profiles keep their previous behavior.

The host agent remains outside this command boundary: inference, MCP transports, in-process file tools, trusted hook executors, local status-line scripts, explicit human interactive terminals, and human editor handoffs keep their existing permission behavior. Trusted hooks are host automation and must be trusted separately. Existing process profiles can restrict those host operations independently.

### Persisted grants and revocation

Call and session grants stay in memory. Workspace and global decisions, including **Never allow**, use these files under `$BLADERUNNER_HOME` (default `~/.bladerunner`):

| Scope | File |
| --- | --- |
| Workspace | `sessions/<encoded-workspace>/sandbox_grants.toml` |
| Global | `sandbox_grants.toml` |

The workspace directory encodes the canonical served root. Check the row's `scope.root` before editing; a nested command cwd does not create a narrower workspace scope. Each `[[grant]]` row has an `id`, `subject`, `scope`, and `expires`; a persistent rejection has `decision = "deny"`.

To revoke a decision safely:

1. Stop the affected sessions and their background commands. For a global decision, stop every Blade Runner instance that can use that state directory.
2. Back up the file. Remove the complete matching `[[grant]]` row, keeping valid TOML and the file's existing owner and private permissions. Do not replace the file with a symlink or edit its `.lock` sidecar.
3. Restart or resume. The removed decision no longer applies; independent permission or policy denies still apply.

Changes and expiry are checked before later command policies and proxy authorization decisions. An already running process retains its installed filesystem policy, and an established connection is not a new authorization decision. Stop those commands to withdraw existing access. There is no separate grant management screen.

---

## Process Profile Quick Start

```bash
# Run with workspace sandbox (read everywhere, write to CWD + temp dirs + ~/.bladerunner/)
bladerunner --sandbox workspace

# Read-only mode (read everywhere, write only to ~/.bladerunner/ + temp dirs)
bladerunner --sandbox read-only

# Most restrictive profile (read CWD + system paths, write CWD + temp dirs + ~/.bladerunner/sessions/, no child network)
bladerunner --sandbox strict
```

---

## Built-in Profiles

| Profile               | FS Read            | FS Write                                       | Child Network | Use Case                          |
| --------------------- | ------------------ | ---------------------------------------------- | ------------- | --------------------------------- |
| `off` (default)       | Unrestricted       | Unrestricted                                   | Unrestricted  | No sandbox                        |
| `workspace`           | Everywhere         | CWD + `~/.bladerunner/` + `/tmp` + `/var/tmp`         | Allowed       | Normal development                |
| `devbox`              | Everywhere         | All top-level dirs except `/data`              | Allowed       | Disposable dev VMs                |
| `read-only`           | Everywhere         | `~/.bladerunner/` + `/tmp` + `/var/tmp`               | Blocked¹      | Exploration, code review          |
| `strict`              | CWD + system paths | CWD + `~/.bladerunner/sessions/` + `/tmp` + `/var/tmp` | Blocked¹      | Untrusted code                    |

¹ Child-network blocking is enforced on **Linux only** (via seccomp). On macOS it is a no-op — these profiles do not restrict child-process network there.

To block specific files (e.g. `.env` or credential paths) on top of a profile, define a [custom profile](#custom-profiles) with a `deny` list — it is kernel-enforced (read + write/rename) and supports glob patterns like `**/*.pem`.

### Profile Details

**workspace** -- The recommended profile for everyday development. The agent can read any file on the system (for understanding dependencies, system libraries, etc.) but can only write to the current working directory, `~/.bladerunner/`, and temp directories (`/tmp`, `/var/tmp`, plus the macOS temp dirs). Network access is allowed for tools like `web_search` and MCP servers.

**devbox** -- A reserved built-in profile for disposable development VMs. The agent can read everywhere and write to every top-level directory except `/data` and the virtual filesystems (`/proc`, `/sys`, `/dev`), including the home directory. Network access is allowed. `--sandbox devbox` runs the built-in profile, which shadows any `[profiles.devbox]` you define in `sandbox.toml`.

**read-only** -- Use when you want the agent to analyze code without modifying your project files. The agent can read everything but can only write to `~/.bladerunner/` (needed for session persistence) and temp directories. Child-process network access is blocked on Linux (no-op on macOS).

**strict** -- The most restrictive profile, for reviewing untrusted code. The agent can only read files within the current working directory and essential system paths. Writes are limited to CWD, `~/.bladerunner/sessions/`, and temp directories. The rest of `~/.bladerunner/` (config, hooks, auth, permission state) is read-only, so changes to it, including ones the agent itself makes, do not persist during a strict session. Child-process network access is blocked on Linux (no-op on macOS).

### Direct global hook write protection

Under `workspace`, `read-only`, and `strict` (and custom profiles that extend those bases), the Bladerunner state directory remains writable for session/runtime files, but the kernel **write-denies** the Bladerunner-owned direct disk paths used as user-global hook sources (they stay readable):

- `~/.bladerunner/hooks/` (hook directory)
- `~/.bladerunner/hooks-paths` (registry file; not loaded as hook JSON — only its absolute targets are)
- Absolute targets listed in `hooks-paths` (relative lines are ignored; missing targets refuse sandbox start)

On first launch under these profiles, Bladerunner creates a real empty `hooks/` directory and empty `hooks-paths` file when they are missing (never symlinks or wrong types). Claude/Cursor global settings are **not** covered by this write-deny; discovery of those vendors remains separately gated by compatibility settings.

A symlinked `$BLADERUNNER_HOME` or a `hooks-paths` entry with a symlink component is refused at sandbox start (prevents retargeting). Existing parent directories of protected paths are pinned so they cannot be renamed out from under the deny (siblings remain writable). On Linux, nested user namespaces are disabled inside bubblewrap so mount binds cannot be rearranged. Project hooks remain gated by folder trust. The `devbox` profile does not apply this protection (disposable VMs). Profiles that require it refuse to start if the kernel policy cannot be applied (including Linux without verified read-only mounts).

---

## Custom Profiles

Create custom sandbox profiles in `~/.bladerunner/sandbox.toml` (global) or `.bladerunner/sandbox.toml` (per-project):

```toml
[profiles.project]
# Start from a built-in profile, then add overrides
extends = "workspace"
restrict_network = true

# Paths the agent can read but NOT write/delete
read_only = ["/data"]

# Additional writable paths
read_write = ["/tmp/scratch"]

# Paths or globs to kernel-deny (read + write/rename, enforced; see notes below)
deny = ["/data/shared-secrets", "**/.env", "**/*.pem"]
```

Use the custom profile:

```bash
bladerunner --sandbox project
```

A custom profile can't reuse a built-in name. `--sandbox devbox` always runs the built-in `devbox` profile, shadowing any `[profiles.devbox]` you define.

If the user and project files define the same custom profile differently, Bladerunner uses the user profile and shows a startup warning. Run `/doctor` to see both file locations and how to resolve the conflict. Identical definitions do not produce a warning.

### Custom Profile Fields

| Field              | Type     | Description                                          |
| ------------------ | -------- | ---------------------------------------------------- |
| `extends`          | String   | Base built-in profile to inherit from (`workspace`, `devbox`, `read-only`, `strict`). Defaults to `workspace` when omitted |
| `restrict_network` | Boolean  | Block network access for child processes             |
| `read_only`        | String[] | Additional read-only paths                           |
| `read_write`       | String[] | Additional read-write paths                          |
| `deny`             | String[] | Paths or globs to kernel-deny (read + write/rename; see notes). An entry with `*`, `?`, or `[` is a glob |

> **Note on `read_only` / `read_write`:** These are **literal directory grants**,
> not globs. A trailing `/**` (or `/*`) is treated as the parent directory, so
> `…/cache/**` grants `…/cache` (and a bare `/**` grants `/`). Any entry that
> still contains `*`, `?`, or `[` after that (e.g. `/home/**/cache`, or a
> directory literally named `dir[1]`) is skipped with a warning — list the
> concrete directories you need, or put globs under `deny`. Entries with
> leading or trailing whitespace are also skipped with a warning: whitespace
> is significant in literal paths, so fix the entry rather than relying on
> trimming.

> **Note on `deny`:** A non-empty `deny` list is **kernel-enforced**. Denied paths
> are **read-denied and write/rename-denied** via Seatbelt on macOS and a bwrap
> bind-over on Linux, so a denied path can neither be read (via `bash`, `grep`, or
> subagents) nor relocated out of the deny set and read elsewhere (the
> `mv secret x && cat x` bypass is closed). On **Linux**, read-deny requires
> `bubblewrap`: if it is missing (or any single deny path can't be bound), Bladerunner
> refuses to start rather than run with denied paths exposed (`devbox`, which only
> write-denies `/data`, still falls back to Landlock). Writes to paths **not** in
> `deny` are controlled by what you grant in `read_write`.

> **Globs in `deny`:** An entry is a **glob** if it contains `*`, `?`, or `[`.
> Those characters **always** mean glob — to deny a literal file whose name
> contains them, name a parent directory instead. The supported, gitignore-style
> subset is:
>
> - `*` — any run of characters within one path segment (stops at `/`)
> - `?` — exactly one character within a segment
> - `**` — spans directories (as a whole path segment, e.g. `**/`, `a/**`); `**/`
>   also matches zero directories, so `**/.env` matches `.env` and `sub/.env`
> - `[abc]` / `[a-z]` — character classes; a leading `!` **or** `^` negates
>   (`[!a]` and `[^a]` both mean "not `a`")
>
> Brace alternation (`{a,b}`), backslash-escapes, empty path segments (a
> doubled `//` or a trailing `/`), `.` or `..` segments, and the unusual class
> forms `[]…]` (literal `]` first) and POSIX `[[:…:]]` are **not** supported,
> so the two platforms
> can never interpret a glob differently. A glob using an unsupported
> metacharacter, or one that is malformed, makes Bladerunner **refuse to start** (fail
> closed) on **both** platforms — write `*.pem` and `*.key` as separate entries
> rather than `*.{pem,key}`.
>
> Relative globs are anchored at the workspace; absolute globs (e.g.
> `/home/**/.ssh`) at their literal prefix. Non-glob entries keep exact-path
> matching. A relative glob matches **only inside the workspace**. To deny
> files elsewhere, write the entry as an absolute path. Enforcement otherwise
> differs by platform:
>
> - **macOS is airtight:** each glob becomes a Seatbelt regex applied at runtime,
>   so matching files are denied **even if created after Bladerunner starts**.
> - **Linux is best-effort:** a mount namespace can't glob at runtime, so each
>   glob is expanded to the files that **exist at launch** and those are bound
>   over. Files created **later** that match a glob are **not** covered — name
>   exact paths for anything that must be airtight on Linux. A matched symlink
>   is masked together with its resolved target. A glob that matches too many
>   files, or whose tree is too deep or broad to scan, makes Bladerunner **refuse to
>   start** rather than under-enforce; the error names the globs and the
>   directory where the scan stopped. The launch scan starts at each glob's
>   literal prefix and includes gitignored and hidden files, so on very large
>   workspaces prefer anchored globs (`certs/**/*.pem` scans only `certs/`)
>   over bare `**` patterns.

---

## How Process Profiles Work

A process profile is applied to the **entire bladerunner process** at startup using kernel primitives. This means all tool operations are covered:

- `read_file`, `search_replace`, `list_dir` -- restricted by Landlock/Seatbelt in-process
- `bash` commands, `grep` (rg) -- child processes inherit FS restrictions automatically
- Network -- on Linux, child processes can be blocked via seccomp; on macOS this is a no-op

When a non-`off` sandbox profile is **requested** (CLI, `GROK_SANDBOX`, config, or a managed requirement):

- The agent runs **in-process**, not through the shared leader, so tool calls stay in this process when the profile is enforced. If leader mode would otherwise have been on, a one-line note at startup says so
- Profiles that require custom policy or global hook write protection refuse startup when those protections cannot be enforced. Other application failures can warn and continue without enforcement (see [Platform Support](#platform-support)); leader delegation remains disabled
- `bladerunner workspace start`, `restart`, and `resume` are unavailable; `pause`, `stop`, and `status` still work

Disable the profile at the source that selected it to use the refused commands.

The sandbox is **irreversible** once applied. The agent cannot relax restrictions at runtime.

---

## Resuming Sessions

The profile a session was started with is saved with the session and is **fixed
for the life of the session**. When you resume it (`bladerunner --resume <id>`,
`bladerunner --continue`, or `bladerunner -r`), Bladerunner restores that same profile automatically —
so a session started with `--sandbox workspace` won't silently come back under a
stricter default and break commands that previously worked.

Resuming will **not** change a session's sandbox:

- Omitting `--sandbox` on resume uses the session's saved profile.
- Passing `--sandbox <profile>` that **matches** the saved profile is allowed.
- Passing `--sandbox <profile>` that **differs** from the saved profile is
  **refused with an error** — changing a resumed session's sandbox is a safety
  footgun (it could widen access the session was meant to be confined to, or
  break a session that relied on broader access). Start a new session to use a
  different profile.

Profile resolution order for a **new** session:

1. An explicit `--sandbox <profile>` flag or `GROK_SANDBOX` environment variable
2. The `[sandbox] profile` in your config
3. `off` (no sandbox)

---

## Platform Support

| Platform | Mechanism | Minimum Version        |
| -------- | --------- | ---------------------- |
| Linux    | Landlock  | Kernel 5.13 or later   |
| macOS    | Seatbelt  | macOS (all versions)   |

For process profiles, enforcement failures log a warning. Custom profiles and profiles that require global hook write protection refuse startup if those protections cannot be applied. On Linux, a required read-deny or hook write-deny also refuses startup when `bubblewrap` or its verified mounts are unavailable. Other profile failures can continue without enforcement. The separate command sandbox always refuses an unenforced launch.

---

## Network Restrictions

On Linux, profiles with `restrict_network` block network access in **child processes** (bash commands, scripts) via seccomp. On macOS, network blocking is a no-op. Built-in tools that make HTTP requests in-process (web search, LLM API calls) are never affected -- the agent needs network access to function.

In practice, on Linux this means:

- `web_search`, `web_fetch`, and the LLM API always have network access
- `bash` commands like `curl`, `wget`, and `npm install` are blocked when `restrict_network` is enabled

---

## Shell Environment Policy

The sandbox controls which files and network a subprocess can reach. The top-level `[shell_environment_policy]` table controls which environment variables it inherits, so a tool command the model runs cannot read a secret that happens to sit in your shell environment.

```toml
[shell_environment_policy]
inherit = "core"                 # all (default) | core | none
ignore_default_excludes = false  # also drop *KEY* / *SECRET* / *TOKEN*
exclude = ["ACME_*", "CI_*"]     # drop these names
include_only = ["PATH", "HOME"]  # if set, keep only these names
set = { MY_FLAG = "1" }          # force these values
```

Bladerunner builds the child environment in order: it starts from `inherit` (`all` keeps everything, `core` keeps a small platform set such as `PATH` and `HOME`, `none` starts empty); drops the built-in secret patterns `*KEY*`, `*SECRET*`, and `*TOKEN*` unless `ignore_default_excludes = true`; drops any `exclude` matches; applies `set`; and, when `include_only` is non-empty, keeps only the matching names. Patterns are case-insensitive globs (`*`, `?`).

For process profiles alone, the default (`inherit = "all"`, `ignore_default_excludes = true`) leaves the environment untouched. The opt-in command sandbox additionally applies its mandatory secret and loader-variable exclusions. On the non-persistent backend the policy also filters variables captured from your login shell, so an `.rc` file export cannot slip a secret past `exclude` or `include_only`. With command mode off, the persistent shell applies this configurable policy to its base environment, but `.rc` exports replayed from its snapshot are not re-filtered. With command mode on, mandatory exclusions also cover the restored snapshot. Enforcement covers the bash tool and terminals on macOS, Linux, and Windows.

---

## Event Logging

Sandbox events are logged to `~/.bladerunner/sessions/sandbox-events.jsonl` for debugging. Events include:

- Profile applied (which profile, timestamp)
- Violations (attempted access to denied paths)

---

## When to Use Sandbox Mode

**Use `workspace` when:**

- Working on your own projects and you want basic write protection
- Running in shared environments where you want to limit the scope of changes

**Define a custom profile with a `deny` list when:**

- You need to block specific files (e.g. `.env` or credential paths) on top of a base profile
- You need kernel enforcement that covers `bash`, `grep`, and subagents — not just the `read_file` tool

**Use `read-only` when:**

- Reviewing code you do not trust
- Exploring a codebase without risk of accidental modification
- Running code analysis or audits

**Use `strict` when:**

- Analyzing untrusted or third-party code
- Running in security-sensitive environments
- You want maximum isolation

**Skip sandbox when:**

- The agent needs to install dependencies (`npm install`, `pip install`)
- The agent needs to modify files outside the working directory
- You are working in a trusted environment and want maximum flexibility

---

## Trade-offs

| Aspect      | Without Sandbox            | With Sandbox                    |
| ----------- | -------------------------- | ------------------------------- |
| Safety      | Agent has full system access | Agent restricted to profile rules |
| Capability  | Can do anything            | Limited by profile              |
| Performance | No overhead                | Negligible overhead             |
| Recovery    | Must trust the agent       | Kernel enforces boundaries      |

The sandbox enforces limits at the OS level -- through Landlock or a mount namespace on Linux, and Seatbelt on macOS -- not a separate VM.
