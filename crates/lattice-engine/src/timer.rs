//! Timer wheel (SPEC-01 §9 timing, T-205; P8: the engine's ONLY clock).
//!
//! A transition's `timing {lag_ms?, deadline_ms?, on_deadline?}` drives two
//! timer classes, armed when a node ENTERS the transition's `from` state:
//! - **Lag**: the transition MAY fire no earlier than `from-entry + lag_ms`
//!   (guard lags, SLA slack). Dispatch consults the wheel (`lag_ok`) before
//!   allowing the motion (SGT-9.4).
//! - **Deadline**: if the transition has not fired by `from-entry +
//!   deadline_ms`, the engine fires `on_deadline` instead (typically to a
//!   failure terminal) with author = timer (SGT-9.3).
//!
//! Cancellation: when the node leaves the `from` state (any motion), both
//! timers become moot and are cancelled — a deadline firing after the
//! original fired is dropped at dispatch (StateMismatch), and this wheel
//! cancels eagerly to keep `advance` O(due).
//!
//! Time source: the wheel stores absolute journal-time (`logical_us`)
//! deadlines; `advance(now)` pops everything due. No wall clock anywhere.

use lattice_core::ids::NodeId;
use lattice_schema::key::Key;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What happens when a timer fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerKind {
    /// Eligibility marker: the transition MAY fire from this point.
    Lag,
    /// Deadline miss: fire the `on_deadline` transition instead.
    Deadline { on_deadline: Key },
    /// A GUARD edge's lag elapsed (SPEC-01 §19 DEC-13): the guard is
    /// evaluated again and fires if its condition still holds. Keyed on the
    /// SOURCE — where the condition is watched — and on the edge's `aux`, so
    /// two guards from one source never share an entry.
    GuardLag { aux: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimerEntry {
    node: NodeId,
    transition: Key,
    kind: TimerKind,
    armed_us: u64,
}

fn bad(what: &str) -> TimerError {
    TimerError::BadFact {
        reason: format!("a restored timer's {what} does not decode"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerError {
    /// Armed twice for the same (node, transition) without cancellation.
    AlreadyArmed { node: u32, transition: Key },
    /// Cancellation for a (node, transition) that has no timer — benign in
    /// the state-exit path but surfaced for explicit tests.
    NotArmed { node: u32, transition: Key },
    /// A fact from the sidecar that does not decode (SPEC-03 §9.12b).
    BadFact { reason: String },
}

impl fmt::Display for TimerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimerError::AlreadyArmed { node, transition } => {
                write!(
                    f,
                    "timer already armed for node {node} transition `{transition}`"
                )
            }
            TimerError::NotArmed { node, transition } => {
                write!(
                    f,
                    "no timer armed for node {node} transition `{transition}`"
                )
            }
            TimerError::BadFact { reason } => f.write_str(reason),
        }
    }
}

impl std::error::Error for TimerError {}

/// A due timer popped by [`TimerWheel::advance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub node: NodeId,
    pub transition: Key,
    pub kind: TimerKind,
    pub armed_us: u64,
}

/// A timer as a fact a reopen restores (SPEC-03 §9.12b): `(node,
/// transition, kind — 1 a lag, 2 a deadline, 3 a GUARD edge's lag — extra,
/// the on_deadline key or the edge's aux as 4 bytes, armed_us, ms)`.
pub type TimerFact = (u32, Key, u8, Vec<u8>, u64, u64);

/// Which of a transition's two timers an entry is — a transition may
/// declare BOTH a lag and a deadline, so they are indexed apart (ED-40).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TimerClass {
    Lag,
    Deadline,
    GuardLag { aux: u32 },
}

