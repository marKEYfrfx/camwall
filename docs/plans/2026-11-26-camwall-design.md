# camwall — Design

**Date:** 2026-11-26
**Status:** Approved for implementation

## Goal

A live camera wall for up to four Reolink cameras, running on a Raspberry Pi 4
connected to a 1600×900 display. It shows all cameras in a 2×2 grid. Alexa voice
commands switch one camera to full screen, and the view returns to the grid
after a timeout.

## Scope

**In scope**
- Live viewing of 1–4 cameras on the Pi's attached display.
- Grid view by default. Full-screen view of one camera on command.
- Automatic return to the grid after a set time (default 2 minutes).
- Alexa control without a cloud skill or smart-home hub.

**Out of scope (YAGNI)**
- Recording, playback, and motion events.
- Web UI or remote viewing.
- More than four cameras.
- Echo Show playback.

## Architecture

The app is one Rust binary, `camwall`, running on Raspberry Pi OS Lite (64-bit)
with no desktop. systemd starts it at boot and restarts it if it fails.

Four components talk to each other through Tokio message channels:

```
Alexa bridge ──commands──▶ Controller ──view state──▶ Video engine
                              ▲                          │
                              └──────camera status───────┘
```

1. **Config loader.** Reads `/etc/camwall/config.toml` at startup.
2. **Controller.** A pure state machine that decides what the screen shows.
3. **Video engine.** Owns the GStreamer pipeline and draws to the display.
4. **Alexa bridge.** Emulates Belkin WeMo plugs on the local network.

## Configuration

```toml
fullscreen_timeout_secs = 120
# output = { width = 1600, height = 900 }   # optional; detected by default

[[camera]]
name       = "Driveway"          # also the Alexa device name ("Driveway Camera")
sub_url    = "rtsp://user:pass@192.168.1.20:554/h264Preview_01_sub"
sub_codec  = "h264"
main_url   = "rtsp://user:pass@192.168.1.20:554/h264Preview_01_main"
main_codec = "h264"
```

Validation rejects a missing file, invalid TOML, duplicate names, more than four
cameras, and unknown codecs. The file is readable only by the service account.

## Video engine

**Output.** The engine detects the display mode at startup (1600×900 here).
`glimagesink` renders directly through KMS/GBM, with no X or Wayland.

**Per-camera branch (grid):**

```
rtspsrc (TCP, low latency) → rtph264depay/rtph265depay → parse
  → v4l2 hardware decoder → glupload → glvideomixer sink pad
```

`glvideomixer` places the four sub-streams in 800×450 quadrants and draws each
camera's name in a corner.

**Full screen.** The engine adds a fifth branch for the chosen camera's main
stream as a full-size top layer. The grid branches keep running underneath, so
the return to the grid is instant. While the main stream connects (about
1–2 seconds), the engine scales that camera's grid tile to full screen so the
switch feels immediate.

**Decoder constraints.** The Pi 4 decodes H.264 up to 1080p and H.265 up to 4K
in hardware.
- Recommended camera setup: main streams at 1080p in H.264. A 1440p main
  stream exceeds the H.264 decoder limit, so it needs H.265. At 1600×900,
  higher resolutions add no visible detail.
- At startup the engine checks each stream's codec and resolution against these
  limits. If a main stream is unsupported, it logs a warning and uses the
  sub-stream for full screen instead.
- H.265 uses GStreamer's stateless V4L2 decoder (`v4l2slh265dec`), which is less
  mature. The early test must verify it.

**Offline cameras.** Each branch fails and recovers on its own. A failed tile
shows a dark panel reading "<Name> — reconnecting…" and retries with increasing
delays: 2 s, 4 s, 8 s, up to 30 s.

## Controller

States: `Grid` and `Fullscreen { camera, returns_at }`.

| Event                                       | Result                            |
|---------------------------------------------|-----------------------------------|
| `ShowCamera(X)`                             | Fullscreen on X; timer reset      |
| `ShowCamera(X)` while X is already full     | Timer reset only                  |
| `ShowGrid`                                  | Grid                              |
| Timer expires                               | Grid                              |
| Full-screen camera offline for more than 10 s | Grid                            |

The controller contains no GStreamer or network code. It takes events and
returns the desired view, so it can be unit-tested in full.

## Alexa bridge

- Answers SSDP discovery (UDP 1900 multicast) for one device per camera
  ("Driveway Camera") plus "All Cameras".
- Each device gets an HTTP endpoint on its own port, starting at 52000, that
  handles WeMo `SetBinaryState` and `GetBinaryState` requests.
- "Turn on <Camera>" sends `ShowCamera`. "Turn on All Cameras" sends `ShowGrid`.
  "Turn off" on any device sends `ShowGrid`.
- `GetBinaryState` reports "on" only for whatever is showing.
- For more natural phrasing ("Alexa, show the driveway"), set up Alexa Routines
  in the Alexa app. This needs no code.

**Risk.** Newer Echo models may not discover WeMo emulation reliably. The early
test checks this first. The fallback is Philips Hue emulation, which needs
port 80.

## Error handling

| Failure                         | Behavior                                         |
|---------------------------------|--------------------------------------------------|
| Bad config                      | Log a clear error and exit; systemd retries      |
| Camera offline                  | Reconnecting tile with increasing retry delays; others unaffected |
| Pipeline or display failure     | Log and exit; systemd restarts after 5 s         |
| Alexa bridge failure            | Retry in the background; video keeps running     |

Logging uses `tracing` and writes to the systemd journal
(`journalctl -u camwall`). Passwords are removed from logged stream addresses.

## Build and deployment

- Cross-compile for `aarch64-unknown-linux-gnu` with `cross`, using a custom
  Docker image that includes the GStreamer development files.
- A deploy script copies the binary, config, and systemd unit to the Pi over SSH.
- The README documents Pi setup: GStreamer packages, the GPU driver
  (`vc4-kms-v3d`), and a service account in the `video` and `render` groups.

## Testing

- **Controller:** full unit tests, with timers driven by Tokio's paused clock.
- **Config:** parsing and validation tests.
- **Alexa bridge:** tests that replay recorded Echo SSDP and SOAP messages.
- **Video engine:** an on-Pi smoke test using `videotestsrc`. Real cameras are
  checked by hand.

## Milestones

1. **Early test.** Echo discovers and controls an emulated WeMo device. The Pi
   decodes four sub-streams plus one main stream with acceptable CPU use and
   temperature.
2. Config loader and controller, with tests.
3. Video engine: grid, then full screen, then reconnection.
4. Alexa bridge connected to the controller.
5. Deployment script, systemd unit, and README.
