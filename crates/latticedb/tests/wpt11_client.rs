//! WPT-1.1 in its full form (SPEC-02 §1; TASKS.md T-514): ONE client at
//! three reach distances — library calls, a Unix socket, TCP with TLS. The
//! same commands over each leave the same journal: each unit's records, by
//! LSN and by kind. The wire's two legs are `lattice-client` itself.

#![allow(dead_code)]

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use lattice_client::connect::parse as connection;
use lattice_client::{Credentials, Options};

/// What the journal holds: per unit, each record's LSN and kind.
fn shape(dir: &std::path::Path) -> Vec<Vec<(u64, String)>> {
    let mut out = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != lattice_storage::journal::RecordKind::Commit)
                .map(|r| {
                    let kind = format!(
                        "{:?}/{:?}",
                        r.kind,
                        std::mem::discriminant(
                            &Record::decode(r.kind, &r.payload).expect("decodes").data,
                        )
                    );
                    (r.lsn, kind)
                })
                .collect(),
        );
    })
    .expect("the journal recovers");
    out
}

fn client_options() -> Options {
    Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE
            | lattice_wire::handshake::Capabilities::ARROW,
        client_max_frame: 64 * 1024,
        budget: Duration::from_secs(10),
        resume: None,
        layout_sockets: None,
    }
}

/// A password's credentials, plain SCRAM.
fn password<'a>(user: &'a str, password: &'a str) -> Credentials<'a> {
    Credentials::Password {
        username: user,
        password,
        binding: None,
    }
}

/// The one workload WPT-1.1 runs at every reach distance, and what it
/// reads back. Every class §7 is in it: a create with a parent, the two
/// appends, an edge of two kinds (a GUARD's parameters with it), two
/// actions, a transaction that commits and one that fails, a grant and its
/// revoke, a schema txn, a delete and an unlink; then a node's detail and
/// a snapshot, read back typed (§8). The nodes take the ids 0, 1, 2, 3 in
/// this order on every distance.
mod workload {
    use super::*;
    use arrow::array::types::{Float64Type, Int64Type, UInt32Type, UInt64Type};
    use arrow::array::{Array, AsArray};
    use arrow::datatypes::DataType;
    use arrow::record_batch::RecordBatch;
    use lattice_client::read::{NodeRead, Scope, Snapshot};
    use lattice_client::request::{Ack, Actor, Guard, Request, Row, Target, Txn, ack_of};
    use lattice_client::{Read, Stream};
    use lattice_core::ids::NodeId;
    use lattice_engine::algebra::GuardParams;
    use lattice_engine::dispatch::kinds;
    use lattice_schema::entities::{Grant, GrantTarget};
    use lattice_tx::read::{GraphView, NodeView, Read as ReadOp, ReadReply};
    use lattice_tx::{Command, Reply, Row as KernelRow};
    use lattice_validate::RequiredScope;

    /// The node whose detail every distance reads.
    /// A session the crate opened.
    type Client = lattice_client::Session<Stream>;

    const TASK: u32 = 1;

    fn string(text: &str) -> Value {
        Value::str(text).expect("a string")
    }

    /// The subject every distance acts as: `alice`, checked against the
    /// catalog's grants as every wire session is (SPEC-02 §12.18) — the
    /// authorization of each command is journaled on both sides.
    fn alice() -> lattice_tx::Subject {
        lattice_tx::Subject::scoped(
            "alice",
            vec![
                RequiredScope::ReadSubtree,
                RequiredScope::WriteStructure,
                RequiredScope::WriteAttribute,
                RequiredScope::InvokeAction,
                RequiredScope::Administer,
            ],
        )
    }

    /// The schema txn's one op: a graph.
    fn schema_step() -> Vec<SchemaOp> {
        vec![SchemaOp::CreateGraph(GraphSchema {
            key: key("docs"),
            display_name: "Documents".into(),
            created_at_us: 0,
        })]
    }

    fn create(session: &mut Client, node_type: &str, parent: Option<u32>) -> u32 {
        Request::create_node(session, "pm", node_type, parent)
            .unwrap_or_else(|e| panic!("create a {node_type}: {e}"))
    }

