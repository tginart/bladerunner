//! Mid-turn interjection concern for `SessionActor` (buffer type, formatting,
//! broadcast, drain). Also hosts `inject_synthetic_user_message`, the shared
//! synthetic-user-message injector the permission-panel followup path reuses.

use super::*;
use crate::session::hub::{HUB_DELIVERY_META_KEY, format_hub_interjection};
use crate::session::prompt_parser::ParsedPrompt;
use xai_grok_tools::implementations::grok_build::agent_hub::{parse_delivery, wrap_delivery};

// Buffer, entry type, and formatting live in the shared
// xai-interjection-core crate so the server-side agent loop can adopt the
// same semantics. The shell keeps arrival (ACP ext methods), persistence,
// and pager echo.
//
// Re-exported for `acp_session.rs` which does `pub(crate) use interjection::*;`
// so retained code and co-located tests keep resolving by `acp_session::` path.
#[allow(unused_imports)]
pub(crate) use xai_interjection_core::{InterjectionBuffer, drain_formatted, format_interjection};

/// Shell instantiation of the shared entry type: images are ACP content.
pub(crate) type PendingInterjection = xai_interjection_core::PendingInterjection<acp::ImageContent>;

/// Prompt-id prefix for interjections that missed their turn and were
/// converted into standalone prompt turns (arrived while idle, or after the
/// running turn's final drain). The prefix keeps the turn's user echo
/// persist-only: every pane already rendered the text from the
/// `x.ai/session/interjection` broadcast, so a live echo would duplicate it.
pub(crate) const INTERJECT_FALLBACK_PROMPT_PREFIX: &str = "interject-fallback-";

pub(super) enum MessageSource {
    PermissionFollowup,
    Interjection,
    Hub,
}

pub(crate) fn is_interject_fallback(prompt_id: &str) -> bool {
    prompt_id.starts_with(INTERJECT_FALLBACK_PROMPT_PREFIX)
}

impl SessionActor {
    /// Purpose: Format a queued hub delivery before the user prompt parser runs.
    /// Input: The prompt ID, delivery text and optional images from the queue.
    /// Output: A hub message or None for an ordinary prompt.
    /// Note: Hub handles must not expand into file references or skills.
    pub(super) fn queued_hub_prompt(
        &self,
        prompt_id: &str,
        blocks: &[acp::ContentBlock],
    ) -> Option<ParsedPrompt> {
        let [acp::ContentBlock::Text(delivery), attachments @ ..] = blocks else {
            return None;
        };
        if !is_interject_fallback(prompt_id) {
            return None;
        }
        parse_delivery(&delivery.text)?;
        let mut images = Vec::new();
        for attachment in attachments {
            let acp::ContentBlock::Image(image) = attachment else {
                return None;
            };
            images.push(image.clone());
        }
        Some(ParsedPrompt {
            query: wrap_delivery(&delivery.text),
            context: String::new(),
            skill_information: String::new(),
            images,
            is_cursor: self.is_cursor_harness(),
        })
    }

