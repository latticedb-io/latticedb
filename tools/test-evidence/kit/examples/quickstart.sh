#!/usr/bin/env bash
# The guide's full walkthrough — launch a server, connect over TCP + STARTTLS
# and UDS, exercise schema/writes/reads/cursors/script-/shell/lifecycle, then
# exercise local --config, user, backup/restore, verify, and audit export.
# Its full output on this release build is saved in quickstart.out.
#
#   ./quickstart.sh
set -euo pipefail
export NO_COLOR=1
HERE="$(cd "$(dirname "$0")" && pwd)"
SERVER="${LATTICEDB_SERVER:-$HERE/../latticedb}"
CLI="${LATTICEDB_CLI:-$HERE/../latticedb-cli}"
[ -x "$SERVER" ] || SERVER=latticedb
[ -x "$CLI" ] || CLI=latticedb-cli

WORK="$(mktemp -d)"
SERVE_PID=""
cleanup() {
  if [ -n "$SERVE_PID" ] && kill -0 "$SERVE_PID" 2>/dev/null; then
    kill -TERM "$SERVE_PID" 2>/dev/null || true
    wait "$SERVE_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT
cd "$HERE"

mkdir -p "$WORK/run" "$WORK/logs"
chmod 0700 "$WORK/run"
export XDG_RUNTIME_DIR="$WORK/run"

# Pick an unused local TCP port.
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
PW="quickstart-demo-pass"

run_cli() {
  echo
  echo "\$ latticedb-cli $*"
  set +e
  "$CLI" "$@" 2> "$WORK/stderr"
  local rc=$?
  set -e
  echo "  (exit $rc)"
  grep -v '^20[0-9][0-9]-' "$WORK/stderr" | grep -v '^{"timestamp":' | sed 's/^/  /' || true
}

echo "### 1. Initialize a Host with TCP + STARTTLS"
printf '%s\n' "$PW" | "$SERVER" init --dir "$WORK/host" --profile dev --tcp "127.0.0.1:$PORT" --password-stdin > "$WORK/init.out"
cat "$WORK/init.out"
SOCK="$(awk '/^socket/{print $2}' "$WORK/init.out")"
CERT="$WORK/host/tls/server-cert.pem"

# Write server logs as JSON to a file so audit export can verify them after shutdown.
sed -e "s|^log_dest = \"stderr\"|log_dest = \"$WORK/logs/server.log\"|" \
    -e 's|^log_format = "text"|log_format = "json"|' \
    "$WORK/host/config.toml" > "$WORK/host/config.toml.tmp"
mv "$WORK/host/config.toml.tmp" "$WORK/host/config.toml"

echo
echo "### 2. Start the server"
"$SERVER" serve --dir "$WORK/host" > "$WORK/serve.out" 2> "$WORK/serve.err" &
SERVE_PID=$!
for _ in $(seq 1 100); do
  if [ -S "$SOCK" ] && grep -q 'serving ' "$WORK/serve.out" 2>/dev/null; then
    break
  fi
  sleep 0.05
done
cat "$WORK/serve.out"

export LATTICEDB_PASSWORD="$PW"
TCP_URL="latticedb://admin@127.0.0.1:$PORT/demo?tls=verify_full&tls_ca=$CERT"
UDS_URL="latticedb://admin@/demo?host=$SOCK"
export LATTICEDB_URL="$TCP_URL"

echo
echo "### 3. Connect over TCP + STARTTLS (verify_full) and apply schema"
run_cli status
run_cli database list
run_cli schema plan schema.txt
run_cli schema apply schema.txt

echo
echo "### 4. Write, act, and read over the wire"
run_cli script tour.txt
run_cli snapshot --graph pm
run_cli cursor --attr title
run_cli --format json read-node 1

echo
echo "### 5. Streaming script - and interactive shell over the wire"
echo
echo '$ printf ... | latticedb-cli --format json script -'
printf 'txn begin\ncreate-node --graph pm --type project title="Streamed atomic"\ntxn commit\n' \
  | "$CLI" --format json script -

echo
echo '$ printf ... | latticedb-cli --format json shell'
printf '.help\nread-node 2\n.quit\n' \
  | "$CLI" --format json shell | head -n 8

echo
echo "### 6. Live database lifecycle over the wire + Unix socket connect"
run_cli database create second
run_cli --connect "$UDS_URL" database list

echo
echo "### 7. Refused commands change nothing"
run_cli action 1 start
run_cli read-node 99
LATTICEDB_PASSWORD=wrong run_cli status

echo
echo "### 8. Stop server cleanly and verify its JSON audit log"
kill -TERM "$SERVE_PID"
wait "$SERVE_PID"
SERVE_PID=""
LOG_FILE="$(ls "$WORK"/logs/server.log.* | head -n 1)"
unset LATTICEDB_URL LATTICEDB_PASSWORD
run_cli audit export --log "$LOG_FILE" --to "$WORK/audit.jsonl"
run_cli audit verify "$WORK/audit.jsonl"

echo
echo "### 9. Local administration: --config, user, backup, verify, restore"
"$SERVER" config show laptop > "$WORK/laptop.toml"
sed -e "s|^data_dir = .*|data_dir = \"$WORK/host\"|" \
    -e "s|^listen_uds = .*|listen_uds = \"$WORK/run/local.sock\"|" \
    -e "s|^verifier_path = .*|verifier_path = \"$WORK/host/secrets.toml\"|" \
    "$WORK/laptop.toml" > "$WORK/laptop.toml.tmp"
mv "$WORK/laptop.toml.tmp" "$WORK/laptop.toml"
"$SERVER" config validate "$WORK/laptop.toml"
printf 'alice-pass\n' | "$CLI" --config "$WORK/laptop.toml" user create alice --password-stdin
run_cli --config "$WORK/laptop.toml" user list
run_cli --config "$WORK/laptop.toml" database export demo --to "$WORK/backup"
run_cli --config "$WORK/laptop.toml" --db demo verify
run_cli --dir "$WORK/restore" --profile dev database import demo --from "$WORK/backup"
run_cli --dir "$WORK/restore" --profile dev --db demo read-node 1
