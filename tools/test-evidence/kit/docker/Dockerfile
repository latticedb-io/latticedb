# LatticeDB server and client image, {{VERSION}} (ARCHITECTURE §2; DEC-49;
# docs/INSTALLATION.md §5.5).
#
# Layout inside the container (FHS / DEC-49):
#   /usr/bin/latticedb       the Host server binary
#   /usr/bin/latticedb-cli   the client and embedded CLI tool
#   /etc/latticedb           host configuration (config.toml, policies.toml, identity.toml)
#   /var/lib/latticedb       persistent data (databases, registry, secrets.toml, tls/)
#   /run/latticedb           runtime files (latticedb.sock, latticedb.pid)
#
# Build from the package root:
#   docker build -f docker/Dockerfile -t latticedb:{{VERSION}} .
FROM debian:trixie-slim

RUN useradd --system --home-dir /var/lib/latticedb --shell /usr/sbin/nologin latticedb \
    && mkdir -p /etc/latticedb /var/lib/latticedb /run/latticedb /work \
    && chown latticedb:latticedb /etc/latticedb /var/lib/latticedb /run/latticedb \
    && chmod 0755 /etc/latticedb /run/latticedb \
    && chmod 0700 /var/lib/latticedb

COPY latticedb /usr/bin/latticedb
COPY latticedb-cli /usr/bin/latticedb-cli
COPY docker/entrypoint.sh /usr/local/bin/latticedb-entrypoint
RUN chmod 0755 /usr/bin/latticedb /usr/bin/latticedb-cli /usr/local/bin/latticedb-entrypoint

VOLUME ["/var/lib/latticedb", "/etc/latticedb"]
WORKDIR /work
USER latticedb

HEALTHCHECK --interval=2s --timeout=2s --start-period=5s --retries=15 \
    CMD test -S /run/latticedb/latticedb.sock && kill -0 "$(cat /run/latticedb/latticedb.pid)"

ENTRYPOINT ["/usr/local/bin/latticedb-entrypoint"]
CMD ["serve"]
