use super::persist::update_config;
use anyhow::Result;

// ---------------------------------------------------------------------------
// Settings helpers — typed disk-write wrappers for each setting.
// All route through `update_config` → `merge_section` → `save_config`.
// ---------------------------------------------------------------------------

/// Persist `[ui].compact_mode` via `update_config`.
pub async fn set_compact_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.compact_mode = value).await
}

/// The global title model and an optional effort for that model.
pub type TitleModelPreference = Option<(String, Option<xai_grok_sampling_types::ReasoningEffort>)>;

pub fn load_title_model() -> TitleModelPreference {
    let root = crate::config::load_effective_config().ok()?;
    let models = root.get("models")?;
    let id = models.get("session_summary")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let effort = models
        .get("session_summary_reasoning_effort")
        .and_then(|value| value.as_str()?.parse().ok());
    Some((id.to_owned(), effort))
}

/// Save both title fields under one lock so readers always see a matching pair.
pub async fn set_title_model(preference: TitleModelPreference) -> Result<()> {
    let _guard = super::persist::lock_config_writes().await?;
    write_title_model(&super::mcp::user_config_path(), preference)
}

fn write_title_model(path: &std::path::Path, preference: TitleModelPreference) -> Result<()> {
    use super::persist::{atomic_write_string, read_to_string_or_empty};
    let mut doc: toml_edit::DocumentMut = read_to_string_or_empty(path)?.parse()?;
    if !doc.contains_key("models") {
        doc["models"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let models = doc["models"]
        .as_table_like_mut()
        .ok_or_else(|| anyhow::anyhow!("[models] must be a table"))?;
    models.remove("session_summary_reasoning_effort");
    // An explicit empty model overrides a title pin from managed or remote settings.
    let (id, effort) = preference.unwrap_or_default();
    models.insert("session_summary", toml_edit::value(id));
    if let Some(level) = effort {
        models.insert(
            "session_summary_reasoning_effort",
            toml_edit::value(level.as_str()),
        );
    }
    atomic_write_string(path, &doc.to_string())?;
    Ok(())
}

/// Read the user-configured subagent depth for the settings menu.
pub fn load_subagent_max_depth() -> u32 {
    use crate::config::SubagentsConfig;

    crate::config::load_from_disk()
        .ok()
        .and_then(|root| root.get("subagents")?.get("max_depth")?.as_integer())
        .map_or(SubagentsConfig::DEFAULT_MAX_DEPTH, |depth| {
            SubagentsConfig::clamp_max_depth(depth, "config")
        })
}

/// Set `[subagents].max_depth` and preserve other settings and comments.
pub async fn set_subagent_max_depth(value: i64) -> Result<()> {
    let depth = crate::config::SubagentsConfig::clamp_max_depth(value, "settings");
    let _guard = super::persist::lock_config_writes().await?;
    write_subagent_max_depth(&super::mcp::user_config_path(), depth)
}

/// Edit the depth in place. The caller holds the config write lock.
fn write_subagent_max_depth(path: &std::path::Path, depth: u32) -> Result<()> {
    use super::persist::{atomic_write_string, read_to_string_or_empty};

    let mut doc: toml_edit::DocumentMut = read_to_string_or_empty(path)?.parse()?;
    if !doc.contains_key("subagents") {
        doc["subagents"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let subagents = doc["subagents"]
        .as_table_like_mut()
        .ok_or_else(|| anyhow::anyhow!("[subagents] must be a table"))?;
    let mut value = toml_edit::Value::from(i64::from(depth));
    if let Some(previous) = subagents
        .get("max_depth")
        .and_then(toml_edit::Item::as_value)
    {
        *value.decor_mut() = previous.decor().clone();
    }
    subagents.insert("max_depth", toml_edit::Item::Value(value));
    atomic_write_string(path, &doc.to_string())?;
    Ok(())
}

pub fn load_deadline_settings() -> crate::agent::config::DeadlineConfig {
    let root = crate::config::load_from_disk()
        .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new()));
    super::load::load_config_from_toml(&root).deadline
}

pub async fn set_deadline_enabled(value: bool) -> Result<()> {
    update_config(|cfg| cfg.deadline.enabled = value).await
}

pub async fn set_deadline_duration(key: String, value: String) -> Result<()> {
    let is_override = key != "default";
    if !is_override || !value.trim().is_empty() {
        super::super::super::session::acp_session::deadline::parse_duration(&value)
            .map_err(anyhow::Error::msg)?;
    }
    update_config(move |cfg| {
        if !is_override {
            cfg.deadline.default = value;
        } else if value.trim().is_empty() {
            cfg.deadline.by_effort.remove(&key);
        } else {
            cfg.deadline.by_effort.insert(key, value);
        }
    })
    .await
}

/// Persist `[ui].show_timestamps` via `update_config`. `UiConfig::show_timestamps`
/// is `Option<bool>` — pager-side `None` means "use default" — so we wrap.
pub async fn set_show_timestamps(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_timestamps = Some(value)).await
}

/// Persist `[ui].show_timeline` via `update_config`. Same `Option<bool>`
/// shape as `show_timestamps`.
pub async fn set_show_timeline(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_timeline = Some(value)).await
}

