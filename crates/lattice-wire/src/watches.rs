//! Watches (SPEC-02 §9, T-309): server-side subscriptions to mutation
//! streams. Events are strictly epoch-ordered (the journal is the only
//! authority — P7), resumable, filtered pre-dispatch (subtree ⊆ engine
//! ancestor knowledge, kinds, min_epoch).
//!
//! Fairness (WPT-9.3): each subscriber owns a pending buffer filled by
//! `poll()` and drained by `drain()` under the credit mechanism (§6) —
//! one slow client cannot starve others because draining is per-sub, not
//! per-connection.
//!
//! Event payload TLV: [epoch u64][kind u8][node u32][delta len u32][bytes].
//!
//! What a live EVENT refers to — the references SPEC-04 §6's shapes name —
//! is the `event_tags` pool below (SPEC-02 §12.34, T-410): flat, optional,
//! pinned where the event is emitted.

use crate::commands::codes;
use crate::frame::FrameType;
use crate::tlv::TlvMap;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// The watch-plane TLV tags (SPEC-02 §9; §12.23) — ONE set, disjoint from
/// every other family. An unknown watch is `NOT_FOUND`, a malformed watch
/// request `INVALID_KEY` (§12.18): no code outside the §7 registry.
pub mod watch_tags {
    /// `u64` — WATCH_SUB's ACK / WATCH_UNSUB / EVENT.
    pub const WATCH_ID: u16 = 0x0070;
    /// `u64` — WATCH_SUB's ACK: the current epoch.
    pub const CURRENT_EPOCH: u16 = 0x0071;
    /// `u32` — WATCH_SUB: the root of the subtree watched (absent = all).
    pub const SUBTREE: u16 = 0x0072;
    /// `u64` — WATCH_SUB: the kinds bitmask, `1 << kind` (0 = every kind).
    pub const KINDS: u16 = 0x0073;
    /// `u64` — WATCH_SUB: the epoch the client has seen; strictly after it
    /// is redelivered (absent = from now).
    pub const MIN_EPOCH: u16 = 0x0074;
    /// `u64` — EVENT: the unit's epoch.
    pub const EVENT_EPOCH: u16 = 0x0075;
    /// `u8` — EVENT: the kind (the bit position).
    pub const EVENT_KIND: u16 = 0x0076;
    /// `u32` — EVENT: the node.
    pub const EVENT_NODE: u16 = 0x0077;
    /// EVENT: RESERVED (§12.23) — never written: an event carries
    /// references, not values (SPEC-04 §9 (6)), and they live in
    /// [`event_tags`] (§12.34).
    pub const EVENT_DELTA: u16 = 0x0078;
    /// `string` — EVENT: the transition an `action` event fired.
    pub const EVENT_TRANSITION: u16 = 0x0079;
    /// `u8` — EVENT: an `enabled` event's flag (1 enabled, 0 disabled).
    pub const EVENT_ENABLED: u16 = 0x007A;
}

/// Mutation event kinds (SPEC-02 §9 closed set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    State = 0,
    Attr = 1,
    Struct = 2,
    Action = 3,
    Enabled = 4,
    Timer = 5,
}

impl EventKind {
    pub const ALL: u64 = (1 << 6) - 1;

    pub fn from_bit(bit: u8) -> Option<Self> {
        match bit {
            0 => Some(Self::State),
            1 => Some(Self::Attr),
            2 => Some(Self::Struct),
            3 => Some(Self::Action),
            4 => Some(Self::Enabled),
            5 => Some(Self::Timer),
            _ => None,
        }
    }

    pub fn bit(self) -> u64 {
        1 << (self as u64)
    }

    /// Parse the TLV kinds list: one byte per kind (hint law on unknown).
    pub fn kinds_mask(bytes: &[u8]) -> Result<u64, WatchError> {
        let mut mask = 0u64;
        let mut known = Vec::new();
        for b in bytes {
            match Self::from_bit(*b) {
                Some(k) => mask |= k.bit(),
                None => {
                    for i in 0..6u8 {
                        known.push(i.to_string());
                    }
                    return Err(WatchError {
                        code: codes::INVALID_KEY,
                        hint: format!("known kinds: {}", known.join(", ")),
                        detail: format!("unknown event kind {b}"),
                    });
                }
            }
        }
        Ok(mask)
    }
}

/// One mutation event (journal-derived, epoch-ordered by construction).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationEvent {
    pub epoch: u64,
    pub kind: EventKind,
    pub node: u32,
    /// Kind-stable delta payload (raw bytes; shapes documented in SPEC-04).
    pub delta: Vec<u8>,
}

