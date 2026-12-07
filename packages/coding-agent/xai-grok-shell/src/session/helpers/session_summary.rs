//! Generate a session title from the first user prompt.

use std::sync::Arc;

use xai_grok_sampling_types::ReasoningEffort;

use crate::agent::config::{ModelEntry, find_model_by_id};
use crate::agent::models::ModelsManager;
use crate::auth::AuthProviderRef;
use crate::sampling::{
    ApiBackend, Client as OaiCompatClient, ConversationItem, ConversationRequest,
    ConversationToolChoice, SamplerConfig, ToolSpec,
};
use crate::session::helpers::chat::floor_char_boundary;
use crate::session::persistence::sanitize_and_cap_title;

/// Upper bound on the user text that feeds title generation; titles only need
/// the opening, and this keeps the request well under the model prompt limit.
const TITLE_SOURCE_MAX_BYTES: usize = 8_000;

#[derive(serde::Deserialize)]
struct SessionTitle {
    session_title: String,
}

/// Remove `<system-reminder>…</system-reminder>` blocks from `text` — they are
/// system-injected context (e.g. the `/goal` setup reminder), not the user's
/// words, so they must not drive the session title.
fn strip_system_reminder_blocks(text: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + OPEN.len()..];
        // An unterminated reminder drops the remainder — it is system text.
        let Some(end) = after_open.find(CLOSE) else {
            return out.trim().to_string();
        };
        rest = &after_open[end + CLOSE.len()..];
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Text the session title is derived from: strip system reminders and skill XML
/// markup, then cap to the first few KB. Stripping runs before the cap so a
/// leading reminder larger than the cap is still removed.
fn title_source_text(user_message: &str) -> String {
    let without_reminders = strip_system_reminder_blocks(user_message);
    let base = if without_reminders.is_empty() {
        user_message
    } else {
        &without_reminders
    };
    let mut display =
        xai_grok_tools::implementations::skills::skill::extract_skill_display_text(base)
            .unwrap_or_else(|| base.to_string());
    display.truncate(floor_char_boundary(&display, TITLE_SOURCE_MAX_BYTES));
    display
}

pub(crate) fn title_fallback_from_user_text(user_message: &str) -> String {
    let text = title_source_text(user_message);
    let s = text
        .split_whitespace()
        .take(10)
        .collect::<Vec<_>>()
        .join(" ");
    if s.is_empty() {
        "New session".to_string()
    } else {
        s
    }
}

/// Purpose: Keep the thread route and read the global override at the first prompt.
/// Input: The live catalog and the thread's latest sampling configuration.
/// Output: A title from the override or thread model, or a prompt preview.
#[derive(Clone)]
pub struct TitleContext {
    models: ModelsManager,
    primary: Arc<SamplerConfig>,
}

impl std::fmt::Debug for TitleContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitleContext")
            .field("model", &self.primary.model)
            .finish_non_exhaustive()
    }
}

impl TitleContext {
    pub(crate) fn new(models: &ModelsManager, primary: &SamplerConfig) -> Self {
        Self {
            models: models.clone(),
            primary: Arc::new(primary.clone()),
        }
    }

    pub(crate) async fn generate(&self, id: &str, prompt: &str) -> String {
        let catalog = self.models.models();
        let primary = find_model_by_id(&catalog, id);
        let (pin, effort) = self.models.title_model_override();
        let entry = pin
            .as_deref()
            .and_then(|slug| find_model_by_id(&catalog, slug));
        let same = primary.zip(entry).is_some_and(|(a, b)| std::ptr::eq(a, b))
            || pin.as_deref() == Some(id);
        let source = title_source_text(prompt);
        if let Some(slug) = pin.as_deref().filter(|_| !same)
            && let Some(mut config) =
                self.models
                    .title_sampler_for(slug, entry, &catalog, &self.primary)
        {
            config.reasoning_effort = title_effort(entry, effort);
            if let (Some(entry), Some(effort)) = (entry, config.reasoning_effort) {
                config.model = entry.info().model_at(effort).to_owned();
            }
            if let Some(title) = TitleModel::new(config, entry).request(&source).await {
                return title;
            }
        }
        let mut config = self.primary.as_ref().clone();
        config.reasoning_effort = title_effort(primary, if same { effort } else { None });
        if let (Some(entry), Some(effort)) = (primary, config.reasoning_effort) {
            config.model = entry.info().model_at(effort).to_owned();
        }
        TitleModel::new(config, primary)
            .request(&source)
            .await
            .unwrap_or_else(|| title_fallback_from_user_text(prompt))
    }
}

