//! Worklist propagation (ARCHITECTURE §5.1, T-204): after external events
//! (cell writes, state motions), derived state is recomputed to a monotone
//! fixpoint.
//!
//! Dirty items:
//! - `Cell(node, attr)` — a cell write; re-evaluates the node's requirement
//!   gates (read-set dirty tracking: the compiler's per-transition read-sets
//!   tell us which transitions depend on which attributes) and GUARD
//!   predicates on outgoing guard edges.
//! - `State(node)` — a state motion; drives GUARD edges (source reached
//!   sigma ⇒ fire tau on the target, author=guard) and MIRROR edges
//!   (target copies the source's state key).
//!
//! Confluence (P15): derivations are deterministic functions of the current
//! state and every motion is monotone (forward-only in finalizing models —
//! the FSM registry enforces it), so the fixpoint is unique and the worklist
//! processing ORDER cannot change the outcome. The property test in
//! `propagation_confluence.rs` proves permutation convergence over event
//! orderings.

use crate::dispatch::{DispatchError, EngineFact, Machine};
use crate::fsm::EngineError;
use lattice_core::ids::{AttrId, NodeId};
use lattice_schema::compile::Compiled;
use lattice_schema::entities::ActorClass;
use lattice_schema::key::Key;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A dirty item pulled from the write path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dirty {
    /// Cell write: (node, attr_id).
    Cell(NodeId, AttrId),
    /// State motion: node.
    State(NodeId),
    /// A lag elapsed on the node (SPEC-03 §9.12): every guard pointing at
    /// it is evaluated again.
    Lag(NodeId),
    /// A GUARD edge's lag elapsed (SPEC-01 §19 DEC-13): every guard the node
    /// is the SOURCE of is evaluated again.
    GuardLag(NodeId),
    /// A node's children changed — one moved, was created or was deleted:
    /// an aggregation over them (`children_state`, SPEC-01 §13) is an input of
    /// the node's guards, so those are evaluated again.
    Aggregation(NodeId),
}

#[derive(Debug)]
pub enum PropagateError {
    Dispatch(DispatchError),
}

impl fmt::Display for PropagateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PropagateError::Dispatch(e) => write!(f, "propagation dispatch: {e}"),
        }
    }
}

impl std::error::Error for PropagateError {}

impl From<DispatchError> for PropagateError {
    fn from(e: DispatchError) -> Self {
        PropagateError::Dispatch(e)
    }
}

/// Derived facts produced during propagation (journal-adjacent: guard-armed
/// actions and mirror motions are derivations — journaled for
/// observability, correctness-irrelevant per ARCHITECTURE §1).
#[derive(Debug, Clone, PartialEq)]
pub enum Derivation {
    /// GUARD fired `tau` on the target (author = guard).
    GuardFired {
        source: NodeId,
        target: NodeId,
        transition: Key,
        /// The target's motion: the state τ took it from, and to.
        from: Key,
        to: Key,
        /// The author the engine fired as.
        subject: String,
        /// The firing's spawns (DEC-11): derived state, created here, never
        /// journaled — replay's propagation creates the same ones.
        spawned: Vec<NodeId>,
        /// The siblings the firing cancelled.
        cancelled: Vec<Cancelled>,
    },
    /// MIRROR copied the source's state key to the target.
    Mirrored {
        source: NodeId,
        target: NodeId,
        state: Key,
        /// The state the target left (absent: it was in none the model names).
        from: Option<Key>,
    },
}

/// A sibling a firing cancelled: the reason, and its motion when the schema
/// declares one.
#[derive(Debug, Clone, PartialEq)]
pub struct Cancelled {
    pub node: NodeId,
    pub reason: String,
    pub from: Option<Key>,
    pub to: Option<Key>,
}

/// Inverted read-set index: attr_id → transition keys whose requirements
/// read it (from the compiler's `read_sets`).
pub fn invert_read_sets(compiled: &Compiled) -> BTreeMap<u16, Vec<Key>> {
    let mut index: BTreeMap<u16, Vec<Key>> = BTreeMap::new();
    for (tkey, mask) in &compiled.read_sets {
        for bit in 0..compiled.attr_count {
            if mask.test(bit) {
                index.entry(bit as u16).or_default().push(tkey.clone());
            }
        }
    }
    index
}

