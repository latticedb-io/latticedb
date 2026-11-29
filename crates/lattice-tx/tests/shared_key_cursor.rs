//! T-315 acceptance, part 2 — the `shared_key` cursor (SPEC-02 §12.12;
//! `docs/MODEL.md` §5; `docs/SHARDING.md` §8): the key-aligned cursor over
//! the vectors that share a node key — one reader per attribute, merged per
//! node on `k`.
//!
//! - SGT-6.1, aligned form — row-appended cells come back at identical `k`;
//!   an attribute a row omitted is reported absent; a `k_skip` hole has no
//!   row; a second table set continues the node's ONE key axis.
//! - Parity with the single-attribute cursor of T-314 (its one-column case):
//!   same cells, same LSNs, same filters, whatever the page size, in every
//!   layer state (tail only, parts only, parts + tail, reopened).
//! - Several nodes sharing a KeyType — across several graphs — in ONE
//!   `(node_id, k)` sequence.
//! - The cursor equals the engine's cell store; runs are decoded once per
//!   cursor; filters push down to the run directory and the zone maps.
//! - Scopes, column lists, budgets and the refusals.
//! - ED-33 regression: a column shared by nodes in two graphs is read once
//!   per cell — the T-314 reader took the staged runs of EVERY graph.

mod common;

use common::*;
use lattice_core::ids::{AttrId, NodeId};
use lattice_core::value::Value;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{
    AlignedBatch, AlignedFilter, AlignedRow, AlignedSchema, Budget, CellRow, Command, CursorFilter,
    Kernel, KeyScope, Read, ReadReply, Reply, Row, Selector, codes,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

const ANY_BYTES: usize = usize::MAX;
const VECTORS: [&str; 3] = ["log", "reading", "score"];

fn create(
    kernel: &mut Kernel,
    graph: &str,
    node_type: &str,
    parent: Option<u32>,
    attrs: Vec<(&str, Value)>,
) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key(graph),
                node_type: key(node_type),
                parent: parent.map(NodeId),
                attrs: attrs.into_iter().map(|(k, v)| (key(k), v)).collect(),
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn titled(text: &str) -> Vec<(&'static str, Value)> {
    vec![("title", Value::str(text).unwrap())]
}

fn row(cells: Vec<(&str, Value)>) -> Row {
    Row {
        k_skip: 0,
        cells: cells.into_iter().map(|(k, v)| (key(k), v)).collect(),
    }
}

fn append(kernel: &mut Kernel, node: NodeId, set: &str, rows: Vec<Row>) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node,
                set: key(set),
                rows,
            },
        )
        .expect("row append");
}

fn install(kernel: &mut Kernel, two_graphs: bool) {
    let mut ops = schema_ops();
    if two_graphs {
        ops.push(SchemaOp::CreateGraph(
            lattice_schema::entities::GraphSchema {
                key: key("pm2"),
                display_name: "Second graph".into(),
                created_at_us: 0,
            },
        ));
    }
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("install schema");
}

/// A fresh database with the fixture catalog at `dir`, and a project.
fn fresh(dir: &Path, two_graphs: bool) -> (Kernel, NodeId) {
    let mut kernel = Kernel::create(dir, 1, options()).expect("create database");
    install(&mut kernel, two_graphs);
    let project = create(&mut kernel, "pm", "project", None, vec![]);
    (kernel, project)
}

fn attr_id(kernel: &Kernel, attr: &str) -> u16 {
    kernel.state().machine().compiled_ref().attr_ids[&key(attr)].0
}

// -- the shared cursor ----------------------------------------------------------

fn shared_open(
    kernel: &mut Kernel,
    attrs: Option<Vec<&str>>,
    scope: KeyScope,
    filter: AlignedFilter,
) -> u64 {
    let attrs = attrs.map(|list| list.into_iter().map(key).collect());
    match kernel
        .read(
            0,
            &Read::SharedCursorOpen {
                key_type: key("ordinal"),
                attrs,
                scope,
                filter,
            },
        )
        .expect("open the shared cursor")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("expected a cursor id, got {other:?}"),
    }
}

/// Page a shared cursor to the end: its schema, every row, and the batch
/// sizes. Rows are one ascending `(node, k)` sequence — inside every batch
/// and across batches — and one schema names them all.
fn shared_drain(
    kernel: &mut Kernel,
    cursor: u64,
    budget: Budget,
) -> (AlignedSchema, Vec<AlignedRow>, Vec<usize>) {
    let mut rows: Vec<AlignedRow> = Vec::new();
    let mut sizes = Vec::new();
    let mut fingerprints = BTreeSet::new();
    let schema = loop {
        let AlignedBatch {
            schema: batch_schema,
            rows: batch,
            remaining,
        } = match kernel
            .read(0, &Read::CursorFetch { cursor, budget })
            .expect("fetch")
        {
            ReadReply::AlignedBatch(batch) => batch,
            other => panic!("expected an aligned batch, got {other:?}"),
        };
        fingerprints.insert(batch_schema.fingerprint());
        assert_eq!(
            batch_schema.columns.len(),
            batch
                .first()
                .map_or(batch_schema.columns.len(), |r| r.cells.len()),
            "a row carries exactly the schema's columns"
        );
        assert!(
            batch
                .windows(2)
                .all(|w| (w[0].node, w[0].k) < (w[1].node, w[1].k)),
            "ascending inside a batch: {batch:?}"
        );
        if let (Some(last), Some(first)) = (rows.last(), batch.first()) {
            assert!(
                (last.node, last.k) < (first.node, first.k),
                "ascending across batches: {last:?} then {first:?}"
            );
        }
        sizes.push(batch.len());
        rows.extend(batch);
        if !remaining {
            break batch_schema;
        }
    };
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");
    assert_eq!(fingerprints.len(), 1, "one schema across all batches");
    (schema, rows, sizes)
}

