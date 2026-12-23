//! Purpose: Keep an assistant's identity separate from its lifetime and project.
//! Input: Local session IDs and user actions.
//! Output: A locked registry and one private profile per conversation.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use xai_grok_tools::implementations::grok_build::agent_hub::store;

use crate::util::grok_home::grok_home;

pub mod service;
pub mod startup;

pub const DEMOTE_METHOD: &str = "x.ai/session/demote_assistant";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DemoteRequest {
    pub session_id: String,
    pub generation: u64,
    pub successor: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assistant {
    pub name: String,
    pub id: String,
    pub original: PathBuf,
    pub cwd: PathBuf,
    pub active: bool,
    pub chief: bool,
    pub yolo: bool,
    pub auto: bool,
    #[serde(default)]
    pub previous_mode: Option<(bool, bool)>,
    pub generation: u64,
}

pub fn root() -> PathBuf {
    grok_home().join("assistants")
}

pub fn list() -> Result<Vec<Assistant>> {
    read_registry(&root())
}

pub fn profile(id: &str) -> Result<Option<Assistant>> {
    Ok(list()?.into_iter().find(|a| a.id == id))
}

pub fn memory_storage(id: &str, cwd: &Path) -> Result<crate::session::memory::MemoryStorage> {
    use crate::session::memory::MemoryStorage;
    Ok(match profile(id)? {
        Some(a) => MemoryStorage::new_flat(cwd, &a.memory()),
        None => MemoryStorage::new(cwd, None),
    })
}

pub fn named(name: &str) -> Result<Assistant> {
    list()?
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case(name))
        .with_context(|| format!("No assistant named {name}"))
}

impl Assistant {
    pub fn dir(&self) -> PathBuf {
        root().join(self.name.to_ascii_lowercase())
    }

    pub fn memory(&self) -> PathBuf {
        self.dir().join("memory")
    }

    /// Purpose: Carry a Home message across exec without putting text in argv.
    /// Input: The submitted text. Output: An owner-only file and its random name.
    pub fn prepare_home_message(&self, message: &str) -> Result<tempfile::NamedTempFile> {
        ensure!(self.active && self.chief, "Chief of Staff changed");
        let mut file = tempfile::Builder::new()
            .prefix(&format!(".home-{}-", self.generation))
            .rand_bytes(20)
            .tempfile_in(self.dir())?;
        file.write_all(message.as_bytes())?;
        Ok(file)
    }

    /// Purpose: Consume a single message for the original Chief, once.
    /// Input: A temporary filename. Output: The initial prompt for the saved session.
    pub fn take_home_message(&self, name: &str) -> Result<String> {
        let token = name
            .strip_prefix(".home-")
            .context("Missing message token")?;
        let (generation, random) = token.split_once('-').context("Invalid message token")?;
        ensure!(
            generation.bytes().all(|b| b.is_ascii_digit())
                && random.len() == 20
                && random.bytes().all(|b| b.is_ascii_alphanumeric()),
            "Invalid message token"
        );
        let path = self.dir().join(name);
        let message = fs::read_to_string(&path)?;
        fs::remove_file(path)?;
        ensure!(
            self.active && self.chief && generation == self.generation.to_string(),
            "Chief changed. The message was not sent."
        );
        Ok(message)
    }

    pub fn status(&self) -> String {
        let status = self.connection_status();
        if self
            .dir()
            .join("review")
            .read_dir()
            .is_ok_and(|mut d| d.next().is_some())
        {
            return format!("{status} · review interrupted assignments in review/");
        }
        status
    }

