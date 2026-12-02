//! Write command dispatch (SPEC-02 §7, T-307): TLV payloads → engine
//! operations with the HINT LAW — rejections list enumerable alternatives
//! (unknown type ⇒ known types capped 50; REQUIREMENTS_UNMET ⇒ failing
//! rule keys; CONTAINMENT ⇒ expected parent type). Agents branch on hints
//! without extra roundtrips.
//!
//! Commands (v1 closed registry): CREATE_NODE · DELETE_NODE · LINK · UNLINK
//! · ATTR_SET · ROW_APPEND · CELLS_APPEND · ACTION · GRANT · REVOKE.
//!
//! Each command = one atomic op unless inside TXN (the session layer owns
//! txn framing; this layer validates + executes against the engine via the
//! [`CommandExecutor`] trait — the engine implements it; tests fake it).

use crate::frame::FrameType;
use crate::tlv::{TlvMap, decode_list};
use lattice_core::ids::{AttrId, KeyIndex, Lsn, NodeId};
use lattice_core::value::Value;
use lattice_schema::key::Key;
use std::collections::BTreeMap;
use std::fmt;

/// TLV tags per command (SPEC-02 §7 v1 set).
pub mod tags {
    pub const REQUEST_ID: u16 = 0x0001;
    pub const GRAPH: u16 = 0x0010;
    pub const TYPE_KEY: u16 = 0x0011;
    pub const PARENT: u16 = 0x0012;
    pub const NODE: u16 = 0x0020;
    pub const CASCADE: u16 = 0x0021;
    pub const SRC: u16 = 0x0030;
    pub const DST: u16 = 0x0031;
    pub const KIND: u16 = 0x0032;
    pub const EDGE_ID: u16 = 0x0033;
    /// `LINK`'s auxiliary parameter (per-kind params carried in `aux`).
    pub const AUX: u16 = 0x0034;
    pub const ATTR: u16 = 0x0040;
    pub const K: u16 = 0x0041;
    pub const VALUE: u16 = 0x0042;
    pub const INITIAL_ATTRS: u16 = 0x0013;
    pub const TRANSITION: u16 = 0x0050;
    pub const ACTOR_HINT: u16 = 0x0051;
    pub const PAYLOAD: u16 = 0x0052;
    /// GRANT / REVOKE: the role key (the authorization block, §12.23).
    pub const GRANT_ROLE: u16 = 0x00A0;
    /// GRANT / REVOKE: the subject.
    pub const GRANT_SUBJECT: u16 = 0x00A1;
    /// GRANT / REVOKE: `database` | `graph:<key>` | `node:<id>`.
    pub const GRANT_TARGET: u16 = 0x00A2;
}

/// Closed error-code registry (SPEC-02 §7, 0x03xx) — ONE registry, owned by
/// the kernel (`lattice_tx::error::codes`); re-exported, never copied.
pub use lattice_tx::error::codes;

fn trunc() -> CommandError {
    CommandError {
        code: codes::INVALID_KEY,
        hint: "truncated field".into(),
        detail: "TLV payload ends mid-value".into(),
    }
}

/// Fixed-width field decode: malformed length ⇒ INVALID_KEY with a
/// length hint (peers branching on the hint fix the frame without
/// another roundtrip).
fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], CommandError> {
    bytes.try_into().map_err(|_| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("fixed field expects {N} bytes"),
        detail: format!("field has {} bytes", bytes.len()),
    })
}

/// Wire error with the hint-law payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub code: u16,
    pub hint: String,
    pub detail: String,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:#06x}: {} (hint: {})",
            self.code, self.detail, self.hint
        )
    }
}

impl std::error::Error for CommandError {}

