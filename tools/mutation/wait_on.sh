#!/usr/bin/env bash
# AGENTS rule 15: wait for a detached run in short slices, showing its progress.
#   /tmp/opencode/wait_on.sh <mutate|stress> [slice-seconds]
# Exit: 0 = finished (the status file is printed), 3 = still running, 1 = gone without finishing.
set -uo pipefail
kind="${1:-mutate}"
slice="${2:-20}"
case "$kind" in
  mutate) status=/tmp/opencode/mutate.status ;;
  stress) status=/tmp/opencode/stress.status ;;
  *) echo "usage: wait_on.sh <mutate|stress> [slice-seconds]"; exit 2 ;;
esac
show() {
  if [ -f "$status" ]; then
    head -1 "$status"
    tail -1 "$status"
  else
    echo "no status file yet ($status)"
  fi
}
if [ -f "$status" ] && head -1 "$status" | grep -q '^finished'; then
  cat "$status"
  exit 0
fi
if ! pgrep -f 'mutate2.py|cargo test' >/dev/null 2>&1; then
  echo "no run in flight and no finish marker:"
  show
  exit 1
fi
start=$SECONDS
while [ $((SECONDS - start)) -lt "$slice" ]; do
  if [ -f "$status" ] && head -1 "$status" | grep -q '^finished'; then
    cat "$status"
    exit 0
  fi
  sleep 5
done
show
exit 3
