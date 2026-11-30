//! A canonical digest of a kernel state — what `verify` compares across
//! replays (SPEC-03 D2: replay on a fresh copy gives the same state). The
//! same facts the kernel test fixture digests: schema epoch and op count,
//! every node's structure, the edge table, every cell with its LSN, the
//! IndexDef views — and journal time with every cell's place on it
//! (SPEC-03 §9.12).

use lattice_core::ids::{EdgeId, NodeId};
use lattice_tx::EngineState;

pub fn state_digest(state: &EngineState) -> String {
    let machine = state.machine();
    let arrays = state.arrays();
    let schema_ops: usize = state.schema.ops_log.iter().map(Vec::len).sum();
    // Journal time is state too (SPEC-03 §9.12): replay reproduces it.
    let mut out = format!(
        "schema_epoch={} schema_ops={schema_ops} logical_us={}\n",
        state.schema.catalog.schema_epoch,
        machine.logical_us()
    );
    for id in 0..arrays.len() as u32 {
        let node = NodeId(id);
        out.push_str(&format!(
            "n{} alive={} parent={:?} graph={} type={:?} state={} epoch={} attrs={}\n",
            id,
            arrays.is_alive(node),
            arrays.parent_of(node),
            arrays.graph_of(node).0,
            machine.node_type_key(arrays.type_of(node)),
            arrays.state_of(node),
            arrays.epoch_of(node).0,
            arrays.attr_count_of(node),
        ));
    }
    for i in 0..arrays.edge_slots() {
        if let Some(rec) = arrays.edge_slot(EdgeId(i as u32)) {
            out.push_str(&format!(
                "e{} {}->{} kind={} aux={} alive={}\n",
                i, rec.src.0, rec.dst.0, rec.kind, rec.aux, rec.alive
            ));
        }
    }
    let mut cells: Vec<String> = machine
        .cells()
        .map(|((node, attr, k), cell)| {
            format!(
                "c{}:{}:{}={:?}@{}@{}",
                node.0, attr.0, k.0, cell.value, cell.lsn.0, cell.written_us
            )
        })
        .collect();
    cells.sort();
    out.push_str(&cells.join("\n"));
    let indices = state.indices().render();
    if !indices.is_empty() {
        out.push('\n');
        out.push_str(&indices);
    }
    out
}

/// A short, stable name for a digest — the first bytes of its FNV-1a, in hex.
pub fn digest_tag(digest: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in digest.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}
