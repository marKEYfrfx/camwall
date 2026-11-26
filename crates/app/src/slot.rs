//! What occupies one camera's sub-stream tile.
//!
//! A slot is `Live` (the sub stream), `Placeholder` (the "reconnecting" tile,
//! waiting for the retry timer) or `Reconnecting` (the placeholder plus a new
//! sub stream one zorder above it, waiting for its first buffer). The engine
//! drives the transitions on the glib thread. The pure timing rules live in
//! [`camwall_core::video::watchdog`], where they are unit tested.

use std::time::Instant;

use camwall_core::video::watchdog::{stall_reason, BufferClock};
use camwall_core::video::{Backoff, Rect};

use crate::branch::CameraBranch;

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
    /// When a reconnected branch went live, while its backoff reset is still
    /// pending (it resets after 30 s of continuous health).
    pub live_since: Option<Instant>,
}

impl SubSlot {
    pub(crate) fn live(sub: SubBranch) -> Self {
        SubSlot {
            state: SlotState::Live(sub),
            backoff: Backoff::new(),
            timer: None,
            timer_token: 0,
            attempts: 0,
            live_since: None,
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
