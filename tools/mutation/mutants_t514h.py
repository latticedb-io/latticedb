"""T-514 (CANCEL driven) mutants: the two forms of §5 in `lattice_client::session`.

K — a CANCEL on a control connection: the session named, the right proved
    by the secret, the target named, and only its own ACK an acknowledgement;
H — a CANCEL on the session's own connection: an id of its own, the secret,
    the target.
"""

LIB = ["cargo", "test", "-p", "lattice-client", "--lib"]
W11 = ["cargo", "test", "-p", "latticedb", "--test", "wpt11_client"]

SE = "crates/lattice-client/src/session.rs"

K = (
    "        map.put_u64(c::SESSION_ID, self.session_id);\n"
    "        map.put(c::SESSION_SECRET, self.secret.clone());\n"
    "        map.put_u64(c::TARGET_REQUEST_ID, request_id);\n"
    "        send_frame(\n"
    "            control,"
)
H = (
    "        map.put(c::SESSION_SECRET, self.secret.clone());\n"
    "        map.put_u64(c::TARGET_REQUEST_ID, request_id);\n"
    "        send_frame(\n"
    "            &mut self.transport,"
)


def changed(block: str, old: str, new: str) -> str:
    assert block.count(old) == 1
    return block.replace(old, new)


MUTANTS = [
    ("K1", SE, K, changed(K, "map.put_u64(c::SESSION_ID, self.session_id);", "map.put_u64(c::SESSION_ID, 0);"), LIB),
    ("K2", SE, K, changed(K, "map.put(c::SESSION_SECRET, self.secret.clone());", "map.put(c::SESSION_SECRET, Vec::new());"), LIB),
    ("K3", SE, K, changed(K, "map.put_u64(c::TARGET_REQUEST_ID, request_id);", "map.put_u64(c::TARGET_REQUEST_ID, request_id + 1);"), LIB),
    ("K4", SE, "                if echoed == Some(0) {", "                if true {", LIB),
    ("H1", SE, "        let id = self.reserve_id();\n", "        let id = 0;\n", LIB),
    ("H2", SE, H, changed(H, "map.put(c::SESSION_SECRET, self.secret.clone());", "map.put(c::SESSION_SECRET, vec![0u8; 32]);"), LIB),
    ("H3", SE, H, changed(H, "map.put_u64(c::TARGET_REQUEST_ID, request_id);", "map.put_u64(c::TARGET_REQUEST_ID, request_id + 1);"), W11),
]