pub async fn set_page_flip_on_send(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.page_flip_on_send = Some(value)).await
}

pub async fn set_confirm_before_rewind(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.confirm_before_rewind = Some(value)).await
}

/// Persist `[ui].hooks_muted` via `update_config`.
pub async fn set_hooks_muted(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.hooks_muted = Some(value)).await
}

/// Persist `[ui].show_inference_speed` via `update_config`.
pub async fn set_show_inference_speed(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_inference_speed = Some(value)).await
}

/// Persist `[web_search].provider` via `update_config`. `auto` removes the
/// section, since it is the default.
pub async fn set_web_search_provider(
    provider: crate::tools::web_search::WebSearchProvider,
) -> Result<()> {
    update_config(|cfg| cfg.web_search.provider = provider).await
}

/// Persist `[ui].combine_queued_prompts` via `update_config`.
pub async fn set_combine_queued_prompts(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.combine_queued_prompts = Some(value)).await
}

/// Persist `[ui].simple_mode` via `update_config`. Same `Option<bool>`
/// shape as `show_timestamps`.
pub async fn set_simple_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.simple_mode = Some(value)).await
}

/// Persist `[ui.contextual_hints].undo` via `update_config`. The nested struct
/// stays out of `config.toml` until a tip is toggled (`skip_serializing_if`).
pub async fn set_contextual_hint_undo(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.undo = Some(value)).await
}

/// Persist `[ui.contextual_hints].plan_mode` via `update_config`.
pub async fn set_contextual_hint_plan_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.plan_mode = Some(value)).await
}

/// Persist `[ui.contextual_hints].image_input` via `update_config`.
pub async fn set_contextual_hint_image_input(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.image_input = Some(value)).await
}

/// Persist `[ui.contextual_hints].send_now` via `update_config`.
pub async fn set_contextual_hint_send_now(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.send_now = Some(value)).await
}

/// Persist `[ui.contextual_hints].small_screen` via `update_config`.
pub async fn set_contextual_hint_small_screen(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.small_screen = Some(value)).await
}

/// Persist `[ui.contextual_hints].word_select` via `update_config`.
pub async fn set_contextual_hint_word_select(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.word_select = Some(value)).await
}

/// Persist `[ui.contextual_hints].ssh_wrap` via `update_config`.
pub async fn set_contextual_hint_ssh_wrap(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.contextual_hints.ssh_wrap = Some(value)).await
}

/// Persist `[ui].theme` via `update_config`. Caller must pass the
/// canonical theme name (`groknight`, `tokyonight`, `auto`, etc.).
pub async fn set_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.theme = Some(value)).await
}

