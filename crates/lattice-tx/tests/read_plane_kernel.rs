//! T-406 — what the kernel adds for the read plane (SPEC-02 §12.13 c,
//! §12.18 b, §12.27, §12.32): a column's cell shape, a snapshot's graph and
//! attribute maps, `SCHEMA_READ` and its grant filter with time travel, the
//! server-owned life of cursors, and the watch on an uncovered subtree.

#[path = "common/mod.rs"]
mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::read::{CellType, Read, ReadReply};
use lattice_tx::{Command, Kernel, Subject};
use lattice_validate::RequiredScope;
use std::sync::Arc;

fn a_kernel(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel, NodeId) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let scopes = |who: &str, scopes: &[Scope]| {
        SchemaOp::CreateRole(Role {
            key: key(who),
            scopes: scopes.to_vec(),
        })
    };
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![
                    scopes(
                        "all_scopes",
                        &[
                            Scope::ReadSubtree,
                            Scope::WriteStructure,
                            Scope::WriteAttribute,
                            Scope::InvokeAction,
                            Scope::Administer,
                        ],
                    ),
                    scopes("reader", &[Scope::ReadSubtree]),
                ],
            },
        )
        .expect("the roles");
    {
        kernel
            .execute(
                0,
                &subject(),
                &Command::Grant {
                    grant: Grant {
                        role: key("all_scopes"),
                        subject: "alice".into(),
                        target: GrantTarget::Database,
                    },
                },
            )
            .expect("the grant");
    }
    let project = match kernel.execute(
        0,
        &subject(),
        &Command::CreateNode {
            graph: key("pm"),
            node_type: key("project"),
            parent: None,
            attrs: vec![],
        },
    ) {
        Ok(lattice_tx::Reply::Created(node)) => node,
        other => panic!("{other:?}"),
    };
    (dir, kernel, project)
}

fn read(kernel: &mut Kernel, subject: &Subject, read: &Read) -> ReadReply {
    match kernel.read_as(0, subject, read) {
        Ok(reply) => reply,
        Err(e) => panic!("{read:?}: {e:?}"),
    }
}

