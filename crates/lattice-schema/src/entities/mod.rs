//! The closed catalog inventory (SPEC-01 §1/§5/MANIFEST §5): ScalarType
//! (built-in), EnumType, RecordType, KeyType, AttributeDef, AttributeSet,
//! AttributeGroup, StateModel, Transition, NodeType, IndexDef, NamedRule,
//! Role/Grant, Graph schema. Everything typed lives here as data; there are
//! no inline definitions anywhere (SPEC-01 §1).

pub mod error;

pub use error::SchemaError;

use crate::key::Key;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Scalar / element types (SPEC-01 §3)
// ---------------------------------------------------------------------------

/// The built-in scalar set — fixed, non-deletable, present in every fresh
/// Database (SPEC-01 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScalarType {
    Bool,
    I64,
    F64,
    /// `decimal(p,s)`: i128 scaled by 10^s; p ∈ [1,38], s ∈ [0,p].
    Decimal {
        precision: u8,
        scale: u8,
    },
    String,
    Bytes,
    /// Microseconds since Unix epoch, UTC.
    Timestamp,
    /// Microseconds.
    Duration,
    NodeRef,
}

/// Field/element type inside records and vectors: scalar ∪ enum — flat by
/// construction (no Record variant ⇒ depth-1 records are unrepresentable,
/// SGT-5.3 at the type level).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ElemType {
    Scalar(ScalarType),
    Enum(Key),
}

// ---------------------------------------------------------------------------
// Entities
// ---------------------------------------------------------------------------

/// EnumType (SPEC-01 §4): values unique, non-empty, ≤ 256 (u8-backed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumType {
    pub key: Key,
    pub values: Vec<Key>,
}

impl EnumType {
    pub fn new(key: Key, values: Vec<Key>) -> Result<Self, SchemaError> {
        if values.is_empty() || values.len() > 256 {
            return Err(SchemaError::EnumBounds {
                key: key.clone(),
                count: values.len(),
            });
        }
        let mut seen = BTreeMap::new();
        for v in &values {
            if seen.insert(v.clone(), ()).is_some() {
                return Err(SchemaError::EnumValueDuplicate {
                    key: key.clone(),
                    value: v.clone(),
                });
            }
        }
        Ok(Self { key, values })
    }
}

/// RecordType (SPEC-01 §5): flat depth-1, 1..=64 fields, key-grammar names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordType {
    pub key: Key,
    pub fields: Vec<(Key, ElemType)>,
}

impl RecordType {
    pub fn new(key: Key, fields: Vec<(Key, ElemType)>) -> Result<Self, SchemaError> {
        if fields.is_empty() || fields.len() > lattice_core::value::MAX_RECORD_FIELDS {
            return Err(SchemaError::RecordBounds {
                key: key.clone(),
                count: fields.len(),
            });
        }
        let mut seen = BTreeMap::new();
        for (name, _) in &fields {
            if seen.insert(name.clone(), ()).is_some() {
                return Err(SchemaError::RecordFieldDuplicate {
                    key: key.clone(),
                    field: name.clone(),
                });
            }
        }
        Ok(Self { key, fields })
    }
}

/// KeyType (SPEC-01 §6): the node's single key axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisKind {
    Ordinal,
    Temporal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    Dense,
    Sparse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTypeDef {
    pub key: Key,
    pub density: Density,
    pub axis: AxisKind,
}

/// Attribute monotonicity (SPEC-01 §7, micro-decision 7): required when a
/// guard predicate reads the attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Monotonicity {
    #[default]
    None,
    Increasing,
    Decreasing,
}

/// AttributeDef (SPEC-01 §7).
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeDef {
    pub key: Key,
    pub attr_type: AttrType,
    pub required: bool,
    /// Default evaluates at read time; never backfills (absence semantics).
    pub default: Option<Value>,
    /// Per-attribute codec override (SPEC-03 §5 codec registry).
    pub codec_override: Option<String>,
    pub monotonicity: Monotonicity,
    /// Extra scope required to write, beyond write-attribute (SGT-7.2).
    pub write_scope: Option<String>,
}

/// Attribute type: scalar | enum | record | vector<T> (SPEC-01 §7).
#[derive(Debug, Clone, PartialEq)]
pub enum AttrType {
    Scalar(ScalarType),
    Enum(Key),
    Record(Key),
    /// Vector<T> along the node's KeyType axis.
    Vector {
        elem: ElemType,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetKind {
    /// scalar/enum/record members — the node's "metadata row" (k=0 columns).
    ScalarSet,
    /// vector<T> members — the node's table definition (row-append target).
    TableSet,
}

/// AttributeSet (SPEC-01 §7): first-class logical entity, shared across node
/// types; homogeneous kind enforced at compile time (T-103) and at op
/// validation (T-104) once members resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSet {
    pub key: Key,
    pub kind: SetKind,
    pub members: Vec<Key>,
    pub write_scope: Option<String>,
}

/// AttributeGroup (SPEC-01 §7): UI-only, zero engine semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeGroup {
    pub key: Key,
    pub display_name: String,
    pub members: Vec<Key>,
}

