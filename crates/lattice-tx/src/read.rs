//! The kernel read path (ARCHITECTURE §5.2; SPEC-02 §8): snapshot, node
//! read, cursors, blockers, history — typed, for every surface to build on
//! (the wire layer maps TLV onto these; the CLI calls them directly).
//!
//! - A read sees exactly ONE committed epoch, never a torn mix (WPT-8.1):
//!   reads run between committed units on the sequencer thread. The epoch
//!   marker is the COMMIT LSN of the last unit the read saw.
//! - Cursors read COLUMNAR DATA from the parts plus the staging tail (cells
//!   written since the last checkpoint). A run that a filter excludes by the
//!   run directory or by the zone maps is never decoded (zone-map pushdown).
//!   The engine keeps its own in-memory cell store for predicates; parity
//!   between the two is a test invariant, not an assumption.
//! - `at_epoch` is a time-travel read (WPT-8.2): the view is rebuilt from
//!   the retained snapshot + parts + journal prefix up to that LSN in a
//!   throwaway state. The live state is untouched.
//! - A `by_state` / `attr_presence` / `set_presence` selector is answered
//!   from the view of a declared IndexDef when there is one, and by scan
//!   otherwise (SPEC-01 §12; [`crate::index`]). Both give the same nodes.
//! - The `shared_key` cursor (SPEC-02 §12.12) is not a node-set selector: it
//!   is the key-aligned cursor over the vectors that share a node key
//!   (`docs/MODEL.md` §5) — one reader per attribute, merged per node on `k`.
//!
//! Codes: the closed registry (SPEC-02 §7) has no cursor codes. An expired
//! or unknown cursor is `NOT_FOUND` with a telling hint, a malformed cursor
//! request is `INVALID_KEY` — never a code outside the registry (SQ-12).

use crate::TxError;
use crate::error::{KernelError, codes};
use crate::index::{IndexView, effective_sets};
use crate::state::{EngineState, Staging};
use lattice_core::arrays::GraphArrays;
use lattice_core::ids::{AttrId, EdgeId, NodeId};
use lattice_core::value::Value;
use lattice_engine::blockers::Blocker;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::{AttrType, ElemType, IndexKind, ScalarType};
use lattice_schema::key::Key;
use lattice_schema::txn::Deprecations;
use lattice_storage::part::Part;
use std::collections::{BTreeMap, BTreeSet, btree_map};

/// Which nodes a cursor covers. Every selector picks a NODE SET. The
/// `shared_key` cursor of SPEC-02 §8 is not here: it is not a node-set
/// selector but the key-aligned cursor over vectors that share a node's key
/// (`docs/MODEL.md` §5, BACKLOG SQ-13) — see [`Read::SharedCursorOpen`].
#[derive(Debug, Clone, PartialEq)]
pub enum Selector {
    All,
    Subtree(NodeId),
    Graph(Key),
    TypeScan {
        node_type: Key,
    },
    ByState {
        node_type: Key,
        state: Key,
    },
    /// Nodes holding at least one cell of the attribute.
    AttrPresence {
        attr: Key,
    },
    /// Nodes whose type's effective attribute sets include the set (own or
    /// inherited, SPEC-01 §11) — "all nodes with name/description/author".
    SetPresence {
        set: Key,
    },
}

/// Where a selector's nodes came from. `Index` means a declared IndexDef
/// answered it; `Scan` means no view is declared for it; `EveryLive` is the
/// unfiltered set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    EveryLive,
    Index(BTreeSet<u32>),
    Scan(BTreeSet<u32>),
}

impl Selection {
    /// `None` = every live node.
    pub fn nodes(self) -> Option<BTreeSet<u32>> {
        match self {
            Self::EveryLive => None,
            Self::Index(set) | Self::Scan(set) => Some(set),
        }
    }
}

/// Cursor filters. `k` narrows the key axis; `value` is an inclusive range
/// on the column's own values. Both are pushed down to the run directory and
/// the zone maps before anything is decoded.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CursorFilter {
    pub k: Option<(u64, u64)>,
    pub value: Option<(Value, Value)>,
}

/// What a column's cells hold, for a wire that lays them out by type
/// (SPEC-02 §12.13 c): the scalar type; an enum's values in declaration
/// order — a cell stores its index; a record's fields in declaration order,
/// each with its own shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellType {
    Scalar(ScalarType),
    Enum(Vec<Key>),
    Record(Vec<(Key, CellType)>),
}

fn undeclared(what: &str, key: &Key) -> KernelError {
    KernelError::new(
        codes::SCHEMA,
        "",
        format!("the {what} `{key}` a cell's shape needs is not declared"),
    )
}

impl CellType {
    /// The shape of an attribute's cells, from its declared type.
    pub fn of_attr(state: &EngineState, ty: &AttrType) -> Result<Self, KernelError> {
        let catalog = state.catalog();
        let elem = |e: &ElemType| -> Result<Self, KernelError> {
            match e {
                ElemType::Scalar(t) => Ok(Self::Scalar(*t)),
                ElemType::Enum(k) => catalog
                    .enums
                    .get(k)
                    .map(|e| Self::Enum(e.values.clone()))
                    .ok_or_else(|| undeclared("enum type", k)),
            }
        };
        match ty {
            AttrType::Scalar(t) => Ok(Self::Scalar(*t)),
            AttrType::Enum(k) => elem(&ElemType::Enum(k.clone())),
            AttrType::Vector { elem: e } => elem(e),
            AttrType::Record(k) => {
                let record = catalog
                    .records
                    .get(k)
                    .ok_or_else(|| undeclared("record type", k))?;
                record
                    .fields
                    .iter()
                    .map(|(name, e)| Ok((name.clone(), elem(e)?)))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Self::Record)
            }
        }
    }

    /// The shape a fold leaves: `count` is an i64 and `avg` an f64; every
    /// other kernel hands back cells of the column's own shape.
    pub fn folded(&self, kernel: Kernel) -> Self {
        match kernel {
            Kernel::Aggregate { f: AggFn::Count } => Self::Scalar(ScalarType::I64),
            Kernel::Aggregate { f: AggFn::Avg } => Self::Scalar(ScalarType::F64),
            _ => self.clone(),
        }
    }
}

