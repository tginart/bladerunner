//! Exercise layout persistence and pointer routing with independent session state.
use super::*;
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;

#[test]
fn folder_changes_preserve_window_directories_and_layout() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&downloads).unwrap();
    let root = temp.path().join("profile");
    let mut desktop = Desktop::open("one", &project, root.clone()).unwrap();
    assert!(Desktop::open("one", &project, root.clone()).is_err());
    desktop
        .launch(Pin {
            name: "Files".into(),
            app: App::Files,
        })
        .unwrap();
    let id = desktop.focused.unwrap();
    desktop.navigate(None, downloads.clone()).unwrap();
    desktop.activate(Hit::Minimize(id)).unwrap();
    desktop.toggle();
    drop(desktop);

    let mut restored = Desktop::open("one", &project, root.clone()).unwrap();
    assert_eq!(restored.directory.path, downloads);
    assert_eq!(restored.window(id).unwrap().record.cwd, project);
    assert!(restored.window(id).unwrap().record.minimized);
    restored.activate(Hit::Restore(id)).unwrap();
    assert_eq!(restored.focused, Some(id));
    let fresh = Desktop::open("two", &project, root).unwrap();
    assert_eq!(fresh.directory.path, project);
    assert!(fresh.windows.is_empty());
}

#[test]
fn stale_window_hits_and_small_terminal_sizes_are_safe() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("small", temp.path(), temp.path().join("profile")).unwrap();
    desktop
        .launch(Pin {
            name: "Settings".into(),
            app: App::Settings,
        })
        .unwrap();
    let id = desktop.focused.unwrap();
    for size in [(1, 1), (3, 5), (24, 3), (85, 31)] {
        let area = Rect::new(0, 0, size.0, size.1);
        desktop.draw(area, &mut Buffer::empty(area), |_, _| {});
    }
    let stale_title = desktop
        .hits
        .iter()
        .find(|(_, h)| *h == Hit::Title(id))
        .unwrap()
        .0;
    desktop.activate(Hit::Close(id)).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: stale_title.x + 2,
        row: stale_title.y,
        modifiers: KeyModifiers::NONE,
    };
    desktop.input(&Event::Mouse(click));
    assert!(desktop.focused.is_none());
    assert!(desktop.drag.is_none());
}

#[test]
fn concurrent_preference_edits_keep_other_session_choices() {
    let root = tempfile::tempdir().unwrap();
    let original = Preferences::default();
    assert!(!original.reconnect);
    assert_eq!(
        original.pins[..4]
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["Files", "Terminal", "New Agent", "Settings"]
    );
    assert!(original.pins.len() <= 5);
    let mut first = original.clone();
    first.pins.push(Pin {
        name: "Alternate shell".into(),
        app: App::Shell,
    });
    state::update_preferences(root.path(), &original, &first).unwrap();
    let mut second = original.clone();
    second.reconnect = true;
    second.pins.remove(0);
    let saved = state::update_preferences(root.path(), &original, &second).unwrap();
    assert!(saved.reconnect);
    assert!(saved.pins.iter().any(|p| p.name == "Alternate shell"));
    assert!(!saved.pins.iter().any(|p| p.app == App::Files));
}

#[test]
fn resizing_at_the_workspace_boundary_keeps_the_opposite_edge_fixed() {
    use super::geometry::DragKind;
    let bounds = Rect::new(7, 4, 80, 24);
    let capture = Drag {
        window: None,
        last: Position::new(55, 19),
        initial: Rect::new(17, 8, 40, 12),
        start: Position::new(55, 19),
        restore_size: None,
        kind: DragKind::Resize {
            left: false,
            right: true,
            top: false,
            bottom: true,
        },
    };
    // Positions in the result are relative to the workspace.
    assert_eq!(
        capture.rect(bounds, Position::new(120, 40), (16, 4)),
        Rect::new(10, 4, 70, 20)
    );
    assert_eq!(
        capture.rect(bounds, Position::new(0, 0), (16, 4)),
        Rect::new(10, 4, 16, 4)
    );
}

