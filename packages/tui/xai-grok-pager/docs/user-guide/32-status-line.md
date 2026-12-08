# Script status line

The optional status row appears below the composer in full and minimal mode.
It remains separate from copied transcripts. Configure it locally, then restart.
The default leaves the existing interface unchanged.

```toml
[ui.status_line]
type = "builtin"
items = ["cwd", "model", "context", "cost", "turn-timer", "session-name"]
padding = 1
```

Unavailable values are omitted. For a custom command:

```toml
[ui.status_line]
type = "command"
command = "python3 /absolute/path/status.py"
refresh_interval = 5
padding = 1
```

Blade Runner reads the command from trusted system, managed, and user disk
configuration. Project files, remote settings, campaign settings, and session
notifications cannot supply a command. Scripts run in the visible session's
local working directory. `$COLUMNS` gives the available width and `$LINES` is 1.
`BASH_ENV` and `ENV` are removed before execution. The row holds one line while
a command runs, so the first result cannot move the composer.

A command receives one newline-terminated JSON object on stdin. The object uses
`schema_version = 1` and snake_case fields: `cwd`, `session_id`, `session_name`,
`prompt_id`, `model`, `workspace`, `version`, `cost`, `context_window`, and
`trigger`. Unsupported metrics remain absent. The model includes `id` and
`display_name`. The context window includes available token counts and usage
percentages. `trigger` is `state` or `refresh_interval`. Read only the fields your
script needs; future versions may add fields. No credentials are added.

A command has ten seconds. Output is capped at 64 KiB; the row shows its first
line, clipped to the available width. Terminal control sequences are removed;
safe colors and links may remain. Stderr is drained and kept in debug logs.
Failures appear in the row. Source-session changes, width changes, and shutdown
cancel obsolete work and clean up the process group. Rapid state changes wait
at least 300 milliseconds between launches. Timer intervals clamp to 1–86,400
seconds. Use `type = "disabled"` to remove the row.
