//! Tokio runtime loop around the pure [`Controller`] state machine.

use crate::controller::{Controller, Event, View};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep_until, Instant};

/// Drives `controller` from `events` and timer deadlines, publishing the
/// current view on `view` only when it changes. Returns when `events` closes.
pub async fn run_controller(
    mut controller: Controller,
    mut events: mpsc::Receiver<Event>,
    view: watch::Sender<View>,
) {
    loop {
        let deadline = controller.next_deadline();
        let new_view = tokio::select! {
            biased;
            ev = events.recv() => match ev {
                Some(ev) => controller.handle(ev, Instant::now()),
                None => return,
            },
            _ = async {
                match deadline {
                    Some(t) => sleep_until(t).await,
                    None => std::future::pending().await,
                }
            } => controller.on_deadline(Instant::now()),
        };
        view.send_if_modified(|v| {
            if *v != new_view {
                *v = new_view;
                true
            } else {
                false
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::{Controller, Event, View};
    use std::time::Duration;
    use tokio::sync::{mpsc, watch};
    use tokio::task::yield_now;
    use tokio::time::{advance, timeout};

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn spawn_loop() -> (
        mpsc::Sender<Event>,
        watch::Receiver<View>,
        tokio::task::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel(8);
        let (vtx, vrx) = watch::channel(View::Grid);
        let handle = tokio::spawn(run_controller(Controller::new(s(120)), rx, vtx));
        (tx, vrx, handle)
    }

    #[tokio::test(start_paused = true)]
    async fn fullscreen_then_auto_return() {
        let (tx, rx, _h) = spawn_loop();
        tx.send(Event::ShowCamera(0)).await.unwrap();
        yield_now().await;
        advance(s(1)).await;
        yield_now().await;
        assert_eq!(*rx.borrow(), View::Fullscreen(0));
        advance(s(118)).await;
        yield_now().await;
        assert_eq!(*rx.borrow(), View::Fullscreen(0));
        advance(s(1)).await;
        yield_now().await;
        assert_eq!(*rx.borrow(), View::Grid);
    }

    #[tokio::test(start_paused = true)]
    async fn no_redundant_view_updates() {
        let (tx, mut rx, _h) = spawn_loop();
        tx.send(Event::ShowCamera(0)).await.unwrap();
        yield_now().await;
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        tx.send(Event::ShowCamera(0)).await.unwrap();
        yield_now().await;
        assert!(!rx.has_changed().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn exits_when_sender_dropped() {
        let (tx, _rx, handle) = spawn_loop();
        drop(tx);
        timeout(s(1), handle).await.unwrap().unwrap();
    }
}
