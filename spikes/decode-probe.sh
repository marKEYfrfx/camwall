#!/usr/bin/env bash
# camwall decode capacity probe (Task 2 hardware gate)
#
# HOW TO RUN (on the Pi, from a console with no desktop; KMS/GBM):
#   1. sudo apt install gstreamer1.0-tools   (not installed yet)
#   2. [WIDTH=1600 HEIGHT=900 CODEC_MAIN=h264|h265] ./spikes/decode-probe.sh CAM1 CAM2 CAM3 CAM4 MAIN
#   3. Watch the screen for smoothness; fill in the results below from decode-probe-<timestamp>.log.
#
# GATE: smooth video, total CPU < 50%, temp < 75 C at 5 min, get_throttled = throttled=0x0.
#
# RESULTS (fill in):
#   Date:
#   Streams tested:     (sub cams 1-4 codec/res, main cam codec/res, CODEC_MAIN=)
#   Output size:
#   CPU % (total):
#   Temperature @5min:
#   get_throttled:
#   Video smooth:
#   v4l2slh265dec ok:   (only if CODEC_MAIN=h265)
#   PASS / FAIL:
set -euo pipefail

if [ "$#" -lt 5 ]; then
  echo "usage: $0 SUB1_URL SUB2_URL SUB3_URL SUB4_URL MAIN_URL" >&2
  echo "env: WIDTH (1600) HEIGHT (900) CODEC_MAIN (h264|h265)" >&2
  exit 2
fi

W="${WIDTH:-1600}"
H="${HEIGHT:-900}"
CODEC_MAIN="${CODEC_MAIN:-h264}"
QW=$((W / 2))
QH=$((H / 2))
DURATION=300
INTERVAL=10

case "$CODEC_MAIN" in
  h264) MAIN_DEC="rtph264depay ! h264parse ! v4l2h264dec" ;;
  h265) MAIN_DEC="rtph265depay ! h265parse ! v4l2slh265dec" ;;
  *) echo "CODEC_MAIN must be h264 or h265" >&2; exit 2 ;;
esac
SUB_DEC="rtph264depay ! h264parse ! v4l2h264dec"

export GST_GL_WINDOW=gbm GST_GL_PLATFORM=egl GST_GL_API=gles2

LOG="decode-probe-$(date +%Y%m%d-%H%M%S).log"
: > "$LOG"
log() { printf '%s\n' "$*" | tee -a "$LOG"; }

# Pipeline as one string (gst-launch parses it); URLs quoted inside.
PIPE="glvideomixer name=m"
PIPE+=" sink_0::xpos=0 sink_0::ypos=0 sink_0::width=$QW sink_0::height=$QH sink_0::zorder=1"
PIPE+=" sink_1::xpos=$QW sink_1::ypos=0 sink_1::width=$QW sink_1::height=$QH sink_1::zorder=1"
PIPE+=" sink_2::xpos=0 sink_2::ypos=$QH sink_2::width=$QW sink_2::height=$QH sink_2::zorder=1"
PIPE+=" sink_3::xpos=$QW sink_3::ypos=$QH sink_3::width=$QW sink_3::height=$QH sink_3::zorder=1"
PIPE+=" sink_4::xpos=0 sink_4::ypos=0 sink_4::width=$W sink_4::height=$H sink_4::zorder=10"
PIPE+=" ! glimagesink sync=false"
i=0
for url in "$1" "$2" "$3" "$4"; do
  PIPE+=" rtspsrc location=\"$url\" protocols=tcp latency=200 ! $SUB_DEC ! glupload ! m.sink_$i"
  i=$((i + 1))
done
PIPE+=" rtspsrc location=\"$5\" protocols=tcp latency=200 ! $MAIN_DEC ! glupload ! m.sink_4"

log "decode-probe start $(date -Is): output ${W}x${H}, quadrant ${QW}x${QH}, main codec $CODEC_MAIN"
log "streams: cam1..cam4, main (URLs withheld)"

GST_PID=""
cleanup() {
  local rc=0
  if [ -n "$GST_PID" ]; then
    if kill -0 "$GST_PID" 2>/dev/null; then
      kill -INT "$GST_PID" 2>/dev/null || true
      for _ in 1 2 3 4 5; do kill -0 "$GST_PID" 2>/dev/null || break; sleep 1; done
      kill -KILL "$GST_PID" 2>/dev/null || true
    fi
    wait "$GST_PID" 2>/dev/null || rc=$?
    log "gst-launch exited, status $rc"
    GST_PID=""
  fi
}
trap cleanup EXIT
trap 'log "interrupted"; exit 130' INT TERM

# Mask credentials (scheme://user:pass@host) in any gst-launch output.
# shellcheck disable=SC2086  # intentional word splitting of the pipeline string
gst-launch-1.0 -e $PIPE > >(sed -u -E 's#://[^/@ ]*@#://***@#g' | tee -a "$LOG") 2>&1 &
GST_PID=$!

elapsed=0
while [ "$elapsed" -lt "$DURATION" ]; do
  if ! kill -0 "$GST_PID" 2>/dev/null; then
    log "pipeline exited early at ${elapsed}s"
    break
  fi
  log "=== t=${elapsed}s $(date -Is) ==="
  { top -bn1 | head -15; } 2>&1 | tee -a "$LOG" || true
  { vcgencmd measure_temp; vcgencmd get_throttled; } 2>&1 | tee -a "$LOG" || true
  sleep "$INTERVAL"
  elapsed=$((elapsed + INTERVAL))
done
log "sampling done at ${elapsed}s"
