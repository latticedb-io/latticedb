//! The authoritative in-memory state of one database and the single mutation
//! primitive that live execution and journal replay share.
//!
//! Law of the assembly (T-313): a command is PLANNED read-only against the
//! current state into journal records; the records are then journaled and
//! APPLIED. Replay applies the same records through the same [`EngineState::apply`],
//! so "live = replay(journal)" holds by construction (ARCHITECTURE §5.1, §5.3).
//!
//! - `plan` validates: R2 containment, R3 acyclicity, R6 schema conformance and
//!   state locks, R7 monotonicity, R12 append-only axis, action dispatch checks.
//!   It never mutates; ids of vertices it will create are PEEKED so the record
//!   is complete before it is journaled.
//! - `apply` mutates. It trusts the journal: any error here is an invariant
//!   failure after the sequencing point ([`TxError::Invariant`]).
//! - Derived views (the declared IndexDefs, [`crate::index`]) follow the same
//!   law: every mutation marks the node it touched, `end_unit` refreshes
//!   exactly those, so replay rebuilds them identically.

use crate::command::{Command, Reply};
use crate::error::HINT_LIMIT;
use crate::error::{KernelError, TxError, codes, invariant};
use crate::index::IndexStore;
use crate::records::{Author, Record, RecordData};
use lattice_core::arrays::GraphArrays;
use lattice_core::ids::{AttrId, EdgeId, GraphId, KeyIndex, Lsn, NodeId, NodeIdSpace};
use lattice_core::value::Value;
use lattice_engine::algebra::{GuardParams, validate_guard_params};
use lattice_engine::blockers::Blocker;
use lattice_engine::dispatch::{DispatchError, EngineFact, kinds};
use lattice_engine::propagation::{Derivation, Propagator};
use lattice_schema::catalog::Catalog;
use lattice_schema::compile::compile_with_lineage;
use lattice_schema::entities::{
    ActorClass, AttrType, AttributeDef, ElemType, Monotonicity, SetKind,
};
use lattice_schema::key::Key;
use lattice_schema::txn::{OpResult, R13Violation, SchemaOp, SchemaState};
use lattice_validate::{RequiredScope, Validators};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The acting principal. Library mode uses [`Subject::trusted`] (the host
/// process holds every scope, ARCHITECTURE §10). The subject rides into
/// ACTION records as the journal author; scope ENFORCEMENT against catalog
/// grants is R11 (T-318).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub id: String,
    /// The session's scope CEILING (SPEC-02 §4) — the most it may ever hold.
    pub scopes: Vec<RequiredScope>,
    /// A grant-checked subject (every wire session) is checked against the
    /// catalog's grants; the trusted one (the library-mode host) is not
    /// (SPEC-02 §12.18).
    pub grant_checked: bool,
}

impl Subject {
    /// Every scope, never checked — the trusted host-process subject.
    pub fn trusted(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            scopes: vec![
                RequiredScope::ReadSubtree,
                RequiredScope::WriteStructure,
                RequiredScope::WriteAttribute,
                RequiredScope::InvokeAction,
                RequiredScope::Administer,
            ],
            grant_checked: false,
        }
    }

    /// A wire session: every command is checked against the catalog's grants
    /// within `ceiling`.
    pub fn scoped(id: impl Into<String>, ceiling: Vec<RequiredScope>) -> Self {
        Self {
            id: id.into(),
            scopes: ceiling,
            grant_checked: true,
        }
    }

    pub fn holds(&self, scope: RequiredScope) -> bool {
        self.scopes.contains(&scope)
    }
}

/// Watch event kinds (SPEC-02 §9 closed set; values = wire bit positions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    State = 0,
    Attr = 1,
    Struct = 2,
    Action = 3,
    Enabled = 4,
}

/// What moved a node's state — `state_changed`'s cause (SPEC-04 §6; SPEC-02
/// §12.34).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// An ACTION record a subject's actor invoked.
    Action,
    /// An ACTION record the timer authored: a deadline fired.
    Timer,
    /// A GUARD fired its τ on the node.
    Guard,
    /// A MIRROR copied its source's state to the node.
    Mirror,
    /// An action's effect moved the node: a spawn's initial state, a
    /// cancelled sibling.
    Effect,
}

impl Cause {
    pub fn name(self) -> &'static str {
        match self {
            Self::Action => "action",
            Self::Timer => "timer",
            Self::Guard => "guard",
            Self::Mirror => "mirror",
            Self::Effect => "effect",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "action" => Some(Self::Action),
            "timer" => Some(Self::Timer),
            "guard" => Some(Self::Guard),
            "mirror" => Some(Self::Mirror),
            "effect" => Some(Self::Effect),
            _ => None,
        }
    }
}

/// What a `Struct` event says happened (SPEC-02 §12.34).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructKind {
    NodeAdded,
    NodeRemoved,
    EdgeLinked,
    EdgeUnlinked,
}

impl StructKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::NodeAdded => "node_added",
            Self::NodeRemoved => "node_removed",
            Self::EdgeLinked => "edge_linked",
            Self::EdgeUnlinked => "edge_unlinked",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "node_added" => Some(Self::NodeAdded),
            "node_removed" => Some(Self::NodeRemoved),
            "edge_linked" => Some(Self::EdgeLinked),
            "edge_unlinked" => Some(Self::EdgeUnlinked),
            _ => None,
        }
    }
}

/// The references an event carries — pinned where the event is emitted
/// (SPEC-02 §12.34, DEC-34): what the emission point knows is carried, and
/// what it does not know is absent; a later lookup is never equivalent.
/// References, never values (SPEC-04 §9 (6)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct References {
    /// `state_changed`: the state the node left, and the one it entered.
    pub from: Option<Key>,
    pub to: Option<Key>,
    /// Who: the subject of the ACTION record (`by_subject`)…
    pub subject: Option<String>,
    /// …and the actor class it acted as.
    pub actor: Option<ActorClass>,
    /// `state_changed`: what moved the node. Absent for a node's initial
    /// state — that is its creation, which the unit's `node_added` says.
    pub cause: Option<Cause>,
    /// `attr_updated`: the attribute.
    pub attr: Option<Key>,
    /// The node's type key.
    pub node_type: Option<Key>,
    /// `node_added`/`node_removed`: the parent (absent for a root).
    pub parent: Option<NodeId>,
    /// A `Struct` event's sub-kind.
    pub what: Option<StructKind>,
    /// An edge event's other endpoint.
    pub other: Option<NodeId>,
    /// `action_disabled`: the requirement rules that did not hold, read at
    /// the flip.
    pub missing: Vec<Key>,
    /// `deadline_fired`: the transition that fired in the armed one's place.
    pub on_deadline: Option<Key>,
    /// `deadline_fired`: the transition that was armed — in whose place the
    /// timer fired (`transition` to SPEC-04's shape).
    pub armed: Option<Key>,
    /// A guard's firing: the siblings it cancelled.
    pub cancelled: Vec<NodeId>,
}

/// One mutation event of a committed unit, in journal order (P16: egress is
/// a projection of the journal from a single emission point).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    pub node: NodeId,
    /// Transition an `Action` event fired.
    pub transition: Option<Key>,
    /// `Enabled` events: did the transition become enabled (`true`) or
    /// disabled; `transition` names it.
    pub enabled: Option<bool>,
    /// What the event refers to, read where it was emitted.
    pub refs: References,
}

impl Event {
    fn state(node: NodeId, refs: References) -> Self {
        Self {
            kind: EventKind::State,
            node,
            transition: None,
            enabled: None,
            refs,
        }
    }

    /// A structure event: what happened to `node`, its type and parent, and
    /// for an edge the other endpoint.
    fn structured(
        node: NodeId,
        what: StructKind,
        node_type: Option<Key>,
        parent: Option<NodeId>,
        other: Option<NodeId>,
    ) -> Self {
        Self {
            kind: EventKind::Struct,
            node,
            transition: None,
            enabled: None,
            refs: References {
                node_type,
                parent,
                what: Some(what),
                other,
                ..Default::default()
            },
        }
    }
}

/// An authorization decision (SPEC-02 §12.18; SPEC-03 §9.12a).
pub enum Verdict {
    /// The subject is trusted: no decision is made, none is journaled.
    Trusted,
    /// Nothing to decide on — the command names nothing that exists; the
    /// validator refuses it and no unit is written.
    Unchecked,
    Allow(Record),
    Deny(KernelError, Record),
}

/// A validated command: the records it will journal and the reply it earns.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub records: Vec<Record>,
    pub reply: Reply,
}

/// How a planned deadline firing ended.
enum PlanTimer {
    /// The target moved away or lacks its requirements — dropped, as the
    /// engine always dropped it.
    Dropped,
    /// Anything else: a schema or model bug, surfaced loudly.
    Invariant(String),
}

/// Which key a cell write targets — the R12 rule differs per case.
enum CellK<'a> {
    /// `ATTR_SET`: k = 0 on a scalar / enum / record attribute.
    Scalar,
    /// `CELLS_APPEND`: explicit `k`, must sit above `after` (the axis max so far).
    Append { k: u64, after: Option<&'a u64> },
    /// `ROW_APPEND`: k is assigned at apply.
    Row,
}

/// Node context of a cell write. `node` is `None` for the initial attributes
/// of a vertex that is still being planned.
struct WriteCtx<'a> {
    node: Option<NodeId>,
    type_key: &'a Key,
    state_key: &'a Key,
}

/// The staging tail: cells written since the last checkpoint, by
/// `(node, attr id)` → `k → (lsn, value)`. Parts hold everything up to the
/// checkpoint; a column read is parts ⊕ staging (ARCHITECTURE §8 "staging").
pub type Staging = BTreeMap<(u32, u16), BTreeMap<u64, (u64, Value)>>;

/// The in-memory database: schema + engine (structure, cells, FSM, timers).
#[derive(Clone)]
pub struct EngineState {
    pub schema: SchemaState,
    prop: Propagator,
    /// Committed units applied so far — the explicit-txn conflict stamp.
    pub write_seq: u64,
    /// Cells written since the last checkpoint (cleared by the kernel's
    /// checkpoint once they live in parts).
    staging: Staging,
    pending: Vec<Event>,
    /// Enabled-action sets of the nodes a unit touches, taken before it
    /// applied; the post-quiesce diff yields `action_enabled` / `disabled`.
    /// The built-in enabled-action index (SPEC-01 §9): every live node's
    /// enabled transitions, kept between units — so a flip is announced
    /// against what the node really had before, whoever caused it: the node
    /// itself, a cell it reads, a lag that elapsed, or a child that moved
    /// (`children_state`).
    enabled_index: BTreeMap<NodeId, BTreeSet<Key>>,
    /// The nodes whose enabled set is re-derived at the end of the unit.
    regate: BTreeSet<NodeId>,
    /// Vertices the last applied ACTION creates, in order — the
    /// engine-authored `ADD_VERTEX` records that follow it must match exactly.
    engine_spawns: VecDeque<(Option<u32>, Key)>,
    /// Views of the declared IndexDefs — derived, rebuilt by the same
    /// mutation path that replay runs.
    indices: IndexStore,
    /// Nodes the unit so far changed (structure, state or cells); their index
    /// entries are re-derived when the unit ends.
    touched: BTreeSet<u32>,
    /// The propagation's work on the units applied so far (SPEC-02 §11:
    /// worklist depth): the deepest a quiesce began at, the depth the last
    /// one began at, and the steps taken in all. Live work only — a scratch
    /// cloned for a txn or a reader carries a copy nobody reads.
    work: Workload,
}

/// The propagation's work on the units a state applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Workload {
    pub depth_max: usize,
    pub depth_last: usize,
    pub steps: u64,
}

/// A subject's name is a key (SPEC-01 §2; SPEC-02 §12.48, DEC-48): a grant
/// to any other name is refused before anything is planned — no path can
/// make a right for a subject that cannot exist.
fn check_subject_name(subject: &str) -> Result<(), KernelError> {
    lattice_schema::key::Key::parse(subject)
        .map(|_| ())
        .map_err(|e| {
            KernelError::new(
                codes::INVALID_KEY,
                "a subject's name is a key (SPEC-01 §2): a lowercase letter, then \
                 lowercase letters, digits or `_`, up to 64 characters",
                format!("`{subject}` is not a key: {e}"),
            )
        })
}

impl EngineState {
    /// A fresh, empty database state over the given schema.
    pub fn fresh(schema: SchemaState) -> Result<Self, TxError> {
        Self::build(schema, GraphArrays::new(NodeIdSpace::new()))
    }

    /// State over a snapshot's structural arrays; cells are loaded after.
    pub fn restore(schema: SchemaState, arrays: GraphArrays) -> Result<Self, TxError> {
        Self::build(schema, arrays)
    }