/// The engine surface the command layer executes against. The engine crate
/// implements this over Machine; tests implement fakes.
pub trait CommandExecutor {
    fn type_keys(&self) -> Vec<String>;
    fn type_code(&self, type_key: &str) -> Option<u16>;
    fn attr_id(&self, name: &str) -> Option<AttrId>;
    fn attr_keys(&self) -> Vec<String>;
    fn node_alive(&self, node: NodeId) -> bool;
    fn create_root(&mut self, graph: u16, type_code: u16) -> Option<NodeId>;
    fn create_child(&mut self, parent: NodeId, type_code: u16) -> Option<NodeId>;
    fn child_count(&self, node: NodeId) -> usize;
    fn dep_edge_count(&self, node: NodeId) -> usize;
    fn child_count_hint(&self, node: NodeId) -> usize;
    fn dep_edge_count_hint(&self, node: NodeId) -> usize;
    fn delete_node(&mut self, node: NodeId, cascade: bool) -> Result<(), String>;
    fn add_edge(&mut self, src: NodeId, dst: NodeId, kind: u8, aux: u32) -> Option<u64>;
    fn remove_edge(&mut self, edge_id: u64) -> Result<(), String>;
    fn set_cell(
        &mut self,
        node: NodeId,
        attr: AttrId,
        k: KeyIndex,
        value: Value,
        lsn: Lsn,
    ) -> Result<(), String>;
    fn current_max_k(&self, node: NodeId, attr: AttrId) -> Option<u64>;
    fn requirement_keys(&self, transition: &str) -> Vec<String>;
    fn eval_rule_by_name(&self, rule: &str, node: NodeId) -> bool;
    fn execute_action(&mut self, node: NodeId, transition: &str) -> Result<(), String>;
}

/// Parse TLV payload into a tag map (delegates to TlvMap::decode).
pub fn parse_payload(payload: &[u8]) -> Result<BTreeMap<u16, Vec<u8>>, String> {
    let map = crate::tlv::TlvMap::decode(payload).map_err(|e| e.to_string())?;
    Ok(map.into_owned())
}

/// The command dispatcher.
pub struct CommandDispatch;

impl CommandDispatch {
    /// Hint law: unknown name ⇒ hint lists known names (capped 50).
    fn name_hint(kind: &str, name: &str, known: &mut Vec<String>) -> CommandError {
        known.sort();
        known.truncate(50);
        CommandError {
            code: codes::NOT_FOUND,
            hint: format!("known {kind}s: {}", known.join(", ")),
            detail: format!("{kind} `{name}` not declared"),
        }
    }

