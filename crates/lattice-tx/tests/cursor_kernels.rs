//! T-321 — the cursor kernels (SPEC-02 §12.14; MANIFEST P14): `latest_per_node`,
//! `top_k`, `aggregate` as a per-node fold over the cells a column cursor
//! returns. Parity is the law: the kernel's answer must equal a fold over the
//! drained cursor — on the staging tail, on parts after a checkpoint, under
//! a filter, and page by page. MCT-4.3 in kernel form: a huge vector yields
//! at most N cells, with the count and the latest key beside them.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_tx::read::{AggFn, Direction, Kernel as CursorKernel};
use lattice_tx::{
    Budget, Command, CursorFilter, Kernel, KernelError, Read, ReadReply, Reply, Row, Selector,
    codes,
};
use std::collections::BTreeMap;

const ANY_BYTES: usize = usize::MAX;

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<NodeId>) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent,
                attrs: vec![],
            },
        )
        .expect("create task")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

/// Append `cells` of `log` (I64: node × 1000 + i), `reading` (F64) and, when
/// `notes`, `note` (String) to a task, at keys `first_k + i`.
fn append(kernel: &mut Kernel, node: NodeId, cells: &[i64], first_k: u64) {
    let rows: Vec<Row> = cells
        .iter()
        .enumerate()
        .map(|(i, value)| Row {
            k_skip: if i == 0 { first_k as u32 } else { 0 },
            cells: {
                let cells = vec![
                    (key("log"), Value::I64(*value)),
                    (key("reading"), Value::F64(*value as f64 / 4.0)),
                ];
                cells
            },
        })
        .collect();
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

fn open(
    name: &str,
) -> (
    latticedb_tests::scratch::Scratch,
    Kernel,
    NodeId,
    Vec<NodeId>,
) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let project = create(&mut kernel, "project", None);
    let tasks: Vec<NodeId> = (0..5)
        .map(|_| create(&mut kernel, "task", Some(project)))
        .collect();
    (dir, kernel, project, tasks)
}

/// Drain a cursor of `attr` — with a kernel, or the cells themselves — to the
/// end, `page` rows at a time. Returns every row as `(node, k, lsn, value)`.
fn drain(
    kernel: &mut Kernel,
    attr: &str,
    filter: CursorFilter,
    ker: Option<CursorKernel>,
    page: usize,
) -> Result<Vec<(u32, u64, u64, Value)>, KernelError> {
    let cursor = match kernel.read(
        0,
        &Read::CursorOpen {
            attr: key(attr),
            selector: Selector::All,
            filter,
            kernel: ker,
        },
    )? {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    let mut out = Vec::new();
    for _ in 0..10_000 {
        let batch = match kernel.read(
            0,
            &Read::CursorFetch {
                cursor,
                budget: Budget {
                    rows: page,
                    bytes: ANY_BYTES,
                },
            },
        )? {
            ReadReply::Batch(batch) => batch,
            other => panic!("{other:?}"),
        };
        let left = batch.remaining;
        out.extend(
            batch
                .rows
                .iter()
                .map(|r| (r.node, r.k, r.lsn, r.value.clone())),
        );
        if !left {
            kernel
                .read(0, &Read::CursorClose { cursor })
                .expect("close");
            return Ok(out);
        }
    }
    panic!("the cursor never ended");
}

/// The cells of a plain cursor, per node, in `k` order — the parity oracle.
fn cells_per_node(
    kernel: &mut Kernel,
    attr: &str,
    filter: CursorFilter,
) -> BTreeMap<u32, Vec<(u64, u64, Value)>> {
    let mut by_node: BTreeMap<u32, Vec<(u64, u64, Value)>> = BTreeMap::new();
    for (node, k, lsn, value) in drain(kernel, attr, filter, None, 3).expect("the cells") {
        by_node.entry(node).or_default().push((k, lsn, value));
    }
    by_node
}

/// Fill the five tasks with different shapes: 4, 0, 1, 7 and 2 cells.
fn shape(kernel: &mut Kernel, tasks: &[NodeId]) {
    for (i, &task) in tasks.iter().enumerate() {
        let n = [4usize, 0, 1, 7, 2][i];
        if n > 0 {
            let cells: Vec<i64> = (0..n).map(|j| 10 * i as i64 + j as i64).collect();
            append(kernel, task, &cells, if i == 3 { 5 } else { 0 });
        }
    }
}

#[test]
fn latest_per_node_is_the_last_cell_of_a_column_cursor_per_node() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-latest");
    shape(&mut kernel, &tasks);
    let cells = cells_per_node(&mut kernel, "log", CursorFilter::default());
    for page in [1usize, 2, 100] {
        let got = drain(
            &mut kernel,
            "log",
            CursorFilter::default(),
            Some(CursorKernel::LatestPerNode),
            page,
        )
        .expect("the kernel");
        let want: Vec<(u32, u64, u64, Value)> = cells
            .iter()
            .map(|(node, rows)| {
                let (k, lsn, value) = rows.last().expect("a node with cells");
                (*node, *k, *lsn, value.clone())
            })
            .collect();
        assert_eq!(
            got, want,
            "page {page}: the last cell of each node, and nothing for a node without cells"
        );
        assert_eq!(got.len(), 4, "the node without cells yields no row");
        assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "ascending by node");
    }
}

