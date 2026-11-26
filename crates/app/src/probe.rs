//! Startup check: what size is a camera's main stream?
//!
//! Runs a throwaway `rtspsrc ! depay ! parse ! fakesink` pipeline (no
//! decoder, so no hardware decoder instance is used) and reads the size from
//! the parser's src caps.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use camwall_core::config::Codec;
use camwall_core::redact::{redact_in_text, redact_url};
use gstreamer as gst;
use gstreamer::prelude::*;

use crate::branch::{codec_elements, make_rtspsrc, on_caps_size_of};

/// Width and height of the stream at `url`, or why it could not be read
/// within `timeout`. `testsrc://` URLs report 640×360 without building
/// anything. Error strings never contain a password.
pub fn probe_main(url: &str, codec: Codec, timeout: Duration) -> Result<(u32, u32), String> {
    if url.starts_with("testsrc://") {
        return Ok((640, 360));
    }
    if !url.starts_with("rtsp://") {
        return Err(format!("unsupported url {}", redact_url(url)));
    }
    gst::init().map_err(|e| format!("GStreamer init failed: {e}"))?;
    let pipeline = gst::Pipeline::new();
    let result = run(&pipeline, url, codec, timeout);
    let _ = pipeline.set_state(gst::State::Null);
    result.map_err(|e| redact_in_text(&e))
}

fn run(
    pipeline: &gst::Pipeline,
    url: &str,
    codec: Codec,
    timeout: Duration,
) -> Result<(u32, u32), String> {
    let err = |e: glib::BoolError| e.to_string();
    let (depay_f, parse_f, _) = codec_elements(codec);
    let depay = gst::ElementFactory::make(depay_f).build().map_err(err)?;
    let parse = gst::ElementFactory::make(parse_f).build().map_err(err)?;
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .map_err(err)?;
    let depay_sink = depay.static_pad("sink").ok_or("depay has no sink pad")?;
    let src = make_rtspsrc(url, &depay_sink).map_err(err)?;
    pipeline
        .add_many([&src, &depay, &parse, &sink])
        .map_err(err)?;
    gst::Element::link_many([&depay, &parse, &sink]).map_err(err)?;

    let (tx, rx) = mpsc::channel();
    let parse_src = parse.static_pad("src").ok_or("parser has no src pad")?;
    on_caps_size_of(&parse_src, move |w, h| {
        let _ = tx.send((w, h));
    });

    pipeline
        .set_state(gst::State::Playing)
        .map_err(|e| format!("probe pipeline failed to start: {e}"))?;
    let bus = pipeline.bus().ok_or("probe pipeline has no bus")?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(size) = rx.try_recv() {
            return Ok(size);
        }
        if Instant::now() >= deadline {
            return Err(format!("no video caps within {timeout:?}"));
        }
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(100),
            &[gst::MessageType::Error],
        );
        if let Some(msg) = msg {
            if let gst::MessageView::Error(e) = msg.view() {
                return Err(format!(
                    "{} ({})",
                    e.error(),
                    e.debug().map(|d| d.to_string()).unwrap_or_default()
                ));
            }
        }
    }
}
