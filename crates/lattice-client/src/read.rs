//! Typed reads (SPEC-02 §8, §12.32): SNAPSHOT and NODE_READ asked by
//! name, and their answers decoded — a `DATA_ARROW` frame into its record
//! batches, a node's detail into its scalars and its vectors.

use crate::error::ClientError;
use crate::session::Session;
use crate::transport::Transport;
use arrow::record_batch::RecordBatch;
use lattice_core::value::Value;
use lattice_wire::arrow::{ArrowFrame, PayloadError, read_stream};
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::reads::arrow_tags as at;
use lattice_wire::reads::node_tags as nt;
use lattice_wire::reads::read_tags as rt;
use lattice_wire::tlv::{TlvMap, decode_list};

/// A read with its fields named.
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    /// `SNAPSHOT`: the graph as of an epoch — every node, one graph, or a
    /// subtree.
    Snapshot { scope: Scope, at_epoch: Option<u64> },
    /// `NODE_READ`: one node — its row, its scalars, a preview of every
    /// vector.
    Node { node: u32 },
}

/// A snapshot's node set: every node, a graph's, or a subtree's — one of
/// the three (§12.32 a: `graph` and `subtree` never together).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    All,
    Graph(String),
    Subtree(u32),
}

/// What a typed read answered.
#[derive(Debug, Clone)]
pub enum Answer {
    Snapshot(Snapshot),
    Node(NodeRead),
}

/// SNAPSHOT's answer: the epoch the read saw — the COMMIT LSN — and five
/// batches, as §12.32 (e) and §12.55 shape them: nodes, edges, scalars,
/// then the long `cell_lsns` (the LSN that wrote each scalar cell) and
/// `vector_spans` (every vector a node holds cells of).
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub epoch: u64,
    pub nodes: RecordBatch,
    pub edges: RecordBatch,
    pub scalars: RecordBatch,
    pub cell_lsns: RecordBatch,
    pub vector_spans: RecordBatch,
}

/// NODE_READ's answer (§12.32 d): the node's row, its scalars at `k = 0`,
/// and a preview of every vector it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRead {
    pub node: u32,
    pub graph: Option<String>,
    pub type_key: Option<String>,
    pub state: Option<String>,
    pub parent: Option<u32>,
    /// The node's row epoch (SPEC-02 §12.55, DEC-45).
    pub epoch: u64,
    /// `(attr, value)`, attribute-ascending.
    pub scalars: Vec<(String, Value)>,
    pub vectors: Vec<Vector>,
}

/// One vector attribute of a node: how many cells, on which keys, and its
/// first and its last cells.
#[derive(Debug, Clone, PartialEq)]
pub struct Vector {
    pub attr: String,
    pub count: u64,
    pub first_k: Option<u64>,
    pub last_k: Option<u64>,
    pub head: Vec<(u64, Value)>,
    pub tail: Vec<(u64, Value)>,
}

fn malformed(frame: &'static str, what: &str) -> ClientError {
    ClientError::Frame(format!("{frame}: {what}"))
}

fn missing(frame: &'static str, field: &'static str) -> ClientError {
    ClientError::Field { frame, field }
}

fn text_of(
    frame: &'static str,
    t: &TlvMap,
    tag: u16,
    field: &'static str,
) -> Result<Option<String>, ClientError> {
    t.get(tag)
        .map(|bytes| {
            std::str::from_utf8(bytes)
                .map(str::to_string)
                .map_err(|_| malformed(frame, &format!("{field} is not utf8")))
        })
        .transpose()
}

/// The entries of a list-valued tag, each a TLV of its own.
fn entries(
    frame: &'static str,
    t: &TlvMap,
    tag: u16,
    what: &'static str,
) -> Result<Vec<TlvMap>, ClientError> {
    let Some(bytes) = t.get(tag) else {
        return Ok(Vec::new());
    };
    decode_list(bytes)
        .map_err(|e| malformed(frame, &format!("{what} is not a list: {e}")))?
        .into_iter()
        .map(|item| {
            TlvMap::decode(item)
                .map_err(|e| malformed(frame, &format!("an entry of {what} is not a TLV: {e}")))
        })
        .collect()
}

