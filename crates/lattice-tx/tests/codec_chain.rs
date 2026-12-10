//! T-316 acceptance, the default chain as the kernel writes it (SPEC-03 §5,
//! §9.14; BACKLOG SQ-25). A checkpoint builds one part per `(graph,
//! attribute)`; the part header says which chain encoded it:
//!
//! - the VALUE codec follows the attribute's declared kind — Timestamp and
//!   Duration → delta-of-delta, f64 → Gorilla, enum / string → dictionary,
//!   bool → bit-pack, integer → delta, bytes / decimal / record → identity;
//! - the FRAME stage is zstd for every kind but bool, from the host policy;
//! - an `AttributeDef` codec override pins the whole chain and wins over the
//!   default; a name the registry does not define fails the checkpoint by
//!   name;
//! - what is read through framed parts is what was written, before and after
//!   a restart.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::{Decimal, RecordValue, Value};
use lattice_schema::entities::*;
use lattice_schema::txn::SchemaOp;
use lattice_storage::codecs::{
    BITPACK, DELTA, DELTA_OF_DELTA, DICTIONARY, GORILLA, IDENTITY, NO_FRAME, ZSTD,
};
use lattice_storage::part::Part;
use lattice_tx::{Command, Kernel, KernelOptions, Reply, Row};
use std::path::Path;

/// Options with every non-bool part framed (threshold 0) — the chain test's
/// setting; the profile thresholds are `config_wpt10`'s.
fn framed(dir_level: u32) -> KernelOptions {
    let mut options = options();
    options.limits.zstd_level = dir_level;
    options.limits.zstd_min_part_bytes = 0;
    options
}

fn attr(k: &str, ty: AttrType, codec: Option<&str>) -> SchemaOp {
    SchemaOp::CreateAttribute(AttributeDef {
        key: key(k),
        attr_type: ty,
        required: false,
        default: None,
        codec_override: codec.map(str::to_string),
        monotonicity: Monotonicity::None,
        write_scope: None,
    })
}

/// The fixture catalog plus a `flag` boolean (the one kind with no frame)
/// in the task's scalar set.
fn schema_with_bool() -> Vec<SchemaOp> {
    let mut ops = schema_ops();
    let set = ops
        .iter_mut()
        .find(|op| matches!(op, SchemaOp::CreateAttributeSet(s) if s.key == key("task_meta")))
        .expect("the task_meta set is in the fixture");
    if let SchemaOp::CreateAttributeSet(set) = set {
        set.members.push(key("flag"));
    }
    let at = ops
        .iter()
        .position(|op| matches!(op, SchemaOp::CreateAttributeSet(_)))
        .expect("a set follows the attributes");
    ops.insert(at, attr("flag", AttrType::Scalar(ScalarType::Bool), None));
    ops
}

fn install(kernel: &mut Kernel, ops: Vec<SchemaOp>) {
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("schema");
}

fn record(i: i64) -> Value {
    Value::Record(
        RecordValue::from_pairs(&[
            (0, Value::I64(i)),
            (1, Value::str(format!("note {i}")).expect("str")),
        ])
        .expect("record"),
    )
}

/// One task with a cell of every scalar kind, and rows in both table sets.
fn write_everything(kernel: &mut Kernel) -> NodeId {
    let project = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("project")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    let task = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("task"),
                parent: Some(project),
                attrs: vec![
                    (key("title"), Value::str("every kind").expect("str")),
                    (key("amount"), Value::I64(5)),
                    (key("owner"), Value::NodeRef(project)),
                    (key("evidence"), record(1)),
                    (key("prio"), Value::Enum(1)),
                    (
                        key("budget"),
                        Value::Decimal(Decimal::new(123_456, 10, 2).expect("decimal")),
                    ),
                    (key("due_at"), Value::Timestamp(1_700_000_000_000_000)),
                    (key("sla"), Value::Duration(86_400_000_000)),
                    (
                        key("blob"),
                        Value::bytes(vec![1, 2, 3, 4, 5]).expect("bytes"),
                    ),
                    (key("flag"), Value::Bool(true)),
                ],
            },
        )
        .expect("task")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: task,
                set: key("task_table"),
                rows: (0..40)
                    .map(|i| Row {
                        k_skip: 0,
                        cells: vec![
                            (key("log"), Value::I64(i * 1_000)),
                            (key("reading"), Value::F64(i as f64 / 3.0)),
                        ],
                    })
                    .collect(),
            },
        )
        .expect("rows");
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: task,
                set: key("scores"),
                rows: (0..40)
                    .map(|i| Row {
                        k_skip: 0,
                        cells: vec![(key("score"), Value::I64(i))],
                    })
                    .collect(),
            },
        )
        .expect("scores");
    task
}

