# Slash Commands

Type `/` in the prompt to open the command menu. It fuzzy-matches as you type, and picking a command runs it immediately.

Commands come from two places: **shell builtins**, handled by the agent backend (xai-grok-shell), and **pager builtins**, handled by the pager frontend (xai-grok-pager). Both show up in the same menu, and any enabled skill with `user-invocable: true` appears there too. If a skill reuses a built-in name such as `login`, the built-in keeps `/login` and the skill stays available as `/plugin-name:login` — the menu badges both so the collision is visible.

Every command below lists its aliases where it has them. A few commands only appear when a feature or session state enables them; those cases are called out inline. The menu is also filtered by render mode — see [`/minimal` and `/fullscreen`](#minimal-and-fullscreen).

## Where to find grouped commands

Type `/` to see the main commands. Type part of a shortcut to find it directly.
For example, `/compact` compresses the conversation. To change the spacing
between messages, use **Settings → Appearance → Compact mode** or type `/compact-mode`.

| Open | Choose | Direct shortcuts |
|---|---|---|
| `/settings` → Appearance | Compact mode, Show timestamps, Timeline sidebar, Vim scrollback navigation | `/compact-mode`, `/timestamps`, `/timeline`, `/vim-mode` |
| `/settings` → Editor & Input | Multiline | `/multiline`, `/ml` |
| `/settings` → Advanced | Import Claude settings | `/import-claude` |
| `/help` | How-to Guides or Tutorial | `/docs`, `/tutorial` |
| `/plugins` | Marketplace or Hooks | `/marketplace`, `/hooks` |
| `/agents` | Personas | `/personas` |
| `/model` | Model shortlist | `/scoped-models` |
| `/sovereign` | `tailnet` to list network machines | `/tailnet` |

---

## Session Management

### `/progress`

Open the latest agent progress report in fullscreen. Click the corner bar to
open the same window. Drag its title bar or use the arrow keys to move it.
Press Esc to minimize or `x` to hide it. The job continues in either case.
Choose **Settings → Agent & Approval → Intelligent progress bars** to change
when the agent reports progress. This setting leaves built-in indicators alone.

### `/computer-use [on|off|status|install]`

Toggle browser and desktop control through [Cua Driver](https://cua.ai/docs/cua-driver/quickstart).
Alias: `/cua`. No startup flag or manual MCP configuration is needed.

Install Cua Driver once, then run `/computer-use` to enable it. The command finds
`cua-driver` on PATH or in its standard installation directory and saves the
`computer-use` MCP definition. Your on/off preference carries across sessions.
If the driver is missing, the message has a "Click here to install it" link.
The link runs `/computer-use install` in the same session. That command runs the
official driver installer from `cua.ai` without prompts, then turns computer use
on. The installer puts `cua-driver` in `~/.local/bin` and does not edit your shell
profile. Automatic installation is not available on Windows.
`/computer-use off` disconnects that server and removes its tools from the session.
Normal tool approval rules and organization MCP policies still apply.

On macOS, Bladerunner starts a private embedded Cua daemon and MCP proxy as direct
children. The daemon supplies the agent cursor overlay. A dedicated lifetime pipe
makes it shut down when Bladerunner exits, including a forced kill.
`/computer-use off` closes the connection and stops its daemon too.
Accessibility and Screen Recording belong to the host app, usually Terminal or
iTerm. Grant those permissions to that app in System Settings, then restart
Bladerunner. This mode does not launch the standalone CuaDriver app.
When launched from an IDE or another app, that app may own the permissions instead.
The first native screenshot may also show macOS's direct-capture consent dialog
for the host app. The integration permits that native dialog; macOS still enforces
the permission decision.

### `/n-shot <N> <prompt>`

Fork this session into N shots (1-10) that each work on the same prompt in their
own git worktree. `/n-shot N` can go anywhere in the message: Bladerunner removes it
and every shot runs the rest as if you had typed it there. So slash commands work
inside the shots:

```
/n-shot 3 fix the flaky login test
/goal make the parser handle nested quotes /n-shot 2 keep the diff small
/n-shot 4 /loop 10m check CI and fix what fails
```

Each shot is a full session forked from this one (like `/fork --worktree`), with
this conversation's history. The view stays on this session, which shows the run
as one live line (`n-shot-1 … [shot-1 settled · shot-2 goal active]`) and opens a
side-by-side view with one column per shot: its status and the tail of its
transcript. Use `←`/`→` to move between columns, `Enter` to switch into a shot's
session (to answer its questions or steer it), and `Esc` to close the view. `/shots`
or a click on the run's line reopens it. On the dashboard, the shots are nested under
this session. Each shot's status bar shows `↑ n-shot-1 · shot 2 of 4`; click it to go
back to this session with the view open on that shot. A resumed session reads its
runs back from disk, and loads their shot sessions when you open the view.

A shot is settled when its turn has ended, it has no active `/goal`, and it has no
scheduled `/loop`. A paused, blocked, or finished goal counts as settled. When every
shot has settled, this session gets a prompt to compare them: the strengths, risks,
and a recommendation. Then tell it what to keep, for example "take shot 2" or "use
shot 1 but port the retry logic from shot 3". It applies the result to your working
tree. The shot sessions and worktrees stay until you remove them.

Each run is logged under this session's directory in `n-shot/<label>/`:
`shots.json` lists every shot (label, session id, worktree, status), `report.md` has
each shot's final message, and `decisions.jsonl` gets one line when the agent
records which shot was used, or that shots were combined (`single`, `hybrid` or
`none`, with the shots and a rationale). Each shot session has an `n_shot.json` that
links back to the run.

The agent can also start an n-shot run itself with its `n_shot` tool, with a
different prompt or model for each shot. In the TUI those shots are sessions too:
they fork as soon as the agent's turn ends, and a shot with its own model switches
to it before its first prompt. Headless mode and other ACP clients cannot host
session shots, so there the tool runs the shots as background subagents, logged in
`workflows/<run id>/scratch/` with the same files; each shot's
`subagents/<id>/meta.json` carries `workflow_run_id`. Subagent shots need
background workflows, which are on by default (`[workflows] enabled`).

### JavaScript workflows

Use `/create-workflow` with a description to have the agent draft a reusable
workflow. You can also save this example as `.bladerunner/workflows/trace-change.js`
in a trusted project. The embedded JavaScript engine requires no Node installation.

```js
/**
 * ---
 * name: trace-change
 * description: Locate callers and tests for a change
 * phase: Inspect -- Find file references
 * ---
 */
export default async function traceChange(args) {
    const subject = args?.query ?? "the current diff";
    const notes = await Promise.all(["callers", "tests"].map(area =>
        host.agent(`Find ${area} for ${subject}. Include file paths.`, {
            label: `Inspect/${area}`,
            readonly: true
        }).wait()
    ));
    return notes.map(note => `${note.status}: ${note.text}`).join("\n\n");
}
```

Run `/trace-change parser` or `/workflow trace-change {"query":"parser"}`.
Use the second form if a skill or command already has that name. No input
passes `null`. Text sets both `args.query` and `args.objective`. A JSON object
passes through unchanged. To cap the number of agent calls, put the budget
before the input, as in `/trace-change --agent-budget 8 parser`.

The module can use standard JavaScript and `host.agent`. It cannot import
modules, open files, run commands or use the network directly. Set
`readonly: true` to restrict a child to inspection. The optional `model`
selects a provider model. Pass a JSON Schema as `schema` to get a validated
`structured` result. Each reply includes `text` and a `status` of `completed`,
`failed` or `cancelled`. The host starts independent requests together and
waits for the batch before the module continues.

Use `/workflow list` to see saved workflows and skipped files. Check this
session with `/workflow runs` or watch runs in fullscreen with `/workflows`.
To raise the cap on a budget-limited run, use
`/workflow resume <name> --agent-budget 256`. Use `/workflow pause <name>`,
`/workflow resume <name>` or `/workflow stop <name>` to control one. A resume
uses the original source and replays completed agent calls. Run edited
source as a new workflow. The `workflow` tool accepts inline source, a
registered name or a file path. Its `validate_only` option simulates one
path without starting agents. Its default budget is 128 agent calls.

### `/new`

Start a fresh session and clear the current conversation. Alias: `/clear`.

### `/resume`

Open the session picker to reload a previous session from disk.

### `/dashboard`

Open the [Agent Dashboard](23-dashboard.md): live roster of top-level sessions in this pager (peek, reply, dispatch, pin, rename, stop, attach). Aliases: `/agents-dashboard`, `/sessions`.

Use `/agents` to manage agent definitions and personas. The dashboard is hidden in minimal mode. Disable it with `GROK_AGENT_DASHBOARD=0` or `[dashboard].enabled = false`.

### `/compact [context]`

Compress conversation history to reclaim context-window space. Pass a note to tell Bladerunner what to keep:

```
/compact
/compact keep the auth implementation details
```

Bladerunner also auto-compacts once the context window hits 85% (tune it with `[session] auto_compact_threshold_percent`).

### `/context`

Show how the context window is being used: a category breakdown (system prompt, messages, reasoning and overhead, free space) plus informational rows for tool definitions, the skills listing, and MCP server announcements with their estimated token cost.

### `/session-info`

Show session details — auth method, model, turn count, and context usage. Aliases: `/status`, `/info`.

### `/fork`

Branch the current session into a new agent, keeping history up to this point.

### `/rewind` (alias: `/undo`)

Roll the conversation back to an earlier turn and discard everything after it. `/undo` is the same command.

### `/edit-prompt`

In full or minimal mode, open an external editor for an empty composer. Bladerunner resolves `$VISUAL`, then `$EDITOR`, then `vi`; command values may include quoted arguments. Saving replaces the draft without sending it, and saving an empty file clears it. Use `Alt+E` on the full-screen composer or `Ctrl+G` in minimal mode to edit an existing draft.

```
/edit-prompt
```

To edit an **existing** draft when a terminal or multiplexer reserves `Ctrl+G`, open the command palette and select **Edit Prompt in External Editor**. That direct route preserves existing text and attachment chips. Keep each attachment marker in the editor; removing one keeps the original draft. Typing `/edit-prompt` into the composer necessarily replaces that input, so it starts from an empty draft.

### `/copy`

Copy the most recent response to the clipboard. Pass a number to copy the Nth-latest response instead, or a file path to write the text to a file rather than the clipboard (handy over SSH, where the local clipboard is often unreachable).

```
/copy
/copy 2
/copy out.txt
/copy 2 ~/exports/last-reply.md
```

Every copy is also written to a backup file — `~/.bladerunner/last-copy.txt` by default, or `GROK_COPY_FILE` if set. Confirmed copies toast briefly (e.g. `Copied!`). Unverified OSC 52 deliveries and clipboard-unreachable fallbacks name the backup path so you can recover the text.

### `/export`

Export the conversation to a file or the clipboard.

### `/quit`

Quit the application. Alias: `/exit`.

### `/home`

Leave the current session and return to the welcome screen. Alias: `/welcome`.

### `/delete`

Delete the current session's history. Confirms first. Stops any running turn, background tasks, and subagents before wiping history. Returns to the welcome screen, or to the dashboard when you opened the session from the dashboard.

To delete a session you are not in, open `/resume` or the welcome session list and press `d` then `y`. On the dashboard, press `Ctrl+X` twice or click `[✗]`.

### `/rename`

Rename the current session. Alias: `/title`.

```
/rename new session title
/rename --auto
```

`--auto` unpins a manual title and lets auto-titling resume. It applies to Build sessions only — chat conversations have no local auto-titler. It must be the only argument (`/rename --auto Something` is an error). A session cannot be named `--auto` via this command; use the dashboard rename editor (`Ctrl+R`) for that pathological case.

---

## Model and Mode

### `/model <name>`

Switch models. Accepts a model ID or display name (case-insensitive), and for reasoning models you can add an effort level as a second argument. Alias: `/m`.

```
/model grok-build
/model Bladerunner
/model Reasoning X high
```

A normal switch keeps the portable transcript (user messages, visible assistant answers, and local tool results). Provider-specific reasoning signatures and native backend-tool continuation state are replayed only to the model that produced them. If a provider still rejects stale continuation state, Bladerunner automatically retries once with the portable transcript and shows that recovery in the retry status.

You do not need to compact before every switch. Before the next model call, Bladerunner checks the transcript against the target model's context window and can auto-compact when required. When the existing context is already about 85% of the target window, the TUI adds a capacity warning; run `/compact <what to preserve>` first only when you want to guide the summary yourself.

### `/model --shortlist`

Choose the models to cycle through with **Alt+]** and **Alt+[**. You can still
select any model with `/model` or Ctrl+M. Blade Runner saves the list in
`[models].enabled_models`. The shortcuts `/scoped-models`, `/scoped`,
`/scope-models` and `/enabled-models` accept the same arguments.

```
/model --shortlist list
/model --shortlist add grok-*
/model --shortlist remove grok-*
/model --shortlist set grok-4.5 openrouter/anthropic/*
/model --shortlist clear
```

See [Models, Providers, Scoped Selection](29-models-providers-and-scoped-selection.md).

### `/effort <level>`

Set reasoning effort on the **current** model without reselecting it. Levels are `low`, `medium`, `high`, and `xhigh`, and it only applies when the active model supports reasoning effort.

```
/effort high
```

### `/always-approve` and `/auto`

Both are real toggles for the permission mode: they stay in the menu, and running the mode you're already in turns it back off.

| Command | When off | When already on |
|---|---|---|
| `/always-approve` | Skip all permission prompts | Back to ask |
| `/auto` | Classifier approves safe tools (dangerous ones may still prompt) | Back to ask |

Running one while the other is active switches modes — for example, `/auto` while always-approve is on switches to auto. `/auto` only appears when the auto permission-mode feature is enabled. You can also change mode with `Shift+Tab` (cycles Normal / Plan / Always-approve), `Ctrl+O`, or `/settings`.

### `/multiline`

Toggle multiline input. When it's on, `Enter` inserts a newline and `Shift+Enter` (or `Alt+Enter`) sends the message. Mid-turn, a bare `Enter` on an empty composer still force-sends the top queued follow-up. Alias: `/ml`.

### `/history`

Open prompt-history search: fuzzy-search this session's prompts newest-first, then press `Enter` or `Tab` to drop a match back into the prompt.

For quick recall, press `↑` on an empty prompt instead. The panel opens with your most recent prompt already filled in; `↑`/`↓` step through entries (each lands in the input), `↓` past the newest entry closes the panel, and typing edits the recalled prompt in place.

### `/compact-mode`

Toggle compact display — less padding and tighter spacing for denser output.

### `/vim-mode`

Toggle vim-style scrollback keys (`j`/`k`, `h`/`l`, `g`/`G`, `y`/`Y`, and so on). With it off (the default), a bare letter or `Shift+letter` in the scrollback just focuses the prompt and types the character. The setting persists to `[ui] vim_mode`.

### `/minimal` and `/fullscreen`

Switch the current session in place to the other render mode. `/minimal` (offered while you're in fullscreen) switches to the experimental scrollback-native mode; `/fullscreen` (offered while you're in minimal; alias `/full`) switches back to standard fullscreen mode. Both keep the running session, requests, drafts, and attachments. Full-screen browsers pause in minimal mode and return with their drafts and focus. The switch applies to this session only and leaves `config.toml` unchanged. The `--minimal` / `--fullscreen` CLI flags are session-scoped the same way. To make plain `bladerunner` open in a given mode by default, use `/settings` → **Default screen mode** or set `[ui] screen_mode`.

A handful of commands only work in one of the two modes, because the surface they drive doesn't exist in the other: `/find`, `/jump`, `/timeline`, `/theme`, `/tutorial`, and `/dashboard` are fullscreen-only, while `/expand` is minimal-only. Those are hidden from the command menu and the palette in the mode they can't run in. If you type one out anyway, Bladerunner says why — and points you at whichever is actually useful. When the other mode is the only way to get it, that's the mode switch: `/theme isn't available in minimal mode (minimal renders with your terminal's own palette). Run /fullscreen to switch this session.` When this mode already does the job another way, it names that instead: `/expand isn't available in fullscreen mode — press Tab to focus the scrollback, then → on the block.` Everything else works in both. Note that `--no-alt-screen` still counts as fullscreen here, so it keeps the fullscreen-only commands.

### `/live`

Start or stop an **experimental** full-duplex Codex voice conversation. Press Space to mute and Esc or Ctrl+C to stop, or click the mute/stop controls in the Live footer. The Live assistant can delegate coding work to the current agent and speak the result. It requires `bladerunner login --openai`, regardless of the current coding model. See [OpenAI Codex — Experimental Live voice](28-openai-codex.md#experimental-live-voice).

### `/plan`

Enter plan mode.

```
/plan [description]
```

### `/view-plan`

Open a preview of the current saved plan. Aliases: `/show-plan`, `/plan-view`.

---

## Memory

`/flush`, `/dream`, and `/memory` require memory to be enabled (`--experimental-memory` or `GROK_MEMORY=1`); `/memory` also needs a configured memory backend. `/remember` is always available.

### `/memory`

Browse, view, and manage saved memories. Pass `on` or `off` to enable or disable memory. Alias: `/mem`.

```
/memory
/memory off
```

### `/flush`

Save the current session's knowledge to memory right now, triggering an LLM summary of the most important content. Reach for it before compaction, or any time you want to lock in context.

### `/dream`

Run memory consolidation — merge session logs into organized topics.

### `/remember`

Save a note to memory immediately, without waiting for an automatic summary.

```
/remember the staging deploy uses the eu-west cluster
```

---

## Hooks and Plugins

`/hooks`, `/plugins`, `/marketplace`, and `/skills` all open the same extensions modal, each on its own tab.

### `/hooks`

Open the extensions modal on the Hooks tab, where you can view loaded hooks, add or remove custom ones, and toggle them individually. The modal does not grant project trust — see [10-hooks.md](10-hooks.md) for the trust model.

The shell also advertises individual `/hooks-list`, `/hooks-trust`, `/hooks-add`, `/hooks-remove`, and `/hooks-untrust` commands; in the pager these are folded into the `/hooks` modal.

### `/hooks mute` / `/hooks unmute`

Hooks run silently by default and can still block tool calls. Use `/hooks unmute` to show `[hooks: N]` badges, stop-hook summaries, and messages for new hook runs. Use `/hooks mute` to hide them again. Both commands save your choice as `[ui] hooks_muted` for future sessions. You can also toggle **Mute hooks** in `/settings`.

### `/plugins`

Open the extensions modal on the Plugins tab to view installed plugins, install new ones from the marketplace, and manage trust.

The shell additionally supports subcommands (`/plugins list`, `/plugins install <source>`, `/plugins uninstall <name>`, `/plugins update`, `/plugins reload`). In the pager, the modal does the same work visually.

### `/marketplace`

Open the extensions modal on the Marketplace tab to browse and install plugins.

### `/skills`

Open the extensions modal on the Skills tab to view installed skills.

---

## Scheduling

### `/loop [interval] <prompt>`

Run a prompt on a recurring interval. Give the interval as `30m`, `1 hour`, or `every 2 days`; leave it out and Bladerunner will ask.

```
/loop 30m check deploy status
/loop check deploy status every hour
```

Intervals are `Ns` (seconds, minimum 60), `Nm` (minutes), `Nh` (hours), or `Nd` (days); anything under 60 seconds is raised to the minimum. Recurring tasks expire after 7 days, and you can cancel one with `scheduler_delete` using the job ID reported when the loop is created.

---

## Goals

### `/goal`

Set, manage, or check an autonomous goal. Bladerunner works across rounds and only marks the goal complete after an independent evidence review confirms the claim; if that review can't reproduce the result or has no usable evidence, the goal stays active or pauses with concrete gaps.

```
/goal Migrate the auth module to the new API
/goal status
/goal pause
/goal resume
/goal clear
```

Arguments are `<objective> [--budget <tokens>]`, or one of `status`, `pause`, `resume`, `clear`. `/goal` appears when goal mode is enabled for the session.

---

## Other

### `/theme`

Switch the color theme. Alias: `/t`.

### `/btw`

A standalone `/btw` token can appear inside a message: `explain this /btw why is it slow` asks the whole message as a side question. Paths and URLs do not trigger it. Attached images travel with the side question and stay separate from the main prompt queue.

Send an aside to the agent without interrupting the current task. In minimal mode (`--minimal`), the answer shows up in a dismissible panel above the prompt: `Esc` dismisses it, a finished answer is saved into native scrollback, and a late reply to an already-dismissed panel is dropped. The side question and its answer aren't part of the main turn.

```
/btw also check the error handling
```

### `/subtask <task>`

Hand a task to a subagent. The agent starts one subagent in the background with your task and the context it needs, then frees up right away so you can keep working. When the subagent finishes, the agent summarizes the result. The subagent's work stays out of the main conversation's context.

```
/subtask find every caller of parse_config and list them by file
```

### `/mcps`

Open the MCP servers management modal.

### `/doctor`

Check the current session for terminal, clipboard, color, input, notification, and sandbox issues. Doctor shows what it found and how to resolve each issue. Run `/doctor fix` to list available automatic fixes; other findings include manual steps. `/terminal-setup`, `/terminal-check`, and `/terminal-info` remain aliases.

### `/docs`

Browse the built-in How-to Guides or jump straight to a guide by title. Aliases: `/howto`, `/guides`.

```
/docs
/docs Getting Started
```

- Bare `/docs` (or `/docs how-to`) opens the How-to Guides picker.
- `/docs <title>` opens a specific guide by case-insensitive title match.

### `/tutorial`

Open the onboarding tutorial: a short list of topics (your first prompt, attaching context, navigation, slash commands, worktrees, plan mode, customization, switching from another agent tool) — each a ~30-second read, with `→` flowing straight to the next topic. Nothing auto-shows — this command (or the command palette) is the way in.

```
/tutorial
```

Aliases: `/tour`, `/onboarding`

### `/import-claude`

Open the Claude import modal to bring over `~/.claude` settings: permissions, environment variables, MCP servers, hooks, and paths.

---

## Agents and Personas

### `/agents`

Open the agents modal to view and manage agent definitions, set the default, and switch the active one. You can also type `/config-agents`.

Use the [Agent Dashboard](23-dashboard.md) to switch between live sessions.

### `/personas`

Create, edit, and delete personas. A subagent can apply a persona to shape how it behaves.

---

## Authentication and providers

### `/login`

Log in or re-authenticate without leaving the session. A provider is required;
bare `/login` is rejected.

```text
/login grok            # xAI / Grok OAuth (also: xai)
/login codex           # ChatGPT Codex OAuth (also: openai, openai-codex, chatgpt)
```

On Bladerunner, first launch does **not** force xAI OAuth. Choose Grok or Codex
from the welcome screen, or use one of the explicit commands above. See
[Authentication](02-authentication.md) and [OpenAI Codex](28-openai-codex.md).

### `/logout`

Log out and return to the login screen. Use `--openai` for Codex or `--all` for all stored OAuth sessions. Environment-based API keys are unaffected.

### `/usage`

Open context-window and session token usage. Alias: `/cost`.

```text
/usage
```

These measurements work across OpenAI Codex and Palantir AIP models. The session view stays available without a provider billing account.

### `/web-search`

Show or change the web search provider in a pop-up. The choice is saved to
`[web_search] provider` in `config.toml` and applies to running sessions at
their next message (not when the run uses `--web-search`).

```text
/web-search                      # show provider and where each key comes from
/web-search auto                 # Codex native search on Codex models, off otherwise
/web-search off                  # no web search
/web-search exa                  # use Exa (key from auth.json or EXA_API_KEY)
/web-search perplexity <key>     # save the key and use Perplexity
/web-search exa clear            # remove the saved Exa key
```

Exa and Perplexity are used only after you select them here or pass
`--web-search`; a key in the environment alone does not switch providers.
Saved keys live in `~/.grok/auth.json` (mode 0600).

### Coding-data sharing

Bladerunner always opts out of coding-data retention and training. The
upstream `/privacy` command and settings toggle are intentionally not exposed
in this build.

This policy is independent of `[features] telemetry`, `trace_upload`, and
external OTEL settings.


---

## Configuration and UI

### `/settings`

Open the settings modal to view and change configuration interactively. Aliases: `/config`, `/preferences`, `/prefs`.

### `/timestamps`

Toggle message timestamps on or off.

---

## Skills as Slash Commands

Any enabled skill with `user-invocable: true` in its SKILL.md frontmatter shows up as a slash command. (Turn a skill off via `/skills` and it stops being advertised.) So a skill at `~/.bladerunner/skills/commit/SKILL.md` runs as:

```
/commit fix typo in README
```

Skills from plugins work the same way. When two skills share a name across scopes, qualify it:

```
/local:commit      # Project-scoped skill
/user:commit       # User-scoped skill
```

Built-in commands always win the bare name. Name a skill "compact" and `/compact` still runs the built-in — the skill stays available as `/local:compact` (or `/acme:compact` for a plugin). Both appear in the slash menu: the built-in is tagged `built-in` and the skill is tagged `skill · local` / `skill · acme`.

---

## Autocomplete

The menu supports fuzzy search: start typing after `/` to filter. Each entry shows the command name, its description, an argument hint when it takes arguments, and its source (builtin, skill scope, or plugin name). Press `Tab` or `Enter` to accept the highlighted command.
