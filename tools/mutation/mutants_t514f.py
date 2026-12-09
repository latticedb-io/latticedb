"""T-514 (the harness on the client crate) mutants: what the crate gained
for a caller that sits beside a session.

S — `lattice_client::session`: the refusal as a frame, the reply that waits,
    the credit by hand;
C — `lattice_client::scram`: the method a bound exchange runs under.
"""

LIB = ["cargo", "test", "-p", "lattice-client", "--lib"]
W11 = ["cargo", "test", "-p", "latticedb", "--test", "wpt11_client"]
SERVE = ["cargo", "test", "-p", "latticedb", "--test", "serve"]

SE = "crates/lattice-client/src/session.rs"
SC = "crates/lattice-client/src/scram.rs"

MUTANTS = [
    ("S01", SE, "        if let Some(frame) = self.pending.pop_front() {\n            return Ok(frame);\n        }", "        if false {\n            return Ok(Frame::new(FrameType::Ack, Vec::new()));\n        }", LIB),
    ("S02", SE, "        if frame.frame_type == FrameType::Error {\n            return Err(refused(&frame)?);\n        }", "        if false && frame.frame_type == FrameType::Error {\n            return Err(refused(&frame)?);\n        }", LIB),
    ("S03", SE, "        !self.pending.is_empty()", "        true", LIB),
    ("S04", SE, "        self.credit = remaining;\n        self.credit_floor = floor;", "        self.credit = floor;\n        self.credit_floor = remaining;", LIB),
    ("S05", SE, "        self.credit = remaining;\n        self.credit_floor = floor;", "        self.credit = remaining;\n        self.credit_floor = self.credit_floor;", LIB),
    ("S06", SE, "    pub fn credit(&self) -> u32 {\n        self.credit\n    }", "    pub fn credit(&self) -> u32 {\n        self.credit_floor\n    }", LIB),
    ("S07", SE, "        if self.auto_renew && self.credit <= self.credit_floor {", "        if self.auto_renew && self.credit < self.credit_floor {", LIB),
    ("C01", SC, '        self.gs2.starts_with("p=")', '        self.gs2.starts_with("n=")', LIB),
    ("C02", SC, "        if self.is_bound() {\n            lattice_wire::auth::AuthMethod::ScramSha256Plus.name()", "        if !self.is_bound() {\n            lattice_wire::auth::AuthMethod::ScramSha256Plus.name()", LIB),
]
