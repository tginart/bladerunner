//! Purpose: Resolve explicit local command sandbox activation without remote rollout.
//! Input: The user config and an optional process environment override.
//! Output: A boolean, or a configuration error. Invalid input never means disabled.

use std::io;

pub const COMMAND_SANDBOX_ENV: &str = "BLADERUNNER_COMMAND_SANDBOX";

/// Read only user-authorized local activation layers. Remote settings do not participate.
pub fn requested() -> io::Result<bool> {
    let config = xai_grok_config::load_from_disk()?;
    requested_in(
        std::env::var(COMMAND_SANDBOX_ENV).ok().as_deref(),
        config
            .get("sandbox")
            .and_then(|sandbox| sandbox.get("commands")),
    )
}

fn requested_in(environment: Option<&str>, configured: Option<&toml::Value>) -> io::Result<bool> {
    if let Some(environment) = environment {
        return match environment.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "enforce" => Ok(true),
            "0" | "false" | "off" => Ok(false),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{COMMAND_SANDBOX_ENV} must be true/enforce or false/off"),
            )),
        };
    }
    match configured {
        None => Ok(false),
        Some(toml::Value::Boolean(enabled)) => Ok(*enabled),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "[sandbox] commands must be a boolean",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_is_explicit_and_invalid_input_is_an_error() {
        assert!(!requested_in(None, None).unwrap());
        assert!(requested_in(None, Some(&toml::Value::Boolean(true))).unwrap());
        assert!(!requested_in(None, Some(&toml::Value::Boolean(false))).unwrap());
        assert!(requested_in(Some("enforce"), Some(&toml::Value::Boolean(false))).unwrap());
        assert!(!requested_in(Some("off"), Some(&toml::Value::Boolean(true))).unwrap());
        assert!(requested_in(Some(""), None).is_err());
        assert!(requested_in(Some("observe"), None).is_err());
        assert!(requested_in(None, Some(&toml::Value::String("false".into()))).is_err());
    }
}
