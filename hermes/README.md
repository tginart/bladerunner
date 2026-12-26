# Hermes personal agent

A standard Bladerunner release includes Hermes and its interpreters. The first
launch verifies and expands the runtime under `$BLADERUNNER_HOME/runtimes`.
The default Bladerunner home is `~/.bladerunner`. The coding CLI works without
ever starting Hermes.

```sh
bladerunner hermes check
bladerunner hermes adapters
bladerunner hermes login --openai
bladerunner hermes --cli
bladerunner hermes --cli -z "What can you help me with?"
```

The launcher defaults `HERMES_HOME` to `$BLADERUNNER_HOME/hermes`. Set it
explicitly for another profile. Hermes uses its own `config.yaml`, `.env`,
memory and session database. The child uses `$HERMES_HOME/bladerunner` as
both its home and its Bladerunner state directory. Sign in for each profile.
The default workspace is `$HERMES_HOME/workspace`. To use an existing
workspace, edit the profile's `config.yaml`. For example,

```yaml
model:
    provider: bladerunner
    default: openai-codex/gpt-6.2-sol
bladerunner:
    workspace: /absolute/path/to/project
    permission_mode: ask
    approval_timeout_seconds: 1800
```

Use a model ID from the child's Bladerunner catalog. The workspace must exist
and must exclude the private child home. Treat the profile, its configuration
and the machine account as trusted. Separate home directories isolate state.
Use distinct OS accounts when you need a security boundary between profiles.
The Bladerunner sandbox and tool policy govern the coding tools. Run
only jobs that can use that policy. A narrower job-specific tool allowlist
or a different working directory stops the job.

## Channels

Use the Hermes gateway commands, starting with
`bladerunner hermes gateway --help`. Configure sender access, credentials and
delivery on the profile before starting `bladerunner hermes gateway run`.
The gateway owns the normal reply. To permit extra outbound messages, add a
list of exact platform targets under `bladerunner.destinations`. Each extra
send requires a one-time approval. Missing approval routes deny requests.

For Telegram, create a bot with BotFather and enter its token in gateway setup.

The release carries all upstream platform plugins and the SDKs available
for each host. WhatsApp uses the included Node.js bridge and needs pairing.
Signal requires a separate signal-cli service. The pinned upstream release
supplies Matrix dependencies on Linux only. Some channels require separate
services, OAuth clients or accounts. The Linux launcher checks the packaged
runtime's measured glibc requirement independently of the coding CLI's 2.17
floor. It reports the Node.js requirement separately for WhatsApp.

## Recovery

Hermes records each prompt before dispatch. Stable source message IDs
suppress duplicate turns. A missing source ID represents a new submission.
If a previous turn has no receipt, Hermes checks saved ACP events and its
transcript. Ambiguous actions stay in review. Check the real external
result before you settle an action. Neither decision repeats the operation.

```sh
bladerunner hermes migration review /path/to/profile
bladerunner hermes migration resolve /path/to/profile --prompt UUID --decision completed
```

Use `discarded` for work you have decided to abandon. Recovery cannot
guarantee exactly-once delivery through an external messaging service.

## Move from Assistants

Keep a copy of the previous binary and a frozen copy of its full data
directory. Stop the old service before the final snapshot. These commands
read the old data layout directly. They never demote an assistant or
change the source. Keep the export private. It includes conversations,
attachments and potentially sensitive files.

```sh
bladerunner hermes migration export /backup/bladerunner /private/export
bladerunner hermes migration import /private/export /private/stage --dry-run
bladerunner hermes migration import /private/export /private/stage
```

Use a fresh destination. A second import of the same snapshot preserves
edits. Review `migration.json` and each `profiles/NAME` directory. Check the
workspace, model, permissions, memories, archives, jobs and watch commands.
Inspect `pending.json` and settle each queued, claimed or review item.
Reissue unfinished tasks manually only after you verify their effects.

