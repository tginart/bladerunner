//! Exercise layout persistence and pointer routing with independent session state.
use std::time::Duration;

use super::*;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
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

/// Purpose: Verify that two desktops can edit the same set of pins.
/// Input: One desktop removes Files. The other adds a command.
/// Output: Both changes persist in either save order.
#[test]
fn concurrent_pin_edits_keep_additions_and_removals_in_either_order() {
    let original = Preferences::default();
    let mut unpin = original.clone();
    unpin.pins.retain(|pin| pin.app != App::Files);
    let mut add = original.clone();
    let command = Pin {
        name: "git".into(),
        app: App::Command {
            program: "git".into(),
            args: vec!["status".into()],
            cwd: None,
        },
    };
    add.pins.push(command.clone());
    let mut expected = unpin.pins.clone();
    expected.push(command);

    for edits in [[&unpin, &add], [&add, &unpin]] {
        let root = tempfile::tempdir().unwrap();
        for edit in edits {
            state::update_preferences(root.path(), &original, edit).unwrap();
        }
        let saved: Preferences = state::load(&root.path().join("preferences.json"))
            .unwrap()
            .unwrap();
        assert_eq!(saved.pins, expected);
    }
}

#[test]
fn concurrent_pin_moves_keep_the_new_order_without_restoring_missing_pins() {
    let root = tempfile::tempdir().unwrap();
    let original = Preferences::default();
    let mut unpin = original.clone();
    unpin.pins.remove(0);
    let mut reorder = original.clone();
    reorder.pins.swap(1, 2);
    let mut expected = unpin.pins.clone();
    expected.swap(0, 1);

    state::update_preferences(root.path(), &original, &unpin).unwrap();
    for _ in 0..2 {
        let saved = state::update_preferences(root.path(), &original, &reorder).unwrap();
        assert_eq!(saved.pins, expected);
    }
}

fn preferences_with_repeated_command() -> Preferences {
    let mut original = Preferences::default();
    original.pins.truncate(3);
    let command = Pin {
        name: "git".into(),
        app: App::Command {
            program: "git".into(),
            args: vec!["status".into()],
            cwd: None,
        },
    };
    for index in [1, 3, 5] {
        original.pins.insert(index, command.clone());
    }
    original
}

/// Purpose: Preserve the selected occurrence on either side of a dock move.
/// Input: A second desktop removes the first pin before the middle copy moves.
/// Output: Only the selected pair changes order, even if the same move arrives twice.
#[test]
fn a_stale_desktop_moves_the_selected_copy_of_a_repeated_pin() {
    let original = preferences_with_repeated_command();
    let mut other = original.clone();
    other.pins.remove(0);

    for neighbor in [2, 4] {
        let root = tempfile::tempdir().unwrap();
        state::save(&root.path().join("preferences.json"), &original).unwrap();
        state::update_preferences(root.path(), &original, &other).unwrap();
        let mut local = original.clone();
        local.pins.swap(3, neighbor);
        for _ in 0..2 {
            let saved = state::update_preferences(root.path(), &original, &local).unwrap();
            assert_eq!(saved.pins, &local.pins[1..], "swap with pin {neighbor}");
        }
    }
}

/// Purpose: Keep the selected copy of a repeated pin distinct from the others.
/// Input: One desktop deletes a duplicate. Another removes the first dock item.
/// Output: The remaining pins retain their relative order in either save order.
#[test]
fn a_stale_desktop_removes_the_selected_copy_of_a_repeated_pin() {
    let original = preferences_with_repeated_command();
    let mut other = original.clone();
    other.pins.remove(0);

    for selected in [1, 3, 5] {
        let mut local = original.clone();
        local.pins.remove(selected);
        for edits in [[&other, &local], [&local, &other]] {
            let root = tempfile::tempdir().unwrap();
            state::save(&root.path().join("preferences.json"), &original).unwrap();
            state::update_preferences(root.path(), &original, edits[0]).unwrap();
            let saved = state::update_preferences(root.path(), &original, edits[1]).unwrap();
            assert_eq!(
                saved.pins,
                &local.pins[1..],
                "removed pin at index {selected}"
            );
        }
    }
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

/// Purpose: Check the four snap shortcuts with a chat rail and odd dimensions.
/// Input: A focused window and arrow keys with and without modifiers.
/// Output: Each half covers the correct cells. The prefix can restore the original frame.
#[test]
fn snap_keys_use_the_available_workspace_and_keep_the_floating_frame() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("snap", temp.path(), temp.path().join("profile")).unwrap();
    let area = Rect::new(4, 2, 118, 31);
    desktop.chat_open = true;
    desktop.chat_layout.width = Some(37);
    desktop.draw(area, &mut Buffer::empty(area), |_, _| {});
    desktop.shortcut_for_test(KeyCode::Char('s'));
    let id = desktop.focused.unwrap();
    let rect = |d: &Desktop| d.window(id).unwrap().record.geometry.rect(d.workspace);
    let floating = rect(&desktop);
    let modifiers = KeyModifiers::CONTROL | KeyModifiers::ALT;
    for (key, expected) in [
        (KeyCode::Left, Rect::new(4, 2, 40, 31)),
        (KeyCode::Right, Rect::new(44, 2, 41, 31)),
        (KeyCode::Up, Rect::new(4, 2, 81, 15)),
        (KeyCode::Down, Rect::new(4, 17, 81, 16)),
    ] {
        desktop.input(&Event::Key(KeyEvent::new(key, modifiers)));
        assert_eq!(rect(&desktop), expected);
        desktop.draw(area, &mut Buffer::empty(area), |_, _| {});
        let hit_area = |hit: Hit| desktop.hits.iter().find(|(_, h)| h == &hit).unwrap().0;
        assert!(!hit_area(Hit::Close(id)).intersects(hit_area(Hit::Avatar)));
    }
    desktop.shortcut_for_test(KeyCode::Char('0'));
    assert_eq!(rect(&desktop), floating);
    desktop.input(&Event::Key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE,
    )));
    assert_eq!(desktop.settings_row, 1);
    assert_eq!(rect(&desktop), floating);

    desktop.chat_focus = true;
    desktop.input(&Event::Key(KeyEvent::new(KeyCode::Up, modifiers)));
    assert_eq!(desktop.chat_layout.rect(area), Rect::new(4, 2, 118, 15));
}

