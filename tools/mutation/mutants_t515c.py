"""T-515 step 3 mutants (TASKS.md T-515): the Arrow additions and NODE_READ's
`epoch` (SPEC-02 §12.55, DEC-45 (3)–(6)).

A — `lattice_wire::arrow`: a column page's `lsn`, an aligned page's
    `<attr>.lsn`, the nodes' `epoch`, the edges' `kind_id`, the long
    `cell_lsns` and `vector_spans`, the five streams' order.
S — `latticedb::serve`: the frame's five streams, in order.
R — `lattice_wire::reads`: NODE_READ's `epoch`.
C — `lattice-client::read`: the epoch read, five streams of one batch,
    the long batches by their places.
"""
AP = ['cargo', 'test', '-p', 'lattice-wire', '--test', 'arrow_payload']
WL = ['cargo', 'test', '-p', 'lattice-wire', '--lib']
RD = ['cargo', 'test', '-p', 'latticedb', '--test', 'reads']
CL = ['cargo', 'test', '-p', 'lattice-client', '--lib']

MUTANTS = [
    ('A01', 'crates/lattice-wire/src/arrow.rs', 'let lsns = UInt64Array::from(page.rows.iter().map(|r| r.lsn).collect::<Vec<_>>());', 'let lsns = UInt64Array::from(page.rows.iter().map(|r| 0).collect::<Vec<_>>());', AP),
    ('A02', 'crates/lattice-wire/src/arrow.rs', 'cells.iter().map(|c| c.map(|c| c.lsn)).collect::<Vec<_>>(),', 'cells.iter().map(|c| c.map(|_| 0)).collect::<Vec<_>>(),', AP),
    ('A03', 'crates/lattice-wire/src/arrow.rs', 'format!("{attr}.lsn")', 'format!("{attr}_lsn")', AP),
    ('A04', 'crates/lattice-wire/src/arrow.rs', 'view.nodes.iter().map(|n| n.epoch).collect::<Vec<_>>(),', 'view.nodes.iter().map(|n| 0).collect::<Vec<_>>(),', AP),
    ('A05', 'crates/lattice-wire/src/arrow.rs', 'view.edges.iter().map(|e| e.kind).collect::<Vec<_>>(),', 'view.edges.iter().map(|e| 0).collect::<Vec<_>>(),', AP),
    ('A06', 'crates/lattice-wire/src/arrow.rs', 'for (row, node) in view.nodes.iter().enumerate() {', 'for (row, node) in view.nodes.iter().enumerate().skip(1) {', AP),
    ('A07', 'crates/lattice-wire/src/arrow.rs', 'lsns.push(lsn);', 'lsns.push(0);', AP),
    ('A08', 'crates/lattice-wire/src/arrow.rs', 'counts.push(span.count);', 'counts.push(0);', AP),
    ('A09', 'crates/lattice-wire/src/arrow.rs', 'firsts.push(span.first_k);', 'firsts.push(0);', AP),
    ('A10', 'crates/lattice-wire/src/arrow.rs', 'lasts.push(span.last_k);', 'lasts.push(0);', AP),
    ('A11', 'crates/lattice-wire/src/arrow.rs', 'Ok([nodes, edges, scalars, cell_lsns, vector_spans])', 'Ok([nodes, edges, scalars, vector_spans, cell_lsns])', AP),
    ('S01', 'crates/latticedb/src/serve.rs', 'let streams = [nodes, edges, scalars, cell_lsns, vector_spans]', 'let streams = [nodes, edges, scalars, vector_spans, cell_lsns]', RD),
    ('R01', 'crates/lattice-wire/src/reads.rs', 't.put_u64(node_tags::EPOCH, view.node.epoch);', 't.put_u64(node_tags::EPOCH, 0);', WL),
    ('C01', 'crates/lattice-client/src/read.rs', 'let epoch = t\n            .get_u64(nt::EPOCH)\n            .ok_or_else(|| missing(FRAME, "epoch"))?;', 'let epoch = t.get_u64(nt::EPOCH).unwrap_or(0);', CL),
    ('C02', 'crates/lattice-client/src/read.rs', 'if streams.len() != 5 || streams.iter().any(|stream| stream.len() != 1) {', 'if streams.len() < 5 || streams.iter().any(|stream| stream.len() != 1) {', CL),
    ('C03', 'crates/lattice-client/src/read.rs', 'if streams.len() != 5 || streams.iter().any(|stream| stream.len() != 1) {', 'if streams.len() != 5 || streams.iter().any(|stream| stream.len() != 2) {', CL),
    ('C04', 'crates/lattice-client/src/read.rs', '(Some(nodes), Some(edges), Some(scalars), Some(cell_lsns), Some(vector_spans)) => {', '(Some(nodes), Some(edges), Some(scalars), Some(vector_spans), Some(cell_lsns)) => {', CL),
    ('C05', 'crates/lattice-client/src/read.rs', '            node,\n            epoch,\n            graph: text_of(FRAME, t, rt::GRAPH, "graph")?,', '            node,\n            epoch: 0,\n            graph: text_of(FRAME, t, rt::GRAPH, "graph")?,', CL),
]