#[test]
fn top_k_keeps_the_last_or_the_first_k_cells_of_each_node() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-topk");
    shape(&mut kernel, &tasks);
    let cells = cells_per_node(&mut kernel, "log", CursorFilter::default());
    /// Which of a node's cells a kernel keeps, by their count.
    type Pick = fn(usize) -> std::ops::Range<usize>;
    let cases: [(CursorKernel, Pick); 4] = [
        (
            CursorKernel::TopK {
                k: 2,
                direction: Direction::Greatest,
            },
            |n| n.saturating_sub(2)..n,
        ),
        (
            CursorKernel::TopK {
                k: 2,
                direction: Direction::Least,
            },
            |n| 0..n.min(2),
        ),
        (
            CursorKernel::TopK {
                k: 100,
                direction: Direction::Greatest,
            },
            |n| 0..n,
        ),
        (
            CursorKernel::TopK {
                k: 1,
                direction: Direction::Least,
            },
            |n| 0..n.min(1),
        ),
    ];
    for (ker, pick) in cases {
        let got =
            drain(&mut kernel, "log", CursorFilter::default(), Some(ker), 1).expect("the kernel");
        let want: Vec<(u32, u64, u64, Value)> = cells
            .iter()
            .flat_map(|(node, rows)| {
                pick(rows.len())
                    .map(|i| (*node, rows[i].0, rows[i].1, rows[i].2.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(got, want, "{ker:?}");
        // Still one ascending (node, k) sequence within and across pages.
        assert!(
            got.windows(2)
                .all(|w| w[0].0 < w[1].0 || (w[0].0 == w[1].0 && w[0].1 < w[1].1))
        );
    }
    // k = 0 is not a kernel.
    let err = drain(
        &mut kernel,
        "log",
        CursorFilter::default(),
        Some(CursorKernel::TopK {
            k: 0,
            direction: Direction::Greatest,
        }),
        1,
    )
    .expect_err("k >= 1");
    assert_eq!(err.code, codes::INVALID_KIND_PARAMS, "{err}");
}

#[test]
fn aggregate_folds_each_node_s_cells() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-aggregate");
    shape(&mut kernel, &tasks);
    let cells = cells_per_node(&mut kernel, "log", CursorFilter::default());
    let f64s = cells_per_node(&mut kernel, "reading", CursorFilter::default());
    let fold = |f: AggFn, rows: &[(u64, u64, Value)]| -> Value {
        let v: Vec<&Value> = rows.iter().map(|r| &r.2).collect();
        match f {
            AggFn::Count => Value::I64(v.len() as i64),
            AggFn::First => v[0].clone(),
            AggFn::Latest => v[v.len() - 1].clone(),
            AggFn::Min => (*v
                .iter()
                .min_by_key(|x| match x {
                    Value::I64(i) => *i,
                    Value::F64(x) => *x as i64,
                    other => panic!("{other:?}"),
                })
                .unwrap())
            .clone(),
            AggFn::Max => (*v
                .iter()
                .max_by_key(|x| match x {
                    Value::I64(i) => *i,
                    Value::F64(x) => *x as i64,
                    other => panic!("{other:?}"),
                })
                .unwrap())
            .clone(),
            AggFn::Sum => match v[0] {
                Value::I64(_) => Value::I64(
                    v.iter()
                        .map(|x| match x {
                            Value::I64(i) => *i,
                            other => panic!("{other:?}"),
                        })
                        .sum(),
                ),
                Value::F64(_) => Value::F64(
                    v.iter()
                        .map(|x| match x {
                            Value::F64(x) => *x,
                            other => panic!("{other:?}"),
                        })
                        .sum(),
                ),
                other => panic!("{other:?}"),
            },
            AggFn::Avg => match v[0] {
                Value::I64(_) => Value::F64(
                    v.iter()
                        .map(|x| match x {
                            Value::I64(i) => *i as f64,
                            other => panic!("{other:?}"),
                        })
                        .sum::<f64>()
                        / v.len() as f64,
                ),
                Value::F64(_) => Value::F64(
                    v.iter()
                        .map(|x| match x {
                            Value::F64(x) => *x,
                            other => panic!("{other:?}"),
                        })
                        .sum::<f64>()
                        / v.len() as f64,
                ),
                other => panic!("{other:?}"),
            },
        }
    };
    for f in [
        AggFn::Sum,
        AggFn::Avg,
        AggFn::Min,
        AggFn::Max,
        AggFn::Count,
        AggFn::First,
        AggFn::Latest,
    ] {
        let got = drain(
            &mut kernel,
            "log",
            CursorFilter::default(),
            Some(CursorKernel::Aggregate { f }),
            1,
        )
        .expect("the kernel");
        let want: Vec<(u32, u64, u64, Value)> = cells
            .iter()
            .map(|(node, rows)| {
                let value = fold(f, rows);
                let is_cell = matches!(f, AggFn::First | AggFn::Latest);
                let (k, lsn) = if is_cell {
                    (
                        rows[if f == AggFn::First { 0 } else { rows.len() - 1 }].0,
                        rows[if f == AggFn::First { 0 } else { rows.len() - 1 }].1,
                    )
                } else {
                    (
                        rows.last().unwrap().0,
                        rows.iter().map(|r| r.1).max().unwrap(),
                    )
                };
                (*node, k, lsn, value)
            })
            .collect();
        assert_eq!(got, want, "{f:?} over log");
    }
    // An F64 column: avg and sum in f64.
    for f in [AggFn::Sum, AggFn::Avg, AggFn::Max] {
        let got = drain(
            &mut kernel,
            "reading",
            CursorFilter::default(),
            Some(CursorKernel::Aggregate { f }),
            2,
        )
        .expect("the kernel");
        let want: Vec<Value> = f64s.values().map(|rows| fold(f, rows)).collect();
        assert_eq!(
            got.iter().map(|r| r.3.clone()).collect::<Vec<_>>(),
            want,
            "{f:?} over reading"
        );
    }
    // Strings: min / max by order, count, first, latest — but never a sum.
    // `note` reaches the task type through a set of its own (DEC-08).
    let (_dir, mut kernel, _project, tasks) = open("kernels-aggregate-strings");
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![
                    lattice_schema::txn::SchemaOp::CreateAttribute(
                        lattice_schema::entities::AttributeDef {
                            key: key("note"),
                            attr_type: lattice_schema::entities::AttrType::Vector {
                                elem: lattice_schema::entities::ElemType::Scalar(
                                    lattice_schema::entities::ScalarType::String,
                                ),
                            },
                            required: false,
                            default: None,
                            codec_override: None,
                            monotonicity: lattice_schema::entities::Monotonicity::None,
                            write_scope: None,
                        },
                    ),
                    lattice_schema::txn::SchemaOp::CreateAttributeSet(
                        lattice_schema::entities::AttributeSet {
                            key: key("notes"),
                            kind: lattice_schema::entities::SetKind::TableSet,
                            members: vec![key("note")],
                            write_scope: None,
                        },
                    ),
                    lattice_schema::txn::SchemaOp::AlterNodeType {
                        type_key: key("task"),
                        add_sets: vec![key("notes")],
                        remove_sets: vec![],
                    },
                ],
            },
        )
        .expect("a notes set on the task type");
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: tasks[0],
                set: key("notes"),
                rows: (1..=3i64)
                    .map(|i| Row {
                        k_skip: 0,
                        cells: vec![(key("note"), Value::str(format!("n{i}")).expect("note"))],
                    })
                    .collect(),
            },
        )
        .expect("append notes");
    let got = drain(
        &mut kernel,
        "note",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Min }),
        1,
    )
    .expect("min");
    assert_eq!(got[0].3, Value::str("n1").unwrap(), "the least string");
    let got = drain(
        &mut kernel,
        "note",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Max }),
        1,
    )
    .expect("max");
    assert_eq!(got[0].3, Value::str("n3").unwrap(), "the greatest string");
    let got = drain(
        &mut kernel,
        "note",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::First }),
        1,
    )
    .expect("first");
    assert_eq!(
        (got[0].1, got[0].3.clone()),
        (0, Value::str("n1").unwrap()),
        "the first cell, with its own k"
    );
    let err = drain(
        &mut kernel,
        "note",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Sum }),
        1,
    )
    .expect_err("no sum of strings");
    assert_eq!(err.code, codes::INVALID_KIND_PARAMS, "{err}");
    assert!(
        format!("{} {}", err.hint, err.detail).contains("count | first | latest"),
        "the hint names what applies: {err}"
    );
}

