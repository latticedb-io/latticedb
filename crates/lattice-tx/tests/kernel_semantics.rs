//! T-317 acceptance, kernel level — the attribute and evolution semantics of
//! SPEC-01 §4–§7, §13, §16 driven through the assembled kernel. Until this
//! suite only three of these ids were named by any test.
//!
//! - enum lifecycle (§4): a value a live cell holds is not removable; bounds;
//!   the drain of an unused value;
//! - records (§5): a field a rule counts, or a live cell holds, is not
//!   removable until the reference is gone;
//! - the key axis (§6): row append alignment on the write side, the
//!   append-only axis, a sparse key type with irregular keys;
//! - AttributeDef (§7): the monotone guard, locks that follow state;
//! - the predicate whitelist (§13) and the journal-time form;
//! - guarded evolution (§16): tightening binds future writes only — a
//!   deprecated enum value, state or node type stops NEW use and touches
//!   nothing that exists; R13 against live data; replay across epochs;
//! - journal time (SPEC-03 §9.12): `ADVANCE_TIME` is monotone, a deadline
//!   fires through the journal as a timer-authored `ACTION`, replay and a
//!   checkpoint both reproduce `logical_us` and every cell's place on it.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::{RecordValue, Value};
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_storage::journal::{self, RecordKind};
use lattice_tx::read::KeyScope;
use lattice_tx::{
    AlignedCell, Command, Kernel, KernelError, Read, ReadReply, Record, RecordData, Reply, Row,
    codes,
};

type Refusal = Result<Reply, KernelError>;

fn schema(kernel: &mut Kernel, ops: Vec<SchemaOp>) -> Refusal {
    kernel.execute(0, &subject(), &Command::SchemaTxn { ops })
}

fn create(
    kernel: &mut Kernel,
    node_type: &str,
    parent: Option<NodeId>,
    attrs: Vec<(&str, Value)>,
) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent,
                attrs: attrs.into_iter().map(|(k, v)| (key(k), v)).collect(),
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn set(kernel: &mut Kernel, node: NodeId, attr: &str, value: Value) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::AttrSet {
            node,
            attr: key(attr),
            value,
        },
    )
}

fn action(kernel: &mut Kernel, node: NodeId, transition: &str) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Action {
            node,
            transition: key(transition),
            actor: ActorClass::Human,
            payload: None,
        },
    )
}

/// The command was refused with `code`, and the message says each of `needles`.
fn refused(result: Refusal, code: u16, needles: &[&str]) -> KernelError {
    let err = result
        .err()
        .unwrap_or_else(|| panic!("expected a {code:#06x} refusal"));
    assert_eq!(err.code, code, "{err}");
    for needle in needles {
        assert!(
            format!("{} {}", err.hint, err.detail).contains(needle),
            "the message says {needle:?}: {err}"
        );
    }
    err
}

fn epoch(kernel: &Kernel) -> u64 {
    kernel.state().schema.catalog.schema_epoch
}

fn attribute(k: &str, ty: AttrType, monotonicity: Monotonicity) -> SchemaOp {
    SchemaOp::CreateAttribute(AttributeDef {
        key: key(k),
        attr_type: ty,
        required: false,
        default: None,
        codec_override: None,
        monotonicity,
        write_scope: None,
    })
}

fn record(fields: &[(usize, Value)]) -> Value {
    Value::Record(RecordValue::from_pairs(fields).expect("record"))
}

fn string(text: &str) -> Value {
    Value::str(text).expect("str")
}

/// The node's view through NODE_READ.
fn node_view(kernel: &mut Kernel, node: NodeId) -> lattice_tx::NodeView {
    match kernel.read(0, &Read::NodeRead { node }).expect("node read") {
        ReadReply::Node(view) => view,
        other => panic!("expected a node view, got {other:?}"),
    }
}

fn scalar<'a>(view: &'a lattice_tx::NodeView, attr: &str) -> &'a Value {
    &view
        .scalars
        .iter()
        .find(|(k, _)| k.as_str() == attr)
        .unwrap_or_else(|| panic!("scalar `{attr}` in the view"))
        .1
}

/// Every `(k, value)` of one vector of one node, ascending.
fn vector_cells(kernel: &mut Kernel, node: NodeId, attr: &str) -> Vec<(u64, Value)> {
    let opened = kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key(attr),
                selector: lattice_tx::Selector::Subtree(node),
                filter: Default::default(),
                kernel: None,
            },
        )
        .expect("open");
    let ReadReply::Cursor(id) = opened else {
        panic!("expected a cursor id");
    };
    let mut out = Vec::new();
    loop {
        let reply = kernel
            .read(
                0,
                &Read::CursorFetch {
                    cursor: id,
                    budget: lattice_tx::Budget {
                        rows: 16,
                        bytes: 1 << 20,
                    },
                },
            )
            .expect("fetch");
        let ReadReply::Batch(batch) = reply else {
            panic!("expected a batch");
        };
        out.extend(batch.rows.iter().map(|r| (r.k, r.value.clone())));
        if !batch.remaining {
            break;
        }
    }
    kernel
        .read(0, &Read::CursorClose { cursor: id })
        .expect("close");
    out
}

fn open_fixture(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops()).expect("fixture schema");
    (dir, kernel)
}

// -- SPEC-01 §4: EnumType ------------------------------------------------------

/// SGT-4.1: add a value, write a cell with it, try to remove it — the drain
/// discipline first, then the live cell; once the cell is drained the
/// removal succeeds and the journal replays to the same catalog.
#[test]
fn sgt_4_1_an_enum_value_a_live_cell_holds_cannot_be_removed() {
    let (dir, mut kernel) = open_fixture("sgt-4-1");
    let add = SchemaOp::AddEnumValue {
        enum_key: key("prio"),
        value: key("urgent"),
    };
    schema(&mut kernel, vec![add]).expect("add value");
    assert_eq!(epoch(&kernel), 2);
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("prio", Value::Enum(2))],
    );

    let remove = SchemaOp::RemoveEnumValue {
        enum_key: key("prio"),
        value: key("urgent"),
    };
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["R13_DRAIN", "deprecated before removal"],
    );
    assert_eq!(epoch(&kernel), 2, "nothing changed");

    schema(
        &mut kernel,
        vec![SchemaOp::DeprecateEnumValue {
            enum_key: key("prio"),
            value: key("urgent"),
        }],
    )
    .expect("deprecate");
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["held by 1 live cell", "node", "`prio`"],
    );
    assert_eq!(epoch(&kernel), 3, "the catalog did not move");

    // The drain: the cell leaves the value — then the removal goes through.
    set(&mut kernel, task, "prio", Value::Enum(0)).expect("drain the cell");
    schema(&mut kernel, vec![remove]).expect("remove after the drain");
    let values: Vec<&str> = kernel.state().catalog().enums[&key("prio")]
        .values
        .iter()
        .map(Key::as_str)
        .collect();
    assert_eq!(values, ["low", "high"], "the value is gone");

    let before = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        digest(reopened.state()),
        before,
        "the whole history replays"
    );
    assert_eq!(
        reopened.state().catalog().enums[&key("prio")].values.len(),
        2
    );
    reopened.close().expect("close");
}

/// SGT-4.2: an enum holds at most 256 values — the constructor and the kernel.
#[test]
fn sgt_4_2_an_enum_may_not_exceed_256_values() {
    let too_many: Vec<Key> = (0..257).map(|i| key(&format!("v{i}"))).collect();
    assert!(
        EnumType::new(key("big"), too_many).is_err(),
        "257 at creation"
    );

    let dir = test_dir("sgt-4-2");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let values: Vec<Key> = (0..256).map(|i| key(&format!("v{i}"))).collect();
    schema(
        &mut kernel,
        vec![SchemaOp::CreateEnum(
            EnumType::new(key("big"), values).expect("256 fit"),
        )],
    )
    .expect("a full enum");
    let full = epoch(&kernel);
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::AddEnumValue {
                enum_key: key("big"),
                value: key("one_more"),
            }],
        ),
        codes::SCHEMA,
        &["op[0]"],
    );
    assert_eq!(epoch(&kernel), full, "the catalog did not move");
    assert_eq!(
        kernel.state().catalog().enums[&key("big")].values.len(),
        256
    );
    kernel.close().expect("close");
}

/// SGT-4.3: deprecate a value nothing uses, then remove it — it goes, and
/// the journal still replays every epoch it saw.
#[test]
fn sgt_4_3_an_unused_deprecated_value_drains_and_is_removed() {
    let (dir, mut kernel) = open_fixture("sgt-4-3");
    schema(
        &mut kernel,
        vec![
            SchemaOp::AddEnumValue {
                enum_key: key("prio"),
                value: key("later"),
            },
            SchemaOp::DeprecateEnumValue {
                enum_key: key("prio"),
                value: key("later"),
            },
        ],
    )
    .expect("add and deprecate in one txn");
    assert_eq!(epoch(&kernel), 2);
    // No cell and no rule names it: one txn is enough — deprecate → drain → remove.
    schema(
        &mut kernel,
        vec![SchemaOp::RemoveEnumValue {
            enum_key: key("prio"),
            value: key("later"),
        }],
    )
    .expect("remove the unused value");
    assert_eq!(epoch(&kernel), 3);
    let values: Vec<&str> = kernel.state().catalog().enums[&key("prio")]
        .values
        .iter()
        .map(Key::as_str)
        .collect();
    assert_eq!(values, ["low", "high"]);

    let before = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(digest(reopened.state()), before, "the history is intact");
    assert_eq!(epoch(&reopened), 3, "and every epoch replays");
    reopened.close().expect("close");
}

// -- SPEC-01 §5: RecordType ----------------------------------------------------

/// SGT-5.4: a field a NamedRule counts is `R13_IN_USE`; after the rule is
/// gone, a field a live CELL still holds is too; after the drain it goes —
/// and cells written on the way still replay.
#[test]
fn sgt_5_4_a_field_still_referenced_cannot_be_removed_until_it_is_not() {
    let (dir, mut kernel) = open_fixture("sgt-5-4");
    schema(
        &mut kernel,
        vec![SchemaOp::CreateRule(NamedRule {
            key: key("has_note"),
            form: PredicateForm::CellFieldCountGte {
                attr: key("evidence"),
                field: key("f1"),
                value: string("x"),
                min: 1,
            },
        })],
    )
    .expect("rule");
    let remove = SchemaOp::RemoveRecordField {
        record_key: key("evidence"),
        field: key("f1"),
    };
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["rule `has_note`"],
    );
    schema(
        &mut kernel,
        vec![SchemaOp::RemoveRule {
            rule_key: key("has_note"),
        }],
    )
    .expect("drop the rule");

    // Now a live cell holds the field: the catalog alone would allow it.
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![(
            "evidence",
            record(&[(0, Value::I64(7)), (1, string("a note"))]),
        )],
    );
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["present in 1 live cell"],
    );

    // Drain: the cell gives the field up.
    set(&mut kernel, task, "evidence", record(&[(0, Value::I64(7))])).expect("drain");
    schema(&mut kernel, vec![remove]).expect("remove after the drain");
    let fields: Vec<&str> = kernel.state().catalog().records[&key("evidence")]
        .fields
        .iter()
        .map(|(f, _)| f.as_str())
        .collect();
    assert_eq!(fields, ["f0"], "only the first field is declared now");

    let before = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        digest(reopened.state()),
        before,
        "the cell that had the field replays"
    );
    reopened.close().expect("close");
}

// -- SPEC-01 §6: the key axis --------------------------------------------------