/// State model class (SPEC-01 §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelClass {
    Finalizing,
    Endless,
}

/// State (SPEC-01 §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub key: Key,
    pub name: String,
    pub success_terminal: bool,
    pub failure_terminal: bool,
}

/// StateModel (SPEC-01 §8): class rules validated structurally; ranks are a
/// compile-time property (T-103).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateModel {
    pub key: Key,
    pub class: ModelClass,
    pub states: Vec<State>,
    pub initial: Key,
}

impl StateModel {
    pub fn new(
        key: Key,
        class: ModelClass,
        states: Vec<State>,
        initial: Key,
    ) -> Result<Self, SchemaError> {
        let success = states.iter().filter(|s| s.success_terminal).count();
        let failure = states.iter().filter(|s| s.failure_terminal).count();
        match class {
            ModelClass::Finalizing => {
                if success == 0 {
                    return Err(SchemaError::FinalizingMissingTerminal {
                        key: key.clone(),
                        class: "success",
                    });
                }
                if failure == 0 {
                    return Err(SchemaError::FinalizingMissingTerminal {
                        key: key.clone(),
                        class: "failure",
                    });
                }
            }
            ModelClass::Endless => {
                if success + failure > 0 {
                    return Err(SchemaError::EndlessHasTerminal { key: key.clone() });
                }
            }
        }
        let init = states.iter().find(|s| s.key == initial);
        match init {
            Some(s) if !s.success_terminal && !s.failure_terminal => {}
            _ => {
                return Err(SchemaError::InitialStateInvalid {
                    key: key.clone(),
                    state: initial,
                });
            }
        }
        Ok(Self {
            key,
            class,
            states,
            initial,
        })
    }

    pub fn state(&self, key: &Key) -> Option<&State> {
        self.states.iter().find(|s| &s.key == key)
    }
}

/// Actor classes (SPEC-01 §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActorClass {
    Human,
    Agent,
    System,
    Timer,
    Guard,
}

/// Transition timing (SPEC-01 §9).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransitionTiming {
    /// Minimum delay after arming before the transition MAY fire.
    pub lag_ms: Option<u64>,
    /// If not fired within deadline, `on_deadline` fires instead.
    pub deadline_ms: Option<u64>,
    pub on_deadline: Option<Key>,
}

/// Effects v1 (SPEC-01 §9, micro-decision 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Creates a child instance under the acting node.
    Spawn {
        instance_of: Key,
    },
    /// Decision semantics — cancels XOR siblings.
    SelectBranch,
    CancelSiblings,
}

/// Transition (SPEC-01 §9): the central schema object. Non-empty human/agent
/// actors ⇒ invokable action; empty ⇒ engine-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub key: Key,
    pub model: Key,
    pub from: Key,
    pub to: Key,
    /// NamedRules; transition enabled iff all hold (§9).
    pub requirements: Vec<Key>,
    pub actors: Vec<ActorClass>,
    pub payload_type: Option<Key>,
    pub timing: TransitionTiming,
    pub effects: Vec<Effect>,
}

impl Transition {
    /// Argument count mirrors the SPEC-01 §9 entity shape (the central object
    /// of the model) — a documented exception to the 7-arg lint.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: Key,
        model: Key,
        from: Key,
        to: Key,
        requirements: Vec<Key>,
        actors: Vec<ActorClass>,
        payload_type: Option<Key>,
        timing: TransitionTiming,
        effects: Vec<Effect>,
    ) -> Result<Self, SchemaError> {
        let machine_only = !actors.is_empty()
            && actors.iter().all(|a| {
                matches!(
                    a,
                    ActorClass::System | ActorClass::Timer | ActorClass::Guard
                )
            });
        if machine_only {
            return Err(SchemaError::MachineOnlyActorSet { key: key.clone() });
        }
        Ok(Self {
            key,
            model,
            from,
            to,
            requirements,
            actors,
            payload_type,
            timing,
            effects,
        })
    }

    /// Non-empty ⇒ invokable as an action by those actor classes (§9).
    pub fn is_action(&self) -> bool {
        !self.actors.is_empty()
    }
}