/// The kernel folds what the cursor would return: a `k` filter narrows the
/// cells first.
#[test]
fn a_filter_applies_before_the_kernel() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-filter");
    shape(&mut kernel, &tasks);
    let filter = CursorFilter {
        k: Some((1, 3)),
        value: None,
    };
    let cells = cells_per_node(&mut kernel, "log", filter.clone());
    let got = drain(
        &mut kernel,
        "log",
        filter.clone(),
        Some(CursorKernel::LatestPerNode),
        1,
    )
    .expect("the kernel");
    let want: Vec<(u32, u64, u64, Value)> = cells
        .iter()
        .map(|(node, rows)| {
            (
                *node,
                rows.last().unwrap().0,
                rows.last().unwrap().1,
                rows.last().unwrap().2.clone(),
            )
        })
        .collect();
    assert_eq!(got, want);
    assert!(
        got.iter().all(|r| (1..=3).contains(&r.1)),
        "the latest cell INSIDE the range: {got:?}"
    );
}

/// A sum that does not fit is refused — and the kernel stays healthy, the
/// cursor stays usable.
#[test]
fn a_sum_that_does_not_fit_is_refused_and_nothing_else_happens() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-overflow");
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: tasks[0],
                set: key("task_table"),
                rows: vec![
                    Row {
                        k_skip: 0,
                        cells: vec![(key("log"), Value::I64(i64::MAX))],
                    },
                    Row {
                        k_skip: 0,
                        cells: vec![(key("log"), Value::I64(1))],
                    },
                ],
            },
        )
        .expect("append");
    let err = drain(
        &mut kernel,
        "log",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Sum }),
        1,
    )
    .expect_err("overflow");
    assert_eq!(err.code, codes::LIMIT_EXCEEDED, "{err}");
    assert!(err.hint.contains("does not fit i64"), "{err}");
    let count = drain(
        &mut kernel,
        "log",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Count }),
        1,
    )
    .expect("the kernel still serves reads");
    assert_eq!(count[0].3, Value::I64(2));
    // …and still takes writes.
    append(&mut kernel, tasks[1], &[5], 0);
}