/// SGT-6.1, the write side: one row append puts every addressed vector of the
/// set at the same `k` and leaves the unaddressed ones absent there.
#[test]
fn sgt_6_1_a_row_append_aligns_the_addressed_vectors_and_leaves_the_rest_absent() {
    let (_dir, mut kernel) = open_fixture("sgt-6-1");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: task,
                set: key("task_table"),
                rows: vec![
                    Row {
                        k_skip: 0,
                        cells: vec![
                            (key("log"), Value::I64(1)),
                            (key("reading"), Value::F64(1.5)),
                        ],
                    },
                    Row {
                        k_skip: 0,
                        cells: vec![(key("log"), Value::I64(2))],
                    },
                    Row {
                        k_skip: 0,
                        cells: vec![(key("reading"), Value::F64(3.5))],
                    },
                ],
            },
        )
        .expect("row append");
    let view = node_view(&mut kernel, task);
    let log = view
        .vectors
        .iter()
        .find(|v| v.attr == key("log"))
        .expect("log");
    let reading = view
        .vectors
        .iter()
        .find(|v| v.attr == key("reading"))
        .expect("reading");
    assert_eq!((log.count, log.first_k, log.last_k), (2, Some(0), Some(1)));
    assert_eq!(
        (reading.count, reading.first_k, reading.last_k),
        (2, Some(0), Some(2))
    );

    let opened = kernel
        .read(
            0,
            &Read::SharedCursorOpen {
                key_type: key("ordinal"),
                attrs: Some(vec![key("log"), key("reading")]),
                scope: KeyScope::Node(task),
                filter: Default::default(),
            },
        )
        .expect("open");
    let ReadReply::Cursor(id) = opened else {
        panic!("expected a cursor id");
    };
    let reply = kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor: id,
                budget: lattice_tx::Budget {
                    rows: 16,
                    bytes: 1 << 20,
                },
            },
        )
        .expect("fetch");
    let ReadReply::AlignedBatch(batch) = reply else {
        panic!("expected an aligned batch");
    };
    let shape: Vec<(u64, Vec<Option<i64>>)> = batch
        .rows
        .iter()
        .map(|row| {
            (
                row.k,
                row.cells
                    .iter()
                    .map(|cell| {
                        cell.as_ref().and_then(|c: &AlignedCell| match c.value {
                            Value::I64(v) => Some(v),
                            Value::F64(v) => Some(v as i64),
                            _ => None,
                        })
                    })
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            (0, vec![Some(1), Some(1)]),
            (1, vec![Some(2), None]),
            (2, vec![None, Some(3)])
        ],
        "one row per k, absent where a vector has no cell"
    );
    assert_eq!(batch.schema.columns.len(), 2);
    kernel.close().expect("close");
}

/// SGT-6.3: a write at or below the greatest `k` is `NOT_APPENDABLE`, and
/// not a byte of the existing cells changes.
#[test]
fn sgt_6_3_a_write_below_the_greatest_k_is_refused_and_changes_nothing() {
    let (_dir, mut kernel) = open_fixture("sgt-6-3");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    let append = |kernel: &mut Kernel, cells: Vec<(u64, Value)>| {
        kernel.execute(
            0,
            &subject(),
            &Command::CellsAppend {
                node: task,
                attr: key("log"),
                cells,
            },
        )
    };
    append(&mut kernel, vec![(0, Value::I64(1)), (1, Value::I64(2))]).expect("append");
    let before = digest(kernel.state());
    refused(
        append(&mut kernel, vec![(1, Value::I64(3))]),
        codes::NOT_APPENDABLE,
        &["current max k is 1"],
    );
    refused(
        append(&mut kernel, vec![(0, Value::I64(9))]),
        codes::NOT_APPENDABLE,
        &["current max k is 1"],
    );
    refused(
        append(&mut kernel, vec![(5, Value::I64(5)), (5, Value::I64(6))]),
        codes::NOT_APPENDABLE,
        &["not above current max"],
    );
    assert_eq!(
        digest(kernel.state()),
        before,
        "cells, values and LSNs are byte-identical"
    );
    assert_eq!(
        vector_cells(&mut kernel, task, "log"),
        vec![(0, Value::I64(1)), (1, Value::I64(2))]
    );
    kernel.close().expect("close");
}

/// SGT-6.4: a node type on a sparse key type takes explicit, irregular keys;
/// reads return exactly the cells that exist, in order — nothing fills the
/// gaps, and a row append lands one past the greatest key.
#[test]
fn sgt_6_4_a_sparse_key_type_takes_irregular_keys_and_reads_back_only_what_exists() {
    let dir = test_dir("sgt-6-4");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(
        &mut kernel,
        vec![
            SchemaOp::CreateGraph(GraphSchema {
                key: key("pm"),
                display_name: "Sparse".into(),
                created_at_us: 0,
            }),
            SchemaOp::CreateKeyType(KeyTypeDef {
                key: key("sparse_seq"),
                density: Density::Sparse,
                axis: AxisKind::Ordinal,
            }),
            attribute(
                "v",
                AttrType::Vector {
                    elem: ElemType::Scalar(ScalarType::I64),
                },
                Monotonicity::None,
            ),
            SchemaOp::CreateAttributeSet(AttributeSet {
                key: key("tbl"),
                kind: SetKind::TableSet,
                members: vec![key("v")],
                write_scope: None,
            }),
            SchemaOp::CreateStateModel(
                StateModel::new(
                    key("m"),
                    ModelClass::Endless,
                    vec![State {
                        key: key("live"),
                        name: "Live".into(),
                        success_terminal: false,
                        failure_terminal: false,
                    }],
                    key("live"),
                )
                .expect("model"),
            ),
            SchemaOp::CreateNodeType(NodeType {
                key: key("sample"),
                display_name: "Sample".into(),
                parent_type: None,
                state_model: key("m"),
                attribute_sets: vec![key("tbl")],
                key_type: key("sparse_seq"),
                state_locks: Vec::new(),
            }),
        ],
    )
    .expect("sparse schema");
    let node = create(&mut kernel, "sample", None, vec![]);
    let append = |kernel: &mut Kernel, cells: Vec<(u64, Value)>| {
        kernel.execute(
            0,
            &subject(),
            &Command::CellsAppend {
                node,
                attr: key("v"),
                cells,
            },
        )
    };
    append(
        &mut kernel,
        vec![
            (0, Value::I64(10)),
            (5, Value::I64(50)),
            (9, Value::I64(90)),
        ],
    )
    .expect("irregular keys, each above the greatest so far");
    refused(
        append(&mut kernel, vec![(9, Value::I64(91))]),
        codes::NOT_APPENDABLE,
        &["current max k is 9"],
    );
    assert_eq!(
        vector_cells(&mut kernel, node, "v"),
        vec![
            (0, Value::I64(10)),
            (5, Value::I64(50)),
            (9, Value::I64(90))
        ],
        "sorted present cells only"
    );
    let view = node_view(&mut kernel, node);
    let v = view.vectors.first().expect("one vector");
    assert_eq!((v.count, v.first_k, v.last_k), (3, Some(0), Some(9)));

    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node,
                set: key("tbl"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("v"), Value::I64(100))],
                }],
            },
        )
        .expect("row append");
    assert_eq!(
        vector_cells(&mut kernel, node, "v")
            .last()
            .map(|(k, value)| (*k, value.clone())),
        Some((10, Value::I64(100))),
        "one past the greatest key — the gaps stay gaps"
    );
    kernel.close().expect("close");
}

// -- SPEC-01 §7: AttributeDef --------------------------------------------------

/// SGT-7.1: an attribute declared `increasing` refuses a lower value and
/// takes a higher one.
#[test]
fn sgt_7_1_a_monotone_attribute_refuses_a_write_against_its_direction() {
    let (_dir, mut kernel) = open_fixture("sgt-7-1");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("amount", Value::I64(5))],
    );
    refused(
        set(&mut kernel, task, "amount", Value::I64(3)),
        codes::NOT_MONOTONE,
        &[],
    );
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "amount"),
        &Value::I64(5)
    );
    set(&mut kernel, task, "amount", Value::I64(12)).expect("higher is taken");
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "amount"),
        &Value::I64(12)
    );
    kernel.close().expect("close");
}

/// SGT-7.3: attribute locking is a consequence of state — the type maps one
/// state to one writable set; a transition into that state narrows the
/// writes, a transition out widens them, and no lock is ever edited.
#[test]
fn sgt_7_3_locks_follow_state() {
    let (_dir, mut kernel) = open_fixture("sgt-7-3");
    // `sealed_task` (fixture): while `running`, only `task_table` is writable.
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "sealed_task",
        Some(project),
        vec![("title", string("sealed"))],
    );
    set(&mut kernel, task, "title", string("in open")).expect("no lock in `open`");
    action(&mut kernel, task, "start").expect("open → running");
    refused(
        set(&mut kernel, task, "title", string("locked")),
        codes::FORBIDDEN,
        &["state lock", "`running`"],
    );
    refused(
        set(&mut kernel, task, "amount", Value::I64(1)),
        codes::FORBIDDEN,
        &["state lock"],
    );
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: task,
                set: key("task_table"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(1))],
                }],
            },
        )
        .expect("the writable set takes the write");
    action(&mut kernel, task, "fail").expect("running → failed");
    set(&mut kernel, task, "title", string("unlocked")).expect("out of the locked state");
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "title"),
        &string("unlocked")
    );
    kernel.close().expect("close");
}

// -- SPEC-01 §13: predicates ---------------------------------------------------

/// SGT-13.1: the whitelist is closed. A form outside it cannot be built — the
/// registry is a Rust enum — so what the kernel can still see go wrong is a
/// rule that does not exist: a transition naming one is refused at commit.
/// Every whitelisted form (§13, 1–9) is accepted — over attributes that
/// declare the monotonicity §7 asks for (SGT-13.2).
#[test]
fn sgt_13_1_the_whitelist_is_closed_and_rules_are_referenced_by_key() {
    let (_dir, mut kernel) = open_fixture("sgt-13-1");
    schema(
        &mut kernel,
        vec![attribute(
            "label",
            AttrType::Scalar(ScalarType::String),
            Monotonicity::Increasing,
        )],
    )
    .expect("a monotone string attribute");
    let forms: Vec<NamedRule> = vec![
        (
            "r_cmp",
            PredicateForm::AttrCmp {
                attr: key("label"),
                op: CmpOp::Eq,
                value: string("x"),
            },
        ),
        (
            "r_present",
            PredicateForm::AttrPresent { attr: key("title") },
        ),
        (
            "r_count",
            PredicateForm::CellCountGte {
                attr: key("log"),
                k: 1,
            },
        ),
        (
            "r_field",
            PredicateForm::CellFieldCountGte {
                attr: key("evidence"),
                field: key("f1"),
                value: string("x"),
                min: 1,
            },
        ),
        (
            "r_latest",
            PredicateForm::LatestCmp {
                attr: key("amount"),
                op: CmpOp::Gte,
                value: Value::I64(1),
            },
        ),
        (
            "r_epoch",
            PredicateForm::EpochGte {
                attr: key("amount"),
                age_us: 1_000,
            },
        ),
        (
            "r_children",
            PredicateForm::ChildrenState {
                success: true,
                expect_all: true,
            },
        ),
        (
            "r_member",
            PredicateForm::SetMember {
                attr: key("prio"),
                values: vec![Value::Enum(0), Value::Enum(1)],
            },
        ),
        (
            "r_streq",
            PredicateForm::StrEq {
                attr: key("label"),
                value: "x".into(),
            },
        ),
        (
            "r_prefix",
            PredicateForm::StrPrefix {
                attr: key("label"),
                value: "x".into(),
            },
        ),
    ]
    .into_iter()
    .map(|(k, form)| NamedRule { key: key(k), form })
    .collect();
    let count = forms.len();
    let ops: Vec<SchemaOp> = forms.into_iter().map(SchemaOp::CreateRule).collect();
    schema(&mut kernel, ops).expect("every whitelisted form");
    assert_eq!(
        kernel.state().catalog().rules.len(),
        3 + count,
        "the three fixture rules plus one per whitelisted form"
    );

    let before = epoch(&kernel);
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::AddTransition(
                Transition::new(
                    key("bogus"),
                    key("task_flow"),
                    key("open"),
                    key("running"),
                    vec![key("no_such_rule")],
                    vec![ActorClass::Human],
                    None,
                    TransitionTiming::default(),
                    Vec::new(),
                )
                .expect("shape"),
            )],
        ),
        codes::SCHEMA,
        &["no_such_rule"],
    );
    assert_eq!(epoch(&kernel), before);
    kernel.close().expect("close");
}

// -- SPEC-01 §16: guarded evolution -------------------------------------------

