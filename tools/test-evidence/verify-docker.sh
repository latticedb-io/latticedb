#!/usr/bin/env bash
# T-518 / T-523 end-to-end Docker acceptance: stages a kit-shaped directory
# (release binaries + docker/ + examples/ only, no source) OR verifies an
# existing kit directory passed as $1.
#
#   tools/test-evidence/verify-docker.sh               # stage from release build
#   tools/test-evidence/verify-docker.sh /path/to/kit  # verify an assembled kit
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
KIT_SRC="$ROOT/tools/test-evidence/kit"
PROJECT="latticedb-verify-$$"
STAGE=""
KIT_DIR=""
BUILT_TAG=""

cleanup() {
    local rc=$?
    if [ -n "$KIT_DIR" ] && [ -f "$KIT_DIR/docker/docker-compose.yml" ]; then
        LATTICEDB_INIT_PASSWORD=dummy docker compose -p "$PROJECT" -f "$KIT_DIR/docker/docker-compose.yml" --profile client down -v --remove-orphans >/dev/null 2>&1 || true
    fi
    if [ -n "$BUILT_TAG" ]; then
        docker rmi "$BUILT_TAG" >/dev/null 2>&1 || true
    fi
    if [ -n "$STAGE" ] && [ -d "$STAGE" ]; then
        rm -rf "$STAGE"
    fi
    exit "$rc"
}
trap cleanup EXIT

if [ "$#" -ge 1 ]; then
    KIT_DIR="$(cd "$1" && pwd)"
    VERSION="$("$KIT_DIR/latticedb-cli" --version | awk '{print $NF}')"
else
    SERVER_BIN="$ROOT/target/release/latticedb"
    CLI_BIN="$ROOT/target/release/latticedb-cli"
    if [ ! -x "$SERVER_BIN" ] || [ ! -x "$CLI_BIN" ]; then
        echo "build release binaries first: cargo build --release -p latticedb -p latticedb-cli" >&2
        exit 2
    fi
    VERSION="$("$CLI_BIN" --version | awk '{print $NF}')"
    STAGE="$(mktemp -d /tmp/opencode/docker-kit-XXXXXX)"
    KIT_DIR="$STAGE"
    mkdir -p "$KIT_DIR/docker" "$KIT_DIR/examples"
    cp "$SERVER_BIN" "$KIT_DIR/latticedb"
    cp "$CLI_BIN" "$KIT_DIR/latticedb-cli"
    for f in Dockerfile entrypoint.sh docker-compose.yml; do
        sed "s|{{VERSION}}|$VERSION|g" "$KIT_SRC/docker/$f" > "$KIT_DIR/docker/$f"
    done
    chmod 0755 "$KIT_DIR/docker/entrypoint.sh"
    cp "$KIT_SRC/.dockerignore" "$KIT_DIR/.dockerignore"
    cp "$KIT_SRC/examples/schema.txt" "$KIT_SRC/examples/tour.txt" "$KIT_DIR/examples/"
fi

BUILT_TAG="latticedb:${VERSION}"
COMPOSE="docker compose -p $PROJECT -f $KIT_DIR/docker/docker-compose.yml"
TEST_PW="docker-audit-s3cret-$$"

echo "==> 1. Build image $BUILT_TAG from kit directory alone"
LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE build

echo "==> 2. Verify empty volume without LATTICEDB_INIT_PASSWORD refuses cleanly (exit 2)"
set +e
no_pw_out="$(docker run --rm "$BUILT_TAG" serve 2>&1)"
no_pw_rc=$?
set -e
if [ "$no_pw_rc" -ne 2 ]; then
    echo "expected exit 2 without password, got $no_pw_rc: $no_pw_out" >&2
    exit 1
fi
echo "$no_pw_out" | grep -q "LATTICEDB_INIT_PASSWORD"

echo "==> 3. Launch server via docker compose up -d --wait"
LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE up -d --wait