/// §12.13 c: a column's cell shape is its attribute's — a scalar, an enum's
/// values in declaration order, a record's fields in declaration order —
/// and a fold's result has the fold's shape (`count` an i64, `avg` an f64).
#[test]
fn a_columns_cell_shape_is_its_attributes_and_a_folds_is_its_own() {
    let (_dir, mut kernel, project) = a_kernel("cell-shape");
    let task = match kernel.execute(
        0,
        &subject(),
        &Command::CreateNode {
            graph: key("pm"),
            node_type: key("task"),
            parent: Some(project),
            attrs: vec![],
        },
    ) {
        Ok(lattice_tx::Reply::Created(node)) => node,
        other => panic!("{other:?}"),
    };
    let mut kernel = kernel;
    let shape = |kernel: &mut Kernel, attr: &str, fold: Option<lattice_tx::read::Kernel>| {
        let cursor = match read(
            kernel,
            &subject(),
            &Read::CursorOpen {
                attr: key(attr),
                selector: lattice_tx::read::Selector::Subtree(task),
                filter: Default::default(),
                kernel: fold,
            },
        ) {
            ReadReply::Cursor(id) => id,
            other => panic!("{other:?}"),
        };
        match read(
            kernel,
            &subject(),
            &Read::CursorFetch {
                cursor,
                budget: lattice_tx::read::Budget {
                    rows: 10,
                    bytes: 1 << 20,
                },
            },
        ) {
            ReadReply::Batch(page) => page.schema,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        shape(&mut kernel, "budget", None).cell,
        CellType::Scalar(ScalarType::Decimal {
            precision: 10,
            scale: 2
        })
    );
    assert_eq!(
        shape(&mut kernel, "log", None).cell,
        CellType::Scalar(ScalarType::I64)
    );
    assert_eq!(
        shape(&mut kernel, "prio", None).cell,
        CellType::Enum(vec![key("low"), key("high")])
    );
    assert_eq!(
        shape(&mut kernel, "evidence", None).cell,
        CellType::Record(vec![
            (key("f0"), CellType::Scalar(ScalarType::I64)),
            (key("f1"), CellType::Scalar(ScalarType::String)),
        ])
    );
    assert_eq!(
        shape(
            &mut kernel,
            "log",
            Some(lattice_tx::read::Kernel::Aggregate {
                f: lattice_tx::read::AggFn::Count
            })
        )
        .cell,
        CellType::Scalar(ScalarType::I64)
    );
    assert_eq!(
        shape(
            &mut kernel,
            "log",
            Some(lattice_tx::read::Kernel::Aggregate {
                f: lattice_tx::read::AggFn::Avg
            })
        )
        .cell,
        CellType::Scalar(ScalarType::F64)
    );
    // A latest-per-node fold hands back cells of the column's own shape.
    assert_eq!(
        shape(
            &mut kernel,
            "budget",
            Some(lattice_tx::read::Kernel::LatestPerNode)
        )
        .cell,
        CellType::Scalar(ScalarType::Decimal {
            precision: 10,
            scale: 2,
        })
    );
    kernel.close().expect("close");
}

/// §12.13 c: a snapshot names its graphs by id and the attributes its scalar
/// cells hold, with their shapes; a node's detail names its graph.
#[test]
fn a_snapshot_names_its_graphs_and_attributes() {
    let (_dir, mut kernel, project) = a_kernel("snapshot-maps");
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: project,
                attr: key("prio"),
                value: Value::Enum(0),
            },
        )
        .expect("set");
    let view = match read(
        &mut kernel,
        &subject(),
        &Read::Snapshot {
            graph: None,
            subtree: None,
            at_epoch: None,
        },
    ) {
        ReadReply::Snapshot(view) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(view.graphs.len(), 1);
    assert_eq!(view.graphs.values().next(), Some(&key("pm")));
    let (attr_key, shape) = &view.attributes[&lattice_core::ids::AttrId(
        view.scalars
            .iter()
            .find(|c| c.value == Value::Enum(0))
            .expect("the cell")
            .attr
            .0,
    )];
    assert_eq!(attr_key, &key("prio"));
    assert_eq!(shape, &CellType::Enum(vec![key("low"), key("high")]));
    let node = match read(&mut kernel, &subject(), &Read::NodeRead { node: project }) {
        ReadReply::Node(view) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(node.graph, Some(key("pm")));
    kernel.close().expect("close");
}

/// §12.27: SCHEMA_READ answers the catalog narrowed to the subject's grants
/// — every graph with a database grant, its own graph with a graph grant
/// (and only the grants on it), nothing without any grant — and as of
/// `at_epoch`.
#[test]
fn schema_read_is_the_catalog_narrowed_to_the_grants_and_as_of_an_epoch() {
    let (_dir, mut kernel, _project) = a_kernel("schema-read");
    let everyone = match read(
        &mut kernel,
        &subject(),
        &Read::SchemaRead { at_epoch: None },
    ) {
        ReadReply::Schema(view) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(everyone.catalog.graphs.len(), 1);
    assert!(
        everyone
            .catalog
            .grants
            .iter()
            .any(|g| g.subject == "alice" && g.target == GrantTarget::Database)
    );
    assert_eq!(everyone.schema_epoch, everyone.catalog.schema_epoch);
    let before = everyone.epoch;

    // A second graph; bob may read it alone; carol nothing.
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
        .expect("a graph");
    {
        let (who, target) = ("bob", GrantTarget::Graph(key("hr")));
        kernel
            .execute(
                0,
                &subject(),
                &Command::Grant {
                    grant: Grant {
                        role: key("reader"),
                        subject: who.into(),
                        target,
                    },
                },
            )
            .expect("the grant");
    }
    let scoped = |who: &str| Subject::scoped(who, vec![RequiredScope::ReadSubtree]);
    let bob = match read(
        &mut kernel,
        &scoped("bob"),
        &Read::SchemaRead { at_epoch: None },
    ) {
        ReadReply::Schema(view) => view,
        other => panic!("{other:?}"),
    };
    let graphs: Vec<&Key> = bob.catalog.graphs.keys().collect();
    assert_eq!(graphs, vec![&key("hr")], "a graph grant sees its graph");
    assert_eq!(bob.catalog.grants.len(), 1, "and the grants on it");
    assert_eq!(bob.catalog.grants[0].subject, "bob");
    assert_eq!(
        bob.catalog.node_types.len(),
        everyone.catalog.node_types.len(),
        "the definitions are metadata: everyone with a grant reads them"
    );
    let err = kernel
        .read_as(0, &scoped("carol"), &Read::SchemaRead { at_epoch: None })
        .expect_err("no grant");
    assert_eq!(err.code, lattice_tx::codes::FORBIDDEN);
    assert!(err.hint.contains("grant"), "{}", err.hint);

    // Time travel: the catalog before the second graph had one.
    let older = match read(
        &mut kernel,
        &subject(),
        &Read::SchemaRead {
            at_epoch: Some(before),
        },
    ) {
        ReadReply::Schema(view) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(older.catalog.graphs.len(), 1, "as of the older epoch");
    assert_eq!(older.epoch, before);
    assert!(older.schema_epoch < everyone.schema_epoch + 2);
    let now = match read(
        &mut kernel,
        &subject(),
        &Read::SchemaRead { at_epoch: None },
    ) {
        ReadReply::Schema(view) => view,
        other => panic!("{other:?}"),
    };
    assert_eq!(now.catalog.graphs.len(), 2);
    kernel.close().expect("close");
}

/// §8: the server owns the cursors' life — a session's go with it, and
/// every idle one past its TTL is swept, whatever session opened it.
#[test]
fn cursors_go_with_their_session_and_the_idle_ones_are_swept() {
    let dir = test_dir("cursor-life");
    let clock = test_clock();
    let mut kernel = Kernel::create(&dir, 1, options_with(Arc::clone(&clock))).expect("create");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("schema");
    let open = |kernel: &mut Kernel, session: u64| match kernel.read(
        session,
        &Read::CursorOpen {
            attr: key("log"),
            selector: lattice_tx::read::Selector::All,
            filter: Default::default(),
            kernel: None,
        },
    ) {
        Ok(ReadReply::Cursor(id)) => id,
        other => panic!("{other:?}"),
    };
    let (a, b, c) = (
        open(&mut kernel, 1),
        open(&mut kernel, 1),
        open(&mut kernel, 2),
    );
    assert_eq!(kernel.open_cursors().len(), 3);
    assert_eq!(
        kernel.forget_cursors(1),
        2,
        "session 1's two cursors go with it"
    );
    assert_eq!(kernel.open_cursors(), vec![c]);
    assert_eq!(kernel.forget_cursors(1), 0, "nothing left of it");
    assert_eq!(kernel.gc_cursors(), 0, "nothing is idle yet");
    clock.fetch_add(60_000_001, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        kernel.gc_cursors(),
        1,
        "the idle one is swept, whoever opened it"
    );
    assert!(kernel.open_cursors().is_empty());
    let _ = (a, b);
    // A cursor opened now is touched now: it is not idle.
    let d = open(&mut kernel, 2);
    assert!(matches!(
        kernel.read(
            2,
            &Read::CursorFetch {
                cursor: d,
                budget: lattice_tx::read::Budget {
                    rows: 1,
                    bytes: 1 << 20
                },
            }
        ),
        Ok(ReadReply::Batch(_))
    ));
    kernel.close().expect("close");
}

/// §12.18 b: a watch on a subtree no grant covers is `FORBIDDEN`, naming
/// the node and the scope, and the refusal is journaled; a covered subtree
/// is allowed, and the trusted host anything.
#[test]
fn a_watch_on_an_uncovered_subtree_is_refused_by_name_and_journaled() {
    let (dir, mut kernel, project) = a_kernel("watch-authz");
    let task = match kernel.execute(
        0,
        &subject(),
        &Command::CreateNode {
            graph: key("pm"),
            node_type: key("task"),
            parent: Some(project),
            attrs: vec![],
        },
    ) {
        Ok(lattice_tx::Reply::Created(node)) => node,
        other => panic!("{other:?}"),
    };
    kernel
        .execute(
            0,
            &subject(),
            &Command::Grant {
                grant: Grant {
                    role: key("reader"),
                    subject: "bob".into(),
                    target: GrantTarget::Node(task),
                },
            },
        )
        .expect("bob may read the task's subtree");
    let bob = Subject::scoped("bob", vec![RequiredScope::ReadSubtree]);
    kernel.authorize_watch(&bob, task).expect("a covered root");
    kernel
        .authorize_watch(&Subject::trusted("host"), project)
        .expect("the trusted host watches anything");
    let err = kernel
        .authorize_watch(&bob, project)
        .expect_err("the project is not covered");
    assert_eq!(err.code, lattice_tx::codes::FORBIDDEN);
    assert!(
        err.hint.contains("read_subtree") && err.hint.contains(&format!("node {}", project.0)),
        "{}",
        err.hint
    );
    // The denial is journaled: the last unit holds one record — the
    // refused WATCH_SUB, with its subject and its decision.
    let mut last: Vec<lattice_tx::records::RecordData> = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        last = txn
            .records
            .iter()
            .filter(|r| r.kind != lattice_storage::journal::RecordKind::Commit)
            .filter_map(|r| lattice_tx::records::Record::decode(r.kind, &r.payload).ok())
            .map(|r| r.data)
            .collect();
    })
    .expect("the journal");
    assert!(
        matches!(
            last.as_slice(),
            [lattice_tx::records::RecordData::Authz {
                subject,
                allow: false,
                command,
                ..
            }] if subject == "bob" && command == "WATCH_SUB"
        ),
        "{last:?}"
    );
    kernel.close().expect("close");
}

/// SPEC-02 §8, WPT-8.5 (the kernel's half): a dry run says what the commit
/// would — including the refusals the catalog cannot see, the kernel's
/// live-reference checks. Before T-409 `schema_plan` ran the catalog's plan
/// alone, so `DropGraph` on a graph with live nodes planned "accepted" and
/// the commit refused it (ED-64).
#[test]
fn a_dry_run_says_what_the_commit_would() {
    let (_dir, mut kernel, project) = a_kernel("dry-run");
    let live = match kernel.execute(
        0,
        &subject(),
        &Command::CreateNode {
            graph: key("pm"),
            node_type: key("task"),
            parent: Some(project),
            attrs: Vec::new(),
        },
    ) {
        Ok(lattice_tx::Reply::Created(node)) => node,
        other => panic!("{other:?}"),
    };
    let ops = vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("hr"),
            display_name: "HR".into(),
            created_at_us: 0,
        }),
        SchemaOp::DropGraph { key: key("pm") },
    ];
    let plan = kernel.schema_plan(&ops);
    assert_eq!(plan.len(), 2);
    assert!(plan[0].accepted, "the catalog takes the new graph");
    assert!(!plan[1].accepted, "the kernel refuses the live graph");
    let r13 = plan[1].r13.as_ref().expect("the rule");
    assert_eq!(r13.rule, "R13_IN_USE");
    assert!(r13.path.contains("live nodes"), "{}", r13.path);
    // The commit says the same, in the kernel error's shape.
    let err = kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect_err("refused");
    assert_eq!(err.code, lattice_tx::codes::R13_IN_USE);
    assert_eq!(err.hint, r13.path);
    assert!(err.detail.starts_with("op[1]"), "{}", err.detail);
    assert_eq!(
        kernel.state().schema.catalog.graphs.len(),
        1,
        "nothing applied"
    );
    // A default that does not conform to its attribute (DEC-06, R6) is a
    // dry-run refusal too.
    let bad_default = vec![SchemaOp::CreateAttribute(AttributeDef {
        key: key("when"),
        attr_type: AttrType::Scalar(ScalarType::I64),
        required: false,
        default: Some(Value::str("soon").expect("string")),
        codec_override: None,
        monotonicity: Monotonicity::None,
        write_scope: None,
    })];
    let plan = kernel.schema_plan(&bad_default);
    assert!(!plan[0].accepted, "{plan:?}");
    assert_eq!(
        plan[0].r13.as_ref().map(|r| r.rule),
        Some("R6_INVALID_DEFAULT")
    );
    let _ = live;
    kernel.close().expect("close");
}
