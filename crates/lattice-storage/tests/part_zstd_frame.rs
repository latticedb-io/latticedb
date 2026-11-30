//! The frame stage of parts (SPEC-03 §5, §9.14; BACKLOG SQ-25, ED-09 ended):
//! zstd over the data section's 64 KiB blocks, decided after the value stage
//! is encoded and recorded in the header.
//!
//! - above the threshold a part is block-compressed and reads identically —
//!   every run, random access across block boundaries, zone maps, sparse
//!   keys, tombstones;
//! - under it the bytes are exactly the unframed part's;
//! - the same input and policy give the same bytes (D3);
//! - a merge of framed parts is plain, exact and deterministic;
//! - a header that claims a frame is never read as plain, and a corrupted
//!   block is refused.

use lattice_core::ids::{AttrId, GraphId, KeyIndex, Lsn, NodeId};
use lattice_core::value::Value;
use lattice_storage::codecs::{ColumnKind, NO_FRAME, ZSTD, default_chain};
use lattice_storage::part::{Part, PartBuilder, PartCell, PartError, PartValueType, merge};

const ABOVE: lattice_storage::codecs::FramePolicy = lattice_storage::codecs::FramePolicy::Zstd {
    min_bytes: 4096,
    level: 3,
};
const ALWAYS: lattice_storage::codecs::FramePolicy = lattice_storage::codecs::FramePolicy::Zstd {
    min_bytes: 0,
    level: 3,
};

fn build(
    cells: &[PartCell],
    sparse: bool,
    kind: ColumnKind,
    frame: lattice_storage::codecs::FramePolicy,
) -> Vec<u8> {
    let mode = if kind == ColumnKind::Record {
        PartValueType::Record
    } else {
        PartValueType::Typed(kind.column_type())
    };
    let mut builder = PartBuilder::new(GraphId(1), AttrId(3), 1, mode, sparse, default_chain(kind));
    builder.frame(frame);
    for cell in cells {
        builder.add(cell.clone());
    }
    builder.finish().expect("builds").into_bytes()
}

/// Three nodes × 3000 cells of ~40-byte strings: a data section of several
/// blocks, with runs that start inside blocks and span block boundaries.
fn wide_column() -> Vec<PartCell> {
    let mut cells = Vec::new();
    for node in 1..=3u32 {
        for k in 0..3000u64 {
            cells.push(PartCell {
                node: NodeId(node),
                k: KeyIndex(k),
                lsn: Lsn(1_000 + u64::from(node) * 10_000 + k),
                value: Some(Value::str(format!("value-{k:06}-{}", "x".repeat(24))).expect("str")),
            });
        }
    }
    cells
}

fn small_column() -> Vec<PartCell> {
    (0..12u64)
        .map(|k| PartCell {
            node: NodeId(1),
            k: KeyIndex(k),
            lsn: Lsn(10 + k),
            value: Some(Value::I64(k as i64 * 37 - 5)),
        })
        .collect()
}

#[test]
fn a_part_above_the_threshold_is_block_compressed_and_reads_identically() {
    let written = wide_column();
    let plain = build(
        &written,
        false,
        ColumnKind::Str,
        lattice_storage::codecs::FramePolicy::None,
    );
    let framed = build(&written, false, ColumnKind::Str, ABOVE);

    let plain_part = Part::from_bytes(&plain).expect("plain parses");
    let framed_part = Part::from_bytes(&framed).expect("framed parses");
    assert_eq!(plain_part.frame(), (NO_FRAME, 0));
    let (codec, blocks) = framed_part.frame();
    assert_eq!(codec, ZSTD, "the header records the frame");
    assert!(
        blocks >= 3,
        "a data section over two blocks is stored as that many blocks: {blocks}"
    );
    assert_eq!(
        framed_part.chain.value, plain_part.chain.value,
        "the value codec is unchanged"
    );
    assert!(
        framed.len() * 2 < plain.len(),
        "and it saved bytes: framed {}, plain {}",
        framed.len(),
        plain.len()
    );

    assert_eq!(framed_part.all_cells().expect("decodes"), written);
    assert_eq!(
        framed_part.decoded_runs(),
        3,
        "one decode per run, whatever the frame"
    );
    for node in 1..=3u32 {
        for k in [0u64, 1, 1637, 1638, 1639, 2998, 2999] {
            assert_eq!(
                framed_part
                    .lookup(NodeId(node), KeyIndex(k))
                    .expect("lookup"),
                plain_part
                    .lookup(NodeId(node), KeyIndex(k))
                    .expect("lookup"),
                "random access at (node {node}, k {k})"
            );
        }
    }
    for run in 0..3 {
        assert_eq!(
            framed_part.run_zone(run),
            plain_part.run_zone(run),
            "zone maps ride the directory, uncompressed"
        );
        assert_eq!(framed_part.run_span(run), plain_part.run_span(run));
    }
}