/// `(value codec, frame codec)` of the part that holds `attr`, read from
/// the part file's header.
fn chain_of(dir: &Path, kernel: &Kernel, attr: &str) -> (u8, u8) {
    let want = kernel
        .state()
        .schema
        .attr_id_lineage()
        .get(&key(attr))
        .unwrap_or_else(|| panic!("attribute `{attr}` is in the lineage"))
        .0;
    let (_, part_id) = kernel
        .part_columns()
        .into_iter()
        .find(|((_, id), _)| *id == want)
        .unwrap_or_else(|| panic!("attribute `{attr}` has a part after the checkpoint"));
    let path = dir.join("parts").join(format!("{part_id:012}.lpart"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let part = Part::from_bytes(&bytes).expect("the part parses");
    (part.chain.value, part.chain.frame)
}

/// The size of the part that holds `attr`.
fn size_of(dir: &Path, kernel: &Kernel, attr: &str) -> u64 {
    let want = kernel
        .state()
        .schema
        .attr_id_lineage()
        .get(&key(attr))
        .unwrap_or_else(|| panic!("attribute `{attr}` is in the lineage"))
        .0;
    let (_, part_id) = kernel
        .part_columns()
        .into_iter()
        .find(|((_, id), _)| *id == want)
        .unwrap_or_else(|| panic!("attribute `{attr}` has a part"));
    std::fs::metadata(dir.join("parts").join(format!("{part_id:012}.lpart")))
        .expect("part file")
        .len()
}

fn fresh(name: &str, ops: Vec<SchemaOp>) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, framed(3)).expect("create");
    install(&mut kernel, ops);
    (dir, kernel)
}

/// SPEC-03 §5 as §9.14 reads it, attribute kind by attribute kind.
#[test]
fn every_attribute_kind_gets_its_chain_and_bool_gets_no_frame() {
    let (dir, mut kernel) = fresh("chain-kinds", schema_with_bool());
    let task = write_everything(&mut kernel);
    kernel.checkpoint().expect("checkpoint");

    for (attr_key, want) in [
        ("title", (DICTIONARY, ZSTD)),
        ("owner", (DELTA, ZSTD)),
        ("evidence", (IDENTITY, ZSTD)),
        ("prio", (DICTIONARY, ZSTD)),
        ("budget", (IDENTITY, ZSTD)),
        ("due_at", (DELTA_OF_DELTA, ZSTD)),
        ("sla", (DELTA_OF_DELTA, ZSTD)),
        ("blob", (IDENTITY, ZSTD)),
        ("flag", (BITPACK, NO_FRAME)),
        ("log", (DELTA, ZSTD)),
        ("reading", (GORILLA, ZSTD)),
        ("score", (DELTA, ZSTD)),
    ] {
        assert_eq!(
            chain_of(&dir, &kernel, attr_key),
            want,
            "attribute `{attr_key}`"
        );
    }
    assert_eq!(chain_of(&dir, &kernel, "amount"), (DELTA, ZSTD));

    // What was written is what a cursor reads, through the frames.
    let reply = kernel
        .read(0, &lattice_tx::Read::NodeRead { node: task })
        .expect("node read");
    let lattice_tx::ReadReply::Node(view) = reply else {
        panic!("expected a node view");
    };
    let due = view
        .scalars
        .iter()
        .find(|(k, _)| *k == key("due_at"))
        .expect("due_at");
    assert_eq!(due.1, Value::Timestamp(1_700_000_000_000_000));
    assert!(task.0 > 0);
}

/// SFT-5.2: an override pins the whole chain — the named value codec and no
/// frame — and wins over a default that would be smaller.
#[test]
fn an_override_pins_the_whole_chain_and_wins_over_the_default() {
    let mut ops = schema_ops();
    let at = ops
        .iter()
        .position(|op| matches!(op, SchemaOp::CreateAttributeSet(_)))
        .expect("a set follows the attributes");
    ops.insert(
        at,
        attr(
            "pinned",
            AttrType::Scalar(ScalarType::String),
            Some("identity"),
        ),
    );
    let set = ops
        .iter_mut()
        .find(|op| matches!(op, SchemaOp::CreateAttributeSet(s) if s.key == key("task_meta")))
        .expect("task_meta");
    if let SchemaOp::CreateAttributeSet(set) = set {
        set.members.push(key("pinned"));
    }
    let (dir, mut kernel) = fresh("chain-override", ops);
    let text = "the same long line of text, repeated, repeated, repeated";
    let project = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("project")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    for _ in 0..30 {
        kernel
            .execute(
                0,
                &subject(),
                &Command::CreateNode {
                    graph: key("pm"),
                    node_type: key("task"),
                    parent: Some(project),
                    attrs: vec![
                        (key("title"), Value::str(text).expect("str")),
                        (key("pinned"), Value::str(text).expect("str")),
                    ],
                },
            )
            .expect("task");
    }
    kernel.checkpoint().expect("checkpoint");

    assert_eq!(
        chain_of(&dir, &kernel, "pinned"),
        (IDENTITY, NO_FRAME),
        "the override's chain, whole"
    );
    assert_eq!(
        chain_of(&dir, &kernel, "title"),
        (DICTIONARY, ZSTD),
        "the default next to it"
    );
    let (pinned, default) = (
        size_of(&dir, &kernel, "pinned"),
        size_of(&dir, &kernel, "title"),
    );
    assert!(
        pinned > default,
        "identity + no frame ({pinned}) is larger than dictionary + zstd ({default}) — and it is what was asked for"
    );
}

