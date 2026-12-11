#!/bin/sh
# LatticeDB container entrypoint (DEC-49; docs/INSTALLATION.md §5.5; T-518).
#
# Runs as the non-root `latticedb` service user. On an empty data + config
# volume, runs `latticedb init --system` with the password supplied via
# LATTICEDB_INIT_PASSWORD or LATTICEDB_INIT_PASSWORD_FILE (never a default
# password, never a command-line argument), then replaces this shell with
# `latticedb serve` as PID 1 so SIGTERM/SIGINT shut the Host down cleanly.
set -eu

CONFIG_DIR=/etc/latticedb
DATA_DIR=/var/lib/latticedb
CONFIG_FILE="$CONFIG_DIR/config.toml"
REGISTRY_FILE="$DATA_DIR/databases.toml"

if [ "$#" -gt 0 ]; then
    case "$1" in
        serve)
            shift
            ;;
        latticedb|latticedb-cli)
            exec "$@"
            ;;
        *)
            exec /usr/bin/latticedb "$@"
            ;;
    esac
fi

has_config=0
has_data=0
[ -f "$CONFIG_FILE" ] && has_config=1
[ -f "$REGISTRY_FILE" ] && has_data=1

if [ "$has_config" -eq 0 ] && [ "$has_data" -eq 1 ]; then
    echo "latticedb-entrypoint: $DATA_DIR is initialized ($REGISTRY_FILE exists), but $CONFIG_FILE is missing — mount the matching $CONFIG_DIR volume as well" >&2
    exit 2
fi

if [ "$has_config" -eq 1 ] && [ "$has_data" -eq 0 ]; then
    echo "latticedb-entrypoint: $CONFIG_FILE exists, but $REGISTRY_FILE is missing in $DATA_DIR — initialize the Host or mount its matching data volume" >&2
    exit 2
fi

if [ "$has_config" -eq 0 ] && [ "$has_data" -eq 0 ]; then
    init_pw=""
    if [ -n "${LATTICEDB_INIT_PASSWORD_FILE:-}" ]; then
        if [ ! -r "$LATTICEDB_INIT_PASSWORD_FILE" ]; then
            echo "latticedb-entrypoint: LATTICEDB_INIT_PASSWORD_FILE ($LATTICEDB_INIT_PASSWORD_FILE) is not readable" >&2
            exit 2
        fi
        init_pw="$(tr -d '\r\n' < "$LATTICEDB_INIT_PASSWORD_FILE")"
    elif [ -n "${LATTICEDB_INIT_PASSWORD:-}" ]; then
        init_pw="$LATTICEDB_INIT_PASSWORD"
    fi

    if [ -z "$init_pw" ]; then
        echo "latticedb-entrypoint: $DATA_DIR is empty; set LATTICEDB_INIT_PASSWORD or LATTICEDB_INIT_PASSWORD_FILE to initialize the Host" >&2
        exit 2
    fi

    profile="${LATTICEDB_PROFILE:-dev}"
    database="${LATTICEDB_DATABASE:-demo}"
    subject="${LATTICEDB_SUBJECT:-admin}"
    tcp_port="${LATTICEDB_TCP_PORT:-}"

    if [ -n "$tcp_port" ]; then
        bind_ip="$(hostname -i 2>/dev/null | awk '{print $1}')"
        [ -n "$bind_ip" ] || bind_ip="127.0.0.1"
        printf '%s\n' "$init_pw" | /usr/bin/latticedb init --system \
            --profile "$profile" \
            --database "$database" \
            --subject "$subject" \
            --tcp "${bind_ip}:${tcp_port}" \
            --password-stdin
        # Container bridge IPs can change across container restarts while the
        # volumes persist; bind all container interfaces while keeping the
        # generated TLS certificate (which carries the container hostname SAN).
        sed "s|^listen_tcp = \"${bind_ip}:${tcp_port}\"$|listen_tcp = \"0.0.0.0:${tcp_port}\"|" \
            "$CONFIG_FILE" > "${CONFIG_FILE}.tmp"
        mv "${CONFIG_FILE}.tmp" "$CONFIG_FILE"
    else
        printf '%s\n' "$init_pw" | /usr/bin/latticedb init --system \
            --profile "$profile" \
            --database "$database" \
            --subject "$subject" \
            --password-stdin
    fi

    init_pw=""
fi

# Never leave the bootstrap secret in the server process environment.
unset LATTICEDB_INIT_PASSWORD

/usr/bin/latticedb config validate "$CONFIG_FILE" >/dev/null
exec /usr/bin/latticedb serve "$@"
