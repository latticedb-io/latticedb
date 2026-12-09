"""T-514 (the client library's core) mutants: SCRAM's checks, the handshake's
proof, the TLS states, the transport's budget, the session's window and
keepalive, a typed request, the frame bound.

S — SCRAM; H — the handshake; C — `client::open` and its TLS states;
T — the transport; W — the session's window and keepalive; R — a typed
request; F — a frame.
"""

W11 = ["cargo", "test", "-p", "latticedb", "--test", "wpt11_client"]
LIB = ["cargo", "test", "-p", "lattice-client", "--lib"]

CL = "crates/lattice-client/src/client.rs"
TR = "crates/lattice-client/src/transport.rs"
SC = "crates/lattice-client/src/scram.rs"
HS = "crates/lattice-client/src/handshake.rs"
SE = "crates/lattice-client/src/session.rs"
RQ = "crates/lattice-client/src/request.rs"
FR = "crates/lattice-client/src/frame.rs"

MUTANTS = [
    ("S01", SC, "        if sent.as_slice() != hmac_sha256(server_key, auth_message.as_bytes()) {", "        if false && sent.as_slice() != hmac_sha256(server_key, auth_message.as_bytes()) {", LIB),
    ("S02", SC, "        if !full_r.starts_with(sent) {", "        if false && !full_r.starts_with(sent) {", LIB),
    ("S03", SC, '        self.server_key = Some(hmac_sha256(&salted, b"Server Key"));', '        self.server_key = Some(hmac_sha256(&salted, b"Client Key"));', LIB),
    ("H01", HS, "                if !verified && !resume_offered {", "                if false && !verified && !resume_offered {", LIB),
    ("H02", HS, "            FrameType::Error => {\n                let error = refused(&frame)?;\n                if !error.is_refused(", "            FrameType::Error => {\n                let error = refused(&frame)?;\n                if true || !error.is_refused(", W11),
    ("H03", HS, "    map.put_u64(c::CAPABILITIES, capabilities);", "    map.put_u64(c::CAPABILITIES, 0);", W11),
    ("C01", CL, "        capabilities |= Capabilities::STARTTLS;", "        capabilities |= 0;", W11),
    ("C02", CL, "    for addr in &addresses {", "    for addr in &addresses[..1] {", W11),
    ("C03", CL, "                self.supported,\n            )?;\n            Ok(ServerCertVerified::assertion())", "                self.supported,\n            );\n            Ok(ServerCertVerified::assertion())", W11),
    ("T01", TR, "                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut\n                ) =>\n            {", "                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut\n                ) && false =>\n            {", W11),
    ("W01", SE, "        if self.auto_renew && self.credit <= self.credit_floor {", "        if false && self.auto_renew && self.credit <= self.credit_floor {", W11),
    ("W02", SE, "                    &Frame::new(FrameType::Pong, pong.encode()),", "                    &Frame::new(FrameType::Ping, pong.encode()),", W11),
    ("W03", SE, "        if frame.frame_type == FrameType::Error {", "        if false && frame.frame_type == FrameType::Error {", W11),
    ("R01", RQ, "                    map.put(w::PARENT, parent.to_le_bytes().to_vec());", "                    map.put(w::PARENT, (parent + 1).to_le_bytes().to_vec());", W11),
    ("F01", FR, "    let len = check_frame_bound(&header, max_frame)?;", "    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);", LIB),
]
