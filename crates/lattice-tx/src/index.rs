//! Secondary indices (SPEC-01 §12; MANIFEST P14): the views of declared
//! IndexDefs — `by_state {type}`, `attr_presence {attr}`, `set_presence {set}`.
//!
//! - A view is a node set materialized for one declared IndexDef. It is a
//!   derived view, never journaled: the catalog holds the DEFINITION, the
//!   kernel derives the contents.
//! - One membership rule, two triggers. [`IndexStore::refresh`] re-derives a
//!   node's place in every view. A unit refreshes the nodes it touched
//!   (`EngineState` marks them on its one mutation path, `end_unit`
//!   refreshes); a rebuild is `refresh` over every node. Replay runs the same
//!   code, so a view rebuilt from the journal equals the live one by
//!   construction — "rebuild source = journal".
//! - Rebuilt in full at open (after parts → cells) and after every schema
//!   txn. Never persisted (BACKLOG ED-32): there are no index bytes to
//!   corrupt, and a view is never trusted across a restart.
//! - A selector is answered from a view when one is declared for it, and by
//!   scan otherwise. Both paths are tested equal; the kernel counts which one
//!   answered, so "index-backed" is an assertion, not a hope.

use crate::error::{TxError, invariant};
use lattice_core::ids::NodeId;
use lattice_engine::dispatch::Machine;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::IndexKind;
use lattice_schema::key::Key;
use std::collections::{BTreeMap, BTreeSet};

/// One declared IndexDef, materialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexView {
    /// `by_state {type_key}`: state code → live nodes of the type in that
    /// state. Every state of the type's model has a bucket, empty or not.
    ByState {
        type_key: Key,
        type_code: u16,
        states: BTreeMap<u8, BTreeSet<u32>>,
    },
    /// `attr_presence {attr}`: live nodes holding at least one cell.
    AttrPresence { attr: Key, nodes: BTreeSet<u32> },
    /// `set_presence {set_key}`: live nodes whose effective attribute sets
    /// (own or inherited, SPEC-01 §11) include the set.
    SetPresence { set_key: Key, nodes: BTreeSet<u32> },
}

impl IndexView {
    /// The IndexDef this view materializes.
    pub fn kind(&self) -> IndexKind {
        match self {
            Self::ByState { type_key, .. } => IndexKind::ByState {
                type_key: type_key.clone(),
            },
            Self::AttrPresence { attr, .. } => IndexKind::AttrPresence { attr: attr.clone() },
            Self::SetPresence { set_key, .. } => IndexKind::SetPresence {
                set_key: set_key.clone(),
            },
        }
    }

    /// Whether the view materializes exactly this IndexDef.
    pub fn is(&self, kind: &IndexKind) -> bool {
        &self.kind() == kind
    }

    /// Nodes of one state (`by_state` views only).
    pub fn in_state(&self, state: u8) -> Option<&BTreeSet<u32>> {
        match self {
            Self::ByState { states, .. } => states.get(&state),
            _ => None,
        }
    }

    /// Members (`attr_presence` / `set_presence` views only).
    pub fn nodes(&self) -> Option<&BTreeSet<u32>> {
        match self {
            Self::ByState { .. } => None,
            Self::AttrPresence { nodes, .. } | Self::SetPresence { nodes, .. } => Some(nodes),
        }
    }

    /// How many node entries the view holds.
    pub fn len(&self) -> usize {
        match self {
            Self::ByState { states, .. } => states.values().map(BTreeSet::len).sum(),
            Self::AttrPresence { nodes, .. } | Self::SetPresence { nodes, .. } => nodes.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Deterministic text, one line per bucket — the replay oracle's form.
    fn lines(&self) -> Vec<String> {
        let ids = |nodes: &BTreeSet<u32>| {
            nodes
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
        match self {
            Self::ByState {
                type_key, states, ..
            } => states
                .iter()
                .map(|(state, nodes)| format!("by_state {type_key} {state}=[{}]", ids(nodes)))
                .collect(),
            Self::AttrPresence { attr, nodes } => {
                vec![format!("attr_presence {attr} [{}]", ids(nodes))]
            }
            Self::SetPresence { set_key, nodes } => {
                vec![format!("set_presence {set_key} [{}]", ids(nodes))]
            }
        }
    }
}

/// How selectors were answered since this state was built.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexStats {
    /// `by_state` / `attr_presence` / `set_presence` selectors served from a
    /// declared view.
    pub from_index: u64,
    /// The same, served by scanning because no view is declared for them.
    pub by_scan: u64,
}

/// The declared IndexDef views of one database state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexStore {
    /// By IndexDef key — exactly the catalog's `indices`.
    views: BTreeMap<Key, IndexView>,
    /// Node-type code → its effective attribute sets (own, then inherited).
    effective_sets: BTreeMap<u16, BTreeSet<Key>>,
    rebuilds: u64,
}

impl IndexStore {
    /// No IndexDef is declared.
    pub fn is_empty(&self) -> bool {
        self.views.is_empty()
    }

    /// Views by IndexDef key, ascending.
    pub fn views(&self) -> &BTreeMap<Key, IndexView> {
        &self.views
    }

    /// The view materializing exactly this IndexDef, if one is declared.
    pub fn view(&self, kind: &IndexKind) -> Option<&IndexView> {
        self.views.values().find(|view| view.is(kind))
    }

