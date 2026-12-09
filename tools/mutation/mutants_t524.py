"""T-524 mutants: a fault close is graceful (SPEC-02 §4, DEC-51).

F — the listener (`latticedb::serve`): the mark, the trigger, the half-close,
    the drain, the budget;
W — the TLS stream's half of the close (`lattice_wire::tls`).

Retired as equivalent, 2026-12-09: the mark set on every frame instead of
ERROR alone (a connection whose last frame was not an ERROR is closed by its
peer or waits in its read — the graceful close finds the peer gone, or never
runs); the per-wait bound of the drain (`budget - elapsed` against `budget`)
and the poll arm's `break` against `continue` — the loop's own condition
holds the budget, so both return at the same moment.
"""

TLS = ["cargo", "test", "-p", "latticedb", "--test", "tls"]
UNIT = ["cargo", "test", "-p", "latticedb", "--lib", "serve::tests"]
WIRE = ["cargo", "test", "-p", "lattice-wire", "--lib", "close_write"]

SV = "crates/latticedb/src/serve.rs"
TW = "crates/lattice-wire/src/tls.rs"

MUTANTS = [
    ("F01", SV, "                if LAST_WAS_ERROR.with(|last| last.get()) {", "                if false && LAST_WAS_ERROR.with(|last| last.get()) {", TLS),
    ("F02", SV, "    LAST_WAS_ERROR.with(|last| last.set(frame.frame_type == FrameType::Error));", "    LAST_WAS_ERROR.with(|last| last.set(false));", UNIT),
    ("F03", SV, "        Stream::Tcp(s) => s.shutdown(std::net::Shutdown::Write),", "        Stream::Tcp(s) => Ok(()),", TLS),
    ("F04", SV, "        Stream::Uds(s) => s.shutdown(std::net::Shutdown::Write),", "        Stream::Uds(s) => Ok(()),", UNIT),
    ("F05", SV, "        Stream::Tls(tls) => tls.close_write(),", "        Stream::Tls(tls) => Ok(()),", TLS),
    ("F06", SV, "    while began.elapsed() < budget {", "    while false && began.elapsed() < budget {", UNIT),
    ("F07", SV, "                let budget = shared.hot().budget();", "                let budget = Duration::ZERO;", TLS),
    ("F08", SV, "        if n == 0 {\n            break;\n        }", "        if n == 0 {\n            continue;\n        }", UNIT),
    ("W01", TW, "    pub fn close_write(&mut self) -> io::Result<()> {\n        if !self.closed && !self.conn.is_handshaking() {", "    pub fn close_write(&mut self) -> io::Result<()> {\n        if false && !self.closed && !self.conn.is_handshaking() {", WIRE),
    ("W02", TW, "        self.sock.shutdown(std::net::Shutdown::Write)", "        Ok(())", WIRE),
]