fn value_of(
    frame: &'static str,
    entry: &TlvMap,
    field: &'static str,
) -> Result<Value, ClientError> {
    entry
        .get(nt::VALUE)
        .ok_or_else(|| missing(frame, field))
        .and_then(|bytes| {
            lattice_wire::value::decode_inline(bytes)
                .map_err(|e| malformed(frame, &format!("{field} does not decode: {e}")))
        })
}

fn arrow(e: PayloadError) -> ClientError {
    malformed("DATA_ARROW", &format!("the frame does not decode: {e}"))
}

/// One `DATA_ARROW` frame apart: its header — `request_id`, and what the
/// read adds — and every record batch of every stream, in order.
pub fn arrow_of(frame: &Frame) -> Result<(TlvMap, Vec<Vec<RecordBatch>>), ClientError> {
    if frame.frame_type != FrameType::DataArrow {
        return Err(ClientError::Unexpected {
            wanted: "DATA_ARROW",
            got: format!("{:?}", frame.frame_type),
        });
    }
    let (header, streams) = ArrowFrame::decode(&frame.payload).map_err(arrow)?;
    let mut batches = Vec::with_capacity(streams.len());
    for stream in &streams {
        batches.push(read_stream(stream).map_err(arrow)?);
    }
    Ok((header, batches))
}

impl Read {
    /// The frame type it is sent as.
    pub fn frame_type(&self) -> FrameType {
        match self {
            Read::Snapshot { .. } => FrameType::Snapshot,
            Read::Node { .. } => FrameType::NodeRead,
        }
    }

    /// The payload, carrying its request id.
    pub fn into_frame(self, request_id: u64) -> TlvMap {
        let mut map = TlvMap::new();
        map.request_id(request_id);
        match self {
            Read::Snapshot { scope, at_epoch } => {
                match scope {
                    Scope::All => {}
                    Scope::Graph(graph) => map.put_str(rt::GRAPH, &graph),
                    Scope::Subtree(root) => map.put(rt::SUBTREE, root.to_le_bytes().to_vec()),
                }
                if let Some(epoch) = at_epoch {
                    map.put_u64(rt::AT_EPOCH, epoch);
                }
            }
            Read::Node { node } => map.put(rt::NODE, node.to_le_bytes().to_vec()),
        }
        map
    }

    /// Send it and return the answer, decoded; the server's refusal is the
    /// error.
    pub fn send_with<T: Transport>(self, session: &mut Session<T>) -> Result<Answer, ClientError> {
        let frame_type = self.frame_type();
        let map = self.into_frame(session.reserve_id());
        let frame = session.send_built(frame_type, map)?;
        match frame_type {
            FrameType::Snapshot => Snapshot::of(&frame).map(Answer::Snapshot),
            _ => NodeRead::of(&frame).map(Answer::Node),
        }
    }

    /// `SNAPSHOT`: the graph as of `at_epoch` — now, when `None`.
    pub fn snapshot<T: Transport>(
        session: &mut Session<T>,
        scope: Scope,
        at_epoch: Option<u64>,
    ) -> Result<Snapshot, ClientError> {
        let read = Read::Snapshot { scope, at_epoch };
        match read.send_with(session)? {
            Answer::Snapshot(snapshot) => Ok(snapshot),
            Answer::Node(_) => Err(ClientError::Unexpected {
                wanted: "SNAPSHOT's batches",
                got: "a node's detail".into(),
            }),
        }
    }

    /// `NODE_READ`: one node.
    pub fn node<T: Transport>(
        session: &mut Session<T>,
        node: u32,
    ) -> Result<NodeRead, ClientError> {
        let read = Read::Node { node };
        match read.send_with(session)? {
            Answer::Node(node) => Ok(node),
            Answer::Snapshot(_) => Err(ClientError::Unexpected {
                wanted: "a node's detail",
                got: "SNAPSHOT's batches".into(),
            }),
        }
    }
}