    /// Full rebuilds since this state was built.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    /// Node entries across every view — the size of what a rebuild produced.
    pub fn entries(&self) -> usize {
        self.views.values().map(IndexView::len).sum()
    }

    /// Every view as deterministic text: `index <def key> <view line>`, by
    /// IndexDef key. Part of the replay oracle's state digest.
    pub fn render(&self) -> String {
        self.views
            .iter()
            .flat_map(|(key, view)| {
                view.lines()
                    .into_iter()
                    .map(move |line| format!("index {key} {line}"))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Build every declared view from the state. Called at open, once the
    /// cells are loaded, and after every applied schema txn — a schema txn
    /// may declare or drop an IndexDef, and it may re-key what a view is
    /// built over (state codes, attribute ids), so nothing is carried over.
    pub fn rebuild(&mut self, machine: &Machine, catalog: &Catalog) -> Result<(), TxError> {
        let mut views = BTreeMap::new();
        for (key, def) in &catalog.indices {
            let view = match &def.kind {
                IndexKind::ByState { type_key } => {
                    let type_code = machine.node_type_code(type_key).ok_or_else(|| {
                        invariant(format!(
                            "index `{key}`: node type `{type_key}` has no code in this epoch"
                        ))
                    })?;
                    let model = &catalog
                        .node_types
                        .get(type_key)
                        .ok_or_else(|| {
                            invariant(format!(
                                "index `{key}`: node type `{type_key}` is not declared"
                            ))
                        })?
                        .state_model;
                    let states = &catalog
                        .state_models
                        .get(model)
                        .ok_or_else(|| {
                            invariant(format!(
                                "index `{key}`: state model `{model}` is not declared"
                            ))
                        })?
                        .states;
                    let mut buckets = BTreeMap::new();
                    for (i, _) in states.iter().enumerate() {
                        buckets.insert(
                            u8::try_from(i)
                                .map_err(|_| invariant(format!("state {i} has no u8 code")))?,
                            BTreeSet::new(),
                        );
                    }
                    IndexView::ByState {
                        type_key: type_key.clone(),
                        type_code,
                        states: buckets,
                    }
                }
                IndexKind::AttrPresence { attr } => {
                    if machine.compiled_attr_id(attr).is_none() {
                        return Err(invariant(format!(
                            "index `{key}`: attribute `{attr}` has no compiled id"
                        )));
                    }
                    IndexView::AttrPresence {
                        attr: attr.clone(),
                        nodes: BTreeSet::new(),
                    }
                }
                IndexKind::SetPresence { set_key } => {
                    if !catalog.attr_sets.contains_key(set_key) {
                        return Err(invariant(format!(
                            "index `{key}`: attribute set `{set_key}` is not declared"
                        )));
                    }
                    IndexView::SetPresence {
                        set_key: set_key.clone(),
                        nodes: BTreeSet::new(),
                    }
                }
            };
            views.insert(key.clone(), view);
        }
        self.views = views;
        self.effective_sets = effective_sets(machine, catalog)?;
        self.rebuilds += 1;
        for node in 0..machine.arrays.len() as u32 {
            self.refresh(node, machine);
        }
        Ok(())
    }

    /// Re-derive one node's place in every view: out of all of them first,
    /// back in where the state now says it belongs. A dead node leaves every
    /// view; node ids are never reused, so nothing stale can return.
    pub fn refresh(&mut self, node: u32, machine: &Machine) {
        let id = NodeId(node);
        let alive = machine.arrays.is_alive(id);
        let type_code = machine.arrays.type_of(id);
        let state = machine.arrays.state_of(id);
        for view in self.views.values_mut() {
            match view {
                IndexView::ByState {
                    type_code: want,
                    states,
                    ..
                } => {
                    for bucket in states.values_mut() {
                        bucket.remove(&node);
                    }
                    if alive && type_code == *want {
                        states.entry(state).or_default().insert(node);
                    }
                }
                IndexView::AttrPresence { attr, nodes } => {
                    nodes.remove(&node);
                    if alive && machine.max_k(id, attr).is_some() {
                        nodes.insert(node);
                    }
                }
                IndexView::SetPresence { set_key, nodes } => {
                    nodes.remove(&node);
                    if alive
                        && self
                            .effective_sets
                            .get(&type_code)
                            .is_some_and(|sets| sets.contains(set_key))
                    {
                        nodes.insert(node);
                    }
                }
            }
        }
    }
}

/// Effective attribute sets of every node type — its own, then the ancestors'
/// up the type forest (SPEC-01 §11) — by node-type code.
pub fn effective_sets(
    machine: &Machine,
    catalog: &Catalog,
) -> Result<BTreeMap<u16, BTreeSet<Key>>, TxError> {
    let mut out = BTreeMap::new();
    for (type_key, node_type) in &catalog.node_types {
        let code = machine.node_type_code(type_key).ok_or_else(|| {
            invariant(format!("node type `{type_key}` has no code in this epoch"))
        })?;
        let mut sets = BTreeSet::new();
        let mut cur = Some((type_key, node_type));
        while let Some((_, node_type)) = cur {
            sets.extend(node_type.attribute_sets.iter().cloned());
            cur = node_type
                .parent_type
                .as_ref()
                .and_then(|parent| catalog.node_types.get(parent).map(|nt| (parent, nt)));
        }
        out.insert(code, sets);
    }
    Ok(out)
}
