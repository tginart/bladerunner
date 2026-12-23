//! Scenario tests driving [`PagerLeaderCluster`] (the harness lives in
//! `mod.rs`). New multi-client scenarios land here so the harness and its
//! consumers grow independently.

use std::path::Path;

use super::*;

const T1: &str = "CLUSTER_SENTINEL_T1";
const T2: &str = "CLUSTER_SENTINEL_T2";

/// Purpose: Test a goal control from the pager to the shell during retry backoff.
/// Input: A mock provider returns 429 and a one-minute Retry-After interval.
/// Output: Both controls pause the goal before a second foreground request.
#[test]
#[ignore = "leader-cluster: requires an isolated process with its own home"]
#[serial_test::serial(BLADERUNNER_HOME)]
fn goal_controls_interrupt_provider_backoff() {
    use crate::app::agent::GoalDisplayStatus;
    use crate::test_util::EnvVarGuard;
    use xai_grok_test_support::{InferenceEndpoint, InferenceRequestMatcher, ScriptedResponse};

    run_cluster_scenario(Box::pin(async {
        // Disable sampler retries so the first failure reaches the goal retry loop.
        let _env = [
            EnvVarGuard::set("GROK_MAX_RETRIES", "0"),
            EnvVarGuard::set("GROK_GOAL", "1"),
            EnvVarGuard::set("GROK_WORKFLOWS", "1"),
            EnvVarGuard::set("GROK_GOAL_PLANNER", "0"),
            EnvVarGuard::set("GROK_GOAL_CLASSIFIER", "0"),
            EnvVarGuard::set("GROK_GOAL_MAX_CONSECUTIVE_RETRIES", "1"),
        ];
        let mut cluster = PagerLeaderCluster::start().await;
        for command in ["/goal pause", "/goal stop"] {
            let mut client = cluster.client("goal-control", false).await;
            client.new_session().await;
            let mut error = ScriptedResponse::text(429, "slow down");
            error.headers.push(("retry-after".into(), "60".into()));
            let rate_limit = cluster.server.expect_response(
                "rate limit the goal turn",
                InferenceRequestMatcher::foreground(InferenceEndpoint::ChatCompletions),
                error,
            );
            client.act(Action::SendPrompt("/goal verify the project build".into()));
            let notice = client.pump_until("goal retry notice", |app| {
                app.agents
                    .values()
                    .any(|a| agent_message_text(a).contains("Transient turn error"))
            });
            if tokio::time::timeout(Duration::from_secs(15), notice)
                .await
                .is_err()
            {
                panic!(
                    "no goal retry notice: {} / {}",
                    cluster.server.request_log_summary(),
                    agent_message_text(client.latest_agent())
                );
            }
            assert!(rate_limit.is_satisfied());
            let previous = cluster.server.requests().len();
            client.act(Action::SendPrompt(command.into()));
            client
                .pump_until("user pause during retry", |app| {
                    app.agents.values().any(|a| {
                        a.session.state.is_idle()
                            && a.goal_state.as_ref().is_some_and(|goal| {
                                matches!(goal.status, GoalDisplayStatus::UserPaused)
                            })
                    })
                })
                .await;
            assert!(
                !cluster.server.requests()[previous..]
                    .iter()
                    .any(|request| request.header("x-grok-turn-idx").is_some())
            );
            client.sever();
        }
    }));
}

/// Two clients share one session: the driver's turn streams into the
/// attached viewer live, replay renders exactly once, and the
/// driver/viewer roles flip for the next turn. In-process port of the
/// `leader_two_clients_shared_session` PTY case.
#[test]
#[ignore = "leader-cluster: needs single-process isolation (process-global env + grok_home OnceLock in the shared lib test binary); run: cargo test -p xai-grok-pager --lib -- app::leader_cluster --ignored --test-threads=1"]
#[serial_test::serial(BLADERUNNER_HOME)]
fn two_clients_share_session_and_stream_both_ways() {
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut a = cluster.client("cluster-a", false).await;

        cluster.server.set_response(format!("{T1} first turn."));
        let sid = a.new_session().await;
        a.run_turn("go", T1).await;

        // Viewer attaches and replays the transcript exactly once.
        let mut b = cluster.client("cluster-b", false).await;
        b.load_session(&sid).await;
        b.pump_until("replay reaches viewer", move |app| {
            app.agents
                .values()
                .any(|agent| agent_message_text(agent).contains(T1))
        })
        .await;
        assert_eq!(
            occurrences(&agent_message_text(b.agent_for_session(&sid)), T1),
            1,
            "replayed turn must render exactly once in the viewer"
        );

        // Turn 2 driven from the driver streams into the viewer live.
        cluster.server.set_response(format!("{T2} second turn."));
        a.act(Action::SendPrompt("again".to_string()));
        pump_clients_until(&mut [&mut a, &mut b], "turn 2 fans out", |clients| {
            clients.iter().all(|c| {
                c.app
                    .agents
                    .values()
                    .any(|agent| agent_message_text(agent).contains(T2))
            })
        })
        .await;
        assert_eq!(
            occurrences(&agent_message_text(b.agent_for_session(&sid)), T2),
            1,
            "live turn must render exactly once in the viewer"
        );
        assert_eq!(
            occurrences(&agent_message_text(a.agent_for_session(&sid)), T2),
            1,
            "live turn must render exactly once in the driver"
        );

        a.sever();
        b.sever();
    });
}

