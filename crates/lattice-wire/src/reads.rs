//! Read commands (SPEC-02 §8, §12.11–§12.14, §12.27, §12.32): the read
//! plane's tags, the decoders from a frame to a `lattice_tx::read::Read`,
//! and the inline replies — NODE_READ, BLOCKERS, HISTORY. The bulk answers
//! are Arrow payloads ([`crate::arrow`]).
//!
//! Tag numbers are scoped per family (§12.23): the read plane's requests and
//! their inline replies live in `0x0060–0x006F`; what a cursor adds — its
//! kernel, its window, its budget, its value ranges — in `0x0140–0x014F`;
//! BLOCKERS and HISTORY entries in `0x0150–0x015F`; NODE_READ's entries in
//! `0x00B0–0x00BF`; a DATA_ARROW frame's header in `0x0110–0x011F`; the
//! data plane's notices in `0x0170–0x017F`.
//!
//! A list — an attribute list, a row of entries — is `[u32 count]` then, per
//! item, `[u32 len][bytes]`.
//!
//! A refusal is the registry's: a malformed request is `INVALID_KEY` naming
//! what is wrong; an unknown index kind lists the known ones (the hint law).

use crate::commands::{CommandError, codes};
use crate::frame::FrameType;
use crate::tlv::{TlvError, TlvMap, decode_list, encode_list};
use crate::value;
use lattice_core::value::Value;
use lattice_schema::key::Key;
use lattice_tx::read::{
    AlignedFilter, BlockerEntry, CursorFilter, HistoryEvent, Kernel, NodeView, Read,
};
use std::collections::BTreeMap;
use std::fmt;

/// The read plane: requests and their inline replies.
pub mod read_tags {
    /// `u64` — SNAPSHOT, SCHEMA_READ: the epoch to read as (a COMMIT LSN).
    pub const AT_EPOCH: u16 = 0x0060;
    /// `u64` — CURSOR_FETCH, CURSOR_CLOSE; the ACK of CURSOR_OPEN and every
    /// DATA_ARROW of a fetch.
    pub const CURSOR_ID: u16 = 0x0061;
    /// `string` — SNAPSHOT's scope: one graph.
    pub const GRAPH: u16 = 0x0062;
    /// `u32` — SNAPSHOT's scope: a subtree's root; the root of a shared_key
    /// cursor's `subtree` scope.
    pub const SUBTREE: u16 = 0x0063;
    /// `u32` — NODE_READ, BLOCKERS, HISTORY; the node of a `node` scope;
    /// NODE_READ's reply.
    pub const NODE: u16 = 0x0064;
    /// `string` — CURSOR_OPEN: the column; the attribute a value range
    /// applies to.
    pub const ATTR: u16 = 0x0065;
    /// `string` — a shared_key cursor's key type.
    pub const KEY_TYPE: u16 = 0x0066;
    /// `list<string>` — a shared_key cursor's attribute list.
    pub const ATTRS: u16 = 0x0067;
    /// `u8` — CURSOR_OPEN: 0 by_state, 1 attr_presence, 2 shared_key,
    /// 3 type_scan, 4 set_presence.
    pub const INDEX: u16 = 0x0068;
    /// `string` — by_state's state; NODE_READ's reply: the node's state.
    pub const STATE: u16 = 0x0069;
    /// `string` — by_state's and type_scan's node type; NODE_READ's reply.
    pub const TYPE_KEY: u16 = 0x006A;
    /// `string` — set_presence's set.
    pub const SET_KEY: u16 = 0x006B;
    /// `u8` — a shared_key cursor's scope: 0 key_type (the default),
    /// 1 subtree, 2 node.
    pub const SCOPE: u16 = 0x006C;
    /// Reserved: `order` — only ascending exists in v1, and a request that
    /// carries one is `INVALID_KEY` (§12.13 a).
    pub const ORDER: u16 = 0x006D;
    /// `u64` — the filter's key range, inclusive; `k_from` and `k_to` come
    /// together.
    pub const K_FROM: u16 = 0x006E;
    pub const K_TO: u16 = 0x006F;
}

/// What a cursor adds (§12.13 b, §12.14).
pub mod cursor_tags {
    /// `u32` — CURSOR_OPEN: the largest page, in rows; omitted: the
    /// profile's cursor window.
    pub const WINDOW_ROWS: u16 = 0x0140;
    /// `u64` — CURSOR_OPEN: the largest page, in bytes.
    pub const WINDOW_BYTES: u16 = 0x0141;
    /// `u32` — CURSOR_FETCH: this fetch's allowance, in rows; omitted: the
    /// cursor's window. More than the window is `LIMIT_EXCEEDED`.
    pub const BUDGET_ROWS: u16 = 0x0142;
    /// `u64` — CURSOR_FETCH: this fetch's allowance, in bytes.
    pub const BUDGET_BYTES: u16 = 0x0143;
    /// `u8` — CURSOR_OPEN: 1 latest_per_node, 2 top_k, 3 aggregate;
    /// omitted: the cells themselves.
    pub const KERNEL: u16 = 0x0144;
    /// `u32` — top_k's k.
    pub const KERNEL_K: u16 = 0x0145;
    /// `u8` — top_k: 0 greatest, 1 least.
    pub const KERNEL_DIRECTION: u16 = 0x0146;
    /// `string` — aggregate: sum, avg, min, max, count, first, latest.
    pub const KERNEL_FN: u16 = 0x0147;
    /// An inline value — the filter's value range, inclusive; on the
    /// cursor's column, or on the attribute `attr` names.
    pub const VALUE_FROM: u16 = 0x0148;
    pub const VALUE_TO: u16 = 0x0149;
    /// `list<entry>` — a shared_key cursor's value ranges, one per
    /// attribute: an entry is `{attr, value_from, value_to}`.
    pub const VALUE_RANGES: u16 = 0x014A;
}

/// BLOCKERS and HISTORY entries (an ACK's `entry` tags).
pub mod result_tags {
    /// `u64` — HISTORY: the LSN range, inclusive; omitted: the whole
    /// journal-derived history.
    pub const RANGE_FROM: u16 = 0x0150;
    pub const RANGE_TO: u16 = 0x0151;
    /// `list<entry>` — BLOCKERS' and HISTORY's ACK: one entry per row.
    pub const ENTRY: u16 = 0x0152;
    /// `string` — an entry's kind.
    pub const KIND: u16 = 0x0153;
    /// `string` — a blocker's transition, when it names one.
    pub const TRANSITION: u16 = 0x0154;
    /// `string` — an entry's detail.
    pub const DETAIL: u16 = 0x0155;
    /// `u64` — a history event's LSN.
    pub const LSN: u16 = 0x0156;
    /// `string` — a history event's author, for an action.
    pub const AUTHOR: u16 = 0x0157;
}

