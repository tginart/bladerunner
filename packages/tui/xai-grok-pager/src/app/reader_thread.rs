//! Purpose: Bound the input reader lifetime before terminal restoration.
//! Input: A reader thread and its stop flag. Output: A bounded owner.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

static READER_STOPPED: AtomicBool = AtomicBool::new(true);

pub(super) struct ReaderThread {
    handle: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}
impl ReaderThread {
    pub(super) fn new(handle: JoinHandle<()>, stop: Arc<AtomicBool>) -> Self {
        READER_STOPPED.store(false, Ordering::Release);
        Self {
            handle: Some(handle),
            stop,
        }
    }
}
impl Drop for ReaderThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let Some(handle) = self.handle.take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(250);
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if handle.is_finished() {
            if handle.join().is_err() {
                tracing::warn!("input reader panicked");
            }
            READER_STOPPED.store(true, Ordering::Release);
        } else {
            tracing::warn!("input reader did not stop before terminal restore");
        }
    }
}
pub(super) fn is_stopped() -> bool {
    READER_STOPPED.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_owner_requests_stop_and_joins_without_receiver_drop() {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        drop(ReaderThread::new(handle, stop));
        assert!(is_stopped());
    }
}
