use super::*;
use arrow::array::types::{Float64Type, Int64Type, UInt32Type, UInt64Type};
use arrow::array::types::UInt8Type;
use arrow::array::{Array, AsArray};
use arrow::datatypes::DataType;
use arrow::record_batch::RecordBatch;
use lattice_client::read::{NodeRead, Scope, Snapshot};
use lattice_client::request::{Ack, Actor, Guard, Request, Row, Target, Txn, ack_of};
use lattice_client::{Read, Stream};
use lattice_core::ids::NodeId;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::Scope as GrantScope;
use lattice_schema::entities::{Grant, GrantTarget};
use lattice_tx::read::{GraphView, NodeView, Read as ReadOp, ReadReply};
use lattice_tx::{Command, Reply, Row as KernelRow};
use lattice_validate::RequiredScope;

/// A session the crate opened.
type Client = lattice_client::Session<Stream>;

/// The node whose detail every distance reads.
const TASK: u32 = 1;

fn string(text: &str) -> Value {
    Value::str(text).expect("a string")
}

/// A subject with every scope there is, checked against the catalog's
/// grants as every wire session is (SPEC-02 §12.18) — the authorization of
/// each command is journaled on both sides. `alice` is the fixture's; the
/// admin is what `latticedb init`'s first subject is over the wire.
fn alice() -> lattice_tx::Subject {
    scoped("alice")
}

fn admin() -> lattice_tx::Subject {
    scoped("admin")
}

fn scoped(name: &str) -> lattice_tx::Subject {
    lattice_tx::Subject::scoped(
        name,
        vec![
            RequiredScope::ReadSubtree,
            RequiredScope::WriteStructure,
            RequiredScope::WriteAttribute,
            RequiredScope::InvokeAction,
            RequiredScope::Administer,
        ],
    )
}

/// The catalog the workload needs, as one schema txn installs it over the
/// wire: the fixture's, and the role its grant gives.
pub fn catalog_ops() -> Vec<SchemaOp> {
    let mut ops = common::schema_ops();
    ops.push(SchemaOp::CreateRole(Role {
        key: key("writer"),
        scopes: vec![
            GrantScope::ReadSubtree,
            GrantScope::WriteStructure,
            GrantScope::WriteAttribute,
        ],
    }));
    ops
}

/// Install the catalog over the wire.
pub fn install_catalog(session: &mut Client) {
    let reply = Request::SchemaTxn {
        ops: catalog_ops(),
    }
    .send_with(session)
    .unwrap_or_else(|e| panic!("the catalog over the wire: {e}"));
    assert!(
        ack_of(&reply).expect("an ACK").schema_epoch.is_some(),
        "the ACK carries the epoch it brought"
    );
}

