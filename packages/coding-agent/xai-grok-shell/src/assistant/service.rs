//! Purpose: Keep promoted conversations subscribed after the terminal exits.
//! Input: The registry, local ACP events and editable schedules.
//! Output: Turns in the original session, with its normal tool permissions.

use std::collections::HashMap;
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
    cmd.args(["assistant", "service"])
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

/// Purpose: Reconcile desired sessions with live connections.
/// Input: Active profiles. Output: One task per profile under one process lock.
/// Note: Separate connections isolate driver choice, errors and permissions.
pub async fn run() -> Result<()> {
    let lock = lock_file(&root(), "service.lock")?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(()) => {}
    }
    let mut running: HashMap<String, (Assistant, tokio::task::JoinHandle<()>)> = HashMap::new();
    loop {
        let all = list()?;
        running.retain(|_, (profile, task)| {
            if task.is_finished() || !all.contains(profile) {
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
    wait_for(&mut conn, 1).await?;
    request(
        &conn,
        2,
        "session/load",
        json!({"sessionId":a.id,"cwd":a.original,"mcpServers":[],
        "_meta":{"noReplay":true,"yoloMode":a.yolo,"autoMode":a.auto,"assistantGeneration":a.generation}}),
    )?;
    let (response, blocked) = wait_for(&mut conn, 2).await?;
    let actual = &response["_meta"]["assistant"];
    ensure!(
        actual["sessionId"] == a.id
            && actual["generation"] == a.generation
            && actual["cwd"] == json!(a.cwd)
            && actual["yolo"] == a.yolo
            && actual["auto"] == a.auto,
        "The leader did not confirm the assistant, working directory and permissions. Check the leader version and permission settings."
    );
    drive(a, &mut conn, blocked).await
}

fn request(conn: &LeaderConnection, id: u64, method: &str, params: Value) -> Result<()> {
    conn.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())?;
    Ok(())
}

async fn receive(conn: &mut LeaderConnection) -> Result<Value> {
    let line = conn.recv().await.context("Leader disconnected")?;
    Ok(serde_json::from_str(&line)?)
}

async fn wait_for(conn: &mut LeaderConnection, id: u64) -> Result<(Value, bool)> {
    let mut blocked = false;
    timeout(Duration::from_secs(45), async {
        loop {
            let msg = receive(conn).await?;
            if msg.get("method").is_some() {
                blocked |= handle_request(conn, &msg)?;
            } else if msg["id"] == id {
                if let Some(error) = msg.get("error") {
                    bail!("Leader refused request: {error}");
                }
                return Ok((msg["result"].clone(), blocked));
            }
        }
    })
    .await?
}

/// The leader replays pending interactions to an attaching terminal. A service
/// reply would win the race with that terminal and discard the user's choice.
fn handle_request(conn: &LeaderConnection, msg: &Value) -> Result<bool> {
    let Some(id) = msg.get("id") else {
        return Ok(false);
    };
    let method = msg["params"]["method"]
        .as_str()
        .or_else(|| msg["method"].as_str())
        .unwrap_or("");
    if matches!(
        method.trim_start_matches('_'),
        "session/request_permission"
            | "x.ai/ask_user_question"
            | "x.ai/exit_plan_mode"
            | "x.ai/mcp/elicit"
    ) {
        return Ok(true);
    }
    let response = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"No interactive terminal"}});
    conn.send(response.to_string())?;
    Ok(false)
}

/// Purpose: Run each due prompt once and record blocked work.
/// Input: The leader stream and the current checklist. Output: Session turns.
/// Note: Never replay an interrupted command after the connection breaks.
async fn drive(a: &Assistant, conn: &mut LeaderConnection, blocked: bool) -> Result<()> {
    let mut tasks = HashMap::new();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_id = 3u64;
    let mut outstanding = std::collections::HashSet::new();
    let mut status = "Online".to_string();
    let interrupted = a.dir().join("in-flight");
    if interrupted.exists() {
        status = "Reconnected · review interrupted work".into();
    }
    if blocked {
        status = "Blocked · approval required".into();
    }
    let mut published = Instant::now();
    write(&a.dir().join("status"), status.as_bytes())?;
    loop {
        let prompt = tokio::select! {
            _ = tick.tick() => {
                a.check_folder()?;
                if published.elapsed().as_secs() >= 10 {
                    write(&a.dir().join("status"), status.as_bytes())?;
                    published = Instant::now();
                }
                if !outstanding.is_empty() || status.starts_with("Blocked") {
                    continue;
                }
                match take_assignment(a)? {
                    Some(task) => Some(task),
                    None => next_check(&a.dir(), &mut tasks)?,
                }
            }
            event = receive(conn) => {
                let msg = event?;
                if let Some(method) = msg["method"].as_str() {
                    let params = &msg["params"];
                    let params = params.get("params").unwrap_or(params);
                    if handle_request(conn, &msg)? {
                        status = format!("Blocked · {method} needs a terminal");
                        write(&a.dir().join("status"), status.as_bytes())?;
                    }
                    if params["update"]["sessionUpdate"] == "interaction_resolved" {
                        status = if outstanding.is_empty() { "Online" } else { "Working" }.into();
                        write(&a.dir().join("status"), status.as_bytes())?;
                    }
                    if !method.ends_with("scheduled_task_inject_prompt")
                        || params["sessionId"] != a.id
                    {
                        continue;
                    }
                    params["prompt"].as_str().map(str::to_owned)
                } else {
                    if let Some(id) = msg["id"].as_u64() && outstanding.remove(&id) {
                        if let Some(error) = msg.get("error") {
                            status = format!("Check failed · {error}");
                        } else if status == "Working" {
                            status = "Online".into();
                        }
                        if outstanding.is_empty() {
                            fs::remove_file(&interrupted)?;
                        }
                        write(&a.dir().join("status"), status.as_bytes())?;
                    }
                    None
                }
            }
        };
        let Some(prompt) = prompt else { continue };
        let lock = lock_file(&root(), "registry.lock")?;
        lock.lock()?;
        if !list()?.iter().any(|current| {
            current.active && current.id == a.id && current.generation == a.generation
        }) {
            return Ok(());
        }
        a.check_folder()?;
        write(&interrupted, next_id.to_string().as_bytes())?;
        request(
            conn,
            next_id,
            "session/prompt",
            json!({"sessionId":a.id,
            "prompt":[{"type":"text","text":prompt}]}),
        )?;
        outstanding.insert(next_id);
        next_id += 1;
        status = "Working".into();
        write(&a.dir().join("status"), status.as_bytes())?;
    }
}

fn take_assignment(a: &Assistant) -> Result<Option<String>> {
    let hub = store::Hub::open(&crate::session::hub::hubs_root(), "assistants")?;
    if !hub.meta()?.assignments.contains_key(&a.id) {
        return Ok(None);
    }
    hub.update_meta(|meta| {
        let queue = meta.assignments.get_mut(&a.id)?;
        queue.first()?;
        let task = queue.remove(0);
        if queue.is_empty() {
            meta.assignments.remove(&a.id);
        }
        Some(format!("Delegated by the Chief of Staff under your own permissions. Report back in the assistants hub.\n{task}"))
    })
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
/// Input: A new activation. Output: A confirmed subscription or rollback.
pub async fn activate(a: &Assistant) -> Result<()> {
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
    result
}

#[cfg(test)]
mod tests {
    use super::*;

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