/// N-client fan-out: one driver, three viewers. Live turns broadcast to
/// every subscriber exactly once; each viewer's attach replay is unicast
/// (it never duplicates into the already-attached clients).
#[test]
#[ignore = "leader-cluster: needs single-process isolation (process-global env + grok_home OnceLock in the shared lib test binary); run: cargo test -p xai-grok-pager --lib -- app::leader_cluster --ignored --test-threads=1"]
#[serial_test::serial(BLADERUNNER_HOME)]
fn n_client_fan_out_without_replay_duplication() {
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut driver = cluster.client("cluster-driver", false).await;

        cluster.server.set_response(format!("{T1} fan-out seed."));
        let sid = driver.new_session().await;
        driver.run_turn("go", T1).await;

        let mut viewers = Vec::new();
        for i in 0..3 {
            let mut viewer = cluster.client(&format!("cluster-viewer-{i}"), false).await;
            viewer.load_session(&sid).await;
            viewer
                .pump_until("viewer replay lands", move |app| {
                    app.agents
                        .values()
                        .any(|agent| agent_message_text(agent).contains(T1))
                })
                .await;
            assert_eq!(
                occurrences(&agent_message_text(viewer.agent_for_session(&sid)), T1),
                1,
                "viewer {i} must replay the transcript exactly once"
            );
            viewers.push(viewer);
        }
        // The driver must NOT have received any copy of the unicast replays.
        driver.pump_once();
        assert_eq!(
            occurrences(&agent_message_text(driver.agent_for_session(&sid)), T1),
            1,
            "attach replays must be unicast — never duplicated into the driver"
        );

        // A live turn reaches all four clients exactly once each.
        cluster.server.set_response(format!("{T2} fan-out live."));
        driver.act(Action::SendPrompt("again".to_string()));
        let mut all: Vec<&mut ClusterClient> = Vec::new();
        all.push(&mut driver);
        for viewer in viewers.iter_mut() {
            all.push(viewer);
        }
        pump_clients_until(&mut all, "live turn fans out to all", |clients| {
            clients.iter().all(|c| {
                c.app
                    .agents
                    .values()
                    .any(|agent| agent_message_text(agent).contains(T2))
            })
        })
        .await;
        for (i, client) in all.iter().enumerate() {
            assert_eq!(
                occurrences(&agent_message_text(client.agent_for_session(&sid)), T2),
                1,
                "client {i} must see the live turn exactly once"
            );
        }
        // Release the &mut borrows before consuming the clients.
        drop(all);

        for viewer in viewers {
            viewer.sever();
        }
        driver.sever();
    });
}