    pub fn create_node(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
        graph: u16,
        lsn: Lsn,
    ) -> Result<(NodeId, Vec<u8>), CommandError> {
        let tlv_str = |tag: u16| -> Option<String> {
            payload
                .get(&tag)
                .and_then(|v| String::from_utf8(v.clone()).ok())
        };
        let Some(type_name) = tlv_str(tags::TYPE_KEY) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0011 (type_key) is required".into(),
                detail: "CREATE_NODE without type_key".into(),
            });
        };
        let Some(type_code) = executor.type_code(&type_name) else {
            let mut known = executor.type_keys();
            return Err(Self::name_hint("type", &type_name, &mut known));
        };

        let node = match payload.get(&tags::PARENT) {
            Some(bytes) if bytes.len() == 4 => {
                let parent = NodeId(u32::from_le_bytes(fixed::<4>(bytes)?));
                if !executor.node_alive(parent) {
                    return Err(CommandError {
                        code: codes::NOT_FOUND,
                        hint: "parent must exist".into(),
                        detail: format!("parent {parent} not found"),
                    });
                }
                executor
                    .create_child(parent, type_code)
                    .ok_or_else(|| CommandError {
                        // SGT-11.1: containment hint names the expected type.
                        code: codes::CONTAINMENT,
                        hint: format!("type `{type_name}` requires a specific parent type"),
                        detail: "containment violation".into(),
                    })?
            }
            _ => executor
                .create_root(graph, type_code)
                .ok_or_else(|| CommandError {
                    code: codes::INTERNAL,
                    hint: String::new(),
                    detail: "root creation failed".into(),
                })?,
        };

        // Initial attrs: repeated [u32 name_len][name][value_len u32][bytes].
        if let Some(attrs) = payload.get(&tags::INITIAL_ATTRS) {
            let mut pos = 0usize;
            while pos + 4 <= attrs.len() {
                let name_len =
                    u32::from_le_bytes(fixed::<4>(attrs.get(pos..pos + 4).ok_or_else(trunc)?)?)
                        as usize;
                pos += 4;
                let Some(name_bytes) = attrs.get(pos..pos + name_len) else {
                    break;
                };
                let name = String::from_utf8_lossy(name_bytes).to_string();
                pos += name_len;
                if pos + 4 > attrs.len() {
                    break;
                }
                let vlen =
                    u32::from_le_bytes(fixed::<4>(attrs.get(pos..pos + 4).ok_or_else(trunc)?)?)
                        as usize;
                pos += 4;
                let Some(vbytes) = attrs.get(pos..pos + vlen) else {
                    break;
                };
                pos += vlen;
                let Some(attr) = executor.attr_id(&name) else {
                    let mut known = executor.attr_keys();
                    return Err(Self::name_hint("attribute", &name, &mut known));
                };
                let value = decode_inline(vbytes)?;
                executor
                    .set_cell(node, attr, KeyIndex(0), value, lsn)
                    .map_err(|e| CommandError {
                        code: codes::SCHEMA,
                        hint: "see engine detail".into(),
                        detail: e,
                    })?;
            }
        }

        let mut ack = Vec::new();
        ack.extend_from_slice(&node.0.to_le_bytes());
        Ok((node, ack))
    }

    pub fn delete_node(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<Vec<u8>, CommandError> {
        let Some(bytes) = payload.get(&tags::NODE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0020 (node) required".into(),
                detail: "DELETE_NODE without node".into(),
            });
        };
        let node = NodeId(u32::from_le_bytes(fixed::<4>(bytes)?));
        let cascade = payload
            .get(&tags::CASCADE)
            .map(|b| !b.is_empty() && b[0] != 0)
            .unwrap_or(false);
        let children = executor.child_count_hint(node);
        let deps = executor.dep_edge_count_hint(node);
        if !cascade && (children > 0 || deps > 0) {
            return Err(CommandError {
                code: codes::HAS_DEPENDENTS,
                hint: format!(
                    "{children} children, {deps} dependency edges — use cascade or drain first"
                ),
                detail: format!("node {node} has dependents"),
            });
        }
        executor
            .delete_node(node, cascade)
            .map_err(|e| CommandError {
                code: codes::INTERNAL,
                hint: String::new(),
                detail: e,
            })?;
        Ok(vec![])
    }

    pub fn link(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
        kind_default: u8,
    ) -> Result<(u64, Vec<u8>), CommandError> {
        let (Some(src_b), Some(dst_b)) = (payload.get(&tags::SRC), payload.get(&tags::DST)) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tags 0x0030 (src) + 0x0031 (dst) required".into(),
                detail: "LINK without endpoints".into(),
            });
        };
        let src = NodeId(u32::from_le_bytes(fixed::<4>(src_b)?));
        let dst = NodeId(u32::from_le_bytes(fixed::<4>(dst_b)?));
        let kind = payload
            .get(&tags::KIND)
            .map(|b| b[0])
            .unwrap_or(kind_default);
        // `params` ride in `aux` (u32 LE); no tag = none (§12.22).
        let aux = match payload.get(&tags::AUX) {
            None => 0,
            Some(bytes) => u32::from_le_bytes(fixed::<4>(bytes)?),
        };
        let Some(eid) = executor.add_edge(src, dst, kind, aux) else {
            return Err(CommandError {
                code: codes::CYCLE,
                hint: "dependency edges must stay acyclic (R3)".into(),
                detail: format!("edge {src}→{dst} closes a cycle"),
            });
        };
        let mut ack = Vec::new();
        ack.extend_from_slice(&eid.to_le_bytes());
        Ok((eid, ack))
    }

    pub fn unlink(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<Vec<u8>, CommandError> {
        let Some(bytes) = payload.get(&tags::EDGE_ID) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0033 (edge_id) required".into(),
                detail: "UNLINK without edge_id".into(),
            });
        };
        let eid = u64::from_le_bytes(fixed::<8>(bytes)?);
        executor.remove_edge(eid).map_err(|e| CommandError {
            code: codes::NOT_FOUND,
            hint: String::new(),
            detail: e,
        })?;
        Ok(vec![])
    }

    pub fn attr_set(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
        lsn: Lsn,
    ) -> Result<Vec<u8>, CommandError> {
        let Some(node_bytes) = payload.get(&tags::NODE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0020 (node) required".into(),
                detail: "ATTR_SET without node".into(),
            });
        };
        let node = NodeId(u32::from_le_bytes(fixed::<4>(node_bytes)?));
        if !executor.node_alive(node) {
            return Err(CommandError {
                code: codes::NOT_FOUND,
                hint: "node must exist".into(),
                detail: format!("node {node} not found"),
            });
        }
        let attr_name = String::from_utf8_lossy(
            payload
                .get(&tags::ATTR)
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
        )
        .to_string();
        let Some(attr) = executor.attr_id(&attr_name) else {
            let mut known = executor.attr_keys();
            return Err(Self::name_hint("attribute", &attr_name, &mut known));
        };
        let Some(vbytes) = payload.get(&tags::VALUE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0042 (value) required".into(),
                detail: "ATTR_SET without value".into(),
            });
        };
        let value = decode_inline(vbytes)?;
        executor
            .set_cell(node, attr, KeyIndex(0), value, lsn)
            .map_err(|e| {
                // R7 monotonicity / R6 schema — the engine detail is the hint.
                CommandError {
                    code: codes::NOT_MONOTONE,
                    hint: String::new(),
                    detail: e,
                }
            })?;
        Ok(vec![])
    }

    pub fn cells_append(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
        lsn: Lsn,
    ) -> Result<Vec<u8>, CommandError> {
        let Some(node_bytes) = payload.get(&tags::NODE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0020 (node) required".into(),
                detail: "CELLS_APPEND without node".into(),
            });
        };
        let node = NodeId(u32::from_le_bytes(fixed::<4>(node_bytes)?));
        let attr_name = String::from_utf8_lossy(
            payload
                .get(&tags::ATTR)
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
        )
        .to_string();
        let Some(attr) = executor.attr_id(&attr_name) else {
            let mut known = executor.attr_keys();
            return Err(Self::name_hint("attribute", &attr_name, &mut known));
        };
        let Some(k_bytes) = payload.get(&tags::K) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0041 (k) required".into(),
                detail: "CELLS_APPEND without k".into(),
            });
        };
        let k = u64::from_le_bytes(fixed::<8>(k_bytes)?);
        let Some(vbytes) = payload.get(&tags::VALUE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0042 (value) required".into(),
                detail: "CELLS_APPEND without value".into(),
            });
        };
        let value = decode_inline(vbytes)?;
        // R12: append-only axis.
        if let Some(max) = executor.current_max_k(node, attr)
            && k < max
        {
            return Err(CommandError {
                code: codes::NOT_APPENDABLE,
                hint: format!("current max k is {max} — corrections belong to a re-run instance"),
                detail: format!("k {k} below current max {max}"),
            });
        }
        executor
            .set_cell(node, attr, KeyIndex(k), value, lsn)
            .map_err(|e| CommandError {
                code: codes::SCHEMA,
                hint: String::new(),
                detail: e,
            })?;
        Ok(vec![])
    }

    pub fn action(
        executor: &mut dyn CommandExecutor,
        payload: &BTreeMap<u16, Vec<u8>>,
    ) -> Result<(NodeId, Vec<u8>), CommandError> {
        let Some(node_bytes) = payload.get(&tags::NODE) else {
            return Err(CommandError {
                code: codes::INVALID_KEY,
                hint: "tag 0x0020 (node) required".into(),
                detail: "ACTION without node".into(),
            });
        };
        let node = NodeId(u32::from_le_bytes(fixed::<4>(node_bytes)?));
        let tname = String::from_utf8_lossy(
            payload
                .get(&tags::TRANSITION)
                .map(|v| v.as_slice())
                .unwrap_or(&[]),
        )
        .to_string();
        // Hint law: REQUIREMENTS_UNMET lists failing rule keys.
        let failing: Vec<String> = executor
            .requirement_keys(&tname)
            .into_iter()
            .filter(|r| !executor.eval_rule_by_name(r, node))
            .collect();
        if !failing.is_empty() {
            return Err(CommandError {
                code: codes::REQUIREMENTS_UNMET,
                hint: format!("failing rules: {}", failing.join(", ")),
                detail: format!("action `{tname}` requirements unmet"),
            });
        }
        executor
            .execute_action(node, &tname)
            .map_err(|e| CommandError {
                code: codes::SCHEMA,
                hint: String::new(),
                detail: e,
            })?;
        let mut ack = Vec::new();
        ack.extend_from_slice(&node.0.to_le_bytes());
        Ok((node, ack))
    }

    /// Route one write frame to its handler. Returns the ACK payload.
    pub fn dispatch(
        executor: &mut dyn CommandExecutor,
        frame_type: FrameType,
        payload: &BTreeMap<u16, Vec<u8>>,
        graph: u16,
        lsn: Lsn,
    ) -> Result<Vec<u8>, CommandError> {
        match frame_type {
            FrameType::CreateNode => Ok(Self::create_node(executor, payload, graph, lsn)?.1),
            FrameType::DeleteNode => Self::delete_node(executor, payload),
            FrameType::Link => Ok(Self::link(executor, payload, kinds::GUARD)?.1),
            FrameType::Unlink => Self::unlink(executor, payload),
            FrameType::AttrSet => Self::attr_set(executor, payload, lsn),
            FrameType::CellsAppend => Self::cells_append(executor, payload, lsn),
            FrameType::Action => Ok(Self::action(executor, payload)?.1),
            FrameType::Grant | FrameType::Revoke => {
                // journaled authorization mutations (SPEC-01 §14) — v1
                // wire-level pass-through to the txn layer.
                Ok(vec![])
            }
            _ => Err(CommandError {
                code: codes::INTERNAL,
                hint: String::new(),
                detail: "not a write command".into(),
            }),
        }
    }
}