    fn set(session: &mut Client, node: u32, attr: &str, value: Value) {
        Request::AttrSet {
            node,
            attr: attr.into(),
            value,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("set {attr} on node {node}: {e}"));
    }

    fn append_cells(session: &mut Client, node: u32, attr: &str, cells: &[(u64, Value)]) {
        Request::CellsAppend {
            node,
            attr: attr.into(),
            cells: cells.to_vec(),
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("append to {attr}: {e}"));
    }

    fn append_rows(session: &mut Client, node: u32) {
        let row = |k_skip: u32, log: i64, reading: f64| Row {
            k_skip,
            cells: vec![
                ("log".into(), Value::I64(log)),
                ("reading".into(), Value::F64(reading)),
            ],
        };
        Request::RowAppend {
            node,
            table_set: "task_table".into(),
            rows: vec![row(0, 200, 0.5), row(3, 201, 1.5)],
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("append rows to node {node}: {e}"));
    }

    fn link(session: &mut Client, src: u32, dst: u32, kind: u8, guard: Option<Guard>) -> u64 {
        let reply = Request::Link {
            src,
            dst,
            kind,
            aux: 0,
            guard,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("link {src} -> {dst}: {e}"));
        ack_of(&reply).expect("an ACK").edge.expect("the edge's id")
    }

    fn action(session: &mut Client, node: u32, transition: &str) -> Option<String> {
        let reply = Request::Action {
            node,
            transition: transition.into(),
            actor: Actor::Human,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("action {transition} on node {node}: {e}"));
        ack_of(&reply).expect("an ACK").state
    }

    fn txn(session: &mut Client, step: Txn) -> Ack {
        let reply = Request::Txn(step)
            .send_with(session)
            .unwrap_or_else(|e| panic!("txn {step:?}: {e}"));
        ack_of(&reply).expect("an ACK")
    }

    fn the_guard() -> Guard {
        Guard {
            sigma: "failed".into(),
            tau: "auto_done".into(),
            lag_ms: Some(100),
            predicate: None,
        }
    }

    /// The workload over the wire, by `lattice-client`; what it read back
    /// is the answer. The session is left open for its BYE.
    pub fn by_wire(session: &mut Client) -> Facts {
        let root = create(session, "project", None);
        let task = create(session, "task", Some(root));
        let second = create(session, "task", Some(root));
        let spare = create(session, "subtask", Some(task));
        set(session, task, "title", string("first"));
        set(session, task, "amount", Value::I64(12));
        append_cells(
            session,
            task,
            "log",
            &[(0, Value::I64(100)), (1, Value::I64(101))],
        );
        append_rows(session, second);
        let edge = link(session, second, task, kinds::AND, None);
        link(session, root, task, kinds::GUARD, Some(the_guard()));
        assert_eq!(
            action(session, task, "start").as_deref(),
            Some("running"),
            "the first action"
        );

        // A transaction that commits: one unit, a range of LSNs.
        txn(session, Txn::Begin);
        set(session, root, "title", string("root"));
        append_cells(session, task, "log", &[(2, Value::I64(102))]);
        let committed = txn(session, Txn::Commit);
        assert!(
            committed.lsns.is_some_and(|(first, last)| first < last),
            "one unit of several records: {committed:?}"
        );

        // A transaction that fails: nothing of it is applied, and nothing
        // runs behind the failure as auto-commit (SPEC-02 §12.30).
        txn(session, Txn::Begin);
        let refused = Request::DeleteNode {
            node: root,
            cascade: false,
        }
        .send_with(session)
        .expect_err("a parent with children is not deleted");
        assert!(refused.is_refused(codes::HAS_DEPENDENTS), "{refused}");
        let refused = Request::AttrSet {
            node: task,
            attr: "title".into(),
            value: string("behind the failure"),
        }
        .send_with(session)
        .expect_err("nothing runs behind a failure");
        assert!(refused.is_refused(codes::NO_OPEN_TXN), "{refused}");
        txn(session, Txn::Rollback);

        // A grant, and its revoke.
        Request::Grant {
            role: "writer".into(),
            subject: "bob".into(),
            target: Target::Database,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("the grant: {e}"));
        Request::Revoke {
            role: "writer".into(),
            subject: "bob".into(),
            target: Target::Database,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("the revoke: {e}"));

        // A schema txn: one schema epoch.
        let reply = Request::SchemaTxn { ops: schema_step() }
            .send_with(session)
            .unwrap_or_else(|e| panic!("the schema txn: {e}"));
        assert!(
            ack_of(&reply).expect("an ACK").schema_epoch.is_some(),
            "the ACK carries the epoch it brought"
        );

        // A node deleted — it has no dependents — and an edge unlinked.
        Request::DeleteNode {
            node: spare,
            cascade: false,
        }
        .send_with(session)
        .unwrap_or_else(|e| panic!("the spare is deleted: {e}"));
        Request::Unlink { edge }
            .send_with(session)
            .unwrap_or_else(|e| panic!("the edge is unlinked: {e}"));

        set(session, task, "amount", Value::I64(20));
        assert_eq!(
            action(session, task, "complete").as_deref(),
            Some("done"),
            "the second action"
        );

        read_by_wire(session)
    }