/// The engine watch surface: journal-derived event feed (P7 — the journal
/// is the only authority; events are replayable, epoch-ascending).
pub trait WatchSource {
    fn current_epoch(&self) -> u64;
    /// Events strictly after `after_epoch`, epoch-ascending, at most
    /// `max` (caller pages by draining repeatedly).
    fn events_since(&self, after_epoch: u64, max: usize) -> Vec<MutationEvent>;
    /// Subtree membership (engine ancestor knowledge).
    fn in_subtree(&self, node: u32, root: u32) -> bool;
}

/// Watch error (0x03xx registry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchError {
    pub code: u16,
    pub hint: String,
    pub detail: String,
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:#06x}: {} (hint: {})",
            self.code, self.detail, self.hint
        )
    }
}

impl std::error::Error for WatchError {}

struct Subscription {
    subtree: Option<u32>,
    kinds: u64,
    min_epoch: u64,
    /// Delivery cursor: next event must have epoch > this (strict order,
    /// no dup/loss — WPT-9.1).
    next_epoch: u64,
    /// Per-subscriber pending buffer (fairness, WPT-9.3).
    pending: VecDeque<MutationEvent>,
}

/// Server-side watch registry.
pub struct WatchTable {
    next_id: u64,
    subs: BTreeMap<u64, Subscription>,
}

impl WatchTable {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            subs: BTreeMap::new(),
        }
    }

    /// WATCH_SUB: registers the filter set. Returns (watch_id, current_epoch).
    pub fn subscribe(
        &mut self,
        source: &dyn WatchSource,
        subtree: Option<u32>,
        kinds: u64,
        min_epoch: Option<u64>,
    ) -> (u64, u64) {
        let id = self.next_id;
        self.next_id += 1;
        let current = source.current_epoch();
        self.subs.insert(
            id,
            Subscription {
                subtree,
                kinds,
                min_epoch: min_epoch.unwrap_or(0),
                next_epoch: min_epoch.unwrap_or(0).saturating_sub(1),
                pending: VecDeque::new(),
            },
        );
        (id, current)
    }

    /// WATCH_UNSUB: stops delivery (id gone; events for it are dropped).
    pub fn unsubscribe(&mut self, watch_id: u64) -> Result<(), WatchError> {
        self.subs
            .remove(&watch_id)
            .map(|_| ())
            .ok_or_else(|| WatchError {
                code: codes::NOT_FOUND,
                hint: String::new(),
                detail: format!("watch {watch_id} not found"),
            })
    }

    /// Fan-out: pull new events from the source into every subscriber's
    /// pending buffer (server-side pre-dispatch filtering happens here —
    /// once, at fill time; drains are pure buffer pops).
    pub fn poll(&mut self, source: &dyn WatchSource, cap: usize) {
        for sub in self.subs.values_mut() {
            loop {
                let events = source.events_since(sub.next_epoch, cap);
                if events.is_empty() {
                    break;
                }
                let mut advanced = false;
                for ev in events {
                    // Journal-derived input must be epoch-ascending (P7).
                    debug_assert!(
                        ev.epoch > sub.next_epoch,
                        "events_since returned non-advancing epoch"
                    );
                    sub.next_epoch = ev.epoch;
                    advanced = true;
                    // Pre-dispatch filters: kinds, min_epoch, subtree.
                    if ev.epoch < sub.min_epoch
                        || sub.kinds & ev.kind.bit() == 0
                        || match sub.subtree {
                            Some(root) if root != ev.node => !source.in_subtree(ev.node, root),
                            _ => false,
                        }
                    {
                        continue;
                    }
                    sub.pending.push_back(ev);
                }
                if !advanced {
                    break;
                }
            }
        }
    }

    /// Drain up to `budget` events for one subscriber → EVENT frame
    /// payloads. Strictly epoch-ascending (pending is filled ascending).
    pub fn drain(
        &mut self,
        watch_id: u64,
        budget: usize,
    ) -> Result<Vec<MutationEvent>, WatchError> {
        let Some(sub) = self.subs.get_mut(&watch_id) else {
            return Err(WatchError {
                code: codes::NOT_FOUND,
                hint: "subscribe first (WATCH_SUB)".into(),
                detail: format!("watch {watch_id} not found"),
            });
        };
        let mut out = Vec::with_capacity(budget.min(sub.pending.len()));
        for _ in 0..budget {
            match sub.pending.pop_front() {
                Some(ev) => out.push(ev),
                None => break,
            }
        }
        Ok(out)
    }

    /// EVENT frame payload for one event (TLV per §9).
    pub fn event_payload(ev: &MutationEvent) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + ev.delta.len());
        out.extend_from_slice(&watch_tags::EVENT_EPOCH.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&ev.epoch.to_le_bytes());
        out.extend_from_slice(&watch_tags::EVENT_KIND.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.push(ev.kind as u8);
        out.extend_from_slice(&watch_tags::EVENT_NODE.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&ev.node.to_le_bytes());
        out.extend_from_slice(&watch_tags::EVENT_DELTA.to_le_bytes());
        out.extend_from_slice(&(ev.delta.len() as u32).to_le_bytes());
        out.extend_from_slice(&ev.delta);
        out
    }

    pub fn sub_count(&self) -> usize {
        self.subs.len()
    }

    pub fn pending_of(&self, watch_id: u64) -> usize {
        self.subs
            .get(&watch_id)
            .map(|s| s.pending.len())
            .unwrap_or(0)
    }
}

