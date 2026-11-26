//! The video engine: one GStreamer pipeline showing every camera's sub
//! stream in a grid, plus one camera's main stream as a top layer in full
//! screen.
//!
//! Threading: `spawn_engine` (called inside a Tokio runtime) starts a Tokio
//! task that forwards `View` changes into an `async_channel`, and a
//! `camwall-video` thread that owns the pipeline and runs a `glib::MainLoop`
//! on its own thread-default `MainContext`. All engine state lives on that
//! thread in `Rc<RefCell<Engine>>`. Streaming-thread probes and the startup
//! probe thread talk to it through a second `async_channel`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use camwall_core::config::Config;
use camwall_core::controller::{CameraId, Event, View};
use camwall_core::redact::{redact_in_text, redact_url};
use camwall_core::video::{full, grid_tile, main_stream_supported};
use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::{mpsc, watch};

use crate::branch::{parse_bin_name, CameraBranch, Stream};
use crate::probe::probe_main;

const MAX_TILES: usize = 4;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const Z_TILE: u32 = 1;
const Z_STRETCHED_SUB: u32 = 10;
const Z_MAIN: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainSupport {
    Unknown,
    Supported,
    Unsupported,
}

/// Counters the engine thread publishes for diagnostics and smoke tests.
#[derive(Debug, Default)]
pub struct EngineStats {
    element_count: AtomicUsize,
    mixer_pads: AtomicUsize,
    views_applied: AtomicU64,
    mains_shown: AtomicU64,
    main_failures: AtomicU64,
}

impl EngineStats {
    /// Elements in the pipeline, counted recursively (bins included).
    pub fn element_count(&self) -> usize {
        self.element_count.load(Ordering::Relaxed)
    }
    /// Sink pads currently requested on the mixer.
    pub fn mixer_pads(&self) -> usize {
        self.mixer_pads.load(Ordering::Relaxed)
    }
    pub fn views_applied(&self) -> u64 {
        self.views_applied.load(Ordering::Relaxed)
    }
    /// Main branches that delivered a first buffer and were made visible.
    pub fn mains_shown(&self) -> u64 {
        self.mains_shown.load(Ordering::Relaxed)
    }
    /// Main branches removed because of an error or unsupported caps.
    pub fn main_failures(&self) -> u64 {
        self.main_failures.load(Ordering::Relaxed)
    }
}

/// Messages from streaming threads and the probe thread to the engine.
enum Internal {
    MainFirstBuffer {
        generation: u64,
    },
    MainCaps {
        generation: u64,
        camera: CameraId,
        width: u32,
        height: u32,
    },
    Probe {
        camera: CameraId,
        result: Result<(u32, u32), String>,
    },
}

/// Start the engine. Must be called from inside a Tokio runtime. The thread
/// returns `Err` if the pipeline cannot be built or started, and `Ok` once
/// the `views` sender is dropped and the pipeline has been stopped.
pub fn spawn_engine(
    config: Config,
    display: (u32, u32),
    views: watch::Receiver<View>,
    status: mpsc::Sender<Event>,
) -> JoinHandle<Result<(), String>> {
    spawn_engine_with_stats(config, display, views, status).0
}

/// [`spawn_engine`], also returning live [`EngineStats`].
pub fn spawn_engine_with_stats(
    config: Config,
    display: (u32, u32),
    views: watch::Receiver<View>,
    status: mpsc::Sender<Event>,
) -> (JoinHandle<Result<(), String>>, Arc<EngineStats>) {
    let (view_tx, view_rx) = async_channel::unbounded::<View>();
    tokio::spawn(forward_views(views, view_tx));
    let stats = Arc::new(EngineStats::default());
    let thread_stats = stats.clone();
    let handle = std::thread::Builder::new()
        .name("camwall-video".into())
        .spawn(move || run(config, display, view_rx, status, thread_stats))
        .expect("cannot spawn camwall-video thread");
    (handle, stats)
}

async fn forward_views(mut views: watch::Receiver<View>, tx: async_channel::Sender<View>) {
    let first = *views.borrow_and_update();
    if tx.send(first).await.is_err() {
        return;
    }
    while views.changed().await.is_ok() {
        let view = *views.borrow_and_update();
        if tx.send(view).await.is_err() {
            return;
        }
    }
}

fn run(
    config: Config,
    display: (u32, u32),
    views: async_channel::Receiver<View>,
    status: mpsc::Sender<Event>,
    stats: Arc<EngineStats>,
) -> Result<(), String> {
    gst::init().map_err(|e| format!("GStreamer init failed: {e}"))?;
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| run_in_context(&ctx, config, display, views, status, stats))
        .map_err(|e| format!("cannot acquire the video main context: {e}"))?
}