/// SGT-16.4: tightening binds future writes only. A deprecated enum value,
/// state or node type refuses NEW use — a cell, an entering action, a new
/// node — and nothing that exists changes: cells keep their values, nodes
/// leave the deprecated state, existing nodes still take writes.
#[test]
fn sgt_16_4_tightening_binds_future_writes_only() {
    let (_dir, mut kernel) = open_fixture("sgt-16-4");
    let project = create(&mut kernel, "project", None, vec![("prio", Value::Enum(1))]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("prio", Value::Enum(1)), ("title", string("t"))],
    );
    let child = create(
        &mut kernel,
        "subtask",
        Some(task),
        vec![("title", string("c"))],
    );
    action(&mut kernel, task, "start").expect("running");

    schema(
        &mut kernel,
        vec![
            SchemaOp::DeprecateEnumValue {
                enum_key: key("prio"),
                value: key("high"),
            },
            SchemaOp::DeprecateState {
                model_key: key("task_flow"),
                state_key: key("done"),
            },
            SchemaOp::DeprecateNodeType {
                type_key: key("subtask"),
            },
        ],
    )
    .expect("three deprecations, one epoch");
    assert_eq!(epoch(&kernel), 2);

    // Enum value: no new cell may hold it; the cells that hold it are untouched.
    refused(
        set(&mut kernel, child, "prio", Value::Enum(1)),
        codes::SCHEMA,
        &["value `high` of `prio` is deprecated", "still in use: low"],
    );
    assert_eq!(
        scalar(&node_view(&mut kernel, project), "prio"),
        &Value::Enum(1)
    );
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "prio"),
        &Value::Enum(1)
    );
    set(&mut kernel, child, "prio", Value::Enum(0)).expect("a value still in use is fine");

    // State: no transition enters it; the node in `running` still moves.
    refused(
        action(&mut kernel, task, "complete"),
        codes::SCHEMA,
        &["state `done` of model `task_flow` is deprecated"],
    );
    refused(
        action(&mut kernel, task, "close"),
        codes::SCHEMA,
        &["deprecated"],
    );
    action(&mut kernel, task, "fail").expect("running → failed stays legal");

    // Node type: no new node of it; the existing one still takes writes.
    refused(
        kernel.execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("subtask"),
                parent: Some(task),
                attrs: vec![],
            },
        ),
        codes::SCHEMA,
        &["node type `subtask` is deprecated"],
    );
    set(&mut kernel, child, "title", string("still writable"))
        .expect("existing nodes are untouched");

    let nodes = kernel.state().arrays().len();
    assert!(nodes >= 3);
    kernel.close().expect("close");
}

/// R13 against live data: a state a live node occupies is not removable; once
/// the node has left, the catalog's own references are what block.
#[test]
fn r13_a_state_a_live_node_occupies_cannot_be_removed() {
    let (_dir, mut kernel) = open_fixture("r13-state");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("t"))],
    );
    action(&mut kernel, task, "start").expect("running");
    schema(
        &mut kernel,
        vec![SchemaOp::DeprecateState {
            model_key: key("task_flow"),
            state_key: key("running"),
        }],
    )
    .expect("deprecate `running`");
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveState {
                model_key: key("task_flow"),
                state_key: key("running"),
            }],
        ),
        codes::R13_IN_USE,
        &["occupied by 1 node"],
    );
    action(&mut kernel, task, "fail").expect("the node leaves `running`");
    // No node occupies it now — but state codes are declaration-order
    // indices (ED-19): `running` is not the last state of its model, so
    // removing it would re-type every node in `done` or `failed`.
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveState {
                model_key: key("task_flow"),
                state_key: key("running"),
            }],
        ),
        codes::R13_IN_USE,
        &["R13_INDEX_STABILITY", "not the last declared state"],
    );
    kernel.close().expect("close");
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("copy dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

/// SGT-16.5: a log of schema transactions interleaved with the facts that use
/// them replays on fresh copies to the bit-identical catalog and state.
#[test]
fn sgt_16_5_replay_across_epochs_reproduces_the_catalog_and_the_state() {
    let dir = test_dir("sgt-16-5");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops()).expect("epoch 1: the fixture");

    let project = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let a = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("A")), ("amount", Value::I64(1))],
    );
    let b = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("B"))],
    );

    // Epoch 2: an enum value, an attribute attached to the live type, a rule,
    // an index, a role.
    schema(
        &mut kernel,
        vec![
            SchemaOp::AddEnumValue {
                enum_key: key("prio"),
                value: key("urgent"),
            },
            attribute(
                "estimate",
                AttrType::Scalar(ScalarType::Decimal {
                    precision: 10,
                    scale: 2,
                }),
                Monotonicity::None,
            ),
            SchemaOp::CreateAttributeSet(AttributeSet {
                key: key("task_cost"),
                kind: SetKind::ScalarSet,
                members: vec![key("estimate")],
                write_scope: None,
            }),
            SchemaOp::AlterNodeType {
                type_key: key("task"),
                add_sets: vec![key("task_cost")],
                remove_sets: vec![],
            },
            SchemaOp::CreateRule(NamedRule {
                key: key("is_urgent"),
                form: PredicateForm::SetMember {
                    attr: key("prio"),
                    values: vec![Value::Enum(2)],
                },
            }),
            SchemaOp::CreateIndex(IndexDef {
                key: key("tasks_by_state"),
                kind: IndexKind::ByState {
                    type_key: key("task"),
                },
            }),
            SchemaOp::CreateRole(Role {
                key: key("ops"),
                scopes: vec![Scope::InvokeAction],
            }),
        ],
    )
    .expect("epoch 2");
    set(&mut kernel, a, "prio", Value::Enum(2)).expect("uses the new value");
    set(
        &mut kernel,
        a,
        "estimate",
        Value::Decimal(lattice_core::value::Decimal::new(1250, 10, 2).expect("decimal")),
    )
    .expect("uses the new attribute");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Grant {
                grant: Grant {
                    role: key("ops"),
                    subject: "alice".into(),
                    target: GrantTarget::Graph(key("pm")),
                },
            },
        )
        .expect("uses the new role");
    assert_eq!(epoch(&kernel), 3, "a grant is a schema txn: one epoch");
    action(&mut kernel, a, "start").expect("running");

    // Epoch 4: a record field appears; a value and a state are deprecated.
    schema(
        &mut kernel,
        vec![
            SchemaOp::AddRecordField {
                record_key: key("evidence"),
                name: key("f2"),
                elem: ElemType::Scalar(ScalarType::I64),
            },
            SchemaOp::DeprecateEnumValue {
                enum_key: key("prio"),
                value: key("urgent"),
            },
            SchemaOp::DeprecateState {
                model_key: key("task_flow"),
                state_key: key("done"),
            },
        ],
    )
    .expect("epoch 3");
    set(
        &mut kernel,
        b,
        "evidence",
        record(&[(0, Value::I64(1)), (2, Value::I64(3))]),
    )
    .expect("the new field");
    refused(
        set(&mut kernel, b, "prio", Value::Enum(2)),
        codes::SCHEMA,
        &["deprecated"],
    );
    action(&mut kernel, b, "start").expect("running");

    // Epoch 5: the drain, then the removals; a rule and an index go.
    set(&mut kernel, a, "prio", Value::Enum(0)).expect("the drain");
    schema(
        &mut kernel,
        vec![
            // The rule goes first: it names the value (ops apply in order).
            SchemaOp::RemoveRule {
                rule_key: key("is_urgent"),
            },
            SchemaOp::RemoveEnumValue {
                enum_key: key("prio"),
                value: key("urgent"),
            },
            SchemaOp::DropIndex {
                index_key: key("tasks_by_state"),
            },
        ],
    )
    .expect("epoch 4");
    action(&mut kernel, a, "fail").expect("running → failed");
    set(&mut kernel, a, "amount", Value::I64(9)).expect("still a monotone write");
    // A grant is a schema txn too (SPEC-01 §14, §16): it cost epoch 3.
    assert_eq!(epoch(&kernel), 5);

    let state = digest(kernel.state());
    let catalog = format!("{:?}", kernel.state().schema.catalog);
    let deprecations = format!("{:?}", kernel.state().schema.deprecations);
    let ops = lattice_schema::opslog::encode_ops(&kernel.state().schema.ops_log.concat());
    kernel.close().expect("close");

    for copy in 0..3 {
        // Copies live beside the database — never inside it.
        let to = test_dir(&format!("sgt-16-5-copy{copy}"));
        copy_dir(&dir, &to);
        let reopened = Kernel::open(&to, options())
            .expect("replay on a fresh copy")
            .0;
        assert_eq!(epoch(&reopened), 5, "copy {copy}: every epoch replays");
        assert_eq!(digest(reopened.state()), state, "copy {copy}: the state");
        assert_eq!(
            format!("{:?}", reopened.state().schema.catalog),
            catalog,
            "copy {copy}: the catalog"
        );
        assert_eq!(
            format!("{:?}", reopened.state().schema.deprecations),
            deprecations,
            "copy {copy}: the deprecations"
        );
        assert_eq!(
            lattice_schema::opslog::encode_ops(&reopened.state().schema.ops_log.concat()),
            ops,
            "copy {copy}: the op history"
        );
        reopened.close().expect("close");
        std::fs::remove_dir_all(&to).ok();
    }
}

// -- SPEC-01 §19 DEC-07 / DEC-08: the attribute lifecycle ----------------------

/// The three ops a live type and a deprecated attribute need (DEC-07/08):
/// an attribute, a set that holds it, the set attached to `task`.
fn estimate_ops() -> Vec<SchemaOp> {
    vec![
        attribute(
            "estimate",
            AttrType::Scalar(ScalarType::I64),
            Monotonicity::None,
        ),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("task_cost"),
            kind: SetKind::ScalarSet,
            members: vec![key("estimate")],
            write_scope: None,
        }),
        SchemaOp::AlterNodeType {
            type_key: key("task"),
            add_sets: vec![key("task_cost")],
            remove_sets: vec![],
        },
    ]
}

/// DEC-08: a set is attached to a live type and its existing nodes take
/// writes to the set's attributes at once — children too, they inherit it.
/// Detaching a set whose attributes have live cells — on the type or on a
/// descendant — is `R13_IN_USE`; one with none goes, and the type's nodes
/// lose the attribute. Unknown and unattached names are refused.
#[test]
fn dec_08_a_node_type_takes_and_gives_up_sets() {
    let (dir, mut kernel) = open_fixture("dec-08");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    refused(
        set(&mut kernel, task, "estimate", Value::I64(5)),
        codes::SCHEMA,
        &["not declared in the catalog"],
    );
    schema(&mut kernel, estimate_ops()).expect("attach `task_cost`");
    set(&mut kernel, task, "estimate", Value::I64(5)).expect("an existing node, a new attribute");
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "estimate"),
        &Value::I64(5)
    );

    let detach = |kernel: &mut Kernel, set: &str| {
        schema(
            kernel,
            vec![SchemaOp::AlterNodeType {
                type_key: key("task"),
                add_sets: vec![],
                remove_sets: vec![key(set)],
            }],
        )
    };
    refused(
        detach(&mut kernel, "task_cost"),
        codes::R13_IN_USE,
        &["task_cost", "1 live cell", "of: estimate"],
    );
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::AlterNodeType {
                type_key: key("task"),
                add_sets: vec![key("no_such_set")],
                remove_sets: vec![],
            }],
        ),
        codes::SCHEMA,
        &["attribute_set key `no_such_set` not found"],
    );
    refused(detach(&mut kernel, "task_cost"), codes::R13_IN_USE, &[]);

    // A child inherits the parent's sets: its cell is a use too.
    let child = create(&mut kernel, "subtask", Some(task), vec![]);
    set(&mut kernel, child, "estimate", Value::I64(9)).expect("inherited");
    set(&mut kernel, task, "estimate", Value::I64(6)).expect("still writable");
    refused(
        detach(&mut kernel, "task_cost"),
        codes::R13_IN_USE,
        &["2 live cell"],
    );

    // A set nothing wrote detaches cleanly; its attributes leave the type.
    detach(&mut kernel, "task_table").expect("no cell of `task_table` on any task");
    refused(
        kernel.execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: task,
                set: key("task_table"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(1))],
                }],
            },
        ),
        codes::SCHEMA,
        &["not part of type"],
    );
    refused(
        detach(&mut kernel, "task_table"),
        codes::SCHEMA,
        &["node_type_set key `task_table` not found"],
    );

    let before = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(digest(reopened.state()), before, "the new ops replay");
    let sets: Vec<&str> = reopened.state().catalog().node_types[&key("task")]
        .attribute_sets
        .iter()
        .map(Key::as_str)
        .collect();
    assert_eq!(sets, ["task_meta", "scores", "task_cost"]);
    reopened.close().expect("close");
}