/// A read request.
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    /// `SNAPSHOT {graph?, subtree?, at_epoch?}` — nodes, states, edges and
    /// scalar cells as of one epoch.
    Snapshot {
        graph: Option<Key>,
        subtree: Option<NodeId>,
        at_epoch: Option<u64>,
    },
    /// `NODE_READ {node}` — scalars, record cells and a head/tail preview of
    /// every vector.
    NodeRead {
        node: NodeId,
    },
    CursorOpen {
        attr: Key,
        selector: Selector,
        filter: CursorFilter,
        /// The per-node fold over the cursor's cells (SPEC-02 §12.14):
        /// `None` = the cells themselves, as before.
        kernel: Option<Kernel>,
    },
    /// `CURSOR_OPEN {index: shared_key, params}` — the key-aligned cursor
    /// over the vectors that share a node key (SPEC-02 §12.12;
    /// `docs/MODEL.md` §5). `key_type` selects every live node whose type
    /// declares it; `scope` narrows; `attrs` is the attribute list (`None` =
    /// every vector attribute effective for the selected nodes' types).
    SharedCursorOpen {
        key_type: Key,
        attrs: Option<Vec<Key>>,
        scope: KeyScope,
        filter: AlignedFilter,
    },
    CursorFetch {
        cursor: u64,
        budget: Budget,
    },
    CursorClose {
        cursor: u64,
    },
    /// `BLOCKERS {node}` — why none of the node's transitions can fire.
    Blockers {
        node: NodeId,
    },
    /// `HISTORY {node, range}` — the node's journal-derived event list.
    History {
        node: NodeId,
        range: Option<(u64, u64)>,
    },
    /// `SCHEMA_READ {at_epoch?}` — the catalog's tables as of one epoch
    /// (SPEC-02 §12.27), narrowed to what the subject may read.
    SchemaRead {
        at_epoch: Option<u64>,
    },
}

/// A cursor kernel (SPEC-02 §12.14; MANIFEST P14): a per-node fold over the
/// cells a column cursor would return. One node's cells go in, its result
/// rows come out, in `(node, k)` order; a node with no cell yields nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    /// The cell with the greatest `k`, per node.
    LatestPerNode,
    /// The `k` cells with the greatest — the last `k` — or the least keys,
    /// per node ("give me the latest N": BACKLOG SQ-54).
    TopK { k: u32, direction: Direction },
    /// One value per node over its cells.
    Aggregate { f: AggFn },
}

/// Which end of a node's key range `top_k` keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Greatest,
    Least,
}

/// The aggregate functions of the kernel set (MANIFEST P14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFn {
    Sum,
    Avg,
    Min,
    Max,
    Count,
    First,
    Latest,
}

impl Direction {
    pub fn name(&self) -> &'static str {
        match self {
            Direction::Greatest => "greatest",
            Direction::Least => "least",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "greatest" => Some(Direction::Greatest),
            "least" => Some(Direction::Least),
            _ => None,
        }
    }
}

impl AggFn {
    pub fn name(&self) -> &'static str {
        match self {
            AggFn::Sum => "sum",
            AggFn::Avg => "avg",
            AggFn::Min => "min",
            AggFn::Max => "max",
            AggFn::Count => "count",
            AggFn::First => "first",
            AggFn::Latest => "latest",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "sum" => Some(AggFn::Sum),
            "avg" => Some(AggFn::Avg),
            "min" => Some(AggFn::Min),
            "max" => Some(AggFn::Max),
            "count" => Some(AggFn::Count),
            "first" => Some(AggFn::First),
            "latest" => Some(AggFn::Latest),
            _ => None,
        }
    }

    /// May `self` fold cells of the scalar type `ty`? `sum` needs a number
    /// (`avg` an exact-divisible one: never a decimal); `min`/`max` need an
    /// order; the others need nothing.
    pub fn applies_to(&self, ty: ScalarType) -> bool {
        use ScalarType::*;
        match self {
            AggFn::Sum => matches!(ty, I64 | F64 | Decimal { .. }),
            AggFn::Avg => matches!(ty, I64 | F64),
            AggFn::Min | AggFn::Max => matches!(
                ty,
                I64 | F64 | Decimal { .. } | String | Timestamp | Duration | Bool
            ),
            AggFn::Count | AggFn::First | AggFn::Latest => true,
        }
    }
}

/// A fetch budget (SPEC-02 §8: "`budget` bytes/rows").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub rows: usize,
    pub bytes: usize,
}

/// A read's result.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadReply {
    Snapshot(GraphView),
    Node(NodeView),
    Cursor(u64),
    /// One page of a column cursor.
    Batch(Batch),
    /// One page of a `shared_key` cursor.
    AlignedBatch(AlignedBatch),
    Closed,
    Blockers(Vec<BlockerEntry>),
    History(Vec<HistoryEvent>),
    Schema(Box<SchemaView>),
}

/// The catalog as `SCHEMA_READ` returns it (SPEC-02 §12.27): as of one
/// epoch, already narrowed to what the subject may read — the graphs it
/// holds a grant for, and the grants on them.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaView {
    /// The COMMIT LSN of the epoch the catalog was read at.
    pub epoch: u64,
    pub schema_epoch: u64,
    pub catalog: Catalog,
    pub deprecations: Deprecations,
}

/// One node of a snapshot: the structural row plus type and state by key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub node: u32,
    pub graph: u16,
    pub type_code: u16,
    pub state: u8,
    pub epoch: u64,
    pub parent: Option<u32>,
    pub type_key: Option<Key>,
    pub state_key: Option<Key>,
}

/// One live dependency edge of a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeRow {
    pub edge_id: u64,
    pub src: u32,
    pub dst: u32,
    pub kind: u8,
    pub aux: u32,
}

/// One cell: the attribute value at key `k`, with the LSN that wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct CellRow {
    pub node: u32,
    pub attr: AttrId,
    pub k: u64,
    pub lsn: u64,
    pub value: Value,
}

/// The graph as of one epoch. Edges are listed when their SOURCE is in scope.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphView {
    /// COMMIT LSN of the last unit this view saw.
    pub epoch: u64,
    pub nodes: Vec<NodeRow>,
    pub edges: Vec<EdgeRow>,
    /// Every in-scope cell at k = 0, by `(node, attr)`.
    pub scalars: Vec<CellRow>,
    /// The cells each in-scope node holds of a vector attribute, by
    /// `(node, attr)`: how many and on which keys — so that a row of
    /// `scalars` that is a vector's cell at `k = 0` is known to be the first
    /// of several, and a vector with no cell there is not invisible
    /// (BACKLOG ED-73). A node with no cell of the attribute has no entry.
    pub vectors: BTreeMap<(u32, AttrId), VectorSpan>,
    /// The graphs the nodes live in, by graph id.
    pub graphs: BTreeMap<u16, Key>,
    /// The attributes the scalar cells hold, by attribute id: the key and
    /// what the cells hold.
    pub attributes: BTreeMap<AttrId, (Key, CellType)>,
    /// The key of every vector attribute the spans name, by attribute id.
    /// A vector none of whose cells sits at `k = 0` is in no scalar cell and
    /// so not in `attributes` — and is named here all the same.
    pub vector_attrs: BTreeMap<AttrId, Key>,
}

