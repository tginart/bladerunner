//! Session side of agent hubs: connect at startup, inherit on fork, `/hub`.
//!
//! The hub data and the `agent_hub` tool live in
//! `xai_grok_tools::implementations::grok_build::agent_hub`. This module
//! restores session memberships and runs the person-facing `/hub` command.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use xai_grok_sampling_types::conversation::{ConversationItem, SyntheticReason};
use xai_grok_tools::implementations::grok_build::agent_hub::{
    AgentBus, HubView, MAIN_PEER_ID, MemberKind, ensure_person, format_join_notice,
    format_leave_notice, parse_membership_notice, person_handle_in, pin_as_person, reserve_member,
    store, unpin_as_person, wrap_delivery,
};

use crate::util::grok_home::grok_home;

pub const HUB_USAGE: &str = "/hub [open [hub] [#channel] | status | list | \
    new <name> [as @handle] | join <name> [as @handle] | root <hub> <handle> | \
    leave <name> | channel <hub> <#name> [purpose] | \
    post <hub> <#channel|@handle> <text> [--image <path>]... | \
    pin <hub> <#channel> <message_id> | unpin <hub> <#channel> <message_id> | \
    pins <hub> <#channel> | here <hub> [on|off] | archive <name>]";
/// Content-chunk meta key that marks a `/hub` reply. Its value is the card title.
pub const HUB_CARD_META_KEY: &str = "hubCard";
/// A raw delivery that needs its model wrapper again on replay.
pub(crate) const HUB_DELIVERY_META_KEY: &str = "hubDelivery";
const HUB_INTERJECTION_NOTE: &str = "A hub notification arrived while you were working.";
/// Messages that `/hub` and `/hub open` show in text mode.
const FEED_MESSAGES: usize = 30;
const MEMBERSHIP_HEADER: &str = "<system_header>\nYour message_agents hubs and handles\n";

pub fn hubs_root() -> PathBuf {
    grok_home().join(store::HUBS_DIR)
}

pub(crate) fn format_hub_interjection(text: String) -> String {
    xai_interjection_core::format::format_interjection_with(
        text,
        HUB_INTERJECTION_NOTE,
        wrap_delivery,
    )
}

/// Purpose: Disconnect hub presence when the root actor exits or its task is cancelled.
/// Input: The root actor's bus.
/// Output: A guard that preserves membership for resume when it drops.
pub(crate) fn track_presence(bus: AgentBus) -> PresenceGuard {
    PresenceGuard(bus)
}

/// Purpose: Tie hub presence to the root actor's lifetime, not the host process.
/// Input: The root actor's bus.
/// Output: A disconnect operation when the guard drops.
pub(crate) struct PresenceGuard(AgentBus);

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        if let Err(error) = self.0.disconnect() {
            tracing::warn!(%error, "agent_hub: could not disconnect the root actor");
        }
    }
}

/// Purpose: Connect a root session to its hub.
/// Input: The root session id.
/// Output: The private bus and all named connections for this session.
/// Note: A session becomes a member through `/hub join`, `/hub new`, or a fork
///     of a member session. This rejoins it on resume.
pub fn connect(session_id: &str) -> Result<AgentBus> {
    connect_in(hubs_root(), session_id)
}

fn connect_in(root: PathBuf, session_id: &str) -> Result<AgentBus> {
    if let Err(e) = store::prune_idle_session_hubs(&root, session_id) {
        tracing::warn!(error = %e, "could not prune idle session hubs");
    }
    let bus = AgentBus::new(root.clone(), session_id)?;
    for (name, handle) in store::memberships(&root, session_id)? {
        bus.add_membership(&name, Some(&handle), &handle)?;
    }
    Ok(bus)
}

/// Purpose: Give a forked session its parent's project memberships.
/// Input: The parent and child session ids.
/// Output: The first project and the child's handle, or `None` for no projects.
/// Note: The child's handle is `<parent handle>-fork`, made unique. n-shot
///     shots do not call this, so they stay independent.
pub fn inherit_membership(
    parent_session_id: &str,
    child_session_id: &str,
) -> Result<Option<(String, String)>> {
    inherit_membership_in(&hubs_root(), parent_session_id, child_session_id)
}

/// Purpose: Copy project memberships without the parent's assistant role.
/// Input: The hubs directory and both session ids.
/// Output: The first inherited project and handle, if any.
fn inherit_membership_in(
    root: &std::path::Path,
    parent_session_id: &str,
    child_session_id: &str,
) -> Result<Option<(String, String)>> {
    let memberships = store::memberships(root, parent_session_id)?;
    let mut first = None;
    for (hub_name, parent_handle) in memberships {
        let hub = store::Hub::open(root, &hub_name)?;
        if hub.meta()?.assistants {
            continue;
        }
        let handle = hub.update_meta(|meta| {
            reserve_member(
                meta,
                &format!("{parent_handle}-fork"),
                "main",
                child_session_id,
            )
        })?;
        if first.is_none() {
            first = Some((hub_name, handle));
        }
    }
    Ok(first)
}

/// The reply to one `/hub` command, shown as a hub card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubReply {
    /// The card title: the hub name, `hubs`, or `hub`.
    pub title: String,
    /// The card body, in markdown.
    pub markdown: String,
    /// A system header for Main's next turn, when the command moved the
    /// session into or out of a named hub.
    pub agent_notice: Option<String>,
}

/// Purpose: Run one `/hub` command for the person at the keyboard.
/// Input: The session's bus, the command arguments, and the default handle.
/// Output: The reply to show the person, and a notice for Main when the
///     command changed Main's hub or handle.
pub fn run_command(bus: &AgentBus, args: &str, default_handle: &str) -> HubReply {
    let args = args.trim();
    let before = bus.memberships();
    let markdown = match dispatch(bus, args, default_handle) {
        Ok(text) => text,
        Err(e) => format!("/hub: {e}"),
    };
    let after = bus.memberships();
    let joined = after.iter().find(|name| !before.contains(name));
    let left = before.iter().find(|name| !after.contains(name));
    let agent_notice = if let Some(name) = joined {
        bus.connection(MAIN_PEER_ID, name)
            .ok()
            .and_then(|bus| join_notice(&bus))
    } else {
        left.map(|name| format_leave_notice(name))
    };
    let title = match args.split_whitespace().next() {
        Some("status" | "list" | "ls") => "hubs".into(),
        _ => joined.or(left).cloned().unwrap_or_else(|| "hub".into()),
    };
    HubReply {
        title,
        markdown,
        agent_notice,
    }
}

/// Purpose: Restore the peer's hub identities after compaction.
/// Input: The session bus and the local peer ID.
/// Output: A reminder for the model, or None for an unregistered peer.
pub(crate) fn membership_reminder(bus: &AgentBus, peer: &str) -> Option<String> {
    let summary = bus.membership_summary(peer)?;
    Some(format!(
        "{MEMBERSHIP_HEADER}{summary}\n\
         Always set `hub`, even for @work, except to list your memberships or reply to a message.\n\
         Use `list` without a hub for your handles, or with a hub for its members and channels.\n\
         For replies, use `send` with `replyTo` and `text`.\n\
         </system_header>"
    ))
}

pub(crate) fn is_membership_reminder(item: &ConversationItem) -> bool {
    matches!(item, ConversationItem::User(user)
        if user.synthetic_reason == Some(SyntheticReason::SystemReminder)
            && item.text_content().starts_with(MEMBERSHIP_HEADER))
}

