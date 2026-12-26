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

## Browser and remote workers

The release includes the gateway Webapp, local fonts, and password provider.
Use `bladerunner hermes webapp` to open a one-use local link. On a headless
host use `--no-open`. A background gateway reads the listener settings at
startup. To reach it through a private HTTPS proxy, first run
`bladerunner hermes webapp password --username chief`. Set the exact external
origin under `webapp.public_url` and keep the gateway bound to loopback.

```yaml
webapp:
    enabled: true
    host: 127.0.0.1
    port: 9120
    public_url: https://your-mini.your-tailnet.ts.net:8443
```

Start the gateway with `bladerunner hermes gateway run`. Under launchd or
systemd add `--external-supervisor`. For Tailscale Serve use a free port and
`tailscale serve --bg --https=8443 http://127.0.0.1:9120`. Verify the URL
with `tailscale serve status` and check that an anonymous request to
`/api/config` returns 401. To remove just this route use
`tailscale serve --https=8443 off`.

The Machines page connects to other Webapps for a human operator. To let the
Chief assign work to another agent, configure A2A separately. On each worker
set these values in its private `.env` before gateway startup. Replace the
example IP with the worker's tailnet IP. Use a distinct random secret of at
least 32 characters per worker.

```dotenv
A2A_HOST=100.64.0.2
A2A_PORT=9900
A2A_AGENT_NAME=studio
A2A_PEER_TOKENS=chief:REPLACE_WITH_PRIVATE_RANDOM_TOKEN
A2A_TRUSTED_PEERS=chief
A2A_ALLOWED_USERS=chief
```

Enable the worker's A2A adapter in `gateway setup`. Give each worker a local
profile, workspace, model and credentials. Install the matching token alone
in `$HERMES_HOME/peers/studio` on the Chief with mode 0600. Keep this file
outside the agent workspace. Merge these settings into the Chief's
`config.yaml`. The model picker uses Bladerunner IDs from the profile's
`bladerunner/config.toml`.

```yaml
model:
    provider: bladerunner
    default: local-auto
bladerunner:
    peers:
        studio:
            url: http://100.64.0.2:9900
    models: [studio/mistral, spark/qwen, openai-codex/gpt-6.2-sol]
    model_pools:
        local-auto: [spark/qwen, studio/mistral]
        local-or-codex: [spark/qwen, studio/mistral, openai-codex/gpt-6.2-sol]
```

Ask the Chief to delegate to `studio`. The `a2a_call` tool needs the delegation
toolset and approval of the exact task. It accepts a configured peer name.
Numeric loopback or Tailscale addresses keep DNS out of the route. The
worker returns text to the originating turn. Inbound A2A and cron turns
cannot delegate. Check the worker's audit log after an interrupted handoff
before you repeat a task.

## Model selection

Each pool entry references one `[model."…"]` in the private child catalog.
For a local model set its exact served `model` ID, `base_url` ending in
`/v1`, and `api_backend = "chat_completions"`. Include each concrete ID in
`models.allowed_models`. Use the numeric tailnet IP for a private server
or forward a loopback-only server with SSH. Probes support an inline
`api_key` or a named `auth_provider` with `command = "/bin/cat"` and one
absolute key-file path in `args`.

At each turn the profile probes the local catalogs in parallel. The first
entry in priority order whose ID appears in `GET /v1/models` wins.
`local-auto` stops if no local server qualifies. The optional
`local-or-codex` pool explicitly permits the final Codex choice, including
the conversation context. Authenticate with
`bladerunner hermes login --openai --device-auth` on the Chief.
A direct choice pins that model. If a server dies after dispatch, Hermes
does not replay the turn on another model.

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
applies `upstream.patch`, `local.patch`, `network.patch` and `webapp.patch`, then adds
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

The build compiles the browser renderer using the upstream Node and pnpm
pins, a frozen lockfile and the local sources in `webapp/`. Its output
scan rejects hosted domains and shared metrics calls.

The smoke test uses temporary credentials and a loopback model. It exercises
the actual CLI agent, Hermes persistence, a one-time approval, a reverse
memory lookup, restart recovery, duplicate ingress and a scheduled turn.
No messaging account is required. The tests do not certify a live channel.