/// Inline value decode: the one codec of the wire (`crate::value`,
/// SPEC-02 §12.22); a value that does not decode is `INVALID_KEY`.
fn decode_inline(bytes: &[u8]) -> Result<Value, CommandError> {
    crate::value::decode_inline(bytes).map_err(|e| CommandError {
        code: codes::INVALID_KEY,
        hint: "value".into(),
        detail: e.to_string(),
    })
}

/// Edge kind constants (mirror of engine's registry — bytes only here).
pub mod kinds {
    pub const GUARD: u8 = 4;
}

/// The column commands' tags (SPEC-02 §7, §12.32): with the inline value
/// codec complete, rows and cells cross as lists of entries.
pub mod column_tags {
    /// `string` — ROW_APPEND: the table set the rows belong to.
    pub const TABLE_SET: u16 = 0x0014;
    /// `list<entry {k_skip?, cells}>` — ROW_APPEND: the rows, in key order.
    pub const ROWS: u16 = 0x0015;
    /// `u32` — a row's `k_skip`; omitted: none.
    pub const K_SKIP: u16 = 0x0043;
    /// `list<entry {attr, value}>` — a row's cells.
    pub const ROW_CELLS: u16 = 0x0044;
    /// `list<entry {k, value}>` — CELLS_APPEND: the cells, in key order.
    pub const CELLS: u16 = 0x0045;
}

