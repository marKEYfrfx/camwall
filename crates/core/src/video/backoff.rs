use std::time::Duration;

const DELAYS_SECS: [u64; 4] = [2, 4, 8, 16];
const MAX_SECS: u64 = 30;

/// Reconnect delays: 2, 4, 8, 16, then 30 seconds forever.
#[derive(Debug)]
pub struct Backoff {
    attempt: usize,
}

impl Backoff {
    pub fn new() -> Self {
        Self { attempt: 0 }
    }

    pub fn next_delay(&mut self) -> Duration {
        let secs = DELAYS_SECS.get(self.attempt).copied().unwrap_or(MAX_SECS);
        self.attempt = self.attempt.saturating_add(1);
        Duration::from_secs(secs)
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_sequence_and_reset() {
        let mut b = Backoff::new();
        let got: Vec<u64> = (0..7).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(got, vec![2, 4, 8, 16, 30, 30, 30]);
        b.reset();
        assert_eq!(b.next_delay().as_secs(), 2);
    }
    #[test]
    fn default_matches_new() {
        assert_eq!(Backoff::default().next_delay().as_secs(), 2);
    }
}
