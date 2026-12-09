"""T-514 (typed requests and typed reads) mutants.

R — `lattice_client::request`: every write class's encoder and the ACK's
    fields, read against the wire crate's own decoders (the ones the host
    runs) in the crate's unit tests;
D — `lattice_client::read`: what a read asks, and what its answer must say
    to be an answer;
S — the host's ACK of a transaction frame echoes the request's id
    (SPEC-02 §2, §12.19 — BACKLOG ED-88).
"""

LIB = ["cargo", "test", "-p", "lattice-client", "--lib"]
SOCK = ["cargo", "test", "-p", "latticedb", "--test", "wpt_sockets"]
W11 = ["cargo", "test", "-p", "latticedb", "--test", "wpt11_client"]

RQ = "crates/lattice-client/src/request.rs"
RD = "crates/lattice-client/src/read.rs"
SV = "crates/latticedb/src/serve.rs"

MUTANTS = [
    ("R01", RQ, "        map.request_id(request_id);", "        map.request_id(0);", LIB),
    ("R02", RQ, "bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());", "bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());", LIB),
    ("R03", RQ, "                    map.put(w::CASCADE, vec![1]);", "                    map.put(w::CASCADE, vec![0]);", LIB),
    ("R04", RQ, "                if cascade {", "                if !cascade {", LIB),
    ("R05", RQ, '                        Actor::Agent => "agent",', '                        Actor::Agent => "human",', LIB),
    ("R06", RQ, '            Target::Node(node) => format!("node:{node}"),', '            Target::Node(node) => format!("node:{}", node + 1),', LIB),
    ("R07", RQ, "        schema_epoch: t.get_u64(st::SCHEMA_EPOCH),", "        schema_epoch: None,", LIB),
    ("R08", RQ, "                        if row.k_skip != 0 {", "                        if false {", LIB),
    ("R09", RQ, "                    .map(|(k, value)| column_cell(*k, value))", "                    .map(|(k, value)| column_cell(*k + 1, value))", LIB),
    ("R10", RQ, "                if aux != 0 {", "                if false {", LIB),
    ("R11", RQ, "        state: t.get_str(c::STATE).map(str::to_string),", "        state: None,", LIB),
    ("R12", RQ, "                        map.put_u64(lt::GUARD_LAG_MS, lag_ms);", "                        map.put_u64(lt::GUARD_LAG_MS, lag_ms + 1);", LIB),
    ("R13", RQ, "            .ok_or_else(|| missing(\"ACK\", \"request_id\"))?,", "            .unwrap_or(0),", LIB),
    ("D01", RD, "            Read::Node { node } => map.put(rt::NODE, node.to_le_bytes().to_vec()),", "            Read::Node { node } => map.put_u64(rt::NODE, u64::from(node)),", LIB),
    ("D02", RD, "                    Scope::Graph(graph) => map.put_str(rt::GRAPH, &graph),", "                    Scope::Graph(graph) => map.put_str(rt::GRAPH, \"\"),", LIB),
    ("D03", RD, "                    map.put_u64(rt::AT_EPOCH, epoch);", "                    map.put_u64(rt::AT_EPOCH, epoch + 1);", LIB),
    ("D04", RD, "        let shaped = |stream: &Vec<RecordBatch>| stream.len() == 1;", "        let shaped = |stream: &Vec<RecordBatch>| stream.len() >= 1;", LIB),
    ("D05", RD, "                    .get_u64(at::EPOCH)\n", "                    .get_u64(at::EPOCH)\n                    .or(Some(0))\n", LIB),
    ("D06", RD, "                first_k: one.get_u64(nt::FIRST_K),", "                first_k: None,", LIB),
    ("D07", RD, "                head: cells(nt::HEAD, \"the head\")?,", "                head: Vec::new(),", LIB),
    ("D08", RD, "                tail: cells(nt::TAIL, \"the tail\")?,", "                tail: Vec::new(),", LIB),
    ("D09", RD, "            parent: t\n                .get_u64(nt::PARENT)\n                .and_then(|parent| u32::try_from(parent).ok()),", "            parent: None,", LIB),
    ("D10", RD, "            state: text_of(FRAME, t, rt::STATE, \"state\")?,", "            state: None,", LIB),
    ("D11", RD, "    if frame.frame_type != FrameType::DataArrow {", "    if false {", LIB),
    ("D12", RD, "                count: one\n                    .get_u64(nt::COUNT)\n                    .ok_or_else(|| missing(FRAME, \"a vector's count\"))?,", "                count: one.get_u64(nt::COUNT).unwrap_or(0),", LIB),
    ("S01", SV, "                    Ok(mut t) => {\n                        t.put_u64(REQUEST_ID, request_id);", "                    Ok(mut t) => {\n                        t.put_u64(REQUEST_ID, 0);", SOCK),
]
