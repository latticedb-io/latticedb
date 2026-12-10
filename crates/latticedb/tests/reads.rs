//! T-406 — the reads over live sockets (SPEC-02 §8, §12.13, §12.18, §12.27,
//! §12.32): WPT-8.1–8.4, WPT-7.1's column half, WPT-6.1's window, WPT-5.5's
//! cancellation, the §6 notice, the cursor kernels, NODE_READ's inline
//! answer, SCHEMA_READ's tables and grant filter, and the read refusals.
//! Each test drives the real listener and asserts the Arrow payloads against
//! what the kernel answers for the same read, and the database through the
//! journal.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use arrow::array::Array;
use arrow::array::types::{Float64Type, Int64Type, UInt8Type, UInt32Type, UInt64Type};
use arrow::datatypes::TimeUnit;
use lattice_core::value::{Decimal, RecordValue};
use lattice_engine::algebra::GuardParams;
use lattice_tx::Reply;
use lattice_tx::read::{Read as ReadOp, ReadReply};
use lattice_wire::value;

use common::{options_with, test_clock};
use std::time::Instant;

const TARGET_REQUEST: u16 = 0x0025;
const COL_TABLE_SET: u16 = 0x0014;
const COL_ROWS: u16 = 0x0015;
const COL_K_SKIP: u16 = 0x0043;
const COL_ROW_CELLS: u16 = 0x0044;
const COL_CELLS: u16 = 0x0045;
/// The engine's edge-kind bytes are the registry's own, 1-based.
const EDGE_INHIBIT: u8 = 5;

fn inline(value: &Value) -> Vec<u8> {
    value::inline(value)
}

/// A scalar of every kind the fixture declares.
fn every_kind() -> Vec<(&'static str, Value)> {
    vec![
        ("title", Value::str("a title").expect("string")),
        ("amount", Value::I64(42)),
        ("prio", Value::Enum(1)),
        (
            "evidence",
            Value::Record(
                RecordValue::from_pairs(&[
                    (0, Value::I64(7)),
                    (1, Value::str("why").expect("string")),
                ])
                .expect("record"),
            ),
        ),
        (
            "budget",
            Value::Decimal(Decimal::new(123456, 10, 2).expect("decimal")),
        ),
        ("due_at", Value::Timestamp(1_700_000_000_000_000)),
        ("sla", Value::Duration(86_400_000_000)),
        (
            "blob",
            Value::bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]).expect("bytes"),
        ),
    ]
}

fn set_scalar(s: &mut Session, node: u32, attr: &str, value: &Value) -> Frame {
    let map = tlv(&[
        (w::NODE, u32le(node)),
        (w::ATTR, attr.as_bytes().to_vec()),
        (w::VALUE, inline(value)),
    ]);
    s.request(FrameType::AttrSet, map)
}

fn entry(cells: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut map = TlvMap::new();
    for (tag, value) in cells {
        map.put(*tag, value.clone());
    }
    map.encode()
}

/// Append `count` cells to a node's column, `per_command` a command.
fn append_cells(s: &mut Session, node: u32, attr: &str, from: u64, count: u64, per_command: u64) {
    let mut k = from;
    while k < from + count {
        let end = (k + per_command).min(from + count);
        let cells: Vec<Vec<u8>> = (k..end)
            .map(|k| entry(&[(w::K, u64le(k)), (w::VALUE, inline(&Value::I64(k as i64)))]))
            .collect();
        let map = tlv(&[
            (w::NODE, u32le(node)),
            (w::ATTR, attr.as_bytes().to_vec()),
            (COL_CELLS, lattice_wire::tlv::encode_list(&cells)),
        ]);
        let reply = s.request(FrameType::CellsAppend, map);
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        k = end;
    }
}

/// A snapshot's five batches (SPEC-02 §12.55, DEC-45): one record batch a
/// stream — nodes, edges, scalars, `cell_lsns`, `vector_spans`.
type Batch = arrow::record_batch::RecordBatch;

fn flat(streams: Vec<Vec<Batch>>) -> Vec<Batch> {
    assert_eq!(
        streams.len(),
        5,
        "nodes, edges, scalars, cell_lsns, vector_spans"
    );
    streams
        .into_iter()
        .map(|mut stream| {
            assert_eq!(stream.len(), 1, "one batch a stream");
            stream.pop().expect("a batch")
        })
        .collect()
}

fn snapshot(s: &mut Session) -> (u64, Vec<Batch>) {
    match s.read(FrameType::Snapshot, TlvMap::new()) {
        Answer::Arrow(header, batches) => (
            header.get_u64(A_EPOCH).expect("the epoch marker"),
            flat(batches),
        ),
        other => panic!("a snapshot: {}", answer_describe(&other)),
    }
}

/// A project with `n` tasks under it.
fn tasks(s: &mut Session, n: u32) -> (u32, Vec<u32>) {
    let project = node_of(&s.create("project", None));
    let tasks: Vec<u32> = (0..n)
        .map(|_| node_of(&s.create("task", Some(project))))
        .collect();
    (project, tasks)
}

// -- WPT-8.1, WPT-8.2: the snapshot -----------------------------------------------

/// WPT-8.1: while another session commits unit after unit, every snapshot
/// is exactly one past epoch — the kernel's own view at the epoch marker
/// the frame carries — never a torn mix.
#[test]
fn wpt_8_1_a_snapshot_is_exactly_one_past_epoch_under_concurrent_writers() {
    let fx = database("wpt-8-1");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut writer = Session::connect_uds(&fx, &tune, 1);
    let (_project, nodes) = tasks(&mut writer, 40);
    let mut reader = arrow_session(&fx, &tune, 2);
    let mut snapshots = Vec::new();
    for round in 0..40u64 {
        for (i, task) in nodes.iter().enumerate() {
            let title = Value::str(format!("r{round} t{i}")).expect("string");
            let map = tlv(&[
                (w::NODE, u32le(*task)),
                (w::ATTR, b"title".to_vec()),
                (w::VALUE, inline(&title)),
            ]);
            let reply = writer.request(FrameType::AttrSet, map);
            assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        }
        snapshots.push(snapshot(&mut reader));
    }
    assert_eq!(snapshots.len(), 40);
    let mut last = 0;
    for (epoch, batches) in &snapshots {
        assert!(*epoch >= last, "epochs never go back");
        last = *epoch;
        assert_eq!(
            batches[0].num_rows(),
            41,
            "the project and every task, at {epoch}"
        );
        assert_eq!(batches[1].num_rows(), 0, "no edges were made");
        assert_eq!(
            batches[2].num_rows(),
            41,
            "a scalar row per node, at {epoch}"
        );
    }
    reader.bye();
    writer.bye();
    let mut kernel = handle.shutdown().expect("kernel back");
    let mut distinct = std::collections::BTreeSet::new();
    for (epoch, batches) in &snapshots {
        let view = match kernel.read_as(
            0,
            &subject(),
            &ReadOp::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: Some(*epoch),
            },
        ) {
            Ok(ReadReply::Snapshot(view)) => view,
            other => panic!("a view at {epoch}: {other:?}"),
        };
        let expected = lattice_wire::arrow::snapshot_batches(&view).expect("the batches");
        assert_eq!(
            &expected[..],
            &batches[..],
            "the snapshot at {epoch} is exactly the state of that epoch"
        );
        {
            let titles = batches[2]
                .column_by_name("title")
                .expect("the title column");
            distinct.insert(titles.as_string::<i32>().value(1).to_string());
        }
    }
    assert!(
        distinct.len() > 5,
        "the snapshots saw the writers move: the first task's title took {distinct:?}"
    );
}

/// WPT-8.2: a snapshot at an older epoch is that older view, exactly; the
/// live state is untouched by the travel read.
#[test]
fn wpt_8_2_a_snapshot_at_an_older_epoch_is_that_view_and_changes_nothing() {
    let fx = database("wpt-8-2");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let first = node_of(&s.create("project", None));
    assert_eq!(s.set_title(first, "first").frame_type, FrameType::Ack);
    let (older, older_batches) = snapshot(&mut s);
    let second = node_of(&s.create("project", None));
    assert_eq!(s.set_title(second, "second").frame_type, FrameType::Ack);
    assert_eq!(s.set_title(first, "renamed").frame_type, FrameType::Ack);

    let mut map = TlvMap::new();
    map.put_u64(R_AT_EPOCH, older);
    let (travel, travel_batches) = match s.read(FrameType::Snapshot, map) {
        Answer::Arrow(header, batches) => (header.get_u64(A_EPOCH).expect("epoch"), flat(batches)),
        other => panic!("{}", answer_describe(&other)),
    };
    assert_eq!(travel_batches, older_batches, "the older view, exactly");
    let (live, live_batches) = snapshot(&mut s);
    assert!(
        live > travel,
        "the live epoch moved on; the travel read did not move it"
    );
    assert_eq!(live_batches[0].num_rows(), 2);
    assert_eq!(live_batches[2].num_rows(), 2);
    let titles = live_batches[2].column(1).as_string::<i32>();
    assert_eq!((titles.value(0), titles.value(1)), ("renamed", "second"));
    s.bye();
    let mut kernel = handle.shutdown().expect("kernel back");
    let view = match kernel.read_as(
        0,
        &subject(),
        &ReadOp::Snapshot {
            graph: None,
            subtree: None,
            at_epoch: None,
        },
    ) {
        Ok(ReadReply::Snapshot(view)) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        &lattice_wire::arrow::snapshot_batches(&view).expect("batches")[..],
        &live_batches[..],
        "the current state after the travel read is unchanged"
    );
}