impl Default for WatchTable {
    fn default() -> Self {
        Self::new()
    }
}

/// WATCH_SUB dispatch → ACK payload [watch_id TLV][current_epoch TLV].
pub struct WatchDispatch;

impl WatchDispatch {
    pub fn sub(
        table: &mut WatchTable,
        source: &dyn WatchSource,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<Vec<u8>, WatchError> {
        let subtree = payload.get(&watch_tags::SUBTREE).and_then(|b| {
            if b.len() == 4 {
                Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            } else {
                None
            }
        });
        let kinds_bytes = payload.get(&watch_tags::KINDS).map(|b| b.as_slice());
        let kinds = match kinds_bytes {
            Some(bytes) => EventKind::kinds_mask(bytes)?,
            None => EventKind::ALL,
        };
        let min_epoch = payload
            .get(&watch_tags::MIN_EPOCH)
            .and_then(|b| b.first_chunk::<8>());
        let min_epoch = match min_epoch {
            Some(chunk) => Some(u64::from_le_bytes(*chunk)),
            None if payload.contains_key(&watch_tags::MIN_EPOCH) => {
                return Err(WatchError {
                    code: codes::INVALID_KEY,
                    hint: "min_epoch expects 8 bytes".into(),
                    detail: "field has wrong length".into(),
                });
            }
            None => None,
        };
        let (watch_id, current_epoch) = table.subscribe(source, subtree, kinds, min_epoch);
        let mut ack = Vec::new();
        ack.extend_from_slice(&watch_tags::WATCH_ID.to_le_bytes());
        ack.extend_from_slice(&8u32.to_le_bytes());
        ack.extend_from_slice(&watch_id.to_le_bytes());
        ack.extend_from_slice(&watch_tags::CURRENT_EPOCH.to_le_bytes());
        ack.extend_from_slice(&8u32.to_le_bytes());
        ack.extend_from_slice(&current_epoch.to_le_bytes());
        Ok(ack)
    }

    pub fn unsub(
        table: &mut WatchTable,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<(), WatchError> {
        let Some(bytes) = payload.get(&watch_tags::WATCH_ID) else {
            return Err(WatchError {
                code: codes::INVALID_KEY,
                hint: "watch_id tag required".into(),
                detail: "WATCH_UNSUB without watch_id".into(),
            });
        };
        if bytes.len() != 8 {
            return Err(WatchError {
                code: codes::INVALID_KEY,
                hint: "watch_id expects 8 bytes".into(),
                detail: format!("field has {} bytes", bytes.len()),
            });
        }
        let Some(chunk) = bytes.first_chunk::<8>() else {
            return Err(WatchError {
                code: codes::INVALID_KEY,
                hint: "watch_id expects 8 bytes".into(),
                detail: format!("field has {} bytes", bytes.len()),
            });
        };
        table.unsubscribe(u64::from_le_bytes(*chunk))
    }

    /// Route WATCH_SUB / WATCH_UNSUB wire frames.
    pub fn dispatch(
        table: &mut WatchTable,
        source: &dyn WatchSource,
        frame_type: FrameType,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<Vec<u8>, WatchError> {
        match frame_type {
            FrameType::WatchSub => Self::sub(table, source, payload),
            FrameType::WatchUnsub => {
                Self::unsub(table, payload)?;
                Ok(Vec::new())
            }
            _ => Err(WatchError {
                code: codes::INVALID_KEY,
                hint: "watch frames: WATCH_SUB WATCH_UNSUB".into(),
                detail: "frame is not a watch command".into(),
            }),
        }
    }
}

/// The references an EVENT frame carries (SPEC-02 §12.34, DEC-34) — their
/// own pool, flat and optional: what the emission point knew is there, and
/// what it did not know is absent. A later lookup is never equivalent, so
/// no client fills a gap by reading: an absent tag IS the answer.
pub mod event_tags {
    /// `string` — `state`: the state the node left.
    pub const FROM: u16 = 0x0180;
    /// `string` — `state`: the state the node entered.
    pub const TO: u16 = 0x0181;
    /// `string` — `state` / `action`: the subject of the ACTION record
    /// (`by_subject`); `guard` or `timer` when the engine is the author.
    pub const BY_SUBJECT: u16 = 0x0182;
    /// `string` — `state` / `action`: the actor class it acted as
    /// (`human` | `agent` | `system` | `timer` | `guard`).
    pub const ACTOR_CLASS: u16 = 0x0183;
    /// `string` — `state`: what moved the node (`action` | `timer` |
    /// `guard` | `mirror` | `effect`); absent for a node's initial state.
    pub const CAUSE: u16 = 0x0184;
    /// `string` — `attr`: the attribute.
    pub const ATTR: u16 = 0x0185;
    /// `string`: the node's type key.
    pub const TYPE: u16 = 0x0186;
    /// `u32` — `struct`: the parent node (absent for a root).
    pub const PARENT: u16 = 0x0187;
    /// `string` — `struct`: what happened (`node_added` | `node_removed` |
    /// `edge_linked` | `edge_unlinked`).
    pub const WHAT: u16 = 0x0188;
    /// `u32` — `struct`: an edge event's other endpoint.
    pub const OTHER: u16 = 0x0189;
    /// `list<string>` — `enabled` (a disabling): the requirement rules that
    /// did not hold, read at the flip.
    pub const MISSING: u16 = 0x018A;
    /// `string` — `action` by the timer: the transition that fired in the
    /// armed one's place.
    pub const ON_DEADLINE: u16 = 0x018B;
    /// `list<u32>` — `action`: the siblings a guard's firing cancelled.
    pub const CANCEL_SIBLINGS: u16 = 0x018C;
    /// `string` — `action` by the timer: the transition that was armed, in
    /// whose place `on_deadline` fired — `transition` to SPEC-04 §6's
    /// `deadline_fired` (the journal's record carries it, SPEC-03 §9.15).
    pub const ARMED: u16 = 0x018D;
}

/// An EVENT frame's references, as a client reads them (§12.34).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventReferences {
    pub from: Option<String>,
    pub to: Option<String>,
    pub by_subject: Option<String>,
    pub actor_class: Option<String>,
    pub cause: Option<String>,
    pub attr: Option<String>,
    pub node_type: Option<String>,
    pub parent: Option<u32>,
    pub what: Option<String>,
    pub other: Option<u32>,
    pub missing: Vec<String>,
    pub on_deadline: Option<String>,
    /// The transition that was armed, in whose place `on_deadline` fired.
    pub armed: Option<String>,
    pub cancel_siblings: Vec<u32>,
}

/// Write an event's references into its frame (§12.34). What the event
/// carries is written and what it does not carry is not: an absent tag is
/// the absence, never a default written as a value.
pub fn put_references(t: &mut TlvMap, refs: &lattice_tx::References) {
    use lattice_schema::key::Key;
    let word = |t: &mut TlvMap, tag: u16, key: &Option<Key>| {
        if let Some(key) = key {
            t.put_str(tag, key.as_str());
        }
    };
    word(t, event_tags::FROM, &refs.from);
    word(t, event_tags::TO, &refs.to);
    if let Some(subject) = &refs.subject {
        t.put_str(event_tags::BY_SUBJECT, subject);
    }
    if let Some(actor) = refs.actor {
        t.put_str(event_tags::ACTOR_CLASS, actor.name());
    }
    if let Some(cause) = refs.cause {
        t.put_str(event_tags::CAUSE, cause.name());
    }
    word(t, event_tags::ATTR, &refs.attr);
    word(t, event_tags::TYPE, &refs.node_type);
    if let Some(parent) = refs.parent {
        t.put(event_tags::PARENT, parent.0.to_le_bytes().to_vec());
    }
    if let Some(what) = refs.what {
        t.put_str(event_tags::WHAT, what.name());
    }
    if let Some(other) = refs.other {
        t.put(event_tags::OTHER, other.0.to_le_bytes().to_vec());
    }
    if !refs.missing.is_empty() {
        let rules: Vec<Vec<u8>> = refs
            .missing
            .iter()
            .map(|rule| rule.as_str().as_bytes().to_vec())
            .collect();
        t.put(event_tags::MISSING, crate::tlv::encode_list(&rules));
    }
    word(t, event_tags::ON_DEADLINE, &refs.on_deadline);
    word(t, event_tags::ARMED, &refs.armed);
    if !refs.cancelled.is_empty() {
        let siblings: Vec<Vec<u8>> = refs
            .cancelled
            .iter()
            .map(|node| node.0.to_le_bytes().to_vec())
            .collect();
        t.put(
            event_tags::CANCEL_SIBLINGS,
            crate::tlv::encode_list(&siblings),
        );
    }
}

/// Read an EVENT frame's references (§12.34). Strict: a reference of the
/// wrong shape, or a token outside its set, is `INVALID_KEY` naming the tag.
pub fn references_of(t: &TlvMap) -> Result<EventReferences, WatchError> {
    use lattice_schema::entities::ActorClass;
    let bad = |tag: u16, what: &str| WatchError {
        code: codes::INVALID_KEY,
        hint: format!("EVENT {tag:#06x}: {what}"),
        detail: format!("an event's reference {tag:#06x} {what}"),
    };
    let text = |tag: u16| -> Result<Option<String>, WatchError> {
        if t.get(tag).is_none() {
            return Ok(None);
        }
        t.get_str(tag)
            .map(str::to_string)
            .map(Some)
            .ok_or_else(|| bad(tag, "is not UTF-8 text"))
    };
    let token = |tag: u16, known: &[&str]| -> Result<Option<String>, WatchError> {
        match text(tag)? {
            None => Ok(None),
            Some(found) if known.contains(&found.as_str()) => Ok(Some(found)),
            Some(found) => Err(bad(
                tag,
                &format!("is {found:?}: one of {}", known.join(" | ")),
            )),
        }
    };
    let node = |tag: u16| -> Result<Option<u32>, WatchError> {
        t.get(tag)
            .map(|bytes| {
                bytes
                    .first_chunk::<4>()
                    .map(|chunk| u32::from_le_bytes(*chunk))
                    .ok_or_else(|| bad(tag, "is not a 4-byte node id"))
            })
            .transpose()
    };
    let list = |tag: u16| -> Result<Vec<Vec<u8>>, WatchError> {
        match t.get(tag) {
            None => Ok(Vec::new()),
            Some(bytes) => crate::tlv::decode_list(bytes)
                .map_err(|_| bad(tag, "is not a list"))
                .map(|items| items.into_iter().map(<[u8]>::to_vec).collect()),
        }
    };
    let mut missing = Vec::new();
    for rule in list(event_tags::MISSING)? {
        missing.push(
            String::from_utf8(rule)
                .map_err(|_| bad(event_tags::MISSING, "holds an item that is not text"))?,
        );
    }
    let mut cancel_siblings = Vec::new();
    for sibling in list(event_tags::CANCEL_SIBLINGS)? {
        let item: [u8; 4] = sibling.as_slice().try_into().map_err(|_| {
            bad(
                event_tags::CANCEL_SIBLINGS,
                "holds an item that is not a node id",
            )
        })?;
        cancel_siblings.push(u32::from_le_bytes(item));
    }
    let actor_class = match text(event_tags::ACTOR_CLASS)? {
        None => None,
        Some(found) => match ActorClass::parse(&found) {
            Some(actor) => Some(actor.name().to_string()),
            None => {
                return Err(bad(
                    event_tags::ACTOR_CLASS,
                    &format!(
                        "is {found:?}: one of {}",
                        ["human", "agent", "system", "timer", "guard"].join(" | ")
                    ),
                ));
            }
        },
    };
    let cause = token(
        event_tags::CAUSE,
        &["action", "timer", "guard", "mirror", "effect"],
    )?;
    let what = token(
        event_tags::WHAT,
        &["node_added", "node_removed", "edge_linked", "edge_unlinked"],
    )?;
    Ok(EventReferences {
        from: text(event_tags::FROM)?,
        to: text(event_tags::TO)?,
        by_subject: text(event_tags::BY_SUBJECT)?,
        actor_class,
        cause,
        attr: text(event_tags::ATTR)?,
        node_type: text(event_tags::TYPE)?,
        parent: node(event_tags::PARENT)?,
        what,
        other: node(event_tags::OTHER)?,
        missing,
        on_deadline: text(event_tags::ON_DEADLINE)?,
        armed: text(event_tags::ARMED)?,
        cancel_siblings,
    })
}
