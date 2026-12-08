//! Purpose: Verify authoritative startup decisions before any native command can execute.
//! Input: Isolated persistence replies, deferred restore commands, and a native child boundary.
//! Output: Saved pins remain enforced and rejected startup creates no outside canary.

use super::*;
use crate::session::persistence::PersistenceMsg;

#[tokio::test]
async fn unrequested_startup_reads_a_newly_pinned_authoritative_summary() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let persistence = PersistenceHandle::from_sender_for_test(tx);
    let actor = tokio::spawn(async move {
        let Some(PersistenceMsg::CommandSandboxMode {
            requested,
            respond_to,
        }) = rx.recv().await
        else {
            panic!("startup did not consult the persistence actor");
        };
        assert!(!requested);
        respond_to.send(Ok(true)).unwrap();
    });
    assert!(
        read_effective_mode(&persistence, false, false)
            .await
            .unwrap()
    );
    actor.await.unwrap();
}

#[tokio::test]
async fn an_observed_pin_does_not_bypass_an_unsupported_storage_adapter() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let persistence = PersistenceHandle::from_sender_for_test(tx);
    let actor = tokio::spawn(async move {
        let Some(PersistenceMsg::CommandSandboxMode {
            requested,
            respond_to,
        }) = rx.recv().await
        else {
            panic!("startup did not consult the persistence actor");
        };
        assert!(requested);
        respond_to
            .send(Err(std::io::Error::other(
                "adapter cannot preserve the pin",
            )))
            .unwrap();
    });
    assert!(
        read_effective_mode(&persistence, false, true)
            .await
            .is_err()
    );
    actor.await.unwrap();
}

