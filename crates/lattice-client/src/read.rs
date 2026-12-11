//! Typed reads (SPEC-02 §8, §12.32): SNAPSHOT and NODE_READ asked by
//! name, and their answers decoded — a `DATA_ARROW` frame into its record
//! batches, a node's detail into its scalars and its vectors.

use crate::error::ClientError;
use crate::session::Session;
use crate::transport::Transport;
use arrow::array::{Array, AsArray};
use arrow::datatypes::{UInt8Type, UInt32Type, UInt64Type};
use arrow::record_batch::RecordBatch;
use lattice_core::value::Value;
use lattice_schema::catalog::Catalog;
use lattice_schema::txn::Deprecations;
use lattice_wire::arrow::{ArrowFrame, PayloadError, decode_catalog, decode_cell, read_stream};
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::reads::arrow_tags as at;
use lattice_wire::reads::cursor_tags as ct;
use lattice_wire::reads::node_tags as nt;
use lattice_wire::reads::read_tags as rt;
use lattice_wire::reads::result_tags as res;
use lattice_wire::reads::{
    INDEX_ATTR_PRESENCE, INDEX_BY_STATE, INDEX_SET_PRESENCE, INDEX_SHARED_KEY, INDEX_TYPE_SCAN,
};
use lattice_wire::tlv::{TlvMap, decode_list, encode_list};
use lattice_wire::value::inline;
use lattice_wire::watches::{EventKind, watch_tags as wt};

/// A read with its fields named.
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    /// `SNAPSHOT`: the graph as of an epoch — every node, one graph, or a
    /// subtree.
    Snapshot { scope: Scope, at_epoch: Option<u64> },
    /// `NODE_READ`: one node — its row, its scalars, a preview of every
    /// vector.
    Node { node: u32 },
}

/// A snapshot's node set: every node, a graph's, or a subtree's — one of
/// the three (§12.32 a: `graph` and `subtree` never together).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    All,
    Graph(String),
    Subtree(u32),
}

/// What a typed read answered.
#[derive(Debug, Clone)]
pub enum Answer {
    Snapshot(Snapshot),
    Node(NodeRead),
}

/// SNAPSHOT's answer: the epoch the read saw — the COMMIT LSN — and five
/// batches, as §12.32 (e) and §12.55 shape them: nodes, edges, scalars,
/// then the long `cell_lsns` (the LSN that wrote each scalar cell) and
/// `vector_spans` (every vector a node holds cells of).
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub epoch: u64,
    pub nodes: RecordBatch,
    pub edges: RecordBatch,
    pub scalars: RecordBatch,
    pub cell_lsns: RecordBatch,
    pub vector_spans: RecordBatch,
}

/// NODE_READ's answer (§12.32 d): the node's row, its scalars at `k = 0`,
/// and a preview of every vector it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRead {
    pub node: u32,
    pub graph: Option<String>,
    pub type_key: Option<String>,
    pub state: Option<String>,
    pub parent: Option<u32>,
    /// The node's row epoch (SPEC-02 §12.55, DEC-45).
    pub epoch: u64,
    /// `(attr, value)`, attribute-ascending.
    pub scalars: Vec<(String, Value)>,
    pub vectors: Vec<Vector>,
}

/// One vector attribute of a node: how many cells, on which keys, and its
/// first and its last cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Vector {
    pub attr: String,
    pub count: u64,
    pub first_k: Option<u64>,
    pub last_k: Option<u64>,
    pub head: Vec<(u64, Value)>,
    pub tail: Vec<(u64, Value)>,
}

fn malformed(frame: &'static str, what: &str) -> ClientError {
    ClientError::Frame(format!("{frame}: {what}"))
}

fn missing(frame: &'static str, field: &'static str) -> ClientError {
    ClientError::Field { frame, field }
}

fn text_of(
    frame: &'static str,
    t: &TlvMap,
    tag: u16,
    field: &'static str,
) -> Result<Option<String>, ClientError> {
    t.get(tag)
        .map(|bytes| {
            std::str::from_utf8(bytes)
                .map(str::to_string)
                .map_err(|_| malformed(frame, &format!("{field} is not utf8")))
        })
        .transpose()
}

/// The entries of a list-valued tag, each a TLV of its own.
fn entries(
    frame: &'static str,
    t: &TlvMap,
    tag: u16,
    what: &'static str,
) -> Result<Vec<TlvMap>, ClientError> {
    let Some(bytes) = t.get(tag) else {
        return Ok(Vec::new());
    };
    decode_list(bytes)
        .map_err(|e| malformed(frame, &format!("{what} is not a list: {e}")))?
        .into_iter()
        .map(|item| {
            TlvMap::decode(item)
                .map_err(|e| malformed(frame, &format!("an entry of {what} is not a TLV: {e}")))
        })
        .collect()
}

fn value_of(
    frame: &'static str,
    entry: &TlvMap,
    field: &'static str,
) -> Result<Value, ClientError> {
    entry
        .get(nt::VALUE)
        .ok_or_else(|| missing(frame, field))
        .and_then(|bytes| {
            lattice_wire::value::decode_inline(bytes)
                .map_err(|e| malformed(frame, &format!("{field} does not decode: {e}")))
        })
}

fn arrow(e: PayloadError) -> ClientError {
    malformed("DATA_ARROW", &format!("the frame does not decode: {e}"))
}

