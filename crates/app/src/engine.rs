//! The video engine: one GStreamer pipeline showing every camera's sub
//! stream in a grid, plus one camera's main stream as a top layer in full
//! screen.
//!
//! Threading: `spawn_engine` (called inside a Tokio runtime) starts a Tokio
//! task that forwards `View` changes into an `async_channel`, and a
//! `camwall-video` thread that owns the pipeline and runs a `glib::MainLoop`
//! on its own thread-default `MainContext`. All engine state lives on that
//! thread in `Rc<RefCell<Engine>>`. Streaming-thread probes and the startup
//! probe thread talk to it through a second `async_channel`; they never touch
//! the pipeline themselves.
//!
//! Failures: each camera's sub stream lives in a [`SubSlot`]. A sub that
//! errors, sends EOS or goes silent (watchdog) is replaced by a
//! "reconnecting" placeholder and retried with [`Backoff`]; the controller
//! gets `CameraStatus` events. A main stream failure (error, EOS, or the
//! same watchdog rules) drops back to the stretched sub. An error from anything outside a `cam*` bin (mixer, sink,
//! lost display) is fatal: the main loop quits and the thread returns `Err`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camwall_core::config::Config;
use camwall_core::controller::{CameraId, Event, View};
use camwall_core::redact::{redact_in_text, redact_url};
use camwall_core::video::{full, grid_tile, main_stream_supported, Rect};
use glib::thread_guard::ThreadGuard;
use gstreamer as gst;
use gstreamer::prelude::*;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};

use crate::branch::{parse_bin_name, prepare_placeholder, CameraBranch, Stream};
use crate::notify::Notifier;
use crate::probe::probe_main;
use crate::slot::{SlotState, SubBranch, SubSlot};
use camwall_core::video::watchdog::{
    backoff_reset_due, stall_reason, BufferClock, OutputCheck, OutputGuard, OUTPUT_STALL_FATAL,
};

/// Name of the thread that owns the pipeline and runs its main loop.
pub const ENGINE_THREAD: &str = "camwall-video";
const MAX_TILES: usize = 4;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Wait before probing main streams, so the grid's sub-streams connect first
/// instead of competing with the probes at the camera or NVR.
const PROBE_DELAY: Duration = Duration::from_secs(20);
/// Composed output frame rate.
const OUTPUT_FPS: u32 = 15;
const WATCHDOG_PERIOD: Duration = Duration::from_secs(1);
/// With `CAMWALL_DEBUG_COUNTS=1`, log element counts every this many ticks.
const DEBUG_COUNTS_TICKS: u64 = 5;
/// `CAMWALL_FAULT` injects its fault this long after PLAYING.
const FAULT_DELAY: Duration = Duration::from_secs(5);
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
    sub_failures: AtomicU64,
    reconnect_attempts: AtomicU64,
    reconnects: AtomicU64,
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
    /// Main branches removed because of an error, EOS or unsupported caps.
    pub fn main_failures(&self) -> u64 {
        self.main_failures.load(Ordering::Relaxed)
    }
    /// Live sub streams that failed and were replaced by a placeholder.
    pub fn sub_failures(&self) -> u64 {
        self.sub_failures.load(Ordering::Relaxed)
    }
    /// Sub-stream reconnect attempts started.
    pub fn reconnect_attempts(&self) -> u64 {
        self.reconnect_attempts.load(Ordering::Relaxed)
    }
    /// Reconnect attempts that delivered a first buffer and went live.
    pub fn reconnects(&self) -> u64 {
        self.reconnects.load(Ordering::Relaxed)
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
    MainEos {
        generation: u64,
    },
    SubFirstBuffer {
        camera: CameraId,
        generation: u64,
    },
    SubEos {
        camera: CameraId,
        generation: u64,
    },
    Probe {
        camera: CameraId,
        result: Result<(u32, u32), String>,
    },
}

