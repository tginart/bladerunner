//! Purpose: Share release requests across CLI processes and the standalone installer.
//! Input: A validated release URL and the expected response type.
//! Output: A bounded response file. The ledger contains no credentials.
//! Each slot has one body and an atomic receipt. All readers hold the same OS lock.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{
    MAX_ARCHIVE_BYTES, MAX_MANIFEST_BYTES, TempArtifact, UpdateSource, bladerunner_home,
    http_client, now_unix, reject_symlink, response_bytes_limited, write_state_bytes_atomic,
};

const CACHE_SECONDS: u64 = 600;

pub(super) enum Resource<'a> {
    Latest,
    Tag,
    Checksums,
    Archive(&'a str),
}

/// Purpose: Coordinate release downloads for one update source and credential.
/// Input: The update source and local install root. Output: Verified release responses.
pub(super) struct ReleaseRequests {
    scope: &'static str,
    origin_key: String,
    client: reqwest::Client,
    token: Option<String>,
    directory: PathBuf,
}

impl ReleaseRequests {
    pub(super) async fn new(source: &UpdateSource) -> Result<Self> {
        let home = bladerunner_home();
        reject_symlink(&home, "install root")?;
        let directory = home.join("release-requests");
        reject_symlink(&directory, "release request ledger")?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(&directory)?;
        let token = if source.allow_insecure_local {
            None
        } else {
            github_token(
                [
                    std::env::var("GITHUB_TOKEN").ok(),
                    std::env::var("GH_TOKEN").ok(),
                ],
                Path::new("gh"),
            )
            .await
        };
        let scope = if token.is_some() {
            "authenticated"
        } else {
            "anonymous"
        };
        let origin_key = format!(
            "{:x}",
            Sha256::digest(format!(
                "{scope}\n{}\n{}",
                source.api_base,
                token.as_deref().unwrap_or("")
            ))
        );
        Ok(Self {
            scope,
            origin_key,
            client: http_client(source)?,
            token,
            directory,
        })
    }

    /// Purpose: Read a fresh response or make one request on behalf of all waiters.
    /// Input: A validated endpoint and a resource slot.
    /// Output: An open file that remains valid if a later request replaces the slot.
    pub(super) async fn get(&self, url: &str, resource: Resource<'_>) -> Result<File> {
        let (slot, accept, limit, expected) = match resource {
            Resource::Latest => (
                "latest",
                "application/vnd.github+json",
                MAX_MANIFEST_BYTES,
                "",
            ),
            Resource::Tag => ("tag", "application/vnd.github+json", MAX_MANIFEST_BYTES, ""),
            Resource::Checksums => ("sums", "application/octet-stream", MAX_MANIFEST_BYTES, ""),
            Resource::Archive(sha) => (
                "archive",
                "application/octet-stream",
                MAX_ARCHIVE_BYTES,
                sha,
            ),
        };
        let key = format!(
            "{:x}",
            Sha256::digest(format!("{}\n{url}\n{expected}", self.origin_key))
        );
        let receipt = self.directory.join(format!("{slot}.receipt"));
        let body = self.directory.join(format!("{slot}.body"));
        let cooldown = self.directory.join(format!("{}.cooldown", self.scope));
        let _lock = request_lock(self.directory.join("ledger.lock")).await?;
        reject_symlink(&body, "cached release response")?;
        let now = now_unix();
        if deadline(&receipt, &key)? > now && body.is_file() {
            let file = File::open(&body)?;
            if file.metadata()?.len() <= limit {
                return Ok(file);
            }
        }
        let until = deadline(&cooldown, &self.origin_key)?;
        if until > now {
            bail!(
                "release requests are paused for {}s after a GitHub rate limit",
                until - now
            );
        }
        let attempt = self.directory.join(format!("{slot}.attempt"));
        let until = deadline(&attempt, &key)?;
        if until > now {
            bail!(
                "recent {slot} request has no cached result; retry in {}s",
                until - now
            );
        }
        reserve_request(
            &self.directory.join(format!("{}.window", self.scope)),
            now,
            if self.token.is_some() { 120 } else { 30 },
        )?;
        record(&attempt, &key, now + 10)?;
        let timeout = if matches!(resource, Resource::Archive(_)) {
            super::REQUEST_TIMEOUT
        } else {
            Duration::from_secs(30)
        };
        let response = self.fetch(url, accept, &cooldown, timeout).await?;
        let tmp = self.directory.join("pending.body");
        // A killed downloader can leave one partial file. The lock permits its removal.
        if tmp.exists() || tmp.is_symlink() {
            fs::remove_file(&tmp)?;
        }
        let guard = TempArtifact::new_file(tmp.clone());
        save_response(response, &tmp, limit, expected).await?;
        // A crash between the body replacement and the new receipt must cause a miss.
        if receipt.exists() {
            fs::remove_file(&receipt)?;
        }
        fs::rename(&tmp, &body)?;
        guard.keep();
        record(&receipt, &key, now_unix() + CACHE_SECONDS)?;
        fs::remove_file(attempt)?;
        Ok(File::open(body)?)
    }