/// One `DATA_ARROW` frame apart: its header — `request_id`, and what the
/// read adds — and every record batch of every stream, in order.
pub fn arrow_of(frame: &Frame) -> Result<(TlvMap, Vec<Vec<RecordBatch>>), ClientError> {
    if frame.frame_type != FrameType::DataArrow {
        return Err(ClientError::Unexpected {
            wanted: "DATA_ARROW",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let (header, streams) = ArrowFrame::decode(&frame.payload).map_err(arrow)?;
    let mut batches = Vec::with_capacity(streams.len());
    for stream in &streams {
        batches.push(read_stream(stream).map_err(arrow)?);
    }
    Ok((header, batches))
}

impl Read {
    /// The frame type it is sent as.
    pub fn frame_type(&self) -> FrameType {
        match self {
            Read::Snapshot { .. } => FrameType::Snapshot,
            Read::Node { .. } => FrameType::NodeRead,
        }
    }

    /// The payload, carrying its request id.
    pub fn into_frame(self, request_id: u64) -> TlvMap {
        let mut map = TlvMap::new();
        map.request_id(request_id);
        match self {
            Read::Snapshot { scope, at_epoch } => {
                match scope {
                    Scope::All => {}
                    Scope::Graph(graph) => map.put_str(rt::GRAPH, &graph),
                    Scope::Subtree(root) => map.put(rt::SUBTREE, root.to_le_bytes().to_vec()),
                }
                if let Some(epoch) = at_epoch {
                    map.put_u64(rt::AT_EPOCH, epoch);
                }
            }
            Read::Node { node } => map.put(rt::NODE, node.to_le_bytes().to_vec()),
        }
        map
    }

    /// Send it and return the answer, decoded; the server's refusal is the
    /// error.
    pub fn send_with<T: Transport>(self, session: &mut Session<T>) -> Result<Answer, ClientError> {
        let frame_type = self.frame_type();
        let map = self.into_frame(session.reserve_id());
        let frame = session.send_built(frame_type, map)?;
        match frame_type {
            FrameType::Snapshot => Snapshot::of(&frame).map(Answer::Snapshot),
            _ => NodeRead::of(&frame).map(Answer::Node),
        }
    }

    /// `SNAPSHOT`: the graph as of `at_epoch` — now, when `None`.
    pub fn snapshot<T: Transport>(
        session: &mut Session<T>,
        scope: Scope,
        at_epoch: Option<u64>,
    ) -> Result<Snapshot, ClientError> {
        let read = Read::Snapshot { scope, at_epoch };
        match read.send_with(session)? {
            Answer::Snapshot(snapshot) => Ok(snapshot),
            Answer::Node(_) => Err(ClientError::Unexpected {
                wanted: "SNAPSHOT's batches",
                got: "a node's detail".into(),
            }),
        }
    }

    /// `NODE_READ`: one node.
    pub fn node<T: Transport>(
        session: &mut Session<T>,
        node: u32,
    ) -> Result<NodeRead, ClientError> {
        let read = Read::Node { node };
        match read.send_with(session)? {
            Answer::Node(node) => Ok(node),
            Answer::Snapshot(_) => Err(ClientError::Unexpected {
                wanted: "a node's detail",
                got: "SNAPSHOT's batches".into(),
            }),
        }
    }
}

impl Snapshot {
    /// A snapshot from its `DATA_ARROW` frame: five streams of one batch
    /// each — nodes, edges, scalars, `cell_lsns`, `vector_spans` — and the
    /// epoch the read saw. Three streams is the minor before them (1.0): a
    /// client of 1.1 never meets one, and never reads a guess.
    pub fn of(frame: &Frame) -> Result<Self, ClientError> {
        let (header, streams) = arrow_of(frame)?;
        if streams.len() != 5 || streams.iter().any(|stream| stream.len() != 1) {
            return Err(malformed("SNAPSHOT", SNAPSHOT_SHAPE));
        }
        let epoch = header
            .get_u64(at::EPOCH)
            .ok_or_else(|| missing("SNAPSHOT", "epoch"))?;
        let mut batches = streams.into_iter().flatten();
        match (
            batches.next(),
            batches.next(),
            batches.next(),
            batches.next(),
            batches.next(),
        ) {
            (Some(nodes), Some(edges), Some(scalars), Some(cell_lsns), Some(vector_spans)) => {
                Ok(Self {
                    epoch,
                    nodes,
                    edges,
                    scalars,
                    cell_lsns,
                    vector_spans,
                })
            }
            _ => Err(malformed("SNAPSHOT", SNAPSHOT_SHAPE)),
        }
    }
}

const SNAPSHOT_SHAPE: &str =
    "five streams of one batch each — nodes, edges, scalars, cell_lsns, vector_spans";

impl NodeRead {
    /// A node's detail from NODE_READ's ACK.
    pub fn of(frame: &Frame) -> Result<Self, ClientError> {
        if frame.frame_type != FrameType::Ack {
            return Err(ClientError::Unexpected {
                wanted: "NODE_READ's ACK",
                got: format!("{:?}", frame.frame_type),
            });
        }
        Self::from_payload(&TlvMap::decode(&frame.payload)?)
    }

    fn from_payload(t: &TlvMap) -> Result<Self, ClientError> {
        const FRAME: &str = "NODE_READ";
        let node = t
            .get_u64(rt::NODE)
            .and_then(|node| u32::try_from(node).ok())
            .ok_or_else(|| missing(FRAME, "node"))?;
        let epoch = t
            .get_u64(nt::EPOCH)
            .ok_or_else(|| missing(FRAME, "epoch"))?;
        let mut scalars = Vec::new();
        for one in entries(FRAME, t, nt::SCALARS, "the scalars")? {
            let attr = one
                .get_str(rt::ATTR)
                .ok_or_else(|| missing(FRAME, "a scalar's attribute"))?
                .to_string();
            scalars.push((attr, value_of(FRAME, &one, "a scalar's value")?));
        }
        let mut vectors = Vec::new();
        for one in entries(FRAME, t, nt::VECTORS, "the vectors")? {
            let cells = |tag, what: &'static str| -> Result<Vec<(u64, Value)>, ClientError> {
                entries(FRAME, &one, tag, what)?
                    .into_iter()
                    .map(|cell| {
                        let k = cell
                            .get_u64(nt::K)
                            .ok_or_else(|| missing(FRAME, "a cell's k"))?;
                        Ok((k, value_of(FRAME, &cell, "a cell's value")?))
                    })
                    .collect()
            };
            vectors.push(Vector {
                attr: one
                    .get_str(rt::ATTR)
                    .ok_or_else(|| missing(FRAME, "a vector's attribute"))?
                    .to_string(),
                count: one
                    .get_u64(nt::COUNT)
                    .ok_or_else(|| missing(FRAME, "a vector's count"))?,
                first_k: one.get_u64(nt::FIRST_K),
                last_k: one.get_u64(nt::LAST_K),
                head: cells(nt::HEAD, "the head")?,
                tail: cells(nt::TAIL, "the tail")?,
            });
        }
        Ok(Self {
            node,
            epoch,
            graph: text_of(FRAME, t, rt::GRAPH, "graph")?,
            type_key: text_of(FRAME, t, rt::TYPE_KEY, "type_key")?,
            state: text_of(FRAME, t, rt::STATE, "state")?,
            parent: t
                .get_u64(nt::PARENT)
                .and_then(|parent| u32::try_from(parent).ok()),
            scalars,
            vectors,
        })
    }
}

/// One node row decoded from `SNAPSHOT`'s `nodes` batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotNode {
    pub node: u32,
    pub graph: String,
    pub type_key: Option<String>,
    pub state: Option<String>,
    pub epoch: u64,
    pub parent: Option<u32>,
}

/// One edge row decoded from `SNAPSHOT`'s `edges` batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotEdge {
    pub edge_id: u64,
    pub src: u32,
    pub dst: u32,
    pub kind: String,
    pub aux: u32,
    pub kind_id: u8,
}

/// One scalar cell at `k = 0` decoded from `SNAPSHOT`'s `scalars` + `cell_lsns`.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotCell {
    pub node: u32,
    pub attr: String,
    pub lsn: u64,
    pub value: Value,
}

/// One vector span decoded from `SNAPSHOT`'s `vector_spans` batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotVector {
    pub node: u32,
    pub attr: String,
    pub count: u64,
    pub first_k: u64,
    pub last_k: u64,
}

/// A `SNAPSHOT` fully decoded out of its five Arrow batches.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSnapshot {
    pub epoch: u64,
    pub nodes: Vec<SnapshotNode>,
    pub edges: Vec<SnapshotEdge>,
    pub scalars: Vec<SnapshotCell>,
    pub vectors: Vec<SnapshotVector>,
}