/// Start the engine. Must be called from inside a Tokio runtime. The thread
/// returns `Err` if the pipeline cannot be built or started or hits a fatal
/// error (one outside every camera branch), and `Ok` once the `views` sender
/// is dropped and the pipeline has been stopped. On `Err` the pipeline is
/// abandoned, not stopped (stopping it can hang under KMS), so the caller
/// should exit the process promptly.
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
        .name(ENGINE_THREAD.into())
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
    let engine = Engine::new(
        config,
        display,
        status,
        internal_tx,
        stats,
        main_loop.clone(),
    )?;
    let pipeline = engine.pipeline.clone();
    let engine = Rc::new(RefCell::new(engine));
    engine.borrow_mut().me = Rc::downgrade(&engine);

    let bus = pipeline.bus().ok_or("pipeline has no bus")?;
    let weak = Rc::downgrade(&engine);
    let _bus_watch = bus
        .add_watch_local(move |_, msg| {
            on_bus_message(&weak, msg);
            glib::ControlFlow::Continue
        })
        .map_err(|e| format!("cannot watch the pipeline bus: {e}"))?;

    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        // No set_state(Null) here either: see the fatal path below.
        abandon(&engine);
        return Err(format!("video pipeline failed to start: {e}"));
    }
    let (width, height) = display;
    let cameras = engine.borrow().slots.len();
    tracing::info!(cameras, width, height, "video grid started");
    engine.borrow_mut().on_started();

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
    let fatal = engine.borrow_mut().fatal.take();
    if let Some(e) = fatal {
        // Fatal: return at once without touching GStreamer. Stopping the
        // pipeline (set_state(Null)) can hang under KMS, which would keep the
        // process alive and stop systemd from restarting it. The caller exits
        // the process right away.
        abandon(&engine);
        return Err(e);
    }
    engine.borrow_mut().shutdown();
    Ok(())
}

/// Leak the engine (and with it the pipeline) so nothing finalizes GL
/// elements on the way out of the thread; the process is about to exit.
fn abandon(engine: &Rc<RefCell<Engine>>) {
    std::mem::forget(engine.clone());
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
            let Some(engine) = engine.upgrade() else {
                return;
            };
            let mut engine = engine.borrow_mut();
            match owning_branch(msg.src()) {
                Some((camera, stream, bin)) => {
                    tracing::warn!(source = %source(), "GStreamer error: {text} ({details})");
                    match stream {
                        Stream::Main => engine.on_main_error(camera, &bin),
                        Stream::Sub => engine.on_sub_error(camera, &bin, &text),
                        Stream::Placeholder => {
                            tracing::warn!(camera, "ignoring an error from a placeholder")
                        }
                    }
                    engine.ensure_playing();
                }
                None => engine.fatal(format!(
                    "GStreamer error from {}: {text} ({details})",
                    source()
                )),
            }
        }
        gst::MessageView::Warning(w) => {
            let details = redact_in_text(&w.debug().map(|d| d.to_string()).unwrap_or_default());
            let text = redact_in_text(&w.error().to_string());
            tracing::warn!(source = %source(), "GStreamer warning: {text} ({details})");
        }
        gst::MessageView::Latency(_) => {
            // A live branch added later may need more latency than the
            // mixer was configured with; without this its frames are late.
            let Some(engine) = engine.upgrade() else {
                return;
            };
            let pipeline = engine.borrow().pipeline.clone();
            if let Err(e) = pipeline.recalculate_latency() {
                tracing::debug!("cannot recalculate latency: {e}");
            }
        }
        _ => {}
    }
}

/// The `cam{idx}-{sub|main|placeholder}` bin that contains `src`, if any.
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

fn is_bin(branch: &CameraBranch, bin: &gst::Object) -> bool {
    branch.bin().upcast_ref::<gst::Object>() == bin
}

struct MainBranch {
    camera: CameraId,
    generation: u64,
    branch: CameraBranch,
    shown: bool,
    started: Instant,
    /// Latest buffer out of the branch, for the stall watchdog.
    clock: BufferClock,
}

impl MainBranch {
    /// Same rules as a sub stream: see [`stall_reason`].
    fn stalled(&self, now: Instant) -> Option<String> {
        stall_reason(
            now.saturating_duration_since(self.started),
            self.clock.since_last(now),
        )
    }
}