/// The propagation worklist over a [`Machine`].
#[derive(Clone)]
pub struct Propagator {
    pub machine: Machine,
    readers: BTreeMap<u16, Vec<Key>>,
    /// Attributes some GUARD predicate reads (DEC-13): a write to one makes
    /// the writing node's outgoing guards re-evaluate. Kept like `readers`.
    guard_readers: BTreeSet<AttrId>,
    queue: Vec<Dirty>,
    /// Derivations from the last quiesce (observability feed).
    pub derivations: Vec<Derivation>,
    rounds: u64,
}

impl Propagator {
    /// How many items wait on the worklist — its depth (SPEC-02 §11).
    pub fn worklist_depth(&self) -> usize {
        self.queue.len()
    }

    /// Takes the machine by value: the propagator is the sole owner while
    /// a batch is in flight (single-writer discipline, P15). Callers reach
    /// the machine through the public `machine` field.
    pub fn new(machine: Machine, compiled: &Compiled) -> Self {
        Self {
            machine,
            readers: invert_read_sets(compiled),
            guard_readers: BTreeSet::new(),
            queue: Vec::new(),
            derivations: Vec::new(),
            rounds: 0,
        }
    }

    /// A GUARD edge was added, removed or restored, or the epoch moved:
    /// recompute the attributes GUARD predicates read (rule → attrs is per
    /// epoch).
    pub fn note_guard_change(&mut self) {
        let compiled = self.machine.compiled_ref();
        let readers: BTreeSet<AttrId> = self
            .machine
            .guard_params
            .values()
            .filter_map(|g| g.params.predicate.as_ref())
            .filter_map(|rule| compiled.rule_attrs.get(rule))
            .flatten()
            .copied()
            .collect();
        self.guard_readers = readers;
    }

    /// Mark a cell write dirty.
    pub fn mark_cell(&mut self, node: NodeId, attr: &Key) -> Result<(), PropagateError> {
        let Some(AttrId(id)) = self.machine.compiled_attr_id(attr) else {
            return Err(DispatchError::UnknownNodeType { key: attr.clone() }.into());
        };
        self.queue.push(Dirty::Cell(node, AttrId(id)));
        Ok(())
    }

    /// Mark a state motion dirty.
    pub fn mark_state(&mut self, node: NodeId) {
        self.queue.push(Dirty::State(node));
    }

    /// Mark a lag elapsed on `node`: an armed guard blocked by its τ's lag
    /// is evaluated again and fires now (SPEC-01 §19 DEC-10 — "the moment
    /// the block clears").
    pub fn mark_lag(&mut self, node: NodeId) {
        self.queue.push(Dirty::Lag(node));
    }

    /// Mark a GUARD edge's lag elapsed on `source` (DEC-13): the guards it
    /// is the source of are evaluated again and fire if still armed.
    pub fn mark_guard_lag(&mut self, source: NodeId) {
        self.queue.push(Dirty::GuardLag(source));
    }

    /// Mark a node's children changed: its guards are evaluated again — a
    /// `children_state` requirement of one of them may have turned true
    /// (DEC-10: the moment the block clears).
    pub fn mark_aggregation(&mut self, parent: NodeId) {
        self.queue.push(Dirty::Aggregation(parent));
    }

    /// Move onto a new schema epoch: recompile the machine in place and
    /// rebuild the inverted read-set index (read-sets are per-epoch).
    pub fn recompile(
        &mut self,
        compiled: Compiled,
        catalog: &lattice_schema::catalog::Catalog,
        node_type_codes: &BTreeMap<Key, u16>,
    ) {
        self.readers = invert_read_sets(&compiled);
        self.machine
            .recompile_in_place(compiled, catalog, node_type_codes);
        self.note_guard_change();
    }

    /// Permute the pending queue (confluence test hook — processing order
    /// must not change the fixpoint, P15).
    pub fn reverse_queue(&mut self) {
        self.queue.reverse();
    }