    fn connection_status(&self) -> String {
        if !self.active {
            return "Regular session".into();
        }
        if let Err(e) = self.check_folder() {
            return e.to_string();
        }
        let path = self.dir().join("status");
        if !path
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() < 30)
        {
            return "Offline".into();
        }
        let status = fs::read_to_string(path).unwrap_or_else(|_| "Offline".into());
        if status == "Online"
            && let Ok(warning) = fs::read_to_string(self.dir().join("watch-error"))
            && !warning.is_empty()
        {
            return warning;
        }
        status
    }

    /// Purpose: Reject explicit launch options that conflict with the saved mode.
    /// Input: The command line permission flags. Output: A match or an error.
    pub fn check_launch_mode(&self, always_approve: bool, mode: Option<&str>) -> Result<()> {
        let matches = match mode {
            None => true,
            Some("default" | "ask") => !self.yolo && !self.auto,
            Some("auto") => self.auto && !self.yolo,
            Some("always-approve" | "bypassPermissions") => self.yolo,
            Some(_) => false,
        };
        ensure!(
            matches && (!always_approve || self.yolo),
            "The requested permission mode conflicts with {}'s saved permissions",
            self.name
        );
        Ok(())
    }

    pub fn check_folder(&self) -> Result<()> {
        ensure!(
            self.cwd.is_dir(),
            "Missing folder {}. Use assistant directory {} PATH",
            self.cwd.display(),
            self.name
        );
        ensure!(
            crate::agent::folder_trust::resolve_launch_dir_trust(&self.cwd, None),
            "Open {} in Blade Runner to review project trust",
            self.cwd.display()
        );
        Ok(())
    }

    /// Purpose: Add the current profile to the agent's instructions.
    /// Input: The local profile. Output: A bounded section for the system prompt.
    pub fn instructions(&self) -> Result<String> {
        let dir = self.dir();
        let mut text = format!(
            "\n\nYour name is {}. Your private profile is {}. Record personal preferences in USER.md. Use the memory tool for notes.",
            self.name,
            dir.display()
        );
        for file in ["SOUL.md", "USER.md", "AGENTS.md"] {
            let content = fs::read_to_string(dir.join(file))
                .with_context(|| format!("Read {file} for {}", self.name))?;
            ensure!(
                content.len() <= 65536,
                "{} exceeds 64 KiB",
                dir.join(file).display()
            );
            text.push_str(&format!("\n\n## {file}\n{content}"));
        }
        if self.active {
            text.push_str("\nUse message_agents with hub=assistants for the team and hub=@work for your own workers. Omit hub only for op=list to see your memberships or op=send with replyTo and text to reply. Use op=list with hub=assistants to verify current roles. Only the current Chief of Staff may assign work, within the user's requests or standing instructions. Send updates explicitly. Keep private memory and transcripts private.");
            text.push_str("\nCheck the assistants hub roster for the current Chief. While you are Chief of Staff, maintain BRIEFING.md in your profile when material updates arrive. Put the most important decision or change first. Use up to three short lines of plain text. Home displays this file directly. Use op=assign with hub=assistants, a single assistant handle and task text to delegate.");
        }
        Ok(text)
    }
}

/// Purpose: Make the same saved session available for background work.
/// Input: A saved session, its current folder and permission mode.
/// Output: A new or reactivated profile. The first active assistant is Chief.
pub fn promote(id: &str, name: &str, cwd: &Path, yolo: bool, auto: bool) -> Result<Assistant> {
    ensure!(
        xai_grok_sandbox::requested_confinement_profile().is_none(),
        "The leader cannot preserve this sandbox"
    );
    for other in crate::active_sessions::list_in(&grok_home())? {
        ensure!(
            other.session_id.0.as_ref() != id
                || other.pid == std::process::id()
                || !crate::util::is_process_alive(other.pid),
            "Promote from the terminal that owns this session"
        );
    }
    if let Some(mode) = crate::session::persistence::resumed_session_sandbox_profile(
        Some(id),
        Some(&cwd.to_string_lossy()),
    ) {
        ensure!(
            mode == "off",
            "Cannot move a session with sandbox {mode} to the leader"
        );
    }
    if yolo {
        ensure!(
            crate::util::config::effective_yolo_for_launch(true, None, None).yolo,
            "Current policy blocks always-approve"
        );
    }
    ensure!(
        crate::session::persistence::session_exists_for_cwd(id, &cwd.to_string_lossy()),
        "Save a turn in this session before promotion"
    );
    edit(&root(), |all| {
        let first = all.iter().all(|a| !a.active);
        let existing = all.iter().position(|a| a.id == id);
        let index = if let Some(index) = existing {
            ensure!(
                name.is_empty() || all[index].name.eq_ignore_ascii_case(name),
                "This session belongs to {}",
                all[index].name
            );
            ensure!(!all[index].active, "Already an assistant");
            index
        } else {
            validate_name(name)?;
            ensure!(
                !all.iter().any(|a| a.name.eq_ignore_ascii_case(name)),
                "Name already in use"
            );
            all.push(Assistant {
                name: name.into(),
                id: id.into(),
                original: cwd.into(),
                cwd: cwd.into(),
                active: false,
                chief: false,
                yolo,
                auto,
                previous_mode: None,
                generation: 0,
            });
            all.len() - 1
        };
        let a = &mut all[index];
        a.check_folder()?;
        a.active = true;
        a.chief = first;
        a.previous_mode = Some((yolo, auto));
        a.yolo = yolo;
        a.auto = auto;
        a.generation += 1;
        init_profile(&a.dir())?;
        a.instructions()?;
        service::watches(a)?;
        write(&a.dir().join("status"), b"Connecting")?;
        Ok(a.clone())
    })
}