    /// One vector of a node, as every distance tells it.
    type VectorFacts = (
        String,
        u64,
        Option<u64>,
        Option<u64>,
        Vec<(u64, Value)>,
        Vec<(u64, Value)>,
    );

    /// One node of a snapshot: `(node, graph, type, parent, state)`.
    type NodeRow = (u32, String, Option<String>, Option<u32>, Option<String>);

    /// One node as every distance tells it.
    #[derive(Debug, PartialEq)]
    pub struct NodeFacts {
        node: u32,
        graph: Option<String>,
        type_key: Option<String>,
        state: Option<String>,
        parent: Option<u32>,
        scalars: Vec<(String, Value)>,
        /// `(attr, count, first_k, last_k, head, tail)`.
        vectors: Vec<VectorFacts>,
    }

    impl From<NodeRead> for NodeFacts {
        fn from(read: NodeRead) -> Self {
            Self {
                node: read.node,
                graph: read.graph,
                type_key: read.type_key,
                state: read.state,
                parent: read.parent,
                scalars: read.scalars,
                vectors: read
                    .vectors
                    .into_iter()
                    .map(|v| (v.attr, v.count, v.first_k, v.last_k, v.head, v.tail))
                    .collect(),
            }
        }
    }

    fn node_view(view: &NodeView) -> NodeFacts {
        NodeFacts {
            node: view.node.node,
            graph: view.graph.as_ref().map(|k| k.to_string()),
            type_key: view.node.type_key.as_ref().map(|k| k.to_string()),
            state: view.node.state_key.as_ref().map(|k| k.to_string()),
            parent: view.node.parent,
            scalars: view
                .scalars
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            vectors: view
                .vectors
                .iter()
                .map(|v| {
                    (
                        v.attr.to_string(),
                        v.count,
                        v.first_k,
                        v.last_k,
                        v.head.clone(),
                        v.tail.clone(),
                    )
                })
                .collect(),
        }
    }

    /// A snapshot as every distance tells it.
    #[derive(Debug, PartialEq)]
    pub struct SnapshotFacts {
        epoch: u64,
        /// `(node, graph, type, parent, state)`.
        nodes: Vec<NodeRow>,
        /// `(edge, src, dst, kind, aux)`.
        edges: Vec<(u64, u32, u32, String, u32)>,
        /// `(node, attr, value)`: the cells at `k = 0`, sorted.
        scalars: Vec<(u32, String, String)>,
    }

    /// What the distances read back.
    #[derive(Debug, PartialEq)]
    pub struct Facts {
        node: NodeFacts,
        snapshot: SnapshotFacts,
    }

    /// A cell's text, the same from a value and from an Arrow column.
    fn text(value: &Value) -> String {
        match value {
            Value::I64(v) => v.to_string(),
            Value::F64(v) => v.to_string(),
            Value::Str(s) => s.to_string(),
            other => panic!("the workload writes i64, f64 and string cells: {other:?}"),
        }
    }

