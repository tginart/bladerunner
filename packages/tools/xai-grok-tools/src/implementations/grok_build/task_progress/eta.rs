//! Purpose: Detect a stale task ETA from the time between agent reports.
//! Input: Accepted reports and a monotonic clock.
//! Output: A private reminder for the next model call. The bar does not move.

use std::time::{Duration, Instant};

use super::ProgressReport;

const REMINDER_INTERVAL: Duration = Duration::from_secs(60);
const MIN_DRIFT_S: f64 = 10.0;
const MAX_RELATIVE_DRIFT: f64 = 0.25;

/// Purpose: Measure wall time across tools, model calls and verification.
/// Input: One job's first and latest reports.
/// Output: A time estimate for comparison with the agent's latest ETA.
pub struct ProgressTiming {
    title: String,
    started_at: Instant,
    start_percent: u8,
    reported_at: Instant,
    percent: u8,
    eta_seconds: Option<u32>,
    projected_seconds: Option<u64>,
    last_reminder: Option<Instant>,
}

impl ProgressTiming {
    /// Purpose: Estimate time left only when new work completes.
    /// Input: The prior clock, current report and time of receipt.
    /// Output: A new pace after a correction. Only a new job resets the cooldown.
    pub(super) fn observe(previous: Option<Self>, report: &ProgressReport, now: Instant) -> Self {
        let mut timing = previous
            .filter(|p| p.title == report.title)
            .unwrap_or_else(|| Self {
                title: report.title.clone(),
                started_at: now,
                start_percent: report.percent,
                reported_at: now,
                percent: report.percent,
                eta_seconds: None,
                projected_seconds: None,
                last_reminder: None,
            });
        if report.percent < timing.percent {
            timing.started_at = now;
            timing.start_percent = report.percent;
        }
        // An ETA-only correction must not trigger another pace reminder.
        timing.projected_seconds = (report.percent > timing.percent).then(|| {
            let elapsed = now.duration_since(timing.started_at).as_secs_f64();
            let completed = f64::from(report.percent - timing.start_percent);
            let left = f64::from(100 - report.percent);
            (elapsed * left / completed).round() as u64
        });
        timing.reported_at = now;
        timing.percent = report.percent;
        timing.eta_seconds = report.eta_seconds;
        timing
    }

    /// Purpose: Request one correction per estimate and at most one per minute.
    /// Input: The time just before the next model request.
    /// Output: Numeric evidence only. Keep tool-supplied text out of system messages.
    pub fn take_reminder(&mut self, now: Instant) -> Option<String> {
        let eta = u64::from(self.eta_seconds?);
        if self
            .last_reminder
            .is_some_and(|last| now.duration_since(last) < REMINDER_INTERVAL)
        {
            return None;
        }
        let age = now.duration_since(self.reported_at).as_secs();
        let reason = if age >= eta {
            format!("The last ETA of {eta}s expired {}s ago.", age - eta)
        } else {
            let projected = self.projected_seconds?;
            let drift = projected.abs_diff(eta) as f64;
            if drift < MIN_DRIFT_S || drift <= eta as f64 * MAX_RELATIVE_DRIFT {
                return None;
            }
            format!(
                "At the last milestone, the observed pace suggested {projected}s left \
                 versus your estimate of {eta}s. That report was {age}s ago."
            )
        };
        self.last_reminder = Some(now);
        self.eta_seconds = None;
        Some(format!(
            "Task progress is {}% overall. {reason} Reassess the remaining work, \
             including model calls and verification. Use report_progress to revise \
             etaSeconds, or omit it if unknown. Advance only on verified results.",
            self.percent
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(percent: u8, eta_seconds: Option<u32>) -> ProgressReport {
        ProgressReport {
            title: "Untrusted job title".into(),
            percent,
            eta_seconds,
            detail: None,
            step: None,
            stopped: false,
        }
    }

    #[test]
    fn task_progress_counts_inference_time_without_advancing_the_bar() {
        let start = Instant::now();
        let first = ProgressTiming::observe(None, &report(0, Some(40)), start);
        let now = start + Duration::from_secs(21);
        let mut next = ProgressTiming::observe(Some(first), &report(30, Some(28)), now);
        let text = next.take_reminder(now).unwrap();
        assert!(text.contains("30% overall"));
        assert!(text.contains("49s left"));
        assert!(!text.contains("Untrusted"));
        assert!(next.take_reminder(now + Duration::from_secs(100)).is_none());
    }

    #[test]
    fn task_progress_checks_both_drift_limits_in_both_directions() {
        let start = Instant::now();
        for (elapsed, eta, expected) in [
            (50, 40, false), // Exactly 25%.
            (51, 40, true),
            (20, 30, true),
            (19, 10, false), // Less than 10 seconds.
        ] {
            let first = ProgressTiming::observe(None, &report(0, Some(60)), start);
            let now = start + Duration::from_secs(elapsed);
            let mut next = ProgressTiming::observe(Some(first), &report(50, Some(eta)), now);
            assert_eq!(next.take_reminder(now).is_some(), expected);
        }
    }

    #[test]
    fn task_progress_correction_resets_pace_but_keeps_cooldown() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut timing = ProgressTiming::observe(None, &report(40, Some(2)), start);
        assert!(timing.take_reminder(at(2)).is_some());
        timing = ProgressTiming::observe(Some(timing), &report(35, Some(2)), at(3));
        assert!(timing.take_reminder(at(5)).is_none());
        timing = ProgressTiming::observe(Some(timing), &report(36, Some(2)), at(6));
        assert_eq!(timing.projected_seconds, Some(192));
        assert!(timing.take_reminder(at(61)).is_none());
        assert!(timing.take_reminder(at(62)).is_some());
    }

    #[test]
    fn task_progress_expiration_cooldown_and_replacement() {
        let start = Instant::now();
        let mut timing = ProgressTiming::observe(None, &report(25, Some(10)), start);
        assert!(
            timing
                .take_reminder(start + Duration::from_secs(9))
                .is_none()
        );
        let now = start + Duration::from_secs(10);
        assert!(timing.take_reminder(now).unwrap().contains("expired"));
        timing = ProgressTiming::observe(Some(timing), &report(25, Some(5)), now);
        assert!(
            timing
                .take_reminder(now + Duration::from_secs(59))
                .is_none()
        );
        assert!(
            timing
                .take_reminder(now + Duration::from_secs(60))
                .is_some()
        );
        let later = now + Duration::from_secs(61);
        let mut new_job = report(50, Some(3));
        new_job.title = "Another job".into();
        timing = ProgressTiming::observe(Some(timing), &new_job, later);
        assert!(timing.take_reminder(later).is_none());
        assert!(
            timing
                .take_reminder(later + Duration::from_secs(3))
                .is_some()
        );
        timing = ProgressTiming::observe(Some(timing), &report(0, None), later);
        assert!(
            timing
                .take_reminder(later + Duration::from_secs(300))
                .is_none()
        );
    }
}