    /// Purpose: Send a release request and persist GitHub's retry deadline.
    /// Input: The validated URL, media type, and cooldown receipt.
    /// Output: A successful response or an error with the server status.
    async fn fetch(
        &self,
        url: &str,
        accept: &str,
        cooldown: &Path,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        let mut request = self
            .client
            .get(url)
            .header("Accept", accept)
            .timeout(timeout);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        let status = response.status();
        let headers = response.headers().clone();
        if status.is_success() {
            if let Some(until) = rate_limit_deadline(status.as_u16(), &headers, "", now_unix()) {
                record(cooldown, &self.origin_key, until)?;
            }
            return Ok(response);
        }
        let error = response_bytes_limited(response, 4096)
            .await
            .unwrap_or_default();
        let detail = String::from_utf8_lossy(&error);
        if let Some(until) = rate_limit_deadline(status.as_u16(), &headers, &detail, now_unix()) {
            record(cooldown, &self.origin_key, until)?;
            bail!(
                "GitHub rate limited the release request (HTTP {status}); retry in {}s",
                until.saturating_sub(now_unix())
            );
        }
        bail!(
            "Bladerunner release request failed with HTTP {status}: {}",
            detail.trim()
        );
    }
}

/// Purpose: Use an explicit credential first, then the active github.com CLI account.
/// Input: The process environment and the GitHub CLI credential store.
/// Output: A token or anonymous access when no login is available.
async fn github_token(explicit: [Option<String>; 2], gh: &Path) -> Option<String> {
    for value in explicit.into_iter().flatten() {
        if !value.trim().is_empty() {
            return Some(value.trim().to_owned());
        }
    }
    let mut command = tokio::process::Command::new(gh);
    command
        .args(["auth", "token", "--hostname", "github.com"])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .ok()?
        .ok()?;
    let token = std::str::from_utf8(&output.stdout).ok()?.trim();
    (output.status.success() && !token.is_empty()).then(|| token.to_owned())
}