/// NODE_READ's reply (§8: "ACK + inline TLV").
pub mod node_tags {
    /// `u32` — the node's parent; omitted for a root.
    pub const PARENT: u16 = 0x00BB;
    /// `list<entry {attr, value}>` — every scalar at k = 0.
    pub const SCALARS: u16 = 0x00B0;
    /// `list<entry {attr, count, first_k, last_k, head, tail}>` — a head/tail
    /// preview of every vector.
    pub const VECTORS: u16 = 0x00B1;
    /// An inline value — a scalar's, a previewed cell's.
    pub const VALUE: u16 = 0x00B4;
    /// `u64` — a vector's cell count.
    pub const COUNT: u16 = 0x00B5;
    /// `u64` — the first key a vector holds; omitted when it holds none.
    pub const FIRST_K: u16 = 0x00B6;
    /// `u64` — the last key a vector holds.
    pub const LAST_K: u16 = 0x00B7;
    /// `list<entry {k, value}>` — the first cells, in key order.
    pub const HEAD: u16 = 0x00B8;
    /// `list<entry {k, value}>` — the last cells, in key order.
    pub const TAIL: u16 = 0x00B9;
    /// `u64` — a previewed cell's key.
    pub const K: u16 = 0x00BA;
}

/// A DATA_ARROW frame's header (the Arrow payload's metadata).
pub mod arrow_tags {
    /// `u64` — the epoch marker: the COMMIT LSN the read saw (DEC-10 a).
    pub const EPOCH: u16 = 0x0110;
    /// `u8` — a cursor page: rows are waiting in the cursor.
    pub const REMAINING: u16 = 0x0111;
    /// `u8` — a cursor fetch: this fetch has more frames.
    pub const MORE: u16 = 0x0112;
    /// `u64` — SCHEMA_READ: the catalog's schema epoch.
    pub const SCHEMA_EPOCH: u16 = 0x0113;
}

/// The data plane's notices (§6's `WATCH_PAUSED`).
pub mod notice_tags {
    /// `u16` — what: 1 WATCH_PAUSED, 2 WATCH_RESUMED.
    pub const NOTICE: u16 = 0x0170;
    /// `u64` — the watch it is about.
    pub const WATCH_ID: u16 = 0x0171;

    pub const WATCH_PAUSED: u16 = 1;
    pub const WATCH_RESUMED: u16 = 2;
}

/// The index kinds of CURSOR_OPEN.
pub const INDEX_BY_STATE: u8 = 0;
pub const INDEX_ATTR_PRESENCE: u8 = 1;
pub const INDEX_SHARED_KEY: u8 = 2;
pub const INDEX_TYPE_SCAN: u8 = 3;
pub const INDEX_SET_PRESENCE: u8 = 4;

/// A page's size, in rows and bytes (§12.13 b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub rows: Option<u32>,
    pub bytes: Option<u64>,
}

/// What a read frame carries beyond the read itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Options {
    /// Nothing: SNAPSHOT, NODE_READ, BLOCKERS, HISTORY, CURSOR_CLOSE,
    /// SCHEMA_READ.
    Plain,
    /// CURSOR_OPEN: the largest page the cursor returns; a half that is
    /// omitted is the profile's.
    Open { window: Size },
    /// CURSOR_FETCH: this fetch's allowance; omitted halves are the
    /// cursor's window.
    Fetch { budget: Size },
}

/// One decoded read frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadRequest {
    pub read: Read,
    pub options: Options,
}

fn invalid(hint: impl Into<String>, detail: impl Into<String>) -> CommandError {
    CommandError {
        code: codes::INVALID_KEY,
        hint: hint.into(),
        detail: detail.into(),
    }
}

fn from_tlv(what: &str, e: TlvError) -> CommandError {
    invalid(format!("{what}: a readable TLV"), e.to_string())
}

