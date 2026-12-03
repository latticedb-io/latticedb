//! The control-plane TLV tags (SPEC-02 §12.19, §12.23) — one registry for
//! every frame that is not a write, a read or a watch. Tag numbers are
//! scoped per frame type: the four overlaps with the write tags (§12.19's
//! own `0x0010`–`0x0012`, `0x0020`, `0x0030`) are the only numbers two
//! families share.

/// Control-plane tags. Core `0x000x`, handshake `0x001x`, session `0x002x`,
/// ping `0x003x`, AUTH `0x008x`, replies `0x009x`.
pub mod tags {
    /// `u64` — on every request and every reply.
    pub const REQUEST_ID: u16 = 0x0001;
    /// `string` — HELLO: the database the policy table matches on.
    pub const DATABASE: u16 = 0x0002;
    /// `u16` — ERROR: the §7 registry code.
    pub const ERROR_CODE: u16 = 0x0003;
    /// `string` — ERROR: the hint (enumerable alternatives where there are).
    pub const ERROR_HINT: u16 = 0x0004;
    /// `string` — ERROR: the detail.
    pub const ERROR_DETAIL: u16 = 0x0005;
    /// `u64` — PARAMS: the resume token's TTL, seconds.
    pub const RESUME_TTL: u16 = 0x0006;

    /// `u32` — HELLO / PARAMS: the protocol version, `major << 16 | minor`.
    pub const PROTOCOL_VERSION: u16 = 0x0010;
    /// `u64` — HELLO / PARAMS: the capability bitfield.
    pub const CAPABILITIES: u16 = 0x0011;
    /// `u64` — HELLO / PARAMS: the frame bound in bytes.
    pub const MAX_FRAME: u16 = 0x0012;

    /// `u32` — READY / WINDOW_UPDATE: the credit in frames. REQUIRED beside
    /// [`CREDIT_BYTES`] wherever credit is granted or renewed (§6).
    pub const CREDIT: u16 = 0x0020;
    /// `bytes[32]` — READY: the session secret CANCEL carries.
    pub const SESSION_SECRET: u16 = 0x0021;
    /// `bytes[32]` — READY (issued) / RESUME (offered): the resume token.
    pub const RESUME_TOKEN: u16 = 0x0022;
    /// `u64` — READY / WINDOW_UPDATE: the credit in bytes. Required beside
    /// [`CREDIT`] (§6's window is `{frames, bytes}`).
    pub const CREDIT_BYTES: u16 = 0x0023;
    /// `u64` — READY: the session's id.
    pub const SESSION_ID: u16 = 0x0024;
    /// `u64` — CANCEL: the request it aborts (§5). Omitted: nothing specific.
    pub const TARGET_REQUEST_ID: u16 = 0x0025;
    /// `bytes` — READY: the pooler's resumption credential (§12.38), when
    /// the connection presented a certificate the host CA verified and the
    /// listener's policy admits `pooler_token`. A client that is not a
    /// pooler ignores it; a pooler presents it as its AUTH on a fresh
    /// connection, and never forwards it.
    pub const POOLER_TOKEN: u16 = 0x0026;

    /// `u64` — PING / PONG: the nonce the PONG echoes.
    pub const NONCE: u16 = 0x0030;

    /// `string` — AUTH: `uds_peer` | `scram_sha_256`.
    pub const AUTH_METHOD: u16 = 0x0080;
    /// `u8` — AUTH: the step (1 client-first, 2 server-first / client-final,
    /// 3 server-final).
    pub const AUTH_STEP: u16 = 0x0081;
    /// `string` — AUTH: the SCRAM message of the step.
    pub const AUTH_DATA: u16 = 0x0082;

    /// `u32` — ACK of CREATE_NODE / ATTR_SET / ACTION: the node.
    pub const NODE: u16 = 0x0090;
    /// `u64` — ACK of LINK: the edge.
    pub const EDGE_ID: u16 = 0x0091;
    /// `u64` — ACK of TXN_COMMIT: the unit's first LSN.
    pub const FIRST_LSN: u16 = 0x0092;
    /// `u64` — ACK of TXN_COMMIT: the unit's last LSN.
    pub const LAST_LSN: u16 = 0x0093;
    /// `string` — ACK of ACTION: the state reached.
    pub const STATE: u16 = 0x0094;
}