    /// Process the worklist to quiescence. Deterministic pop order
    /// (LIFO of the arrival order — confluence makes it outcome-irrelevant;
    /// the fixed order keeps runs reproducible).
    pub fn quiesce(&mut self) -> Result<usize, PropagateError> {
        self.derivations.clear();
        let mut steps = 0usize;
        while let Some(item) = self.queue.pop() {
            self.rounds += 1;
            steps += 1;
            match item {
                Dirty::Cell(node, attr) => self.on_cell(node, attr)?,
                Dirty::State(node) => self.on_state(node)?,
                Dirty::Lag(node) => self.fire_incoming_guards(node)?,
                Dirty::GuardLag(node) => self.fire_outgoing_guards(node)?,
                Dirty::Aggregation(node) => self.fire_incoming_guards(node)?,
            }
        }
        Ok(steps)
    }

    fn on_cell(&mut self, node: NodeId, attr: AttrId) -> Result<(), PropagateError> {
        // Read-set dirty tracking (SPEC-01 §13): if NO transition's read-set
        // covers this attr, there is nothing to re-gate — skip the guard
        // scan entirely (the readers index drives the short-circuit).
        let readers = self.readers.get(&(attr.0)).map(Vec::as_slice);
        let transition_reads = readers.is_some_and(|keys| !keys.is_empty());
        if !transition_reads {
            // A GUARD predicate reading this cell (DEC-13) re-gates the
            // guards of the writing node — as a SOURCE — and nothing else.
            if self.guard_readers.contains(&attr) {
                return self.fire_outgoing_guards(node);
            }
            return Ok(());
        }
        // The transitions reading this attr re-gate for this node (live
        // index recomputation — node-local per SPEC §9).
        let _ = self.machine.enabled_actions(node)?;
        // A GUARD is evaluated whenever an input of its truth changes
        // (SPEC-01 §19 DEC-10): a σ-predicate reading this cell (the node as
        // source), or a requirement of τ reading it (the node as target).
        self.fire_outgoing_guards(node)?;
        self.fire_incoming_guards(node)
    }

    fn on_state(&mut self, node: NodeId) -> Result<(), PropagateError> {
        // MIRROR: outgoing mirror edges copy this node's state key.
        let mirror_targets: Vec<NodeId> = self
            .machine
            .arrays
            .dep_out_ids(node)
            .iter()
            .filter_map(|eid| self.machine.arrays.edge(*eid).map(|r| (r.kind, r.dst)))
            .filter(|(kind, _)| *kind == crate::dispatch::kinds::MIRROR)
            .map(|(_, dst)| dst)
            .collect();
        for target in mirror_targets {
            self.mirror_state(node, target)?;
        }
        // GUARD, both sides of the motion: the node's own state is (or is no
        // longer) a σ, and it may have moved into — or out of — the from-state
        // of a τ an armed guard would fire on it.
        self.fire_outgoing_guards(node)?;
        self.fire_incoming_guards(node)?;
        // And its PARENT's guards read an aggregation over its children.
        if let Some(parent) = self.machine.arrays.parent_of(node) {
            self.queue.push(Dirty::Aggregation(parent));
        }
        Ok(())
    }

    /// GUARD, source side: the node's state is σ (or a σ-predicate reading a
    /// cell it just wrote holds) → fire τ on each guarded target.
    fn fire_outgoing_guards(&mut self, source: NodeId) -> Result<(), PropagateError> {
        let targets: Vec<NodeId> = self
            .machine
            .arrays
            .dep_out_ids(source)
            .iter()
            .filter_map(|eid| self.machine.arrays.edge(*eid).map(|r| (r.kind, r.dst)))
            .filter(|(kind, _)| *kind == crate::dispatch::kinds::GUARD)
            .map(|(_, dst)| dst)
            .collect();
        for target in targets {
            self.fire_guard_if_armed(source, target)?;
        }
        Ok(())
    }

    /// GUARD, target side: the node moved, or a cell τ's requirements read was
    /// written — every armed guard pointing at it is evaluated again, so a
    /// guard blocked at arming by unmet requirements (or by its from-state)
    /// fires the moment they no longer block it (SPEC-01 §19 DEC-10).
    fn fire_incoming_guards(&mut self, target: NodeId) -> Result<(), PropagateError> {
        let sources: Vec<NodeId> = self
            .machine
            .arrays
            .dep_in_ids(target)
            .iter()
            .filter_map(|eid| self.machine.arrays.edge(*eid).map(|r| (r.kind, r.src)))
            .filter(|(kind, _)| *kind == crate::dispatch::kinds::GUARD)
            .map(|(_, src)| src)
            .collect();
        for source in sources {
            self.fire_guard_if_armed(source, target)?;
        }
        Ok(())
    }

