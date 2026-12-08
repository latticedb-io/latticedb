#!/usr/bin/env bash
# The guide's "First ten minutes", every command in order, on fresh data
# directories. Its full output on this build is in quickstart.out.
#
#   ./quickstart.sh                        # latticedb-cli next to this file
#   LATTICEDB_CLI=/path/to/latticedb-cli ./quickstart.sh
set -u
export NO_COLOR=1
HERE="$(cd "$(dirname "$0")" && pwd)"
CLI="${LATTICEDB_CLI:-$HERE/../latticedb-cli}"
[ -x "$CLI" ] || CLI=latticedb-cli
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$HERE"

# Run one command; print it first. The tool's own log (lines that start with
# a timestamp) stays off the transcript; its diagnostics are kept.
run() {
  echo
  echo "\$ latticedb-cli $*"
  "$CLI" "$@" 2> "$WORK/stderr"
  echo "  (exit $?)"
}
kept() { grep -v '^20[0-9][0-9]-' "$WORK/stderr" | sed 's/^/  /'; }
db() { run --host "$WORK/data" --profile dev "$@"; kept; }

echo "### 1. A database"
db database create demo
db database list

echo
echo "### 2. A schema"
db --db demo schema plan schema.txt
db --db demo schema apply schema.txt

echo
echo "### 3. Write"
db --db demo create-node --graph pm --type project title="First project"
db --db demo create-node --graph pm --type project title="Second project"
db --db demo set-attr 1 amount 10
db --db demo action 1 start
db --db demo action 1 complete

echo
echo "### 4. Read"
db --db demo read-node 1
db --db demo snapshot --graph pm
db --db demo history 1
db --db demo cursor --attr title

echo
echo "### 5. Several commands in one session — a first database in one go"
db database create tour
db --db tour schema apply schema.txt
db --db tour script tour.txt

echo
echo "### 6. Machine-readable output"
db --db demo --format json read-node 1
db --format json database list

echo
echo "### 7. Your own configuration: --config"
# The shipped example is the dev profile with its log written, as JSON, to a
# file. Its log path is the one line to adapt to where this user may write.
sed "s|^log_dest = .*|log_dest = \"$WORK/latticedb.log\"|" audit-log.toml > "$WORK/audit-log.toml"
run --host "$WORK/data" --config "$WORK/audit-log.toml" --db demo status; kept
echo "  — and the log, as JSON, is in the file the config names:"
head -2 "$WORK"/latticedb.log.* | sed 's/^/  /'

echo
echo "### 8. Keep a copy, and restore it"
db database export demo --to "$WORK/backup"
run --host "$WORK/restore" --profile dev database import demo --from "$WORK/backup"; kept
run --host "$WORK/restore" --profile dev --db demo read-node 0; kept

echo
echo "### 9. Maintenance"
db --db demo status
db --db demo checkpoint
db --db demo verify

echo
echo "### 10. A refused command changes nothing"
db --db demo action 1 start
db --db demo read-node 99
db --db demo create-node --graph pm --type nosuch title="No such type"
db database export demo --to "$WORK/backup"
db --db demo read-node 1

