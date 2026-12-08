# LatticeDB command-line tool, {{VERSION}} — the whole product in one file.
# A database is a directory: keep it on a volume (/data) and it persists.
# Build from the package root:  docker build -f docker/Dockerfile -t latticedb-cli:{{VERSION}} .
FROM debian:bookworm-slim

COPY latticedb-cli /usr/local/bin/latticedb-cli
COPY docker/entrypoint.sh /usr/local/bin/latticedb-entry
RUN chmod +x /usr/local/bin/latticedb-entry && mkdir -p /data /work

# The database lives here.
VOLUME /data
# Mount this package's examples/ at /work (read-only) to run them.
WORKDIR /work

# /data and the dev profile are given for you; everything else is the command.
ENTRYPOINT ["/usr/local/bin/latticedb-entry"]
CMD ["--help"]