impl Snapshot {
    /// Decode all five Arrow batches into typed rows.
    pub fn decode(&self) -> Result<DecodedSnapshot, ClientError> {
        // 1. nodes: node_id, graph, type, state, parent, epoch
        let n_batch = &self.nodes;
        if n_batch.num_columns() < 6 {
            return Err(malformed(
                "SNAPSHOT",
                "nodes batch has fewer than 6 columns",
            ));
        }
        let n_ids = n_batch.column(0).as_primitive::<UInt32Type>();
        let n_graphs = n_batch.column(1).as_string::<i32>();
        let n_types = n_batch.column(2).as_string::<i32>();
        let n_states = n_batch.column(3).as_string::<i32>();
        let n_parents = n_batch.column(4).as_primitive::<UInt32Type>();
        let n_epochs = n_batch.column(5).as_primitive::<UInt64Type>();
        let mut nodes = Vec::with_capacity(n_batch.num_rows());
        for i in 0..n_batch.num_rows() {
            nodes.push(SnapshotNode {
                node: n_ids.value(i),
                graph: n_graphs.value(i).to_string(),
                type_key: (!n_types.is_null(i)).then(|| n_types.value(i).to_string()),
                state: (!n_states.is_null(i)).then(|| n_states.value(i).to_string()),
                parent: (!n_parents.is_null(i)).then(|| n_parents.value(i)),
                epoch: n_epochs.value(i),
            });
        }

        // 2. edges: edge_id, src, dst, kind, aux, kind_id
        let e_batch = &self.edges;
        if e_batch.num_columns() < 6 {
            return Err(malformed(
                "SNAPSHOT",
                "edges batch has fewer than 6 columns",
            ));
        }
        let e_ids = e_batch.column(0).as_primitive::<UInt64Type>();
        let e_src = e_batch.column(1).as_primitive::<UInt32Type>();
        let e_dst = e_batch.column(2).as_primitive::<UInt32Type>();
        let e_kind = e_batch.column(3).as_string::<i32>();
        let e_aux = e_batch.column(4).as_primitive::<UInt32Type>();
        let e_kind_id = e_batch.column(5).as_primitive::<UInt8Type>();
        let mut edges = Vec::with_capacity(e_batch.num_rows());
        for i in 0..e_batch.num_rows() {
            edges.push(SnapshotEdge {
                edge_id: e_ids.value(i),
                src: e_src.value(i),
                dst: e_dst.value(i),
                kind: e_kind.value(i).to_string(),
                aux: e_aux.value(i),
                kind_id: e_kind_id.value(i),
            });
        }

        // 3 & 4. scalars + cell_lsns
        let l_batch = &self.cell_lsns;
        if l_batch.num_columns() < 3 {
            return Err(malformed(
                "SNAPSHOT",
                "cell_lsns batch has fewer than 3 columns",
            ));
        }
        let l_nodes = l_batch.column(0).as_primitive::<UInt32Type>();
        let l_attrs = l_batch.column(1).as_string::<i32>();
        let l_lsns = l_batch.column(2).as_primitive::<UInt64Type>();
        let mut lsn_of: std::collections::BTreeMap<(u32, String), u64> =
            std::collections::BTreeMap::new();
        for i in 0..l_batch.num_rows() {
            lsn_of.insert(
                (l_nodes.value(i), l_attrs.value(i).to_string()),
                l_lsns.value(i),
            );
        }
        let s_batch = &self.scalars;
        if s_batch.num_columns() < 1 {
            return Err(malformed("SNAPSHOT", "scalars batch has no node_id column"));
        }
        let s_schema = s_batch.schema();
        let s_nodes = s_batch.column(0).as_primitive::<UInt32Type>();
        let mut scalars = Vec::new();
        for row in 0..s_batch.num_rows() {
            let node = s_nodes.value(row);
            for col in 1..s_batch.num_columns() {
                let attr = s_schema.field(col).name();
                if let Some(value) =
                    decode_cell(s_batch.column(col).as_ref(), row).map_err(arrow)?
                {
                    let lsn = lsn_of.get(&(node, attr.clone())).copied().ok_or_else(|| {
                        malformed("SNAPSHOT", "scalar cell missing from cell_lsns")
                    })?;
                    scalars.push(SnapshotCell {
                        node,
                        attr: attr.clone(),
                        lsn,
                        value,
                    });
                }
            }
        }

        // 5. vector_spans: node_id, attr, count, first_k, last_k
        let v_batch = &self.vector_spans;
        if v_batch.num_columns() < 5 {
            return Err(malformed(
                "SNAPSHOT",
                "vector_spans batch has fewer than 5 columns",
            ));
        }
        let v_nodes = v_batch.column(0).as_primitive::<UInt32Type>();
        let v_attrs = v_batch.column(1).as_string::<i32>();
        let v_counts = v_batch.column(2).as_primitive::<UInt64Type>();
        let v_first = v_batch.column(3).as_primitive::<UInt64Type>();
        let v_last = v_batch.column(4).as_primitive::<UInt64Type>();
        let mut vectors = Vec::with_capacity(v_batch.num_rows());
        for i in 0..v_batch.num_rows() {
            vectors.push(SnapshotVector {
                node: v_nodes.value(i),
                attr: v_attrs.value(i).to_string(),
                count: v_counts.value(i),
                first_k: v_first.value(i),
                last_k: v_last.value(i),
            });
        }

        Ok(DecodedSnapshot {
            epoch: self.epoch,
            nodes,
            edges,
            scalars,
            vectors,
        })
    }
}

/// `SCHEMA_READ`'s decoded answer (SPEC-02 §12.27, §12.32): the catalog and
/// its deprecations as of `schema_epoch` at journal `epoch`.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaRead {
    pub epoch: u64,
    pub schema_epoch: u64,
    pub catalog: Catalog,
    pub deprecations: Deprecations,
}

/// `SCHEMA_READ`: fetch and decode the catalog as of `at_epoch` (`None` = live).
pub fn schema_read<T: Transport>(
    session: &mut Session<T>,
    at_epoch: Option<u64>,
) -> Result<SchemaRead, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    if let Some(epoch) = at_epoch {
        map.put_u64(rt::AT_EPOCH, epoch);
    }
    let frame = session.send_built(FrameType::SchemaRead, map)?;
    SchemaRead::of(&frame)
}

impl SchemaRead {
    /// Decode `SCHEMA_READ`'s `DATA_ARROW` frame into the catalog.
    pub fn of(frame: &Frame) -> Result<Self, ClientError> {
        let (header, streams) = arrow_of(frame)?;
        let epoch = header.get_u64(at::EPOCH).unwrap_or(0);
        let schema_epoch = header
            .get_u64(at::SCHEMA_EPOCH)
            .ok_or_else(|| missing("SCHEMA_READ", "schema_epoch"))?;
        let batches: Vec<RecordBatch> = streams.into_iter().flatten().collect();
        let (catalog, deprecations) = decode_catalog(schema_epoch, &batches).map_err(arrow)?;
        Ok(Self {
            epoch,
            schema_epoch,
            catalog,
            deprecations,
        })
    }
}

/// One row of `BLOCKERS` (SPEC-02 §12.32 c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocker {
    pub kind: String,
    pub transition: Option<String>,
    pub detail: String,
}

/// `BLOCKERS`: why a node's transitions cannot fire.
pub fn blockers<T: Transport>(
    session: &mut Session<T>,
    node: u32,
) -> Result<Vec<Blocker>, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put(rt::NODE, node.to_le_bytes().to_vec());
    let frame = session.send_built(FrameType::Blockers, map)?;
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "BLOCKERS' ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let t = TlvMap::decode(&frame.payload)?;
    let mut out = Vec::new();
    for one in entries("BLOCKERS", &t, res::ENTRY, "entries")? {
        let kind = text_of("BLOCKERS", &one, res::KIND, "kind")?
            .ok_or_else(|| missing("BLOCKERS", "kind"))?;
        let transition = text_of("BLOCKERS", &one, res::TRANSITION, "transition")?;
        let detail = text_of("BLOCKERS", &one, res::DETAIL, "detail")?
            .ok_or_else(|| missing("BLOCKERS", "detail"))?;
        out.push(Blocker {
            kind,
            transition,
            detail,
        });
    }
    Ok(out)
}

/// One row of `HISTORY` (SPEC-02 §12.32 c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub lsn: u64,
    pub kind: String,
    pub detail: String,
    pub author: Option<String>,
}