/// Purpose: Correct a hub notice in a loaded conversation that is no longer true.
/// Input: The bus after the session connects, and the loaded conversation.
/// Output: A fresh notice when the last join or leave notice names another hub
///     or handle than Main has now. `None` when no notice exists or it is true.
/// Note: A fork copies the parent's join notice but joins as `<handle>-fork`.
///     A fork that does not inherit the hub keeps a notice for a hub it left.
pub fn stale_notice_correction(
    bus: &AgentBus,
    conversation: &[ConversationItem],
) -> Option<String> {
    for item in conversation.iter().rev() {
        let ConversationItem::User(user) = item else {
            continue;
        };
        if user.synthetic_reason != Some(SyntheticReason::SystemReminder) {
            continue;
        }
        let text = item.text_content();
        if text.starts_with(MEMBERSHIP_HEADER) {
            return membership_reminder(bus, MAIN_PEER_ID).filter(|current| *current != text);
        }
        match parse_membership_notice(&text) {
            Some(Some((name, handle))) => {
                let Ok(project) = bus.connection(MAIN_PEER_ID, &name) else {
                    return Some(format_leave_notice(&name));
                };
                let view = project.view(MAIN_PEER_ID).ok()?;
                return (view.handle != handle).then(|| format_join_notice(&view));
            }
            Some(None) => return None,
            None => continue,
        }
    }
    None
}

/// The join notice for the new membership.
fn join_notice(bus: &AgentBus) -> Option<String> {
    match bus.view(MAIN_PEER_ID) {
        Ok(view) => Some(format_join_notice(&view)),
        Err(error) => {
            tracing::warn!(%error, "agent_hub: could not build the join notice");
            None
        }
    }
}

/// The hub state that the TUI status bar shows for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubStatus {
    /// Such as `hub api · @backend · 3 unread · 1 @you`.
    pub label: String,
    pub unread: usize,
    /// The hub name, the key for mention notices.
    pub hub: String,
    /// Unread messages that mention the person or DM the person, oldest first.
    pub mentions: Vec<HubMention>,
}

/// One unread message that asks for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubMention {
    pub id: String,
    pub from: String,
    /// `#channel` or `DM`.
    pub place: String,
    pub text: String,
    pub ts_unix_ms: u64,
}

/// Purpose: Report unread counts and personal mentions for all memberships.
/// Input: The session ID.
/// Output: One entry per named hub and one for a nonempty private hub.
pub fn hub_statuses(session_id: &str) -> Vec<HubStatus> {
    statuses_in(&hubs_root(), session_id)
}

fn statuses_in(root: &Path, session_id: &str) -> Vec<HubStatus> {
    let mut statuses = Vec::new();
    if let Some(private) = session_hub_status(root, session_id) {
        statuses.push(private);
    }
    let memberships = match store::memberships(root, session_id) {
        Ok(names) => names,
        Err(error) => {
            tracing::warn!(%error, "Could not list hub memberships");
            return statuses;
        }
    };
    for (name, handle) in memberships {
        if let Some(status) = named_hub_status(root, name, handle) {
            statuses.push(status);
        }
    }
    statuses
}

pub fn status_label(statuses: &[HubStatus]) -> Option<String> {
    match statuses {
        [] => None,
        [only] => Some(only.label.clone()),
        many => Some(with_counts(
            format!("{} hubs", many.len()),
            many.iter().map(|s| s.unread).sum(),
            many.iter().map(|s| s.mentions.len()).sum(),
        )),
    }
}

fn named_hub_status(root: &Path, name: String, handle: String) -> Option<HubStatus> {
    let hub = store::Hub::open(root, &name).ok()?;
    let unread = unread_count(&hub, &handle).ok()?;
    let mentions = person_mentions(&hub, &store::person_handle()).unwrap_or_default();
    let label = with_counts(
        format!("hub {name} \u{b7} @{handle}"),
        unread,
        mentions.len(),
    );
    Some(HubStatus {
        unread,
        label,
        hub: name,
        mentions,
    })
}

fn session_hub_status(root: &Path, session_id: &str) -> Option<HubStatus> {
    let hub = store::Hub::open_existing_session_hub(root, session_id).ok()?;
    if !hub.has_messages() {
        return None;
    }
    // The same handle that the hub browser reads and saves the cursors of.
    let person = person_handle_in(&hub.meta().ok()?, &store::person_handle());
    let unread = unread_count(&hub, &person).ok()?;
    let mentions = person_mentions(&hub, &store::person_handle()).unwrap_or_default();
    Some(HubStatus {
        unread,
        label: with_counts("hub \u{b7} private".to_string(), unread, mentions.len()),
        hub: hub.name().to_string(),
        mentions,
    })
}

fn with_counts(mut label: String, unread: usize, mentions: usize) -> String {
    if unread > 0 {
        label.push_str(&format!(" \u{b7} {unread} unread"));
    }
    if mentions > 0 {
        label.push_str(&format!(" \u{b7} {mentions} @you"));
    }
    label
}

/// Purpose: Find the unread messages that ask for the person.
/// Input: The hub and the person name.
/// Output: Messages after the person's read cursor that DM the person or
///     mention the person or `@here`, oldest first. None when the person is
///     not a member, because nobody can address a person who never joined.
fn person_mentions(hub: &store::Hub, person_name: &str) -> Result<Vec<HubMention>> {
    let meta = hub.meta()?;
    let person = person_handle_in(&meta, person_name);
    if meta
        .member(&person)
        .is_none_or(|member| member.kind != MemberKind::Person)
    {
        return Ok(Vec::new());
    }
    let cursors = hub.cursors(&person)?;
    let mut convs: Vec<(String, bool)> = meta
        .channels
        .iter()
        .map(|c| (format!("#{}", c.name), false))
        .collect();
    convs.extend(
        hub.dm_convs_for(&person)?
            .into_iter()
            .map(|conv| (conv, true)),
    );
    let mut out = Vec::new();
    for (conv, is_dm) in convs {
        let read = cursors.read.get(&conv).copied().unwrap_or(0);
        let slice = hub.messages_from_offset(&conv, read, cursors.read_offset(&conv), None)?;
        for message in slice.messages {
            let is_for_person = is_dm
                || message
                    .mentions
                    .iter()
                    .any(|m| *m == person || m == store::HERE_MENTION);
            if message.from == person || !is_for_person {
                continue;
            }
            out.push(HubMention {
                id: message.id,
                from: message.from,
                place: if is_dm {
                    "DM".to_string()
                } else {
                    conv.clone()
                },
                text: message.text,
                ts_unix_ms: message.ts_unix_ms,
            });
        }
    }
    out.sort_by_key(|mention| mention.ts_unix_ms);
    Ok(out)
}

/// Messages after the member's read cursor, over all channels and its DMs.
/// The member's own messages do not count.
fn unread_count(hub: &store::Hub, handle: &str) -> Result<usize> {
    let meta = hub.meta()?;
    let cursors = hub.cursors(handle)?;
    let mut convs: Vec<String> = meta
        .channels
        .iter()
        .map(|c| format!("#{}", c.name))
        .collect();
    convs.extend(hub.dm_convs_for(handle)?);
    let mut unread = 0;
    for conv in convs {
        let read = cursors.read.get(&conv).copied().unwrap_or(0);
        let slice = hub.messages_from_offset(&conv, read, cursors.read_offset(&conv), None)?;
        unread += slice.messages.iter().filter(|m| m.from != handle).count();
    }
    Ok(unread)
}

/// Purpose: Load the images of a wake as ACP image content.
/// Input: The image file paths.
/// Output: One base64 image per readable file. Unreadable files are skipped.
pub fn load_wake_images(paths: &[PathBuf]) -> Vec<agent_client_protocol::ImageContent> {
    use base64::Engine as _;
    let mut out = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(path) else {
            tracing::warn!(path = %path.display(), "agent_hub: image missing");
            continue;
        };
        out.push(agent_client_protocol::ImageContent::new(
            base64::engine::general_purpose::STANDARD.encode(bytes),
            xai_grok_tools::implementations::grok_build::agent_hub::image_mime_type(path),
        ));
    }
    out
}

/// A handle made from a directory or session title: `my-repo`, `api`.
pub fn default_handle(name: &str) -> String {
    let mut handle: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    handle = handle.trim_matches('-').to_string();
    handle.truncate(32);
    if handle.is_empty() {
        "agent".to_string()
    } else {
        handle
    }
}

