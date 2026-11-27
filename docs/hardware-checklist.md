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

## 2. Decode capacity with your real cameras (done 2026-11-26)

Tested with four RLC-510A cameras through a Reolink NVR. Findings, all fixed in the code:

- The Pi's hardware H.264 decoder deadlocks on the NVR's streams (High profile, level 5.1) because GStreamer gives it too few buffers. camwall now decodes in software: four 640×480 sub-streams use about a quarter of the Pi's CPU.
- The 2560×1920 main streams are too big, so full screen shows the sub stream enlarged.
- glimagesink without a desktop drew in a 10-bit colour format the screen read as 8-bit (psychedelic colours). camwall now shows the grid through kmssink.
- The NVR sends audio, which stalled video until camwall stopped requesting it.

## 3. Screen resolution (done 2026-11-26)

The monitor (Acer, 1600×900) sends corrupt EDID, so the Pi fell back to 1024×768. Fixed by adding `video=HDMI-A-1:1600x900@60D` to `/boot/firmware/cmdline.txt`. The config sets `output = { width = 1600, height = 900 }`.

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