    /// Convert a stranded interjection into a queued prompt turn.
    ///
    /// An interjection is only merged into a *running* turn
    /// (`drain_pending_interjections`); one that arrives while the session is
    /// idle — or lands after the running turn's final drain — would otherwise
    /// sit in `pending_interjections` forever and the user's message would be
    /// silently lost (the pager already rendered it and said "Interjection
    /// sent"). Queue it as its own prompt turn instead; the caller kicks
    /// `maybe_start_running_task`.
    ///
    /// `front` puts the converted turn ahead of already-queued prompts —
    /// send-now semantics: the user asked for "now", queued rows asked for
    /// "later". Front placement is re-validated under the state lock: the
    /// caller's "no turn running" check is unlocked, so a concurrent
    /// promotion (MCP-init release, plan-approval resume) may have pinned a
    /// running prompt at the front in the meantime — displacing it would
    /// desync `handle_completion`'s front pop. In that case the item lands
    /// right behind the running front.
    pub(super) async fn queue_interjection_fallback_prompt(
        &self,
        text: String,
        images: Vec<acp::ImageContent>,
        front: bool,
    ) {
        let prompt_id = format!("{INTERJECT_FALLBACK_PROMPT_PREFIX}{}", uuid::Uuid::now_v7());
        let mut prompt_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(text))];
        prompt_blocks.extend(images.into_iter().map(acp::ContentBlock::Image));
        // Respect an active plan mode: the interjection was aimed at a turn
        // that ran under it, so its fallback turn must not escape the gate.
        let prompt_mode = if self.plan_mode.lock().is_active() {
            crate::session::plan_mode::PromptMode::Plan
        } else {
            crate::session::plan_mode::PromptMode::Agent
        };
        let (respond_to, _) = tokio::sync::oneshot::channel();
        // User message (skips queue_input); invalidate in-flight recap now.
        self.invalidate_side_calls_for_new_prompt();
        let item = InputItem {
            prompt_id,
            prompt_blocks,
            prompt_mode,
            trace_gcs_config: None,
            artifact_tracker: None,
            client_identifier: None,
            screen_mode: None,
            verbatim: false,
            json_schema: None,
            origin: super::super::PromptOrigin::User,
            task_wake_fallback: None,
            tool_overrides_update: None,
            respond_to,
            persist_ack: None,
            parsed_prompt_tx: None,
            queue_meta: None,
            // Send-now semantics (see doc): a later real send-now must not
            // leapfrog this fallback in `queue_input`'s FIFO scan.
            send_now: front,
        };
        let mut state = self.state.lock().await;
        if front {
            // Never displace a running front (see doc): insert after it when
            // the front row is the in-flight turn's own item.
            let insert_at = usize::from(matches!(
                (state.pending_inputs.front(), state.running_prompt_id()),
                (Some(front_item), Some(running)) if front_item.prompt_id == running
            ));
            state.pending_inputs.insert(insert_at, item);
        } else {
            state.pending_inputs.push_back(item);
        }
        tracing::info!("Converted stranded interjection into a queued prompt turn");
    }

    /// Convert interjections that missed their turn's final drain into queued
    /// prompt turns, front of the queue in original order. Returns the count.
    pub(super) async fn flush_stranded_interjections(&self) -> usize {
        let stranded = self.pending_interjections.drain_all();
        let count = stranded.len();
        // Reversed push_fronts keep entry 0 front-most.
        for entry in stranded.into_iter().rev() {
            self.queue_interjection_fallback_prompt(entry.text, entry.attachments, true)
                .await;
        }
        count
    }
    /// Normalize interjection images for injection (shared pipeline above);
    /// notices append to `wrapped` (TEXT side only). Returns the images to
    /// attach structurally. Sessions whose template rejects inline images
    /// instead transcribe normalized survivors into the text via the existing
    /// describe pipeline, or drop them with a notice.
    async fn prepare_interjection_images(
        &self,
        wrapped: &mut String,
        images: Vec<acp::ImageContent>,
    ) -> Vec<acp::ImageContent> {
        if images.is_empty() {
            return images;
        }
        let is_cursor = self.is_cursor_harness();
        let images = self
            .normalize_images_with_notices(wrapped, images, is_cursor)
            .await;
        if !is_cursor {
            if !images.is_empty() {
                let persisted =
                    crate::session::persistence::ensure_owner_only_session_dir(self.history_info())
                        .and_then(|session_dir| {
                            crate::session::image_describe::persist_and_prepend_image_files(
                                &session_dir,
                                &images,
                                wrapped,
                            )
                        });
                match persisted {
                    Ok(text) => *wrapped = text,
                    Err(error) => {
                        tracing::warn!(?error, "interjection images could not be persisted")
                    }
                }
            }
            return images;
        }
        if !images.is_empty() {
            match self.transcribe_user_images(wrapped.clone(), &images).await {
                Ok(new_text) => *wrapped = new_text,
                Err(e) => {
                    tracing::warn!(?e, "interjection image processing failed; dropping images");
                    wrapped.push_str(
                        "\n\n[This session could not process the attached images and dropped them.]",
                    );
                }
            }
        }
        Vec::new()
    }

    /// Broadcast a mid-turn interjection to every attached client.
    /// The originator uses `id` to claim its optimistic prompt block; other
    /// clients render the notification normally.
    pub(super) fn broadcast_interjection(&self, text: &str, id: Option<&str>) {
        let mut payload = serde_json::json!({
            "sessionId": self.session_info.id.0.as_ref(),
            "text": text,
        });
        if let Some(id) = id {
            payload["interjectionId"] = serde_json::json!(id);
        }
        if let Ok(params) = serde_json::value::to_raw_value(&payload) {
            self.notifications
                .gateway
                .forward_fire_and_forget(acp::ExtNotification::new(
                    "x.ai/session/interjection",
                    params.into(),
                ));
        }
    }

    /// Purpose: Save the display text and add the model message to the conversation.
    /// Input: The text, model item, source and any images.
    /// Output: The session log and chat state contain the message.
    /// Note: The pager already has the interjections and hub cards.
    pub(super) async fn inject_synthetic_user_message(
        &self,
        text: &str,
        item: ConversationItem,
        source: MessageSource,
        images: &[acp::ImageContent],
    ) {
        let model_id = self.current_model_id().await;
        let mut meta = serde_json::Map::new();
        meta.insert("modelId".into(), serde_json::json!(model_id));
        if matches!(source, MessageSource::Hub) {
            meta.insert(HUB_DELIVERY_META_KEY.into(), true.into());
        }
        let user_chunk_meta = Some(meta);

        // Persist to updates.jsonl: one UserMessageChunk per content block
        // (text first, then any images — Image chunks already round-trip).
        let mut content_blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
            text.to_string(),
        ))];
        content_blocks.extend(images.iter().cloned().map(acp::ContentBlock::Image));
        let notification_meta = self.build_notification_meta();
        for content_block in content_blocks {
            let update = acp::SessionUpdate::UserMessageChunk(
                acp::ContentChunk::new(content_block).meta(user_chunk_meta.clone()),
            );
            let _ = self
                .notifications
                .persistence_tx
                .send(PersistenceMsg::Update(SessionUpdate::Acp(Box::new(
                    acp::SessionNotification::new(self.session_info.id.clone(), update)
                        .meta(notification_meta.clone().as_object().cloned()),
                ))));
        }

        // Notify pager (skipped for interjections — pager has local block).
        if matches!(source, MessageSource::PermissionFollowup) {
            self.send_update(
                acp::SessionUpdate::UserMessageChunk(
                    acp::ContentChunk::new(acp::ContentBlock::Text(acp::TextContent::new(
                        text.to_string(),
                    )))
                    .meta(user_chunk_meta),
                ),
                None,
            )
            .await;
        }

        // Add to conversation context
        self.chat_state_handle.push_user_message(item);
    }

    /// Expand skill slash references in interjection text into the
    ///
    /// Interjections bypass turn-start slash resolution
    /// (`slash_commands::resolve`), so without this a queued `/skill` row
    /// force-sent mid-turn — or a typed `/skill` interjection — reaches the
    /// model as a bare, unexpanded slash command. Returns `None` when the
    /// conversation as a standalone synthetic user message
    /// text references no known skill.
    async fn interjection_skill_information(&self, text: &str) -> Option<String> {
        // Mirror turn-start gating (`parse_slash_prefix`): only a leading
        // slash invokes skills — "don't run /commit yet" is steering text,
        // not an invocation.
        if !text.trim_start().starts_with('/') {
            return None;
        }
        let slash_skills = self.slash_skills_for_resolve().await;
        // Availability without `command_availability()`'s goal-reconciliation
        // side effects — this runs mid-turn inside the drain.
        let tool_names = self.registered_tool_names().await;
        let has_workflow_runs = !self.workflow_tracker().await.lock().list().is_empty();
        let availability = self.build_command_availability(&tool_names, has_workflow_runs);
        let parsed = slash_commands::parse_skill_references(text, &slash_skills, availability)?;
        // Deliberately lighter telemetry than turn start: no `skill.activated`
        // span, `PluginUsed`, or `active_skill` stamp — those attribute the
        // turn, which this skill did not start. `SkillDispatched` still
        // carries `plugin_source`, so dispatch counts stay complete.
        for sk in &parsed {
            xai_grok_telemetry::session_ctx::log_event(
                xai_grok_telemetry::events::SlashCommandUsed {
                    command: sk.name.clone(),
                    args_provided: !sk.args.is_empty(),
                },
            );
            xai_grok_telemetry::session_ctx::log_event(
                xai_grok_telemetry::events::SkillDispatched {
                    skill_name: sk.name.clone(),
                    plugin_source: sk.plugin_name.clone(),
                    trigger: xai_grok_telemetry::events::SkillTrigger::SlashCommand,
                },
            );
        }
        slash_commands::build_skill_information_for_refs(
            &parsed,
            &slash_skills,
            &self.session_id_string(),
        )
        .await
    }

    /// Drain all pending interjections, wrap them, and inject each into the
    /// ([`ConversationItem::interjection`], tagged
    /// `SyntheticReason::Interjection`) — never appended to tool results, so
    /// compaction, replay, and analytics see the user's steering text as its
    /// own user turn.
    ///
    /// Returns `true` if any interjections were drained (caller may want to
    /// `continue` the turn loop so the model sees them on the next iteration).
    pub(super) async fn drain_pending_interjections(&self) -> bool {
        // TTSR-lite: after a mid-stream rule hit cancelled the turn, inject
        // the rule body once so the next model step can course-correct.
        let mut drained_any = false;
        if let Ok(mut slot) = self.tool_context.ttsr_pending_injection.lock()
            && let Some(injection) = slot.take()
        {
            self.push_system_reminder(&injection);
            drained_any = true;
            tracing::info!("ttsr-lite: injected stream-rule reminder after cancel");
        }
        // Manual drain (not `drain_formatted`): skill parsing needs the raw
        // text — parsed post-wrap, the envelope's closing `</user_query>` tag
        // would pollute the trailing skill's args.
        let entries = self.pending_interjections.drain_all();
        if entries.is_empty() {
            return drained_any;
        }
        drained_any = true;

        for PendingInterjection { text, attachments } in entries {
            // Sanitizer drops `[Image #N: <path>]` → `[Image #N]` before the
            // text reaches the model, covering legacy-client raw text AND the
            // queue-interject harvest. Wrapping and truncation stay in the
            // shared crate (`format_interjection`).
            let sanitized =
                crate::session::placeholder_images::strip_paths_from_image_placeholders(text);
            // Active goals bypass turn-start slash resolution. Expand the task
            // only for the model so a resume still shows the short command.
            let (mut wrapped, display, skill_information, source) =
                if let Some(task) = slash_commands::subtask_args(&sanitized) {
                    let instruction = slash_commands::subtask_instruction(task);
                    (
                        format_interjection(instruction),
                        Some(format_interjection(sanitized)),
                        None,
                        MessageSource::Interjection,
                    )
                } else if parse_delivery(&sanitized).is_some() {
                    let wrapped = format_hub_interjection(sanitized.clone());
                    // Preserve the raw delivery so a resume shows its hub card.
                    (wrapped, Some(sanitized), None, MessageSource::Hub)
                } else {
                    let skills = self.interjection_skill_information(&sanitized).await;
                    (
                        format_interjection(sanitized),
                        None,
                        skills,
                        MessageSource::Interjection,
                    )
                };
            let images = self
                .prepare_interjection_images(&mut wrapped, attachments)
                .await;
            // Model-visible text: <skill_information> follows the wrapped
            // <user_query> — same order as turn-start prompt assembly, and
            // appended after the image pipeline so the template-specific
            // transcription rewrite cannot mangle the envelope. The
            // persisted user chunk stays envelope-free so session replay
            // renders the compact interjection, not the SKILL.md body
            // (mirrors turn-start skills, which replay via `displayText`).
            let model_text = match &skill_information {
                Some(skill_information) => {
                    tracing::info!("expanded skill references in mid-turn interjection");
                    format!("{wrapped}\n{skill_information}")
                }
                None => wrapped.clone(),
            };
            let mut item = ConversationItem::interjection(model_text);
            for img in &images {
                item.add_image(pick_user_image_url(img));
            }
            let persisted_text = display.as_deref().unwrap_or(&wrapped);
            self.inject_synthetic_user_message(persisted_text, item, source, &images)
                .await;
            tracing::info!("Injected mid-turn interjection as standalone synthetic user message");
        }
        // An interjection never cancels the turn, so it leaves no marker on the
        // next user turn (that field is reserved for fatal aborts). The
        // interjection itself is recorded at enqueue time via
        // `Event::Interjected` (carrying the shared `redirect_kind`).
        drained_any
    }
}

