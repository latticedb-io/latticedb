//! Typed requests (SPEC-02 §7): what a client asks most, built as the wire
//! carries it; the reply is the server's frame, or its refusal as an error.

use crate::error::ClientError;
use crate::session::Session;
use crate::transport::Transport;
use lattice_core::value::Value;
use lattice_wire::commands::tags as w;
use lattice_wire::control::tags as c;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::tlv::TlvMap;

/// A request with its fields named.
pub enum Request {
    /// `CREATE_NODE`: a node of a type, under a parent or at the root.
    CreateNode {
        graph: String,
        node_type: String,
        parent: Option<u32>,
    },
    /// `ATTR_SET`: a scalar attribute's value.
    AttrSet {
        node: u32,
        attr: String,
        value: Value,
    },
    /// `ACTION`: a transition, by the actor named.
    Action {
        node: u32,
        transition: String,
        actor: String,
    },
}

impl Request {
    /// The frame type and the payload.
    pub fn into_frame(self, request_id: u64) -> Result<(FrameType, TlvMap), ClientError> {
        let mut map = TlvMap::new();
        map.request_id(request_id);
        let frame_type = match self {
            Request::CreateNode {
                graph,
                node_type,
                parent,
            } => {
                map.put_str(w::GRAPH, &graph);
                map.put_str(w::TYPE_KEY, &node_type);
                if let Some(parent) = parent {
                    map.put(w::PARENT, parent.to_le_bytes().to_vec());
                }
                FrameType::CreateNode
            }
            Request::AttrSet { node, attr, value } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(w::ATTR, &attr);
                map.put(w::VALUE, lattice_wire::value::inline(&value));
                FrameType::AttrSet
            }
            Request::Action {
                node,
                transition,
                actor,
            } => {
                map.put(w::NODE, node.to_le_bytes().to_vec());
                map.put_str(w::TRANSITION, &transition);
                map.put_str(w::ACTOR_HINT, &actor);
                FrameType::Action
            }
        };
        Ok((frame_type, map))
    }
}

/// The reply to `CREATE_NODE`: the node's id.
pub fn node_of(reply: &Frame) -> Result<u32, ClientError> {
    TlvMap::decode(&reply.payload)?
        .get(c::NODE)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .ok_or(ClientError::Field {
            frame: "the reply to CREATE_NODE",
            field: "node",
        })
}

impl Request {
    /// Send it and return the server's frame; its refusal is the error.
    pub fn send_with<T: Transport>(self, session: &mut Session<T>) -> Result<Frame, ClientError> {
        let (frame_type, map) = self.into_frame(session.reserve_id())?;
        session.send_built(frame_type, map)
    }

    /// `CREATE_NODE`, answered with the node's id.
    pub fn create_node<T: Transport>(
        session: &mut Session<T>,
        graph: &str,
        node_type: &str,
        parent: Option<u32>,
    ) -> Result<u32, ClientError> {
        let reply = Request::CreateNode {
            graph: graph.to_string(),
            node_type: node_type.to_string(),
            parent,
        }
        .send_with(session)?;
        node_of(&reply)
    }
}
