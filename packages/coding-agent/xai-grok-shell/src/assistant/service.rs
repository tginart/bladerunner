//! Purpose: Keep promoted conversations subscribed after the terminal exits.
//! Input: The registry, local ACP events and editable schedules.
//! Output: Turns in the original session, with its normal tool permissions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use xai_grok_tools::implementations::grok_build::{
    agent_hub::store, scheduler::types::ScheduledTask,
};

use super::{Assistant, list, lock_file, root, write};
use crate::leader::{
    ClientCapabilities, ClientMode, LeaderConnection, LeaderEnvUrls, connect_or_spawn,
    extract_interaction_resolved_tool_call_id, extract_interaction_tool_call_id,
    extract_session_id, is_interaction_request,
};

const POLL: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    heartbeat_minutes: u64,
    #[serde(default, rename = "monitor")]
    monitors: Vec<Check>,
    #[serde(default, rename = "watch")]
    watches: Vec<Watch>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Watch {
    pub command: String,
    pub description: String,
}

pub(crate) fn watches(a: &Assistant) -> Result<Vec<Watch>> {
    let cfg: Config = toml::from_str(&fs::read_to_string(a.dir().join("config.toml"))?)?;
    let mut commands = std::collections::HashSet::new();
    for watch in &cfg.watches {
        ensure!(
            commands.insert(watch.command.trim()),
            "Duplicate monitor command"
        );
    }
    Ok(cfg.watches)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    name: String,
    prompt: String,
    every_minutes: u64,
}

/// Purpose: Start the user's single service without a terminal.
/// Input: The current executable. Output: A detached process or the existing owner.
pub fn start() -> Result<()> {
    ensure!(
        xai_grok_sandbox::requested_confinement_profile().is_none(),
        "The leader cannot preserve this sandbox"
    );
    let lock = lock_file(&root(), "service.lock")?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(()) => drop(lock),
    }
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root().join("service.log"))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["assistant", "service", "detached"])
        .current_dir(root())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[allow(clippy::disallowed_methods)]
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Purpose: Let a concurrent start lose the race without a second subscriber.
/// Input: The service lock. Output: A single owner or a clean exit.
pub async fn run_detached() -> Result<()> {
    let lock = lock_file(&root(), "service.lock")?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(()) => {}
    }
    serve(lock).await
}

/// Purpose: Let the login job take over when the detached owner exits.
/// Input: The same lock that protects detached starts.
/// Output: One owner. A successful early exit would disarm crash recovery.
pub async fn run() -> Result<()> {
    let lock = lock_file(&root(), "service.lock")?;
    let lock = tokio::task::spawn_blocking(move || {
        lock.lock()?;
        Ok::<_, std::io::Error>(lock)
    })
    .await??;
    serve(lock).await
}

/// Purpose: Reconcile desired sessions with live connections.
/// Input: The exclusive service lock. Output: One task per active profile.
/// Note: Separate connections isolate driver choice, errors and permissions.
async fn serve(_lock: fs::File) -> Result<()> {
    let mut running: HashMap<String, (Assistant, tokio::task::JoinHandle<()>)> = HashMap::new();
    loop {
        let all = list()?;
        running.retain(|_, (profile, task)| {
            if task.is_finished()
                || !all.iter().any(|current| {
                    current.id == profile.id
                        && current.active
                        && current.generation == profile.generation
                        && current.yolo == profile.yolo
                        && current.auto == profile.auto
                })
            {
                task.abort();
                return false;
            }
            true
        });
        for a in all.into_iter().filter(|a| a.active) {
            running.entry(a.id.clone()).or_insert_with(|| {
                let handle = tokio::spawn(maintain(a.clone()));
                (a, handle)
            });
        }
        if running.is_empty() {
            return Ok(());
        }
        sleep(POLL).await;
    }
}