impl Snapshot {
    /// A snapshot from its `DATA_ARROW` frame: five streams of one batch
    /// each — nodes, edges, scalars, `cell_lsns`, `vector_spans` — and the
    /// epoch the read saw. Three streams is the minor before them (1.0): a
    /// client of 1.1 never meets one, and never reads a guess.
    pub fn of(frame: &Frame) -> Result<Self, ClientError> {
        let (header, streams) = arrow_of(frame)?;
        if streams.len() != 5 || streams.iter().any(|stream| stream.len() != 1) {
            return Err(malformed("SNAPSHOT", SNAPSHOT_SHAPE));
        }
        let epoch = header
            .get_u64(at::EPOCH)
            .ok_or_else(|| missing("SNAPSHOT", "epoch"))?;
        let mut batches = streams.into_iter().flatten();
        match (
            batches.next(),
            batches.next(),
            batches.next(),
            batches.next(),
            batches.next(),
        ) {
            (Some(nodes), Some(edges), Some(scalars), Some(cell_lsns), Some(vector_spans)) => {
                Ok(Self {
                    epoch,
                    nodes,
                    edges,
                    scalars,
                    cell_lsns,
                    vector_spans,
                })
            }
            _ => Err(malformed("SNAPSHOT", SNAPSHOT_SHAPE)),
        }
    }
}

const SNAPSHOT_SHAPE: &str =
    "five streams of one batch each — nodes, edges, scalars, cell_lsns, vector_spans";

impl NodeRead {
    /// A node's detail from NODE_READ's ACK.
    pub fn of(frame: &Frame) -> Result<Self, ClientError> {
        if frame.frame_type != FrameType::Ack {
            return Err(ClientError::Unexpected {
                wanted: "NODE_READ's ACK",
                got: format!("{:?}", frame.frame_type),
            });
        }
        Self::from_payload(&TlvMap::decode(&frame.payload)?)
    }

