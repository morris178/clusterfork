#!/usr/bin/env bash
# Runs the tests on a machine that has far too much to do, as it is when several agents, builds
# and a dev server share it, and measures how long hooks take with and without that.
#
#   crates/cfork/tests/load.sh [SECONDS UNDER LOAD, 480] [BUSY PROCESSES PER CORE, 2.5]
#
# Nothing may be lost, credited to somebody else, or time out. Killing the daemon is not part of
# this: `a_crowd_and_crashes` and `killed_at_any_moment` do that.
set -euo pipefail
cd "$(dirname "$0")/.."

seconds=${1:-480}
factor=${2:-2.5}
busy=$(awk -v n="$(nproc)" -v f="$factor" 'BEGIN { printf "%d", n * f }')
root=$(cd ../.. && pwd)
out=$root/target/load/$(date +%d-%H%M%S)
mark=cfork-load-$$
# On a real disk: in memory, waiting for the disk costs nothing. And a short path, because that of
# a socket must be below 108 characters.
export TMPDIR=$out/t
mkdir -p "$TMPDIR"

loads=()
stop_load() {
  if ((${#loads[@]})); then
    kill "${loads[@]}" 2>/dev/null || true
    wait "${loads[@]}" 2>/dev/null || true
  fi
  loads=()
  if pgrep -f "$mark" >/dev/null; then
    pkill -9 -f "$mark" || true
    echo "some load processes had to be killed" >&2
  fi
}
trap stop_load EXIT

start_load() {
  # Each ends by itself as well, should this script be killed.
  for ((i = 0; i < busy; i++)); do
    timeout "$((seconds + 120))" bash -c 'while :; do :; done' "$mark" &
    loads+=($!)
  done
  for i in 1 2; do
    timeout "$((seconds + 120))" bash -c '
      while :; do
        dd if=/dev/zero of="$1" bs=256K count=1 conv=fsync status=none
        sleep 0.02
      done' "$mark" "$out/written$i" &
    loads+=($!)
  done
}

echo "building"
built=$(mise exec -- cargo test --release -p cfork --no-run 2>&1)
binary() { grep -o "/[^ ()]*/$1-[0-9a-f]*" <<<"$built" | head -1; }
crowd=$(binary crowd) flow=$(binary flow) latency=$(binary latency)
[[ -x $crowd && -x $flow && -x $latency ]] || { echo "$built"; exit 1; }

failed=0
# run NAME SECONDS COMMAND...
run() {
  local log=$out/$1.log limit=$2
  shift 2
  if ! timeout "$limit" "$@" >"$log" 2>&1; then
    failed=$((failed + 1))
    echo "FAILED, see $log"
    grep -aE "panicked|kept in|^test .*FAILED" "$log" | cut -c1-200 || true
  fi
}

tests() {
  run "crowd-$1" 240 "$crowd" --nocapture --skip crashes
  run "flow-$1" 240 "$flow" --test-threads=4 --skip killed_at_any_moment
}

# spread FILE
spread() {
  for event in PreToolUse PostToolUse PostToolBatch "[A-Z]"; do
    grep "^$event" "$1" | awk '{ print $2 }' | sort -n | awk -v name="$event" '
      { v[NR] = $1 / 1000 }
      END {
        if (!NR) exit
        if (name == "[A-Z]") name = "all hooks"
        at50 = int((NR - 1) * 0.5) + 1; at95 = int((NR - 1) * 0.95) + 1
        printf "  %-14s %6d calls   median %7.1f ms   95%% %7.1f ms   longest %7.1f ms\n",
          name, NR, v[at50], v[at95], v[NR]
      }'
  done
}

busy_share() { awk '/^cpu / { print $2 + $3 + $4 + $7 + $8, $5 + $6 }' /proc/stat; }
share() { awk -v a="$1" -v b="$2" 'BEGIN { split(a, x); split(b, y); u = y[1] - x[1]; i = y[2] - x[2];
  printf "%d%%", 100 * u / (u + i) }'; }

echo "without load (load average before: $(cut -d' ' -f1 /proc/loadavg))"
CFORK_TIMES=$out/idle.times
export CFORK_TIMES
for n in 1 2 3; do tests "idle-$n"; done
unset CFORK_TIMES
run latency-idle 240 "$latency" --ignored --nocapture

echo "with $busy busy processes on $(nproc) cores and 2 that write to the disk, for $seconds s"
start_load
sleep 3
from=$(busy_share)
CFORK_TIMES=$out/load.times
export CFORK_TIMES
end=$((SECONDS + seconds)) rounds=0
run latency-load 300 "$latency" --ignored --nocapture
while ((SECONDS < end)); do
  rounds=$((rounds + 1))
  tests "load-$rounds"
done
waiting=$(awk '/^some/ { print $3 }' /proc/pressure/cpu 2>/dev/null || true)
echo "$rounds rounds; CPU $(share "$from" "$(busy_share)") busy, load average $(cut -d' ' -f1 /proc/loadavg), pressure $waiting"
stop_load

tests_run=$(cat "$out"/{crowd,flow}-load-*.log | grep -acE "^test .* \.\.\. " || true)
overwritten=$(cat "$out"/crowd-*.log | grep -ac "was overwritten by a tool" || true)
{
  echo "hooks without load"
  spread "$out/idle.times"
  echo "hooks under load"
  spread "$out/load.times"
  echo "single calls without load"
  grep -a "median\| files of" "$out/latency-idle.log" | sed 's/^/  /' || true
  echo "single calls under load"
  grep -a "median\| files of" "$out/latency-load.log" | sed 's/^/  /' || true
} | tee "$out/summary.txt"
echo "$tests_run tests under load, $failed runs failed; $overwritten saves overwritten by the stand-in tool itself"
echo "logs: $out"
rm -rf "$TMPDIR" "$out"/written*
((failed == 0))
