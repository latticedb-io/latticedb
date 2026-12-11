//! Typed requests (SPEC-02 §5, §7): what a client asks, built as the wire
//! carries it; the reply is the server's frame, or its refusal as an error.

use crate::error::ClientError;
use crate::session::Session;
use crate::transport::Transport;
use lattice_core::value::Value;
use lattice_schema::txn::SchemaOp;
use lattice_wire::ack;
use lattice_wire::commands::column_tags as col;
use lattice_wire::commands::link_tags as lt;
use lattice_wire::commands::tags as w;
use lattice_wire::control::operator_tags as op;
use lattice_wire::control::tags as c;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::schema::schema_tags as st;
use lattice_wire::tlv::{TlvMap, encode_list};
use lattice_wire::value::inline;

/// A request with its fields named.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// `CREATE_NODE`: a node of a type, under a parent or at the root,
    /// with its first scalar cells.
    CreateNode {
        graph: String,
        node_type: String,
        parent: Option<u32>,
        attrs: Vec<(String, Value)>,
    },
    /// `DELETE_NODE`: a node — with its subtree when `cascade`.
    DeleteNode { node: u32, cascade: bool },
    /// `LINK`: an edge of a kind — the registry's number — with its
    /// parameters in `aux`.
    Link {
        src: u32,
        dst: u32,
        kind: u8,
        aux: u32,
        guard: Option<Guard>,
    },
    /// `UNLINK`: an edge, by its id.
    Unlink { edge: u64 },
    /// `ATTR_SET`: a scalar attribute's value.
    AttrSet {
        node: u32,
        attr: String,
        value: Value,
    },
    /// `ROW_APPEND`: rows of a table set (SPEC-01 §6).
    RowAppend {
        node: u32,
        table_set: String,
        rows: Vec<Row>,
    },
    /// `CELLS_APPEND`: cells of one vector attribute, by key.
    CellsAppend {
        node: u32,
        attr: String,
        cells: Vec<(u64, Value)>,
    },
    /// `ACTION`: a transition, by the actor class that invokes it, with an
    /// optional inline payload (SPEC-02 §7, §12.22 tag `0x0052`).
    Action {
        node: u32,
        transition: String,
        actor: Actor,
        payload: Option<Value>,
    },
    /// `GRANT`: a role to a subject on a target (SPEC-01 §14).
    Grant {
        role: String,
        subject: String,
        target: Target,
    },
    /// `REVOKE`: a role taken back.
    Revoke {
        role: String,
        subject: String,
        target: Target,
    },
    /// `SCHEMA_PLAN`: dry-run the ops without mutating the catalog (§12.33).
    SchemaPlan { ops: Vec<SchemaOp> },
    /// `SCHEMA_TXN`: the ops, atomic — one schema epoch per commit
    /// (SPEC-01 §16, §12.33).
    SchemaTxn { ops: Vec<SchemaOp> },
    /// `TXN_BEGIN`, `TXN_COMMIT` or `TXN_ROLLBACK` (§5).
    Txn(Txn),
    /// `ADVANCE_TIME` — an operator's word on journal time, in µs (SPEC-02
    /// §12.54, DEC-44): monotone, never inside an explicit txn, and
    /// `administer` at the database.
    AdvanceTime { to_us: u64 },
}

/// Who invokes an action: the client classes the wire carries (§7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    Human,
    Agent,
}

/// A transaction's step (§5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Txn {
    Begin,
    Commit,
    Rollback,
}

/// One row of a `ROW_APPEND`: how many keys it skips, and its cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub k_skip: u32,
    pub cells: Vec<(String, Value)>,
}

/// A GUARD edge's parameters (SPEC-01 §19 DEC-13, SPEC-02 §12.33): the
/// source state that arms it, the transition it fires on the target, a lag
/// from arming and a rule on the source it also requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    pub sigma: String,
    pub tau: String,
    pub lag_ms: Option<u64>,
    pub predicate: Option<String>,
}

/// What a grant is on: the database, a graph, or a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Database,
    Graph(String),
    Node(u32),
}

impl Target {
    fn as_text(&self) -> String {
        match self {
            Target::Database => "database".into(),
            Target::Graph(graph) => format!("graph:{graph}"),
            Target::Node(node) => format!("node:{node}"),
        }
    }
}

