//! One camera stream as a `gst::Bin` feeding one `glvideomixer` sink pad.
//!
//! A branch is built (`prepare`), optionally given probes, then started
//! (`start`). `build` does both for callers that need no probes. `remove`
//! is the only way a branch leaves the pipeline: it stops the bin, unlinks
//! it, releases the mixer pad and removes the bin, so nothing leaks.
//!
//! A placeholder (`build_placeholder`) is a `CameraBranch` too: a black live
//! test source with a "reconnecting" caption, shown while a camera's sub
//! stream is down.

use camwall_core::config::Codec;
use camwall_core::controller::CameraId;
use camwall_core::redact::redact_url;
use camwall_core::video::Rect;
use glib::prelude::*;
use gstreamer as gst;
use gstreamer::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Sub,
    Main,
    /// The "reconnecting" tile built by [`build_placeholder`].
    Placeholder,
}

impl Stream {
    fn suffix(self) -> &'static str {
        match self {
            Stream::Sub => "sub",
            Stream::Main => "main",
            Stream::Placeholder => "placeholder",
        }
    }
}

/// Bin name for a camera branch: `cam{idx}-sub`, `cam{idx}-main` or
/// `cam{idx}-placeholder`.
pub fn bin_name(camera: CameraId, stream: Stream) -> String {
    format!("cam{camera}-{}", stream.suffix())
}

/// Inverse of [`bin_name`].
pub fn parse_bin_name(name: &str) -> Option<(CameraId, Stream)> {
    let rest = name.strip_prefix("cam")?;
    let (idx, suffix) = rest.split_once('-')?;
    let stream = match suffix {
        "sub" => Stream::Sub,
        "main" => Stream::Main,
        "placeholder" => Stream::Placeholder,
        _ => return None,
    };
    if idx.is_empty() || !idx.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((idx.parse().ok()?, stream))
}

/// Depayloader, parser and decoder factory names for a codec.
///
/// Decoding is in software (gst-libav). The Pi 4's V4L2 hardware decoder gets
/// too few capture buffers from GStreamer for streams that use deep reference
/// lists (Reolink NVRs send High profile, level 5.1), and deadlocks after a few
/// frames. Software decoding of 640×480 sub-streams is cheap on a Pi 4.
pub(crate) fn codec_elements(codec: Codec) -> (&'static str, &'static str, &'static str) {
    match codec {
        Codec::H264 => ("rtph264depay", "h264parse", "avdec_h264"),
        Codec::H265 => ("rtph265depay", "h265parse", "avdec_h265"),
    }
}

/// Set a property from its string form (enum nick, flags, number), failing
/// instead of panicking when the property or value is unknown.
pub(crate) fn set_by_str(
    obj: &impl IsA<glib::Object>,
    prop: &str,
    value: &str,
) -> Result<(), glib::BoolError> {
    let pspec = obj
        .find_property(prop)
        .ok_or_else(|| glib::bool_error!("{} has no property {prop}", obj.type_().name()))?;
    let v = <glib::Value as GstValueExt>::deserialize(value, pspec.value_type())
        .map_err(|_| glib::bool_error!("invalid value {value:?} for property {prop}"))?;
    obj.set_property_from_value(prop, &v);
    Ok(())
}

/// The `media` field of an RTSP stream's caps (`video`, `audio`, …).
fn caps_media(caps: &gst::CapsRef) -> Option<String> {
    caps.structure(0)
        .and_then(|s| s.get::<&str>("media").ok())
        .map(str::to_owned)
}

/// Create an `rtspsrc` (TCP, 200 ms latency) whose video pad links to `sink`.
///
/// The jitterbuffer queue is unbounded: if the branch downstream blocks,
/// packets pile up there and the wall drifts behind live. The leaky queue
/// before the mixer keeps it draining. `drop-on-latency` is deliberately
/// not set: it drops packets mid-frame on NVR bursts, leaving nothing
/// decodable until the next keyframe and tripping the stall watchdog.
///
/// Only video streams are set up: cameras and NVRs also offer audio, and over
/// TCP an unlinked audio pad stops rtspsrc with `not-linked`. If the server
/// restarts its stream (a new SSRC, so a new rtspsrc pad), the new pad
/// replaces the old one on `sink`.
pub(crate) fn make_rtspsrc(url: &str, sink: &gst::Pad) -> Result<gst::Element, glib::BoolError> {
    let src = gst::ElementFactory::make("rtspsrc")
        .name("src")
        .property("location", url)
        .property("latency", 200u32)
        .build()?;
    set_by_str(&src, "protocols", "tcp")?;
    src.connect("select-stream", false, |args| {
        let caps = args.get(2).and_then(|v| v.get::<gst::Caps>().ok());
        let video = caps.as_deref().and_then(caps_media).as_deref() == Some("video");
        Some(video.to_value())
    });
    let sink = sink.downgrade();
    src.connect_pad_added(move |_, pad| {
        let Some(sink) = sink.upgrade() else { return };
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let media = caps_media(&caps);
        if media.as_deref() != Some("video") {
            tracing::debug!(pad = %pad.name(), ?media, "ignoring non-video rtspsrc pad");
            return;
        }
        if let Some(old) = sink.peer() {
            tracing::debug!(old = %old.name(), new = %pad.name(), "server restarted its stream; relinking");
            let _ = old.unlink(&sink);
        }
        if let Err(e) = pad.link(&sink) {
            tracing::warn!(pad = %pad.name(), "cannot link rtspsrc video pad: {e:?}");
        }
    });
    Ok(src)
}