```sh
profile=/private/stage/profiles/dev
bladerunner hermes migration settle "$profile" --item queued-0 --decision completed
bladerunner hermes migration activate "$profile"
export HERMES_HOME="$profile"
bladerunner hermes login --openai
bladerunner hermes cron list
```

Activation permits turns. Jobs stay paused until you explicitly resume
them. Each monitor gets a fresh conversation per run. Heartbeats receive
the current checklist as reference data. The Chief's briefing job writes
up to three lines. Read them with `bladerunner hermes briefing`. Archived
history and overflow remain in `legacy/` and outside live model context.

- The root's `chief` file names the sole delegator. The Chief needs
  `bladerunner.delegates` with the allowed profile names. Each recipient
  must set `bladerunner.chief` to that same Chief name. Both sides must
  use named sibling profiles. The recipient gateway consumes its inbox.
  `migration receive "$profile"` handles the queue manually. Review any
  `.review` file before reissuing its task. A `.done` file records completion.
- The importer preserves old streams in `watches.json` and leaves them off.
  To start a reviewed watch, supply an argument list under
  `bladerunner.watches`, such as `[["/usr/bin/tail", "-F", "build.log"]]`.
  Restart the gateway after changes. These are local processes with the
  owner's OS permissions. The gateway executes the exact argument list
  in the workspace with a minimal environment and no implicit shell.
  It treats output as untrusted data, limits bursts and logs gaps.

To roll back, stop the new gateway and scheduled work. Reconcile in-flight
tasks and any changes made since the snapshot. Restore the previous
binary and frozen home together, then restart the old service. Avoid two
services handling the same account.

## Local runtime

This build removes Nous reporting, diagnostic uploads, account access,
model inference, remote configuration, managed connectors and hosted
Telegram pairing.
It skips upstream updates, live plugin and skill feeds, and the upstream
artifact mirror. Old settings cannot re-enable these services. Profiles
that select Chronos use the local cron scheduler. The gateway must stay
online to run those jobs.

The runtime checks installed skills against the bundled and previously
saved revocation lists. New revocations arrive with Bladerunner releases.
The picker starts with local model lists. You can configure a separate catalog.
Use `bladerunner hermes debug` for a local redacted report.

The packaged Python interpreter rejects known Nous hostnames on resolver
and HTTP audit events, including in gateway workers. This check covers
Python calls that emit those events. It cannot police arbitrary subprocesses,
native network clients, or third-party plugins. Direct messaging, selected
models and tools can connect to their configured services. ACP uses
local standard I/O.

## Build and test

The integration follows the [whole-turn design](../docs/hermes-acp-runtime.md).
`build.py` verifies the [pinned upstream source](https://github.com/NousResearch/hermes-agent/tree/b75a06d8ae6be0285858e741ccbdb9eb6242167e),
applies `upstream.patch`, `local.patch` and `network.patch`, then adds
`bladerunner_acp/` and resolves host artifacts from the upstream lock files.
See [the upstream license](LICENSE.hermes).
Build on Apple Silicon macOS or x86_64 Linux with Python 3.14, uv, curl,
Git and the normal Bladerunner Rust toolchain.

```sh
cargo build --locked -p xai-grok-pager-bin
export BLADERUNNER_BIN="$PWD/target/debug/bladerunner"
export BLADERUNNER_HOME="$(mktemp -d)"
export HERMES_HOME="$BLADERUNNER_HOME/profile"
python3 hermes/build.py "$BLADERUNNER_HOME/bundled/hermes"
"$BLADERUNNER_BIN" hermes check
runtime=$(echo "$BLADERUNNER_HOME"/runtimes/*)
"$runtime/python/bin/python3.14" -B -m unittest discover -s hermes/tests
"$runtime/python/bin/python3.14" -B hermes/tests/smoke.py
```

The smoke test uses temporary credentials and a loopback model. It exercises
the actual CLI agent, Hermes persistence, a one-time approval, a reverse
memory lookup, restart recovery, duplicate ingress and a scheduled turn.
No messaging account is required. The tests do not certify a live channel.