    fn view_facts(view: &GraphView) -> SnapshotFacts {
        let mut scalars: Vec<(u32, String, String)> = view
            .scalars
            .iter()
            .map(|cell| {
                (
                    cell.node,
                    view.attributes[&cell.attr].0.to_string(),
                    text(&cell.value),
                )
            })
            .collect();
        scalars.sort();
        SnapshotFacts {
            epoch: view.epoch,
            nodes: view
                .nodes
                .iter()
                .map(|n| {
                    (
                        n.node,
                        view.graphs[&n.graph].to_string(),
                        n.type_key.as_ref().map(|k| k.to_string()),
                        n.parent,
                        n.state_key.as_ref().map(|k| k.to_string()),
                    )
                })
                .collect(),
            edges: view
                .edges
                .iter()
                .map(|e| {
                    (
                        e.edge_id,
                        e.src,
                        e.dst,
                        lattice_wire::arrow::edge_kind_name(e.kind)
                            .expect("a registered kind")
                            .to_string(),
                        e.aux,
                    )
                })
                .collect(),
            scalars,
        }
    }

    fn snapshot_facts(snapshot: &Snapshot) -> SnapshotFacts {
        let u32_at = |batch: &RecordBatch, column: usize, row: usize| {
            batch.column(column).as_primitive::<UInt32Type>().value(row)
        };
        let text_at = |batch: &RecordBatch, column: usize, row: usize| -> Option<String> {
            let array = batch.column(column);
            if array.is_null(row) {
                return None;
            }
            Some(match array.data_type() {
                DataType::Utf8 => array.as_string::<i32>().value(row).to_string(),
                DataType::Int64 => array.as_primitive::<Int64Type>().value(row).to_string(),
                DataType::Float64 => array.as_primitive::<Float64Type>().value(row).to_string(),
                other => panic!("the workload's columns are strings, i64 and f64: {other:?}"),
            })
        };
        let (nodes, edges, scalars) = (&snapshot.nodes, &snapshot.edges, &snapshot.scalars);
        let mut cells = Vec::new();
        for row in 0..scalars.num_rows() {
            for column in 1..scalars.num_columns() {
                if let Some(text) = text_at(scalars, column, row) {
                    cells.push((
                        u32_at(scalars, 0, row),
                        scalars.schema().field(column).name().clone(),
                        text,
                    ));
                }
            }
        }
        cells.sort();
        SnapshotFacts {
            epoch: snapshot.epoch,
            nodes: (0..nodes.num_rows())
                .map(|row| {
                    (
                        u32_at(nodes, 0, row),
                        text_at(nodes, 1, row).expect("a graph"),
                        text_at(nodes, 2, row),
                        if nodes.column(4).is_null(row) {
                            None
                        } else {
                            Some(u32_at(nodes, 4, row))
                        },
                        text_at(nodes, 3, row),
                    )
                })
                .collect(),
            edges: (0..edges.num_rows())
                .map(|row| {
                    (
                        edges.column(0).as_primitive::<UInt64Type>().value(row),
                        u32_at(edges, 1, row),
                        u32_at(edges, 2, row),
                        text_at(edges, 3, row).expect("a kind"),
                        u32_at(edges, 4, row),
                    )
                })
                .collect(),
            scalars: cells,
        }
    }

    /// What a wire session reads back: the task's detail, and a snapshot.
    pub fn read_by_wire(session: &mut Client) -> Facts {
        let node = Read::node(session, TASK).expect("the task's detail").into();
        let snapshot = Read::snapshot(session, Scope::All, None).expect("the snapshot");
        Facts {
            node,
            snapshot: snapshot_facts(&snapshot),
        }
    }