struct Engine {
    config: Config,
    display: (u32, u32),
    pipeline: gst::Pipeline,
    mixer: gst::Element,
    slots: Vec<SubSlot>,
    main: Option<MainBranch>,
    support: Vec<MainSupport>,
    view: View,
    generation: u64,
    epoch: Instant,
    internal: async_channel::Sender<Internal>,
    status: mpsc::Sender<Event>,
    stats: Arc<EngineStats>,
    main_loop: glib::MainLoop,
    /// Set right after the engine is wrapped in its `Rc`; timers use it.
    me: Weak<RefCell<Engine>>,
    watchdog: Option<glib::Source>,
    /// Latest buffer out of the mixer (see `output_flowing`).
    output_clock: BufferClock,
    output_guard: OutputGuard,
    ticks: u64,
    debug_counts: bool,
    fatal: Option<String>,
    /// systemd readiness and watchdog pings, sent from this thread so a
    /// stuck main loop stops them.
    notifier: Notifier,
    /// Per camera: a `CameraStatus` the channel refused, still to be sent.
    pending_status: Vec<Option<bool>>,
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
        main_loop: glib::MainLoop,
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
        // A fixed output rate: cameras report bogus frame rates (Reolink NVRs
        // claim 240 fps), and a variable-rate live mixer stalls its inputs.
        let caps: gst::Caps = format!(
            "video/x-raw(memory:GLMemory),width={},height={},framerate={OUTPUT_FPS}/1",
            display.0, display.1
        )
        .parse()
        .map_err(|e| err("output caps", e))?;
        let out_caps = gst::ElementFactory::make("capsfilter")
            .name("outcaps")
            .property("caps", &caps)
            .build()
            .map_err(|e| err("cannot create capsfilter", e))?;
        // Default output: download the composed frame and show it with kmssink
        // on an explicit 8-bit BGRx plane. glimagesink on GBM picks a 10-bit
        // EGL config on the Pi 4 that the scanout reads as 8-bit, which turns
        // mid-tones into psychedelic colour bands. CAMWALL_SINK=gl keeps
        // glimagesink for testing inside a desktop (Wayland) session.
        if std::env::var("CAMWALL_SINK").as_deref() != Ok("gl") {
            let download = gst::ElementFactory::make("gldownload")
                .name("download")
                .build()
                .map_err(|e| err("cannot create gldownload", e))?;
            let rgb: gst::Caps = "video/x-raw,format=BGRx"
                .parse()
                .map_err(|e| err("kms caps", e))?;
            let kms_caps = gst::ElementFactory::make("capsfilter")
                .name("kmscaps")
                .property("caps", &rgb)
                .build()
                .map_err(|e| err("cannot create capsfilter", e))?;
            let sink = gst::ElementFactory::make("kmssink")
                .name("sink")
                .property("sync", false)
                .build()
                .map_err(|e| err("cannot create kmssink", e))?;
            pipeline
                .add_many([&mixer, &out_caps, &download, &kms_caps, &sink])
                .map_err(|e| err("cannot assemble pipeline", e))?;
            gst::Element::link_many([&mixer, &out_caps, &download, &kms_caps, &sink])
                .map_err(|e| err("cannot link mixer to sink", e))?;
        } else {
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
        }