/// Use the lowest advertised level unless the selected model supports the override.
fn title_effort(
    entry: Option<&ModelEntry>,
    requested: Option<ReasoningEffort>,
) -> Option<ReasoningEffort> {
    let info = &entry?.info;
    if info.reasoning_efforts.is_empty() {
        return info
            .supports_reasoning_effort
            .then_some(requested.unwrap_or(ReasoningEffort::Low));
    }
    let options = &info.reasoning_efforts;
    requested
        .filter(|e| options.iter().any(|o| o.value == *e))
        .or_else(|| {
            options
                .iter()
                .map(|option| option.value)
                .min_by_key(|level| *level as u8)
        })
}

/// Route each title request with the selected model's own credentials.
struct TitleModel {
    config: SamplerConfig,
    provider: Option<AuthProviderRef>,
}

impl TitleModel {
    fn new(config: SamplerConfig, entry: Option<&ModelEntry>) -> Self {
        Self {
            config,
            provider: entry.and_then(ModelEntry::effective_auth_provider).cloned(),
        }
    }

    async fn request(mut self, source: &str) -> Option<String> {
        if let Some(provider) = self.provider {
            self.config.api_key = Some(provider.ensure_fresh_token(None).await.rotated()?);
        }
        let model = self.config.model.clone();
        let effort = self.config.reasoning_effort;
        let client = OaiCompatClient::new(self.config)
            .inspect_err(|error| tracing::warn!(%model, %error, "invalid session title client"))
            .ok()?;
        request_title(source, &client, &model, effort).await
    }
}

/// Generate a title with one model, with a prompt preview as the fallback.
pub async fn generate_session_summary(
    user_message: String,
    client: OaiCompatClient,
    model: &str,
) -> String {
    request_title(&title_source_text(&user_message), &client, model, None)
        .await
        .unwrap_or_else(|| title_fallback_from_user_text(&user_message))
}

/// Purpose: Accept a title as tool arguments or as a plain text response.
/// Input: The cleaned user prompt and the model route.
/// Output: A nonblank display title if the model supplies one.
async fn request_title(
    source: &str,
    client: &OaiCompatClient,
    model: &str,
    effort: Option<ReasoningEffort>,
) -> Option<String> {
    let request = build_title_request(source, client.api_backend(), model, effort);
    match client.conversation_collect(request).await {
        Ok(response) => {
            let assistant = response.assistant()?;
            let tool_title = assistant
                .tool_calls
                .iter()
                .find(|call| call.name == "session_title")
                .and_then(|call| serde_json::from_str::<SessionTitle>(&call.arguments).ok())
                .and_then(|args| sanitize_and_cap_title(&args.session_title));
            tool_title.or_else(|| {
                let line = assistant.content.trim().lines().next()?;
                sanitize_and_cap_title(line)
            })
        }
        Err(error) => {
            tracing::warn!(%model, %error, "session title request failed");
            None
        }
    }
}