#[test]
fn a_part_under_the_threshold_keeps_the_unframed_bytes() {
    let written = small_column();
    let plain = build(
        &written,
        false,
        ColumnKind::Int,
        lattice_storage::codecs::FramePolicy::None,
    );
    let policy = build(&written, false, ColumnKind::Int, ABOVE);
    assert_eq!(
        policy, plain,
        "under the threshold the policy changes nothing — byte for byte"
    );
    assert_eq!(
        Part::from_bytes(&policy).expect("parses").frame(),
        (NO_FRAME, 0)
    );
}

#[test]
fn a_zero_threshold_frames_every_part_and_is_deterministic() {
    let written = small_column();
    let a = build(&written, false, ColumnKind::Int, ALWAYS);
    let b = build(&written, false, ColumnKind::Int, ALWAYS);
    assert_eq!(a, b, "same input, same policy: same bytes (D3)");
    let part = Part::from_bytes(&a).expect("parses");
    assert_eq!(part.frame(), (ZSTD, 1), "one small block, framed");
    assert_eq!(part.all_cells().expect("decodes"), written);

    let other_level = build(
        &written,
        false,
        ColumnKind::Int,
        lattice_storage::codecs::FramePolicy::Zstd {
            min_bytes: 0,
            level: 19,
        },
    );
    assert_eq!(
        Part::from_bytes(&other_level)
            .expect("parses")
            .all_cells()
            .expect("decodes"),
        written,
        "the level is a write-side parameter: any level reads back"
    );
}

#[test]
fn sparse_keys_and_tombstones_survive_a_frame() {
    let cells = vec![
        PartCell {
            node: NodeId(1),
            k: KeyIndex(0),
            lsn: Lsn(5),
            value: Some(Value::I64(10)),
        },
        PartCell {
            node: NodeId(1),
            k: KeyIndex(3),
            lsn: Lsn(6),
            value: Some(Value::I64(30)),
        },
        PartCell {
            node: NodeId(1),
            k: KeyIndex(9),
            lsn: Lsn(7),
            value: Some(Value::I64(90)),
        },
        // A tombstone: the slot's history stays, its value does not.
        PartCell {
            node: NodeId(2),
            k: KeyIndex(1),
            lsn: Lsn(8),
            value: None,
        },
        PartCell {
            node: NodeId(2),
            k: KeyIndex(400),
            lsn: Lsn(9),
            value: Some(Value::I64(4000)),
        },
    ];
    let plain = build(
        &cells,
        true,
        ColumnKind::Int,
        lattice_storage::codecs::FramePolicy::None,
    );
    let framed = build(&cells, true, ColumnKind::Int, ALWAYS);
    let a = Part::from_bytes(&plain).expect("plain");
    let b = Part::from_bytes(&framed).expect("framed");
    assert!(b.sparse, "the key form is the header's");
    assert_eq!(b.frame(), (ZSTD, 1));
    assert_eq!(
        b.all_cells().expect("decodes"),
        a.all_cells().expect("decodes")
    );
    assert_eq!(b.all_cells().expect("decodes"), cells);
    assert_eq!(
        b.lookup(NodeId(2), KeyIndex(1)).expect("lookup"),
        Some(cells[3].clone()),
        "a tombstone reads as a tombstone"
    );
}

