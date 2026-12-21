//! Purpose: Find literal SSH aliases for the command menu.
//! Input: User SSH configuration files. Output: Sorted, unique destinations.
//! Note: Only OpenSSH evaluates Match, ProxyCommand, and other connection options.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn configured() -> Vec<String> {
    dirs::home_dir().map_or_else(Vec::new, |home| load(&home))
}

/// Purpose: Read the user config and its Include files without a shell or a network probe.
/// Input: The home directory. Output: Valid host names, without patterns or negations.
/// Note: Limit file access for cyclic or very large Include sets. Ignore unavailable files.
fn load(home: &Path) -> Vec<String> {
    let root = home.join(".ssh");
    let mut pending = vec![root.join("config")];
    let mut seen = HashSet::new();
    let mut hosts = BTreeSet::new();
    let mut remaining = MAX_BYTES;
    while let Some(path) = pending.pop() {
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let Ok(meta) = path.metadata() else { continue };
        if !meta.is_file() || meta.len() > remaining {
            continue;
        }
        remaining -= meta.len();
        let Ok(config) = fs::read_to_string(path) else {
            continue;
        };
        for (key, words) in config.lines().filter_map(directive) {
            if key.eq_ignore_ascii_case("host") {
                hosts.extend(
                    words
                        .into_iter()
                        .filter(|name| super::validate_host(name).is_ok()),
                );
                continue;
            }
            for word in words {
                let limit = MAX_FILES.saturating_sub(seen.len() + pending.len());
                if limit == 0 {
                    break;
                }
                pending.extend(includes(home, &root, &word).take(limit));
            }
        }
    }
    hosts.into_iter().collect()
}

fn directive(line: &str) -> Option<(&str, Vec<String>)> {
    let (key, value) = line.trim_start().split_once([' ', '\t', '='])?;
    if !key.eq_ignore_ascii_case("host") && !key.eq_ignore_ascii_case("include") {
        return None;
    }
    let words = shlex::split(value.trim_start().trim_start_matches('='))?;
    Some((key, words))
}

/// Purpose: Resolve relative Include patterns from ~/.ssh, even in nested files.
/// Input: One path or glob. Output: Local config paths.
fn includes(home: &Path, root: &Path, pattern: &str) -> impl Iterator<Item = PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => root.join(pattern),
    };
    // OpenSSH does not interpret ** as a recursive directory walk.
    let options = glob::MatchOptions {
        require_literal_leading_dot: true,
        ..glob::MatchOptions::new()
    };
    path.to_str()
        .filter(|s| !s.contains("**"))
        .and_then(|s| glob::glob_with(s, options).ok())
        .into_iter()
        .flatten()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_hosts_only_offer_literal_names_across_includes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let ssh = home.join(".ssh");
        assert!(load(home).is_empty());
        fs::create_dir_all(ssh.join("conf.d")).unwrap();
        fs::write(
            ssh.join("config"),
            r#"Host mini "studio" *.example !except ?lab -V # comment
  HostName mini.local
  User demo
Match exec "false"
  Include conf.d/*.conf "~/more hosts" missing
Host *
"#,
        )
        .unwrap();
        fs::write(ssh.join("conf.d/a.conf"), "host=mini dev\nInclude config").unwrap();
        fs::write(ssh.join("conf.d/b.conf"), "HOST = build").unwrap();
        fs::write(ssh.join("conf.d/skip"), "Host ignored").unwrap();
        fs::write(home.join("more hosts"), "Host lab").unwrap();
        assert_eq!(load(home), ["build", "dev", "lab", "mini", "studio"]);
    }
}