        let epoch = Instant::now();
        let output_clock = BufferClock::new(epoch);
        let probe_clock = output_clock.clone();
        mixer
            .static_pad("src")
            .ok_or("glvideomixer has no src pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                probe_clock.mark();
                gst::PadProbeReturn::Ok
            });

        let count = config.cameras.len().min(MAX_TILES);
        let debug_counts = std::env::var("CAMWALL_DEBUG_COUNTS").is_ok_and(|v| v == "1");
        let mut engine = Engine {
            support: vec![MainSupport::Unknown; count],
            config,
            display,
            pipeline,
            mixer,
            slots: Vec::with_capacity(count),
            main: None,
            view: View::Grid,
            generation: 0,
            epoch,
            internal,
            status,
            stats,
            main_loop,
            me: Weak::new(),
            watchdog: None,
            output_clock,
            output_guard: OutputGuard::default(),
            ticks: 0,
            debug_counts,
            fatal: None,
            notifier: Notifier::from_env(),
            pending_status: vec![None; count],
        };
        for i in 0..count {
            let sub = engine.spawn_sub(i, grid_tile(i, count, display), Z_TILE)?;
            engine.slots.push(SubSlot::live(sub));
        }
        Ok(engine)
    }

    /// The pipeline is playing: start the watchdog clocks and the probes.
    fn on_started(&mut self) {
        let now = Instant::now();
        for slot in &mut self.slots {
            if let SlotState::Live(sub) = &mut slot.state {
                sub.started = now;
            }
        }
        self.watchdog = Some(self.add_timeout(WATCHDOG_PERIOD, |engine| {
            engine.watchdog_tick();
            glib::ControlFlow::Continue
        }));
        self.start_probes();
        self.update_stats();
        self.arm_fault_hook();
        if self.notifier.enabled() {
            tracing::info!("telling systemd we are ready; watchdog pings every tick");
        }
        self.notifier.notify("READY=1");
    }

    /// Test hook: with `CAMWALL_FAULT=sink-error`, post an error on the bus
    /// as if from the sink [`FAULT_DELAY`] after PLAYING. This drives the real
    /// fatal classification and exit path.
    fn arm_fault_hook(&self) {
        let Ok(fault) = std::env::var("CAMWALL_FAULT") else {
            return;
        };
        if fault != "sink-error" {
            tracing::warn!("ignoring unknown CAMWALL_FAULT={fault:?}");
            return;
        }
        tracing::warn!(
            "CAMWALL_FAULT=sink-error is set: injecting a sink error in {}s (testing only)",
            FAULT_DELAY.as_secs()
        );
        // The source fires once and is never cancelled; it dies with the loop.
        let _ = self.add_timeout(FAULT_DELAY, |engine| {
            match (engine.pipeline.by_name("sink"), engine.pipeline.bus()) {
                (Some(sink), Some(bus)) => {
                    let msg = gst::message::Error::builder(
                        gst::CoreError::Failed,
                        "injected sink error (CAMWALL_FAULT)",
                    )
                    .src(&sink)
                    .build();
                    if bus.post(msg).is_err() {
                        tracing::warn!("CAMWALL_FAULT: cannot post the error");
                    }
                }
                _ => tracing::warn!("CAMWALL_FAULT: no sink or bus"),
            }
            glib::ControlFlow::Break
        });
    }

    /// Call `f` with the engine every `interval` on the engine's own main
    /// context until it returns `Break`. Cancel with `Source::destroy`
    /// (safe even after the source has finished).
    ///
    /// glib's `timeout_add_local*` and `SourceId::remove` work on the global
    /// default context, which this thread does not run, so they must not be
    /// used here.
    fn add_timeout(
        &self,
        interval: Duration,
        f: impl FnMut(&mut Engine) -> glib::ControlFlow + 'static,
    ) -> glib::Source {
        // The source only ever runs (and is destroyed) on this thread, the
        // one iterating its context, so the guards are never tripped.
        let weak = ThreadGuard::new(self.me.clone());
        let mut f = ThreadGuard::new(f);
        let source =
            glib::timeout_source_new(interval, None, glib::Priority::DEFAULT, move || match weak
                .get_ref()
                .upgrade()
            {
                Some(engine) => (f.get_mut())(&mut engine.borrow_mut()),
                None => glib::ControlFlow::Break,
            });
        source.attach(Some(&self.main_loop.context()));
        source
    }

    fn tile(&self, camera: CameraId) -> Rect {
        grid_tile(camera, self.slots.len(), self.display)
    }

    /// Where camera's slot belongs: stretched full screen while it is the
    /// full-screen camera and no main layer is showing, else its tile.
    fn slot_rect(&self, camera: CameraId) -> (Rect, u32) {
        let main_shown = self
            .main
            .as_ref()
            .is_some_and(|m| m.camera == camera && m.shown);
        if self.view == View::Fullscreen(camera) && !main_shown {
            (full(self.display), Z_STRETCHED_SUB)
        } else {
            (self.tile(camera), Z_TILE)
        }
    }

    fn place_slot(&self, camera: CameraId) {
        let (rect, z) = self.slot_rect(camera);
        self.slots[camera].place(rect, z);
    }

    fn camera_name(&self, camera: CameraId) -> &str {
        &self.config.cameras[camera].name
    }

    fn apply(&mut self, view: View) {
        if view == self.view {
            return;
        }
        tracing::debug!(?view, "applying view");
        self.stats.views_applied.fetch_add(1, Ordering::Relaxed);
        // A main branch may still be connecting; it goes either way.
        self.remove_main();
        self.view = view;
        for camera in 0..self.slots.len() {
            self.place_slot(camera);
        }
        match view {
            View::Grid => {}
            View::Fullscreen(c) if c < self.slots.len() => {
                // Instant stretch of the sub stream (or its placeholder),
                // sharpened by the main stream once its first frame arrives.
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
        self.update_stats();
    }

    // ----- sub streams -------------------------------------------------

    /// Build a Sub branch at `rect`/`zorder` with its watchdog clock, first
    /// buffer and EOS probes, and start it (a no-op before the pipeline
    /// plays). Errors are redacted.
    fn spawn_sub(
        &mut self,
        camera: CameraId,
        rect: Rect,
        zorder: u32,
    ) -> Result<SubBranch, String> {
        self.generation += 1;
        let generation = self.generation;
        let cam = &self.config.cameras[camera];
        let describe = |what: &str, e: glib::BoolError| {
            format!(
                "camera {:?} sub stream {}: {what}: {}",
                cam.name,
                redact_url(&cam.sub_url),
                redact_in_text(&e.to_string())
            )
        };
        let branch = CameraBranch::prepare(
            &self.pipeline,
            &self.mixer,
            camera,
            Stream::Sub,
            &cam.sub_url,
            cam.sub_codec,
            Some(&cam.name),
        )
        .map_err(|e| describe("cannot build", e))?;
        branch.set_rect(rect, zorder);
        let clock = BufferClock::new(self.epoch);
        let tx = self.internal.clone();
        let probe_clock = clock.clone();
        branch.on_buffer(move || {
            if probe_clock.mark() {
                let _ = tx.try_send(Internal::SubFirstBuffer { camera, generation });
            }
        });
        let tx = self.internal.clone();
        branch.on_eos(move || {
            let _ = tx.try_send(Internal::SubEos { camera, generation });
        });
        if let Err(e) = branch.start() {
            let msg = describe("cannot start", e);
            branch.remove();
            return Err(msg);
        }
        Ok(SubBranch {
            branch,
            generation,
            started: Instant::now(),
            clock,
        })
    }

    fn on_sub_error(&mut self, camera: CameraId, bin: &gst::Object, reason: &str) {
        let Some(slot) = self.slots.get(camera) else {
            return;
        };
        match &slot.state {
            SlotState::Live(sub) if is_bin(&sub.branch, bin) => self.fail_live(camera, reason),
            SlotState::Reconnecting { attempt, .. } if is_bin(&attempt.branch, bin) => {
                self.fail_attempt(camera, reason)
            }
            _ => tracing::debug!(
                camera,
                "ignoring an error from a sub branch already removed"
            ),
        }
    }

    /// Route a failure of the branch with `generation` (EOS or watchdog).
    fn on_sub_failure(&mut self, camera: CameraId, generation: u64, reason: &str) {
        let Some(slot) = self.slots.get(camera) else {
            return;
        };
        match &slot.state {
            SlotState::Live(sub) if sub.generation == generation => self.fail_live(camera, reason),
            SlotState::Reconnecting { attempt, .. } if attempt.generation == generation => {
                self.fail_attempt(camera, reason)
            }
            _ => {}
        }
    }

    /// Live -> Placeholder: remove the sub, show the placeholder where it
    /// was, tell the controller (once per outage) and schedule a retry.
    fn fail_live(&mut self, camera: CameraId, reason: &str) {
        let slot = &mut self.slots[camera];
        let state = std::mem::replace(&mut slot.state, SlotState::Placeholder(None));
        let SlotState::Live(sub) = state else {
            slot.state = state;
            return;
        };
        sub.branch.remove();
        slot.attempts = 0;
        // Failed within 30 s of reconnecting: keep the escalated delay.
        slot.live_since = None;
        self.stats.sub_failures.fetch_add(1, Ordering::Relaxed);
        let cam = &self.config.cameras[camera];
        tracing::warn!(
            camera = %cam.name,
            url = %redact_url(&cam.sub_url),
            "sub stream failed ({}); showing the reconnecting tile",
            redact_in_text(reason)
        );
        let placeholder = self.new_placeholder(camera);
        self.slots[camera].state = SlotState::Placeholder(placeholder);
        self.send_status(camera, false);
        self.schedule_retry(camera);
        self.update_stats();
    }

    /// Reconnecting -> Placeholder: drop the attempt and schedule the next.
    fn fail_attempt(&mut self, camera: CameraId, reason: &str) {
        let slot = &mut self.slots[camera];
        let state = std::mem::replace(&mut slot.state, SlotState::Placeholder(None));
        let SlotState::Reconnecting {
            placeholder,
            attempt,
        } = state
        else {
            slot.state = state;
            return;
        };
        attempt.branch.remove();
        slot.state = SlotState::Placeholder(placeholder);
        let n = slot.attempts;
        tracing::info!(
            camera = %self.camera_name(camera),
            attempt = n,
            "reconnect attempt failed ({})",
            redact_in_text(reason)
        );
        self.schedule_retry(camera);
        self.update_stats();
    }

    /// Reconnecting -> Live on the attempt's first buffer.
    fn promote_attempt(&mut self, camera: CameraId) {
        let (rect, z) = self.slot_rect(camera);
        let slot = &mut self.slots[camera];
        let state = std::mem::replace(&mut slot.state, SlotState::Placeholder(None));
        let SlotState::Reconnecting {
            placeholder,
            attempt,
        } = state
        else {
            slot.state = state;
            return;
        };
        if let Some(p) = placeholder {
            p.remove();
        }
        attempt.branch.set_rect(rect, z);
        // The backoff resets only after 30 s of continuous health (watchdog
        // tick), so a camera that keeps failing right after its first frame
        // does not retry every 2 s forever.
        slot.live_since = Some(Instant::now());
        slot.state = SlotState::Live(attempt);
        let n = slot.attempts;
        self.stats.reconnects.fetch_add(1, Ordering::Relaxed);
        tracing::info!(camera = %self.camera_name(camera), attempt = n, "sub stream reconnected");
        self.send_status(camera, true);
        self.update_stats();
    }

    fn new_placeholder(&self, camera: CameraId) -> Option<CameraBranch> {
        let (rect, z) = self.slot_rect(camera);
        let name = self.camera_name(camera);
        let placeholder = match prepare_placeholder(&self.pipeline, &self.mixer, camera, name) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(camera = %name, "cannot build the reconnecting tile: {e}");
                return None;
            }
        };
        placeholder.set_rect(rect, z);
        if let Err(e) = placeholder.start() {
            tracing::warn!(camera = %name, "cannot start the reconnecting tile: {e}");
            placeholder.remove();
            return None;
        }
        Some(placeholder)
    }

    /// Arm the slot's retry timer with its next backoff delay, replacing any
    /// pending one.
    fn schedule_retry(&mut self, camera: CameraId) {
        let slot = &mut self.slots[camera];
        slot.cancel_timer();
        let delay = slot.backoff.next_delay();
        slot.timer_token += 1;
        let token = slot.timer_token;
        let timer = self.add_timeout(delay, move |engine| {
            engine.on_retry_timer(camera, token);
            glib::ControlFlow::Break
        });
        self.slots[camera].timer = Some(timer);
        tracing::info!(
            camera = %self.camera_name(camera),
            "retrying the sub stream in {}s",
            delay.as_secs()
        );
    }

    fn on_retry_timer(&mut self, camera: CameraId, token: u64) {
        let slot = &mut self.slots[camera];
        if slot.timer_token != token {
            return;
        }
        // This source is finishing (the callback returns Break); just drop it.
        slot.timer = None;
        if !matches!(slot.state, SlotState::Placeholder(_)) {
            return;
        }
        slot.attempts += 1;
        let n = slot.attempts;
        let (rect, z) = self.slot_rect(camera);
        self.stats
            .reconnect_attempts
            .fetch_add(1, Ordering::Relaxed);
        let cam = &self.config.cameras[camera];
        tracing::info!(
            camera = %cam.name,
            url = %redact_url(&cam.sub_url),
            attempt = n,
            "reconnecting the sub stream"
        );
        match self.spawn_sub(camera, rect, z + 1) {
            Ok(attempt) => {
                let slot = &mut self.slots[camera];
                let state = std::mem::replace(&mut slot.state, SlotState::Placeholder(None));
                let SlotState::Placeholder(placeholder) = state else {
                    unreachable!("checked above");
                };
                slot.state = SlotState::Reconnecting {
                    placeholder,
                    attempt,
                };
            }
            Err(e) => {
                tracing::warn!("reconnect attempt failed to start: {e}");
                self.schedule_retry(camera);
            }
        }
        self.update_stats();
    }

    /// An error posted by a camera bin while the pipeline is changing state
    /// (typically a camera refusing the connection during startup) marks
    /// that state change as failed: the pipeline stays in PAUSED, the sink
    /// blocks the mixer after preroll and every camera stalls. Once the
    /// failing bin is gone, resume PLAYING. (An error while already PLAYING
    /// also leaves a failed result behind; re-setting PLAYING clears it.)
    fn ensure_playing(&mut self) {
        let (result, current, pending) = self.pipeline.state(gst::ClockTime::ZERO);
        if result.is_ok() {
            return;
        }
        if current == gst::State::Playing && pending == gst::State::VoidPending {
            tracing::debug!("clearing a failed state-change result while playing");
        } else {
            tracing::warn!(
                ?current,
                ?pending,
                "a camera error interrupted a pipeline state change; resuming PLAYING"
            );
        }
        if let Err(e) = self.pipeline.set_state(gst::State::Playing) {
            self.fatal(format!("cannot resume the video pipeline: {e}"));
        }
    }

    fn watchdog_tick(&mut self) {
        let now = Instant::now();
        // From the glib thread: if this loop gets stuck, systemd's watchdog
        // (WatchdogSec) stops hearing from us and restarts the app.
        self.notifier.notify("WATCHDOG=1");
        self.resend_pending_status();
        self.ensure_playing();
        if !self.output_flowing(now) {
            self.log_debug_counts();
            return;
        }
        let stalled: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(camera, slot)| {
                let sub = match &slot.state {
                    SlotState::Live(sub) => sub,
                    SlotState::Reconnecting { attempt, .. } => attempt,
                    SlotState::Placeholder(_) => return None,
                };
                sub.stalled(now)
                    .map(|reason| (camera, sub.generation, reason))
            })
            .collect();
        for (camera, generation, reason) in stalled {
            self.on_sub_failure(camera, generation, &format!("watchdog: {reason}"));
        }
        self.check_main_stall(now);
        self.reset_healthy_backoffs(now);
        self.log_debug_counts();
    }

    /// Reset the backoff of every reconnected camera that has now stayed
    /// live for 30 s (Ruling J).
    fn reset_healthy_backoffs(&mut self, now: Instant) {
        for (camera, slot) in self.slots.iter_mut().enumerate() {
            let Some(since) = slot.live_since else {
                continue;
            };
            if !matches!(slot.state, SlotState::Live(_)) {
                slot.live_since = None;
                continue;
            }
            if backoff_reset_due(now.saturating_duration_since(since)) {
                slot.backoff.reset();
                slot.live_since = None;
                tracing::debug!(camera, "camera healthy for 30s; backoff reset");
            }
        }
    }

    /// Whether the camera stall checks may run this tick (see
    /// [`OutputGuard`]): not while the mixer output is stalled, nor for 5 s
    /// after it resumes. The guard applies only once the output has flowed.
    /// An output stalled for more than 20 s is fatal, so systemd restarts the
    /// app.
    fn output_flowing(&mut self, now: Instant) -> bool {
        match self
            .output_guard
            .check(now, self.output_clock.since_last(now))
        {
            OutputCheck::Run => true,
            OutputCheck::StallStarted(silence) => {
                tracing::warn!(
                    "video output stalled (no buffer for {:.1}s); camera watchdog paused",
                    silence.as_secs_f32()
                );
                false
            }
            OutputCheck::Stalled | OutputCheck::Settling => false,
            OutputCheck::Resumed => {
                tracing::info!("video output resumed");
                false
            }
            OutputCheck::Fatal(_) => {
                self.fatal(format!(
                    "video output stalled for {}s",
                    OUTPUT_STALL_FATAL.as_secs()
                ));
                false
            }
        }
    }

    fn log_debug_counts(&mut self) {
        self.ticks += 1;
        if self.debug_counts && self.ticks.is_multiple_of(DEBUG_COUNTS_TICKS) {
            let slots: Vec<_> = self.slots.iter().map(|s| s.state.name()).collect();
            tracing::info!(
                elements = count_elements(self.pipeline.upcast_ref()),
                mixer_pads = self.mixer.sink_pads().len(),
                slots = ?slots,
                "debug counts"
            );
        }
    }

    /// Tell the controller a camera went online or offline. If the channel
    /// is full, the status is kept and retried every watchdog tick until it
    /// is delivered (or superseded by a newer one).
    fn send_status(&mut self, camera: CameraId, online: bool) {
        self.pending_status[camera] = None;
        match self.status.try_send(Event::CameraStatus { camera, online }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::warn!(camera, online, "status channel full; will resend");
                self.pending_status[camera] = Some(online);
            }
            Err(TrySendError::Closed(_)) => {
                tracing::debug!(camera, online, "status channel closed")
            }
        }
    }

    fn resend_pending_status(&mut self) {
        for camera in 0..self.pending_status.len() {
            if let Some(online) = self.pending_status[camera] {
                if self
                    .status
                    .try_send(Event::CameraStatus { camera, online })
                    .is_ok()
                {
                    self.pending_status[camera] = None;
                    tracing::info!(camera, online, "camera status resent");
                }
            }
        }
    }

    // ----- main stream -------------------------------------------------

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
            // No label: only grid tiles need one, and a textoverlay forces
            // a CPU copy of every full-size frame.
            None,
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
        let clock = BufferClock::new(self.epoch);
        let probe_clock = clock.clone();
        let tx = self.internal.clone();
        branch.on_buffer(move || {
            if probe_clock.mark() {
                let _ = tx.try_send(Internal::MainFirstBuffer { generation });
            }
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
        let tx = self.internal.clone();
        branch.on_eos(move || {
            let _ = tx.try_send(Internal::MainEos { generation });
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
            started: Instant::now(),
            clock,
        });
    }

    fn remove_main(&mut self) {
        if let Some(main) = self.main.take() {
            main.branch.remove();
        }
    }

    /// Drop a failed main branch and put its camera's slot back to the
    /// stretched full-screen layer if that camera is still full screen.
    fn fail_main(&mut self) {
        let Some(main) = self.main.take() else { return };
        let camera = main.camera;
        main.branch.remove();
        self.stats.main_failures.fetch_add(1, Ordering::Relaxed);
        self.place_slot(camera);
        self.update_stats();
    }

    /// A main stream that never delivers a first frame, or stops delivering
    /// without an error, would freeze the top layer: drop back to the
    /// stretched sub. Called only while the output-stall guard lets camera
    /// checks run.
    fn check_main_stall(&mut self, now: Instant) {
        let Some(main) = self.main.as_ref() else {
            return;
        };
        let Some(reason) = main.stalled(now) else {
            return;
        };
        let cam = &self.config.cameras[main.camera];
        tracing::warn!(
            camera = %cam.name,
            url = %redact_url(&cam.main_url),
            "main stream stalled (watchdog: {reason}); keeping the stretched sub stream"
        );
        self.fail_main();
    }

    fn on_main_error(&mut self, camera: CameraId, bin: &gst::Object) {
        let current = self.main.as_ref().is_some_and(|m| is_bin(&m.branch, bin));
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
                self.place_slot(camera);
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
            Internal::MainEos { generation } => {
                let Some(main) = self.main.as_ref() else {
                    return;
                };
                if main.generation != generation {
                    return;
                }
                let cam = &self.config.cameras[main.camera];
                tracing::warn!(
                    camera = %cam.name,
                    url = %redact_url(&cam.main_url),
                    "main stream ended; keeping the stretched sub stream"
                );
                self.fail_main();
            }
            Internal::SubFirstBuffer { camera, generation } => {
                let is_attempt = self.slots.get(camera).is_some_and(|s| {
                    matches!(&s.state, SlotState::Reconnecting { attempt, .. }
                        if attempt.generation == generation)
                });
                if is_attempt {
                    self.promote_attempt(camera);
                }
            }
            Internal::SubEos { camera, generation } => {
                self.on_sub_failure(camera, generation, "end of stream");
            }
            Internal::Probe { camera, result } => {
                // Only fills in an Unknown: a runtime caps check is better
                // evidence than the startup probe.
                if self.support[camera] != MainSupport::Unknown {
                    return;
                }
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

    /// Probe every camera's main stream once, one at a time, on a background
    /// thread that starts after [`PROBE_DELAY`].
    fn start_probes(&self) {
        let targets: Vec<_> = self
            .config
            .cameras
            .iter()
            .take(self.slots.len())
            .enumerate()
            .map(|(i, c)| (i, c.main_url.clone(), c.main_codec))
            .collect();
        let tx = self.internal.clone();
        let spawned = std::thread::Builder::new()
            .name("camwall-probe".into())
            .spawn(move || {
                std::thread::sleep(PROBE_DELAY);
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

    /// Log a fatal pipeline error and stop the main loop; the engine thread
    /// then returns it as `Err`.
    fn fatal(&mut self, error: String) {
        let error = redact_in_text(&error);
        tracing::error!("fatal video pipeline error: {error}");
        if self.fatal.is_none() {
            self.fatal = Some(error);
        }
        self.main_loop.quit();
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
        if let Some(source) = self.watchdog.take() {
            source.destroy();
        }
        for slot in &mut self.slots {
            slot.cancel_timer();
        }
        self.remove_main();
        if let Err(e) = self.pipeline.set_state(gst::State::Null) {
            tracing::warn!("cannot stop the video pipeline: {e}");
        }
    }
}
