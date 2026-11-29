#!/usr/bin/env bash
# Runs the latency matrix on one Mac: for each config, start a sharer, run the viewer
# for $DURATION seconds, then stop the sharer. Results land in bench/results/*.json.
#
# Needs `livekit-server --dev` running and a release build:
#   cargo build --release -p twincursor-media-spike
# Usage: bench/run-matrix.sh [config-name ...]   (no args = all configs)
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=${BIN:-target/release/tc-spike}
DURATION=${DURATION:-30}
WARMUP=${WARMUP:-5}

# name | sharer flags [| viewer flags]
CONFIGS=(
  "sck-vp8|--capture sck --codec vp8"
  "sck-vp9|--capture sck --codec vp9"
  "sck-h264|--capture sck --codec h264"
  "sck-vp8-noscreencast|--capture sck --codec vp8 --no-screencast"
  "lk-vp8|--capture lk --codec vp8"
  "sck-vp8-1440|--capture sck --codec vp8 --resolution 1440"
  "sck-h264-1440|--capture sck --codec h264 --resolution 1440"
  # The display's own size (above 1440 lines on Retina and 4K displays), H.264 vs HEVC. Without
  # the auto-throttle, which steps a mostly static screen down while the encoder asks for little.
  "sck-h264-native|--capture sck --codec h264 --resolution native --no-adapt"
  "sck-h265-native|--capture sck --codec h265 --resolution native --no-adapt"
  # Text quality on the synthetic pattern: headless, no screen capture, no windows.
  "q-h264-1080|--capture pattern --codec h264 --resolution 1080|--headless --measure-quality"
  "q-vp8-1080|--capture pattern --codec vp8 --resolution 1080|--headless --measure-quality"
  "q-h264-1440|--capture pattern --codec h264 --resolution 1440|--headless --measure-quality"
  "q-vp8-1440|--capture pattern --codec vp8 --resolution 1440|--headless --measure-quality"
  "q-h265-1440|--capture pattern --codec h265 --resolution 1440|--headless --measure-quality"
  # 4K (3840x2160), H.264 vs HEVC.
  "q-h264-2160|--capture pattern --codec h264 --resolution 2160|--headless --measure-quality"
  "q-h265-2160|--capture pattern --codec h265 --resolution 2160|--headless --measure-quality"
  "q-h264-1080-1500k|--capture pattern --codec h264 --resolution 1080 --bitrate-kbps 1500|--headless --measure-quality"
  "q-vp8-1080-1500k|--capture pattern --codec vp8 --resolution 1080 --bitrate-kbps 1500|--headless --measure-quality"
  "q-h264-1440-2500k|--capture pattern --codec h264 --resolution 1440 --bitrate-kbps 2500|--headless --measure-quality"
  # The same without the marker painted into the picture: the round trip comes from the tick in
  # the frame's metadata alone, as in a call started from the app. Compare with q-h264-1080 for
  # what painting costs.
  "q-h264-1080-nomarkers|--capture pattern --codec h264 --resolution 1080 --no-markers|--headless --measure-quality"
  "q-h264-1080-noadapt|--capture pattern --codec h264 --resolution 1080 --no-adapt|--headless --measure-quality"
  "q-h264-2160-4000k|--capture pattern --codec h264 --resolution 2160 --bitrate-kbps 4000|--headless --measure-quality"
  "q-h265-2160-4000k|--capture pattern --codec h265 --resolution 2160 --bitrate-kbps 4000|--headless --measure-quality"
  "q-vp8-1440-2500k|--capture pattern --codec vp8 --resolution 1440 --bitrate-kbps 2500|--headless --measure-quality"
  # Sizing to the viewer: a 4K sharer and a viewer that shows 1080p. The first sends 1920x1080,
  # the second (--ignore-viewport) 3840x2160 as before; compare the sharer's CPU and encode time.
  # q-h264-2160 (no viewport) must look as it did before viewports existed.
  "q-h264-2160-vp1080|--capture pattern --codec h264 --resolution 2160|--headless --measure-quality --viewport 1920x1080"
  "q-h264-2160-vp1080-ignored|--capture pattern --codec h264 --resolution 2160 --ignore-viewport|--headless --measure-quality --viewport 1920x1080"
  # The data-packet path remote-control input takes, during normal video.
  "input-h264|--capture pattern --codec h264 --resolution 1080|--headless --measure-input"
  "input-sck-h264|--capture sck --codec h264 --resolution 1080|--headless --measure-input"
  # Voice: the same headless video with and without the synthetic voice track, to show the
  # screen's latency doesn't change, and the voice's own latency.
  "av-off|--capture pattern --codec h264 --resolution 1080|--headless"
  "av-on|--capture pattern --codec h264 --resolution 1080 --audio pattern|--headless --measure-audio"
  # The real mic on the sharer (it records the room; the viewer plays nothing, so no feedback).
  "av-mic|--capture pattern --codec h264 --resolution 1080 --audio mic|--headless"
  "sck-vp8-nostats|--capture sck --codec vp8 --no-stats|--no-stats"
  "sck-h264-nostats|--capture sck --codec h264 --no-stats|--no-stats"
)