async fn maintain(a: Assistant) {
    loop {
        if let Err(e) = subscribe(&a).await {
            let reason = format!("Unavailable · {e:#}");
            if let Err(err) = write(&a.dir().join("status"), reason.as_bytes()) {
                eprintln!("{}: {err}", a.name);
            }
        }
        sleep(Duration::from_secs(10)).await;
    }
}

/// Purpose: Attach to a conversation without a transcript replay.
/// Input: A saved assistant. Output: A subscription until disconnect or demotion.
async fn subscribe(a: &Assistant) -> Result<()> {
    let hub = store::Hub::open(&crate::session::hub::hubs_root(), "assistants")?;
    if let Some(task) = hub.meta()?.assignments_in_flight.get(&a.id) {
        finish_assignment(&hub, &a.id, task.id, Outcome::Review(a.dir().as_path()))?;
    }
    a.check_folder()?;
    if a.yolo {
        ensure!(
            crate::util::config::effective_yolo_for_launch(true, None, None).yolo,
            "Policy no longer permits always-approve"
        );
    }
    watches(a)?;
    ensure!(
        crate::session::persistence::session_exists_for_cwd(&a.id, &a.original.to_string_lossy()),
        "Session history missing in {}",
        a.original.display()
    );
    let cfg = crate::config::load_effective_config().map_err(|e| anyhow!("{e}"))?;
    let agent =
        crate::agent::config::Config::new_from_toml_cfg(&cfg).map_err(|e| anyhow!("{e}"))?;
    let urls = LeaderEnvUrls::from(&agent.grok_com_config);
    let caps = ClientCapabilities {
        yolo_mode: a.yolo,
        auto_mode: a.auto,
        ..Default::default()
    };
    let mut conn =
        connect_or_spawn("bladerunner-assistant", ClientMode::Stdio, &urls, caps).await?;
    request(
        &conn,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{},
        "_meta":{"clientType":"bladerunner-assistant","clientVersion":env!("CARGO_PKG_VERSION")}}),
    )?;
    let mut driver = Driver::default();
    wait_for(&mut conn, 1, &a.id, &mut driver).await?;
    request(
        &conn,
        2,
        "session/load",
        json!({"sessionId":a.id,"cwd":a.cwd,"mcpServers":[],
        "_meta":{"noReplay":true,"yoloMode":a.yolo,"autoMode":a.auto,"assistantGeneration":a.generation}}),
    )?;
    let response = wait_for(&mut conn, 2, &a.id, &mut driver).await?;
    let actual = &response["_meta"]["assistant"];
    ensure!(
        actual["sessionId"] == a.id
            && actual["generation"] == a.generation
            && actual["cwd"] == json!(a.cwd)
            && actual["yolo"] == a.yolo
            && actual["auto"] == a.auto,
        "The leader did not confirm the assistant, working directory and permissions. Check the leader version and permission settings."
    );
    drive(a, &hub, &mut conn, driver).await
}

fn request(conn: &LeaderConnection, id: u64, method: &str, params: Value) -> Result<()> {
    conn.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())?;
    Ok(())
}

async fn receive(conn: &mut LeaderConnection) -> Result<Value> {
    let line = conn.recv().await.context("Leader disconnected")?;
    Ok(serde_json::from_str(&line)?)
}

/// Purpose: Preserve driver-only notifications until the leader confirms attachment.
/// Input: The connection, request and session IDs, and driver state.
/// Output: The response and any queued work in the same driver.
async fn wait_for(
    conn: &mut LeaderConnection,
    id: u64,
    session: &str,
    driver: &mut Driver,
) -> Result<Value> {
    timeout(Duration::from_secs(45), async {
        loop {
            let msg = receive(conn).await?;
            if msg.get("method").is_some() {
                driver.handle_message(conn, session, &msg)?;
            } else if msg["id"] == id {
                if let Some(error) = msg.get("error") {
                    bail!("Leader refused request: {error}");
                }
                return Ok(msg["result"].clone());
            }
        }
    })
    .await?
}