/// DEC-07: deprecate, then remove. Deprecation stops new cells and touches
/// the ones that exist; removal is `R13_IN_USE` while a set references the
/// attribute or a live cell holds it; an attribute in no set, held by no
/// cell, goes — and the next attribute gets the next id (ids are never reused).
#[test]
fn dec_07_an_attribute_is_deprecated_then_removed() {
    let (dir, mut kernel) = open_fixture("dec-07");
    schema(&mut kernel, estimate_ops()).expect("attach `task_cost`");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    set(&mut kernel, task, "estimate", Value::I64(5)).expect("a cell");

    let remove = SchemaOp::RemoveAttribute {
        attr_key: key("estimate"),
    };
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["R13_DRAIN", "deprecated before removal"],
    );
    schema(
        &mut kernel,
        vec![SchemaOp::DeprecateAttribute {
            attr_key: key("estimate"),
        }],
    )
    .expect("deprecate");
    refused(
        set(&mut kernel, task, "estimate", Value::I64(6)),
        codes::SCHEMA,
        &["attribute `estimate` is deprecated", "still in use"],
    );
    assert_eq!(
        scalar(&node_view(&mut kernel, task), "estimate"),
        &Value::I64(5),
        "the existing cell is untouched"
    );
    set(&mut kernel, task, "title", string("a title still goes"))
        .expect("other attributes are fine");
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::CreateRule(NamedRule {
                key: key("over_deprecated"),
                form: PredicateForm::AttrPresent {
                    attr: key("estimate"),
                },
            })],
        ),
        codes::SCHEMA,
        &["attribute `estimate` is deprecated"],
    );
    // The drain is the operator's next step, so the live cell is named first
    // (as for enum values); the set that references the attribute is the
    // blocker behind it — shown below on an attribute no cell holds.
    refused(
        schema(&mut kernel, vec![remove.clone()]),
        codes::R13_IN_USE,
        &["held by 1 live cell"],
    );
    // A cell of the attribute on a node of the type blocks the detach.
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::AlterNodeType {
                type_key: key("task"),
                add_sets: vec![],
                remove_sets: vec![key("task_cost")],
            }],
        ),
        codes::R13_IN_USE,
        &["1 live cell"],
    );

    // An attribute a set references but no cell holds: the set is what blocks.
    schema(
        &mut kernel,
        vec![
            attribute(
                "spare",
                AttrType::Scalar(ScalarType::I64),
                Monotonicity::None,
            ),
            SchemaOp::CreateAttributeSet(AttributeSet {
                key: key("spare_set"),
                kind: SetKind::ScalarSet,
                members: vec![key("spare")],
                write_scope: None,
            }),
            SchemaOp::DeprecateAttribute {
                attr_key: key("spare"),
            },
        ],
    )
    .expect("declare, put in a set, deprecate");
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveAttribute {
                attr_key: key("spare"),
            }],
        ),
        codes::R13_IN_USE,
        &["set `spare_set`"],
    );

    // An attribute in no set and no cell: the whole lifecycle goes through.
    schema(
        &mut kernel,
        vec![
            attribute(
                "loose",
                AttrType::Scalar(ScalarType::I64),
                Monotonicity::None,
            ),
            SchemaOp::DeprecateAttribute {
                attr_key: key("loose"),
            },
        ],
    )
    .expect("declare and deprecate");
    schema(
        &mut kernel,
        vec![SchemaOp::RemoveAttribute {
            attr_key: key("loose"),
        }],
    )
    .expect("remove the unused attribute");
    assert!(
        kernel
            .state()
            .catalog()
            .attributes
            .contains_key(&key("estimate"))
    );
    assert!(
        !kernel
            .state()
            .catalog()
            .attributes
            .contains_key(&key("loose"))
    );

    // Ids are lineage (SPEC-03 §9.11): a new attribute never reuses `loose`'s.
    let before_id = kernel
        .state()
        .schema
        .attr_id_lineage()
        .get(&key("estimate"))
        .copied();
    schema(
        &mut kernel,
        vec![attribute(
            "after",
            AttrType::Scalar(ScalarType::I64),
            Monotonicity::None,
        )],
    )
    .expect("a new attribute");
    let lineage = kernel.state().schema.attr_id_lineage();
    assert!(lineage[&key("after")].0 > before_id.expect("estimate has an id").0);

    let (state, catalog) = (
        digest(kernel.state()),
        format!("{:?}", kernel.state().schema.catalog),
    );
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(digest(reopened.state()), state);
    assert_eq!(format!("{:?}", reopened.state().schema.catalog), catalog);
    assert!(
        reopened
            .state()
            .schema
            .deprecations
            .attributes
            .contains(&key("estimate"))
    );
    reopened.close().expect("close");
}

// -- SPEC-01 §19 DEC-06: required, default, write_scope, payload_type -------

/// A set holding `attrs`, attached to `task` — the way a new attribute
/// reaches a live type.
fn attach(set: &str, attrs: &[AttributeDef]) -> Vec<SchemaOp> {
    let mut ops = vec![SchemaOp::CreateAttributeSet(AttributeSet {
        key: key(set),
        kind: SetKind::ScalarSet,
        members: attrs.iter().map(|a| a.key.clone()).collect(),
        write_scope: None,
    })];
    ops.push(SchemaOp::AlterNodeType {
        type_key: key("task"),
        add_sets: vec![key(set)],
        remove_sets: vec![],
    });
    ops
}

/// SGT-5.2: a declared default is what a read returns for an absent cell —
/// in NODE_READ and in SNAPSHOT — and nothing is stored for it: the state
/// digest does not move, the row carries no LSN, a reopen answers the same.
/// A cell that exists wins over the default.
#[test]
fn sgt_5_2_a_declared_default_is_returned_for_an_absent_cell_and_never_stored() {
    let dir = test_dir("sgt-5-2");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops()).expect("fixture");
    let with_default = AttributeDef {
        key: key("triage"),
        attr_type: AttrType::Enum(key("prio")),
        required: false,
        default: Some(Value::Enum(0)),
        codec_override: None,
        monotonicity: Monotonicity::None,
        write_scope: None,
    };
    let mut ops = vec![SchemaOp::CreateAttribute(with_default.clone())];
    ops.extend(attach("task_triage", &[with_default]));
    schema(&mut kernel, ops).expect("a defaulted attribute on `task`");
    let project = create(&mut kernel, "project", None, vec![]);
    let bare = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("no triage"))],
    );
    let full = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("own triage")), ("triage", Value::Enum(1))],
    );

    let before = digest(kernel.state());
    let view = node_view(&mut kernel, bare);
    assert_eq!(
        scalar(&view, "triage"),
        &Value::Enum(0),
        "the default comes back"
    );
    let view = node_view(&mut kernel, full);
    assert_eq!(
        scalar(&view, "triage"),
        &Value::Enum(1),
        "a stored cell wins"
    );
    let project_view = node_view(&mut kernel, project);
    assert!(
        project_view
            .scalars
            .iter()
            .all(|(k, _)| k != &key("triage")),
        "the attribute is not part of `project` — no default there"
    );

    let reply = kernel
        .read(
            0,
            &Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("snapshot");
    let ReadReply::Snapshot(view) = reply else {
        panic!("expected a snapshot");
    };
    let triage: Vec<&lattice_tx::CellRow> = view
        .scalars
        .iter()
        .filter(|c| c.attr.0 == compiled_id(&kernel, "triage"))
        .collect();
    assert_eq!(triage.len(), 2, "one row per task that has the attribute");
    let (bare_row, full_row) = (
        triage.iter().find(|c| c.node == bare.0).expect("bare"),
        triage.iter().find(|c| c.node == full.0).expect("full"),
    );
    assert_eq!(
        (bare_row.lsn, &bare_row.value),
        (0, &Value::Enum(0)),
        "lsn 0 = a default, no write"
    );
    assert!(full_row.lsn > 0, "a stored cell carries its LSN");
    assert_eq!(digest(kernel.state()), before, "a read stores nothing");

    kernel.close().expect("close");
    let mut reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        scalar(&node_view(&mut reopened, bare), "triage"),
        &Value::Enum(0)
    );
    reopened.close().expect("close");
}

fn compiled_id(kernel: &Kernel, attr: &str) -> u16 {
    kernel
        .state()
        .schema
        .attr_id_lineage()
        .get(&key(attr))
        .expect("id")
        .0
}

/// DEC-06: a default must conform to the attribute's type — asked where the
/// validators are, at the schema commit; the catalog does not move.
#[test]
fn dec_06_a_default_must_conform_to_its_type() {
    let (_dir, mut kernel) = open_fixture("dec-06-default");
    let before = epoch(&kernel);
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::CreateAttribute(AttributeDef {
                key: key("bad"),
                attr_type: AttrType::Scalar(ScalarType::I64),
                required: false,
                default: Some(string("not a number")),
                codec_override: None,
                monotonicity: Monotonicity::None,
                write_scope: None,
            })],
        ),
        codes::SCHEMA,
        &["default of attribute `bad` does not conform"],
    );
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::CreateAttribute(AttributeDef {
                key: key("bad_enum"),
                attr_type: AttrType::Enum(key("prio")),
                required: false,
                default: Some(Value::Enum(9)),
                codec_override: None,
                monotonicity: Monotonicity::None,
                write_scope: None,
            })],
        ),
        codes::SCHEMA,
        &["default of attribute `bad_enum` does not conform"],
    );
    assert_eq!(epoch(&kernel), before);
    schema(
        &mut kernel,
        vec![SchemaOp::CreateAttribute(AttributeDef {
            key: key("good"),
            attr_type: AttrType::Scalar(ScalarType::Decimal {
                precision: 10,
                scale: 2,
            }),
            required: false,
            default: Some(Value::Decimal(
                lattice_core::value::Decimal::new(0, 10, 2).expect("zero"),
            )),
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        })],
    )
    .expect("a conforming default");
    kernel.close().expect("close");
}

/// DEC-06: `required` means "has a value before the node leaves its initial
/// state" — asked on the way out, never at creation.
#[test]
fn dec_06_required_means_a_value_before_leaving_the_initial_state() {
    let (_dir, mut kernel) = open_fixture("dec-06-required");
    let ticket = AttributeDef {
        key: key("ticket"),
        attr_type: AttrType::Scalar(ScalarType::String),
        required: true,
        default: None,
        codec_override: None,
        monotonicity: Monotonicity::None,
        write_scope: None,
    };
    let mut ops = vec![SchemaOp::CreateAttribute(ticket.clone())];
    ops.extend(attach("task_ticket", &[ticket]));
    schema(&mut kernel, ops).expect("a required attribute on `task`");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("unticketed"))],
    );
    refused(
        action(&mut kernel, task, "start"),
        codes::REQUIREMENTS_UNMET,
        &[
            "required attributes without a value: ticket",
            "may not leave `open`",
        ],
    );
    set(&mut kernel, task, "ticket", string("INC-1")).expect("the value arrives");
    action(&mut kernel, task, "start").expect("open → running");
    // A project is not of the type that carries the attribute: unaffected.
    set(&mut kernel, project, "title", string("P2")).expect("other nodes are untouched");
    kernel.close().expect("close");
}

