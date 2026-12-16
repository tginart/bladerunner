/*
Purpose: Read local session history and save sidebar preferences.
Input: Session summaries, open folders and user edits.
Output: A repository index and preferences for the local user.
*/

use super::{Status, Thread};
use crate::views::session_title::sanitize_display_text;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use xai_grok_shell::session::persistence::{Summary, list_summaries};
use xai_grok_shell::util::grok_home::grok_home;
use xai_grok_workspace::trust::workspace_key;

#[derive(Debug, Default)]
pub struct History {
    pub(super) roots: HashMap<PathBuf, PathBuf>,
    pub(super) threads: Vec<Thread>,
    pub(super) prefs: Preferences,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub(super) projects: BTreeSet<PathBuf>,
    pub(super) hidden: BTreeSet<PathBuf>,
    pub(super) threads: BTreeSet<String>,
    pub(super) hidden_threads: BTreeSet<String>,
}

#[derive(Debug)]
pub enum Edit {
    Project(PathBuf),
    Visibility(PathBuf),
    Thread(String),
    ThreadVisibility(String),
}

pub(in crate::app) async fn load(folders: Vec<PathBuf>) -> io::Result<History> {
    let summaries = list_summaries(None).await?;
    tokio::task::spawn_blocking(move || {
        let prefs = read(&grok_home().join("projects.json"))?;
        Ok(build_history(summaries, folders, prefs))
    })
    .await
    .map_err(io::Error::other)?
}

/*
Purpose: Preserve concurrent edits from other pager windows.
Input: One change to a project or thread.
Output: The saved preferences or a file error.
*/
pub(in crate::app) fn save(edit: Edit) -> io::Result<Preferences> {
    let _lock = crate::config_toml_edit::lock_user_config()?;
    save_at(&grok_home().join("projects.json"), edit)
}

fn save_at(path: &Path, edit: Edit) -> io::Result<Preferences> {
    let mut prefs = read(path)?;
    match edit {
        Edit::Project(root) => toggle(&mut prefs.projects, root),
        Edit::Visibility(root) => toggle(&mut prefs.hidden, root),
        Edit::Thread(id) => toggle(&mut prefs.threads, id),
        Edit::ThreadVisibility(id) => toggle(&mut prefs.hidden_threads, id),
    }
    crate::views::dashboard::state::atomic_write(path, &serde_json::to_vec(&prefs)?)?;
    Ok(prefs)
}

fn read(path: &Path) -> io::Result<Preferences> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Preferences::default()),
        Err(e) => Err(e),
    }
}

pub(super) fn toggle<T: Ord>(items: &mut BTreeSet<T>, item: T) {
    if !items.remove(&item) {
        items.insert(item);
    }
}

/*
Purpose: Resolve each folder once outside the UI thread.
Input: Local history and the folders of all open agents.
Output: Recent chats with separate repository and session paths.
*/
fn build_history(
    mut summaries: Vec<Summary>,
    folders: Vec<PathBuf>,
    prefs: Preferences,
) -> History {
    let mut roots = HashMap::new();
    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_active_at.unwrap_or(s.updated_at)));
    let mut threads = Vec::new();
    for summary in summaries {
        if summary.is_hidden() || summary.is_unused_optimistic_husk() {
            continue;
        }
        let cwd = PathBuf::from(&summary.info.cwd);
        // The recorded source still identifies a worktree after its removal.
        let root = roots.entry(cwd.clone()).or_insert_with_key(|path| {
            let source = summary
                .source_workspace_dir
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(Path::new)
                .unwrap_or(path);
            workspace_key(source)
        });
        let title = summary.display_title().trim();
        let id = summary.info.id.to_string();
        threads.push(Thread {
            title: if title.is_empty() {
                format!("Session {}", id.chars().take(8).collect::<String>())
            } else {
                sanitize_display_text(title).chars().take(100).collect()
            },
            id: Some(id),
            root: root.clone(),
            cwd,
            agent: None,
            status: Status::Idle,
        });
    }
    for cwd in folders {
        roots
            .entry(cwd)
            .or_insert_with_key(|path| workspace_key(path));
    }
    History {
        roots,
        threads,
        prefs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_and_thread_preferences_survive_independent_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        let root = PathBuf::from("/repo");
        save_at(&path, Edit::Project(root.clone())).unwrap();
        save_at(&path, Edit::Thread("older".into())).unwrap();
        save_at(&path, Edit::Visibility(root.clone())).unwrap();
        let prefs = read(&path).unwrap();
        assert!(prefs.projects.contains(&root));
        assert!(prefs.threads.contains("older"));
        assert!(prefs.hidden.contains(&root));
        save_at(&path, Edit::Visibility(root.clone())).unwrap();
        save_at(&path, Edit::Thread("older".into())).unwrap();
        let prefs = read(&path).unwrap();
        assert!(prefs.projects.contains(&root));
        assert!(prefs.threads.is_empty());
        assert!(prefs.hidden.is_empty());
    }

    #[test]
    fn hide_and_restore_preserve_pins_from_legacy_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(&path, r#"{"threads":["saved"],"projects":["/repo"]}"#).unwrap();
        let edit = || Edit::ThreadVisibility("saved".into());
        save_at(&path, edit()).unwrap();
        let prefs = read(&path).unwrap();
        assert!(prefs.hidden_threads.contains("saved"));
        assert!(prefs.threads.contains("saved"));
        let prefs = save_at(&path, edit()).unwrap();
        assert!(prefs.hidden_threads.is_empty());
        assert!(prefs.threads.contains("saved"));
        assert!(prefs.projects.contains(Path::new("/repo")));
    }

    #[test]
    fn saved_worktrees_use_the_source_for_display_only() {
        let source = tempfile::tempdir().unwrap();
        let worktree = source.path().join("old-checkout");
        let summary: Summary = serde_json::from_value(serde_json::json!({
            "info": { "id": "saved", "cwd": worktree },
            "session_summary": "Initial prompt",
            "generated_title": "Fix picker",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "num_messages": 2,
            "current_model_id": "test-model",
            "source_workspace_dir": source.path(),
            "session_kind": "worktree",
        }))
        .unwrap();
        let history = build_history(
            vec![summary],
            vec![worktree.clone()],
            Preferences::default(),
        );
        let thread = &history.threads[0];
        assert_eq!(thread.title, "Fix picker");
        assert_eq!(thread.root, source.path().canonicalize().unwrap());
        assert_eq!(thread.cwd, worktree);
        assert_eq!(history.roots[&worktree], thread.root);
    }

    #[test]
    fn malformed_preferences_are_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("projects.json");
        std::fs::write(&path, "{").unwrap();
        assert!(save_at(&path, Edit::Thread("test".into())).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{");
    }
}
