//! Video engine smoke test: show the grid, then switch
//! Grid -> Fullscreen(0) -> Fullscreen(1) -> Fullscreen(0) -> Grid every
//! 300 ms, 50 times, checking that the pipeline's element count is the same
//! after cycle 1 and cycle 50 (no leaked branches).
//!
//! Usage: video_smoke [config.toml]
//! Without a config it uses four `testsrc://` cameras.
//! Exit status: 0 when the counts match, 1 otherwise, 2 on a bad config.

use std::path::Path;
use std::time::Duration;

use camwall::engine::spawn_engine_with_stats;
use camwall_core::config::{load, CameraConfig, Codec, Config};
use camwall_core::controller::View;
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
        output: None,
        cameras,
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .without_time()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = match std::env::args().nth(1) {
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

    let (view_tx, view_rx) = watch::channel(View::Grid);
    let (status_tx, mut status_rx) = mpsc::channel(16);
    tokio::spawn(async move { while status_rx.recv().await.is_some() {} });
    let (engine, stats) = spawn_engine_with_stats(config, display, view_rx, status_tx);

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
    let joined = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || engine.join()),
    )
    .await;
    let engine_ok = match joined {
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
    };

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