/// DEC-06: an action payload must conform to the transition's `payload_type`.
#[test]
fn dec_06_an_action_payload_must_conform_to_the_declared_type() {
    let (_dir, mut kernel) = open_fixture("dec-06-payload");
    schema(
        &mut kernel,
        vec![SchemaOp::AddTransition(
            Transition::new(
                key("log_call"),
                key("task_flow"),
                key("open"),
                key("running"),
                Vec::new(),
                vec![ActorClass::Human],
                Some(key("evidence")),
                TransitionTiming::default(),
                Vec::new(),
            )
            .expect("shape"),
        )],
    )
    .expect("a transition with a payload type");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    let act = |kernel: &mut Kernel, payload: Option<Value>| {
        kernel.execute(
            0,
            &subject(),
            &Command::Action {
                node: task,
                transition: key("log_call"),
                actor: ActorClass::Human,
                payload,
            },
        )
    };
    refused(
        act(&mut kernel, Some(string("just a string"))),
        codes::SCHEMA,
        &[
            "takes a payload of record `evidence`",
            "f0:Scalar(I64)",
            "does not conform",
        ],
    );
    refused(
        act(
            &mut kernel,
            Some(record(&[(0, string("a string where an i64 belongs"))])),
        ),
        codes::SCHEMA,
        &["does not conform"],
    );
    act(
        &mut kernel,
        Some(record(&[(0, Value::I64(1)), (1, string("ok"))])),
    )
    .expect("a conforming payload");
    let other = create(&mut kernel, "task", Some(project), vec![]);
    kernel
        .execute(
            0,
            &subject(),
            &Command::Action {
                node: other,
                transition: key("log_call"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect("an absent payload is allowed");
    kernel.close().expect("close");
}

/// DEC-06: `write_scope` names one of the five kernel scopes and nothing else.
#[test]
fn dec_06_write_scope_names_a_kernel_scope() {
    let (_dir, mut kernel) = open_fixture("dec-06-scope");
    let with_scope = |scope: &str| AttributeDef {
        key: key("scoped"),
        attr_type: AttrType::Scalar(ScalarType::I64),
        required: false,
        default: None,
        codec_override: None,
        monotonicity: Monotonicity::None,
        write_scope: Some(scope.to_string()),
    };
    let before = epoch(&kernel);
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::CreateAttribute(with_scope("root"))],
        ),
        codes::SCHEMA,
        &["write_scope `root`", "not a kernel scope", "invoke_action"],
    );
    assert_eq!(epoch(&kernel), before);
    schema(
        &mut kernel,
        vec![SchemaOp::CreateAttribute(with_scope("administer"))],
    )
    .expect("a kernel scope is accepted");
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::CreateAttributeSet(AttributeSet {
                key: key("scoped_set"),
                kind: SetKind::ScalarSet,
                members: vec![key("scoped")],
                write_scope: Some("superuser".into()),
            })],
        ),
        codes::SCHEMA,
        &["`scoped_set` declares write_scope `superuser`"],
    );
    kernel.close().expect("close");
}

/// ED-17: a spawn effect creates a child under a node of the declared parent
/// type — the compiler refuses a transition no type of its model can host,
/// and a type-shared transition is checked against the acting node's type.
#[test]
fn ed_17_a_spawn_lands_under_the_declared_parent_type() {
    let (_dir, mut kernel) = open_fixture("ed-17");
    // The fixture's `spawn_sub` spawns a `subtask`, whose parent type is
    // `task`; `project` uses the same model but is not that parent. The
    // transition compiled because a `task` can host it…
    let project = create(&mut kernel, "project", None, vec![]);
    // …but acting on a `project` is a containment error at the sequencing point.
    refused(
        action(&mut kernel, project, "spawn_sub"),
        codes::CONTAINMENT,
        &["type `subtask` requires parent type `task`"],
    );
    let task = create(&mut kernel, "task", Some(project), vec![]);
    match action(&mut kernel, task, "spawn_sub").expect("the spawn lands") {
        Reply::Action { spawned, .. } => assert_eq!(spawned.len(), 1, "one child under the task"),
        other => panic!("expected an action reply, got {other:?}"),
    }

    // A root type can be spawned by nobody; a type no node of the model
    // parents can be spawned by this transition either.
    for (instance_of, needles) in [
        ("project", &["a root type"][..]),
        (
            "sealed_task",
            &[
                "whose parent type is `project`",
                "no node type of its model",
            ][..],
        ),
    ] {
        refused(
            schema(
                &mut kernel,
                vec![SchemaOp::AddTransition(
                    Transition::new(
                        key(&format!("spawn_{instance_of}")),
                        key("sub_flow"),
                        key("live"),
                        key("live"),
                        Vec::new(),
                        vec![ActorClass::Human],
                        None,
                        TransitionTiming::default(),
                        vec![Effect::Spawn {
                            instance_of: key(instance_of),
                        }],
                    )
                    .expect("shape"),
                )],
            ),
            codes::SCHEMA,
            needles,
        );
    }
    kernel.close().expect("close");
}

/// ED-19: state codes are declaration-order indices, so only the LAST state
/// of a model can ever be removed — removing an earlier one would re-type
/// every node in a later state.
#[test]
fn ed_19_only_the_last_state_of_a_model_can_be_removed() {
    let (_dir, mut kernel) = open_fixture("ed-19");
    schema(
        &mut kernel,
        vec![
            SchemaOp::DeprecateState {
                model_key: key("task_flow"),
                state_key: key("done"),
            },
            SchemaOp::DeprecateState {
                model_key: key("task_flow"),
                state_key: key("failed"),
            },
        ],
    )
    .expect("deprecate the two terminal states");
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveState {
                model_key: key("task_flow"),
                state_key: key("done"),
            }],
        ),
        codes::R13_IN_USE,
        &["R13_INDEX_STABILITY", "not the last declared state"],
    );
    // The last one is removable once nothing names it: `fail` does — so the
    // catalog reference is the blocker, not the code.
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveState {
                model_key: key("task_flow"),
                state_key: key("failed"),
            }],
        ),
        codes::R13_IN_USE,
        &["transition `fail`"],
    );
    kernel.close().expect("close");
}

// -- SPEC-03 §9.12: journal time ----------------------------------------------

/// Argument count mirrors the SPEC-01 §9 entity shape, like
/// `Transition::new` — a documented exception to the 7-arg lint.
#[allow(clippy::too_many_arguments)]
fn timed_op(
    k: &str,
    model: &str,
    from: &str,
    to: &str,
    requirements: Vec<&str>,
    actors: Vec<ActorClass>,
    timing: TransitionTiming,
    effects: Vec<Effect>,
) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key(k),
            key(model),
            key(from),
            key(to),
            requirements.into_iter().map(key).collect(),
            actors,
            None,
            timing,
            effects,
        )
        .expect("shape"),
    )
}

fn within(deadline_ms: u64, on_deadline: &str) -> TransitionTiming {
    TransitionTiming {
        lag_ms: None,
        deadline_ms: Some(deadline_ms),
        on_deadline: Some(key(on_deadline)),
    }
}

/// Timed additions to the fixture:
/// - `stale`: `title` is 100 ms old in journal time (`epoch_gte`);
/// - `hold_flow`: `sweep` (Human) needs `stale` — no timers at all (a
///   finalizing model needs both terminals, hence `drop_hold`);
/// - `order_flow`: `approve` (Human) within 100 ms of `pending`, else the
///   engine fires `expire` (engine-only);
/// - `task_flow`: `start_review` (Human) within 100 ms of `open`, else the
///   engine fires `escalate` — to `running`, with a `subtask` spawned
///   (parent type `task`); a re-run instance keeps ranks strictly forward
///   (SGT-8.4), so a deadline never lands in a terminal a later state shares.
///   The spawn is declared; its execution on a deadline is T-324 (DEC-11).
fn timed_ops() -> Vec<SchemaOp> {
    vec![
        SchemaOp::CreateRule(NamedRule {
            key: key("stale"),
            form: PredicateForm::EpochGte {
                attr: key("title"),
                age_us: 100_000,
            },
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("hold_flow"),
                ModelClass::Finalizing,
                vec![
                    state("held", "Held", false, false),
                    state("swept", "Swept", true, false),
                    state("dropped", "Dropped", false, true),
                ],
                key("held"),
            )
            .unwrap(),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("hold"),
            display_name: "Hold".into(),
            parent_type: None,
            state_model: key("hold_flow"),
            attribute_sets: vec![key("task_meta")],
            key_type: key("ordinal"),
            state_locks: vec![],
        }),
        timed_op(
            "sweep",
            "hold_flow",
            "held",
            "swept",
            vec!["stale"],
            vec![ActorClass::Human],
            TransitionTiming::default(),
            vec![],
        ),
        timed_op(
            "drop_hold",
            "hold_flow",
            "held",
            "dropped",
            vec![],
            vec![ActorClass::Human],
            TransitionTiming::default(),
            vec![],
        ),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("order_flow"),
                ModelClass::Finalizing,
                vec![
                    state("pending", "Pending", false, false),
                    state("approved", "Approved", true, false),
                    state("expired", "Expired", false, true),
                ],
                key("pending"),
            )
            .unwrap(),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("order"),
            display_name: "Order".into(),
            parent_type: None,
            state_model: key("order_flow"),
            attribute_sets: vec![key("task_meta")],
            key_type: key("ordinal"),
            state_locks: vec![],
        }),
        timed_op(
            "approve",
            "order_flow",
            "pending",
            "approved",
            vec![],
            vec![ActorClass::Human],
            within(100, "expire"),
            vec![],
        ),
        timed_op(
            "expire",
            "order_flow",
            "pending",
            "expired",
            vec![],
            vec![],
            TransitionTiming::default(),
            vec![],
        ),
        timed_op(
            "start_review",
            "task_flow",
            "open",
            "running",
            vec![],
            vec![ActorClass::Human],
            within(100, "escalate"),
            vec![],
        ),
        timed_op(
            "escalate",
            "task_flow",
            "open",
            "running",
            vec![],
            vec![],
            TransitionTiming::default(),
            vec![Effect::Spawn {
                instance_of: key("subtask"),
            }],
        ),
    ]
}

fn open_timed(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let (dir, mut kernel) = open_fixture(name);
    schema(&mut kernel, timed_ops()).expect("timed schema");
    (dir, kernel)
}

fn advance(kernel: &mut Kernel, to_us: u64) -> Refusal {
    kernel.execute(0, &subject(), &Command::AdvanceTime { to_us })
}

fn state_key(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("the node has a state")
        .to_string()
}

/// Committed txns of a database directory, in journal order: the decoded
/// records of each (the COMMIT frame excluded).
fn journal_units(dir: &std::path::Path) -> Vec<Vec<RecordData>> {
    let mut out = Vec::new();
    journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != RecordKind::Commit)
                .map(|r| {
                    Record::decode(r.kind, &r.payload)
                        .expect("record decodes")
                        .data
                })
                .collect(),
        );
    })
    .expect("journal recovers");
    out
}

fn kinds(unit: &[RecordData]) -> Vec<RecordKind> {
    unit.iter().map(|d| Record::new(d.clone()).kind()).collect()
}

#[test]
fn sgt_9_3_kernel_a_deadline_fires_through_the_journal_as_a_timer_authored_action() {
    let (dir, mut kernel) = open_timed("jt-9-3");
    let order = create(&mut kernel, "order", None, vec![]);
    assert_eq!(kernel.logical_us(), 0, "journal time starts at 0");
    assert_eq!(state_key(&kernel, order), "pending");

    // Before the deadline nothing fires, and the reply says so.
    let units_before = journal_units(&dir).len();
    match advance(&mut kernel, 50_000).expect("advance") {
        Reply::Advanced { to_us, fired } => {
            assert_eq!(to_us, 50_000);
            assert!(fired.is_empty(), "nothing is due at 50 ms: {fired:?}");
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, order), "pending");
    assert_eq!(kernel.logical_us(), 50_000);
    let units = journal_units(&dir);
    assert_eq!(units.len(), units_before + 1, "one unit per advance");
    assert_eq!(kinds(&units[units_before]), [RecordKind::AdvanceTime]);

    // Past the deadline the engine fires `expire` — ONE unit holding the
    // time record and the timer-authored ACTION.
    match advance(&mut kernel, 200_000).expect("advance") {
        Reply::Advanced { to_us, fired } => {
            assert_eq!(to_us, 200_000);
            assert_eq!(fired, vec![(order, key("expire"))]);
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, order), "expired");
    assert_eq!(kernel.logical_us(), 200_000);
    let units = journal_units(&dir);
    let unit = units.last().expect("the unit");
    assert_eq!(kinds(unit), [RecordKind::AdvanceTime, RecordKind::Action]);
    assert_eq!(unit[0], RecordData::AdvanceTime { to_us: 200_000 });
    assert_eq!(
        unit[1],
        RecordData::Action {
            node: order.0,
            transition: key("expire"),
            actor: ActorClass::Timer,
            subject: String::from("timer"),
            payload: None,
            from: key("pending"),
            to: key("expired"),
            // The record says why: the deadline that elapsed was `approve`'s
            // (SPEC-03 §9.15).
            armed: Some(key("approve")),
        }
    );

    // The original transition is now rejected: the from-state was left.
    refused(
        action(&mut kernel, order, "approve"),
        codes::ORDER_CONFLICT,
        &[],
    );
    kernel.close().expect("close");
}