/// MCT-4.3, kernel form: a node with a huge vector yields at most N cells
/// from `top_k`; the count and the latest key come from `aggregate` —
/// `cells_head`'s three facts.
#[test]
fn mct_4_3_a_huge_vector_yields_at_most_n_cells() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-huge");
    const N: u64 = 100_000;
    for chunk in 0..10u64 {
        let rows: Vec<Row> = (0..N / 10)
            .map(|i| {
                let k = chunk * (N / 10) + i;
                Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(k as i64))],
                }
            })
            .collect();
        kernel
            .execute(
                0,
                &subject(),
                &Command::RowAppend {
                    node: tasks[0],
                    set: key("task_table"),
                    rows,
                },
            )
            .expect("append");
    }
    let head = drain(
        &mut kernel,
        "log",
        CursorFilter::default(),
        Some(CursorKernel::TopK {
            k: 16,
            direction: Direction::Greatest,
        }),
        16,
    )
    .expect("cells_head");
    assert_eq!(head.len(), 16, "≤ N cells");
    assert_eq!(head[0].1, N - 16);
    assert_eq!(head[15].1, N - 1, "the latest k");
    let count = drain(
        &mut kernel,
        "log",
        CursorFilter::default(),
        Some(CursorKernel::Aggregate { f: AggFn::Count }),
        1,
    )
    .expect("total_count");
    assert_eq!(count[0].3, Value::I64(N as i64), "total_count");
    assert_eq!(count[0].1, N - 1, "latest_k rides on the aggregate row");
}

