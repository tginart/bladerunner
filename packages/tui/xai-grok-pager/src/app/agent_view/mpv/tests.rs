//! Purpose: Check video controls and the Kitty transport.
//! Input: Scrub coordinates, IPC events and sample packets.
//! Output: Assertions on the target times and terminal commands.

use super::*;

#[test]
fn assistant_video_requires_an_explicit_embed() {
    use crate::scrollback::block::{BlockContent, RenderBlock};

    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    std::fs::write(&clip, b"video").unwrap();
    let mention = RenderBlock::agent_message(format!("Saved {}", clip.display()));
    let embed = RenderBlock::agent_message(format!("![]({})", clip.display()));
    assert!(mention.inline_media().is_none());
    assert!(embed.video_references()[0].embedded);
    assert_eq!(
        embed.inline_media().is_some(),
        crate::inline_media_ffmpeg::local_kitty()
    );
}

#[test]
fn retina_cells_fit_full_hd_without_horizontal_stretch() {
    let window = || crossterm::terminal::WindowSize {
        columns: 150,
        rows: 52,
        width: 2400,
        height: 1560,
    };
    assert_eq!(frame_size(130, 36, Some(window())), (120, 36));
    assert_eq!(frame_size(80, 36, Some(window())), (80, 24));
    assert_eq!(frame_size(130, 36, None), (128, 36));
}

#[test]
fn scrubbing_clamps_both_edges_and_hits_the_middle() {
    let bar = Rect::new(12, 3, 41, 1);
    assert_eq!(seek_percent(bar, 0), 0.0);
    assert_eq!(seek_percent(bar, 12), 0.0);
    assert_eq!(seek_percent(bar, 32), 50.0);
    assert_eq!(seek_percent(bar, 52), 100.0);
    assert_eq!(seek_percent(bar, 500), 100.0);
}

#[cfg(unix)]
#[test]
fn only_mpv_shared_memory_reaches_the_terminal() {
    let packet = b"\x1b[0;0f\x1b_Ga=T,t=s,f=24,s=1920,v=1080,C=1,q=2,m=1;L21wdi1raXR0eS0weDdmNTBkNWU1MA==\x1b\\";
    let name = unix::shared_frame(packet).unwrap();
    let bytes = unix::frame_bytes(17, name, "PLACE");
    let payload = std::str::from_utf8(&bytes).unwrap();
    assert!(payload.contains("s=1920,v=1080,i=17,q=2"));
    assert!(payload.contains("PLACE"));
    assert!(!payload.contains("0;0f"));
    for invalid in [
        &b"\x1b_Ga=d;\x1b\\"[..],
        b"\x1b_Ga=T,t=s;L3RtcC9zZWNyZXQ=\x1b\\",
        b"\x1b_Ga=T,t=s;\x1b[2J\x1b\\",
        b"\x1b_Ga=T,t=s;L21wdi1raXR0eS0weDdmNTBkNWU1MA==",
    ] {
        assert!(unix::shared_frame(invalid).is_none());
    }
}

#[cfg(unix)]
#[test]
fn clock_and_mute_follow_mpv_after_a_seek() {
    let mut status = Status::default();
    for (name, data) in [
        ("duration", json!(61.5)),
        ("time-pos", json!(42.0)),
        ("pause", json!(true)),
        ("time-pos", json!(8.25)),
        ("mute", json!(true)),
    ] {
        unix::update_status(
            &mut status,
            &json!({
                "event":"property-change","name":name,"data":data
            }),
        );
    }
    assert_eq!(clock(status.duration_s), "1:01");
    assert_eq!(clock(status.position_s), "0:08");
    assert!(status.paused && status.muted);
}

/// Purpose: Exercise real video, audio and controls in the Bladerunner terminal.
/// Input: A local Kitty window and a 20-second clip in BLADERUNNER_TEST_VIDEO.
/// Output: A visible playback test. No agent or network connection is necessary.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Kitty, mpv and a local 20 second video with audio"]
async fn live_kitty_playback() {
    use crate::app::app_view::tests::test_app_with_agent;
    use crate::app::{actions::Action, dispatch::dispatch};
    use crate::render::draw::{EscapeQueueGuard, TermWriter, spawn_writer_thread};
    use crossterm::event::Event;
    use std::time::Duration;

    let path = PathBuf::from(std::env::var_os("BLADERUNNER_TEST_VIDEO").unwrap());
    assert!(crate::inline_media_ffmpeg::can_play_with_mpv());
    let (tx, sync, _events, _worker) = spawn_writer_thread();
    let writer = TermWriter::new(tx, sync).unwrap();
    let _guard = EscapeQueueGuard::install(writer.escape_writer());
    let mut terminal =
        xai_ratatui_inline::Terminal::new(ratatui::backend::CrosstermBackend::new(writer)).unwrap();
    let mut app = test_app_with_agent();
    let id = app.visible_agent_id().unwrap();
    dispatch(
        Action::SendPrompt(format!("/play {}", path.display())),
        &mut app,
    );
    app.draw(&mut terminal);
    let mouse = |kind, column, row| {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    assert!(
        app.agents[&id].video_popup_active(),
        "/play must launch the terminal player"
    );
    for t in 0..200 {
        if app.tick() || t == 0 {
            app.draw(&mut terminal);
        }
        let player = app.agents[&id].mpv.as_ref().expect("active player");
        let status = player.output.lock().status;
        let bar = player.controls.timeline;
        match t {
            25 => assert!(status.position_s > 0.0 && status.duration_s >= 19.0),
            130 => {
                app.handle_input(&key(KeyCode::Char(' ')));
            }
            137 => {
                assert!(status.paused);
                app.handle_input(&mouse(down, bar.x + bar.width / 4, bar.y));
            }
            140 => {
                app.handle_input(&mouse(
                    MouseEventKind::Drag(MouseButton::Left),
                    bar.x + bar.width * 2 / 3,
                    bar.y,
                ));
            }
            144 => {
                app.handle_input(&mouse(up, bar.x + bar.width * 2 / 3, bar.y));
            }
            151 => {
                assert!((12.0..15.0).contains(&status.position_s));
                app.handle_input(&key(KeyCode::Char('m')));
                app.handle_input(&key(KeyCode::Left));
            }
            159 => {
                assert!(status.muted && (7.0..10.0).contains(&status.position_s));
                app.handle_input(&key(KeyCode::Char('m')));
                app.handle_input(&key(KeyCode::Char(' ')));
            }
            190 => assert!(!status.paused && !status.muted && status.position_s > 10.0),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    app.handle_input(&key(KeyCode::Esc));
    assert!(app.agents[&id].mpv.is_none());
    app.draw(&mut terminal);
    // A rejected macOS launch must enter the same player as /play.
    let (tx, rx) = std::sync::mpsc::channel();
    let agent = app.agents.get_mut(&id).unwrap();
    agent.video_request = Some(super::super::video::VideoRequest::Native(path, rx));
    tx.send(false).unwrap();
    app.tick();
    assert!(app.agents[&id].mpv.as_ref().is_some_and(Player::is_popup));
    app.stop_mpv_except(None);
    assert!(app.agents[&id].mpv.is_none());
}