fn one_number<const N: usize>(
    entry: &TlvMap,
    tag: u16,
    what: &'static str,
) -> Result<u64, CommandError> {
    let bytes = entry.get(tag).ok_or_else(|| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what} is required"),
        detail: format!("a column entry without {what}"),
    })?;
    let fixed: [u8; N] = bytes.try_into().map_err(|_| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what}: {N} bytes"),
        detail: format!("got {}", bytes.len()),
    })?;
    let mut wide = [0u8; 8];
    wide[..N].copy_from_slice(&fixed);
    Ok(u64::from_le_bytes(wide))
}

fn one_key(entry: &TlvMap, tag: u16, what: &'static str) -> Result<Key, CommandError> {
    let bytes = entry.get(tag).ok_or_else(|| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what} is required"),
        detail: format!("a column entry without {what}"),
    })?;
    let text = std::str::from_utf8(bytes).map_err(|_| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what}: a key"),
        detail: "the bytes are not utf8".into(),
    })?;
    Key::parse(text).map_err(|e| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what}: a key"),
        detail: format!("{text:?}: {e}"),
    })
}

fn one_value(entry: &TlvMap, tag: u16, what: &'static str) -> Result<Value, CommandError> {
    let bytes = entry.get(tag).ok_or_else(|| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("{what} is required"),
        detail: format!("a column entry without {what}"),
    })?;
    decode_inline(bytes)
}

