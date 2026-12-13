//! Purpose: Carry configured filesystem denies into the kernel floor before any grant can widen access.
//! Input: The resolved permission config for a registered workspace.
//! Output: Conservative denied paths, or an explicit refusal for an unscoped rule.

use super::CommandSandboxError;
use crate::permission::types::{PermissionConfig, RuleAction, ToolFilter};
use std::path::{Component, Path, PathBuf};
use xai_grok_config::{GlobalHookSource, GlobalHookSourceKind};
use xai_grok_sandbox::SandboxProfile;

/// Purpose: Preserve every configured Read/Edit deny below any subsequently granted root.
/// Input: The actual resolved rules and their registered workspace path.
/// Output: A stricter profile. Scoped globs deny their whole literal parent tree.
/// Note: An unscoped glob or a path with parent traversal refuses enforcement instead of under-enforce.
pub(super) fn apply(
    profile: &mut SandboxProfile,
    root: &Path,
    config: Option<&PermissionConfig>,
) -> Result<(), CommandSandboxError> {
    let Some(config) = config else {
        return Ok(());
    };
    for rule in &config.rules {
        if rule.action != RuleAction::Deny {
            continue;
        }
        let read = matches!(
            rule.tool,
            ToolFilter::Read | ToolFilter::Grep | ToolFilter::Any
        );
        let write = matches!(rule.tool, ToolFilter::Edit | ToolFilter::Any);
        if !read && !write {
            continue;
        }
        let pattern = rule.pattern.as_deref().ok_or_else(unrepresentable)?;
        let prefix = literal_tree(pattern)?;
        let absolute = if prefix.is_absolute() {
            prefix.clone()
        } else {
            root.join(&prefix)
        };
        let physical = xai_grok_sandbox::command::canonical_path(&absolute);
        if read {
            if !profile.deny.contains(&prefix) {
                profile.deny.push(prefix);
            }
            if physical != absolute {
                if physical
                    .to_string_lossy()
                    .contains(['*', '?', '[', ']', '{', '}', '\\'])
                {
                    return Err(unrepresentable());
                }
                if !profile.deny.contains(&physical) {
                    profile.deny.push(physical.clone());
                }
            }
        }
        if write {
            for path in [absolute, physical] {
                let source = GlobalHookSource {
                    path,
                    kind: GlobalHookSourceKind::ConfiguredSource,
                };
                if !profile.write_deny.contains(&source) {
                    profile.write_deny.push(source);
                }
            }
        }
    }
    Ok(())
}

fn unrepresentable() -> CommandSandboxError {
    CommandSandboxError::Refused("a configured filesystem deny has no safe scoped kernel representation; command sandbox enforcement cannot start under that policy".into())
}

fn literal_tree(pattern: &str) -> Result<PathBuf, CommandSandboxError> {
    if pattern.is_empty() || pattern.contains(['\\', '{', '}']) || pattern.starts_with('~') {
        return Err(unrepresentable());
    }
    let path = Path::new(pattern);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(unrepresentable());
    }
    let first_glob = pattern.find(['*', '?', '[', ']']);
    let prefix = match first_glob {
        None => path.to_owned(),
        Some(index) => {
            let literal = &pattern[..index];
            if literal.ends_with('/') {
                Path::new(literal).to_owned()
            } else {
                Path::new(literal)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_owned()
            }
        }
    };
    if prefix.as_os_str().is_empty() || prefix == Path::new(".") || prefix == Path::new("/") {
        return Err(unrepresentable());
    }
    // Keep relative entries relative so a bracket in the workspace name remains literal in the renderer.
    let prefix = prefix.strip_prefix(".").unwrap_or(&prefix).to_owned();
    if prefix.as_os_str().is_empty() {
        return Err(unrepresentable());
    }
    Ok(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_patterns_keep_a_safe_literal_tree_and_unscoped_rules_refuse() {
        assert_eq!(
            literal_tree("secrets/private*.pem").unwrap(),
            Path::new("secrets")
        );
        assert_eq!(
            literal_tree("./secrets/private.pem").unwrap(),
            Path::new("secrets/private.pem")
        );
        assert_eq!(
            literal_tree("/opt/secrets/**").unwrap(),
            Path::new("/opt/secrets")
        );
        for pattern in [
            "**/.env",
            "*.key",
            "../secrets/*",
            "~/secrets/*",
            "*",
            "",
            "/**",
        ] {
            assert!(literal_tree(pattern).is_err(), "{pattern}");
        }
    }
}