    fn from_payload(t: &TlvMap) -> Result<Self, ClientError> {
        const FRAME: &str = "NODE_READ";
        let node = t
            .get_u64(rt::NODE)
            .and_then(|node| u32::try_from(node).ok())
            .ok_or_else(|| missing(FRAME, "node"))?;
        let epoch = t
            .get_u64(nt::EPOCH)
            .ok_or_else(|| missing(FRAME, "epoch"))?;
        let mut scalars = Vec::new();
        for one in entries(FRAME, t, nt::SCALARS, "the scalars")? {
            let attr = one
                .get_str(rt::ATTR)
                .ok_or_else(|| missing(FRAME, "a scalar's attribute"))?
                .to_string();
            scalars.push((attr, value_of(FRAME, &one, "a scalar's value")?));
        }
        let mut vectors = Vec::new();
        for one in entries(FRAME, t, nt::VECTORS, "the vectors")? {
            let cells = |tag, what: &'static str| -> Result<Vec<(u64, Value)>, ClientError> {
                entries(FRAME, &one, tag, what)?
                    .into_iter()
                    .map(|cell| {
                        let k = cell
                            .get_u64(nt::K)
                            .ok_or_else(|| missing(FRAME, "a cell's k"))?;
                        Ok((k, value_of(FRAME, &cell, "a cell's value")?))
                    })
                    .collect()
            };
            vectors.push(Vector {
                attr: one
                    .get_str(rt::ATTR)
                    .ok_or_else(|| missing(FRAME, "a vector's attribute"))?
                    .to_string(),
                count: one
                    .get_u64(nt::COUNT)
                    .ok_or_else(|| missing(FRAME, "a vector's count"))?,
                first_k: one.get_u64(nt::FIRST_K),
                last_k: one.get_u64(nt::LAST_K),
                head: cells(nt::HEAD, "the head")?,
                tail: cells(nt::TAIL, "the tail")?,
            });
        }
        Ok(Self {
            node,
            epoch,
            graph: text_of(FRAME, t, rt::GRAPH, "graph")?,
            type_key: text_of(FRAME, t, rt::TYPE_KEY, "type_key")?,
            state: text_of(FRAME, t, rt::STATE, "state")?,
            parent: t
                .get_u64(nt::PARENT)
                .and_then(|parent| u32::try_from(parent).ok()),
            scalars,
            vectors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::Scripted;
    use lattice_wire::commands::codes;
    use lattice_wire::control::tags as c;
    use lattice_wire::tlv::encode_list;
    use std::sync::Arc;
    use std::time::Duration;

    const BUDGET: Duration = Duration::from_secs(5);

    fn ready() -> TlvMap {
        let mut ready = TlvMap::new();
        ready.put_u64(c::SESSION_ID, 7);
        ready.put(c::SESSION_SECRET, vec![9; 32]);
        ready.put(c::CREDIT, 64u32.to_le_bytes().to_vec());
        ready
    }

    /// A session over a transport whose reads answer from `replies`.
    fn answered(replies: Vec<Frame>) -> Session<Scripted> {
        let mut wire = Scripted::default();
        for frame in &replies {
            wire.push(frame);
        }
        wire.close();
        Session::from_ready(
            wire,
            &ready(),
            &crate::handshake::own_params(),
            64 * 1024,
            BUDGET,
        )
        .expect("the session")
    }

    fn tlv(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut map = TlvMap::new();
        for (tag, value) in pairs {
            map.put(*tag, value.clone());
        }
        map.encode()
    }

    /// The payload of the frame the client sent.
    fn sent_payload(session: &mut Session<Scripted>) -> TlvMap {
        let sent = &session.transport().sent;
        assert_eq!(sent.len(), 1, "one frame");
        TlvMap::decode(&sent[0].payload).expect("TLV")
    }

    fn batch(name: &str, rows: Vec<u32>) -> RecordBatch {
        use arrow::array::UInt32Array;
        use arrow::datatypes::{DataType, Field, Schema};
        let schema = Arc::new(Schema::new(vec![Field::new(name, DataType::UInt32, false)]));
        RecordBatch::try_new(schema, vec![Arc::new(UInt32Array::from(rows))]).expect("a batch")
    }

    /// One Arrow IPC stream of several batches.
    fn stream_of(batches: &[RecordBatch]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut writer =
            arrow::ipc::writer::StreamWriter::try_new(&mut bytes, batches[0].schema().as_ref())
                .expect("a writer");
        for batch in batches {
            writer.write(batch).expect("a batch");
        }
        writer.finish().expect("the end of the stream");
        bytes
    }

    /// A `DATA_ARROW` frame of streams.
    fn arrow_frame(header: TlvMap, streams: Vec<Vec<u8>>) -> Frame {
        Frame::new(
            FrameType::DataArrow,
            ArrowFrame { header, streams }.encode(),
        )
    }

    fn data_arrow(header: TlvMap, batches: &[RecordBatch]) -> Frame {
        let streams = batches
            .iter()
            .map(|batch| lattice_wire::arrow::stream(batch).expect("a stream"))
            .collect();
        arrow_frame(header, streams)
    }

    /// A node is asked by four bytes, and its detail comes back decoded:
    /// the row, the scalars, a vector with its head and its tail.
    #[test]
    fn a_node_is_asked_by_four_bytes_and_its_detail_is_decoded() {
        let scalar = tlv(&[
            (rt::ATTR, b"title".to_vec()),
            (nt::VALUE, b"\x05one".to_vec()),
        ]);
        let cell = |k: u64, text: &str| {
            tlv(&[
                (nt::K, k.to_le_bytes().to_vec()),
                (nt::VALUE, format!("\x05{text}").into_bytes()),
            ])
        };
        let vector = tlv(&[
            (rt::ATTR, b"log".to_vec()),
            (nt::COUNT, 5u64.to_le_bytes().to_vec()),
            (nt::FIRST_K, 2u64.to_le_bytes().to_vec()),
            (nt::LAST_K, 9u64.to_le_bytes().to_vec()),
            (nt::HEAD, encode_list(&[cell(2, "a"), cell(3, "b")])),
            (nt::TAIL, encode_list(&[cell(8, "y"), cell(9, "z")])),
        ]);
        let mut ack = TlvMap::new();
        ack.request_id(1);
        ack.put_u64(rt::NODE, 4);
        ack.put_str(rt::GRAPH, "pm");
        ack.put_str(rt::TYPE_KEY, "task");
        ack.put_str(rt::STATE, "open");
        ack.put_u64(nt::PARENT, 1);
        ack.put_u64(nt::EPOCH, 12);
        ack.put(nt::SCALARS, encode_list(&[scalar]));
        ack.put(nt::VECTORS, encode_list(&[vector]));
        let mut session = answered(vec![Frame::new(FrameType::Ack, ack.encode())]);

        let node = Read::node(&mut session, 4).expect("the detail");
        assert_eq!(
            node,
            NodeRead {
                node: 4,
                graph: Some("pm".into()),
                type_key: Some("task".into()),
                state: Some("open".into()),
                parent: Some(1),
                epoch: 12,
                scalars: vec![("title".into(), Value::str("one").expect("a value"))],
                vectors: vec![Vector {
                    attr: "log".into(),
                    count: 5,
                    first_k: Some(2),
                    last_k: Some(9),
                    head: vec![
                        (2, Value::str("a").expect("a value")),
                        (3, Value::str("b").expect("a value"))
                    ],
                    tail: vec![
                        (8, Value::str("y").expect("a value")),
                        (9, Value::str("z").expect("a value"))
                    ],
                }],
            }
        );
        let sent = sent_payload(&mut session);
        assert_eq!(sent.request_id_value(), Some(1), "the first request's id");
        assert_eq!(
            sent.get(rt::NODE),
            Some([4u8, 0, 0, 0].as_slice()),
            "four bytes"
        );
        assert_eq!(
            sent.keys(),
            vec![c::REQUEST_ID, rt::NODE],
            "the node and nothing else"
        );
    }

    /// A snapshot's scope is one of three, never two; `at_epoch` is said
    /// or absent; the answer carries the epoch and the five batches (SPEC-02
    /// §12.55, DEC-45) — the three of §12.32, then the two long ones.
    #[test]
    fn a_snapshot_is_scoped_and_its_answer_carries_the_epoch_and_five_batches() {
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 77);
        let frames = vec![data_arrow(
            header,
            &[
                batch("node_id", vec![1, 2]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
                batch("lsn", vec![1, 1, 2]),
                batch("count", vec![2]),
            ],
        )];
        let mut session = answered(frames);
        let snapshot = Read::snapshot(&mut session, Scope::All, None).expect("the snapshot");
        assert_eq!(snapshot.epoch, 77);
        assert_eq!(snapshot.nodes.num_rows(), 2);
        assert_eq!(snapshot.edges.num_rows(), 1);
        assert_eq!(snapshot.scalars.num_rows(), 1);
        assert_eq!(snapshot.cell_lsns.num_rows(), 3, "one per scalar cell");
        assert_eq!(snapshot.vector_spans.num_rows(), 1, "one per vector");
        let sent = sent_payload(&mut session);
        assert_eq!(sent.keys(), vec![c::REQUEST_ID], "every node, as of now");

        for (scope, tag, value) in [
            (Scope::Graph("pm".into()), rt::GRAPH, b"pm".to_vec()),
            (Scope::Subtree(9), rt::SUBTREE, 9u32.to_le_bytes().to_vec()),
        ] {
            // The answer is whatever ends the exchange; the request is what
            // is read here.
            let mut session = answered(vec![Frame::new(FrameType::Ack, TlvMap::new().encode())]);
            let _ = Read::snapshot(&mut session, scope, Some(5));
            let sent = sent_payload(&mut session);
            assert_eq!(
                sent.keys(),
                vec![c::REQUEST_ID, rt::AT_EPOCH, tag],
                "as of an epoch, scoped once"
            );
            assert_eq!(sent.get(tag), Some(value.as_slice()));
            assert_eq!(sent.get_u64(rt::AT_EPOCH), Some(5), "as of the epoch asked");
        }
    }

    /// A refusal is the error, by code; a detail without its node or its
    /// epoch, or a snapshot not in five streams of one batch, is a malformed
    /// frame — never a guess.
    #[test]
    fn a_refusal_is_the_error_and_a_malformed_answer_is_never_guessed() {
        let mut error = TlvMap::new();
        error.request_id(1);
        error.put(c::ERROR_CODE, codes::NOT_FOUND.to_le_bytes().to_vec());
        error.put_str(c::ERROR_HINT, "no such node");
        let mut session = answered(vec![Frame::new(FrameType::Error, error.encode())]);
        let refused = Read::node(&mut session, 9).expect_err("refused");
        assert!(refused.is_refused(codes::NOT_FOUND), "{refused}");

        let mut bare = TlvMap::new();
        bare.request_id(1);
        let mut session = answered(vec![Frame::new(FrameType::Ack, bare.encode())]);
        let detail = Read::node(&mut session, 9).expect_err("no node in the answer");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "node"
                }
            ),
            "{detail}"
        );