/// `HISTORY`: a node's journal-derived event list, optionally bounded by LSN.
pub fn history<T: Transport>(
    session: &mut Session<T>,
    node: u32,
    range: Option<(u64, u64)>,
) -> Result<Vec<HistoryEntry>, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put(rt::NODE, node.to_le_bytes().to_vec());
    if let Some((from, to)) = range {
        map.put_u64(res::RANGE_FROM, from);
        map.put_u64(res::RANGE_TO, to);
    }
    let frame = session.send_built(FrameType::History, map)?;
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "HISTORY's ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let t = TlvMap::decode(&frame.payload)?;
    let mut out = Vec::new();
    for one in entries("HISTORY", &t, res::ENTRY, "entries")? {
        let lsn = one
            .get_u64(res::LSN)
            .ok_or_else(|| missing("HISTORY", "lsn"))?;
        let kind = text_of("HISTORY", &one, res::KIND, "kind")?
            .ok_or_else(|| missing("HISTORY", "kind"))?;
        let detail = text_of("HISTORY", &one, res::DETAIL, "detail")?
            .ok_or_else(|| missing("HISTORY", "detail"))?;
        let author = text_of("HISTORY", &one, res::AUTHOR, "author")?;
        out.push(HistoryEntry {
            lsn,
            kind,
            detail,
            author,
        });
    }
    Ok(out)
}

/// A column cursor's node selector (SPEC-02 §12.32 a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorSelector {
    All,
    Graph(String),
    Subtree(u32),
    ByState { node_type: String, state: String },
    AttrPresence,
    TypeScan { node_type: String },
    SetPresence { set: String },
}

/// Top-K direction (SPEC-02 §12.14, §12.32 b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorDirection {
    Greatest,
    Least,
}

/// Per-node fold over a column cursor's cells (SPEC-02 §12.14, §12.32 b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorKernel {
    LatestPerNode,
    TopK { k: u32, direction: CursorDirection },
    Aggregate { func: String },
}

/// Optional page window / budget in rows and bytes (SPEC-02 §12.13 b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CursorSize {
    pub rows: Option<u32>,
    pub bytes: Option<u64>,
}

/// `CURSOR_OPEN` for a single-attribute column cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnCursorOpen {
    pub attr: String,
    pub selector: CursorSelector,
    pub k_range: Option<(u64, u64)>,
    pub value_range: Option<(Value, Value)>,
    pub kernel: Option<CursorKernel>,
    pub window: CursorSize,
}

/// Scope of a key-aligned (`shared_key`) cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedCursorScope {
    KeyType,
    Subtree(u32),
    Node(u32),
}

/// `CURSOR_OPEN` for a key-aligned (`shared_key`) cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedCursorOpen {
    pub key_type: String,
    pub attrs: Option<Vec<String>>,
    pub scope: SharedCursorScope,
    pub k_range: Option<(u64, u64)>,
    pub value_ranges: Vec<(String, Value, Value)>,
    pub window: CursorSize,
}

/// What `CURSOR_OPEN` answered: the cursor id and its negotiated window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenedCursor {
    pub cursor_id: u64,
    pub window_rows: u32,
    pub window_bytes: u64,
}

/// One row of a column cursor page.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRow {
    pub node: u32,
    pub k: u64,
    pub lsn: u64,
    pub value: Value,
}

/// One present cell of a key-aligned cursor page.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedCell {
    pub lsn: u64,
    pub value: Value,
}

/// One row of a key-aligned cursor page.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedRow {
    pub node: u32,
    pub k: u64,
    pub cells: Vec<Option<AlignedCell>>,
}

/// One complete `CURSOR_FETCH` reply (all `more` frames stitched together).
#[derive(Debug, Clone, PartialEq)]
pub enum CursorPage {
    Column {
        attr: String,
        rows: Vec<ColumnRow>,
        remaining: bool,
    },
    Aligned {
        key_type: String,
        columns: Vec<String>,
        rows: Vec<AlignedRow>,
        remaining: bool,
    },
}

fn put_size(map: &mut TlvMap, rows_tag: u16, bytes_tag: u16, size: CursorSize) {
    if let Some(rows) = size.rows {
        map.put(rows_tag, rows.to_le_bytes().to_vec());
    }
    if let Some(bytes) = size.bytes {
        map.put_u64(bytes_tag, bytes);
    }
}

fn open_cursor_ack(frame: &Frame) -> Result<OpenedCursor, ClientError> {
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "CURSOR_OPEN's ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let t = TlvMap::decode(&frame.payload)?;
    let cursor_id = t
        .get_u64(rt::CURSOR_ID)
        .ok_or_else(|| missing("CURSOR_OPEN", "cursor_id"))?;
    let window_rows = t
        .get(ct::WINDOW_ROWS)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0);
    let window_bytes = t.get_u64(ct::WINDOW_BYTES).unwrap_or(0);
    Ok(OpenedCursor {
        cursor_id,
        window_rows,
        window_bytes,
    })
}

/// Open a single-attribute column cursor (`CURSOR_OPEN`).
pub fn cursor_open<T: Transport>(
    session: &mut Session<T>,
    open: &ColumnCursorOpen,
) -> Result<OpenedCursor, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put_str(rt::ATTR, &open.attr);
    match &open.selector {
        CursorSelector::All => {}
        CursorSelector::Graph(g) => map.put_str(rt::GRAPH, g),
        CursorSelector::Subtree(root) => map.put(rt::SUBTREE, root.to_le_bytes().to_vec()),
        CursorSelector::ByState { node_type, state } => {
            map.put(rt::INDEX, vec![INDEX_BY_STATE]);
            map.put_str(rt::TYPE_KEY, node_type);
            map.put_str(rt::STATE, state);
        }
        CursorSelector::AttrPresence => {
            map.put(rt::INDEX, vec![INDEX_ATTR_PRESENCE]);
        }
        CursorSelector::TypeScan { node_type } => {
            map.put(rt::INDEX, vec![INDEX_TYPE_SCAN]);
            map.put_str(rt::TYPE_KEY, node_type);
        }
        CursorSelector::SetPresence { set } => {
            map.put(rt::INDEX, vec![INDEX_SET_PRESENCE]);
            map.put_str(rt::SET_KEY, set);
        }
    }
    if let Some((from, to)) = open.k_range {
        map.put_u64(rt::K_FROM, from);
        map.put_u64(rt::K_TO, to);
    }
    if let Some((from, to)) = &open.value_range {
        map.put(ct::VALUE_FROM, inline(from));
        map.put(ct::VALUE_TO, inline(to));
    }
    if let Some(kernel) = &open.kernel {
        match kernel {
            CursorKernel::LatestPerNode => map.put(ct::KERNEL, vec![1]),
            CursorKernel::TopK { k, direction } => {
                map.put(ct::KERNEL, vec![2]);
                map.put(ct::KERNEL_K, k.to_le_bytes().to_vec());
                map.put(
                    ct::KERNEL_DIRECTION,
                    vec![match direction {
                        CursorDirection::Greatest => 0,
                        CursorDirection::Least => 1,
                    }],
                );
            }
            CursorKernel::Aggregate { func } => {
                map.put(ct::KERNEL, vec![3]);
                map.put_str(ct::KERNEL_FN, func);
            }
        }
    }
    put_size(&mut map, ct::WINDOW_ROWS, ct::WINDOW_BYTES, open.window);
    let frame = session.send_built(FrameType::CursorOpen, map)?;
    open_cursor_ack(&frame)
}

