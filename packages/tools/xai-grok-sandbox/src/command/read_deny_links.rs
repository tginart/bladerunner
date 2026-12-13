//! Purpose: Verify that every hard link of a read-denied file remains behind the read boundary.
//! Input: The exact kernel read-deny entries and bounded filesystem metadata walks.
//! Output: A refusal when a link or directory cannot be verified. File contents stay unread.

use super::policy::{DenyEntry, PolicyError};
#[cfg(unix)]
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
const MAX_ENTRIES: usize = 65_536;
#[cfg(unix)]
const MAX_DURATION: Duration = Duration::from_millis(500);

/// Purpose: Account for protected inode names before the command can start.
/// Input: The complete read-deny table. No file contents are opened.
/// Output: Success only when every observed link belongs to a read-denied name.
#[cfg(unix)]
pub(super) fn verify(denies: &[DenyEntry]) -> Result<(), PolicyError> {
    verify_with_limits(denies, MAX_ENTRIES, MAX_DURATION)
}

#[cfg(not(unix))]
pub(super) fn verify(_denies: &[DenyEntry]) -> Result<(), PolicyError> {
    Ok(())
}

#[cfg(unix)]
struct LinkedFile {
    count: u64,
    names: BTreeSet<PathBuf>,
}

#[cfg(unix)]
struct Walk {
    path: PathBuf,
    recurse: bool,
}