/// Purpose: Keep one foreground request in flight and one entry per other task.
/// Input: Leader notifications during attachment and normal operation.
/// Output: A queue that survives attachment but never replays after disconnect.
#[derive(Default)]
struct Driver {
    pending: VecDeque<(String, Value)>,
    active_task: Option<String>,
    request_id: Option<u64>,
    pending_interactions: HashSet<(String, String)>,
}

impl Driver {
    /// Purpose: Leave approvals for an interactive terminal and reject other requests.
    /// Input: A leader message for the assistant or one of its workers.
    /// Output: Updated driver state or an error response to the leader.
    fn handle_message(
        &mut self,
        conn: &LeaderConnection,
        session: &str,
        msg: &Value,
    ) -> Result<()> {
        if let Some(id) = msg.get("id")
            && !is_interaction_request(msg)
        {
            let response = json!({
                "jsonrpc":"2.0", "id":id,
                "error":{"code":-32601, "message":"No interactive terminal"}
            });
            conn.send(response.to_string())?;
        } else {
            self.observe(session, msg);
        }
        Ok(())
    }

    /// Purpose: Match approvals across the session tree and queue only the root's tasks.
    /// Input: The root session ID and a notification or interaction request.
    /// Output: The set of open interactions and the scheduled prompt queue.
    fn observe(&mut self, session: &str, msg: &Value) {
        if msg.get("id").is_some() {
            if let Some(key) = extract_session_id(msg).zip(extract_interaction_tool_call_id(msg)) {
                self.pending_interactions.insert(key);
            }
            return;
        }
        if let Some(call) = extract_interaction_resolved_tool_call_id(msg)
            && let Some(owner) = extract_session_id(msg)
        {
            self.pending_interactions.remove(&(owner, call));
            return;
        }
        let outer = &msg["params"];
        let params = outer.get("params").unwrap_or(outer);
        if params["sessionId"] != session {
            return;
        }
        let method = outer.get("method").unwrap_or(&msg["method"]).as_str();
        if !matches!(
            method,
            Some("x.ai/scheduled_task_inject_prompt" | "_x.ai/scheduled_task_inject_prompt")
        ) {
            return;
        }
        let Some(prompt) = params["prompt"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let id = params["taskId"].as_str().unwrap_or("unknown");
        if self.active_task.as_deref() == Some(id) || self.pending.iter().any(|(key, _)| key == id)
        {
            return;
        }
        let schedule = params["humanSchedule"].as_str().unwrap_or("unknown");
        let text = xai_grok_tools::reminders::format_scheduled_task_prompt(prompt, id, schedule);
        let params = json!({
            "sessionId":session,
            "prompt":[{"type":"text", "text":text, "_meta":{"displayText":prompt, "displayAsCron":true}}],
            "_meta":{"promptId":format!("scheduler-fired-{}", uuid::Uuid::new_v4())}
        });
        self.pending.push_back((id.into(), params));
    }

    fn blocked(&self) -> bool {
        !self.pending_interactions.is_empty()
    }

    fn idle(&self) -> bool {
        self.request_id.is_none() && !self.blocked()
    }

    fn next_scheduled(&mut self) -> Option<Value> {
        if !self.idle() {
            return None;
        }
        let (id, params) = self.pending.pop_front()?;
        self.active_task = Some(id);
        Some(params)
    }

    fn complete(&mut self, msg: &Value) -> bool {
        if self.request_id.is_none() || self.request_id != msg["id"].as_u64() {
            return false;
        }
        self.request_id = None;
        self.active_task = None;
        true
    }
}

/// Purpose: Run each due prompt once and record blocked work.
/// Input: The leader stream and the current checklist. Output: Session turns.
/// Note: Never replay an interrupted command after the connection breaks.
async fn drive(
    a: &Assistant,
    hub: &store::Hub,
    conn: &mut LeaderConnection,
    mut driver: Driver,
) -> Result<()> {
    let mut tasks = HashMap::new();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_id = 3u64;
    let mut status = "Online".to_string();
    let interrupted = a.dir().join("in-flight");
    if interrupted.exists() {
        status = "Reconnected · review interrupted work".into();
    }
    if driver.blocked() {
        status = "Blocked · approval required".into();
    }
    let mut assignment = None;
    let mut last_probe = Instant::now();
    let mut probe = None;
    write(&a.dir().join("status"), status.as_bytes())?;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                a.check_folder()?;
                if probe.is_some() {
                    ensure!(last_probe.elapsed() < Duration::from_secs(10),
                        "Session did not answer the health check");
                } else if last_probe.elapsed() >= Duration::from_secs(5) {
                    let params = json!({"sessionId":a.id, "probeOnly":true});
                    request(conn, next_id, "_x.ai/session/info", params)?;
                    probe = Some(next_id);
                    next_id += 1;
                    last_probe = Instant::now();
                }
            }
            event = receive(conn) => {
                let msg = event?;
                if msg.get("method").is_some() {
                    let was_blocked = driver.blocked();
                    driver.handle_message(conn, &a.id, &msg)?;
                    if driver.blocked() != was_blocked {
                        status = if driver.blocked() {
                            "Blocked · approval required"
                        } else if driver.idle() {
                            "Online"
                        } else {
                            "Working"
                        }.into();
                        write(&a.dir().join("status"), status.as_bytes())?;
                    }
                } else if probe.is_some() && msg["id"].as_u64() == probe {
                    ensure!(msg["result"]["result"]["sessionId"] == a.id,
                        "Session unavailable. Reconnecting");
                    probe = None;
                    write(&a.dir().join("status"), status.as_bytes())?;
                } else if driver.complete(&msg) {
                    if let Some(id) = assignment.take() {
                        let dir = a.dir();
                        let outcome = if msg.get("error").is_none()
                            && msg["result"]["stopReason"] == "end_turn"
                        {
                            Outcome::Completed
                        } else {
                            Outcome::Review(&dir)
                        };
                        finish_assignment(hub, &a.id, id, outcome)?;
                    } else {
                        fs::remove_file(&interrupted)?;
                    }
                    if !driver.blocked() {
                        status = match msg.get("error") {
                            Some(error) => format!("Check failed · {error}"),
                            None => "Online".into(),
                        };
                        write(&a.dir().join("status"), status.as_bytes())?;
                    }
                }
                if driver.pending.is_empty() {
                    continue;
                }
            }
        }
        if !driver.idle() {
            continue;
        }
        let scheduled = driver.next_scheduled();
        let queued = scheduled.is_none() && hub.meta()?.assignments.contains_key(&a.id);
        let check = if scheduled.is_none() && !queued {
            let Some(prompt) = next_check(&a.dir(), &mut tasks)? else {
                continue;
            };
            Some(json!({"sessionId":a.id, "prompt":[{"type":"text","text":prompt}]}))
        } else {
            None
        };
        let lock = lock_file(&root(), "registry.lock")?;
        lock.lock()?;
        if !list()?.iter().any(|current| {
            current.active
                && current.id == a.id
                && current.generation == a.generation
                && current.yolo == a.yolo
                && current.auto == a.auto
        }) {
            return Ok(());
        }
        a.check_folder()?;
        if let Some(params) = scheduled.or(check) {
            write(&interrupted, next_id.to_string().as_bytes())?;
            request(conn, next_id, "session/prompt", params)?;
        } else {
            let Some(task) = claim_assignment(hub, &a.id)? else {
                continue;
            };
            let prompt = format!(
                "Delegated by the Chief of Staff under your own permissions. Report back in the assistants hub.\n{}",
                task.text
            );
            let params = json!({
                "sessionId":a.id, "prompt":[{"type":"text","text":prompt}],
                "_meta":{"promptId":task.id}
            });
            if let Err(error) = request(conn, next_id, "session/prompt", params) {
                finish_assignment(hub, &a.id, task.id, Outcome::Unsent)?;
                return Err(error);
            }
            assignment = Some(task.id);
        }
        driver.request_id = Some(next_id);
        next_id += 1;
        status = "Working".into();
        write(&a.dir().join("status"), status.as_bytes())?;
    }
}

