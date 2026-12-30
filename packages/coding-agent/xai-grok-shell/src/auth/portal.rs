//! Purpose: Check the credential for one portal model without an inference request.
//! Input: The saved model ID and the current machine's configuration.
//! Output: A non-secret status or one explicitly requested, saved provider key.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::config::PreferredAuthMethod;
use super::model::{
    API_KEY_SCOPE, AuthMode, GrokAuth, is_expired, lookup_auth, platform_api_key_scope,
};
use super::storage::{
    auth_json_path, read_auth_json_or_empty, with_auth_json_scope_lock, write_auth_json,
};
use crate::agent::{
    auth_method,
    config::{Config, ModelEntry, XAI_API_BASE_URL_DEFAULT, provider_credential_storage_ids},
    models::{resolve_model_catalog, visible_in_bladerunner_product},
};

pub const MAX_KEY_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Access {
    Ready,
    MissingKey(String),
    SignIn,
    UnknownModel,
}

// Only Access may cross the probe channel. Never log or serialize the route.
pub(super) enum Route {
    Ready,
    SignIn,
    Unknown,
    Saved { scope: String, key: String },
    MissingProvider(Vec<String>),
    MissingFoundry(String),
}

pub fn access(model: &str) -> Result<Access> {
    Ok(match resolve(model)? {
        Route::Ready | Route::Saved { .. } => Access::Ready,
        Route::SignIn => Access::SignIn,
        Route::Unknown => Access::UnknownModel,
        Route::MissingProvider(scopes) => Access::MissingKey(scopes[0].clone()),
        Route::MissingFoundry(host) => Access::MissingKey(format!("foundry/{host}")),
    })
}

/// Purpose: Refuse to export a credential for a different provider or Foundry.
/// Input: The model ID and requested scope. Output: One matching saved key.
pub fn saved_key(model: &str, requested: &str) -> Result<Option<String>> {
    if let Route::Saved { scope, key } = resolve(model)?
        && scope == requested
        && valid_key(&key)
    {
        return Ok(Some(key));
    }
    Ok(None)
}

/// Purpose: Preserve all other accounts and reject a concurrent sign-in.
/// Input: The target model and approved scope. Output: One new credential.
pub fn install_key(model: &str, scope: &str, key: &str) -> Result<()> {
    ensure!(valid_key(key), "Invalid provider key");
    match resolve(model)? {
        Route::MissingProvider(scopes) if scopes[0] == scope => {
            insert(&auth_json_path(), &scopes, key.trim())?;
        }
        Route::MissingFoundry(host) if format!("foundry/{host}") == scope => {
            super::palantir_aip::install_portal_token(&host, key)?;
        }
        _ => anyhow::bail!("The model's credentials changed"),
    }
    Ok(())
}

fn insert(path: &Path, scopes: &[String], key: &str) -> std::io::Result<()> {
    with_auth_json_scope_lock(path, || {
        let mut map = read_auth_json_or_empty(path)?;
        if scopes.iter().any(|scope| map.contains_key(scope)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Provider already configured",
            ));
        }
        map.insert(
            scopes[0].clone(),
            GrokAuth {
                key: key.into(),
                auth_mode: AuthMode::ApiKey,
                ..Default::default()
            },
        );
        write_auth_json(path, &map)
    })
}

fn valid_key(key: &str) -> bool {
    !key.trim().is_empty() && key.len() <= MAX_KEY_BYTES && !key.contains(char::is_control)
}