fn run_in_context(
    ctx: &glib::MainContext,
    config: Config,
    display: (u32, u32),
    views: async_channel::Receiver<View>,
    status: mpsc::Sender<Event>,
    stats: Arc<EngineStats>,
) -> Result<(), String> {
    let main_loop = glib::MainLoop::new(Some(ctx), false);
    let (internal_tx, internal_rx) = async_channel::unbounded::<Internal>();
    let engine = Engine::new(config, display, status, internal_tx, stats)?;
    let pipeline = engine.pipeline.clone();
    let engine = Rc::new(RefCell::new(engine));

    let bus = pipeline.bus().ok_or("pipeline has no bus")?;
    let weak = Rc::downgrade(&engine);
    let _bus_watch = bus
        .add_watch_local(move |_, msg| {
            on_bus_message(&weak, msg);
            glib::ControlFlow::Continue
        })
        .map_err(|e| format!("cannot watch the pipeline bus: {e}"))?;

    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let _ = pipeline.set_state(gst::State::Null);
        return Err(format!("video pipeline failed to start: {e}"));
    }
    let (width, height) = display;
    let cameras = engine.borrow().subs.len();
    tracing::info!(cameras, width, height, "video grid started");
    engine.borrow().start_probes();
    engine.borrow().update_stats();

    let views_engine = engine.clone();
    let views_loop = main_loop.clone();
    ctx.spawn_local(async move {
        while let Ok(view) = views.recv().await {
            views_engine.borrow_mut().apply(view);
        }
        tracing::info!("view channel closed; stopping the video engine");
        views_loop.quit();
    });
    let internal_engine = engine.clone();
    ctx.spawn_local(async move {
        while let Ok(msg) = internal_rx.recv().await {
            internal_engine.borrow_mut().handle_internal(msg);
        }
    });

    main_loop.run();
    engine.borrow_mut().shutdown();
    Ok(())
}

fn on_bus_message(engine: &Weak<RefCell<Engine>>, msg: &gst::Message) {
    let source = || {
        msg.src()
            .map(|s| redact_in_text(&s.path_string()))
            .unwrap_or_else(|| "<unknown>".into())
    };
    match msg.view() {
        gst::MessageView::Error(e) => {
            let details = redact_in_text(&e.debug().map(|d| d.to_string()).unwrap_or_default());
            let text = redact_in_text(&e.error().to_string());
            tracing::error!(source = %source(), "GStreamer error: {text} ({details})");
            // Task 9: only main-branch errors are handled; everything else is
            // logged (Task 10 adds reconnection and fatal errors).
            if let Some((camera, Stream::Main, bin)) = owning_branch(msg.src()) {
                if let Some(engine) = engine.upgrade() {
                    engine.borrow_mut().on_main_error(camera, &bin);
                }
            }
        }
        gst::MessageView::Warning(w) => {
            let details = redact_in_text(&w.debug().map(|d| d.to_string()).unwrap_or_default());
            let text = redact_in_text(&w.error().to_string());
            tracing::warn!(source = %source(), "GStreamer warning: {text} ({details})");
        }
        _ => {}
    }
}

/// The `cam{idx}-{sub|main}` bin that contains `src`, if any.
fn owning_branch(src: Option<&gst::Object>) -> Option<(CameraId, Stream, gst::Object)> {
    let mut current = src.cloned();
    while let Some(obj) = current {
        if obj.is::<gst::Bin>() {
            if let Some((camera, stream)) = parse_bin_name(&obj.name()) {
                return Some((camera, stream, obj));
            }
        }
        current = obj.parent();
    }
    None
}

fn count_elements(bin: &gst::Bin) -> usize {
    bin.children()
        .iter()
        .map(|child| 1 + child.downcast_ref::<gst::Bin>().map_or(0, count_elements))
        .sum()
}

struct MainBranch {
    camera: CameraId,
    generation: u64,
    branch: CameraBranch,
    shown: bool,
}

struct Engine {
    config: Config,
    display: (u32, u32),
    pipeline: gst::Pipeline,
    mixer: gst::Element,
    subs: Vec<CameraBranch>,
    main: Option<MainBranch>,
    support: Vec<MainSupport>,
    view: View,
    generation: u64,
    internal: async_channel::Sender<Internal>,
    #[allow(dead_code)] // Task 10 sends CameraStatus events through it.
    status: mpsc::Sender<Event>,
    stats: Arc<EngineStats>,
}

