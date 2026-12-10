//! The CLIENT half of the wire (SPEC-02 §2–§9; ARCHITECTURE §3): one
//! client at every reach distance — a Unix socket, TCP with TLS, and the
//! same calls at each.
//!
//! - [`connect`] — the connection string (DEC-43).
//! - [`client`] — `open`: a connection string, credentials and a budget in,
//!   a [`Session`] out.
//! - [`transport`], [`frame`] — what is spoken on, and the frames.
//! - [`handshake`], [`scram`] — HELLO to READY, and the proof of who asks.
//! - [`session`], [`request`] — requests and replies, the credit window,
//!   events, BYE, CANCEL.
//! - [`read`] — the typed reads: SNAPSHOT and NODE_READ, their answers decoded.
//! - [`operator`] — the operator block (DEC-44): STATUS, CHECKPOINT, REINDEX
//!   and ADVANCE_TIME, their answers decoded.
//!
//! Blocking calls only, each bounded by a budget the caller gives: no
//! timeout, port or default is invented here.

pub mod client;
pub mod connect;
pub mod error;
pub mod frame;
pub mod handshake;
pub mod operator;
pub mod read;
pub mod request;
pub mod scram;
pub mod session;
pub mod transport;

pub use client::{Binding, ChannelBinding, Credentials, Options, open};
pub use error::ClientError;
pub use handshake::Params;
pub use operator::Operator;
pub use read::Read;
pub use request::Request;
pub use session::Session;
pub use transport::{Stream, Transport};