/// Open a key-aligned (`shared_key`) cursor (`CURSOR_OPEN`).
pub fn shared_cursor_open<T: Transport>(
    session: &mut Session<T>,
    open: &SharedCursorOpen,
) -> Result<OpenedCursor, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put(rt::INDEX, vec![INDEX_SHARED_KEY]);
    map.put_str(rt::KEY_TYPE, &open.key_type);
    if let Some(attrs) = &open.attrs {
        let items: Vec<Vec<u8>> = attrs.iter().map(|a| a.as_bytes().to_vec()).collect();
        map.put(rt::ATTRS, encode_list(&items));
    }
    match open.scope {
        SharedCursorScope::KeyType => map.put(rt::SCOPE, vec![0]),
        SharedCursorScope::Subtree(root) => {
            map.put(rt::SCOPE, vec![1]);
            map.put(rt::SUBTREE, root.to_le_bytes().to_vec());
        }
        SharedCursorScope::Node(node) => {
            map.put(rt::SCOPE, vec![2]);
            map.put(rt::NODE, node.to_le_bytes().to_vec());
        }
    }
    if let Some((from, to)) = open.k_range {
        map.put_u64(rt::K_FROM, from);
        map.put_u64(rt::K_TO, to);
    }
    if !open.value_ranges.is_empty() {
        let items: Vec<Vec<u8>> = open
            .value_ranges
            .iter()
            .map(|(attr, from, to)| {
                let mut one = TlvMap::new();
                one.put_str(rt::ATTR, attr);
                one.put(ct::VALUE_FROM, inline(from));
                one.put(ct::VALUE_TO, inline(to));
                one.encode()
            })
            .collect();
        map.put(ct::VALUE_RANGES, encode_list(&items));
    }
    put_size(&mut map, ct::WINDOW_ROWS, ct::WINDOW_BYTES, open.window);
    let frame = session.send_built(FrameType::CursorOpen, map)?;
    open_cursor_ack(&frame)
}

/// Fetch one page from an open cursor (`CURSOR_FETCH`), stitching together all
/// `DATA_ARROW` frames carrying `more == 1` into one [`CursorPage`].
pub fn cursor_fetch<T: Transport>(
    session: &mut Session<T>,
    cursor_id: u64,
    budget: CursorSize,
) -> Result<CursorPage, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put_u64(rt::CURSOR_ID, cursor_id);
    put_size(&mut map, ct::BUDGET_ROWS, ct::BUDGET_BYTES, budget);
    let mut frame = session.send_built(FrameType::CursorFetch, map)?;

    let mut page: Option<CursorPage> = None;
    loop {
        let (header, streams) = arrow_of(&frame)?;
        let remaining = header.get(at::REMAINING) == Some(&[1][..]);
        let more = header.get(at::MORE) == Some(&[1][..]);
        let batch = streams
            .into_iter()
            .flatten()
            .next()
            .ok_or_else(|| malformed("CURSOR_FETCH", "empty DATA_ARROW stream"))?;
        let kind = batch
            .schema()
            .metadata()
            .get("latticedb.kind")
            .cloned()
            .ok_or_else(|| malformed("CURSOR_FETCH", "batch carries no latticedb.kind"))?;
        match kind.as_str() {
            "column" => {
                let attr = batch
                    .schema()
                    .metadata()
                    .get("latticedb.attr")
                    .cloned()
                    .ok_or_else(|| malformed("CURSOR_FETCH", "column batch carries no attr"))?;
                let mut rows = decode_column_batch(&batch)?;
                match &mut page {
                    None => {
                        page = Some(CursorPage::Column {
                            attr,
                            rows,
                            remaining,
                        });
                    }
                    Some(CursorPage::Column {
                        rows: existing,
                        remaining: rem,
                        ..
                    }) => {
                        existing.append(&mut rows);
                        *rem = remaining;
                    }
                    Some(_) => {
                        return Err(malformed(
                            "CURSOR_FETCH",
                            "column batch arrived in an aligned fetch",
                        ));
                    }
                }
            }
            "aligned" => {
                let key_type = batch
                    .schema()
                    .metadata()
                    .get("latticedb.key_type")
                    .cloned()
                    .ok_or_else(|| {
                        malformed("CURSOR_FETCH", "aligned batch carries no key_type")
                    })?;
                let (columns, mut rows) = decode_aligned_batch(&batch)?;
                match &mut page {
                    None => {
                        page = Some(CursorPage::Aligned {
                            key_type,
                            columns,
                            rows,
                            remaining,
                        });
                    }
                    Some(CursorPage::Aligned {
                        rows: existing,
                        remaining: rem,
                        ..
                    }) => {
                        existing.append(&mut rows);
                        *rem = remaining;
                    }
                    Some(_) => {
                        return Err(malformed(
                            "CURSOR_FETCH",
                            "aligned batch arrived in a column fetch",
                        ));
                    }
                }
            }
            other => {
                return Err(malformed(
                    "CURSOR_FETCH",
                    &format!("unknown cursor batch kind `{other}`"),
                ));
            }
        }
        if !more {
            break;
        }
        frame = session.reply()?;
    }
    page.ok_or_else(|| malformed("CURSOR_FETCH", "no batch received"))
}

fn decode_column_batch(batch: &RecordBatch) -> Result<Vec<ColumnRow>, ClientError> {
    if batch.num_columns() < 4 {
        return Err(malformed(
            "CURSOR_FETCH",
            "column batch has fewer than 4 columns",
        ));
    }
    let nodes = batch.column(0).as_primitive::<UInt32Type>();
    let ks = batch.column(1).as_primitive::<UInt64Type>();
    let values = batch.column(2);
    let lsns = batch.column(3).as_primitive::<UInt64Type>();
    let mut rows = Vec::with_capacity(batch.num_rows());
    for i in 0..batch.num_rows() {
        let value = decode_cell(values.as_ref(), i)
            .map_err(arrow)?
            .ok_or_else(|| malformed("CURSOR_FETCH", "null value in column batch"))?;
        rows.push(ColumnRow {
            node: nodes.value(i),
            k: ks.value(i),
            lsn: lsns.value(i),
            value,
        });
    }
    Ok(rows)
}

fn decode_aligned_batch(
    batch: &RecordBatch,
) -> Result<(Vec<String>, Vec<AlignedRow>), ClientError> {
    if batch.num_columns() < 2 || !(batch.num_columns() - 2).is_multiple_of(2) {
        return Err(malformed(
            "CURSOR_FETCH",
            "aligned batch has malformed column count",
        ));
    }
    let schema = batch.schema();
    let col_count = (batch.num_columns() - 2) / 2;
    let mut columns = Vec::with_capacity(col_count);
    for idx in 0..col_count {
        columns.push(schema.field(2 + 2 * idx).name().clone());
    }
    let nodes = batch.column(0).as_primitive::<UInt32Type>();
    let ks = batch.column(1).as_primitive::<UInt64Type>();
    let mut rows = Vec::with_capacity(batch.num_rows());
    for i in 0..batch.num_rows() {
        let mut cells = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            let val_col = batch.column(2 + 2 * idx);
            let lsn_col = batch.column(3 + 2 * idx).as_primitive::<UInt64Type>();
            match decode_cell(val_col.as_ref(), i).map_err(arrow)? {
                Some(value) => {
                    if lsn_col.is_null(i) {
                        return Err(malformed(
                            "CURSOR_FETCH",
                            "present aligned cell has null lsn",
                        ));
                    }
                    cells.push(Some(AlignedCell {
                        lsn: lsn_col.value(i),
                        value,
                    }));
                }
                None => cells.push(None),
            }
        }
        rows.push(AlignedRow {
            node: nodes.value(i),
            k: ks.value(i),
            cells,
        });
    }
    Ok((columns, rows))
}