        // A node without its row epoch: a host of the minor before it — never
        // read as epoch 0.
        let mut undated = TlvMap::new();
        undated.request_id(1);
        undated.put_u64(rt::NODE, 9);
        let mut session = answered(vec![Frame::new(FrameType::Ack, undated.encode())]);
        let detail = Read::node(&mut session, 9).expect_err("no epoch in the answer");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "epoch"
                }
            ),
            "{detail}"
        );

        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let two = data_arrow(
            header,
            &[batch("node_id", vec![1]), batch("edge_id", vec![5])],
        );
        let mut session = answered(vec![two]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("two streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Three streams of one batch: the minor before the long ones — not
        // this client's shape.
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let old = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
            ],
        );
        let mut session = answered(vec![old]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("three streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Six streams: one more than a snapshot carries — not read, the sixth
        // never guessed at.
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let six = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", vec![5]),
                batch("node_id", vec![1]),
                batch("lsn", vec![1]),
                batch("count", vec![1]),
                batch("more", vec![1]),
            ],
        );
        let mut session = answered(vec![six]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("six streams");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // Five streams, one of them of two batches: not a snapshot's shape.
        let node = batch("node_id", vec![1, 2]);
        let mut header = TlvMap::new();
        header.request_id(1);
        header.put_u64(at::EPOCH, 1);
        let split = arrow_frame(
            header,
            vec![
                stream_of(std::slice::from_ref(&node)),
                stream_of(&[batch("edge_id", vec![5]), batch("edge_id", vec![6])]),
                stream_of(std::slice::from_ref(&node)),
                stream_of(&[batch("lsn", vec![1])]),
                stream_of(&[node]),
            ],
        );
        let mut session = answered(vec![split]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("a split stream");
        assert!(matches!(detail, ClientError::Frame(_)), "{detail}");

        // No epoch in the header: the snapshot does not say when it is.
        let mut header = TlvMap::new();
        header.request_id(1);
        let undated = data_arrow(
            header,
            &[
                batch("node_id", vec![1]),
                batch("edge_id", Vec::new()),
                batch("node_id", vec![1]),
                batch("lsn", vec![1]),
                batch("count", vec![1]),
            ],
        );
        let mut session = answered(vec![undated]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("no epoch");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "SNAPSHOT",
                    field: "epoch"
                }
            ),
            "{detail}"
        );

        // Answered by something else: refused by name, never read as batches.
        let mut ack = TlvMap::new();
        ack.request_id(1);
        let mut session = answered(vec![Frame::new(FrameType::Ack, ack.encode())]);
        let detail = Read::snapshot(&mut session, Scope::All, None).expect_err("not batches");
        assert!(
            matches!(
                detail,
                ClientError::Unexpected {
                    wanted: "DATA_ARROW",
                    ..
                }
            ),
            "{detail}"
        );

        // A vector that does not say how many cells it holds.
        let mut detail = TlvMap::new();
        detail.request_id(1);
        detail.put_u64(rt::NODE, 4);
        detail.put_u64(nt::EPOCH, 1);
        let vector = tlv(&[(rt::ATTR, b"log".to_vec())]);
        detail.put(nt::VECTORS, encode_list(&[vector]));
        let mut session = answered(vec![Frame::new(FrameType::Ack, detail.encode())]);
        let detail = Read::node(&mut session, 4).expect_err("a vector without its count");
        assert!(
            matches!(
                detail,
                ClientError::Field {
                    frame: "NODE_READ",
                    field: "a vector's count"
                }
            ),
            "{detail}"
        );
    }
}
