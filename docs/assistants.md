# Assistants

Use `/promote Jules` in a saved conversation. Blade Runner keeps the session ID,
project, history and permission mode. The chat stays open in the same terminal
and screen mode. Once Jules is online, you can close the terminal. An idle assistant
waits for work without sending model requests. The service checks that the
session still responds and reconnects if it disappears. Starting a regular chat
with leader mode disabled leaves active assistants alone.

Automatic cleanup keeps an active assistant’s history and media for 300,000
idle days. Demotion restores the regular cleanup window, which defaults to
30 days. Use `--no-memory` to resume a demoted session without loading its
private notes or saving new ones. The files stay on disk.

From any directory, run the following to see status and reconnect.

```sh
bladerunner assistant list
bladerunner assistant Jules
```

Use `/demote` to return to regular chat. Finish or stop active work first,
including background commands and monitors. If the leader reports that the
session is busy, the assistant keeps its role and permissions. Retry when idle.
The conversation keeps its profile and private memory. Assistant checks stop,
and project memberships stay in place.
Use `/promote` in that session to resume its saved duties. Promotion requires a
session with no active turns, background commands, workflows or workers.
Finish work in other embedded tabs before the first connection to the leader.
The leader cannot preserve a non-off OS sandbox or CLI permission rules.

## Personal setup

Each assistant has a directory such as `~/.bladerunner/assistants/jules/`.
The assistant uses these files even if another assistant works in the same project.

| File | Purpose |
| --- | --- |
| SOUL.md | Name, style and behavior |
| USER.md | Preferences learned from the user |
| AGENTS.md | Standing instructions and tool conventions |
| memory/MEMORY.md | Private memory and notes |
| HEARTBEAT.md | Recurring checklist. Headings alone do nothing. |
| BRIEFING.md | Up to three short lines from the Chief for Home |
| config.toml | Frequency, scheduled prompts and continuous monitors |

Profile files control automatic recall. Ordinary filesystem permissions still
apply to tools. Avoid storing secrets in the profile.

A minimal configuration might look like this.

```toml
heartbeat_minutes = 30

[[monitor]]
name = "build"
prompt = "Review the build log and report any new failures."
every_minutes = 15

[[watch]]
description = "Build events"
command = "tail -n 0 -F build.log"
```

Set `heartbeat_minutes = 0` to disable the checklist. A monitor entry submits a
prompt periodically. A watch runs a continuous command through the normal
monitor tool. Each line of output can wake the assistant. Configure watches only
for meaningful events. Profile instructions and watches load at actor startup.
Demote and promote again to reload them. The service also rereads the checklist
and intervals while online. Assistant loops have no seven-day expiry. Missed
checks do not accumulate.

A request that requires approval waits for a person. Reconnect to review it.
`--always-approve` applies to unattended work too when you choose it. A
background assistant can run tools and incur model usage while you are away.

## Chief of Staff

Your first assistant becomes Chief. Home shows their status and a local
briefing. The Chief updates `BRIEFING.md` when something changes. Opening Home
does not send a model request.

Type on Home and press Enter to send a message to the Chief in their existing
conversation. The prompt shows the recipient. If the Chief changes while you
type, clear the draft before you address the new Chief.

| Shortcut | Action on Home |
| --- | --- |
| Ctrl+G | Open the Chief’s conversation |
| Ctrl+A | Open the Assistants list |
| Ctrl+N | Start a regular session |
| Ctrl+W | Create a worktree in a Git repository |
| Ctrl+S | Resume a session |

Without an active Chief, typing starts a regular session as usual.

Open **Assistants** with `/assistants` in a chat or Ctrl+A on Home. Use ↑ and ↓
to highlight an assistant. Press Enter to move the Chief of Staff badge to that
assistant. Only one assistant holds the role. Press Esc to return to your draft
or `o` to open the highlighted chat in this terminal.

You can also use `/chief Jules` to transfer the role directly.
`/demote Jules` names Jules as successor when you demote the current Chief.
Without a name, the next active assistant takes over. The last demotion archives
the assistants hub.

The Chief can use `message_agents` with
`hub=assistants` and `op=assign` to give another assistant a task. Each
recipient uses its own permissions. Other hub messages are informational.
An assistant's workers stay in its private `@work` hub.

A queue confirmation means the task is saved. The service retries a task if it
could not send it. If the outcome is uncertain, the service keeps the task text
in the recipient’s `review/` directory and flags it in `bladerunner assistant list`.
A change of Chief or demotion also moves obsolete queued tasks there. Check the
conversation before you reassign work. Move resolved files out of `review/` to
clear the notice.

## Project hubs

Run `/hub` to open the session's private `@work` hub. Press `H` in the browser
to switch hubs. This only changes the view.

Create a project with `/hub new api`. Use `/hub join api` in a second session.
Both regular sessions and assistants can join several projects. Use `/hub status`
to see memberships and `/hub open api` to browse a project directly.
DMs and mentions from all joined hubs can wake Main.

Set `hub` on every `message_agents` call, including reads and inbox checks.
Use the project name, `assistants` for the team, or `@work` for private
workers. For example, `{"op":"list","hub":"assistants"}` shows the team
roster. Only two calls can omit `hub`. A bare `list` shows your memberships
and handles. A `send` with `replyTo` and `text` replies in the original hub
and conversation. After compaction, the agent gets a reminder with its
handle in each hub.

The creator is the project root. Use `/hub root api @handle` in that session to
transfer the role. If the root leaves, the longest-standing remaining session
takes over. Without a successor, the project is archived. Existing projects
without a recorded root also use their longest-standing active session.
Only the Chief of Staff can delegate across independent assistants.

## Startup and recovery

Your first successful promotion enables login startup for the Chief and all
active assistants. If you already have a Chief, open Blade Runner once after
the update. After a reboot, sign in to your account. You can leave the
terminal closed. The service restores the saved sessions and permissions.

Use `off` to disable automatic startup, even before the first promotion.
This choice survives future promotions. Use `login` to enable it again.

```sh
bladerunner assistant startup off
bladerunner assistant startup login
bladerunner assistant retry
bladerunner assistant directory Jules /path/to/project
```

On macOS a user LaunchAgent starts at login so the user keychain is
available. On Linux a systemd user unit starts with the user manager.
For startup before login on Linux, use `bladerunner assistant startup boot`
if user lingering is already enabled. Make credentials available to the
user service.

The login job waits for an existing service to exit before it takes over.
This keeps current work intact and lets the job recover from a crash.
After the last demotion the service exits. A later promotion wakes the job.

Automatic setup uses the default `~/.bladerunner` home. With a custom
`BLADERUNNER_HOME`, run `bladerunner assistant startup login` explicitly.
Each account has one login job. The standard install follows updates to
`~/.bladerunner/bin/bladerunner`. If you move a standalone binary, run the
login command again.

If a folder is missing, restore it or use the directory command. Open a replacement
project in Blade Runner first to review trust. The original session ID and
history location stay the same. Review interrupted work in the conversation
before repeating commands.