impl Engine {
    /// Build `glvideomixer ! capsfilter ! glimagesink` and one Sub branch per
    /// camera at its grid tile. The pipeline is left in Null.
    fn new(
        config: Config,
        display: (u32, u32),
        status: mpsc::Sender<Event>,
        internal: async_channel::Sender<Internal>,
        stats: Arc<EngineStats>,
    ) -> Result<Self, String> {
        let err = |what: &str, e: glib::BoolError| format!("{what}: {e}");
        let pipeline = gst::Pipeline::builder().name("camwall").build();
        let mixer = gst::ElementFactory::make("glvideomixer")
            .name("mix")
            .build()
            .map_err(|e| err("cannot create glvideomixer", e))?;
        crate::branch::set_by_str(&mixer, "background", "black")
            .map_err(|e| err("glvideomixer background", e))?;
        // Pin the output to the display size; otherwise the mixer sizes its
        // output to the bounding box of the inputs (wrong for 2-3 cameras).
        let caps: gst::Caps = format!(
            "video/x-raw(memory:GLMemory),width={},height={}",
            display.0, display.1
        )
        .parse()
        .map_err(|e| err("output caps", e))?;
        let out_caps = gst::ElementFactory::make("capsfilter")
            .name("outcaps")
            .property("caps", &caps)
            .build()
            .map_err(|e| err("cannot create capsfilter", e))?;
        let sink = gst::ElementFactory::make("glimagesink")
            .name("sink")
            .property("sync", false)
            .build()
            .map_err(|e| err("cannot create glimagesink", e))?;
        pipeline
            .add_many([&mixer, &out_caps, &sink])
            .map_err(|e| err("cannot assemble pipeline", e))?;
        gst::Element::link_many([&mixer, &out_caps, &sink])
            .map_err(|e| err("cannot link mixer to sink", e))?;

        let count = config.cameras.len().min(MAX_TILES);
        let mut subs = Vec::with_capacity(count);
        for (i, cam) in config.cameras.iter().take(count).enumerate() {
            let branch = CameraBranch::build(
                &pipeline,
                &mixer,
                i,
                Stream::Sub,
                &cam.sub_url,
                cam.sub_codec,
                Some(&cam.name),
            )
            .map_err(|e| {
                format!(
                    "camera {:?} sub stream {}: {}",
                    cam.name,
                    redact_url(&cam.sub_url),
                    redact_in_text(&e.to_string())
                )
            })?;
            branch.set_rect(grid_tile(i, count, display), Z_TILE);
            subs.push(branch);
        }

        Ok(Engine {
            support: vec![MainSupport::Unknown; count],
            config,
            display,
            pipeline,
            mixer,
            subs,
            main: None,
            view: View::Grid,
            generation: 0,
            internal,
            status,
            stats,
        })
    }

    fn tile(&self, camera: CameraId) -> camwall_core::video::Rect {
        grid_tile(camera, self.subs.len(), self.display)
    }

    fn apply(&mut self, view: View) {
        if view == self.view {
            return;
        }
        tracing::debug!(?view, "applying view");
        self.stats.views_applied.fetch_add(1, Ordering::Relaxed);
        // A main branch may still be connecting; it goes either way.
        self.remove_main();
        for (i, sub) in self.subs.iter().enumerate() {
            sub.set_rect(self.tile(i), Z_TILE);
        }
        match view {
            View::Grid => {}
            View::Fullscreen(c) if c < self.subs.len() => {
                // Instant stretch of the sub stream, sharpened by the main
                // stream once its first frame arrives.
                self.subs[c].set_rect(full(self.display), Z_STRETCHED_SUB);
                if self.support[c] == MainSupport::Unsupported {
                    tracing::debug!(camera = c, "main stream unsupported; keeping stretched sub");
                } else {
                    self.start_main(c);
                }
            }
            View::Fullscreen(c) => {
                tracing::warn!(camera = c, "full screen requested for unknown camera");
            }
        }
        self.view = view;
        self.update_stats();
    }

    fn start_main(&mut self, camera: CameraId) {
        let cam = &self.config.cameras[camera];
        self.generation += 1;
        let generation = self.generation;
        let branch = match CameraBranch::prepare(
            &self.pipeline,
            &self.mixer,
            camera,
            Stream::Main,
            &cam.main_url,
            cam.main_codec,
            Some(&cam.name),
        ) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    camera = %cam.name,
                    url = %redact_url(&cam.main_url),
                    "cannot build main stream: {}",
                    redact_in_text(&e.to_string())
                );
                self.stats.main_failures.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        branch.set_rect(full(self.display), Z_MAIN);
        let tx = self.internal.clone();
        branch.on_first_buffer(move || {
            let _ = tx.try_send(Internal::MainFirstBuffer { generation });
        });
        let tx = self.internal.clone();
        branch.on_caps_size(move |width, height| {
            let _ = tx.try_send(Internal::MainCaps {
                generation,
                camera,
                width,
                height,
            });
        });
        if let Err(e) = branch.start() {
            tracing::warn!(
                camera = %cam.name,
                url = %redact_url(&cam.main_url),
                "cannot start main stream: {e}"
            );
            branch.remove();
            self.stats.main_failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.main = Some(MainBranch {
            camera,
            generation,
            branch,
            shown: false,
        });
    }

