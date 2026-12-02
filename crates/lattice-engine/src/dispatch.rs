//! Transition/action dispatch (SPEC-01 §9, T-202): the engine's write path
//! for state motion.
//!
//! - **Requirements**: a transition is enabled iff all its NamedRules hold
//!   at evaluation; `REQUIREMENTS_UNMET` lists the failing rule keys and
//!   the live enabled-action index flips (SGT-9.1/9.2).
//! - **Actors**: non-empty actor classes ⇒ invokable by those classes;
//!   machine classes (system/timer/guard) never user-invokable.
//! - **Effects v1** (micro-decision 8): `spawn {instance_of}` — engine-
//!   authored child creation (journal AddVertex in the same txn);
//!   `select_branch` — cancels XOR siblings; `cancel_siblings` reuses the
//!   machinery. Cancellation reasons are recorded (SGT-9.6).
//! - **Terminals are absorbing** (R5): an action targeting a terminal-state
//!   node is rejected `TERMINAL` (SGT-9.7).
//! - **Action journal record**: `{lsn, node, transition, actor_class,
//!   subject, payload?, from, to}` — the only way state motion enters
//!   history. The engine emits the record; the sequencer assigns the LSN.
//!
//! Cell store: uniform `(node, attr, k) → (value, lsn, written_us)` —
//! scalar = column with fixed k=0 (SPEC-03 §9.1). `logical_us` is the
//! journal-time domain (P8: no wall clock) — the timer wheel (T-205)
//! advances it; cell staleness (`epoch_gte`) reads it.

use crate::algebra::{GuardParams, Kind, evaluate_incoming};
use crate::blockers::{Blocker, BlockerSet};
use crate::fsm::{EngineError, FsmRegistry};
use lattice_core::arrays::GraphArrays;
use lattice_core::ids::{AttrId, KeyIndex, Lsn, NodeId};
use lattice_core::value::Value;
use lattice_schema::catalog::Catalog;
use lattice_schema::compile::Compiled;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use std::collections::BTreeMap;
use std::fmt;

/// Edge-kind registry bytes (SPEC-01 §10 fixed order).
pub mod kinds {
    pub const AND: u8 = 1;
    pub const OR: u8 = 2;
    pub const KOFN: u8 = 3;
    pub const GUARD: u8 = 4;
    pub const INHIBIT: u8 = 5;
    pub const XOR: u8 = 6;
    pub const MIRROR: u8 = 7;
    pub const WEIGHTED: u8 = 8;
}

/// Journal-time domain (logical microseconds; timer wheel is the clock, P8).
type JournalUs = u64;

/// One stored cell: value + writing LSN + journal-time of the write.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredCell {
    pub value: Value,
    pub lsn: Lsn,
    pub written_us: JournalUs,
}

/// A GUARD edge as the machine holds it: its params, its source, and —
/// while its condition holds — the journal time it armed at (DEC-13). The
/// arming moment is machine-local state (BACKLOG ED-15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardState {
    pub source: NodeId,
    pub params: GuardParams,
    pub armed_us: Option<u64>,
}

/// The action journal record content (the sequencer assigns `lsn`).
#[derive(Debug, Clone, PartialEq)]
pub struct ActionRecord {
    pub lsn: Option<Lsn>,
    pub node: NodeId,
    pub transition: Key,
    pub actor_class: ActorClass,
    pub subject: String,
    pub payload: Option<Value>,
    pub from: Key,
    pub to: Key,
}

/// Engine-authored facts to journal in the SAME txn as the action.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineFact {
    /// spawn effect: AddVertex under the acting node, typed correctly.
    AddVertex {
        node: NodeId,
        parent: NodeId,
        node_type: Key,
    },
    /// select_branch/cancel_siblings: sibling cancelled with reason — and
    /// the motion it made when the schema declares one (`None`: none, or
    /// record-only).
    CancelSibling {
        node: NodeId,
        reason: String,
        from: Option<Key>,
        to: Option<Key>,
    },
}

/// Outcome of a dispatched action.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionOutcome {
    pub from: Key,
    pub to: Key,
    pub record: ActionRecord,
    pub engine_facts: Vec<EngineFact>,
    pub spawned: Option<NodeId>,
    pub cancelled: Vec<(NodeId, String)>,
}

/// One planned sibling cancellation: the reason, and `(to state, code)` when
/// a declared cancel motion exists (`None` = record-only).
pub type PlannedCancel = (NodeId, String, Option<(Key, u8)>);

/// Read-only result of [`Machine::check_action`]: everything the apply step
/// will do, resolved before anything is mutated.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionCheck {
    pub transition: Key,
    pub actor: ActorClass,
    pub from: Key,
    pub to: Key,
    /// SoA state code of `to` (declaration index in the model).
    pub to_code: u8,
    /// Spawn effects in order: `(instance_of, child type code)`.
    pub spawns: Vec<(Key, u16)>,
    /// Siblings the effects cancel (see [`PlannedCancel`]).
    pub cancels: Vec<PlannedCancel>,
}

/// Dispatch errors — wire code mapping happens at the protocol layer (M3).
#[derive(Debug, Clone, PartialEq)]
pub enum DispatchError {
    Engine(EngineError),
    UnknownTransition {
        key: Key,
    },
    UnknownNodeType {
        key: Key,
    },
    UnknownRule {
        key: Key,
    },
    /// A node id nothing ever applied (a rolled-back txn's, a forged one):
    /// an answer, never a panic.
    UnknownNode {
        node: NodeId,
    },
    /// Node's current state ≠ the transition's `from` (ORDER_CONFLICT family).
    StateMismatch {
        expected_from: Key,
        actual: Key,
    },
    /// Actor class not in the transition's invokable set.
    NotInvokable {
        transition: Key,
        actor: ActorClass,
    },
    /// R5: action targeting a terminal-state node.
    Terminal {
        state: Key,
    },
    /// SGT-9.1: requirements unmet — machine-readable failing list.
    RequirementsUnmet {
        failing: Vec<Key>,
    },
    /// select_branch: the selected branch is not XOR-connected to the node.
    NotABranch {
        node: NodeId,
        selected: NodeId,
    },
    /// select_branch: payload must carry the selected branch as NodeRef.
    MissingBranchSelection,
    /// SGT-9.4: the transition's lag has not elapsed since from-entry.
    LagNotElapsed {
        transition: Key,
        lag_ms: u64,
    },
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DispatchError::Engine(e) => write!(f, "{e}"),
            DispatchError::UnknownTransition { key } => write!(f, "unknown transition `{key}`"),
            DispatchError::UnknownNodeType { key } => write!(f, "unknown node type `{key}`"),
            DispatchError::UnknownRule { key } => write!(f, "unknown rule `{key}`"),
            DispatchError::UnknownNode { node } => write!(f, "unknown node {}", node.0),
            DispatchError::StateMismatch {
                expected_from,
                actual,
            } => {
                write!(
                    f,
                    "state mismatch: transition fires from `{expected_from}`, node is `{actual}`"
                )
            }
            DispatchError::NotInvokable { transition, actor } => {
                write!(
                    f,
                    "transition `{transition}` is not invokable by actor {actor:?}"
                )
            }
            DispatchError::Terminal { state } => {
                write!(
                    f,
                    "TERMINAL: node is in terminal state `{state}` — absorbing"
                )
            }
            DispatchError::RequirementsUnmet { failing } => {
                write!(
                    f,
                    "REQUIREMENTS_UNMET: {}",
                    failing
                        .iter()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            DispatchError::NotABranch { node, selected } => {
                write!(
                    f,
                    "node {selected} is not an XOR branch of decision node {node}"
                )
            }
            DispatchError::LagNotElapsed { transition, lag_ms } => {
                write!(
                    f,
                    "transition `{transition}` lag {lag_ms}ms not elapsed since state entry"
                )
            }
            DispatchError::MissingBranchSelection => {
                write!(
                    f,
                    "select_branch effect requires the selected branch as payload NodeRef"
                )
            }
        }
    }
}