impl TimerKind {
    fn class(&self) -> TimerClass {
        match self {
            TimerKind::Lag => TimerClass::Lag,
            TimerKind::Deadline { .. } => TimerClass::Deadline,
            TimerKind::GuardLag { aux } => TimerClass::GuardLag { aux: *aux },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TimerWheel {
    /// fire_at_us → entries (BTreeMap = chronological pop).
    heap: BTreeMap<u64, Vec<TimerEntry>>,
    /// (node id, transition, timer class) → fire_at_us (cancellation index).
    index: BTreeMap<(u32, Key, TimerClass), u64>,
}

impl TimerWheel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm the lag timer: the transition MAY fire at `armed_us + lag_ms`.
    pub fn arm_lag(
        &mut self,
        node: NodeId,
        transition: &Key,
        lag_ms: u64,
        armed_us: u64,
    ) -> Result<(), TimerError> {
        self.arm(
            node,
            transition,
            TimerKind::Lag,
            armed_us + lag_ms * 1_000,
            armed_us,
        )
    }

    /// Arm the deadline timer: at `armed_us + deadline_ms` the engine fires
    /// `on_deadline` if the transition has not fired.
    pub fn arm_deadline(
        &mut self,
        node: NodeId,
        transition: &Key,
        deadline_ms: u64,
        on_deadline: &Key,
        armed_us: u64,
    ) -> Result<(), TimerError> {
        self.arm(
            node,
            transition,
            TimerKind::Deadline {
                on_deadline: on_deadline.clone(),
            },
            armed_us + deadline_ms * 1_000,
            armed_us,
        )
    }

    /// Arm a GUARD edge's lag marker (DEC-13): at `armed_us + lag_ms` the
    /// guard keyed by `aux` is evaluated again. Armed while the guard waits;
    /// arming an entry that exists is a no-op.
    pub fn arm_guard_lag(
        &mut self,
        source: NodeId,
        tau: &Key,
        aux: u32,
        lag_ms: u64,
        armed_us: u64,
    ) {
        let idx = (source.0, tau.clone(), TimerClass::GuardLag { aux });
        if self.index.contains_key(&idx) {
            return;
        }
        let fire_at = armed_us.saturating_add(lag_ms.saturating_mul(1_000));
        self.heap.entry(fire_at).or_default().push(TimerEntry {
            node: source,
            transition: tau.clone(),
            kind: TimerKind::GuardLag { aux },
            armed_us,
        });
        self.index.insert(idx, fire_at);
    }

    /// Cancel one GUARD edge's lag marker (the guard fired, or its condition
    /// stopped holding). `false` when none was armed.
    pub fn cancel_guard_lag(&mut self, source: NodeId, tau: &Key, aux: u32) -> bool {
        let class = TimerClass::GuardLag { aux };
        let idx = (source.0, tau.clone(), class);
        if let Some(fire_at) = self.index.remove(&idx) {
            self.drop_entry(fire_at, source, tau, class);
            return true;
        }
        false
    }

    fn arm(
        &mut self,
        node: NodeId,
        transition: &Key,
        kind: TimerKind,
        fire_at: u64,
        armed_us: u64,
    ) -> Result<(), TimerError> {
        let idx = (node.0, transition.clone(), kind.class());
        if self.index.contains_key(&idx) {
            return Err(TimerError::AlreadyArmed {
                node: node.0,
                transition: transition.clone(),
            });
        }
        self.heap.entry(fire_at).or_default().push(TimerEntry {
            node,
            transition: transition.clone(),
            kind,
            armed_us,
        });
        self.index.insert(idx, fire_at);
        Ok(())
    }

    /// Cancel both timers for (node, transition) — on state exit. A GUARD
    /// lag marker keyed on the node is not the transition's timer and stays.
    pub fn cancel(&mut self, node: NodeId, transition: &Key) -> Result<(), TimerError> {
        let mut any = false;
        for class in [TimerClass::Lag, TimerClass::Deadline] {
            if self.cancel_class(node, transition, class) {
                any = true;
            }
        }
        if !any {
            return Err(TimerError::NotArmed {
                node: node.0,
                transition: transition.clone(),
            });
        }
        Ok(())
    }

    /// Cancel EVERY timer of a node — its transitions' timers and the GUARD
    /// lag markers keyed on it: a deleted node is in no state (ED-38) and
    /// watches nothing.
    pub fn cancel_node(&mut self, node: NodeId) -> usize {
        let keys: BTreeSet<(u32, Key, TimerClass)> = self
            .index
            .keys()
            .filter(|(n, _, _)| *n == node.0)
            .cloned()
            .collect();
        let mut cancelled = 0usize;
        for (n, t, class) in keys {
            if self.cancel_class(NodeId(n), &t, class) {
                cancelled += 1;
            }
        }
        cancelled
    }

    /// Remove exactly one class's entry of (node, transition) from the index
    /// and the heap. `false` when none was armed.
    fn cancel_class(&mut self, node: NodeId, transition: &Key, class: TimerClass) -> bool {
        let idx = (node.0, transition.clone(), class);
        if let Some(fire_at) = self.index.remove(&idx) {
            self.drop_entry(fire_at, node, transition, class);
            return true;
        }
        false
    }

    /// Take one entry out of the heap bucket at `fire_at`.
    fn drop_entry(&mut self, fire_at: u64, node: NodeId, transition: &Key, class: TimerClass) {
        if let Some(list) = self.heap.get_mut(&fire_at) {
            list.retain(|e| {
                !(e.node == node && &e.transition == transition && e.kind.class() == class)
            });
            if list.is_empty() {
                self.heap.remove(&fire_at);
            }
        }
    }

    /// Has the lag elapsed for (node, transition) at `now_us`? True when no
    /// lag timer is armed (never armed, or already cancelled by state exit).
    pub fn lag_ok(&self, node: NodeId, transition: &Key, now_us: u64) -> bool {
        match self
            .index
            .get(&(node.0, transition.clone(), TimerClass::Lag))
        {
            Some(&fire_at) => now_us >= fire_at,
            None => true,
        }
    }

    /// The fire_at timestamp for an armed timer (lag remaining math).
    pub fn fire_at(&self, node: NodeId, transition: &Key) -> Option<u64> {
        self.index
            .get(&(node.0, transition.clone(), TimerClass::Lag))
            .copied()
    }

    /// Is a deadline armed for (node, transition)? The transition may also
    /// hold a lag entry — either order in the heap.
    pub fn deadline_armed(&self, node: NodeId, transition: &Key) -> bool {
        self.heap.values().flatten().any(|e| {
            e.node == node
                && &e.transition == transition
                && matches!(e.kind, TimerKind::Deadline { .. })
        })
    }

    /// Pop all entries due at or before `now_us`, chronologically.
    pub fn advance(&mut self, now_us: u64) -> Vec<Due> {
        let mut due = Vec::new();
        let keys: Vec<u64> = self.heap.range(..=now_us).map(|(k, _)| *k).collect();
        for fire_at in keys {
            if let Some(list) = self.heap.remove(&fire_at) {
                for e in list {
                    self.index
                        .remove(&(e.node.0, e.transition.clone(), e.kind.class()));
                    due.push(Due {
                        node: e.node,
                        transition: e.transition,
                        kind: e.kind,
                        armed_us: e.armed_us,
                    });
                }
            }
        }
        due
    }

    /// Every entry as a fact a reopen can restore: `(node, transition, kind
    /// 1 lag / 2 deadline / 3 guard lag, extra — the on_deadline key or the
    /// edge's aux as 4 bytes — armed_us, ms)`. Chronological.
    pub fn facts(&self) -> Vec<TimerFact> {
        self.heap
            .iter()
            .flat_map(|(fire_at, list)| {
                list.iter().map(move |e| {
                    let (kind, extra) = match &e.kind {
                        TimerKind::Lag => (1, Vec::new()),
                        TimerKind::Deadline { on_deadline } => {
                            (2, on_deadline.as_str().as_bytes().to_vec())
                        }
                        TimerKind::GuardLag { aux } => (3, aux.to_le_bytes().to_vec()),
                    };
                    let ms = (fire_at.saturating_sub(e.armed_us)) / 1_000;
                    (e.node.0, e.transition.clone(), kind, extra, e.armed_us, ms)
                })
            })
            .collect()
    }

    /// Restore one fact from [`Self::facts`].
    pub fn restore(
        &mut self,
        node: NodeId,
        transition: &Key,
        kind: u8,
        extra: &[u8],
        armed_us: u64,
        ms: u64,
    ) -> Result<(), TimerError> {
        match kind {
            1 => self.arm_lag(node, transition, ms, armed_us),
            2 => {
                let text = std::str::from_utf8(extra).map_err(|_| bad("on_deadline"))?;
                let key = Key::parse(text).map_err(|_| bad("on_deadline"))?;
                self.arm_deadline(node, transition, ms, &key, armed_us)
            }
            3 => {
                let aux = u32::from_le_bytes(extra.try_into().map_err(|_| bad("aux"))?);
                self.arm_guard_lag(node, transition, aux, ms, armed_us);
                Ok(())
            }
            _ => Err(bad("kind")),
        }
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
}