/// A snapshot is keyed by `node_id` and scoped by graph or subtree: the
/// scalars are one typed field per attribute, the edges name their kind.
#[test]
fn a_snapshot_is_keyed_by_node_and_scoped() {
    let fx = database("snapshot-shape");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (project, nodes) = tasks(&mut s, 2);
    for (attr, value) in every_kind() {
        assert_eq!(
            set_scalar(&mut s, nodes[0], attr, &value).frame_type,
            FrameType::Ack
        );
    }
    assert_eq!(
        set_scalar(
            &mut s,
            nodes[1],
            "owner",
            &Value::NodeRef(lattice_core::ids::NodeId(project))
        )
        .frame_type,
        FrameType::Ack
    );
    let map = tlv(&[
        (w::SRC, u32le(nodes[0])),
        (w::DST, u32le(nodes[1])),
        (w::KIND, vec![EDGE_INHIBIT]),
        (w::AUX, 7u32.to_le_bytes().to_vec()),
    ]);
    let reply = s.request(FrameType::Link, map);
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));

    let (_, all) = snapshot(&mut s);
    let (nodes_b, edges_b, scalars_b) = (&all[0], &all[1], &all[2]);
    let ids: Vec<u32> = (0..nodes_b.num_rows())
        .map(|i| nodes_b.column(0).as_primitive::<UInt32Type>().value(i))
        .collect();
    assert_eq!(ids, vec![project, nodes[0], nodes[1]], "ascending node ids");
    let names: Vec<String> = scalars_b
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    assert_eq!(names[0], "node_id");
    assert!(
        names.contains(&"title".to_string()) && names.contains(&"budget".to_string()),
        "one field per attribute in key order: {names:?}"
    );
    let fields: Vec<(String, DataType)> = scalars_b
        .schema()
        .fields()
        .iter()
        .map(|f| (f.name().to_string(), f.data_type().clone()))
        .collect();
    for (attr, ty) in [
        ("amount", DataType::Int64),
        (
            "prio",
            DataType::Dictionary(Box::new(DataType::UInt8), Box::new(DataType::Utf8)),
        ),
        ("budget", DataType::Decimal128(10, 2)),
        ("due_at", DataType::Timestamp(TimeUnit::Microsecond, None)),
        ("sla", DataType::Duration(TimeUnit::Microsecond)),
        ("owner", DataType::UInt32),
    ] {
        assert!(
            fields.contains(&(attr.to_string(), ty)),
            "{attr}: {fields:?}"
        );
    }
    let scalars_schema = scalars_b.schema();
    let evidence = scalars_schema
        .fields()
        .iter()
        .find(|f| f.name() == "evidence")
        .expect("the record attribute");
    let DataType::Struct(inner) = evidence.data_type() else {
        panic!("a record is a struct")
    };
    let inner: Vec<String> = inner
        .iter()
        .map(|f| format!("{}:{:?}", f.name(), f.data_type()))
        .collect();
    assert_eq!(inner, vec!["f0:Int64", "f1:Utf8"]);
    let column = |name: &str| scalars_b.column_by_name(name).expect("a field");
    let budget = column("budget").as_primitive::<arrow::array::types::Decimal128Type>();
    assert_eq!((budget.value(1), budget.is_null(0)), (123456, true));
    let prio = column("prio").as_dictionary::<UInt8Type>();
    assert_eq!((prio.key(1), prio.is_null(0)), (Some(1), true));
    assert_eq!(prio.values().as_string::<i32>().value(1), "high");
    let blob = column("blob").as_binary::<i32>();
    assert_eq!(blob.value(1), &[0xDE, 0xAD, 0xBE, 0xEF][..]);
    assert_eq!(
        column("owner").as_primitive::<UInt32Type>().value(2),
        project
    );
    assert_eq!(edges_b.num_rows(), 1);
    assert_eq!(
        (
            edges_b.column(1).as_primitive::<UInt32Type>().value(0),
            edges_b.column(2).as_primitive::<UInt32Type>().value(0),
            edges_b.column(3).as_string::<i32>().value(0),
            edges_b.column(4).as_primitive::<UInt32Type>().value(0)
        ),
        (nodes[0], nodes[1], "INHIBIT", 7)
    );
    // Scoped: one graph, or a subtree.
    let mut map = TlvMap::new();
    map.put(R_SUBTREE, u32le(project));
    let (_, scoped) = match s.read(FrameType::Snapshot, map) {
        Answer::Arrow(_, batches) => (0, flat(batches)),
        other => panic!("{}", answer_describe(&other)),
    };
    assert_eq!((scoped[0].num_rows(), scoped[1].num_rows()), (3, 1));
    let mut map = TlvMap::new();
    map.put(R_SUBTREE, u32le(nodes[1]));
    let (_, scoped) = match s.read(FrameType::Snapshot, map) {
        Answer::Arrow(_, batches) => (0, flat(batches)),
        other => panic!("{}", answer_describe(&other)),
    };
    assert_eq!(
        (scoped[0].num_rows(), scoped[1].num_rows()),
        (1, 0),
        "a subtree's edges are the ones it sources"
    );
    s.bye();
    handle.shutdown().expect("kernel back");
}

// -- cursors ---------------------------------------------------------------------

/// WPT-8.3: a column of twenty thousand cells read in windows of 5 000
/// rows — every cell comes back once, in `(node, k)` order, the Arrow
/// schema is identical from the first frame to the last, and each fetch
/// says which of its frames are not its last and whether rows wait. A
/// window wider than the frame clamp makes a fetch several frames (the
/// profile's window is 8 MiB; the fixture's clamp is 64 KiB).
#[test]
fn wpt_8_3_a_column_pages_without_dup_or_loss_and_one_schema() {
    let fx = database("wpt-8-3");
    let tune = Tune {
        cursor_window_rows: 5_000,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (_project, nodes) = tasks(&mut s, 1);
    append_cells(&mut s, nodes[0], "log", 0, 20_000, 500);
    let (cursor, window) = s.open_column("log", None);
    assert_eq!(
        window,
        (5_000, 1 << 20),
        "the window is what was configured"
    );
    let mut keys = Vec::new();
    let mut lsns = Vec::new();
    let mut frames = Vec::new();
    let mut fetches = 0;
    let mut waiting = true;
    while waiting {
        let pages = s.fetch(cursor, None, None).expect("the pages");
        assert!(
            pages.len() >= 2,
            "a window past the clamp is several frames: {}",
            pages.len()
        );
        for (i, (header, batch)) in pages.iter().enumerate() {
            assert_eq!(header.get_u64(R_CURSOR), Some(cursor));
            let last = i + 1 == pages.len();
            assert_eq!(
                flag(header, A_MORE),
                !last,
                "more on every frame but a fetch's last"
            );
            waiting = flag(header, A_REMAINING);
            assert_eq!(
                waiting,
                !(fetches == 3 && last),
                "rows wait until the column's last frame"
            );
            let (page_keys, fields) = page_of(batch);
            assert_eq!(
                fields,
                vec![
                    "node_id:UInt32".to_string(),
                    "k:UInt64".to_string(),
                    "log:Int64".to_string(),
                    "lsn:UInt64".to_string()
                ],
                "the LSN that wrote each cell rides after it (SPEC-02 §12.55)"
            );
            let page_lsns = batch.column(3).as_primitive::<UInt64Type>();
            lsns.extend((0..batch.num_rows()).map(|i| page_lsns.value(i)));
            keys.extend(page_keys);
            frames.push(batch.schema());
        }
        fetches += 1;
        assert!(fetches <= 4, "5 000 rows a window: the column is 20 000");
    }
    assert_eq!(fetches, 4, "four windows read the column");
    // The LSN that wrote each cell (DEC-45): one command wrote each run of
    // 500 cells — one unit, one LSN — and each later command a later LSN.
    assert_eq!(lsns.len(), 20_000, "one LSN a cell");
    let runs: Vec<u64> = (0..40).map(|run| lsns[run * 500]).collect();
    assert!(
        runs.windows(2).all(|pair| pair[0] < pair[1]),
        "a later command is a later LSN: {runs:?}"
    );
    assert!(
        lsns.iter()
            .enumerate()
            .all(|(i, lsn)| *lsn == runs[i / 500]),
        "one LSN a run of 500"
    );
    assert!(runs[0] > 0, "a committed unit's LSN");
    let expected: Vec<(u32, u64)> = (0..20_000u64).map(|k| (nodes[0], k)).collect();
    assert_eq!(keys, expected, "every cell once, in order");
    assert!(
        frames.windows(2).all(|w| w[0] == w[1]),
        "one schema from the first frame to the last"
    );
    // An exhausted cursor answers one empty page, and says so.
    let again = s.fetch(cursor, None, None).expect("one empty page");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1.num_rows(), 0);
    assert!(!flag(&again[0].0, A_MORE) && !flag(&again[0].0, A_REMAINING));
    // A budget under the window pages finer, exactly by its rows.
    let (cursor, _) = s.open_column("log", None);
    let fine = s.fetch(cursor, Some(3), None).expect("fine pages");
    assert_eq!(fine.len(), 1, "three rows fit one frame");
    assert_eq!(fine[0].1.num_rows(), 3);
    assert!(
        flag(&fine[0].0, A_REMAINING),
        "the column goes on behind the budget"
    );
    // A window named at open replaces the profile's.
    let (cursor, window) = s.open_column("log", Some((2, 4096)));
    assert_eq!(window, (2, 4096));
    let narrow = s.fetch(cursor, None, None).expect("a narrow window");
    assert_eq!(narrow[0].1.num_rows(), 2, "two rows a page");
    s.bye();
    handle.shutdown().expect("kernel back");
}