fn string(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Option<Key>, CommandError> {
    let Some(bytes) = tlv.get(tag) else {
        return Ok(None);
    };
    let text = std::str::from_utf8(bytes).map_err(|_| {
        invalid(
            format!("{what}: a key"),
            "the bytes are not utf8".to_string(),
        )
    })?;
    let key = Key::parse(text)
        .map_err(|e| invalid(format!("{what}: a key"), format!("{text:?}: {e}")))?;
    Ok(Some(key))
}

fn need(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Key, CommandError> {
    string(tlv, tag, what)?
        .ok_or_else(|| invalid(format!("{what} is required"), format!("the tag for {what}")))
}

fn number<const N: usize>(
    tlv: &TlvMap,
    tag: u16,
    what: &'static str,
) -> Result<Option<u64>, CommandError> {
    let Some(bytes) = tlv.get(tag) else {
        return Ok(None);
    };
    let fixed: [u8; N] = bytes
        .try_into()
        .map_err(|_| invalid(format!("{what}: {N} bytes"), format!("got {}", bytes.len())))?;
    let mut wide = [0u8; 8];
    wide[..N].copy_from_slice(&fixed);
    Ok(Some(u64::from_le_bytes(wide)))
}

fn byte(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Option<u8>, CommandError> {
    match tlv.get(tag) {
        None => Ok(None),
        Some([one]) => Ok(Some(*one)),
        Some(bytes) => Err(invalid(
            format!("{what}: one byte"),
            format!("got {}", bytes.len()),
        )),
    }
}

fn node(
    tlv: &TlvMap,
    tag: u16,
    what: &'static str,
) -> Result<Option<lattice_core::ids::NodeId>, CommandError> {
    Ok(number::<4>(tlv, tag, what)?
        .map(|n| lattice_core::ids::NodeId(u32::try_from(n).unwrap_or(u32::MAX))))
}

fn inline(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Option<Value>, CommandError> {
    tlv.get(tag)
        .map(|bytes| value::decode_inline(bytes).map_err(|e| invalid(what, e.to_string())))
        .transpose()
}

fn list(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Vec<TlvMap>, CommandError> {
    let Some(bytes) = tlv.get(tag) else {
        return Ok(Vec::new());
    };
    decode_list(bytes)
        .map_err(|e| invalid(format!("{what}: a list"), e.to_string()))?
        .into_iter()
        .map(|entry| TlvMap::decode(entry).map_err(|e| from_tlv(what, e)))
        .collect()
}

fn keys(tlv: &TlvMap, tag: u16, what: &'static str) -> Result<Vec<Key>, CommandError> {
    let Some(bytes) = tlv.get(tag) else {
        return Ok(Vec::new());
    };
    decode_list(bytes)
        .map_err(|e| invalid(format!("{what}: a list of keys"), e.to_string()))?
        .into_iter()
        .map(|item| {
            let text = std::str::from_utf8(item).map_err(|_| {
                invalid(
                    format!("{what}: a key"),
                    "the bytes are not utf8".to_string(),
                )
            })?;
            Key::parse(text)
                .map_err(|e| invalid(format!("{what}: a key"), format!("{text:?}: {e}")))
        })
        .collect()
}

fn size(rows: u16, bytes: u16, tlv: &TlvMap, what: &'static str) -> Result<Size, CommandError> {
    let rows = number::<4>(tlv, rows, what)?.map(|r| u32::try_from(r).unwrap_or(u32::MAX));
    let bytes = number::<8>(tlv, bytes, what)?;
    if rows == Some(0) || (rows.is_none() && bytes == Some(0)) {
        return Err(invalid(
            format!("{what}: at least one row"),
            "a page of zero rows carries nothing",
        ));
    }
    Ok(Size { rows, bytes })
}

/// The filter of a column cursor: a key range, a value range.
fn column_filter(tlv: &TlvMap) -> Result<CursorFilter, CommandError> {
    let k = match (
        number::<8>(tlv, read_tags::K_FROM, "k_from")?,
        number::<8>(tlv, read_tags::K_TO, "k_to")?,
    ) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((from, to)),
        _ => {
            return Err(invalid(
                "k_from and k_to come together",
                "a key range names both ends",
            ));
        }
    };
    let value = match (
        inline(tlv, cursor_tags::VALUE_FROM, "value_from")?,
        inline(tlv, cursor_tags::VALUE_TO, "value_to")?,
    ) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((from, to)),
        _ => {
            return Err(invalid(
                "value_from and value_to come together",
                "a value range names both ends",
            ));
        }
    };
    Ok(CursorFilter { k, value })
}

/// The filter of a key-aligned cursor: the key range, and a value range per
/// One attribute's inclusive value range, as a `shared_key` cursor filters.
pub type AttributeRange = (Key, (Value, Value));

/// attribute — the cursor's `attr`, or one entry per attribute.
fn aligned_filter(tlv: &TlvMap) -> Result<AlignedFilter, CommandError> {
    let k = match (
        number::<8>(tlv, read_tags::K_FROM, "k_from")?,
        number::<8>(tlv, read_tags::K_TO, "k_to")?,
    ) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((from, to)),
        _ => {
            return Err(invalid(
                "k_from and k_to come together",
                "a key range names both ends",
            ));
        }
    };
    let mut values: BTreeMap<Key, (Value, Value)> = BTreeMap::new();
    let one =
        |entry: &TlvMap, what: &'static str| -> Result<Option<AttributeRange>, CommandError> {
            let from = inline(entry, cursor_tags::VALUE_FROM, what)?;
            let to = inline(entry, cursor_tags::VALUE_TO, what)?;
            match (from, to) {
                (None, None) => Ok(None),
                (Some(from), Some(to)) => {
                    let attr = need(
                        entry,
                        read_tags::ATTR,
                        "attr: the attribute a value range names",
                    )?;
                    Ok(Some((attr, (from, to))))
                }
                _ => Err(invalid(
                    "value_from and value_to come together",
                    "a value range names both ends",
                )),
            }
        };
    if let Some((attr, range)) = one(tlv, "value_from")? {
        values.insert(attr, range);
    }
    for entry in list(tlv, cursor_tags::VALUE_RANGES, "value_ranges")? {
        if let Some((attr, range)) = one(&entry, "value_ranges: value_from")? {
            values.insert(attr, range);
        }
    }
    Ok(AlignedFilter { k, values })
}

fn kernel(tlv: &TlvMap) -> Result<Option<Kernel>, CommandError> {
    let Some(kind) = byte(tlv, cursor_tags::KERNEL, "kernel")? else {
        return Ok(None);
    };
    let k = || {
        number::<4>(tlv, cursor_tags::KERNEL_K, "kernel_k")?
            .map(|k| u32::try_from(k).unwrap_or(u32::MAX))
            .ok_or_else(|| invalid("kernel_k is required", "top_k takes k"))
    };
    let direction = || match byte(tlv, cursor_tags::KERNEL_DIRECTION, "kernel_direction")? {
        None => Ok(lattice_tx::read::Direction::Greatest),
        Some(0) => Ok(lattice_tx::read::Direction::Greatest),
        Some(1) => Ok(lattice_tx::read::Direction::Least),
        Some(other) => Err(invalid(
            "kernel_direction: 0 greatest, 1 least",
            format!("got {other}"),
        )),
    };
    let function = || {
        let name = need(tlv, cursor_tags::KERNEL_FN, "kernel_fn: an aggregate")?;
        lattice_tx::read::AggFn::parse(name.as_str()).ok_or_else(|| {
            invalid(
                "kernel_fn: sum, avg, min, max, count, first, latest",
                format!("unknown aggregate `{name}`"),
            )
        })
    };
    Ok(Some(match kind {
        1 => Kernel::LatestPerNode,
        2 => Kernel::TopK {
            k: k()?,
            direction: direction()?,
        },
        3 => Kernel::Aggregate { f: function()? },
        other => {
            return Err(invalid(
                "kernel: 1 latest_per_node, 2 top_k, 3 aggregate",
                format!("unknown kernel {other}"),
            ));
        }
    }))
}

/// Decode one read frame. `SCHEMA_PLAN` and `SCHEMA_TXN` are the schema
/// plane's (their op encoding is its own decision) and are refused here.
pub fn decode_read(frame_type: FrameType, tlv: &TlvMap) -> Result<ReadRequest, CommandError> {
    use lattice_tx::read::{KeyScope, Selector};
    if tlv.get(read_tags::ORDER).is_some() {
        return Err(invalid(
            "only ascending exists in v1",
            "CURSOR_OPEN carries an order; the field is reserved for a minor version",
        ));
    }
    let read = match frame_type {
        FrameType::Snapshot => {
            let subtree = node(tlv, read_tags::SUBTREE, "subtree")?;
            let graph = string(tlv, read_tags::GRAPH, "graph")?;
            if subtree.is_some() && graph.is_some() {
                return Err(invalid(
                    "subtree or graph, not both",
                    "a snapshot's scope is one of them, or every node",
                ));
            }
            Read::Snapshot {
                graph,
                subtree,
                at_epoch: number::<8>(tlv, read_tags::AT_EPOCH, "at_epoch")?,
            }
        }
        FrameType::NodeRead => Read::NodeRead {
            node: node(tlv, read_tags::NODE, "node")?
                .ok_or_else(|| invalid("node is required", "NODE_READ names a node"))?,
        },
        FrameType::Blockers => Read::Blockers {
            node: node(tlv, read_tags::NODE, "node")?
                .ok_or_else(|| invalid("node is required", "BLOCKERS names a node"))?,
        },
        FrameType::History => {
            let node = node(tlv, read_tags::NODE, "node")?
                .ok_or_else(|| invalid("node is required", "HISTORY names a node"))?;
            let range = match (
                number::<8>(tlv, result_tags::RANGE_FROM, "range_from")?,
                number::<8>(tlv, result_tags::RANGE_TO, "range_to")?,
            ) {
                (None, None) => None,
                (Some(from), Some(to)) => Some((from, to)),
                _ => {
                    return Err(invalid(
                        "range_from and range_to come together",
                        "a range names both ends",
                    ));
                }
            };
            Read::History { node, range }
        }
        FrameType::SchemaRead => Read::SchemaRead {
            at_epoch: number::<8>(tlv, read_tags::AT_EPOCH, "at_epoch")?,
        },
        FrameType::CursorClose => Read::CursorClose {
            cursor: number::<8>(tlv, read_tags::CURSOR_ID, "cursor_id")?
                .ok_or_else(|| invalid("cursor_id is required", "CURSOR_CLOSE names a cursor"))?,
        },
        FrameType::CursorFetch => {
            let read = Read::CursorFetch {
                cursor: number::<8>(tlv, read_tags::CURSOR_ID, "cursor_id")?.ok_or_else(|| {
                    invalid("cursor_id is required", "CURSOR_FETCH names a cursor")
                })?,
                // The allowance is checked against the cursor's window by
                // the listener, which knows it; the kernel's page is a
                // placeholder until then.
                budget: lattice_tx::read::Budget { rows: 1, bytes: 0 },
            };
            return Ok(ReadRequest {
                read,
                options: Options::Fetch {
                    budget: size(
                        cursor_tags::BUDGET_ROWS,
                        cursor_tags::BUDGET_BYTES,
                        tlv,
                        "budget",
                    )?,
                },
            });
        }
        FrameType::CursorOpen => {
            let index = byte(tlv, read_tags::INDEX, "index")?;
            let subtree = node(tlv, read_tags::SUBTREE, "subtree")?;
            let graph = string(tlv, read_tags::GRAPH, "graph")?;
            let window = size(
                cursor_tags::WINDOW_ROWS,
                cursor_tags::WINDOW_BYTES,
                tlv,
                "window",
            )?;
            if index == Some(INDEX_SHARED_KEY) {
                if graph.is_some() {
                    return Err(invalid(
                        "a shared_key cursor is scoped by key_type, subtree or node",
                        "a graph is not a shared_key cursor's scope",
                    ));
                }
                let scope =
                    match byte(tlv, read_tags::SCOPE, "scope")? {
                        None | Some(0) => KeyScope::KeyType,
                        Some(1) => KeyScope::Subtree(subtree.ok_or_else(|| {
                            invalid("subtree is required", "a subtree scope names its root")
                        })?),
                        Some(2) => KeyScope::Node(node(tlv, read_tags::NODE, "node")?.ok_or_else(
                            || invalid("node is required", "a node scope names its node"),
                        )?),
                        Some(other) => {
                            return Err(invalid(
                                "scope: 0 key_type, 1 subtree, 2 node",
                                format!("got {other}"),
                            ));
                        }
                    };
                return Ok(ReadRequest {
                    read: Read::SharedCursorOpen {
                        key_type: need(tlv, read_tags::KEY_TYPE, "key_type")?,
                        attrs: match tlv.get(read_tags::ATTRS) {
                            None => None,
                            Some(_) => Some(keys(tlv, read_tags::ATTRS, "attrs")?),
                        },
                        scope,
                        filter: aligned_filter(tlv)?,
                    },
                    options: Options::Open { window },
                });
            }
            let attr = need(tlv, read_tags::ATTR, "attr: the column")?;
            let selector = match (index, subtree, graph) {
                (None, None, None) => Selector::All,
                (None, Some(root), None) => Selector::Subtree(root),
                (None, None, Some(graph)) => Selector::Graph(graph),
                (Some(INDEX_BY_STATE), None, None) => Selector::ByState {
                    node_type: need(tlv, read_tags::TYPE_KEY, "type_key")?,
                    state: need(tlv, read_tags::STATE, "state")?,
                },
                (Some(INDEX_ATTR_PRESENCE), None, None) => {
                    Selector::AttrPresence { attr: attr.clone() }
                }
                (Some(INDEX_TYPE_SCAN), None, None) => Selector::TypeScan {
                    node_type: need(tlv, read_tags::TYPE_KEY, "type_key")?,
                },
                (Some(INDEX_SET_PRESENCE), None, None) => Selector::SetPresence {
                    set: need(tlv, read_tags::SET_KEY, "set_key")?,
                },
                (Some(other), None, None) => {
                    return Err(invalid(
                        "index: 0 by_state, 1 attr_presence, 2 shared_key, 3 type_scan, 4 set_presence",
                        format!("unknown index kind {other}"),
                    ));
                }
                (Some(_), _, _) | (None, Some(_), Some(_)) => {
                    return Err(invalid(
                        "an index, a subtree or a graph — one of them",
                        "a column cursor's node set comes from one selector",
                    ));
                }
            };
            return Ok(ReadRequest {
                read: Read::CursorOpen {
                    attr,
                    selector,
                    filter: column_filter(tlv)?,
                    kernel: kernel(tlv)?,
                },
                options: Options::Open { window },
            });
        }
        FrameType::SchemaPlan | FrameType::SchemaTxn => {
            return Err(CommandError {
                code: codes::CAPABILITY_MISMATCH,
                hint: "SCHEMA_PLAN and SCHEMA_TXN over the wire are not carried yet".into(),
                detail: "the schema plane's op encoding is its own decision (SPEC-02 §12.23)"
                    .into(),
            });
        }
        _ => {
            return Err(CommandError {
                code: codes::CAPABILITY_MISMATCH,
                hint: "read frames: SNAPSHOT NODE_READ CURSOR_OPEN CURSOR_FETCH CURSOR_CLOSE BLOCKERS HISTORY SCHEMA_READ".into(),
                detail: "the frame is not a read command".into(),
            });
        }
    };
    Ok(ReadRequest {
        read,
        options: Options::Plain,
    })
}

fn entry(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut map = TlvMap::new();
    for (tag, value) in pairs {
        map.put(*tag, value.clone());
    }
    map.encode()
}

/// CURSOR_OPEN's ACK: the cursor, and the window it pages by.
pub fn cursor_open_payload(cursor: u64, window: (u32, u64)) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_u64(read_tags::CURSOR_ID, cursor);
    t.put(cursor_tags::WINDOW_ROWS, window.0.to_le_bytes().to_vec());
    t.put_u64(cursor_tags::WINDOW_BYTES, window.1);
    t.encode()
}

