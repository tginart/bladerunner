// Terminal backports adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
//! Shared startup terminal-probe primitive: write a query, and (OSC 11
//! only) raw-fd poll/read stdin until a terminator or deadline.
//! XTVERSION uses only `write_query`;
//! its reply is handled by the event loop's response filter.
//!
//! Safety invariants (timed-read path):
//! - Startup-only: must run before crossterm's `EventStream` exists (both
//!   compete for stdin).
//! - Keystrokes typed inside the read window are consumed and dropped — no
//!   portable re-injection exists (TIOCSTI is blocked); accepted loss.

#[cfg(not(unix))]
use std::io::Write;
#[cfg(unix)]
use std::time::Duration;

/// Bounds the reply buffer against terminals that stream without a terminator.
#[cfg(unix)]
pub(crate) const MAX_PROBE_RESPONSE: usize = 256;

/// Hard cap on post-deadline consumption of an in-flight reply.
#[cfg(unix)]
const LATE_REPLY_GRACE: Duration = Duration::from_millis(100);

/// Per-byte quiet window during the grace period.
#[cfg(unix)]
const LATE_REPLY_QUIET_MS: i32 = 25;

/// Write a probe query via the shared stderr lock; `false` if the TUI fd is
/// not a TTY or the write fails.
pub(crate) fn write_query(query: &[u8]) -> bool {
    #[cfg(unix)]
    {
        write_query_until(
            query,
            std::time::Instant::now() + Duration::from_millis(100),
        )
    }
    #[cfg(not(unix))]
    {
        use std::io::IsTerminal;
        xai_grok_shared::stderr::with_locked_stderr(|stderr| {
            stderr.is_terminal()
                && stderr
                    .write_all(query)
                    .and_then(|()| stderr.flush())
                    .is_ok()
        })
    }
}

/// [`write_query`] under one `deadline`: both the stderr lock wait (a wedged writer thread may hold it) and the write are
/// bounded, so a terminal that stopped reading cannot hang teardown. `false` means the caller must not wait for a reply.
#[cfg(unix)]
pub(crate) fn write_query_until(query: &[u8], deadline: std::time::Instant) -> bool {
    use std::io::IsTerminal;
    use std::os::unix::io::AsRawFd;

    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    xai_grok_shared::stderr::try_with_locked_stderr_for(remaining, |stderr| {
        stderr.is_terminal() && write_all_until(stderr.as_raw_fd(), query, deadline)
    })
    .unwrap_or(false)
}

/// Nonblocking write of all of `buf` before `deadline`; `false` on the deadline or any error other than `EINTR`/`EAGAIN`.
#[cfg(unix)]
/// Purpose: This function writes a terminal query under one deadline.
/// Input: A descriptor, query bytes and an absolute deadline.
/// Output: True only when all bytes reach the descriptor.
fn write_all_until(fd: i32, buf: &[u8], deadline: std::time::Instant) -> bool {
    use std::io::ErrorKind;

    let Some(_nonblocking) = NonblockingGuard::set(fd) else {
        return false;
    };
    let mut rest = buf;
    while !rest.is_empty() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: pfd is a valid pollfd struct with a valid fd.
        let ready = unsafe { libc::poll(&mut pfd, 1, remaining_millis_ceil(remaining)) };
        if ready < 0 {
            if last_errno_is_eintr() {
                continue;
            }
            return false;
        }
        // A `poll` timeout may still be short of the deadline; the loop head decides
        if ready == 0 {
            continue;
        }
        // SAFETY: rest is a valid, initialized buffer of the given length for the duration of the call.
        let written = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if written < 0 {
            match std::io::Error::last_os_error().kind() {
                ErrorKind::Interrupted | ErrorKind::WouldBlock => continue,
                _ => return false,
            }
        }
        let Ok(count) = usize::try_from(written) else {
            return false;
        };
        let Some(unwritten) = rest.get(count..) else {
            return false;
        };
        rest = unwritten;
    }
    true
}

/// `O_NONBLOCK` on `fd` until drop. File-status flags live on the open file description, which the dup'd render fd shares
/// with `TUI_STDERR_FD` and usually with fds 0/1/2, so the flag must be gone before the drain's blocking reads; the stderr
/// lock held by the caller and the already joined writer thread mean nobody else writes meanwhile.
#[cfg(unix)]
struct NonblockingGuard {
    fd: i32,
    original_flags: i32,
}

#[cfg(unix)]
impl NonblockingGuard {
    fn set(fd: i32) -> Option<Self> {
        let original_flags = file_status_flags(fd)?;
        if original_flags & libc::O_NONBLOCK == 0 {
            // SAFETY: F_SETFL with a flag word derived from F_GETFL on the same fd.
            let set = unsafe { libc::fcntl(fd, libc::F_SETFL, original_flags | libc::O_NONBLOCK) };
            if set < 0 {
                return None;
            }
        }
        Some(NonblockingGuard { fd, original_flags })
    }
}

#[cfg(unix)]
impl Drop for NonblockingGuard {
    fn drop(&mut self) {
        loop {
            // SAFETY: restores the flag word read by F_GETFL on the same fd.
            if unsafe { libc::fcntl(self.fd, libc::F_SETFL, self.original_flags) } >= 0 {
                return;
            }
            if last_errno_is_eintr() {
                continue;
            }
            // tracing never takes the stderr lock, so this is safe while the caller still holds it
            let error = std::io::Error::last_os_error();
            tracing::warn!(fd = self.fd, %error, "could not restore tty file-status flags");
            return;
        }
    }
}