impl std::error::Error for DispatchError {}

impl From<EngineError> for DispatchError {
    fn from(e: EngineError) -> Self {
        DispatchError::Engine(e)
    }
}

/// ArrayError → EngineError bridging (structural ops inside effects).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineErrorBridge {}

/// The semantics-engine runtime: arrays + FSM + cells + compiled epoch.
/// `Clone` supports building fresh fixtures per property-test run.
#[derive(Clone)]
pub struct Machine {
    pub arrays: GraphArrays,
    pub fsm: FsmRegistry,
    compiled: Compiled,
    /// catalog.transitions (dispatch table).
    transitions: BTreeMap<Key, Transition>,
    /// catalog.rules (requirement predicates).
    rules: BTreeMap<Key, PredicateForm>,
    /// node_type key → u16 code (BTreeMap declaration order = deterministic).
    node_type_codes: BTreeMap<Key, u16>,
    /// node_type key → state model key.
    node_type_model: BTreeMap<Key, Key>,
    /// cells: (node, attr, k) → (value, lsn, written_us).
    cells: BTreeMap<(u32, u16, u64), StoredCell>,
    /// journal time (P8: only the timer wheel advances this).
    logical_us: JournalUs,
    /// cancellation reasons (observability; journal-adjacent record).
    cancellations: BTreeMap<u32, String>,
    /// GUARD edge params: edge_id → (sigma, tau). The edge rides in the
    /// arrays (kind = GUARD, aux = this map's key); params are schema-level
    /// references resolved at edge creation (SGT-10.3).
    /// GUARD edges by `aux` (the id the edge record carries): the params and
    /// the arming moment while the condition holds (SPEC-01 §19 DEC-13).
    pub guard_params: BTreeMap<u64, GuardState>,
    next_guard_param_id: u64,
    /// The timer wheel (P8: the only clock). Armed on state entry for
    /// transitions with timing; fired by `advance_time`.
    pub wheel: crate::timer::TimerWheel,
    /// Record attribute → its record type's field names in DECLARATION order
    /// (SPEC-01 §5: a field's position is its declared position).
    record_fields: BTreeMap<Key, Vec<Key>>,
}

impl Machine {
    pub fn new(arrays: GraphArrays, compiled: Compiled, catalog: &Catalog) -> Self {
        // Fresh fixtures: code = catalog declaration order. Databases use
        // [`Machine::with_type_codes`] with lineage-stable codes (the
        // enumeration order shifts when a type is added later).
        let mut node_type_codes = BTreeMap::new();
        for (i, ntk) in catalog.node_types.keys().enumerate() {
            node_type_codes.insert(ntk.clone(), i as u16);
        }
        Self::with_type_codes(arrays, compiled, catalog, &node_type_codes)
    }

    /// Build against explicit node-type codes. Codes are persisted per node
    /// in snapshots (SPEC-03 §3 `node_type[u16·V]`), so a database must hand
    /// in the lineage-stable assignment (`SchemaState::node_type_codes`) —
    /// never a per-epoch enumeration.
    pub fn with_type_codes(
        arrays: GraphArrays,
        compiled: Compiled,
        catalog: &Catalog,
        node_type_codes: &BTreeMap<Key, u16>,
    ) -> Self {
        let fsm = FsmRegistry::from_compiled(&compiled);
        let transitions: BTreeMap<Key, Transition> = catalog.transitions.clone();
        let rules: BTreeMap<Key, PredicateForm> = catalog
            .rules
            .iter()
            .map(|(k, r)| (k.clone(), r.form.clone()))
            .collect();
        let node_type_model: BTreeMap<Key, Key> = catalog
            .node_types
            .iter()
            .map(|(ntk, nt)| (ntk.clone(), nt.state_model.clone()))
            .collect();
        Self {
            arrays,
            fsm,
            compiled,
            transitions,
            rules,
            node_type_codes: node_type_codes.clone(),
            node_type_model,
            cells: BTreeMap::new(),
            logical_us: 0,
            cancellations: BTreeMap::new(),
            guard_params: BTreeMap::new(),
            next_guard_param_id: 0,
            wheel: crate::timer::TimerWheel::new(),
            record_fields: catalog
                .attributes
                .iter()
                .filter_map(|(attr, def)| match &def.attr_type {
                    AttrType::Record(record) => catalog.records.get(record).map(|r| {
                        (
                            attr.clone(),
                            r.fields.iter().map(|(name, _)| name.clone()).collect(),
                        )
                    }),
                    _ => None,
                })
                .collect(),
        }
    }

    /// A record field's position is its DECLARATION order in the record type
    /// (SPEC-01 §5: "one bit per declared field position") — never derived
    /// from the field's key text.
    fn field_position(&self, attr: &Key, field: &Key) -> Option<usize> {
        self.record_fields
            .get(attr)?
            .iter()
            .position(|name| name == field)
    }

    /// Advance journal time and fire due timers (T-205 — P8: the wheel is
    /// the only clock).
    pub fn advance_time(&mut self, to_us: JournalUs) -> Vec<crate::timer::Due> {
        let due = self.wheel.advance(to_us);
        if to_us > self.logical_us {
            self.logical_us = to_us;
        }
        let mut fired = Vec::new();
        for d in due {
            match d.kind.clone() {
                crate::timer::TimerKind::Deadline { on_deadline } => {
                    // State mismatch (node already moved) drops silently;
                    // REQUIREMENTS_UNMET is observable, not fatal. Anything
                    // else is a schema/model bug surfaced loudly.
                    match self.fire_engine(
                        d.node,
                        &on_deadline,
                        ActorClass::Timer,
                        String::from("timer"),
                    ) {
                        Ok(_) => fired.push(d),
                        Err(DispatchError::StateMismatch { .. }) => {}
                        Err(DispatchError::RequirementsUnmet { .. }) => {}
                        Err(e) => panic!("timer deadline dispatch failed: {e}"),
                    }
                }
                other => fired.push(crate::timer::Due {
                    node: d.node,
                    transition: d.transition,
                    kind: other,
                    armed_us: d.armed_us,
                }),
            }
        }
        fired
    }

    /// Move journal time to `to_us` and hand back every timer that fell
    /// due — WITHOUT firing anything (SPEC-03 §9.12). The journal path is
    /// plan → journal → apply: the kernel plans the deadline firings on a
    /// scratch, journals them as timer-authored `ACTION` records after the
    /// `ADVANCE_TIME` record, and replay applies those records in order.
    pub fn advance_journal_time(&mut self, to_us: JournalUs) -> Vec<crate::timer::Due> {
        let due = self.wheel.advance(to_us);
        if to_us > self.logical_us {
            self.logical_us = to_us;
        }
        due
    }

    pub fn logical_us(&self) -> JournalUs {
        self.logical_us
    }

    /// Recovery (SPEC-03 §9.12): journal time IS the last `ADVANCE_TIME`
    /// record, so open restores it from the journal — forward only, like
    /// every other move of journal time.
    pub fn restore_logical_us(&mut self, to_us: JournalUs) {
        if to_us > self.logical_us {
            self.logical_us = to_us;
        }
    }