    /// The workload through library calls; what it read back is the answer.
    pub fn by_library(fx: &Fixture) -> Facts {
        let mut kernel = opened(fx);
        let who = alice();
        let run = |kernel: &mut Kernel, command: &Command| -> Reply {
            kernel
                .execute(0, &who, command)
                .unwrap_or_else(|e| panic!("{command:?}: {e:?}"))
        };
        let create = |kernel: &mut Kernel, node_type: &str, parent: Option<u32>| match run(
            kernel,
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent: parent.map(NodeId),
                attrs: Vec::new(),
            },
        ) {
            Reply::Created(node) => node.0,
            other => panic!("expected Created, got {other:?}"),
        };
        let set = |kernel: &mut Kernel, node: u32, attr: &str, value: Value| {
            run(
                kernel,
                &Command::AttrSet {
                    node: NodeId(node),
                    attr: key(attr),
                    value,
                },
            );
        };
        let append_cells = |kernel: &mut Kernel, node: u32, cells: Vec<(u64, Value)>| {
            run(
                kernel,
                &Command::CellsAppend {
                    node: NodeId(node),
                    attr: key("log"),
                    cells,
                },
            );
        };
        let link =
            |kernel: &mut Kernel, src: u32, dst: u32, kind: u8, guard: Option<GuardParams>| {
                match run(
                    kernel,
                    &Command::Link {
                        src: NodeId(src),
                        dst: NodeId(dst),
                        kind,
                        aux: 0,
                        guard,
                    },
                ) {
                    Reply::Edge(edge) => edge,
                    other => panic!("expected Edge, got {other:?}"),
                }
            };
        let action = |kernel: &mut Kernel, node: u32, transition: &str| match run(
            kernel,
            &Command::Action {
                node: NodeId(node),
                transition: key(transition),
                actor: ActorClass::Human,
                payload: None,
            },
        ) {
            Reply::Action { to, .. } => to.as_str().to_string(),
            other => panic!("expected Action, got {other:?}"),
        };

        let root = create(&mut kernel, "project", None);
        let task = create(&mut kernel, "task", Some(root));
        let second = create(&mut kernel, "task", Some(root));
        let spare = create(&mut kernel, "subtask", Some(task));
        set(&mut kernel, task, "title", string("first"));
        set(&mut kernel, task, "amount", Value::I64(12));
        append_cells(
            &mut kernel,
            task,
            vec![(0, Value::I64(100)), (1, Value::I64(101))],
        );
        run(
            &mut kernel,
            &Command::RowAppend {
                node: NodeId(second),
                set: key("task_table"),
                rows: vec![
                    KernelRow {
                        k_skip: 0,
                        cells: vec![
                            (key("log"), Value::I64(200)),
                            (key("reading"), Value::F64(0.5)),
                        ],
                    },
                    KernelRow {
                        k_skip: 3,
                        cells: vec![
                            (key("log"), Value::I64(201)),
                            (key("reading"), Value::F64(1.5)),
                        ],
                    },
                ],
            },
        );
        let edge = link(&mut kernel, second, task, kinds::AND, None);
        link(
            &mut kernel,
            root,
            task,
            kinds::GUARD,
            Some(GuardParams {
                sigma: key("failed"),
                tau: key("auto_done"),
                lag_ms: Some(100),
                predicate: None,
            }),
        );
        assert_eq!(action(&mut kernel, task, "start"), "running");

        kernel.begin_txn(0).expect("begin");
        set(&mut kernel, root, "title", string("root"));
        append_cells(&mut kernel, task, vec![(2, Value::I64(102))]);
        let lsns = kernel.commit_txn(0).expect("commit");
        assert!(lsns.first < lsns.last, "one unit of several records");

        kernel.begin_txn(0).expect("begin");
        let refused = kernel
            .execute(
                0,
                &who,
                &Command::DeleteNode {
                    node: NodeId(root),
                    cascade: false,
                },
            )
            .expect_err("a parent with children is not deleted");
        assert_eq!(refused.code, codes::HAS_DEPENDENTS, "{refused:?}");
        // Nothing ends the txn here: through library calls the kernel
        // already ended it at the failure (WPT-5.2) — a rollback is refused
        // `NO_OPEN_TXN`, and the next command would run as auto-commit.
        // Over the wire the rollback is acknowledged and the next write is
        // refused until then (SQ-81, open).
        assert!(!kernel.in_txn(0), "the kernel ended the txn at the failure");