#[cfg(test)]
mod image_persistence_tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial]
    async fn interjection_images_are_saved_before_compaction_and_later_user_turns() {
        use base64::Engine;
        use xai_chat_state::compaction_image_context::parse_image_files_paths;
        tokio::task::LocalSet::new()
            .run_until(async {
                let home = tempfile::tempdir().unwrap();
                let _home = xai_grok_test_support::EnvGuard::set(
                    "BLADERUNNER_HOME",
                    home.path().to_str().unwrap(),
                );
                let _auth = xai_grok_test_support::EnvGuard::set(
                    "GROK_AUTH_PATH",
                    home.path().join("auth.json").to_str().unwrap(),
                );
                let _byok = xai_grok_test_support::unset_all_byok_platform_api_key_envs();
                let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
                let (persist_tx, _persist_rx) = tokio::sync::mpsc::unbounded_channel();
                let actor = super::super::support::create_test_actor(
                    0, 256_000, 85, gateway_tx, persist_tx,
                )
                .await;
                let image =
                    image::ImageBuffer::from_pixel(32, 32, image::Rgba([10u8, 20, 30, 255]));
                let mut png = Vec::new();
                image
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                let image = acp::ImageContent::new(
                    base64::engine::general_purpose::STANDARD.encode(&png),
                    "image/png",
                );
                let mut wrapped = format_interjection("inspect this image".to_owned());
                let images = actor
                    .prepare_interjection_images(&mut wrapped, vec![image])
                    .await;
                assert_eq!(images.len(), 1);
                let paths = parse_image_files_paths(&wrapped);
                assert_eq!(paths.len(), 1);
                let session_dir =
                    crate::session::persistence::ensure_owner_only_session_dir(&actor.session_info)
                        .unwrap();
                let assets = session_dir.join("assets");
                assert_eq!(
                    std::path::Path::new(&paths[0]).parent(),
                    Some(assets.as_path())
                );
                assert!(std::fs::metadata(&paths[0]).unwrap().is_file());
                let conversation = vec![
                    ConversationItem::user("original task"),
                    ConversationItem::interjection(wrapped),
                    ConversationItem::user("later task"),
                ];
                let mut state = xai_chat_state::compaction_utils::CompactionStateContext::build(
                    &conversation,
                    Default::default(),
                )
                .await
                .for_compaction();
                crate::session::helpers::session_compact::verify_compaction_images(
                    &mut state.images,
                    &assets,
                )
                .await;
                assert_eq!(
                    state.images.attached_paths, paths,
                    "earlier interjection attachments survive a later real turn"
                );
            })
            .await;
    }
}
