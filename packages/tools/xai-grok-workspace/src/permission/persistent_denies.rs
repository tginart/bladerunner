//! Purpose: This module enforces saved tool and host denies before automatic approval.
//! Input: The requested access and the project permission state.
//! Output: A rejection when a saved deny matches.
//! Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).

use super::state::PermissionState;
use super::types::{AccessKind, Decision};

pub(super) fn web_fetch_deny_key_from_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Purpose: This function checks saved denies before any approval source.
/// Input: The access and the saved project state.
/// Output: A rejection for an exact tool or a matching host.
pub(super) fn persistent_deny_pre_decision(
    access: &AccessKind,
    state: &PermissionState,
) -> Option<Decision> {
    let denied = match access {
        AccessKind::MCPTool { name, .. } => state
            .disallowed_mcp_tools
            .contains(name)
            .then_some(name.as_str()),
        AccessKind::WebFetch(url) => {
            let host = web_fetch_deny_key_from_url(url)?;
            state
                .disallowed_web_fetch_domains
                .iter()
                .find(|denied| {
                    !denied.is_empty()
                        && (host == **denied
                            || host
                                .strip_suffix(denied.as_str())
                                .is_some_and(|prefix| prefix.ends_with('.')))
                })
                .map(String::as_str)
        }
        _ => None,
    }?;
    Some(Decision::Reject(format!(
        "User previously rejected `{denied}` in this project"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_denies_keep_www_and_match_only_label_boundaries() {
        let mut state = PermissionState::default();
        state
            .disallowed_web_fetch_domains
            .insert("www.example.test".into());
        for url in [
            "https://WWW.Example.Test./x",
            "https://child.www.example.test/x",
        ] {
            assert!(
                persistent_deny_pre_decision(&AccessKind::WebFetch(url.into()), &state).is_some()
            );
        }
        for url in [
            "https://example.test/x",
            "https://evilwww.example.test/x",
            "https://www.example.test.evil/x",
        ] {
            assert!(
                persistent_deny_pre_decision(&AccessKind::WebFetch(url.into()), &state).is_none()
            );
        }
    }

    #[test]
    fn tool_deny_beats_both_tool_and_server_grants_without_denying_siblings() {
        let mut state = PermissionState::default();
        state.allowed_mcp_servers.insert("server".into());
        state.allowed_mcp_tools.insert("server__delete".into());
        state.disallowed_mcp_tools.insert("server__delete".into());
        let access = |name: &str| AccessKind::MCPTool {
            name: name.into(),
            input: serde_json::Value::Null,
        };
        assert!(persistent_deny_pre_decision(&access("server__delete"), &state).is_some());
        assert!(persistent_deny_pre_decision(&access("server__read"), &state).is_none());
    }

    #[test]
    fn domain_deny_beats_a_saved_grant_and_empty_entries_do_not_match() {
        let mut state = PermissionState::default();
        state.disallowed_web_fetch_domains.insert(String::new());
        let access = AccessKind::WebFetch("https://example.test/x".into());
        assert!(persistent_deny_pre_decision(&access, &state).is_none());
        state
            .allowed_web_fetch_domains
            .insert("example.test".into());
        state
            .disallowed_web_fetch_domains
            .insert("example.test".into());
        assert!(persistent_deny_pre_decision(&access, &state).is_some());
        assert!(persistent_deny_pre_decision(&access, &PermissionState::default()).is_none());
    }
}