/// Reattach after the driver disconnects: a completed turn round-trips
/// through the durable log — the fresh client replays it exactly once,
/// lands Idle, and no inference request is re-driven. In-process port of
/// `leader_reattach_completion_roundtrips_durable_log`.
#[test]
#[ignore = "leader-cluster: needs single-process isolation (process-global env + grok_home OnceLock in the shared lib test binary); run: cargo test -p xai-grok-pager --lib -- app::leader_cluster --ignored --test-threads=1"]
#[serial_test::serial(BLADERUNNER_HOME)]
fn reattach_completion_roundtrips_durable_log() {
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut a = cluster.client("cluster-a", false).await;

        cluster.server.set_response(format!("{T1} durable turn."));
        let sid = a.new_session().await;
        a.run_turn("go", T1).await;

        // Keep-alive viewer so the session stays resident across A's exit
        // (parity with the PTY case; the in-process server also survives).
        let mut keep = cluster.client("cluster-keepalive", false).await;
        keep.load_session(&sid).await;

        // The completed turn is durable on disk before the reattach. The
        // write is async relative to the PromptResponse, so poll briefly
        // (the PTY port does the same via wait_for_turn_completed).
        let durable_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let recorded =
                find_session_updates_file(cluster._grok_home.path(), &sid).is_some_and(|updates| {
                    std::fs::read_to_string(&updates)
                        .unwrap_or_default()
                        .contains("turn_completed")
                });
            if recorded {
                break;
            }
            assert!(
                tokio::time::Instant::now() < durable_deadline,
                "durable log never recorded the turn terminal for {sid}"
            );
            tokio::time::sleep(PUMP_TICK).await;
        }

        let inference_before = cluster.inference_request_count();
        a.sever();

        let mut c = cluster.client("cluster-reattach", false).await;
        c.load_session(&sid).await;
        c.pump_until("reattach replay lands", move |app| {
            app.agents
                .values()
                .any(|agent| agent_message_text(agent).contains(T1))
        })
        .await;

        let view = c.agent_for_session(&sid);
        assert_eq!(
            occurrences(&agent_message_text(view), T1),
            1,
            "reattach must replay the completed transcript exactly once"
        );
        assert!(
            matches!(view.session.state, AgentState::Idle),
            "a completed turn must reattach Idle, not stuck waiting"
        );
        assert_eq!(
            cluster.inference_request_count(),
            inference_before,
            "reattach must replay from the durable log, not re-drive a turn"
        );

        keep.sever();
        c.sever();
    });
}

