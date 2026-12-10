//! LatticeDB wire protocol: framing, handshake + capabilities (PROXY v2),
//! policy table, SCRAM/cert/UDS auth, sessions, pipelining, cursors,
//! watches, Arrow IPC payloads (SPEC-02).
//!
//! Kernel crates are async-runtime-free and receive commands via bounded
//! queues at the sequencing point (ARCHITECTURE §8 execution model). The
//! data-plane listener's session tasks are threads until the SQ-65 trigger
//! (SPEC-02 §12.24); tokio, when it comes, is confined to this crate and
//! `lattice-admin` (§12.8).

pub mod ack;
pub mod arrow;
pub mod auth;
pub mod commands;
pub mod control;
pub mod crypto;
pub mod frame;
pub mod handshake;
pub mod operator;
pub mod pooler;
pub mod reads;
pub mod schema;
pub mod scram;
pub mod secrets;
pub mod session;
pub mod tls;
pub mod tlv;
pub mod value;
pub mod watches;