        run(
            &mut kernel,
            &Command::Grant {
                grant: Grant {
                    role: key("writer"),
                    subject: "bob".into(),
                    target: GrantTarget::Database,
                },
            },
        );
        run(
            &mut kernel,
            &Command::Revoke {
                role: key("writer"),
                subject: "bob".into(),
                target: GrantTarget::Database,
            },
        );
        run(&mut kernel, &Command::SchemaTxn { ops: schema_step() });
        run(
            &mut kernel,
            &Command::DeleteNode {
                node: NodeId(spare),
                cascade: false,
            },
        );
        run(&mut kernel, &Command::Unlink { edge });
        set(&mut kernel, task, "amount", Value::I64(20));
        assert_eq!(action(&mut kernel, task, "complete"), "done");
        kernel.close().expect("close");
        read_by_library(fx)
    }

    /// What the library reads back: the task's detail, and a snapshot.
    pub fn read_by_library(fx: &Fixture) -> Facts {
        let mut kernel = opened(fx);
        let who = alice();
        let node = match kernel.read_as(0, &who, &ReadOp::NodeRead { node: NodeId(TASK) }) {
            Ok(ReadReply::Node(view)) => node_view(&view),
            other => panic!("NODE_READ: {other:?}"),
        };
        let snapshot = match kernel.read_as(
            0,
            &who,
            &ReadOp::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        ) {
            Ok(ReadReply::Snapshot(view)) => view_facts(&view),
            other => panic!("SNAPSHOT: {other:?}"),
        };
        kernel.close().expect("close");
        Facts { node, snapshot }
    }
}

/// The three distances leave the same journal, and read the same state:
/// every command class, by `lattice-client` over the wire and through
/// library calls.
#[test]
fn one_client_at_three_reach_distances_leaves_the_same_journal() {
    let library = database("wpt-1-1-library");
    let wanted_facts = workload::by_library(&library);

    let uds = database("wpt-1-1-uds");
    let handle = start(&uds, Tune::default(), uds_peer_engine(), false);
    let string = connection(&format!("host={} dbname=db", uds.sock.display())).expect("the string");
    let mut session = lattice_client::open(&string, &Credentials::Peer, &client_options())
        .expect("the session over the Unix socket");
    let got = workload::by_wire(&mut session);
    session.bye().expect("BYE");
    assert_eq!(
        got, wanted_facts,
        "the Unix socket reads what the library reads"
    );
    handle.shutdown().expect("kernel back");

    let tcp = database("wpt-1-1-tcp");
    let pki = Pki::new();
    let ca = tcp.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &tcp,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");
    let mut session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the session over TLS");
    let got = workload::by_wire(&mut session);
    session.bye().expect("BYE");
    assert_eq!(
        got, wanted_facts,
        "TCP with TLS reads what the library reads"
    );
    handle.shutdown().expect("kernel back");

    let wanted = shape(&library.dir);
    // Every command class left its unit, and each holds what it should: the
    // fixture's three, then one a command — the committed txn's one unit
    // holds both its records, the failed one nothing.
    let held: Vec<Vec<&str>> = wanted
        .iter()
        .map(|unit| {
            unit.iter()
                .map(|(_, kind)| kind.split('/').next().unwrap_or_default())
                .collect()
        })
        .collect();
    const UNITS: [&[&str]; 22] = [
        &["SchemaTxn"],
        &["SchemaTxn"],
        &["Grant"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["SetAttr", "Authz"],
        &["SetAttr", "Authz"],
        &["AppendCells", "Authz"],
        &["RowAppendBatch", "Authz"],
        &["AddEdge", "Authz"],
        &["AddEdge", "Authz"],
        &["Action", "Authz"],
        &["SetAttr", "Authz", "AppendCells", "Authz"],
        &["Grant", "Authz"],
        &["Revoke", "Authz"],
        &["SchemaTxn", "Authz"],
        &["DelVertex", "Authz"],
        &["DelEdge", "Authz"],
        &["SetAttr", "Authz"],
        &["Action", "Authz"],
    ];
    assert_eq!(
        held,
        UNITS.map(|unit| unit.to_vec()).to_vec(),
        "the workload's journal, unit by unit"
    );
    assert_eq!(
        shape(&uds.dir),
        wanted,
        "the Unix socket leaves the same journal"
    );
    assert_eq!(
        shape(&tcp.dir),
        wanted,
        "TCP with TLS leaves the same journal"
    );
}
/// The client's refusals are values: a wrong password, a server not trusted,
/// and a database that is not there.
#[test]
fn the_clients_refusals_are_values_that_name_the_reason() {
    let fx = database("wpt-1-1-refusals");
    let handle = start(
        &fx,
        Tune::default(),
        scram_engine(&[("alice", "pw")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let plain = connection(&format!(
        "latticedb://localhost:{}/db?tls=disable",
        addr.port()
    ))
    .expect("the string");

    // A wrong password: the server's refusal, by code.
    let refused = lattice_client::open(&plain, &password("alice", "wrong"), &client_options())
        .err()
        .expect("refused");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::AUTH_FAILED),
        "{refused}"
    );

    // A TLS state without a CA file that exists: said before anything connects.
    let missing = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_ca&tls_ca={}",
        addr.port(),
        fx.dir.join("no-such-ca.pem").display()
    ))
    .expect("the string");
    let refused = lattice_client::open(&missing, &password("alice", "pw"), &client_options())
        .err()
        .expect("refused");
    assert!(
        matches!(refused, lattice_client::ClientError::Config(_)),
        "{refused}"
    );

    // A port nobody listens on: the socket, by name.
    let nowhere = connection("latticedb://localhost:1/db?tls=disable").expect("the string");
    let refused = lattice_client::open(
        &nowhere,
        &password("alice", "pw"),
        &Options {
            budget: Duration::from_millis(300),
            ..client_options()
        },
    )
    .err()
    .expect("refused");
    assert!(
        matches!(
            refused,
            lattice_client::ClientError::Io(_) | lattice_client::ClientError::Idle { .. }
        ),
        "{refused}"
    );
    handle.shutdown().expect("kernel back");
}

