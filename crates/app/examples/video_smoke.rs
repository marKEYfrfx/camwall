//! Video engine smoke test: show the grid, then switch
//! Grid -> Fullscreen(0) -> Fullscreen(1) -> Fullscreen(0) -> Grid every
//! 300 ms, 50 times, checking that the pipeline's element count is the same
//! after cycle 1 and cycle 50 (no leaked branches).
//!
//! Usage: video_smoke [config.toml] [--hold <secs>]
//! Without a config it uses four `testsrc://` cameras.
//! Exit status: 0 when the counts match, 1 otherwise, 2 on bad arguments.
//!
//! `--hold <secs>` skips the cycles: it shows the grid for that long, logs
//! the element count and engine counters every second, and exits 0 if the
//! engine stopped cleanly. `CameraStatus` events are logged in both modes.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camwall::engine::{spawn_engine_with_stats, EngineStats};
use camwall_core::config::{load, CameraConfig, Codec, Config};
use camwall_core::controller::{Event, View};
use camwall_core::video::detect_display;
use tokio::sync::{mpsc, watch};
use tokio::time::sleep;
use tracing_subscriber::EnvFilter;

const CYCLES: u32 = 50;
const STEP: Duration = Duration::from_millis(300);

fn builtin_config() -> Config {
    let cameras = ["ball", "smpte", "snow", "pinwheel"]
        .into_iter()
        .map(|pattern| CameraConfig {
            name: pattern.to_string(),
            sub_url: format!("testsrc://{pattern}"),
            sub_codec: Codec::H264,
            main_url: format!("testsrc://{pattern}"),
            main_codec: Codec::H264,
        })
        .collect();
    Config {
        fullscreen_timeout_secs: 120,
        default_view: None,
        output: None,
        cameras,
    }
}

fn usage() -> ! {
    eprintln!("usage: video_smoke [config.toml] [--hold <secs>]");
    std::process::exit(2);
}

/// (config path, hold seconds)
fn parse_args() -> (Option<String>, Option<u64>) {
    let mut path = None;
    let mut hold = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--hold" {
            match args.next().and_then(|s| s.parse().ok()) {
                Some(secs) => hold = Some(secs),
                None => usage(),
            }
        } else if path.is_none() && !arg.starts_with("--") {
            path = Some(arg);
        } else {
            usage();
        }
    }
    (path, hold)
}

#[derive(Default)]
struct StatusCounts {
    offline: AtomicU64,
    online: AtomicU64,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .without_time()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let (path, hold) = parse_args();
    let config = match path {
        Some(path) => match load(Path::new(&path)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        },
        None => builtin_config(),
    };
    let display = config
        .output
        .as_ref()
        .map(|o| (o.width, o.height))
        .or_else(detect_display)
        .unwrap_or((1600, 900));
    let cameras = config.cameras.len();
    let (width, height) = display;
    tracing::info!(cameras, width, height, "starting video smoke test");

    let started = Instant::now();
    let (view_tx, view_rx) = watch::channel(View::Grid);
    let (status_tx, mut status_rx) = mpsc::channel(16);
    let counts = Arc::new(StatusCounts::default());
    let task_counts = counts.clone();
    tokio::spawn(async move {
        while let Some(event) = status_rx.recv().await {
            if let Event::CameraStatus { online, .. } = event {
                let counter = if online {
                    &task_counts.online
                } else {
                    &task_counts.offline
                };
                counter.fetch_add(1, Ordering::Relaxed);
            }
            let t = started.elapsed().as_secs_f32();
            tracing::info!("status event at {t:.1}s: {event:?}");
        }
    });
    let (engine, stats) = spawn_engine_with_stats(config, display, view_rx, status_tx);

    if let Some(secs) = hold {
        for _ in 0..secs {
            sleep(Duration::from_secs(1)).await;
            if engine.is_finished() {
                tracing::error!("video engine stopped early");
                break;
            }
            log_counts(&stats, started);
        }
        drop(view_tx);
        let engine_ok = join(engine).await;
        println!(
            "hold {secs}s: count={}, mixer pads={}, sub failures={}, reconnect attempts={}, reconnects={}, offline events={}, online events={}, engine stopped cleanly={engine_ok}",
            stats.element_count(),
            stats.mixer_pads(),
            stats.sub_failures(),
            stats.reconnect_attempts(),
            stats.reconnects(),
            counts.offline.load(Ordering::Relaxed),
            counts.online.load(Ordering::Relaxed),
        );
        std::process::exit(if engine_ok { 0 } else { 1 });
    }

    sleep(Duration::from_secs(2)).await;
    let second = 1.min(cameras.saturating_sub(1));
    let sequence = [
        View::Fullscreen(0),
        View::Fullscreen(second),
        View::Fullscreen(0),
        View::Grid,
    ];
    let mut first_count = None;
    let mut last_count = 0;
    let mut completed = 0;
    'cycles: for cycle in 1..=CYCLES {
        for view in sequence {
            if engine.is_finished() {
                tracing::error!("video engine stopped early");
                break 'cycles;
            }
            let _ = view_tx.send(view);
            sleep(STEP).await;
        }
        let count = stats.element_count();
        tracing::info!(
            cycle,
            count,
            mixer_pads = stats.mixer_pads(),
            views = stats.views_applied(),
            mains_shown = stats.mains_shown(),
            main_failures = stats.main_failures(),
            "cycle done"
        );
        first_count.get_or_insert(count);
        last_count = count;
        completed = cycle;
    }

    drop(view_tx);
    let engine_ok = join(engine).await;

    let first = first_count.unwrap_or(0);
    println!("cycle 1 count={first}, cycle {completed} count={last_count}");
    println!(
        "views applied={}, mains shown={}, main failures={}, engine stopped cleanly={engine_ok}",
        stats.views_applied(),
        stats.mains_shown(),
        stats.main_failures()
    );
    let ok = completed == CYCLES && first_count == Some(last_count);
    std::process::exit(if ok { 0 } else { 1 });
}

fn log_counts(stats: &EngineStats, started: Instant) {
    tracing::info!(
        t = format!("{:.0}s", started.elapsed().as_secs_f32()),
        count = stats.element_count(),
        mixer_pads = stats.mixer_pads(),
        sub_failures = stats.sub_failures(),
        attempts = stats.reconnect_attempts(),
        reconnects = stats.reconnects(),
        "counts"
    );
}

/// Wait up to 10 s for the engine thread; true if it returned `Ok`.
async fn join(engine: std::thread::JoinHandle<Result<(), String>>) -> bool {
    let joined = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || engine.join()),
    )
    .await;
    match joined {
        Ok(Ok(Ok(Ok(())))) => true,
        Ok(Ok(Ok(Err(e)))) => {
            tracing::error!("video engine failed: {e}");
            false
        }
        Ok(Ok(Err(_))) | Ok(Err(_)) => {
            tracing::error!("video engine thread panicked");
            false
        }
        Err(_) => {
            tracing::error!("video engine did not stop within 10 s");
            false
        }
    }
}