    /// Recovery (SPEC-03 §9.12): a cell's `written_us` is the journal time
    /// at its LSN — the last `ADVANCE_TIME` before it. Parts carry the LSN,
    /// the journal carries the times, so a reopened cell reads as fresh or
    /// as stale as it did live (`epoch_gte`).
    pub fn restore_written_us(&mut self, time_at: impl Fn(Lsn) -> JournalUs) {
        for cell in self.cells.values_mut() {
            cell.written_us = time_at(cell.lsn);
        }
    }

    /// A deleted node's timers die with it (SPEC-01 §9: a timer lives from
    /// entering a state; a dead node is in no state).
    pub fn cancel_timers(&mut self, node: NodeId) -> usize {
        self.wheel.cancel_node(node)
    }

    pub fn node_type_code(&self, key: &Key) -> Option<u16> {
        self.node_type_codes.get(key).copied()
    }

    pub fn node_type_key(&self, code: u16) -> Option<&Key> {
        self.node_type_codes
            .iter()
            .find(|(_, c)| **c == code)
            .map(|(k, _)| k)
    }

    /// Write one cell (R6/R7 validations land in T-207's validator suite).
    pub fn set_cell(
        &mut self,
        node: NodeId,
        attr: &Key,
        k: KeyIndex,
        value: Value,
        lsn: Lsn,
    ) -> Result<(), DispatchError> {
        let id = self
            .compiled
            .attr_ids
            .get(attr)
            .ok_or_else(|| DispatchError::UnknownNodeType { key: attr.clone() })?;
        let AttrId(id) = id;
        self.cells.insert(
            (node.0, *id, k.0),
            StoredCell {
                value,
                lsn,
                written_us: self.logical_us,
            },
        );
        Ok(())
    }

    /// Greatest k written for an attr on a node (R12 append gate).
    pub fn max_k(&self, node: NodeId, attr: &Key) -> Option<u64> {
        let id = self.compiled.attr_ids.get(attr)?;
        let AttrId(id) = id;
        self.cells
            .range((node.0, *id, 0)..=(node.0, *id, u64::MAX))
            .next_back()
            .map(|((_, _, k), _)| *k)
    }

    /// Latest cell of an attr on a node (greatest k).
    pub fn latest_cell(&self, node: NodeId, attr: &Key) -> Option<&StoredCell> {
        let id = self.compiled.attr_ids.get(attr)?;
        let AttrId(id) = id;
        self.cells
            .range((node.0, *id, 0)..=(node.0, *id, u64::MAX))
            .next_back()
            .map(|(_, cell)| cell)
    }

    /// Cells of an attr on a node, k-ascending.
    fn cells_of(&self, node: NodeId, attr: &Key) -> Vec<(u64, &StoredCell)> {
        let Some(AttrId(id)) = self.compiled.attr_ids.get(attr) else {
            return Vec::new();
        };
        self.cells
            .range((node.0, *id, 0)..=(node.0, *id, u64::MAX))
            .filter(|((_, a, _), _)| a == id)
            .map(|((_, _, k), cell)| (*k, cell))
            .collect()
    }

    /// Every stored cell as `(node, attr id, k)` → cell, in store order
    /// (node, attr, k ascending). Cells of deleted nodes stay in the store
    /// until a checkpoint — callers test liveness against the arrays.
    pub fn cells(&self) -> impl Iterator<Item = ((NodeId, AttrId, KeyIndex), &StoredCell)> {
        self.cells
            .iter()
            .map(|((node, attr, k), cell)| ((NodeId(*node), AttrId(*attr), KeyIndex(*k)), cell))
    }

    /// Live enabled-action index for a node: static action_index filtered by
    /// requirements actually holding right now (SGT-9.1/9.2).
    pub fn enabled_actions(&self, node: NodeId) -> Result<Vec<Key>, DispatchError> {
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let state_code = self.arrays.state_of(node);
        let model =
            self.compiled
                .models
                .get(&model_key)
                .ok_or_else(|| EngineError::UnknownModel {
                    model: model_key.clone(),
                })?;
        let Some((state_key, _, _)) = model.states.get(state_code as usize) else {
            return Err(corrupt_state_code(model_key.clone(), state_code));
        };
        let static_index = self
            .compiled
            .action_index
            .get(&(ntk.clone(), state_key.clone()))
            .cloned()
            .unwrap_or_default();
        let mut enabled = Vec::new();
        for tk in static_index {
            let t = &self.transitions[&tk];
            if t.requirements.iter().all(|r| self.eval_rule(r, node)) {
                enabled.push(tk);
            }
        }
        Ok(enabled)
    }

    /// Evaluate a NamedRule against a node's live state (SPEC-01 §13 forms).
    pub fn eval_rule(&self, rule: &Key, node: NodeId) -> bool {
        match self.rules.get(rule) {
            Some(form) => self.eval_predicate(form, node),
            None => false,
        }
    }

    fn eval_predicate(&self, form: &PredicateForm, node: NodeId) -> bool {
        match form {
            PredicateForm::AttrPresent { attr } => self.latest_cell(node, attr).is_some(),
            PredicateForm::AttrCmp { attr, op, value }
            | PredicateForm::LatestCmp { attr, op, value } => match self.latest_cell(node, attr) {
                Some(cell) => value_cmp(&cell.value, op, value),
                None => false,
            },
            PredicateForm::CellCountGte { attr, k } => {
                self.cells_of(node, attr).len() >= *k as usize
            }
            PredicateForm::CellFieldCountGte {
                attr,
                field,
                value,
                min,
            } => {
                // Count occurrences of `value` at the record's declared field
                // position across the attr's cells. A field the record type
                // does not declare never matches.
                let Some(target) = self.field_position(attr, field) else {
                    return false;
                };
                let mut count = 0usize;
                for (_, cell) in self.cells_of(node, attr) {
                    if let Value::Record(rec) = &cell.value
                        && let Some(v) = rec.get(target)
                        && v == value
                    {
                        count += 1;
                    }
                }
                count >= *min as usize
            }
            PredicateForm::EpochGte { attr, age_us } => match self.latest_cell(node, attr) {
                Some(cell) => self.logical_us.saturating_sub(cell.written_us) >= *age_us as u64,
                None => false,
            },
            PredicateForm::ChildrenState {
                success,
                expect_all,
            } => {
                let kids = self.arrays.children_of(node);
                if kids.is_empty() {
                    return false;
                }
                let mut hits = 0usize;
                for child in kids {
                    if self.child_in_terminal_class(*child, *success) {
                        hits += 1;
                    }
                }
                if *expect_all {
                    hits == kids.len()
                } else {
                    hits > 0
                }
            }
            PredicateForm::SetMember { attr, values } => match self.latest_cell(node, attr) {
                Some(cell) => values.iter().any(|v| v == &cell.value),
                None => false,
            },
            PredicateForm::StrEq { attr, value } => match self.latest_cell(node, attr) {
                Some(cell) => matches!(&cell.value, Value::Str(s) if s.as_ref() == value),
                None => false,
            },
            PredicateForm::StrPrefix { attr, value } => match self.latest_cell(node, attr) {
                Some(cell) => matches!(&cell.value, Value::Str(s) if s.as_ref().starts_with(value)),
                None => false,
            },
        }
    }

    /// Is `node`'s current state in the given terminal class?
    fn child_in_terminal_class(&self, node: NodeId, success: bool) -> bool {
        let type_code = self.arrays.type_of(node);
        let Some(ntk) = self.node_type_key(type_code) else {
            return false;
        };
        let Some(model_key) = self.node_type_model.get(ntk) else {
            return false;
        };
        let Some(model) = self.compiled.models.get(model_key) else {
            return false;
        };
        let code = self.arrays.state_of(node) as usize;
        let Some((_, success_terminal, failure_terminal)) = model.states.get(code) else {
            return false;
        };
        if success {
            *success_terminal
        } else {
            *failure_terminal
        }
    }