/// Leader kill → bridge reconnect (real `LeaderReconnector`, socket
/// pinned) → manual reload dance (`begin_session_reload` → `session/load`
/// → `finish_session_reload`) → history renders exactly once and new
/// turns work. The reload-driver mirrors the event loop's reconnect arm
/// (its `plan_reconnect_load` is event_loop-private; the cwd/meta
/// derivation is replicated inline).
#[test]
#[ignore = "leader-cluster: needs single-process isolation (process-global env + grok_home OnceLock in the shared lib test binary); run: cargo test -p xai-grok-pager --lib -- app::leader_cluster --ignored --test-threads=1"]
#[serial_test::serial(BLADERUNNER_HOME)]
fn leader_kill_reconnect_reloads_without_duplicating_history() {
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut a = cluster.client("cluster-reconnect", true).await;

        cluster.server.set_response(format!("{T1} pre-crash turn."));
        let sid = a.new_session().await;
        a.run_turn("go", T1).await;
        bounded("pre-crash turn persisted", async {
            loop {
                let recorded = find_session_updates_file(cluster._grok_home.path(), &sid)
                    .is_some_and(|updates| {
                        let text = std::fs::read_to_string(updates).unwrap();
                        text.contains(T1) && text.contains("turn_completed")
                    });
                if recorded {
                    break;
                }
                tokio::time::sleep(PUMP_TICK).await;
            }
        })
        .await;
        let inference_before_crash = cluster.inference_request_count();

        // Kill the leader generation, respawn at the same path; the
        // bridge's reconnector adopts the new in-process server.
        let debug = acp::ExtRequest::new(
            "x.ai/debug/agent",
            serde_json::value::to_raw_value(&serde_json::json!({}))
                .unwrap()
                .into(),
        );
        let response = bounded("pre-crash resident actors", acp_send(debug, &a.app.acp_tx))
            .await
            .unwrap();
        let debug: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();
        assert_eq!(debug["result"]["registries"]["sessions"], 1);
        assert_eq!(debug["result"]["registries"]["session_threads"], 1);
        let old_pid = cluster.generation.as_ref().unwrap().child.id();
        let status = cluster.kill_leader().await;
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "crash must skip graceful actor shutdown"
        );
        assert!(
            cluster.generation.is_none(),
            "old process must be reaped before respawn"
        );
        cluster.respawn_leader().await;
        assert_ne!(cluster.generation.as_ref().unwrap().child.id(), old_pid);

        let mut status_rx = a.status_rx.clone().expect("reconnecting client");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if matches!(
                *status_rx.borrow_and_update(),
                ConnectionStatus::Connected { generation } if generation >= 1
            ) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "bridge never reconnected to the respawned leader"
            );
            a.pump_once();
            tokio::time::sleep(PUMP_TICK).await;
        }

        // Reconnect re-init: initialize, then reload each session tab.
        let _init: acp::InitializeResponse = bounded(
            "reconnect re-initialize",
            acp_send(
                acp::InitializeRequest::new(acp::ProtocolVersion::V1).client_capabilities(
                    acp::ClientCapabilities::new()
                        .fs(acp::FileSystemCapabilities::new())
                        .terminal(false),
                ),
                &a.app.acp_tx,
            ),
        )
        .await
        .expect("re-initialize after reconnect");
        let _: acp::AuthenticateResponse = bounded(
            "reconnect re-authenticate",
            acp_send(
                acp::AuthenticateRequest::new(acp::AuthMethodId::new("xai.api_key"))
                    .meta(serde_json::json!({ "headless": true }).as_object().cloned()),
                &a.app.acp_tx,
            ),
        )
        .await
        .expect("re-authenticate after reconnect");
        cluster.authenticated = true;

        let (agent_id, plan) = {
            let (id, agent) = a
                .app
                .agents
                .iter()
                .find(|(_, agent)| {
                    agent
                        .session
                        .session_id
                        .as_ref()
                        .is_some_and(|s| s.0.as_ref() == sid)
                })
                .expect("reconnecting tab exists");
            // plan_reconnect_load equivalent: session id + session cwd +
            // yolo/auto/cursor meta.
            let cwd = if agent.session.cwd.as_os_str().is_empty() {
                a.app.cwd.clone()
            } else {
                agent.session.cwd.clone()
            };
            let mut meta = serde_json::json!({ "yoloMode": false, "autoMode": false });
            if let Some(ref cursor) = agent.last_seen_event_id {
                meta["cursor"] = serde_json::Value::String(cursor.clone());
            }
            (*id, (agent.session.session_id.clone().unwrap(), cwd, meta))
        };
        a.app
            .agents
            .get_mut(&agent_id)
            .unwrap()
            .begin_session_reload(1);
        let (load_sid, load_cwd, load_meta) = plan;
        let load = bounded(
            "reconnect session/load",
            acp_send(
                acp::LoadSessionRequest::new(load_sid, load_cwd)
                    .mcp_servers(vec![])
                    .meta(load_meta.as_object().cloned()),
                &a.app.acp_tx,
            ),
        )
        .await;
        let ok = load.is_ok();
        // A cursor can yield an empty replay. Finalization then restores the
        // stashed transcript, so do not wait for old text in the fresh buffer.
        a.pump_once();
        a.app
            .agents
            .get_mut(&agent_id)
            .unwrap()
            .finish_session_reload(1, ok);
        assert!(ok, "reconnect session/load failed: {:?}", load.err());

        assert_eq!(
            occurrences(&agent_message_text(a.agent_for_session(&sid)), T1),
            1,
            "reconnect reload must not duplicate history"
        );

        // A fresh viewer has no client stash. Its full replay proves that the
        // replacement process reads the pre-crash conversation from disk.
        let mut fresh = cluster.client("cluster-post-crash-viewer", false).await;
        fresh.load_session(&sid).await;
        fresh
            .pump_until("fresh client replays persisted turn", |app| {
                app.agents
                    .values()
                    .any(|agent| agent_message_text(agent).contains(T1))
            })
            .await;
        assert_eq!(
            occurrences(&agent_message_text(fresh.agent_for_session(&sid)), T1),
            1,
            "the replacement process must replay the durable turn exactly once",
        );
        assert_eq!(
            cluster.inference_request_count(),
            inference_before_crash,
            "recovery must read persisted history without another inference request",
        );
        fresh.sever();

        // The reconnected generation serves new turns.
        cluster
            .server
            .set_response(format!("{T2} post-crash turn."));
        a.run_turn("after crash", T2).await;
        assert_eq!(
            occurrences(&agent_message_text(a.agent_for_session(&sid)), T2),
            1
        );

        a.sever();
    });
}