/// A session resumes by its token — the same id, no second exchange; a
/// token the host no longer knows is refused by name, and a fresh session
/// follows (§12.24).
#[test]
fn a_session_resumes_by_its_token_or_starts_fresh_by_name() {
    let fx = database("wpt-1-1-resume");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");
    let options = Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE
            | lattice_wire::handshake::Capabilities::RESUME,
        ..client_options()
    };
    let first = lattice_client::open(&string, &password("alice", "pw"), &options)
        .expect("the first session");
    let id = first.session_id();
    let token = first.token().to_vec();
    assert_eq!(token.len(), 32, "a token: the RESUME capability was asked");
    // No BYE: the host keeps the session for its TTL.
    drop(first);

    let resumed = Options {
        resume: Some(token.clone()),
        ..options
    };
    let again = lattice_client::open(&string, &password("alice", "pw"), &resumed)
        .expect("the resumed session");
    assert_eq!(again.session_id(), id, "resumed: the same session");
    drop(again);

    let unknown = Options {
        resume: Some(vec![7; 32]),
        ..resumed
    };
    let fresh = lattice_client::open(&string, &password("alice", "pw"), &unknown)
        .expect("a fresh session after RESUME_EXPIRED");
    assert_ne!(
        fresh.session_id(),
        id,
        "a fresh session, not the one the token named"
    );
    fresh.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// The three TLS states verify what they say (DEC-43): `verify_full` the