    /// Dispatch one action (SPEC-01 §9): check → apply. Every check runs
    /// before the first mutation, so a rejected action never leaves partial
    /// effects behind.
    pub fn apply_action(
        &mut self,
        node: NodeId,
        transition_key: &Key,
        actor: ActorClass,
        subject: impl Into<String>,
        payload: Option<Value>,
    ) -> Result<ActionOutcome, DispatchError> {
        let check = self.check_action(node, transition_key, actor, payload.as_ref())?;
        self.apply_checked(node, check, subject.into(), payload)
    }

    /// Apply a JOURNALED action (SPEC-01 §9: "a fired transition appends an
    /// Action journal record"). A user or agent author goes through
    /// [`Self::apply_action`]; an engine author — `timer` (SPEC-03 §9.12) —
    /// goes through the derived path with no actor gate: the engine fires
    /// `on_deadline` whatever actors that transition declares.
    pub fn apply_journaled(
        &mut self,
        node: NodeId,
        transition_key: &Key,
        actor: ActorClass,
        subject: impl Into<String>,
        payload: Option<Value>,
    ) -> Result<ActionOutcome, DispatchError> {
        match actor {
            ActorClass::Human | ActorClass::Agent => {
                self.apply_action(node, transition_key, actor, subject, payload)
            }
            ActorClass::System | ActorClass::Timer | ActorClass::Guard => {
                self.fire_engine(node, transition_key, actor, subject)
            }
        }
    }

    /// Read-only pre-flight of an action: every check `apply_action` performs
    /// and nothing else. The kernel validates through this before it journals
    /// (plan → journal → apply), so a record is only written for an action
    /// that will apply.
    pub fn check_action(
        &self,
        node: NodeId,
        transition_key: &Key,
        actor: ActorClass,
        payload: Option<&Value>,
    ) -> Result<ActionCheck, DispatchError> {
        let t = self
            .transitions
            .get(transition_key)
            .ok_or_else(|| DispatchError::UnknownTransition {
                key: transition_key.clone(),
            })?
            .clone();

        // Actor law (SPEC-01 §9): invokable iff actor ∈ actors (non-empty).
        if !t.actors.contains(&actor) {
            return Err(DispatchError::NotInvokable {
                transition: transition_key.clone(),
                actor,
            });
        }
        self.check_ungated(node, transition_key, actor, payload)
    }

    /// Every check of an action but the actor law: state match, terminal,
    /// requirements, the lag gate, the FSM motion and the effects, resolved
    /// before anything is mutated. Invocations reach it through
    /// [`Self::check_action`]; the engine's own firings — a deadline, a guard
    /// — go straight to it (SPEC-01 §19 DEC-11: effects apply to every
    /// firing, whoever fires it). An engine firing carries no payload.
    fn check_ungated(
        &self,
        node: NodeId,
        transition_key: &Key,
        actor: ActorClass,
        payload: Option<&Value>,
    ) -> Result<ActionCheck, DispatchError> {
        let t = self
            .transitions
            .get(transition_key)
            .ok_or_else(|| DispatchError::UnknownTransition {
                key: transition_key.clone(),
            })?
            .clone();

        // Node type/model resolution.
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        if model_key != t.model {
            return Err(DispatchError::UnknownTransition {
                key: transition_key.clone(),
            });
        }

        // Current state (SoA u8) → key; R5 terminal absorption; from-match.
        let state_code = self.arrays.state_of(node);
        let model =
            self.compiled
                .models
                .get(&model_key)
                .ok_or_else(|| EngineError::UnknownModel {
                    model: model_key.clone(),
                })?;
        let Some((actual, success_terminal, failure_terminal)) =
            model.states.get(state_code as usize)
        else {
            return Err(corrupt_state_code(model_key.clone(), state_code));
        };
        if &t.from != actual {
            return Err(DispatchError::StateMismatch {
                expected_from: t.from.clone(),
                actual: actual.clone(),
            });
        }
        if *success_terminal || *failure_terminal {
            return Err(DispatchError::Terminal {
                state: actual.clone(),
            });
        }

        // Requirements (SGT-9.1): failing list is machine-readable.
        let failing: Vec<Key> = t
            .requirements
            .iter()
            .filter(|r| !self.eval_rule(r, node))
            .cloned()
            .collect();
        if !failing.is_empty() {
            return Err(DispatchError::RequirementsUnmet { failing });
        }

        // Lag gate (SGT-9.4): the transition MAY fire no earlier than
        // from-entry + lag_ms.
        if let Some(lag) = t.timing.lag_ms
            && !self.wheel.lag_ok(node, transition_key, self.logical_us)
        {
            return Err(DispatchError::LagNotElapsed {
                transition: transition_key.clone(),
                lag_ms: lag,
            });
        }
        // FSM motion (declared-only, ranks, absorbing — T-201).
        let allowed = self.fsm.check_motion(&model_key, &t.from, &t.to)?;

        let mut check = ActionCheck {
            transition: transition_key.clone(),
            actor,
            from: allowed.from.key.clone(),
            to: allowed.to.key.clone(),
            to_code: allowed.to.code,
            spawns: Vec::new(),
            cancels: Vec::new(),
        };

        // Effects: resolved here, applied by `apply_checked`.
        for effect in &t.effects {
            match effect {
                Effect::Spawn { instance_of } => {
                    let child_type_code = self.node_type_code(instance_of).ok_or_else(|| {
                        DispatchError::UnknownNodeType {
                            key: instance_of.clone(),
                        }
                    })?;
                    check.spawns.push((instance_of.clone(), child_type_code));
                }
                Effect::SelectBranch => {
                    // The selected branch rides in the payload as NodeRef.
                    let Some(Value::NodeRef(selected)) = payload else {
                        return Err(DispatchError::MissingBranchSelection);
                    };
                    let selected = *selected;
                    let (_kept, others) = self.xor_branches_of(node, selected)?;
                    for sibling in others {
                        let reason = format!("select_branch: {selected:?} chosen over {sibling:?}");
                        match self.plan_cancel_motion(sibling)? {
                            Some((to, code)) => {
                                check.cancels.push((sibling, reason, Some((to, code))))
                            }
                            // No declared cancel path: record-only (observable).
                            None => check.cancels.push((
                                sibling,
                                format!("{reason} (no declared cancel motion)"),
                                None,
                            )),
                        }
                    }
                }
                Effect::CancelSiblings => {
                    // Cancel ALL XOR siblings of the acting node's decision
                    // parent (reuses select_branch machinery, micro-dec 8).
                    for sibling in self.xor_siblings_via_parents(node) {
                        let reason = format!("cancel_siblings: superseded by {node:?}");
                        if let Some((to, code)) = self.plan_cancel_motion(sibling)? {
                            check.cancels.push((sibling, reason, Some((to, code))));
                        }
                    }
                }
            }
        }

        // Every spawn consumes one node id; refuse before journaling.
        let needed = u64::from(self.arrays.id_space().watermark()) + check.spawns.len() as u64;
        if needed >= u64::from(lattice_core::ids::NO_PARENT) {
            return Err(DispatchError::Engine(EngineError::Arrays(
                lattice_core::arrays::ArrayError::IdSpace(
                    lattice_core::ids::IdSpaceError::Exhausted,
                ),
            )));
        }
        Ok(check)
    }

