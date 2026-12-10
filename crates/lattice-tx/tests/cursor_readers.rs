//! One lazy reader per cursor (BACKLOG ED-33; the T-315 follow-up): a column
//! stream is opened once and CONTINUED from fetch to fetch — its state lives
//! in the cursor — so a paged drain never re-reads a column from its start.
//!
//! - A drain in small pages seeks each stream exactly once, however many
//!   fetches it takes; every later open continues the stream.
//! - A checkpoint that replaces the part is the one event that re-seeks —
//!   by binary search on the new run directory — and the drain stays exact:
//!   late rows of nodes not yet reached are read, late rows of nodes already
//!   drained are not re-read.
//! - A column cursor is in the same ONE `(node_id, k)` sequence as a
//!   `shared_key` cursor, across graphs.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_tx::{
    AlignedFilter, Budget, Command, CursorFilter, Kernel, KeyScope, Read, ReadReply, Reply, Row,
    Selector,
};

const ANY_BYTES: usize = usize::MAX;
const ROWS: u64 = 5;

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<u32>) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent: parent.map(NodeId),
                attrs: vec![(
                    key("title"),
                    Value::str(format!("{node_type}{}", parent.unwrap_or(0))).unwrap(),
                )],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

fn append(kernel: &mut Kernel, node: NodeId, rows: Vec<Row>) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node,
                set: key("task_table"),
                rows,
            },
        )
        .expect("row append");
}

fn row(node: u32, k: u64) -> Row {
    Row {
        k_skip: 0,
        cells: vec![
            (key("log"), Value::I64(i64::from(node) * 1_000 + k as i64)),
            (key("reading"), Value::F64(k as f64 * 0.5)),
        ],
    }
}

/// `nodes` tasks under one project, each with `ROWS` rows in the staging tail.
fn populated(name: &str, nodes: usize) -> (latticedb_tests::scratch::Scratch, Kernel, Vec<NodeId>) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let project = create(&mut kernel, "project", None);
    let tasks: Vec<NodeId> = (0..nodes)
        .map(|_| {
            let task = create(&mut kernel, "task", Some(project.0));
            append(
                &mut kernel,
                task,
                (0..ROWS).map(|k| row(task.0, k)).collect(),
            );
            task
        })
        .collect();
    (dir, kernel, tasks)
}

fn column_cursor(kernel: &mut Kernel) -> u64 {
    match kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key("log"),
                selector: Selector::All,
                filter: CursorFilter::default(),
                kernel: None,
            },
        )
        .expect("open")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    }
}