/// The same answers from the staging tail and from parts after a checkpoint.
#[test]
fn the_kernels_read_the_tail_and_the_parts_alike() {
    let (_dir, mut kernel, _project, tasks) = open("kernels-parts");
    shape(&mut kernel, &tasks);
    let answers = |kernel: &mut Kernel| -> Vec<Vec<(u32, u64, u64, Value)>> {
        [
            CursorKernel::LatestPerNode,
            CursorKernel::TopK {
                k: 3,
                direction: Direction::Least,
            },
            CursorKernel::Aggregate { f: AggFn::Sum },
        ]
        .into_iter()
        .map(|ker| drain(kernel, "log", CursorFilter::default(), Some(ker), 2).expect("the kernel"))
        .collect()
    };
    let tail = answers(&mut kernel);
    kernel.checkpoint().expect("checkpoint");
    let parts = answers(&mut kernel);
    assert_eq!(tail, parts, "staging and parts: one answer");

    // A part's cell and a staged one at the SAME key: the staged one is the
    // newer write, and the kernel folds that one.
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: tasks[0],
                attr: key("amount"),
                value: Value::I64(5),
            },
        )
        .expect("amount");
    kernel.checkpoint().expect("checkpoint");
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: tasks[0],
                attr: key("amount"),
                value: Value::I64(50),
            },
        )
        .expect("raised (increasing)");
    for (f, want) in [(AggFn::Latest, 50), (AggFn::Sum, 50), (AggFn::Count, 1)] {
        let got = drain(
            &mut kernel,
            "amount",
            CursorFilter::default(),
            Some(CursorKernel::Aggregate { f }),
            1,
        )
        .expect("the kernel");
        assert_eq!(got.len(), 1, "one node holds `amount`: {got:?}");
        assert_eq!(
            (got[0].0, got[0].3.clone()),
            (tasks[0].0, Value::I64(want)),
            "{f:?}"
        );
    }
}
