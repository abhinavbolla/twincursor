#!/usr/bin/env bash
# The delay figures in a call started the way the desktop app starts one, on one machine, with
# nobody at the Mac.
#
# Starts `tc-engine share --ipc` with exactly the flags the app passes (synthetic pattern instead
# of the screen, no voice) and a headless `tc-engine view --ipc`, and checks their events:
#
#   the guest's `stats` carry a screen round trip (`screen_rtt_ms`) and an input round trip
#   (`input_rtt_ms`) within a few seconds of video arriving, and the sharer's carry the guest's;
#   with the sharer frozen (SIGSTOP), the guest's figures go to null rather than staying at
#   their last value, and come back once it runs again;
#   no frame carries a latency marker in its picture.
#
# Then the same call with `--markers`, the hidden flag that paints the marker, to show that the
# check above can see one.
#
# Needs `livekit-server --dev` running, jq, and a release build:
#   cargo build --release -p twincursor-engine-cli
# Usage: bench/latency-e2e.sh   (BIN=path/to/tc-engine to use another build)
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=${BIN:-target/release/tc-engine}
OUT=${OUT:-bench/results/latency-e2e-$(date +%s)}
# How long after the guest's first video stats the round trip may take to show.
FIRST_BOUND_S=${FIRST_BOUND_S:-5}
mkdir -p "$OUT"

failed=0
pass() { echo "  ok: $1"; }
fail() { echo "  FAIL: $1"; failed=1; }

# Waits up to $3 seconds (default 20) for a line of events file $1 to match jq filter $2.
wait_for() {
  local file=$1 filter=$2 limit=${3:-20}
  for _ in $(seq $((limit * 10))); do
    if [[ -s $file ]] && jq -e -s "map(select($filter)) | length > 0" "$file" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}
check() { if wait_for "$1" "$2" "${4:-20}"; then pass "$3"; else fail "$3"; fi; }
# Waits up to $3 seconds for a line of log $1 to match regex $2.
wait_log() {
  for _ in $(seq $(($3 * 10))); do
    grep -Eq "$2" "$1" 2>/dev/null && return 0
    sleep 0.1
  done
  return 1
}

pids=()
holders=()
cleanup() {
  for pid in "${pids[@]}"; do
    kill -CONT "$pid" 2>/dev/null || true
    kill -INT "$pid" 2>/dev/null || true
  done
  # Background jobs of a script ignore SIGINT.
  for pid in "${holders[@]}"; do kill -TERM "$pid" 2>/dev/null || true; done
}
trap cleanup EXIT

# Starts a sharer and a guest in room $1 with extra sharer flags $2..; files under $OUT/$1.
call() {
  local room=$1 dir=$OUT/$1
  shift
  mkdir -p "$dir"
  mkfifo "$dir/share.in" "$dir/view.in"
  # The flags `engine_args` in apps/desktop/src-tauri/src/engine.rs builds for a share without a
  # call pass, with voice off and the pattern test hook.
  "$BIN" share --ipc --room="$room" --name=Alex --audio=off --resolution=1080 --codec=h264 \
    --allow-control --exclude-app-pid=$$ --capture=pattern "$@" \
    <"$dir/share.in" >"$dir/share.jsonl" 2>"$dir/share.log" &
  sharer=$!
  pids+=("$sharer")
  # Holds stdin open: the engine leaves when it closes.
  sleep 600 >"$dir/share.in" &
  holders+=($!)
  disown $!
  "$BIN" view --ipc --room="$room" --name=Sam --audio=off --headless \
    <"$dir/view.in" >"$dir/view.jsonl" 2>"$dir/view.log" &
  viewer=$!
  pids+=("$viewer")
  sleep 600 >"$dir/view.in" &
  holders+=($!)
  disown $!
}

echo "=== a call as the app starts it (events in $OUT)"
call "latency-app-$$"
dir=$OUT/latency-app-$$
check "$dir/view.jsonl" '.event == "stats" and .fps > 0' "guest receives video" 30
check "$dir/view.jsonl" '.event == "stats" and .screen_rtt_ms != null' \
  "guest's stats carry the screen's round trip within ${FIRST_BOUND_S} s" "$FIRST_BOUND_S"
check "$dir/view.jsonl" '.event == "stats" and .input_rtt_ms != null' "guest's stats carry the input round trip" 5
check "$dir/share.jsonl" '.event == "stats" and .screen_rtt_ms != null' "sharer's stats carry the guest's round trip" 5
sleep 4
last=$(jq -c -s 'map(select(.event == "stats")) | last | {screen_rtt_ms, input_rtt_ms, rtt_ms}' "$dir/view.jsonl")
echo "  guest's latest: $last"
if jq -e '.screen_rtt_ms > 0 and .screen_rtt_ms < 1000 and .input_rtt_ms > 0 and .input_rtt_ms < 1000' <<<"$last" >/dev/null; then
  pass "both figures are plausible (between 0 and 1000 ms)"
else
  fail "figures out of range: $last"
fi

echo "=== the sharer freezes: no figure may outlive its window"
kill -STOP "$sharer"
sleep 7
from=$(wc -l <"$dir/view.jsonl")
sleep 3
frozen=$(tail -n +"$((from + 1))" "$dir/view.jsonl" | jq -c -s 'map(select(.event == "stats"))')
kill -CONT "$sharer"
if jq -e 'length > 0 and all(.screen_rtt_ms == null and .input_rtt_ms == null)' <<<"$frozen" >/dev/null; then
  pass "7–10 s into the freeze, the guest's figures are null ($(jq length <<<"$frozen") stats events)"
else
  fail "while the sharer was frozen the guest reported: $frozen"
fi
from=$(wc -l <"$dir/view.jsonl")
ok=0
for _ in $(seq 150); do
  if tail -n +"$((from + 1))" "$dir/view.jsonl" | jq -e -s 'map(select(.event == "stats" and .screen_rtt_ms != null)) | length > 0' >/dev/null 2>&1; then
    ok=1
    break
  fi
  sleep 0.1
done
[[ $ok == 1 ]] && pass "the round trip comes back once the sharer runs again" || fail "no round trip after the sharer ran again"

if wait_log "$dir/view.log" 'markers in the picture [0-9]+ of [1-9][0-9]* frames' 20; then
  line=$(grep -Eo 'markers in the picture [0-9]+ of [0-9]+ frames' "$dir/view.log" | tail -1)
  [[ $line == "markers in the picture 0 of "* ]] && pass "no marker in the picture: $line" || fail "a marker was painted: $line"
else
  fail "the guest never logged how many frames carried a marker"
fi
grep -E 'RTT \(tick→presented\)' "$dir/view.log" | tail -1 | sed 's/^.*INFO [^ ]* /  guest log: /'
echo '{"cmd":"leave"}' >"$dir/view.in" || true
echo '{"cmd":"leave"}' >"$dir/share.in" || true
cleanup
pids=()
holders=()

echo "=== the same with --markers, so the check above can see a marker"
call "latency-markers-$$" --markers
dir=$OUT/latency-markers-$$
if wait_log "$dir/view.log" 'markers in the picture [1-9][0-9]* of' 40; then
  pass "with --markers the guest sees them: $(grep -Eo 'markers in the picture [0-9]+ of [0-9]+ frames' "$dir/view.log" | tail -1)"
else
  fail "with --markers the guest saw no marker"
fi
echo '{"cmd":"leave"}' >"$dir/view.in" || true
echo '{"cmd":"leave"}' >"$dir/share.in" || true

if [[ $failed == 0 ]]; then echo "=== all passed"; else echo "=== FAILED"; fi
exit "$failed"
