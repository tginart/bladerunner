# Bladerunner × Hermes — whole turns over ACP

**Implementation branch · 2026-12-25**

## 1. Decision

Keep the Hermes `AIAgent` and add `api_mode="bladerunner_acp"` alongside
Codex App Server. Hermes drives Bladerunner over the Agent Client Protocol
(ACP). The implementation branch isolates Assistants removal in a separate commit.
Keep the previous release until the new runtime can take over real duties.

The unit of work is **one admitted Hermes turn**. Hermes accepts the message,
prepares personal context and records the user input. Bladerunner owns every
model request, tool iteration and compaction until that turn stops. Hermes
records the result, updates personal memory and delivers the reply. A turn
with eight model requests still makes one ACP `session/prompt` call.

This keeps the existing gateway, cron, CLI and API entry points. It also
keeps their dependence on a real `AIAgent`, including session leases, cached
agent state, interruption and activity tracking. The direct Bladerunner TUI
keeps its normal coding behavior.

**Scope by component.** [Hermes](#3-hermes-changes) gets the runtime,
approval routing, live tools and recovery records.
[Bladerunner](#4-bladerunner-changes) gets two opt-in context features
and a dedicated process for each profile. The
[removal branch](#8-bladerunner-removal-branch) deletes personal supervision
and keeps the shared leader used by coding clients.

### The integration to copy

Hermes calls [`_turn_without_loop()`][dispatch] after it builds turn
context and before it enters the native model loop. Codex takes this path.
The new branch sits beside Codex, after the existing plugin veto.

| Hermes today | Bladerunner implementation |
| --- | --- |
| [`TurnFacadeMixin.run_conversation`][facade] admits and releases the turn | Keep the same lease, interruption scope and cleanup. |
| [`_codex_app_server_turn`][dispatch] selects external execution | Call `run_bladerunner_turn(agent, state)` for the new mode. Always return a result or raise a typed error. |
| [`CodexAppServerSession`][codex-session] owns a thread and drives one turn | `AcpSession` owns one ACP session. A profile's stdio client carries several sessions. |
| [`CodexEventProjector`][projector] converts events into transcript rows | `AcpEventProjector` handles ACP chunks, tool IDs, plans and stop reasons. |
| [`run_codex_app_server_turn`][codex-run] commits the output | Share the transformation, redaction, persistence and result helpers. Keep protocol parsing and usage accounting separate. |

Two existing shortcuts would change the behavior. Hermes's
[generic ACP client][generic] starts a process per model call, formats history
as a prompt and cancels permission requests. Its [Codex MCP server][codex-mcp]
deliberately excludes tools that need a live agent, including memory and
delegation. Reuse the model-selection helpers and tool schemas. Build the
session transport and the live tool dispatch described below.

## 2. Ownership and process layout

```text
Telegram / other adapters        cron        CLI        API
            └─────────────────────┴───────────┴──────────┘
                              Hermes AIAgent
                 admit → build_turn_context → plugin veto
                                    │
                          _turn_without_loop
                                    │
                     run_bladerunner_turn
                 ┌──────────────────┴──────────────────┐
                 │ AcpSession        AcpEventProjector │
                 │ Approval router   Live Hermes tools │
                 └──────────────────┬──────────────────┘
                   prompt ↓    JSON-RPC    ↑ updates,
                               stdio         permissions, MCP
                         Bladerunner agent
                  model → tools → model → stop
                                    │
                   Hermes persists → reviews → delivers
```

| Concern | Authority and boundary |
| --- | --- |
| Identity, user preferences, long-term memory and personal skills | Hermes assembles profile instructions, recalls memory, runs personal tools and owns all writes. |
| Project instructions, coding tools, sandbox and child coding tasks | Bladerunner loads the project's instructions once and enforces tool policy. |
| Model catalog, credentials, provider selection and live context | Bladerunner validates the selected slug, performs inference and compacts its session. |
| Conversation record, search and delivery | Hermes persists the canonical transcript and delivery state. Bladerunner stores resumable execution state. |
| Permission decisions | Bladerunner enforces its hard denials and asks for unresolved decisions. Hermes authenticates the person and returns an offered option. |
| Recurring work and cross-profile assignments | Hermes schedules work and addresses the receiving profile. Only that profile can start its turn. |

**Default transport.** Start one long-lived child per profile in each Hermes
process that owns work. A single gateway shares its child across that profile's
chats and in-process jobs. A separate CLI or worker owns its own child.
No two owners may drive the same conversation concurrently. Use the Hermes
session lease and release the local ACP handle before another owner resumes it.
A worker that cannot retain exclusive ownership closes the handle after its
turn. The lease spans the final transcript write.

One ACP session corresponds to one Hermes conversation. Cron gets a fresh
session per firing by default. Separate sessions may run concurrently.
Allow one outstanding prompt per session. A child exit interrupts every
active session on that child. Idle sessions resume on demand.

Use stdio for the first release. [`agent serve`][relay] currently points its
outbound relay at the newest connection. Multiple independently connected
gateways could receive each other's events or approvals. Shared WebSocket
service is a separate design that requires per-session routing.

## 3. Hermes changes

This section gives the target behavior at each upstream call site.
[The patch](../hermes/upstream.patch) shows the exact upstream edits.
The current implementation and its limits are in §9.

### 3.1 Select the runtime before credential resolution

Use the existing provider field as the selection point. `bladerunner` is a
local route. The model string stays opaque, including any provider prefix.
Example profile configuration in `$HERMES_HOME/config.yaml` follows.

```yaml
model:
  provider: bladerunner
  default: openai-codex/gpt-6.2-sol
bladerunner:
  binary: /opt/bladerunner/bin/bladerunner
  workspace: /work/api
  permission_mode: ask
  approval_timeout_seconds: 1800
```

Resolve the executable and workspace from trusted profile configuration.
Use the profile's normal home-channel settings. Derive a private
`BLADERUNNER_HOME` per profile, outside the project. Provision model access
there through Bladerunner's normal setup. Never copy provider credentials
into Hermes's session database or pass them over ACP.

| Hermes file | Required change |
| --- | --- |
| `hermes_cli/config.py`, `hermes_cli/providers.py` | Register the route and validate the profile fields. Restrict binary selection to local configuration. Keep this route out of automatic model fallback. |
| [`hermes_cli/runtime_provider.py`][resolver] | In `resolve_runtime_provider`, after the disabled-provider check and before the credential ladder, return the local route with `api_mode="bladerunner_acp"`, command and args. Reject endpoint/key overrides. Skip OAuth, pools and missing-key checks for this route only. |
| [`agent/agent_init.py`][agent-init] | Accept the mode in `_resolve_api_mode`. In `_build_client`, skip HTTP client creation. Keep session, tool permissions, memory, usage and callback initialization. Skip model-client warmup, key refresh and native fallback for this mode. |
| [`gateway/run.py`][gateway], `gateway/run_turn_prepare.py`, `gateway/session_worker_construct.py` | Preserve the selected mode, approved executable, arguments and profile in both worker paths. Invalidate cached agents on profile, workspace, binary or policy change. Keep authorization and message routing unchanged. |
| [`cron/scheduler_preflight.py`][cron-preflight], [`cron/scheduler.py`][cron] | Check the executable, workspace and delivery target. Keep the job's tool restrictions and preflight checks. Pass the selected mode to the existing constructor. Reject incompatible pins and disable native retry chains. |
| `hermes_cli/cli_agent_setup_mixin.py`, `hermes_cli/cli_model_switch_mixin.py` | Permit the local route without a key. Source model choices from the active ACP session. Apply a model change between turns and save it only after confirmation. |
| API and batch entry points | Reuse the same resolver and `AIAgent`. A request cannot supply a binary, workspace, profile token or permission escalation. Exercise both entry points in compatibility tests. |

A stock Hermes profile keeps its existing provider. Changing back is an
explicit profile operation. A transport error can never trigger native
execution of the same input.

### 3.2 Dispatch one turn and reuse the result path

In `agent/conversation_loop.py`, insert this branch after the plugin veto
in `_turn_without_loop` and before the existing Codex return.

```python
if agent.api_mode == "bladerunner_acp":
    from agent.bladerunner_runtime import run_bladerunner_turn

    return run_bladerunner_turn(agent, s)
```

Returning `None` enters the native loop. The ACP branch must always return
a result or raise, even on launch failure. Check for a scripted prelude
in `_run_conversation_turn` before dispatch. Reject unsupported preludes
with a visible error because `play_prelude` runs after this branch.

| New or changed module | Responsibility |
| --- | --- |
| **New** `agent/bladerunner_runtime.py` | Resolve the session binding, prepare the profile rules and current input, call `run_turn`, finalize one result and retire stale sessions. |
| **New** `agent/transports/acp_stdio.py` | Own the child, one stdout reader, serialized writes, JSON-RPC ID correlation, reverse requests, bounded timeouts, stderr redaction and shutdown. |
| **New** `agent/transports/acp_session.py` | Implement `ensure_started`, `run_turn`, `request_interrupt`, `set_model` and `close`. Handle new, resume, replay and process loss. |
| **New** `agent/transports/acp_event_projector.py` | Convert updates into progress callbacks, a public final reply, tool summaries, usage and a terminal outcome. Never write the DB here. |
| **New** `agent/transports/acp_hermes_tools.py` and `approval/acp.py` | Bind reverse MCP and permission requests to the active profile, session and turn. See §5. |
| **New** `agent/acp_turn_store.py` and changed `agent/turn_facade.py` | After acquiring the lease, claim the source event before turn setup writes the input. Return the recorded outcome on duplicate ingress. Record vetoes and pre-dispatch failures too. See §6. |
| **New** `agent/external_turn.py`, changed `agent/codex_runtime.py` | Extract only shared result handling from `_transform_codex_reply`, `_persist_projected_messages`, `_finish_codex_turn` and `_turn_result`. Preserve Codex thread IDs, usage, compaction and fallback logic in Codex. Run Codex parity tests before enabling ACP. |
| `agent/interrupt_control.py`, [`run_agent.py`][cleanup], `gateway/run_agent_cache.py` | Route stop to the active ACP session. Queue redirects until it terminates. Release that session in `release_clients()` and `close()`. Reap the shared child when its owner exits. |

The adapter returns final text, projected rows, tool iterations, measured
usage where available, stop reason, error and interruption state. Keep the
public Hermes result fields, including `completed`, `partial`, `interrupted`,
`messages`, `final_response`, `api_calls` and `agent_persisted`. Count one
external request for a dispatched turn, zero before dispatch. Keep this
distinct from the number of model calls inside Bladerunner.

### 3.3 Prepare context once

1. Keep [`build_turn_context`][context], the user-row write, memory lookup,
   channel policy and `pre_llm_call` veto. Add a runtime-specific composition
   function in `agent/prompt_builder.py`. It returns the profile's stable
   SOUL and standing instructions, plus permitted skill names. Exclude
   Hermes's shell guidance, full tool catalog and project file scan.
2. Send stable text in `session/new._meta.rules`. Set
   `BLADERUNNER_SYSTEM_PROMPT_LABEL` to the validated profile name.
   [Bladerunner appends rules on creation][rules]. A full
   `systemPromptOverride` would discard the harness's tool instructions.
   Keep a hash of stable rules with the binding. Start a fresh session when
   they change because a warm attach does not reapply rules.
3. Send the clean current input as ACP prompt blocks. Send current user
   preferences, bounded memory recall and turn-specific plugin or channel
   notes once via the proposed `x.ai/turnContext` field in §4. Treat recall
   as reference data. Do not append the same notes to the stored user row.
4. In [`agent/turn_context_compaction.py`][compaction], return the unchanged
   turn state before idle compression, preflight compression and cold pruning
   for this mode. Route explicit compaction to Bladerunner when supported.
   A compaction notice updates accounting without rotating Hermes history.
5. Keep memory sync and review triggers for completed turns.
   In `agent/background_review.py`, run model-backed reviews in fresh ACP
   sessions. Permit only the requested memory or skill maintenance tools.
   Disable review recursion and honor the cron review opt-out. Report any
   feature that requires an unavailable auxiliary model.

## 4. Bladerunner changes

Keep the ACP agent independent of Hermes. Two additions make the personal
context boundary enforceable. Both are opt-in. Their names below define the
proposed wire contract. The existing binary does **not** implement them.

### 4.1 Add an explicit client-managed context mode

Start a dedicated child with the following argument vector.

```sh
bladerunner agent --no-leader --client-managed-context stdio
```

The new flag makes the ACP client responsible for personal context and
recurring work. Require a local agent. Reject a launch that would attach to
a shared leader. Set a private home and the profile label in the child
environment. Pass only required environment values. Keep platform tokens,
Hermes credentials and unrelated profile homes out of the child environment.

| Bladerunner file or module | Change on the runtime branch |
| --- | --- |
| [`AgentArgs`][args] and [`run_agent_command`][launch] | Add the flag and pass it through `AgentConfig` and runtime resolution. Agent mode currently sets `cli_no_memory: false`. Set it to true in this mode and preserve it across reloads. |
| `xai-grok-shell/src/agent/config.rs`, `agent/mvp_agent/agent_ops.rs`, `agent/subagent/handle_request.rs` | Carry the policy into creation, cold resume, agent rebuild and child tasks. Reject conflicting overrides. Keep the ordinary model catalog, project trust, sandbox and deny rules. |
| `session/acp_session_impl/spawn.rs`, `session/agent_rebuild.rs`, [`AgentDefinition`][definition] and `xai-grok-agent/src/builder.rs` | Suppress native recall, memory tools, flush/dream, local skill discovery, skill loading and native scheduling tools. Skip restoration of local scheduled jobs. Reuse `discoverSkills=false` and the existing memory opt-out. Apply limits after default tools are added and on rebuild. |
| `agent/mvp_agent/mod.rs`, `session/acp_session_impl/prompt_build.rs` and `session/compaction.rs` | Preserve the client rules through a model change, compaction and resume. Keep one copy of project instructions. |
| `xai-grok-agent/src/prompt/context.rs` and `templates/prompt.md` | When the flag is set, describe a client that can relay questions. Remove the assumption of a local CLI or absent human for this mode. Regenerate the bundled template with the existing project script. |
| [`acp_agent.rs`][acp-agent] and [`session_setup.rs`][setup] | Advertise the capability on initialization. Return the effective policy on new, resume and load. Verify the actual applied settings. Refuse a requested policy that cannot be enforced. |
| `session/acp_mcp.rs`, `session/acp_session_impl/spawn.rs` and `session_setup.rs` | Keep the reverse MCP transport. On resident attach, replace the old registration and invalidate stale clients before accepting work. Cold spawn already reads the registration from session metadata. |

Add `_meta["x.ai/clientContext"]` to the initialize result with
`{"version": 1, "turnContext": true}`. Each session result reports the
effective policy under the same key. This example shows an ask-mode session.

```json
{
  "version": 1,
  "memory": false,
  "skillDiscovery": false,
  "scheduler": false,
  "permissionMode": "ask"
}
```

Hermes checks both responses before the first prompt. A missing capability,
an enabled personal subsystem or a broader permission mode stops the turn.
A malformed profile must fail explicitly in this mode. The ordinary
[profile parser][profile-parser] can otherwise fall back to the default agent.

For a tool-restricted job, translate the permitted execution tools into
`agentProfile.tools` and `disallowedTools`. Enforce the intersection with
local policy on every rebuild, including child tasks and hosted tools.
An empty `tools` list means inherit in Bladerunner. Never use it to mean
deny all. Reject jobs whose restrictions cannot be represented safely.

### 4.2 Add per-turn reference context

Accept optional `session/prompt._meta["x.ai/turnContext"]` as an array of
plain text reference blocks. Validate size and type before admission. Limit
the combined UTF-8 text to 32 KiB initially. Hermes drops low-ranked recall
first and records truncation. Required policy never depends on these blocks.

Thread the blocks through `SessionCommand::Prompt`, the queued prompt and
`session/acp_session_impl/{run_loop,turn,sampler_turn}.rs`. Include them
as delimited reference material in each model request for this prompt only.
Keep them outside the durable chat, user echo, summaries, logs and replay.
Discard on every terminal path, including cancellation. They confer no
permissions. The provider still sees the blocks and generated answers can
quote them.

### 4.3 Keep the rest of the protocol

Reuse [model selection][model], [reverse MCP][mcp], permission requests,
streaming, [prompt IDs][prompt-id] and [durable turn completion][terminal].
No Hermes state, platform adapter, profile file parser or new listener
belongs in the Rust harness. Ordinary editor sessions, direct TUI sessions
and coding hubs keep their current defaults.

## 5. The wire contract

### 5.1 From a message to a reply

1. Start the child on demand in the trusted workspace. Send `initialize`
   with ACP v1. Require session load, the new context contract and existing
   `_meta["x.ai/mcp/sdk"] == true`. Leave filesystem and terminal client
   capabilities off so tool execution stays inside Bladerunner.
2. Reserve an opaque reverse-server ID before session creation. Handle
   MCP initialization and discovery while the new-session RPC is pending.
   Example `session/new` parameters follow.

```json
{
  "cwd": "/work/api",
  "mcpServers": [],
  "_meta": {
    "rules": "You are Jules. Give Tony a short update when the build changes.",
    "agentProfile": {
      "name": "jules",
      "description": "Build and release assistant",
      "discoverSkills": false
    },
    "yoloMode": false,
    "autoMode": false,
    "x.ai/mcp/servers": [
      {"name": "hermes", "serverId": "srv_84af"}
    ]
  }
}
```

3. Bind the returned `sessionId` to the current Hermes session and server
   ID. Check policy and required tool discovery. Read offered model options.
   Use `session/set_config_option` with `configId="model"` and the exact slug.
   Verify the returned selection. A denied or missing model fails visibly.
   Use the same operation for `/model` without replaying history.
4. Record the turn as described in §6. Send one `session/prompt`. Example
   parameters for a later message in the same conversation follow.

```json
{
  "sessionId": "0194237c-2145-7738-9917-ce431428f429",
  "prompt": [{"type": "text", "text": "Did the build recover?"}],
  "_meta": {
    "promptId": "21f3145a-19bd-4163-a81c-f69b31bf50d7",
    "x.ai/turnContext": [
      "Recalled project note. The last failed build was 413."
    ]
  }
}
```

5. Continue to read while tools or approvals are pending. Route updates
   by child generation and session ID. Verify `promptId` wherever supplied.
   Match a JSON-RPC response to its request ID. Reject unbound requests and
   stale events. Unsupported attachments produce a visible error before
   dispatch. Preserve supported multimodal blocks.
6. The prompt response ends the live turn. Record its stop reason and
   measured usage. Persist once, run allowed post-turn work and let the
   originating Hermes surface deliver the answer. Keep the chat session
   for the next turn. Close a one-shot cron session with `session/close`.

### 5.2 Events, approval and cancellation

| Incoming event | Hermes action |
| --- | --- |
| `agent_message_chunk` | Forward text via Hermes's stream callback, respecting held output transforms. Group by message ID when present. Treat text before a subsequent tool round as interim. |
| `tool_call`, `tool_call_update` | Merge by `toolCallId`, issue progress callbacks, count completed work and store redacted summaries. Never execute an observed tool call again. |
| `agent_thought_chunk`, `plan` | Drop private reasoning from the public transcript and logs. Forward supported plan updates separately. |
| `session/request_permission` | Route the original offered options to the authorized recipient. Resolve the pending reverse RPC exactly once. |
| `_x.ai/mcp/sdk_call` | Dispatch the embedded MCP request to the session's bound Hermes tools. |
| `session/prompt` result or error | Use the last public answer segment, stop reason and usage. Keep an empty answer empty. Mark refusal, limit, error and cancellation distinctly. |
| Replayed `turn_completed` | Reconcile the outstanding prompt by `prompt_id`. Never emit a second reply from replay. |

**Approval routing is new work.** The [Codex integration][codex-approval]
normally denies unanswered gateway and cron requests. Adapt the existing
[Hermes approval registry][gate] for external requests. Use the notifier
registered by [`gateway/run_turn_runner.py`][notify] and extend
`gateway/run_turn_runner_approval_transport.py` to carry the offered choices
and request ID. The gateway owns the card and its authenticated response.
Forward separate workers' requests through the worker channel. A standalone
cron process without a connected approval route denies immediately.

Show the tool, redacted arguments, workspace, initiating surface and deadline.
Use the originating chat and thread, the configured home channel for
scheduled work, or the interactive CLI callback. Require an authorized
approver for that profile and exact request. For an API request without
an authenticated responder, deny. Bind the request to the child generation,
session, prompt and reverse RPC ID. A stale card cannot authorize new work.

Offer **allow once** and **deny** only when supported. Return the original
ACP option ID. Add session grants only when the offered option and the
Hermes policy agree on scope. Never promote a one-time grant to a persistent
one. Default to `ask`. Explicit `auto` or `always-approve` selections map
to `autoMode` or `yoloMode` respectively, subject to harness policy.
Use the shorter of the configured approval deadline and the remaining turn
budget. Keep the watchdog informed while a real request is open. On expiry,
deny and notify the owner. On disconnect or stop, withdraw the card.

For `/stop` or redirect, send `session/cancel`, resolve pending permissions
as cancelled and wait for the original prompt's [terminal response][cancel].
A quiet socket proves nothing. If completion wins the race, retain its real
result. If the deadline passes without a result, quarantine the turn under
§6 before any replacement can run.

### 5.3 Personal tools over the existing reverse channel

Register `x.ai/mcp/servers` as shown above. The [Rust bridge][bridge] carries
an MCP request and its response inside an ACP reverse request. The Rust
constant is `x.ai/mcp/sdk_call`. The [wire method][extensions] has a leading
underscore. No TCP port, external MCP daemon or shared bearer token is needed.

Implement `initialize`, `ping`, `tools/list` and `tools/call` in the Hermes
process. Preserve the inner and outer JSON-RPC IDs independently. The bridge
drops ID-less MCP notifications, including `notifications/initialized`.
Avoid dependencies on elicitation, server push or a second handshake.
Complete personal-tool authorization within the MCP deadline or deny.

| Exposed operations | Execution and limits |
| --- | --- |
| `memory_search`, `memory_get`, `memory_save`, `session_search` | Use the live agent's memory manager, selected plugin and profile store. Respect read/write restrictions and provider limits. |
| `skills_list`, `skill_view` | Return only skills permitted for the profile, surface and job. |
| `cron_list`, `cron_create` | Use Hermes's job API. Restrict creation to approved agent prompts and destinations. Reject shell scripts, executable overrides and permission changes. |
| `send_message` | Explicit additional delivery through Hermes. Require a permitted destination. The normal final reply stays with the gateway. |
| `a2a_call` | Send one approved task to a named remote Hermes gateway. Return the untrusted result to the same turn. |
| `delegate_task` | Enqueue a bounded task in the target profile under §7. Never change the current child's working directory to impersonate another profile. |

These are adapter names. Map them explicitly to handlers. Intersect the
list with Hermes's enabled tools and the job's restrictions at discovery
**and** invocation. The registration maps to a single session on one child.
Bind the live agent and its authority for the active turn only. The model
cannot select a source profile or provide an authorization token.

The reader must remain free to accept cancellation and other responses.
Run handlers on bounded workers with the owning Hermes context. Revoke
bindings at close or child exit. Suppress reverse tools in coding subagents
unless the same limits can be enforced. A shell with access to another
profile's files would bypass these checks. Use isolated workspace and home
mounts or separate OS identities where profiles have different trust levels.
A distinct working directory alone offers no isolation.

## 6. Persistence and recovery

Follow the [Codex thread binding][binding] pattern, with a separate turn
record for work that may already have run. Add the binding key to
[`persistence/workers/vocabulary.py`][vocabulary] in `SIDECAR_KEYS`.
Extend the session repository, its [SQLite implementation][store] and
worker RPCs with claim, dispatch, commit and reconciliation operations.
The database owner migrates the schema. Workers use their existing
session-scoped persistence handle.

| Record | Key and contents |
| --- | --- |
| Session binding in `sessions.model_config.bladerunner_acp` | ACP session ID, canonical workspace, profile identity, policy and rules fingerprints, last confirmed model. Publish only after the transcript commit. |
| New `acp_turns` in the profile's state DB | Unique origin key, Hermes session and turn IDs, ACP session ID, unique prompt UUID, state, outcome and delivery state. Save before the first write to the child. |
| New `acp_effects` in the same DB | Prompt UUID, tool invocation identity, operation, validated argument digest, status and safe receipt for each mutating Hermes tool. Never store secrets or raw permission tokens. |

Use the originating platform message ID and route, cron job ID and scheduled
occurrence, or a durable local submission ID as the origin key. Claim it
before inserting a user row. If the surface has already stored the input,
link its existing row. Bind the returned ACP session before sending the
prompt. `promptId` correlates events. Reusing it can still execute twice.

| Last known state | Required behavior |
| --- | --- |
| `prepared` | No write attempted. Retry is safe. Commit `dispatched` before attempting the write. |
| `dispatched` | A write may have reached Bladerunner. After interruption, pause the session and reconcile by replay. Never resubmit on timeout. |
| `recorded` | The transcript and terminal outcome are durable. Resume outstanding delivery only. Never rerun the prompt to regenerate an answer. |
| `delivered` | Ignore duplicate ingress. Return the existing receipt where the caller expects a response. |
| `review` | The prompt, tool effect or delivery cannot be confirmed. Show the owner the affected task, evidence and explicit resolve or reissue actions. Reissue creates a new ID. |

For ordinary process replacement, use `session/resume` when advertised.
It attaches without transcript replay. Supply fresh reverse-tool registration
and verify the policy. Use `session/load` when resume is unavailable or
the session has unconfirmed work. Buffer replay separately. Match the persisted
[`turn_completed`][terminal] event by session and `prompt_id`. Reconstruct
only missing rows from the matching prompt. A terminal event confirms how
the turn ended. It does not prove delivery or reverse a shell side effect.

If replay is incomplete, the terminal is absent, a transcript flush fails
or an effect remains unresolved, move the affected record to review.
Never infer success from silence. For a missing idle session with only
settled turns, notify the user and create a new session. Seed a bounded,
redacted selection of prior user and public assistant rows once as reference
data. Exclude the current input, private reasoning and executable tool calls.
Handle an intentional rules change the same way.

The Hermes agent owns the transcript write. Keep the per-row persistence
markers and set `agent_persisted=True` so the gateway cannot insert a second
user row. Commit projected rows, binding and outcome together through the
session store. If the store cannot provide one transaction, use unique row
IDs and reconcile a partial commit before allowing the next turn. Trigger
memory sync and reviews once per committed turn.

For `cron_create`, `memory_save`, explicit sends and delegation, reserve the
effect before dispatch. Reuse a confirmed receipt on a duplicate request.
Use a downstream idempotency key when available. A new MCP connection's
request ID alone cannot identify a prior effect. If the downstream service
cannot confirm an ambiguous write, require review. Apply the same rule to
final message delivery. Track `pending → sending → confirmed` independently
from execution. After an interrupted send, check the platform receipt before
retrying. Edit an existing streamed message when its ID is known.

## 7. Assistants migration

Use `bladerunner hermes migration export HOME EXPORT` and
`bladerunner hermes migration import EXPORT STAGE`. Both support
`--dry-run`. Write owner-only bundles with a manifest, source session IDs
and checksums. Import into staged, inactive profiles. Repeating an identical
import preserves edits. A different snapshot needs a new destination.

The [offline exporter and importer](../hermes/bladerunner_acp/migration.py)
read the original data format directly from a frozen installation. The old
binary can stay intact. The importer uses the profile-specific cron store,
records pending items and defers activation to the owner.
[Gateway services](../hermes/bladerunner_acp/gateway.py) supervise approved
streams and process assignments. See the [operator guide](../hermes/README.md)
for exact commands. The table describes the cutover requirements. Section 9
identifies remaining gaps.

| Source | Destination and conversion |
| --- | --- |
| [Assistant registry][roster] and saved session | Keep the name by default, current workspace, original history location, active state and Chief designation. Read permission flags from the registry and model from session metadata. Flag unavailable models. Default to ask if unattended approval cannot be verified. |
| `SOUL.md`, `USER.md`, `AGENTS.md` | Profile `SOUL.md`, `memories/USER.md` and a profile-local `AGENTS.md` included by the new rules builder. Preserve the project's own file separately. |
| `memory/MEMORY.md`, worker notes and other files | Import deduplicated entries into `memories/MEMORY.md` within Hermes limits. Archive the complete originals and report overflow, worker notes and unmapped files. |
| Saved conversations and media | Archive transcripts and media before demotion restores normal retention. Import supported rows into search under an archive ID. Keep the rest as linked files. The first live conversation starts fresh. |
| `heartbeat_minutes` and `HEARTBEAT.md` | Copy the checklist and create one interval job that rereads it. Zero disables the job. Skip empty or heading-only checklists without inference. Coalesce missed runs. |
| `[[monitor]]` | One job per name and interval. Preserve the prompt and workspace. Default to fresh sessions. For a continuity-dependent job, bind a dedicated conversation to its job ID and serialize firings. Report this choice per job. |
| `[[watch]]` | A supervised Hermes gateway plugin runs the approved command in the target workspace under its execution restrictions. Queue output lines as untrusted events, cap bursts and report restarts or gaps. Never silently convert a stream to polling. |
| `BRIEFING.md` | Preserve the file. A profile job refreshes it and a home-channel status command reads it without starting inference. |
| Project and team hubs | Report old memberships. Ordinary coding sessions retain theirs. Personal profiles get no implicit hub access. Future `hubd` access is a separate opt-in. |
| Queued, claimed and `review/` work | Export all three sources with provenance. Resolve each item as completed, discarded or explicitly reissued. Block activation on unresolved items. |

### Chief and delegation

Make the Chief the default Hermes profile. Reserve cross-profile
`delegate_task` for the configured Chief. Validate the target against an
allowlist at the sender and recipient. Record a durable assignment ID in
the recipient's queue before acknowledging acceptance. The recipient starts
a separate Hermes turn with its own identity, memory, approvals, workspace
and model. Return status and a redacted result to the requester. Reuse
§6 for retries and review. Prevent cycles and bound parallelism.

Same-profile personal delegation uses a fresh child conversation.
Bladerunner's coding workers retain `@work`. Neither path grants access to
another profile by switching directories. A Chief change revokes the old
Chief's authority and sends obsolete queued work to review.

### Cutover and rollback

1. Inventory all active and demoted profiles. Rehearse import and compare
   file checksums, memory counts, job definitions, watch commands, permission
   flags and outstanding work. Test with delivery and schedules disabled.
2. Freeze new assignments and triggers for the selected profile on the old
   build. Wait for active turns to finish and stop background commands.
   Save the final profile, permissions, duties, session and media bundle.
   Keep the original registry intact. If an operator has already demoted a
   profile, [check for new review files][demotion]. On a Chief change,
   rescan every affected recipient.
3. Import the final snapshot into a new directory. Resolve the report, then activate exactly one
   scheduler and one inbound route. Start with a low-risk profile and
   move the Chief last. Preserve the original files and old binary.
4. After the last transfer, run `bladerunner assistant startup off` with the
   old binary. Verify that a reboot starts only the Hermes gateway for
   personal work.
5. To roll back, pause Hermes ingress, jobs and watchers, settle in-flight
   records, export new notes and reconcile changes. Restore the old binary
   and its matching frozen home before you enable its triggers.
   Switching to stock Hermes is a separate option that requires its own
   configured provider. It does not restore the old assistant.

## 8. Bladerunner removal branch

Start this branch immediately. Keep the ACP changes independently testable
on a build that still has Assistants. The removal concerns the personal
service within Bladerunner. The general leader also serves editors,
headless clients and the TUI.

| Area | Remove | Preserve |
| --- | --- | --- |
| `xai-grok-shell/src/assistant/`, `lib.rs`, pager binary and CLI | Profile registry, supervisor, heartbeats, monitor/watch configuration, startup installer, `bladerunner assistant …` commands | Normal agent launch and the offline export tool under hermes/ |
| `agent/mvp_agent/`, `agent/handlers/session.rs`, `session/handle.rs`, `session/acp_session_impl/`, `session/agent_rebuild.rs` | Promotion, special attach/generation checks, profile prompt and memory overrides, watch startup and assistant-only wake behavior | Ordinary ACP lifecycle, prompts, memory, coding tools and workers |
| `session/persistence.rs`, `leader/mod.rs` | Promoted-session retention, special deletion guards and assistant ownership checks | Default cleanup, session files, shared leader IPC, relay and reconnect |
| `xai-grok-tools/src/implementations/grok_build/{agent_hub,scheduler}/`, shell `session/hub.rs` | Assistants hub, Chief authorization, `op=assign`, queue and assistant-only scheduler exceptions | Project hubs, DMs, mentions, `@work`, generic scheduler and Monitor tool |
| `xai-grok-pager/src/app/`, `slash/commands/` | `assistant_home.rs`, `assistant_picker.rs`, `dispatch/assistant.rs`, shortcuts, briefing and routing, `/promote`, `/demote`, `/chief`, `/assistants` | Regular Home, resume, worktrees, SSH and new conversations |
| Docs, tests and packaging | Replace [the old guide][assistants] with migration instructions, retire obsolete service tests after porting their guarantees | Release notes, export instructions, session compatibility fixtures and general leader tests |

Never delete user profile directories, session media or saved hub files
during upgrade. Older hub data must be readable or explicitly archived.
Do not interpret old team assignments as project messages.

## 9. Release packaging and verification

The Bladerunner repository contains both sides. The release workflow
builds the Rust CLI and then runs [hermes/build.py](../hermes/build.py)
on Apple Silicon macOS and x86_64 Linux. It checks the source hash and
license, applies the [pinned patch series](../hermes/README.md#build-and-test),
and installs the local [ACP implementation](../hermes/bladerunner_acp/).
The upstream Python, Node.js, uv and WhatsApp lock files select the runtime
components.
Every release includes all platform plugin directories and supported
messaging extras, including the upstream Linux-only Matrix dependencies.

The installer, Homebrew and updater carry the same `bundled/hermes/` tree.
The [launcher](../packages/coding-agent/xai-grok-pager-bin/src/hermes.rs)
checks the CLI version and archive digest before first use. It expands
regular files in a private temporary directory and publishes the runtime
under its digest. A new release can coexist with an older running child.
The packer bounds the compressed file at 256 MiB and the extracted
runtime at 1 GiB and 100,000 files. CI also checks the complete release
against the existing installer limits. Linux checks the measured native
library requirements when the user invokes Hermes. The base CLI retains
its glibc 2.17 floor.

### Checks on this branch

- The [smoke test](../hermes/tests/smoke.py) runs the real Hermes facade
  and Bladerunner stdio agent with a local model and a simulated gateway
  approval. Check memory lookup, ephemeral context, repeated submissions,
  transcript recovery after a lost receipt and a scheduled turn.
- The [fixture tests](../hermes/tests/test_runtime.py) cover cancellation,
  replay filtering, duplicate writes, uncertain effects, watch input,
  migration, review and Chief delegation. Rust tests cover the reference
  lifetime and archive extraction. Run the existing project hub, SSH,
  installer, update and Homebrew suites.
- CI compares installed adapters with the pinned source and tests the
  extracted runtime. Channel behavior stays under upstream coverage.
  Live account tests and a real migration remain separate cutover steps.

### Private dashboard and agent checks

The Mac mini hosts the private HTTPS app. The Chief and Studio have separate
gateway identities and history, even if each uses the default profile. A
human can open a Studio chat through the saved gateway connection. The
Chief needs a separate, approved A2A request to ask Studio a question.
The recipient gets the question without private context or tool permissions.

A model endpoint can establish availability only. The
[shared policy](../hermes/README.md#shared-model-policy) uses the source
ACP catalog and exact model names. The gateway filters saved choices and
pool members before a probe. It checks permission again before dispatch.
The child has its own restricted allowlist. Local Auto stops if no local
model is available. Only Local Or Codex permits automatic cloud fallback.

- [Policy tests](../hermes/tests/test_policy.py) cover a stale picker,
  reconnect, provider state and denied turns from interactive, scheduled,
  delegated and messaging sources. The smoke test checks actual probe and
  prompt counts after revocation and restart.
- [Dashboard checks](../hermes/tests/dashboard.cjs) use an isolated profile.
  Check both contacts, separate drafts, prior conversations and the approval
  deadline on the installed app. Include one approved handoff and verify
  one recipient turn. A narrow browser test cannot verify a phone lock or
  home screen install.
- [Network tests](../hermes/tests/test_network.py) include a local BlueBubbles
  webhook. Test real accounts separately. Record browser, worker and gateway
  destinations for the exact channels and actions exercised.

### Current limits

Sections 3–8 describe the target contract. The implemented transport accepts
text turns. Reverse tools expose the operations in
[services.py](../hermes/bladerunner_acp/services.py). External memory sync
runs after completed turns. Automatic memory and skill review forks stay
off until they can be restricted to maintenance tools. Hermes owns
delivery. A local receipt cannot certify external delivery after a crash.

The importer archives legacy conversations and attachments as files.
Search does not index them. Monitors use fresh conversations. The owner
must approve watch commands as explicit argument lists. The Chief receives
a queue receipt and the recipient retains its completion status. Local queue
result forwarding and same-profile personal delegation remain open.
Remote A2A workers return results directly to the Chief. See the
[browser and worker setup](../hermes/README.md#browser-and-remote-workers)
for credentials, the Webapp listener, and per-turn model selection.
Before cutover, test a real sender and its approval route, restart during
delivery, audit each disabled duty and rehearse rollback on a frozen copy.

## 10. Source baseline

Reviewed [Hermes `b75a06d8`][hermes] and Bladerunner `e3926e16`.
Hermes links below are pinned. Bladerunner links refer to this checkout
except for the removed Assistants implementation, which uses the baseline.

[hermes]: https://github.com/NousResearch/hermes-agent/tree/b75a06d8ae6be0285858e741ccbdb9eb6242167e
[cleanup]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/run_agent.py#L984-L1025
[notify]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/gateway/run_turn_runner.py#L1281-L1298
[vocabulary]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/persistence/workers/vocabulary.py#L69-L81
[store]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/persistence/sqlite/conversation/sessions.py#L553-L558
[dispatch]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/conversation_loop.py#L1615-L1647
[facade]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/turn_facade.py#L114-L214
[codex-session]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/transports/codex_app_server_session.py#L215-L322
[projector]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/transports/codex_event_projector.py
[codex-run]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/codex_runtime.py#L757-L910
[generic]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/acp_client.py#L514-L585
[codex-mcp]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/transports/hermes_tools_mcp_server.py#L61-L75
[resolver]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/hermes_cli/runtime_provider.py#L1393-L1437
[agent-init]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/agent_init.py#L2062-L2133
[gateway]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/gateway/run.py#L2086-L2098
[cron-preflight]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/cron/scheduler_preflight.py#L98-L131
[cron]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/cron/scheduler.py#L2273-L2349
[context]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/turn_context.py#L1550-L1782
[compaction]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/turn_context_compaction.py#L133-L150
[codex-approval]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/codex_runtime.py#L697-L740
[gate]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/approval/gate.py#L145-L337
[binding]: https://github.com/NousResearch/hermes-agent/blob/b75a06d8ae6be0285858e741ccbdb9eb6242167e/agent/codex_runtime.py#L570-L611
[args]: ../packages/tui/xai-grok-pager/src/app/cli.rs#L442
[launch]: ../packages/coding-agent/xai-grok-pager-bin/src/main.rs#L1107
[definition]: ../packages/agent/xai-grok-agent/src/config.rs#L829
[rules]: ../packages/coding-agent/xai-grok-shell/src/agent/mvp_agent/mod.rs#L1167
[acp-agent]: ../packages/coding-agent/xai-grok-shell/src/agent/mvp_agent/acp_agent.rs#L447
[setup]: ../packages/coding-agent/xai-grok-shell/src/agent/mvp_agent/session_setup.rs#L231
[profile-parser]: ../packages/coding-agent/xai-grok-shell/src/upload/turn.rs#L286
[model]: ../packages/coding-agent/xai-grok-shell/src/agent/handlers/config_option.rs
[mcp]: ../packages/coding-agent/xai-grok-shell/src/session/acp_mcp.rs
[prompt-id]: ../packages/coding-agent/xai-grok-shell/src/agent/mvp_agent/acp_agent.rs#L1570
[terminal]: ../packages/coding-agent/xai-grok-shell/src/session/turn_completion.rs
[bridge]: ../packages/coding-agent/xai-grok-mcp/src/acp_transport.rs
[roster]: https://github.com/tginart/bladerunner/blob/e3926e16/packages/coding-agent/xai-grok-shell/src/assistant/mod.rs#L29
[demotion]: https://github.com/tginart/bladerunner/blob/e3926e16/packages/coding-agent/xai-grok-shell/src/assistant/mod.rs#L436
[relay]: ../packages/coding-agent/xai-grok-shell/src/agent/server.rs#L507
[assistants]: https://github.com/tginart/bladerunner/blob/e3926e16/docs/assistants.md
[cancel]: https://agentclientprotocol.com/protocol/v1/prompt-turn#cancellation
[extensions]: https://agentclientprotocol.com/protocol/v1/extensibility