/// WPT-7.1's column half: a thousand rows in one command, gaps preserved —
/// the column reads return exactly the written cells at the keys the gaps
/// put them, and the journal carries the rows as one record in one unit.
#[test]
fn wpt_7_1_a_thousand_rows_cross_and_read_back_exactly() {
    let fx = database("wpt-7-1");
    let tune = Tune {
        max_frame: 1 << 20,
        ..Tune::default()
    };
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (_project, nodes) = tasks(&mut s, 1);
    let task = nodes[0];
    let rows: Vec<Vec<u8>> = (0..1000u64)
        .map(|i| {
            let mut row = TlvMap::new();
            // Every third row skips a key: the column keeps the gap.
            if i % 3 == 0 && i > 0 {
                row.put(COL_K_SKIP, 1u32.to_le_bytes().to_vec());
            }
            let mut cells = Vec::new();
            for (attr, value) in [
                ("log", Value::I64(i as i64)),
                ("reading", Value::F64(i as f64 / 4.0)),
            ] {
                let mut cell = TlvMap::new();
                cell.put_str(w::ATTR, attr);
                cell.put(w::VALUE, inline(&value));
                cells.push(cell.encode());
            }
            row.put(COL_ROW_CELLS, lattice_wire::tlv::encode_list(&cells));
            row.encode()
        })
        .collect();
    let map = tlv(&[
        (w::NODE, u32le(task)),
        (COL_TABLE_SET, b"task_table".to_vec()),
        (COL_ROWS, lattice_wire::tlv::encode_list(&rows)),
    ]);
    let reply = s.request(FrameType::RowAppend, map);
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));

    // The keys the gaps make: k advances by one a row, plus the skips.
    let mut expected = Vec::new();
    let mut k = 0u64;
    for i in 0..1000u64 {
        if i % 3 == 0 && i > 0 {
            k += 1;
        }
        expected.push((task, k, i));
        k += 1;
    }
    let (cursor, _) = s.open_column("log", None);
    let log = s.fetch(cursor, None, None).expect("the log column");
    let mut got = Vec::new();
    for (_, batch) in &log {
        let ks = batch.column(1).as_primitive::<UInt64Type>();
        let values = batch.column(2).as_primitive::<Int64Type>();
        for i in 0..batch.num_rows() {
            got.push((task, ks.value(i), values.value(i) as u64));
        }
    }
    assert_eq!(got, expected, "exactly the written cells, at their keys");
    let (cursor, _) = s.open_column("reading", None);
    let reading = s.fetch(cursor, None, None).expect("the reading column");
    let values: Vec<f64> = reading
        .iter()
        .flat_map(|(_, b)| {
            (0..b.num_rows()).map(move |i| b.column(2).as_primitive::<Float64Type>().value(i))
        })
        .collect();
    assert_eq!(values.len(), 1000);
    assert_eq!(values[999], 999.0 / 4.0);
    assert_eq!(
        reading[0].1.schema().field(2).data_type(),
        &DataType::Float64
    );
    s.bye();
    let kernel = handle.shutdown().expect("kernel back");
    let _ = kernel;
    // One journal record, in one unit, closed by its allow record — the
    // last three units are the project, the task, the rows, in that order
    // (the ones before are the fixture's catalog).
    let units = journal_units(&fx.dir);
    let last = units.len() - 1;
    assert!(matches!(
        units[last - 2].as_slice(),
        [
            RecordData::AddVertex { .. },
            RecordData::Authz { allow: true, .. }
        ]
    ));
    assert!(matches!(
        units[last - 1].as_slice(),
        [
            RecordData::AddVertex { .. },
            RecordData::Authz { allow: true, .. }
        ]
    ));
    assert!(
        matches!(
            units[last].as_slice(),
            [RecordData::RowAppend { rows, .. }, RecordData::Authz { allow: true, .. }]
                if rows.len() == 1000
        ),
        "the rows are one record in one unit, closed by their allow: {:?}",
        units[last]
            .iter()
            .map(std::mem::discriminant)
            .collect::<Vec<_>>()
    );
}

/// A cell of an attribute the row's table set does not hold is refused by
/// name, and nothing is written.
#[test]
fn a_row_naming_an_attribute_outside_its_set_is_refused_by_name() {
    let fx = database("row-outside-set");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (_project, nodes) = tasks(&mut s, 1);
    let mut cell = TlvMap::new();
    cell.put_str(w::ATTR, "title");
    cell.put(w::VALUE, inline(&Value::str("not a cell").expect("string")));
    let mut row = TlvMap::new();
    row.put(
        COL_ROW_CELLS,
        lattice_wire::tlv::encode_list(&[cell.encode()]),
    );
    let map = tlv(&[
        (w::NODE, u32le(nodes[0])),
        (COL_TABLE_SET, b"task_table".to_vec()),
        (COL_ROWS, lattice_wire::tlv::encode_list(&[row.encode()])),
    ]);
    let reply = s.request(FrameType::RowAppend, map);
    let (code, hint, detail) = error_of(&reply);
    assert_eq!(code, codes::SCHEMA, "{hint}: {detail}");
    assert!(
        format!("{hint} {detail}").contains("title"),
        "the attribute is named: {hint} / {detail}"
    );
    s.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert!(kernel.open_cursors().is_empty());
}

/// NODE_READ answers inline: the node's row, a scalar of every kind with
/// its value, and a head/tail preview of every vector.
#[test]
fn node_read_answers_inline_with_every_kind_and_vector_previews() {
    let fx = database("node-read");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (project, nodes) = tasks(&mut s, 1);
    let task = nodes[0];
    let every = every_kind();
    for (attr, value) in &every {
        assert_eq!(
            set_scalar(&mut s, task, attr, value).frame_type,
            FrameType::Ack
        );
    }
    append_cells(&mut s, task, "log", 0, 12, 12);
    let map = tlv(&[(R_NODE, u32le(task))]);
    let Answer::Ack(t) = s.read(FrameType::NodeRead, map) else {
        panic!("NODE_READ is an ACK")
    };
    assert_eq!(t.get_u64(R_NODE), Some(u64::from(task)));
    assert_eq!(t.get_str(R_GRAPH), Some("pm"));
    assert_eq!(t.get_str(0x006A), Some("task"));
    assert_eq!(t.get_str(0x0069), Some("open"));
    assert_eq!(t.get_u64(0x00BB), Some(u64::from(project)), "the parent");
    let wire_epoch = t
        .get_u64(0x00BC)
        .expect("the node's row epoch (SPEC-02 §12.55, DEC-45)");
    assert!(wire_epoch > 0, "a committed unit's LSN");
    let scalars = entries_of(&t, N_SCALARS);
    let got: std::collections::BTreeMap<String, Value> = scalars
        .iter()
        .map(|one| {
            (
                one.get_str(R_ATTR).expect("an attribute").to_string(),
                value::decode_inline(one.get(N_VALUE).expect("a value")).expect("a value"),
            )
        })
        .collect();
    let want: std::collections::BTreeMap<String, Value> = every
        .iter()
        .map(|(attr, value)| (attr.to_string(), value.clone()))
        .collect();
    assert_eq!(
        got, want,
        "every scalar with its value, records and decimals whole"
    );
    let vectors = entries_of(&t, N_VECTORS);
    assert_eq!(vectors.len(), 1, "one vector has cells");
    let log = &vectors[0];
    assert_eq!(log.get_str(R_ATTR), Some("log"));
    assert_eq!(log.get_u64(N_COUNT), Some(12));
    assert_eq!(log.get_u64(0x00B6), Some(0), "first_k");
    assert_eq!(log.get_u64(0x00B7), Some(11), "last_k");
    let head = entries_of(log, N_HEAD);
    let tail = entries_of(log, N_TAIL);
    assert_eq!((head.len(), tail.len()), (4, 4), "the preview size");
    let k_of = |cell: &TlvMap| cell.get_u64(N_K).expect("a key");
    assert_eq!((k_of(&head[0]), k_of(&head[3])), (0, 3));
    assert_eq!((k_of(&tail[0]), k_of(&tail[3])), (8, 11));
    // An unknown node is not found; a malformed one is refused by name.
    let (code, _, _) = error_of(
        &match s.read(FrameType::NodeRead, tlv(&[(R_NODE, u32le(500))])) {
            Answer::Refused(f) => f,
            other => panic!("{}", answer_describe(&other)),
        },
    );
    assert_eq!(code, codes::NOT_FOUND);
    let (code, hint, _) = error_of(
        &match s.read(FrameType::NodeRead, tlv(&[(R_NODE, u64le(500))])) {
            Answer::Refused(f) => f,
            other => panic!("{}", answer_describe(&other)),
        },
    );
    assert_eq!(code, codes::INVALID_KEY);
    assert!(hint.contains("node"), "{hint}");
    s.bye();
    let mut kernel = handle.shutdown().expect("kernel back");
    let ReadReply::Node(view) = kernel
        .read(0, &ReadOp::NodeRead { node: NodeId(task) })
        .expect("the node")
    else {
        panic!("NODE_READ answers a node's view")
    };
    assert_eq!(
        wire_epoch, view.node.epoch,
        "the epoch the wire carried is the kernel's own"
    );
    assert!(view.node.epoch <= kernel.last_lsn());
}