    /// Apply a checked action — mutations only. Infallible for any action
    /// that passed [`Machine::check_action`]; the kernel treats an error here
    /// as a post-sequencing fault.
    fn apply_checked(
        &mut self,
        node: NodeId,
        check: ActionCheck,
        subject: String,
        payload: Option<Value>,
    ) -> Result<ActionOutcome, DispatchError> {
        let mut engine_facts = Vec::new();
        let mut spawned = None;
        let mut cancelled = Vec::new();
        for (instance_of, child_type_code) in &check.spawns {
            let child = self
                .arrays
                .add_child(node, *child_type_code)
                .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
            self.initialize_node(child)?;
            engine_facts.push(EngineFact::AddVertex {
                node: child,
                parent: node,
                node_type: instance_of.clone(),
            });
            if spawned.is_none() {
                spawned = Some(child);
            }
        }
        for (sibling, reason, motion) in &check.cancels {
            // The sibling's motion, read where it is made (SPEC-02 §12.34:
            // an event's references are pinned at emission).
            let from = motion
                .as_ref()
                .and_then(|_| self.state_key_of(*sibling).ok());
            if let Some((_, code)) = motion {
                self.arrays
                    .set_state(*sibling, *code)
                    .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
            }
            cancelled.push((*sibling, reason.clone()));
            engine_facts.push(EngineFact::CancelSibling {
                node: *sibling,
                reason: reason.clone(),
                from,
                to: motion.as_ref().map(|(state, _)| state.clone()),
            });
        }

        // State motion (the ONLY state write — P2).
        self.arrays
            .set_state(node, check.to_code)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
        self.rearm_timers(node, &check.to)?;

        let record = ActionRecord {
            lsn: None, // sequencer assigns (tx layer)
            node,
            transition: check.transition.clone(),
            actor_class: check.actor,
            subject,
            payload,
            from: check.from.clone(),
            to: check.to.clone(),
        };
        Ok(ActionOutcome {
            from: check.from,
            to: check.to,
            record,
            engine_facts,
            spawned,
            cancelled,
        })
    }

    /// XOR branches of a decision node: dsts of outgoing XOR edges.
    fn xor_branches_of(
        &self,
        decision: NodeId,
        selected: NodeId,
    ) -> Result<(bool, Vec<NodeId>), DispatchError> {
        let mut targets = Vec::new();
        for eid in self.arrays.dep_out_ids(decision) {
            if let Some(rec) = self.arrays.edge(*eid)
                && rec.kind == kinds::XOR
            {
                targets.push(rec.dst);
            }
        }
        if !targets.contains(&selected) {
            return Err(DispatchError::NotABranch {
                node: decision,
                selected,
            });
        }
        let others: Vec<NodeId> = targets.into_iter().filter(|t| *t != selected).collect();
        Ok((true, others))
    }

    /// Siblings connected to `node` through a shared decision parent via XOR.
    fn xor_siblings_via_parents(&self, node: NodeId) -> Vec<NodeId> {
        let mut siblings = Vec::new();
        for eid in self.arrays.dep_in_ids(node) {
            if let Some(rec) = self.arrays.edge(*eid)
                && rec.kind == kinds::XOR
            {
                let parent = rec.src;
                for eid2 in self.arrays.dep_out_ids(parent) {
                    if let Some(rec2) = self.arrays.edge(*eid2)
                        && rec2.kind == kinds::XOR
                        && rec2.dst != node
                        && !siblings.contains(&rec2.dst)
                    {
                        siblings.push(rec2.dst);
                    }
                }
            }
        }
        siblings
    }

    /// Plan a sibling's cancellation: find a declared motion from its current
    /// state to a failure terminal and validate it through the FSM. Returns
    /// the target state key and code; `None` when no declared cancel path
    /// exists (read-only — the caller applies the motion).
    fn plan_cancel_motion(&self, sibling: NodeId) -> Result<Option<(Key, u8)>, DispatchError> {
        let type_code = self.arrays.type_of(sibling);
        let Some(ntk) = self.node_type_key(type_code) else {
            return Ok(None);
        };
        let model_key = self.node_type_model[ntk].clone();
        let state_code = self.arrays.state_of(sibling);
        let Some(model) = self.compiled.models.get(&model_key) else {
            return Ok(None);
        };
        let Some((cur, _, _)) = model.states.get(state_code as usize) else {
            return Ok(None); // stale state code after schema evolution: nothing to cancel
        };
        // any declared motion from current state to a failure terminal
        let mut cancel_to: Option<Key> = None;
        for (from, to) in model.motions.keys() {
            if from == cur
                && let Some((_, _, failure_terminal)) =
                    model.states.iter().find(|(k, _, _)| k == to)
                && *failure_terminal
            {
                cancel_to = Some(to.clone());
                break;
            }
        }
        let Some(to) = cancel_to else { return Ok(None) };
        let allowed = self.fsm.check_motion(&model_key, cur, &to)?;
        Ok(Some((to, allowed.to.code)))
    }

    pub fn cancellation_reason(&self, node: NodeId) -> Option<&String> {
        self.cancellations.get(&node.0)
    }

    /// Compiled attr id lookup (propagation read-set indexing).
    pub fn compiled_attr_id(&self, key: &Key) -> Option<AttrId> {
        self.compiled.attr_ids.get(key).copied()
    }

    /// Read-only access to the compiled epoch (read-set inversion etc.).
    pub fn compiled_ref(&self) -> &Compiled {
        &self.compiled
    }

    /// Rebuild against a NEW compiled epoch, preserving live runtime state
    /// (arrays, cells, journal time, timers, guard params). This is the
    /// per-epoch recompile path (ARCHITECTURE §7): the machine is
    /// reconstructed, live facts ride across untouched.
    pub fn recompile(self, compiled: Compiled, catalog: &Catalog) -> Self {
        let mut codes = BTreeMap::new();
        for (i, ntk) in catalog.node_types.keys().enumerate() {
            codes.insert(ntk.clone(), i as u16);
        }
        self.recompile_with_type_codes(compiled, catalog, &codes)
    }

    /// Per-epoch recompile with explicit (lineage-stable) node-type codes —
    /// the form databases use (see [`Machine::with_type_codes`]).
    pub fn recompile_with_type_codes(
        mut self,
        compiled: Compiled,
        catalog: &Catalog,
        node_type_codes: &BTreeMap<Key, u16>,
    ) -> Self {
        self.recompile_in_place(compiled, catalog, node_type_codes);
        self
    }

    /// In-place per-epoch recompile: live facts (arrays, cells, journal time,
    /// timers, guard params) ride across untouched; dispatch tables, rules and
    /// the compiled epoch are rebuilt. No clone of the live state.
    pub fn recompile_in_place(
        &mut self,
        compiled: Compiled,
        catalog: &Catalog,
        node_type_codes: &BTreeMap<Key, u16>,
    ) {
        let arrays = std::mem::replace(
            &mut self.arrays,
            GraphArrays::new(lattice_core::ids::NodeIdSpace::new()),
        );
        let cells = std::mem::take(&mut self.cells);
        let logical_us = self.logical_us;
        let wheel = std::mem::take(&mut self.wheel);
        let guard_params = std::mem::take(&mut self.guard_params);
        let next_guard_param_id = self.next_guard_param_id;
        *self = Machine::with_type_codes(arrays, compiled, catalog, node_type_codes);
        self.cells = cells;
        self.logical_us = logical_us;
        self.wheel = wheel;
        self.guard_params = guard_params;
        self.next_guard_param_id = next_guard_param_id;
    }

    /// Drop every cell of a node — a deleted node's cells die with it
    /// (SPEC-03 §7 purge correctness), so live state, journal replay and a
    /// checkpoint restore all agree on what the store holds.
    pub fn drop_cells(&mut self, node: NodeId) -> usize {
        let before = self.cells.len();
        self.cells.retain(|(n, _, _), _| *n != node.0);
        before - self.cells.len()
    }

