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
//!   nothing that exists; R13 against live data; replay across epochs.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::{RecordValue, Value};
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::read::KeyScope;
use lattice_tx::{AlignedCell, Command, Kernel, KernelError, Read, ReadReply, Reply, Row, codes};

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

fn open_fixture(name: &str) -> (Kernel, std::path::PathBuf) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops()).expect("fixture schema");
    (kernel, dir)
}

// -- SPEC-01 §4: EnumType ------------------------------------------------------

/// SGT-4.1: add a value, write a cell with it, try to remove it — the drain
/// discipline first, then the live cell; once the cell is drained the
/// removal succeeds and the journal replays to the same catalog.
#[test]
fn sgt_4_1_an_enum_value_a_live_cell_holds_cannot_be_removed() {
    let (mut kernel, dir) = open_fixture("sgt-4-1");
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
    let (mut kernel, dir) = open_fixture("sgt-4-3");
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
    let (mut kernel, dir) = open_fixture("sgt-5-4");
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
    let (mut kernel, _dir) = open_fixture("sgt-6-1");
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
    let (mut kernel, _dir) = open_fixture("sgt-6-3");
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
    let (mut kernel, _dir) = open_fixture("sgt-7-1");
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
    let (mut kernel, _dir) = open_fixture("sgt-7-3");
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
    let (mut kernel, _dir) = open_fixture("sgt-13-1");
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
    let (mut kernel, _dir) = open_fixture("sgt-16-4");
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
    let (mut kernel, _dir) = open_fixture("r13-state");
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
    refused(
        schema(
            &mut kernel,
            vec![SchemaOp::RemoveState {
                model_key: key("task_flow"),
                state_key: key("running"),
            }],
        ),
        codes::R13_IN_USE,
        &["transition `start`", "transition `fail`"],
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
    let (mut kernel, dir) = open_fixture("dec-08");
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
    let (mut kernel, dir) = open_fixture("dec-07");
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
