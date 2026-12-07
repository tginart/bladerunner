//! Purpose: This module resolves the managed-only hook policy without a project override.
//! Input: User, managed, requirements, and vendor managed-settings layers.
//! Output: A tighten-only decision. An explicit false cannot release another layer's pin.
//! Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).

const POLICY_KEYS: &[&str] = &["allow_managed_hooks_only", "allowManagedHooksOnly"];

/// Purpose: This function resolves the explicit managed-only hook policy.
/// Input: The installed global policy files. Project files do not participate.
/// Output: True when any layer pins non-managed hooks off.
pub fn managed_hooks_only() -> bool {
    let managed = crate::managed_config_layers();
    let requirements = crate::requirements_layers();
    let user = crate::load_from_disk().ok();
    if managed.iter().any(|layer| pins_toml(&layer.value))
        || requirements.iter().any(|layer| pins_toml(&layer.value))
        || user.as_ref().is_some_and(pins_toml)
    {
        return true;
    }
    crate::claude_managed_settings_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|contents| serde_json::from_slice(&contents).ok())
        .as_ref()
        .is_some_and(pins_json)
}

fn pins_toml(layer: &toml::Value) -> bool {
    POLICY_KEYS.iter().any(|key| {
        layer
            .get(*key)
            .is_some_and(|value| value.as_bool() != Some(false))
    })
}

fn pins_json(layer: &serde_json::Value) -> bool {
    POLICY_KEYS.iter().any(|key| {
        layer
            .get(*key)
            .is_some_and(|value| value.as_bool() != Some(false))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_false_is_a_non_pinning_value() {
        for key in POLICY_KEYS {
            for value in ["true", "\"false\"", "3", "[]"] {
                let layer = toml::from_str(&format!("{key} = {value}")).unwrap();
                assert!(pins_toml(&layer));
            }
            assert!(!pins_toml(
                &toml::from_str(&format!("{key} = false")).unwrap()
            ));
        }
        assert!(!pins_toml(&toml::from_str("").unwrap()));
    }

    #[test]
    fn aliases_and_lower_layer_false_cannot_release_a_pin() {
        let layers = [
            toml::from_str("allow_managed_hooks_only = true").unwrap(),
            toml::from_str("allowManagedHooksOnly = false").unwrap(),
        ];
        assert!(layers.iter().any(pins_toml));
        assert!(pins_json(
            &serde_json::json!({"allowManagedHooksOnly": true})
        ));
        assert!(pins_json(
            &serde_json::json!({"allowManagedHooksOnly": "false"})
        ));
        assert!(!pins_json(
            &serde_json::json!({"allowManagedHooksOnly": false})
        ));
    }
}