#[tokio::test]
async fn confined_restore_refuses_before_the_native_restore_command_executes() {
    let root = tempfile::tempdir().unwrap();
    let canary = root.path().join("restore-ran");
    let restore = async {
        #[allow(
            clippy::disallowed_methods,
            reason = "isolated native restore canary fixture"
        )]
        let status = tokio::process::Command::new("/usr/bin/touch")
            .arg(&canary)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        Some(serde_json::json!({"restored": true}))
    };
    assert!(restore_code(true, true, restore).await.is_err());
    assert!(!canary.exists());
    assert!(
        restore_code(true, false, async {
            panic!("unrequested restore was polled")
        })
        .await
        .unwrap()
        .is_none()
    );
    let restore = async {
        #[allow(
            clippy::disallowed_methods,
            reason = "isolated native restore canary fixture"
        )]
        let status = tokio::process::Command::new("/usr/bin/touch")
            .arg(&canary)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        Some(serde_json::json!({"restored": true}))
    };
    assert!(restore_code(false, true, restore).await.unwrap().is_some());
    assert!(canary.exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn saved_child_pin_opens_an_independent_boundary_and_startup_rollback_is_exact() {
    const FIXTURE: &str = "BLADERUNNER_CHILD_PIN_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let isolated = tempfile::tempdir().unwrap();
        #[allow(clippy::disallowed_methods, reason = "isolate native fixture config and grant files from the developer home")]
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "session::command_sandbox::tests::saved_child_pin_opens_an_independent_boundary_and_startup_rollback_is_exact", "--nocapture"])
            .env(FIXTURE, "1")
            .env("BLADERUNNER_HOME", isolated.path().join("state"))
            .env("BLADERUNNER_COMMAND_SANDBOX", "off")
            .env("GROK_LEADER_SOCKET", isolated.path().join("control/leader.sock"))
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("C11_CHILD_PIN_FIXTURE_COMPLETED"),
            "native fixture did not execute: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    let isolated = tempfile::tempdir().unwrap();
    let cwd = AbsPathBuf::new(isolated.path().to_owned()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let persistence = PersistenceHandle::from_sender_for_test(tx);
    let actor = tokio::spawn(async move {
        while let Some(PersistenceMsg::CommandSandboxMode { respond_to, .. }) = rx.recv().await {
            let _ = respond_to.send(Ok(true));
        }
    });
    let (runtime, router) = tokio::task::LocalSet::new()
        .run_until(async {
            let (gateway, _messages) = tokio::sync::mpsc::unbounded_channel();
            let (permissions, _events) = xai_grok_workspace::permission::spawn_permission_manager(
                acp::SessionId::new("empty-policy-parent"),
                xai_acp_lib::AcpAgentGatewaySender::new(gateway),
                cwd.clone(),
                xai_grok_workspace::permission::types::ClientType::Generic,
                Some(Default::default()),
                Vec::new(),
                Vec::new(),
                false,
                None,
            );
            assert!(
                permissions
                    .sandbox_filesystem_permissions()
                    .await
                    .unwrap()
                    .is_none(),
                "the real initialized manager must publish an empty inherited policy"
            );
            let unavailable = xai_grok_workspace::permission::PermissionHandle::AllowAll;
            let refused = open_child(&persistence, &cwd, None, None, Some(&unavailable)).await;
            let failure = match refused {
                Err(failure) => failure,
                Ok(_) => panic!("a permission lookup error must refuse the pinned child"),
            };
            assert!(
                serde_json::to_string(&failure)
                    .unwrap()
                    .contains("permission manager is unavailable")
            );
            open_child(&persistence, &cwd, None, None, Some(&permissions))
                .await
                .expect(
                    "an initialized empty parent policy must permit an independent child boundary",
                )
                .unwrap()
        })
        .await;
    assert_eq!(
        runtime.workspace_root(),
        xai_grok_sandbox::command::canonical_path(cwd.as_path())
    );
    let inside = cwd.join("envrc-inside");
    let outside = xai_grok_config::grok_home().join("envrc-outside");
    std::fs::write(
        cwd.join(".envrc"),
        format!(
            "touch '{}'\ntouch '{}'\n",
            inside.as_path().display(),
            outside.display()
        ),
    )
    .unwrap();
    xai_grok_workspace::envrc::spawn_envrc_load_with_sandbox(
        cwd.as_path().to_owned(),
        true,
        Some(runtime.clone()),
    )
    .join()
    .await;
    assert!(inside.as_path().exists());
    assert!(!outside.exists());
    let registration = router
        .register_owner("build-error".into(), runtime.clone())
        .unwrap();
    let failed: Result<(), &'static str> = async {
        let _guard = StartupRegistration::new(router.clone(), "build-error".into(), registration);
        Err("agent construction refused")
    }
    .await;
    assert!(failed.is_err());
    let replacement = router
        .register_owner("build-error".into(), runtime.clone())
        .unwrap();
    router.rollback_owner("build-error", &replacement);
    let registration = router
        .register_owner("cancelled".into(), runtime.clone())
        .unwrap();
    let guard = StartupRegistration::new(router.clone(), "cancelled".into(), registration);
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _guard = guard;
        started.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    ready.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let replacement = router
        .register_owner("cancelled".into(), runtime.clone())
        .unwrap();
    router.rollback_owner("cancelled", &replacement);
    for owner in ["before-first-poll", "actor-panic"] {
        let registration = router
            .register_owner(owner.into(), runtime.clone())
            .unwrap();
        let guard = StartupRegistration::new(router.clone(), owner.into(), registration);
        let task = tokio::spawn(async move {
            let _guard = guard;
            if owner == "actor-panic" {
                panic!("isolated actor task panic");
            }
            std::future::pending::<()>().await;
        });
        if owner == "before-first-poll" {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(task.await.unwrap_err().is_panic());
        }
        let replacement = router
            .register_owner(owner.into(), runtime.clone())
            .unwrap();
        router.rollback_owner(owner, &replacement);
    }
    let registration = router
        .register_owner("failed".into(), runtime.clone())
        .unwrap();
    drop(StartupRegistration::new(
        router.clone(),
        "failed".into(),
        registration.clone(),
    ));
    let replacement = router
        .register_owner("failed".into(), runtime.clone())
        .unwrap();
    router.rollback_owner("failed", &registration);
    assert!(
        router
            .register_owner("failed".into(), runtime.clone())
            .is_err()
    );
    router.rollback_owner("failed", &replacement);
    assert!(router.register_owner("failed".into(), runtime).is_ok());
    actor.abort();
    println!("C11_CHILD_PIN_FIXTURE_COMPLETED");
}

#[tokio::test]
async fn ephemeral_chat_accepts_explicit_enforcement_without_a_durable_store() {
    let persistence = PersistenceHandle::noop();
    assert!(
        read_effective_mode(&persistence, true, false)
            .await
            .unwrap()
    );
    assert!(
        !read_effective_mode(&persistence, false, false)
            .await
            .unwrap()
    );
}