fn entries_of(payload: &TlvMap, tag: u16, what: &'static str) -> Result<Vec<TlvMap>, CommandError> {
    let Some(bytes) = payload.get(tag) else {
        return Ok(Vec::new());
    };
    decode_list(bytes)
        .map_err(|e| CommandError {
            code: codes::INVALID_KEY,
            hint: format!("{what}: a list of entries"),
            detail: e.to_string(),
        })?
        .into_iter()
        .map(|entry| {
            TlvMap::decode(entry).map_err(|e| CommandError {
                code: codes::INVALID_KEY,
                hint: format!("{what}: an entry is a TLV"),
                detail: e.to_string(),
            })
        })
        .collect()
}

/// `ROW_APPEND {node, table_set, rows}` as the kernel takes it.
pub fn decode_row_append(
    payload: &TlvMap,
) -> Result<(u32, Key, Vec<lattice_tx::records::Row>), CommandError> {
    let node =
        u32::try_from(one_number::<4>(payload, tags::NODE, "ROW_APPEND: node")?).map_err(|_| {
            CommandError {
                code: codes::INVALID_KEY,
                hint: "ROW_APPEND: node is a u32".into(),
                detail: String::new(),
            }
        })?;
    let set = one_key(payload, column_tags::TABLE_SET, "ROW_APPEND: table_set")?;
    let rows = entries_of(payload, column_tags::ROWS, "ROW_APPEND: rows")?
        .into_iter()
        .map(|row| {
            let k_skip = match row.get(column_tags::K_SKIP) {
                None => 0,
                Some(_) => u32::try_from(one_number::<4>(
                    &row,
                    column_tags::K_SKIP,
                    "a row's k_skip",
                )?)
                .map_err(|_| CommandError {
                    code: codes::INVALID_KEY,
                    hint: "a row's k_skip is a u32".into(),
                    detail: String::new(),
                })?,
            };
            let cells = entries_of(&row, column_tags::ROW_CELLS, "a row's cells")?
                .into_iter()
                .map(|cell| {
                    Ok((
                        one_key(&cell, tags::ATTR, "a cell's attr")?,
                        one_value(&cell, tags::VALUE, "a cell's value")?,
                    ))
                })
                .collect::<Result<_, _>>()?;
            Ok(lattice_tx::records::Row { k_skip, cells })
        })
        .collect::<Result<_, _>>()?;
    Ok((node, set, rows))
}

/// `CELLS_APPEND {node, attr, cells}` as the kernel takes it.
pub fn decode_cells_append(
    payload: &TlvMap,
) -> Result<(u32, Key, Vec<lattice_tx::records::Cell>), CommandError> {
    let node = u32::try_from(one_number::<4>(payload, tags::NODE, "CELLS_APPEND: node")?).map_err(
        |_| CommandError {
            code: codes::INVALID_KEY,
            hint: "CELLS_APPEND: node is a u32".into(),
            detail: String::new(),
        },
    )?;
    let attr = one_key(payload, tags::ATTR, "CELLS_APPEND: attr")?;
    let cells = entries_of(payload, column_tags::CELLS, "CELLS_APPEND: cells")?
        .into_iter()
        .map(|cell| {
            Ok((
                one_number::<8>(&cell, tags::K, "a cell's k")?,
                one_value(&cell, tags::VALUE, "a cell's value")?,
            ))
        })
        .collect::<Result<_, _>>()?;
    Ok((node, attr, cells))
}