/// The cursor kernels (§12.14) fold over the wire with the Arrow type the
/// fold leaves; a filter narrows by key and by value; an index kind picks
/// the nodes; a `shared_key` cursor aligns columns on the key.
#[test]
fn cursor_kernels_filters_and_the_key_aligned_cursor_cross() {
    let fx = database("cursor-kernels");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let (_project, nodes) = tasks(&mut s, 3);
    // Six cells a node: node*100 + k.
    for (n, node) in nodes.iter().enumerate() {
        let cells: Vec<Vec<u8>> = (0..6u64)
            .map(|k| {
                entry(&[
                    (w::K, u64le(k)),
                    (w::VALUE, inline(&Value::I64(n as i64 * 100 + k as i64))),
                ])
            })
            .collect();
        let map = tlv(&[
            (w::NODE, u32le(*node)),
            (w::ATTR, b"log".to_vec()),
            (COL_CELLS, lattice_wire::tlv::encode_list(&cells)),
        ]);
        assert_eq!(
            s.request(FrameType::CellsAppend, map).frame_type,
            FrameType::Ack
        );
    }
    // task 0 has a reading at k=1 and k=2; task 1 one at k=0.
    for (node, ks) in [(nodes[0], vec![1u64, 2]), (nodes[1], vec![0])] {
        for k in ks {
            let cell = entry(&[
                (w::K, u64le(k)),
                (w::VALUE, inline(&Value::F64(k as f64 + 0.5))),
            ]);
            let map = tlv(&[
                (w::NODE, u32le(node)),
                (w::ATTR, b"reading".to_vec()),
                (COL_CELLS, lattice_wire::tlv::encode_list(&[cell])),
            ]);
            let reply = s.request(FrameType::CellsAppend, map);
            assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        }
    }

    let open = |s: &mut Session, extra: Vec<(u16, Vec<u8>)>| -> u64 {
        let mut map = tlv(&[(R_ATTR, b"log".to_vec())]);
        for (tag, value) in extra {
            map.put(tag, value);
        }
        match s.read(FrameType::CursorOpen, map) {
            Answer::Ack(t) => t.get_u64(R_CURSOR).expect("a cursor"),
            other => panic!("CURSOR_OPEN: {}", answer_describe(&other)),
        }
    };
    let rows = |s: &mut Session, cursor: u64| -> (Vec<(u32, u64)>, Vec<i64>, DataType) {
        let pages = s.fetch(cursor, None, None).expect("the pages");
        let mut keys = Vec::new();
        let mut values = Vec::new();
        let mut ty = None;
        for (_, batch) in pages {
            ty = Some(batch.schema().field(2).data_type().clone());
            let ks = batch.column(1).as_primitive::<UInt64Type>();
            let ns = batch.column(0).as_primitive::<UInt32Type>();
            let vs = batch.column(2).as_primitive::<Int64Type>();
            for i in 0..batch.num_rows() {
                keys.push((ns.value(i), ks.value(i)));
                values.push(vs.value(i));
            }
        }
        (keys, values, ty.expect("a type"))
    };

    let latest = open(&mut s, vec![(C_KERNEL, vec![1])]);
    let (keys, values, _) = rows(&mut s, latest);
    assert_eq!(
        keys,
        nodes.iter().map(|n| (*n, 5)).collect::<Vec<_>>(),
        "the greatest k a node"
    );
    assert_eq!(values, vec![5, 105, 205]);
    let least = open(
        &mut s,
        vec![
            (C_KERNEL, vec![2]),
            (C_KERNEL_K, 2u32.to_le_bytes().to_vec()),
            (0x0146, vec![1]),
        ],
    );
    let (keys, values, _) = rows(&mut s, least);
    assert_eq!(
        keys,
        vec![
            (nodes[0], 0),
            (nodes[0], 1),
            (nodes[1], 0),
            (nodes[1], 1),
            (nodes[2], 0),
            (nodes[2], 1)
        ]
    );
    assert_eq!(values, vec![0, 1, 100, 101, 200, 201]);
    let count = open(
        &mut s,
        vec![(C_KERNEL, vec![3]), (C_KERNEL_FN, b"count".to_vec())],
    );
    let (keys, values, ty) = rows(&mut s, count);
    assert_eq!(
        keys,
        vec![(nodes[0], 5), (nodes[1], 5), (nodes[2], 5)],
        "over the node's greatest k"
    );
    assert_eq!(values, vec![6, 6, 6]);
    assert_eq!(ty, DataType::Int64, "a count is an i64");
    let avg = open(
        &mut s,
        vec![(C_KERNEL, vec![3]), (C_KERNEL_FN, b"avg".to_vec())],
    );
    let pages = s.fetch(avg, None, None).expect("the pages");
    assert_eq!(
        pages[0].1.schema().field(2).data_type(),
        &DataType::Float64,
        "an avg is an f64"
    );
    let averages: Vec<f64> = (0..pages[0].1.num_rows())
        .map(|i| pages[0].1.column(2).as_primitive::<Float64Type>().value(i))
        .collect();
    assert_eq!(averages, vec![2.5, 102.5, 202.5]);
    let sum = open(
        &mut s,
        vec![(C_KERNEL, vec![3]), (C_KERNEL_FN, b"sum".to_vec())],
    );
    let (_, values, _) = rows(&mut s, sum);
    assert_eq!(values, vec![15, 615, 1215]);

    let ranged = open(&mut s, vec![(R_K_FROM, u64le(2)), (R_K_TO, u64le(4))]);
    let (keys, _, _) = rows(&mut s, ranged);
    assert_eq!(keys.len(), 9, "keys 2..=4 on three nodes");
    assert!(keys.iter().all(|(_, k)| (2..=4).contains(k)));
    let task_1 = open(
        &mut s,
        vec![
            (0x0148, inline(&Value::I64(101))),
            (0x0149, inline(&Value::I64(103))),
        ],
    );
    let (keys, values, _) = rows(&mut s, task_1);
    assert_eq!(
        (keys, values),
        (
            vec![(nodes[1], 1), (nodes[1], 2), (nodes[1], 3)],
            vec![101, 102, 103]
        )
    );

    // An index kind picks the nodes: task 0 started (it has no title: give
    // it one first), so `open` leaves it out.
    assert_eq!(s.set_title(nodes[0], "t").frame_type, FrameType::Ack);
    assert_eq!(s.action(nodes[0], "start").frame_type, FrameType::Ack);
    let open_state = open(
        &mut s,
        vec![
            (R_INDEX, vec![0]),
            (0x006A, b"task".to_vec()),
            (0x0069, b"open".to_vec()),
        ],
    );
    let (keys, _, _) = rows(&mut s, open_state);
    assert!(
        keys.iter().all(|(n, _)| *n != nodes[0]),
        "the started task is not `open`: {keys:?}"
    );
    assert_eq!(keys.len(), 12);

    // The key-aligned cursor: log and reading on one axis; absent = null.
    let attrs = lattice_wire::tlv::encode_list(&[b"log".to_vec(), b"reading".to_vec()]);
    let shared = match s.read(
        FrameType::CursorOpen,
        tlv(&[
            (R_INDEX, vec![2]),
            (0x0066, b"ordinal".to_vec()),
            (0x0067, attrs),
        ]),
    ) {
        Answer::Ack(t) => t.get_u64(R_CURSOR).expect("a cursor"),
        other => panic!("{}", answer_describe(&other)),
    };
    let pages = s.fetch(shared, None, None).expect("the pages");
    let schema = pages[0].1.schema();
    let names: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["node_id", "k", "log", "log.lsn", "reading", "reading.lsn"],
        "the caller's column order, each attribute's lsn after it (SPEC-02 §12.55)"
    );
    assert_eq!(
        schema.metadata().get("latticedb.kind").map(String::as_str),
        Some("aligned")
    );
    assert_eq!(
        schema
            .metadata()
            .get("latticedb.key_type")
            .map(String::as_str),
        Some("ordinal")
    );
    let mut aligned = Vec::new();
    let mut lsns = Vec::new();
    for (_, batch) in &pages {
        let ns = batch.column(0).as_primitive::<UInt32Type>();
        let ks = batch.column(1).as_primitive::<UInt64Type>();
        let log = batch.column(2).as_primitive::<Int64Type>();
        let log_lsn = batch.column(3).as_primitive::<UInt64Type>();
        let reading = batch.column(4).as_primitive::<Float64Type>();
        let reading_lsn = batch.column(5).as_primitive::<UInt64Type>();
        for i in 0..batch.num_rows() {
            aligned.push((
                ns.value(i),
                ks.value(i),
                (!log.is_null(i)).then(|| log.value(i)),
                (!reading.is_null(i)).then(|| reading.value(i)),
            ));
            // An LSN exactly where a cell is, null exactly where none is.
            for (cell, lsn, attr) in [
                (log.is_null(i), log_lsn.is_null(i), "log"),
                (reading.is_null(i), reading_lsn.is_null(i), "reading"),
            ] {
                assert_eq!(cell, lsn, "`{attr}` and its lsn are absent together");
                if !lsn {
                    lsns.push((
                        attr,
                        ns.value(i),
                        ks.value(i),
                        if attr == "log" {
                            log_lsn.value(i)
                        } else {
                            reading_lsn.value(i)
                        },
                    ));
                }
            }
        }
    }
    assert_eq!(
        aligned,
        vec![
            (nodes[0], 0, Some(0), None),
            (nodes[0], 1, Some(1), Some(1.5)),
            (nodes[0], 2, Some(2), Some(2.5)),
            (nodes[0], 3, Some(3), None),
            (nodes[0], 4, Some(4), None),
            (nodes[0], 5, Some(5), None),
            (nodes[1], 0, Some(100), Some(0.5)),
            (nodes[1], 1, Some(101), None),
            (nodes[1], 2, Some(102), None),
            (nodes[1], 3, Some(103), None),
            (nodes[1], 4, Some(104), None),
            (nodes[1], 5, Some(105), None),
            (nodes[2], 0, Some(200), None),
            (nodes[2], 1, Some(201), None),
            (nodes[2], 2, Some(202), None),
            (nodes[2], 3, Some(203), None),
            (nodes[2], 4, Some(204), None),
            (nodes[2], 5, Some(205), None),
        ],
        "one ascending (node, k) sequence, absent = null"
    );
    s.bye();
    let mut kernel = handle.shutdown().expect("kernel back");
    // Each cell's LSN is the kernel's own, cell for cell.
    let cursor = match kernel.read(
        0,
        &ReadOp::SharedCursorOpen {
            key_type: key("ordinal"),
            attrs: Some(vec![key("log"), key("reading")]),
            scope: lattice_tx::read::KeyScope::KeyType,
            filter: lattice_tx::read::AlignedFilter {
                k: None,
                values: BTreeMap::new(),
            },
        },
    ) {
        Ok(ReadReply::Cursor(cursor)) => cursor,
        other => panic!("the kernel's cursor: {other:?}"),
    };
    let mut wanted = Vec::new();
    loop {
        match kernel.read(
            0,
            &ReadOp::CursorFetch {
                cursor,
                budget: lattice_tx::read::Budget {
                    rows: 1_000,
                    bytes: 1 << 30,
                },
            },
        ) {
            Ok(ReadReply::AlignedBatch(page)) => {
                for row in page.rows {
                    for (index, cell) in row.cells.iter().enumerate() {
                        if let Some(cell) = cell {
                            wanted.push((
                                if index == 0 { "log" } else { "reading" },
                                row.node,
                                row.k,
                                cell.lsn,
                            ));
                        }
                    }
                }
                if !page.remaining {
                    break;
                }
            }
            other => panic!("the kernel's page: {other:?}"),
        }
    }
    assert_eq!(
        lsns, wanted,
        "the LSN that wrote each cell is the kernel's own"
    );
}