impl Desktop {
    fn shortcut_for_test(&mut self, key: KeyCode) {
        for code in [KeyCode::F(self.preferences.prefix), key] {
            self.input(&Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        }
    }
}

/// Purpose: Check the Snap preference and the fallback for reserved shortcuts.
/// Input: A legacy preference file, a Settings change, and a new desktop session.
/// Output: Only the selected modifier pair or the prefix can snap a window.
#[test]
fn snap_preference_persists_and_can_release_modified_arrows() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("profile");
    let mut legacy = serde_json::to_value(Preferences::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("snap_keys");
    state::save(&root.join("preferences.json"), &legacy).unwrap();
    let mut desktop = Desktop::open("first", temp.path(), root.clone()).unwrap();
    assert_eq!(desktop.preferences.snap_keys, state::SnapKeys::CtrlAlt);
    desktop.activate(Hit::Setting(4)).unwrap();
    let mut second = Desktop::open("second", temp.path(), root).unwrap();
    assert_eq!(second.preferences.snap_keys, state::SnapKeys::CtrlShift);
    second.shortcut_for_test(KeyCode::Char('s'));
    let chord = |mods| Event::Key(KeyEvent::new(KeyCode::Right, mods));
    second.input(&chord(KeyModifiers::CONTROL | KeyModifiers::ALT));
    assert_eq!(
        second.windows[0].record.geometry.placement,
        Placement::Floating
    );
    second.input(&chord(KeyModifiers::CONTROL | KeyModifiers::SHIFT));
    assert_eq!(
        second.windows[0].record.geometry.placement,
        Placement::Right
    );
    second.activate(Hit::Setting(4)).unwrap();
    second.activate(Hit::Setting(4)).unwrap();
    assert_eq!(second.preferences.snap_keys, state::SnapKeys::PrefixOnly);
    second.shortcut_for_test(KeyCode::Left);
    second.input(&chord(KeyModifiers::CONTROL | KeyModifiers::ALT));
    assert_eq!(second.windows[0].record.geometry.placement, Placement::Left);
}

/// Purpose: Check that the dock can restore a window during its animation.
/// Input: A narrow desktop, a minimize command, and a click on the dock entry.
/// Output: The animation releases focus and never changes the window geometry.
#[test]
fn minimize_reveals_the_correct_dock_page_without_capturing_input() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("dock", temp.path(), temp.path().join("profile")).unwrap();
    let area = Rect::new(2, 1, 34, 18);
    let mut buf = Buffer::empty(area);
    desktop.draw(area, &mut buf, |_, _| {});
    desktop.shortcut_for_test(KeyCode::Char('s'));
    let first = desktop.focused.unwrap();
    desktop.shortcut_for_test(KeyCode::Char('f'));
    let id = desktop.focused.unwrap();
    desktop.shortcut_for_test(KeyCode::Right);
    desktop.shortcut_for_test(KeyCode::Char('-'));
    assert_eq!(desktop.focused, Some(first));
    assert!(desktop.window(id).unwrap().record.minimized);
    desktop.flush();
    assert!(desktop.needs_tick());
    desktop.draw(area, &mut buf, |_, _| {});
    assert!(!desktop.hits.iter().any(|(_, hit)| *hit == Hit::Title(id)));
    let (slot, _) = desktop
        .hits
        .iter()
        .find(|(_, hit)| *hit == Hit::Restore(id))
        .unwrap();
    let slot = *slot;
    desktop.input(&Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: slot.x,
        row: slot.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(desktop.focused, Some(id));
    let animation = desktop.dock_animation.as_ref().unwrap();
    assert_eq!(animation.direction, Direction::Restore);
    assert_eq!(animation.slot, slot);
    assert!(!desktop.window(id).unwrap().record.minimized);
    assert_eq!(
        desktop.window(id).unwrap().record.geometry.placement,
        Placement::Right
    );
    let ignored = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
    assert!(matches!(desktop.input(&ignored), Response::Consumed));
    assert!(desktop.dock_animation.is_none());
    assert!(matches!(desktop.input(&ignored), Response::Unchanged));

    desktop.activate(Hit::Minimize(id)).unwrap();
    desktop.dock_animation.as_mut().unwrap().started -= Duration::from_secs(1);
    assert!(desktop.poll());
    assert!(!desktop.needs_tick());
    desktop.draw(area, &mut buf, |_, _| {});
    assert!(!desktop.hits.iter().any(|(_, hit)| *hit == Hit::Restore(id)));
}

/// Purpose: Verify that the restored window replaces its image only after the transition.
/// Input: A keyboard restore from a dock page that omits the first app pin.
/// Output: The dock stays in place. The live window returns to its original frame.
#[test]
fn keyboard_restore_keeps_the_dock_page_until_the_window_returns() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("restore", temp.path(), temp.path().join("profile")).unwrap();
    let area = Rect::new(3, 2, 46, 25);
    let mut buf = Buffer::empty(area);
    desktop.draw(area, &mut buf, |_, _| {});
    desktop.shortcut_for_test(KeyCode::Char('s'));
    let id = desktop.focused.unwrap();
    desktop.shortcut_for_test(KeyCode::Char('-'));
    desktop.shortcut_for_test(KeyCode::Char('d'));
    desktop.draw(area, &mut buf, |_, _| {});
    let slot = desktop
        .hits
        .iter()
        .find(|(_, h)| *h == Hit::Restore(id))
        .unwrap()
        .0;
    desktop.input(&Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert_eq!(desktop.focused, Some(id));
    assert!(!desktop.window(id).unwrap().record.minimized);
    desktop.flush();
    assert!(desktop.needs_tick());
    let animation = desktop.dock_animation.as_mut().unwrap();
    assert_eq!(animation.direction, Direction::Restore);
    assert_eq!(animation.slot, slot);
    animation.started -= Duration::from_millis(180);
    desktop.draw(area, &mut buf, |_, _| {});
    assert!(desktop.hits.contains(&(slot, Hit::Restore(id))));
    assert!(!desktop.hits.iter().any(|(_, h)| *h == Hit::Title(id)));
    assert!(
        desktop
            .hits
            .iter()
            .any(|(r, h)| *h == Hit::Restore(id) && r.y < slot.y)
    );

    desktop.dock_animation.as_mut().unwrap().started -= Duration::from_secs(1);
    assert!(desktop.poll());
    assert!(!desktop.needs_tick());
    desktop.draw(area, &mut buf, |_, _| {});
    assert!(desktop.hits.iter().any(|(_, h)| *h == Hit::Title(id)));
    assert!(!desktop.hits.iter().any(|(_, h)| *h == Hit::Restore(id)));
}

/// Purpose: Check the pin path and the first key after a restore.
/// Input: A minimized Settings window, its app pin, and an arrow key.
/// Output: The pin supplies the origin. The window receives the key immediately.
#[test]
fn restore_from_pin_accepts_input_and_skips_visible_windows() {
    let temp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::open("pin", temp.path(), temp.path().join("profile")).unwrap();
    let area = Rect::new(0, 0, 104, 35);
    let mut buf = Buffer::empty(area);
    desktop.draw(area, &mut buf, |_, _| {});
    desktop.shortcut_for_test(KeyCode::Char('s'));
    desktop.shortcut_for_test(KeyCode::Char('-'));
    desktop.draw(area, &mut buf, |_, _| {});
    let pin = desktop
        .preferences
        .pins
        .iter()
        .position(|p| p.app == App::Settings)
        .unwrap();
    let slot = desktop
        .hits
        .iter()
        .find(|(_, hit)| *hit == Hit::Pin(pin))
        .unwrap()
        .0;
    desktop.activate(Hit::Pin(pin)).unwrap();
    let animation = desktop.dock_animation.as_ref().unwrap();
    assert_eq!(animation.direction, Direction::Restore);
    assert_eq!(animation.slot, slot);
    desktop.input(&Event::Key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE,
    )));
    assert_eq!(desktop.settings_row, 1);
    assert!(desktop.dock_animation.is_none());
    desktop.activate(Hit::Pin(pin)).unwrap();
    assert!(desktop.dock_animation.is_none());
}

#[test]
fn video_from_desktop_plays_here_and_files_uses_the_default_app() {
    use crossterm::event::{KeyCode, KeyEvent};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("clip.mp4");
    let entry = directory::Entry {
        path: path.clone(),
        directory: false,
        executable: false,
    };
    let mut desktop = Desktop::open("video", temp.path(), temp.path().join("profile")).unwrap();
    desktop.directory.entries = vec![entry.clone()];
    desktop.chat_focus = false;
    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(desktop.input(&enter), Response::PlayVideo(file) if file == path));
    desktop
        .launch(Pin {
            name: "Files".into(),
            app: App::Files,
        })
        .unwrap();
    desktop.directory_for(desktop.focused).unwrap().entries = vec![entry];
    assert!(matches!(desktop.input(&enter), Response::OpenVideo(file) if file == path));
}
