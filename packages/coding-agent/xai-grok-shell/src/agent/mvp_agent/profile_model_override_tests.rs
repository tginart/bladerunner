//! Purpose: Verify profile model selection and provider identity across catalog updates.
//! Input: Profile model aliases, optional effort overrides, and updated provider entries.
//! Output: The selected sampler retains its effort and canonical provider identity.

use super::*;
use crate::agent::config::{EndpointsConfig, ModelVariant};
use xai_grok_agent::config::ModelOverride;

/// Purpose: Keep profile model aliases attached to their provider after a catalog reload.
/// Input: Base and variant aliases, with and without an explicit session effort override.
/// Output: The sampler uses the selected effort, canonical identity, and updated provider route.
#[tokio::test]
async fn profile_model_override_keeps_live_catalog_identity() {
    for (alias, effort_override, expected_effort, expected_wire, reloaded_wire) in [
        (
            "provider-wire",
            None,
            ReasoningEffort::High,
            "provider-high",
            "reloaded-high",
        ),
        (
            "provider-low",
            None,
            ReasoningEffort::Low,
            "provider-low",
            "reloaded-low",
        ),
        (
            "provider-low",
            Some(ReasoningEffort::High),
            ReasoningEffort::High,
            "provider-high",
            "reloaded-high",
        ),
        (
            "custom/provider",
            None,
            ReasoningEffort::High,
            "provider-high",
            "reloaded-high",
        ),
    ] {
        let auth_root = tempfile::tempdir().unwrap();
        let auth_manager = Arc::new(AuthManager::new_test_isolated(
            auth_root.path(),
            crate::auth::GrokComConfig::default(),
        ));
        let (gateway_tx, _gateway_rx) = tokio::sync::mpsc::unbounded_channel();
        let agent = MvpAgent::new(
            GatewaySender::new(gateway_tx),
            &config::Config::default(),
            auth_manager,
            None,
        )
        .unwrap();
        let mut entry = ModelEntry::fallback("provider-wire", &EndpointsConfig::default());
        entry.info.base_url = "https://original.provider.test/v1".into();
        entry.info.supports_reasoning_effort = true;
        entry.info.reasoning_effort = Some(ReasoningEffort::High);
        entry.info.variants = vec![
            ModelVariant {
                effort: ReasoningEffort::High,
                model_id: "provider-high".into(),
            },
            ModelVariant {
                effort: ReasoningEffort::Low,
                model_id: "provider-low".into(),
            },
        ];
        entry.api_key = Some("original-provider-key".into());
        agent
            .models_manager
            .insert_test_entry("custom/provider", entry);
        let mut definition = xai_grok_agent::AgentDefinition::general_purpose();
        definition.model = ModelOverride::Override(alias.into());
        let pinned = agent.resolve_agent_model_override(&definition).unwrap();
        let (session_model_id, mut sampling) = agent.apply_agent_model_override(
            Some(&pinned),
            acp::ModelId::new("session-default"),
            SamplingConfig::default(),
            None,
        );
        agent.models_manager.apply_supported_effort(
            &mut sampling,
            session_model_id.0.as_ref(),
            effort_override,
        );
        assert_eq!(session_model_id.0.as_ref(), "custom/provider");
        assert_eq!(sampling.model, expected_wire);
        assert_eq!(sampling.reasoning_effort, Some(expected_effort));
        assert_eq!(sampling.api_key.as_deref(), Some("original-provider-key"));
        assert_eq!(sampling.base_url, "https://original.provider.test/v1");

        let mut reloaded = agent.models_manager.models()["custom/provider"].clone();
        reloaded.api_key = Some("reloaded-provider-key".into());
        reloaded.info.base_url = "https://reloaded.provider.test/v2".into();
        reloaded.info.variants[0].model_id = "reloaded-high".into();
        reloaded.info.variants[1].model_id = "reloaded-low".into();
        agent
            .models_manager
            .insert_test_entry("custom/provider", reloaded);
        let live = agent.models_manager.models();
        let entry = live
            .get(session_model_id.0.as_ref())
            .expect("profile creation must record the live catalog key");
        let mut reloaded_sampling = agent.prepare_sampling_config_for_model(entry, None);
        agent.models_manager.apply_supported_effort(
            &mut reloaded_sampling,
            session_model_id.0.as_ref(),
            sampling.reasoning_effort,
        );
        assert_eq!(reloaded_sampling.model, reloaded_wire);
        assert_eq!(reloaded_sampling.reasoning_effort, Some(expected_effort));
        assert_eq!(
            reloaded_sampling.api_key.as_deref(),
            Some("reloaded-provider-key")
        );
        assert_eq!(
            reloaded_sampling.base_url,
            "https://reloaded.provider.test/v2"
        );
    }
}
