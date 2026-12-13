//! Purpose: Warm a bounded set of HTTP origins without provider credentials.
//! Input: An effective model base URL. Only its sanitized origin reaches the shared client.
//! Output: A bounded outcome and elapsed wall-clock time. Failed or cancelled work releases its claim.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::shared_http::PooledClient;

const PREWARM_TIMEOUT: Duration = Duration::from_secs(15);

const DRAIN_CAP_BYTES: usize = 64 * 1024;

const MAX_TRACKED_ORIGINS: usize = 32;

enum WarmState {
    InFlight,
    Warmed(Instant),
}

static WARM_STATE: LazyLock<Mutex<HashMap<String, WarmState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn warm_state() -> std::sync::MutexGuard<'static, HashMap<String, WarmState>> {
    WARM_STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
enum ClaimError {
    AlreadyClaimed,
    TrackerFull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrewarmOutcome {
    SharingDisabled,
    NoOrigin,
    ClientUnavailable,
    AlreadyClaimed,
    TrackerFull,
    Warmed,
    Truncated,
    Failed,
    TimedOut,
}

impl From<PrewarmOutcome> for &'static str {
    fn from(value: PrewarmOutcome) -> Self {
        match value {
            PrewarmOutcome::SharingDisabled => "sharing_disabled",
            PrewarmOutcome::NoOrigin => "no_origin",
            PrewarmOutcome::ClientUnavailable => "client_unavailable",
            PrewarmOutcome::AlreadyClaimed => "already_claimed",
            PrewarmOutcome::TrackerFull => "tracker_full",
            PrewarmOutcome::Warmed => "warmed",
            PrewarmOutcome::Truncated => "truncated",
            PrewarmOutcome::Failed => "failed",
            PrewarmOutcome::TimedOut => "timed_out",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrewarmReport {
    pub outcome: PrewarmOutcome,
    /// `i64`, not `u64`: the OTel exporter allowlist keeps i64 fields and drops u64.
    pub duration_ms: i64,
    pub origin: Option<String>,
}

fn elapsed_ms_since(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// Purpose: Warm a shared origin connection without provider credentials.
/// Input: The model base URL. Only its HTTP origin reaches the transport.
/// Output: A bounded outcome with elapsed wall-clock milliseconds.
pub async fn prewarm_transport(base_url: &str) -> PrewarmReport {
    prewarm_with_timeout(base_url, PREWARM_TIMEOUT).await
}

/// Purpose: Claim one origin and release its claim after failure or cancellation.
/// Input: The base URL and the total deadline.
/// Output: A report after the response drains or reaches its byte cap.
async fn prewarm_with_timeout(base_url: &str, timeout: Duration) -> PrewarmReport {
    let started = Instant::now();
    let report = |outcome: PrewarmOutcome, origin: Option<String>| PrewarmReport {
        outcome,
        duration_ms: elapsed_ms_since(started),
        origin,
    };
    let Some(origin) = endpoint_origin(base_url) else {
        tracing::debug!("sampler transport prewarm skipped: no dialable origin");
        return report(PrewarmOutcome::NoOrigin, None);
    };
    let client = match crate::shared_http::pooled_client() {
        PooledClient::SharingDisabled => {
            return report(PrewarmOutcome::SharingDisabled, Some(origin));
        }
        PooledClient::Unavailable(error) => {
            tracing::debug!(%error, "sampler transport prewarm skipped: shared client build failed");
            return report(PrewarmOutcome::ClientUnavailable, Some(origin));
        }
        PooledClient::Ready(client) => client,
    };
    let claim = match claim_origin(&origin) {
        Ok(claim) => claim,
        Err(ClaimError::AlreadyClaimed) => {
            return report(PrewarmOutcome::AlreadyClaimed, Some(origin));
        }
        Err(ClaimError::TrackerFull) => {
            tracing::debug!(%origin, "sampler transport prewarm skipped: tracker full");
            return report(PrewarmOutcome::TrackerFull, Some(origin));
        }
    };
    let result = tokio::time::timeout(timeout, dial_and_drain(&client, &origin)).await;
    let elapsed_ms = elapsed_ms_since(started);
    let outcome = match result {
        Ok(Ok((status, DrainOutcome::Pooled))) => {
            claim.commit();
            tracing::info!(%origin, %status, elapsed_ms, "sampler transport prewarmed");
            PrewarmOutcome::Warmed
        }
        Ok(Ok((status, DrainOutcome::CappedUnpooled))) => {
            drop(claim);
            tracing::info!(%origin, %status, elapsed_ms, "sampler transport prewarm truncated");
            PrewarmOutcome::Truncated
        }
        Ok(Err(error)) => {
            drop(claim);
            tracing::info!(%origin, %error, elapsed_ms, "sampler transport prewarm failed");
            PrewarmOutcome::Failed
        }
        Err(_) => {
            drop(claim);
            tracing::info!(
                %origin,
                timeout_secs = timeout.as_secs() as i64,
                elapsed_ms,
                "sampler transport prewarm timed out"
            );
            PrewarmOutcome::TimedOut
        }
    };
    PrewarmReport {
        outcome,
        duration_ms: elapsed_ms,
        origin: Some(origin),
    }
}

/// Purpose: Release an origin claim unless a completed dial commits it.
/// Input: The sanitized origin and the completion state.
/// Output: A bounded tracker entry with cancellation-safe lifetime.
#[must_use]
struct OriginClaim {
    origin: String,
    committed: bool,
}

impl OriginClaim {
    fn commit(mut self) {
        let origin = std::mem::take(&mut self.origin);
        self.committed = true;
        warm_state().insert(origin, WarmState::Warmed(Instant::now()));
    }
}

impl Drop for OriginClaim {
    fn drop(&mut self) {
        if !self.committed {
            warm_state().remove(&self.origin);
        }
    }
}

fn should_dial(state: Option<&WarmState>, now: Instant, idle_window: Duration) -> bool {
    match state {
        Some(WarmState::InFlight) => false,
        Some(WarmState::Warmed(at)) => now.duration_since(*at) >= idle_window,
        None => true,
    }
}

fn has_room_after_sweep(
    state: &mut HashMap<String, WarmState>,
    now: Instant,
    idle_window: Duration,
) -> bool {
    state.retain(|_, s| match s {
        WarmState::InFlight => true,
        WarmState::Warmed(at) => now.duration_since(*at) < idle_window,
    });
    state.len() < MAX_TRACKED_ORIGINS
}

/// Purpose: Allow at most one dial per origin during the pool idle window.
/// Input: A sanitized origin string.
/// Output: A cancellation-safe claim or a bounded-tracker rejection.
fn claim_origin(origin: &str) -> Result<OriginClaim, ClaimError> {
    let idle_window = crate::shared_http::pool_idle_timeout();
    let now = Instant::now();
    let mut state = warm_state();
    if !should_dial(state.get(origin), now, idle_window) {
        return Err(ClaimError::AlreadyClaimed);
    }
    if state.len() >= MAX_TRACKED_ORIGINS && !has_room_after_sweep(&mut state, now, idle_window) {
        return Err(ClaimError::TrackerFull);
    }
    state.insert(origin.to_owned(), WarmState::InFlight);
    Ok(OriginClaim {
        origin: origin.to_owned(),
        committed: false,
    })
}

enum DrainOutcome {
    Pooled,
    CappedUnpooled,
}

/// Purpose: Complete a credential-free dial without an unbounded response body.
/// Input: The shared client and sanitized origin.
/// Output: The response status and whether the connection can enter the pool.
async fn dial_and_drain(
    client: &reqwest::Client,
    origin: &str,
) -> reqwest::Result<(reqwest::StatusCode, DrainOutcome)> {
    // Redirects may be followed, but hyper pools the origin's connection before following, so the dial still warms it.
    let mut response = client.get(origin).send().await?;
    let status = response.status();
    let pools_at_handshake = response.version() >= reqwest::Version::HTTP_2;
    let mut drained = 0usize;
    // h1 pools a connection only once its body reaches EOF; h2 pools at the handshake.
    while let Some(chunk) = response.chunk().await? {
        drained = drained.saturating_add(chunk.len());
        if drained > DRAIN_CAP_BYTES {
            let outcome = if pools_at_handshake {
                DrainOutcome::Pooled
            } else {
                DrainOutcome::CappedUnpooled
            };
            return Ok((status, outcome));
        }
    }
    Ok((status, DrainOutcome::Pooled))
}

fn endpoint_origin(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

enum WarmLookup {
    Warmed(Duration),
    InFlight,
    Absent,
}

fn warm_lookup(origin: &str, now: Instant) -> WarmLookup {
    match warm_state().get(origin) {
        Some(WarmState::Warmed(at)) => WarmLookup::Warmed(now.duration_since(*at)),
        Some(WarmState::InFlight) => WarmLookup::InFlight,
        None => WarmLookup::Absent,
    }
}

pub(crate) use first_use::note_first_sampling_use;

mod first_use {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use super::WarmLookup;

    const MAX_FIRST_USE_ORIGINS: usize = 32;

    static FIRST_USE_NOTED: LazyLock<Mutex<HashSet<String>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));

    fn first_use_noted() -> std::sync::MutexGuard<'static, HashSet<String>> {
        FIRST_USE_NOTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Warm freshness at first use, not observed pool reuse — reqwest
    /// exposes no pool-hit signal.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Freshness {
        Fresh,
        Stale,
        Pending,
        Absent,
    }

    impl From<Freshness> for &'static str {
        fn from(value: Freshness) -> Self {
            match value {
                Freshness::Fresh => "warm_fresh",
                Freshness::Stale => "warm_stale",
                Freshness::Pending => "warm_pending",
                Freshness::Absent => "warm_absent",
            }
        }
    }

    pub(super) fn classify_first_use(
        lookup: WarmLookup,
        idle_window: Duration,
    ) -> (Freshness, Option<i64>) {
        match lookup {
            WarmLookup::Warmed(age) => (
                if age < idle_window {
                    Freshness::Fresh
                } else {
                    Freshness::Stale
                },
                Some(i64::try_from(age.as_millis()).unwrap_or(i64::MAX)),
            ),
            WarmLookup::InFlight => (Freshness::Pending, None),
            WarmLookup::Absent => (Freshness::Absent, None),
        }
    }

    /// Purpose: Record warm freshness once per origin without claiming a pool hit.
    /// Input: The effective model base URL.
    /// Output: One bounded telemetry record.
    pub(crate) fn note_first_sampling_use(base_url: &str) {
        let Some(origin) = super::endpoint_origin(base_url) else {
            return;
        };
        {
            let mut noted = first_use_noted();
            if noted.contains(&origin) {
                return;
            }
            if noted.len() >= MAX_FIRST_USE_ORIGINS
                && let Some(victim) = noted.iter().next().cloned()
            {
                noted.remove(&victim);
            }
            noted.insert(origin.clone());
        }
        let idle_window = crate::shared_http::pool_idle_timeout();
        let (freshness, age_at_first_use_ms) =
            classify_first_use(super::warm_lookup(&origin, Instant::now()), idle_window);
        let span = tracing::info_span!(
            parent: None,
            "sampler.transport_prewarm_first_use",
            endpoint = tracing::field::Empty,
            freshness = tracing::field::Empty,
            age_at_first_use_ms = tracing::field::Empty,
        );
        span.record("endpoint", origin.as_str());
        span.record("freshness", <&'static str>::from(freshness));
        if let Some(age_at_first_use_ms) = age_at_first_use_ms {
            span.record("age_at_first_use_ms", age_at_first_use_ms);
        }
    }
}

#[cfg(test)]
#[path = "prewarm_tests.rs"]
mod tests;