/// The cells one node holds of one vector attribute, for a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VectorSpan {
    pub count: u64,
    /// The least key a cell sits on.
    pub first_k: u64,
    /// The greatest key a cell sits on — a hole between the two is no cell.
    pub last_k: u64,
}

/// What one cursor column holds — identical for every batch of a cursor
/// (WPT-8.3: "Arrow schema stable across batches").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSchema {
    pub attr: Key,
    pub value_type: String,
    pub vector: bool,
    /// What the cells hold — the attribute's own shape, or the shape a
    /// kernel's fold leaves.
    pub cell: CellType,
}

impl ColumnSchema {
    /// Stable identity of the schema across batches.
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}",
            self.attr,
            if self.vector { "vector" } else { "scalar" },
            self.value_type
        )
    }
}

/// One page of a cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub schema: ColumnSchema,
    /// ONE ascending `(node, k)` sequence over every graph — the same order
    /// as a key-aligned batch (BACKLOG ED-33).
    pub rows: Vec<CellRow>,
    /// More rows are waiting behind this batch.
    pub remaining: bool,
}

/// Which nodes a `shared_key` cursor covers (SPEC-02 §12.12). `key_type`
/// selects every live node whose type declares it; the scope narrows that
/// set — it never widens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyScope {
    /// Every node of the key type.
    KeyType,
    /// The nodes of the key type inside the composition subtree rooted at
    /// `root` (the root included when it is one of them).
    Subtree(NodeId),
    /// One node.
    Node(NodeId),
}

/// The filter of a key-aligned cursor: the kernel cursor filter per column.
/// `k` is an inclusive range on the key axis every selected vector shares;
/// `values` holds an optional inclusive range per attribute. A row matches
/// when its `k` is in range and, for every filtered attribute, its cell is
/// present and in range. With one attribute this is exactly
/// [`CursorFilter`] — the single-attribute cursor is the one-column case.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlignedFilter {
    pub k: Option<(u64, u64)>,
    pub values: BTreeMap<Key, (Value, Value)>,
}

/// What one key-aligned batch holds — identical for every batch of a cursor
/// (WPT-8.3: "Arrow schema stable across batches").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignedSchema {
    pub key_type: Key,
    /// One per selected attribute, in the cursor's column order: the
    /// caller's order for an explicit attribute list, attribute-key order
    /// for the default.
    pub columns: Vec<ColumnSchema>,
}

impl AlignedSchema {
    /// Stable identity of the schema across batches.
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}",
            self.key_type,
            self.columns
                .iter()
                .map(ColumnSchema::fingerprint)
                .collect::<Vec<_>>()
                .join("|")
        )
    }
}

/// A cell of an aligned row: the value at `(node, k)` and the LSN that
/// wrote it.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedCell {
    pub lsn: u64,
    pub value: Value,
}

/// One aligned row: the cells of several of a node's vectors AT THE SAME
/// `k`, in the schema's column order. `None` where a vector has no cell
/// there (`docs/MODEL.md` §3, "aligned cells") — never a default, never a
/// NULL that was stored.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedRow {
    pub node: u32,
    pub k: u64,
    pub cells: Vec<Option<AlignedCell>>,
}

/// One page of a `shared_key` cursor: rows in `(node_id, k)` order — one
/// ascending sequence over every node of the cursor, whatever graphs they
/// live in (SPEC-02 §12.12: "combined in `(node_id, k)` order").
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedBatch {
    pub schema: AlignedSchema,
    pub rows: Vec<AlignedRow>,
    /// More rows are waiting behind this batch.
    pub remaining: bool,
}

/// A node's detail (NODE_READ).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeView {
    pub node: NodeRow,
    /// The key of the graph the node lives in.
    pub graph: Option<Key>,
    /// `(attr, value)` at k = 0, attribute-ascending.
    pub scalars: Vec<(Key, Value)>,
    pub vectors: Vec<VectorPreview>,
}

/// Head / tail preview of one vector attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorPreview {
    pub attr: Key,
    pub count: u64,
    pub first_k: Option<u64>,
    pub last_k: Option<u64>,
    pub head: Vec<(u64, Value)>,
    pub tail: Vec<(u64, Value)>,
}

/// One concrete blocker (WPT-8.4: precise and named).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockerEntry {
    pub kind: &'static str,
    pub transition: Option<Key>,
    pub detail: String,
}

impl From<&Blocker> for BlockerEntry {
    fn from(b: &Blocker) -> Self {
        let (kind, transition) = match b {
            Blocker::UnmetRule { transition, .. } => ("unmet_rule", Some(transition)),
            Blocker::DependencyDeficit { transition, .. } => {
                ("dependency_deficit", Some(transition))
            }
            Blocker::LagPending { transition, .. } => ("lag_pending", Some(transition)),
            Blocker::PendingGuard { transition, .. }
            | Blocker::PendingGuardRule { transition, .. } => ("pending_guard", Some(transition)),
            Blocker::GuardLagPending { transition, .. } => ("lag_pending", Some(transition)),
            Blocker::Inhibited { transition, .. } => ("inhibited", Some(transition)),
        };
        Self {
            kind,
            transition: transition.cloned(),
            detail: b.to_string(),
        }
    }
}

/// One journal-derived event of a node (HISTORY). `author` is set for
/// actions — the only record class that carries one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEvent {
    pub lsn: u64,
    pub kind: &'static str,
    pub detail: String,
    pub author: Option<String>,
}

/// Nodes a selector picks; `None` = every live node.
pub fn select_nodes(
    state: &EngineState,
    selector: &Selector,
) -> Result<Option<BTreeSet<u32>>, KernelError> {
    Ok(select_nodes_from(state, selector)?.nodes())
}

