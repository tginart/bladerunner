//! Exercise the desktop through the real pager, shell and PTY input paths.
use crate::common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses the pager binary and a local mock inference server"]
async fn desktop_preserves_session_and_interactive_shell() {
    let content = ContentController::start().await.expect("mock inference");
    configure_mock(&content);
    content.set_response("desktop-continuity-sentinel");
    let binary = pager_binary().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("desktop.txt"), "desktop file").unwrap();
    let mut h = PtyHarness::spawn_with_content_in_dir(
        &binary,
        40,
        120,
        &content,
        &["--no-leader", "--fullscreen"],
        Some(repo.path()),
    )
    .unwrap();
    let wait = Duration::from_secs(15);
    h.wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .unwrap();
    h.inject_keys(b"hello\r").unwrap();
    h.wait_for_text("desktop-continuity-sentinel", Duration::from_secs(30))
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("desktop.txt", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.inject_keys(b"\x1b[24~t").unwrap();
    h.wait_for_text("Terminal", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.inject_keys(b"printf 'nested-%s\\n' terminal-ready\r")
        .unwrap();
    h.wait_for_text("nested-terminal-ready", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    // Ctrl+Alt+Right must reach the desktop before the shell.
    h.inject_keys(b"\x1b[1;7C").unwrap();
    h.wait_until("terminal snaps to the right half", wait, |p| {
        locate_screen_text(&p.screen_contents(), "⠿ Terminal")
            .is_some_and(|(_, column)| column == 61)
    })
    .unwrap();
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.wait_for_text("desktop-continuity-sentinel", wait)
        .unwrap();
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("nested-terminal-ready", wait).unwrap();
    h.inject_keys(b"\x1b[24~a").unwrap();
    h.wait_for_text("Session chat", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    content.set_response("AVATAR_REPLY");
    h.inject_keys(b"read the desktop\r").unwrap();
    h.wait_for_text("AVATAR_REPLY", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    let connection = content
        .requests()
        .into_iter()
        .filter_map(|entry| entry.body)
        .find_map(|body| {
            let text = body.to_string();
            let (_, rest) = text.split_once("desktop --connection ")?;
            uuid::Uuid::parse_str(rest.get(..36)?).ok()
        })
        .expect("the session model received the desktop capability");
    let control = |args: &[&str]| {
        let output = std::process::Command::new(&binary)
            .current_dir(repo.path())
            .env("BLADERUNNER_HOME", content.sandbox().grok_home())
            .arg("desktop")
            .arg("--connection")
            .arg(connection.to_string())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let desktop = control(&["inspect"]);
    let terminal = desktop["windows"][0]["id"].as_str().unwrap();
    assert!(
        control(&["inspect", terminal])["screen"]
            .as_str()
            .unwrap()
            .contains("nested-terminal-ready")
    );
    assert_eq!(control(&["arrange", terminal, "left"])["placement"], "Left");
    let bin_dir = repo.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let dashboard = bin_dir.join("test-dashboard");
    std::fs::write(&dashboard, "#!/bin/sh\necho project-command\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dashboard, std::fs::Permissions::from_mode(0o700)).unwrap();
    control(&["shortcut", "Test dashboard", "--", "./bin/test-dashboard"]);
    let created = control(&[
        "run",
        "--title",
        "Test dashboard",
        "--",
        "./bin/test-dashboard",
    ]);
    control(&["unlink", "Test dashboard"]);
    assert!(dashboard.is_file());
    let result_id = created["window"].as_str().unwrap();
    h.wait_until("agent-created command renders", wait, |_| {
        control(&["inspect", result_id])["screen"]
            .as_str()
            .unwrap()
            .contains("project-command")
    })
    .unwrap();
    assert_eq!(control(&["inspect"])["focus"], terminal);
    let transfer = control(&[
        "run",
        "--title",
        "Transfer",
        "--",
        "/bin/sh",
        "-c",
        "while test ! -f release; do sleep 0.1; done; echo TRANSFER_INCOMPLETE; exit 17",
    ]);
    let transfer_id = transfer["window"].as_str().unwrap();
    control(&["arrange", transfer_id, "minimize"]);
    std::fs::write(repo.path().join("release"), "").unwrap();
    h.wait_for_text("◈ !", wait).unwrap();
    assert_eq!(control(&["inspect"])["focus"], terminal);
    let saw_failure = || {
        content.requests().iter().any(|r| {
            r.body
                .as_ref()
                .is_some_and(|b| b.to_string().contains("TRANSFER_INCOMPLETE"))
        })
    };
    assert!(!saw_failure());
    content.set_response("INVESTIGATED_TRANSFER");
    h.inject_keys(b"\x1b[24~a").unwrap();
    h.wait_for_text("INVESTIGATED_TRANSFER", wait).unwrap();
    assert!(
        content
            .requests()
            .iter()
            .filter_map(|entry| entry.body.as_ref())
            .any(|body| {
                let history = body.to_string();
                history.contains("TRANSFER_INCOMPLETE")
                    && history.contains("AVATAR_REPLY")
                    && history.contains("desktop-continuity-sentinel")
            }),
        "the investigation should include both earlier turns in the same conversation"
    );
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.wait_for_text(
        "Please investigate the failure in desktop window Transfer",
        wait,
    )
    .unwrap();
    h.quit().unwrap();
}

fn configure_mock(content: &ContentController) {
    let config = format!(
        r#"[ui]
language = "en"
[models]
default = "mock"
allowed_models = ["mock"]
[model.mock]
model = "test-model"
base_url = "{}"
api_key = "test"
"#,
        content.url()
    );
    std::fs::write(content.sandbox().grok_home().join("config.toml"), config).unwrap();
}

/*
Purpose: Check the first turn in a New Agent window after a dock click.
Input: A compact desktop, mouse reports, and a mock model.
Output: The child shows its reply. The parent keeps its own chat.
*/
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses nested pager processes and a local mock inference server"]
async fn desktop_new_agent_from_dock() {
    let content = start_mock_model().await;
    content.set_response("PARENT_REPLY");
    let repo = tempfile::tempdir().unwrap();
    let mut h = PtyHarness::spawn_with_content_in_dir(
        &pager_binary().unwrap(),
        24,
        80,
        &content,
        &["--fullscreen", "hello"],
        Some(repo.path()),
    )
    .unwrap();
    let wait = Duration::from_secs(20);
    h.wait_for_text("PARENT_REPLY", wait).unwrap();
    h.wait_for_turn_idle(wait).unwrap();
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("Desktop controls", wait).unwrap();
    h.inject_keys(sgr_mouse(35, 23, 40, 'M').as_bytes())
        .unwrap();
    h.wait_for_text("New Agent", wait).unwrap();
    let (row, col) = locate_screen_text(&h.screen_contents(), "New Agent").unwrap();
    let click = format!(
        "{}{}",
        sgr_mouse(0, row, col, 'M'),
        sgr_mouse(0, row, col, 'm')
    );
    h.inject_keys(click.as_bytes()).unwrap();
    h.wait_for_text("⠿ New Agent", wait).unwrap();
    h.wait_for_text("Shift+Tab:mode", wait).unwrap();
    assert!(!h.contains_text("Starting Bladerunner"));

    // A small move after the click reveals the dock again.
    h.inject_keys(sgr_mouse(35, row, col + 1, 'M').as_bytes())
        .unwrap();
    h.wait_for_text("›_ Terminal", wait).unwrap();
    content.set_response("CHILD_REPLY");
    h.inject_keys(b"first question\r").unwrap();
    h.wait_for_text("CHILD_REPLY", wait).unwrap();
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.wait_for_text("PARENT_REPLY", wait).unwrap();
    assert!(!h.contains_text("CHILD_REPLY"));
    h.quit().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses nested pager processes and a local mock inference server"]
async fn desktop_minimized_agents_route_separate_approvals() {
    let content = ContentController::start().await.unwrap();
    configure_mock(&content);
    content.set_response("PARENT_READY");
    let repo = tempfile::tempdir().unwrap();
    let binary = pager_binary().unwrap();
    let mut h = PtyHarness::spawn_with_content_in_dir(
        &binary,
        48,
        140,
        &content,
        &["--no-leader", "--fullscreen"],
        Some(repo.path()),
    )
    .unwrap();
    let wait = Duration::from_secs(35);
    h.wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .unwrap();
    h.inject_keys(b"hello\r").unwrap();
    h.wait_for_text("PARENT_READY", wait).unwrap();
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("Desktop controls", wait).unwrap();
    for name in ["first.txt", "second.txt"] {
        let file = repo.path().join(name);
        std::fs::write(&file, "before\n").unwrap();
        h.inject_keys(b"\x1b[24~n").unwrap();
        h.wait_for_text("Shift+Tab:mode", wait)
            .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
        let _turn = expect_tool_turn(
            &content,
            name,
            "search_replace",
            json!({"file_path":file,"old_string":"before","new_string":"after"}).to_string(),
        );
        content.set_response("CHILD_FINISHED");
        h.inject_keys(b"edit the fixture\r").unwrap();
        // Minimize before the worker's approval publication reaches the parent.
        h.inject_keys(b"\x1b[24~-").unwrap();
        h.wait_until("child approval published", wait, |_| {
            let dir = content.sandbox().grok_home().join("desktop/approvals");
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| std::fs::read(entry.path().join("pending")).ok())
                .filter(|bytes| bytes.as_slice() != b"[]")
                .count()
                == if name == "first.txt" { 1 } else { 2 }
        })
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
        h.wait_for_text("◈ !", wait).unwrap();
    }
    let (row, col) = locate_screen_text(&h.screen_contents(), "◈ !").unwrap();
    h.inject_keys(
        format!(
            "{}{}",
            sgr_mouse(0, row, col, 'M'),
            sgr_mouse(0, row, col, 'm')
        )
        .as_bytes(),
    )
    .unwrap();
    h.wait_for_text("Needs attention", wait).unwrap();
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("No, reject", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("first.txt")).unwrap(),
        "before\n"
    );
    check_permission_typeahead(&mut h);
    // Approve this edit once in its own permission view.
    h.inject_keys(b"3").unwrap();
    h.wait_until("only the first edit is applied", wait, |_| {
        std::fs::read_to_string(repo.path().join("first.txt")).unwrap() == "after\n"
    })
    .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("second.txt")).unwrap(),
        "before\n"
    );
    h.inject_keys(b"\x1b[24~a").unwrap();
    h.wait_for_text("No, reject", wait).unwrap();
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.quit().unwrap();
}

/// A nested multiplexer keeps its split, editor buffer and input target as the
/// outer desktop window moves through the dock and changes terminal size.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires tmux, vi, the pager binary and a local mock inference server"]
async fn desktop_hosts_a_live_tmux_editor_across_resize_and_minimize() {
    let content = ContentController::start().await.unwrap();
    configure_mock(&content);
    content.set_response("TMUX_READY");
    let repo = tempfile::tempdir().unwrap();
    let binary = pager_binary().unwrap();
    let mut h = PtyHarness::spawn_with_content_in_dir(
        &binary,
        44,
        128,
        &content,
        &["--no-leader", "--fullscreen"],
        Some(repo.path()),
    )
    .unwrap();
    let wait = Duration::from_secs(25);
    h.wait_for_text(WELCOME_SCREEN_SENTINEL, WELCOME_TIMEOUT)
        .unwrap();
    h.inject_keys(b"hello\r").unwrap();
    h.wait_for_text("TMUX_READY", wait).unwrap();
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("Desktop controls", wait).unwrap();
    h.inject_keys(b"\x1b[24~t").unwrap();
    h.wait_for_text("Terminal", wait).unwrap();
    let socket = format!("br-test-{}", uuid::Uuid::new_v4().simple());
    let command = format!(
        "tmux -f /dev/null -L {socket} new-session -s brnested -n work 'vi -u NONE note.txt' \\; set-option -s exit-unattached on \\; split-window -h /bin/sh\r"
    );
    h.inject_keys(command.as_bytes()).unwrap();
    h.wait_for_text("[brnested]", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.inject_keys(b"printf '%s-%s\\n' pane two\r").unwrap();
    h.wait_for_text("pane-two", wait).unwrap();
    h.inject_keys(b"\x02o").unwrap();
    h.inject_keys(b"iouter-window-keeps-editor").unwrap();
    h.wait_for_text("outer-window-keeps-editor", wait).unwrap();
    h.inject_keys(b"\x1b[24~-").unwrap();
    h.wait_until("tmux window minimized", wait, |p| {
        !p.contains_text("[brnested]")
    })
    .unwrap();
    h.resize(39, 114).unwrap();
    h.inject_keys(b"\x1b[24~d").unwrap();
    h.wait_for_text("▣ Terminal", wait).unwrap();
    let (row, col) = locate_screen_text(&h.screen_contents(), "▣ Terminal").unwrap();
    let click = format!(
        "{}{}",
        sgr_mouse(0, row, col, 'M'),
        sgr_mouse(0, row, col, 'm')
    );
    h.inject_keys(click.as_bytes()).unwrap();
    h.wait_for_text("outer-window-keeps-editor", wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.inject_keys(b"\x1b[24~m").unwrap();
    h.inject_keys(b"-confirmed\x1b:wq\r").unwrap();
    h.wait_until("nested vi writes after restore", wait, |_| {
        std::fs::read_to_string(repo.path().join("note.txt"))
            .is_ok_and(|v| v.contains("outer-window-keeps-editor-confirmed"))
    })
    .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.wait_until("remaining tmux shell owns the full width", wait, |p| {
        p.screen_contents()
            .lines()
            .any(|line| !line.contains('│') && line.contains("printf"))
    })
    .unwrap();
    h.inject_keys(b"exit\r").unwrap();
    h.wait_until("inner tmux exited", wait, |p| {
        !p.contains_text("[brnested]")
    })
    .unwrap();
    h.inject_keys(b"exit\r").unwrap();
    h.wait_for_text("Exited 0", wait).unwrap();
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.quit().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the pager binary, real local sessions and a mock inference server"]
async fn desktop_resumes_the_saved_layout_after_full_quit() {
    let binary = pager_binary().unwrap();
    let wait = Duration::from_secs(25);
    for reconnect in [false, true] {
        let content = ContentController::start().await.unwrap();
        configure_mock(&content);
        content.set_response("SESSION_SAVED");
        let repo = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let spawn = |flag: &str| {
            PtyHarness::spawn_with_content_in_dir(
                &binary,
                44,
                128,
                &content,
                &["--no-leader", "--fullscreen", flag, &id],
                Some(repo.path()),
            )
            .unwrap()
        };
        let mut h = spawn("--session-id");
        h.wait_for_text("Shift+Tab", wait).unwrap();
        h.inject_keys(b"hello\r").unwrap();
        h.wait_for_text("SESSION_SAVED", wait).unwrap();
        inject_keys_paced(&mut h, b"/desktop");
        h.inject_keys(b"\r").unwrap();
        h.wait_for_text("Desktop controls", wait).unwrap();
        if reconnect {
            h.inject_keys(b"\x1b[24~s").unwrap();
            h.wait_for_text("Stop apps and restore layout", wait)
                .unwrap();
            h.inject_keys(b"\x1b[B\x1b[B\r").unwrap();
            h.wait_for_text("Keep apps and reconnect", wait).unwrap();
            h.inject_keys(b"\x1b[24~x").unwrap();
        }
        h.inject_keys(b"\x1b[24~t").unwrap();
        h.wait_for_text("Terminal", wait).unwrap();
        h.inject_keys(b"echo $$ > pid; printf '%s-%s\\n' saved shell\r")
            .unwrap();
        h.wait_for_text("saved-shell", wait).unwrap();
        let pid = std::fs::read_to_string(repo.path().join("pid")).unwrap();
        h.inject_keys(b"\x1b[24~q").unwrap();
        h.wait_for_text("SESSION_SAVED", wait).unwrap();
        inject_keys_paced(&mut h, b"/quit");
        h.inject_keys(b"\r").unwrap();
        h.wait_for_exit_and_drain(wait, Duration::from_millis(200))
            .unwrap();
        drop(h);

        let mut h = spawn("--resume");
        h.wait_for_text("SESSION_SAVED", wait).unwrap();
        inject_keys_paced(&mut h, b"/desktop");
        h.inject_keys(b"\r").unwrap();
        if reconnect {
            h.wait_for_text("saved-shell", wait).unwrap();
            h.inject_keys(b"printf 'reconnected:%s\\n' \"$$\"\r")
                .unwrap();
            h.wait_for_text(&format!("reconnected:{}", pid.trim()), wait)
                .unwrap();
            h.inject_keys(b"exit\r").unwrap();
            h.wait_for_text("Exited 0", wait).unwrap();
        } else {
            h.wait_for_text("Stopped", wait).unwrap();
            h.wait_until("default quit stopped the original process", wait, |_| {
                let pid = pid.trim().parse::<i32>().unwrap();
                // kill(0) queries the PID without delivering a signal.
                (unsafe { libc::kill(pid, 0) }) == -1
            })
            .unwrap();
        }
        h.inject_keys(b"\x1b[24~q").unwrap();
        h.wait_for_text("SESSION_SAVED", wait).unwrap();
        inject_keys_paced(&mut h, b"/quit");
        h.inject_keys(b"\r").unwrap();
        h.wait_for_exit_and_drain(wait, Duration::from_millis(200))
            .unwrap();
    }
}

/// Drive the same mouse protocol a terminal emulator sends, including a quick
/// drag where the final cell appears only in the button-release report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the pager binary, a local PTY and a mock inference server"]
async fn desktop_pointer_moves_and_resizes_windows_chat_and_file_tiles() {
    let content = ContentController::start().await.unwrap();
    configure_mock(&content);
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join("PointerFolder");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("hello.txt"), "FILE_TILE_OPENED").unwrap();
    let mut h = PtyHarness::spawn_with_content_env_in_dir(
        &pager_binary().unwrap(),
        44,
        120,
        &content,
        &[
            "--no-leader",
            "--fullscreen",
            "--session-id",
            &uuid::Uuid::new_v4().to_string(),
        ],
        &[("CODEX_SHELL", "1")],
        Some(project.path()),
    )
    .unwrap();
    let wait = Duration::from_secs(12);
    h.wait_for_text("Shift+Tab", wait).unwrap();
    inject_keys_paced(&mut h, b"/desktop");
    h.inject_keys(b"\r").unwrap();
    h.wait_for_text("PointerFolder", wait).unwrap();
    write_screen_dump_if_requested(&h, "desktop-icon-tiles");
    // Click the empty padding at the left of the icon and above its filename.
    let (name_row, _) = locate_screen_text(&h.screen_contents(), "PointerFolder").unwrap();
    let click = |row, col| {
        format!(
            "{}{}",
            sgr_mouse(0, row, col, 'M'),
            sgr_mouse(0, row, col, 'm')
        )
    };
    h.inject_keys(click(name_row - 1, 1).repeat(2).as_bytes())
        .unwrap();
    h.wait_for_text("hello.txt", wait).unwrap();
    h.inject_keys(click(name_row - 1, 1).repeat(2).as_bytes())
        .unwrap();
    h.wait_for_text("FILE_TILE_OPENED", wait).unwrap();
    h.inject_keys(b"\x1b[24~x").unwrap();
    // Open the terminal from the centered dock using the pointer.
    let bottom = 43;
    h.inject_keys(sgr_mouse(35, bottom, 60, 'M').as_bytes())
        .unwrap();
    h.wait_for_text("New Agent", wait).unwrap();
    write_screen_dump_if_requested(&h, "desktop-centered-dock");
    let screen = h.screen_contents();
    let dock = screen.lines().nth(bottom as usize).unwrap();
    let left = dock.len() - dock.trim_start().len();
    let right = 120 - (dock.trim_end().chars().count());
    assert!(left.abs_diff(right) <= 2, "{dock}");
    let (r, c) = locate_screen_text(&screen, "›_ Terminal").unwrap();
    h.inject_keys(click(r, c + 2).as_bytes()).unwrap();
    h.wait_for_text("⠿ Terminal", wait).unwrap();
    let pos = |h: &PtyHarness, text: &str| locate_screen_text(&h.screen_contents(), text).unwrap();
    let drag = |from: (u16, u16), to: (u16, u16)| {
        format!(
            "{}{}{}",
            sgr_mouse(0, from.0, from.1, 'M'),
            sgr_mouse(32, (from.0 + to.0) / 2, (from.1 + to.1) / 2, 'M'),
            sgr_mouse(0, to.0, to.1, 'm')
        )
    };
    let (r, c) = pos(&h, "⠿ Terminal");
    let before_refocus = h.raw_output().len();
    h.inject_keys(
        format!(
            "\x1b[O\x1b[I{}{}",
            sgr_mouse(0, r, c + 2, 'M'),
            sgr_mouse(32, r + 1, c + 6, 'M')
        )
        .as_bytes(),
    )
    .unwrap();
    h.wait_until("window moves while held", wait, |p| {
        locate_screen_text(&p.screen_contents(), "⠿ Terminal") == Some((r + 1, c + 4))
    })
    .unwrap();
    // xterm.js removes its held-button motion listener on the first click-only
    // mode set, even if all-motion mode is restored in the same write.
    let refocus = &h.raw_output()[before_refocus..];
    let set_mode = |mode: &[u8]| refocus.windows(mode.len()).any(|bytes| bytes == mode);
    assert!(set_mode(b"\x1b[?1003h"));
    assert!(!set_mode(b"\x1b[?1000h"));
    h.inject_keys(sgr_mouse(35, r + 2, c + 8, 'M').as_bytes())
        .unwrap();
    h.wait_until(
        "captured motion moves the window before release",
        wait,
        |p| locate_screen_text(&p.screen_contents(), "⠿ Terminal") == Some((r + 2, c + 6)),
    )
    .unwrap();
    h.inject_keys(sgr_mouse(0, r + 3, c + 10, 'm').as_bytes())
        .unwrap();
    h.wait_until("title follows the release cell", wait, |p| {
        locate_screen_text(&p.screen_contents(), "⠿ Terminal") == Some((r + 3, c + 8))
    })
    .unwrap();
    let grip = pos(&h, "╱╱◢");
    h.inject_keys(sgr_mouse(0, grip.0, grip.1, 'M').as_bytes())
        .unwrap();
    let initial_rows = grip.0 - (r + 3) - 1;
    let initial_cols = grip.1 + 2 - (c + 8 - 1) - 1;
    for (motion, dy, dx) in [(35, 1, 2), (32, 2, 4)] {
        h.inject_keys(sgr_mouse(motion, grip.0 + dy, grip.1 + dx, 'M').as_bytes())
            .unwrap();
        let rows = initial_rows + dy;
        let cols = initial_cols + dx;
        h.wait_for_text(&format!("{cols} × {rows}"), wait).unwrap();
        assert_eq!(pos(&h, "╱╱◢"), (grip.0 + dy, grip.1 + dx));
        h.inject_keys(b"printf 'live-%s\\n' \"$(stty size)\"\r")
            .unwrap();
        h.wait_for_text(&format!("live-{rows} {cols}"), wait)
            .unwrap();
    }
    h.inject_keys(sgr_mouse(0, grip.0 + 2, grip.1 + 5, 'm').as_bytes())
        .unwrap();
    h.wait_until("both resize axes follow the grip", wait, |p| {
        locate_screen_text(&p.screen_contents(), "╱╱◢") == Some((grip.0 + 2, grip.1 + 5))
    })
    .unwrap();
    assert!(
        !h.screen_contents()
            .contains(&format!("{} × {}", initial_cols + 4, initial_rows + 2))
    );
    h.inject_keys(b"printf 'pty-%s\\n' \"$(stty size)\"\r")
        .unwrap();
    let size = format!(
        "pty-{} {}",
        grip.0 + 2 - (r + 3) - 1,
        grip.1 + 5 + 2 - (c + 8 - 1) - 1
    );
    h.wait_for_text(&size, wait)
        .unwrap_or_else(|e| panic!("{e}\n{}", h.screen_contents()));
    h.inject_keys(b"\x1b[24~a").unwrap();
    h.wait_for_text("Session chat", wait).unwrap();
    let (header, left) = pos(&h, "⠿  Session chat");
    let divider = left - 1;
    h.inject_keys(sgr_mouse(0, header + 5, divider, 'M').as_bytes())
        .unwrap();
    h.inject_keys(sgr_mouse(35, header + 5, divider - 8, 'M').as_bytes())
        .unwrap();
    h.wait_until("chat divider changes the width", wait, |p| {
        locate_screen_text(&p.screen_contents(), "⠿  Session chat") == Some((header, left - 8))
    })
    .unwrap();
    // Real terminal focus loss can swallow the release. Hovering after refocus
    // must leave the rail where the drag stopped.
    h.inject_keys(b"\x1b[O\x1b[I").unwrap();
    h.inject_keys(sgr_mouse(35, bottom, 30, 'M').as_bytes())
        .unwrap();
    h.wait_for_text("New Agent", wait).unwrap();
    assert_eq!(pos(&h, "⠿  Session chat"), (header, left - 8));
    h.inject_keys(drag((header, left - 5), (header + 7, left - 26)).as_bytes())
        .unwrap();
    h.wait_for_text("Dock ⇥", wait).unwrap();
    let (r, c) = pos(&h, "Dock ⇥");
    assert_eq!(r, header + 7);
    write_screen_dump_if_requested(&h, "desktop-floating-chat");
    h.inject_keys(click(r, c + 1).as_bytes()).unwrap();
    h.wait_until("chat redocks at its previous width", wait, |p| {
        locate_screen_text(&p.screen_contents(), "⠿  Session chat") == Some((header, left - 8))
    })
    .unwrap();
    h.inject_keys(b"\x1b[24~q").unwrap();
    h.quit().unwrap();
}