fn entry(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut map = TlvMap::new();
    for (tag, value) in pairs {
        map.put(*tag, value.clone());
    }
    map.encode()
}

/// One cell of a row: `(attr, value)`.
fn row_cell(attr: &str, value: &Value) -> Vec<u8> {
    entry(&[
        (w::ATTR, attr.as_bytes().to_vec()),
        (w::VALUE, inline(value)),
    ])
}

/// One cell of a column: `(k, value)`.
fn column_cell(k: u64, value: &Value) -> Vec<u8> {
    entry(&[(w::K, k.to_le_bytes().to_vec()), (w::VALUE, inline(value))])
}

/// A grant's or a revoke's three fields.
fn put_grant(map: &mut TlvMap, role: &str, subject: &str, target: &Target) {
    map.put_str(w::GRANT_ROLE, role);
    map.put_str(w::GRANT_SUBJECT, subject);
    map.put_str(w::GRANT_TARGET, &target.as_text());
}

impl Request {
    /// The frame type and the payload, carrying its request id.
    pub fn into_frame(self, request_id: u64) -> (FrameType, TlvMap) {
        let mut map = TlvMap::new();
        map.request_id(request_id);
        let frame_type = match self {
            Request::CreateNode {
                graph,
                node_type,
                parent,
                attrs,
            } => {
                map.put_str(w::GRAPH, &graph);
                map.put_str(w::TYPE_KEY, &node_type);
                if let Some(parent) = parent {
                    map.put(w::PARENT, parent.to_le_bytes().to_vec());
                }
                if !attrs.is_empty() {
                    // `[u32 name_len][name][u32 value_len][value]`, again per
                    // attribute.
                    let mut bytes = Vec::new();
                    for (name, value) in &attrs {
                        bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());
                        bytes.extend_from_slice(name.as_bytes());
                        let value = inline(value);
                        bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());
                        bytes.extend_from_slice(&value);
                    }
                    map.put(w::INITIAL_ATTRS, bytes);
                }
                FrameType::CreateNode
            }
            Request::DeleteNode { node, cascade } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                if cascade {
                    map.put(w::CASCADE, vec![1]);
                }
                FrameType::DeleteNode
            }
            Request::Link {
                src,
                dst,
                kind,
                aux,
                guard,
            } => {
                map.put(w::SRC, src.to_le_bytes().to_vec());
                map.put(w::DST, dst.to_le_bytes().to_vec());
                map.put(w::KIND, vec![kind]);
                if aux != 0 {
                    map.put(w::AUX, aux.to_le_bytes().to_vec());
                }
                if let Some(guard) = guard {
                    map.put_str(lt::GUARD_SIGMA, &guard.sigma);
                    map.put_str(lt::GUARD_TAU, &guard.tau);
                    if let Some(lag_ms) = guard.lag_ms {
                        map.put_u64(lt::GUARD_LAG_MS, lag_ms);
                    }
                    if let Some(predicate) = guard.predicate {
                        map.put_str(lt::GUARD_PREDICATE, &predicate);
                    }
                }
                FrameType::Link
            }
            Request::Unlink { edge } => {
                map.put_u64(w::EDGE_ID, edge);
                FrameType::Unlink
            }
            Request::AttrSet { node, attr, value } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(w::ATTR, &attr);
                map.put(w::VALUE, inline(&value));
                FrameType::AttrSet
            }
            Request::RowAppend {
                node,
                table_set,
                rows,
            } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(col::TABLE_SET, &table_set);
                let rows: Vec<Vec<u8>> = rows
                    .iter()
                    .map(|row| {
                        let mut pairs = Vec::new();
                        if row.k_skip != 0 {
                            pairs.push((col::K_SKIP, row.k_skip.to_le_bytes().to_vec()));
                        }
                        let cells: Vec<Vec<u8>> = row
                            .cells
                            .iter()
                            .map(|(attr, value)| row_cell(attr, value))
                            .collect();
                        pairs.push((col::ROW_CELLS, encode_list(&cells)));
                        entry(&pairs)
                    })
                    .collect();
                map.put(col::ROWS, encode_list(&rows));
                FrameType::RowAppend
            }
            Request::CellsAppend { node, attr, cells } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(w::ATTR, &attr);
                let cells: Vec<Vec<u8>> = cells
                    .iter()
                    .map(|(k, value)| column_cell(*k, value))
                    .collect();
                map.put(col::CELLS, encode_list(&cells));
                FrameType::CellsAppend
            }
            Request::Action {
                node,
                transition,
                actor,
                payload,
            } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(w::TRANSITION, &transition);
                map.put_str(
                    w::ACTOR_HINT,
                    match actor {
                        Actor::Human => "human",
                        Actor::Agent => "agent",
                    },
                );
                if let Some(value) = payload {
                    map.put(w::PAYLOAD, inline(&value));
                }
                FrameType::Action
            }
            Request::Grant {
                role,
                subject,
                target,
            } => {
                put_grant(&mut map, &role, &subject, &target);
                FrameType::Grant
            }
            Request::Revoke {
                role,
                subject,
                target,
            } => {
                put_grant(&mut map, &role, &subject, &target);
                FrameType::Revoke
            }
            Request::SchemaPlan { ops } => {
                map.put(st::OPS, lattice_wire::schema::encode_ops(&ops));
                FrameType::SchemaPlan
            }
            Request::SchemaTxn { ops } => {
                map.put(st::OPS, lattice_wire::schema::encode_ops(&ops));
                FrameType::SchemaTxn
            }
            Request::Txn(step) => match step {
                Txn::Begin => FrameType::TxnBegin,
                Txn::Commit => FrameType::TxnCommit,
                Txn::Rollback => FrameType::TxnRollback,
            },
            Request::AdvanceTime { to_us } => {
                map.put_u64(op::TO_US, to_us);
                FrameType::AdvanceTime
            }
        };
        (frame_type, map)
    }

    /// Send it and return the server's frame; its refusal is the error. An
    /// operator frame leaves only for a host of its minor (DEC-44).
    pub fn send_with<T: Transport>(self, session: &mut Session<T>) -> Result<Frame, ClientError> {
        if let Request::AdvanceTime { .. } = self {
            crate::operator::need_minor(session, "ADVANCE_TIME")?;
        }
        let (frame_type, map) = self.into_frame(session.reserve_id());
        session.send_built(frame_type, map)
    }

    /// `CREATE_NODE` without initial cells, answered with the node's id.
    pub fn create_node<T: Transport>(
        session: &mut Session<T>,
        graph: &str,
        node_type: &str,
        parent: Option<u32>,
    ) -> Result<u32, ClientError> {
        Request::CreateNode {
            graph: graph.to_string(),
            node_type: node_type.to_string(),
            parent,
            attrs: Vec::new(),
        }
        .send_with(session)
        .and_then(|reply| node_of(&reply))
    }
}