/// Close an open cursor (`CURSOR_CLOSE`).
pub fn cursor_close<T: Transport>(
    session: &mut Session<T>,
    cursor_id: u64,
) -> Result<(), ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put_u64(rt::CURSOR_ID, cursor_id);
    let frame = session.send_built(FrameType::CursorClose, map)?;
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "CURSOR_CLOSE's ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    Ok(())
}

/// What `WATCH_SUB` answered (SPEC-02 §9, §12.23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchSub {
    pub watch_id: u64,
    pub current_epoch: u64,
}

/// One decoded `EVENT` frame (SPEC-02 §9, §12.23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub watch_id: u64,
    pub lsn: u64,
    pub kind: EventKind,
    pub node: u32,
    pub transition: Option<String>,
    pub enabled: Option<bool>,
}

/// Subscribe to mutation events (`WATCH_SUB`). `kinds_mask == 0` means all
/// event kinds; `min_epoch == None` starts from the current epoch.
pub fn watch_sub<T: Transport>(
    session: &mut Session<T>,
    kinds_mask: u64,
    min_epoch: Option<u64>,
    subtree: Option<u32>,
) -> Result<WatchSub, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    if kinds_mask != 0 {
        map.put_u64(wt::KINDS, kinds_mask);
    }
    if let Some(epoch) = min_epoch {
        map.put_u64(wt::MIN_EPOCH, epoch);
    }
    if let Some(root) = subtree {
        map.put(wt::SUBTREE, root.to_le_bytes().to_vec());
    }
    let frame = session.send_built(FrameType::WatchSub, map)?;
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "WATCH_SUB's ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let t = TlvMap::decode(&frame.payload)?;
    let watch_id = t
        .get_u64(wt::WATCH_ID)
        .ok_or_else(|| missing("WATCH_SUB", "watch_id"))?;
    let current_epoch = t
        .get_u64(wt::CURRENT_EPOCH)
        .ok_or_else(|| missing("WATCH_SUB", "current_epoch"))?;
    Ok(WatchSub {
        watch_id,
        current_epoch,
    })
}

/// Unsubscribe from a watch (`WATCH_UNSUB`).
pub fn watch_unsub<T: Transport>(
    session: &mut Session<T>,
    watch_id: u64,
) -> Result<(), ClientError> {
    let mut map = TlvMap::new();
    map.request_id(session.reserve_id());
    map.put_u64(wt::WATCH_ID, watch_id);
    let frame = session.send_built(FrameType::WatchUnsub, map)?;
    if frame.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "WATCH_UNSUB's ACK",
            got: format!("{:?}", frame.frame_type),
        });
    }
    Ok(())
}