/// Nodes a selector picks, and where they came from. `by_state`,
/// `attr_presence` and `set_presence` are served from the view of a declared
/// IndexDef when there is one (SPEC-01 §12) and by scan otherwise; the two
/// paths are one answer — the scan is the definition, the view its
/// materialization. The structural selectors always walk the arrays.
pub fn select_nodes_from(
    state: &EngineState,
    selector: &Selector,
) -> Result<Selection, KernelError> {
    let arrays = state.arrays();
    let machine = state.machine();
    let all = |pred: &dyn Fn(u32) -> bool| -> BTreeSet<u32> {
        (0..arrays.len() as u32)
            .filter(|n| arrays.is_alive(NodeId(*n)) && pred(*n))
            .collect()
    };
    Ok(match selector {
        Selector::All => Selection::EveryLive,
        Selector::Subtree(root) => {
            if !arrays.is_alive(*root) {
                return Err(KernelError::new(
                    codes::NOT_FOUND,
                    "node must exist",
                    format!("subtree root {root} not found"),
                ));
            }
            let mut set = BTreeSet::new();
            let mut stack = vec![*root];
            while let Some(n) = stack.pop() {
                set.insert(n.0);
                stack.extend(arrays.children_of(n));
            }
            Selection::Scan(set)
        }
        Selector::Graph(g) => {
            let id = graph_id(state, g)?;
            Selection::Scan(all(&|n| arrays.graph_of(NodeId(n)) == id))
        }
        Selector::TypeScan { node_type } => {
            let code = type_code(state, node_type)?;
            Selection::Scan(all(&|n| arrays.type_of(NodeId(n)) == code))
        }
        Selector::ByState {
            node_type,
            state: want,
        } => {
            let code = type_code(state, node_type)?;
            let code_state = state_code(state, node_type, want)?;
            let view = state
                .indices()
                .view(&IndexKind::ByState {
                    type_key: node_type.clone(),
                })
                .and_then(|view| view.in_state(code_state));
            match view {
                Some(nodes) => Selection::Index(nodes.clone()),
                None => Selection::Scan(all(&|n| {
                    arrays.type_of(NodeId(n)) == code && arrays.state_of(NodeId(n)) == code_state
                })),
            }
        }
        Selector::AttrPresence { attr } => {
            let id = attr_id(state, attr)?;
            let view = state
                .indices()
                .view(&IndexKind::AttrPresence { attr: attr.clone() })
                .and_then(IndexView::nodes);
            match view {
                Some(nodes) => Selection::Index(nodes.clone()),
                None => Selection::Scan(
                    machine
                        .cells()
                        .filter(|((node, a, _), _)| *a == id && arrays.is_alive(*node))
                        .map(|((node, _, _), _)| node.0)
                        .collect(),
                ),
            }
        }
        Selector::SetPresence { set } => {
            if !state.catalog().attr_sets.contains_key(set) {
                return Err(KernelError::new(
                    codes::NOT_FOUND,
                    KernelError::name_hint(
                        "attribute set",
                        state
                            .catalog()
                            .attr_sets
                            .keys()
                            .map(|k| k.as_str().to_string()),
                    ),
                    format!("attribute set `{set}` is not declared"),
                ));
            }
            let view = state
                .indices()
                .view(&IndexKind::SetPresence {
                    set_key: set.clone(),
                })
                .and_then(IndexView::nodes);
            match view {
                Some(nodes) => Selection::Index(nodes.clone()),
                None => {
                    let sets = effective_sets(machine, state.catalog())
                        .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
                    Selection::Scan(all(&|n| {
                        sets.get(&arrays.type_of(NodeId(n)))
                            .is_some_and(|s| s.contains(set))
                    }))
                }
            }
        }
    })
}

fn graph_id(state: &EngineState, key: &Key) -> Result<lattice_core::ids::GraphId, KernelError> {
    state
        .schema
        .graph_ids()
        .get(key)
        .copied()
        .map(lattice_core::ids::GraphId)
        .ok_or_else(|| {
            KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint(
                    "graph",
                    state
                        .schema
                        .graph_ids()
                        .keys()
                        .map(|k| k.as_str().to_string()),
                ),
                format!("graph `{key}` is not declared"),
            )
        })
}

fn type_code(state: &EngineState, key: &Key) -> Result<u16, KernelError> {
    state.machine().node_type_code(key).ok_or_else(|| {
        KernelError::new(
            codes::NOT_FOUND,
            KernelError::name_hint(
                "type",
                state
                    .catalog()
                    .node_types
                    .keys()
                    .map(|k| k.as_str().to_string()),
            ),
            format!("node type `{key}` is not declared"),
        )
    })
}

fn state_code(state: &EngineState, node_type: &Key, want: &Key) -> Result<u8, KernelError> {
    let catalog = state.catalog();
    let model = &catalog.node_types[node_type].state_model;
    let known = catalog.state_models[model]
        .states
        .iter()
        .map(|s| s.key.as_str().to_string())
        .collect::<Vec<_>>();
    catalog.state_models[model]
        .states
        .iter()
        .position(|s| &s.key == want)
        .and_then(|i| u8::try_from(i).ok())
        .ok_or_else(|| {
            KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint("state", known),
                format!("state `{want}` is not declared by model `{model}`"),
            )
        })
}

fn attr_id(state: &EngineState, key: &Key) -> Result<AttrId, KernelError> {
    state.machine().compiled_attr_id(key).ok_or_else(|| {
        KernelError::new(
            codes::SCHEMA,
            KernelError::name_hint(
                "attribute",
                state
                    .catalog()
                    .attributes
                    .keys()
                    .map(|k| k.as_str().to_string()),
            ),
            format!("attribute `{key}` is not declared in the catalog (R6)"),
        )
    })
}

fn node_row(state: &EngineState, node: NodeId) -> NodeRow {
    let arrays = state.arrays();
    let machine = state.machine();
    NodeRow {
        node: node.0,
        graph: arrays.graph_of(node).0,
        type_code: arrays.type_of(node),
        state: arrays.state_of(node),
        epoch: arrays.epoch_of(node).0,
        parent: arrays.parent_of(node).map(|p| p.0),
        type_key: machine.node_type_key(arrays.type_of(node)).cloned(),
        state_key: machine.state_key_of(node).ok(),
    }
}