/// Purpose: Find the current cluster's persisted session updates.
/// Input: The child process's configured home and session ID.
/// Output: The updates path, if it exists.
fn find_session_updates_file(grok_home: &Path, sid: &str) -> Option<PathBuf> {
    let sessions = grok_home.join("sessions");
    for entry in std::fs::read_dir(&sessions).ok()?.flatten() {
        let candidate = entry.path().join(sid).join("updates.jsonl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Purpose: Prove that the service can drive a turn with no visible pager.
/// Input: A saved local session and a one-minute recurring checklist.
/// Output: One durable check in the same conversation after reattachment.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_survives_the_last_terminal() {
    use xai_grok_shell::assistant;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut terminal = cluster.client("cluster-original", false).await;
        cluster.server.set_response(format!("{T1} initial turn."));
        let sid = terminal.new_session().await;
        terminal.run_turn("Initial turn", T1).await;
        let cwd = terminal.agent_for_session(&sid).session.cwd.clone();
        let profile = assistant::promote(&sid, "Jules", &cwd, false, false).unwrap();
        std::fs::write(profile.dir().join("HEARTBEAT.md"), "Check the project.").unwrap();
        std::fs::write(profile.dir().join("config.toml"), "heartbeat_minutes=1").unwrap();
        terminal.sever();
        cluster.server.set_response(format!("{T2} finished check."));
        let before = cluster.server.request_bodies().len();
        let service = tokio::spawn(assistant::service::run());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            let completed = find_session_updates_file(cluster._grok_home.path(), &sid)
                .and_then(|path| std::fs::read_to_string(path).ok())
                .is_some_and(|s| s.contains(T2) && s.matches("turn_completed").count() >= 2);
            if completed {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no completed heartbeat, status {}",
                profile.status()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let mut reopened = cluster.client("cluster-return", false).await;
        reopened.load_session(&sid).await;
        reopened
            .pump_until("assistant replay", |app| {
                app.agents
                    .values()
                    .any(|agent| agent_message_text(agent).contains(T2))
            })
            .await;
        let transcript = agent_message_text(reopened.agent_for_session(&sid));
        assert_eq!(occurrences(&transcript, T1), 1);
        assert_eq!(occurrences(&transcript, T2), 1);
        // Summary and title requests can also use inference. Count actual
        // assistant checks, then verify the session's private instructions.
        let bodies = cluster.server.request_bodies();
        let checks: Vec<_> = bodies
            .iter()
            .skip(before)
            .filter(|body| {
                let Some(last) = body["messages"]
                    .as_array()
                    .and_then(|messages| messages.last())
                else {
                    return false;
                };
                last["role"] == "user"
                    && last["content"].as_str().is_some_and(|s| {
                        s.trim_start()
                            .starts_with("<user_query>\nScheduled assistant check (heartbeat)")
                    })
            })
            .collect();
        assert_eq!(checks.len(), 1);
        assert!(checks[0].to_string().contains("Your name is Jules"));
        assert_eq!(reopened.agent_for_session(&sid).session.cwd, cwd);
        assistant::demote(&sid, "").unwrap();
        service.await.unwrap().unwrap();
        reopened.sever();
    });
}

/// Purpose: Confirm that the service restores one configured monitor after restart.
/// Input: A test assistant and a local command that records each start.
/// Output: One start per actor, independent of the number of terminal clients.
#[test]
#[ignore = "Uses an isolated local leader and a test monitor. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_monitor_restores_once() {
    use xai_grok_shell::assistant;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut terminal = cluster.client("monitor-original", false).await;
        cluster.server.set_response(format!("{T1} initial turn."));
        let sid = terminal.new_session().await;
        terminal.run_turn("Initial turn", T1).await;
        let cwd = terminal.agent_for_session(&sid).session.cwd.clone();
        let profile = assistant::promote(&sid, "Ada", &cwd, true, false).unwrap();
        let config = r#"heartbeat_minutes = 0
[[watch]]
description = "test monitor"
command = "echo started >> starts.txt; sleep 120"
"#;
        std::fs::write(profile.dir().join("config.toml"), config).unwrap();
        terminal.sever();
        let service = tokio::spawn(assistant::service::run());
        for expected in 1..=2 {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
            let count = || {
                std::fs::read_to_string(cwd.join("starts.txt"))
                    .unwrap_or_default()
                    .lines()
                    .count()
            };
            while count() < expected {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "watch missing at {expected}, {}",
                    profile.status()
                );
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let mut attached = cluster.client("monitor-viewer", false).await;
            attached.load_session(&sid).await;
            assert!(attached.agent_for_session(&sid).session.is_yolo());
            assert!(!attached.app.default_yolo);
            let effects = dispatch::dispatch(
                Action::DeleteCurrentSessionAnswered { confirmed: true },
                &mut attached.app,
            );
            assert!(effects.is_empty(), "refusal must not cancel the monitor");
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert_eq!(count(), expected);
            attached.sever();
            if expected == 1 {
                cluster.kill_leader().await;
                cluster.respawn_leader().await;
            }
        }
        assistant::demote(&sid, "").unwrap();
        service.await.unwrap().unwrap();
    });
}