/// Purpose: Route each command to its explicit hub without a persistent destination.
/// Input: The private bus, command arguments and the suggested handle.
/// Output: The command result for the person.
fn dispatch(routes: &AgentBus, args: &str, default_handle: &str) -> Result<String> {
    let (command, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let rest = rest.trim();
    let (bus, rest) = match command {
        "post" | "channel" | "root" | "here" | "pin" | "unpin" | "pins" => {
            command_hub(routes, command, rest)?
        }
        _ => (routes.clone(), rest),
    };
    let bus = &bus;
    match command {
        "root" => {
            let handle = store::normalize_handle(rest)
                .ok_or_else(|| anyhow::anyhow!("Use /hub root <hub> @handle"))?;
            let id = routes.session_id();
            bus.hub().update_meta(|meta| -> Result<()> {
                if meta.assistants {
                    bail!("Use /chief NAME")
                }
                if meta.is_session_hub() {
                    bail!("The work hub belongs to this session")
                }
                if meta
                    .root_session_id
                    .as_ref()
                    .is_some_and(|root| root != &id)
                {
                    bail!("Transfer from the root session")
                }
                let member = meta
                    .member(&handle)
                    .filter(|m| m.active && m.label == "main")
                    .ok_or_else(|| anyhow::anyhow!("Choose a member session"))?;
                meta.root_session_id = member.session_id.clone();
                Ok(())
            })??;
            Ok(format!("@{handle} is the root of {}.", bus.hub_name()))
        }
        "" | "open" => feed(bus, rest),
        "status" => status(routes),
        "list" | "ls" => list(&bus.hubs_root(), rest == "--archived"),
        "new" | "create" | "join" => {
            // `join` never makes a hub, so a typo cannot. `new` joins a hub that
            // already exists, so `--hub-create` works on every start.
            let (name, handle) = parse_name_and_handle(rest)?;
            if name == "assistants"
                && !store::Hub::open(&bus.hubs_root(), &name)
                    .is_ok_and(|h| h.meta().is_ok_and(|m| !m.assistants))
            {
                bail!("Use /promote to join the assistants hub")
            }
            let create = if command == "join" {
                false
            } else {
                match store::Hub::create_for(&bus.hubs_root(), &name, Some(&routes.session_id())) {
                    Ok(_) => true,
                    Err(error) => {
                        // Another session can create the hub before this one does.
                        store::Hub::open(&bus.hubs_root(), &name).map_err(|_| error)?;
                        false
                    }
                }
            };
            let outcome = routes.add_membership(&name, handle.as_deref(), default_handle)?;
            let verb = match (create, command) {
                (true, _) => "Created and joined",
                (false, "join") => "Joined",
                (false, _) => "Hub already exists. Joined",
            };
            Ok(format!(
                "{verb} hub {} as @{}. Workers stay in @work.\n\n{}",
                outcome.hub,
                outcome.handle,
                open_link(&outcome.hub, "Open the hub")
            ))
        }
        "leave" => {
            if rest.is_empty() {
                bail!("Use /hub leave <name>");
            }
            routes.remove_membership(rest)?;
            Ok(format!("Left hub {rest}. Its history stays on disk."))
        }
        "channel" => {
            let (channel, purpose) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if channel.is_empty() {
                bail!("Usage: {HUB_USAGE}");
            }
            let name = bus.create_channel(channel, purpose)?;
            Ok(format!("Created **#{name}**."))
        }
        "post" => {
            let (target, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let (text, images) = split_image_flags(text)?;
            if target.is_empty() || text.trim().is_empty() {
                bail!("Usage: {HUB_USAGE}");
            }
            let person = ensure_person(&bus.hub(), &store::person_handle())?;
            match bus
                .post_as_person(&person, target, &text, &images)
                .into_result()
            {
                Ok(_id) => Ok(format!("Posted to **{target}** as @{person} (person).")),
                Err(reason) => bail!("{reason}"),
            }
        }
        "pin" | "unpin" => change_pin(bus, command, rest),
        "pins" => pins(bus, rest),
        "here" => set_person_alerts(bus, rest),
        "archive" => {
            if rest.is_empty() {
                bail!("Usage: {HUB_USAGE}");
            }
            let hub = store::Hub::open(&bus.hubs_root(), rest)?;
            let id = routes.session_id();
            hub.update_meta(|meta| -> Result<()> {
                if meta.assistants {
                    bail!("Use /demote to leave the assistants hub")
                }
                if meta.root_session_id.as_ref() != Some(&id) {
                    bail!("Only the hub root can archive this hub")
                }
                meta.archived = true;
                Ok(())
            })??;
            Ok(format!(
                "Archived hub **{rest}**. It is now read-only and hidden from `/hub list`."
            ))
        }
        _ => bail!("Usage: {HUB_USAGE}"),
    }
}

/// Purpose: Resolve a person's command before any write.
/// Input: The session bus, command name, and its arguments.
/// Output: A hub connection and the remaining arguments.
/// Note: Private-only sessions can keep the short form of a command.
fn command_hub<'a>(routes: &AgentBus, command: &str, args: &'a str) -> Result<(AgentBus, &'a str)> {
    let (name, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let memberships = routes.memberships();
    if name == "@work" || memberships.iter().any(|n| n == name) {
        return Ok((routes.connection(MAIN_PEER_ID, name)?, rest.trim()));
    }
    let private_shorthand = name.starts_with('#')
        || (command == "post" && name.starts_with('@'))
        || (command == "here" && matches!(name, "" | "on" | "off"));
    if memberships.is_empty() && private_shorthand {
        return Ok((routes.clone(), args));
    }
    bail!(
        "Use /hub {command} <hub> ... with a joined hub name or @work. \
         See /hub status for memberships."
    )
}

/// Purpose: Pin or unpin one channel message as the person.
/// Input: The session's bus, `pin` or `unpin`, and `<#channel> <message_id>`.
/// Output: A line that states the result. Nobody wakes and no cursor moves.
fn change_pin(bus: &AgentBus, command: &str, args: &str) -> Result<String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    let [raw_channel, message_id] = words.as_slice() else {
        bail!("Usage: {HUB_USAGE}");
    };
    let hub = bus.hub();
    let channel = format!("#{}", raw_channel.trim_start_matches('#'));
    if command == "pin" {
        let is_new = pin_as_person(&hub, &store::person_handle(), raw_channel, message_id)?;
        return Ok(if is_new {
            format!("Pinned `{message_id}` in **{channel}**.")
        } else {
            format!("`{message_id}` is already pinned in **{channel}**.")
        });
    }
    Ok(if unpin_as_person(&hub, raw_channel, message_id)? {
        format!("Unpinned `{message_id}` in **{channel}**.")
    } else {
        format!("`{message_id}` is not pinned in **{channel}**.")
    })
}

/// Purpose: List the pinned messages of one channel.
/// Input: The session's bus and `<#channel>`.
/// Output: One line per pin, in pin order. No cursor moves.
fn pins(bus: &AgentBus, args: &str) -> Result<String> {
    let channel = args.trim();
    if channel.is_empty() {
        bail!("Usage: {HUB_USAGE}");
    }
    if channel.starts_with('@') {
        bail!("pins are supported on #channels only, not DMs");
    }
    let channel = format!("#{}", channel.trim_start_matches('#'));
    let pinned = bus.hub().channel_pins(&channel)?;
    if pinned.is_empty() {
        return Ok(format!(
            "No pinned messages in **{channel}**. Use `/hub pin <hub> {channel} <message_id>`."
        ));
    }
    let mut out = format!("Pinned in **{channel}**:\n");
    for (pin, message) in &pinned {
        let first_line = message.text.lines().next().unwrap_or_default();
        out.push_str(&format!(
            "\n- `{}` **@{}** · pinned by @{}  \n  {first_line}",
            message.id, message.from, pin.pinned_by
        ));
    }
    Ok(out)
}

/// Purpose: Show or change whether person channel posts wake every member.
/// Input: The session's bus and `on`, `off`, or nothing to show the setting.
/// Output: A line that states the setting.
fn set_person_alerts(bus: &AgentBus, arg: &str) -> Result<String> {
    let hub = bus.hub();
    let is_on = match arg {
        "" => hub.meta()?.person_posts_alert_all,
        "on" | "off" => {
            let is_on = arg == "on";
            hub.update_meta(|meta| meta.person_posts_alert_all = is_on)?;
            is_on
        }
        _ => bail!("Usage: {HUB_USAGE}"),
    };
    Ok(if is_on {
        "Person posts in a channel wake every member, as `@here` does. Use `/hub here <hub> off` to wake only the `@handle`s they name.".to_string()
    } else {
        "Person posts in a channel wake only the `@handle`s they name, or everyone with `@here`. Use `/hub here <hub> on` to wake every member.".to_string()
    })
}

/// Purpose: Show all memberships without a default project.
/// Input: The private bus. Output: A project list or private hub help.
fn status(bus: &AgentBus) -> Result<String> {
    let names = bus.memberships();
    if names.is_empty() {
        let hubs = list(&bus.hubs_root(), false)?;
        return Ok(format!(
            "Main and its subagents share @work. `/hub` shows it.\n\n{hubs}\n\nUse `/hub join <name>` or `/hub new <name>`."
        ));
    }
    let mut sections = vec!["**@work** · Private team · `/hub`".to_string()];
    for name in names {
        let project = bus.connection(MAIN_PEER_ID, &name)?;
        sections.push(format!("**{name}** · {}", project_status(&project)?));
    }
    Ok(sections.join("\n\n"))
}

fn project_status(bus: &AgentBus) -> Result<String> {
    let meta = bus.hub_meta()?;
    let root = meta
        .members
        .iter()
        .find(|m| m.session_id == meta.root_session_id)
        .map_or("unassigned", |m| m.handle.as_str());
    Ok(format!(
        "{}\n\nRoot · @{root}",
        format_view(&bus.view(MAIN_PEER_ID)?)
    ))
}

fn format_view(view: &HubView) -> String {
    let mut out = format!(
        "You are **@{}** · {} · {}",
        view.handle,
        plural(view.members.len(), "member"),
        plural(view.channels.len(), "channel"),
    );
    out.push_str("\n\n**Members**\n");
    for m in &view.members {
        let kind = match m.kind {
            MemberKind::Person => "person".to_string(),
            MemberKind::Agent => m.label.clone(),
        };
        let state = if m.is_live() { "" } else { " · gone" };
        out.push_str(&format!("\n- **@{}** · {kind}{state}", m.handle));
    }
    out.push_str("\n\n**Channels**\n");
    let mut total_tokens = view.dm_tokens;
    for c in &view.channels {
        total_tokens += c.tokens;
        let purpose = if c.purpose.is_empty() {
            String::new()
        } else {
            format!(" · {}", c.purpose)
        };
        let pins = match c.pin_count {
            0 => String::new(),
            n => format!(", {}", plural(n, "pin")),
        };
        out.push_str(&format!(
            "\n- **#{}** · {}, {} unread{pins}{purpose}",
            c.name,
            plural(c.messages, "message"),
            c.unread,
        ));
    }
    out.push_str(&format!(
        "\n\n~{total_tokens} tokens put into agents' context (DMs ~{}). {}",
        view.dm_tokens,
        open_link(&view.hub, "Open the hub")
    ));
    if view.paused {
        out.push_str(
            "\n\nAgent wakes are paused by the loop guard. Any post by a person clears it.",
        );
    }
    out
}

/// A markdown link that opens a hub in the hub browser when clicked.
fn open_link(hub: &str, label: &str) -> String {
    format!("[{label}](</hub open {hub}>)")
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Purpose: Choose the same hub for the browser and the text feed.
/// Input: A hub name and a `#channel`, both optional, in either order.
/// Output: The hub name and optional channel. The default hub is always `@work`.
pub fn parse_open_args(args: &str) -> (&str, Option<&str>) {
    let mut name = None;
    let mut channel = None;
    for word in args.split_whitespace() {
        if word.starts_with('#') {
            channel.get_or_insert(word);
        } else {
            name.get_or_insert(word);
        }
    }
    (name.unwrap_or("@work"), channel)
}

/// Purpose: Show the latest messages of a hub, or of one of its channels.
/// Input: The bus and the arguments: an optional hub name and an optional `#channel`.
/// Output: Up to FEED_MESSAGES lines, oldest first. Read cursors do not move.
fn feed(bus: &AgentBus, args: &str) -> Result<String> {
    let (name, channel) = parse_open_args(args);
    let hub = match name {
        "@work" => bus.hub(),
        name => store::Hub::open(&bus.hubs_root(), name)?,
    };
    let meta = hub.meta()?;
    let messages = store::recent_messages(&hub, channel, FEED_MESSAGES)?;
    let place = match channel {
        Some(channel) => format!("**#{}**", channel.trim_start_matches('#')),
        None if meta.is_session_hub() => "this session's private hub".to_string(),
        None => format!("hub **{}**", meta.name),
    };
    if messages.is_empty() {
        return Ok(format!("No messages yet in {place}."));
    }
    let mut out = format!("Latest {} in {place}:\n", plural(messages.len(), "message"));
    for m in &messages {
        let place = match store::split_dm_conv(&m.conv) {
            Some((a, b)) => format!("DM @{a}/@{b}"),
            None => m.conv.clone(),
        };
        let time = chrono::DateTime::from_timestamp_millis(m.ts_unix_ms as i64)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%-I:%M %p")
                    .to_string()
            })
            .unwrap_or_default();
        let images = match m.images.len() {
            0 => String::new(),
            1 => " · 1 image".to_string(),
            n => format!(" · {n} images"),
        };
        // The id lets the person pin the message with `/hub pin`.
        let is_pinned = m
            .conv
            .strip_prefix('#')
            .and_then(|name| meta.channel(name))
            .is_some_and(|c| c.is_pinned(&m.id));
        let pin = if is_pinned { " · 📌" } else { "" };
        out.push_str(&format!(
            "\n- **@{}** in {place} · {time}{images} · `{}`{pin}  \n  {}",
            m.from, m.id, m.text
        ));
    }
    Ok(out)
}