    fn build(schema: SchemaState, arrays: GraphArrays) -> Result<Self, TxError> {
        let compiled = compile_with_lineage(&schema.catalog, Some(&schema.attr_id_lineage()))?;
        let type_codes = schema.node_type_codes();
        let machine = lattice_engine::dispatch::Machine::with_type_codes(
            arrays,
            compiled.clone(),
            &schema.catalog,
            &type_codes,
        );
        Ok(Self {
            prop: Propagator::new(machine, &compiled),
            schema,
            write_seq: 0,
            staging: Staging::new(),
            pending: Vec::new(),
            enabled_index: BTreeMap::new(),
            regate: BTreeSet::new(),
            engine_spawns: VecDeque::new(),
            work: Workload::default(),
            indices: IndexStore::default(),
            touched: BTreeSet::new(),
        })
    }

    pub fn catalog(&self) -> &Catalog {
        &self.schema.catalog
    }

    pub fn machine(&self) -> &lattice_engine::dispatch::Machine {
        &self.prop.machine
    }

    pub fn arrays(&self) -> &GraphArrays {
        &self.prop.machine.arrays
    }

    /// The staging tail (read-only view for column reads).
    pub fn staging(&self) -> &Staging {
        &self.staging
    }

    /// The views of the declared IndexDefs (SPEC-01 §12).
    pub fn indices(&self) -> &IndexStore {
        &self.indices
    }

    /// Rebuild every declared IndexDef view from the state. The kernel calls
    /// it at open, once the cells are loaded; every applied schema txn calls
    /// it too. It is also the explicit rebuild an operator can ask for.
    pub fn rebuild_indices(&mut self) -> Result<(), TxError> {
        self.indices
            .rebuild(&self.prop.machine, &self.schema.catalog)
    }

    /// The node's index entries are stale: re-derive them when the unit ends.
    fn touch(&mut self, node: NodeId) {
        self.touched.insert(node.0);
    }

    /// Checkpoint done: everything staged now lives in parts.
    pub fn clear_staging(&mut self) {
        self.staging.clear();
    }