/// Purpose: Verify that a Home prompt goes to the saved Chief exactly once.
/// Input: A saved local session and a typed message. Output: Replay and one new turn.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_home_message_reaches_the_chief() {
    use xai_grok_shell::assistant;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut first = cluster.client("home-initial", false).await;
        cluster.server.set_response(format!("{T1} original turn."));
        let sid = first.new_session().await;
        first.run_turn("Initial turn", T1).await;
        let cwd = first.agent_for_session(&sid).session.cwd.clone();
        assistant::promote(&sid, "Ada", &cwd, false, false).unwrap();
        first.sever();
        let mut sidebar = cluster.client("sidebar", false).await;
        sidebar.app.leader_mode = false;
        let effects = dispatch::dispatch(
            Action::LoadSession(sid.clone(), Some(cwd.clone()), false),
            &mut sidebar.app,
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, super::super::actions::Effect::LoadSession { .. }))
        );
        assert!(sidebar.app.relaunch.is_none());
        assert!(matches!(sidebar.app.assistant_home.pending,
            Some(crate::app::dispatch::assistant::Handoff::Open { ref profile, .. }) if profile.id == sid));
        sidebar.sever();

        let workspace = cwd.join("new-project");
        std::fs::create_dir(&workspace).unwrap();
        assistant::change_directory("Ada", &workspace).unwrap();
        let profile = assistant::named("Ada").unwrap();
        assert_eq!(profile.original, cwd);
        std::fs::write(
            profile.dir().join("BRIEFING.md"),
            "# Today\nBuild passed.\nTwo reviews ready.",
        )
        .unwrap();
        let mut picker = cluster.client("picker", false).await;
        let second = picker.new_session().await;
        cluster.server.set_response("Second assistant");
        picker.run_turn("Another turn", "Second assistant").await;
        let second_cwd = picker.agent_for_session(&second).session.cwd.clone();
        assistant::promote(&second, "Jules", &second_cwd, false, false).unwrap();
        let requests = cluster.server.request_bodies().len();
        let mut home = crate::app::assistant_home::AssistantHome::default();
        home.refresh(false);
        assert_eq!(
            home.chief.as_ref().unwrap().lines,
            ["Build passed.", "Two reviews ready."]
        );
        assert_eq!(home.rows[0].label, "Talk to Ada");
        assert!(home.rows.iter().any(|row| row.command == "team"));
        picker.act(Action::SendPrompt("/assistants".into()));
        assert!(picker.app.assistant_picker.is_some());
        picker.act(Action::Assistant("chief", "Jules".into()));
        let roster = assistant::list().unwrap();
        assert_eq!(roster.iter().filter(|a| a.chief).count(), 1);
        assert!(assistant::named("Jules").unwrap().chief);
        assert_eq!(picker.app.active_session_id(), Some(second.as_str()));
        assert!(picker.app.assistant_picker.is_some());
        assert!(picker.app.relaunch.is_none());
        picker.act(Action::Assistant("close", String::new()));
        assert!(picker.app.assistant_picker.is_none());
        picker.sever();
        assistant::demote(&second, "Ada").unwrap();
        assert_eq!(cluster.server.request_bodies().len(), requests);
        let file = profile
            .prepare_home_message("Check reviews\nand report")
            .unwrap();
        let token = file.path().file_name().unwrap().to_str().unwrap();
        let message = profile.take_home_message(token).unwrap();
        assert_eq!(message, "Check reviews\nand report");
        assert!(profile.take_home_message(token).is_err());
        assert!(profile.take_home_message("../USER.md").is_err());
        cluster.server.set_response(format!("{T2} from Home."));
        let mut terminal = cluster.client("home-return", false).await;
        terminal.act(Action::LoadSession(sid.clone(), Some(cwd.clone()), false));
        let effects = dispatch::dispatch_initial_prompt(&mut terminal.app, message);
        terminal.process_effects(effects);
        terminal
            .pump_until("Home prompt completes", |app| {
                app.agents
                    .values()
                    .any(|agent| agent_message_text(agent).contains(T2))
            })
            .await;
        let session = &terminal.agent_for_session(&sid).session;
        assert_eq!(session.cwd, workspace.canonicalize().unwrap());
        let transcript = agent_message_text(terminal.agent_for_session(&sid));
        assert_eq!(occurrences(&transcript, T1), 1);
        assert_eq!(occurrences(&transcript, T2), 1);
        assert_eq!(terminal.app.agents.len(), 1);
        let stale = profile.prepare_home_message("Do not send").unwrap();
        let token = stale.path().file_name().unwrap().to_str().unwrap();
        assistant::demote(&sid, "").unwrap();
        assert!(
            assistant::named("Ada")
                .unwrap()
                .take_home_message(token)
                .is_err()
        );
        home.invalidate();
        home.refresh(true);
        assert_eq!(home.chief.as_ref().unwrap().status, "Chief changed");
        home.invalidate();
        home.refresh(false);
        assert!(home.chief.is_none() && home.rows.is_empty());
        terminal.sever();
    });
}