wanted() {
  local name=$1; shift
  [[ $# -eq 0 ]] && return 0
  for w in "$@"; do [[ $w == "$name" ]] && return 0; done
  return 1
}

for entry in "${CONFIGS[@]}"; do
  IFS='|' read -r name flags view_flags <<<"$entry"
  wanted "$name" "$@" || continue

  echo "=== $name ($flags)"
  log=$(mktemp)
  # shellcheck disable=SC2086
  "$BIN" share --audio off $flags >"$log" 2>&1 &
  sharer=$!
  # Wait until the track is published (ICE can take a few seconds).
  for _ in $(seq 60); do
    grep -q "screen track published" "$log" && break
    kill -0 "$sharer" 2>/dev/null || { cat "$log"; exit 1; }
    sleep 0.5
  done
  sleep "$WARMUP"
  # shellcheck disable=SC2086
  "$BIN" view --audio off --duration "$DURATION" --label "$name" ${view_flags:-} >/dev/null 2>&1 &
  viewer=$!
  # Sample CPU (% of one core) of both processes every 2 s while the viewer runs.
  cpu_log=$(mktemp)
  while kill -0 "$viewer" 2>/dev/null; do
    echo "$(ps -o %cpu= -p "$sharer" | tr -d ' ') $(ps -o %cpu= -p "$viewer" | tr -d ' ')" >>"$cpu_log"
    sleep 2
  done
  wait "$viewer" || echo "viewer failed for $name"
  cpu=$(awk 'NF==2 {s+=$1; v+=$2; n++} END {if (n) printf "sharer %.0f%% viewer %.0f%%", s/n, v/n}' "$cpu_log")
  echo "$name cpu: $cpu" | tee -a bench/results/cpu.txt
  rm -f "$cpu_log"
  grep "captured" "$log" | tail -2 || true
  kill -INT "$sharer" 2>/dev/null || true
  wait "$sharer" 2>/dev/null || true
  rm -f "$log"
done

echo "=== summary (ms)"
{
  printf 'label\tfps\trtt_p50\trtt_p95\toneway_p50\toneway_p95\tticks\n'
  for f in bench/results/*.json; do
    # Other tools' results (tc-spike listen) share the folder and have no video in them.
    jq -r 'select(.avg_fps) | [.label, (.avg_fps|floor),
            (.report.rtt_presented.p50 // 0 | floor), (.report.rtt_presented.p95 // 0 | floor),
            (.report.one_way_presented.p50 // 0 | floor), (.report.one_way_presented.p95 // 0 | floor),
            "\(.report.ticks_seen)/\(.report.ticks_sent)"] | @tsv' "$f"
  done | sort
} | column -t -s $'\t'

echo "=== media (sizes sent and received, codec negotiated, time per frame)"
{
  printf 'label\tsent\treceived\tcodec\tencode_ms\tdecode_ms\tkbps\tssim_p5\tlimits\n'
  for f in bench/results/*.json; do
    # Results written before the media summary existed have none.
    jq -r 'select(.media) | .media as $m | [.label,
            ($m.sent_sizes | map("\(.[0])x\(.[1])") | join(",")),
            ($m.received_sizes | map("\(.[0])x\(.[1])") | join(",")),
            "\($m.send_codec)/\($m.recv_codec)",
            ($m.encode_ms_p50 // 0 | . * 100 | round / 100),
            ($m.decode_ms_p50 // 0 | . * 100 | round / 100),
            ($m.recv_kbps_mean // 0 | floor),
            (.report.ssim.p5 // 0 | . * 10000 | floor / 10000),
            ($m.limit_s | map("\(.[0]) \(.[1])s") | join(","))] | @tsv' "$f"
  done | sort
} | column -t -s $'\t'

audio=$(jq -r 'select(.report.audio) | [.label,
  (.report.audio.one_way.p50 // 0 | floor), (.report.audio.one_way.p95 // 0 | floor),
  (.report.audio.rtt.p50 // 0 | floor), (.report.audio.av_offset.p50 // 0 | floor),
  (.report.audio.concealed_pct // 0 | . * 100 | floor / 100),
  "\(.report.audio.bursts_heard)/\(.report.ticks_sent)"] | @tsv' bench/results/*.json 2>/dev/null || true)
if [[ -n $audio ]]; then
  echo "=== voice (ms)"
  {
    printf 'label\toneway_p50\toneway_p95\trtt_p50\tav_p50\tconcealed_%%\theard\n'
    echo "$audio" | sort
  } | column -t -s $'\t'
fi