/// Decode one `EVENT` TLV payload (from [`Session::events`]).
pub fn decode_watch_event(t: &TlvMap) -> Result<WatchEvent, ClientError> {
    const FRAME: &str = "EVENT";
    let watch_id = t
        .get_u64(wt::WATCH_ID)
        .ok_or_else(|| missing(FRAME, "watch_id"))?;
    let lsn = t
        .get_u64(wt::EVENT_EPOCH)
        .ok_or_else(|| missing(FRAME, "event_epoch"))?;
    let kind_byte = t
        .get(wt::EVENT_KIND)
        .and_then(|b| b.first())
        .copied()
        .ok_or_else(|| missing(FRAME, "event_kind"))?;
    let kind = EventKind::from_bit(kind_byte)
        .ok_or_else(|| malformed(FRAME, &format!("unknown event kind {kind_byte}")))?;
    let node = t
        .get(wt::EVENT_NODE)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| missing(FRAME, "event_node"))?;
    let transition = text_of(FRAME, t, wt::EVENT_TRANSITION, "event_transition")?;
    let enabled = t
        .get(wt::EVENT_ENABLED)
        .and_then(|b| b.first())
        .map(|&v| v != 0);
    Ok(WatchEvent {
        watch_id,
        lsn,
        kind,
        node,
        transition,
        enabled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::Scripted;
    use lattice_wire::commands::codes;
    use lattice_wire::control::tags as c;
    use lattice_wire::tlv::encode_list;
    use std::sync::Arc;
    use std::time::Duration;

    const BUDGET: Duration = Duration::from_secs(5);

    fn ready() -> TlvMap {
        let mut ready = TlvMap::new();
        ready.put_u64(c::SESSION_ID, 7);
        ready.put(c::SESSION_SECRET, vec![9; 32]);
        ready.put(c::CREDIT, 64u32.to_le_bytes().to_vec());
        ready
    }

    /// A session over a transport whose reads answer from `replies`.
    fn answered(replies: Vec<Frame>) -> Session<Scripted> {
        let mut wire = Scripted::default();
        for frame in &replies {
            wire.push(frame);
        }
        wire.close();
        Session::from_ready(
            wire,
            &ready(),
            &crate::handshake::own_params(),
            64 * 1024,
            BUDGET,
        )
        .expect("the session")
    }

    fn tlv(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut map = TlvMap::new();
        for (tag, value) in pairs {
            map.put(*tag, value.clone());
        }
        map.encode()
    }

    /// The payload of the frame the client sent.
    fn sent_payload(session: &mut Session<Scripted>) -> TlvMap {
        let sent = &session.transport().sent;
        assert_eq!(sent.len(), 1, "one frame");
        TlvMap::decode(&sent[0].payload).expect("TLV")
    }

    fn batch(name: &str, rows: Vec<u32>) -> RecordBatch {
        use arrow::array::UInt32Array;
        use arrow::datatypes::{DataType, Field, Schema};
        let schema = Arc::new(Schema::new(vec![Field::new(name, DataType::UInt32, false)]));
        RecordBatch::try_new(schema, vec![Arc::new(UInt32Array::from(rows))]).expect("a batch")
    }

    /// One Arrow IPC stream of several batches.
    fn stream_of(batches: &[RecordBatch]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut writer =
            arrow::ipc::writer::StreamWriter::try_new(&mut bytes, batches[0].schema().as_ref())
                .expect("a writer");
        for batch in batches {
            writer.write(batch).expect("a batch");
        }
        writer.finish().expect("the end of the stream");
        bytes
    }

    /// A `DATA_ARROW` frame of streams.
    fn arrow_frame(header: TlvMap, streams: Vec<Vec<u8>>) -> Frame {
        Frame::new(
            FrameType::DataArrow,
            ArrowFrame { header, streams }.encode(),
        )
    }

    fn data_arrow(header: TlvMap, batches: &[RecordBatch]) -> Frame {
        let streams = batches
            .iter()
            .map(|batch| lattice_wire::arrow::stream(batch).expect("a stream"))
            .collect();
        arrow_frame(header, streams)
    }

    /// A node is asked by four bytes, and its detail comes back decoded:
    /// the row, the scalars, a vector with its head and its tail.
    #[test]
    fn a_node_is_asked_by_four_bytes_and_its_detail_is_decoded() {
        let scalar = tlv(&[
            (rt::ATTR, b"title".to_vec()),
            (nt::VALUE, b"\x05one".to_vec()),
        ]);
        let cell = |k: u64, text: &str| {
            tlv(&[
                (nt::K, k.to_le_bytes().to_vec()),
                (nt::VALUE, format!("\x05{text}").into_bytes()),
            ])
        };
        let vector = tlv(&[
            (rt::ATTR, b"log".to_vec()),
            (nt::COUNT, 5u64.to_le_bytes().to_vec()),
            (nt::FIRST_K, 2u64.to_le_bytes().to_vec()),
            (nt::LAST_K, 9u64.to_le_bytes().to_vec()),
            (nt::HEAD, encode_list(&[cell(2, "a"), cell(3, "b")])),
            (nt::TAIL, encode_list(&[cell(8, "y"), cell(9, "z")])),
        ]);
        let mut ack = TlvMap::new();
        ack.request_id(1);
        ack.put_u64(rt::NODE, 4);
        ack.put_str(rt::GRAPH, "pm");
        ack.put_str(rt::TYPE_KEY, "task");
        ack.put_str(rt::STATE, "open");
        ack.put_u64(nt::PARENT, 1);
        ack.put_u64(nt::EPOCH, 12);
        ack.put(nt::SCALARS, encode_list(&[scalar]));
        ack.put(nt::VECTORS, encode_list(&[vector]));
        let mut session = answered(vec![Frame::new(FrameType::Ack, ack.encode())]);

        let node = Read::node(&mut session, 4).expect("the detail");
        assert_eq!(
            node,
            NodeRead {
                node: 4,
                graph: Some("pm".into()),
                type_key: Some("task".into()),
                state: Some("open".into()),
                parent: Some(1),
                epoch: 12,
                scalars: vec![("title".into(), Value::str("one").expect("a value"))],
                vectors: vec![Vector {
                    attr: "log".into(),
                    count: 5,
                    first_k: Some(2),
                    last_k: Some(9),
                    head: vec![
                        (2, Value::str("a").expect("a value")),
                        (3, Value::str("b").expect("a value"))
                    ],
                    tail: vec![
                        (8, Value::str("y").expect("a value")),
                        (9, Value::str("z").expect("a value"))
                    ],
                }],
            }
        );
        let sent = sent_payload(&mut session);
        assert_eq!(sent.request_id_value(), Some(1), "the first request's id");
        assert_eq!(
            sent.get(rt::NODE),
            Some([4u8, 0, 0, 0].as_slice()),
            "four bytes"
        );
        assert_eq!(
            sent.keys(),
            vec![c::REQUEST_ID, rt::NODE],
            "the node and nothing else"
        );
    }

    /// A snapshot's scope is one of three, never two; `at_epoch` is said
    /// or absent; the answer carries the epoch and the five batches (SPEC-02
    /// §12.55, DEC-45) — the three of §12.32, then the two long ones.
    #[test]
    fn a_snapshot_is_scoped_and_its_answer_carries_the_epoch_and_five_batches() {
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 77);
        let frames = vec![data_arrow(
            header,
            &[
                batch("node_id", vec![1, 2]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
                batch("lsn", vec![1, 1, 2]),
                batch("count", vec![2]),
            ],
        )];
        let mut session = answered(frames);
        let snapshot = Read::snapshot(&mut session, Scope::All, None).expect("the snapshot");
        assert_eq!(snapshot.epoch, 77);
        assert_eq!(snapshot.nodes.num_rows(), 2);
        assert_eq!(snapshot.edges.num_rows(), 1);
        assert_eq!(snapshot.scalars.num_rows(), 1);
        assert_eq!(snapshot.cell_lsns.num_rows(), 3, "one per scalar cell");
        assert_eq!(snapshot.vector_spans.num_rows(), 1, "one per vector");
        let sent = sent_payload(&mut session);
        assert_eq!(sent.keys(), vec![c::REQUEST_ID], "every node, as of now");

        for (scope, tag, value) in [
            (Scope::Graph("pm".into()), rt::GRAPH, b"pm".to_vec()),
            (Scope::Subtree(9), rt::SUBTREE, 9u32.to_le_bytes().to_vec()),
        ] {
            // The answer is whatever ends the exchange; the request is what
            // is read here.
            let mut session = answered(vec![Frame::new(FrameType::Ack, TlvMap::new().encode())]);
            let _ = Read::snapshot(&mut session, scope, Some(5));
            let sent = sent_payload(&mut session);
            assert_eq!(
                sent.keys(),
                vec![c::REQUEST_ID, rt::AT_EPOCH, tag],
                "as of an epoch, scoped once"
            );
            assert_eq!(sent.get(tag), Some(value.as_slice()));
            assert_eq!(sent.get_u64(rt::AT_EPOCH), Some(5), "as of the epoch asked");
        }
    }

    /// A refusal is the error, by code; a detail without its node or its
    /// epoch, or a snapshot not in five streams of one batch, is a malformed
    /// frame — never a guess.
    #[test]
    fn a_refusal_is_the_error_and_a_malformed_answer_is_never_guessed() {
        let mut error = TlvMap::new();
        error.request_id(1);
        error.put(c::ERROR_CODE, codes::NOT_FOUND.to_le_bytes().to_vec());
        error.put_str(c::ERROR_HINT, "no such node");
        let mut session = answered(vec![Frame::new(FrameType::Error, error.encode())]);
        let refused = Read::node(&mut session, 9).expect_err("refused");
        assert!(refused.is_refused(codes::NOT_FOUND), "{refused}");

        let mut bare = TlvMap::new();
        bare.request_id(1);
        let mut session = answered(vec![Frame::new(FrameType::Ack, bare.encode())]);
        let detail = Read::node(&mut session, 9).expect_err("no node in the answer");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "node"
                }
            ),
            "{detail}"
        );

        // A node without its row epoch: a host of the minor before it — never
        // read as epoch 0.
        let mut undated = TlvMap::new();
        undated.request_id(1);
        undated.put_u64(rt::NODE, 9);
        let mut session = answered(vec![Frame::new(FrameType::Ack, undated.encode())]);
        let detail = Read::node(&mut session, 9).expect_err("no epoch in the answer");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "epoch"
                }
            ),
            "{detail}"
        );

        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let two = data_arrow(
            header,
            &[batch("node_id", vec![1]), batch("edge_id", vec![5])],
        );
        let mut session = answered(vec![two]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("two streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Three streams of one batch: the minor before the long ones — not
        // this client's shape.
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let old = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
            ],
        );
        let mut session = answered(vec![old]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("three streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Six streams: one more than a snapshot carries — not read, the sixth
        // never guessed at.
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let six = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
                batch("lsn", vec![1]),
                batch("count", vec![1]),
                batch("more", vec![1]),
            ],
        );
        let mut session = answered(vec![six]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("six streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Five streams, one of them of two batches: not a snapshot's shape.
        let node = batch("node_id", vec![1, 2]);
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let split = arrow_frame(
            header,
            vec![
                stream_of(std::slice::from_ref(&node)),
                stream_of(&[batch("edge_id", vec![5]), batch("edge_id", vec![6])]),
                stream_of(std::slice::from_ref(&node)),
                stream_of(&[batch("lsn", vec![1])]),
                stream_of(&[node]),
            ],
        );
        let mut session = answered(vec![split]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("a split stream");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // No epoch in the header: the snapshot does not say when it is.
        let mut header = TlvMap::new();
        header.request_id(1);
        let undated = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", Vec::new()),
                batch("node_id", vec![1]),
                batch("lsn", vec![1]),
                batch("count", vec![1]),
            ],
        );
        let mut session = answered(vec![undated]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("no epoch");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "SNAPSHOT",
                    field: "epoch"
                }
            ),
            "{detail}"
        );

        // Answered by something else: refused by name, never read as batches.
        let mut ack = TlvMap::new();
        ack.request_id(1);
        let mut session = answered(vec![Frame::new(FrameType::Ack, ack.encode())]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("not batches");
        assert!(
            matches!(
                detail,
                ClientError::Unexpected {
                    wanted: "DATA_ARROW",
                    ..
                }
            ),
            "{detail}"
        );

        // A vector that does not say how many cells it holds.
        let mut detail = TlvMap::new();
        detail.request_id(1);
        detail.put_u64(rt::NODE, 4);
        detail.put_u64(nt::EPOCH, 1);
        let vector = tlv(&[(rt::ATTR, b"log".to_vec())]);
        detail.put(nt::VECTORS, encode_list(&[vector]));
        let mut session = answered(vec![Frame::new(FrameType::Ack, detail.encode())]);
        let detail = Read::node(&mut session, 4).expect_err("a vector without its count");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "a vector's count"
                }
            ),
            "{detail}"
        );
    }

    #[test]
    fn blockers_history_cursors_and_watch_round_trip_through_session() {
        // BLOCKERS
        let mut blockers_ack = TlvMap::new();
        blockers_ack.request_id(1);
        blockers_ack.put(
            res::ENTRY,
            encode_list(&[tlv(&[
                (res::KIND, b"requirement".to_vec()),
                (res::TRANSITION, b"start".to_vec()),
                (res::DETAIL, b"has_title".to_vec()),
            ])]),
        );
        let mut session = answered(vec![Frame::new(FrameType::Ack, blockers_ack.encode())]);
        let found = session.blockers(5).expect("BLOCKERS");
        assert_eq!(
            found,
            vec![Blocker {
                kind: "requirement".into(),
                transition: Some("start".into()),
                detail: "has_title".into(),
            }]
        );

        // HISTORY with range
        let mut hist_ack = TlvMap::new();
        hist_ack.request_id(1);
        hist_ack.put(
            res::ENTRY,
            encode_list(&[tlv(&[
                (res::LSN, 12u64.to_le_bytes().to_vec()),
                (res::KIND, b"action".to_vec()),
                (res::DETAIL, b"open->running".to_vec()),
                (res::AUTHOR, b"alice".to_vec()),
            ])]),
        );
        let mut session = answered(vec![Frame::new(FrameType::Ack, hist_ack.encode())]);
        let hist = session.history(5, Some((10, 20))).expect("HISTORY");
        assert_eq!(
            hist,
            vec![HistoryEntry {
                lsn: 12,
                kind: "action".into(),
                detail: "open->running".into(),
                author: Some("alice".into()),
            }]
        );
        let sent = sent_payload(&mut session);
        assert_eq!(sent.get_u64(res::RANGE_FROM), Some(10));
        assert_eq!(sent.get_u64(res::RANGE_TO), Some(20));

        // CURSOR_OPEN + multi-frame CURSOR_FETCH (more == 1 then more == 0) + CURSOR_CLOSE
        use arrow::array::{Int64Array, UInt32Array, UInt64Array};
        use arrow::datatypes::{DataType, Field, Schema};
        use std::collections::HashMap;
        let col_batch = |node: u32, k: u64, val: i64, lsn: u64| {
            let meta = HashMap::from([
                ("latticedb.kind".into(), "column".into()),
                ("latticedb.attr".into(), "score".into()),
            ]);
            let schema = Arc::new(Schema::new_with_metadata(
                vec![
                    Field::new("node_id", DataType::UInt32, false),
                    Field::new("k", DataType::UInt64, false),
                    Field::new("score", DataType::Int64, true),
                    Field::new("lsn", DataType::UInt64, false),
                ],
                meta,
            ));
            RecordBatch::try_new(
                schema,
                vec![
                    Arc::new(UInt32Array::from(vec![node])),
                    Arc::new(UInt64Array::from(vec![k])),
                    Arc::new(Int64Array::from(vec![val])),
                    Arc::new(UInt64Array::from(vec![lsn])),
                ],
            )
            .expect("batch")
        };
        let mut open_ack = TlvMap::new();
        open_ack.request_id(1);
        open_ack.put_u64(rt::CURSOR_ID, 42);
        open_ack.put(ct::WINDOW_ROWS, 100u32.to_le_bytes().to_vec());
        open_ack.put_u64(ct::WINDOW_BYTES, 65536);

        let mut h1 = TlvMap::new();
        h1.request_id(2);
        h1.put(at::REMAINING, vec![1]);
        h1.put(at::MORE, vec![1]);
        let mut h2 = TlvMap::new();
        h2.request_id(2);
        h2.put(at::REMAINING, vec![0]);
        h2.put(at::MORE, vec![0]);

        let mut close_ack = TlvMap::new();
        close_ack.request_id(3);

        let mut session = answered(vec![
            Frame::new(FrameType::Ack, open_ack.encode()),
            data_arrow(h1, &[col_batch(1, 0, 10, 5)]),
            data_arrow(h2, &[col_batch(1, 1, 20, 6)]),
            Frame::new(FrameType::Ack, close_ack.encode()),
        ]);
        let opened = session
            .cursor_open(&ColumnCursorOpen {
                attr: "score".into(),
                selector: CursorSelector::All,
                k_range: None,
                value_range: None,
                kernel: None,
                window: CursorSize::default(),
            })
            .expect("open");
        assert_eq!(opened.cursor_id, 42);
        let page = session
            .cursor_fetch(42, CursorSize::default())
            .expect("stitched multi-frame fetch");
        assert_eq!(
            page,
            CursorPage::Column {
                attr: "score".into(),
                rows: vec![
                    ColumnRow {
                        node: 1,
                        k: 0,
                        lsn: 5,
                        value: Value::I64(10),
                    },
                    ColumnRow {
                        node: 1,
                        k: 1,
                        lsn: 6,
                        value: Value::I64(20),
                    },
                ],
                remaining: false,
            }
        );
        session.cursor_close(42).expect("close");

        // WATCH_SUB + EVENT + WATCH_UNSUB
        let mut sub_ack = TlvMap::new();
        sub_ack.request_id(1);
        sub_ack.put_u64(wt::WATCH_ID, 3);
        sub_ack.put_u64(wt::CURRENT_EPOCH, 15);
        let mut ev = TlvMap::new();
        ev.put_u64(wt::WATCH_ID, 3);
        ev.put_u64(wt::EVENT_EPOCH, 12);
        ev.put(wt::EVENT_KIND, vec![3]);
        ev.put(wt::EVENT_NODE, 9u32.to_le_bytes().to_vec());
        ev.put_str(wt::EVENT_TRANSITION, "start");
        let mut unsub_ack = TlvMap::new();
        unsub_ack.request_id(2);
        let mut session = answered(vec![
            Frame::new(FrameType::Ack, sub_ack.encode()),
            Frame::new(FrameType::Event, ev.encode()),
            Frame::new(FrameType::Ack, unsub_ack.encode()),
        ]);
        let sub = session.watch_sub(0, Some(1), None).expect("sub");
        assert_eq!(
            sub,
            WatchSub {
                watch_id: 3,
                current_epoch: 15,
            }
        );
        session.watch_unsub(3).expect("unsub");
        let events: Vec<WatchEvent> = session
            .events()
            .iter()
            .map(|t| decode_watch_event(t).expect("decode"))
            .collect();
        assert_eq!(
            events,
            vec![WatchEvent {
                watch_id: 3,
                lsn: 12,
                kind: EventKind::Action,
                node: 9,
                transition: Some("start".into()),
                enabled: None,
            }]
        );
    }
}