/// What a database's journal holds: per unit, each record's LSN and kind.
pub fn shape(dir: &std::path::Path) -> Vec<Vec<(u64, String)>> {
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

/// How many LSNs a unit of one record takes: BEGIN, the record, COMMIT.
const LSNS_OF_A_LONE_UNIT: u64 = 3;

fn is_the_clocks(unit: &[(u64, String)]) -> bool {
    unit.len() == 1 && unit[0].1.starts_with("AdvanceTime/")
}

/// A running Host's journal against a library caller's, for the same
/// commands: the same units in the same order, each unit's LSNs moved by
/// exactly what the Host's own units took. The Host is an author too — its
/// clock writes an `ADVANCE_TIME` unit between a client's (SPEC-03 §9.12)
/// — so its LSNs are not a library caller's; the commands' units are,
/// moved. How many time units the Host wrote is the answer.
pub fn same_commands(
    host: &[Vec<(u64, String)>],
    library: &[Vec<(u64, String)>],
) -> Result<usize, String> {
    let mut moved = 0u64;
    let mut clock_units = 0usize;
    let mut library = library.iter();
    for unit in host {
        if is_the_clocks(unit) {
            moved += LSNS_OF_A_LONE_UNIT;
            clock_units += 1;
            continue;
        }
        let Some(wanted) = library.next() else {
            return Err(format!("a unit the library did not write: {unit:?}"));
        };
        let got: Option<Vec<(u64, String)>> = unit
            .iter()
            .map(|(lsn, kind)| lsn.checked_sub(moved).map(|lsn| (lsn, kind.clone())))
            .collect();
        match got {
            Some(got) if got == *wanted => {}
            _ => {
                return Err(format!(
                    "moved by {moved} (the Host's {clock_units} time units), the unit is not the library's:\n  host:    {unit:?}\n  library: {wanted:?}"
                ));
            }
        }
    }
    match library.next() {
        Some(unwritten) => Err(format!(
            "the library wrote a unit the Host did not: {unwritten:?}"
        )),
        None => Ok(clock_units),
    }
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

    // A transaction that commits: one unit, a range of LSNs. On a served
    // database the Host's own clock can move the live state under it, and
    // the commit is then refused `ORDER_CONFLICT` — the hint says to
    // retry, and a consuming client does (SQ-82, open).
    let committed = 'attempt: {
        for _ in 0..200 {
            txn(session, Txn::Begin);
            set(session, root, "title", string("root"));
            append_cells(session, task, "log", &[(2, Value::I64(102))]);
            match Request::Txn(Txn::Commit).send_with(session) {
                Ok(reply) => break 'attempt ack_of(&reply).expect("an ACK"),
                // The session is clean after a refused commit: BEGIN again.
                Err(e) if e.is_refused(codes::ORDER_CONFLICT) => continue,
                Err(e) => panic!("the txn's commit: {e}"),
            }
        }
        panic!("the Host's clock moved under the txn 200 times running");
    };
    assert!(
        committed.lsns.is_some_and(|(first, last)| first < last),
        "one unit of several records: {committed:?}"
    );

    // A transaction that fails: nothing of it is applied, and nothing
    // runs behind the failure as auto-commit — the txn stays ended until
    // the rollback (SPEC-02 §12.30, DEC-53: one rule at every reach
    // distance, and the library leg below sends this very sequence).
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
#[derive(Debug, Clone, PartialEq)]
pub struct NodeFacts {
    node: u32,
    graph: Option<String>,
    type_key: Option<String>,
    state: Option<String>,
    parent: Option<u32>,
    /// The node's row epoch (SPEC-02 §12.55, DEC-45): a COMMIT LSN.
    epoch: u64,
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
            epoch: read.epoch,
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
        epoch: view.node.epoch,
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
    /// `(edge, kind_id)`: the registry's own number of each edge's kind
    /// (SPEC-02 §12.55, DEC-45).
    edge_kinds: Vec<(u64, u8)>,
    /// `(node, attr, value)`: the cells at `k = 0`, sorted.
    scalars: Vec<(u32, String, String)>,
    /// `(node, attr, lsn)`: the LSN that wrote each scalar cell — COMMIT
    /// LSNs, sorted (DEC-45).
    cell_lsns: Vec<(u32, String, u64)>,
    /// `(node, attr)`: each node's row epoch — a COMMIT LSN (DEC-45).
    node_epochs: Vec<(u32, u64)>,
    /// `(node, attr, count, first_k, last_k)`: every vector a node holds
    /// cells of, sorted (DEC-45).
    vector_spans: Vec<(u32, String, u64, u64, u64)>,
}

/// What the distances read back.
#[derive(Debug, PartialEq)]
pub struct Facts {
    node: NodeFacts,
    snapshot: SnapshotFacts,
}

impl Facts {
    fn node_alike(&self, other: &Facts) -> bool {
        let (mut mine, mut theirs) = (self.node.clone(), other.node.clone());
        mine.epoch = 0;
        theirs.epoch = 0;
        mine == theirs
    }

    /// The same node and the same graph — the epochs aside, which are
    /// COMMIT LSNs: a running Host's counts its own time units, and so
    /// does every LSN the 1.1 fields carry (a node's row epoch, the LSN
    /// that wrote a cell).
    pub fn same_state(&self, other: &Facts) -> bool {
        self.node_alike(other)
            && self.snapshot.nodes == other.snapshot.nodes
            && self.snapshot.edges == other.snapshot.edges
            && self.snapshot.edge_kinds == other.snapshot.edge_kinds
            && self.snapshot.scalars == other.snapshot.scalars
            && self.snapshot.vector_spans == other.snapshot.vector_spans
    }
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
    let mut cell_lsns: Vec<(u32, String, u64)> = view
        .scalars
        .iter()
        .map(|cell| {
            (
                cell.node,
                view.attributes[&cell.attr].0.to_string(),
                cell.lsn,
            )
        })
        .collect();
    cell_lsns.sort();
    let mut node_epochs: Vec<(u32, u64)> =
        view.nodes.iter().map(|node| (node.node, node.epoch)).collect();
    node_epochs.sort();
    let mut vector_spans: Vec<(u32, String, u64, u64, u64)> = view
        .vectors
        .iter()
        .map(|((node, attr), span)| {
            (
                *node,
                view.attributes[attr].0.to_string(),
                span.count,
                span.first_k,
                span.last_k,
            )
        })
        .collect();
    vector_spans.sort();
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
        edge_kinds: view.edges.iter().map(|e| (e.edge_id, e.kind)).collect(),
        scalars,
        cell_lsns,
        node_epochs,
        vector_spans,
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
    // The 1.1 fields (DEC-45): each node's row epoch, the kind's number,
    // the LSN that wrote each scalar cell, every vector's span.
    let mut node_epochs: Vec<(u32, u64)> = (0..nodes.num_rows())
        .map(|row| (u32_at(nodes, 0, row), {
            let schema = nodes.schema();
            let column = schema
                .fields()
                .iter()
                .position(|field| field.name() == "epoch")
                .expect("the nodes batch carries `epoch`");
            nodes.column(column).as_primitive::<UInt64Type>().value(row)
        }))
        .collect();
    node_epochs.sort();
    let mut edge_kinds: Vec<(u64, u8)> = (0..edges.num_rows())
        .map(|row| {
            (
                edges.column(0).as_primitive::<UInt64Type>().value(row),
                edges
                    .column_by_name("kind_id")
                    .expect("the edges batch carries `kind_id`")
                    .as_primitive::<UInt8Type>()
                    .value(row),
            )
        })
        .collect();
    edge_kinds.sort();
    let cell_lsns = &snapshot.cell_lsns;
    let mut cell_lsns: Vec<(u32, String, u64)> = (0..cell_lsns.num_rows())
        .map(|row| {
            (
                u32_at(cell_lsns, 0, row),
                text_at(cell_lsns, 1, row).expect("an attribute"),
                cell_lsns.column(2).as_primitive::<UInt64Type>().value(row),
            )
        })
        .collect();
    cell_lsns.sort();
    let vector_spans = &snapshot.vector_spans;
    let mut vector_spans: Vec<(u32, String, u64, u64, u64)> = (0..vector_spans.num_rows())
        .map(|row| {
            (
                u32_at(vector_spans, 0, row),
                text_at(vector_spans, 1, row).expect("an attribute"),
                vector_spans.column(2).as_primitive::<UInt64Type>().value(row),
                vector_spans.column(3).as_primitive::<UInt64Type>().value(row),
                vector_spans.column(4).as_primitive::<UInt64Type>().value(row),
            )
        })
        .collect();
    vector_spans.sort();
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
        edge_kinds,
        scalars: cells,
        cell_lsns,
        node_epochs,
        vector_spans,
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
    workload_library(&mut kernel, &alice());
    kernel.close().expect("close");
    read_library(opened(fx), &alice())
}

/// The workload through library calls on the database `latticedb init`
/// makes — the role `owner`, with every scope, granted to the first
/// subject by the trusted host (`init`'s `first_grant`) — whose catalog
/// that subject then installed with one schema txn, as it does over the
/// wire.
pub fn by_library_installed(
    dir: &std::path::Path,
    options: lattice_tx::KernelOptions,
) -> Facts {
    let mut kernel = Kernel::create(dir, 1, options.clone()).expect("create the database");
    let host = lattice_tx::Subject::trusted("host");
    for command in [
        Command::SchemaTxn {
            ops: vec![SchemaOp::CreateRole(Role {
                key: key("owner"),
                scopes: vec![
                    GrantScope::ReadSubtree,
                    GrantScope::WriteStructure,
                    GrantScope::WriteAttribute,
                    GrantScope::InvokeAction,
                    GrantScope::Administer,
                ],
            })],
        },
        Command::Grant {
            grant: Grant {
                role: key("owner"),
                subject: "admin".into(),
                target: GrantTarget::Database,
            },
        },
    ] {
        kernel
            .execute(0, &host, &command)
            .unwrap_or_else(|e| panic!("the first grant: {e:?}"));
    }
    let who = admin();
    kernel
        .execute(
            0,
            &who,
            &Command::SchemaTxn {
                ops: catalog_ops(),
            },
        )
        .unwrap_or_else(|e| panic!("the catalog: {e:?}"));
    workload_library(&mut kernel, &who);
    kernel.close().expect("close");
    let (kernel, _) = Kernel::open(dir, options).expect("reopen the database");
    read_library(kernel, &admin())
}

/// The workload's commands, on an open kernel, as `who`.
fn workload_library(kernel: &mut Kernel, who: &lattice_tx::Subject) {
    let run = |kernel: &mut Kernel, command: &Command| -> Reply {
        kernel
            .execute(0, who, command)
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

    let root = create(kernel, "project", None);
    let task = create(kernel, "task", Some(root));
    let second = create(kernel, "task", Some(root));
    let spare = create(kernel, "subtask", Some(task));
    set(kernel, task, "title", string("first"));
    set(kernel, task, "amount", Value::I64(12));
    append_cells(
        kernel,
        task,
        vec![(0, Value::I64(100)), (1, Value::I64(101))],
    );
    run(
        kernel,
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
    let edge = link(kernel, second, task, kinds::AND, None);
    link(
        kernel,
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
    assert_eq!(action(kernel, task, "start"), "running");

    kernel.begin_txn(0).expect("begin");
    set(kernel, root, "title", string("root"));
    append_cells(kernel, task, vec![(2, Value::I64(102))]);
    let lsns = kernel.commit_txn(0).expect("commit");
    assert!(lsns.first < lsns.last, "one unit of several records");

    kernel.begin_txn(0).expect("begin");
    let refused = kernel
        .execute(
            0,
            who,
            &Command::DeleteNode {
                node: NodeId(root),
                cascade: false,
            },
        )
        .expect_err("a parent with children is not deleted");
    assert_eq!(refused.code, codes::HAS_DEPENDENTS, "{refused:?}");
    // The same sequence the wire legs send (DEC-53): the txn stays ended
    // until the rollback — nothing runs behind the failure as auto-commit.
    assert!(!kernel.in_txn(0), "the kernel ended the txn at the failure");
    assert_eq!(
        kernel.txn_ended(0),
        Some("a failed delete_node"),
        "and it stays ended, naming what ended it"
    );
    let behind = kernel
        .execute(
            0,
            who,
            &Command::AttrSet {
                node: NodeId(task),
                attr: key("title"),
                value: string("behind the failure"),
            },
        )
        .expect_err("nothing runs behind a failure");
    assert_eq!(behind.code, codes::NO_OPEN_TXN, "{behind:?}");
    assert!(
        behind.hint == lattice_tx::TXN_ABORTED && behind.detail.starts_with("a failed delete_node"),
        "{} {behind:?}",
        behind.hint
    );
    let again = kernel.begin_txn(0).expect_err("nothing begins either");
    assert_eq!(again.code, codes::NO_OPEN_TXN, "{again:?}");
    kernel.rollback_txn(0).expect("the rollback is acknowledged, and ends it");
    assert_eq!(kernel.txn_ended(0), None);

    run(
        kernel,
        &Command::Grant {
            grant: Grant {
                role: key("writer"),
                subject: "bob".into(),
                target: GrantTarget::Database,
            },
        },
    );
    run(
        kernel,
        &Command::Revoke {
            role: key("writer"),
            subject: "bob".into(),
            target: GrantTarget::Database,
        },
    );
    run(kernel, &Command::SchemaTxn { ops: schema_step() });
    run(
        kernel,
        &Command::DeleteNode {
            node: NodeId(spare),
            cascade: false,
        },
    );
    run(kernel, &Command::Unlink { edge });
    set(kernel, task, "amount", Value::I64(20));
    assert_eq!(action(kernel, task, "complete"), "done");
}

/// What the library reads back as `who`: the task's detail, and a snapshot.
fn read_library(mut kernel: Kernel, who: &lattice_tx::Subject) -> Facts {
    let node = match kernel.read_as(0, who, &ReadOp::NodeRead { node: NodeId(TASK) }) {
        Ok(ReadReply::Node(view)) => node_view(&view),
        other => panic!("NODE_READ: {other:?}"),
    };
    let snapshot = match kernel.read_as(
        0,
        who,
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