/// Purpose: Verify that a login job can take over after a detached service exits.
/// Input: A saved Chief and the exclusive lock of the first service.
/// Output: No duplicate attachment. The same job restores the Chief after lock release.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_login_takes_over_after_detached_exit() {
    use xai_grok_shell::assistant;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut first = cluster.client("initial", false).await;
        cluster.server.set_response(T1);
        let sid = first.new_session().await;
        first.run_turn("Initial turn", T1).await;
        let cwd = first.agent_for_session(&sid).session.cwd.clone();
        first.sever();

        for _ in 0..2 {
            let profile = assistant::promote(&sid, "Ada", &cwd, false, false).unwrap();
            let owner = std::fs::File::create(assistant::root().join("service.lock")).unwrap();
            owner.lock().unwrap();
            let service = tokio::spawn(assistant::service::run());
            bounded("second detached start", assistant::service::run_detached())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert!(!service.is_finished());
            assert_eq!(profile.status(), "Connecting");
            drop(owner);
            wait_for_status(&profile, "Online").await;
            assistant::demote(&sid, "").unwrap();
            bounded("last demotion", service).await.unwrap().unwrap();
        }
    });
}

/// Purpose: Verify that the service detects loss of its actor on a live socket.
/// Input: An explicit session close, then a delegated prompt.
/// Output: A new subscription that can complete and acknowledge the prompt.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_recovers_after_actor_close_and_completes_assignment() {
    use xai_grok_shell::assistant;
    use xai_grok_tools::implementations::grok_build::agent_hub::store;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut first = cluster.client("initial", false).await;
        cluster.server.set_response(format!("{T1} initial turn."));
        let sid = first.new_session().await;
        first.run_turn("Initial turn", T1).await;
        let cwd = first.agent_for_session(&sid).session.cwd.clone();
        let profile = assistant::promote(&sid, "Ada", &cwd, false, false).unwrap();
        first.sever();
        let service = tokio::spawn(assistant::service::run());
        wait_for_status(&profile, "Online").await;

        let other = cluster.client("other", false).await;
        let params = serde_json::json!({"sessionId":sid});
        let close = acp::ExtRequest::new(
            "x.ai/session/close",
            serde_json::value::to_raw_value(&params).unwrap().into(),
        );
        acp_send(close, &other.app.acp_tx).await.unwrap();
        wait_for_status(&profile, "Unavailable").await;
        wait_for_status(&profile, "Online").await;

        cluster
            .server
            .set_response(format!("{T2} assignment complete."));
        let root = cluster._grok_home.path().join(store::HUBS_DIR);
        let hub = store::Hub::open(&root, "assistants").unwrap();
        hub.update_meta(|m| {
            m.assignments
                .insert(sid.clone(), vec!["Check the project".into()]);
        })
        .unwrap();
        bounded("acknowledge assignment", async {
            loop {
                let meta = hub.meta().unwrap();
                if meta.assignments.is_empty() && meta.assignments_in_flight.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert!(
            !profile.dir().join("review").exists(),
            "{}",
            profile.status()
        );
        assert!(
            cluster
                .server
                .request_bodies()
                .iter()
                .any(|body| body.to_string().contains("Check the project"))
        );
        assistant::demote(&sid, "").unwrap();
        service.await.unwrap().unwrap();
        other.sever();
    });
}