/// Purpose: Keep one durable copy until the leader confirms the turn.
/// Input: The team hub and target session. Output: A claim with a unique prompt ID.
fn claim_assignment(hub: &store::Hub, session: &str) -> Result<Option<store::Assignment>> {
    hub.update_meta(|meta| -> Result<_> {
        ensure!(
            !meta.assignments_in_flight.contains_key(session),
            "An earlier assignment still needs review"
        );
        let Some(queue) = meta.assignments.get_mut(session) else {
            return Ok(None);
        };
        ensure!(!queue.is_empty(), "Invalid empty assignment queue");
        let task = store::Assignment {
            id: uuid::Uuid::new_v4(),
            text: queue.remove(0),
        };
        if queue.is_empty() {
            meta.assignments.remove(session);
        }
        meta.assignments_in_flight
            .insert(session.into(), task.clone());
        Ok(Some(task))
    })?
}

enum Outcome<'a> {
    Unsent,
    Completed,
    Review(&'a std::path::Path),
}

/// Purpose: Retry only work that never entered the transport.
/// Input: The claim ID and turn outcome. Output: A queue update or a review file.
/// Note: A late reply cannot clear a newer claim for the same assistant.
fn finish_assignment(
    hub: &store::Hub,
    session: &str,
    id: uuid::Uuid,
    outcome: Outcome<'_>,
) -> Result<()> {
    hub.update_meta(|meta| -> Result<()> {
        let Some(task) = meta.assignments_in_flight.get(session) else {
            return Ok(());
        };
        if task.id != id {
            return Ok(());
        }
        match outcome {
            Outcome::Completed => {}
            Outcome::Unsent => {
                meta.assignments
                    .entry(session.into())
                    .or_default()
                    .insert(0, task.text.clone());
            }
            Outcome::Review(dir) => super::save_for_review(dir, id, &task.text)?,
        }
        meta.assignments_in_flight.remove(session);
        Ok(())
    })?
}