/// The graph over one state as of `epoch`. `graph` and `subtree` narrow the
/// scope; with neither, every live node is in scope.
pub fn graph_view(
    state: &EngineState,
    epoch: u64,
    graph: Option<&Key>,
    subtree: Option<NodeId>,
) -> Result<GraphView, KernelError> {
    let arrays = state.arrays();
    let scope = match (graph, subtree) {
        (None, None) => None,
        (Some(g), _) => select_nodes(state, &Selector::Graph(g.clone()))?,
        (_, Some(root)) => select_nodes(state, &Selector::Subtree(root))?,
    };
    let in_scope = |n: u32| scope.as_ref().is_none_or(|s| s.contains(&n));
    let nodes: Vec<NodeRow> = (0..arrays.len() as u32)
        .filter(|n| arrays.is_alive(NodeId(*n)) && in_scope(*n))
        .map(|n| node_row(state, NodeId(n)))
        .collect();
    let edges: Vec<EdgeRow> = (0..arrays.edge_slots())
        .filter_map(|i| arrays.edge(EdgeId(i as u32)).map(|r| (i as u64, r)))
        .filter(|(_, r)| in_scope(r.src.0))
        .map(|(slot, r)| EdgeRow {
            // Edge ids are table slots — `aux` is a parameter field.
            edge_id: slot,
            src: r.src.0,
            dst: r.dst.0,
            kind: r.kind,
            aux: r.aux,
        })
        .collect();
    // One pass over the cells: the rows at k = 0, and — for the vector
    // attributes — how many cells each in-scope node holds and where.
    let vectors: BTreeSet<AttrId> = state
        .machine()
        .compiled_ref()
        .attr_ids
        .iter()
        .filter(|(key, _)| {
            state
                .catalog()
                .attributes
                .get(key)
                .is_some_and(|def| matches!(def.attr_type, AttrType::Vector { .. }))
        })
        .map(|(_, id)| *id)
        .collect();
    let mut scalars: Vec<CellRow> = Vec::new();
    let mut counts: BTreeMap<(u32, AttrId), VectorSpan> = BTreeMap::new();
    for ((n, a, k), cell) in state.machine().cells() {
        if !arrays.is_alive(n) || !in_scope(n.0) {
            continue;
        }
        if k.0 == 0 {
            scalars.push(CellRow {
                node: n.0,
                attr: a,
                k: 0,
                lsn: cell.lsn.0,
                value: cell.value.clone(),
            });
        }
        if vectors.contains(&a) {
            let span = counts.entry((n.0, a)).or_insert(VectorSpan {
                count: 0,
                first_k: k.0,
                last_k: k.0,
            });
            span.count += 1;
            span.first_k = span.first_k.min(k.0);
            span.last_k = span.last_k.max(k.0);
        }
    }
    // Declared defaults for absent cells (DEC-06): `lsn == 0` — no write
    // made them, no byte stores them.
    for node in &nodes {
        let present: Vec<&Key> = scalars
            .iter()
            .filter(|c| c.node == node.node)
            .filter_map(|c| attr_key_of(state, c.attr))
            .collect();
        for (key, default) in declared_defaults(state, node.type_key.as_ref(), present) {
            let attr = compiled_attr_id(state, &key)?;
            scalars.push(CellRow {
                node: node.node,
                attr,
                k: 0,
                lsn: 0,
                value: default,
            });
        }
    }
    scalars.sort_by_key(|c| (c.node, c.attr.0));
    // What the scalar cells hold, for a wire that lays them out by type.
    let mut attributes: BTreeMap<AttrId, (Key, CellType)> = BTreeMap::new();
    for cell in &scalars {
        if attributes.contains_key(&cell.attr) {
            continue;
        }
        let key = attr_key_of(state, cell.attr).cloned().ok_or_else(|| {
            KernelError::new(
                codes::INTERNAL,
                "",
                format!(
                    "a scalar cell names attribute id {}, which this epoch does not compile",
                    cell.attr.0
                ),
            )
        })?;
        let ty = state
            .catalog()
            .attributes
            .get(&key)
            .map(|def| &def.attr_type)
            .ok_or_else(|| undeclared("attribute", &key))?;
        attributes.insert(cell.attr, (key, CellType::of_attr(state, ty)?));
    }
    // Every vector the spans name, by key: a wire lays the spans out by
    // attribute, and a vector absent from every scalar cell is among them.
    let mut vector_attrs: BTreeMap<AttrId, Key> = BTreeMap::new();
    for attr in counts
        .keys()
        .map(|(_, attr)| *attr)
        .collect::<BTreeSet<_>>()
    {
        let key = attr_key_of(state, attr).cloned().ok_or_else(|| {
            KernelError::new(
                codes::INTERNAL,
                "",
                format!(
                    "a vector's cells name attribute id {}, which this epoch does not compile",
                    attr.0
                ),
            )
        })?;
        vector_attrs.insert(attr, key);
    }
    let graphs = state
        .schema
        .graph_ids()
        .into_iter()
        .filter(|(_, id)| nodes.iter().any(|n| n.graph == *id))
        .map(|(key, id)| (id, key))
        .collect();
    Ok(GraphView {
        epoch,
        nodes,
        edges,
        scalars,
        vectors: counts,
        graphs,
        attributes,
        vector_attrs,
    })
}

/// The compiled id of an attribute key — a key the catalog compiles.
fn compiled_attr_id(
    state: &EngineState,
    key: &Key,
) -> Result<lattice_core::ids::AttrId, KernelError> {
    state
        .machine()
        .compiled_ref()
        .attr_ids
        .get(key)
        .copied()
        .ok_or_else(|| {
            KernelError::new(
                codes::INTERNAL,
                "",
                format!("attribute `{key}` has no compiled id in this epoch"),
            )
        })
}

/// The key of a compiled attribute id.
fn attr_key_of(state: &EngineState, attr: lattice_core::ids::AttrId) -> Option<&Key> {
    state
        .machine()
        .compiled_ref()
        .attr_ids
        .iter()
        .find(|(_, id)| **id == attr)
        .map(|(key, _)| key)
}

/// A node's scalars and vector previews, from the state's cells.
pub fn node_view(
    state: &EngineState,
    node: NodeId,
    preview: usize,
) -> Result<NodeView, KernelError> {
    if !state.arrays().is_alive(node) {
        return Err(KernelError::new(
            codes::NOT_FOUND,
            "node must exist",
            format!("node {node} not found"),
        ));
    }
    // attr id → key: bijective with the catalog, so a miss is an invariant.
    let key_of: BTreeMap<AttrId, Key> = state
        .machine()
        .compiled_ref()
        .attr_ids
        .iter()
        .map(|(k, id)| (*id, k.clone()))
        .collect();
    let mut by_key: BTreeMap<Key, Vec<(u64, Value)>> = BTreeMap::new();
    for ((n, attr, k), cell) in state.machine().cells() {
        if n != node {
            continue;
        }
        let key = key_of.get(&attr).ok_or_else(|| {
            KernelError::new(
                codes::INTERNAL,
                "",
                format!(
                    "cell names attr id {}, which this epoch does not compile",
                    attr.0
                ),
            )
        })?;
        by_key
            .entry(key.clone())
            .or_default()
            .push((k.0, cell.value.clone()));
    }
    let mut scalars = Vec::new();
    let mut vectors = Vec::new();
    for (key, mut cells) in by_key {
        cells.sort_by_key(|(k, _)| *k);
        let vector = state
            .catalog()
            .attributes
            .get(&key)
            .is_some_and(|d| matches!(d.attr_type, AttrType::Vector { .. }));
        if vector {
            let split = cells.len().saturating_sub(preview);
            let tail = cells[split..].to_vec();
            let head = cells.iter().take(preview).cloned().collect();
            vectors.push(VectorPreview {
                attr: key,
                count: cells.len() as u64,
                first_k: cells.first().map(|(k, _)| *k),
                last_k: cells.last().map(|(k, _)| *k),
                head,
                tail,
            });
        } else {
            let (k, value) = cells.remove(cells.len() - 1);
            if k != 0 {
                return Err(KernelError::new(
                    codes::INTERNAL,
                    "",
                    format!("scalar attribute `{key}` holds a cell at k {k}"),
                ));
            }
            scalars.push((key, value));
        }
    }
    let node = node_row(state, node);
    // DEC-06: a declared default is returned when the cell is absent and is
    // never stored (SPEC-01 §5: defaults evaluate at read).
    let present: Vec<&Key> = scalars.iter().map(|(key, _)| key).collect();
    scalars.extend(declared_defaults(state, node.type_key.as_ref(), present));
    scalars.sort_by(|(a, _), (b, _)| a.cmp(b));
    let graph = state
        .schema
        .graph_ids()
        .into_iter()
        .find(|(_, id)| *id == node.graph)
        .map(|(key, _)| key);
    Ok(NodeView {
        node,
        graph,
        scalars,
        vectors,
    })
}