#[test]
fn journal_time_is_monotone_and_a_refusal_appends_nothing() {
    let (dir, mut kernel) = open_timed("jt-monotone");
    advance(&mut kernel, 1_000).expect("the first advance");
    let lsn = kernel.last_lsn();
    let units = journal_units(&dir).len();
    for to_us in [1_000u64, 999, 0] {
        let err = advance(&mut kernel, to_us).expect_err("journal time never goes backwards");
        assert_eq!(err.code, codes::NOT_MONOTONE, "{err}");
        assert!(
            format!("{} {}", err.hint, err.detail).contains("never goes backwards"),
            "the message says why: {err}"
        );
    }
    assert_eq!(kernel.logical_us(), 1_000, "a refusal moves nothing");
    assert_eq!(kernel.last_lsn(), lsn, "and consumes no LSN");
    assert_eq!(journal_units(&dir).len(), units, "and appends no unit");
    kernel.close().expect("close");
}

/// One transition may carry BOTH timers (SPEC-01 §9): the lag gates its
/// invocation, the deadline fires `on_deadline` if it was not invoked in
/// time. The wheel keeps the two apart.
#[test]
fn a_transition_may_carry_both_a_lag_and_a_deadline() {
    let (_dir, mut kernel) = open_timed("jt-both");
    schema(
        &mut kernel,
        vec![timed_op(
            "settle",
            "order_flow",
            "pending",
            "approved",
            vec![],
            vec![ActorClass::Human],
            TransitionTiming {
                lag_ms: Some(50),
                deadline_ms: Some(100),
                on_deadline: Some(key("expire")),
            },
            vec![],
        )],
    )
    .expect("a transition with a lag and a deadline");
    let early = create(&mut kernel, "order", None, vec![]);
    // Both timers are armed on entering `pending`.
    assert!(
        kernel
            .state()
            .machine()
            .wheel
            .deadline_armed(early, &key("settle")),
        "the deadline is armed beside the lag"
    );
    // Before the lag: not invokable.
    advance(&mut kernel, 49_000).expect("advance");
    refused(
        action(&mut kernel, early, "settle"),
        codes::ORDER_CONFLICT,
        &["lag 50 ms not elapsed"],
    );
    // After the lag, before the deadline: invokable.
    advance(&mut kernel, 60_000).expect("advance");
    assert!(matches!(
        action(&mut kernel, early, "settle").expect("in the window"),
        Reply::Action { .. }
    ));
    assert_eq!(state_key(&kernel, early), "approved");
    // A second order misses the window: at 100 ms the deadline fires.
    let late = create(&mut kernel, "order", None, vec![]);
    match advance(&mut kernel, 200_000).expect("advance") {
        Reply::Advanced { fired, .. } => {
            assert_eq!(
                fired,
                vec![(late, key("expire"))],
                "`early` left `pending`: dropped"
            )
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, late), "expired");
    kernel.close().expect("close");
}

#[test]
fn a_deadline_whose_transition_fired_in_time_is_dropped() {
    let (dir, mut kernel) = open_timed("jt-in-time");
    let order = create(&mut kernel, "order", None, vec![]);
    advance(&mut kernel, 50_000).expect("advance");
    assert!(matches!(
        action(&mut kernel, order, "approve").expect("approved in time"),
        Reply::Action { .. }
    ));
    assert_eq!(state_key(&kernel, order), "approved");

    // Past expiry the deadline pops, but `expire` is dropped: the node is
    // not in `pending`. The unit holds the time record alone.
    match advance(&mut kernel, 200_000).expect("advance") {
        Reply::Advanced { fired, .. } => assert!(fired.is_empty(), "dropped: {fired:?}"),
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, order), "approved");
    let units = journal_units(&dir);
    assert_eq!(
        kinds(units.last().expect("the unit")),
        [RecordKind::AdvanceTime]
    );
    refused(
        action(&mut kernel, order, "approve"),
        codes::ORDER_CONFLICT,
        &[],
    );
    kernel.close().expect("close");
}

#[test]
fn the_engine_fires_an_on_deadline_transition_whatever_actors_it_declares() {
    let (_dir, mut kernel) = open_timed("jt-actors");
    // `mark_expired` is a transition users may invoke too; as an
    // `on_deadline` the engine still fires it by its own authority
    // (SPEC-01 §9). It is due at 50 ms, `approve`'s at 100 ms.
    schema(
        &mut kernel,
        vec![
            timed_op(
                "mark_expired",
                "order_flow",
                "pending",
                "expired",
                vec![],
                vec![ActorClass::Human],
                TransitionTiming::default(),
                vec![],
            ),
            timed_op(
                "renew",
                "order_flow",
                "pending",
                "approved",
                vec![],
                vec![ActorClass::Human],
                within(50, "mark_expired"),
                vec![],
            ),
        ],
    )
    .expect("a deadline whose on_deadline users may also invoke");
    let order = create(&mut kernel, "order", None, vec![]);
    match advance(&mut kernel, 60_000).expect("advance") {
        Reply::Advanced { fired, .. } => {
            assert_eq!(
                fired,
                vec![(order, key("mark_expired"))],
                "the 50 ms deadline"
            )
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, order), "expired");
    // `approve`'s deadline pops later and is dropped: the node moved on.
    match advance(&mut kernel, 200_000).expect("advance") {
        Reply::Advanced { fired, .. } => assert!(fired.is_empty(), "{fired:?}"),
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, order), "expired");
    kernel.close().expect("close");
}

#[test]
fn a_deleted_node_s_timers_die_with_it() {
    let (dir, mut kernel) = open_timed("jt-dead");
    let order = create(&mut kernel, "order", None, vec![]);
    let armed = |kernel: &Kernel| {
        kernel
            .state()
            .machine()
            .wheel
            .deadline_armed(order, &key("approve"))
    };
    assert!(armed(&kernel), "armed on entering `pending`");
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: order,
                cascade: true,
            },
        )
        .expect("delete");
    assert!(
        !armed(&kernel),
        "the wheel lets go of a deleted node's timers"
    );
    match advance(&mut kernel, 200_000).expect("advance") {
        Reply::Advanced { fired, .. } => {
            assert!(
                fired.is_empty(),
                "a dead node's deadline does not fire: {fired:?}"
            )
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    let units = journal_units(&dir);
    assert_eq!(
        units.last().expect("the unit"),
        &[RecordData::AdvanceTime { to_us: 200_000 }],
        "the unit holds the time record alone"
    );
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(reopened.logical_us(), 200_000, "replay agrees");
    reopened.close().expect("close");
}

// -- SPEC-01 §19 DEC-11: effects on engine-fired transitions (T-324) --------

fn link_guard(kernel: &mut Kernel, src: NodeId, dst: NodeId, sigma: &str, tau: &str) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Link {
            src,
            dst,
            kind: lattice_engine::dispatch::kinds::GUARD,
            aux: 0,
            guard: Some(lattice_engine::algebra::GuardParams::new(
                key(sigma),
                key(tau),
            )),
        },
    )
}

fn engine_spawns(tau: &str, from: &str, to: &str, effects: Vec<Effect>) -> Vec<SchemaOp> {
    vec![timed_op(
        tau,
        "task_flow",
        from,
        to,
        vec![],
        vec![],
        TransitionTiming::default(),
        effects,
    )]
}

/// DEC-11, the timer path: a deadline fires `escalate` WITH its spawn. On a
/// `task` the child lands — journaled as an engine-authored vertex after the
/// timer's `ACTION`. On a `project`, which hosts the same model but is no
/// parent of `subtask`, the time unit is refused `CONTAINMENT`: the schema
/// could not see it (ED-17), and it is never a poison.
#[test]
fn dec_11_a_deadline_fires_the_transition_s_spawn_as_engine_authored_vertices() {
    let (dir, mut kernel) = open_timed("dec-11-deadline");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    // A deadline whose spawn the project cannot host: refused, time stands still.
    refused(
        advance(&mut kernel, 150_000),
        codes::CONTAINMENT,
        &[
            "type `subtask` requires parent type `task`",
            "`subtask` is nested under a node of type `project`",
        ],
    );
    assert_eq!(kernel.logical_us(), 0, "a refused advance moves nothing");
    assert_eq!(state_key(&kernel, project), "open", "nothing fired");
    assert!(
        kernel
            .execute(0, &subject(), &Command::AdvanceTime { to_us: 1 })
            .is_ok(),
        "the kernel is not poisoned"
    );

    // The project leaves `open` by a user action; its deadline dies with the state.
    set(&mut kernel, project, "title", string("P")).expect("title");
    action(&mut kernel, project, "start").expect("the project moves on");
    match advance(&mut kernel, 150_000).expect("advance") {
        Reply::Advanced { fired, .. } => assert_eq!(fired, vec![(task, key("escalate"))]),
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, task), "running");
    let units = journal_units(&dir);
    let unit = units.last().expect("the unit");
    assert_eq!(
        kinds(unit),
        [
            RecordKind::AdvanceTime,
            RecordKind::Action,
            RecordKind::AddVertex
        ],
        "the time record, the firing, its spawn"
    );
    let RecordData::AddVertex {
        node,
        parent,
        node_type,
        authored,
        ..
    } = &unit[2]
    else {
        panic!("the third record is the spawn: {unit:?}");
    };
    assert_eq!(*parent, Some(task.0));
    assert_eq!(node_type, &key("subtask"));
    assert!(matches!(authored, lattice_tx::records::Author::Engine));
    let child = NodeId(*node);
    let arrays = kernel.state().arrays();
    assert!(arrays.is_alive(child) && arrays.parent_of(child) == Some(task));

    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    let arrays = reopened.state().arrays();
    assert!(
        arrays.is_alive(child) && arrays.parent_of(child) == Some(task),
        "replay lands the same child under the same parent"
    );
    assert_eq!(arrays.children_of(task), &[child], "exactly one");
    reopened.close().expect("close");
}

/// DEC-11, the guard path: the firing's spawn is derived state — created by
/// the propagation, never journaled, recreated by replay with the same id.
/// And ED-17 at the link: a target that can never host the spawn is refused
/// there, since a guard fires τ with its effects.
#[test]
fn dec_11_a_guard_fired_transition_spawns_as_derived_state() {
    let (dir, mut kernel) = open_fixture("dec-11-guard");
    let spawn_review = engine_spawns(
        "spawn_review",
        "open",
        "running",
        vec![Effect::Spawn {
            instance_of: key("subtask"),
        }],
    );
    schema(&mut kernel, spawn_review.clone()).expect("an engine-armed twin of `spawn_sub`");
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    let other = create(&mut kernel, "project", None, vec![]);
    // A project is no parent of `subtask`: the link is the place to say so.
    refused(
        link_guard(&mut kernel, other, project, "failed", "spawn_review"),
        codes::CONTAINMENT,
        &["type `subtask` requires parent type `task`"],
    );
    set(&mut kernel, project, "title", string("P")).expect("title");
    action(&mut kernel, project, "start").expect("running");
    action(&mut kernel, project, "fail").expect("failed — σ");
    let units_before = journal_units(&dir).len();
    let lsn_before = kernel.last_lsn();
    assert!(matches!(
        link_guard(&mut kernel, project, task, "failed", "spawn_review").expect("the link"),
        Reply::Edge(_)
    ));
    // The link fired the guard: the task moved and spawned — no record says so.
    assert_eq!(state_key(&kernel, task), "running");
    let child = {
        let arrays = kernel.state().arrays();
        assert_eq!(arrays.children_of(task).len(), 1, "the derived child");
        arrays.children_of(task)[0]
    };
    // A watch sees it like any other structure change.
    let events = kernel.watch_events_since(lsn_before, 10_000);
    let shape: Vec<(lattice_tx::EventKind, NodeId)> = events
        .iter()
        .map(|w| (w.event.kind, w.event.node))
        .collect();
    assert!(
        shape.contains(&(lattice_tx::EventKind::Action, task)),
        "{shape:?}"
    );
    // …created like any node: a structure event AND its entering the state.
    assert!(
        shape.contains(&(lattice_tx::EventKind::Struct, child))
            && shape.contains(&(lattice_tx::EventKind::State, child)),
        "the derived child is a structure change that entered a state: {shape:?}"
    );
    let units = journal_units(&dir);
    assert_eq!(units.len(), units_before + 1, "the link is the only unit");
    assert_eq!(
        kinds(units.last().expect("the unit")),
        [RecordKind::AddEdge]
    );
    let live = digest(kernel.state());

    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        digest(reopened.state()),
        live,
        "replay's propagation recreates it"
    );
    let arrays = reopened.state().arrays();
    assert_eq!(
        arrays.children_of(task),
        &[child],
        "the same id, the same parent"
    );
    reopened.close().expect("close");

    // The same work in a fresh database gives the same state (D2).
    let (_dir, mut again) = open_fixture("dec-11-guard-again");
    schema(&mut again, spawn_review).expect("the twin");
    let project = create(&mut again, "project", None, vec![]);
    let task = create(&mut again, "task", Some(project), vec![]);
    create(&mut again, "project", None, vec![]);
    set(&mut again, project, "title", string("P")).expect("title");
    action(&mut again, project, "start").expect("running");
    action(&mut again, project, "fail").expect("failed");
    link_guard(&mut again, project, task, "failed", "spawn_review").expect("the link");
    assert_eq!(digest(again.state()), live, "two runs, one state");
    again.close().expect("close");
}