    fn mirror_state(&mut self, source: NodeId, target: NodeId) -> Result<(), PropagateError> {
        let src_state_key = self.machine.state_key_of(source)?;
        // Read before the copy: what the target leaves is known only here.
        let from = self.machine.state_key_of(target).ok();
        match self.machine.set_state_by_key(target, &src_state_key) {
            Ok(()) => {
                self.derivations.push(Derivation::Mirrored {
                    source,
                    target,
                    state: src_state_key,
                    from,
                });
                // The mirror motion cascades: target state is now dirty.
                self.queue.push(Dirty::State(target));
                Ok(())
            }
            // Target's model has no matching state key: mirror skips (documented).
            Err(DispatchError::Engine(EngineError::UnknownState { .. })) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn fire_guard_if_armed(
        &mut self,
        source: NodeId,
        target: NodeId,
    ) -> Result<(), PropagateError> {
        // Resolve the guard edge params: sigma = source's CURRENT state key.
        // EVERY GUARD edge on the pair is its own guard (ED-40): σ, a
        // predicate, a lag and a τ each — evaluated one by one, in edge order.
        let edges: Vec<(u64, Key)> = self
            .machine
            .guard_edges(source, target)
            .map(|(aux, g)| (aux, g.params.tau.clone()))
            .collect();
        for (aux, tau) in edges {
            self.evaluate_guard(aux, source, target, &tau)?;
        }
        Ok(())
    }

    /// One GUARD edge, evaluated now (SPEC-01 §19 DEC-10 and DEC-13): the
    /// condition — σ on the source, and the predicate on the source if it
    /// has one; the arming — the first evaluation that finds it holding; the
    /// disarm — the first that finds it gone, forgetting the elapsed lag; the
    /// lag — counted from arming, its elapsing an evaluation point; then τ.
    fn evaluate_guard(
        &mut self,
        aux: u64,
        source: NodeId,
        target: NodeId,
        tau: &Key,
    ) -> Result<(), PropagateError> {
        let now = self.machine.logical_us();
        if !self.machine.guard_condition_holds(aux)? {
            self.machine.disarm_guard(aux);
            return Ok(()); // not armed — and no longer waiting
        }
        if self.machine.guard_waits_for_lag(aux, now)? {
            return Ok(()); // armed, blocked by the edge's own lag
        }
        // Fire τ on the target, author = guard (derived motion — skips the
        // actor law, keeps requirement checks and τ's own lag).
        match self
            .machine
            .fire_derived(target, tau, ActorClass::Guard, String::from("guard"))
        {
            Ok(outcome) => {
                self.derivations.push(Derivation::GuardFired {
                    source,
                    target,
                    transition: tau.clone(),
                    from: outcome.from.clone(),
                    to: outcome.to.clone(),
                    subject: outcome.record.subject.clone(),
                    spawned: outcome
                        .engine_facts
                        .iter()
                        .filter_map(|f| match f {
                            EngineFact::AddVertex { node, .. } => Some(*node),
                            _ => None,
                        })
                        .collect(),
                    cancelled: outcome
                        .engine_facts
                        .iter()
                        .filter_map(|f| match f {
                            EngineFact::CancelSibling {
                                node,
                                reason,
                                from,
                                to,
                            } => Some(Cancelled {
                                node: *node,
                                reason: reason.clone(),
                                from: from.clone(),
                                to: to.clone(),
                            }),
                            _ => None,
                        })
                        .collect(),
                });
                self.queue.push(Dirty::State(target));
                Ok(())
            }
            // Unmet requirements mean the guard is armed but blocked — the
            // stall detector (T-206) reports it; not a propagation error.
            Err(DispatchError::RequirementsUnmet { .. }) => Ok(()),
            // Nor is τ's own lag: the guard is armed and waits for it
            // (DEC-12); the lag elapsing re-evaluates it (`mark_lag`).
            Err(DispatchError::LagNotElapsed { .. }) => Ok(()),
            Err(DispatchError::StateMismatch { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