pub fn demote(id: &str, successor: &str) -> Result<()> {
    edit(&root(), |all| demote_in(all, id, successor)).map(|_| ())
}

/// Purpose: Check the actor generation under the same lock as the profile update.
/// Input: The session ID, the generation on the leader and the successor name.
/// Output: The restored profile, or an error if the assistant changed.
pub(crate) fn demote_generation(id: &str, generation: u64, successor: &str) -> Result<Assistant> {
    edit(&root(), |all| {
        ensure!(
            all.iter().any(|a| a.id == id && a.generation == generation),
            "Assistant changed. Reopen it."
        );
        demote_in(all, id, successor)
    })
}

pub fn designate(name: &str) -> Result<()> {
    edit(&root(), |all| {
        ensure!(
            all.iter()
                .any(|a| a.active && a.name.eq_ignore_ascii_case(name)),
            "Choose an active assistant"
        );
        // The hub checks the live role. A new generation would replace both actors.
        for a in all {
            a.chief = a.name.eq_ignore_ascii_case(name);
        }
        Ok(())
    })
}

pub(crate) fn remember_mode(id: &str, yolo: bool, auto: bool) -> Result<()> {
    if !profile(id)?.is_some_and(|a| a.active && (a.yolo != yolo || a.auto != auto)) {
        return Ok(());
    }
    edit(&root(), |all| {
        if let Some(a) = all.iter_mut().find(|a| a.id == id && a.active) {
            a.yolo = yolo;
            a.auto = auto && !yolo;
        }
        Ok(())
    })
}

pub fn change_directory(name: &str, path: &Path) -> Result<()> {
    let path = path.canonicalize()?;
    edit(&root(), |all| {
        let a = all
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .context("Unknown assistant")?;
        a.cwd = path;
        a.check_folder()?;
        a.generation += 1;
        Ok(())
    })
}

fn demote_in(all: &mut [Assistant], id: &str, successor: &str) -> Result<Assistant> {
    let a = all
        .iter_mut()
        .find(|a| a.id == id && a.active)
        .context("This is a regular session")?;
    let was_chief = a.chief;
    if let Some((yolo, auto)) = a.previous_mode.take() {
        a.yolo = yolo;
        a.auto = auto;
    }
    a.active = false;
    a.chief = false;
    a.generation += 1;
    let restored = a.clone();
    if was_chief && all.iter().any(|a| a.active) {
        let next = all
            .iter_mut()
            .find(|a| a.active && (successor.is_empty() || a.name.eq_ignore_ascii_case(successor)))
            .context("Choose an active successor")?;
        next.chief = true;
    }
    Ok(restored)
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        store::is_valid_hub_name(&name.to_ascii_lowercase())
            && !matches!(
                name.to_ascii_lowercase().as_str(),
                "here"
                    | "hub-bot"
                    | "bot"
                    | "list"
                    | "directory"
                    | "service"
                    | "start"
                    | "startup"
                    | "chief"
                    | "promote"
                    | "demote"
                    | "retry"
            ),
        "Choose a unique assistant name with letters, digits, - or _"
    );
    Ok(())
}