/// Persist `[ui].auto_dark_theme` via `update_config`. `UiConfig::auto_dark_theme`
/// is `Option<String>` (canonical theme name; `auto` is rejected by the
/// pager's `load_auto_theme_config` filter at read time to prevent
/// circular reference).
pub async fn set_auto_dark_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.auto_dark_theme = Some(value)).await
}

/// Persist `[ui].auto_light_theme` via `update_config`. Same shape as
/// [`set_auto_dark_theme`].
pub async fn set_auto_light_theme(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.auto_light_theme = Some(value)).await
}

/// Maximum length (in bytes) accepted by [`set_default_model`].
/// Defense against callers bypassing catalog validation.
pub const MAX_DEFAULT_MODEL_LEN: usize = 256;

/// Persist `[models].default` and dismiss any active campaign nudging it (an
/// explicit user pick wins over the soft campaign default).
///
/// This is the only sanctioned writer of `models.default`; it routes through
/// [`super::campaigns::persist_models_default`] so a user pick always dismisses
/// an active campaign. Do not persist `models.default` via raw `update_config`,
/// or a campaign would keep overriding the user's choice.
///
/// Caller must validate `value` against the model catalog first.
/// Empty string clears the field (falls back to remote/built-in default).
/// Length over [`MAX_DEFAULT_MODEL_LEN`] returns `Err`.
pub async fn set_default_model(value: String) -> Result<()> {
    super::campaigns::persist_models_default(
        if value.is_empty() { None } else { Some(value) },
        None,
    )
    .await
}

/// Persist `[privacy].privacy_banner_acked` (RFC 3339 UTC dismiss time).
pub async fn set_privacy_banner_acked(acked_at_rfc3339: String) -> Result<()> {
    update_config(|cfg| {
        cfg.privacy.privacy_banner_acked = Some(acked_at_rfc3339);
    })
    .await
}

/// Persist `[ui].fork_secondary_model` via `update_config`.
///
/// Caller must validate against the model catalog. Empty string
/// restores the built-in default. Length > [`MAX_DEFAULT_MODEL_LEN`] → `Err`.
pub async fn set_fork_secondary_model(value: String) -> Result<()> {
    if value.len() > MAX_DEFAULT_MODEL_LEN {
        anyhow::bail!(
            "fork_secondary_model name too long ({} > {} bytes)",
            value.len(),
            MAX_DEFAULT_MODEL_LEN
        );
    }
    update_config(|cfg| {
        cfg.ui.fork_secondary_model = if value.is_empty() {
            crate::models::default_model().to_string()
        } else {
            value
        };
    })
    .await
}

/// Bounds for [`set_max_thoughts_width`]. Mirrored from the pager's
/// registry consts; a CI test pins the agreement.
const MAX_THOUGHTS_WIDTH_SHELL_MIN: i64 = 40;
const MAX_THOUGHTS_WIDTH_SHELL_MAX: i64 = 500;

/// Persist `[ui].max_thoughts_width` via `update_config`.
/// Defensively clamps to `[40, 500]` at the shell boundary.
pub async fn set_max_thoughts_width(value: i64) -> Result<()> {
    let clamped = value.clamp(MAX_THOUGHTS_WIDTH_SHELL_MIN, MAX_THOUGHTS_WIDTH_SHELL_MAX) as u16;
    update_config(|cfg| cfg.ui.max_thoughts_width = clamped).await
}

pub async fn set_project_thread_page_size(value: i64) -> Result<()> {
    update_config(|cfg| cfg.ui.set_project_thread_page_size(value)).await
}

pub async fn set_project_chat_worktrees(enabled: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.project_chat_worktrees = Some(enabled)).await
}

/// Persist `[ui].scroll_speed` via `update_config`.
/// Defensively clamps to `[1, 100]` at the shell boundary.
pub async fn set_scroll_speed(value: i64) -> Result<()> {
    let clamped = value.clamp(1, 100) as u8;
    update_config(|cfg| cfg.ui.scroll_speed = Some(clamped)).await
}

/// Persist `[ui].scroll_mode` (`auto` | `wheel` | `trackpad`) via `update_config`.
pub async fn set_scroll_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.scroll_mode = Some(value)).await
}