/// An ACK's fields, as the reply carries them (§12.23): what the command
/// answered, where it has any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    pub request_id: u64,
    /// `CREATE_NODE`, `ATTR_SET`, the appends, `ACTION`: the node.
    pub node: Option<u32>,
    /// `LINK`: the edge.
    pub edge: Option<u64>,
    /// `ACTION`: the state the node went to.
    pub state: Option<String>,
    /// `TXN_COMMIT`: the committed unit's LSN range.
    pub lsns: Option<(u64, u64)>,
    /// `SCHEMA_TXN`: the epoch it brought.
    pub schema_epoch: Option<u64>,
    /// `ROW_APPEND`: the first key written and how many cells (SPEC-02
    /// §12.55, DEC-45). `None` from a host of the minor before them.
    pub appended: Option<ack::Appended>,
    /// `ACTION`: the state the node left, what an effect spawned and what
    /// was cancelled (DEC-45). `None` from a host of the minor before them.
    pub acted: Option<ack::Acted>,
    /// `ADVANCE_TIME`: the time reached and every deadline that fired
    /// (SPEC-02 §12.54, DEC-44).
    pub advanced: Option<lattice_wire::operator::Advanced>,
}

fn missing(frame: &'static str, field: &'static str) -> ClientError {
    ClientError::Field { frame, field }
}

