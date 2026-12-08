#!/usr/bin/env bash
# AGENTS rule 15: a mutation run works in a COPY of the tree, never in it.
#   /tmp/opencode/mutsync.sh [source]     -> /tmp/opencode/mutcopy (no target/, no .git)
#
# Checksum mode, and NO mtime preservation (-c, not -a): a file rsync rewrote
# gets NOW as its mtime, so cargo rebuilds it. With -a, a re-sync after a run
# put the tree's OLD mtimes back over artifacts built from a mutated file —
# and cargo kept the last mutant's binaries (2026-12-07: the baselines ran
# against H10 and C13). Unchanged files are not rewritten, so this costs a
# rebuild only of what changed.
set -euo pipefail
# The repository this script lives in (tools/mutation/ is two levels down).
SRC="${1:-$(cd "$(dirname "$(readlink -f "$0")")/../.." && pwd)}"
DST=/tmp/opencode/mutcopy
mkdir -p "$DST"
rsync -rc --delete --exclude target --exclude .git "$SRC/" "$DST/"
echo "synced $SRC -> $DST ($(date +%H:%M:%S))"