/// Purpose: Use the same provider rules and model filters as the model picker.
/// Input: The model ID from the saved chat. Output: Its credential source.
fn resolve(model: &str) -> Result<Route> {
    let raw = crate::config::load_effective_config()
        .map_err(|_| anyhow::anyhow!("Cannot read model settings"))?;
    let cfg = Config::new_from_toml_cfg(&raw)
        .map_err(|_| anyhow::anyhow!("Cannot load model settings"))?;
    let catalog = resolve_model_catalog(&cfg, None);
    let Some(entry) = catalog.get(model) else {
        return Ok(Route::Unknown);
    };
    if !entry.info.user_selectable || !visible_in_bladerunner_product(entry) {
        return Ok(Route::Unknown);
    }
    if let Some(provider) = entry.effective_auth_provider() {
        if provider.is_fail_closed() || !cfg.auth_providers.contains_key(&provider.name) {
            return Ok(Route::SignIn);
        }
        if provider.name == super::palantir_aip::PROVIDER_ID
            && std::env::current_exe().is_ok_and(|path| path == Path::new(&provider.config.command))
            && provider
                .config
                .args
                .as_ref()
                .is_some_and(|args| matches!(args.as_slice(), [auth, token, ..] if auth == "auth" && token == "palantir-aip-token"))
        {
            return super::palantir_aip::portal_access(&raw, &entry.info.base_url);
        }
        // External commands can prompt or mint tokens. Never execute one for a probe.
        return Ok(Route::Unknown);
    }
    let ready = entry.has_own_credentials();
    if let Some(id) = entry.managed_provider() {
        let provider = xai_grok_models::provider_spec(id.as_str()).context("Unknown provider")?;
        if !cfg.grok_com_config.api_key_auth_disabled()
            && entry.info.id.as_deref().unwrap_or(&entry.info.model) == model
            && provider.accepts_api_key()
            && !entry.platform_oauth_active
            && entry.auth_provider.is_none()
            && entry.api_base_url.is_none()
            && entry.info.base_url.trim_end_matches('/')
                == provider.default_base_url.trim_end_matches('/')
            && entry.info.base_url.starts_with("https://")
        {
            let scopes = provider_credential_storage_ids(provider)
                .iter()
                .map(|id| platform_api_key_scope(id))
                .collect();
            return provider_access(scopes, entry.api_key.as_deref(), ready);
        }
        return Ok(if ready { Route::Ready } else { Route::SignIn });
    }
    if ready {
        return Ok(Route::Ready);
    }
    if crate::util::is_xai_api_bearer_url(&entry.info.base_url) {
        return xai_access(&cfg, entry);
    }
    // Custom servers with no declared credential may permit anonymous requests.
    Ok(if entry.env_key.is_some() {
        Route::SignIn
    } else {
        Route::Unknown
    })
}

/// Purpose: Only export the exact active, static provider key from disk.
/// Input: Canonical and legacy scopes plus the resolved key. Output: The portal route.
fn provider_access(scopes: Vec<String>, active: Option<&str>, ready: bool) -> Result<Route> {
    if !ready {
        return Ok(if scope_available(&auth_json_path(), &scopes)? {
            Route::MissingProvider(scopes)
        } else {
            Route::SignIn
        });
    }
    let Some(active) = active else {
        return Ok(Route::Ready);
    };
    let store = read_auth_json_or_empty(&auth_json_path()).context("Cannot read saved logins")?;
    for scope in &scopes {
        if let Some(auth) = store.get(scope)
            && auth.auth_mode == AuthMode::ApiKey
            && auth.platform_base_url.is_none()
            && auth.key.trim() == active.trim()
        {
            return Ok(Route::Saved {
                scope: scopes[0].clone(),
                key: active.trim().into(),
            });
        }
    }
    Ok(Route::Ready)
}

/// Purpose: Distinguish a first-party session from the separate static key scope.
/// Input: Model policy and endpoint. Output: Availability and an optional saved key.
/// Note: A normal AuthManager launch can clear stale logins. This check must not.
fn xai_access(cfg: &Config, entry: &ModelEntry) -> Result<Route> {
    let policy = &cfg.grok_com_config;
    let store = read_auth_json_or_empty(&auth_json_path())?;
    if !policy.blocks_automatic_oidc() {
        let session = std::env::var("GROK_AUTH")
            .ok()
            .and_then(|value| serde_json::from_str::<GrokAuth>(&value).ok())
            .or_else(|| lookup_auth(&store, &policy.auth_scope()));
        if let Some(session) = session {
            return Ok(
                if xai_session_usable(&session, policy.auth_provider_command.as_deref())
                    && (session.auth_mode != AuthMode::ApiKey || !policy.api_key_auth_disabled())
                {
                    Route::Ready
                } else {
                    Route::SignIn
                },
            );
        }
    }
    if cfg.endpoints.deployment_key.is_some() {
        return Ok(Route::Ready);
    }
    if policy.api_key_auth_disabled()
        || policy.preferred_method == Some(PreferredAuthMethod::Oidc)
        || !entry.info.supported_in_api
    {
        return Ok(Route::SignIn);
    }
    if auth_method::read_xai_api_key_env().is_ok_and(|value| !value.trim().is_empty()) {
        return Ok(Route::Ready);
    }
    let saved = store
        .get(API_KEY_SCOPE)
        .map(|auth| auth.key.as_str())
        .filter(|key| valid_key(key));
    if cfg.endpoints.has_custom_endpoint()
        || cfg.endpoints.xai_api_base_url != XAI_API_BASE_URL_DEFAULT
        || entry
            .api_base_url
            .as_deref()
            .is_some_and(|url| url != XAI_API_BASE_URL_DEFAULT)
    {
        return Ok(if saved.is_some() {
            Route::Ready
        } else {
            Route::SignIn
        });
    }
    provider_access(vec![API_KEY_SCOPE.into()], saved, saved.is_some())
}

