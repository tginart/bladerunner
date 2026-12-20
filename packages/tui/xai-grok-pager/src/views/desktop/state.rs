//! Purpose: Store per-session layouts separately from user-wide dock preferences.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crossterm::event::KeyModifiers;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use super::geometry::Geometry;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum App {
    Files,
    Shell,
    Agent,
    Settings,
    Command {
        program: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
    },
    Preview(PathBuf),
    Results(Vec<ViewRow>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ViewRow {
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Shortcut {
    pub folder: PathBuf,
    pub pin: Pin,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Pin {
    pub name: String,
    pub app: App,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum SnapKeys {
    #[default]
    CtrlAlt,
    CtrlShift,
    AltShift,
    PrefixOnly,
}

impl SnapKeys {
    pub fn chord(self) -> Option<(KeyModifiers, &'static str)> {
        use KeyModifiers as Keys;
        let mac = cfg!(target_os = "macos");
        match self {
            Self::CtrlAlt => Some((
                Keys::CONTROL | Keys::ALT,
                if mac { "Ctrl+Option" } else { "Ctrl+Alt" },
            )),
            Self::CtrlShift => Some((Keys::CONTROL | Keys::SHIFT, "Ctrl+Shift")),
            Self::AltShift => Some((
                Keys::ALT | Keys::SHIFT,
                if mac { "Option+Shift" } else { "Alt+Shift" },
            )),
            Self::PrefixOnly => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::CtrlAlt => Self::CtrlShift,
            Self::CtrlShift => Self::AltShift,
            Self::AltShift => Self::PrefixOnly,
            Self::PrefixOnly => Self::CtrlAlt,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Preferences {
    pub pins: Vec<Pin>,
    pub avatar: usize,
    pub corner: usize,
    pub reconnect: bool,
    #[serde(default = "default_prefix")]
    pub prefix: u8,
    #[serde(default)]
    pub snap_keys: SnapKeys,
}

fn default_prefix() -> u8 {
    12
}

impl Default for Preferences {
    fn default() -> Self {
        let mut pins: Vec<_> = [
            ("Files", App::Files),
            ("Terminal", App::Shell),
            ("New Agent", App::Agent),
            ("Settings", App::Settings),
        ]
        .into_iter()
        .map(|(name, app)| Pin {
            name: name.into(),
            app,
        })
        .collect();
        if let Some(program) = ["htop", "macmon", "btop"]
            .into_iter()
            .find(|p| available(p))
        {
            pins.push(Pin {
                name: "System Monitor".into(),
                app: App::Command {
                    program: program.into(),
                    args: Vec::new(),
                    cwd: None,
                },
            });
        }
        Self {
            pins,
            avatar: 0,
            corner: 1,
            reconnect: false,
            prefix: 12,
            snap_keys: SnapKeys::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct WindowRecord {
    pub id: Uuid,
    pub name: String,
    pub app: App,
    pub cwd: PathBuf,
    pub geometry: Geometry,
    pub minimized: bool,
    #[serde(default)]
    pub instance: Option<Uuid>,
    #[serde(default)]
    pub seen_failure: u64,
    #[serde(default)]
    pub exit_observed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

impl WindowRecord {
    pub fn body(&self, bounds: ratatui::layout::Rect) -> ratatui::layout::Rect {
        let rect = self.geometry.rect(bounds);
        if self.geometry.placement == super::Placement::Maximized {
            rect
        } else {
            rect.inner(ratatui::layout::Margin::new(1, 1))
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Layout {
    #[serde(default = "layout_version")]
    pub version: u8,
    pub folder: PathBuf,
    pub windows: Vec<WindowRecord>,
    #[serde(default)]
    pub shortcuts: Vec<Shortcut>,
    #[serde(default)]
    pub chat: super::geometry::ChatLayout,
}

pub(super) fn layout_version() -> u8 {
    1
}

/// Apply only the preferences this client edited. Serialize independent
/// session writers before reading and updating the user-wide record.
pub(super) fn update_preferences(
    root: &Path,
    before: &Preferences,
    edit: &Preferences,
) -> anyhow::Result<Preferences> {
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("preferences.lock"))?;
    guard.lock()?;
    let path = root.join("preferences.json");
    let mut current: Preferences = load(&path)?.unwrap_or_default();
    if before.avatar != edit.avatar {
        current.avatar = edit.avatar;
    }
    if before.corner != edit.corner {
        current.corner = edit.corner;
    }
    if before.prefix != edit.prefix {
        current.prefix = edit.prefix;
    }
    if before.snap_keys != edit.snap_keys {
        current.snap_keys = edit.snap_keys;
    }
    if before.reconnect != edit.reconnect {
        current.reconnect = edit.reconnect;
    }
    if before.pins != edit.pins {
        merge_pins(&mut current.pins, &before.pins, &edit.pins);
    }
    save(&path, &current)?;
    Ok(current)
}

/// Purpose: Apply dock changes without restoring pins another desktop removed.
/// Input: The saved pins, the desktop's last snapshot, and its edit.
/// Output: The new dock order, with independent edits from other desktops intact.
fn merge_pins(current: &mut Vec<Pin>, before: &[Pin], edit: &[Pin]) {
    if current.as_slice() == before {
        edit.clone_into(current);
        return;
    }

    // Settings saves each move as a swap. Locate both pins again after concurrent edits.
    if before.len() == edit.len()
        && let Some(i) = before.iter().zip(edit).position(|(a, b)| a != b)
        && let Some(from) = pin_position(current, &before[i], &before[..i])
        && let Some(to) = pin_position(current, &edit[i], &edit[..i])
        && from < to
    {
        current.swap(from, to);
    }

    // Match the retained prefix so a deletion targets the same occurrence,
    // even if another desktop shifted the pin's absolute index.
    let mut kept = 0;
    for pin in before {
        if edit.get(kept) == Some(pin) {
            kept += 1;
            continue;
        }
        let wanted = pin_count(edit, pin);
        if wanted < pin_count(before, pin) && pin_count(current, pin) > wanted {
            let index = pin_position(current, pin, &edit[..kept]).expect("extra pin");
            current.remove(index);
        }
    }
    for pin in edit {
        let wanted = pin_count(edit, pin);
        if wanted > pin_count(before, pin) && pin_count(current, pin) < wanted {
            current.push(pin.clone());
        }
    }
}

/// Purpose: Locate the same copy of a pin after unrelated dock edits.
/// Input: Saved pins, the target pin, and the pins that preceded it in the snapshot.
/// Output: The saved index of that occurrence, if it still exists.
fn pin_position(pins: &[Pin], pin: &Pin, prefix: &[Pin]) -> Option<usize> {
    let occurrence = pin_count(prefix, pin);
    pins.iter()
        .enumerate()
        .filter(|(_, item)| *item == pin)
        .nth(occurrence)
        .map(|(index, _)| index)
}

fn pin_count(pins: &[Pin], pin: &Pin) -> usize {
    pins.iter().filter(|item| *item == pin).count()
}

pub(super) fn load<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Purpose: Commit complete state in a single rename, even with concurrent writers.
/// Input: A private configuration path and serializable state. Output: A saved document.
pub(super) fn save(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let parent = path.parent().expect("desktop state has a parent");
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec(value)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = file.write_all(&bytes).and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}

pub(super) fn installed_commands() -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    let paths = std::env::var_os("PATH").unwrap_or_default();
    for folder in std::env::split_paths(&paths) {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if is_executable(&entry.path())
                && let Ok(name) = entry.file_name().into_string()
            {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

pub(super) fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }
}

fn available(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|p| is_executable(&p.join(program))))
}