/// SPEC-02 §12.55 (DEC-45): a snapshot's frame carries five streams. The
/// two long ones say what the kernel's own view holds — `cell_lsns`: one
/// row per scalar cell with the LSN that wrote it, in the scalars batch's
/// row order; `vector_spans`: every vector a node holds cells of, with how
/// many cells and on which keys, a vector with no cell at `k = 0` among
/// them (T-521, F1). The nodes batch carries each node's row epoch, the
/// edges batch the registry's number of the kind.
#[test]
fn a_snapshots_long_batches_say_what_the_kernel_holds() {
    let fx = database("dec-45-snapshot");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &Tune::default(), 1);
    let project = node_of(&s.create("project", None));
    assert_eq!(s.set_title(project, "P").frame_type, FrameType::Ack);
    let first = node_of(&s.create("task", Some(project)));
    let second = node_of(&s.create("task", Some(project)));
    assert_eq!(s.set_title(second, "b").frame_type, FrameType::Ack);
    // `first` holds cells of `log`, none at k = 0.
    append_cells(&mut s, first, "log", 5, 3, 3);
    append_cells(&mut s, second, "log", 0, 2, 2);
    // A vector attribute no node holds a cell of at `k = 0`: it is in no
    // scalar cell, and its span is listed all the same.
    let mut map = tlv(&[(w::NODE, u32le(second)), (w::ATTR, b"reading".to_vec())]);
    let cells: Vec<Vec<u8>> = [3.5f64, 4.5]
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            entry(&[
                (w::K, u64le(3 + i as u64)),
                (w::VALUE, inline(&Value::F64(value))),
            ])
        })
        .collect();
    map.put(COL_CELLS, lattice_wire::tlv::encode_list(&cells));
    let reply = s.request(FrameType::CellsAppend, map);
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));

    let (epoch, batches) = snapshot(&mut s);
    assert_eq!(batches.len(), 5, "five streams, one batch each");
    assert_eq!(batches[0].num_rows(), 3, "the project and its two tasks");
    let edges_schema = batches[1].schema();
    assert_eq!(
        edges_schema.fields().len(),
        6,
        "the edges carry the kind's number too"
    );
    let cell_lsns: Vec<(u32, String, u64)> = (0..batches[3].num_rows())
        .map(|i| {
            (
                batches[3].column(0).as_primitive::<UInt32Type>().value(i),
                batches[3].column(1).as_string::<i32>().value(i).to_string(),
                batches[3].column(2).as_primitive::<UInt64Type>().value(i),
            )
        })
        .collect();
    // The scalars batch's row order: the project, the first task (nothing
    // at k = 0), the second — its attributes by key.
    assert_eq!(
        cell_lsns
            .iter()
            .map(|(node, attr, _)| (*node, attr.as_str()))
            .collect::<Vec<_>>(),
        vec![(project, "title"), (second, "log"), (second, "title")]
    );
    // Each LSN is the unit that wrote its cell: the second task's title and
    // its cells were written by different commands, so they carry different
    // LSNs — and every one is a committed unit's.
    let lsn_of = |node: u32, attr: &str| -> u64 {
        cell_lsns
            .iter()
            .find(|(n, a, _)| *n == node && a == attr)
            .expect("the cell")
            .2
    };
    assert_ne!(
        lsn_of(second, "log"),
        lsn_of(second, "title"),
        "different commands, different units"
    );
    assert!(
        cell_lsns
            .iter()
            .all(|(_, _, lsn)| *lsn > 0 && *lsn <= epoch),
        "{cell_lsns:?}"
    );
    let spans: Vec<(u32, String, u64, u64, u64)> = (0..batches[4].num_rows())
        .map(|i| {
            (
                batches[4].column(0).as_primitive::<UInt32Type>().value(i),
                batches[4].column(1).as_string::<i32>().value(i).to_string(),
                batches[4].column(2).as_primitive::<UInt64Type>().value(i),
                batches[4].column(3).as_primitive::<UInt64Type>().value(i),
                batches[4].column(4).as_primitive::<UInt64Type>().value(i),
            )
        })
        .collect();
    assert_eq!(
        spans,
        vec![
            (first, "log".to_string(), 3, 5, 7),
            (second, "log".to_string(), 2, 0, 1),
            (second, "reading".to_string(), 2, 3, 4)
        ],
        "every vector a node holds cells of, by node then by attribute — \
         `reading`, which no node holds at k = 0, among them"
    );
    assert!(
        cell_lsns.iter().all(|(_, attr, _)| attr != "reading"),
        "no scalar cell of `reading` anywhere: {cell_lsns:?}"
    );
    let epochs: Vec<u64> = (0..batches[0].num_rows())
        .map(|i| batches[0].column(5).as_primitive::<UInt64Type>().value(i))
        .collect();
    assert!(epochs.iter().all(|e| *e > 0 && *e <= epoch), "{epochs:?}");
    s.bye();

    // The kernel's own view at that epoch: every scalar cell once with its
    // LSN, every vector once with its span, each node's row epoch.
    let mut kernel = handle.shutdown().expect("kernel back");
    let ReadReply::Snapshot(view) = kernel
        .read_as(
            0,
            &subject(),
            &ReadOp::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: Some(epoch),
            },
        )
        .expect("the view at the epoch")
    else {
        panic!("SNAPSHOT answers a view")
    };
    let mut wanted: Vec<(u32, String, u64)> = view
        .scalars
        .iter()
        .map(|cell| {
            (
                cell.node,
                view.attributes[&cell.attr].0.as_str().to_string(),
                cell.lsn,
            )
        })
        .collect();
    wanted.sort();
    let mut got = cell_lsns.clone();
    got.sort();
    assert_eq!(got, wanted, "cell for cell, the LSN that wrote it");
    let mut wanted: Vec<(u32, String, u64, u64, u64)> = view
        .vectors
        .iter()
        .map(|((node, attr), span)| {
            (
                *node,
                view.vector_attrs[attr].as_str().to_string(),
                span.count,
                span.first_k,
                span.last_k,
            )
        })
        .collect();
    wanted.sort();
    assert_eq!(spans, wanted, "vector for vector, its span");
    let wanted: Vec<u64> = view.nodes.iter().map(|node| node.epoch).collect();
    assert_eq!(epochs, wanted, "each node's row epoch is the kernel's own");
    assert_eq!(
        &lattice_wire::arrow::snapshot_batches(&view).expect("batches")[..],
        &batches[..],
        "the frame is exactly the state of that epoch, five batches of it"
    );
}

// -- SCHEMA_READ -----------------------------------------------------------------

// -- WPT-8.4: blockers ------------------------------------------------------------