    /// Does any LIVE node hold a `node_ref` cell whose target is in
    /// `targets`? Returns the holding node. Linear over the cell store —
    /// the delete guard (SPEC-01 §3: deleting a referenced node is rejected
    /// `HAS_DEPENDENTS`).
    pub fn node_ref_holder(&self, targets: &std::collections::BTreeSet<NodeId>) -> Option<NodeId> {
        self.cells
            .iter()
            .find_map(|((node, _, _), cell)| match &cell.value {
                Value::NodeRef(t) if targets.contains(t) && self.arrays.is_alive(NodeId(*node)) => {
                    Some(NodeId(*node))
                }
                _ => None,
            })
    }

    /// Id the next vertex creation will allocate — a peek, no mutation. The
    /// kernel writes this id into the journal record before the record is
    /// applied, so the record is complete at sequencing time.
    pub fn peek_next_node_id(&self) -> NodeId {
        NodeId(self.arrays.id_space().watermark())
    }

    /// `aux` id the next GUARD edge will allocate — a peek, no mutation.
    pub fn peek_next_guard_aux(&self) -> u32 {
        self.next_guard_param_id as u32
    }

    /// Put a freshly created node into its model's `initial` state and arm
    /// the timers leaving that state (arming = entering the from-state,
    /// SPEC-01 §9). Creation is the first state entry.
    pub fn initialize_node(&mut self, node: NodeId) -> Result<(), DispatchError> {
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or(DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let model = self
            .compiled
            .models
            .get(&model_key)
            .ok_or(EngineError::UnknownModel {
                model: model_key.clone(),
            })?;
        let initial = model.initial.clone();
        let Some(code) = model
            .states
            .iter()
            .position(|(k, _, _)| *k == initial)
            .map(|i| i as u8)
        else {
            return Err(corrupt_state_code(model_key, 0));
        };
        self.arrays
            .set_state(node, code)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
        self.rearm_timers(node, &initial)
    }

    /// Remove a dependency edge together with its GUARD params (the params
    /// are keyed by the edge's `aux` id — they must not outlive the edge).
    pub fn remove_edge(&mut self, eid: lattice_core::ids::EdgeId) -> Result<(), DispatchError> {
        let aux = self
            .arrays
            .edge(eid)
            .map(|r| r.aux)
            .ok_or(DispatchError::Engine(EngineError::Arrays(
                lattice_core::arrays::ArrayError::EdgeNotFound(eid),
            )))?;
        let source = self
            .arrays
            .edge(eid)
            .map(|r| r.src)
            .ok_or(DispatchError::Engine(EngineError::Arrays(
                lattice_core::arrays::ArrayError::EdgeNotFound(eid),
            )))?;
        self.arrays
            .remove_edge(eid)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
        if let Some(g) = self.guard_params.remove(&(aux as u64)) {
            // The edge is gone: so is its lag marker (keyed on the source).
            self.wheel.cancel_guard_lag(source, &g.params.tau, aux);
        }
        Ok(())
    }

    /// Recovery: restore a GUARD edge's params from its journal record and
    /// keep the `aux` allocator above every restored id (no reuse). The edge
    /// is not armed by this — it arms at its next evaluation.
    pub fn restore_guard_param(&mut self, aux: u32, source: NodeId, params: GuardParams) {
        self.guard_params.insert(
            aux as u64,
            GuardState {
                source,
                params,
                armed_us: None,
            },
        );
        if u64::from(aux) >= self.next_guard_param_id {
            self.next_guard_param_id = u64::from(aux) + 1;
        }
    }

    /// The timer wheel's entries — the facts a reopen restores (SPEC-03
    /// §9.12b).
    pub fn timer_facts(&self) -> Vec<crate::timer::TimerFact> {
        self.wheel.facts()
    }

    /// Restore the timer wheel from [`Self::timer_facts`]; a fact that does
    /// not decode is an invariant, never skipped.
    pub fn restore_timers(
        &mut self,
        facts: &[crate::timer::TimerFact],
    ) -> Result<(), DispatchError> {
        for (node, transition, kind, extra, armed_us, ms) in facts {
            self.wheel
                .restore(NodeId(*node), transition, *kind, extra, *armed_us, *ms)
                .map_err(|e| DispatchError::Engine(EngineError::Timers(e)))?;
        }
        Ok(())
    }

    /// Every GUARD edge's `aux` and arming moment, in aux order.
    pub fn guard_arming(&self) -> Vec<(u64, Option<JournalUs>)> {
        self.guard_params
            .iter()
            .map(|(aux, g)| (*aux, g.armed_us))
            .collect()
    }

    /// The machine's view of one GUARD edge.
    pub fn guard_state(&self, aux: u64) -> Option<&GuardState> {
        self.guard_params.get(&aux)
    }

    /// Every GUARD edge from `source` to `target`, in edge order (ED-40: a
    /// pair may carry several, and each is evaluated).
    pub fn guard_edges(
        &self,
        source: NodeId,
        target: NodeId,
    ) -> impl Iterator<Item = (u64, &GuardState)> {
        let dst = target;
        self.arrays
            .dep_out_ids(source)
            .iter()
            .filter_map(|eid| self.arrays.edge(*eid))
            .filter(move |rec| rec.kind == kinds::GUARD && rec.dst == dst)
            .filter_map(|rec| {
                self.guard_params
                    .get(&(rec.aux as u64))
                    .map(|g| (rec.aux as u64, g))
            })
    }

    /// Does the edge's condition hold on its source right now — σ, and the
    /// predicate if it has one (evaluated on the SOURCE, DEC-13)?
    pub fn guard_condition_holds(&self, aux: u64) -> Result<bool, DispatchError> {
        let Some(g) = self.guard_params.get(&aux) else {
            return Ok(false);
        };
        let in_sigma = self.state_key_of(g.source)? == g.params.sigma;
        let rule_holds = g
            .params
            .predicate
            .as_ref()
            .is_none_or(|rule| self.eval_rule(rule, g.source));
        Ok(in_sigma && rule_holds)
    }

    /// The edge's arming moment, if its condition holds and it has armed.
    pub fn guard_armed_us(&self, aux: u64) -> Option<u64> {
        self.guard_params.get(&aux)?.armed_us
    }

    /// The edge's remaining lag in ms (`0` once elapsed) — for `BLOCKERS`.
    pub fn guard_lag_remaining_ms(&self, aux: u64) -> Option<u64> {
        let g = self.guard_params.get(&aux)?;
        let armed = g.armed_us?;
        let lag_ms = g.params.lag_ms?;
        let fire_at = armed.saturating_add(lag_ms.saturating_mul(1_000));
        Some((fire_at.saturating_sub(self.logical_us)) / 1_000)
    }

    /// Arm the edge at `now` if it is not armed, and — while its lag runs —
    /// keep its marker on the wheel so the lag elapsing is an evaluation
    /// point (DEC-13). Returns `true` while the guard waits for its lag.
    pub fn guard_waits_for_lag(&mut self, aux: u64, now: u64) -> Result<bool, DispatchError> {
        let Some(g) = self.guard_params.get_mut(&aux) else {
            return Ok(false);
        };
        if g.armed_us.is_none() {
            g.armed_us = Some(now);
        }
        let (source, tau, armed) = (g.source, g.params.tau.clone(), g.armed_us.unwrap_or(now));
        match g.params.lag_ms {
            Some(lag_ms) if now < armed.saturating_add(lag_ms.saturating_mul(1_000)) => {
                self.wheel
                    .arm_guard_lag(source, &tau, aux as u32, lag_ms, armed);
                Ok(true)
            }
            Some(_) => {
                self.wheel.cancel_guard_lag(source, &tau, aux as u32);
                Ok(false)
            }
            None => Ok(false),
        }
    }

    /// The condition stopped holding: the edge forgets its arming and its
    /// lag marker — a later re-arming starts a fresh lag (DEC-13).
    pub fn disarm_guard(&mut self, aux: u64) {
        if let Some(g) = self.guard_params.get_mut(&aux) {
            g.armed_us = None;
            self.wheel
                .cancel_guard_lag(g.source, &g.params.tau, aux as u32);
        }
    }

    /// A node's current state KEY (SoA u8 → model declaration order).
    pub fn state_key_of(&self, node: NodeId) -> Result<Key, DispatchError> {
        if !self.arrays.is_alive(node) {
            return Err(DispatchError::UnknownNode { node });
        }
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let model = self.compiled.models.get(&model_key).ok_or_else(|| {
            DispatchError::Engine(EngineError::UnknownModel {
                model: model_key.clone(),
            })
        })?;
        let code = self.arrays.state_of(node) as usize;
        let Some((skey, _, _)) = model.states.get(code) else {
            return Err(corrupt_state_code(model_key.clone(), code as u8));
        };
        Ok(skey.clone())
    }

    /// Set a node's state by KEY (MIRROR: copies a state across models —
    /// skips when the target model has no matching state key).
    pub fn set_state_by_key(&mut self, node: NodeId, state_key: &Key) -> Result<(), DispatchError> {
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let code = self
            .compiled
            .models
            .get(&model_key)
            .and_then(|m| {
                m.states
                    .iter()
                    .position(|(k, _, _)| k == state_key)
                    .map(|i| i as u8)
            })
            .ok_or_else(|| EngineError::UnknownState {
                model: model_key,
                state: state_key.clone(),
            })?;
        self.arrays
            .set_state(node, code)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))
    }

    /// GUARD edge params resolved: does this guard edge (source → target)
    /// have sigma == source's current state? Returns tau if armed.
    pub fn guard_tau_for(&self, source: NodeId, target: NodeId, source_state: &Key) -> Option<Key> {
        self.guard_edges(source, target)
            .find(|(_, g)| &g.params.sigma == source_state)
            .map(|(_, g)| g.params.tau.clone())
    }

    /// Derived motion (author = guard/timer): skips the actor law (engine
    /// authors are not invokers), keeps requirement checks and FSM motion.
    pub fn fire_derived(
        &mut self,
        node: NodeId,
        transition_key: &Key,
        author: ActorClass,
        subject: impl Into<String>,
    ) -> Result<ActionOutcome, DispatchError> {
        let t = self
            .transitions
            .get(transition_key)
            .ok_or_else(|| DispatchError::UnknownTransition {
                key: transition_key.clone(),
            })?
            .clone();
        if !t.actors.is_empty() {
            // Derived motion fires ONLY engine-armed (empty-actor) transitions.
            return Err(DispatchError::NotInvokable {
                transition: transition_key.clone(),
                actor: author,
            });
        }
        self.fire_engine(node, transition_key, author, subject)
    }

    /// Fire a transition by the engine's own authority — no actor gate, no
    /// payload — with its effects (SPEC-01 §19 DEC-11): state match, terminal,
    /// requirements, the lag gate and the FSM motion through the same check an
    /// invocation goes through, then the same apply: spawns, sibling
    /// cancellations, the motion. The caller decides what the spawns are —
    /// journaled records after a timer's `ACTION`, or derived state for a
    /// guard.
    fn fire_engine(
        &mut self,
        node: NodeId,
        transition_key: &Key,
        author: ActorClass,
        subject: impl Into<String>,
    ) -> Result<ActionOutcome, DispatchError> {
        let check = self.check_ungated(node, transition_key, author, None)?;
        self.apply_checked(node, check, subject.into(), None)
    }

    /// After a state motion to `new_state_key`: cancel timers from the old
    /// state, arm timers for transitions leaving `new_state_key` that carry
    /// timing (SPEC-01 §9: arming = entering the from-state).
    fn rearm_timers(&mut self, node: NodeId, new_state_key: &Key) -> Result<(), DispatchError> {
        self.wheel.cancel_node(node);
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let now = self.logical_us;
        for (tk, t) in &self.transitions {
            if t.model == model_key && &t.from == new_state_key {
                if let Some(lag) = t.timing.lag_ms {
                    self.wheel
                        .arm_lag(node, tk, lag, now)
                        .map_err(|e| DispatchError::Engine(EngineError::Timers(e)))?;
                }
                if let (Some(deadline), Some(on_deadline)) =
                    (t.timing.deadline_ms, t.timing.on_deadline.clone())
                {
                    self.wheel
                        .arm_deadline(node, tk, deadline, &on_deadline, now)
                        .map_err(|e| DispatchError::Engine(EngineError::Timers(e)))?;
                }
            }
        }
        Ok(())
    }

    /// Register a GUARD edge with resolved params: creates the dependency
    /// edge (kind GUARD) and stores the params. Returns the aux id.
    pub fn add_guard_edge(
        &mut self,
        source: NodeId,
        target: NodeId,
        params: &GuardParams,
    ) -> Result<u32, DispatchError> {
        let aux = self.next_guard_param_id as u32;
        self.next_guard_param_id += 1;
        self.guard_params.insert(
            aux as u64,
            GuardState {
                source,
                params: params.clone(),
                armed_us: None,
            },
        );
        let eid = self
            .arrays
            .add_edge(source, target, crate::dispatch::kinds::GUARD, aux)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
        let _ = eid;
        Ok(aux)
    }

    /// Register a MIRROR edge.
    pub fn add_mirror_edge(&mut self, source: NodeId, target: NodeId) -> Result<(), DispatchError> {
        self.arrays
            .add_edge(source, target, crate::dispatch::kinds::MIRROR, 0)
            .map_err(|e| DispatchError::Engine(EngineError::Arrays(e)))?;
        Ok(())
    }
}

