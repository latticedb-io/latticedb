//! T-406 — the read plane at the codec (SPEC-02 §8, §12.13): WPT-8.3's
//! codec half — a cursor's Arrow schema is identical across its pages and
//! the pages concatenate without a gap — and a `DATA_ARROW` frame through
//! the frame codec. The live halves (WPT-8.1, 8.2, 8.4 over sockets) are
//! `latticedb`'s `reads` tests.

use arrow::array::AsArray;
use arrow::array::types::{Float64Type, Int64Type, UInt32Type, UInt64Type};
use lattice_core::value::Value;
use lattice_schema::key::Key;
use lattice_tx::read::{Batch, CellRow, CellType, ColumnSchema};
use lattice_wire::arrow::{ArrowFrame, column_batch, read_stream, stream};
use lattice_wire::commands::codes;
use lattice_wire::frame::{Frame, FrameType, parse_frame};
use lattice_wire::reads::{self, ArrowMeta, Options, arrow_header, read_tags};
use lattice_wire::tlv::TlvMap;

fn key(s: &str) -> Key {
    Key::parse(s).expect("a key")
}

fn page(rows: Vec<CellRow>, remaining: bool) -> Batch {
    Batch {
        schema: ColumnSchema {
            attr: key("temp"),
            value_type: "vector<f64>".into(),
            vector: true,
            cell: CellType::Scalar(lattice_schema::entities::ScalarType::F64),
        },
        rows,
        remaining,
    }
}

fn rows(from: u64, to: u64) -> Vec<CellRow> {
    (from..to)
        .map(|k| CellRow {
            node: 4,
            attr: lattice_core::ids::AttrId(3),
            k,
            lsn: k + 1,
            value: Value::F64(k as f64 / 10.0),
        })
        .collect()
}

/// WPT-8.3 (codec): one cursor, three pages — the schema is byte-identical
/// in every page, the rows come in one ascending `(node, k)` sequence, and
/// the pages concatenate to exactly the column: no duplicate, no loss.
#[test]
fn wpt_8_3_the_schema_is_stable_across_a_cursors_pages() {
    let whole = rows(0, 2500);
    let pages = [
        page(rows(0, 1000), true),
        page(rows(1000, 2000), true),
        page(rows(2000, 2500), false),
    ];
    let mut schemas = Vec::new();
    let mut back: Vec<(u32, u64, f64)> = Vec::new();
    for page in &pages {
        let batch = column_batch(page).expect("the batch");
        let schema = batch.schema();
        let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
        assert_eq!(names, vec!["node_id", "k", "temp", "lsn"]);
        schemas.push(schema.metadata().get("latticedb.kind").cloned());
        let bytes = stream(&batch).expect("ipc");
        let read = read_stream(&bytes).expect("the batches");
        assert_eq!(read.len(), 1);
        let read = &read[0];
        assert_eq!(read.schema(), schema, "the stream carries the schema");
        let nodes = read.column(0).as_primitive::<UInt32Type>();
        let ks = read.column(1).as_primitive::<UInt64Type>();
        let values = read.column(2).as_primitive::<Float64Type>();
        for i in 0..read.num_rows() {
            back.push((nodes.value(i), ks.value(i), values.value(i)));
        }
    }
    assert_eq!(schemas.len(), 3);
    assert!(schemas.windows(2).all(|w| w[0] == w[1]), "stable metadata");
    let expected: Vec<(u32, u64, f64)> = whole
        .iter()
        .map(|r| {
            (
                r.node,
                r.k,
                match r.value {
                    Value::F64(v) => v,
                    _ => unreachable!(),
                },
            )
        })
        .collect();
    assert_eq!(back, expected, "no duplicate, no loss, in order");
    assert!(
        back.windows(2).all(|w| (w[0].1) < (w[1].1)),
        "one ascending (node, k) sequence"
    );
}

/// A `DATA_ARROW` frame is a frame like any other: it crosses the frame
/// codec, and comes apart into its header and its streams.
#[test]
fn a_data_arrow_frame_crosses_the_frame_codec() {
    let batch = column_batch(&page(rows(0, 3), false)).expect("the batch");
    let ipc = stream(&batch).expect("ipc");
    let frame = ArrowFrame::one(arrow_header(12, ArrowMeta::EMPTY), ipc);
    let wire = Frame::new(FrameType::DataArrow, frame.encode());
    let bytes = wire.encode();
    let (header, payload) = bytes.split_at(5);
    let back = parse_frame(header[0], payload.to_vec()).expect("the frame back");
    assert_eq!(back.frame_type, FrameType::DataArrow);
    let (header, streams) = ArrowFrame::decode(&back.payload).expect("the payload");
    assert_eq!(header.request_id_value(), Some(12));
    assert_eq!(streams.len(), 1);
    let read = read_stream(streams[0]).expect("the batches");
    assert_eq!(read[0].num_rows(), 3);

    let i64 = Batch {
        schema: ColumnSchema {
            attr: key("n"),
            value_type: "i64".into(),
            vector: false,
            cell: CellType::Scalar(lattice_schema::entities::ScalarType::I64),
        },
        rows: vec![CellRow {
            node: 1,
            attr: lattice_core::ids::AttrId(1),
            k: 0,
            lsn: 1,
            value: Value::I64(7),
        }],
        remaining: false,
    };
    let read = read_stream(&stream(&column_batch(&i64).expect("the batch")).expect("ipc"))
        .expect("the batches");
    assert_eq!(read[0].column(2).as_primitive::<Int64Type>().value(0), 7);
}

/// §12.11, §12.27: the read frames' refusals are the registry's codes, and
/// `SCHEMA_READ` is a frame of the read block.
#[test]
fn read_refusals_and_the_schema_read_frame() {
    let mut t = TlvMap::new();
    t.put_u64(0x0001, 1);
    t.put(read_tags::INDEX, vec![reads::INDEX_SHARED_KEY]);
    let err = reads::decode_read(FrameType::CursorOpen, &t).expect_err("no key type");
    assert_eq!(err.code, codes::INVALID_KEY);
    assert!(err.hint.contains("key_type"), "{}", err.hint);
    let read = reads::decode_read(FrameType::SchemaRead, &TlvMap::new()).expect("schema read");
    assert_eq!(read.options, Options::Plain);
    assert!(matches!(
        read.read,
        lattice_tx::read::Read::SchemaRead { at_epoch: None }
    ));
}