/// The declared defaults a read answers with for a node whose type has the
/// attribute, the attribute is not a vector, is not deprecated and holds no
/// cell (DEC-06) — as `(attribute, default)`. `present` are the keys the node
/// already answers for.
fn declared_defaults<'a>(
    state: &EngineState,
    type_key: Option<&'a Key>,
    present: impl IntoIterator<Item = &'a Key>,
) -> Vec<(Key, Value)> {
    let mut out = Vec::new();
    let Some(type_key) = type_key else { return out };
    let compiled = state.machine().compiled_ref();
    let Some(mask) = compiled.effective_attrs.get(type_key) else {
        return out;
    };
    let present: BTreeSet<&Key> = present.into_iter().collect();
    for (key, id) in &compiled.attr_ids {
        if !mask.test(usize::from(id.0)) || present.contains(key) {
            continue;
        }
        let Some(def) = state.catalog().attributes.get(key) else {
            continue;
        };
        let vector = matches!(def.attr_type, AttrType::Vector { .. });
        let deprecated = state.schema.deprecations.attributes.contains(key);
        if vector || deprecated {
            continue;
        }
        if let Some(default) = &def.default {
            out.push((key.clone(), default.clone()));
        }
    }
    out
}

/// Why none of the node's transitions can fire right now.
pub fn blockers_of(state: &EngineState, node: NodeId) -> Result<Vec<BlockerEntry>, KernelError> {
    if !state.arrays().is_alive(node) {
        return Err(KernelError::new(
            codes::NOT_FOUND,
            "node must exist",
            format!("node {node} not found"),
        ));
    }
    Ok(state
        .machine()
        .blockers(node)
        .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?
        .blockers
        .iter()
        .map(BlockerEntry::from)
        .collect())
}

/// Journal events of one node, from decoded records in journal order.
/// `edge_endpoints` resolves an edge id for `DEL_EDGE` records (the record
/// carries only the id; a dead edge keeps its table slot).
pub fn history_events(
    node: NodeId,
    decoded: &[(u64, crate::Record)],
    edge_endpoints: &dyn Fn(u64) -> Option<(u32, u32)>,
) -> Vec<HistoryEvent> {
    use crate::records::{Author, RecordData as D};
    let node = node.0;
    let mut out = Vec::new();
    for (lsn, rec) in decoded {
        let event = |kind, detail: String, author: Option<String>| HistoryEvent {
            lsn: *lsn,
            kind,
            detail,
            author,
        };
        match &rec.data {
            D::AddVertex {
                node: n,
                parent,
                authored,
                ..
            } if *n == node => out.push(event(
                "node_added",
                match (parent, authored) {
                    (Some(p), Author::Engine) => format!("spawned under node {p} by the engine"),
                    (Some(p), Author::User) => format!("created under node {p}"),
                    (None, _) => "created as a root".to_string(),
                },
                None,
            )),
            D::DelVertex { node: n } if *n == node => {
                out.push(event("node_removed", "node deleted".to_string(), None))
            }
            D::AddEdge {
                edge,
                src,
                dst,
                kind,
                ..
            } if *src == node || *dst == node => out.push(event(
                "edge_added",
                format!(
                    "edge {edge} (kind {kind}) {}",
                    if *src == node {
                        format!("to node {dst}")
                    } else {
                        format!("from node {src}")
                    }
                ),
                None,
            )),
            D::DelEdge { edge } => {
                if let Some((src, dst)) = edge_endpoints(*edge)
                    && (src == node || dst == node)
                {
                    out.push(event(
                        "edge_removed",
                        format!("edge {edge} (kind {}) removed", "see edge_added"),
                        None,
                    ));
                }
            }
            D::SetAttr {
                node: n,
                attr,
                value,
            } if *n == node => out.push(event("attr_set", format!("`{attr}` = {value:?}"), None)),
            D::AppendCells {
                node: n,
                attr,
                cells,
            } if *n == node => out.push(event(
                "cells_appended",
                format!(
                    "`{attr}`: {} cells, k {}..{}",
                    cells.len(),
                    cells.first().map_or(0, |c| c.0),
                    cells.last().map_or(0, |c| c.0)
                ),
                None,
            )),
            D::RowAppend { node: n, set, rows } if *n == node => {
                let cells: usize = rows.iter().map(|r| r.cells.len()).sum();
                out.push(event(
                    "rows_appended",
                    format!("table `{set}`: {} rows, {cells} cells", rows.len()),
                    None,
                ))
            }
            D::Action {
                node: n,
                transition,
                actor,
                subject,
                from,
                to,
                payload,
                armed,
            } if *n == node => out.push(event(
                if armed.is_some() {
                    "deadline_fired"
                } else {
                    "action"
                },
                match armed {
                    // The record says why (SPEC-03 §9.15).
                    Some(armed) => {
                        format!("`{armed}`'s deadline fired `{transition}` {from} → {to}")
                    }
                    None => format!(
                        "`{transition}` {from} → {to} ({actor:?}){}",
                        payload
                            .as_ref()
                            .map_or_else(String::new, |p| format!(" with payload {p:?}"))
                    ),
                },
                Some(subject.clone()),
            )),
            _ => {}
        }
    }
    out
}

/// A human-readable name for an element type: a scalar, or `enum:<key>`.
pub fn elem_name(e: &ElemType) -> String {
    match e {
        ElemType::Scalar(t) => scalar_name(t),
        ElemType::Enum(k) => format!("enum:{k}"),
    }
}