/// NODE_READ's ACK: the node's row, its scalars, a preview of every vector.
pub fn node_read_payload(view: &NodeView) -> Result<Vec<u8>, CommandError> {
    let mut t = TlvMap::new();
    t.put_u64(read_tags::NODE, u64::from(view.node.node));
    if let Some(graph) = &view.graph {
        t.put_str(read_tags::GRAPH, graph.as_str());
    }
    if let Some(ty) = &view.node.type_key {
        t.put_str(read_tags::TYPE_KEY, ty.as_str());
    }
    if let Some(state) = &view.node.state_key {
        t.put_str(read_tags::STATE, state.as_str());
    }
    if let Some(parent) = view.node.parent {
        t.put_u64(node_tags::PARENT, u64::from(parent));
    }
    let mut scalars = Vec::new();
    for (attr, value) in &view.scalars {
        let mut one = TlvMap::new();
        one.put_str(read_tags::ATTR, attr.as_str());
        one.put(node_tags::VALUE, value::inline(value));
        scalars.push(one.encode());
    }
    t.put(node_tags::SCALARS, encode_list(&scalars));
    let mut vectors = Vec::new();
    for vector in &view.vectors {
        let mut one = TlvMap::new();
        one.put_str(read_tags::ATTR, vector.attr.as_str());
        one.put_u64(node_tags::COUNT, vector.count);
        if let Some(k) = vector.first_k {
            one.put_u64(node_tags::FIRST_K, k);
        }
        if let Some(k) = vector.last_k {
            one.put_u64(node_tags::LAST_K, k);
        }
        for (tag, cells) in [
            (node_tags::HEAD, &vector.head),
            (node_tags::TAIL, &vector.tail),
        ] {
            let cells: Vec<Vec<u8>> = cells
                .iter()
                .map(|(k, value)| {
                    entry(&[
                        (node_tags::K, k.to_le_bytes().to_vec()),
                        (node_tags::VALUE, value::inline(value)),
                    ])
                })
                .collect();
            one.put(tag, encode_list(&cells));
        }
        vectors.push(one.encode());
    }
    t.put(node_tags::VECTORS, encode_list(&vectors));
    Ok(t.encode())
}