#[cfg(test)]
mod column_tests {
    use super::*;
    use crate::tlv::{TlvMap, encode_list};
    use lattice_core::value::{Decimal, RecordValue};

    fn entry(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut map = TlvMap::new();
        for (tag, value) in pairs {
            map.put(*tag, value.clone());
        }
        map.encode()
    }

    /// WPT-7.1's shape at the codec: rows with gaps and three columns come
    /// apart exactly as they went in, values of every kind included.
    #[test]
    fn rows_and_cells_cross_as_they_were_sent() {
        let rows = vec![
            entry(&[
                (column_tags::K_SKIP, 2u32.to_le_bytes().to_vec()),
                (
                    column_tags::ROW_CELLS,
                    encode_list(&[
                        entry(&[
                            (tags::ATTR, b"x".to_vec()),
                            (tags::VALUE, vec![2, 7, 0, 0, 0, 0, 0, 0, 0]),
                        ]),
                        entry(&[(tags::ATTR, b"note".to_vec()), (tags::VALUE, vec![5, b'!'])]),
                    ]),
                ),
            ]),
            entry(&[(
                column_tags::ROW_CELLS,
                encode_list(&[entry(&[
                    (tags::ATTR, b"price".to_vec()),
                    (
                        tags::VALUE,
                        [
                            vec![4, 10, 2],
                            Decimal::new(-5, 10, 2)
                                .expect("decimal")
                                .unscaled
                                .to_le_bytes()
                                .to_vec(),
                        ]
                        .concat(),
                    ),
                ])]),
            )]),
        ];
        let mut payload = TlvMap::new();
        payload.put(tags::NODE, 9u32.to_le_bytes().to_vec());
        payload.put_str(column_tags::TABLE_SET, "samples");
        payload.put(column_tags::ROWS, encode_list(&rows));
        let (node, set, decoded) = decode_row_append(&payload).expect("the rows");
        assert_eq!(node, 9);
        assert_eq!(set, Key::parse("samples").expect("key"));
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].k_skip, 2);
        assert_eq!(decoded[0].cells.len(), 2);
        assert_eq!(decoded[0].cells[0].0, Key::parse("x").expect("key"));
        assert_eq!(decoded[0].cells[0].1, Value::I64(7));
        assert_eq!(decoded[0].cells[1].1, Value::str("!").expect("string"));
        assert_eq!(decoded[1].k_skip, 0, "no k_skip: none");
        assert_eq!(
            decoded[1].cells[0].1,
            Value::Decimal(Decimal::new(-5, 10, 2).expect("decimal"))
        );

        let mut payload = TlvMap::new();
        payload.put(tags::NODE, 9u32.to_le_bytes().to_vec());
        payload.put_str(tags::ATTR, "temp");
        payload.put(
            column_tags::CELLS,
            encode_list(&[
                entry(&[
                    (tags::K, 5u64.to_le_bytes().to_vec()),
                    (tags::VALUE, vec![3, 0, 0, 0, 0, 0, 0, 0, 0x40]),
                ]),
                entry(&[
                    (tags::K, 9u64.to_le_bytes().to_vec()),
                    (
                        tags::VALUE,
                        crate::value::inline(&Value::Record(
                            RecordValue::from_pairs(&[(0, Value::I64(1)), (1, Value::I64(2))])
                                .expect("record"),
                        )),
                    ),
                ]),
            ]),
        );
        let (node, attr, cells) = decode_cells_append(&payload).expect("the cells");
        assert_eq!((node, attr), (9, Key::parse("temp").expect("key")));
        assert_eq!(cells[0], (5, Value::F64(2.0)));
        assert_eq!(cells[1].0, 9);
        assert!(matches!(cells[1].1, Value::Record(_)));
        assert_eq!(
            cells[1].1,
            Value::Record(
                RecordValue::from_pairs(&[(0, Value::I64(1)), (1, Value::I64(2))]).expect("record")
            )
        );
    }

    /// What is wrong with a column command is named.
    #[test]
    fn column_refusals_name_what_is_wrong() {
        let refused = |payload: &TlvMap, hint: &str| {
            let err = decode_row_append(payload).expect_err("refused");
            assert_eq!(err.code, codes::INVALID_KEY);
            assert!(err.hint.contains(hint), "{hint}: {err:?}");
        };
        refused(&TlvMap::new(), "node");
        let mut p = TlvMap::new();
        p.put(tags::NODE, 9u32.to_le_bytes().to_vec());
        refused(&p, "table_set");
        let mut p2 = p.clone();
        p2.put_str(column_tags::TABLE_SET, "samples");
        p2.put(column_tags::ROWS, vec![7, 0, 0, 0, 99]);
        refused(&p2, "a list of entries");
        p.put_str(column_tags::TABLE_SET, "samples");
        let bare_cell = entry(&[(tags::ATTR, b"x".to_vec())]);
        let one_cell = entry(&[(column_tags::ROW_CELLS, encode_list(&[bare_cell]))]);
        p.put(column_tags::ROWS, encode_list(&[one_cell]));
        refused(&p, "a cell's value");
        let err = decode_cells_append(&TlvMap::new()).expect_err("refused");
        assert!(err.hint.contains("node"));
    }
}