/// A codec override the registry does not define is refused by name when
/// the part would be written — never silently defaulted.
#[test]
fn an_unknown_override_name_fails_the_checkpoint_by_name() {
    let mut ops = schema_ops();
    let at = ops
        .iter()
        .position(|op| matches!(op, SchemaOp::CreateAttributeSet(_)))
        .expect("a set follows the attributes");
    ops.insert(
        at,
        attr("odd", AttrType::Scalar(ScalarType::I64), Some("lz4")),
    );
    let set = ops
        .iter_mut()
        .find(|op| matches!(op, SchemaOp::CreateAttributeSet(s) if s.key == key("task_meta")))
        .expect("task_meta");
    if let SchemaOp::CreateAttributeSet(set) = set {
        set.members.push(key("odd"));
    }
    let (_dir, mut kernel) = fresh("chain-unknown", ops);
    let project = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("project")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("task"),
                parent: Some(project),
                attrs: vec![(key("odd"), Value::I64(1))],
            },
        )
        .expect("task");
    let err = kernel.checkpoint().expect_err("the codec does not exist");
    assert!(
        err.to_string().contains("pins codec `lz4`"),
        "names the attribute and the codec: {err}"
    );
}

/// Through framed parts: cursor == engine store, and a restart changes
/// nothing (replay identity).
#[test]
fn framed_parts_read_back_identically_before_and_after_a_restart() {
    let (dir, mut kernel) = fresh("chain-restart", schema_with_bool());
    let task = write_everything(&mut kernel);
    kernel.checkpoint().expect("checkpoint");
    let cells = |kernel: &mut Kernel| {
        let mut out = Vec::new();
        for attr in ["log", "reading", "score", "due_at", "title"] {
            let cursor = kernel
                .read(
                    0,
                    &lattice_tx::Read::CursorOpen {
                        attr: key(attr),
                        selector: lattice_tx::Selector::Subtree(task),
                        filter: Default::default(),
                        kernel: None,
                    },
                )
                .expect("open");
            let lattice_tx::ReadReply::Cursor(id) = cursor else {
                panic!("expected a cursor id");
            };
            loop {
                let reply = kernel
                    .read(
                        0,
                        &lattice_tx::Read::CursorFetch {
                            cursor: id,
                            budget: lattice_tx::Budget {
                                rows: 16,
                                bytes: 1 << 20,
                            },
                        },
                    )
                    .expect("fetch");
                let lattice_tx::ReadReply::Batch(batch) = reply else {
                    panic!("expected a batch");
                };
                for row in &batch.rows {
                    out.push(format!(
                        "{}:{}:{}={:?}@{}",
                        row.node, row.attr.0, row.k, row.value, row.lsn
                    ));
                }
                if !batch.remaining {
                    break;
                }
            }
        }
        out
    };
    let before = cells(&mut kernel);
    assert_eq!(
        before.len(),
        40 * 3 + 1 + 1,
        "120 vector cells and two scalars"
    );
    let digest_before = digest(kernel.state());
    kernel.close().expect("close");

    let mut reopened = Kernel::open(dir.path(), framed(3)).expect("reopen").0;
    assert_eq!(
        cells(&mut reopened),
        before,
        "the same cells, values and LSNs"
    );
    assert_eq!(
        digest(reopened.state()),
        digest_before,
        "replay identity through the frames"
    );
    reopened.close().expect("close");
}

/// A threshold above every part leaves every part unframed — the policy is
/// the host's, per database.
#[test]
fn a_high_threshold_leaves_every_part_unframed() {
    let dir = test_dir("chain-threshold");
    let mut options = framed(3);
    options.limits.zstd_min_part_bytes = u64::MAX;
    let mut kernel = Kernel::create(&dir, 1, options).expect("create");
    install(&mut kernel, schema_with_bool());
    write_everything(&mut kernel);
    kernel.checkpoint().expect("checkpoint");
    for attr_key in ["title", "due_at", "reading", "evidence", "log"] {
        assert_eq!(
            chain_of(&dir, &kernel, attr_key).1,
            NO_FRAME,
            "attribute `{attr_key}`"
        );
    }
    kernel.close().expect("close");
}