/// DEC-11 with `cancel_siblings`: a guard fires the engine-armed `auto_win`
/// on one XOR branch; the other branch is cancelled through its declared
/// motion to the failure terminal — derived, and replayed.
#[test]
fn dec_11_a_guard_fired_transition_cancels_siblings_as_derived_state() {
    let (dir, mut kernel) = open_fixture("dec-11-cancel");
    schema(
        &mut kernel,
        engine_spawns("auto_win", "running", "done", vec![Effect::CancelSiblings]),
    )
    .expect("an engine-armed winner");
    let project = create(&mut kernel, "project", None, vec![]);
    let first = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("a"))],
    );
    let second = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("b"))],
    );
    action(&mut kernel, first, "start").expect("running");
    action(&mut kernel, second, "start").expect("running");
    // The project is the decision node: both tasks are its XOR branches.
    for branch in [first, second] {
        kernel
            .execute(
                0,
                &subject(),
                &Command::Link {
                    src: project,
                    dst: branch,
                    kind: lattice_engine::dispatch::kinds::XOR,
                    aux: 0,
                    guard: None,
                },
            )
            .expect("an XOR edge");
    }
    set(&mut kernel, project, "title", string("P")).expect("title");
    action(&mut kernel, project, "start").expect("running");
    action(&mut kernel, project, "fail").expect("failed — σ");
    let lsn_before = kernel.last_lsn();
    link_guard(&mut kernel, project, first, "failed", "auto_win").expect("the link");
    assert_eq!(
        state_key(&kernel, first),
        "done",
        "the branch the guard fired on"
    );
    assert_eq!(
        state_key(&kernel, second),
        "failed",
        "its XOR sibling is cancelled"
    );
    let events = kernel.watch_events_since(lsn_before, 10_000);
    let cancelled: Vec<&lattice_tx::WatchEvent> = events
        .iter()
        .filter(|w| w.event.node == second && w.event.kind == lattice_tx::EventKind::Action)
        .collect();
    assert_eq!(cancelled.len(), 1, "the cancellation is one action event");
    assert!(
        events
            .iter()
            .any(|w| w.event.node == second && w.event.kind == lattice_tx::EventKind::State),
        "…and the sibling's motion is a state event"
    );
    assert_eq!(
        cancelled[0].event.transition,
        Some(key("auto_win")),
        "naming the transition that cancelled it"
    );
    let live = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        digest(reopened.state()),
        live,
        "replay derives the same cancellation"
    );
    reopened.close().expect("close");
}

/// `select_branch` reads the chosen branch from a payload, so it needs an
/// invoker: an engine-only transition cannot declare it, nor can an
/// `on_deadline` target — which the engine fires whatever actors it has.
#[test]
fn select_branch_needs_an_invoker() {
    let (_dir, mut kernel) = open_fixture("dec-11-select");
    refused(
        schema(
            &mut kernel,
            engine_spawns("auto_pick", "open", "running", vec![Effect::SelectBranch]),
        ),
        codes::SCHEMA,
        &["needs a payload from an invoker"],
    );
    schema(
        &mut kernel,
        vec![timed_op(
            "pick",
            "task_flow",
            "open",
            "running",
            vec![],
            vec![ActorClass::Human],
            TransitionTiming::default(),
            vec![Effect::SelectBranch],
        )],
    )
    .expect("an invoked one is fine");
    refused(
        schema(
            &mut kernel,
            vec![timed_op(
                "stall",
                "task_flow",
                "open",
                "running",
                vec![],
                vec![ActorClass::Human],
                within(100, "pick"),
                vec![],
            )],
        ),
        codes::SCHEMA,
        &["`stall` fires it as its `on_deadline`"],
    );
    kernel.close().expect("close");
}

