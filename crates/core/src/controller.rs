use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;

/// Index into `Config::cameras`.
pub type CameraId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Grid,
    Fullscreen(CameraId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    ShowCamera(CameraId),
    ShowGrid,
    CameraStatus { camera: CameraId, online: bool },
}

/// How long a full-screen camera may stay offline before returning to the grid.
pub const OFFLINE_GRACE: Duration = Duration::from_secs(10);

/// Pure state machine deciding what the screen shows. No I/O; the caller
/// supplies the current time and wakes it at `next_deadline`.
#[derive(Debug)]
pub struct Controller {
    view: View,
    timeout: Duration,
    returns_at: Option<Instant>,
    /// When the current full-screen view was entered (or re-entered on a
    /// different camera). Not reset by a repeated show of the same camera.
    fullscreen_since: Option<Instant>,
    /// Cameras currently offline and when they went offline.
    offline_since: HashMap<CameraId, Instant>,
}

impl Controller {
    pub fn new(timeout: Duration) -> Self {
        Self {
            view: View::Grid,
            timeout,
            returns_at: None,
            fullscreen_since: None,
            offline_since: HashMap::new(),
        }
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> View {
        match event {
            Event::ShowCamera(camera) => {
                if self.view != View::Fullscreen(camera) {
                    self.view = View::Fullscreen(camera);
                    self.fullscreen_since = Some(now);
                }
                self.returns_at = Some(now + self.timeout);
            }
            Event::ShowGrid => self.go_grid(),
            Event::CameraStatus { camera, online } => {
                if online {
                    self.offline_since.remove(&camera);
                } else {
                    self.offline_since.entry(camera).or_insert(now);
                }
            }
        }
        self.view
    }

    /// Applies any deadline that has passed (`>=`) and returns the view.
    pub fn on_deadline(&mut self, now: Instant) -> View {
        if self.next_deadline().is_some_and(|d| d <= now) {
            self.go_grid();
        }
        self.view
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let offline_deadline = match (self.view, self.fullscreen_since) {
            (View::Fullscreen(camera), Some(since)) => self
                .offline_since
                .get(&camera)
                .map(|&off| off.max(since) + OFFLINE_GRACE),
            _ => None,
        };
        match (self.returns_at, offline_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn go_grid(&mut self) {
        self.view = View::Grid;
        self.returns_at = None;
        self.fullscreen_since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn starts_in_grid() {
        assert_eq!(Controller::new(s(120)).view(), View::Grid);
    }

    #[test]
    fn show_camera_goes_fullscreen_with_deadline() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        assert_eq!(c.handle(Event::ShowCamera(2), t0), View::Fullscreen(2));
        assert_eq!(c.next_deadline(), Some(t0 + s(120)));
    }

    #[test]
    fn repeat_show_resets_timer() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(2), t0);
        c.handle(Event::ShowCamera(2), t0 + s(60));
        assert_eq!(c.next_deadline(), Some(t0 + s(180)));
    }

    #[test]
    fn timer_returns_to_grid() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(0), t0);
        assert_eq!(c.on_deadline(t0 + s(119)), View::Fullscreen(0));
        assert_eq!(c.on_deadline(t0 + s(120)), View::Grid);
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn show_grid_clears_deadline() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(0), t0);
        assert_eq!(c.handle(Event::ShowGrid, t0 + s(5)), View::Grid);
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn offline_fullscreen_camera_returns_to_grid_after_grace() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(1), t0);
        c.handle(
            Event::CameraStatus {
                camera: 1,
                online: false,
            },
            t0 + s(3),
        );
        assert_eq!(c.next_deadline(), Some(t0 + s(13)));
        assert_eq!(c.on_deadline(t0 + s(13)), View::Grid);
    }

    #[test]
    fn camera_back_online_cancels_grace() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(1), t0);
        c.handle(
            Event::CameraStatus {
                camera: 1,
                online: false,
            },
            t0 + s(3),
        );
        c.handle(
            Event::CameraStatus {
                camera: 1,
                online: true,
            },
            t0 + s(5),
        );
        assert_eq!(c.next_deadline(), Some(t0 + s(120)));
    }

    #[test]
    fn showing_already_offline_camera_gives_full_grace() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(
            Event::CameraStatus {
                camera: 1,
                online: false,
            },
            t0,
        );
        c.handle(Event::ShowCamera(1), t0 + s(60));
        assert_eq!(c.on_deadline(t0 + s(69)), View::Fullscreen(1));
        assert_eq!(c.on_deadline(t0 + s(70)), View::Grid);
    }

    #[test]
    fn other_camera_offline_does_not_affect_fullscreen() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(1), t0);
        c.handle(
            Event::CameraStatus {
                camera: 0,
                online: false,
            },
            t0,
        );
        assert_eq!(c.next_deadline(), Some(t0 + s(120)));
    }

    #[test]
    fn repeat_show_while_offline_does_not_extend_grace() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(1), t0);
        c.handle(
            Event::CameraStatus {
                camera: 1,
                online: false,
            },
            t0 + s(3),
        );
        c.handle(Event::ShowCamera(1), t0 + s(8));
        assert_eq!(c.on_deadline(t0 + s(13)), View::Grid);
    }
}