/// Purpose: Leave token refresh to AuthManager on the first request.
/// Input: The host session and optional external provider command.
/// Output: Whether the portal can proceed without an interactive login.
fn xai_session_usable(session: &GrokAuth, provider_command: Option<&str>) -> bool {
    if !is_expired(session) {
        return true;
    }
    if session.auth_mode == AuthMode::External {
        return provider_command.is_some_and(|command| !command.trim().is_empty());
    }
    // oidc_token_exchange needs all three fields. The probe must not spend the token.
    session.auth_mode == AuthMode::Oidc
        && [
            session.refresh_token.as_deref(),
            session.oidc_issuer.as_deref(),
            session.oidc_client_id.as_deref(),
        ]
        .into_iter()
        .all(|field| field.is_some_and(|value| !value.trim().is_empty()))
}

fn scope_available(path: &Path, scopes: &[String]) -> Result<bool> {
    let store = read_auth_json_or_empty(path).context("Cannot check saved logins")?;
    Ok(!scopes.iter().any(|scope| store.contains_key(scope)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn portal_accepts_expired_external_sessions_only_with_a_provider_command() {
        let mut session = GrokAuth {
            auth_mode: AuthMode::External,
            expires_at: Some(chrono::DateTime::UNIX_EPOCH),
            ..GrokAuth::test_default()
        };
        let command = Some("fixture-provider");
        assert!(xai_session_usable(&session, command));
        assert!(!xai_session_usable(&session, None));
        assert!(!xai_session_usable(&session, Some(" ")));
        session.auth_mode = AuthMode::ApiKey;
        assert!(!xai_session_usable(&session, command));
    }

    #[test]
    fn portal_accepts_expired_oidc_sessions_only_with_refresh_inputs() {
        let session = GrokAuth {
            auth_mode: AuthMode::Oidc,
            expires_at: Some(chrono::DateTime::UNIX_EPOCH),
            refresh_token: Some("fixture-refresh".into()),
            oidc_issuer: Some("https://issuer.invalid".into()),
            oidc_client_id: Some("fixture-client".into()),
            ..GrokAuth::test_default()
        };
        assert!(xai_session_usable(&session, None));
        for invalid in [
            GrokAuth {
                refresh_token: None,
                ..session.clone()
            },
            GrokAuth {
                refresh_token: Some(" ".into()),
                ..session.clone()
            },
            GrokAuth {
                oidc_issuer: None,
                ..session.clone()
            },
            GrokAuth {
                oidc_client_id: None,
                ..session.clone()
            },
            GrokAuth {
                auth_mode: AuthMode::ApiKey,
                ..session
            },
        ] {
            assert!(!xai_session_usable(&invalid, None));
        }
    }

    #[test]
    fn portal_key_merge_preserves_siblings_and_refuses_existing_scopes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("auth.json");
        let scopes = ["platform/example".into(), "platform/legacy".into()];
        insert(&path, &["platform/other".into()], "other")?;
        assert!(scope_available(&path, &scopes)?);
        insert(&path, &scopes, "fixture")?;
        let store = read_auth_json_or_empty(&path)?;
        assert_eq!(store.len(), 2);
        assert_eq!(store["platform/other"].key, "other");
        assert_eq!(store["platform/example"].key, "fixture");
        let before = fs::read(&path)?;
        for ids in [scopes, ["platform/new".into(), "platform/example".into()]] {
            assert!(!scope_available(&path, &ids)?);
            assert!(insert(&path, &ids, "replacement").is_err());
            assert_eq!(fs::read(&path)?, before);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o077, 0);
        }
        Ok(())
    }

    #[test]
    fn portal_refuses_corrupt_stores_and_invalid_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("auth.json");
        let scopes = ["platform/example".into()];
        fs::write(&path, "{broken")?;
        assert!(scope_available(&path, &scopes).is_err());
        assert!(insert(&path, &scopes, "fixture").is_err());
        assert_eq!(fs::read_to_string(&path)?, "{broken");
        for invalid in [
            "",
            "  ",
            "first\nsecond",
            "nul\0",
            &"a".repeat(MAX_KEY_BYTES + 1),
        ] {
            assert!(!valid_key(invalid));
        }
        Ok(())
    }
}
