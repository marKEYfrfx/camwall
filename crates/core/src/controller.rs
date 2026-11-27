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
    /// Go back to the home view (what the wall shows when idle).
    ShowHome,
    CameraStatus {
        camera: CameraId,
        online: bool,
    },
}

/// How long a full-screen camera may stay offline before the wall gives up
/// on it: back to the home view, or to the grid if it is the home camera.
pub const OFFLINE_GRACE: Duration = Duration::from_secs(10);

/// Pure state machine deciding what the screen shows. No I/O; the caller
/// supplies the current time and wakes it at `next_deadline`.
///
/// The wall rests on its home view (the grid, or one camera full screen).
/// Any other view returns home after `timeout`.
#[derive(Debug)]
pub struct Controller {
    view: View,
    home: View,
    timeout: Duration,
    returns_at: Option<Instant>,
    /// When the current full-screen view was entered (or re-entered on a
    /// different camera). Not reset by a repeated show of the same camera.
    fullscreen_since: Option<Instant>,
    /// Cameras currently offline and when they went offline.
    offline_since: HashMap<CameraId, Instant>,
}

impl Controller {
    /// A controller whose home view is the grid.
    pub fn new(timeout: Duration) -> Self {
        Self::with_home(timeout, View::Grid, Instant::now())
    }

    /// A controller that starts on, and returns to, `home`.
    pub fn with_home(timeout: Duration, home: View, now: Instant) -> Self {
        Self {
            view: home,
            home,
            timeout,
            returns_at: None,
            fullscreen_since: matches!(home, View::Fullscreen(_)).then_some(now),
            offline_since: HashMap::new(),
        }
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> View {
        match event {
            Event::ShowCamera(camera) if View::Fullscreen(camera) == self.home => self.go_home(now),
            Event::ShowCamera(camera) => {
                if self.view != View::Fullscreen(camera) {
                    self.view = View::Fullscreen(camera);
                    self.fullscreen_since = Some(now);
                }
                self.returns_at = Some(now + self.timeout);
            }
            Event::ShowGrid if self.home == View::Grid => self.go_home(now),
            Event::ShowGrid => self.go_grid_until(now + self.timeout),
            Event::ShowHome => self.go_home(now),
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
    ///
    /// The timeout returns home. An offline full-screen camera also returns
    /// home, unless it is the home camera: then the grid shows instead, and
    /// the home camera is tried again after `timeout`.
    pub fn on_deadline(&mut self, now: Instant) -> View {
        if !self.next_deadline().is_some_and(|d| d <= now) {
            return self.view;
        }
        let timed_out = self.returns_at.is_some_and(|t| t <= now);
        if !timed_out && self.view == self.home {
            self.go_grid_until(now + self.timeout);
        } else {
            // A camera home gets a fresh grace period from now.
            self.go_home(now);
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

    fn go_home(&mut self, now: Instant) {
        if self.view != self.home {
            self.view = self.home;
            self.fullscreen_since = matches!(self.home, View::Fullscreen(_)).then_some(now);
        }
        self.returns_at = None;
    }

    /// Show the grid until `until`, then go home. Only for a camera home.
    fn go_grid_until(&mut self, until: Instant) {
        self.view = View::Grid;
        self.returns_at = Some(until);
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

    fn home0(t0: Instant) -> Controller {
        Controller::with_home(s(120), View::Fullscreen(0), t0)
    }

    fn status(camera: CameraId, online: bool) -> Event {
        Event::CameraStatus { camera, online }
    }

    #[test]
    fn camera_home_starts_on_it_with_no_deadline() {
        let c = home0(Instant::now());
        assert_eq!(c.view(), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn other_camera_returns_to_camera_home() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        assert_eq!(c.handle(Event::ShowCamera(2), t0), View::Fullscreen(2));
        assert_eq!(c.on_deadline(t0 + s(119)), View::Fullscreen(2));
        assert_eq!(c.on_deadline(t0 + s(120)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn grid_returns_to_camera_home() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        assert_eq!(c.handle(Event::ShowGrid, t0), View::Grid);
        assert_eq!(c.next_deadline(), Some(t0 + s(120)));
        assert_eq!(c.on_deadline(t0 + s(120)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn showing_home_camera_or_home_clears_deadline() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        c.handle(Event::ShowCamera(2), t0);
        assert_eq!(
            c.handle(Event::ShowCamera(0), t0 + s(5)),
            View::Fullscreen(0)
        );
        assert_eq!(c.next_deadline(), None);
        c.handle(Event::ShowGrid, t0 + s(6));
        assert_eq!(c.handle(Event::ShowHome, t0 + s(7)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn show_home_with_grid_home_is_grid() {
        let t0 = Instant::now();
        let mut c = Controller::new(s(120));
        c.handle(Event::ShowCamera(1), t0);
        assert_eq!(c.handle(Event::ShowHome, t0), View::Grid);
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn offline_other_camera_returns_to_camera_home() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        c.handle(Event::ShowCamera(1), t0);
        c.handle(status(1, false), t0 + s(3));
        assert_eq!(c.on_deadline(t0 + s(13)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn offline_home_camera_shows_grid_then_retries() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        c.handle(status(0, false), t0 + s(3));
        assert_eq!(c.on_deadline(t0 + s(13)), View::Grid);
        assert_eq!(c.next_deadline(), Some(t0 + s(133)));
        c.handle(status(0, true), t0 + s(60));
        assert_eq!(c.on_deadline(t0 + s(133)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), None);
    }

    #[test]
    fn still_offline_home_camera_gets_fresh_grace_on_retry() {
        let t0 = Instant::now();
        let mut c = home0(t0);
        c.handle(status(0, false), t0);
        assert_eq!(c.on_deadline(t0 + s(10)), View::Grid);
        assert_eq!(c.on_deadline(t0 + s(130)), View::Fullscreen(0));
        assert_eq!(c.next_deadline(), Some(t0 + s(140)));
        assert_eq!(c.on_deadline(t0 + s(140)), View::Grid);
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
