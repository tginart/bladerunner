# Bladerunner personal agents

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
    default: bladerunner-default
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

The release includes the gateway Webapp, local fonts, passkeys and password sign-in.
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

For the single-owner account, open this exact HTTPS address in Safari.
Enter the owner username and password once. Choose **Create passkey** and
confirm in Apple Passwords with Touch ID, Face ID or your device passcode.
You can also skip setup. The gateway stores the public credential in
`webapp/passkeys.sqlite3` under the profile. The private key stays with
your passkey provider.

Open the root URL to reuse a valid session. When you need to sign in again,
select **Sign in with a passkey** or **Use password instead**. To add a
passkey later or on another device, open `/login?setup=1` on the same site
and confirm your password again. Changing the account password or session
secret invalidates existing passkeys and sessions once the gateway reloads.
Keep the password available for recovery. Local launch links and worker
tokens still use their own authentication.

Open this private HTTPS address in your phone's browser on the tailnet.
Use **Add to Home Screen** and open Bladerunner. The manifest launches the
root URL. The notification worker does not cache chat content. A saved
connection needs a reachable gateway and valid authentication.

The Chats sidebar shows agents grouped by machine. Use **New chat** beside
a contact to start a conversation there. Each gateway keeps its own history,
credentials and model choices. Select the current model for the route status,
last model, policy revision and last sync state. The composer accepts text.
Paste text or links directly into the message.

To add Studio as a contact, bind its web gateway to loopback on a separate
port, for example 9121. From the mini forward a loopback port over your
private SSH connection to Studio. Under **Settings → Machines** add a remote
gateway at the forwarded URL, for example `http://127.0.0.1:19121`. Use
Studio's private `$HERMES_HOME/webapp/session-token` for token authentication.
Keep it out of URLs and separate from the A2A token. Restart the tunnel and
verify that the contact can open an old chat before you retire a connection.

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
    shared_policy: true