    fn remove_main(&mut self) {
        if let Some(main) = self.main.take() {
            main.branch.remove();
        }
    }

    /// Drop a failed main branch and put its camera's sub back to the
    /// stretched full-screen layer if that camera is still full screen.
    fn fail_main(&mut self) {
        let Some(main) = self.main.take() else { return };
        let camera = main.camera;
        main.branch.remove();
        self.stats.main_failures.fetch_add(1, Ordering::Relaxed);
        if self.view == View::Fullscreen(camera) {
            self.subs[camera].set_rect(full(self.display), Z_STRETCHED_SUB);
        }
        self.update_stats();
    }

    fn on_main_error(&mut self, camera: CameraId, bin: &gst::Object) {
        let current = self
            .main
            .as_ref()
            .is_some_and(|m| m.branch.bin().upcast_ref::<gst::Object>() == bin);
        if !current {
            tracing::debug!(camera, "ignoring error from a main branch already removed");
            return;
        }
        tracing::warn!(
            camera = %self.config.cameras[camera].name,
            url = %redact_url(&self.config.cameras[camera].main_url),
            "main stream failed; keeping the stretched sub stream"
        );
        self.fail_main();
    }

    fn handle_internal(&mut self, msg: Internal) {
        match msg {
            Internal::MainFirstBuffer { generation } => {
                let Some(main) = self.main.as_mut() else {
                    return;
                };
                if main.generation != generation || main.shown {
                    return;
                }
                main.branch.set_visible(true);
                main.shown = true;
                let camera = main.camera;
                self.subs[camera].set_rect(self.tile(camera), Z_TILE);
                self.stats.mains_shown.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(camera, "main stream visible");
            }
            Internal::MainCaps {
                generation,
                camera,
                width,
                height,
            } => {
                let cam = &self.config.cameras[camera];
                if main_stream_supported(cam.main_codec, width, height) {
                    if self.support[camera] == MainSupport::Unknown {
                        self.support[camera] = MainSupport::Supported;
                    }
                    return;
                }
                self.support[camera] = MainSupport::Unsupported;
                tracing::warn!(
                    camera = %cam.name,
                    url = %redact_url(&cam.main_url),
                    "main stream {width}x{height} exceeds the {:?} decoder limits; using the sub stream full screen",
                    cam.main_codec
                );
                if self
                    .main
                    .as_ref()
                    .is_some_and(|m| m.generation == generation)
                {
                    self.fail_main();
                }
            }
            Internal::Probe { camera, result } => {
                let cam = &self.config.cameras[camera];
                match result {
                    Ok((w, h)) if main_stream_supported(cam.main_codec, w, h) => {
                        self.support[camera] = MainSupport::Supported;
                        tracing::info!(camera = %cam.name, "main stream {w}x{h} supported");
                    }
                    Ok((w, h)) => {
                        self.support[camera] = MainSupport::Unsupported;
                        tracing::warn!(
                            camera = %cam.name,
                            url = %redact_url(&cam.main_url),
                            "main stream {w}x{h} exceeds the {:?} decoder limits; full screen will use the sub stream",
                            cam.main_codec
                        );
                    }
                    Err(e) => tracing::warn!(
                        camera = %cam.name,
                        url = %redact_url(&cam.main_url),
                        "main stream probe failed ({}); will try it on demand",
                        redact_in_text(&e)
                    ),
                }
            }
        }
    }

    /// Probe every camera's main stream once on a background thread.
    fn start_probes(&self) {
        let targets: Vec<_> = self
            .config
            .cameras
            .iter()
            .take(self.subs.len())
            .enumerate()
            .map(|(i, c)| (i, c.main_url.clone(), c.main_codec))
            .collect();
        let tx = self.internal.clone();
        let spawned = std::thread::Builder::new()
            .name("camwall-probe".into())
            .spawn(move || {
                for (camera, url, codec) in targets {
                    let result = probe_main(&url, codec, PROBE_TIMEOUT);
                    if tx.try_send(Internal::Probe { camera, result }).is_err() {
                        return;
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start main stream probes: {e}");
        }
    }

    fn update_stats(&self) {
        self.stats.element_count.store(
            count_elements(self.pipeline.upcast_ref()),
            Ordering::Relaxed,
        );
        self.stats
            .mixer_pads
            .store(self.mixer.sink_pads().len(), Ordering::Relaxed);
    }

    fn shutdown(&mut self) {
        self.remove_main();
        if let Err(e) = self.pipeline.set_state(gst::State::Null) {
            tracing::warn!("cannot stop the video pipeline: {e}");
        }
    }
}