fn big() -> Budget {
    Budget {
        rows: 1_000_000,
        bytes: ANY_BYTES,
    }
}

fn shared_rows(
    kernel: &mut Kernel,
    attrs: Option<Vec<&str>>,
    scope: KeyScope,
    filter: AlignedFilter,
) -> (AlignedSchema, Vec<AlignedRow>) {
    let cursor = shared_open(kernel, attrs, scope, filter);
    let (schema, rows, sizes) = shared_drain(kernel, cursor, big());
    assert_eq!(sizes.len(), 1, "an unbounded fetch is one batch");
    (schema, rows)
}

/// A readable row: `node:k log=I64(1) reading=- score=-` (`-` = absent).
fn show(schema: &AlignedSchema, rows: &[AlignedRow]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let cells: Vec<String> = r
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    format!(
                        "{}={}",
                        schema.columns[i].attr,
                        c.as_ref()
                            .map_or_else(|| "-".to_string(), |c| format!("{:?}", c.value))
                    )
                })
                .collect();
            format!("{}:{} {}", r.node, r.k, cells.join(" "))
        })
        .collect()
}

fn columns(schema: &AlignedSchema) -> Vec<String> {
    schema
        .columns
        .iter()
        .map(|c| c.attr.as_str().to_string())
        .collect()
}

/// `(node, k, lsn, value)` of one cell as text.
type Cell = (u32, u64, u64, String);

/// `(node, k, lsn, value)` of every cell a shared cursor returned.
fn cells_of(rows: &[AlignedRow]) -> Vec<Cell> {
    rows.iter()
        .flat_map(|r| {
            r.cells.iter().filter_map(move |c| {
                c.as_ref()
                    .map(|c| (r.node, r.k, c.lsn, format!("{:?}", c.value)))
            })
        })
        .collect()
}

/// `(lsn, value)` as text — one cell of the oracle.
type CellText = (u64, String);
/// One aligned row of the oracle: a cell or an absent place per column.
type EngineRow = Vec<Option<CellText>>;
/// Aligned rows in `(node, k)` order.
type EngineAligned = Vec<(u32, u64, EngineRow)>;

/// What the engine's cell store holds for the attributes, as aligned rows in
/// `(node, k)` order — the oracle: a cursor must return exactly this.
fn engine_aligned(kernel: &Kernel, attrs: &[&str]) -> EngineAligned {
    let machine = kernel.state().machine();
    let alive = |node: u32| kernel.state().arrays().is_alive(NodeId(node));
    let ids: Vec<u16> = attrs.iter().map(|a| attr_id(kernel, a)).collect();
    let mut by_key: BTreeMap<(u32, u64), EngineRow> = BTreeMap::new();
    for ((node, attr, k), cell) in machine.cells() {
        if let Some(col) = ids.iter().position(|a| *a == attr.0)
            && alive(node.0)
        {
            by_key
                .entry((node.0, k.0))
                .or_insert_with(|| vec![None; attrs.len()])[col] =
                Some((cell.lsn.0, format!("{:?}", cell.value)));
        }
    }
    by_key
        .into_iter()
        .map(|((node, k), cells)| (node, k, cells))
        .collect()
}

fn aligned_as_engine(rows: &[AlignedRow]) -> EngineAligned {
    rows.iter()
        .map(|r| {
            (
                r.node,
                r.k,
                r.cells
                    .iter()
                    .map(|c| c.as_ref().map(|c| (c.lsn, format!("{:?}", c.value))))
                    .collect(),
            )
        })
        .collect()
}

/// `(node, k, lsn, value)` of one attribute in the engine store.
fn engine_cells(kernel: &Kernel, attr: &str) -> Vec<Cell> {
    let want = AttrId(attr_id(kernel, attr));
    let alive = |node: u32| kernel.state().arrays().is_alive(NodeId(node));
    kernel
        .state()
        .machine()
        .cells()
        .filter(|((node, a, _), _)| *a == want && alive(node.0))
        .map(|((node, _, k), c)| (node.0, k.0, c.lsn.0, format!("{:?}", c.value)))
        .collect()
}

// -- the single-attribute cursor of T-314 ------------------------------------------