async fn wait_for_status(profile: &xai_grok_shell::assistant::Assistant, status: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !profile.status().starts_with(status) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected {status}, got {}",
            profile.status()
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Purpose: Verify that the leader rejects demotion if another client starts work.
/// Input: An assistant with Always Approve, a pending demotion and a held turn.
/// Output: The assistant keeps its permissions until an idle retry restores Ask.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_demotion_retries_after_live_work() {
    use xai_grok_shell::assistant;
    // The scenario holds several pager clients across awaits on a test thread.
    run_cluster_scenario(Box::pin(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut first = cluster.client("original", false).await;
        cluster.server.set_response(T1);
        let sid = first.new_session().await;
        first.run_turn("Initial turn", T1).await;
        let cwd = first.agent_for_session(&sid).session.cwd.clone();
        let profile = assistant::promote(&sid, "Ada", &cwd, false, false).unwrap();
        first.sever();
        let service = tokio::spawn(assistant::service::run());
        wait_for_status(&profile, "Online").await;
        let mut driver = cluster.client("driver", false).await;
        driver.load_session(&sid).await;
        let mode = acp::PromptRequest::new(
            acp::SessionId::new(sid.clone()),
            vec![acp::ContentBlock::from("/always-approve on")],
        );
        acp_send(mode, &driver.app.acp_tx).await.unwrap();
        let active = assistant::named("Ada").unwrap();
        assert!(active.yolo);

        let mut viewer = cluster.client("viewer", false).await;
        viewer.load_session(&sid).await;
        viewer.act(Action::Assistant("demote", String::new()));
        let request = viewer.app.assistant_home.pending.take().unwrap();
        cluster.server.hold_agent_completions();
        cluster.server.set_response(T2);
        driver.act(Action::SendPrompt("Work from the other tab".into()));
        driver
            .pump_until("held turn", |app| {
                agent_message_text(app.active_agent().unwrap()).contains(T2)
            })
            .await;
        let error = request
            .apply(&viewer.app, &viewer.app.acp_tx)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("active work"), "{error}");
        assert_eq!(assistant::named("Ada").unwrap(), active);
        assert!(viewer.agent_for_session(&sid).session.is_yolo());

        cluster.server.release_agent_completions();
        driver
            .pump_until("turn ends", |app| {
                app.active_agent().unwrap().session.state.is_idle()
            })
            .await;
        let restored = request
            .apply(&viewer.app, &viewer.app.acp_tx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(assistant::named("Ada").unwrap(), restored);
        assert!(!restored.active && !restored.yolo && !restored.auto);
        service.await.unwrap().unwrap();
        let stale = acp::LoadSessionRequest::new(acp::SessionId::new(sid.clone()), cwd).meta(
            serde_json::json!({
                "assistantGeneration": active.generation,
                "yoloMode": true,
                "noReplay": true
            })
            .as_object()
            .cloned(),
        );
        assert!(acp_send(stale, &driver.app.acp_tx).await.is_err());
        let mut fresh = cluster.client("regular", false).await;
        fresh.load_session(&sid).await;
        assert!(!fresh.agent_for_session(&sid).session.is_yolo());
        fresh.sever();
        driver.sever();
        viewer.sever();
    }));
}

/// Purpose: Verify that a regular session cannot grant unattended permissions.
/// Input: A shared leader, a pager mode change and an explicit ACP downgrade.
/// Output: Only the selected session changes. The downgrade survives a restart.
#[test]
#[ignore = "Uses a local leader socket and isolated BLADERUNNER_HOME. Run alone."]
#[serial_test::serial(BLADERUNNER_HOME)]
fn assistant_permission_changes_are_scoped_and_durable() {
    use xai_grok_shell::assistant;
    run_cluster_scenario(async {
        let mut cluster = PagerLeaderCluster::start().await;
        let mut first = cluster.client("grok-shell", false).await;
        cluster.server.set_response(format!("{T1} initial turn."));
        let sid = first.new_session().await;
        first.run_turn("Initial turn", T1).await;
        let cwd = first.agent_for_session(&sid).session.cwd.clone();
        let profile = assistant::promote(&sid, "Ada", &cwd, false, false).unwrap();
        first.sever();
        let service = tokio::spawn(assistant::service::run());
        wait_for_status(&profile, "Online").await;
        let mut viewer = cluster.client("grok-shell", false).await;
        let regular = viewer.new_session().await;
        assert!(!viewer.agent_for_session(&regular).session.is_yolo());
        viewer.act(Action::SetYoloMode(true));
        bounded("apply regular permission mode", async {
            while !viewer.tasks.is_empty() {
                viewer.pump_once();
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        assert!(viewer.agent_for_session(&regular).session.is_yolo());
        let id = acp::SessionId::new(sid.clone());
        let reload = || {
            acp::LoadSessionRequest::new(id.clone(), cwd.clone())
                .meta(serde_json::json!({"noReplay":true}).as_object().cloned())
        };
        let before = acp_send(reload(), &viewer.app.acp_tx).await.unwrap();
        assert_eq!(before.meta.unwrap()["assistant"]["yolo"], false);
        assert!(!assistant::named("Ada").unwrap().yolo);
        for (command, expected) in [("/always-approve on", true), ("/always-approve off", false)] {
            let req = acp::PromptRequest::new(id.clone(), vec![acp::ContentBlock::from(command)]);
            bounded("apply assistant mode", acp_send(req, &viewer.app.acp_tx))
                .await
                .unwrap();
            assert_eq!(assistant::named("Ada").unwrap().yolo, expected);
        }
        service.abort();
        viewer.sever();
        cluster.kill_leader().await;
        cluster.respawn_leader().await;
        let fresh = cluster.client("after-restart", false).await;
        let after = acp_send(reload(), &fresh.app.acp_tx).await.unwrap();
        assert_eq!(after.meta.unwrap()["assistant"]["yolo"], false);
        assistant::demote(&sid, "").unwrap();
        fresh.sever();
    });
}