/// NodeType (SPEC-01 §11). `state_locks` is the state→writable-sets mapping
/// (SPEC-01 §7): absence = all effective sets writable in every state
/// (absence semantics); locks are a consequence of state, never edited
/// directly (SGT-7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeType {
    pub key: Key,
    pub display_name: String,
    pub parent_type: Option<Key>,
    pub state_model: Key,
    pub attribute_sets: Vec<Key>,
    pub key_type: Key,
    pub state_locks: Vec<StateLock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateLock {
    pub state: Key,
    pub writable_sets: Vec<Key>,
}

/// IndexDef (SPEC-01 §12): declared, rebuildable derived views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexKind {
    ByState { type_key: Key },
    AttrPresence { attr: Key },
    SetPresence { set_key: Key },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDef {
    pub key: Key,
    pub kind: IndexKind,
}

/// Predicate whitelist forms (SPEC-01 §13) — closed registry; free-form code
/// MUST be rejected (R7). Wall-clock predicates are unrepresentable (P8).
#[derive(Debug, Clone, PartialEq)]
pub enum PredicateForm {
    AttrCmp {
        attr: Key,
        op: CmpOp,
        value: Value,
    },
    AttrPresent {
        attr: Key,
    },
    CellCountGte {
        attr: Key,
        k: u64,
    },
    CellFieldCountGte {
        attr: Key,
        field: Key,
        value: Value,
        min: u64,
    },
    LatestCmp {
        attr: Key,
        op: CmpOp,
        value: Value,
    },
    /// Staleness via journal time only (SGT-13.3 wall-clock ban).
    EpochGte {
        attr: Key,
        age_us: i64,
    },
    ChildrenState {
        success: bool,
        expect_all: bool,
    },
    SetMember {
        attr: Key,
        values: Vec<Value>,
    },
    StrEq {
        attr: Key,
        value: String,
    },
    StrPrefix {
        attr: Key,
        value: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}

/// NamedRule (SPEC-01 §13): reusable monotone predicate.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedRule {
    pub key: Key,
    pub form: PredicateForm,
}

/// Scopes (SPEC-01 §14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    ReadSubtree,
    WriteStructure,
    WriteAttribute,
    InvokeAction,
    Administer,
}

/// Role (SPEC-01 §14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub key: Key,
    pub scopes: Vec<Scope>,
}

/// Grant target (SPEC-01 §14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantTarget {
    /// The whole database — the only target at which `administer` means
    /// anything (SPEC-01 §19 DEC-16/17).
    Database,
    Graph(Key),
    Node(NodeId),
}

/// Grant: journaled binding of a role to a subject at a target (SPEC-01 §14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub role: Key,
    pub subject: String,
    pub target: GrantTarget,
}

/// Graph schema entity (SPEC-01 §15): the namespace. `created_at` is a
/// journal-authored timestamp fact (µs UTC), never a wall-clock predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSchema {
    pub key: Key,
    pub display_name: String,
    pub created_at_us: i64,
}

// ---------------------------------------------------------------------------
// The wire's names (SPEC-02 §12.32)
// ---------------------------------------------------------------------------

/// One spelling for every token, next to its type: the catalog's tables
/// cross the wire as these names, and nothing else spells them.
impl ModelClass {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Finalizing => "finalizing",
            Self::Endless => "endless",
        }
    }
}

impl SetKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ScalarSet => "scalar",
            Self::TableSet => "table",
        }
    }
}

impl Density {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Dense => "dense",
            Self::Sparse => "sparse",
        }
    }
}

impl AxisKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ordinal => "ordinal",
            Self::Temporal => "temporal",
        }
    }
}

impl Monotonicity {
    pub fn name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Increasing => "increasing",
            Self::Decreasing => "decreasing",
        }
    }
}

impl ActorClass {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::System => "system",
            Self::Timer => "timer",
            Self::Guard => "guard",
        }
    }
}

impl Scope {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ReadSubtree => "read_subtree",
            Self::WriteStructure => "write_structure",
            Self::WriteAttribute => "write_attribute",
            Self::InvokeAction => "invoke_action",
            Self::Administer => "administer",
        }
    }
}

impl CmpOp {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Gt => "gt",
            Self::Gte => "gte",
            Self::Lt => "lt",
            Self::Lte => "lte",
        }
    }
}

impl Effect {
    /// `spawn` carries its `instance_of`; the others carry nothing.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Spawn { .. } => "spawn",
            Self::SelectBranch => "select_branch",
            Self::CancelSiblings => "cancel_siblings",
        }
    }

    /// What `spawn` instantiates.
    pub fn instance_of(&self) -> Option<&Key> {
        match self {
            Self::Spawn { instance_of } => Some(instance_of),
            _ => None,
        }
    }
}

