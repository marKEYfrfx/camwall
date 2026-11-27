//! Pure watchdog rules for the video engine: when a camera branch counts as
//! stalled, when the mixer output's stall guard applies (and when a stall is
//! fatal), and when a reconnected camera has been healthy long enough to
//! reset its backoff.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a new branch may take to deliver its first buffer. Generous,
/// because a stream can only start at a keyframe and NVRs are slow to set up
/// several streams at once.
pub const FIRST_BUFFER_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a branch (or the mixer output) that has delivered buffers may
/// then go silent.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// A mixer output that has flowed and then stays silent this long is fatal.
pub const OUTPUT_STALL_FATAL: Duration = Duration::from_secs(20);
/// A reconnected camera's backoff resets after it stays live this long.
pub const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(30);

/// Time of the latest buffer on a pad, written from a streaming thread and
/// read from the engine thread.
#[derive(Clone, Debug)]
pub struct BufferClock {
    epoch: Instant,
    /// Milliseconds since `epoch` plus one; 0 means no buffer yet.
    last: Arc<AtomicU64>,
}

impl BufferClock {
    pub fn new(epoch: Instant) -> Self {
        BufferClock {
            epoch,
            last: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Record a buffer now. Returns true for the first one.
    pub fn mark(&self) -> bool {
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        self.last.swap(now, Ordering::Relaxed) == 0
    }

    /// Time since the latest buffer, or `None` before the first one.
    pub fn since_last(&self, now: Instant) -> Option<Duration> {
        match self.last.load(Ordering::Relaxed) {
            0 => None,
            ms => {
                let at = self.epoch + Duration::from_millis(ms - 1);
                Some(now.saturating_duration_since(at))
            }
        }
    }
}

/// Why a branch counts as failed: no first buffer within
/// [`FIRST_BUFFER_TIMEOUT`] of `age`, or no buffer for longer than
/// [`STALL_TIMEOUT`]. `None` while it is healthy.
pub fn stall_reason(age: Duration, since_last: Option<Duration>) -> Option<String> {
    match since_last {
        None if age > FIRST_BUFFER_TIMEOUT => Some(format!(
            "no first buffer within {}s",
            FIRST_BUFFER_TIMEOUT.as_secs()
        )),
        None => None,
        Some(silence) if silence > STALL_TIMEOUT => {
            Some(format!("no buffer for {:.1}s", silence.as_secs_f32()))
        }
        Some(_) => None,
    }
}

/// Whether a camera that has been live for `live_for` since reconnecting
/// should have its backoff reset.
pub fn backoff_reset_due(live_for: Duration) -> bool {
    live_for >= BACKOFF_RESET_AFTER
}

/// What the engine should do with its camera checks on this watchdog tick.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputCheck {
    /// Output healthy (or it has never flowed): run the camera checks.
    Run,
    /// The output just stalled after flowing; skip the camera checks.
    StallStarted(Duration),
    /// Still stalled, under the fatal bound; skip the camera checks.
    Stalled,
    /// The output just resumed; skip the camera checks while it settles.
    Resumed,
    /// Within [`STALL_TIMEOUT`] after resuming; skip the camera checks.
    Settling,
    /// Stalled for longer than [`OUTPUT_STALL_FATAL`].
    Fatal(Duration),
}

/// Pauses camera stall checks while the mixer output is stalled: branches
/// queued behind a stalled sink aren't camera failures, and removing one
/// whose streaming thread is blocked downstream deadlocks. The guard only
/// applies once the output has flowed. Before that, a silent output just
/// means no camera has delivered anything yet, which the camera checks must
/// catch.
#[derive(Debug, Default)]
pub struct OutputGuard {
    stalled: bool,
    settle_until: Option<Instant>,
}

impl OutputGuard {
    /// `since_last` is the time since the latest output buffer, `None` if
    /// none has ever left the mixer.
    pub fn check(&mut self, now: Instant, since_last: Option<Duration>) -> OutputCheck {
        let Some(silence) = since_last else {
            return OutputCheck::Run;
        };
        if silence > STALL_TIMEOUT {
            self.settle_until = None;
            if silence > OUTPUT_STALL_FATAL {
                return OutputCheck::Fatal(silence);
            }
            if !self.stalled {
                self.stalled = true;
                return OutputCheck::StallStarted(silence);
            }
            return OutputCheck::Stalled;
        }
        if self.stalled {
            self.stalled = false;
            self.settle_until = Some(now + STALL_TIMEOUT);
            return OutputCheck::Resumed;
        }
        match self.settle_until {
            Some(until) if now < until => OutputCheck::Settling,
            _ => {
                self.settle_until = None;
                OutputCheck::Run
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: f32) -> Duration {
        Duration::from_secs_f32(secs)
    }

    #[test]
    fn new_branch_gets_first_buffer_grace() {
        assert_eq!(stall_reason(s(19.9), None), None);
        assert!(stall_reason(s(20.1), None).is_some());
    }

    #[test]
    fn running_branch_fails_after_five_silent_seconds() {
        assert_eq!(stall_reason(s(60.0), Some(s(4.9))), None);
        assert!(stall_reason(s(60.0), Some(s(5.1))).is_some());
        // The first-buffer grace no longer applies once a buffer arrived.
        assert!(stall_reason(s(6.0), Some(s(5.5))).is_some());
    }

    #[test]
    fn clock_reports_first_buffer_once() {
        let clock = BufferClock::new(Instant::now());
        assert_eq!(clock.since_last(Instant::now()), None);
        assert!(clock.mark());
        assert!(!clock.mark());
        assert!(clock.since_last(Instant::now()).unwrap() < s(1.0));
    }

    #[test]
    fn backoff_resets_only_after_thirty_healthy_seconds() {
        assert!(!backoff_reset_due(s(29.9)));
        assert!(backoff_reset_due(s(30.0)));
    }

    #[test]
    fn guard_does_not_apply_before_first_output() {
        let mut g = OutputGuard::default();
        let t = Instant::now();
        // Even long after start, an output that never flowed runs the checks.
        assert_eq!(g.check(t + s(60.0), None), OutputCheck::Run);
    }

    #[test]
    fn guard_pauses_then_settles_after_a_short_stall() {
        let mut g = OutputGuard::default();
        let t = Instant::now();
        assert_eq!(g.check(t, Some(s(0.1))), OutputCheck::Run);
        assert_eq!(g.check(t, Some(s(6.0))), OutputCheck::StallStarted(s(6.0)));
        assert_eq!(g.check(t, Some(s(12.0))), OutputCheck::Stalled);
        assert_eq!(g.check(t, Some(s(0.1))), OutputCheck::Resumed);
        assert_eq!(g.check(t + s(4.9), Some(s(0.1))), OutputCheck::Settling);
        assert_eq!(g.check(t + s(5.1), Some(s(0.1))), OutputCheck::Run);
    }

    #[test]
    fn guard_makes_long_stalls_fatal() {
        let mut g = OutputGuard::default();
        let t = Instant::now();
        assert_eq!(g.check(t, Some(s(6.0))), OutputCheck::StallStarted(s(6.0)));
        assert_eq!(g.check(t, Some(s(19.9))), OutputCheck::Stalled);
        assert_eq!(g.check(t, Some(s(20.1))), OutputCheck::Fatal(s(20.1)));
    }
}