fn blockers(s: &mut Session, node: u32) -> Vec<(String, Option<String>, String)> {
    match s.read(FrameType::Blockers, tlv(&[(R_NODE, u32le(node))])) {
        Answer::Ack(t) => entries_of(&t, X_ENTRY)
            .into_iter()
            .map(|e| {
                (
                    e.get_str(X_KIND).expect("a kind").to_string(),
                    e.get_str(X_TRANSITION).map(str::to_string),
                    e.get_str(X_DETAIL).expect("a detail").to_string(),
                )
            })
            .collect(),
        other => panic!("BLOCKERS: {}", answer_describe(&other)),
    }
}

/// WPT-8.4: a node held back by a pending GUARD, an active INHIBIT and an
/// unmet requirement rule. BLOCKERS names all three precisely — the guard
/// its transition, its sigma and its source; the inhibition its source; the
/// rule by key — and as each is removed its entry leaves, until the list is
/// empty. (The GUARD edge is made through the library: its parameters do
/// not cross the wire yet — BACKLOG ED-57.)
#[test]
fn wpt_8_4_blockers_name_guard_inhibition_and_unmet_rule_then_empty() {
    let fx = database("wpt-8-4");
    let (mut kernel, _) = Kernel::open(&fx.dir, fx.options.clone()).expect("open");
    let project = create(&mut kernel, "project", None);
    let tasks: Vec<u32> = (0..4)
        .map(|_| create(&mut kernel, "task", Some(project)))
        .collect();
    let [target, guard_source, inhibitor, ready] = [tasks[0], tasks[1], tasks[2], tasks[3]];
    for node in [target, guard_source, inhibitor, ready] {
        set(&mut kernel, node, "title", Value::str("t").expect("string"));
    }
    // The fourth task never starts: titled, it sits in `open` with its
    // action ready, and nothing holds it back.
    for node in [target, guard_source, inhibitor] {
        act(&mut kernel, node, "start");
    }
    link(
        &mut kernel,
        guard_source,
        target,
        4,
        Some(GuardParams::new(key("failed"), key("auto_done"))),
    );
    link(&mut kernel, inhibitor, target, 5, None);
    kernel.close().expect("close");

    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let list = blockers(&mut s, target);
    let kinds: Vec<&str> = list.iter().map(|(k, _, _)| k.as_str()).collect();
    for kind in ["unmet_rule", "pending_guard", "inhibited"] {
        assert!(kinds.contains(&kind), "{kind}: {list:?}");
    }
    assert!(
        list.iter().any(|(k, _, d)| k == "pending_guard"
            && d.contains("auto_done")
            && d.contains("failed")
            && d.contains(&format!("source {}", guard_source))),
        "the guard names its transition, its sigma and its source: {list:?}"
    );
    assert!(
        list.iter()
            .any(|(k, _, d)| k == "inhibited" && d.contains(&format!("source {}", inhibitor))),
        "{list:?}"
    );
    assert!(
        list.iter()
            .any(|(k, _, d)| k == "unmet_rule" && d.contains("amount_gte_10")),
        "{list:?}"
    );
    assert!(
        list.iter().any(|(_, t, _)| t
            .as_deref()
            .is_some_and(|t| t == "start" || t == "complete")),
        "a blocker names its transition: {list:?}"
    );
    let ready_list = blockers(&mut s, ready);
    assert!(
        ready_list.is_empty(),
        "a node nothing holds back has no blockers: {ready_list:?}"
    );

    // The rules met: the unmet rule leaves.
    assert_eq!(
        set_scalar(&mut s, target, "amount", &Value::I64(20)).frame_type,
        FrameType::Ack
    );
    assert_eq!(
        set_scalar(
            &mut s,
            target,
            "owner",
            &Value::NodeRef(lattice_core::ids::NodeId(project)),
        )
        .frame_type,
        FrameType::Ack
    );
    let list = blockers(&mut s, target);
    assert!(!list.iter().any(|(k, _, _)| k == "unmet_rule"), "{list:?}");
    assert!(list.iter().any(|(k, _, _)| k == "pending_guard"));
    assert!(list.iter().any(|(k, _, _)| k == "inhibited"));
    // The guard unlinked: its entry leaves; the inhibition stays.
    let (_, batches) = snapshot(&mut s);
    let edges = &batches[1];
    let guard_edge = (0..edges.num_rows())
        .find(|i| {
            edges.column(1).as_primitive::<UInt32Type>().value(*i) == guard_source
                && edges.column(3).as_string::<i32>().value(*i) == "GUARD"
        })
        .expect("the guard edge is in the snapshot");
    let edge = edges
        .column(0)
        .as_primitive::<UInt64Type>()
        .value(guard_edge);
    let reply = s.request(FrameType::Unlink, tlv(&[(w::EDGE_ID, u64le(edge))]));
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    let list = blockers(&mut s, target);
    assert!(
        !list.iter().any(|(k, _, _)| k == "pending_guard"),
        "{list:?}"
    );
    assert!(list.iter().any(|(k, _, _)| k == "inhibited"), "{list:?}");
    // The inhibitor succeeds: the inhibition ends, and nothing holds.
    assert_eq!(
        set_scalar(&mut s, inhibitor, "amount", &Value::I64(20)).frame_type,
        FrameType::Ack
    );
    assert_eq!(s.action(inhibitor, "complete").frame_type, FrameType::Ack);
    assert!(blockers(&mut s, target).is_empty(), "the list empties");
    s.bye();
    handle.shutdown().expect("kernel back");
}

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<u32>) -> u32 {
    match kernel.execute(
        0,
        &subject(),
        &Command::CreateNode {
            graph: key("pm"),
            node_type: key(node_type),
            parent: parent.map(lattice_core::ids::NodeId),
            attrs: Vec::new(),
        },
    ) {
        Ok(Reply::Created(node)) => node.0,
        other => panic!("create: {other:?}"),
    }
}

fn set(kernel: &mut Kernel, node: u32, attr: &str, value: Value) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: lattice_core::ids::NodeId(node),
                attr: key(attr),
                value,
            },
        )
        .expect("set");
}

fn act(kernel: &mut Kernel, node: u32, transition: &str) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::Action {
                node: lattice_core::ids::NodeId(node),
                transition: key(transition),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect("act");
}

fn link(kernel: &mut Kernel, src: u32, dst: u32, kind: u8, guard: Option<GuardParams>) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: lattice_core::ids::NodeId(src),
                dst: lattice_core::ids::NodeId(dst),
                kind,
                aux: 0,
                guard,
            },
        )
        .expect("link");
}

// -- WPT-6.1, WPT-5.5: the window and the cancel ------------------------------------

/// A column of `cells` on one task, written by a session of its own.
fn a_column(fx: &Fixture, tune: &Tune, cells: u64) -> u32 {
    let mut writer = Session::connect_unnumbered(fx, tune);
    let (_, nodes) = tasks(&mut writer, 1);
    append_cells(&mut writer, nodes[0], "log", 0, cells, 500);
    writer.bye();
    nodes[0]
}

/// A reader that renews nothing by itself, with a cursor whose window it
/// will hold to exactly two frames.
fn pinned_reader(fx: &Fixture, tune: &Tune, id: u64) -> (Session, u64) {
    let mut s = arrow_session(fx, tune, id);
    s.set_auto_renew(false);
    // The ACK of CURSOR_OPEN spent one of the two frames READY granted.
    let (cursor, _) = s.open_column("log", None);
    s.renew_credit(1);
    (s, cursor)
}

impl Session {
    /// Renew exactly `frames` frames of credit (and a megabyte).
    fn renew_credit(&mut self, frames: u32) {
        self.conn().send(
            FrameType::WindowUpdate,
            &tlv(&[
                (REQUEST_ID, u64le(0)),
                (CREDIT, frames.to_le_bytes().to_vec()),
                (CREDIT_BYTES, u64le(1 << 20)),
            ]),
        );
    }

    /// The next frame, if one comes within `within`.
    fn within(&mut self, within: std::time::Duration) -> Option<Frame> {
        self.conn().recv_within(within)
    }
}

/// The `(node, k)` keys of a page, and its `more` and `remaining` flags.
fn keys_of(frame: &Frame) -> (Vec<(u32, u64)>, bool, bool) {
    let (header, batches) = arrow_of(frame);
    let (keys, _) = page_of(&batches[0][0]);
    (keys, flag(&header, A_MORE), flag(&header, A_REMAINING))
}

