//! Hardware probe: pretend to be WeMo plugs and log every Event received.
//! Usage: alexa_probe <CameraName>...

use camwall_core::alexa::devices::devices;
use camwall_core::alexa::server::run_bridge;
use camwall_core::config::{CameraConfig, Codec};
use camwall_core::controller::View;
use tokio::sync::{mpsc, watch};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    let names: Vec<String> = std::env::args().skip(1).collect();
    if names.is_empty() {
        eprintln!("usage: alexa_probe <CameraName>...");
        std::process::exit(2);
    }
    tracing_subscriber::fmt()
        .without_time()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cams: Vec<CameraConfig> = names
        .into_iter()
        .map(|name| CameraConfig {
            name,
            sub_url: "rtsp://dummy/".into(),
            sub_codec: Codec::H264,
            main_url: "rtsp://dummy/".into(),
            main_codec: Codec::H264,
        })
        .collect();
    let devs = devices(&cams, 52000);

    let (tx, mut rx) = mpsc::channel(16);
    let (_view_tx, view_rx) = watch::channel(View::Grid);
    tokio::spawn(run_bridge(devs, tx, view_rx));
    while let Some(ev) = rx.recv().await {
        tracing::info!("event: {ev:?}");
    }
}