/// Purpose: Bound metadata work while it accounts for all denied names of each linked inode.
/// Input: Read-deny entries, an entry limit, and a time budget.
/// Output: An explicit refusal for incomplete walks or an unaccounted inode link.
#[cfg(unix)]
fn verify_with_limits(
    denies: &[DenyEntry],
    max_entries: usize,
    max_duration: Duration,
) -> Result<(), PolicyError> {
    let started = Instant::now();
    let mut visited = BTreeSet::new();
    let mut linked: BTreeMap<(u64, u64), LinkedFile> = BTreeMap::new();
    let mut entries = 0_usize;
    let normalized = denies.iter().map(normalize).collect::<Vec<_>>();
    let mut pending = VecDeque::new();
    for deny in &normalized {
        pending.push_back(seed(deny));
    }
    while let Some(walk) = pending.pop_front() {
        if !visited.insert((walk.path.clone(), walk.recurse)) {
            continue;
        }
        entries += 1;
        if entries > max_entries || started.elapsed() > max_duration {
            return Err(refusal(
                &walk.path,
                "metadata verification exceeded its bound",
            ));
        }
        let metadata = match std::fs::symlink_metadata(&walk.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(refusal(&walk.path, "metadata is unavailable")),
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_file() {
            if metadata.nlink() > 1 && normalized.iter().any(|deny| read_denied(deny, &walk.path)) {
                let row = linked
                    .entry((metadata.dev(), metadata.ino()))
                    .or_insert_with(|| LinkedFile {
                        count: metadata.nlink(),
                        names: BTreeSet::new(),
                    });
                row.count = row.count.max(metadata.nlink());
                row.names
                    .insert(super::canonical::canonical_path(&walk.path));
            }
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        let children = std::fs::read_dir(&walk.path)
            .map_err(|_| refusal(&walk.path, "a denied directory cannot be listed"))?;
        for child in children {
            let child = child
                .map_err(|_| refusal(&walk.path, "a denied directory entry is unavailable"))?;
            entries += 1;
            if entries > max_entries || started.elapsed() > max_duration {
                return Err(refusal(
                    &walk.path,
                    "metadata verification exceeded its bound",
                ));
            }
            let path = child.path();
            // A tree exception is already outside the denied region. Globs can require traversal before they match.
            let needed = normalized.iter().any(|deny| match deny {
                DenyEntry::TreeExcept { tree, except } => {
                    super::canonical::is_within(&path, tree)
                        && !super::canonical::is_within(&path, except)
                }
                DenyEntry::Path(root) => super::canonical::is_within(&path, root),
                DenyEntry::Glob { root, .. } => super::canonical::is_within(&path, root),
            });
            if !needed {
                continue;
            }
            let kind = child
                .file_type()
                .map_err(|_| refusal(&path, "file type is unavailable"))?;
            let recurse = walk.recurse || normalized.iter().any(|deny| read_denied(deny, &path));
            if !kind.is_symlink() && (recurse || !kind.is_dir()) {
                pending.push_back(Walk { path, recurse });
            }
        }
    }
    for row in linked.values() {
        if row.count > row.names.len() as u64 {
            return Err(refusal(
                row.names.first().expect("every inode has a denied name"),
                "a hard link exists outside the verified read-denied names",
            ));
        }
    }
    Ok(())
}

/// The kernel glob also denies descendants of a matching directory.
#[cfg(unix)]
fn read_denied(deny: &DenyEntry, path: &Path) -> bool {
    match deny {
        DenyEntry::Glob { .. } => path.ancestors().any(|ancestor| deny.covers(ancestor)),
        _ => deny.covers(path),
    }
}

#[cfg(unix)]
fn normalize(deny: &DenyEntry) -> DenyEntry {
    use super::canonical::canonical_path;
    match deny {
        DenyEntry::Path(path) => DenyEntry::Path(canonical_path(path)),
        DenyEntry::Glob { root, tail } => DenyEntry::Glob {
            root: canonical_path(root),
            tail: tail.clone(),
        },
        DenyEntry::TreeExcept { tree, except } => DenyEntry::TreeExcept {
            tree: canonical_path(tree),
            except: canonical_path(except),
        },
    }
}

/// Purpose: Start at the literal prefix and avoid recursive walks for one-level credential globs.
/// Input: A normalized deny entry.
/// Output: A directory or file to inspect, with the required traversal depth.
#[cfg(unix)]
fn seed(deny: &DenyEntry) -> Walk {
    match deny {
        DenyEntry::Path(path) => Walk {
            path: path.clone(),
            recurse: true,
        },
        DenyEntry::TreeExcept { tree, .. } => Walk {
            path: tree.clone(),
            recurse: true,
        },
        DenyEntry::Glob { root, tail } => {
            let mut path = root.clone();
            let mut pattern = false;
            let mut remainder = Vec::new();
            for component in Path::new(tail).components() {
                if component
                    .as_os_str()
                    .to_str()
                    .is_some_and(crate::deny::is_glob)
                {
                    pattern = true;
                }
                if pattern {
                    remainder.push(component.as_os_str());
                } else {
                    path.push(component.as_os_str());
                }
            }
            let recurse = remainder.len() > 1
                || remainder
                    .iter()
                    .any(|part| part.to_str().is_some_and(|part| part.contains("**")));
            Walk { path, recurse }
        }
    }
}

#[cfg(unix)]
fn refusal(path: &Path, reason: &str) -> PolicyError {
    PolicyError::ReadDenyUnverified {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unknown_alias_refuses_without_reading_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let denied = dir.path().join("denied");
        let alias = dir.path().join("alias");
        std::fs::write(&denied, "synthetic fixture").unwrap();
        std::fs::hard_link(&denied, &alias).unwrap();
        assert!(verify(&[DenyEntry::Path(denied.clone())]).is_err());
        assert!(
            verify(&[
                DenyEntry::Path(denied.clone()),
                DenyEntry::Path(denied.clone())
            ])
            .is_err()
        );
        assert!(verify(&[DenyEntry::Path(denied), DenyEntry::Path(alias)]).is_ok());
    }

    #[test]
    fn directory_exception_and_glob_cannot_account_for_an_allowed_alias() {
        let dir = tempfile::tempdir().unwrap();
        let except = dir.path().join("own");
        std::fs::create_dir(&except).unwrap();
        let denied = dir.path().join("credentials-test");
        let alias = except.join("alias");
        std::fs::write(&denied, "synthetic fixture").unwrap();
        std::fs::hard_link(&denied, &alias).unwrap();
        let glob = DenyEntry::Glob {
            root: dir.path().into(),
            tail: "credentials*".into(),
        };
        assert!(verify(&[glob.clone()]).is_err());
        assert!(
            verify(&[
                glob,
                DenyEntry::TreeExcept {
                    tree: dir.path().into(),
                    except
                }
            ])
            .is_err()
        );
    }

    #[test]
    fn incomplete_verification_refuses_and_one_level_globs_skip_unrelated_subtrees() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("sessions");
        std::fs::create_dir(&nested).unwrap();
        for index in 0..32 {
            std::fs::write(nested.join(index.to_string()), "fixture").unwrap();
        }
        let glob = DenyEntry::Glob {
            root: dir.path().into(),
            tail: "credentials*".into(),
        };
        assert!(verify_with_limits(&[glob], 8, Duration::from_secs(5)).is_ok());
        assert!(
            verify_with_limits(
                &[DenyEntry::Path(dir.path().into())],
                8,
                Duration::from_secs(5)
            )
            .is_err()
        );
    }
    #[test]
    fn credential_glob_directories_protect_every_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let protected = dir.path().join("credentials-store");
        std::fs::create_dir(&protected).unwrap();
        let file = protected.join("fixture");
        let alias = dir.path().join("alias");
        std::fs::write(&file, "synthetic fixture").unwrap();
        std::fs::hard_link(&file, &alias).unwrap();
        let glob = DenyEntry::Glob {
            root: dir.path().into(),
            tail: "credentials*".into(),
        };
        assert!(verify(&[glob.clone()]).is_err());
        std::fs::rename(alias, protected.join("second-name")).unwrap();
        assert!(verify(&[glob]).is_ok());
    }
}
