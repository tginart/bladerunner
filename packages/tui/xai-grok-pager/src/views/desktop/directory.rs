//! Purpose: Browse a real folder independently of running programs and the session cwd.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub directory: bool,
    pub executable: bool,
}

pub(super) struct Directory {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub scroll: usize,
    pub error: Option<String>,
    pending: Option<Receiver<std::io::Result<Vec<Entry>>>>,
    refreshed: Instant,
}

impl Directory {
    pub fn new(path: PathBuf) -> Self {
        let mut dir = Self {
            path,
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            pending: None,
            refreshed: Instant::now(),
            error: None,
        };
        dir.refresh();
        dir
    }

    pub fn refresh(&mut self) {
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        match std::thread::Builder::new()
            .name("desktop-files".into())
            .spawn(move || {
                let _ = tx.send(list(&path));
            }) {
            Ok(_) => self.pending = Some(rx),
            Err(err) => self.error = Some(err.to_string()),
        }
        self.refreshed = Instant::now();
    }

    /// Purpose: Apply the latest directory listing without blocking the input loop.
    /// Input: Whether this surface is visible. Output: True on a visible change.
    pub fn poll(&mut self, visible: bool) -> bool {
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    Err(std::io::Error::other("Folder reader stopped"))
                }
            };
            self.pending = None;
            match result {
                Ok(entries) => {
                    let changed = self.error.take().is_some() || self.entries != entries;
                    let selected = self.entries.get(self.selected);
                    self.selected = selected
                        .and_then(|e| entries.iter().position(|v| v == e))
                        .unwrap_or_else(|| self.selected.min(entries.len().saturating_sub(1)));
                    self.entries = entries;
                    return changed;
                }
                Err(error) => {
                    let message = error.to_string();
                    let changed = self.error.as_ref() != Some(&message);
                    self.error = Some(message);
                    self.entries.clear();
                    self.selected = 0;
                    return changed;
                }
            }
        }
        if visible && self.refreshed.elapsed() >= Duration::from_secs(2) {
            self.refresh();
        }
        false
    }

    pub fn step(&mut self, amount: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(amount)
            .min(self.entries.len().saturating_sub(1));
    }
}

fn list(path: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(path)? {
        let item = item?;
        let path = item.path();
        entries.push(Entry {
            directory: path.is_dir(),
            executable: super::state::is_executable(&path),
            path,
        });
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(entries)
}