/// A state code outside the model's range after schema evolution — an
/// invariant violation surfaced loudly (never silently mapped).
fn corrupt_state_code(model: Key, code: u8) -> DispatchError {
    DispatchError::Engine(EngineError::Arrays(
        lattice_core::arrays::ArrayError::MalformedRaw {
            reason: format!("model `{model}`: state code {code} out of range"),
        },
    ))
}

fn unreachable_key() -> ! {
    panic!("neither fallback key parses — programmer error")
}

fn key_of_code(_code: u16) -> Key {
    Key::parse("__unknown_node_type__")
        .unwrap_or_else(|_| Key::parse("unknown_node_type").unwrap_or_else(|_| unreachable_key()))
}

/// Order-sensitive comparison for predicate forms (same-variant only; a
/// variant mismatch makes the comparison false — typed columns guarantee
/// homogeneity in practice).
fn value_cmp(actual: &Value, op: &CmpOp, expected: &Value) -> bool {
    use std::cmp::Ordering;
    let ord = match (actual, expected) {
        (Value::I64(a), Value::I64(b))
        | (Value::Timestamp(a), Value::Timestamp(b))
        | (Value::Duration(a), Value::Duration(b)) => a.cmp(b),
        (Value::F64(a), Value::F64(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        (Value::Str(a), Value::Str(b)) => a.as_ref().cmp(b.as_ref()),
        (Value::Enum(a), Value::Enum(b)) => a.cmp(b),
        (Value::Decimal(a), Value::Decimal(b)) => a.unscaled.cmp(&b.unscaled),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => return false,
    };
    match op {
        CmpOp::Eq => ord == Ordering::Equal,
        CmpOp::Ne => ord != Ordering::Equal,
        CmpOp::Gt => ord == Ordering::Greater,
        CmpOp::Gte => ord != Ordering::Less,
        CmpOp::Lt => ord == Ordering::Less,
        CmpOp::Lte => ord != Ordering::Greater,
    }
}

// silence: KeyIndex/Lsn used in cells API
#[allow(unused)]
fn _touches(k: KeyIndex, l: Lsn) {}

impl Machine {
    /// Compute the blocker set for one node: for each transition declared
    /// from the node's current state (invokable actions + guard-armed
    /// transitions), classify every reason it can't fire right now.
    /// Empty set = quiescent node (at least one action ready).
    pub fn blockers(&self, node: NodeId) -> Result<BlockerSet, DispatchError> {
        if !self.arrays.is_alive(node) {
            return Err(DispatchError::UnknownNodeType {
                key: Key::parse("unknown").unwrap_or_else(|_| unreachable_key()),
            });
        }
        let type_code = self.arrays.type_of(node);
        let ntk = self
            .node_type_key(type_code)
            .ok_or_else(|| DispatchError::UnknownNodeType {
                key: key_of_code(type_code),
            })?
            .clone();
        let model_key = self.node_type_model[&ntk].clone();
        let model = self.compiled.models.get(&model_key).ok_or_else(|| {
            DispatchError::Engine(crate::fsm::EngineError::UnknownModel {
                model: model_key.clone(),
            })
        })?;
        let code = self.arrays.state_of(node) as usize;
        let Some((cur_state, succ_t, fail_t)) = model.states.get(code) else {
            return Err(corrupt_state_code(model_key.clone(), code as u8));
        };
        let mut blockers = Vec::new();
        let _ = (succ_t, fail_t);

        // Every transition declared from the current state.
        for (tk, t) in &self.transitions {
            if t.model != model_key || &t.from != cur_state {
                continue;
            }
            // 1. Requirements (named failing rules).
            for r in &t.requirements {
                if !self.eval_rule(r, node) {
                    blockers.push(Blocker::UnmetRule {
                        transition: tk.clone(),
                        rule: r.clone(),
                    });
                }
            }
            // 2. Lag pending.
            if t.timing.lag_ms.is_some() && !self.wheel.lag_ok(node, tk, self.logical_us) {
                let fire_at = self.wheel.fire_at(node, tk).unwrap_or(0);
                let remaining = fire_at.saturating_sub(self.logical_us) / 1_000;
                blockers.push(Blocker::LagPending {
                    transition: tk.clone(),
                    remaining_ms: remaining,
                });
            }
            // 3. Deadline armed (informational — it fires on_deadline at expiry).
            if self.wheel.deadline_armed(node, tk) {
                // not a blocker per se; the deadline is the transition's own
                // SLA. Recorded only via PendingGuard below for guards.
            }
            // 4. Dependency algebra over incoming dependency edges:
            //    incoming edges of kinds AND/OR/KOFN/WEIGHTED from other
            //    nodes whose satisfaction feeds this transition's target...
            //    In the LatticeDB model, dependency edges feed a node's
            //    *satisfaction*, which guards read. For dispatch-level
            //    blockers we compute the node's own satisfaction deficits.
            let incoming = self.incoming_dependency_edges(node);
            if !incoming.is_empty() {
                let verdict = evaluate_incoming(&incoming, None);
                if verdict == crate::algebra::Verdict::NotSatisfied {
                    let (satisfied, total) = incoming
                        .iter()
                        .fold((0usize, 0usize), |(s, t), (_, sat, _)| {
                            (s + usize::from(*sat), t + 1)
                        });
                    let kind_name = incoming[0].0.name();
                    blockers.push(Blocker::DependencyDeficit {
                        transition: tk.clone(),
                        kind: kind_name,
                        satisfied,
                        required: total,
                    });
                }
            }
            // 5. GUARD edges targeting this node (DEC-13): pending while σ
            //    is unreached or its predicate does not hold; waiting while
            //    its lag runs.
            for eid in self.arrays.dep_in_ids(node) {
                let Some(rec) = self.arrays.edge(*eid) else {
                    continue;
                };
                if rec.kind != kinds::GUARD {
                    continue;
                }
                let aux = rec.aux as u64;
                let Some(g) = self.guard_params.get(&aux) else {
                    continue;
                };
                if g.params.tau != *tk {
                    continue;
                }
                let in_sigma = self
                    .state_key_of(rec.src)
                    .is_ok_and(|s| s == g.params.sigma);
                if !in_sigma {
                    blockers.push(Blocker::PendingGuard {
                        transition: tk.clone(),
                        source: rec.src,
                        sigma: g.params.sigma.clone(),
                    });
                    continue;
                }
                if let Some(rule) = &g.params.predicate
                    && !self.eval_rule(rule, rec.src)
                {
                    blockers.push(Blocker::PendingGuardRule {
                        transition: tk.clone(),
                        source: rec.src,
                        rule: rule.clone(),
                    });
                    continue;
                }
                if let Some(remaining_ms) = self.guard_lag_remaining_ms(aux)
                    && remaining_ms > 0
                {
                    blockers.push(Blocker::GuardLagPending {
                        transition: tk.clone(),
                        source: rec.src,
                        sigma: g.params.sigma.clone(),
                        remaining_ms,
                    });
                }
            }
            // 6. INHIBIT edges targeting this node (active inhibition).
            for eid in self.arrays.dep_in_ids(node) {
                let Some(rec) = self.arrays.edge(*eid) else {
                    continue;
                };
                if rec.kind != kinds::INHIBIT {
                    continue;
                }
                // activation: on_source_final | while_source_active — v1
                // core level: active when the source is NOT in a success
                // terminal (on_source_final) or alive at all (while_active).
                let src_state = self.state_key_of(rec.src).ok();
                let active = match src_state.as_ref() {
                    None => true,
                    Some(skey) => {
                        // success-terminal source stops inhibiting
                        !self.is_success_terminal(rec.src, skey)
                    }
                };
                if active {
                    blockers.push(Blocker::Inhibited {
                        transition: tk.clone(),
                        source: rec.src,
                        activation: "while_source_active",
                    });
                }
            }
        }
        Ok(BlockerSet { node, blockers })
    }

    fn incoming_dependency_edges(&self, node: NodeId) -> Vec<(Kind, bool, i128)> {
        let mut out = Vec::new();
        for eid in self.arrays.dep_in_ids(node) {
            let Some(rec) = self.arrays.edge(*eid) else {
                continue;
            };
            let Some(kind) = Kind::from_byte(rec.kind) else {
                continue;
            };
            // Satisfaction kinds ONLY (§10 rollup): AND/OR/KOFN/WEIGHTED.
            // GUARD/INHIBIT/XOR/MIRROR carry separate semantics and have
            // their own blocker classes — mixing them into the satisfaction
            // count would corrupt the deficit report (found by the
            // blockers test: guard+inhibit edges inflated required 2→4).
            if !matches!(kind, Kind::And | Kind::Or | Kind::Kofn | Kind::Weighted) {
                continue;
            }
            let satisfied = self
                .state_key_of(rec.src)
                .ok()
                .map(|s| self.is_success_terminal(rec.src, &s))
                .unwrap_or(false);
            out.push((kind, satisfied, 10_000i128));
        }
        out
    }

    fn is_success_terminal(&self, node: NodeId, state: &Key) -> bool {
        let type_code = self.arrays.type_of(node);
        let Some(ntk) = self.node_type_key(type_code) else {
            return false;
        };
        let Some(model_key) = self.node_type_model.get(ntk) else {
            return false;
        };
        let Some(model) = self.compiled.models.get(model_key) else {
            return false;
        };
        model
            .states
            .iter()
            .find(|(k, _, _)| k == state)
            .map(|(_, s, _)| *s)
            .unwrap_or(false)
    }
}