```

Ask the Chief to delegate to `studio`. The `a2a_call` tool needs the delegation
toolset and approval of the exact task. It accepts a configured peer name.
Numeric loopback or Tailscale addresses keep DNS out of the route. The
worker returns text to the originating turn. Inbound A2A and cron turns
cannot delegate. Check the worker's audit log after an interrupted handoff
before you repeat a task.

## Shared model policy

The source machine's Bladerunner configuration determines which models can
run. A server response only establishes availability. A configured model ID
does not certify publisher identity, access rights, or the weights in use.

1. Configure each model once in the source Bladerunner account. Give each
   agent only the private connections and provider access it needs.
2. Set `shared_policy: true` under `bladerunner:` in each managed agent’s
   `config.yaml`. The agent needs a valid policy before the first turn.
3. Run the following commands from a machine with the source configuration,
   the bundled launcher and known SSH host keys. Replace the SSH aliases.

```sh
bladerunner hermes policy export
bladerunner hermes policy sync my-mini my-studio
```

Sync targets use `~/.local/share/bladerunner-hermes` as their installation
root. Each receives approved IDs, wire names, the source default, local
model IDs, context windows and available reasoning levels and defaults. The revision covers
all of those fields. No endpoints, access tokens or provider credentials move
between agents. Sync updates the child's private model-policy.json and
config.toml. The Rust allowlist enforces the grant, including for subagents.
A stale YAML model list cannot hide a new grant or restore a revoked model.

Standalone profiles inherit their local Bladerunner catalog when a source
config exists. A fresh profile follows the Bladerunner default. An explicit
agent or chat selection still takes precedence.

For continuous updates, supervise one process per target on the source
machine. Configure launchd or systemd to restart each process on exit
with a short delay. Each process uses an outbound SSH connection.

```sh
bladerunner hermes policy follow my-mini
bladerunner hermes policy follow my-studio
```

Each process sends a fresh catalog on connection, on a source config change
and every three minutes. The receiver locks the policy before it asks for
the first revision. New tasks must retry while that refresh is in progress.
If the connection drops, the agent uses its last valid grant until the
publisher reconnects. A missing or invalid policy stops new turns. Stop a
disconnected agent if a revocation must take effect immediately. Restart
the publisher after changes to the target's runtime.

For recovery, reconcile pending jobs, restore the previous bundle and
profile together, retain the current restrictions and sync again. Keep
one gateway active per account.

## Model selection

**Agents → Chief → How it thinks → AI model** sets the default for new
chats with Chief. The same two controls beside the message box apply to
the current chat. A pinned choice can override the default in a new chat.
Choose **Use Settings default** in the model menu to remove that override.

**Model** lists concrete names under **Local models**, **Codex** and **Other providers**.
A local model runs on one of your machines. For example, Chief can run
on the Mac mini and send a turn to Mistral 5 Nano on Mac Studio.
A model in your shared configuration stays disabled until the agent has
a connection for it. Opening the dashboard on a laptop does not give
Chief access to that laptop. A connected local model can be selected
even while its server is offline.

**Routing** determines what happens to the selected model before each turn.

| Rule | Behavior |
| --- | --- |
| Fixed | Use exactly the selected model. A direct Codex selection sends the chat to OpenAI. |
| Local only | Check the selected local model first, then the other approved local models. Stop if none are available. |
| Codex fallback | Try the local models first. If none are available, send the chat to OpenAI via the configured Codex model. |

The model button preserves a compatible rule. Choosing Codex directly or
a model outside the rule selects **Fixed**. Only the routing control can
enable cloud fallback. Existing `local-auto` and `local-or-codex` choices
use the first local model in the respective pool. A saved choice such as
`local-auto@studio/mistral-5-nano` gives that member priority in this chat.

The Codex fallback model follows the Bladerunner default when it is a
Codex model. Choose another approved Codex model in the agent's AI model
settings to override it. This changes only the fallback target. The rule
still requires explicit selection. If the target disappears, choose a new
one before you use the rule again.

**Reasoning** follows the Bladerunner default for each model. In the agent’s
**AI model** settings, choose a level beside a model to override it for that
agent. **Inherit** clears the choice and follows future Bladerunner changes.
Only models with supported levels have a selector. A change applies to the
next turn and does not change the selected model or routing rule.

The composer can override the level for one chat. Reset it to **Agent
default** or **Model default** to use the inherited level again. A model
switch clears the chat override. A temporary fallback uses its own agent
setting or its Bladerunner default. Each agent keeps its choices in its
private journal. The shared catalog never publishes them.

The terminal reads its own Bladerunner
configuration. For example, `bladerunner -m local/muse-glimmer` uses that
machine's Muse server if configured. A server with macOS socket activation
can start on the first request. The automatic picker does not install or
launch model servers itself.

Each pool entry references one `[model."…"]` in the private child catalog.
For a local model set its exact served `model` ID, `base_url` ending in
`/v1`, and `api_backend = "chat_completions"`. Include each concrete ID in
`models.allowed_models`. Use the numeric tailnet IP for a private server
or forward a loopback-only server with SSH. Probes support an inline
`api_key` or a named `auth_provider` with `command = "/bin/cat"` and one
absolute key-file path in `args`.

For a routing rule the profile probes the local catalogs in parallel. The first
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

## Background monitors

A model can call Bladerunner’s `monitor` tool in an ACP session. Output from
the command can wake the model after the original turn ends. The dashboard
only receives replies for an active turn. A later monitor reply can consume
model tokens without appearing in the chat, even after a reload.

Use the terminal for an interactive monitor that needs follow-up messages.
For a long-running stream, the gateway can run [configured watches](#move-from-assistants).
Each watch event starts separate work. A watch does not post back into the
original chat.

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
The picker reads the local Bladerunner ACP catalog and the active profile policy.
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
applies `upstream.patch`, `local.patch`, `network.patch`, `webapp.patch`,
`contacts.patch`, `passkeys.patch`, `catalog.patch`, `layout.patch` and
`appearance.patch`, then adds `bladerunner_acp/` and `passkeys/`. It verifies
the pinned Yubico FIDO2 wheel by SHA-256 and resolves host artifacts from
the upstream lock files.

Hermes uses the [MIT license](LICENSE.hermes). Keep the copyright and
permission notices with redistributed copies. The build checks the pinned
license and includes it at `bundled/hermes/LICENSE.hermes`. If you enable
Google OAuth, use your own client ID. The bundled interpreters and other
dependencies have separate licenses.

Build on Apple Silicon macOS or x86_64 Linux with Python 3.14, uv, curl,
Git and the normal Bladerunner Rust toolchain. On Linux install a C/C++
compiler and GNU binutils. Set `CC=gcc CXX=g++` if Clang is unavailable.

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
scan rejects hosted domains and shared metrics calls. On a small build host,
pass `--webapp-dist /path/to/browser-ui` to reuse trusted static browser files
from the same source revision. Linux builds retain the original Python executable
and use two tiny launch scripts for its aliases. This keeps the archive below
the regular-file extraction limits.

With the same `BLADERUNNER_BIN` and `BLADERUNNER_HOME`, run
`node hermes/tests/passkeys.cjs` with OpenSSL and Playwright Chromium.
This test starts an isolated gateway, a temporary HTTPS proxy and a virtual
platform authenticator. It tests registration, passkey sign-in, session
reuse, replay rejection, logout and password recovery. It does not change
the system trust store or create a real passkey. With Playwright WebKit
installed, run `node hermes/tests/passkeys.cjs --webkit` to verify the
Safari engine sends the correct HTTPS origin and reaches **Create passkey**.

With an isolated local gateway already running, use
`node hermes/tests/dashboard.cjs` to check the English dashboard. Install
Playwright in the test environment and set `CHROMIUM_BIN` if necessary.
The test uses the selected profile's local launch link. It opens the BlueBubbles
form without enabling the channel. The Python suite uses an authenticated
loopback webhook with a synthetic incoming event and no read receipt.

The smoke test uses temporary credentials and a loopback model. It exercises
the actual CLI agent, Hermes persistence, a one-time approval, a reverse
memory lookup, restart recovery, duplicate ingress and a scheduled turn.
Then it revokes the model and checks that no probe or prompt reaches the server.
No messaging account is required. The tests do not certify a live channel.