fn column_rows(
    kernel: &mut Kernel,
    attr: &str,
    filter: CursorFilter,
    page_rows: usize,
) -> Vec<CellRow> {
    let cursor = match kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key(attr),
                selector: Selector::All,
                filter,
            },
        )
        .expect("open a column cursor")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    let mut rows = Vec::new();
    loop {
        match kernel
            .read(
                0,
                &Read::CursorFetch {
                    cursor,
                    budget: Budget {
                        rows: page_rows,
                        bytes: ANY_BYTES,
                    },
                },
            )
            .expect("fetch")
        {
            ReadReply::Batch(batch) => {
                rows.extend(batch.rows);
                if !batch.remaining {
                    break;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");
    rows
}

fn column_cells(rows: &[CellRow]) -> Vec<Cell> {
    rows.iter()
        .map(|r| (r.node, r.k, r.lsn, format!("{:?}", r.value)))
        .collect()
}

// -- SGT-6.1, aligned form -----------------------------------------------------------

/// SGT-6.1: rows appended to a table set come back aligned at identical `k`;
/// an attribute a row omitted is reported ABSENT (never a default); a
/// `k_skip` hole has no row; a second table set continues the node's one key
/// axis. Checked from the staging tail alone, from parts alone, from both,
/// and after a reopen — always against the engine's cell store.
#[test]
fn sgt_6_1_shared_key_cursor_aligns_cells_at_identical_k_and_reports_absent() {
    let dir = test_dir("sgt_6_1_aligned");
    let (mut kernel, project) = fresh(&dir, false);
    let task = create(
        &mut kernel,
        "pm",
        "task",
        Some(project.0),
        titled("aligned"),
    );
    append(
        &mut kernel,
        task,
        "task_table",
        vec![
            row(vec![("log", Value::I64(1)), ("reading", Value::F64(1.5))]),
            // `reading` omitted: absent at k = 1.
            row(vec![("log", Value::I64(2))]),
            // A hole at k = 2: nothing is stored there, so no row exists.
            Row {
                k_skip: 1,
                cells: vec![
                    (key("log"), Value::I64(4)),
                    (key("reading"), Value::F64(4.5)),
                ],
            },
        ],
    );
    // The node's ONE key axis continues across table sets: k = 4.
    append(
        &mut kernel,
        task,
        "scores",
        vec![row(vec![("score", Value::I64(7))])],
    );
    kernel
        .execute(
            0,
            &subject(),
            &Command::CellsAppend {
                node: task,
                attr: key("reading"),
                cells: vec![(5, Value::F64(5.5))],
            },
        )
        .expect("point append");
    let t = task.0;
    let expected = vec![
        format!("{t}:0 log=I64(1) reading=F64(1.5) score=-"),
        format!("{t}:1 log=I64(2) reading=- score=-"),
        format!("{t}:3 log=I64(4) reading=F64(4.5) score=-"),
        format!("{t}:4 log=- reading=- score=I64(7)"),
        format!("{t}:5 log=- reading=F64(5.5) score=-"),
    ];
    let check = |kernel: &mut Kernel, expected: &[String]| {
        let (schema, rows) = shared_rows(kernel, None, KeyScope::KeyType, AlignedFilter::default());
        assert_eq!(schema.key_type, key("ordinal"));
        assert_eq!(columns(&schema), VECTORS, "default columns: key order");
        assert!(schema.columns.iter().all(|c| c.vector));
        assert_eq!(schema.columns[0].value_type, "vector<i64>");
        assert_eq!(show(&schema, &rows), expected);
        assert_eq!(
            aligned_as_engine(&rows),
            engine_aligned(kernel, &VECTORS),
            "the cursor equals the engine store, LSNs included"
        );
        // Small pages change nothing.
        let cursor = shared_open(kernel, None, KeyScope::KeyType, AlignedFilter::default());
        let (paged_schema, paged, _) = shared_drain(
            kernel,
            cursor,
            Budget {
                rows: 2,
                bytes: ANY_BYTES,
            },
        );
        assert_eq!(show(&paged_schema, &paged), expected);
        (schema, rows)
    };

    let (schema, rows) = check(&mut kernel, &expected);
    assert_eq!(rows.len(), 5, "the hole at k = 2 has no row");
    assert!(rows[1].cells[1].is_none(), "omitted → absent");
    assert!(
        rows[3].cells[0].is_none() && rows[3].cells[1].is_none(),
        "the scores row leaves the table set's vectors absent"
    );
    assert_eq!(columns(&schema), VECTORS);

    kernel.checkpoint().expect("checkpoint");
    check(&mut kernel, &expected);

    append(
        &mut kernel,
        task,
        "task_table",
        vec![row(vec![
            ("log", Value::I64(9)),
            ("reading", Value::F64(9.5)),
        ])],
    );
    let mut with_tail = expected.clone();
    with_tail.push(format!("{t}:6 log=I64(9) reading=F64(9.5) score=-"));
    check(&mut kernel, &with_tail);

    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    check(&mut kernel, &with_tail);
    kernel.close().expect("close");
}

// -- parity --------------------------------------------------------------------------

/// The single-attribute cursor of T-314 is the one-column case: over the same
/// data, a `shared_key` cursor with one attribute returns the same cells
/// with the same LSNs — unfiltered, key-filtered and value-filtered — at
/// every page size, from the tail alone, from parts alone, from both, and
/// after a reopen.
#[test]
fn shared_key_cursor_with_one_attribute_is_the_single_attribute_cursor() {
    let dir = test_dir("shared_parity");
    let (mut kernel, project) = fresh(&dir, false);
    let mut tasks = Vec::new();
    for i in 0..6u64 {
        let task = create(&mut kernel, "pm", "task", Some(project.0), titled("t"));
        tasks.push(task);
        // Holes in every second task; a varying number of rows.
        let rows: Vec<Row> = (0..=i % 4)
            .map(|j| {
                row(vec![
                    ("log", Value::I64((i * 10 + j) as i64)),
                    ("reading", Value::F64(j as f64 * 0.5)),
                ])
            })
            .collect();
        let rows = if i % 2 == 0 {
            rows
        } else {
            rows.into_iter().map(|r| Row { k_skip: 1, ..r }).collect()
        };
        append(&mut kernel, task, "task_table", rows);
        if i % 3 == 0 {
            append(
                &mut kernel,
                task,
                "scores",
                vec![row(vec![("score", Value::I64(i as i64))])],
            );
        }
    }
    // `(column filter, the same filter in aligned form)` per attribute.
    let k_only = |lo: u64, hi: u64| {
        (
            CursorFilter {
                k: Some((lo, hi)),
                value: None,
            },
            AlignedFilter {
                k: Some((lo, hi)),
                values: BTreeMap::new(),
            },
        )
    };
    let value = |attr: &str, lo: Value, hi: Value, k: Option<(u64, u64)>| {
        (
            CursorFilter {
                k,
                value: Some((lo.clone(), hi.clone())),
            },
            AlignedFilter {
                k,
                values: BTreeMap::from([(key(attr), (lo, hi))]),
            },
        )
    };
    let filters_for = |attr: &str| -> Vec<(CursorFilter, AlignedFilter)> {
        let mut out = vec![
            (CursorFilter::default(), AlignedFilter::default()),
            k_only(1, 3),
        ];
        match attr {
            "log" => out.push(value("log", Value::I64(20), Value::I64(31), None)),
            "reading" => out.push(value(
                "reading",
                Value::F64(0.0),
                Value::F64(1.0),
                Some((2, 9)),
            )),
            "score" => out.push(value("score", Value::I64(0), Value::I64(2), None)),
            other => panic!("no filters for `{other}`"),
        }
        out
    };
    let check = |kernel: &mut Kernel, phase: &str| {
        for attr in VECTORS {
            for (column_filter, aligned_filter) in filters_for(attr) {
                let want = column_cells(&column_rows(kernel, attr, column_filter.clone(), 1_000));
                for page in [1usize, 2, 7, 10_000] {
                    let cursor = shared_open(
                        kernel,
                        Some(vec![attr]),
                        KeyScope::KeyType,
                        aligned_filter.clone(),
                    );
                    let (schema, got, _) = shared_drain(
                        kernel,
                        cursor,
                        Budget {
                            rows: page,
                            bytes: ANY_BYTES,
                        },
                    );
                    assert_eq!(columns(&schema), [attr], "{phase}: one column");
                    assert_eq!(
                        cells_of(&got),
                        want,
                        "{phase}: `{attr}`, page {page}, k {:?} value {:?}",
                        column_filter.k,
                        column_filter.value
                    );
                }
            }
            // Unfiltered, both equal the engine store.
            assert_eq!(
                column_cells(&column_rows(kernel, attr, CursorFilter::default(), 3)),
                engine_cells(kernel, attr),
                "{phase}: `{attr}` == engine store"
            );
        }
    };
    check(&mut kernel, "tail only");
    kernel.checkpoint().expect("checkpoint");
    check(&mut kernel, "parts only");
    append(
        &mut kernel,
        tasks[1],
        "task_table",
        vec![row(vec![("log", Value::I64(999))])],
    );
    append(
        &mut kernel,
        tasks[0],
        "scores",
        vec![row(vec![("score", Value::I64(999))])],
    );
    check(&mut kernel, "parts + tail");
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    check(&mut kernel, "reopened");
    kernel.close().expect("close");
}

// -- several nodes, several graphs ---------------------------------------------------

/// Every live node whose type declares the KeyType is combined into ONE
/// `(node_id, k)` sequence — several nodes, several node types, several
/// graphs. A node of the key type without vectors contributes nothing.
#[test]
fn shared_key_cursor_combines_every_node_of_a_key_type_in_one_sequence() {
    let dir = test_dir("shared_multi");
    let (mut kernel, project) = fresh(&dir, true);
    // Interleave the graphs so that (graph, node) order is NOT node order.
    let a = create(&mut kernel, "pm", "task", Some(project.0), titled("a"));
    let other_project = create(&mut kernel, "pm2", "project", None, vec![]);
    let b = create(
        &mut kernel,
        "pm2",
        "task",
        Some(other_project.0),
        titled("b"),
    );
    let sealed = create(
        &mut kernel,
        "pm2",
        "sealed_task",
        Some(other_project.0),
        titled("s"),
    );
    let under = create(
        &mut kernel,
        "pm2",
        "task",
        Some(other_project.0),
        titled("u"),
    );
    let child = create(&mut kernel, "pm", "subtask", Some(a.0), titled("c"));
    let with_log = [a, b, sealed, under, child];
    for (i, node) in with_log.iter().enumerate() {
        let rows: Vec<Row> = (0..=(i as u64 % 3))
            .map(|j| row(vec![("log", Value::I64(i as i64 * 100 + j as i64))]))
            .collect();
        append(&mut kernel, *node, "task_table", rows);
    }
    // One reading on `b`, one on `sealed` — a row after the log rows.
    append(
        &mut kernel,
        b,
        "task_table",
        vec![row(vec![("reading", Value::F64(0.25))])],
    );
    kernel.checkpoint().expect("checkpoint");
    append(
        &mut kernel,
        sealed,
        "task_table",
        vec![row(vec![("reading", Value::F64(2.5))])],
    );

    let cursor = shared_open(
        &mut kernel,
        None,
        KeyScope::KeyType,
        AlignedFilter::default(),
    );
    let (schema, rows, sizes) = shared_drain(
        &mut kernel,
        cursor,
        Budget {
            rows: 1,
            bytes: ANY_BYTES,
        },
    );
    assert_eq!(columns(&schema), VECTORS);
    let nodes: BTreeSet<u32> = with_log.iter().map(|n| n.0).collect();
    assert_eq!(
        rows.iter().map(|r| r.node).collect::<BTreeSet<u32>>(),
        nodes
    );
    assert_eq!(sizes, vec![1; rows.len()], "page size 1");
    assert_eq!(
        rows.windows(2)
            .filter(|w| w[0].node != w[1].node)
            .map(|w| w[1].node)
            .collect::<Vec<_>>(),
        nodes.iter().copied().skip(1).collect::<Vec<_>>(),
        "one ascending (node_id, k) sequence over both graphs"
    );
    assert_eq!(aligned_as_engine(&rows), engine_aligned(&kernel, &VECTORS));
    // Every node starts at its own k = 0; readings sit where they were written.
    for node in &with_log {
        let first = rows.iter().find(|r| r.node == node.0).expect("rows");
        assert_eq!(first.k, 0, "node {} starts at k = 0", node.0);
    }
    let reading = |node: u32, k: u64| {
        rows.iter()
            .find(|r| r.node == node && r.k == k)
            .and_then(|r| r.cells[1].clone())
            .map(|c| format!("{:?}", c.value))
    };
    assert_eq!(reading(a.0, 0), None);
    assert_eq!(reading(b.0, 0), None);
    assert_eq!(reading(b.0, 2), Some("F64(0.25)".to_string()));
    assert_eq!(reading(sealed.0, 2), None);
    assert_eq!(reading(sealed.0, 3), Some("F64(2.5)".to_string()));

    // Scoped to one node, to a subtree: subsets of the same sequence.
    let (_, sub) = shared_rows(
        &mut kernel,
        None,
        KeyScope::Subtree(other_project),
        AlignedFilter::default(),
    );
    assert_eq!(
        sub.iter().map(|r| r.node).collect::<BTreeSet<u32>>(),
        BTreeSet::from([b.0, sealed.0, under.0]),
        "the subtree of the second graph's project"
    );
    let (one_schema, one) = shared_rows(
        &mut kernel,
        None,
        KeyScope::Node(sealed),
        AlignedFilter::default(),
    );
    assert_eq!(one_schema, schema);
    assert_eq!(
        show(&schema, &one),
        vec![
            format!("{}:0 log=I64(200) reading=- score=-", sealed.0),
            format!("{}:1 log=I64(201) reading=- score=-", sealed.0),
            format!("{}:2 log=I64(202) reading=- score=-", sealed.0),
            format!("{}:3 log=- reading=F64(2.5) score=-", sealed.0),
        ]
    );
    // The subtree of a task holds a subtask of the same key type.
    let (_, tree) = shared_rows(
        &mut kernel,
        None,
        KeyScope::Subtree(a),
        AlignedFilter::default(),
    );
    assert_eq!(
        tree.iter().map(|r| r.node).collect::<BTreeSet<u32>>(),
        BTreeSet::from([a.0, child.0])
    );
    // … and the same cursor after a restart, from parts + tail.
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    let (schema, again) = shared_rows(
        &mut kernel,
        None,
        KeyScope::KeyType,
        AlignedFilter::default(),
    );
    assert_eq!(show(&schema, &again), show(&schema, &rows));
    kernel.close().expect("close");
}

/// ED-33 (found T-315): the T-314 column reader took the staged runs of EVERY
/// graph, so a column shared by nodes in two graphs returned each staged
/// cell once per graph. Every cell is read exactly once now — from the tail,
/// from parts, from both, and through a one-column `shared_key` cursor.
#[test]
fn a_column_shared_by_two_graphs_is_read_once_per_cell() {
    let dir = test_dir("two_graphs");
    let (mut kernel, project) = fresh(&dir, true);
    let other = create(&mut kernel, "pm2", "project", None, titled("other"));
    let mut nodes = Vec::new();
    for i in 0..3 {
        nodes.push(create(
            &mut kernel,
            "pm",
            "task",
            Some(project.0),
            titled(&format!("pm{i}")),
        ));
        nodes.push(create(
            &mut kernel,
            "pm2",
            "task",
            Some(other.0),
            titled(&format!("pm2_{i}")),
        ));
    }
    for node in &nodes {
        append(
            &mut kernel,
            *node,
            "task_table",
            vec![row(vec![("log", Value::I64(1))])],
        );
    }
    // The column cursor walks graph by graph (graph-major order — ED-33), so
    // compare it order-free but NOT as a set: a duplicate must still show.
    let sorted = |mut cells: Vec<Cell>| {
        cells.sort();
        cells
    };
    let check = |kernel: &mut Kernel, phase: &str| {
        assert_eq!(
            sorted(column_cells(&column_rows(
                kernel,
                "title",
                CursorFilter::default(),
                2,
            ))),
            sorted(engine_cells(kernel, "title")),
            "{phase}: the column cursor reads each title cell exactly once"
        );
        assert_eq!(
            sorted(column_cells(&column_rows(
                kernel,
                "log",
                CursorFilter::default(),
                5
            ))),
            sorted(engine_cells(kernel, "log")),
            "{phase}: the column cursor reads each log cell exactly once"
        );
        let (schema, rows) = shared_rows(
            kernel,
            Some(vec!["log"]),
            KeyScope::KeyType,
            AlignedFilter::default(),
        );
        assert_eq!(columns(&schema), ["log"]);
        assert_eq!(
            cells_of(&rows),
            engine_cells(kernel, "log"),
            "{phase}: shared cursor, in (node, k) order"
        );
        assert_eq!(aligned_as_engine(&rows), engine_aligned(kernel, &["log"]));
    };
    check(&mut kernel, "tail only");
    kernel.checkpoint().expect("checkpoint");
    check(&mut kernel, "parts only");
    append(
        &mut kernel,
        nodes[1],
        "task_table",
        vec![row(vec![("log", Value::I64(2))])],
    );
    check(&mut kernel, "parts + tail");
    kernel.close().expect("close");
}

// -- columns, scopes, refusals -------------------------------------------------------

/// The default column list is every vector attribute effective for a node
/// type that declares the key type, in attribute-key order; an explicit list
/// is taken in the caller's order and may name an attribute no node in scope
/// holds — an all-absent column.
#[test]
fn shared_key_cursor_columns_default_or_explicit() {
    let dir = test_dir("shared_columns");
    let (mut kernel, project) = fresh(&dir, false);
    let task = create(&mut kernel, "pm", "task", Some(project.0), titled("t"));
    append(
        &mut kernel,
        task,
        "task_table",
        vec![row(vec![
            ("log", Value::I64(1)),
            ("reading", Value::F64(1.5)),
        ])],
    );
    // Default: log, reading, score — in key order, held or not.
    let (schema, rows) = shared_rows(
        &mut kernel,
        None,
        KeyScope::KeyType,
        AlignedFilter::default(),
    );
    assert_eq!(columns(&schema), VECTORS);
    assert_eq!(
        schema
            .columns
            .iter()
            .map(|c| c.value_type.as_str())
            .collect::<Vec<_>>(),
        ["vector<i64>", "vector<f64>", "vector<i64>"]
    );
    assert_eq!(
        show(&schema, &rows),
        vec![format!("{}:0 log=I64(1) reading=F64(1.5) score=-", task.0)]
    );

    // Explicit: the caller's order, a subset.
    let (schema, rows) = shared_rows(
        &mut kernel,
        Some(vec!["reading", "log"]),
        KeyScope::KeyType,
        AlignedFilter::default(),
    );
    assert_eq!(columns(&schema), ["reading", "log"]);
    assert_eq!(
        show(&schema, &rows),
        vec![format!("{}:0 reading=F64(1.5) log=I64(1)", task.0)]
    );

    // An explicit attribute nothing in scope holds: a column, absent in
    // every row.
    let (schema, rows) = shared_rows(
        &mut kernel,
        Some(vec!["score", "log"]),
        KeyScope::KeyType,
        AlignedFilter::default(),
    );
    assert_eq!(columns(&schema), ["score", "log"]);
    assert_eq!(
        show(&schema, &rows),
        vec![format!("{}:0 score=- log=I64(1)", task.0)]
    );
    kernel.close().expect("close");
}

/// A malformed or impossible `shared_key` request is refused with a code
/// from the registry and a hint that names what was found; what a request
/// may legitimately mean is served.
#[test]
fn shared_key_cursor_refuses_what_it_cannot_mean() {
    let dir = test_dir("shared_refusals");
    let (mut kernel, project) = fresh(&dir, false);
    let task = create(&mut kernel, "pm", "task", Some(project.0), titled("t"));
    let bare_project = create(&mut kernel, "pm", "project", None, vec![]);
    append(
        &mut kernel,
        task,
        "task_table",
        vec![row(vec![("log", Value::I64(1))])],
    );
    // A second key type, declared by a type that has no vector attribute.
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![
                    SchemaOp::CreateKeyType(lattice_schema::entities::KeyTypeDef {
                        key: key("temporal"),
                        density: lattice_schema::entities::Density::Dense,
                        axis: lattice_schema::entities::AxisKind::Temporal,
                    }),
                    SchemaOp::CreateNodeType(lattice_schema::entities::NodeType {
                        key: key("event"),
                        display_name: "Event".into(),
                        parent_type: None,
                        state_model: key("sub_flow"),
                        attribute_sets: vec![],
                        key_type: key("temporal"),
                        state_locks: vec![],
                    }),
                ],
            },
        )
        .expect("second key type");
    let event = create(&mut kernel, "pm", "event", None, vec![]);

    let open = |kernel: &mut Kernel,
                key_type: &str,
                attrs: Option<Vec<&str>>,
                scope: KeyScope,
                filter: AlignedFilter| {
        kernel
            .read(
                0,
                &Read::SharedCursorOpen {
                    key_type: key(key_type),
                    attrs: attrs.map(|list| list.into_iter().map(key).collect()),
                    scope,
                    filter,
                },
            )
            .map(|reply| match reply {
                ReadReply::Cursor(id) => id,
                other => panic!("expected a cursor id, got {other:?}"),
            })
    };
    let default = AlignedFilter::default();
    let refuse = |kernel: &mut Kernel,
                  key_type: &str,
                  attrs: Option<Vec<&str>>,
                  scope: KeyScope,
                  filter: AlignedFilter,
                  code: u16| {
        let err = open(kernel, key_type, attrs, scope, filter).expect_err("refused");
        assert_eq!(err.code, code, "{err}");
        err
    };

    // Unknown names.
    let err = refuse(
        &mut kernel,
        "nope",
        None,
        KeyScope::KeyType,
        default.clone(),
        codes::NOT_FOUND,
    );
    assert!(
        err.hint.contains("known key types: ordinal, temporal"),
        "{err}"
    );
    let err = refuse(
        &mut kernel,
        "ordinal",
        Some(vec!["log", "colour"]),
        KeyScope::KeyType,
        default.clone(),
        codes::SCHEMA,
    );
    assert!(err.hint.contains("known attributes:"), "{err}");

    // Not a vector; nothing at all; twice.
    let err = refuse(
        &mut kernel,
        "ordinal",
        Some(vec!["title"]),
        KeyScope::KeyType,
        default.clone(),
        codes::SCHEMA,
    );
    assert!(err.hint.contains("k = 0"), "{err}");
    refuse(
        &mut kernel,
        "ordinal",
        Some(vec![]),
        KeyScope::KeyType,
        default.clone(),
        codes::INVALID_KEY,
    );
    let err = refuse(
        &mut kernel,
        "ordinal",
        Some(vec!["log", "reading", "log"]),
        KeyScope::KeyType,
        default.clone(),
        codes::INVALID_KEY,
    );
    assert!(err.detail.contains("twice"), "{err}");

    // A key type no vector is effective for: no default column list.
    let err = refuse(
        &mut kernel,
        "temporal",
        None,
        KeyScope::KeyType,
        default.clone(),
        codes::INVALID_KEY,
    );
    assert!(err.hint.contains("temporal"), "{err}");

    // Scopes: a dead root, a dead node, a node of another key type.
    refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::Subtree(NodeId(9_999)),
        default.clone(),
        codes::NOT_FOUND,
    );
    refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::Node(NodeId(9_999)),
        default.clone(),
        codes::NOT_FOUND,
    );
    let err = refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::Node(event),
        default.clone(),
        codes::INVALID_KEY,
    );
    assert!(
        err.hint.contains("`event`") && err.hint.contains("temporal"),
        "{err}"
    );

    // Filters: an empty key range; a range on an attribute that is not a
    // column; a range of the wrong type; an empty value range.
    let k = |lo: u64, hi: u64| AlignedFilter {
        k: Some((lo, hi)),
        values: BTreeMap::new(),
    };
    refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::KeyType,
        k(5, 2),
        codes::INVALID_KEY,
    );
    let err = refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::KeyType,
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(key("title"), (Value::I64(0), Value::I64(1)))]),
        },
        codes::INVALID_KEY,
    );
    assert!(err.detail.contains("not a column"), "{err}");
    refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::KeyType,
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(
                key("log"),
                (Value::str("a").unwrap(), Value::str("z").unwrap()),
            )]),
        },
        codes::SCHEMA,
    );
    refuse(
        &mut kernel,
        "ordinal",
        None,
        KeyScope::KeyType,
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(key("log"), (Value::I64(5), Value::I64(2)))]),
        },
        codes::INVALID_KEY,
    );

    // What a request MAY mean is served: a node of the key type without
    // vectors (an empty cursor that still names its schema), a filter naming
    // a column of an explicit list, a subtree, the whole key type.
    let cursor = open(
        &mut kernel,
        "ordinal",
        Some(vec!["log"]),
        KeyScope::Node(bare_project),
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(key("log"), (Value::I64(0), Value::I64(9)))]),
        },
    )
    .expect("a project is keyed by `ordinal`");
    let (schema, rows, sizes) = shared_drain(&mut kernel, cursor, big());
    assert!(rows.is_empty() && sizes == [0]);
    assert_eq!(columns(&schema), ["log"]);
    let (_, scoped) = shared_rows(
        &mut kernel,
        Some(vec!["log"]),
        KeyScope::Subtree(project),
        AlignedFilter::default(),
    );
    assert_eq!(
        show(&schema, &scoped),
        vec![format!("{}:0 log=I64(1)", task.0)]
    );
    // The second key type, with an explicit column: no node holds it.
    let cursor = open(
        &mut kernel,
        "temporal",
        Some(vec!["log"]),
        KeyScope::KeyType,
        AlignedFilter::default(),
    )
    .expect("an explicit column list needs no effective vector");
    let (schema, rows, _) = shared_drain(&mut kernel, cursor, big());
    assert!(rows.is_empty());
    assert_eq!(schema.key_type, key("temporal"));
    kernel.close().expect("close");
}