/// Install a probe calling `f(width, height)` once, on the first caps event
/// that carries a size.
pub(crate) fn on_caps_size_of(pad: &gst::Pad, f: impl Fn(u32, u32) + Send + Sync + 'static) {
    pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gst::EventView::Caps(c)) = info.event().map(|e| e.view()) {
            if let Some(s) = c.caps().structure(0) {
                if let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height")) {
                    if w > 0 && h > 0 {
                        f(w as u32, h as u32);
                        return gst::PadProbeReturn::Remove;
                    }
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
}

/// Never drop frames for QoS: on a live wall a late frame beats a frozen tile,
/// and QoS dropping starved branches into watchdog failures under KMS.
fn configure_decoder(dec: &gst::Element) {
    if dec.find_property("qos").is_some() {
        dec.set_property("qos", false);
    }
}

/// A one-frame `queue` that drops the oldest frame when full. Placed last in
/// a camera branch, just before the mixer, so the branch never waits on the
/// mixer: a stall in the mixer or sink costs a dropped frame instead of
/// lasting lag. Not right after the decoder: there it changed how long the
/// decoder's upload buffers stay in use, and tiles flashed each other's
/// pictures.
fn make_leaky_queue() -> Result<gst::Element, glib::BoolError> {
    let q = gst::ElementFactory::make("queue")
        .name("latest")
        .property("max-size-buffers", 1u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()?;
    set_by_str(&q, "leaky", "downstream")?;
    Ok(q)
}

fn make(factory: &str, name: &str) -> Result<gst::Element, glib::BoolError> {
    gst::ElementFactory::make(factory).name(name).build()
}

/// `is-live` `videotestsrc` with `pattern`, capped to 640×360 at 15 fps.
fn live_testsrc(pattern: &str) -> Result<[gst::Element; 2], glib::BoolError> {
    let src = make("videotestsrc", "src")?;
    src.set_property("is-live", true);
    set_by_str(&src, "pattern", pattern)
        .map_err(|_| glib::bool_error!("unknown testsrc pattern {pattern:?}"))?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("width", 640i32)
        .field("height", 360i32)
        .field("framerate", gst::Fraction::new(15, 1))
        .build();
    let filter = gst::ElementFactory::make("capsfilter")
        .name("caps")
        .property("caps", &caps)
        .build()?;
    Ok([src, filter])
}

/// Build and start a "`<label>` — reconnecting…" tile for `camera`, linked
/// to a new mixer pad. See [`prepare_placeholder`].
pub fn build_placeholder(
    pipeline: &gst::Pipeline,
    mixer: &gst::Element,
    camera: CameraId,
    label: &str,
) -> Result<CameraBranch, glib::BoolError> {
    let branch = prepare_placeholder(pipeline, mixer, camera, label)?;
    if let Err(e) = branch.start() {
        branch.remove();
        return Err(e);
    }
    Ok(branch)
}

/// [`build_placeholder`] without starting it, so the caller can place it
/// before its first frame. The bin is named `cam{idx}-placeholder`. If
/// `start` fails, call `remove`.
pub fn prepare_placeholder(
    pipeline: &gst::Pipeline,
    mixer: &gst::Element,
    camera: CameraId,
    label: &str,
) -> Result<CameraBranch, glib::BoolError> {
    let bin = gst::Bin::builder()
        .name(bin_name(camera, Stream::Placeholder))
        .build();
    let mut chain: Vec<gst::Element> = live_testsrc("black")?.into();
    let overlay = gst::ElementFactory::make("textoverlay")
        .name("label")
        .property("text", format!("{label} — reconnecting…"))
        .property("font-desc", "Sans 20")
        .build()?;
    set_by_str(&overlay, "valignment", "center")?;
    set_by_str(&overlay, "halignment", "center")?;
    chain.push(overlay);
    chain.push(make("glupload", "upload")?);
    chain.push(make("glcolorconvert", "convert")?);
    CameraBranch::assemble(
        pipeline,
        mixer,
        camera,
        Stream::Placeholder,
        bin,
        chain,
        None,
    )
}

pub struct CameraBranch {
    camera: CameraId,
    stream: Stream,
    pipeline: gst::Pipeline,
    mixer: gst::Element,
    bin: gst::Bin,
    ghost: gst::GhostPad,
    mixer_pad: gst::Pad,
    parser_src: Option<gst::Pad>,
}

impl CameraBranch {
    /// Build and start a branch. See [`CameraBranch::prepare`].
    pub fn build(
        pipeline: &gst::Pipeline,
        mixer: &gst::Element,
        camera: CameraId,
        stream: Stream,
        url: &str,
        codec: Codec,
        label: Option<&str>,
    ) -> Result<Self, glib::BoolError> {
        let branch = Self::prepare(pipeline, mixer, camera, stream, url, codec, label)?;
        branch.start()?;
        Ok(branch)
    }

    /// Build the bin, add it to the pipeline and link it to a new mixer pad,
    /// without starting it. A Main branch starts hidden (alpha 0). On error
    /// nothing is left in the pipeline. If `start` fails, call `remove`.
    pub fn prepare(
        pipeline: &gst::Pipeline,
        mixer: &gst::Element,
        camera: CameraId,
        stream: Stream,
        url: &str,
        codec: Codec,
        label: Option<&str>,
    ) -> Result<Self, glib::BoolError> {
        if stream == Stream::Placeholder {
            return Err(glib::bool_error!(
                "placeholders are built by build_placeholder"
            ));
        }
        let bin = gst::Bin::builder().name(bin_name(camera, stream)).build();
        let mut chain: Vec<gst::Element> = Vec::new();
        let mut parser_src = None;

        if let Some(pattern) = url.strip_prefix("testsrc://") {
            chain.extend(live_testsrc(pattern)?);
        } else if url.starts_with("rtsp://") {
            let (depay_f, parse_f, dec_f) = codec_elements(codec);
            let depay = make(depay_f, "depay")?;
            let parse = make(parse_f, "parse")?;
            let dec = make(dec_f, "dec")?;
            configure_decoder(&dec);
            let depay_sink = depay
                .static_pad("sink")
                .ok_or_else(|| glib::bool_error!("{depay_f} has no sink pad"))?;
            let src = make_rtspsrc(url, &depay_sink)?;
            bin.add(&src)?;
            parser_src = parse.static_pad("src");
            chain.extend([depay, parse, dec]);
        } else {
            return Err(glib::bool_error!(
                "unsupported camera url {}",
                redact_url(url)
            ));
        }

        if let Some(text) = label {
            let overlay = gst::ElementFactory::make("textoverlay")
                .name("label")
                .property("text", text)
                .property("font-desc", "Sans 14")
                .build()?;
            set_by_str(&overlay, "valignment", "top")?;
            set_by_str(&overlay, "halignment", "left")?;
            chain.push(overlay);
        }
        chain.push(make("glupload", "upload")?);
        chain.push(make("glcolorconvert", "convert")?);
        if parser_src.is_some() {
            chain.push(make_leaky_queue()?);
        }
        Self::assemble(pipeline, mixer, camera, stream, bin, chain, parser_src)
    }

    /// Add `chain` to `bin` (keeping anything already in it, such as an
    /// `rtspsrc`), link it, ghost its last src pad, add the bin to the
    /// pipeline and link it to a new mixer pad. On error nothing is left in
    /// the pipeline.
    fn assemble(
        pipeline: &gst::Pipeline,
        mixer: &gst::Element,
        camera: CameraId,
        stream: Stream,
        bin: gst::Bin,
        chain: Vec<gst::Element>,
        parser_src: Option<gst::Pad>,
    ) -> Result<Self, glib::BoolError> {
        bin.add_many(&chain)?;
        gst::Element::link_many(&chain)?;
        let last_src = chain
            .last()
            .and_then(|e| e.static_pad("src"))
            .ok_or_else(|| glib::bool_error!("last branch element has no src pad"))?;
        let ghost = gst::GhostPad::builder_with_target(&last_src)?
            .name("src")
            .build();
        bin.add_pad(&ghost)?;

        // Everything above only touched the unparented bin; from here on a
        // failure must undo what was added to the pipeline.
        pipeline.add(&bin)?;
        let Some(mixer_pad) = mixer.request_pad_simple("sink_%u") else {
            let _ = pipeline.remove(&bin);
            return Err(glib::bool_error!("glvideomixer refused a sink pad"));
        };
        let branch = CameraBranch {
            camera,
            stream,
            pipeline: pipeline.clone(),
            mixer: mixer.clone(),
            bin,
            ghost,
            mixer_pad,
            parser_src,
        };
        if let Err(e) = branch.ghost.link(&branch.mixer_pad) {
            branch.remove();
            return Err(glib::bool_error!("cannot link branch to mixer: {e:?}"));
        }
        if let Err(e) = set_by_str(&branch.mixer_pad, "sizing-policy", "keep-aspect-ratio") {
            tracing::warn!("mixer pad: {e}");
        }
        if stream == Stream::Main {
            branch.set_visible(false);
        }
        Ok(branch)
    }

    /// Bring the bin to the pipeline's state.
    pub fn start(&self) -> Result<(), glib::BoolError> {
        self.bin.sync_state_with_parent()
    }

    pub fn camera(&self) -> CameraId {
        self.camera
    }

    pub fn stream(&self) -> Stream {
        self.stream
    }

    pub fn bin(&self) -> &gst::Bin {
        &self.bin
    }

    pub fn set_rect(&self, r: Rect, zorder: u32) {
        let pad = &self.mixer_pad;
        pad.set_property("xpos", r.x);
        pad.set_property("ypos", r.y);
        pad.set_property("width", r.w);
        pad.set_property("height", r.h);
        pad.set_property("zorder", zorder);
    }

    /// Pad alpha 1.0 (visible) or 0.0 (hidden).
    pub fn set_visible(&self, visible: bool) {
        self.mixer_pad
            .set_property("alpha", if visible { 1.0f64 } else { 0.0f64 });
    }

    /// Call `f` once, from a streaming thread, when the first buffer leaves
    /// the branch. Install before `start` so it cannot be missed.
    pub fn on_first_buffer(&self, f: impl Fn() + Send + Sync + 'static) {
        self.ghost
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                f();
                gst::PadProbeReturn::Remove
            });
    }

    /// Call `f` from a streaming thread for every buffer that leaves the
    /// branch. Install before `start` so the first one cannot be missed.
    pub fn on_buffer(&self, f: impl Fn() + Send + Sync + 'static) {
        self.ghost
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                f();
                gst::PadProbeReturn::Ok
            });
    }

    /// Call `f` from a streaming thread when an EOS event leaves the branch.
    /// The EOS is dropped so the mixer pad never goes EOS. A bin-internal
    /// EOS does not reach the bus while other mixer pads are live, so this
    /// is how the engine learns about it.
    pub fn on_eos(&self, f: impl Fn() + Send + Sync + 'static) {
        self.ghost
            .add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::EventView::Eos(_)) = info.event().map(|e| e.view()) {
                    f();
                    return gst::PadProbeReturn::Drop;
                }
                gst::PadProbeReturn::Ok
            });
    }

    /// Call `f(width, height)` once, from a streaming thread, when the parser
    /// announces the stream size. Returns false (and does nothing) for
    /// `testsrc://` branches, which have no parser.
    pub fn on_caps_size(&self, f: impl Fn(u32, u32) + Send + Sync + 'static) -> bool {
        match &self.parser_src {
            Some(pad) => {
                on_caps_size_of(pad, f);
                true
            }
            None => false,
        }
    }

    /// Stop the bin, unlink it, release its mixer pad and remove it.
    pub fn remove(self) {
        let name = self.bin.name();
        if let Err(e) = self.bin.set_state(gst::State::Null) {
            tracing::warn!(branch = %name, "cannot stop branch: {e}");
        }
        if self.ghost.peer().as_ref() == Some(&self.mixer_pad) {
            let _ = self.ghost.unlink(&self.mixer_pad);
        }
        self.mixer.release_request_pad(&self.mixer_pad);
        if let Err(e) = self.pipeline.remove(&self.bin) {
            tracing::warn!(branch = %name, "cannot remove branch from pipeline: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_names_round_trip() {
        assert_eq!(bin_name(2, Stream::Main), "cam2-main");
        assert_eq!(parse_bin_name("cam2-main"), Some((2, Stream::Main)));
        assert_eq!(parse_bin_name("cam0-sub"), Some((0, Stream::Sub)));
        assert_eq!(bin_name(3, Stream::Placeholder), "cam3-placeholder");
        assert_eq!(
            parse_bin_name("cam3-placeholder"),
            Some((3, Stream::Placeholder))
        );
        assert_eq!(parse_bin_name("cam-sub"), None);
        assert_eq!(parse_bin_name("camx-sub"), None);
        assert_eq!(parse_bin_name("cam1-other"), None);
        assert_eq!(parse_bin_name("src"), None);
    }
}