/// Persist `[ui].invert_scroll` via `update_config`.
pub async fn set_invert_scroll(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.invert_scroll = Some(value)).await
}

/// Persist `[ui.display_refresh].auto_cadence_enabled` via `update_config`.
/// Nested field only — does not replace the whole `display_refresh` object.
pub async fn set_display_refresh_auto_cadence(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.display_refresh.auto_cadence_enabled = Some(value)).await
}

/// Persist `[ui].scroll_lines` via `update_config`.
/// Defensively clamps to `[1, 10]` at the shell boundary.
pub async fn set_scroll_lines(value: i64) -> Result<()> {
    let clamped = value.clamp(1, 10) as u8;
    update_config(|cfg| cfg.ui.scroll_lines = Some(clamped)).await
}

/// Persist `[ui].vim_mode` via `update_config`.
pub async fn set_vim_mode(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.vim_mode = Some(value)).await
}

/// Persist `[ui].remember_tool_approvals` via `update_config`.
pub async fn set_remember_tool_approvals(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.remember_tool_approvals = Some(value)).await
}

/// Persist `[ui].show_thinking_blocks` via `update_config`.
pub async fn set_show_thinking_blocks(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.show_thinking_blocks = Some(value)).await
}

/// Persist `[ui].prompt_suggestions` via `update_config`.
pub async fn set_prompt_suggestions(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.prompt_suggestions = Some(value)).await
}

/// Persist `[toolset.ask_user_question].timeout_enabled` via `update_config`
/// (the user tier of the shell's tiered resolver; the effective value is
/// re-resolved at agent build).
pub async fn set_ask_user_question_timeout_enabled(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ask_user_question.timeout_enabled = Some(value)).await
}

/// Persist `[ui].group_tool_verbs` via `update_config`.
pub async fn set_group_tool_verbs(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.group_tool_verbs = Some(value)).await
}

/// Persist `[ui].collapsed_edit_blocks` via `update_config`.
pub async fn set_collapsed_edit_blocks(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.collapsed_edit_blocks = Some(value)).await
}

/// Persist `[ui].keep_text_selection` (`flash` | `hold` | `word_select`).
/// Clears the legacy `selection_highlight_duration_ms` and the retired
/// `double_click_action` keys it supersedes so the two can never drift (one-shot
/// disk migration away from the legacy key on any Settings write).
pub async fn set_keep_text_selection(value: String) -> Result<()> {
    update_config(|cfg| {
        cfg.ui.keep_text_selection = Some(value);
        cfg.ui.selection_highlight_duration_ms = None;
        cfg.ui.double_click_action = None;
    })
    .await
}

/// Persist `[ui].render_mermaid` via `update_config`. Value is one of the
/// canonical strings `auto` | `on` | `off`.
pub async fn set_render_mermaid(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.render_mermaid = Some(value)).await
}

pub async fn set_intelligent_progress_bars(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.intelligent_progress_bars = Some(value)).await
}

/// Persist `[ui].hunk_tracker_mode` via `update_config`. Value is one of the
/// canonical strings `agent_only` | `all_dirty` | `off`.
/// Restart-required: the mode is read once at connect time.
pub async fn set_hunk_tracker_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.hunk_tracker_mode = Some(value)).await
}

/// Persist `[ui].voice_capture_mode` via `update_config`. Value is one of the
/// canonical strings `toggle` | `hold`.
pub async fn set_voice_capture_mode(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_capture_mode = Some(value)).await
}

/// Persist the canonical built-in macOS completion sound under
/// `[ui.notifications].turn_complete_sound`.
pub async fn set_turn_complete_sound(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.notifications.turn_complete_sound = Some(value)).await
}

/// Persist `[ui].voice_stt_language` via `update_config`. Value is a canonical
/// language code from the settings catalog (`en`, `es`, …) or `auto` (system
/// locale, falling back to English).
pub async fn set_voice_stt_language(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_stt_language = Some(value)).await
}