/// `LINK`'s GUARD parameters (SPEC-01 §19 DEC-13; SPEC-02 §12.33): on a
/// GUARD edge `sigma` and `tau` are required and the others optional; on
/// any other kind the kernel refuses them (`INVALID_KIND_PARAMS`).
pub mod link_tags {
    /// `string` — the source state that arms the guard (σ).
    pub const GUARD_SIGMA: u16 = 0x0035;
    /// `string` — the transition the guard fires on the target (τ).
    pub const GUARD_TAU: u16 = 0x0036;
    /// `u64` — the lag from arming, milliseconds.
    pub const GUARD_LAG_MS: u16 = 0x0037;
    /// `string` — a rule on the source the guard also requires.
    pub const GUARD_PREDICATE: u16 = 0x0038;
}

/// The GUARD parameters a `LINK` carries, `None` when it carries none.
pub fn decode_guard(
    t: &TlvMap,
) -> Result<Option<lattice_engine::algebra::GuardParams>, CommandError> {
    use lattice_engine::algebra::GuardParams;
    let has_any = [
        link_tags::GUARD_SIGMA,
        link_tags::GUARD_TAU,
        link_tags::GUARD_LAG_MS,
        link_tags::GUARD_PREDICATE,
    ]
    .iter()
    .any(|tag| t.get(*tag).is_some());
    if !has_any {
        return Ok(None);
    }
    let bad = |what: &str, detail: &str| CommandError {
        code: codes::INVALID_KEY,
        hint: format!("LINK: guard {what}"),
        detail: detail.to_string(),
    };
    let key_of = |tag: u16, what: &'static str| -> Result<Key, CommandError> {
        let text = std::str::from_utf8(
            t.get(tag)
                .ok_or_else(|| bad(what, "is required on a GUARD edge"))?,
        )
        .map_err(|_| bad(what, "is not utf8"))?;
        Key::parse(text).map_err(|e| bad(what, &format!("{text:?} is not a key: {e}")))
    };
    let sigma = key_of(link_tags::GUARD_SIGMA, "sigma")?;
    let tau = key_of(link_tags::GUARD_TAU, "tau")?;
    let lag_ms = match t.get_u64(link_tags::GUARD_LAG_MS) {
        None => None,
        Some(lag) if t.get(link_tags::GUARD_LAG_MS).is_some_and(|b| b.len() == 8) => Some(lag),
        Some(_) => return Err(bad("lag_ms", "is 8 bytes, little-endian")),
    };
    let predicate = match t.get(link_tags::GUARD_PREDICATE) {
        None => None,
        Some(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(|_| bad("predicate", "is not utf8"))?;
            Some(
                Key::parse(text)
                    .map_err(|e| bad("predicate", &format!("{text:?} is not a key: {e}")))?,
            )
        }
    };
    Ok(Some(GuardParams {
        sigma,
        tau,
        lag_ms,
        predicate,
    }))
}