/// Purpose: Reconcile editable recurring checks with the scheduler's interval rules.
/// Input: The live config and previous deadlines. Output: At most one due prompt.
/// Note: Start a fresh interval on activation. Missed intervals never accumulate.
fn next_check(
    dir: &std::path::Path,
    tasks: &mut HashMap<String, ScheduledTask>,
) -> Result<Option<String>> {
    let cfg: Config = toml::from_str(&fs::read_to_string(dir.join("config.toml"))?)?;
    let mut checks = cfg.monitors;
    let body = fs::read_to_string(dir.join("HEARTBEAT.md"))?;
    if cfg.heartbeat_minutes > 0
        && body
            .lines()
            .any(|s| !s.trim().is_empty() && !s.trim().starts_with('#'))
    {
        checks.push(Check {
            name: "heartbeat".into(),
            prompt: body,
            every_minutes: cfg.heartbeat_minutes,
        });
    }
    tasks.retain(|key, _| checks.iter().any(|c| &c.name == key));
    let mut seen = std::collections::HashSet::new();
    let mut due = None;
    for check in checks {
        ensure!(
            seen.insert(check.name.clone()),
            "Duplicate schedule {}",
            check.name
        );
        ensure!(
            (1..=525600).contains(&check.every_minutes),
            "Invalid interval for {}",
            check.name
        );
        let interval = check.every_minutes * 60;
        let task = tasks.entry(check.name.clone()).or_insert_with(|| {
            let mut t = ScheduledTask::new(interval, check.prompt.clone(), true, true);
            t.make_persistent();
            t
        });
        task.interval_secs = interval;
        task.prompt = check.prompt;
        let now = Utc::now();
        if due.is_none() && task.next_fire_at() <= now {
            task.last_fired_at = Some(now);
            due = Some(format!(
                "Scheduled assistant check ({})\n{}",
                check.name, task.prompt
            ));
        }
    }
    Ok(due)
}

