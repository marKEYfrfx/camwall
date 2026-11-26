//! What occupies one camera's sub-stream tile, and how long it has been
//! silent.
//!
//! A slot is `Live` (the sub stream), `Placeholder` (the "reconnecting" tile,
//! waiting for the retry timer) or `Reconnecting` (the placeholder plus a new
//! sub stream one zorder above it, waiting for its first buffer). The engine
//! drives the transitions on the glib thread; this module only holds the
//! state and the pure stall rule.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camwall_core::video::{Backoff, Rect};

use crate::branch::CameraBranch;

/// How long a new sub branch may take to deliver its first buffer.
pub(crate) const FIRST_BUFFER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a sub branch that has delivered buffers may then go silent.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Time of a branch's latest buffer, written by a pad probe on a streaming
/// thread and read by the watchdog on the glib thread.
#[derive(Clone)]
pub(crate) struct BufferClock {
    epoch: Instant,
    /// Milliseconds since `epoch` plus one; 0 means no buffer yet.
    last: Arc<AtomicU64>,
}

impl BufferClock {
    pub(crate) fn new(epoch: Instant) -> Self {
        BufferClock {
            epoch,
            last: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Record a buffer now. Returns true for the first one.
    pub(crate) fn mark(&self) -> bool {
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        self.last.swap(now, Ordering::Relaxed) == 0
    }

    /// Time since the latest buffer, or `None` before the first one.
    pub(crate) fn since_last(&self, now: Instant) -> Option<Duration> {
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
pub(crate) fn stall_reason(age: Duration, since_last: Option<Duration>) -> Option<String> {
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

/// A sub-stream branch with its watchdog bookkeeping.
pub(crate) struct SubBranch {
    pub branch: CameraBranch,
    /// Unique per branch; streaming-thread messages carry it.
    pub generation: u64,
    pub started: Instant,
    pub clock: BufferClock,
}

impl SubBranch {
    /// See [`stall_reason`].
    pub(crate) fn stalled(&self, now: Instant) -> Option<String> {
        stall_reason(
            now.saturating_duration_since(self.started),
            self.clock.since_last(now),
        )
    }
}

pub(crate) enum SlotState {
    Live(SubBranch),
    /// `None` if the placeholder itself could not be built.
    Placeholder(Option<CameraBranch>),
    Reconnecting {
        placeholder: Option<CameraBranch>,
        attempt: SubBranch,
    },
}

impl SlotState {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            SlotState::Live(_) => "live",
            SlotState::Placeholder(_) => "placeholder",
            SlotState::Reconnecting { .. } => "reconnecting",
        }
    }
}

pub(crate) struct SubSlot {
    pub state: SlotState,
    pub backoff: Backoff,
    /// The pending retry timer (a source attached to the engine's context).
    /// Only `Some` while it has not fired: the timer callback clears it
    /// first. Destroyed when superseded.
    pub timer: Option<glib::Source>,
    /// Bumped for every timer scheduled; a firing timer whose token is not
    /// current does nothing.
    pub timer_token: u64,
    /// Retries since the slot last went down (for logs).
    pub attempts: u32,
}

impl SubSlot {
    pub(crate) fn live(sub: SubBranch) -> Self {
        SubSlot {
            state: SlotState::Live(sub),
            backoff: Backoff::new(),
            timer: None,
            timer_token: 0,
            attempts: 0,
        }
    }

    /// Put whatever occupies the slot at `rect`: the occupant at `zorder`, a
    /// reconnect attempt one above its placeholder.
    pub(crate) fn place(&self, rect: Rect, zorder: u32) {
        match &self.state {
            SlotState::Live(sub) => sub.branch.set_rect(rect, zorder),
            SlotState::Placeholder(placeholder) => {
                if let Some(p) = placeholder {
                    p.set_rect(rect, zorder);
                }
            }
            SlotState::Reconnecting {
                placeholder,
                attempt,
            } => {
                if let Some(p) = placeholder {
                    p.set_rect(rect, zorder);
                }
                attempt.branch.set_rect(rect, zorder + 1);
            }
        }
    }

    /// Remove the pending retry timer, if any.
    pub(crate) fn cancel_timer(&mut self) {
        if let Some(source) = self.timer.take() {
            source.destroy();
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
        assert_eq!(stall_reason(s(9.9), None), None);
        assert!(stall_reason(s(10.1), None).is_some());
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
}