/// Split `--image <path>` flags off the text of `/hub post`.
fn split_image_flags(text: &str) -> Result<(String, Vec<PathBuf>)> {
    let mut words = Vec::new();
    let mut images = Vec::new();
    let mut parts = text.split_whitespace();
    while let Some(word) = parts.next() {
        if word != "--image" {
            words.push(word);
            continue;
        }
        let Some(path) = parts.next() else {
            bail!("--image needs a file path");
        };
        images.push(expand_home(path));
    }
    Ok((words.join(" "), images))
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => PathBuf::from(path),
    }
}

fn list(root: &std::path::Path, include_archived: bool) -> Result<String> {
    let hubs = store::list_hubs(root, include_archived)?;
    if hubs.is_empty() {
        return Ok("No hubs yet. Use `/hub new <name>` to make one.".to_string());
    }
    let mut out = String::new();
    for meta in hubs {
        let live = meta.members.iter().filter(|m| m.is_live()).count();
        let archived = if meta.archived { " · archived" } else { "" };
        out.push_str(&format!(
            "- {} · {live} live of {} · {}{archived}\n",
            open_link(&meta.name, &meta.name),
            plural(meta.members.len(), "member"),
            plural(meta.channels.len(), "channel"),
        ));
    }
    out.push_str("\nClick a hub to open it.");
    Ok(out)
}