#[test]
fn merge_of_framed_parts_is_plain_exact_and_deterministic() {
    let generation = |lsn_base: u64, tag: i64| -> Part {
        let cells: Vec<PartCell> = (0..40u64)
            .map(|k| PartCell {
                node: NodeId(1),
                k: KeyIndex(k),
                lsn: Lsn(lsn_base + k),
                value: Some(Value::str(format!("v{k}-{tag}")).expect("str")),
            })
            .collect();
        Part::from_bytes(&build(&cells, false, ColumnKind::Str, ALWAYS)).expect("framed part")
    };
    let old = generation(10, 0);
    let new = generation(1_000, 1);
    assert_eq!(old.frame().0, ZSTD, "both inputs are framed");
    let m1 = merge(&[&old, &new]).expect("merge").into_bytes();
    let m2 = merge(&[&old, &new]).expect("merge").into_bytes();
    assert_eq!(m1, m2, "same inputs: same output bytes (D3)");
    let merged = Part::from_bytes(&m1).expect("parses");
    assert_eq!(
        merged.frame(),
        (NO_FRAME, 0),
        "a merge writes plain unless given a policy"
    );
    let cells = merged.all_cells().expect("decodes");
    assert_eq!(cells.len(), 40);
    assert!(
        cells.iter().all(|c| c.lsn.0 >= 1_000),
        "the greatest LSN wins, through the frame"
    );
}

#[test]
fn a_header_that_claims_a_frame_is_never_read_as_plain_and_damage_is_refused() {
    let written = small_column();
    let plain = build(
        &written,
        false,
        ColumnKind::Int,
        lattice_storage::codecs::FramePolicy::None,
    );
    // The only lie is the frame byte: the part CRC is re-stamped, so the
    // layout alone has to give the part away.
    let mut lying = plain.clone();
    lying[25] = ZSTD;
    let total_at = lying.len() - 11;
    let total = lattice_storage::crc32c::crc32c_of(&lying[..total_at]);
    lying[total_at..total_at + 4].copy_from_slice(&total.to_le_bytes());
    assert_eq!(
        Part::from_bytes(&plain)
            .expect("the original parses")
            .frame(),
        (NO_FRAME, 0)
    );
    assert!(
        matches!(
            Part::from_bytes(&lying),
            Err(PartError::Truncated { .. }) | Err(PartError::Corrupt { .. })
        ),
        "the frame byte decides the footer layout — a plain part is not parsed as framed"
    );

    let framed = build(&written, false, ColumnKind::Int, ALWAYS);
    let part = Part::from_bytes(&framed).expect("parses");
    let (codec, blocks) = part.frame();
    assert_eq!((codec, blocks), (ZSTD, 1));
    let mut damaged = framed.clone();
    // One byte inside the stored block (after header + one run entry).
    damaged[200] ^= 0xFF;
    assert!(
        matches!(
            Part::from_bytes(&damaged),
            Err(PartError::TotalCrcMismatch { .. })
        ),
        "the part CRC covers the stored bytes"
    );
}

#[test]
fn the_frame_never_leaks_a_callers_frame_byte() {
    let written = small_column();
    let mode = PartValueType::Typed(ColumnKind::Int.column_type());
    // A chain handed in with a frame byte set: the builder decides the frame.
    let mut builder = PartBuilder::new(
        GraphId(1),
        AttrId(3),
        1,
        mode,
        false,
        lattice_storage::codecs::CodecChain::new(default_chain(ColumnKind::Int).value, ZSTD),
    );
    for cell in &written {
        builder.add(cell.clone());
    }
    let bytes = builder.finish().expect("builds").into_bytes();
    assert_eq!(
        Part::from_bytes(&bytes).expect("parses").frame(),
        (NO_FRAME, 0),
        "without a policy the part is plain, and says so"
    );
    assert_eq!(
        Part::from_bytes(&bytes)
            .expect("parses")
            .all_cells()
            .expect("decodes"),
        written
    );
}
