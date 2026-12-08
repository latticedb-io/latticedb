#!/usr/bin/env bash
# AGENTS rule 15: the whole workspace suite N times, detached, with progress.
#   setsid nohup tools/mutation/stress.sh 3 &       then: tools/mutation/wait_on.sh stress 60
# /tmp/opencode/stress.status: line 1 `running` / `finished`, then a progress
# line every 15 s (how many test binaries finished) and one line per run.
set -uo pipefail
runs="${1:-3}"
status=/tmp/opencode/stress.status
# This script's pid: wait_on.sh tells a run in flight by it, not by a name.
pidfile=/tmp/opencode/stress.pid
echo $$ > "$pidfile"
trap 'rm -f "$pidfile"' EXIT
# wait_on.sh reads the FIRST line for `finished` (as mutate2.py writes it):
# the marker replaces `running` there, the progress lines stay below it.
finish() {
  { echo "$1"; tail -n +2 "$status"; } > "$status.tmp"
  mv "$status.tmp" "$status"
}
echo "running" > "$status"
start=$SECONDS
for run in $(seq 1 "$runs"); do
  log=/tmp/opencode/stress-$run.log
  cargo test --workspace > "$log" 2>&1 &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    sleep 15
    echo "run $run/$runs: $(grep -c '^test result:' "$log") test binaries done, $((SECONDS - start)) s elapsed" >> "$status"
  done
  wait "$pid"
  code=$?
  passed=$(grep '^test result:' "$log" | python3 -c '
import sys, re
print(sum(int(m.group(1)) for l in sys.stdin if (m := re.search(r"(\d+) passed", l))))')
  failed=$(grep -c '^test result: FAILED' "$log")
  echo "run $run/$runs DONE: exit $code, $passed passed, $failed test binaries failed, $((SECONDS - start)) s elapsed" >> "$status"
  if [ "$code" -ne 0 ]; then finish "finished (run $run failed: see $log)"; exit 1; fi
done
finish "finished: $runs/$runs green"
