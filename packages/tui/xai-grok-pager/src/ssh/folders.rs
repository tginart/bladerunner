//! Purpose: List one remote folder before setup or a chat transfer.
//! Input: A validated SSH destination and a literal POSIX path.
//! Output: The current path and child folders. No remote CLI is necessary.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;

use super::transport::{Connection, MAX_REPLY_BYTES};

// The shell expands only fixed globs. NUL separates records even for unusual names.
const LIST: &str = r#"enter_folder "$1"
[ -r . ] && [ -x . ] || exit 1
case "$PWD" in
    "$HOME") here='~' ;;
    "$HOME"/*) here="~/${PWD#"$HOME"/}" ;;
    *) here=$PWD ;;
esac
printf 'folders-v1\000%s\000' "$here"
for path in ./* ./.[!.]* ./..?*; do
    [ -d "$path" ] || continue
    kind=d
    if [ -L "$path" ]; then kind=l
    elif [ -e "$path/.git" ]; then kind=g
    fi
    access=r
    if [ ! -x "$path" ] || [ ! -r "$path" ]; then access=-
    elif [ -w "$path" ]; then access=w
    fi
    printf '%s%s%s\000' "$kind" "$access" "${path#./}"
done"#;

pub(crate) struct Directory {
    pub path: String,
    pub folders: Vec<Folder>,
}

pub(crate) struct Folder {
    pub name: String,
    pub kind: &'static str,
    pub access: &'static str,
}

/// Purpose: Cancel the SSH child if the user leaves this page.
/// Input: A connection for this browser and the requested path.
/// Output: One result for this page only.
pub(crate) fn list(ssh: Arc<Connection>, path: String) -> oneshot::Receiver<Result<Directory>> {
    let (mut tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let request = tokio::time::timeout(Duration::from_secs(20), read(&ssh, &path));
        tokio::select! {
            _ = tx.closed() => {}
            reply = request => {
                let result = reply.context("Folder request timed out").and_then(|r| r);
                let _ = tx.send(result);
            }
        }
    });
    rx
}

/// Purpose: Bound the host reply and keep SSH off the terminal.
/// Input: An SSH command with a literal folder argument. Output: A single directory.
#[allow(
    clippy::disallowed_methods,
    reason = "The SSH child dies on cancellation"
)]
async fn read(ssh: &Connection, path: &str) -> Result<Directory> {
    let command = ssh.command("-T", LIST, &[path])?;
    let mut child = tokio::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Cannot start ssh")?;
    let mut data = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(MAX_REPLY_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .await?;
    ensure!(
        data.len() <= MAX_REPLY_BYTES,
        "Too many folders. Type a more specific path."
    );
    let status = child.wait().await?;
    ensure!(
        status.code() != Some(255),
        "SSH failed. Check access with /ssh check."
    );
    ensure!(
        status.success(),
        "Cannot list this folder. Check the path and permissions."
    );
    parse(&data)
}

/// Purpose: Never present a modified file name as the destination.
/// Input: NUL-delimited records from the host. Output: Literal, single-line names.
fn parse(bytes: &[u8]) -> Result<Directory> {
    let data = bytes
        .strip_prefix(b"folders-v1\0")
        .and_then(|b| b.strip_suffix(&[0]))
        .context("Invalid folder reply")?;
    let mut fields = data.split(|b| *b == 0);
    let path = std::str::from_utf8(fields.next().unwrap())?;
    ensure!(
        (path.starts_with('/') || path == "~" || path.starts_with("~/"))
            && path.len() <= 4096
            && safe_text(path),
        "Invalid remote path"
    );
    let mut folders = Vec::new();
    for field in fields {
        let [kind, access, name @ ..] = field else {
            anyhow::bail!("Incomplete folder reply");
        };
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        if matches!(name, "" | "." | "..") || name.contains('/') || !safe_text(name) {
            continue;
        }
        folders.push(Folder {
            name: name.into(),
            kind: match kind {
                b'g' => "Git repo",
                b'l' => "Link",
                b'd' => "Folder",
                _ => anyhow::bail!("Invalid folder type"),
            },
            access: match access {
                b'w' => "Read/write",
                b'r' => "Read only",
                b'-' => "Restricted",
                _ => anyhow::bail!("Invalid folder access"),
            },
        });
    }
    folders.sort_by_cached_key(|f| f.name.to_lowercase());
    Ok(Directory {
        path: path.into(),
        folders,
    })
}

fn safe_text(text: &str) -> bool {
    !text.contains(|c: char| {
        c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_folder_reply_rejects_banners_and_unsafe_names() {
        assert!(parse(b"welcome\nfolders-v1\0/home\0").is_err());
        assert!(parse(b"folders-v1\0relative\0").is_err());
        assert!(parse(b"folders-v1\0/home\0dwcut").is_err());
        let directory =
            parse(b"folders-v1\0/\0dw..\0dwa/b\0dw\x1b[0m\0dwbad\nname\0dw\xff\0drok\0").unwrap();
        assert_eq!(directory.folders.len(), 1);
        assert_eq!(directory.folders[0].name, "ok");
    }

    #[cfg(unix)]
    #[test]
    fn ssh_folders_use_the_same_literal_path_as_launch() -> Result<()> {
        use std::fs;
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let home = tempfile::tempdir()?;
        let name = "repo's $(echo bad); $HOME";
        let dir = home.path().join(name);
        fs::create_dir_all(dir.join("项目 files/.git"))?;
        fs::create_dir(dir.join(".hidden"))?;
        fs::write(dir.join("README"), "ignore")?;
        symlink("项目 files", dir.join("alias"))?;
        let ssh = Connection::new("studio")?;
        let command = ssh.command("-T", LIST, &[&format!("~/{name}")])?;
        let reply = Command::new("sh")
            .arg("-c")
            .arg(command.get_args().last().unwrap())
            .env("HOME", home.path())
            .output()?;
        assert!(reply.status.success(), "{:?}", reply.stderr);
        let directory = parse(&reply.stdout)?;
        assert_eq!(directory.path, format!("~/{name}"));
        let rows: Vec<_> = directory
            .folders
            .iter()
            .map(|f| (f.name.as_str(), f.kind))
            .collect();
        assert_eq!(
            rows,
            [
                (".hidden", "Folder"),
                ("alias", "Link"),
                ("项目 files", "Git repo")
            ]
        );
        Ok(())
    }
}