/// BLOCKERS' ACK: one entry per blocker.
pub fn blockers_payload(entries: &[BlockerEntry]) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = entries
        .iter()
        .map(|b| {
            let mut one = TlvMap::new();
            one.put_str(result_tags::KIND, b.kind);
            if let Some(transition) = &b.transition {
                one.put_str(result_tags::TRANSITION, transition.as_str());
            }
            one.put_str(result_tags::DETAIL, &b.detail);
            one.encode()
        })
        .collect();
    let mut t = TlvMap::new();
    t.put(result_tags::ENTRY, encode_list(&rows));
    t.encode()
}

/// HISTORY's ACK: one entry per event, in LSN order.
pub fn history_payload(events: &[HistoryEvent]) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = events
        .iter()
        .map(|e| {
            let mut one = TlvMap::new();
            one.put_u64(result_tags::LSN, e.lsn);
            one.put_str(result_tags::KIND, e.kind);
            one.put_str(result_tags::DETAIL, &e.detail);
            if let Some(author) = &e.author {
                one.put_str(result_tags::AUTHOR, author);
            }
            one.encode()
        })
        .collect();
    let mut t = TlvMap::new();
    t.put(result_tags::ENTRY, encode_list(&rows));
    t.encode()
}

/// What a DATA_ARROW header says besides the request it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrowMeta {
    /// SNAPSHOT, SCHEMA_READ: the epoch marker.
    pub epoch: Option<u64>,
    /// SCHEMA_READ: the catalog's schema epoch.
    pub schema_epoch: Option<u64>,
    /// A cursor page: the cursor, whether rows wait, whether the fetch goes on.
    pub page: Option<(u64, bool, bool)>,
}

impl ArrowMeta {
    pub const EMPTY: ArrowMeta = ArrowMeta {
        epoch: None,
        schema_epoch: None,
        page: None,
    };
}

/// A DATA_ARROW frame's header: the request it answers, and what it carries.
pub fn arrow_header(request_id: u64, meta: ArrowMeta) -> TlvMap {
    let mut t = TlvMap::new();
    t.put_u64(crate::tlv::TAG_REQUEST_ID, request_id);
    if let Some(epoch) = meta.epoch {
        t.put_u64(arrow_tags::EPOCH, epoch);
    }
    if let Some(epoch) = meta.schema_epoch {
        t.put_u64(arrow_tags::SCHEMA_EPOCH, epoch);
    }
    if let Some((cursor, remaining, more)) = meta.page {
        t.put_u64(read_tags::CURSOR_ID, cursor);
        t.put(arrow_tags::REMAINING, vec![u8::from(remaining)]);
        t.put(arrow_tags::MORE, vec![u8::from(more)]);
    }
    t
}

/// A NOTICE: a watch paused or resumed (§6, §12.21).
pub fn notice_payload(watch: u64, what: u16) -> Vec<u8> {
    let mut t = TlvMap::new();
    t.put_u64(notice_tags::WATCH_ID, watch);
    t.put(notice_tags::NOTICE, what.to_le_bytes().to_vec());
    t.encode()
}