/// name and the chain, `verify_ca` the chain alone, `require` nothing. The
/// host's certificate names `localhost`; by address, only the last two
/// connect.
#[test]
fn the_three_tls_states_verify_what_they_say() {
    let fx = database("wpt-1-1-tls-states");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let by_address = |state: &str| {
        connection(&format!(
            "latticedb://127.0.0.1:{}/db?tls={state}&tls_ca={}",
            addr.port(),
            ca.display()
        ))
        .expect("the string")
    };

    let refused = lattice_client::open(
        &by_address("verify_full"),
        &password("alice", "pw"),
        &client_options(),
    )
    .err()
    .expect("the address is not a name the certificate carries");
    assert!(
        matches!(refused, lattice_client::ClientError::Tls(_)),
        "{refused}"
    );

    let mut session = lattice_client::open(
        &by_address("verify_ca"),
        &password("alice", "pw"),
        &client_options(),
    )
    .expect("the chain alone is checked");
    assert!(session.ping().is_ok());
    session.bye().expect("BYE");

    let require = connection(&format!(
        "latticedb://127.0.0.1:{}/db?tls=require",
        addr.port()
    ))
    .expect("the string");
    let session = lattice_client::open(&require, &password("alice", "pw"), &client_options())
        .expect("nothing is verified");
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// While nothing is asked, `poll` answers the host's keepalive (§5): the
/// session outlives misses × interval of idleness and still answers.
#[test]
fn poll_answers_the_keepalive_while_nothing_is_asked() {
    let fx = database("wpt-1-1-poll");
    let handle = start(
        &fx,
        Tune {
            keepalive_ms: 50,
            keepalive_misses: 3,
            ..Tune::default()
        },
        uds_peer_engine(),
        false,
    );
    let string = connection(&format!("host={} dbname=db", fx.sock.display())).expect("the string");
    let mut session =
        lattice_client::open(&string, &Credentials::Peer, &client_options()).expect("the session");
    let began = std::time::Instant::now();
    let mut answered = 0;
    while began.elapsed() < Duration::from_millis(500) {
        answered += session.poll(Duration::from_millis(40)).expect("poll");
    }
    assert!(answered > 0, "the host's PINGs arrived and were answered");
    assert!(session.events().is_empty(), "nothing was watched");
    session
        .ping()
        .expect("the session is alive after 10 intervals of idleness");
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// Channel binding as DEC-52 says. Under TLS and with nothing said, the
/// bound exchange is offered and the session says it is bound — the host's
/// rule names the plain method alone and takes the bound exchange (binding
/// is optional). Said disabled, the plain exchange is offered. Without TLS
/// there is no channel to bind.
#[test]
fn the_bound_exchange_is_offered_under_tls_unless_disabled() {
    let fx = database("wpt-1-1-bound");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");

    let mut session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("nothing said: the bound exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::Bound
    );
    session.ping().expect("a PING answered");
    session.bye().expect("BYE");

    let disabled = Credentials::Password {
        username: "alice",
        password: "pw",
        binding: Some(lattice_client::Binding::Disable),
    };
    let session = lattice_client::open(&string, &disabled, &client_options())
        .expect("said disabled: the plain exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::NotBound
    );
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");

    let plain = database("wpt-1-1-bound-plain");
    let handle = start(
        &plain,
        Tune::default(),
        scram_engine(&[("alice", "pw")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=disable",
        addr.port()
    ))
    .expect("the string");
    let session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the session");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::NotApplicable,
        "no TLS, no channel to bind"
    );
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// A binding the host will not run is refused by name, apart from a failed
/// password (DEC-52 D3); the host's frames name what ran (D6).
#[test]
fn a_refused_binding_is_refused_by_name_and_the_frames_name_what_ran() {
    let fx = database("wpt-1-1-binding-refused");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    // The rule admits the bound variant only.
    let mut engine = scram_engine(&[("alice", "pw")], TlsState::Require);
    engine.policy.rules[1].methods = vec![AuthMethod::ScramSha256Plus];
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");

    // The plain exchange, offered to a rule that admits only the bound one.
    let plain = Credentials::Password {
        username: "alice",
        password: "pw",
        binding: Some(lattice_client::Binding::Disable),
    };
    let refused = lattice_client::open(&string, &plain, &client_options())
        .err()
        .expect("refused by name");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::CAPABILITY_MISMATCH),
        "{refused}"
    );
    assert!(
        refused.to_string().contains("SCRAM-SHA-256-PLUS"),
        "{refused}"
    );

    // A failed password stays AUTH_FAILED — apart from a refused binding.
    let refused = lattice_client::open(&string, &password("alice", "wrong"), &client_options())
        .err()
        .expect("refused");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::AUTH_FAILED),
        "{refused}"
    );

    // The bound exchange is taken, and the host's frames name it.
    let session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the bound exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::Bound
    );
    session.bye().expect("BYE");
    let (mut conn, _) = tls_conn(
        addr,
        pki.client_config(None, &latticedb::tls::protocol_versions()),
        PIPELINE | WATCH,
    );
    let mut client = ScramClient::bound("alice", "pw");
    let frames = scram(&mut conn, &mut client);
    let names: Vec<String> = frames
        .iter()
        .filter(|f| f.frame_type == FrameType::Auth)
        .filter_map(|f| decode(f).get_str(AUTH_METHOD).map(str::to_string))
        .collect();
    assert_eq!(
        names,
        ["scram_sha_256_plus", "scram_sha_256_plus"],
        "the server-first and the server-final name the bound variant"
    );
    drop(conn);
    handle.shutdown().expect("kernel back");
}