echo "==> 4. Verify non-root service user, PID 1 is latticedb serve, and secret absent from /proc/1/environ"
uid="$(LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE exec -T latticedb id -u)"
uname_out="$(LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE exec -T latticedb id -un)"
if [ "$uid" = "0" ] || [ "$uname_out" != "latticedb" ]; then
    echo "expected non-root user latticedb, got uid=$uid user=$uname_out" >&2
    exit 1
fi
pid1_cmd="$(LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE exec -T latticedb sh -c 'tr "\0" " " < /proc/1/cmdline')"
echo "$pid1_cmd" | grep -q "/usr/bin/latticedb serve"
pid1_env="$(LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE exec -T latticedb sh -c 'tr "\0" "\n" < /proc/1/environ')"
if echo "$pid1_env" | grep -q "LATTICEDB_INIT_PASSWORD"; then
    echo "LATTICEDB_INIT_PASSWORD leaked into PID 1 environment" >&2
    exit 1
fi

run_client() {
    LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE run --rm -T client "$@"
}

echo "==> 5. Connect from ANOTHER container (TCP + STARTTLS) and run the guide's sequence"
out="$(run_client status)"
echo "$out" | grep -q "demo"
out="$(run_client database list)"
echo "$out" | grep -q "demo"
out="$(run_client schema plan /work/schema.txt)"
echo "$out" | grep -q "true"
out="$(run_client schema apply /work/schema.txt)"
echo "$out" | grep -q "schema_epoch"
out="$(run_client script /work/tour.txt)"
echo "$out" | grep -q "Second project"

node1_json="$(run_client --format json read-node 1)"
echo "$node1_json" | grep -q '"state":"running"'
echo "$node1_json" | grep -q '"amount":10'

echo "==> 6. Interactive shell and piped script - from the client container"
shell_out="$(printf '.help\ntxn begin\ncreate-node --graph pm --type project title="FromDockerShell"\ntxn commit\n.quit\n' \
    | LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE run --rm -T client --format json shell)"
echo "$shell_out" | grep -q "watch sub"
echo "$shell_out" | grep -q '"txn":"committed"'

piped_out="$(printf 'read-node 2\n' \
    | LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE run --rm -T client --format json script -)"
echo "$piped_out" | grep -q '"FromDockerShell"'

echo "==> 7. Wire database create (served at once) + verify_full TLS with generated cert"
created_out="$(run_client --format json database create second)"
echo "$created_out" | grep -q '"served":"at once"'
out="$(run_client --connect "latticedb://admin@latticedb:7432/second?tls=require" --format json status)"
echo "$out" | grep -q '"key":"second"'

CERT_TMP="$(mktemp /tmp/opencode/docker-cert-XXXXXX.pem)"
trap 'rm -f "$CERT_TMP"; cleanup' EXIT
LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE cp latticedb:/var/lib/latticedb/tls/server-cert.pem "$CERT_TMP"
verified="$(LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE run --rm -T \
    -v "$CERT_TMP:/tmp/server-cert.pem:ro" \
    -e "LATTICEDB_URL=latticedb://admin@latticedb:7432/demo?tls=verify_full&tls_ca=/tmp/server-cert.pem" \
    client --format json read-node 1)"
echo "$verified" | grep -q '"state":"running"'

echo "==> 8. Volume persistence across docker compose down && up"
LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE down
LATTICEDB_INIT_PASSWORD="$TEST_PW" $COMPOSE up -d --wait
persisted="$(run_client --format json read-node 1)"
echo "$persisted" | grep -q '"state":"running"'
echo "$persisted" | grep -q '"amount":10'
out="$(run_client --format json read-node 2)"
echo "$out" | grep -q '"FromDockerShell"'
out="$(run_client database list)"
echo "$out" | grep -q "second"

echo "==> ALL DOCKER ACCEPTANCE CHECKS PASSED ($BUILT_TAG)"