async fn request_lock(path: PathBuf) -> Result<File> {
    reject_symlink(&path, "release request lock")?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn record(path: &Path, key: &str, until: u64) -> Result<()> {
    write_state_bytes_atomic(path, format!("{until} {key}\n").as_bytes())
}

fn deadline(path: &Path, key: &str) -> Result<u64> {
    reject_symlink(path, "release request receipt")?;
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    Ok(text
        .trim()
        .split_once(' ')
        .filter(|(_, saved)| *saved == key)
        .and_then(|(until, _)| until.parse().ok())
        .unwrap_or(0))
}

/// Purpose: Count real network attempts in a rolling hour, including failed attempts.
/// Input: The ledger path under the request lock, current time, and request allowance.
/// Output: A reservation, or the wait time until the oldest reservation expires.
fn reserve_request(path: &Path, now: u64, limit: usize) -> Result<()> {
    reject_symlink(path, "request window")?;
    let previous = match fs::read_to_string(path) {
        Ok(previous) => previous,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut timestamps = Vec::new();
    for line in previous.lines() {
        let at: u64 = line.parse().context("invalid release request window")?;
        if at <= now && now - at < 3600 {
            timestamps.push(at);
        }
    }
    if timestamps.len() >= limit {
        bail!(
            "Bladerunner's update request budget is exhausted; retry in {}s",
            3600 - (now - timestamps[0])
        );
    }
    timestamps.push(now);
    let window: String = timestamps.iter().map(|at| format!("{at}\n")).collect();
    write_state_bytes_atomic(path, window.as_bytes())
}

/// Purpose: Determine when GitHub permits another request.
/// Input: Status, response headers, error text, and current Unix time.
/// Output: A deadline for primary or secondary limits, including the last successful request.
fn rate_limit_deadline(
    status: u16,
    headers: &reqwest::header::HeaderMap,
    detail: &str,
    now: u64,
) -> Option<u64> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
    let drained = number("x-ratelimit-remaining") == Some(0);
    if !matches!(status, 403 | 429) && !((200..300).contains(&status) && drained) {
        return None;
    }
    let retry = number("retry-after");
    if status != 429
        && !drained
        && retry.is_none()
        && !detail.to_ascii_lowercase().contains("rate limit")
    {
        return None;
    }
    let reset = if drained {
        number("x-ratelimit-reset")
    } else {
        None
    };
    let deadline = now
        .saturating_add(retry.unwrap_or(0))
        .max(reset.unwrap_or(0));
    Some(if deadline > now {
        deadline
    } else {
        now.saturating_add(60)
    })
}

/// Purpose: Store a complete bounded response before its receipt becomes visible.
/// Input: The HTTP response, a new file path, a size limit, and an optional SHA-256.
/// Output: A complete file. An archive with the wrong digest returns an error.
async fn save_response(
    response: reqwest::Response,
    path: &Path,
    limit: u64,
    expected: &str,
) -> Result<()> {
    if response.content_length().is_some_and(|n| n > limit) {
        bail!("release response exceeds {limit} bytes");
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .await?;
    let mut stream = response.bytes_stream();
    let mut size = 0u64;
    let mut sha = Sha256::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size += chunk.len() as u64;
        if size > limit {
            bail!("release response exceeds {limit} bytes");
        }
        if !expected.is_empty() {
            sha.update(&chunk);
        }
        file.write_all(&chunk).await?;
    }
    file.flush()
        .await
        .context("saving cached release response")?;
    if !expected.is_empty() && format!("{:x}", sha.finalize()) != expected {
        bail!("SHA-256 mismatch for Bladerunner release archive");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn github_login_is_optional_and_explicit_tokens_take_precedence() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let gh = temp.path().join("gh");
        assert!(github_token([None, None], &gh).await.is_none());
        fs::write(&gh, "#!/bin/sh\n[ \"$*\" = 'auth token --hostname github.com' ] || exit 1\nprintf saved-login\n").unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
        for (values, expected) in [
            ([None, None], "saved-login"),
            ([Some(" ".into()), Some("gh-env".into())], "gh-env"),
            (
                [Some("primary".into()), Some("secondary".into())],
                "primary",
            ),
        ] {
            assert_eq!(github_token(values, &gh).await.as_deref(), Some(expected));
        }
        fs::write(&gh, "#!/bin/sh\nexit 1\n").unwrap();
        assert!(github_token([None, None], &gh).await.is_none());
    }

    #[test]
    fn distinguish_permission_errors_and_obey_the_longer_reset() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(
            rate_limit_deadline(403, &headers, "permission denied", 100),
            None
        );
        assert_eq!(
            rate_limit_deadline(403, &headers, "secondary rate limit", 100),
            Some(160)
        );
        headers.insert("retry-after", "90".parse().unwrap());
        headers.insert("x-ratelimit-reset", "300".parse().unwrap());
        assert_eq!(rate_limit_deadline(429, &headers, "", 100), Some(190));
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        assert_eq!(rate_limit_deadline(403, &headers, "", 100), Some(300));
        assert_eq!(rate_limit_deadline(200, &headers, "", 100), Some(300));
    }
}