/// WPT-6.1: a two-frame window against a six-thousand-cell cursor. Exactly
/// two frames are in flight until a renewal, one more a renewal — nothing
/// is buffered beyond the window, so the third frame comes only when credit
/// does — and the column arrives whole and in order.
#[test]
fn wpt_6_1_the_server_sends_exactly_what_the_window_allows_until_renewal() {
    let fx = database("wpt-6-1");
    let mut tune = Tune {
        credit_frames: 2,
        cursor_window_rows: 100_000,
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 22;
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let task = a_column(&fx, &tune, 6_000);
    let (mut s, cursor) = pinned_reader(&fx, &tune, 2);
    let id = s.send(FrameType::CursorFetch, tlv(&[(R_CURSOR, u64le(cursor))]));
    let quiet = std::time::Duration::from_millis(400);
    let mut keys = Vec::new();
    for _ in 0..2 {
        let f = s.within(quiet).expect("a frame the window allows");
        assert_eq!(f.frame_type, FrameType::DataArrow);
        let (page, more, remaining) = keys_of(&f);
        assert!(more && remaining, "the fetch goes on behind the window");
        keys.extend(page);
    }
    assert!(
        s.within(quiet).is_none(),
        "exactly two frames in flight: the third waits for credit"
    );
    for _ in 0..2 {
        s.renew_credit(1);
        let f = s.within(quiet).expect("one frame a renewal");
        let (page, _, _) = keys_of(&f);
        keys.extend(page);
        assert!(s.within(quiet).is_none(), "and nothing past the renewal");
    }
    // Credit for the rest: the column comes whole and in order.
    s.renew_credit(64);
    s.renew_credit(16);
    loop {
        let f = s.conn().recv().expect("a frame");
        assert_eq!(f.frame_type, FrameType::DataArrow, "{}", describe(&f));
        let (page, more, _) = keys_of(&f);
        keys.extend(page);
        if !more {
            break;
        }
        if keys.len() % 4 == 0 {
            s.renew_credit(8);
        }
    }
    let expected: Vec<(u32, u64)> = (0..6_000u64).map(|k| (task, k)).collect();
    assert_eq!(keys, expected, "whole, in order, nothing twice");
    assert_eq!(id, id);
    s.bye();
    handle.shutdown().expect("kernel back");
}

/// WPT-5.5: a long fetch stalls on its window; a CANCEL from a second
/// connection — the session's id, its secret, the request it names — ends
/// it, and the target is answered `CANCELLED` at once. What already left
/// stays sent, the cursor continues from there, the server is healthy; a
/// wrong secret is ignored, never answered.
#[test]
fn wpt_5_5_a_cancel_from_another_connection_ends_a_long_fetch() {
    let fx = database("wpt-5-5");
    let mut tune = Tune {
        credit_frames: 2,
        cursor_window_rows: 100_000,
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 22;
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let task = a_column(&fx, &tune, 6_000);
    let (mut s, cursor) = pinned_reader(&fx, &tune, 2);
    let target = s.send(FrameType::CursorFetch, tlv(&[(R_CURSOR, u64le(cursor))]));
    let quiet = std::time::Duration::from_millis(400);
    let mut sent = Vec::new();
    for _ in 0..2 {
        let f = s.within(quiet).expect("a frame the window allows");
        let (page, _, _) = keys_of(&f);
        sent.extend(page);
    }
    assert!(s.within(quiet).is_none(), "the fetch waits on its window");
    assert_eq!(sent.len(), 2 * 1083);

    // The control connection.
    let mut control = Conn::uds(&fx.sock);
    let cancel = tlv(&[
        (REQUEST_ID, u64le(1)),
        (SESSION_ID, u64le(s.session_id())),
        (SESSION_SECRET, s.secret().to_vec()),
        (TARGET_REQUEST, u64le(target)),
    ]);
    let started = Instant::now();
    control.send(FrameType::Cancel, &cancel);
    let answer = control
        .recv_within(Duration::from_secs(2))
        .expect("the CANCEL is acknowledged");
    assert_eq!(answer.frame_type, FrameType::Ack, "{}", describe(&answer));
    let answer = s
        .within(Duration::from_secs(2))
        .expect("the fetch is answered");
    let elapsed = started.elapsed();
    let (code, _, _) = error_of(&answer);
    assert_eq!(code, codes::CANCELLED);
    assert_eq!(
        decode(&answer).get_u64(REQUEST_ID),
        Some(target),
        "the target request is what is answered"
    );
    assert!(
        elapsed <= Duration::from_millis(100),
        "at the next safe point: {elapsed:?}"
    );
    assert!(
        s.within(quiet).is_none(),
        "nothing more of the fetch leaves"
    );

    // Healthy: the session answers, and the cursor continues from what was
    // sent — the committed prefix stays.
    s.renew_credit(64);
    let pong = s.ping();
    assert_eq!(pong.frame_type, FrameType::Pong, "{}", describe(&pong));
    s.set_credit(64, 8);
    let pages = s.fetch(cursor, None, None).expect("the rest of the column");
    let mut rest = Vec::new();
    for (_, batch) in &pages {
        rest.extend(page_of(batch).0);
    }
    let expected: Vec<(u32, u64)> = (0..6_000u64).map(|k| (task, k)).collect();
    let mut all = sent.clone();
    all.extend(rest);
    assert_eq!(
        all, expected,
        "what left, then the rest: the whole column, nothing twice"
    );

    // A CANCEL on the fetch's own connection ends a stalled fetch the same
    // way: the target is answered first, then the CANCEL itself.
    let (mut own, cursor) = pinned_reader(&fx, &tune, 3);
    let target = own.send(FrameType::CursorFetch, tlv(&[(R_CURSOR, u64le(cursor))]));
    for _ in 0..2 {
        assert!(own.within(quiet).is_some(), "two frames, then the window");
    }
    assert!(own.within(quiet).is_none());
    let cancel_id = own.send(
        FrameType::Cancel,
        tlv(&[
            (SESSION_SECRET, own.secret().to_vec()),
            (TARGET_REQUEST, u64le(target)),
        ]),
    );
    let answer = own
        .within(Duration::from_secs(2))
        .expect("the fetch is answered");
    let (code, _, _) = error_of(&answer);
    assert_eq!(code, codes::CANCELLED);
    assert_eq!(decode(&answer).get_u64(REQUEST_ID), Some(target));
    // The CANCEL's own ACK is data: it waits for credit like any reply.
    own.renew_credit(4);
    let ack = own
        .within(Duration::from_secs(2))
        .expect("the CANCEL is acknowledged");
    assert_eq!(ack.frame_type, FrameType::Ack, "{}", describe(&ack));
    assert_eq!(decode(&ack).get_u64(REQUEST_ID), Some(cancel_id));
    assert!(own.within(quiet).is_none(), "nothing more of it leaves");
    own.bye();

    // Another session's secret: ignored and logged, never answered — and
    // the session it named is untouched.
    s.renew_credit(64);
    let mut stranger = Conn::uds(&fx.sock);
    let cancel = tlv(&[
        (REQUEST_ID, u64le(1)),
        (SESSION_ID, u64le(s.session_id())),
        (SESSION_SECRET, vec![0u8; 32]),
        (TARGET_REQUEST, u64le(99)),
    ]);
    stranger.send(FrameType::Cancel, &cancel);
    assert!(
        stranger.closes_within(Duration::from_secs(2)),
        "nothing is answered; the control connection closes"
    );
    let pong = s.ping();
    assert_eq!(pong.frame_type, FrameType::Pong, "the session goes on");
    s.bye();
    handle.shutdown().expect("kernel back");
}

// -- the §6 notice ----------------------------------------------------------------

fn subscribe(s: &mut Session) -> u64 {
    match s.read(FrameType::WatchSub, TlvMap::new()) {
        Answer::Ack(t) => t.get_u64(WATCH_ID).expect("a watch id"),
        other => panic!("WATCH_SUB: {}", answer_describe(&other)),
    }
}

/// WPT-6.2's notice (§6, §12.21, §12.32): a subscriber whose window is full
/// is told its watch paused — a NOTICE, control, so it arrives without
/// credit — and told when delivery resumes on renewal; the events
/// themselves wait in order, none lost.
#[test]
fn a_stalled_subscriber_is_told_it_paused_and_when_it_resumes() {
    let fx = database("notice");
    let mut tune = Tune {
        // The window holds five frames: WATCH_SUB's ACK, then four events.
        credit_frames: 5,
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 20;
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = Session::connect_uds(&fx, &tune, 1);
    let watch = subscribe(&mut s);
    let mut writer = Session::connect_unnumbered(&fx, &tune);
    let (_project, nodes) = tasks(&mut writer, 1);
    for i in 0..6 {
        let reply = writer.set_title(nodes[0], &format!("v{i}"));
        assert_eq!(reply.frame_type, FrameType::Ack);
    }
    // Units are delivered whole: the first unit's three events fill the
    // window's frames; the next unit cannot fit, and the watch stalls.
    let (events, notices) = raw_frames(s.conn());
    let epochs = |events: &[TlvMap]| -> Vec<u64> {
        events
            .iter()
            .map(|e| e.get_u64(0x0075).expect("an epoch"))
            .collect()
    };
    assert_eq!(events.len(), 3, "the first unit, whole");
    assert_eq!(
        notices,
        vec![(watch, 1)],
        "WATCH_PAUSED, once, without credit"
    );
    assert_eq!(
        s.within(Duration::from_millis(200)),
        None,
        "nothing else leaves: the next unit waits for credit"
    );
    let mut all = events;
    // Credit: the rest arrives — the resumption notice first.
    s.renew_credit(64);
    let first = s.conn().recv().expect("a frame");
    assert_eq!(first.frame_type, FrameType::Notice);
    assert_eq!(notice_of(&first), (watch, 2), "WATCH_RESUMED");
    let (events, notices) = raw_frames(s.conn());
    assert_eq!(notices, Vec::<(u64, u16)>::new(), "told once");
    all.extend(events);
    // Every event of the eight units, in epoch order, none lost: the epochs
    // run from the first commit after the subscribe to the last, with no
    // unit missing.
    assert!(all.len() >= 8, "{} events", all.len());
    let epochs = epochs(&all);
    assert!(
        epochs.windows(2).all(|w| w[0] <= w[1]),
        "epoch-ordered, a unit's events together: {epochs:?}"
    );
    // The epochs are the units' LSNs: eight of them, each once.
    let units: std::collections::BTreeSet<u64> = epochs.iter().copied().collect();
    assert_eq!(
        units.len(),
        8,
        "eight units from the subscribe on: {units:?}"
    );
    assert!(
        epochs.windows(2).all(|w| w[0] <= w[1]),
        "a unit's events together, units in order: {epochs:?}"
    );
    s.bye();
    writer.bye();
    handle.shutdown().expect("kernel back");
}

// -- refusals and authorization ---------------------------------------------------

/// The read refusals are the registry's, and each names what is wrong
/// (§12.11, §12.13): a budget is never clamped, an unknown or expired or
/// foreign cursor is `NOT_FOUND`, an `order` is `INVALID_KEY`, a snapshot
/// past the frame clamp is `LIMIT_EXCEEDED` with the way out — and a
/// session's cursors go with it.
#[test]
fn read_refusals_are_the_registrys_and_cursors_belong_to_their_session() {
    // The kernel's clock is the fixture's: here the one the test moves.
    let tune = Tune {
        clock: test_clock(),
        ..Tune::default()
    };
    let fx = database_with("read-refusals", options_with(Arc::clone(&tune.clock)));
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = arrow_session(&fx, &tune, 1);
    let mut b = arrow_session(&fx, &tune, 2);
    let (_, nodes) = tasks(&mut a, 1);
    append_cells(&mut a, nodes[0], "log", 0, 600, 500);
    let refused = |answer: Answer| -> (u16, String, String) {
        match answer {
            Answer::Refused(f) => error_of(&f),
            other => panic!("refused: {}", answer_describe(&other)),
        }
    };

    let (code, hint, _) = refused(a.read(
        FrameType::CursorOpen,
        tlv(&[(R_ATTR, b"log".to_vec()), (0x006D, b"asc".to_vec())]),
    ));
    assert_eq!(
        (code, hint.as_str()),
        (codes::INVALID_KEY, "only ascending exists in v1")
    );

    let (cursor, window) = a.open_column("log", None);
    let (code, hint, detail) = refused(Answer::Refused(
        a.fetch(cursor, Some(window.0 + 1), None)
            .expect_err("above the window"),
    ));
    assert_eq!((code, hint.as_str()), (codes::LIMIT_EXCEEDED, "budget"));
    assert!(
        detail.contains(&format!("{} rows", window.0)),
        "the window is named, never clamped: {detail}"
    );
    let (code, _, detail) = refused(Answer::Refused(
        a.fetch(cursor, None, Some(window.1 + 1))
            .expect_err("above the window's bytes"),
    ));
    assert_eq!(code, codes::LIMIT_EXCEEDED);
    assert!(detail.contains(&format!("{} bytes", window.1)), "{detail}");

    let (code, hint, _) = refused(Answer::Refused(
        a.fetch(9_999, None, None).expect_err("no such cursor"),
    ));
    assert_eq!(code, codes::NOT_FOUND);
    assert!(hint.contains("cursor"), "{hint}");
    let (code, _, _) = refused(Answer::Refused(
        b.fetch(cursor, None, None)
            .expect_err("another session's cursor"),
    ));
    assert_eq!(
        code,
        codes::NOT_FOUND,
        "a cursor belongs to the session that opened it"
    );

    // Idle past the TTL: `NOT_FOUND`, and the hint says why.
    tune.clock
        .fetch_add(61_000_000, std::sync::atomic::Ordering::SeqCst);
    let (code, hint, detail) = refused(Answer::Refused(
        a.fetch(cursor, None, None).expect_err("idle-expired"),
    ));
    assert_eq!(code, codes::NOT_FOUND);
    assert!(
        format!("{hint} {detail}").contains("expire"),
        "{hint} / {detail}"
    );
    // The clock came back: nothing else is disturbed.
    let (cursor, _) = a.open_column("log", None);
    a.bye();
    let mut c = arrow_session(&fx, &tune, 3);
    let (code, _, _) = refused(Answer::Refused(
        c.fetch(cursor, None, None)
            .expect_err("the session is gone"),
    ));
    assert_eq!(code, codes::NOT_FOUND, "a session's cursors go with it");
    b.bye();
    c.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert!(kernel.open_cursors().is_empty(), "nothing is left behind");

    // Over the clamp: named, with the way out; and the schema plane, by name.
    let fx = database("read-refusals-clamp");
    let mut tune = Tune {
        max_frame: 2048,
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 20;
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    tasks(&mut s, 60);
    let (code, hint, detail) = refused(s.read(FrameType::Snapshot, TlvMap::new()));
    assert_eq!(
        (code, hint.as_str()),
        (codes::LIMIT_EXCEEDED, "this snapshot")
    );
    assert!(
        detail.contains("2048") && detail.contains("subtree"),
        "{detail}"
    );
    let (code, _, detail) = refused(a_read_undeclared(&mut s));
    assert_eq!(code, codes::SCHEMA, "an undeclared attribute: {detail}");
    s.bye();
    handle.shutdown().expect("kernel back");
}

fn a_read_undeclared(s: &mut Session) -> Answer {
    s.read(FrameType::CursorOpen, tlv(&[(R_ATTR, b"nope".to_vec())]))
}

/// §12.18 over the wire: naming a node no grant covers — `NODE_READ`,
/// `BLOCKERS`, `HISTORY`, a watch on it — is `FORBIDDEN`, naming the node
/// and the scope; cursors, snapshots and watches are filtered to what the
/// subject may read, and may be empty.
#[test]
fn an_uncovered_node_is_forbidden_by_name_and_reads_are_filtered() {
    let fx = database("read-authz");
    let (mut kernel, _) = Kernel::open(&fx.dir, fx.options.clone()).expect("open");
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![SchemaOp::CreateGraph(GraphSchema {
                    key: key("hr"),
                    display_name: "HR".into(),
                    created_at_us: 0,
                })],
            },
        )
        .expect("a second graph");
    kernel.close().expect("close");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a"), ("bob", "b")], TlsState::Any),
        false,
    );
    let mut alice = scram_arrow(&fx, "alice", "a", 1);
    let (_, pm_nodes) = tasks(&mut alice, 2);
    let hr_map = tlv(&[
        (w::GRAPH, b"hr".to_vec()),
        (w::TYPE_KEY, b"project".to_vec()),
    ]);
    let hr_node = node_of(&alice.request(FrameType::CreateNode, hr_map));
    assert_eq!(
        alice.set_title(hr_node, "people").frame_type,
        FrameType::Ack
    );
    let grant = tlv(&[
        (w::GRANT_ROLE, b"reader".to_vec()),
        (w::GRANT_SUBJECT, b"bob".to_vec()),
        (w::GRANT_TARGET, b"graph:hr".to_vec()),
    ]);
    assert_eq!(
        alice.request(FrameType::Grant, grant).frame_type,
        FrameType::Ack
    );
    let mut bob = scram_arrow(&fx, "bob", "b", 2);

    for (ft, map) in [
        (FrameType::NodeRead, tlv(&[(R_NODE, u32le(pm_nodes[0]))])),
        (FrameType::Blockers, tlv(&[(R_NODE, u32le(pm_nodes[0]))])),
        (FrameType::History, tlv(&[(R_NODE, u32le(pm_nodes[0]))])),
        (FrameType::WatchSub, tlv(&[(0x0072, u32le(pm_nodes[0]))])),
    ] {
        let (code, hint, detail) = match bob.read(ft, map) {
            Answer::Refused(f) => error_of(&f),
            other => panic!("{ft:?}: {}", answer_describe(&other)),
        };
        assert_eq!(code, codes::FORBIDDEN, "{ft:?}");
        assert!(
            format!("{hint} {detail}").contains("read_subtree"),
            "{ft:?} names the scope: {hint} / {detail}"
        );
        assert!(
            format!("{hint} {detail}").contains(&pm_nodes[0].to_string()),
            "{ft:?} names the node: {hint} / {detail}"
        );
    }
    // Filtered: bob's snapshot holds the one node he may read, and a cursor
    // over every node's title has that node's cell alone.
    let (_, batches) = snapshot(&mut bob);
    assert_eq!(batches[0].num_rows(), 1, "the hr node only");
    assert_eq!(
        batches[0].column(0).as_primitive::<UInt32Type>().value(0),
        hr_node
    );
    assert_eq!(
        batches[2]
            .column_by_name("title")
            .expect("title")
            .as_string::<i32>()
            .value(0),
        "people"
    );
    let (cursor, _) = bob.open_column("title", None);
    let pages = bob.fetch(cursor, None, None).expect("the pages");
    let rows: Vec<(u32, String)> = pages
        .iter()
        .flat_map(|(_, b)| {
            (0..b.num_rows()).map(move |i| {
                (
                    b.column(0).as_primitive::<UInt32Type>().value(i),
                    b.column(2).as_string::<i32>().value(i).to_string(),
                )
            })
        })
        .collect();
    assert_eq!(
        rows,
        vec![(hr_node, "people".to_string())],
        "filtered to the covered nodes"
    );
    // Alice's own view is whole.
    let (_, batches) = snapshot(&mut alice);
    assert_eq!(
        batches[0].num_rows(),
        4,
        "a project, two tasks, the hr node"
    );
    alice.bye();
    bob.bye();
    handle.shutdown().expect("kernel back");
}