pub(crate) fn read_registry(dir: &Path) -> Result<Vec<Assistant>> {
    let path = dir.join("registry.json");
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let all: Vec<Assistant> = serde_json::from_slice(&fs::read(path)?)?;
    for a in &all {
        validate_name(&a.name)?;
    }
    Ok(all)
}

/// Purpose: Serialize user actions across terminals and reconcile the team roster.
/// Input: A registry update. Output: The action's result after both writes succeed.
fn edit<T>(dir: &Path, change: impl FnOnce(&mut Vec<Assistant>) -> Result<T>) -> Result<T> {
    let lock = lock_file(dir, "registry.lock")?;
    lock.lock()?;
    let old = read_registry(dir)?;
    let mut all = old.clone();
    let result = change(&mut all)?;
    let hub_root = dir.parent().context("Missing home")?.join(store::HUBS_DIR);
    sync_roster(&hub_root, &all)?;
    if let Err(e) = write(
        &dir.join("registry.json"),
        &serde_json::to_vec_pretty(&all)?,
    ) {
        sync_roster(&hub_root, &old)?;
        return Err(e);
    }
    Ok(result)
}

/// Purpose: Keep project membership independent of the assistant role.
/// Input: The registry snapshot. Output: One team root and no stale assignments.
fn sync_roster(root: &Path, all: &[Assistant]) -> Result<()> {
    let chief = all.iter().find(|a| a.chief);
    let hub = store::Hub::assistants(root, chief.map_or("", |a| a.id.as_str()))?;
    let profiles = root.parent().context("Missing home")?.join("assistants");
    hub.update_meta(|meta| -> Result<()> {
        let new_root = chief.map(|a| a.id.clone());
        let chief_changed = meta.root_session_id != new_root;
        for a in all {
            let dir = profiles.join(a.name.to_ascii_lowercase());
            if (chief_changed || !a.active)
                && let Some(queue) = meta.assignments.get(&a.id)
            {
                for task in queue {
                    save_for_review(&dir, uuid::Uuid::new_v4(), task)?;
                }
                meta.assignments.remove(&a.id);
            }
            if !a.active
                && let Some(task) = meta.assignments_in_flight.get(&a.id)
            {
                save_for_review(&dir, task.id, &task.text)?;
                meta.assignments_in_flight.remove(&a.id);
            }
        }
        meta.root_session_id = new_root;
        meta.archived = chief.is_none();
        for m in &mut meta.members {
            if let Some(id) = &m.session_id {
                m.active = all.iter().any(|a| a.active && a.id == *id);
                if !m.active {
                    m.disconnected = true;
                }
            }
        }
        for a in all.iter().filter(|a| a.active) {
            if !meta
                .members
                .iter()
                .any(|m| m.session_id.as_deref() == Some(&a.id))
            {
                meta.members.push(store::Member {
                    handle: a.name.to_ascii_lowercase(),
                    label: "main".into(),
                    kind: store::MemberKind::Agent,
                    session_id: Some(a.id.clone()),
                    active: true,
                    disconnected: true,
                    joined_ms: store::now_ms(),
                    pid: None,
                });
            }
        }
        Ok(())
    })?
}

fn save_for_review(dir: &Path, id: uuid::Uuid, task: &str) -> Result<()> {
    let review = dir.join("review");
    fs::create_dir_all(&review)?;
    write(&review.join(format!("{id}.txt")), task.as_bytes())
}