/// Persist `[ui].language` via `update_config`. Value is one of the canonical
/// UI-language strings `auto` | `en` | `zh-CN` (`auto` follows the OS locale).
pub async fn set_language(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.language = Some(value)).await
}

/// Persist `[ui].voice_keybind_enabled` via `update_config`. When `false` the
/// Ctrl+Space / F8 voice chord is ignored (`/voice` still works).
pub async fn set_voice_keybind_enabled(value: bool) -> Result<()> {
    update_config(|cfg| cfg.ui.voice_keybind_enabled = Some(value)).await
}

/// Persist `[ui].default_selected_permission` via `update_config`. Value is
/// one of the canonical strings from `DEFAULT_SELECTED_PERMISSION_CHOICES`
/// (`default` | `allow_once` | `allow_always` | `reject`); `default` is the
/// "no preselection" sentinel.
pub async fn set_default_selected_permission(value: String) -> Result<()> {
    update_config(|cfg| cfg.ui.default_selected_permission = Some(value)).await
}

/// Persist `[ui].cancel_subagents_on_turn_cancel` via `update_config`.
/// Canonical values: `ask` (clear / prompt each time), `always_stop`,
/// `always_continue`.
pub async fn set_cancel_subagents_on_turn_cancel(value: String) -> Result<()> {
    update_config(|cfg| {
        cfg.ui.cancel_subagents_on_turn_cancel = if value == "ask" { None } else { Some(value) };
    })
    .await
}

/// Persist `[ui].screen_mode` (`fullscreen` | `minimal`). Empty clears the key.
pub async fn set_screen_mode(value: String) -> Result<()> {
    update_config(|cfg| {
        cfg.ui.screen_mode = if value.is_empty() { None } else { Some(value) };
    })
    .await
}

/// Persist `[cli].show_tips` via `update_config`.
/// Restart-required: `resolve_tips` reads this once at startup.
pub async fn set_show_tips(value: bool) -> Result<()> {
    update_config(|cfg| cfg.cli.show_tips = Some(value)).await
}

/// Persist `[cli].auto_update` via `update_config`.
/// Restart-required: auto-update check fires once on startup.
pub async fn set_auto_update(value: bool) -> Result<()> {
    update_config(|cfg| cfg.cli.auto_update = Some(value)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_model_updates_both_fields_and_preserves_chat_defaults() {
        use xai_grok_sampling_types::ReasoningEffort;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original =
            "[models]\ndefault = 'chat-model' # keep\ndefault_reasoning_effort = 'high'\n";
        std::fs::write(&path, original).unwrap();
        for effort in [
            Some(ReasoningEffort::None),
            Some(ReasoningEffort::High),
            None,
        ] {
            write_title_model(&path, Some(("provider/title".into(), effort))).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let saved: toml::Value = toml::from_str(&text).unwrap();
            assert_eq!(
                saved["models"]["session_summary"].as_str(),
                Some("provider/title")
            );
            assert_eq!(
                saved["models"]
                    .get("session_summary_reasoning_effort")
                    .and_then(|v| v.as_str()),
                effort.map(|e| e.as_str())
            );
        }
        write_title_model(&path, None).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains(original));
        let saved: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(saved["models"]["session_summary"].as_str(), Some(""));
        assert!(
            saved["models"]
                .get("session_summary_reasoning_effort")
                .is_none()
        );
    }

    #[test]
    fn use_chat_model_writes_explicit_title_choice_in_a_new_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_title_model(&path, None).unwrap();
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["models"]["session_summary"].as_str(), Some(""));
    }

    #[test]
    fn subagent_depth_write_preserves_neighboring_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original =
            "[subagents]\nmax_depth = 2 # nesting limit\n[subagents.toggle]\nplan = false\n";
        std::fs::write(&path, original).unwrap();

        write_subagent_max_depth(&path, 1).unwrap();

        let updated = std::fs::read_to_string(&path).unwrap();
        assert_eq!(updated, original.replace("max_depth = 2", "max_depth = 1"));
    }
}
