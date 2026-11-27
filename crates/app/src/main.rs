//! camwall entry point: config -> controller loop -> Alexa bridge -> video engine.

use std::path::PathBuf;
use std::time::Duration;

use camwall::engine::{spawn_engine, ENGINE_THREAD};
use camwall_core::alexa::devices::devices;
use camwall_core::alexa::server::run_bridge;
use camwall_core::config;
use camwall_core::controller::{Controller, Event, View};
use camwall_core::runtime::run_controller;
use camwall_core::video::detect_display;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, watch};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

const DEFAULT_CONFIG: &str = "/etc/camwall/config.toml";
const ALEXA_BASE_PORT: u16 = 52000;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    // Only errors before the engine thread exists come back here; once it
    // runs, `run` leaves through `exit_now`.
    let code = run().await;
    std::process::exit(code);
}

async fn run() -> i32 {
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG));
    let cfg = match config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            error!("config: {e}");
            return 1;
        }
    };

    let (size, source) = match (cfg.output.as_ref(), detect_display()) {
        (Some(o), _) => ((o.width, o.height), "configured"),
        (None, Some(d)) => (d, "detected"),
        (None, None) => {
            error!("no display size: set `output` in the config or connect a display");
            return 1;
        }
    };
    info!(
        "camwall {} starting: {} cameras, display {}x{} ({source})",
        env!("CARGO_PKG_VERSION"),
        cfg.cameras.len(),
        size.0,
        size.1
    );

    let (event_tx, event_rx) = mpsc::channel::<Event>(32);
    let home = cfg.home_view();
    let (view_tx, view_rx) = watch::channel(home);

    let controller = Controller::with_home(
        Duration::from_secs(cfg.fullscreen_timeout_secs),
        home,
        tokio::time::Instant::now(),
    );
    tokio::spawn(run_controller(controller, event_rx, view_tx));
    tokio::spawn(run_bridge(
        devices(&cfg.cameras, ALEXA_BASE_PORT),
        event_tx.clone(),
        view_rx.clone(),
    ));
    exit_on_engine_panic();
    let handle = spawn_engine(cfg, size, view_rx, event_tx);

    let (mut term, mut int) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(t), Ok(i)) => (t, i),
        _ => {
            error!("failed to install signal handlers");
            exit_now(1);
        }
    };
    let engine = tokio::task::spawn_blocking(move || handle.join());

    tokio::select! {
        _ = term.recv() => shutdown(),
        _ = int.recv() => shutdown(),
        res = engine => {
            match res {
                Ok(Ok(Ok(()))) => error!("video engine stopped unexpectedly"),
                Ok(Ok(Err(e))) => error!("video engine failed: {e}"),
                Ok(Err(_)) => error!("video engine panicked"),
                Err(e) => error!("video engine wait failed: {e}"),
            }
            exit_now(1)
        }
    }
}

/// A panic on the engine thread exits the process at once (after the usual
/// panic message): unwinding would drop the pipeline, and finalizing GL
/// elements can hang under KMS before `join` ever returns.
fn exit_on_engine_panic() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        if std::thread::current().name() == Some(ENGINE_THREAD) {
            error!("video engine panicked");
            exit_now(1);
        }
    }));
}

fn shutdown() -> ! {
    info!("shutting down");
    exit_now(0)
}

/// Exit immediately with `code`. Once the engine thread exists every exit
/// goes through here: tearing down GL elements under KMS can hang, and
/// running atexit handlers while GL threads are live can segfault (exit
/// 139), so use `_exit` and skip both. Logging is line-buffered, so nothing
/// is lost. The engine thread is deliberately not joined.
fn exit_now(code: i32) -> ! {
    // SAFETY: _exit is always safe to call; it terminates without unwinding.
    unsafe { libc::_exit(code) }
}