// -- budgets, sessions, pushdown -------------------------------------------------------

/// Pages come out under a row budget and under a byte budget with the same
/// content; an exhausted cursor stays empty and keeps its schema; the cursor
/// belongs to its session, closes, and expires like every cursor.
#[test]
fn shared_key_cursor_pages_under_both_budgets_and_belongs_to_its_session() {
    let clock = test_clock();
    let mut kernel = Kernel::create(
        &test_dir("shared_paging"),
        1,
        options_with(Arc::clone(&clock)),
    )
    .expect("create database");
    install(&mut kernel, false);
    let project = create(&mut kernel, "pm", "project", None, vec![]);
    let task = create(&mut kernel, "pm", "task", Some(project.0), titled("t"));
    append(
        &mut kernel,
        task,
        "task_table",
        (0..7u64)
            .map(|i| {
                row(vec![
                    ("log", Value::I64(i as i64)),
                    ("reading", Value::F64(i as f64)),
                ])
            })
            .collect(),
    );
    let default = AlignedFilter::default();

    let cursor = shared_open(&mut kernel, None, KeyScope::KeyType, default.clone());
    let (by_rows_schema, by_rows, sizes) = shared_drain(
        &mut kernel,
        cursor,
        Budget {
            rows: 3,
            bytes: ANY_BYTES,
        },
    );
    assert_eq!(sizes, [3, 3, 1], "a row budget pages the rows");

    // A byte budget of 1: every row is over it, so each page carries exactly
    // the one row a page must carry.
    let cursor = shared_open(&mut kernel, None, KeyScope::KeyType, default.clone());
    let (by_bytes_schema, by_bytes, sizes) = shared_drain(
        &mut kernel,
        cursor,
        Budget {
            rows: 1_000,
            bytes: 1,
        },
    );
    assert_eq!(sizes, [1; 7], "a byte budget splits finer");
    assert_eq!(by_rows_schema, by_bytes_schema);
    assert_eq!(by_rows, by_bytes, "same rows either way");
    assert_eq!(by_rows.len(), 7);

    // The remaining flag: a full page says so, the last does not.
    let cursor = shared_open(&mut kernel, None, KeyScope::KeyType, default.clone());
    for remaining in [true, true, false] {
        match kernel
            .read(
                0,
                &Read::CursorFetch {
                    cursor,
                    budget: Budget {
                        rows: 3,
                        bytes: ANY_BYTES,
                    },
                },
            )
            .expect("fetch")
        {
            ReadReply::AlignedBatch(batch) => assert_eq!(batch.remaining, remaining),
            other => panic!("{other:?}"),
        }
    }
    // Exhausted: empty, stable, still naming its schema.
    match kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor,
                budget: big(),
            },
        )
        .expect("fetch")
    {
        ReadReply::AlignedBatch(batch) => {
            assert!(batch.rows.is_empty() && !batch.remaining);
            assert_eq!(batch.schema, by_rows_schema);
        }
        other => panic!("{other:?}"),
    }
    // A budget without rows is malformed — for this cursor kind too.
    let err = kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor,
                budget: Budget {
                    rows: 0,
                    bytes: ANY_BYTES,
                },
            },
        )
        .expect_err("zero rows");
    assert_eq!(err.code, codes::INVALID_KEY);

    // Session-scoped: another session cannot fetch it.
    let err = kernel
        .read(
            1,
            &Read::CursorFetch {
                cursor,
                budget: big(),
            },
        )
        .expect_err("foreign session");
    assert_eq!(err.code, codes::NOT_FOUND);
    assert!(
        kernel.open_cursors() == [cursor],
        "a refused fetch keeps the cursor"
    );
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");
    assert!(kernel.open_cursors().is_empty());
    let err = kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor,
                budget: big(),
            },
        )
        .expect_err("closed");
    assert!(err.hint.contains("open cursors: []"), "{err}");

    // … and it expires with the idle ttl.
    let cursor = shared_open(&mut kernel, None, KeyScope::KeyType, default);
    clock.fetch_add(60_000_001, std::sync::atomic::Ordering::Relaxed);
    let err = kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor,
                budget: big(),
            },
        )
        .expect_err("expired");
    assert_eq!(err.code, codes::NOT_FOUND);
    assert!(err.detail.contains("expired"), "{err}");
    assert!(kernel.open_cursors().is_empty());
    kernel.close().expect("close");
}

