//! Actor-path coverage for `handle_replace_system_prompt` — the
//! resident-reconnect `systemPromptOverride` sync. Head-swap semantics are
//! unit-tested in `xai_chat_state` (`conversation_util` and the actor tests);
//! these cover the end-to-end swap, assistant profile and verbatim fork rules.

use std::sync::Arc;

use agent_client_protocol as acp;
use xai_grok_sampling_types::conversation::ConversationItem;

use super::support::create_test_actor;
use super::{PersistenceMsg, SessionActor};

fn head_text(conv: &[ConversationItem]) -> Option<String> {
    match conv.first() {
        Some(ConversationItem::System(sys)) => Some(sys.content.to_string()),
        _ => None,
    }
}

async fn actor_with_history(history: Vec<ConversationItem>) -> SessionActor {
    let (gateway_tx, _grx) =
        tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
    let (persistence_tx, _prx) = tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    let actor = create_test_actor(0, 256_000, 85, gateway_tx, persistence_tx).await;
    actor.chat_state_handle.replace_conversation(history);
    actor
}

#[tokio::test(flavor = "current_thread")]
async fn handle_replace_system_prompt_replaces_head_and_preserves_turns() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let actor = actor_with_history(vec![
                ConversationItem::system("composer default"),
                ConversationItem::user("hi"),
                ConversationItem::assistant("yo"),
            ])
            .await;

            actor
                .handle_replace_system_prompt("client override".to_string())
                .await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert_eq!(head_text(&conv).as_deref(), Some("client override"));
            assert_eq!(conv.len(), 3, "must not wipe user/assistant turns");
            assert!(matches!(conv[1], ConversationItem::User(_)));
            assert!(matches!(conv[2], ConversationItem::Assistant(_)));
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn handle_replace_system_prompt_skips_on_preserve_inherited_system() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let mut actor = actor_with_history(vec![
                ConversationItem::system("parent verbatim"),
                ConversationItem::user("hi"),
            ])
            .await;
            // Verbatim mirror-fork: the inherited cache prefix must survive.
            actor.startup_hints.preserve_inherited_system = true;

            actor
                .handle_replace_system_prompt("client override".to_string())
                .await;

            let conv = actor.chat_state_handle.get_conversation().await;
            assert_eq!(
                head_text(&conv).as_deref(),
                Some("parent verbatim"),
                "preserve_inherited_system must not overwrite the inherited head"
            );
        })
        .await;
}

/// Purpose: Keep the same profile as the model changes its system prompt.
/// Input: An assistant, two prompt templates, a new agent and a client override.
/// Output: Each prompt has one profile. A regular fork has none.
#[tokio::test(flavor = "current_thread")]
async fn assistant_profile_survives_prompt_replacements() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut actor = actor_with_history(vec![]).await;
            actor.session_info.id = acp::SessionId::new("assistant-prompt-test");
            Arc::get_mut(&mut actor.rebuild_spec)
                .unwrap()
                .assistant_instructions = Some("Ada keeps BRIEFING.md".into());

            actor.initialize("initial".into()).await;
            assert_profile(&actor, "initial").await;
            actor
                .handle_rebuild_agent_for_definition(
                    xai_grok_agent::AgentDefinition::default_grok_build(),
                )
                .await
                .unwrap();
            let full = actor.agent.borrow().system_prompt().to_owned();
            assert_profile(&actor, &full).await;

            let compact = xai_grok_agent::prompt::template::COMPACT_SYSTEM_PROMPT;
            for (model, use_concise, base) in [("compact", true, compact), ("full", false, &full)] {
                let config = xai_grok_sampler::SamplerConfig {
                    model: model.into(),
                    force_http1: true,
                    ..Default::default()
                };
                actor
                    .handle_set_session_model(
                        acp::ModelId::new(model),
                        config,
                        use_concise,
                        true,
                        false,
                        85,
                    )
                    .await
                    .unwrap();
                assert_profile(&actor, base).await;
            }

            actor.handle_replace_system_prompt("override".into()).await;
            assert_profile(&actor, "override").await;
            let prompt = head_text(&actor.chat_state_handle.get_conversation().await).unwrap();
            actor.handle_replace_system_prompt(prompt.clone()).await;
            assert_profile(&actor, "override").await;
            let fork = crate::session::agent_rebuild::test_rebuild_spec_default();
            assert_eq!(fork.apply_assistant_profile(prompt), "override");
        })
        .await;
}

async fn assert_profile(actor: &SessionActor, base: &str) {
    let conversation = actor.chat_state_handle.get_conversation().await;
    let expected = format!(
        "{base}\n\n<bladerunner-assistant-profile>\nAda keeps BRIEFING.md\n</bladerunner-assistant-profile>"
    );
    assert_eq!(head_text(&conversation).as_ref(), Some(&expected));
    let dir = crate::session::persistence::session_dir(actor.history_info());
    assert_eq!(super::load_system_prompt_from_dir(&dir), Some(expected));
}