/// Purpose: Reserve output tokens for both the reasoning budget and the title.
/// Input: The prompt, wire backend, model, and selected reasoning effort.
/// Output: The complete title request for the selected route.
fn build_title_request(
    source: &str,
    backend: ApiBackend,
    model: &str,
    effort: Option<ReasoningEffort>,
) -> ConversationRequest {
    let thinking_budget = match backend {
        ApiBackend::BedrockConverseStream => {
            xai_grok_sampler::bedrock::fixed_thinking_budget(model, effort).unwrap_or(0)
        }
        _ => 0,
    };
    let mut request = ConversationRequest::from_items(vec![
        ConversationItem::system(
            "Write a distinctive 5–10 word title for the user's request. \
             Return only the title, on one line.",
        ),
        ConversationItem::user(source),
    ])
    .with_model(model)
    .with_tools(vec![ToolSpec {
        name: "session_title".to_owned(),
        description: Some("Generate the session_title which we use for the user_message".to_owned()),
        parameters: serde_json::json!({
            "type": "object",
            "required": ["session_title"],
            "properties": {
                "session_title": {
                    "type": "string",
                    "description": "Final session title, just 5-10 word descriptive title for the session. Super info dense, no filler."
                }
            },
            "additionalProperties": false
        }),
    }])
    .with_max_output_tokens(1024 + thinking_budget)
    .with_tool_choice(ConversationToolChoice::Auto);

    request.reasoning_effort = effort;
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::config::EndpointsConfig;
    use xai_grok_test_support::{MockInferenceServer, ScriptedResponse};

    #[test]
    fn title_output_limit_covers_legacy_bedrock_thinking_budgets() {
        use ReasoningEffort::{High, Low, Medium, Minimal, None as Off};
        let legacy = "us.anthropic.claude-sonnet-4-5";
        for (model, effort, expected_limit) in [
            (legacy, Minimal, 2048),
            (legacy, Low, 3072),
            (legacy, Medium, 9216),
            (legacy, High, 17408),
            (legacy, Off, 1024),
            ("us.anthropic.claude-sonnet-4-6", Low, 1024),
            ("amazon.nova-lite", Low, 1024),
        ] {
            let request = build_title_request(
                "Hello",
                ApiBackend::BedrockConverseStream,
                model,
                Some(effort),
            );
            let wire = xai_grok_sampler::bedrock::build_request(&request).unwrap();
            assert_eq!(
                wire.inference_config.unwrap().max_tokens(),
                Some(expected_limit)
            );
        }
        let request = build_title_request("Hello", ApiBackend::ChatCompletions, legacy, Some(High));
        assert_eq!(request.max_output_tokens, Some(1024));
    }

    #[tokio::test]
    async fn title_override_uses_its_own_effort_and_falls_back_to_thread() {
        let server = MockInferenceServer::start().await.unwrap();
        let models = ModelsManager::default();
        let mut cfg = crate::agent::config::Config::default();
        cfg.session_summary_model = Some("title-id".into());
        cfg.models.session_summary_reasoning_effort = Some(ReasoningEffort::High);
        models.apply_config(cfg);
        let mut entry = ModelEntry::fallback("title-wire", &EndpointsConfig::default());
        entry.info.base_url = server.url();
        entry.info.api_backend = ApiBackend::ChatCompletions;
        entry.info.supports_reasoning_effort = true;
        models.insert_test_entry("title-id", entry.clone());
        entry.info.model = "session-wire".into();
        entry.info.reasoning_efforts = serde_json::from_str(r#"["high","low","none"]"#).unwrap();
        models.insert_test_entry("thread-id", entry);
        let context = TitleContext::new(
            &models,
            &SamplerConfig {
                model: "session-wire".into(),
                base_url: server.url(),
                api_backend: ApiBackend::ChatCompletions,
                max_retries: Some(0),
                reasoning_effort: Some(ReasoningEffort::High),
                ..Default::default()
            },
        );
        server.enqueue_response(
            "/v1/chat/completions",
            ScriptedResponse::json(
                404,
                serde_json::json!({"error":{"message":"unknown model"}}),
            ),
        );
        server.set_response("Repair the session history picker");
        assert_eq!(
            context.generate("thread-id", "I see old rows").await,
            "Repair the session history picker"
        );
        let bodies = server.request_bodies();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[0]["model"], "title-wire");
        assert_eq!(bodies[0]["reasoning_effort"], "high");
        assert_eq!(bodies[1]["model"], "session-wire");
        assert_eq!(bodies[1]["reasoning_effort"], "none");

        assert_eq!(
            context.generate("thread-id", "A second chat").await,
            "Repair the session history picker"
        );
        let bodies = server.request_bodies();
        assert_eq!(bodies.len(), 3);
        assert_eq!(bodies[2]["model"], "title-wire");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn title_request_refreshes_named_provider_before_first_call() {
        use crate::auth::AuthProviderConfig;
        let server = MockInferenceServer::start_with_required_auth(vec![], "title-test-token")
            .await
            .unwrap();
        server.set_response("Repair the session history picker");
        let provider = AuthProviderRef::new(
            "title-test-provider".into(),
            AuthProviderConfig {
                command: "printf".into(),
                args: Some(vec!["title-test-token".into()]),
                ..Default::default()
            },
        );
        let model = TitleModel {
            config: SamplerConfig {
                model: "session-wire".into(),
                base_url: server.url(),
                api_backend: ApiBackend::ChatCompletions,
                ..Default::default()
            },
            provider: Some(provider),
        };
        assert_eq!(
            model.request("I see old rows").await.as_deref(),
            Some("Repair the session history picker")
        );
    }

    #[test]
    fn title_source_text_caps_oversized_input() {
        let big = "word ".repeat(10_000);
        let out = title_source_text(&big);
        assert!(!out.is_empty() && out.len() <= TITLE_SOURCE_MAX_BYTES);
    }

    #[test]
    fn title_source_text_cap_is_utf8_safe() {
        // 3-byte chars straddle the byte cap; must truncate on a boundary, not panic.
        let big = "あ".repeat(10_000);
        let out = title_source_text(&big);
        assert!(!out.is_empty() && out.len() <= TITLE_SOURCE_MAX_BYTES);
    }

    #[test]
    fn title_source_text_strips_leading_reminder_larger_than_cap() {
        // A leading reminder bigger than the cap must still be stripped, so the
        // title derives from the objective rather than reminder text.
        let reminder = "x".repeat(TITLE_SOURCE_MAX_BYTES * 2);
        let input =
            format!("<system-reminder>\n{reminder}\n</system-reminder>\n\nbuild a mario game");
        let out = title_source_text(&input);
        assert_eq!(out, "build a mario game");
    }

    #[test]
    fn strip_removes_goal_setup_reminder_leaving_objective() {
        let input = "<system-reminder>\nA goal has been set: do stuff\nlots of rules\nStart \
                     now.\n</system-reminder>\n\nbuild a mario platformer game";
        assert_eq!(
            strip_system_reminder_blocks(input),
            "build a mario platformer game"
        );
    }

    #[test]
    fn strip_handles_unterminated_reminder() {
        assert_eq!(
            strip_system_reminder_blocks("<system-reminder>\nrules with no close tag"),
            ""
        );
    }

    #[test]
    fn strip_no_reminder_is_identity() {
        assert_eq!(
            strip_system_reminder_blocks("fix the auth bug"),
            "fix the auth bug"
        );
    }

    /// Regression: a `/goal <objective>` first turn must title off the
    /// objective, not the injected `<system-reminder>` setup block.
    #[test]
    fn fallback_titles_off_goal_objective_not_reminder() {
        let input = "<system-reminder>\nA goal has been set: do stuff\nStart \
                     now.\n</system-reminder>\n\nbuild a mario platformer game in html";
        assert_eq!(
            title_fallback_from_user_text(input),
            "build a mario platformer game in html"
        );
    }

    #[test]
    fn fallback_trims_to_words() {
        assert_eq!(
            title_fallback_from_user_text(
                "one two three four five six seven eight nine ten eleven"
            ),
            "one two three four five six seven eight nine ten"
        );
    }

    #[test]
    fn fallback_new_session_when_whitespace_only() {
        assert_eq!(title_fallback_from_user_text("   \n\t"), "New session");
    }

    #[test]
    fn fallback_strips_skill_xml_with_args() {
        let input = "<command-name>implement</command-name>\n\
                      <command-message>/implement</command-message>\n\
                      <command-args>fix the rendering bug</command-args>";
        assert_eq!(
            title_fallback_from_user_text(input),
            "/implement fix the rendering bug",
        );
    }

    #[test]
    fn fallback_strips_skill_xml_no_args() {
        let input = "<command-name>deploy</command-name>\n\
                      <command-message>/deploy</command-message>";
        assert_eq!(title_fallback_from_user_text(input), "/deploy");
    }

    #[test]
    fn fallback_plain_text_unaffected() {
        assert_eq!(
            title_fallback_from_user_text("fix the auth bug in login.rs"),
            "fix the auth bug in login.rs",
        );
    }
}