/// Fetch until the cursor is spent; `(node, k)` of every cell, strictly
/// ascending across fetches.
fn drain_column(kernel: &mut Kernel, cursor: u64, page: usize, fetches: usize) -> Vec<(u32, u64)> {
    let mut got = Vec::new();
    for _ in 0..fetches {
        match kernel
            .read(
                0,
                &Read::CursorFetch {
                    cursor,
                    budget: Budget {
                        rows: page,
                        bytes: ANY_BYTES,
                    },
                },
            )
            .expect("fetch")
        {
            ReadReply::Batch(batch) => {
                got.extend(batch.rows.iter().map(|r| (r.node, r.k)));
                if !batch.remaining {
                    break;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(
        got.windows(2).all(|w| w[0] < w[1]),
        "ONE ascending (node, k) sequence"
    );
    got
}

#[test]
fn a_paged_drain_seeks_each_stream_once_and_continues_it() {
    const NODES: usize = 300;
    let (_dir, mut kernel, tasks) = populated("reader_once", NODES);
    let expected: Vec<(u32, u64)> = tasks
        .iter()
        .flat_map(|t| (0..ROWS).map(move |k| (t.0, k)))
        .collect();
    assert_eq!(kernel.cursor_reader_stats(), (0, 0));

    // One row per fetch: 1 500 fetches over 300 nodes. A stream is opened
    // when the cursor moves to a node, never per fetch — and opened ONCE
    // from the start: the first open seeks, every later one continues.
    let cursor = column_cursor(&mut kernel);
    let got = drain_column(&mut kernel, cursor, 1, 10_000);
    assert_eq!(got, expected, "every cell once, in (node, k) order");
    assert_eq!(
        kernel.cursor_reader_stats(),
        (1, NODES as u64 - 1),
        "one seek; the stream continued from node to node"
    );
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");

    // Larger pages, the same opens: a reader is opened when the cursor
    // moves to a node — once per node, never per fetch — whatever the page.
    let before = kernel.cursor_reader_stats();
    let cursor = column_cursor(&mut kernel);
    let got = drain_column(&mut kernel, cursor, 1_000, 100);
    assert_eq!(got, expected);
    let after = kernel.cursor_reader_stats();
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (1, NODES as u64 - 1),
        "one seek, one continuation per further node — page size irrelevant"
    );
    kernel
        .read(0, &Read::CursorClose { cursor })
        .expect("close");

    // The shared cursor over two columns: one stream per column, each
    // continued — and rows aligned across both.
    let cursor = match kernel
        .read(
            0,
            &Read::SharedCursorOpen {
                key_type: key("ordinal"),
                attrs: Some(vec![key("log"), key("reading")]),
                scope: KeyScope::KeyType,
                filter: AlignedFilter::default(),
            },
        )
        .expect("open")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    let (before, mut rows) = (kernel.cursor_reader_stats(), 0usize);
    let mut spent = false;
    for _ in 0..10_000 {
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
            ReadReply::AlignedBatch(batch) => {
                assert!(
                    batch
                        .rows
                        .iter()
                        .all(|r| r.cells.iter().all(|c| c.is_some()))
                );
                rows += batch.rows.len();
                if !batch.remaining {
                    spent = true;
                    break;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(spent, "the cursor reports the end");
    assert_eq!(rows, NODES as u64 as usize * ROWS as usize);
    let after = kernel.cursor_reader_stats();
    assert_eq!(after.0 - before.0, 2, "one seek per stream");
    assert_eq!(
        after.1 - before.1,
        2 * (NODES as u64 - 1),
        "each stream continued from node to node"
    );
    kernel.close().expect("close");
}

#[test]
fn a_checkpoint_midway_reseeks_once_and_the_drain_stays_exact() {
    const NODES: usize = 300;
    const HALF: usize = 100;
    let (_dir, mut kernel, tasks) = populated("reader_checkpoint", NODES);
    let cursor = column_cursor(&mut kernel);
    let first = drain_column(&mut kernel, cursor, ROWS as usize, HALF);
    assert_eq!(first.len(), HALF * ROWS as usize);
    // A page of exactly one node opens the next node's reader to learn that
    // more is waiting: nodes 1..=HALF+1 have been opened.
    assert_eq!(kernel.cursor_reader_stats(), (1, HALF as u64));

    // The part replaces the tail while the cursor is open; work continues on
    // both sides of the cursor's position.
    kernel.checkpoint().expect("checkpoint");
    assert!(kernel.state().staging().is_empty());
    append(&mut kernel, tasks[0], vec![row(tasks[0].0, ROWS)]); // behind it
    append(&mut kernel, tasks[250], vec![row(tasks[250].0, ROWS)]); // ahead of it
    let before = kernel.cursor_reader_stats();
    let decoded = kernel.parts_decoded_runs();

    let rest = drain_column(&mut kernel, cursor, 2, 10_000);
    let after = kernel.cursor_reader_stats();
    assert_eq!(
        after.0 - before.0,
        1,
        "the replaced part re-seeks exactly once"
    );
    // Node HALF+1 was buffered from the tail before the checkpoint; the
    // other 199 remaining nodes each decode their run once, on the new part.
    assert_eq!(
        kernel.parts_decoded_runs() - decoded,
        (NODES - HALF - 1) as u64,
        "every node not yet buffered decodes its run once, on the new part"
    );

    let mut expected: Vec<(u32, u64)> = tasks[HALF..]
        .iter()
        .flat_map(|t| (0..ROWS).map(move |k| (t.0, k)))
        .collect();
    let late = expected
        .iter()
        .position(|&(node, _)| node == tasks[250].0)
        .expect("ahead")
        + ROWS as usize;
    expected.insert(late, (tasks[250].0, ROWS));
    assert_eq!(rest, expected, "ahead is read, behind is not re-read");
    assert!(
        !rest.iter().any(|&(node, _)| node == tasks[0].0),
        "the drained node's late row stays behind the cursor"
    );
    kernel.close().expect("close");
}

/// The column cursor is in ONE `(node_id, k)` sequence across graphs — the
/// same order as a `shared_key` cursor (ED-33): before, it walked graph by
/// graph.
#[test]
fn a_column_cursor_spans_graphs_in_node_k_order() {
    let dir = test_dir("reader_two_graphs");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    ops.push(lattice_schema::txn::SchemaOp::CreateGraph(
        lattice_schema::entities::GraphSchema {
            key: key("pm2"),
            display_name: "Second".into(),
            created_at_us: 0,
        },
    ));
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("install schema");
    let mut tasks = Vec::new();
    // Interleave the graphs: (graph, node) order is not node order. A child
    // belongs to its parent's graph (SPEC-01 §15), so each graph gets its own
    // project, created in turn.
    for i in 0..6u32 {
        let graph = if i % 2 == 0 { "pm" } else { "pm2" };
        let project = match kernel
            .execute(
                0,
                &subject(),
                &Command::CreateNode {
                    graph: key(graph),
                    node_type: key("project"),
                    parent: None,
                    attrs: vec![],
                },
            )
            .expect("create the graph's project")
        {
            Reply::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let task = match kernel
            .execute(
                0,
                &subject(),
                &Command::CreateNode {
                    graph: key(graph),
                    node_type: key("task"),
                    parent: Some(project),
                    attrs: vec![],
                },
            )
            .expect("create")
        {
            Reply::Created(id) => id,
            other => panic!("{other:?}"),
        };
        append(&mut kernel, task, vec![row(task.0, 0), row(task.0, 1)]);
        tasks.push(task);
    }
    for (phase, two_graphs) in [("tail", false), ("parts", true)] {
        if two_graphs {
            kernel.checkpoint().expect("checkpoint");
        }
        let cursor = column_cursor(&mut kernel);
        let got = drain_column(&mut kernel, cursor, 1, 1_000);
        let expected: Vec<(u32, u64)> = tasks
            .iter()
            .flat_map(|t| (0..2u64).map(move |k| (t.0, k)))
            .collect();
        assert_eq!(got, expected, "{phase}: node order, not graph-major");
    }
    kernel.close().expect("close");
}
