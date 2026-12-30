# Bladerunner

https://github.com/user-attachments/assets/73814641-c668-44ec-813c-1b5eb70a6c81

Bladerunner is a fork of the open source
[Grok Build](https://github.com/xai-org/grok-build) terminal agent.
It uses OpenAI Codex to edit files, run commands, and work with MCP servers
and skills.

## Install

Prebuilt beta releases support **Apple Silicon macOS** and **x86_64 Linux** (glibc 2.17+).

### Homebrew (Apple Silicon macOS)

Install [Homebrew](https://brew.sh/) first if needed. Then install and verify
Blade Runner:

```sh
brew install tginart/tap/bladerunner
bladerunner --version
```

Homebrew automatically adds the [Blade Runner tap](https://github.com/tginart/homebrew-tap).
Upgrade with `brew upgrade tginart/tap/bladerunner`. For removal or switching
from the shell installer, see [Homebrew setup notes](docs/updates.md#homebrew-apple-silicon-macos).

### Shell installer (macOS and Linux)

```sh
curl -fsSL https://raw.githubusercontent.com/tginart/bladerunner/main/install.sh | sh
export PATH="$HOME/.bladerunner/bin:$PATH"
bladerunner --version
```

The installer verifies SHA-256 checksums. You can also download releases from
[GitHub Releases](https://github.com/tginart/bladerunner/releases).

## Sign in with OpenAI Codex

Sign in with your ChatGPT account in the browser, then start Bladerunner.

```sh
bladerunner login --openai
bladerunner
```

On a machine without a browser, run `bladerunner login --openai --device-code`
and follow the prompts on another device. See the
[Codex guide](packages/tui/xai-grok-pager/docs/user-guide/28-openai-codex.md)
for more sign-in options and how to sign out.

At the prompt, **Ctrl+C** quits immediately. **Esc** clears the draft and saves
its text in prompt history. Press **Esc twice** within 800 ms to interrupt a
turn and stay in the session. An open menu or selection takes Esc first.

## Configuration and data

Edit `~/.bladerunner/config.toml` to change your settings. Saved sign-ins and
sessions also live under `~/.bladerunner`. Set `BLADERUNNER_HOME` to use a
different directory. See [privacy and permissions](docs/privacy.md) and
[updates and removal](docs/updates.md).

To connect from an editor that supports the Agent Client Protocol (ACP):

```sh
bladerunner agent stdio
```

For source builds and contributions, see [Contributing](CONTRIBUTING.md).

## Autonomous goals

`/goal <objective>` automatically retries temporary network, timeout, rate-limit,
and server failures. It permits eight consecutive retries, with exponential
backoff from 15 seconds to five minutes and 20% jitter. A server `Retry-After`
value sets the minimum wait and can exceed the backoff cap. A successful goal
round resets the retry count. Set `GROK_GOAL_MAX_CONSECUTIVE_RETRIES` before launch to
change the limit; `0` disables these retries. The sampler also has its own
request retry budget, so total recovery time includes both layers.

`/goal pause`, `/goal stop`, and double Esc interrupt a retry wait. `/goal resume`
starts a fresh retry budget after a pause. Authentication, configuration, and
invalid-request errors pause the goal immediately.

## Intelligent progress bars

In fullscreen, try “Run both scripts, then have two agents review the results.
Show one progress bar with an ETA.” Click the bar in the top right or type
`/progress` to see the current step. Drag the title bar or use the arrow keys
to move it. Press Esc to minimize or `x` to hide. Use `/progress` to reopen it.

Under **/settings → Agent & Approval → Intelligent progress bars**, choose **Auto** (default)
for longer jobs with measurable milestones, **On request** to ask explicitly, or
**Off** to disable agent reports. Built-in progress indicators keep their own
behavior. See [task progress](docs/task-progress.md) for plans and examples.

## Project sidebar

Type `/projects` in a fullscreen chat to toggle the sidebar. Worktrees share
a repository heading. Click a thread to switch chats or reopen it in its
original folder. A `ᶻᶻ` beside a chat means it isn't open in this window.
Open the chat once and the marker disappears. You can switch chats or close
the sidebar while work continues in the background. Open chats keep their
drafts and show a blank status when idle.

Click **+** beside a Git project to start a chat in a new worktree. To use
the main project folder, turn off **Worktrees for project chats** under
`/settings` → **Appearance**. Folders outside Git always open directly.
This preference is independent of `/new` and `/fork`.

In `/settings` → **Appearance** → **Threads per project**, choose a page size
from 1 to 100 (default 5). Press ← from 5 to select **Adaptive**. It shares
the available rows across expanded projects as you resize the terminal or
open and close projects. In `config.toml`, set `project_thread_page_size`
under `[ui]` to a number or use `0` for Adaptive.

Scroll over a project's threads to browse its history. The arrows
beside the first and last chats page through the list. At either end, the
wheel scrolls the sidebar. Scroll over a heading to move the sidebar directly.
Drag the divider to resize it. Below 100 columns the list fills the screen.

Rows and buttons highlight as you move the pointer. Pause on a clipped
title to read it, or on a button to see what it does. Hover over the chat’s
working directory to see the full path. Click the directory to copy it.

Press F6 to switch focus, ↑/↓ to move, Page Up/Down to page, and Enter to
open. The shortcut labels at the bottom are clickable. With a thread selected,
`c` collapses its project and moves the cursor to the heading. Press `c` again
to expand it.

| Key | Mouse | Action |
| --- | --- | --- |
| `n` or `+` | + | Start a chat in the selected project |
| `c` | Project name | Collapse or expand the project and keep its scroll position |
| `p` or Ctrl+T | ☆ / ★ | Pin or unpin a project or chat |
| `h` | − | Hide a project or chat from this sidebar |
| `r` | ↻ | Refresh local history |
| `q` | × | Close the sidebar |

Open **Hidden** and click an item or press Enter to restore it. Hiding a
project leaves its pinned chats visible at the top. Hiding a chat keeps its
pin for when you restore it. These local preferences leave chat history and
retention unchanged. Live chats show ● for work in progress, ! for a request
and ✓ for an unseen completed turn.

## Video playback

In a fullscreen chat, type `/play ` to browse videos and folders. Use **Tab**
to complete a path and **Enter** to open a folder or play a video. Paths can
be relative to the session, absolute or start with `~/`. Spaces work without
quotes, as in `/play ~/Movies/Lake Tahoe.mov`.

Double-click a video on the **Desktop** background to play it in the terminal.
In **Files** or chat, opening a local video tries the default macOS app first.
If macOS cannot open it, Bladerunner falls back to the terminal.

Run a fullscreen chat in a local [Kitty](https://sw.kovidgoyal.net/kitty/)
window with [mpv](https://mpv.io/) on your PATH. On Apple Silicon, install
them with `brew install --cask kitty` and `brew install mpv`. Use an mpv build
with the Kitty video output.

Drag the timeline to seek. **Space** pauses or resumes, **←** and **→** seek
five seconds, **M** toggles mute, and **Esc** returns to the previous view.

The player sends 1920×1080 frames and fits them to the available cells. Use a
large window for full resolution. SSH and terminal multiplexers disable this
playback mode. If mpv is unavailable, FFmpeg can show a silent preview of
the first 30 seconds on terminals with graphics support.

## Terminal desktop

Type `/desktop` in a fullscreen session to open floating terminal apps, browse
a folder, and chat with the session agent. See the [desktop guide](docs/desktop.md)
for window controls, dock settings, and reconnect behavior.

## Review a GitHub pull request

In a fullscreen session, type `/pr`, `/pr 42`, or `/pr <GitHub PR URL>` to
open the PR beside the main chat. `/pr-view` is an alias. The viewer uses
your GitHub CLI sign-in (`gh auth login`).

**Conversation** combines the description, checks, reviews, and inline
threads. **Files** shows the captured GitHub diff in the same read-only
preview as the Files browser. Use ←/→ to switch tabs, ↑/↓ to scroll or
select a file, and `[` / `]` to move between hunks. Tab moves from the file
list to the preview to the main prompt. Press `?` to add the current PR
context to your draft.

Hover or click **Layout** to choose Left, Right, Top, Bottom, or Full. Press
`L` to cycle through the same positions. Drag a side divider to resize the
pane. **Refresh** reloads the snapshot, **[-]** minimizes it to a chip, and
**Close** or Esc closes the pane. Click the chip or type `/pr` to reopen it.

## JavaScript workflows

Use `/create-workflow` to turn a repeatable task into a JavaScript module.
Save it in `.bladerunner/workflows/`, launch it with `/workflow <name>`, and
watch the agents in `/workflows`. See the [workflow example](packages/tui/xai-grok-pager/docs/user-guide/04-slash-commands.md#javascript-workflows).

## SSH sessions

Use `/ssh dev ~/project` to start a session on an SSH host or
`/ssh portal dev ~/project` to continue your current conversation there.
Bladerunner checks the host and installs itself if missing. On the host,
`/ssh local` brings the conversation back. Use `/ssh detach` to leave a
server running and return to your local tab. See the [SSH guide](docs/ssh.md)
for sign-in, reconnect commands, and what transfers.

## Assistants

Use `/promote Jules` in a saved conversation to keep it available after the
terminal closes. Your first assistant becomes Chief of Staff. On macOS and
Linux, the Chief and active assistants return at login after a reboot.
Use `bladerunner assistant startup off` to opt out. Open `/assistants`
or press Ctrl+A on Home. Use ↑ and ↓ to highlight an assistant, then Enter
to make them Chief or `o` to open their chat. Press Esc to return.
Use `/demote` to return to regular chat. See [Assistants](docs/assistants.md)
for setup and startup.

## Hubs

Run `/hub` to open `@work`, the private hub for Main and its workers.
Press `H` in the browser to switch to a shared project or back to this session.
Switching views leaves memberships unchanged. In minimal mode and over SSH,
`/hub` shows recent messages as text.

To share a project across sessions, run `/hub new api` in one session and
`/hub join api` in another. Run `/hub status` to see your memberships.
Agents can post in channels and DMs with `message_agents`. A DM or an
`@handle` mention wakes an idle agent.
Use `@here` to wake everyone once, or `/hub here api on` to broadcast your
channel posts in `api`. Check the setting with `/hub here api` and switch to
mentions only with `/hub here api off`.

Main receives DMs and mentions from every joined hub. Its workers stay in `@work`.
Use `/hub open api` to browse, `/hub post api #general hello` to post, and
`/hub root api @handle` to transfer the project root role. A fork inherits
project memberships. N-shot runs stay independent. Hubs live under `~/.bladerunner/hubs`.

Every `message_agents` call requires `hub`, including reads in `@work`.
The two exceptions are listing your memberships and replying to a message.

Use `{"op":"list"}` to see only your hubs and handles. Use
`{"op":"list","hub":"api"}` for the members and channels in `api`.
Set `includeGone` with a hub to include departed members.

`{"op":"send","hub":"api","to":"#general","text":"Ready"}` posts in `api`.
A reply like `{"op":"send","replyTo":"<message_id>","text":"Tests passed"}`
goes back to the original hub and conversation automatically.

Use `{"op":"inbox","hub":"@work"}` to check your private inbox.
If a page reports more mail, call `inbox` again with the same hub.
Channel reads show new pins once per agent. Set `includePins` to `true` to
repeat all pins.
See the [agent messaging guide](packages/tui/xai-grok-pager/docs/user-guide/16-subagents.md#agent-hub-peer-messaging).

## License

Bladerunner is independently maintained and licensed under Apache-2.0.
See [LICENSE](LICENSE), [NOTICE](NOTICE), and
[third-party notices](THIRD-PARTY-NOTICES). Bladerunner is not an official
OpenAI or xAI product.