/// Purpose: Verify the leader handoff before the user leaves.
/// Input: A new activation. Output: An optional startup notice or rollback.
pub async fn activate(a: &Assistant) -> Result<Option<String>> {
    let result = async {
        start()?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let status = fs::read_to_string(a.dir().join("status"))?;
            if status == "Online"
                || status == "Working"
                || status.starts_with("Blocked")
                || status.starts_with("Reconnected")
            {
                return Ok(());
            }
            ensure!(
                !status.starts_with("Unavailable") && Instant::now() < deadline,
                "Could not attach {} ({status})",
                a.name
            );
            sleep(Duration::from_millis(150)).await;
        }
    }
    .await;
    if result.is_err() && super::profile(&a.id)?.as_ref() == Some(a) {
        super::demote(&a.id, "")?;
    }
    result?;
    Ok(tokio::task::spawn_blocking(super::startup::ensure_for_chief).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_tasks_survive_send_failure_disconnect_and_late_replies() -> Result<()> {
        let home = tempfile::tempdir()?;
        let hub = store::Hub::assistants(home.path(), "chief")?;
        hub.update_meta(|m| {
            m.assignments
                .insert("ada".into(), vec!["one".into(), "two".into()]);
        })?;
        let first = claim_assignment(&hub, "ada")?.unwrap();
        assert!(claim_assignment(&hub, "ada").is_err());
        finish_assignment(&hub, "ada", first.id, Outcome::Unsent)?;
        let retry = claim_assignment(&hub, "ada")?.unwrap();
        assert_eq!(retry.text, "one");
        let hub = store::Hub::open(home.path(), "assistants")?;
        finish_assignment(&hub, "ada", first.id, Outcome::Completed)?;
        assert_eq!(hub.meta()?.assignments_in_flight["ada"], retry);
        let profile = home.path().join("ada");
        fs::write(&profile, b"cannot create directory")?;
        assert!(finish_assignment(&hub, "ada", retry.id, Outcome::Review(&profile)).is_err());
        assert_eq!(hub.meta()?.assignments_in_flight["ada"], retry);
        fs::remove_file(&profile)?;
        finish_assignment(&hub, "ada", retry.id, Outcome::Review(&profile))?;
        let archived = profile.join("review").join(format!("{}.txt", retry.id));
        assert_eq!(fs::read_to_string(archived)?, "one");
        let second = claim_assignment(&hub, "ada")?.unwrap();
        assert_eq!(second.text, "two");
        finish_assignment(&hub, "ada", second.id, Outcome::Completed)?;
        assert!(hub.meta()?.assignments_in_flight.is_empty());
        assert!(claim_assignment(&hub, "ada")?.is_none());
        Ok(())
    }

    #[test]
    fn scheduled_prompts_survive_attach_and_coalesce_until_completion() {
        let mut driver = Driver::default();
        let inject = |task: &str| {
            json!({
                "method":"_x.ai/scheduled_task_inject_prompt",
                "params":{"method":"x.ai/scheduled_task_inject_prompt","params":{
                    "sessionId":"ada", "taskId":task, "prompt":"check status", "humanSchedule":"every minute"
                }}
            })
        };
        driver.observe("other", &inject("ignored"));
        driver.observe("ada", &inject("first"));
        driver.observe("ada", &inject("first"));
        let params = driver.next_scheduled().unwrap();
        assert_eq!(params["prompt"][0]["_meta"]["displayAsCron"], true);
        assert_eq!(params["prompt"][0]["_meta"]["displayText"], "check status");
        assert!(
            params["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .contains("first")
        );
        assert!(
            params["_meta"]["promptId"]
                .as_str()
                .unwrap()
                .starts_with("scheduler-fired-")
        );
        driver.request_id = Some(3);
        driver.observe(
            "ada",
            &json!({
                "id": 7, "method":"session/request_permission",
                "params":{"sessionId":"ada","toolCall":{"toolCallId":"edit"}}
            }),
        );
        for id in ["first", "second", "second"] {
            driver.observe("ada", &inject(id));
        }
        assert!(driver.blocked());
        assert_eq!(driver.pending.len(), 1);
        assert!(!driver.complete(&json!({"id":4})));
        assert!(driver.complete(&json!({"id":3})));
        assert!(driver.next_scheduled().is_none());
        driver.observe(
            "ada",
            &json!({"method":"x.ai/session_notification",
            "params":{"sessionId":"ada","update":{
                "sessionUpdate":"interaction_resolved","tool_call_id":"edit"
            }}}),
        );
        assert!(driver.next_scheduled().is_some());
        assert_eq!(driver.active_task.as_deref(), Some("second"));
        assert!(driver.pending.is_empty());
    }

    #[test]
    fn worker_approvals_resume_queued_work_only_after_the_last_resolution() {
        let mut driver = Driver::default();
        let ask = |owner: &str, call: &str| {
            json!({
                "id": 8, "method":"_x.ai/ask_user_question",
                "params":{"method":"x.ai/ask_user_question","params":{
                    "sessionId":owner,"toolCallId":call
                }}
            })
        };
        let resolve = |owner: &str, call: &str| {
            json!({
                "method":"_x.ai/session_notification",
                "params":{"method":"x.ai/session_notification","params":{
                    "sessionId":owner,"update":{
                        "sessionUpdate":"interaction_resolved","tool_call_id":call
                    }
                }}
            })
        };
        driver.observe("ada", &ask("worker", "a"));
        driver.observe("ada", &ask("worker", "a"));
        driver.observe("ada", &ask("worker", "b"));
        driver.observe("ada", &ask("ada", "a"));
        for owner in ["worker", "ada"] {
            driver.observe(
                "ada",
                &json!({
                    "method":"x.ai/scheduled_task_inject_prompt",
                    "params":{"sessionId":owner,"taskId":owner,"prompt":"report"}
                }),
            );
        }
        assert_eq!(driver.pending.len(), 1);
        driver.observe("ada", &resolve("ada", "a"));
        driver.observe("ada", &resolve("worker", "b"));
        driver.observe("ada", &resolve("sibling", "a"));
        assert!(driver.next_scheduled().is_none());
        driver.observe("ada", &resolve("worker", "a"));
        assert!(driver.next_scheduled().is_some());
        assert_eq!(driver.active_task.as_deref(), Some("ada"));
    }

    #[test]
    fn empty_heartbeat_is_idle_and_missed_checks_do_not_accumulate() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let mut tasks = HashMap::new();
        fs::write(dir.join("config.toml"), "heartbeat_minutes = 1")?;
        fs::write(dir.join("HEARTBEAT.md"), "# Checklist\n\n")?;
        assert_eq!(next_check(dir, &mut tasks)?, None);
        assert!(tasks.is_empty());

        fs::write(dir.join("HEARTBEAT.md"), "Check the build")?;
        assert_eq!(next_check(dir, &mut tasks)?, None);
        tasks.get_mut("heartbeat").unwrap().created_at -= chrono::Duration::hours(4);
        assert!(
            next_check(dir, &mut tasks)?
                .unwrap()
                .contains("Check the build")
        );
        assert_eq!(next_check(dir, &mut tasks)?, None);

        fs::write(dir.join("config.toml"), "heartbeat_minutes = 0")?;
        assert_eq!(next_check(dir, &mut tasks)?, None);
        assert!(tasks.is_empty());
        Ok(())
    }
}