impl IndexKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ByState { .. } => "by_state",
            Self::AttrPresence { .. } => "attr_presence",
            Self::SetPresence { .. } => "set_presence",
        }
    }

    /// The key the index is declared on — a node type, an attribute, a set.
    pub fn on(&self) -> &Key {
        match self {
            Self::ByState { type_key } => type_key,
            Self::AttrPresence { attr } => attr,
            Self::SetPresence { set_key } => set_key,
        }
    }
}

impl PredicateForm {
    /// The form's name; its fields are the columns of the `rules` table that
    /// are not null for it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::AttrCmp { .. } => "attr_cmp",
            Self::AttrPresent { .. } => "attr_present",
            Self::CellCountGte { .. } => "cell_count_gte",
            Self::CellFieldCountGte { .. } => "cell_field_count_gte",
            Self::LatestCmp { .. } => "latest_cmp",
            Self::EpochGte { .. } => "epoch_gte",
            Self::ChildrenState { .. } => "children_state",
            Self::SetMember { .. } => "set_member",
            Self::StrEq { .. } => "str_eq",
            Self::StrPrefix { .. } => "str_prefix",
        }
    }
}

/// The other way: the token back to its value (SPEC-02 §12.33). `None` for
/// anything else — the caller names what it got.
impl ModelClass {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "finalizing" => Some(Self::Finalizing),
            "endless" => Some(Self::Endless),
            _ => None,
        }
    }
}

impl SetKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "scalar" => Some(Self::ScalarSet),
            "table" => Some(Self::TableSet),
            _ => None,
        }
    }
}

impl Density {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "dense" => Some(Self::Dense),
            "sparse" => Some(Self::Sparse),
            _ => None,
        }
    }
}

impl AxisKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "ordinal" => Some(Self::Ordinal),
            "temporal" => Some(Self::Temporal),
            _ => None,
        }
    }
}

impl Monotonicity {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "none" => Some(Self::None),
            "increasing" => Some(Self::Increasing),
            "decreasing" => Some(Self::Decreasing),
            _ => None,
        }
    }
}

impl ActorClass {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "human" => Some(Self::Human),
            "agent" => Some(Self::Agent),
            "system" => Some(Self::System),
            "timer" => Some(Self::Timer),
            "guard" => Some(Self::Guard),
            _ => None,
        }
    }
}

impl Scope {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "read_subtree" => Some(Self::ReadSubtree),
            "write_structure" => Some(Self::WriteStructure),
            "write_attribute" => Some(Self::WriteAttribute),
            "invoke_action" => Some(Self::InvokeAction),
            "administer" => Some(Self::Administer),
            _ => None,
        }
    }
}

impl CmpOp {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "eq" => Some(Self::Eq),
            "ne" => Some(Self::Ne),
            "gt" => Some(Self::Gt),
            "gte" => Some(Self::Gte),
            "lt" => Some(Self::Lt),
            "lte" => Some(Self::Lte),
            _ => None,
        }
    }
}

impl Effect {
    /// The effect's kind by its name; `spawn` then needs `instance_of`.
    pub fn parse(name: &str, instance_of: Option<Key>) -> Option<Self> {
        match (name, instance_of) {
            ("spawn", Some(instance_of)) => Some(Self::Spawn { instance_of }),
            ("select_branch", None) => Some(Self::SelectBranch),
            ("cancel_siblings", None) => Some(Self::CancelSiblings),
            _ => None,
        }
    }
}

impl IndexKind {
    /// The kind by its name and the key it is declared on.
    pub fn parse(name: &str, on: Key) -> Option<Self> {
        match name {
            "by_state" => Some(Self::ByState { type_key: on }),
            "attr_presence" => Some(Self::AttrPresence { attr: on }),
            "set_presence" => Some(Self::SetPresence { set_key: on }),
            _ => None,
        }
    }
}

impl PredicateForm {
    /// The form's number, in declaration order (SPEC-02 §12.33).
    pub fn index(&self) -> u16 {
        match self {
            Self::AttrCmp { .. } => 0,
            Self::AttrPresent { .. } => 1,
            Self::CellCountGte { .. } => 2,
            Self::CellFieldCountGte { .. } => 3,
            Self::LatestCmp { .. } => 4,
            Self::EpochGte { .. } => 5,
            Self::ChildrenState { .. } => 6,
            Self::SetMember { .. } => 7,
            Self::StrEq { .. } => 8,
            Self::StrPrefix { .. } => 9,
        }
    }

    /// How many forms the registry holds.
    pub const COUNT: u16 = 10;
}
