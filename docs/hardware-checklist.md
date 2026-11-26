# camwall hardware checklist

These checks need your Echo, your cameras, or your eyes on the screen. Automated tests on the Pi already cover the rest: video rendering with test patterns, reconnection, Alexa over HTTP, the fatal-error restart, and the systemd watchdog.

Do them in this order. Checks 1 and 2 are the riskiest: if either fails, part of the design has to change, so stop and report back.

## 1. Echo discovery (do first)

The Pi pretends to be WeMo smart plugs. Newer Echo models sometimes don't find these.

1. Build and copy the probe from PowerShell in the repo folder:
   ```powershell
   wsl -d Debian -- bash -lc "cd /mnt/c/path/to/SecurityCameraApp && scripts/build-pi.sh --example alexa_probe"
   ```
   Copy `~/camwall-target/aarch64-unknown-linux-gnu/release/examples/alexa_probe` to the Pi, then run `./alexa_probe Driveway Porch` there.
2. Say "Alexa, discover devices", or use the Alexa app: Devices → + → Add Device → Other → Discover.
3. Pass: "Driveway Camera", "Porch Camera" and "All Cameras" all appear. "Alexa, turn on Driveway Camera" logs `ShowCamera(0)`, and "Alexa, turn on All Cameras" logs `ShowGrid`.

If nothing appears, check that the Echo and the Pi are on the same network (not a guest Wi-Fi), then report back. The fallback is Philips Hue emulation, which needs new work.

## 2. Decode capacity with your real cameras

1. On the Pi: `sudo apt install gstreamer1.0-tools`.
2. Run the probe with four sub-stream URLs and one main-stream URL:
   ```bash
   WIDTH=1600 HEIGHT=900 ./spikes/decode-probe.sh <sub1> <sub2> <sub3> <sub4> <main>
   ```
   Add `CODEC_MAIN=h265` if that main stream is H.265.
3. Pass: smooth video, total CPU under 50%, under 75 °C after 5 minutes, and `throttled=0x0`. Write the results into the comment block at the top of the script.
4. Check that the exact decoder → label chain negotiates, since camwall puts a text label on each grid tile:
   ```bash
   gst-launch-1.0 -v rtspsrc location="<sub1>" protocols=tcp latency=200 ! rtph264depay ! h264parse ! v4l2h264dec ! textoverlay text=test ! glupload ! glimagesink
   ```
   Pass: video with "test" in the corner. A `not-negotiated` error means the label needs a `v4l2convert` in front of it. Report back if you see that.

## 3. Screen resolution

The Pi reports 1920×1080 as the monitor's preferred mode, but you said the screen is 1600×900. If it's really a 1600×900 panel, set `output = { width = 1600, height = 900 }` in `/etc/camwall/config.toml`.

## 4. Install

1. Make the Pi boot without the desktop: `sudo systemctl set-default multi-user.target`, then reboot.
2. On this PC, from the repo folder: `.\deploy\deploy.ps1`. It asks for the Pi's sudo password once.
3. Edit `/etc/camwall/config.toml` on the Pi (`sudo nano /etc/camwall/config.toml`) with your real camera URLs, then `sudo systemctl restart camwall`.
4. Run `journalctl -u camwall -b`. Pass: no errors, no warnings about cache or registry writes, and the service shows `active (running)` in `systemctl status camwall`.

## 5. Watch the screen

- The grid shows every camera with its name in the corner.
- "Alexa, turn on Driveway Camera" goes full screen at once and sharpens within about 2 s.
- It returns to the grid on its own after 2 minutes.

## 6. Alexa voice

Re-run discovery now that the real service is running, then delete the probe's old devices if they show up twice. Optionally add Routines in the Alexa app, for example "Alexa, show the driveway" → turn on Driveway Camera.

## 7. Unplug a camera

- Pull one camera's network cable. Within about 6 s its tile reads "<Name> — reconnecting…". Plug it back in, and it returns on the next retry (at most 30 s).
- Repeat with that camera full screen. The view returns to the grid about 10 s after the camera drops.

## 8. Forced restart

1. `sudo systemctl edit camwall`, add these lines, save, then `sudo systemctl restart camwall`:
   ```ini
   [Service]
   Environment=CAMWALL_FAULT=sink-error
   ```
2. Pass: `journalctl -u camwall -f` shows the injected error, exit 1, and a restart about every 10 s.
3. Remove those lines (`sudo systemctl revert camwall`) and restart.

## 9. Reboot

Reboot the Pi. Pass: the grid appears without anyone logging in.
