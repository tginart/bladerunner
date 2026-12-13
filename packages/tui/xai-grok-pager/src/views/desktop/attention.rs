//! Publish a child pager's current permission queue and navigate to its owner.
//! The only supported inbound operation selects an existing prompt.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Desktop, Hit, state};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Approval {
    pub session: String,
    pub agent: usize,
    pub request: String,
    pub title: String,
}

pub(crate) struct ChildLink {
    directory: PathBuf,
    published: Vec<Approval>,
    last_poll: Option<Instant>,
}

impl ChildLink {
    pub(crate) fn new(id: Uuid) -> Self {
        let root = xai_grok_config::grok_home().join("desktop");
        Self {
            directory: directory(&root, id),
            published: vec![],
            last_poll: None,
        }
    }

    /// Publish the front request of each child session. Validate a navigation
    /// request against the live queue before returning its owner.
    pub(crate) fn poll(&mut self, mut requests: Vec<Approval>) -> Option<Approval> {
        requests.sort_by_key(|r| r.agent);
        if self.published != requests {
            match state::save(&self.directory.join("pending"), &requests) {
                Ok(()) => self.published = requests.clone(),
                Err(error) => tracing::warn!(%error, "could not publish desktop approvals"),
            }
        }
        let now = Instant::now();
        if self
            .last_poll
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(150))
        {
            return None;
        }
        self.last_poll = Some(now);
        let path = self.directory.join("focus");
        match state::load::<Approval>(&path) {
            Ok(Some(target)) => {
                if let Err(error) = std::fs::remove_file(path) {
                    tracing::warn!(%error, "could not consume desktop focus request");
                    return None;
                }
                requests.into_iter().find(|r| *r == target)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error,"invalid desktop focus request");
                None
            }
        }
    }
}

fn directory(root: &Path, id: Uuid) -> PathBuf {
    root.join("approvals").join(id.to_string())
}

pub(super) fn pending(root: &Path, id: Uuid) -> Vec<Approval> {
    state::load(&directory(root, id).join("pending"))
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "could not read desktop approvals");
            None
        })
        .unwrap_or_default()
}

pub(super) fn jump(root: &Path, id: Uuid, request: &Approval) -> anyhow::Result<()> {
    state::save(&directory(root, id).join("focus"), request)
}

pub(super) fn clear(root: &Path, id: Uuid) -> anyhow::Result<()> {
    let dir = directory(root, id);
    for name in ["focus", "pending"] {
        if let Err(error) = std::fs::remove_file(dir.join(name))
            && error.kind() != ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Ok(())
}

impl Desktop {
    pub(super) fn menu_items(&self) -> Vec<(String, Hit)> {
        if let Some(index) = self.instances
            && let Some(pin) = self.preferences.pins.get(index)
        {
            let mut choices = Vec::new();
            for w in self
                .windows
                .iter()
                .rev()
                .filter(|w| w.record.app == pin.app)
            {
                let short = &w.record.id.simple().to_string()[..4];
                choices.push((
                    format!("{} · {short} · {}", w.record.name, w.record.cwd.display()),
                    Hit::Restore(w.record.id),
                ));
            }
            choices.push((
                format!("Open another {}", pin.name),
                Hit::NewInstance(index),
            ));
            choices
        } else {
            self.attention_items()
        }
    }

    pub(super) fn attention_items(&self) -> Vec<(String, Hit)> {
        let mut items = Vec::new();
        for window in &self.windows {
            let id = window.record.id;
            let name = &window.record.name;
            if window.record.minimized {
                for request in &window.approvals {
                    items.push((
                        format!(
                            "{name} {} · Approval · {}",
                            &id.simple().to_string()[..4],
                            request.title
                        ),
                        Hit::Attention(id, Some(request.clone())),
                    ));
                }
            }
            if window.record.failure.is_some() {
                items.push((format!("{name} · Failed"), Hit::Attention(id, None)));
            }
        }
        items
    }
}