/// Runs are decoded once per node per column, whatever the page size; a key
/// range no run covers decodes nothing; a value filter reads a node's other
/// columns only where the filtered one has a match.
#[test]
fn shared_key_cursor_decodes_each_run_once_and_pushes_filters_down() {
    let dir = test_dir("shared_pushdown");
    let (mut kernel, project) = fresh(&dir, false);
    let mut tasks = Vec::new();
    for i in 0..20u64 {
        let task = create(&mut kernel, "pm", "task", Some(project.0), titled("t"));
        tasks.push(task);
        append(
            &mut kernel,
            task,
            "task_table",
            (0..200u64)
                .map(|j| {
                    row(vec![
                        ("log", Value::I64((i * 1000 + j) as i64)),
                        ("reading", Value::F64(j as f64 * 0.5)),
                    ])
                })
                .collect(),
        );
    }
    kernel.checkpoint().expect("checkpoint");

    // Page size 1 through a 200-row node: ONE run per column, not 200.
    let before = kernel.parts_decoded_runs();
    let cursor = shared_open(
        &mut kernel,
        Some(vec!["log", "reading"]),
        KeyScope::Node(tasks[3]),
        AlignedFilter::default(),
    );
    let (schema, rows, sizes) = shared_drain(
        &mut kernel,
        cursor,
        Budget {
            rows: 1,
            bytes: ANY_BYTES,
        },
    );
    assert_eq!(
        kernel.parts_decoded_runs() - before,
        2,
        "one decode per column"
    );
    assert_eq!(columns(&schema), ["log", "reading"]);
    assert_eq!(sizes, [1; 200]);
    assert_eq!(
        show(&schema, &rows[150..151]),
        vec![format!(
            "{}:150 log=I64(3150) reading=F64(75.0)",
            tasks[3].0
        )]
    );

    // A key range no run covers: nothing is decoded, nothing is returned.
    let before = kernel.parts_decoded_runs();
    let (_, rows) = shared_rows(
        &mut kernel,
        None,
        KeyScope::KeyType,
        AlignedFilter {
            k: Some((10_000, 20_000)),
            values: BTreeMap::new(),
        },
    );
    assert_eq!(kernel.parts_decoded_runs() - before, 0);
    assert!(rows.is_empty());

    // A value filter on `log`: only the one run that admits it is decoded —
    // of the filtered column AND of the column aligned to it.
    let before = kernel.parts_decoded_runs();
    let (schema, rows) = shared_rows(
        &mut kernel,
        None,
        KeyScope::KeyType,
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(key("log"), (Value::I64(5_000), Value::I64(5_050)))]),
        },
    );
    assert_eq!(
        kernel.parts_decoded_runs() - before,
        2,
        "log's admitting run, and reading's run of that node only"
    );
    assert_eq!(columns(&schema), VECTORS);
    assert_eq!(show(&schema, &rows).len(), 51);
    assert!(rows.iter().all(|r| r.node == tasks[5].0));
    assert_eq!(
        show(&schema, &rows[10..11]),
        vec![format!(
            "{}:10 log=I64(5010) reading=F64(5.0) score=-",
            tasks[5].0
        )]
    );

    // The filtered column decides: a node where it has no match contributes
    // no row even though the other column holds 200 cells there.
    let (schema, rows) = shared_rows(
        &mut kernel,
        Some(vec!["reading", "log"]),
        KeyScope::KeyType,
        AlignedFilter {
            k: None,
            values: BTreeMap::from([(key("log"), (Value::I64(7_100), Value::I64(7_102)))]),
        },
    );
    assert_eq!(columns(&schema), ["reading", "log"]);
    assert_eq!(
        show(&schema, &rows),
        (100..103u64)
            .map(|k| {
                format!(
                    "{}:{k} reading={:?} log=I64({})",
                    tasks[7].0,
                    Value::F64(k as f64 * 0.5),
                    7_000 + k
                )
            })
            .collect::<Vec<_>>()
    );
    kernel.close().expect("close");
}
