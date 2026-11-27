# camwall

camwall turns a Raspberry Pi 4 into a camera wall. It shows up to four Reolink cameras in a 2x2 grid on a screen attached to the Pi. Say "Alexa, turn on the Driveway Camera" and that camera goes full screen. After a timeout, or when you turn it off, the wall returns to the grid (or to a camera you choose as the default view).

It is a Rust program that decodes RTSP streams with GStreamer, composes the grid on the GPU, and shows it straight on the display (KMS), with no desktop needed. Alexa support is a built-in WeMo emulation, so no skill, cloud account or extra hardware is involved.

## Requirements

Hardware:

- Raspberry Pi 4, with a monitor on HDMI
- Up to 4 Reolink cameras on the same network (H.264 recommended)
- An Alexa device on the same subnet as the Pi

Software:

- Raspberry Pi OS based on Debian 13 (trixie), 64-bit, with GStreamer 1.26
- A Windows PC with WSL2 (Debian 13) for building, and Windows OpenSSH for deploying

## Pi setup

1. Flash Raspberry Pi OS 64-bit. Lite is recommended. The desktop image works, but it must boot to the console (see below). Enable SSH and set up key login from your PC.
2. On Lite, install the GStreamer plugins. The desktop image already has them.

   ```
   sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
     gstreamer1.0-plugins-bad gstreamer1.0-gl gstreamer1.0-libav gstreamer1.0-tools
   ```

3. If you use the desktop image, stop the desktop from owning the display, then reboot:

   ```
   sudo systemctl set-default multi-user.target
   sudo reboot
   ```

4. Check that `/boot/firmware/config.txt` contains `dtoverlay=vc4-kms-v3d`. Current images already have it. If you add it, reboot.
5. Give the Pi a fixed address: a DHCP reservation on your router, or a static IP. Alexa stores each device's URL, including the Pi's IP, at discovery. camwall picks up a new address within a minute, but Alexa keeps using the old one until you run discovery again.

The `camwall` system user is created by the deploy script.

## Camera setup

In the Reolink app or web UI, for each camera:

1. Turn on RTSP (Settings, Network, Advanced, Server Settings).
2. Sub stream (called Fluent): keep 640x480, H.264. Give every camera the same frame rate (10 or 15 fps), and set the I-frame interval to the lowest option (1x). A stream can only start at a keyframe, so a short interval makes cameras appear and recover faster.
3. Main stream (called Clear): 1080p H.264 if the camera offers it. camwall decodes in software, and main streams above 1080p (5 MP cameras such as the RLC-510A) are too heavy, so full screen then shows the sub stream enlarged.
4. Test the URL from your PC before putting it in the config:

   ```
   ffplay rtsp://admin:PASSWORD@192.168.1.50:554/h264Preview_01_main
   ```

   VLC works too (Media, Open Network Stream).

Reolink paths are `/h264Preview_01_sub` and `/h264Preview_01_main`. With a Reolink NVR, use the NVR's address and change `01` to the camera's channel (`02`, `03`, …). If a camera only does H.265 on its main stream, use `/h265Preview_01_main` and set `main_codec = "h265"` in the config.

## Building

Builds run in WSL2 Debian and cross-compile to aarch64. One-time setup inside WSL:

```
sudo dpkg --add-architecture arm64 && sudo apt update
sudo apt install -y build-essential pkg-config curl git gcc-aarch64-linux-gnu \
  libc6-dev-arm64-cross libgstreamer1.0-dev:arm64 libgstreamer-plugins-base1.0-dev:arm64
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup target add aarch64-unknown-linux-gnu
```

Then build:

```
scripts/build-pi.sh -p camwall
```

The binary lands at `~/camwall-target/aarch64-unknown-linux-gnu/release/camwall` inside WSL.

## Deploying

From the repo root in Windows PowerShell:

```
.\deploy\deploy.ps1
```

This builds in WSL, copies the binary, unit file and example config to the Pi, and installs and starts the service. It asks for your sudo password on the Pi. The default host is `pi@raspberrypi.local`; use `-PiHost user@host` for another one. Add `-BuildOnly` to build and copy the binary to `%TEMP%\camwall` without touching the Pi.

The first deploy installs an example config. Edit it with your cameras, then restart:

```
sudo nano /etc/camwall/config.toml
sudo systemctl restart camwall
```

Later deploys never overwrite your config. The config file is documented inline.

## Logs

```
journalctl -u camwall -f
```

Passwords in camera URLs are masked in the logs. The service starts on boot and restarts itself 5 seconds after a crash or a fatal video error. It also uses the systemd watchdog: the video thread pings systemd every second, and if the pings stop for 30 seconds (a frozen wall), systemd restarts the app.