fn scalar_name(t: &ScalarType) -> String {
    match t {
        ScalarType::Bool => "bool".to_string(),
        ScalarType::I64 => "i64".to_string(),
        ScalarType::F64 => "f64".to_string(),
        ScalarType::String => "string".to_string(),
        ScalarType::Bytes => "bytes".to_string(),
        ScalarType::Timestamp => "timestamp".to_string(),
        ScalarType::Duration => "duration".to_string(),
        ScalarType::NodeRef => "node_ref".to_string(),
        ScalarType::Decimal { precision, scale } => format!("decimal({precision},{scale})"),
    }
}

/// The element type a name names — the inverse of [`elem_name`] (SPEC-02
/// §12.33: the write side takes what the read side writes).
pub fn parse_elem_name(name: &str) -> Option<ElemType> {
    if let Some(key) = name.strip_prefix("enum:") {
        return Key::parse(key).ok().map(ElemType::Enum);
    }
    parse_scalar_name(name).map(ElemType::Scalar)
}

/// The scalar type a name names.
pub fn parse_scalar_name(name: &str) -> Option<ScalarType> {
    let named = match name {
        "bool" => ScalarType::Bool,
        "i64" => ScalarType::I64,
        "f64" => ScalarType::F64,
        "string" => ScalarType::String,
        "bytes" => ScalarType::Bytes,
        "timestamp" => ScalarType::Timestamp,
        "duration" => ScalarType::Duration,
        "node_ref" => ScalarType::NodeRef,
        other => {
            let inner = other.strip_prefix("decimal(")?.strip_suffix(')')?;
            let (precision, scale) = inner.split_once(',')?;
            return Some(ScalarType::Decimal {
                precision: precision.parse().ok()?,
                scale: scale.parse().ok()?,
            });
        }
    };
    Some(named)
}

/// The attribute type a name names — the inverse of [`type_name`] (SPEC-02
/// §12.33: an attribute is written with the string it is read with).
pub fn parse_attr_type(name: &str) -> Option<AttrType> {
    if let Some(key) = name.strip_prefix("enum:") {
        return Key::parse(key).ok().map(AttrType::Enum);
    }
    if let Some(key) = name.strip_prefix("record:") {
        return Key::parse(key).ok().map(AttrType::Record);
    }
    if let Some(inner) = name
        .strip_prefix("vector<")
        .and_then(|n| n.strip_suffix('>'))
    {
        return parse_elem_name(inner).map(|elem| AttrType::Vector { elem });
    }
    parse_scalar_name(name).map(AttrType::Scalar)
}

/// A human-readable name for an attribute's value type (schema identity).
pub fn type_name(ty: &AttrType) -> String {
    let scalar = |t: &ScalarType| match t {
        ScalarType::Bool => "bool".to_string(),
        ScalarType::I64 => "i64".to_string(),
        ScalarType::F64 => "f64".to_string(),
        ScalarType::String => "string".to_string(),
        ScalarType::Bytes => "bytes".to_string(),
        ScalarType::Timestamp => "timestamp".to_string(),
        ScalarType::Duration => "duration".to_string(),
        ScalarType::NodeRef => "node_ref".to_string(),
        ScalarType::Decimal { precision, scale } => format!("decimal({precision},{scale})"),
    };
    let elem = |e: &ElemType| match e {
        ElemType::Scalar(t) => scalar(t),
        ElemType::Enum(k) => format!("enum:{k}"),
    };
    match ty {
        AttrType::Scalar(t) => scalar(t),
        AttrType::Enum(k) => format!("enum:{k}"),
        AttrType::Record(k) => format!("record:{k}"),
        AttrType::Vector { elem: e } => format!("vector<{}>", elem(e)),
    }
}

/// The schema of one attribute's column.
pub fn column_schema(
    state: &EngineState,
    attr: &Key,
) -> Result<(AttrId, ColumnSchema), KernelError> {
    let id = attr_id(state, attr)?;
    let def = state.catalog().attributes.get(attr).ok_or_else(|| {
        KernelError::new(
            codes::SCHEMA,
            "",
            format!("attribute `{attr}` is not declared"),
        )
    })?;
    Ok((
        id,
        ColumnSchema {
            attr: attr.clone(),
            vector: matches!(def.attr_type, AttrType::Vector { .. }),
            value_type: type_name(&def.attr_type),
            cell: CellType::of_attr(state, &def.attr_type)?,
        },
    ))
}

/// A conservative in-memory size of a value — the `bytes` half of a budget.
pub fn value_bytes(v: &Value) -> usize {
    let extra = match v {
        Value::Str(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Record(r) => r.field_count() * 16,
        _ => 0,
    };
    std::mem::size_of::<Value>() + extra
}

/// One node's merged cells of a column: `(k, lsn, value)`, k-ascending.
pub type RunCells = Vec<(u64, u64, Value)>;
/// A node's staged cells of one attribute: `k → (lsn, value)`.
type StagedCells = BTreeMap<u64, (u64, Value)>;

/// The staging key right after `(node, attr)` — the first key not yet
/// examined once that one is done with.
fn key_after(node: u32, attr: u16) -> (u32, u16) {
    match attr.checked_add(1) {
        Some(attr) => (node, attr),
        None => (node.saturating_add(1), 0),
    }
}

/// Where a column stream stopped. The cursor keeps it between fetches: a
/// stream is never re-read from the start of a column, it CONTINUES — the
/// next fetch re-attaches this state to the live part and the staging tail
/// in O(1) + O(log n), whatever went on before (BACKLOG ED-33).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamPosition {
    /// The part the stream was reading (`None` = the column had none).
    pub part: Option<u64>,
    /// The next part run to read — valid while the column's live part is
    /// still `part`; a replaced part re-seeks by node instead.
    pub run_idx: usize,
    /// The first staging key not yet examined, as `(node, attr)`.
    pub staged_from: (u32, u16),
}

impl StreamPosition {
    /// Can a stream over `part` (the column's live part id) continue from
    /// this position? False for a fresh stream, and after a checkpoint
    /// replaced the part.
    pub fn continues_in(&self, part: Option<u64>) -> bool {
        self.part == part
    }
}

/// What a column stream reads: one attribute, in one graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamSpec {
    pub attr: AttrId,
    pub graph: u16,
    /// The column's declared element type: part cells of I64 storage are
    /// re-typed to it (`node_ref`, `timestamp`, `duration`). `None` for
    /// record columns (they decode whole).
    pub elem: Option<ElemType>,
}