#[cfg(unix)]
fn file_status_flags(fd: i32) -> Option<i32> {
    // SAFETY: F_GETFL takes no argument and only reads the descriptor's flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    (flags >= 0).then_some(flags)
}

/// Rounded up, so a `poll` timeout never expires before the deadline itself.
#[cfg(unix)]
fn remaining_millis_ceil(remaining: Duration) -> i32 {
    let has_fraction = !remaining.subsec_nanos().is_multiple_of(1_000_000);
    let millis = remaining.as_millis() + u128::from(has_fraction);
    millis.min(i32::MAX as u128) as i32
}

/// Read stdin until `is_terminated`, the size cap, or the deadline.
///
/// Returns `Some(buf)` whenever bytes were consumed (even partial, so a
/// half-read reply is never left for the EventStream); `None` when nothing
/// arrived or stdin errored before any byte.
#[cfg(unix)]
pub(crate) fn read_tty_reply(
    timeout: Duration,
    mut is_terminated: impl FnMut(&[u8], u8) -> bool,
) -> Option<Vec<u8>> {
    use std::os::unix::io::AsRawFd;

    let fd = std::io::stdin().as_raw_fd();
    let start = std::time::Instant::now();
    let mut buf: Vec<u8> = Vec::with_capacity(64);

    loop {
        let Some(remaining) = timeout.checked_sub(start.elapsed()) else {
            return finish_after_deadline(fd, buf, is_terminated);
        };
        let remaining_ms = remaining.as_millis().min(i32::MAX as u128) as i32;

        match poll_read_byte(fd, remaining_ms) {
            PollRead::Byte(byte) => {
                buf.push(byte);
                if buf.len() >= MAX_PROBE_RESPONSE || is_terminated(&buf, byte) {
                    return Some(buf);
                }
            }
            // Re-entry recomputes the deadline, so EINTR cannot extend it.
            PollRead::Interrupted => continue,
            PollRead::Timeout => return finish_after_deadline(fd, buf, is_terminated),
            PollRead::Error => return if buf.is_empty() { None } else { Some(buf) },
        }
    }
}

/// Deadline expiry: an in-flight reply (ESC byte seen — replies are
/// DCS/CSI/OSC, plain keystrokes aren't) is consumed until quiet so its
/// tail can't reach the EventStream as typed garbage; otherwise return
/// immediately to avoid eating keystrokes at a silent terminal.
#[cfg(unix)]
fn finish_after_deadline(
    fd: i32,
    mut buf: Vec<u8>,
    mut is_terminated: impl FnMut(&[u8], u8) -> bool,
) -> Option<Vec<u8>> {
    if buf.is_empty() {
        return None;
    }
    if !buf.contains(&0x1b) {
        return Some(buf);
    }
    let grace_start = std::time::Instant::now();
    while grace_start.elapsed() < LATE_REPLY_GRACE {
        match poll_read_byte(fd, LATE_REPLY_QUIET_MS) {
            PollRead::Byte(byte) => {
                buf.push(byte);
                if buf.len() >= MAX_PROBE_RESPONSE || is_terminated(&buf, byte) {
                    break;
                }
            }
            PollRead::Interrupted => continue,
            PollRead::Timeout | PollRead::Error => break,
        }
    }
    Some(buf)
}

#[cfg(unix)]
enum PollRead {
    Byte(u8),
    Interrupted,
    Timeout,
    Error,
}

/// One EINTR-retrying poll-then-read step for a single byte.
#[cfg(unix)]
fn poll_read_byte(fd: i32, timeout_ms: i32) -> PollRead {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: pfd is a valid pollfd struct with a valid fd.
    let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if ret == 0 {
        return PollRead::Timeout;
    }
    if ret < 0 {
        return if last_errno_is_eintr() {
            PollRead::Interrupted
        } else {
            PollRead::Error
        };
    }

    loop {
        let mut byte = [0u8; 1];
        // SAFETY: byte is a valid buffer of length 1.
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if n == 1 {
            return PollRead::Byte(byte[0]);
        }
        if n < 0 && last_errno_is_eintr() {
            continue;
        }
        return PollRead::Error;
    }
}

#[cfg(unix)]
fn last_errno_is_eintr() -> bool {
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
}

#[cfg(all(test, unix))]
mod bounded_write_tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    #[test]
    fn full_pipe_write_times_out_and_restores_blocking_mode() {
        let mut descriptors = [-1; 2];
        assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
        let _read = unsafe { OwnedFd::from_raw_fd(descriptors[0]) };
        let write = unsafe { OwnedFd::from_raw_fd(descriptors[1]) };
        let fd = write.as_raw_fd();
        let before = file_status_flags(fd).unwrap();
        let started = std::time::Instant::now();
        assert!(!write_all_until(
            fd,
            &vec![b'x'; 1024 * 1024],
            started + Duration::from_millis(20)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Darwin also adds an internal pipe-written bit after the write.
        // F_SETFL cannot clear that bit; only the blocking flag is ours.
        let after = file_status_flags(fd).unwrap();
        assert_eq!(after & libc::O_NONBLOCK, before & libc::O_NONBLOCK);
        assert_eq!(after & libc::O_ACCMODE, before & libc::O_ACCMODE);
    }
}