fn parse_name_and_handle(rest: &str) -> Result<(String, Option<String>)> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words.as_slice() {
        [name] => Ok((name.to_string(), None)),
        [name, "as", handle] => Ok((name.to_string(), Some(handle.to_string()))),
        _ => bail!("Usage: {HUB_USAGE}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus_in(root: &std::path::Path, sid: &str) -> AgentBus {
        let bus = AgentBus::new(root.to_path_buf(), sid).unwrap();
        bus.register(MAIN_PEER_ID, "main", None);
        bus
    }

    #[test]
    fn default_handles() {
        assert_eq!(default_handle("My Repo!"), "my-repo");
        assert_eq!(default_handle("***"), "agent");
    }

    #[test]
    fn membership_changes_make_agent_notices() {
        let root = tempfile::tempdir().unwrap();
        let other = bus_in(root.path(), "s2");
        let reply = run_command(&other, "new api", "front");
        let notice = reply.agent_notice.expect("join notice");
        assert!(
            notice.contains("joined hub api. You are @front."),
            "{notice}"
        );
        assert!(notice.contains("Other members: none"), "{notice}");

        let bus = bus_in(root.path(), "s1");
        let reply = run_command(&bus, "join api as backend", "x");
        let notice = reply.agent_notice.expect("join notice");
        assert!(notice.starts_with("<system_header>\n"), "{notice}");
        assert!(notice.contains("You are @backend."), "{notice}");
        assert!(notice.contains("Other members: @front (agent)"), "{notice}");
        assert!(notice.contains("Channels: #general"), "{notice}");

        assert_eq!(
            run_command(&bus, "channel api #tasks", "x").agent_notice,
            None
        );
        assert_eq!(
            run_command(&bus, "join api as backend", "x").agent_notice,
            None
        );
        assert_eq!(run_command(&bus, "join nope", "x").agent_notice, None);

        let notice = run_command(&bus, "leave api", "x")
            .agent_notice
            .expect("leave notice");
        assert!(notice.contains("left hub api."), "{notice}");
    }

    #[test]
    fn stale_notices_are_corrected_on_load() {
        let root = tempfile::tempdir().unwrap();
        let parent = bus_in(root.path(), "parent");
        let notice = run_command(&parent, "new api as backend", "x")
            .agent_notice
            .expect("join notice");
        let conversation = vec![ConversationItem::system_reminder(notice)];
        assert_eq!(stale_notice_correction(&parent, &conversation), None);
        assert_eq!(stale_notice_correction(&parent, &[]), None);

        inherit_membership_in(root.path(), "parent", "child").unwrap();
        let child = connect_in(root.path().to_path_buf(), "child").unwrap();
        child.register(MAIN_PEER_ID, "main", None);
        let fix = stale_notice_correction(&child, &conversation).expect("fork notice");
        assert!(
            fix.contains("joined hub api. You are @backend-fork."),
            "{fix}"
        );
        assert!(fix.contains("@backend (agent)"), "{fix}");

        let shot = bus_in(root.path(), "shot");
        let fix = stale_notice_correction(&shot, &conversation).expect("leave notice");
        assert!(fix.contains("left hub api."), "{fix}");
        let left = vec![ConversationItem::system_reminder(fix)];
        assert_eq!(stale_notice_correction(&shot, &left), None);
    }

    /// Purpose: Check which handles a peer sees after compaction or a fork.
    /// Input: Two sessions with the same preferred handle and one private worker.
    /// Output: Main sees its assigned handles. The worker sees only its own.
    #[test]
    fn membership_reminders_follow_the_peer() -> Result<()> {
        let root = tempfile::tempdir()?;
        let other = bus_in(root.path(), "other");
        dispatch(&other, "new api", "dev")?;
        let bus = bus_in(root.path(), "parent");
        dispatch(&bus, "join api", "dev")?;
        let team = store::Hub::assistants(root.path(), "parent")?;
        team.update_meta(|meta| reserve_member(meta, "ada", "main", "parent"))?;
        bus.add_membership("assistants", None, "ada")?;
        bus.register("worker", "tester", None);
        let main = membership_reminder(&bus, MAIN_PEER_ID).unwrap();
        assert!(main.contains("api as @dev-2"));
        assert!(main.contains("assistants as @ada"));
        assert_eq!(
            bus.membership_summary("worker").unwrap(),
            "- @work as @worker"
        );
        assert!(membership_reminder(&bus, "unknown").is_none());

        let history = vec![ConversationItem::system_reminder(main)];
        assert_eq!(stale_notice_correction(&bus, &history), None);
        inherit_membership_in(root.path(), "parent", "child")?;
        let child = connect_in(root.path().into(), "child")?;
        child.register(MAIN_PEER_ID, "main", None);
        let fix = stale_notice_correction(&child, &history).unwrap();
        assert!(fix.contains("api as @dev-2-fork"));
        assert!(fix.contains("@work as @Main"));
        assert!(!fix.contains("assistants"));
        Ok(())
    }

    #[test]
    fn join_requires_existing_hub_and_new_creates() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        let out = dispatch(&bus, "join api", "backend")
            .unwrap_err()
            .to_string();
        assert!(out.contains("/hub new api"), "{out}");
        let out = dispatch(&bus, "new api", "backend").unwrap();
        assert!(
            out.contains("Created and joined hub api as @backend"),
            "{out}"
        );
        let out = dispatch(&bus, "channel api #tasks hand-offs", "x").unwrap();
        assert_eq!(out, "Created **#tasks**.");
        let out = dispatch(&bus, "status", "x").unwrap();
        assert!(out.contains("You are **@backend**"), "{out}");
        assert!(out.contains("(</hub open api>)"), "{out}");
        assert!(out.contains("#tasks"), "{out}");
        assert!(dispatch(&bus, "join api as @a b", "x").is_err());
        let other = bus_in(root.path(), "s2");
        let out = dispatch(&other, "create web", "front").unwrap();
        assert!(
            out.contains("Created and joined hub web as @front"),
            "{out}"
        );
        let out = dispatch(&other, "new api", "front").unwrap();
        assert!(
            out.starts_with("Hub already exists. Joined hub api as @front"),
            "{out}"
        );
        assert!(
            dispatch(&bus, "bogus", "x")
                .unwrap_err()
                .to_string()
                .contains("Usage")
        );
        let out = dispatch(&bus, "leave api", "x").unwrap();
        assert!(out.contains("Left hub api"), "{out}");
        let out = dispatch(&bus, "status", "x").unwrap();
        assert!(out.contains("`/hub` shows it"), "{out}");
    }

    #[test]
    fn person_can_add_channels_and_post_in_the_session_hub() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        assert!(bus.is_session_hub());
        assert!(dispatch(&bus, "channel ghost #plan", "x").is_err());
        let out = dispatch(&bus, "channel #plan who does what", "x").unwrap();
        assert_eq!(out, "Created **#plan**.");
        let out = dispatch(&bus, "post #plan @Main split the work", "x").unwrap();
        assert!(out.contains("(person)"), "{out}");
        let inbox = bus.inbox(MAIN_PEER_ID).unwrap();
        assert_eq!(inbox.len(), 1);
        let out = dispatch(&bus, "open", "x").unwrap();
        assert!(out.contains("this session's private hub"), "{out}");
    }

    /// Purpose: Check that concurrent new commands join the same hub without loss of members.
    /// Input: Two sessions with the same requested handle and a shared hub directory.
    /// Output: Both commands succeed, and both sessions retain distinct handles.
    #[test]
    fn concurrent_new_commands_create_or_join() {
        for _ in 0..16 {
            let root = tempfile::tempdir().unwrap();
            let first = bus_in(root.path(), "first");
            let second = bus_in(root.path(), "second");
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    barrier.wait();
                    dispatch(&first, "new team as @worker", "unused").unwrap()
                });
                let second = scope.spawn(|| {
                    barrier.wait();
                    dispatch(&second, "new team as @worker", "unused").unwrap()
                });
                assert!(first.join().unwrap().contains("hub team as @worker"));
                assert!(second.join().unwrap().contains("hub team as @worker"));
            });
            assert_eq!(
                first.connection(MAIN_PEER_ID, "team").unwrap().hub_name(),
                "team"
            );
            assert_eq!(
                second.connection(MAIN_PEER_ID, "team").unwrap().hub_name(),
                "team"
            );
            let meta = first
                .connection(MAIN_PEER_ID, "team")
                .unwrap()
                .hub_meta()
                .unwrap();
            assert_eq!(meta.members.len(), 2);
            for session_id in ["first", "second"] {
                assert!(meta.members.iter().any(|member| {
                    member.session_id.as_deref() == Some(session_id) && member.is_live()
                }));
            }
            assert_ne!(meta.members[0].handle, meta.members[1].handle);
        }
    }

    /// Purpose: Check that create-or-join does not hide creation or join errors.
    /// Input: A blocked hub path, an archived hub, and an invalid handle.
    /// Output: Each command reports its error and leaves the session in its private hub.
    #[test]
    fn new_preserves_creation_and_join_errors() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        std::fs::write(root.path().join("blocked"), b"not a directory").unwrap();
        let error = store::Hub::create(root.path(), "blocked")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(
            dispatch(&bus, "new blocked", "worker")
                .unwrap_err()
                .to_string(),
            error
        );
        let hub = store::Hub::create(root.path(), "team").unwrap();
        let error = dispatch(&bus, "new team as @bad/handle", "worker")
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid handle"), "{error}");
        hub.update_meta(|meta| meta.archived = true).unwrap();
        let error = dispatch(&bus, "create team", "worker")
            .unwrap_err()
            .to_string();
        assert!(error.contains("archived"), "{error}");
        assert!(bus.is_session_hub());
        assert!(hub.meta().unwrap().members.is_empty());
    }

    #[test]
    fn fork_inherits_membership_and_resume_rejoins() {
        let root = tempfile::tempdir().unwrap();
        let parent = bus_in(root.path(), "parent");
        assert_eq!(
            inherit_membership_in(root.path(), "parent", "child").unwrap(),
            None
        );
        dispatch(&parent, "new api", "backend").unwrap();

        let inherited = inherit_membership_in(root.path(), "parent", "child").unwrap();
        assert_eq!(inherited, Some(("api".into(), "backend-fork".into())));

        let child = connect_in(root.path().to_path_buf(), "child").unwrap();
        child.register(MAIN_PEER_ID, "main", None);
        assert_eq!(
            child.connection(MAIN_PEER_ID, "api").unwrap().hub_name(),
            "api"
        );
        assert_eq!(
            child
                .connection(MAIN_PEER_ID, "api")
                .unwrap()
                .view(MAIN_PEER_ID)
                .unwrap()
                .handle,
            "backend-fork"
        );

        let resumed = connect_in(root.path().to_path_buf(), "parent").unwrap();
        resumed.register(MAIN_PEER_ID, "main", None);
        assert_eq!(
            resumed
                .connection(MAIN_PEER_ID, "api")
                .unwrap()
                .view(MAIN_PEER_ID)
                .unwrap()
                .handle,
            "backend"
        );

        let stranger = connect_in(root.path().to_path_buf(), "other").unwrap();
        assert!(stranger.is_session_hub());
    }

    #[test]
    fn resume_and_fork_ignore_a_legacy_destination() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = bus_in(root.path(), "parent");
        dispatch(&parent, "new alpha", "ada")?;
        dispatch(&parent, "new beta", "ada")?;
        let path = parent.hub().dir().join("hub.json");
        let mut old = serde_json::to_value(parent.hub_meta()?)?;
        old["selected_hub"] = "beta".into();
        std::fs::write(path, serde_json::to_vec(&old)?)?;
        inherit_membership_in(root.path(), "parent", "child")?;
        for id in ["parent", "child"] {
            let bus = connect_in(root.path().into(), id)?;
            assert_eq!(bus.memberships(), ["alpha", "beta"]);
            assert!(dispatch(&bus, "post #general hello", "ada").is_err());
            assert!(dispatch(&bus, "use beta", "ada").is_err());
            assert!(
                serde_json::to_value(bus.hub_meta()?)?
                    .get("selected_hub")
                    .is_none()
            );
        }
        Ok(())
    }

    /// Purpose: Verify that the person and agent both post to the private hub.
    /// Input: A fork that inherited a shared project.
    /// Output: Only the child's private hub has the note.
    #[test]
    fn fork_keeps_private_posts_out_of_shared_projects() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = bus_in(root.path(), "parent");
        dispatch(&parent, "new project", "ada")?;
        let project = parent.connection(MAIN_PEER_ID, "project")?.hub();

        inherit_membership_in(root.path(), "parent", "child")?;
        let child = connect_in(root.path().into(), "child")?;
        child.register(MAIN_PEER_ID, "main", None);
        assert_eq!(child.memberships(), ["project"]);
        dispatch(&child, "post @work #general private note", "ada")?;
        assert!(!project.has_messages());
        assert_eq!(child.hub().messages("#general", 0)?[0].text, "private note");
        assert!(child.connection(MAIN_PEER_ID, "@work")?.is_session_hub());
        Ok(())
    }

    #[test]
    fn fork_stays_private_if_the_project_is_archived_before_load() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = bus_in(root.path(), "parent");
        dispatch(&parent, "new project", "ada")?;
        dispatch(&parent, "new second", "ada")?;
        inherit_membership_in(root.path(), "parent", "child")?;
        dispatch(&parent, "archive second", "ada")?;

        let child = connect_in(root.path().into(), "child")?;
        assert_eq!(child.memberships(), ["project"]);
        assert!(child.is_session_hub());
        Ok(())
    }

    #[test]
    fn fork_does_not_replace_the_assistants_hub_with_a_shared_project() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = bus_in(root.path(), "parent");
        dispatch(&parent, "new project", "ada")?;
        let team = store::Hub::assistants(root.path(), "parent")?;
        team.update_meta(|meta| reserve_member(meta, "ada", "main", "parent"))?;
        parent.add_membership("assistants", None, "ada")?;

        inherit_membership_in(root.path(), "parent", "child")?;
        let child = connect_in(root.path().into(), "child")?;
        assert_eq!(child.memberships(), ["project"]);
        assert!(child.is_session_hub());
        Ok(())
    }

    #[test]
    fn root_exit_ends_presence_and_resume_restores_membership() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "root");
        dispatch(&bus, "new team", "worker").unwrap();
        let hub = bus.connection(MAIN_PEER_ID, "team").unwrap().hub();
        let joined_ms = hub.meta().unwrap().member("worker").unwrap().joined_ms;
        let presence = track_presence(bus.clone());
        drop(presence);
        assert!(!hub.meta().unwrap().member("worker").unwrap().is_live());
        let other = bus_in(root.path(), "other");
        dispatch(&other, "join team", "other").unwrap();
        assert!(
            other
                .connection(MAIN_PEER_ID, "team")
                .unwrap()
                .send(MAIN_PEER_ID, "@worker", "no actor", None, &[])
                .into_result()
                .is_err()
        );
        let resumed = connect_in(root.path().to_path_buf(), "root").unwrap();
        resumed.register(MAIN_PEER_ID, "main", None);
        assert_eq!(
            resumed.connection(MAIN_PEER_ID, "team").unwrap().hub_name(),
            "team"
        );
        assert_eq!(
            resumed
                .connection(MAIN_PEER_ID, "team")
                .unwrap()
                .view(MAIN_PEER_ID)
                .unwrap()
                .handle,
            "worker"
        );
        let meta = hub.meta().unwrap();
        assert!(meta.member("worker").unwrap().is_live());
        assert_eq!(meta.member("worker").unwrap().joined_ms, joined_ms);
    }

    #[tokio::test]
    async fn cancelled_root_task_disconnects_its_hub_presence() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "root");
        dispatch(&bus, "new team", "worker").unwrap();
        let hub = bus.connection(MAIN_PEER_ID, "team").unwrap().hub();
        let presence = track_presence(bus);
        let actor = tokio::spawn(async move {
            let _presence = presence;
            std::future::pending::<()>().await;
        });
        actor.abort();
        assert!(actor.await.unwrap_err().is_cancelled());
        assert!(!hub.meta().unwrap().member("worker").unwrap().is_live());
        assert_eq!(store::memberships(root.path(), "root").unwrap().len(), 1);
    }

    #[test]
    fn fork_handles_stay_addressable_at_the_length_limit() {
        let root = tempfile::tempdir().unwrap();
        let parent = bus_in(root.path(), "parent");
        parent
            .join("team", Some(&"p".repeat(64)), "unused", true)
            .unwrap();
        for id in ["first-child", "second-child"] {
            let (_, handle) = inherit_membership_in(root.path(), "parent", id)
                .unwrap()
                .unwrap();
            assert_eq!(store::normalize_handle(&handle), Some(handle.clone()));
            let child = connect_in(root.path().to_path_buf(), id).unwrap();
            child.register(MAIN_PEER_ID, "main", None);
            parent
                .send(MAIN_PEER_ID, &handle, id, None, &[])
                .into_result()
                .unwrap();
            assert_eq!(
                child
                    .connection(MAIN_PEER_ID, "team")
                    .unwrap()
                    .inbox(MAIN_PEER_ID)
                    .unwrap()[0]
                    .text,
                id
            );
        }
    }

    /// Purpose: Check that project memberships do not change the default feed.
    /// Input: A private note and up to two projects with shared notes.
    /// Output: Only an explicit project name selects a shared feed.
    #[test]
    fn default_feed_stays_private_after_project_joins() -> Result<()> {
        let root = tempfile::tempdir()?;
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "post @work #general private note", "x")?;
        let private = dispatch(&bus, "open @work", "x")?;
        assert!(private.contains("private note"));
        for project in [None, Some("api"), Some("web")] {
            if let Some(name) = project {
                dispatch(&bus, &format!("new {name}"), "x")?;
                dispatch(&bus, &format!("post {name} #general shared note"), "x")?;
            }
            assert_eq!(run_command(&bus, "", "x").markdown, private);
            assert_eq!(dispatch(&bus, "open", "x")?, private);
            assert!(dispatch(&bus, "open #general", "x")?.contains("private note"));
        }
        assert!(dispatch(&bus, "open api", "x")?.contains("shared note"));
        Ok(())
    }

    #[test]
    fn open_feed_and_post_with_image() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new team", "lead").unwrap();
        assert!(
            dispatch(&bus, "open", "x")
                .unwrap()
                .contains("No messages yet")
        );
        let png = root.path().join("ui.png");
        std::fs::write(&png, b"png").unwrap();
        let post = format!("post team #general look at this --image {}", png.display());
        dispatch(&bus, &post, "x").unwrap();
        let feed = dispatch(&bus, "open team #general", "x").unwrap();
        assert!(feed.contains("in #general"), "{feed}");
        assert!(feed.contains("· 1 image"), "{feed}");
        assert!(feed.contains("look at this"), "{feed}");
        assert!(dispatch(&bus, "open #nope", "x").is_err());
        let other = dispatch(&bus, "open #general team", "x").unwrap();
        assert_eq!(other, feed, "the channel can precede the hub name");
        assert!(dispatch(&bus, "open nope", "x").is_err());
        let list = list(root.path(), false).unwrap();
        assert!(list.contains("[team](</hub open team>)"), "{list}");
        assert!(dispatch(&bus, "post team #general hi --image", "x").is_err());
    }

    #[test]
    fn status_label_counts_unread() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(status_label(&statuses_in(root.path(), "s1")), None);
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new api", "backend").unwrap();
        assert_eq!(
            status_label(&statuses_in(root.path(), "s1")).as_deref(),
            Some("hub api \u{b7} @backend")
        );
        dispatch(&bus, "post api #general hello", "x").unwrap();
        assert_eq!(
            status_label(&statuses_in(root.path(), "s1")).as_deref(),
            Some("hub api \u{b7} @backend \u{b7} 1 unread")
        );
    }

    #[test]
    fn status_label_shows_the_session_hub_once_it_has_messages() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        assert_eq!(status_label(&statuses_in(root.path(), "s1")), None);
        dispatch(&bus, "post #general hi", "x").unwrap();
        assert_eq!(
            status_label(&statuses_in(root.path(), "s1")).as_deref(),
            Some("hub \u{b7} private")
        );
        bus.send(MAIN_PEER_ID, "#general", "status", None, &[])
            .into_result()
            .unwrap();
        assert_eq!(
            status_label(&statuses_in(root.path(), "s1")).as_deref(),
            Some("hub \u{b7} private \u{b7} 1 unread")
        );
        assert_eq!(status_label(&statuses_in(root.path(), "s2")), None);
    }

    #[test]
    fn person_mentions_list_unread_dms_and_mentions_of_the_person() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new api", "backend").unwrap();
        let api = bus.connection(MAIN_PEER_ID, "api").unwrap();
        let hub = api.hub();
        xai_grok_tools::implementations::grok_build::agent_hub::post_as_person(
            &hub,
            "me",
            "#general",
            "hello all",
            &[],
        )
        .unwrap();
        assert!(person_mentions(&hub, "me").unwrap().is_empty());
        api.send(MAIN_PEER_ID, "#general", "@me please review", None, &[])
            .into_result()
            .unwrap();
        api.send(MAIN_PEER_ID, "#general", "no ask here", None, &[])
            .into_result()
            .unwrap();
        api.send(MAIN_PEER_ID, "@me", "a direct note", None, &[])
            .into_result()
            .unwrap();
        let mentions = person_mentions(&hub, "me").unwrap();
        let texts: Vec<&str> = mentions.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["@me please review", "a direct note"]);
        assert_eq!(mentions[0].place, "#general");
        assert_eq!(mentions[1].place, "DM");
        assert_eq!(mentions[0].from, "backend");
        assert_eq!(
            with_counts("hub api".into(), 3, 2),
            "hub api \u{b7} 3 unread \u{b7} 2 @you"
        );
    }

    #[test]
    fn unread_count_reads_from_byte_offsets_and_legacy_counts() {
        use xai_grok_tools::implementations::grok_build::agent_hub::{mark_read, mark_read_at};
        let root = tempfile::tempdir().unwrap();
        let hub = store::Hub::create(root.path(), "api").unwrap();
        for text in ["a", "b", "c"] {
            xai_grok_tools::implementations::grok_build::agent_hub::post_as_person(
                &hub,
                "me",
                "#general",
                text,
                &[],
            )
            .unwrap();
        }
        // A cursor from before byte offsets has only a count.
        mark_read(&hub, "other", "#general", 1).unwrap();
        assert_eq!(hub.cursors("other").unwrap().read_offset("#general"), None);
        assert_eq!(unread_count(&hub, "other").unwrap(), 2);

        let offset = hub
            .messages_from_offset("#general", 0, None, Some(2))
            .unwrap()
            .next_byte_offset;
        mark_read_at(&hub, "other", "#general", 2, offset).unwrap();
        assert_eq!(
            hub.cursors("other").unwrap().read_offset("#general"),
            offset
        );
        assert_eq!(unread_count(&hub, "other").unwrap(), 1);
        // An offset for another count is not used.
        let mut cursors = hub.cursors("other").unwrap();
        cursors.read.insert("#general".to_string(), 1);
        hub.save_cursors("other", &cursors).unwrap();
        assert_eq!(unread_count(&hub, "other").unwrap(), 2);
    }

    #[test]
    fn here_command_toggles_person_alerts() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new team", "lead").unwrap();
        let team = bus.connection(MAIN_PEER_ID, "team").unwrap();
        assert!(
            dispatch(&bus, "here team", "x")
                .unwrap()
                .contains("wake only")
        );
        assert!(
            dispatch(&bus, "here team off", "x")
                .unwrap()
                .contains("wake only")
        );
        assert!(!team.hub_meta().unwrap().person_posts_alert_all);
        dispatch(&bus, "post team #general no mention", "x").unwrap();
        assert!(team.inbox(MAIN_PEER_ID).unwrap().is_empty());
        dispatch(&bus, "here team on", "x").unwrap();
        dispatch(&bus, "post team #general now everyone", "x").unwrap();
        assert_eq!(team.inbox(MAIN_PEER_ID).unwrap().len(), 1);
        assert!(dispatch(&bus, "here team maybe", "x").is_err());
    }

    #[test]
    fn pin_unpin_and_pins_commands() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new team", "lead").unwrap();
        let team = bus.connection(MAIN_PEER_ID, "team").unwrap();
        dispatch(&bus, "channel team #api contracts", "x").unwrap();
        let hub = team.hub();
        let person = store::person_handle();
        let api = xai_grok_tools::implementations::grok_build::agent_hub::post_as_person(
            &hub,
            &person,
            "#api",
            "use REST",
            &[],
        )
        .unwrap();
        let general = xai_grok_tools::implementations::grok_build::agent_hub::post_as_person(
            &hub,
            &person,
            "#general",
            "hello",
            &[],
        )
        .unwrap();
        team.inbox(MAIN_PEER_ID).unwrap();

        assert!(
            dispatch(&bus, "pins team #api", "x")
                .unwrap()
                .contains("No pinned messages")
        );
        let out = dispatch(&bus, &format!("pin team #api {api}"), "x").unwrap();
        assert_eq!(out, format!("Pinned `{api}` in **#api**."));
        let out = dispatch(&bus, &format!("pin team api {api}"), "x").unwrap();
        assert!(out.contains("already pinned"), "{out}");
        let out = dispatch(&bus, "pins team #api", "x").unwrap();
        assert!(out.contains(&format!("`{api}`")), "{out}");
        assert!(out.contains("use REST"), "{out}");
        let out = dispatch(&bus, "status", "x").unwrap();
        assert!(
            out.contains("**#api** · 1 message, 1 unread, 1 pin"),
            "{out}"
        );
        let feed = dispatch(&bus, "open team #api", "x").unwrap();
        assert!(feed.contains(&format!("`{api}` · 📌")), "{feed}");
        assert!(
            team.inbox(MAIN_PEER_ID).unwrap().is_empty(),
            "a pin wakes nobody"
        );

        for (args, expected) in [
            (format!("pin team #api {general}"), "not a message in #api"),
            ("pin team #api nope".to_string(), "not a message"),
            (format!("pin team @lead {api}"), "#channels only"),
            ("pins team @lead".to_string(), "#channels only"),
            (format!("pin team #nope {api}"), "unknown channel"),
            ("pin team #api".to_string(), "Usage"),
        ] {
            let error = dispatch(&bus, &args, "x").unwrap_err().to_string();
            assert!(error.contains(expected), "{args}: {error}");
        }

        let out = dispatch(&bus, &format!("unpin team #api {general}"), "x").unwrap();
        assert!(out.contains("not pinned"), "{out}");
        let out = dispatch(&bus, &format!("unpin team #api {api}"), "x").unwrap();
        assert_eq!(out, format!("Unpinned `{api}` in **#api**."));

        dispatch(&bus, &format!("pin team #api {api}"), "x").unwrap();
        hub.update_meta(|meta| meta.archived = true).unwrap();
        for args in [
            format!("pin team #general {general}"),
            format!("unpin team #api {api}"),
        ] {
            let error = dispatch(&bus, &args, "x").unwrap_err().to_string();
            assert!(error.contains("archived"), "{args}: {error}");
        }
        assert!(
            dispatch(&bus, "pins team #api", "x")
                .unwrap()
                .contains("use REST")
        );
    }

    #[test]
    fn disconnected_fork_keeps_its_handle_and_root() {
        let root = tempfile::tempdir().unwrap();
        let parent = bus_in(root.path(), "parent");
        dispatch(&parent, "new alpha", "ada").unwrap();
        inherit_membership_in(root.path(), "parent", "first").unwrap();
        let first = connect_in(root.path().into(), "first").unwrap();
        dispatch(&parent, "root alpha @ada-fork", "ada").unwrap();
        first.disconnect().unwrap();
        let (_, second) = inherit_membership_in(root.path(), "parent", "second")
            .unwrap()
            .unwrap();
        assert_eq!(second, "ada-fork-2");
        let meta = parent
            .connection(MAIN_PEER_ID, "alpha")
            .unwrap()
            .hub_meta()
            .unwrap();
        assert_eq!(meta.root_session_id.as_deref(), Some("first"));
        assert_eq!(
            meta.member("ada-fork").unwrap().session_id.as_deref(),
            Some("first")
        );
    }

    #[test]
    fn posts_and_notices_track_independent_memberships() -> Result<()> {
        let root = tempfile::tempdir()?;
        let bus = bus_in(root.path(), "owner");
        dispatch(&bus, "new alpha", "ada")?;
        dispatch(&bus, "new beta", "ben")?;
        dispatch(&bus, "post alpha #general one", "ada")?;
        dispatch(&bus, "open beta", "ada")?;
        dispatch(&bus, "post alpha #general two", "ada")?;
        dispatch(&bus, "post beta #general three", "ada")?;
        assert!(dispatch(&bus, "post #general ambiguous", "ada").is_err());
        assert!(dispatch(&bus, "post ghost #general hi", "ada").is_err());
        assert!(dispatch(&bus, "leave", "ada").is_err());
        let statuses = statuses_in(root.path(), "owner");
        assert_eq!(status_label(&statuses).unwrap(), "2 hubs · 3 unread");
        assert_eq!(statuses[0].unread, 2);
        assert_eq!(statuses[1].unread, 1);
        let notice = run_command(&bus, "leave alpha", "ada")
            .agent_notice
            .unwrap();
        assert!(notice.contains("left hub alpha."));
        bus.disconnect()?;
        let resumed = connect_in(root.path().into(), "owner")?;
        assert_eq!(resumed.memberships(), ["beta"]);
        Ok(())
    }

    #[test]
    fn multiple_hubs_keep_workers_private_and_route_replies() {
        let root = tempfile::tempdir().unwrap();
        let session = bus_in(root.path(), "root");
        session.register("first", "tester", None);
        dispatch(&session, "new project-one", "ada").unwrap();
        let first = session.connection(MAIN_PEER_ID, "project-one").unwrap();
        let message = first
            .send(MAIN_PEER_ID, "#general", "one", None, &[])
            .into_result()
            .unwrap();
        dispatch(&session, "new project-two", "engineer").unwrap();
        session.register("later", "reviewer", None);
        assert_eq!(session.hub_meta().unwrap().members.len(), 3);
        for name in ["project-one", "project-two"] {
            let hub = store::Hub::open(root.path(), name).unwrap();
            let meta = hub.meta().unwrap();
            assert_eq!(meta.root_session_id.as_deref(), Some("root"));
            assert_eq!(meta.members.len(), 1);
            assert!(session.connection("first", name).is_err());
        }
        let (reply, to) = session.reply_destination(MAIN_PEER_ID, &message).unwrap();
        assert_eq!(reply.hub_name(), "project-one");
        assert_eq!(to, "#general");
        session.turn_started(MAIN_PEER_ID, Some("private prompt"));
        assert!(first.hub().presence("ada").unwrap().task.is_none());
        session.disconnect().unwrap();
        let resumed = connect_in(root.path().into(), "root").unwrap();
        assert_eq!(resumed.memberships(), ["project-one", "project-two"]);
        inherit_membership_in(root.path(), "root", "fork").unwrap();
        assert_eq!(store::memberships(root.path(), "fork").unwrap().len(), 2);
        let fork = connect_in(root.path().into(), "fork").unwrap();
        assert_eq!(fork.memberships(), ["project-one", "project-two"]);
        dispatch(&resumed, "leave project-one", "ada").unwrap();
        assert_eq!(
            first.hub_meta().unwrap().root_session_id.as_deref(),
            Some("fork")
        );
        assert_eq!(resumed.memberships(), ["project-two"]);
    }

    #[test]
    fn person_post_reaches_agent_inbox() {
        let root = tempfile::tempdir().unwrap();
        let bus = bus_in(root.path(), "s1");
        dispatch(&bus, "new team", "lead").unwrap();
        let out = dispatch(&bus, "post team #general @lead please review", "x").unwrap();
        assert!(out.contains("(person)"), "{out}");
        let inbox = bus
            .connection(MAIN_PEER_ID, "team")
            .unwrap()
            .inbox(MAIN_PEER_ID)
            .unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].text, "@lead please review");
    }
}