/// The error of a payload that cannot be built: internal, named.
pub fn payload_error(what: &'static str, e: impl fmt::Display) -> CommandError {
    CommandError {
        code: codes::INTERNAL,
        hint: String::new(),
        detail: format!("{what}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lattice_core::value::{Decimal, RecordValue};
    use lattice_tx::read::{AggFn, Budget, Direction, KeyScope, Selector, VectorPreview};

    fn map(pairs: &[(u16, Vec<u8>)]) -> TlvMap {
        let mut t = TlvMap::new();
        for (tag, value) in pairs {
            t.put(*tag, value.clone());
        }
        t
    }

    fn s(text: &str) -> Vec<u8> {
        text.as_bytes().to_vec()
    }

    fn n(v: u64) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    /// A node id is a `u32` on the wire.
    fn node_id(v: u32) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    fn decode(ft: FrameType, pairs: &[(u16, Vec<u8>)]) -> Result<ReadRequest, CommandError> {
        decode_read(ft, &map(pairs))
    }

    /// Every read frame decodes to the read it names.
    #[test]
    fn every_read_frame_decodes() {
        let plain = ReadRequest {
            options: Options::Plain,
            read: Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        };
        assert_eq!(decode(FrameType::Snapshot, &[]), Ok(plain));
        assert_eq!(
            decode(
                FrameType::Snapshot,
                &[(read_tags::GRAPH, s("pm")), (read_tags::AT_EPOCH, n(42))]
            ),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::Snapshot {
                    graph: Some(Key::parse("pm").expect("key")),
                    subtree: None,
                    at_epoch: Some(42)
                }
            })
        );
        assert_eq!(
            decode(FrameType::Snapshot, &[(read_tags::SUBTREE, node_id(7))]).expect("a subtree"),
            ReadRequest {
                options: Options::Plain,
                read: Read::Snapshot {
                    graph: None,
                    subtree: Some(lattice_core::ids::NodeId(7)),
                    at_epoch: None
                }
            }
        );
        assert_eq!(
            decode(FrameType::SchemaRead, &[(read_tags::AT_EPOCH, n(9))]),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::SchemaRead { at_epoch: Some(9) }
            })
        );
        assert_eq!(
            decode(FrameType::NodeRead, &[(read_tags::NODE, node_id(3))]),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::NodeRead {
                    node: lattice_core::ids::NodeId(3)
                }
            })
        );
        assert_eq!(
            decode(FrameType::Blockers, &[(read_tags::NODE, node_id(3))]),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::Blockers {
                    node: lattice_core::ids::NodeId(3)
                }
            })
        );
        assert_eq!(
            decode(
                FrameType::History,
                &[
                    (read_tags::NODE, node_id(3)),
                    (result_tags::RANGE_FROM, n(10)),
                    (result_tags::RANGE_TO, n(20))
                ]
            ),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::History {
                    node: lattice_core::ids::NodeId(3),
                    range: Some((10, 20))
                }
            })
        );
        assert_eq!(
            decode(FrameType::CursorClose, &[(read_tags::CURSOR_ID, n(5))]),
            Ok(ReadRequest {
                options: Options::Plain,
                read: Read::CursorClose { cursor: 5 }
            })
        );
    }

    /// CURSOR_OPEN: every index kind, the two scopes, a filter, a kernel, a
    /// window; the shared_key cursor with its attribute list and scope.
    #[test]
    fn cursor_open_decodes_its_every_form() {
        let key = |s: &str| Key::parse(s).expect("key");
        let open = |pairs: &[(u16, Vec<u8>)]| decode(FrameType::CursorOpen, pairs).expect("open");
        let whole = open(&[(read_tags::ATTR, s("amount"))]);
        assert_eq!(
            whole.read,
            Read::CursorOpen {
                attr: key("amount"),
                selector: Selector::All,
                filter: CursorFilter::default(),
                kernel: None
            }
        );
        assert_eq!(
            whole.options,
            Options::Open {
                window: Size {
                    rows: None,
                    bytes: None
                }
            },
            "the window defaults to the profile's"
        );
        let by_state = open(&[
            (read_tags::ATTR, s("amount")),
            (read_tags::INDEX, vec![INDEX_BY_STATE]),
            (read_tags::TYPE_KEY, s("task")),
            (read_tags::STATE, s("open")),
        ]);
        assert_eq!(
            by_state.read,
            Read::CursorOpen {
                attr: key("amount"),
                selector: Selector::ByState {
                    node_type: key("task"),
                    state: key("open")
                },
                filter: CursorFilter::default(),
                kernel: None
            }
        );
        let presence = open(&[
            (read_tags::ATTR, s("amount")),
            (read_tags::INDEX, vec![INDEX_ATTR_PRESENCE]),
        ]);
        assert_eq!(
            presence.read,
            Read::CursorOpen {
                attr: key("amount"),
                selector: Selector::AttrPresence {
                    attr: key("amount")
                },
                filter: CursorFilter::default(),
                kernel: None
            }
        );
        let scan = open(&[
            (read_tags::ATTR, s("amount")),
            (read_tags::INDEX, vec![INDEX_TYPE_SCAN]),
            (read_tags::TYPE_KEY, s("task")),
        ]);
        assert!(matches!(
            scan.read,
            Read::CursorOpen {
                selector: Selector::TypeScan { .. },
                ..
            }
        ));
        let set = open(&[
            (read_tags::ATTR, s("amount")),
            (read_tags::INDEX, vec![INDEX_SET_PRESENCE]),
            (read_tags::SET_KEY, s("task_meta")),
        ]);
        assert!(matches!(
            set.read,
            Read::CursorOpen {
                selector: Selector::SetPresence { .. },
                ..
            }
        ));
        let under = open(&[
            (read_tags::ATTR, s("amount")),
            (read_tags::SUBTREE, node_id(4)),
        ]);
        assert!(matches!(
            under.read,
            Read::CursorOpen {
                selector: Selector::Subtree(lattice_core::ids::NodeId(4)),
                ..
            }
        ));
        let in_graph = open(&[(read_tags::ATTR, s("amount")), (read_tags::GRAPH, s("pm"))]);
        assert!(matches!(
            in_graph.read,
            Read::CursorOpen {
                selector: Selector::Graph(_),
                ..
            }
        ));

        let filtered = open(&[
            (read_tags::ATTR, s("temp")),
            (read_tags::K_FROM, n(10)),
            (read_tags::K_TO, n(20)),
            (cursor_tags::VALUE_FROM, value::inline(&Value::I64(5))),
            (cursor_tags::VALUE_TO, value::inline(&Value::I64(9))),
            (cursor_tags::KERNEL, vec![2]),
            (cursor_tags::KERNEL_K, 3u32.to_le_bytes().to_vec()),
            (cursor_tags::KERNEL_DIRECTION, vec![1]),
            (cursor_tags::WINDOW_ROWS, 100u32.to_le_bytes().to_vec()),
            (cursor_tags::WINDOW_BYTES, n(4096)),
        ]);
        assert_eq!(
            filtered.read,
            Read::CursorOpen {
                attr: key("temp"),
                selector: Selector::All,
                filter: CursorFilter {
                    k: Some((10, 20)),
                    value: Some((Value::I64(5), Value::I64(9)))
                },
                kernel: Some(Kernel::TopK {
                    k: 3,
                    direction: Direction::Least
                })
            }
        );
        assert_eq!(
            filtered.options,
            Options::Open {
                window: Size {
                    rows: Some(100),
                    bytes: Some(4096)
                }
            }
        );
        let aggregate = open(&[
            (read_tags::ATTR, s("temp")),
            (cursor_tags::KERNEL, vec![3]),
            (cursor_tags::KERNEL_FN, s("avg")),
        ]);
        assert!(matches!(
            aggregate.read,
            Read::CursorOpen {
                kernel: Some(Kernel::Aggregate { f: AggFn::Avg }),
                ..
            }
        ));
        let latest = open(&[(read_tags::ATTR, s("temp")), (cursor_tags::KERNEL, vec![1])]);
        assert!(matches!(
            latest.read,
            Read::CursorOpen {
                kernel: Some(Kernel::LatestPerNode),
                ..
            }
        ));

        let shared = open(&[
            (read_tags::INDEX, vec![INDEX_SHARED_KEY]),
            (read_tags::KEY_TYPE, s("ordinal")),
            (read_tags::ATTRS, encode_list(&[s("temp"), s("label")])),
            (read_tags::SCOPE, vec![1]),
            (read_tags::SUBTREE, node_id(4)),
            (read_tags::K_FROM, n(1)),
            (read_tags::K_TO, n(2)),
            (
                cursor_tags::VALUE_RANGES,
                encode_list(&[entry(&[
                    (read_tags::ATTR, s("temp")),
                    (cursor_tags::VALUE_FROM, value::inline(&Value::F64(0.5))),
                    (cursor_tags::VALUE_TO, value::inline(&Value::F64(1.5))),
                ])]),
            ),
        ]);
        assert_eq!(
            shared.read,
            Read::SharedCursorOpen {
                key_type: key("ordinal"),
                attrs: Some(vec![key("temp"), key("label")]),
                scope: KeyScope::Subtree(lattice_core::ids::NodeId(4)),
                filter: AlignedFilter {
                    k: Some((1, 2)),
                    values: BTreeMap::from([(key("temp"), (Value::F64(0.5), Value::F64(1.5)))])
                }
            }
        );
        let one_node = open(&[
            (read_tags::INDEX, vec![INDEX_SHARED_KEY]),
            (read_tags::KEY_TYPE, s("ordinal")),
            (read_tags::SCOPE, vec![2]),
            (read_tags::NODE, node_id(8)),
        ]);
        assert!(matches!(
            one_node.read,
            Read::SharedCursorOpen {
                scope: KeyScope::Node(lattice_core::ids::NodeId(8)),
                attrs: None,
                ..
            }
        ));
    }

    /// CURSOR_FETCH: the allowance, whole or in halves; omitted, it is the
    /// cursor's window.
    #[test]
    fn cursor_fetch_takes_its_allowance() {
        let fetch = decode(
            FrameType::CursorFetch,
            &[
                (read_tags::CURSOR_ID, n(5)),
                (cursor_tags::BUDGET_ROWS, 10u32.to_le_bytes().to_vec()),
                (cursor_tags::BUDGET_BYTES, n(2048)),
            ],
        )
        .expect("fetch");
        assert!(matches!(fetch.read, Read::CursorFetch { cursor: 5, .. }));
        assert_eq!(
            fetch.options,
            Options::Fetch {
                budget: Size {
                    rows: Some(10),
                    bytes: Some(2048)
                }
            }
        );
        let bare =
            decode(FrameType::CursorFetch, &[(read_tags::CURSOR_ID, n(5))]).expect("a bare fetch");
        assert_eq!(
            bare.options,
            Options::Fetch {
                budget: Size {
                    rows: None,
                    bytes: None
                }
            }
        );
        let rows_only = decode(
            FrameType::CursorFetch,
            &[
                (read_tags::CURSOR_ID, n(5)),
                (cursor_tags::BUDGET_ROWS, 1u32.to_le_bytes().to_vec()),
            ],
        )
        .expect("rows only");
        assert_eq!(
            rows_only.options,
            Options::Fetch {
                budget: Size {
                    rows: Some(1),
                    bytes: None
                }
            }
        );
        let _ = Budget { rows: 1, bytes: 0 };
    }

    /// What is wrong is `INVALID_KEY`, and the hint names it; an unknown
    /// index kind lists the known ones.
    #[test]
    fn read_refusals_name_what_is_wrong() {
        let refused = |ft: FrameType, pairs: &[(u16, Vec<u8>)], hint: &str| {
            let err = decode(ft, pairs).expect_err("refused");
            assert_eq!(err.code, codes::INVALID_KEY, "{err:?}");
            assert!(err.hint.contains(hint), "{hint}: {err:?}");
        };
        refused(
            FrameType::CursorOpen,
            &[(read_tags::ATTR, s("amount")), (read_tags::ORDER, s("asc"))],
            "only ascending exists in v1",
        );
        refused(
            FrameType::CursorOpen,
            &[(read_tags::ATTR, s("amount")), (read_tags::INDEX, vec![9])],
            "0 by_state, 1 attr_presence, 2 shared_key",
        );
        refused(
            FrameType::CursorOpen,
            &[
                (read_tags::ATTR, s("amount")),
                (read_tags::INDEX, vec![INDEX_TYPE_SCAN]),
                (read_tags::TYPE_KEY, s("task")),
                (read_tags::SUBTREE, node_id(4)),
            ],
            "one of them",
        );
        refused(FrameType::CursorOpen, &[], "attr: the column");
        refused(
            FrameType::CursorOpen,
            &[(read_tags::ATTR, s("temp")), (cursor_tags::KERNEL, vec![2])],
            "kernel_k is required",
        );
        refused(
            FrameType::CursorOpen,
            &[
                (read_tags::ATTR, s("temp")),
                (cursor_tags::KERNEL, vec![3]),
                (cursor_tags::KERNEL_FN, s("median")),
            ],
            "sum, avg, min, max, count, first, latest",
        );
        refused(
            FrameType::CursorOpen,
            &[(read_tags::ATTR, s("temp")), (read_tags::K_FROM, n(1))],
            "k_from and k_to come together",
        );
        refused(
            FrameType::CursorOpen,
            &[
                (read_tags::ATTR, s("temp")),
                (cursor_tags::WINDOW_ROWS, 0u32.to_le_bytes().to_vec()),
            ],
            "at least one row",
        );
        refused(
            FrameType::CursorOpen,
            &[(read_tags::INDEX, vec![INDEX_SHARED_KEY])],
            "key_type",
        );
        refused(
            FrameType::CursorOpen,
            &[
                (read_tags::INDEX, vec![INDEX_SHARED_KEY]),
                (read_tags::KEY_TYPE, s("ordinal")),
                (read_tags::SCOPE, vec![7]),
            ],
            "0 key_type, 1 subtree, 2 node",
        );
        refused(
            FrameType::Snapshot,
            &[
                (read_tags::GRAPH, s("pm")),
                (read_tags::SUBTREE, node_id(4)),
            ],
            "not both",
        );
        refused(
            FrameType::Snapshot,
            &[(read_tags::GRAPH, s("not a key!"))],
            "a key",
        );
        let err =
            decode(FrameType::Snapshot, &[(read_tags::GRAPH, vec![0xFF])]).expect_err("not utf8");
        assert_eq!(err.code, codes::INVALID_KEY);
        assert!(err.detail.contains("not utf8"), "{err:?}");
        let err = decode(FrameType::NodeRead, &[(read_tags::NODE, n(3))]).expect_err("a u64 node");
        assert!(
            err.hint.contains("node: 4 bytes"),
            "a node id is a u32: {err:?}"
        );
        refused(FrameType::NodeRead, &[], "node is required");
        refused(
            FrameType::History,
            &[(read_tags::NODE, node_id(1)), (result_tags::RANGE_TO, n(9))],
            "come together",
        );
        refused(FrameType::CursorFetch, &[], "cursor_id is required");

        // The schema plane is not carried yet: by name, not by silence.
        let err = decode(FrameType::SchemaPlan, &[]).expect_err("not carried");
        assert_eq!(err.code, codes::CAPABILITY_MISMATCH);
        assert!(err.hint.contains("SCHEMA_PLAN"));
        let err = decode(FrameType::Ping, &[]).expect_err("not a read");
        assert_eq!(err.code, codes::CAPABILITY_MISMATCH);
        assert!(err.hint.contains("read frames"));
    }

    /// A list is a count and length-prefixed items; it comes back apart,
    /// and a cut one is refused.
    #[test]
    fn lists_cross_and_are_checked() {
        let items = vec![s("one"), Vec::new(), s("three"), vec![0, 255]];
        let bytes = encode_list(&items);
        assert_eq!(
            decode_list(&bytes),
            Ok(vec![&b"one"[..], &b""[..], &b"three"[..], &[0u8, 255][..]])
        );
        assert!(decode_list(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode_list(&[1, 0, 0, 0]).is_err());
        assert!(decode_list(&[]).is_err());
    }

    /// NODE_READ's inline TLV: the node's row, every scalar with its value,
    /// a preview of every vector.
    #[test]
    fn node_read_crosses_inline() {
        let view = NodeView {
            node: lattice_tx::read::NodeRow {
                node: 7,
                graph: 1,
                type_code: 0,
                state: 0,
                epoch: 3,
                parent: Some(2),
                type_key: Some(Key::parse("task").expect("key")),
                state_key: Some(Key::parse("open").expect("key")),
            },
            graph: Some(Key::parse("pm").expect("key")),
            scalars: vec![
                (
                    Key::parse("title").expect("key"),
                    Value::str("a title").expect("string"),
                ),
                (
                    Key::parse("price").expect("key"),
                    Value::Decimal(Decimal::new(1999, 10, 2).expect("decimal")),
                ),
                (
                    Key::parse("point").expect("key"),
                    Value::Record(
                        RecordValue::from_pairs(&[(0, Value::F64(1.5)), (1, Value::Enum(1))])
                            .expect("record"),
                    ),
                ),
            ],
            vectors: vec![VectorPreview {
                attr: Key::parse("temp").expect("key"),
                count: 1000,
                first_k: Some(0),
                last_k: Some(999),
                head: vec![(0, Value::F64(1.0)), (1, Value::F64(2.0))],
                tail: vec![(999, Value::F64(3.0))],
            }],
        };
        let t = TlvMap::decode(&node_read_payload(&view).expect("the payload")).expect("tlv");
        assert_eq!(t.get_u64(read_tags::NODE), Some(7));
        assert_eq!(t.get_str(read_tags::GRAPH), Some("pm"));
        assert_eq!(t.get_str(read_tags::TYPE_KEY), Some("task"));
        assert_eq!(t.get_str(read_tags::STATE), Some("open"));
        assert_eq!(t.get_u64(node_tags::PARENT), Some(2));
        let scalars = list(&t, node_tags::SCALARS, "scalars").expect("the scalars");
        assert_eq!(scalars.len(), 3);
        assert_eq!(scalars[0].get_str(read_tags::ATTR), Some("title"));
        assert_eq!(
            scalars[0].get(node_tags::VALUE).map(value::decode_inline),
            Some(Ok(Value::str("a title").expect("string")))
        );
        assert_eq!(
            scalars[2].get(node_tags::VALUE).map(value::decode_inline),
            Some(Ok(view.scalars[2].1.clone())),
            "a record crosses whole"
        );
        let vectors = list(&t, node_tags::VECTORS, "vectors").expect("the vectors");
        assert_eq!(vectors.len(), 1);
        let vector = &vectors[0];
        assert_eq!(vector.get_str(read_tags::ATTR), Some("temp"));
        assert_eq!(vector.get_u64(node_tags::COUNT), Some(1000));
        assert_eq!(vector.get_u64(node_tags::FIRST_K), Some(0));
        assert_eq!(vector.get_u64(node_tags::LAST_K), Some(999));
        let head = list(vector, node_tags::HEAD, "head").expect("the head");
        assert_eq!(
            (
                head.len(),
                head[1].get_u64(node_tags::K),
                head[1].get(node_tags::VALUE).map(value::decode_inline)
            ),
            (2, Some(1), Some(Ok(Value::F64(2.0))))
        );
    }

    /// BLOCKERS and HISTORY answer one entry per row; a notice names its
    /// watch; a DATA_ARROW header says what it carries.
    #[test]
    fn entries_headers_and_notices() {
        let t = TlvMap::decode(&blockers_payload(&[
            BlockerEntry {
                kind: "unmet_rule",
                transition: Some(Key::parse("finish").expect("key")),
                detail: "has_title is unmet".into(),
            },
            BlockerEntry {
                kind: "inhibited",
                transition: None,
                detail: "INHIBIT from 4".into(),
            },
        ]))
        .expect("tlv");
        let entries = list(&t, result_tags::ENTRY, "entries").expect("entries");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].get_str(result_tags::KIND), Some("unmet_rule"));
        assert_eq!(entries[0].get_str(result_tags::TRANSITION), Some("finish"));
        assert_eq!(entries[1].get_str(result_tags::TRANSITION), None);

        let t = TlvMap::decode(&history_payload(&[
            HistoryEvent {
                lsn: 12,
                kind: "action",
                detail: "fired finish".into(),
                author: Some("alice".into()),
            },
            HistoryEvent {
                lsn: 13,
                kind: "attr",
                detail: "title set".into(),
                author: None,
            },
        ]))
        .expect("tlv");
        let events = list(&t, result_tags::ENTRY, "entries").expect("entries");
        assert_eq!(
            (
                events[0].get_u64(result_tags::LSN),
                events[0].get_str(result_tags::AUTHOR),
                events[1].get_str(result_tags::AUTHOR),
                events[1].get_str(result_tags::KIND)
            ),
            (Some(12), Some("alice"), None, Some("attr"))
        );

        let open = TlvMap::decode(&cursor_open_payload(9, (64, 8192))).expect("tlv");
        assert_eq!(open.get_u64(read_tags::CURSOR_ID), Some(9));
        assert_eq!(
            open.get(cursor_tags::WINDOW_ROWS),
            Some(&64u32.to_le_bytes()[..])
        );
        assert_eq!(open.get_u64(cursor_tags::WINDOW_BYTES), Some(8192));

        let header = arrow_header(
            77,
            ArrowMeta {
                epoch: Some(5),
                schema_epoch: None,
                page: Some((9, true, false)),
            },
        );
        assert_eq!(header.request_id_value(), Some(77));
        assert_eq!(header.get_u64(arrow_tags::EPOCH), Some(5));
        assert_eq!(header.get_u64(read_tags::CURSOR_ID), Some(9));
        assert_eq!(header.get(arrow_tags::REMAINING), Some(&[1][..]));
        assert_eq!(header.get(arrow_tags::MORE), Some(&[0][..]));
        let bare = arrow_header(1, ArrowMeta::EMPTY);
        assert_eq!(
            bare.len(),
            1,
            "a header without a page carries only the request"
        );

        let notice = TlvMap::decode(&notice_payload(3, notice_tags::WATCH_PAUSED)).expect("tlv");
        assert_eq!(notice.get_u64(notice_tags::WATCH_ID), Some(3));
        assert_eq!(
            notice.get(notice_tags::NOTICE),
            Some(&1u16.to_le_bytes()[..])
        );
    }
}