/// An ACK from the server's frame; anything else is not an ACK.
pub fn ack_of(reply: &Frame) -> Result<Ack, ClientError> {
    if reply.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "ACK",
            got: format!("{:?}", reply.frame_type),
        });
    }
    let t = TlvMap::decode(&reply.payload)?;
    Ok(Ack {
        request_id: t
            .request_id_value()
            .ok_or_else(|| missing("ACK", "request_id"))?,
        node: t
            .get(c::NODE)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_le_bytes),
        edge: t.get_u64(c::EDGE_ID),
        state: t.get_str(c::STATE).map(str::to_string),
        lsns: match (t.get_u64(c::FIRST_LSN), t.get_u64(c::LAST_LSN)) {
            (Some(first), Some(last)) => Some((first, last)),
            _ => None,
        },
        schema_epoch: t.get_u64(st::SCHEMA_EPOCH),
        appended: ack::decode_appended(&t)?,
        acted: ack::decode_acted(&t)?,
        advanced: match t.get_u64(op::TO_US) {
            Some(to_us) => Some(lattice_wire::operator::Advanced {
                to_us,
                fired: lattice_wire::operator::decode_fired(&t)?,
            }),
            None => None,
        },
    })
}

/// The reply to `CREATE_NODE`: the node's id.
pub fn node_of(reply: &Frame) -> Result<u32, ClientError> {
    ack_of(reply)?.node.ok_or(ClientError::Field {
        frame: "the reply to CREATE_NODE",
        field: "node",
    })
}