#[test]
fn replay_reproduces_journal_time_and_the_place_of_every_cell_on_it() {
    let (dir, mut kernel) = open_timed("jt-replay");
    let order = create(&mut kernel, "order", None, vec![]);
    // `hold`'s title is written at journal time 0.
    let hold = create(&mut kernel, "hold", None, vec![("title", string("kept"))]);
    advance(&mut kernel, 50_000).expect("advance");
    // 50 ms old: not stale yet.
    refused(
        action(&mut kernel, hold, "sweep"),
        codes::REQUIREMENTS_UNMET,
        &[],
    );
    // `fresh`'s title is written at journal time 50_000.
    let fresh = create(&mut kernel, "hold", None, vec![("title", string("new"))]);
    // The order's deadline fires at 100 ms; `fresh` is 70 ms old at 120 ms.
    match advance(&mut kernel, 120_000).expect("advance") {
        Reply::Advanced { fired, .. } => assert_eq!(fired, vec![(order, key("expire"))]),
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    refused(
        action(&mut kernel, fresh, "sweep"),
        codes::REQUIREMENTS_UNMET,
        &[],
    );

    // Plain replay: the D2 oracle sees journal time and every cell's place
    // on it.
    let live = digest(kernel.state());
    kernel.close().expect("close");
    let (mut reopened, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(
        digest(reopened.state()),
        live,
        "replay reproduces the state"
    );
    assert!(
        live.contains("logical_us=120000\n"),
        "the digest carries journal time: {}",
        live.lines().next().unwrap_or("")
    );
    // …and each cell's place on it: `hold`'s title was written at 0,
    // `fresh`'s at 50_000.
    for (node, written_us) in [(hold, "0"), (fresh, "50000")] {
        let line = live
            .lines()
            .find(|l| l.starts_with(&format!("c{}:", node.0)))
            .unwrap_or_else(|| panic!("no cell for node {node}: {live}"));
        assert!(
            line.ends_with(&format!("@{written_us}")),
            "node {node} written at {written_us}: {line}"
        );
    }
    assert_eq!(
        reopened.logical_us(),
        120_000,
        "journal time is the last ADVANCE_TIME"
    );
    assert_eq!(state_key(&reopened, order), "expired");
    // A restored cell reads as fresh as it did live — not as 120 ms old.
    refused(
        action(&mut reopened, fresh, "sweep"),
        codes::REQUIREMENTS_UNMET,
        &[],
    );

    // After a checkpoint — with NO later ADVANCE_TIME — the times come
    // from the pre-checkpoint journal alone.
    reopened.checkpoint().expect("checkpoint");
    let live = digest(reopened.state());
    reopened.close().expect("close");
    let (mut reopened, _) = Kernel::open(&dir, options()).expect("reopen after checkpoint");
    assert_eq!(
        digest(reopened.state()),
        live,
        "the pre-checkpoint journal carries the times"
    );
    assert_eq!(reopened.logical_us(), 120_000);

    // Time continues from there: `fresh` is 80 ms old at 130 ms.
    advance(&mut reopened, 130_000).expect("advance");
    refused(
        action(&mut reopened, fresh, "sweep"),
        codes::REQUIREMENTS_UNMET,
        &["stale"],
    );
    // `hold` is 130 ms old: stale, as it was live.
    assert!(matches!(
        action(&mut reopened, hold, "sweep").expect("stale → swept"),
        Reply::Action { .. }
    ));
    assert_eq!(state_key(&reopened, hold), "swept");
    reopened.close().expect("close");
}

#[test]
fn advance_time_never_joins_an_explicit_txn() {
    let (dir, mut kernel) = open_timed("jt-txn");
    kernel.begin_txn(0).expect("begin");
    // The session's own clock inside its txn is refused — and, as any
    // refusal inside the txn now does, ends it (DEC-53): nothing of it is
    // held, and the rollback is what ends it by name.
    refused(
        advance(&mut kernel, 1_000),
        codes::INVALID_KEY,
        &["never joins an explicit txn"],
    );
    assert!(!kernel.in_txn(0), "the refusal ended the txn");
    assert_eq!(kernel.txn_ended(0), Some("a failed advance_time"));
    kernel
        .rollback_txn(0)
        .expect("the rollback is acknowledged");
    assert_eq!(kernel.txn_ended(0), None);
    // A txn holds its command on the scratch…
    let seq_before = kernel.state().write_seq;
    kernel.begin_txn(0).expect("begin");
    create(&mut kernel, "hold", None, vec![]);
    // …and time moves quietly on the live state from outside the session:
    // DEC-56 (SQ-82) — a quiet tick that popped zero timers is not a writer.
    match kernel
        .advance_time(7, &subject(), 1_000)
        .expect("another session moves time")
    {
        Reply::Advanced { to_us, fired } => {
            assert_eq!(to_us, 1_000);
            assert!(fired.is_empty());
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    assert_eq!(kernel.logical_us(), 1_000);
    assert_eq!(
        kernel.state().write_seq,
        seq_before,
        "a quiet tick does not advance the conflict clock"
    );
    kernel
        .commit_txn(0)
        .expect("DEC-56: commit succeeds across a quiet tick");
    assert_eq!(kernel.state().write_seq, seq_before + 1);
    assert_eq!(
        journal_units(&dir)
            .iter()
            .filter(|u| kinds(u) == [RecordKind::AdvanceTime])
            .count(),
        1,
        "exactly one ADVANCE_TIME unit"
    );
    let live_digest = digest(kernel.state());
    let live_seq = kernel.state().write_seq;
    kernel.close().expect("close");
    let (reopened, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(digest(reopened.state()), live_digest, "replay digest");
    assert_eq!(
        reopened.state().write_seq,
        live_seq,
        "replay conflict clock matches live"
    );
    reopened.close().expect("close");
}

/// DEC-56 (SPEC-02 §12.58, SPEC-03 §9.12; SQ-82, T-529):
/// - quiet Host tick (`AdvanceTime` alone, 0 timers due) inside an open txn -> COMMIT succeeds;
/// - quiet grant-checked operator tick (`[AdvanceTime, Authz(allow)]`, 0 timers due) -> COMMIT succeeds;
/// - deadline firing (`AdvanceTime` + `Action`, due > 0) -> ORDER_CONFLICT;
/// - due-and-dropped deadline (`AdvanceTime` alone, unmet requirements, due > 0) -> ORDER_CONFLICT;
/// - elapsed transition lag (`AdvanceTime` alone, due > 0) -> ORDER_CONFLICT;
/// - elapsed guard lag (`AdvanceTime` alone, due > 0) -> ORDER_CONFLICT;
/// - live and replay agree on both state digest and `write_seq`.
#[test]
fn dec_56_quiet_tick_commits_while_firing_or_elapsing_timer_conflicts() {
    let (dir, mut kernel) = open_timed("dec56-quiet-vs-timers");
    // Extra schema: an admin role for a grant-checked operator tick, a model
    // with a lagged transition, and a model whose `on_deadline` requires a
    // title (so the deadline can become due and be dropped without firing).
    schema(
        &mut kernel,
        vec![
            SchemaOp::CreateRole(Role {
                key: key("admin"),
                scopes: vec![Scope::Administer],
            }),
            SchemaOp::GrantOp(Grant {
                role: key("admin"),
                subject: String::from("op"),
                target: GrantTarget::Database,
            }),
            SchemaOp::CreateStateModel(
                StateModel::new(
                    key("lag_flow"),
                    ModelClass::Finalizing,
                    vec![
                        state("waiting", "Waiting", false, false),
                        state("done", "Done", true, false),
                        state("cancelled", "Cancelled", false, true),
                    ],
                    key("waiting"),
                )
                .expect("lag model"),
            ),
            SchemaOp::CreateNodeType(NodeType {
                key: key("lag_node"),
                display_name: "LagNode".into(),
                parent_type: None,
                state_model: key("lag_flow"),
                attribute_sets: vec![key("task_meta")],
                key_type: key("ordinal"),
                state_locks: vec![],
            }),
            timed_op(
                "proceed",
                "lag_flow",
                "waiting",
                "done",
                vec![],
                vec![ActorClass::Human],
                TransitionTiming {
                    lag_ms: Some(50),
                    deadline_ms: None,
                    on_deadline: None,
                },
                vec![],
            ),
            timed_op(
                "abort_lag",
                "lag_flow",
                "waiting",
                "cancelled",
                vec![],
                vec![ActorClass::Human],
                TransitionTiming::default(),
                vec![],
            ),
            SchemaOp::CreateStateModel(
                StateModel::new(
                    key("guarded_dl_flow"),
                    ModelClass::Finalizing,
                    vec![
                        state("armed", "Armed", false, false),
                        state("done", "Done", true, false),
                        state("missed", "Missed", false, true),
                    ],
                    key("armed"),
                )
                .expect("guarded deadline model"),
            ),
            SchemaOp::CreateNodeType(NodeType {
                key: key("guarded_dl"),
                display_name: "GuardedDl".into(),
                parent_type: None,
                state_model: key("guarded_dl_flow"),
                attribute_sets: vec![key("task_meta")],
                key_type: key("ordinal"),
                state_locks: vec![],
            }),
            timed_op(
                "finish_dl",
                "guarded_dl_flow",
                "armed",
                "done",
                vec![],
                vec![ActorClass::Human],
                within(50, "dl_needs_title"),
                vec![],
            ),
            timed_op(
                "dl_needs_title",
                "guarded_dl_flow",
                "armed",
                "missed",
                vec!["has_title"],
                vec![],
                TransitionTiming::default(),
                vec![],
            ),
            timed_op(
                "auto_drop_hold",
                "hold_flow",
                "held",
                "dropped",
                vec![],
                vec![],
                TransitionTiming::default(),
                vec![],
            ),
        ],
    )
    .expect("extra timed schema");

    let op = lattice_tx::Subject::scoped("op", vec![lattice_validate::RequiredScope::Administer]);

    // (a) Quiet Host tick AND quiet grant-checked operator tick -> COMMIT succeeds.
    let seq_before = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin a");
    let h1 = create_in(&mut kernel, 1, "hold");
    kernel
        .advance_time(7, &subject(), 10_000)
        .expect("quiet host tick");
    kernel
        .advance_time(8, &op, 20_000)
        .expect("quiet operator tick (with AUTHZ allow)");
    assert_eq!(kernel.state().write_seq, seq_before);
    kernel
        .commit_txn(1)
        .expect("quiet host + operator ticks do not conflict");
    assert_eq!(kernel.state().write_seq, seq_before + 1);
    assert!(kernel.state().arrays().is_alive(h1));

    // (b) Deadline firing inside an open txn -> ORDER_CONFLICT.
    let order = create(&mut kernel, "order", None, vec![]);
    let seq_b = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin b");
    let _staged_b = create_in(&mut kernel, 1, "hold");
    match kernel
        .advance_time(7, &subject(), 150_000)
        .expect("deadline fires")
    {
        Reply::Advanced { fired, .. } => assert_eq!(fired, vec![(order, key("expire"))]),
        other => panic!("expected Advanced, got {other:?}"),
    }
    assert_eq!(kernel.state().write_seq, seq_b + 1);
    assert_eq!(
        kernel
            .commit_txn(1)
            .expect_err("deadline firing conflicts")
            .code,
        codes::ORDER_CONFLICT
    );

    // (c) Due-and-dropped deadline (fired is empty, only AdvanceTime record,
    //     yet due_timers == 1) -> ORDER_CONFLICT.
    let gdl = create(&mut kernel, "guarded_dl", None, vec![]);
    let seq_c = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin c");
    let _staged_c = create_in(&mut kernel, 1, "hold");
    match kernel
        .advance_time(7, &subject(), 250_000)
        .expect("deadline due and dropped")
    {
        Reply::Advanced { fired, .. } => assert!(fired.is_empty(), "unmet req dropped it"),
        other => panic!("expected Advanced, got {other:?}"),
    }
    assert_eq!(state_key(&kernel, gdl), "armed");
    assert_eq!(
        kernel.state().write_seq,
        seq_c + 1,
        "dropped deadline popped from wheel advances conflict clock"
    );
    assert_eq!(
        kernel
            .commit_txn(1)
            .expect_err("due-and-dropped deadline conflicts")
            .code,
        codes::ORDER_CONFLICT
    );

    // (d) Elapsed transition lag (fired is empty, only AdvanceTime record,
    //     due_timers == 1) -> ORDER_CONFLICT.
    let _ln = create(&mut kernel, "lag_node", None, vec![]);
    let seq_d = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin d");
    let _staged_d = create_in(&mut kernel, 1, "hold");
    match kernel
        .advance_time(7, &subject(), 350_000)
        .expect("lag elapses")
    {
        Reply::Advanced { fired, .. } => assert!(fired.is_empty()),
        other => panic!("expected Advanced, got {other:?}"),
    }
    assert_eq!(
        kernel.state().write_seq,
        seq_d + 1,
        "elapsed lag advances conflict clock"
    );
    assert_eq!(
        kernel
            .commit_txn(1)
            .expect_err("elapsed lag conflicts")
            .code,
        codes::ORDER_CONFLICT
    );

    // (e) Elapsed GUARD edge lag (fired is empty, only AdvanceTime record,
    //     due_timers == 1) -> ORDER_CONFLICT.
    let src = create(&mut kernel, "hold", None, vec![]);
    let dst = create(&mut kernel, "hold", None, vec![]);
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src,
                dst,
                kind: lattice_engine::dispatch::kinds::GUARD,
                aux: 0,
                guard: Some(lattice_engine::algebra::GuardParams {
                    sigma: key("held"),
                    tau: key("auto_drop_hold"),
                    lag_ms: Some(50),
                    predicate: None,
                }),
            },
        )
        .expect("armed guard with lag");
    let seq_e = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin e");
    let _staged_e = create_in(&mut kernel, 1, "hold");
    kernel
        .advance_time(7, &subject(), 450_000)
        .expect("guard lag elapses");
    assert_eq!(state_key(&kernel, dst), "dropped", "guard fired after lag");
    assert_eq!(kernel.state().write_seq, seq_e + 1);
    assert_eq!(
        kernel
            .commit_txn(1)
            .expect_err("elapsed guard lag conflicts")
            .code,
        codes::ORDER_CONFLICT
    );

    // Live vs replay identity: digest AND write_seq match on reopen.
    let live_digest = digest(kernel.state());
    let live_seq = kernel.state().write_seq;
    kernel.close().expect("close");
    let (reopened, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(digest(reopened.state()), live_digest, "D2 digest identity");
    assert_eq!(
        reopened.state().write_seq,
        live_seq,
        "live and replay compute the exact same conflict clock across quiet and timer-popping ticks"
    );
    reopened.close().expect("close");
}

fn create_in(kernel: &mut Kernel, session: u64, ty: &str) -> NodeId {
    match kernel
        .execute(
            session,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(ty),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("create in txn")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

/// DEC-56 scratch-clock law (T-529):
/// 1. An untouched explicit txn (`open.records.is_empty()`) follows a quiet
///    tick's `logical_us`, so a pre-existing node whose `EpochGte` became true
///    can act inside the txn and commit.
/// 2. Once a command has staged records in the txn, a quiet tick does NOT
///    advance the scratch's `logical_us` — preventing a second command in the
///    same atomic txn from falsely seeing elapsed time since the first
///    command, passing planning, and poisoning the kernel at commit!
#[test]
fn dec_56_empty_txn_follows_quiet_tick_and_staged_txn_never_poisons_on_commit() {
    let (dir, mut kernel) = open_timed("dec56-scratch-clock");
    schema(
        &mut kernel,
        vec![
            SchemaOp::CreateStateModel(
                StateModel::new(
                    key("lag_guard_flow"),
                    ModelClass::Finalizing,
                    vec![
                        state("waiting", "Waiting", false, false),
                        state("done", "Done", true, false),
                        state("cancelled", "Cancelled", false, true),
                    ],
                    key("waiting"),
                )
                .expect("model"),
            ),
            SchemaOp::CreateNodeType(NodeType {
                key: key("lag_guard"),
                display_name: "LagGuard".into(),
                parent_type: None,
                state_model: key("lag_guard_flow"),
                attribute_sets: vec![key("task_meta")],
                key_type: key("ordinal"),
                state_locks: vec![],
            }),
            timed_op(
                "go",
                "lag_guard_flow",
                "waiting",
                "done",
                vec![],
                vec![ActorClass::Human],
                TransitionTiming {
                    lag_ms: Some(50),
                    deadline_ms: None,
                    on_deadline: None,
                },
                vec![],
            ),
            timed_op(
                "cancel",
                "lag_guard_flow",
                "waiting",
                "cancelled",
                vec![],
                vec![ActorClass::Human],
                TransitionTiming::default(),
                vec![],
            ),
        ],
    )
    .expect("lag_guard schema");

    // 1. Pre-existing `hold` written at t = 0 (`stale` needs age >= 100_000 µs).
    let existing = create(&mut kernel, "hold", None, vec![("title", string("old"))]);
    kernel.begin_txn(1).expect("begin empty txn at t=0");
    // Quiet tick past 100_000 µs while `open.records` is empty -> scratch clock follows!
    kernel
        .advance_time(7, &subject(), 120_000)
        .expect("quiet tick");
    kernel
        .execute(
            1,
            &subject(),
            &Command::Action {
                node: existing,
                transition: key("sweep"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect("empty txn saw ticked time and passed EpochGte");
    kernel
        .commit_txn(1)
        .expect("commits cleanly at logical_us = 120_000");
    assert_eq!(state_key(&kernel, existing), "swept");

    // 2a. Poison-guard regression (lag_ms): `BEGIN` -> stage `lag_guard`
    //     node (lag = 50 ms) -> quiet tick +100 ms -> `ACTION go` MUST be
    //     refused at plan time, NOT pass planning and poison on commit!
    kernel.begin_txn(1).expect("begin lag poison test");
    let fresh_lag = create_in(&mut kernel, 1, "lag_guard");
    kernel
        .advance_time(7, &subject(), 220_000)
        .expect("quiet tick (fresh_lag is not live yet)");
    let refused_lag = kernel
        .execute(
            1,
            &subject(),
            &Command::Action {
                node: fresh_lag,
                transition: key("go"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect_err("lag_ms cannot elapse inside the same atomic txn");
    assert_eq!(refused_lag.code, codes::ORDER_CONFLICT, "{refused_lag}");
    assert!(
        refused_lag.detail.contains("lag 50 ms not elapsed"),
        "{refused_lag}"
    );
    kernel.rollback_txn(1).expect("clear ended txn");

    // 2b. Poison-guard regression (EpochGte): `BEGIN` -> stage `hold` with
    //     title -> quiet tick +200 ms -> `ACTION sweep` MUST be refused at
    //     plan time, NOT pass planning and poison on commit!
    kernel.begin_txn(1).expect("begin age poison test");
    let fresh_hold = match kernel
        .execute(
            1,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("hold"),
                parent: None,
                attrs: vec![(key("title"), string("born-in-txn"))],
            },
        )
        .expect("stage hold")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    kernel
        .advance_time(7, &subject(), 420_000)
        .expect("quiet tick");
    let refused_age = kernel
        .execute(
            1,
            &subject(),
            &Command::Action {
                node: fresh_hold,
                transition: key("sweep"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect_err("EpochGte cannot elapse inside the same atomic txn");
    assert_eq!(refused_age.code, codes::REQUIREMENTS_UNMET, "{refused_age}");
    kernel.rollback_txn(1).expect("clear ended txn");

    // Database is completely healthy, accepts new txns across quiet ticks, and
    // reopens with matching digest and conflict clock.
    kernel.begin_txn(1).expect("healthy txn");
    let survivor = create_in(&mut kernel, 1, "hold");
    kernel
        .advance_time(7, &subject(), 500_000)
        .expect("quiet tick");
    kernel.commit_txn(1).expect("healthy commit");
    assert!(kernel.state().arrays().is_alive(survivor));

    let live_digest = digest(kernel.state());
    let live_seq = kernel.state().write_seq;
    kernel.close().expect("close");
    let (reopened, _) = Kernel::open(&dir, options()).expect("reopen healthy db");
    assert_eq!(digest(reopened.state()), live_digest);
    assert_eq!(reopened.state().write_seq, live_seq);
    reopened.close().expect("close");
}