## Alexa

1. Start camwall and make sure the Pi and the Alexa device are on the same network.
2. Say "Alexa, discover devices" (or use Devices, Add Device, Other in the Alexa app).
3. Alexa finds one device per camera, named "<Name> Camera" (for example "Driveway Camera"), plus "All Cameras".

Behaviour:

The wall rests on its default view: the grid, or one camera full screen if `default_view` names it in the config.

- Turn a camera on: it goes full screen. It returns to the default view after `fullscreen_timeout_secs` (default 120), or sooner if the camera stays offline for 10 seconds.
- Turn "All Cameras" on: the grid. If the default view is a camera, it returns to that camera after the same timeout.
- Turn any camera, or "All Cameras", off: back to the default view.
- If the default camera itself stays offline for 10 seconds, the grid shows and that camera is tried again after the timeout.

For natural phrases, make an Alexa Routine: When "you say: show the driveway", Action: Smart Home, "Driveway Camera", Power On. Make another for "show all cameras" that switches "All Cameras" on.

If you rename a camera in the config, run discovery again.

## Troubleshooting

**Black screen.** The desktop is probably still running and holding the display (the logs then show kmssink failing with "Device or resource busy"). Check `systemctl get-default`. It must say `multi-user.target`. If it says `graphical.target`, run the `set-default` step from Pi setup and reboot. Also read the logs. If the picture is the wrong size, set the screen size with `output = { width = 1920, height = 1080 }` in the config.

**The Pi runs at 1024x768 or the wrong resolution.** The monitor isn't sending valid identity data (EDID); the kernel log says "EDID has corrupt header". Cheap cables, adapters and HDMI switches cause this. Force the mode by adding `video=HDMI-A-1:1600x900@60D` (your monitor's resolution) to the end of the single line in `/boot/firmware/cmdline.txt`, then reboot.

**A camera tile says "reconnecting".** camwall retries with backoff. Check that the URL works with `ffplay` from another machine, that the codec in the config matches the camera's stream, that RTSP is enabled on the camera, and that the password is right.

**Alexa cannot find devices.** The Pi and the Alexa device must be on the same subnet. Discovery uses UDP multicast on port 1900, and each device listens on TCP ports starting at 52000 (one per camera, plus one for "All Cameras"). Check that your router or any firewall allows both, and that "IGMP snooping" or "client isolation" is not blocking multicast on Wi-Fi.

## Project layout

- `crates/core` - camwall-core: config, layout, reconnect backoff, controller state machine, Alexa/WeMo emulation (SSDP and HTTP)
- `crates/app` - camwall: the binary, GStreamer video engine, per-camera pipelines and watchdogs
- `crates/app/examples` - hardware probes (see Development)
- `scripts` - `build-pi.sh`, the aarch64 cross-build
- `deploy` - systemd unit, example config and `deploy.ps1`
- `spikes` - throwaway decode experiments
- `docs` - plans and design notes

## Development

Unit tests for the core crate run anywhere Rust does. In WSL:

```
cargo test -p camwall-core
```

Two examples help on real hardware (run them on the Pi, or build them with `scripts/build-pi.sh -p camwall --examples`):

- `video_smoke [config.toml] [--hold <secs>]` - shows the grid and cycles grid and full-screen views 50 times, checking that no pipeline elements leak. Without a config it uses test patterns. With `--hold` it just shows the grid for that long and logs stats each second.
- `alexa_probe <CameraName>...` - pretends to be the WeMo devices for those names and logs every on/off event it receives. Use it to check Alexa discovery without running the full app.

Three environment variables help when testing the app itself:

- `CAMWALL_SINK=gl` - draws with `glimagesink` instead of `kmssink`, so camwall (or `video_smoke`) can run as a window inside a desktop session. Set `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` to the desktop's values too. Don't use it for the real wall: on the Pi 4 without a desktop, glimagesink picks a 10-bit colour format the display reads as 8-bit, and camera video turns into colour bands.
- `CAMWALL_FAULT=sink-error` - for testing only. About 5 seconds after the pipeline starts, it posts a GStreamer error as if from the video sink. This drives the real fatal path: the error is logged and the process exits with code 1 without tearing down the pipeline, so systemd can restart it. camwall logs a warning at startup when this is set.
- `CAMWALL_DEBUG_COUNTS=1` - logs pipeline element and mixer pad counts every 5 seconds.

Under systemd the unit is `Type=notify` with `WatchdogSec=30`. camwall sends `READY=1` once the pipeline starts, then `WATCHDOG=1` every second from the video thread. Outside systemd (`NOTIFY_SOCKET` unset) it sends nothing.