/// The reply to `SCHEMA_PLAN` (SPEC-02 §12.33): each op's outcome and the
/// unchanged schema epoch.
pub fn plan_of(reply: &Frame) -> Result<(Vec<lattice_wire::schema::PlanRow>, u64), ClientError> {
    if reply.frame_type != FrameType::Ack {
        return Err(ClientError::Unexpected {
            wanted: "SCHEMA_PLAN's ACK",
            got: format!("{:?}", reply.frame_type),
        });
    }
    let t = TlvMap::decode(&reply.payload)?;
    let rows = lattice_wire::schema::decode_results(&t)
        .map_err(|e| ClientError::Frame(format!("SCHEMA_PLAN: {}", e.detail)))?;
    let epoch = t.get_u64(st::SCHEMA_EPOCH).ok_or(ClientError::Field {
        frame: "SCHEMA_PLAN",
        field: "schema_epoch",
    })?;
    Ok((rows, epoch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::{Hooked, Scripted};
    use lattice_schema::entities::GraphSchema;
    use lattice_schema::key::Key;
    use lattice_wire::commands::decode_cells_append;
    use lattice_wire::commands::decode_row_append;
    use lattice_wire::control::tags;
    use std::time::Duration;

    /// A session over a script that answers every request with an empty ACK.
    fn answering() -> Session<Hooked<Scripted>> {
        let mut ready = TlvMap::new();
        ready.put_u64(tags::SESSION_ID, 7);
        ready.put(tags::SESSION_SECRET, vec![9; 32]);
        ready.put(tags::CREDIT, 64u32.to_le_bytes().to_vec());
        Session::from_ready(
            Scripted::with_hook(|queue: &mut Scripted| {
                let mut ack = TlvMap::new();
                ack.request_id(1);
                queue.push(&Frame::new(FrameType::Ack, ack.encode()));
            }),
            &ready,
            &crate::handshake::own_params(),
            64 * 1024,
            Duration::from_secs(5),
        )
        .expect("the session")
    }

    fn sent(session: &mut Session<Hooked<Scripted>>) -> Frame {
        let sent = std::mem::take(&mut session.transport().inner.sent);
        assert_eq!(sent.len(), 1, "one frame went out");
        sent.into_iter()
            .next()
            .unwrap_or_else(|| Frame::new(FrameType::Ack, Vec::new()))
    }

    fn value(bytes: &[u8]) -> Value {
        lattice_wire::value::decode_inline(bytes).expect("a value")
    }

    /// A row and the cells cross as they were sent — the wire crate's own
    /// decoders, the ones the host runs, read them apart: the gaps, the
    /// values, the keys.
    #[test]
    fn rows_and_cells_cross_as_they_were_sent() {
        let one = Value::I64(7);
        let two = Value::str("two").expect("a string");
        let mut session = answering();
        Request::RowAppend {
            node: 9,
            table_set: "task_table".into(),
            rows: vec![
                Row {
                    k_skip: 2,
                    cells: vec![("log".into(), one.clone()), ("reading".into(), two.clone())],
                },
                Row {
                    k_skip: 0,
                    cells: vec![("log".into(), one.clone())],
                },
            ],
        }
        .send_with(&mut session)
        .expect("sent");
        let frame = sent(&mut session);
        assert_eq!(frame.frame_type, FrameType::RowAppend);
        let payload = TlvMap::decode(&frame.payload).expect("TLV");
        assert_eq!(
            payload.request_id_value(),
            Some(1),
            "the first request's id"
        );
        let (node, set, rows) = decode_row_append(&payload).expect("the host's reading");
        assert_eq!(node, 9);
        assert_eq!(set.as_str(), "task_table");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].k_skip, 2);
        assert_eq!(rows[0].cells.len(), 2);
        assert_eq!(rows[0].cells[0].1, one);
        assert_eq!(rows[1].k_skip, 0, "no gap: the tag is absent");

        let mut session = answering();
        Request::CellsAppend {
            node: 4,
            attr: "log".into(),
            cells: vec![(5, one.clone()), (9, two.clone())],
        }
        .send_with(&mut session)
        .expect("sent");
        let frame = sent(&mut session);
        assert_eq!(frame.frame_type, FrameType::CellsAppend);
        let (node, attr, cells) =
            decode_cells_append(&TlvMap::decode(&frame.payload).expect("TLV"))
                .expect("the host's reading");
        assert_eq!((node, attr.as_str()), (4, "log"));
        assert_eq!(cells, vec![(5, one), (9, two)]);
    }

    /// A node is created with its first cells, exactly as the host reads
    /// them; an edge carries its kind, its parameters and a guard's; a
    /// grant names its target the three ways there are.
    #[test]
    fn a_node_its_cells_an_edge_and_a_grant_are_built_as_the_host_reads_them() {
        let mut session = answering();
        let title = Value::str("one").expect("a string");
        Request::CreateNode {
            graph: "pm".into(),
            node_type: "task".into(),
            parent: Some(3),
            attrs: vec![("title".into(), title.clone())],
        }
        .send_with(&mut session)
        .expect("sent");
        let frame = sent(&mut session);
        let t = TlvMap::decode(&frame.payload).expect("TLV");
        assert_eq!(t.get(w::PARENT), Some(3u32.to_le_bytes().as_slice()));
        let attrs = t.get(w::INITIAL_ATTRS).expect("the first cells");
        assert_eq!(&attrs[..4], &5u32.to_le_bytes());
        assert_eq!(&attrs[4..9], b"title");
        assert_eq!(&attrs[9..13], &4u32.to_le_bytes());
        assert_eq!(value(&attrs[13..]), title);

        let mut session = answering();
        Request::Link {
            src: 1,
            dst: 2,
            kind: 4,
            aux: 0,
            guard: Some(Guard {
                sigma: "running".into(),
                tau: "auto_done".into(),
                lag_ms: Some(250),
                predicate: None,
            }),
        }
        .send_with(&mut session)
        .expect("sent");
        let frame = sent(&mut session);
        assert_eq!(frame.frame_type, FrameType::Link);
        let t = TlvMap::decode(&frame.payload).expect("TLV");
        assert_eq!(t.get(w::KIND), Some(&[4][..]));
        assert!(t.get(w::AUX).is_none(), "no parameters: no tag");
        let guard = lattice_wire::commands::decode_guard(&t)
            .expect("the host's reading")
            .expect("a guard's parameters");
        assert_eq!(guard.sigma.as_str(), "running");
        assert_eq!(guard.tau.as_str(), "auto_done");
        assert_eq!(guard.lag_ms, Some(250));
        assert!(guard.predicate.is_none());

        for (target, text) in [
            (Target::Database, "database"),
            (Target::Graph("pm".into()), "graph:pm"),
            (Target::Node(9), "node:9"),
        ] {
            let mut session = answering();
            Request::Grant {
                role: "writer".into(),
                subject: "bob".into(),
                target: target.clone(),
            }
            .send_with(&mut session)
            .expect("sent");
            let frame = sent(&mut session);
            assert_eq!(frame.frame_type, FrameType::Grant);
            let t = TlvMap::decode(&frame.payload).expect("TLV");
            assert_eq!(t.get_str(w::GRANT_TARGET), Some(text));
            assert_eq!(t.get_str(w::GRANT_ROLE), Some("writer"));

            let mut session = answering();
            Request::Revoke {
                role: "writer".into(),
                subject: "bob".into(),
                target,
            }
            .send_with(&mut session)
            .expect("sent");
            let frame = sent(&mut session);
            assert_eq!(frame.frame_type, FrameType::Revoke);
            assert_eq!(
                TlvMap::decode(&frame.payload)
                    .expect("TLV")
                    .get_str(w::GRANT_TARGET),
                Some(text),
                "a revoke names the same target"
            );
        }
    }

    /// The rest of the write classes are the frames their kind names, with
    /// what the host reads: a cascade, an edge by id, an actor class, an
    /// edge's parameters, the three transaction frames and a schema txn.
    #[test]
    fn the_rest_are_built_as_their_kinds_name() {
        let ask = |request: Request| {
            let mut session = answering();
            request.send_with(&mut session).expect("sent");
            let frame = sent(&mut session);
            (
                frame.frame_type,
                TlvMap::decode(&frame.payload).expect("TLV"),
            )
        };

        let (kind, t) = ask(Request::DeleteNode {
            node: 4,
            cascade: true,
        });
        assert_eq!(kind, FrameType::DeleteNode);
        assert_eq!(t.get(w::NODE), Some(4u32.to_le_bytes().as_slice()));
        assert_eq!(t.get(w::CASCADE), Some(&[1][..]), "the cascade is asked");
        let (_, t) = ask(Request::DeleteNode {
            node: 4,
            cascade: false,
        });
        assert!(t.get(w::CASCADE).is_none(), "no cascade: no tag");

        let (kind, t) = ask(Request::Unlink { edge: 77 });
        assert_eq!(kind, FrameType::Unlink);
        assert_eq!(t.get_u64(w::EDGE_ID), Some(77));

        let (kind, t) = ask(Request::Action {
            node: 4,
            transition: "agent_start".into(),
            actor: Actor::Agent,
            payload: Some(Value::str("hello").expect("str")),
        });
        assert_eq!(kind, FrameType::Action);
        assert_eq!(t.get_str(w::ACTOR_HINT), Some("agent"));
        assert_eq!(t.get_str(w::TRANSITION), Some("agent_start"));
        assert_eq!(
            t.get(w::PAYLOAD)
                .map(|b| lattice_wire::value::decode_inline(b).expect("payload")),
            Some(Value::str("hello").expect("str"))
        );

        let (kind, t) = ask(Request::Link {
            src: 1,
            dst: 2,
            kind: 1,
            aux: 7,
            guard: None,
        });
        assert_eq!(kind, FrameType::Link);
        assert_eq!(t.get(w::AUX), Some(7u32.to_le_bytes().as_slice()));
        assert!(t.get(lt::GUARD_SIGMA).is_none(), "no guard: no parameters");

        for (step, kind) in [
            (Txn::Begin, FrameType::TxnBegin),
            (Txn::Commit, FrameType::TxnCommit),
            (Txn::Rollback, FrameType::TxnRollback),
        ] {
            let (sent_as, t) = ask(Request::Txn(step));
            assert_eq!(sent_as, kind);
            assert_eq!(
                t.keys(),
                vec![c::REQUEST_ID],
                "a transaction frame carries its id and nothing else"
            );
        }

        let ops = vec![SchemaOp::CreateGraph(GraphSchema {
            key: Key::parse("docs").expect("a key"),
            display_name: "Documents".into(),
            created_at_us: 0,
        })];
        let (kind, t) = ask(Request::SchemaTxn { ops: ops.clone() });
        assert_eq!(kind, FrameType::SchemaTxn);
        assert_eq!(
            lattice_wire::schema::decode_ops(t.get(st::OPS).expect("the ops"))
                .expect("the host's reading"),
            ops
        );
    }

    /// An ACK is read by its fields — the node an action answers with the
    /// state it went to, a commit's LSN range, a schema epoch — and a
    /// frame that is not an ACK is refused by name.
    #[test]
    fn an_ack_is_read_by_its_fields() {
        let mut t = TlvMap::new();
        t.request_id(12);
        t.put(tags::NODE, 4u32.to_le_bytes().to_vec());
        t.put_str(tags::STATE, "running");
        let ack = ack_of(&Frame::new(FrameType::Ack, t.encode())).expect("the ACK");
        assert_eq!(
            ack,
            Ack {
                request_id: 12,
                node: Some(4),
                edge: None,
                state: Some("running".into()),
                lsns: None,
                schema_epoch: None,
                appended: None,
                acted: None,
                advanced: None,
            }
        );
        assert_eq!(
            node_of(&Frame::new(FrameType::Ack, t.encode())).expect("the node"),
            4
        );

        let mut t = TlvMap::new();
        t.request_id(13);
        t.put_u64(tags::FIRST_LSN, 40);
        t.put_u64(tags::LAST_LSN, 47);
        t.put_u64(st::SCHEMA_EPOCH, 2);
        let ack = ack_of(&Frame::new(FrameType::Ack, t.encode())).expect("the ACK");
        assert_eq!(ack.lsns, Some((40, 47)));
        assert_eq!(ack.schema_epoch, Some(2));
        assert!(ack.node.is_none());

        let not_an_ack = Frame::new(FrameType::Pong, TlvMap::new().encode());
        assert!(matches!(
            ack_of(&not_an_ack),
            Err(ClientError::Unexpected { wanted: "ACK", .. })
        ));
        let mut bare = TlvMap::new();
        bare.request_id(14);
        let bare = Frame::new(FrameType::Ack, bare.encode());
        assert!(matches!(
            node_of(&bare),
            Err(ClientError::Field {
                frame: "the reply to CREATE_NODE",
                field: "node"
            })
        ));
        // An ACK that echoes no id cannot be paired with its request.
        let unpaired = Frame::new(FrameType::Ack, TlvMap::new().encode());
        assert!(matches!(
            ack_of(&unpaired),
            Err(ClientError::Field {
                frame: "ACK",
                field: "request_id"
            })
        ));
    }

    /// DEC-45: an ACK carries what the append and the action said, read
    /// through `ack_of` — and what ADVANCE_TIME said (DEC-44). An ACK of an
    /// older host has none of it; one of the append's two fields alone is
    /// malformed, never "none".
    #[test]
    fn an_ack_reads_the_appends_and_the_action_s_and_the_time_s_fields() {
        use lattice_wire::operator;
        let mut t = TlvMap::new();
        t.request_id(3);
        t.put(tags::NODE, 4u32.to_le_bytes().to_vec());
        ack::put_appended(
            &mut t,
            &ack::Appended {
                first_k: 7,
                count: 3,
            },
        );
        let appended = ack_of(&Frame::new(FrameType::Ack, t.encode())).expect("the ACK");
        assert_eq!(appended.node, Some(4));
        assert_eq!(
            appended.appended,
            Some(ack::Appended {
                first_k: 7,
                count: 3
            })
        );
        assert_eq!((appended.acted, appended.advanced), (None, None));

        let acted = ack::Acted {
            from: "open".into(),
            spawned: vec![5, 6],
            cancelled: vec![(2, "cancel_siblings: superseded by NodeId(1)".into())],
        };
        let mut t = TlvMap::new();
        t.request_id(4);
        t.put_str(tags::STATE, "running");
        ack::put_acted(&mut t, &acted);
        let action = ack_of(&Frame::new(FrameType::Ack, t.encode())).expect("the ACK");
        assert_eq!(action.state, Some("running".into()));
        assert_eq!(action.acted, Some(acted));
        assert_eq!((action.appended, action.advanced), (None, None));

        let advanced = operator::Advanced {
            to_us: 42,
            fired: vec![(9, "expire".to_string())],
        };
        let mut t = TlvMap::new();
        t.request_id(5);
        operator::put_advanced(&mut t, &advanced);
        let time = ack_of(&Frame::new(FrameType::Ack, t.encode())).expect("the ACK");
        assert_eq!(time.advanced, Some(advanced));
        assert_eq!((time.appended, time.acted), (None, None));

        let mut half = TlvMap::new();
        half.request_id(6);
        half.put_u64(tags::FIRST_K, 1);
        assert!(
            matches!(
                ack_of(&Frame::new(FrameType::Ack, half.encode())),
                Err(ClientError::Frame(_))
            ),
            "`first_k` without `count` is malformed"
        );
    }
}
