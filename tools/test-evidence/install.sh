#!/usr/bin/env bash
# Puts `latticedb-evidence` on PATH (~/.local/bin) for the checkout this file
# is in (TASKS.md T-509; docs/TEST-EVIDENCE.md).
#   tools/test-evidence/install.sh [--dir <bin-dir>]
set -euo pipefail
here="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
target="${HOME}/.local/bin"
if [ "${1:-}" = "--dir" ]; then target="$2"; fi
mkdir -p "$target"
cat > "$target/latticedb-evidence" <<LAUNCHER
#!/usr/bin/env bash
# LatticeDB test evidence as a command (TASKS.md T-509) — installed from $here.
exec python3 "$here/cli.py" "\$@"
LAUNCHER
chmod +x "$target/latticedb-evidence"
echo "installed $target/latticedb-evidence -> $here/cli.py"
echo "  latticedb-evidence              # the latest report and its totals"
echo "  latticedb-evidence --help       # run, list, show, pair, gaps, check"