    /// Events of the last committed unit, in journal order (drained by the
    /// kernel after each unit — the single emission point).
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.pending)
    }

    // -- planning ---------------------------------------------------------------

    /// Validate a command against the current state and produce the records
    /// it would journal. Read-only: a refused command changes nothing.
    /// The authorization decision for a command (SPEC-01 §19 DEC-16–18;
    /// SPEC-02 §12.18; `docs/ACCESS-CONTROL.md` §5.3–5.4). A trusted subject
    /// is never checked; a grant-checked one is, before anything is planned.
    /// The allow record rides with the command's records; a deny is the
    /// unit of its own that the kernel journals.
    pub fn authorize(&self, subject: &Subject, cmd: &Command) -> Verdict {
        use crate::authz::{Checked, Resource, check, record};
        use lattice_validate::RequiredScope as S;
        if !subject.grant_checked {
            return Verdict::Trusted;
        }
        let auth = crate::authz::Authorizer::new(self);
        // The scope an attribute's `write_scope` names (DEC-06) is a second
        // scope on the same node.
        let extra = |attr: &Key| -> Option<lattice_validate::RequiredScope> {
            self.schema
                .catalog
                .attributes
                .get(attr)
                .and_then(|def| crate::authz::write_scope_of(def.write_scope.as_deref()))
        };
        let cells = |checked: &mut Checked, node, attrs: &[Key]| -> Result<(), KernelError> {
            attrs
                .iter()
                .filter_map(extra)
                .try_for_each(|scope| check(&auth, subject, checked, scope, Resource::Node(node)))
        };
        let (checked, verdict): (Checked, Result<(), KernelError>) = match cmd {
            Command::CreateNode {
                graph,
                parent,
                attrs,
                ..
            } => {
                let mut checked = Checked::empty("CREATE_NODE");
                let where_ = match parent {
                    Some(p) => Resource::Node(*p),
                    None => Resource::Graph(graph.clone()),
                };
                let attrs_keys: Vec<Key> = attrs.iter().map(|(k, _)| k.clone()).collect();
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteStructure,
                    where_.clone(),
                )
                .and_then(|_| {
                    // A root has no node yet: the extra scope is asked
                    // on the graph it will live in.
                    attrs_keys.iter().filter_map(extra).try_for_each(|scope| {
                        check(&auth, subject, &mut checked, scope, where_.clone())
                    })
                });
                let v = if attrs.is_empty() {
                    v
                } else {
                    v.and_then(|_| check(&auth, subject, &mut checked, S::WriteAttribute, where_))
                };
                (checked, v)
            }
            Command::DeleteNode { node, .. } => {
                let mut checked = Checked::empty("DELETE_NODE");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteStructure,
                    Resource::Node(*node),
                );
                (checked, v)
            }
            Command::Link { src, dst, .. } => {
                let mut checked = Checked::empty("LINK");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteStructure,
                    Resource::Node(*src),
                )
                .and_then(|_| {
                    check(
                        &auth,
                        subject,
                        &mut checked,
                        S::WriteStructure,
                        Resource::Node(*dst),
                    )
                });
                (checked, v)
            }
            Command::Unlink { edge } => {
                // Both ends of the edge; an edge that is not there is the
                // validator's to say, and no unit is written.
                let Some((src, dst)) = u32::try_from(*edge)
                    .ok()
                    .map(lattice_core::ids::EdgeId)
                    .and_then(|eid| self.arrays().edge(eid))
                    .map(|r| (r.src, r.dst))
                else {
                    return Verdict::Unchecked;
                };
                let mut checked = Checked::empty("UNLINK");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteStructure,
                    Resource::Node(src),
                )
                .and_then(|_| {
                    check(
                        &auth,
                        subject,
                        &mut checked,
                        S::WriteStructure,
                        Resource::Node(dst),
                    )
                });
                (checked, v)
            }
            Command::AttrSet { node, attr, .. } => {
                let mut checked = Checked::empty("ATTR_SET");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteAttribute,
                    Resource::Node(*node),
                )
                .and_then(|_| cells(&mut checked, *node, std::slice::from_ref(attr)));
                (checked, v)
            }
            Command::CellsAppend { node, attr, .. } => {
                let mut checked = Checked::empty("CELLS_APPEND");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteAttribute,
                    Resource::Node(*node),
                )
                .and_then(|_| cells(&mut checked, *node, std::slice::from_ref(attr)));
                (checked, v)
            }
            Command::RowAppend { node, set, .. } => {
                let mut checked = Checked::empty("ROW_APPEND");
                let members: Vec<Key> = self
                    .schema
                    .catalog
                    .attr_sets
                    .get(set)
                    .map(|s| s.members.clone())
                    .unwrap_or_default();
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::WriteAttribute,
                    Resource::Node(*node),
                )
                .and_then(|_| cells(&mut checked, *node, &members));
                (checked, v)
            }
            Command::Action { node, .. } => {
                let mut checked = Checked::empty("ACTION");
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::InvokeAction,
                    Resource::Node(*node),
                );
                (checked, v)
            }
            Command::SchemaTxn { .. } | Command::Grant { .. } | Command::Revoke { .. } => {
                let mut checked = Checked::empty(match cmd {
                    Command::SchemaTxn { .. } => "SCHEMA_TXN",
                    Command::Grant { .. } => "GRANT",
                    _ => "REVOKE",
                });
                let v = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::Administer,
                    Resource::Database,
                );
                (checked, v)
            }
            Command::AdvanceTime { .. } => {
                // The Host moves journal time under its trusted subject,
                // which is never checked. A client's ADVANCE_TIME is an
                // operator's word (SPEC-02 §12.54, DEC-44): it asks for
                // `administer` at the database, as CHECKPOINT and REINDEX do.
                let mut checked = Checked::empty("ADVANCE_TIME");
                let verdict = check(
                    &auth,
                    subject,
                    &mut checked,
                    S::Administer,
                    Resource::Database,
                );
                (checked, verdict)
            }
        };
        match verdict {
            Ok(()) => Verdict::Allow(record(subject, true, &checked, None)),
            Err(err) => Verdict::Deny(
                err,
                record(subject, false, &checked, checked.scopes.last().copied()),
            ),
        }
    }

    pub fn plan(&self, cmd: &Command, subject: &Subject) -> Result<Planned, KernelError> {
        match cmd {
            Command::CreateNode {
                graph,
                node_type,
                parent,
                attrs,
            } => self.plan_create_node(graph, node_type, *parent, attrs),
            Command::DeleteNode { node, cascade } => self.plan_delete_node(*node, *cascade),
            Command::Link {
                src,
                dst,
                kind,
                aux,
                guard,
            } => self.plan_link(*src, *dst, *kind, *aux, guard.as_ref()),
            Command::Unlink { edge } => self.plan_unlink(*edge),
            Command::AttrSet { node, attr, value } => {
                let (type_key, state_key) = self.node_ctx(*node)?;
                self.check_cell(
                    &WriteCtx {
                        node: Some(*node),
                        type_key: &type_key,
                        state_key: &state_key,
                    },
                    attr,
                    CellK::Scalar,
                    value,
                )?;
                Ok(Planned {
                    records: vec![Record::new(RecordData::SetAttr {
                        node: node.0,
                        attr: attr.clone(),
                        value: value.clone(),
                    })],
                    reply: Reply::Attr { node: *node },
                })
            }
            Command::CellsAppend { node, attr, cells } => {
                if cells.is_empty() {
                    return Err(KernelError::new(
                        codes::INVALID_KEY,
                        "",
                        "CELLS_APPEND without cells",
                    ));
                }
                let (type_key, state_key) = self.node_ctx(*node)?;
                let ctx = WriteCtx {
                    node: Some(*node),
                    type_key: &type_key,
                    state_key: &state_key,
                };
                // The axis max so far: the first appended k must clear it.
                let current = self.machine().max_k(*node, attr);
                let mut after: Option<&u64> = current.as_ref();
                for (k, value) in cells {
                    self.check_cell(&ctx, attr, CellK::Append { k: *k, after }, value)?;
                    after = Some(k);
                }
                Ok(Planned {
                    records: vec![Record::new(RecordData::AppendCells {
                        node: node.0,
                        attr: attr.clone(),
                        cells: cells.clone(),
                    })],
                    reply: Reply::Attr { node: *node },
                })
            }
            Command::RowAppend { node, set, rows } => self.plan_row_append(*node, set, rows),
            Command::Action {
                node,
                transition,
                actor,
                payload,
            } => self.plan_action(*node, transition, *actor, payload.as_ref(), subject),
            Command::SchemaTxn { ops } => {
                self.check_defaults(ops)?;
                self.check_live_references(ops)?;
                let outcomes = self.schema.plan(ops);
                if let Some(bad) = outcomes.iter().find(|o| !o.accepted) {
                    return Err(schema_rejection(bad));
                }
                Ok(Planned {
                    records: vec![Record::new(RecordData::SchemaTxn { ops: ops.clone() })],
                    reply: Reply::Schema {
                        epoch: self.schema.catalog.schema_epoch + 1,
                    },
                })
            }
            Command::Grant { grant } => {
                check_subject_name(&grant.subject)?;
                if !self.schema.catalog.roles.contains_key(&grant.role) {
                    return Err(KernelError::new(
                        codes::NOT_FOUND,
                        KernelError::name_hint(
                            "role",
                            self.schema
                                .catalog
                                .roles
                                .keys()
                                .map(|k| k.as_str().to_string()),
                        ),
                        format!("role `{}` is not declared", grant.role),
                    ));
                }
                Ok(Planned {
                    records: vec![Record::new(RecordData::Grant {
                        grant: grant.clone(),
                    })],
                    reply: Reply::Ok,
                })
            }
            Command::Revoke {
                role,
                subject: grantee,
                target,
            } => {
                check_subject_name(grantee)?;
                let known = self
                    .schema
                    .catalog
                    .grants
                    .iter()
                    .any(|g| &g.role == role && &g.subject == grantee && &g.target == target);
                if !known {
                    return Err(KernelError::new(
                        codes::NOT_FOUND,
                        "",
                        format!("no grant of role `{role}` to subject `{grantee}` at this target"),
                    ));
                }
                Ok(Planned {
                    records: vec![Record::new(RecordData::Revoke {
                        role: role.clone(),
                        subject: grantee.clone(),
                        target: target.clone(),
                    })],
                    reply: Reply::Ok,
                })
            }
            Command::AdvanceTime { to_us } => self.plan_advance_time(*to_us),
        }
    }

    /// SPEC-03 §9.12: plan `ADVANCE_TIME {to_us}` and every deadline firing
    /// it causes — as ONE unit. The firings are planned on a scratch clone
    /// (the engine's timer path), journaled as timer-authored `ACTION`
    /// records right after the time record, and applied in that order; a
    /// deadline whose target moved away or lacks its requirements is
    /// dropped, as the engine always dropped it. Replay applies the same
    /// records and so reproduces `logical_us` and the wheel.
    fn plan_advance_time(&self, to_us: u64) -> Result<Planned, KernelError> {
        let now = self.machine().logical_us();
        if to_us <= now {
            return Err(KernelError::new(
                codes::NOT_MONOTONE,
                "journal time never goes backwards",
                format!("now {now} µs, asked {to_us} µs"),
            ));
        }
        let mut scratch = self.clone();
        let dues = scratch.prop.machine.advance_journal_time(to_us);
        let mut records = vec![Record::new(RecordData::AdvanceTime { to_us })];
        let mut fired = Vec::new();
        for due in dues {
            // `DEL_VERTEX` cancels a node's timers; a timer on a dead node is
            // a model bug, surfaced loudly — never fired, never skipped.
            if !scratch.arrays().is_alive(due.node) {
                return Err(KernelError::new(
                    codes::INTERNAL,
                    "",
                    format!("a timer is due on node {}, which is deleted", due.node.0),
                ));
            }
            let lattice_engine::timer::TimerKind::Deadline { on_deadline } = due.kind else {
                // A lag marker only elapsed: the guards pointing at the node
                // are re-evaluated when the unit is applied (`mark_lag`).
                continue;
            };
            let first = scratch.prop.machine.peek_next_node_id().0;
            let graph = scratch.arrays().graph_of(due.node).0;
            match scratch.fire_timer(due.node, &on_deadline) {
                Ok((from, to, spawned)) => {
                    // Whatever the engine did on the scratch is journaled:
                    // the motion, then its spawns as engine-authored
                    // vertices (DEC-11). A spawn this node cannot host is a
                    // modelling bug the schema could not see (a transition
                    // shared by several types): the time unit is refused,
                    // naming it — never a poison.
                    if !spawned.is_empty() {
                        let type_key = scratch.type_key_of(due.node)?;
                        for instance_of in &spawned {
                            let parent_type =
                                &self.schema.catalog.node_types[instance_of].parent_type;
                            Self::containment(instance_of, parent_type.as_ref(), &type_key)?;
                        }
                    }
                    // The record says what happened and why (SPEC-03 §9.15):
                    // the transition that fired, and the armed one in whose
                    // place — known here, to the planner, and nowhere else
                    // once the record applies.
                    records.push(Record::new(RecordData::Action {
                        node: due.node.0,
                        transition: on_deadline.clone(),
                        actor: ActorClass::Timer,
                        subject: String::from("timer"),
                        payload: None,
                        from,
                        to,
                        armed: Some(due.transition.clone()),
                    }));
                    for (offset, instance_of) in spawned.iter().enumerate() {
                        records.push(Record::new(RecordData::AddVertex {
                            node: first + offset as u32,
                            parent: Some(due.node.0),
                            graph,
                            node_type: instance_of.clone(),
                            authored: Author::Engine,
                        }));
                    }
                    fired.push((due.node, on_deadline));
                }
                Err(PlanTimer::Dropped) => {}
                Err(PlanTimer::Invariant(reason)) => {
                    return Err(KernelError::new(codes::INTERNAL, "", reason));
                }
            }
        }
        Ok(Planned {
            records,
            reply: Reply::Advanced { to_us, fired },
        })
    }

    /// Fire a timer-authored transition on the scratch and report what it
    /// did — the engine's own derived path (state motion; BACKLOG SQ-60 for
    /// effects); a deadline whose target moved away or lacks its
    /// requirements is `Dropped`, everything else is an invariant.
    fn fire_timer(
        &mut self,
        node: NodeId,
        transition: &Key,
    ) -> Result<(Key, Key, Vec<Key>), PlanTimer> {
        match self.prop.machine.apply_journaled(
            node,
            transition,
            ActorClass::Timer,
            String::from("timer"),
            None,
        ) {
            Ok(outcome) => {
                let spawned = outcome
                    .engine_facts
                    .iter()
                    .filter_map(|f| match f {
                        EngineFact::AddVertex { node_type, .. } => Some(node_type.clone()),
                        _ => None,
                    })
                    .collect();
                Ok((outcome.from, outcome.to, spawned))
            }
            Err(DispatchError::StateMismatch { .. })
            | Err(DispatchError::RequirementsUnmet { .. }) => Err(PlanTimer::Dropped),
            Err(e) => Err(PlanTimer::Invariant(format!(
                "timer-fired `{transition}` on node {node} failed to plan: {e}"
            ))),
        }
    }

    fn plan_create_node(
        &self,
        graph: &Key,
        node_type: &Key,
        parent: Option<NodeId>,
        attrs: &[(Key, Value)],
    ) -> Result<Planned, KernelError> {
        let graphs = self.schema.graph_ids();
        let Some(&graph_id) = graphs.get(graph) else {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint("graph", graphs.keys().map(|k| k.as_str().to_string())),
                format!("graph `{graph}` is not declared"),
            ));
        };
        let Some(nt) = self.schema.catalog.node_types.get(node_type).cloned() else {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint(
                    "type",
                    self.schema
                        .catalog
                        .node_types
                        .keys()
                        .map(|k| k.as_str().to_string()),
                ),
                format!("node type `{node_type}` is not declared"),
            ));
        };
        // Deprecation stops NEW use and touches nothing existing
        // (SPEC-01 §16: tightening binds future writes only; drain first).
        if self.schema.deprecations.node_types.contains(node_type) {
            return Err(KernelError::new(
                codes::SCHEMA,
                KernelError::name_hint(
                    "type",
                    self.schema
                        .catalog
                        .node_types
                        .keys()
                        .filter(|k| !self.schema.deprecations.node_types.contains(*k))
                        .map(|k| k.as_str().to_string()),
                ),
                format!(
                    "node type `{node_type}` is deprecated — no new nodes of it; the nodes that exist are untouched"
                ),
            ));
        }
        if let Some(p) = parent {
            // Existence before indexing (ED-96): `graph_of(p)` indexes `arrays`
            // directly, so an out-of-range or deleted parent must fail
            // `NOT_FOUND` first.
            let parent_type = self.type_key_of(p)?;
            // Composition stays inside a graph (SPEC-01 §15): a child belongs
            // to its parent's graph, whatever graph the command names.
            let parent_graph = self.arrays().graph_of(p).0;
            if parent_graph != graph_id {
                let parent_graph_key = self
                    .schema
                    .graph_ids()
                    .iter()
                    .find(|(_, id)| **id == parent_graph)
                    .map(|(k, _)| k.as_str().to_string())
                    .unwrap_or_default();
                return Err(KernelError::new(
                    codes::CONTAINMENT,
                    format!("a child belongs to its parent's graph `{parent_graph_key}`"),
                    format!(
                        "`{node_type}` created under a node of graph `{parent_graph_key}` with graph `{graph}` named"
                    ),
                ));
            }
            Self::containment(node_type, nt.parent_type.as_ref(), &parent_type)?;
        } else if let Some(required) = nt.parent_type.as_ref() {
            return Err(KernelError::new(
                codes::CONTAINMENT,
                format!("type `{node_type}` requires a parent of type `{required}`"),
                format!("`{node_type}` created without a parent"),
            ));
        }
        let initial = self.initial_state_key(node_type)?;
        let id = self.machine().peek_next_node_id();
        let mut records = vec![Record::new(RecordData::AddVertex {
            node: id.0,
            parent: parent.map(|p| p.0),
            graph: graph_id,
            node_type: node_type.clone(),
            authored: Author::User,
        })];
        for (attr, value) in attrs {
            self.check_cell(
                &WriteCtx {
                    node: None,
                    type_key: node_type,
                    state_key: &initial,
                },
                attr,
                CellK::Scalar,
                value,
            )?;
            records.push(Record::new(RecordData::SetAttr {
                node: id.0,
                attr: attr.clone(),
                value: value.clone(),
            }));
        }
        Ok(Planned {
            records,
            reply: Reply::Created(id),
        })
    }

    /// Hint law: an unknown name lists the alternatives; CONTAINMENT names
    /// the expected parent type.
    fn containment(
        child_type: &Key,
        declared: Option<&Key>,
        actual: &Key,
    ) -> Result<(), KernelError> {
        Validators::r2_containment(child_type, declared, actual).map_err(|v| {
            let hint = match declared {
                Some(d) => format!("type `{child_type}` requires parent type `{d}`"),
                None => format!("type `{child_type}` is a root type — create it without a parent"),
            };
            KernelError::new(codes::CONTAINMENT, hint, v.reason)
        })
    }

    fn plan_delete_node(&self, node: NodeId, cascade: bool) -> Result<Planned, KernelError> {
        self.type_key_of(node)?;
        let subtree = self.subtree_of(node);
        if !cascade {
            let (children, edges) = self.dependents_of(node);
            if children > 0 || edges > 0 {
                return Err(KernelError::new(
                    codes::HAS_DEPENDENTS,
                    format!(
                        "{children} children, {edges} dependency edges — use cascade or drain first"
                    ),
                    format!("node {node} has dependents"),
                ));
            }
        }
        // node_ref integrity (SPEC-01 §3): a reference from OUTSIDE the
        // subtree keeps the delete refused even with cascade.
        let targets: BTreeSet<NodeId> = subtree.iter().copied().collect();
        if let Some(holder) = self.machine().node_ref_holder(&targets) {
            return Err(KernelError::new(
                codes::HAS_DEPENDENTS,
                format!(
                    "node {holder} holds a node_ref into the subtree — clear the reference first"
                ),
                format!("node {node} is referenced"),
            ));
        }
        let mut records = Vec::new();
        if cascade {
            let mut edges = BTreeSet::new();
            for n in &subtree {
                for eid in self
                    .arrays()
                    .dep_out_ids(*n)
                    .iter()
                    .chain(self.arrays().dep_in_ids(*n))
                {
                    edges.insert(*eid);
                }
            }
            records.extend(edges.into_iter().map(|eid| {
                Record::new(RecordData::DelEdge {
                    edge: u64::from(eid.0),
                })
            }));
        }
        // Children before parents (reversed pre-order).
        records.extend(
            subtree
                .iter()
                .rev()
                .map(|n| Record::new(RecordData::DelVertex { node: n.0 })),
        );
        Ok(Planned {
            records,
            reply: Reply::Ok,
        })
    }

    fn plan_link(
        &self,
        src: NodeId,
        dst: NodeId,
        kind: u8,
        aux: u32,
        guard: Option<&GuardParams>,
    ) -> Result<Planned, KernelError> {
        let src_type = self.type_key_of(src)?;
        let dst_type = self.type_key_of(dst)?;
        if src == dst {
            return Err(KernelError::new(
                codes::INVALID_KIND_PARAMS,
                "",
                format!("self-loop {src}→{src} is not a dependency edge"),
            ));
        }
        if !(1..=8).contains(&kind) {
            return Err(KernelError::new(
                codes::INVALID_KIND_PARAMS,
                "known kinds: AND=1, OR=2, KOFN=3, GUARD=4, INHIBIT=5, XOR=6, MIRROR=7, WEIGHTED=8",
                format!("edge kind {kind} is not in the registry"),
            ));
        }
        // R3: the dependency DAG is acyclic per Database (global, cross-graph).
        let dep_out = |n: NodeId| -> Vec<NodeId> {
            self.arrays()
                .dep_out_ids(n)
                .iter()
                .filter_map(|e| self.arrays().edge(*e))
                .filter(|r| r.alive)
                .map(|r| r.dst)
                .collect()
        };
        if Validators::r3_acyclicity(self.arrays(), &dep_out, src, dst).is_err() {
            // SGT-15.3: the hint walks the offending path dst → … → src.
            let mut path = self.path(dst, src).unwrap_or_else(|| vec![dst]);
            if path.last() != Some(&src) {
                path.push(src);
            }
            let path: Vec<String> = path.iter().map(|n| n.to_string()).collect();
            return Err(KernelError::new(
                codes::CYCLE,
                format!("offending path: {}", path.join(" → ")),
                format!("edge {src}→{dst} closes a dependency cycle"),
            ));
        }
        let (aux, guard) = match (kind, guard) {
            (kinds::GUARD, Some(guard)) => {
                let catalog = &self.schema.catalog;
                let src_model = &self.schema.catalog.node_types[&src_type].state_model;
                let dst_model = &self.schema.catalog.node_types[&dst_type].state_model;
                let sigma_states: BTreeMap<Key, ()> = catalog.state_models[src_model]
                    .states
                    .iter()
                    .map(|s| (s.key.clone(), ()))
                    .collect();
                // Derived motion only fires engine-armed (empty-actor) transitions.
                let tau_transitions: BTreeMap<Key, ()> = catalog
                    .transitions
                    .values()
                    .filter(|t| &t.model == dst_model && t.actors.is_empty())
                    .map(|t| (t.key.clone(), ()))
                    .collect();
                let rules: BTreeMap<Key, ()> =
                    catalog.rules.keys().map(|k| (k.clone(), ())).collect();
                validate_guard_params(
                    &guard.sigma,
                    &guard.tau,
                    &guard.predicate,
                    &sigma_states,
                    &tau_transitions,
                    &rules,
                )
                .map_err(|e| {
                        KernelError::new(
                            codes::SCHEMA,
                            format!(
                                "sigma must be a state of `{src_model}` ({}); tau must be an engine-armed transition of `{dst_model}` ({})",
                                sigma_states.keys().map(|k| k.as_str().to_string()).collect::<Vec<_>>().join(", "),
                                tau_transitions.keys().map(|k| k.as_str().to_string()).collect::<Vec<_>>().join(", ")
                            ),
                            e.to_string(),
                        )
                    })?;
                // ED-17 under DEC-11: the guard fires τ WITH its effects, and a
                // spawn the target can never host could not land. The target's
                // type does not change, so the link is the place to say so.
                for effect in &catalog.transitions[&guard.tau].effects {
                    if let lattice_schema::entities::Effect::Spawn { instance_of } = effect {
                        let parent_type = &catalog.node_types[instance_of].parent_type;
                        Self::containment(instance_of, parent_type.as_ref(), &dst_type)?;
                    }
                }
                (self.machine().peek_next_guard_aux(), Some(guard.clone()))
            }
            (kinds::GUARD, None) => {
                return Err(KernelError::new(
                    codes::INVALID_KIND_PARAMS,
                    "GUARD edges carry (sigma, tau)",
                    "GUARD edge without params",
                ));
            }
            (_, Some(_)) => {
                return Err(KernelError::new(
                    codes::INVALID_KIND_PARAMS,
                    "only GUARD edges carry (sigma, tau)",
                    format!("guard params given for edge kind {kind}"),
                ));
            }
            (_, None) => (aux, None),
        };
        let edge = self.arrays().edge_slots() as u64;
        Ok(Planned {
            records: vec![Record::new(RecordData::AddEdge {
                edge,
                src: src.0,
                dst: dst.0,
                kind,
                aux,
                guard,
            })],
            reply: Reply::Edge(edge),
        })
    }

    fn plan_unlink(&self, edge: u64) -> Result<Planned, KernelError> {
        let eid = EdgeId(u32::try_from(edge).map_err(|_| {
            KernelError::new(codes::NOT_FOUND, "", format!("edge {edge} is not live"))
        })?);
        match self.arrays().edge(eid) {
            Some(rec) if rec.alive => {}
            _ => {
                return Err(KernelError::new(
                    codes::NOT_FOUND,
                    "",
                    format!("edge {edge} is not live"),
                ));
            }
        }
        Ok(Planned {
            records: vec![Record::new(RecordData::DelEdge { edge })],
            reply: Reply::Ok,
        })
    }

    fn plan_row_append(
        &self,
        node: NodeId,
        set: &Key,
        rows: &[crate::records::Row],
    ) -> Result<Planned, KernelError> {
        let catalog = &self.schema.catalog;
        let Some(attr_set) = catalog.attr_sets.get(set) else {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint(
                    "attribute set",
                    catalog.attr_sets.keys().map(|k| k.as_str().to_string()),
                ),
                format!("attribute set `{set}` is not declared"),
            ));
        };
        if attr_set.kind != SetKind::TableSet {
            return Err(KernelError::new(
                codes::SCHEMA,
                "ROW_APPEND targets table_sets only (SPEC-01 §7)",
                format!("`{set}` is a scalar_set"),
            ));
        }
        if rows.is_empty() {
            return Err(KernelError::new(
                codes::INVALID_KEY,
                "",
                "ROW_APPEND without rows",
            ));
        }
        let (type_key, state_key) = self.node_ctx(node)?;
        let ctx = WriteCtx {
            node: Some(node),
            type_key: &type_key,
            state_key: &state_key,
        };
        for row in rows {
            let mut seen = BTreeSet::new();
            for (attr, value) in &row.cells {
                if !attr_set.members.contains(attr) {
                    return Err(KernelError::new(
                        codes::SCHEMA,
                        format!(
                            "members of `{set}`: {}",
                            attr_set
                                .members
                                .iter()
                                .map(|k| k.as_str().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        format!("attribute `{attr}` is not a member of set `{set}`"),
                    ));
                }
                if !seen.insert(attr) {
                    return Err(KernelError::new(
                        codes::INVALID_KEY,
                        "",
                        format!("attribute `{attr}` written twice in one row"),
                    ));
                }
                self.check_cell(&ctx, attr, CellK::Row, value)?;
            }
        }
        let ks = self.row_ks(node, rows)?;
        Ok(Planned {
            records: vec![Record::new(RecordData::RowAppend {
                node: node.0,
                set: set.clone(),
                rows: rows.to_vec(),
            })],
            reply: Reply::Rows {
                node,
                first_k: ks[0],
                count: u32::try_from(rows.len()).map_err(|_| {
                    KernelError::new(codes::LIMIT_EXCEEDED, "", "too many rows in one batch")
                })?,
            },
        })
    }

    fn plan_action(
        &self,
        node: NodeId,
        transition: &Key,
        actor: ActorClass,
        payload: Option<&Value>,
        subject: &Subject,
    ) -> Result<Planned, KernelError> {
        if !matches!(actor, ActorClass::Human | ActorClass::Agent) {
            return Err(KernelError::new(
                codes::INVALID_KEY,
                "actor_hint must be human or agent",
                "system/timer/guard actors are engine-internal",
            ));
        }
        self.type_key_of(node)?;
        // DEC-06: an action payload must conform to its transition's
        // `payload_type`. An absent payload is allowed; a wrong one is not.
        if let (Some(declared), Some(value)) = (
            self.schema
                .catalog
                .transitions
                .get(transition)
                .and_then(|t| t.payload_type.clone()),
            payload,
        ) {
            let as_record = AttributeDef {
                key: declared.clone(),
                attr_type: AttrType::Record(declared.clone()),
                required: false,
                default: None,
                codec_override: None,
                monotonicity: Monotonicity::None,
                write_scope: None,
            };
            if let Err(v) = Validators::r6_attr_type(
                &as_record,
                value,
                &self.schema.catalog.enums,
                &self.schema.catalog.records,
            ) {
                let fields: Vec<String> = self
                    .schema
                    .catalog
                    .records
                    .get(&declared)
                    .map(|r| r.fields.iter().map(|(f, t)| format!("{f}:{t:?}")).collect())
                    .unwrap_or_default();
                return Err(KernelError::new(
                    codes::SCHEMA,
                    format!(
                        "transition `{transition}` takes a payload of record `{declared}` — fields: {}",
                        fields.join(", ")
                    ),
                    format!("the payload does not conform: {}", v.reason),
                ));
            }
        }
        // A deprecated state takes no new occupants; leaving it stays legal —
        // that IS the drain (SPEC-01 §16). A schema matter, asked before the
        // node's own requirements.
        if let Some(transition_def) = self.schema.catalog.transitions.get(transition)
            && self
                .schema
                .deprecations
                .states
                .contains(&(transition_def.model.clone(), transition_def.to.clone()))
        {
            return Err(KernelError::new(
                codes::SCHEMA,
                hint_list(
                    &format!("states of model `{}` still in use", transition_def.model),
                    self.schema.catalog.state_models[&transition_def.model]
                        .states
                        .iter()
                        .map(|state| state.key.clone())
                        .filter(|state| {
                            !self
                                .schema
                                .deprecations
                                .states
                                .contains(&(transition_def.model.clone(), state.clone()))
                        })
                        .map(|state| state.as_str().to_string()),
                ),
                format!(
                    "state `{}` of model `{}` is deprecated — no transition enters it; nodes already there may leave",
                    transition_def.to, transition_def.model
                ),
            ));
        }
        let check = self
            .machine()
            .check_action(node, transition, actor, payload)
            .map_err(|e| self.dispatch_err(e))?;
        // DEC-06: `required` means "has a value before the node leaves its
        // initial state" — asked on the transition out, never on creation.
        let type_key = self.type_key_of(node)?;
        let model = self.schema.catalog.node_types[&type_key]
            .state_model
            .clone();
        if self.schema.catalog.state_models[&model].initial == check.from {
            let compiled = self.machine().compiled_ref();
            let held: Vec<lattice_core::ids::AttrId> = self
                .machine()
                .cells()
                .filter(|((n, _, _), _)| *n == node)
                .map(|((_, attr, _), _)| attr)
                .collect();
            let mut missing: Vec<String> = Vec::new();
            for (key, def) in &self.schema.catalog.attributes {
                let Some(id) = compiled.attr_ids.get(key) else {
                    continue;
                };
                let effective = compiled
                    .effective_attrs
                    .get(&type_key)
                    .is_some_and(|mask| mask.test(usize::from(id.0)));
                if def.required && effective && !held.contains(id) {
                    missing.push(key.as_str().to_string());
                }
            }
            if !missing.is_empty() {
                missing.sort();
                return Err(KernelError::new(
                    codes::REQUIREMENTS_UNMET,
                    format!(
                        "required attributes without a value: {}",
                        missing.join(", ")
                    ),
                    format!(
                        "node {node} may not leave `{}` of model `{model}` before they have one",
                        check.from
                    ),
                ));
            }
        }
        // ED-17: containment is enforced at node creation (SPEC-01 §11) —
        // for a spawned child too: it hangs under a node of its type's
        // parent type. The compiler refuses a transition no type of its model
        // can host; this covers a transition shared by several types.
        for (instance_of, _) in &check.spawns {
            let spawned = &self.schema.catalog.node_types[instance_of];
            Self::containment(instance_of, spawned.parent_type.as_ref(), &type_key)?;
        }
        let graph = self.arrays().graph_of(node).0;
        let first = self.machine().peek_next_node_id().0;
        let spawned: Vec<NodeId> = (0..check.spawns.len())
            .map(|i| NodeId(first + i as u32))
            .collect();
        let mut records = Vec::with_capacity(1 + check.spawns.len());
        records.push(Record::new(RecordData::Action {
            node: node.0,
            transition: transition.clone(),
            actor,
            subject: subject.id.clone(),
            payload: payload.cloned(),
            from: check.from.clone(),
            to: check.to.clone(),
            armed: None,
        }));
        for (i, (instance_of, _)) in check.spawns.iter().enumerate() {
            records.push(Record::new(RecordData::AddVertex {
                node: first + i as u32,
                parent: Some(node.0),
                graph,
                node_type: instance_of.clone(),
                authored: Author::Engine,
            }));
        }
        Ok(Planned {
            records,
            reply: Reply::Action {
                node,
                from: check.from.clone(),
                to: check.to.clone(),
                spawned,
                cancelled: check
                    .cancels
                    .iter()
                    .map(|(s, reason, _)| (*s, reason.clone()))
                    .collect(),
            },
        })
    }

    /// Engine dispatch error → wire code (SPEC-02 §7 registry).
    fn dispatch_err(&self, e: DispatchError) -> KernelError {
        use DispatchError::*;
        match &e {
            UnknownNode { node } => KernelError::new(
                codes::NOT_FOUND,
                "",
                format!("node {} does not exist", node.0),
            ),
            UnknownTransition { key } => KernelError::new(
                codes::NOT_FOUND,
                KernelError::name_hint(
                    "transition",
                    self.schema
                        .catalog
                        .transitions
                        .keys()
                        .map(|k| k.as_str().to_string()),
                ),
                format!("transition `{key}` is not declared"),
            ),
            UnknownNodeType { key } => KernelError::new(
                codes::NOT_FOUND,
                "",
                format!("node type `{key}` is not declared"),
            ),
            UnknownRule { key } => KernelError::new(
                codes::NOT_FOUND,
                "",
                format!("rule `{key}` is not declared"),
            ),
            StateMismatch {
                expected_from,
                actual,
            } => KernelError::new(
                codes::ORDER_CONFLICT,
                "",
                format!("transition fires from `{expected_from}`, node is in `{actual}`"),
            ),
            NotInvokable { transition, actor } => KernelError::new(
                codes::FORBIDDEN,
                "",
                format!("transition `{transition}` is not invokable by actor {actor:?}"),
            ),
            Terminal { state } => KernelError::new(
                codes::TERMINAL,
                "terminal states are absorbing — create a re-run instance",
                format!("node is in terminal state `{state}`"),
            ),
            RequirementsUnmet { failing } => KernelError::new(
                codes::REQUIREMENTS_UNMET,
                format!(
                    "failing rules: {}",
                    failing
                        .iter()
                        .map(|k| k.as_str().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                "action requirements unmet",
            ),
            NotABranch { node, selected } => KernelError::new(
                codes::INVALID_KIND_PARAMS,
                "",
                format!("node {selected} is not an XOR branch of decision node {node}"),
            ),
            MissingBranchSelection => KernelError::new(
                codes::INVALID_KEY,
                "select_branch takes the selected branch as a NodeRef payload",
                "select_branch without a branch selection",
            ),
            LagNotElapsed { transition, lag_ms } => KernelError::new(
                codes::ORDER_CONFLICT,
                "",
                format!("transition `{transition}` lag {lag_ms} ms not elapsed since state entry"),
            ),
            Engine(e) => KernelError::new(codes::INTERNAL, "", e.to_string()),
        }
    }

    // -- shared validation -----------------------------------------------------

    /// Type + state keys of a live node.
    fn node_ctx(&self, node: NodeId) -> Result<(Key, Key), KernelError> {
        let type_key = self.type_key_of(node)?;
        let state_key = self
            .machine()
            .state_key_of(node)
            .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;
        Ok((type_key, state_key))
    }

    fn type_key_of(&self, node: NodeId) -> Result<Key, KernelError> {
        let arrays = self.arrays();
        if !arrays.is_alive(node) {
            return Err(KernelError::new(
                codes::NOT_FOUND,
                "node must exist",
                format!("node {node} not found"),
            ));
        }
        let code = arrays.type_of(node);
        self.machine().node_type_key(code).cloned().ok_or_else(|| {
            KernelError::new(
                codes::INTERNAL,
                "",
                format!("node {node} carries unknown type code {code}"),
            )
        })
    }

    fn initial_state_key(&self, type_key: &Key) -> Result<Key, KernelError> {
        let catalog = &self.schema.catalog;
        let model_key = &catalog.node_types[type_key].state_model;
        Ok(catalog.state_models[model_key].initial.clone())
    }

    /// The deprecated enum value a written value holds — at the top level or
    /// in a present record field — as `(enum, value)`.
    fn deprecated_enum_in(&self, ty: &AttrType, value: &Value) -> Option<(Key, Key)> {
        let deprecated = |elem: &ElemType, value: &Value| -> Option<(Key, Key)> {
            let ElemType::Enum(e) = elem else { return None };
            match value {
                Value::Enum(i) => self
                    .schema
                    .catalog
                    .enums
                    .get(e)
                    .and_then(|entry| entry.values.get(usize::from(*i)))
                    .filter(|v| {
                        self.schema
                            .deprecations
                            .enum_values
                            .contains(&(e.clone(), (*v).clone()))
                    })
                    .map(|v| (e.clone(), v.clone())),
                _ => None,
            }
        };
        match ty {
            AttrType::Enum(e) => deprecated(&ElemType::Enum(e.clone()), value),
            AttrType::Vector { elem } => deprecated(elem, value),
            AttrType::Record(record) => {
                let def = self.schema.catalog.records.get(record)?;
                let Value::Record(cell) = value else {
                    return None;
                };
                def.fields
                    .iter()
                    .enumerate()
                    .find_map(|(pos, (_, elem))| cell.get(pos).and_then(|v| deprecated(elem, v)))
            }
            AttrType::Scalar(_) => None,
        }
    }

    /// R6 / R7 / R12 and the state locks for one cell write.
    fn check_cell(
        &self,
        ctx: &WriteCtx<'_>,
        attr: &Key,
        k: CellK<'_>,
        value: &Value,
    ) -> Result<(), KernelError> {
        let catalog = &self.schema.catalog;
        let compiled = self.machine().compiled_ref();
        let Some(def) = catalog.attributes.get(attr) else {
            return Err(KernelError::new(
                codes::SCHEMA,
                KernelError::name_hint(
                    "attribute",
                    catalog.attributes.keys().map(|k| k.as_str().to_string()),
                ),
                format!("attribute `{attr}` is not declared in the catalog (R6)"),
            ));
        };
        let Some(attr_id) = compiled.attr_ids.get(attr) else {
            return Err(KernelError::new(
                codes::INTERNAL,
                "",
                format!("attribute `{attr}` has no compiled id"),
            ));
        };
        let bit = usize::from(attr_id.0);
        let declared_for_type = compiled
            .effective_attrs
            .get(ctx.type_key)
            .is_some_and(|mask| mask.test(bit));
        if !declared_for_type {
            return Err(KernelError::new(
                codes::SCHEMA,
                "",
                format!("attribute `{attr}` is not part of type `{}`", ctx.type_key),
            ));
        }
        // Attribute locking is a consequence of state (SPEC-01 §7/§11): a
        // lock for (type, state) narrows the writable set; no lock = all.
        if let Some(mask) = compiled
            .write_masks
            .get(&(ctx.type_key.clone(), ctx.state_key.clone()))
            && !mask.test(bit)
        {
            return Err(KernelError::new(
                codes::FORBIDDEN,
                format!(
                    "state lock: `{attr}` is not writable while the node is in state `{}`",
                    ctx.state_key
                ),
                format!("write to `{attr}` refused by the state lock"),
            ));
        }
        // Deprecation stops NEW use; the cells that exist are untouched.
        if self.schema.deprecations.attributes.contains(attr) {
            let mask = compiled.effective_attrs.get(ctx.type_key);
            let live: Vec<String> = compiled
                .attr_ids
                .iter()
                .filter(|(_, id)| mask.is_none_or(|m| m.test(usize::from(id.0))))
                .map(|(name, _)| name)
                .filter(|name| !self.schema.deprecations.attributes.contains(*name))
                .map(|name| name.as_str().to_string())
                .collect();
            return Err(KernelError::new(
                codes::SCHEMA,
                hint_list("attributes of the type still in use", live),
                format!(
                    "attribute `{attr}` is deprecated — no new cell may hold it; cells that hold it are untouched"
                ),
            ));
        }
        let vector = matches!(def.attr_type, AttrType::Vector { .. });
        match k {
            CellK::Scalar if vector => {
                return Err(KernelError::new(
                    codes::NOT_APPENDABLE,
                    "ATTR_SET targets scalar/enum/record attributes; vector columns take CELLS_APPEND or ROW_APPEND",
                    format!("`{attr}` is a vector attribute"),
                ));
            }
            CellK::Append { .. } | CellK::Row => {
                let AttrType::Vector { elem } = &def.attr_type else {
                    return Err(KernelError::new(
                        codes::SCHEMA,
                        "scalar cells are written with ATTR_SET at k = 0",
                        format!("`{attr}` is not a vector attribute"),
                    ));
                };
                if let Err(v) = Validators::r6_elem_type(elem, value, &catalog.enums) {
                    return Err(KernelError::new(codes::SCHEMA, "", v.reason));
                }
            }
            CellK::Scalar => {
                if let Err(v) =
                    Validators::r6_attr_type(def, value, &catalog.enums, &catalog.records)
                {
                    return Err(KernelError::new(codes::SCHEMA, "", v.reason));
                }
            }
        }
        if let Some((enum_key, value_key)) = self.deprecated_enum_in(&def.attr_type, value) {
            return Err(KernelError::new(
                codes::SCHEMA,
                hint_list(
                    &format!("values of enum `{enum_key}` still in use"),
                    self.schema.catalog.enums[&enum_key]
                        .values
                        .iter()
                        .filter(|v| {
                            !self
                                .schema
                                .deprecations
                                .enum_values
                                .contains(&(enum_key.clone(), (*v).clone()))
                        })
                        .map(|v| v.as_str().to_string()),
                ),
                format!(
                    "enum value `{value_key}` of `{enum_key}` is deprecated — no new cell may hold it; cells that hold it are untouched"
                ),
            ));
        }
        if let Value::NodeRef(target) = value
            && !self.arrays().is_alive(*target)
        {
            return Err(KernelError::new(
                codes::SCHEMA,
                "",
                format!("node_ref target {target} does not exist (or is deleted)"),
            ));
        }
        if let CellK::Append {
            k,
            after: Some(max),
        } = k
            && k <= *max
        {
            return Err(KernelError::new(
                codes::NOT_APPENDABLE,
                format!(
                    "current max k is {max} — append above it, or use a re-run instance for corrections"
                ),
                format!("k {k} is not above current max {max}"),
            ));
        }
        let current = ctx
            .node
            .and_then(|n| self.machine().latest_cell(n, attr))
            .map(|cell| &cell.value);
        if let Err(v) = Validators::r7_monotone_write(def.monotonicity, current, value) {
            return Err(KernelError::new(codes::NOT_MONOTONE, "", v.reason));
        }
        Ok(())
    }

    /// The `k` each row of a row-append lands on. ONE key axis per node
    /// (SPEC-01 §6, §18.1): the next `k` is one past the greatest `k` of ANY
    /// of the node's vector attributes — whichever table set it belongs to —
    /// and the axis advances once per row; `k_skip` leaves a hole.
    fn row_ks(&self, node: NodeId, rows: &[crate::records::Row]) -> Result<Vec<u64>, KernelError> {
        let type_key = self.type_key_of(node)?;
        let machine = self.machine();
        let compiled = machine.compiled_ref();
        let Some(effective) = compiled.effective_attrs.get(&type_key) else {
            return Err(KernelError::new(
                codes::INTERNAL,
                "",
                format!("type `{type_key}` has no compiled attribute set"),
            ));
        };
        let mut k = 0u64;
        for (attr, id) in &compiled.attr_ids {
            let is_vector = self
                .schema
                .catalog
                .attributes
                .get(attr)
                .is_some_and(|d| matches!(d.attr_type, AttrType::Vector { .. }));
            if is_vector
                && effective.test(usize::from(id.0))
                && let Some(max) = machine.max_k(node, attr)
            {
                k = k.max(max + 1);
            }
        }
        Ok(rows
            .iter()
            .map(|row| {
                k += u64::from(row.k_skip);
                let at = k;
                k += 1;
                at
            })
            .collect())
    }

    /// The node and every live descendant, pre-order (children ascending).
    fn subtree_of(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            out.push(n);
            for child in self.arrays().children_of(n).iter().rev() {
                stack.push(*child);
            }
        }
        out
    }

    fn dependents_of(&self, node: NodeId) -> (usize, usize) {
        let arrays = self.arrays();
        (
            arrays.children_of(node).len(),
            arrays.dep_out_ids(node).len() + arrays.dep_in_ids(node).len(),
        )
    }

    /// First path `from → … → to` over live dependency edges (cycle hints).
    fn path(&self, from: NodeId, to: NodeId) -> Option<Vec<NodeId>> {
        let mut stack = vec![vec![from]];
        let mut seen = BTreeSet::new();
        while let Some(path) = stack.pop() {
            let last = *path.last()?;
            if last == to {
                return Some(path);
            }
            if !seen.insert(last) {
                continue;
            }
            for eid in self.arrays().dep_out_ids(last).iter().rev() {
                if let Some(rec) = self.arrays().edge(*eid)
                    && rec.alive
                {
                    let mut next = path.clone();
                    next.push(rec.dst);
                    stack.push(next);
                }
            }
        }
        None
    }

    // -- applying ---------------------------------------------------------------

    /// Before a unit applies: remember the enabled actions of every live node
    /// it touches (the post-quiesce diff yields `action_enabled/disabled`).
    pub fn begin_unit(&mut self, records: &[Record]) {
        self.regate.clear();
        for node in self.unit_nodes(records) {
            self.regate.insert(node);
            if let Some(parent) = self.parent_of_alive(node) {
                self.regate.insert(parent);
            }
        }
    }

    /// The parent of a live node — `None` for a dead one, or an id no node
    /// has yet (a creation's).
    fn parent_of_alive(&self, node: NodeId) -> Option<NodeId> {
        self.arrays()
            .is_alive(node)
            .then(|| self.arrays().parent_of(node))
            .flatten()
    }

    /// Recovery: fill the enabled-action index for every live node, so the
    /// first unit after a reopen announces only real flips.
    pub fn warm_enabled_index(&mut self) -> Result<(), TxError> {
        let mut index = std::mem::take(&mut self.enabled_index);
        for id in 0..self.arrays().len() as u32 {
            let node = NodeId(id);
            if !self.arrays().is_alive(node) {
                continue;
            }
            let enabled = self
                .prop
                .machine
                .enabled_actions(node)
                .map_err(|e| invariant(format!("enabled-action index failed: {e}")))?;
            index.insert(node, enabled.into_iter().collect());
        }
        self.enabled_index = index;
        Ok(())
    }

    /// The propagation's work on the units applied so far.
    pub fn workload(&self) -> Workload {
        self.work
    }

    /// The enabled transitions of a node as the index last saw them (none
    /// for a node it never saw).
    pub fn enabled_of(&self, node: NodeId) -> BTreeSet<Key> {
        self.enabled_index.get(&node).cloned().unwrap_or_default()
    }

    /// After quiesce: emit `Enabled` events for every transition whose
    /// enabled-ness flipped on a touched node, and bring the IndexDef views
    /// of every node the unit changed back in step.
    pub fn end_unit(&mut self) -> Result<(), TxError> {
        let touched = std::mem::take(&mut self.touched);
        for node in &touched {
            self.indices.refresh(*node, &self.prop.machine);
        }
        let mut nodes: BTreeSet<NodeId> = std::mem::take(&mut self.regate);
        nodes.extend(
            self.pending
                .iter()
                .filter(|e| e.kind == EventKind::State)
                .map(|e| e.node),
        );
        for node in nodes {
            if !self.arrays().is_alive(node) {
                self.enabled_index.remove(&node);
                continue;
            }
            let now: BTreeSet<Key> = self
                .prop
                .machine
                .enabled_actions(node)
                .map_err(|e| invariant(format!("enabled-action index failed: {e}")))?
                .into_iter()
                .collect();
            let empty = BTreeSet::new();
            let before = self.enabled_index.get(&node).unwrap_or(&empty);
            let flips: Vec<(Key, bool)> = now
                .difference(before)
                .map(|t| (t.clone(), true))
                .chain(before.difference(&now).map(|t| (t.clone(), false)))
                .collect();
            for (transition, enabled) in flips {
                // What keeps a transition disabled is read at the flip
                // (SPEC-02 §12.34): the requirement rules that do not hold.
                let missing = if enabled {
                    Vec::new()
                } else {
                    self.disabled_by(node, &transition)?
                };
                self.pending.push(Event {
                    kind: EventKind::Enabled,
                    node,
                    transition: Some(transition),
                    enabled: Some(enabled),
                    refs: References {
                        missing,
                        ..Default::default()
                    },
                });
            }
            self.enabled_index.insert(node, now);
        }
        Ok(())
    }

    /// Run the propagation worklist to quiescence (derived state) and collect
    /// the derivations as events. Deterministic: replay quiesces identically.
    pub fn quiesce(&mut self) -> Result<usize, TxError> {
        let depth = self.prop.worklist_depth();
        let steps = self
            .prop
            .quiesce()
            .map_err(|e| invariant(format!("propagation failed: {e}")))?;
        self.work.depth_max = self.work.depth_max.max(depth);
        self.work.depth_last = depth;
        self.work.steps += steps as u64;
        for d in self.prop.derivations.clone() {
            if let Derivation::GuardFired {
                source: _,
                target,
                transition,
                from,
                to,
                subject,
                spawned,
                cancelled,
            } = d
            {
                self.touch(target);
                let (node_type, _) = self.node_refs(target)?;
                self.pending.push(Event {
                    kind: EventKind::Action,
                    node: target,
                    transition: Some(transition.clone()),
                    enabled: None,
                    refs: References {
                        subject: Some(subject.clone()),
                        actor: Some(ActorClass::Guard),
                        cancelled: cancelled.iter().map(|sibling| sibling.node).collect(),
                        ..Default::default()
                    },
                });
                self.pending.push(Event::state(
                    target,
                    References {
                        from: Some(from),
                        to: Some(to),
                        subject: Some(subject.clone()),
                        actor: Some(ActorClass::Guard),
                        cause: Some(Cause::Guard),
                        node_type,
                        ..Default::default()
                    },
                ));
                // The firing's effects are derived state (DEC-11): created by
                // the propagation, recreated by replay's — events like any
                // other structure change.
                for child in &spawned {
                    self.mark_state(
                        *child,
                        References {
                            cause: Some(Cause::Effect),
                            ..Default::default()
                        },
                    )?;
                    let (node_type, parent) = self.node_refs(*child)?;
                    self.pending.push(Event::structured(
                        *child,
                        StructKind::NodeAdded,
                        node_type,
                        parent,
                        None,
                    ));
                }
                // A cancelled sibling: its motion, and the action that
                // cancelled it (DEC-11) — one event each.
                for sibling in &cancelled {
                    let (node_type, _) = self.node_refs(sibling.node)?;
                    self.mark_state(
                        sibling.node,
                        References {
                            from: sibling.from.clone(),
                            to: sibling.to.clone(),
                            subject: Some(subject.clone()),
                            actor: Some(ActorClass::Guard),
                            cause: Some(Cause::Effect),
                            node_type,
                            ..Default::default()
                        },
                    )?;
                    self.pending.push(Event {
                        kind: EventKind::Action,
                        node: sibling.node,
                        transition: Some(transition.clone()),
                        enabled: None,
                        refs: References {
                            subject: Some(subject.clone()),
                            actor: Some(ActorClass::Guard),
                            ..Default::default()
                        },
                    });
                }
                // Every node a derived motion moved or created re-derives its
                // enabled set — and so does each one's parent, which reads an
                // aggregation over its children. No record names them.
                let moved = std::iter::once(target)
                    .chain(spawned.iter().copied())
                    .chain(cancelled.iter().map(|sibling| sibling.node));
                for node in moved {
                    self.regate.insert(node);
                    if let Some(parent) = self.parent_of_alive(node) {
                        self.regate.insert(parent);
                    }
                }
            } else if let Derivation::Mirrored {
                target,
                state,
                from,
                ..
            } = d
            {
                self.touch(target);
                let (node_type, _) = self.node_refs(target)?;
                self.pending.push(Event::state(
                    target,
                    References {
                        from,
                        to: Some(state),
                        cause: Some(Cause::Mirror),
                        node_type,
                        ..Default::default()
                    },
                ));
            }
        }
        Ok(steps)
    }

    /// The single mutation primitive. Live execution and journal replay both
    /// go through it; `lsn` is the record's journal LSN. Returns how many
    /// timer-wheel entries elapsed (non-zero only for `AdvanceTime`).
    pub fn apply(&mut self, rec: &Record, lsn: u64) -> Result<usize, TxError> {
        match &rec.data {
            RecordData::AddVertex {
                node,
                parent,
                graph,
                node_type,
                authored,
            } => {
                if *authored == Author::Engine {
                    let expected = self.engine_spawns.pop_front().ok_or_else(|| {
                        invariant("engine-authored ADD_VERTEX without a pending ACTION spawn")
                    })?;
                    let got = (*parent, node_type.clone());
                    if expected != got {
                        return Err(invariant(format!(
                            "engine-authored ADD_VERTEX {parent:?}/{node_type} does not match the ACTION's spawn {expected:?}"
                        )));
                    }
                    // The spawn's node: its initial state — an effect's
                    // doing — and its `node_added` (SPEC-02 §12.34).
                    let spawned = NodeId(*node);
                    let (node_type, parent) = self.node_refs(spawned)?;
                    self.mark_state(
                        spawned,
                        References {
                            node_type: node_type.clone(),
                            cause: Some(Cause::Effect),
                            ..Default::default()
                        },
                    )?;
                    self.pending.push(Event::structured(
                        spawned,
                        StructKind::NodeAdded,
                        node_type,
                        parent,
                        None,
                    ));
                    return Ok(0);
                }
                let Some(code) = self.machine().node_type_code(node_type) else {
                    return Err(invariant(format!(
                        "ADD_VERTEX `{node_type}`: no node-type code in this epoch"
                    )));
                };
                let made = match parent {
                    None => self.prop.machine.arrays.add_root(GraphId(*graph), code),
                    Some(p) => self.prop.machine.arrays.add_child(NodeId(*p), code),
                }
                .map_err(|e| invariant(format!("vertex creation failed after sequencing: {e}")))?;
                if made.0 != *node {
                    return Err(invariant(format!(
                        "vertex id drift: journal says {node}, allocation gave {}",
                        made.0
                    )));
                }
                self.prop
                    .machine
                    .initialize_node(made)
                    .map_err(|e| invariant(format!("vertex initialization failed: {e}")))?;
                let (node_type, parent) = self.node_refs(made)?;
                self.mark_state(
                    made,
                    References {
                        node_type,
                        ..Default::default()
                    },
                )?;
                self.pending.push(Event::structured(
                    made,
                    StructKind::NodeAdded,
                    self.type_key_of(made).ok(),
                    parent,
                    None,
                ));
            }
            RecordData::DelVertex { node } => {
                let node = NodeId(*node);
                // The parent's aggregation loses a child: its guards and its
                // enabled set are read again.
                // Read before the node dies: what it was is known only here.
                let (node_type, parent) = self.node_refs(node)?;
                self.prop
                    .machine
                    .arrays
                    .delete_node(node)
                    .map_err(|e| invariant(format!("DEL_VERTEX {} failed: {e}", node.0)))?;
                // Cells die with their node — in the store and in staging —
                // and so do its timers (SPEC-01 §9: a timer lives from
                // entering a state; a dead node is in no state).
                self.prop.machine.cancel_timers(node);
                self.prop.machine.drop_cells(node);
                if let Some(parent) = parent {
                    self.regate.insert(parent);
                    self.prop.mark_aggregation(parent);
                }
                self.staging.retain(|(n, _), _| *n != node.0);
                self.touch(node);
                self.pending.push(Event::structured(
                    node,
                    StructKind::NodeRemoved,
                    node_type,
                    parent,
                    None,
                ));
            }
            RecordData::AddEdge {
                edge,
                src,
                dst,
                kind,
                aux,
                guard,
            } => {
                let (src, dst) = (NodeId(*src), NodeId(*dst));
                let made = match guard {
                    Some(guard) => {
                        let made_aux =
                            self.prop
                                .machine
                                .add_guard_edge(src, dst, guard)
                                .map_err(|e| {
                                    invariant(format!("ADD_EDGE failed after sequencing: {e}"))
                                })?;
                        // A predicate reads attributes: the propagation's
                        // reader set must know (DEC-13).
                        self.prop.note_guard_change();
                        if made_aux != *aux {
                            return Err(invariant(format!(
                                "guard aux drift: journal says {aux}, allocation gave {made_aux}"
                            )));
                        }
                        EdgeId(self.prop.machine.arrays.edge_slots() as u32 - 1)
                    }
                    None => self
                        .prop
                        .machine
                        .arrays
                        .add_edge(src, dst, *kind, *aux)
                        .map_err(|e| invariant(format!("ADD_EDGE failed after sequencing: {e}")))?,
                };
                if u64::from(made.0) != *edge {
                    return Err(invariant(format!(
                        "edge id drift: journal says {edge}, allocation gave {}",
                        made.0
                    )));
                }
                // An edge asserted while its condition already holds is
                // evaluated at once (SPEC-01 §19 DEC-10): the source's
                // outgoing GUARD and MIRROR edges see the worklist exactly as
                // they would on a state motion of the source.
                if *kind == kinds::GUARD || *kind == kinds::MIRROR {
                    self.prop.mark_state(src);
                }
                let (node_type, parent) = self.node_refs(src)?;
                self.pending.push(Event::structured(
                    src,
                    StructKind::EdgeLinked,
                    node_type,
                    parent,
                    Some(dst),
                ));
            }
            RecordData::DelEdge { edge } => {
                let index = u32::try_from(*edge)
                    .map_err(|_| invariant(format!("DEL_EDGE {edge}: id out of range")))?;
                let eid = EdgeId(index);
                let endpoints = self
                    .arrays()
                    .edge(eid)
                    .map(|r| (r.src, r.dst))
                    .ok_or_else(|| invariant(format!("DEL_EDGE {edge}: no such edge")))?;
                self.prop
                    .machine
                    .remove_edge(eid)
                    .map_err(|e| invariant(format!("DEL_EDGE {edge} failed: {e}")))?;
                let (node_type, parent) = self.node_refs(endpoints.0)?;
                self.pending.push(Event::structured(
                    endpoints.0,
                    StructKind::EdgeUnlinked,
                    node_type,
                    parent,
                    Some(endpoints.1),
                ));
            }
            RecordData::SetAttr { node, attr, value } => {
                self.write_cell(*node, attr, 0, value.clone(), lsn)?;
            }
            RecordData::AppendCells { node, attr, cells } => {
                for (k, value) in cells {
                    self.write_cell(*node, attr, *k, value.clone(), lsn)?;
                }
            }
            RecordData::RowAppend { node, set: _, rows } => {
                let node = NodeId(*node);
                let ks = self
                    .row_ks(node, rows)
                    .map_err(|e| invariant(format!("ROW_APPEND key axis: {e}")))?;
                for (row, k) in rows.iter().zip(ks) {
                    for (attr, value) in &row.cells {
                        self.write_cell(node.0, attr, k, value.clone(), lsn)?;
                    }
                }
            }
            RecordData::Action {
                node,
                transition,
                actor,
                subject,
                payload,
                from,
                to,
                armed,
            } => {
                let node = NodeId(*node);
                let outcome = self
                    .prop
                    .machine
                    .apply_journaled(node, transition, *actor, subject.clone(), payload.clone())
                    .map_err(|e| {
                        invariant(format!(
                            "journaled ACTION `{transition}` failed to apply: {e}"
                        ))
                    })?;
                if outcome.from != *from || outcome.to != *to {
                    return Err(invariant(format!(
                        "journaled ACTION `{transition}` moved {}→{} but the record says {from}→{to}",
                        outcome.from, outcome.to
                    )));
                }
                self.engine_spawns = outcome
                    .engine_facts
                    .iter()
                    .filter_map(|f| match f {
                        EngineFact::AddVertex {
                            parent, node_type, ..
                        } => Some((Some(parent.0), node_type.clone())),
                        _ => None,
                    })
                    .collect();
                // The record says all an action's events need (SPEC-02
                // §12.34): the motion, who made it, and — for a deadline —
                // the transition that fired in the armed one's place.
                let timer = *actor == ActorClass::Timer;
                let (node_type, _) = self.node_refs(node)?;
                self.mark_state(
                    node,
                    References {
                        from: Some(from.clone()),
                        to: Some(to.clone()),
                        subject: Some(subject.clone()),
                        actor: Some(*actor),
                        cause: Some(if timer { Cause::Timer } else { Cause::Action }),
                        node_type,
                        ..Default::default()
                    },
                )?;
                self.pending.push(Event {
                    kind: EventKind::Action,
                    node,
                    transition: Some(transition.clone()),
                    enabled: None,
                    refs: References {
                        subject: Some(subject.clone()),
                        actor: Some(*actor),
                        on_deadline: timer.then(|| transition.clone()),
                        armed: armed.clone(),
                        cancelled: outcome
                            .cancelled
                            .iter()
                            .map(|(sibling, _)| *sibling)
                            .collect(),
                        ..Default::default()
                    },
                });
                for fact in &outcome.engine_facts {
                    if let EngineFact::CancelSibling {
                        node: sibling,
                        from,
                        to,
                        ..
                    } = fact
                    {
                        let (node_type, _) = self.node_refs(*sibling)?;
                        self.mark_state(
                            *sibling,
                            References {
                                from: from.clone(),
                                to: to.clone(),
                                subject: Some(subject.clone()),
                                actor: Some(*actor),
                                cause: Some(Cause::Effect),
                                node_type,
                                ..Default::default()
                            },
                        )?;
                    }
                }
            }
            RecordData::Authz { .. } => {
                // A decision, not a fact: it changes no state (SPEC-03 §9.12a).
            }
            RecordData::AdvanceTime { to_us } => {
                // The deadlines are NOT fired here: the timer-authored ACTION
                // records that follow in this txn do it (SPEC-03 §9.12), so
                // replay applies exactly the records the planner wrote.
                let due = self.prop.machine.advance_journal_time(*to_us);
                let due_count = due.len();
                // A lag that elapsed is an evaluation point — live and replay
                // alike: τ's own lag re-evaluates the guards pointing at the
                // node (DEC-12); a GUARD edge's lag re-evaluates the guards
                // the node is the source of (DEC-13).
                for d in due {
                    match d.kind {
                        lattice_engine::timer::TimerKind::Lag => self.prop.mark_lag(d.node),
                        lattice_engine::timer::TimerKind::GuardLag { .. } => {
                            self.prop.mark_guard_lag(d.node)
                        }
                        lattice_engine::timer::TimerKind::Deadline { .. } => {}
                    }
                }
                return Ok(due_count);
            }
            RecordData::SchemaTxn { ops } => {
                self.apply_schema_ops(ops.clone())?;
            }
            RecordData::Grant { grant } => {
                self.apply_schema_ops(vec![SchemaOp::GrantOp(grant.clone())])?;
            }
            RecordData::Revoke {
                role,
                subject,
                target,
            } => {
                self.apply_schema_ops(vec![SchemaOp::Revoke {
                    role: role.clone(),
                    subject: subject.clone(),
                    target: target.clone(),
                }])?;
            }
        }
        Ok(0)
    }

    /// A node's state was marked moved: the propagation's dirty mark, the
    /// IndexDef refresh, a `State` event carrying `refs` — with the node's
    /// type and the state it stands in read here where they are absent
    /// (SPEC-02 §12.34) — and a place in the end-of-unit gate.
    fn mark_state(&mut self, node: NodeId, mut refs: References) -> Result<(), TxError> {
        self.prop.mark_state(node);
        self.touch(node);
        if refs.node_type.is_none() {
            refs.node_type = Some(
                self.type_key_of(node)
                    .map_err(|e| invariant(format!("a moved node {} has no type: {e}", node.0)))?,
            );
        }
        if refs.to.is_none() {
            refs.to =
                Some(self.prop.machine.state_key_of(node).map_err(|e| {
                    invariant(format!("a moved node {} is in no state: {e}", node.0))
                })?);
        }
        self.pending.push(Event::state(node, refs));
        // The node's enabled set is re-derived at the end of the unit.
        self.regate.insert(node);
        Ok(())
    }

    /// A node's type key and parent, read where an event is emitted.
    fn node_refs(&self, node: NodeId) -> Result<(Option<Key>, Option<NodeId>), TxError> {
        let node_type = self
            .type_key_of(node)
            .map_err(|e| invariant(format!("an event's node {} has no type: {e}", node.0)))?;
        Ok((Some(node_type), self.arrays().parent_of(node)))
    }

    /// The requirement rules of `transition` that do not hold for `node`
    /// now — `action_disabled`'s `missing` (SPEC-04 §6), read at the flip.
    fn disabled_by(&self, node: NodeId, transition: &Key) -> Result<Vec<Key>, TxError> {
        let set = self.prop.machine.blockers(node).map_err(|e| {
            invariant(format!(
                "blockers of node {} at an enabled flip: {e}",
                node.0
            ))
        })?;
        let mut missing: Vec<Key> = set
            .blockers
            .into_iter()
            .filter_map(|blocker| match blocker {
                Blocker::UnmetRule {
                    transition: of,
                    rule,
                } if &of == transition => Some(rule),
                _ => None,
            })
            .collect();
        missing.sort();
        missing.dedup();
        Ok(missing)
    }

    /// A live cell write: the cell, the node's epoch, its attribute count,
    /// and the propagation dirty mark.
    fn write_cell(
        &mut self,
        node: u32,
        attr: &Key,
        k: u64,
        value: Value,
        lsn: u64,
    ) -> Result<(), TxError> {
        let node = NodeId(node);
        let first = self.prop.machine.max_k(node, attr).is_none();
        self.prop
            .machine
            .set_cell(node, attr, KeyIndex(k), value.clone(), Lsn(lsn))
            .map_err(|e| invariant(format!("cell write rejected after sequencing: {e}")))?;
        // Stage the cell for column reads until the next checkpoint.
        let attr_id = self
            .prop
            .machine
            .compiled_attr_id(attr)
            .ok_or_else(|| invariant(format!("cell write `{attr}`: no compiled id")))?;
        self.staging
            .entry((node.0, attr_id.0))
            .or_default()
            .insert(k, (lsn, value));
        self.touch(node);
        if first {
            let count = self
                .prop
                .machine
                .arrays
                .attr_count_of(node)
                .saturating_add(1);
            self.prop
                .machine
                .arrays
                .set_attr_count(node, count)
                .map_err(|e| invariant(format!("attr count update failed: {e}")))?;
        } else {
            self.prop
                .machine
                .arrays
                .touch_node(node)
                .map_err(|e| invariant(format!("epoch bump failed: {e}")))?;
        }
        self.prop
            .mark_cell(node, attr)
            .map_err(|e| invariant(format!("dirty mark failed: {e}")))?;
        self.pending.push(Event {
            kind: EventKind::Attr,
            node,
            transition: None,
            enabled: None,
            refs: References {
                attr: Some(attr.clone()),
                ..Default::default()
            },
        });
        Ok(())
    }

    /// Restore a cell from a part at open: the cell only — the node's epoch
    /// and attribute count already sit in the snapshot.
    pub fn load_cell(
        &mut self,
        node: NodeId,
        attr: lattice_core::ids::AttrId,
        k: u64,
        value: Value,
        lsn: u64,
    ) -> Result<(), TxError> {
        let key = self
            .machine()
            .compiled_ref()
            .attr_ids
            .iter()
            .find(|(_, id)| **id == attr)
            .map(|(k, _)| k.clone())
            .ok_or_else(|| {
                invariant(format!(
                    "part cell names attr id {}, not in this epoch",
                    attr.0
                ))
            })?;
        self.prop
            .machine
            .set_cell(node, &key, KeyIndex(k), value, Lsn(lsn))
            .map_err(|e| invariant(format!("part cell load failed: {e}")))
    }

    fn apply_schema_ops(&mut self, ops: Vec<SchemaOp>) -> Result<u64, TxError> {
        // Grants are the one op family no IndexDef view reads (BACKLOG
        // ED-35): a txn of nothing else leaves the views alone. Every other
        // schema txn rebuilds them — it may declare or drop an IndexDef, and
        // may re-key what a view is built over: nothing is carried across
        // the epoch, and an op kind not known to be view-irrelevant rebuilds.
        let touches_views = ops
            .iter()
            .any(|op| !matches!(op, SchemaOp::GrantOp(_) | SchemaOp::Revoke { .. }));
        let epoch = self
            .schema
            .commit(ops)
            .map_err(|e| invariant(format!("committed schema txn rejected on apply: {e}")))?;
        self.recompile()?;
        if touches_views {
            self.rebuild_indices()?;
        }
        Ok(epoch)
    }

    fn recompile(&mut self) -> Result<(), TxError> {
        let compiled =
            compile_with_lineage(&self.schema.catalog, Some(&self.schema.attr_id_lineage()))?;
        let type_codes = self.schema.node_type_codes();
        self.prop
            .recompile(compiled, &self.schema.catalog, &type_codes);
        Ok(())
    }

    /// Recovery: restore a GUARD edge's params (they are outside the
    /// snapshot format — BACKLOG ED-15). The edge is `edge`; its source is
    /// read from the arrays. Not armed by this.
    pub fn restore_guard_param(&mut self, edge: EdgeId, aux: u32, params: GuardParams) {
        let source = self.arrays().edge(edge).map(|r| r.src);
        if let Some(source) = source {
            self.prop.machine.restore_guard_param(aux, source, params);
        }
    }

    /// Recovery, after the last guard was restored: the propagation's reader
    /// set sees the restored predicates, and an edge with a lag whose
    /// condition holds counts its lag from NOW. Its true arming moment is
    /// machine-local state the snapshot does not carry (ED-15); counting from
    /// the open is the side that never fires early — a restart may lengthen a
    /// cooling-off, never shorten it.
    pub fn settle_restored_guards(&mut self) -> Result<(), TxError> {
        self.prop.note_guard_change();
        let now = self.machine().logical_us();
        let auxes: Vec<u64> = self.machine().guard_params.keys().copied().collect();
        for aux in auxes {
            let holds = self
                .prop
                .machine
                .guard_condition_holds(aux)
                .map_err(|e| invariant(format!("restored guard {aux}: {e}")))?;
            if holds {
                self.prop
                    .machine
                    .guard_waits_for_lag(aux, now)
                    .map_err(|e| invariant(format!("restored guard {aux}: {e}")))?;
            }
        }
        Ok(())
    }

    /// Recovery (SPEC-03 §9.12b): a restored GUARD edge's arming moment.
    pub fn arm_guard(&mut self, aux: u32, at_us: u64) -> Result<(), TxError> {
        self.prop
            .machine
            .guard_waits_for_lag(u64::from(aux), at_us)
            .map(|_| ())
            .map_err(|e| invariant(format!("restored guard {aux}: {e}")))
    }

    /// Recovery (SPEC-03 §9.12b): the timer wheel as the sidecar held it.
    pub fn restore_timers(
        &mut self,
        facts: &[lattice_engine::timer::TimerFact],
    ) -> Result<(), TxError> {
        self.prop
            .machine
            .restore_timers(facts)
            .map_err(|e| invariant(format!("restored timers: {e}")))
    }

    /// Recovery (SPEC-03 §9.12): journal time IS the last `ADVANCE_TIME`
    /// record — the kernel restores it from the journal at open.
    pub fn restore_logical_us(&mut self, to_us: u64) {
        self.prop.machine.restore_logical_us(to_us);
    }

    /// Recovery (SPEC-03 §9.12): every cell's `written_us` is the journal
    /// time at its LSN — see [`lattice_engine::Machine::restore_written_us`].
    pub fn restore_written_us(&mut self, time_at: &dyn Fn(u64) -> u64) {
        self.prop.machine.restore_written_us(|lsn| time_at(lsn.0));
    }

    /// Live nodes a unit's records name (for the enabled-action diff).
    fn unit_nodes(&self, records: &[Record]) -> BTreeSet<NodeId> {
        let mut nodes = BTreeSet::new();
        for rec in records {
            match &rec.data {
                RecordData::AddVertex { node, .. } | RecordData::DelVertex { node } => {
                    nodes.insert(NodeId(*node));
                }
                RecordData::AddEdge { src, dst, .. } => {
                    nodes.insert(NodeId(*src));
                    nodes.insert(NodeId(*dst));
                }
                RecordData::DelEdge { edge } => {
                    let eid = u32::try_from(*edge).map(EdgeId).ok();
                    if let Some(rec) = eid.and_then(|eid| self.arrays().edge(eid)) {
                        nodes.insert(rec.src);
                        nodes.insert(rec.dst);
                    }
                }
                RecordData::SetAttr { node, .. }
                | RecordData::AppendCells { node, .. }
                | RecordData::RowAppend { node, .. }
                | RecordData::Action { node, .. } => {
                    nodes.insert(NodeId(*node));
                }
                RecordData::SchemaTxn { .. }
                | RecordData::Grant { .. }
                | RecordData::Revoke { .. }
                | RecordData::AdvanceTime { .. }
                | RecordData::Authz { .. } => {}
            }
        }
        nodes
    }
}

/// A rejected schema op → wire code (`R13_IN_USE` for guarded-evolution
/// rejections, `SCHEMA` otherwise), with the R13 path as the hint.
fn schema_rejection(bad: &lattice_schema::txn::OpResult) -> KernelError {
    let r13 = bad.r13.as_ref().map(|r| r.to_string());
    let error = bad.error.as_ref().map_or_else(
        || "rejected without an error message".to_string(),
        |e| e.to_string(),
    );
    match r13 {
        Some(path) => KernelError::new(
            codes::R13_IN_USE,
            path,
            format!("op[{}]: {error}", bad.op_index),
        ),
        None => KernelError::new(
            codes::SCHEMA,
            String::new(),
            format!("op[{}]: {error}", bad.op_index),
        ),
    }
}

/// R13 live-reference checks — the cases the catalog cannot see (SPEC-01
/// §16; SQ-24, T-317): the catalog layer guards catalog references; cells and
/// node counts live here.
impl EngineState {
    /// DEC-06: a declared default must conform to its attribute's type (R6)
    /// — asked at commit, where the validators are.
    fn check_defaults(&self, ops: &[SchemaOp]) -> Result<(), KernelError> {
        for (index, op) in ops.iter().enumerate() {
            let SchemaOp::CreateAttribute(def) = op else {
                continue;
            };
            let Some(default) = &def.default else {
                continue;
            };
            if let Err(v) = Validators::r6_attr_type(
                def,
                default,
                &self.schema.catalog.enums,
                &self.schema.catalog.records,
            ) {
                return Err(KernelError::new(
                    codes::SCHEMA,
                    String::new(),
                    format!(
                        "op[{index}]: default of attribute `{}` does not conform to its type: {}",
                        def.key, v.reason
                    ),
                ));
            }
        }
        Ok(())
    }

    /// R13 against LIVE data (SPEC-01 §16): what only this database knows —
    /// cells and nodes. The schema layer checks catalog references on a
    /// staged copy; these cases need the data: an enum value a live cell
    /// still holds, a record field a live cell still holds, a state a live
    /// node still occupies, a graph with live nodes. The drain discipline
    /// comes first, so an op that was not deprecated is left to the schema
    /// layer to refuse as `R13_DRAIN`.
    /// The refusals the catalog cannot see (SPEC-01 §16; DEC-06's defaults,
    /// R13's live references), folded into a dry run's outcomes op by op —
    /// so the dry run says what the commit would (SPEC-02 §8, WPT-8.5). The
    /// commit checks the whole list and stops at the first; here each
    /// accepted op is asked on its own, against the state as it stands.
    pub fn fold_kernel_refusals(&self, ops: &[SchemaOp], results: &mut [OpResult]) {
        for (op, result) in ops.iter().zip(results.iter_mut()) {
            if !result.accepted {
                continue;
            }
            let one = std::slice::from_ref(op);
            let refusal = self
                .check_defaults(one)
                .err()
                .or_else(|| self.check_live_references(one).err());
            if let Some(e) = refusal {
                result.accepted = false;
                result.r13 = Some(R13Violation {
                    rule: if e.code == codes::R13_IN_USE {
                        "R13_IN_USE"
                    } else {
                        "R6_INVALID_DEFAULT"
                    },
                    path: e.hint,
                });
            }
        }
    }

    fn check_live_references(&self, ops: &[SchemaOp]) -> Result<(), KernelError> {
        let catalog = &self.schema.catalog;
        let deprecations = &self.schema.deprecations;
        let arrays = self.arrays();
        let machine = self.machine();
        let in_use = |index: usize, hint: String, detail: String| {
            KernelError::new(codes::R13_IN_USE, hint, format!("op[{index}]: {detail}"))
        };
        for (index, op) in ops.iter().enumerate() {
            match op {
                SchemaOp::DropGraph { key } => {
                    let Some(&graph) = self.schema.graph_ids().get(key) else {
                        continue; // unknown graph: the schema layer reports it
                    };
                    let live = (0..arrays.len() as u32)
                        .filter(|n| {
                            arrays.is_alive(NodeId(*n)) && arrays.graph_of(NodeId(*n)).0 == graph
                        })
                        .count();
                    if live > 0 {
                        return Err(in_use(
                            index,
                            format!(
                                "graph `{key}` has {live} live nodes — deprecate, drain, then drop"
                            ),
                            format!("DropGraph `{key}` with live nodes"),
                        ));
                    }
                }
                SchemaOp::RemoveEnumValue { enum_key, value } => {
                    if !deprecations
                        .enum_values
                        .contains(&(enum_key.clone(), value.clone()))
                    {
                        continue;
                    }
                    let Some(entry) = catalog.enums.get(enum_key) else {
                        continue;
                    };
                    let Some(position) = entry.values.iter().position(|v| v == value) else {
                        continue;
                    };
                    // Attribute id → key, once: cells are keyed by id.
                    let key_of: BTreeMap<AttrId, &Key> = machine
                        .compiled_ref()
                        .attr_ids
                        .iter()
                        .map(|(key, id)| (*id, key))
                        .collect();
                    let mut used: Vec<String> = Vec::new();
                    for ((node, attr, _), cell) in machine.cells() {
                        let Some(key) = key_of.get(&attr) else {
                            continue;
                        };
                        let Some(def) = catalog.attributes.get(*key) else {
                            continue;
                        };
                        if arrays.is_alive(node)
                            && enum_holds(catalog, &def.attr_type, enum_key, position, &cell.value)
                        {
                            used.push(format!("node {} `{key}`", node.0));
                        }
                    }
                    if !used.is_empty() {
                        used.sort();
                        let shown: Vec<String> = used.iter().take(5).cloned().collect();
                        return Err(in_use(
                            index,
                            format!(
                                "enum `{enum_key}` value `{value}` is held by {} live cell(s) — drain them, then remove",
                                used.len()
                            ),
                            format!(
                                "RemoveEnumValue `{enum_key}`.`{value}`: {}",
                                shown.join(", ")
                            ),
                        ));
                    }
                }
                SchemaOp::RemoveRecordField { record_key, field } => {
                    let Some(record) = catalog.records.get(record_key) else {
                        continue;
                    };
                    let Some(position) = record.fields.iter().position(|(f, _)| f == field) else {
                        continue;
                    };
                    let key_of: BTreeMap<AttrId, &Key> = machine
                        .compiled_ref()
                        .attr_ids
                        .iter()
                        .map(|(key, id)| (*id, key))
                        .collect();
                    let mut used = 0usize;
                    for ((node, attr, _), cell) in machine.cells() {
                        let Some(def) = key_of.get(&attr).and_then(|k| catalog.attributes.get(*k))
                        else {
                            continue;
                        };
                        if arrays.is_alive(node)
                            && def.attr_type == AttrType::Record(record_key.clone())
                            && matches!(&cell.value, Value::Record(r) if r.get(position).is_some())
                        {
                            used += 1;
                        }
                    }
                    if used > 0 {
                        return Err(in_use(
                            index,
                            format!(
                                "record `{record_key}` field `{field}` is present in {used} live cell(s) — drain them, then remove"
                            ),
                            format!("RemoveRecordField `{record_key}`.`{field}` with live cells"),
                        ));
                    }
                }
                SchemaOp::RemoveState {
                    model_key,
                    state_key,
                } => {
                    if !deprecations
                        .states
                        .contains(&(model_key.clone(), state_key.clone()))
                    {
                        continue;
                    }
                    let occupied = (0..arrays.len() as u32)
                        .filter(|n| {
                            let node = NodeId(*n);
                            arrays.is_alive(node)
                                && machine
                                    .node_type_key(arrays.type_of(node))
                                    .and_then(|t| catalog.node_types.get(t))
                                    .is_some_and(|nt| &nt.state_model == model_key)
                                && machine.state_key_of(node).is_ok_and(|s| &s == state_key)
                        })
                        .count();
                    if occupied > 0 {
                        return Err(in_use(
                            index,
                            format!(
                                "state `{state_key}` of model `{model_key}` is occupied by {occupied} node(s) — move them out, then remove"
                            ),
                            format!("RemoveState `{model_key}`.`{state_key}` with live nodes"),
                        ));
                    }
                }
                SchemaOp::RemoveAttribute { attr_key } => {
                    if !deprecations.attributes.contains(attr_key) {
                        continue;
                    }
                    let Some((_, attr)) = machine
                        .compiled_ref()
                        .attr_ids
                        .iter()
                        .find(|(key, _)| **key == *attr_key)
                    else {
                        continue;
                    };
                    let held = machine
                        .cells()
                        .filter(|((node, a, _), _)| *a == *attr && arrays.is_alive(*node))
                        .count();
                    if held > 0 {
                        return Err(in_use(
                            index,
                            format!(
                                "attribute `{attr_key}` is held by {held} live cell(s) — drain them, then remove"
                            ),
                            format!("RemoveAttribute `{attr_key}` with live cells"),
                        ));
                    }
                }
                SchemaOp::AlterNodeType {
                    type_key,
                    add_sets: _,
                    remove_sets,
                } => {
                    // Removing a set whose attributes have live cells on
                    // nodes of this type is `R13_IN_USE` (DEC-08).
                    let mut members: Vec<lattice_core::ids::AttrId> = Vec::new();
                    for set in remove_sets {
                        if let Some(def) = catalog.attr_sets.get(set) {
                            for member in &def.members {
                                if let Some((_, id)) = machine
                                    .compiled_ref()
                                    .attr_ids
                                    .iter()
                                    .find(|(key, _)| **key == *member)
                                {
                                    members.push(*id);
                                }
                            }
                        }
                    }
                    // Child types inherit the parent's sets (SPEC-01 §11): a
                    // cell on a descendant is a use too.
                    let under = types_under(catalog, type_key);
                    let mut used: Vec<Key> = Vec::new();
                    let mut held = 0usize;
                    for ((node, attr, _), _) in machine.cells() {
                        if arrays.is_alive(node)
                            && members.contains(&attr)
                            && machine
                                .node_type_key(arrays.type_of(node))
                                .is_some_and(|t| under.contains(t))
                        {
                            held += 1;
                            if let Some((key, _)) = machine
                                .compiled_ref()
                                .attr_ids
                                .iter()
                                .find(|(_, id)| **id == attr)
                                && !used.contains(key)
                            {
                                used.push(key.clone());
                            }
                        }
                    }
                    used.sort();
                    if held > 0 {
                        return Err(in_use(
                            index,
                            format!(
                                "set(s) {} of type `{type_key}` have {held} live cell(s) of: {} — drain them, then detach the set",
                                remove_sets
                                    .iter()
                                    .map(Key::as_str)
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                used.iter().map(Key::as_str).collect::<Vec<_>>().join(", ")
                            ),
                            format!("AlterNodeType `{type_key}` removing a set with live cells"),
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// A type and every type whose parent chain reaches it.
fn types_under(catalog: &Catalog, type_key: &Key) -> Vec<Key> {
    let mut out = vec![type_key.clone()];
    let mut grown = true;
    while grown {
        grown = false;
        for (key, nt) in &catalog.node_types {
            let inherits = nt
                .parent_type
                .as_ref()
                .is_some_and(|parent| out.contains(parent));
            if inherits && !out.contains(key) {
                out.push(key.clone());
                grown = true;
            }
        }
    }
    out
}

/// A hint that lists alternatives — `{what}: a, b` — sorted and capped at
/// the hint law's limit (SPEC-02 §7).
fn hint_list(what: &str, known: impl IntoIterator<Item = String>) -> String {
    let mut names: Vec<String> = known.into_iter().take(HINT_LIMIT).collect();
    names.sort();
    format!("{what}: {}", names.join(", "))
}

/// Does a value of an attribute of this type hold the enum value at
/// `position` of `enum_key` — at the top level or in a present record field?
fn enum_holds(
    catalog: &Catalog,
    ty: &AttrType,
    enum_key: &Key,
    position: usize,
    value: &Value,
) -> bool {
    let is_value = |elem: &ElemType, value: &Value| {
        matches!(elem, ElemType::Enum(e) if e == enum_key)
            && matches!(value, Value::Enum(i) if usize::from(*i) == position)
    };
    match ty {
        AttrType::Enum(e) => is_value(&ElemType::Enum(e.clone()), value),
        AttrType::Vector { elem } => is_value(elem, value),
        AttrType::Record(record) => match (value, catalog.records.get(record)) {
            (Value::Record(cell), Some(def)) => def
                .fields
                .iter()
                .enumerate()
                .any(|(pos, (_, elem))| cell.get(pos).is_some_and(|v| is_value(elem, v))),
            _ => false,
        },
        AttrType::Scalar(_) => false,
    }
}