/// One column of one graph as node-ascending runs: the part's runs merged
/// with the staging tail (staged cells win — they are newer).
///
/// ONE LAZY READER PER STREAM. The part is keyed `(graph, attribute)` and the
/// staged runs are the cells of that attribute written to nodes of that
/// graph — an attribute shared by types that live in several graphs has one
/// stream per graph, and every staged cell belongs to exactly one of them.
/// [`ColumnReader::position`] hands the stream's state back when a fetch
/// ends and [`ColumnReader::open`] continues from it; only a stream without
/// a usable position — a fresh one, or one whose part a checkpoint replaced
/// — seeks by node: by binary search on the run directory, by key on the
/// staging map. Nothing is ever stepped over a second time.
pub struct ColumnReader<'a> {
    spec: StreamSpec,
    /// The column's live part, by id.
    part: Option<(u64, &'a Part)>,
    run_idx: usize,
    /// Staging entries from `staged_from` on, examined lazily — each one at
    /// most once in the life of the stream.
    staged: btree_map::Range<'a, (u32, u16), StagedCells>,
    /// The staged run the reader is parked on: this column's, unread.
    staged_current: Option<(u32, &'a StagedCells)>,
    staged_from: (u32, u16),
    arrays: &'a GraphArrays,
}

impl<'a> ColumnReader<'a> {
    /// Open a stream for one fetch. A position taken over the SAME part
    /// continues the stream; anything else seeks to the first node ≥ `after`
    /// (`None` = the first node).
    pub fn open(
        spec: StreamSpec,
        part: Option<(u64, &'a Part)>,
        staging: &'a Staging,
        arrays: &'a GraphArrays,
        position: Option<StreamPosition>,
        after: Option<u32>,
    ) -> Self {
        let (run_idx, staged, staged_from) = match position {
            Some(position) if position.continues_in(part.map(|(id, _)| id)) => (
                position.run_idx,
                staging.range(position.staged_from..),
                position.staged_from,
            ),
            _ => {
                let run_idx = match (part, after) {
                    (Some((_, part)), Some(node)) => part
                        .run_index_at_or_after(NodeId(node))
                        .unwrap_or(part.run_count()),
                    _ => 0,
                };
                match after {
                    Some(node) => (run_idx, staging.range((node, 0u16)..), (node, 0)),
                    None => (run_idx, staging.range(..), (0, 0)),
                }
            }
        };
        let mut reader = Self {
            spec,
            part,
            run_idx,
            staged,
            staged_current: None,
            staged_from,
            arrays,
        };
        reader.park_staged();
        reader
    }

    /// Park on the next staged run of this column: the first entry not yet
    /// examined that is this attribute's, written to a node of this graph.
    /// Other columns' entries on the way are done with for good.
    fn park_staged(&mut self) {
        for ((node, attr), cells) in self.staged.by_ref() {
            if *attr == self.spec.attr.0 && self.arrays.graph_of(NodeId(*node)).0 == self.spec.graph
            {
                self.staged_current = Some((*node, cells));
                return;
            }
            self.staged_from = key_after(*node, *attr);
        }
        self.staged_current = None;
    }

    /// The node the next run belongs to, `None` when the column is
    /// exhausted.
    pub fn peek_node(&self) -> Option<u32> {
        let part_node = self.part.and_then(|(_, part)| {
            (self.run_idx < part.run_count()).then(|| part.run_node(self.run_idx).0)
        });
        let staged_node = self.staged_current.map(|(node, _)| node);
        match (part_node, staged_node) {
            (None, None) => None,
            (Some(part), Some(staged)) => Some(part.min(staged)),
            (Some(node), None) | (None, Some(node)) => Some(node),
        }
    }

    /// The next node and its merged cells. `skip_part_run` is the pushdown
    /// hook: it sees the part and the run index and returns whether the run
    /// may be left UNdecoded (the node's staged cells are still merged in).
    pub fn next_run(
        &mut self,
        mut skip_part_run: impl FnMut(&Part, usize) -> bool,
    ) -> Result<Option<(u32, RunCells)>, TxError> {
        let Some(node) = self.peek_node() else {
            return Ok(None);
        };
        let mut cells: RunCells = Vec::new();
        if let Some((_, part)) = self.part
            && self.run_idx < part.run_count()
            && part.run_node(self.run_idx).0 == node
        {
            if !skip_part_run(part, self.run_idx) {
                for cell in part.run_cells(self.run_idx)? {
                    let Some(value) = cell.value else {
                        continue;
                    };
                    let value = match self.spec.elem.as_ref() {
                        Some(elem) => crate::kernel::retype(elem, value)?,
                        None => value,
                    };
                    cells.push((cell.k.0, cell.lsn.0, value));
                }
            }
            self.run_idx += 1;
        }
        if let Some((staged_node, staged)) = self.staged_current
            && staged_node == node
        {
            // Both runs in `k` order, merged in one pass; a staged cell wins
            // at an equal `k` — it is the newer write (ED-43: this was a
            // linear search per staged cell, quadratic in a node's cells).
            cells.sort_by_key(|(k, _, _)| *k);
            let staged_cells: RunCells = staged
                .iter()
                .map(|(k, (lsn, value))| (*k, *lsn, value.clone()))
                .collect();
            cells = merge_by_k(cells, staged_cells);
            self.staged_current = None;
            self.staged_from = key_after(node, self.spec.attr.0);
            self.park_staged();
        }
        Ok(Some((node, cells)))
    }

    /// The stream's state — keep it, and the next fetch continues here.
    pub fn position(&self) -> StreamPosition {
        StreamPosition {
            part: self.part.map(|(id, _)| id),
            run_idx: self.run_idx,
            staged_from: self.staged_from,
        }
    }
}

/// Merge two `k`-ordered runs of one node: at an equal `k` the SECOND — the
/// staged, newer — cell wins. Linear in the cells.
fn merge_by_k(part: RunCells, staged: RunCells) -> RunCells {
    use std::cmp::Ordering;
    let mut merged = Vec::with_capacity(part.len() + staged.len());
    let mut part = part.into_iter().peekable();
    let mut staged = staged.into_iter().peekable();
    loop {
        let order = match (part.peek().map(|c| c.0), staged.peek().map(|c| c.0)) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.cmp(&b),
        };
        match order {
            Ordering::Less => {
                if let Some(cell) = part.next() {
                    merged.push(cell);
                }
            }
            Ordering::Equal => {
                part.next();
                if let Some(cell) = staged.next() {
                    merged.push(cell);
                }
            }
            Ordering::Greater => {
                if let Some(cell) = staged.next() {
                    merged.push(cell);
                }
            }
        }
    }
    merged
}