#[test]
fn floating_chat_obeys_window_order_and_restores_after_reopening() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("profile");
    let mut desktop = Desktop::open("pointer", temp.path(), root.clone()).unwrap();
    let area = Rect::new(0, 0, 96, 30);
    desktop.draw(area, &mut Buffer::empty(area), |_, _| {});
    desktop
        .launch(Pin {
            name: "Settings".into(),
            app: App::Settings,
        })
        .unwrap();
    let id = desktop.focused.unwrap();
    desktop.chat_open = true;
    desktop.chat_focus = true;
    let mut g = Geometry::new(area, 0);
    g.x = 7;
    g.y = 4;
    desktop.chat_layout.floating = Some(g);
    desktop.chat_layout.width = Some(41);
    let content = Position::new(30, 10);
    let mut buf = Buffer::empty(area);
    desktop.draw(area, &mut buf, |_, buf| {
        buf[(content.x, content.y)].set_char('Z');
    });
    assert_eq!(buf[(content.x, content.y)].symbol(), "Z");
    assert!(desktop.chat_at(content.x, content.y));
    desktop.focus(id);
    desktop.draw(area, &mut buf, |_, buf| {
        buf[(content.x, content.y)].set_char('Z');
    });
    assert!(!desktop.chat_at(content.x, content.y));
    assert_ne!(buf[(content.x, content.y)].symbol(), "Z");
    desktop.toggle();
    drop(desktop);
    let restored = Desktop::open("pointer", temp.path(), root).unwrap();
    assert_eq!(restored.chat_layout.rect(area), g.rect(area));
    assert_eq!(restored.chat_layout.width, Some(41));
}

#[test]
fn one_dock_instance_raises_directly_and_several_offer_a_choice() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("dock", temp.path(), temp.path().join("profile")).unwrap();
    let index = desktop
        .preferences
        .pins
        .iter()
        .position(|p| p.app == App::Settings)
        .unwrap();
    desktop.activate(Hit::Pin(index)).unwrap();
    let first = desktop.focused.unwrap();
    desktop.activate(Hit::Minimize(first)).unwrap();
    desktop.activate(Hit::Pin(index)).unwrap();
    assert_eq!(desktop.focused, Some(first));
    assert!(desktop.menu_index.is_none());
    desktop.activate(Hit::NewInstance(index)).unwrap();
    assert_ne!(desktop.focused, Some(first));
    desktop.activate(Hit::Pin(index)).unwrap();
    assert_eq!(desktop.instances, Some(index));
    assert_eq!(desktop.menu_items().len(), 3);
}

/*
Purpose: Check which surface gets the keys when the pointer reveals the dock.
Input: A Settings window, a pointer move, and the dock shortcut.
Output: Only the shortcut gives keyboard focus to the dock.
*/
#[test]
fn dock_hover_keeps_keyboard_focus_in_the_window() {
    use crossterm::event::{KeyCode, KeyEvent};

    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("keys", temp.path(), temp.path().join("profile")).unwrap();
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    desktop.draw(area, &mut buf, |_, _| {});
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    desktop.input(&key(KeyCode::F(12)));
    desktop.input(&key(KeyCode::Char('s')));
    desktop.input(&Event::Mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: 40,
        row: 23,
        modifiers: KeyModifiers::NONE,
    }));
    desktop.draw(area, &mut buf, |_, _| {});
    assert!(
        desktop
            .hits
            .iter()
            .any(|(_, hit)| matches!(hit, Hit::Pin(_)))
    );
    desktop.input(&key(KeyCode::Down));
    assert_eq!(desktop.settings_row, 1);

    desktop.input(&key(KeyCode::F(12)));
    desktop.input(&key(KeyCode::Char('d')));
    desktop.input(&key(KeyCode::Right));
    assert_eq!(desktop.dock_index, 1);
    desktop.input(&key(KeyCode::Esc));
    desktop.input(&key(KeyCode::Down));
    assert_eq!(desktop.settings_row, 2);
}