fn init_profile(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.join("memory"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    for (name, template) in [
        ("SOUL.md", "# Identity and style\n"),
        ("USER.md", "# User preferences\n"),
        (
            "AGENTS.md",
            "# Standing instructions and tool conventions\n",
        ),
        ("HEARTBEAT.md", "# Recurring checks\n"),
        ("memory/MEMORY.md", "# Memory\n"),
        (
            "config.toml",
            "heartbeat_minutes = 30\n# [[monitor]]\n# name = \"build\"\n# prompt = \"Check the latest build and report failures.\"\n# every_minutes = 15\n# [[watch]]\n# description = \"Build events\"\n# command = \"tail -n 0 -F build.log\"\n",
        ),
    ] {
        match File::create_new(dir.join(name)) {
            Ok(mut file) => file.write_all(template.as_bytes())?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    fs::create_dir_all(dir)?;
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(name))?)
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

pub fn summary() -> Result<String> {
    let mut lines = Vec::new();
    for a in list()? {
        let role = if a.chief {
            "Chief of Staff"
        } else if a.active {
            "Assistant"
        } else {
            "Demoted"
        };
        lines.push(format!(
            "{} · {} · {} · {}",
            a.name,
            role,
            a.status(),
            a.cwd.display()
        ));
    }
    if lines.is_empty() {
        return Ok("Use /promote NAME in a saved session to create an assistant.".into());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str, chief: bool) -> Assistant {
        Assistant {
            name: name.into(),
            id: name.into(),
            original: "/project".into(),
            cwd: "/project".into(),
            active: true,
            chief,
            yolo: false,
            auto: false,
            previous_mode: None,
            generation: 1,
        }
    }

    #[test]
    fn explicit_launch_mode_must_match_the_assistant() {
        let mut a = fixture("Ada", true);
        assert!(a.check_launch_mode(true, None).is_err());
        assert!(a.check_launch_mode(false, Some("default")).is_ok());
        a.yolo = true;
        assert!(a.check_launch_mode(false, Some("default")).is_err());
        assert!(a.check_launch_mode(true, Some("default")).is_err());
        assert!(a.check_launch_mode(false, Some("auto")).is_err());
        assert!(a.check_launch_mode(true, None).is_ok());
        assert!(a.check_launch_mode(false, None).is_ok());
    }

    #[test]
    fn demotion_keeps_the_profile_and_archives_stale_work() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("assistants");
        let team = home.path().join(store::HUBS_DIR);
        edit(&root, |all| {
            all.push(fixture("Ada", true));
            all.push(fixture("Jules", false));
            Ok(())
        })
        .unwrap();
        let hub = store::Hub::open(&team, "assistants").unwrap();
        hub.update_meta(|m| m.assignments.insert("Jules".into(), vec!["old".into()]))
            .unwrap();
        edit(&root, |all| demote_in(all, "Ada", "Jules")).unwrap();
        let profiles = read_registry(&root).unwrap();
        assert!(!profiles[0].active && !profiles[0].chief);
        assert_eq!(profiles[1].generation, 1);
        let meta = hub.meta().unwrap();
        assert!(meta.assignments.is_empty());
        let review = fs::read_dir(root.join("jules/review")).unwrap();
        let file = review.into_iter().next().unwrap().unwrap();
        assert_eq!(fs::read_to_string(file.path()).unwrap(), "old");
        assert_eq!(meta.root_session_id.as_deref(), Some("Jules"));
        assert!(!meta.member("ada").unwrap().active);
        edit(&root, |all| demote_in(all, "Jules", "")).unwrap();
        assert!(hub.meta().unwrap().archived);
    }

    #[test]
    fn independent_notes_survive_reactivation() {
        let home = tempfile::tempdir().unwrap();
        let ada = home.path().join("ada");
        let jules = home.path().join("jules");
        init_profile(&ada).unwrap();
        init_profile(&jules).unwrap();
        for path in [
            "USER.md",
            "memory/MEMORY.md",
            "memory/workers/tester/MEMORY.md",
        ] {
            for root in [&ada, &jules] {
                fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            }
            fs::write(jules.join(path), "Jules only").unwrap();
            init_profile(&jules).unwrap();
            assert_eq!(fs::read_to_string(jules.join(path)).unwrap(), "Jules only");
            assert!(
                !fs::read_to_string(ada.join(path))
                    .unwrap_or_default()
                    .contains("Jules only")
            );
        }
    }

    #[test]
    fn project_cannot_become_the_team_by_accident() {
        let home = tempfile::tempdir().unwrap();
        let other = store::Hub::create(home.path(), "assistants").unwrap();
        assert!(sync_roster(home.path(), &[fixture("Ada", true)]).is_err());
        assert!(!other.meta().unwrap().assistants);
        assert!(validate_name("../test").is_err());
    }
}
