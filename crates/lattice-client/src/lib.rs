//! The CLIENT half of the wire (SPEC-02 §12.43 — DEC-43; ARCHITECTURE §3):
//! one client at every reach distance — library calls, a Unix socket, TCP
//! with TLS. T-513 opens the crate with the connection string; T-514 moves
//! the test harness's client half into it (the connection, the handshake,
//! STARTTLS, authentication, credit, typed requests and replies).

pub mod connect;
