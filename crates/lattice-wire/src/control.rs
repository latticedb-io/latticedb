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
    /// `u64` — ACK of ROW_APPEND: the first key written (DEC-45).
    pub const FIRST_K: u16 = 0x0095;
    /// `u32` — ACK of ROW_APPEND: how many rows were written — the kernel's
    /// `Reply::Rows { first_k, count }` (DEC-45).
    pub const COUNT: u16 = 0x0096;
    /// `string` — ACK of ACTION: the state the node left (DEC-45).
    pub const FROM: u16 = 0x0097;
    /// `list<u32>` — ACK of ACTION: the nodes an effect spawned (DEC-45).
    pub const SPAWNED: u16 = 0x0098;
    /// `list<entry {node, reason}>` — ACK of ACTION: the siblings an effect
    /// cancelled (DEC-45).
    pub const CANCELLED: u16 = 0x0099;
    /// `string` — an entry of ACK's `cancelled`: why the engine cancelled
    /// the sibling, as the kernel answers it (DEC-45).
    pub const REASON: u16 = 0x009B;
}

/// The operator block (SPEC-02 §12.54, DEC-44): `0x0190–0x01AE`, scoped per
/// frame type. `0x01AF–0x01BF` stays reserved to the block.
pub mod operator_tags {
    /// `u64` — ADVANCE_TIME: the journal time to reach, in µs.
    pub const TO_US: u16 = 0x0190;
    /// `string` — DATABASE_STATUS / CREATE / DROP: the database's key.
    pub const KEY: u16 = 0x0191;
    /// `string` — PARAMS: the product's version.
    pub const SERVER_VERSION: u16 = 0x0192;
    /// `u32` — the database's id.
    pub const DATABASE_ID: u16 = 0x0193;
    /// `u64` — the MANIFEST's generation.
    pub const GENERATION: u16 = 0x0194;
    /// `u64` — the MANIFEST's snapshot id.
    pub const SNAPSHOT_ID: u16 = 0x0195;
    /// `u64` — the catalog's epoch.
    pub const SCHEMA_EPOCH: u16 = 0x0196;
    /// `u64` — STATUS: the last LSN.
    pub const LAST_LSN: u16 = 0x0197;
    /// `u64` — STATUS: journal time, µs.
    pub const LOGICAL_US: u16 = 0x0198;
    /// `u64` — STATUS: the journal beyond the last checkpoint, in bytes.
    pub const JOURNAL_BYTES_SINCE_CHECKPOINT: u16 = 0x0199;
    /// `u64` — STATUS: the automatic checkpoints run since open.
    pub const AUTO_CHECKPOINTS: u16 = 0x019A;
    /// `u64` — STATUS: those that failed.
    pub const CHECKPOINT_FAILURES: u16 = 0x019B;
    /// `u32` — STATUS: the session's open cursors.
    pub const CURSORS_OPEN: u16 = 0x019C;
    /// `u64` — STATUS: reads served from an index.
    pub const INDEX_HITS: u16 = 0x019D;
    /// `u64` — STATUS: reads that scanned.
    pub const INDEX_SCANS: u16 = 0x019E;
    /// `u8` — STATUS: the session's explicit txn — 0 none, 1 open, 2 ended
    /// by a failure and not yet ended by name (DEC-53).
    pub const TXN: u16 = 0x019F;
    /// `u64` — CHECKPOINT / DATABASE_STATUS: the parts.
    pub const PARTS: u16 = 0x01A0;
    /// `u64` — CHECKPOINT: the cells.
    pub const CELLS: u16 = 0x01A1;
    /// `u64` — CHECKPOINT: the LSN the snapshot was made at.
    pub const CREATED_LSN: u16 = 0x01A2;
    /// `list<entry {node, transition}>` — ADVANCE_TIME: every deadline that
    /// fired, in firing order.
    pub const FIRED: u16 = 0x01A3;
    /// `u32` — a fired deadline's node.
    pub const NODE: u16 = 0x01A4;
    /// `string` — a fired deadline's transition.
    pub const TRANSITION: u16 = 0x01A5;
    /// `u64` — REINDEX: the views.
    pub const VIEWS: u16 = 0x01A6;
    /// `u64` — REINDEX: the rebuilds.
    pub const REBUILDS: u16 = 0x01A7;
    /// `list<entry {key, database_id, path, present}>` — DATABASE_LIST.
    pub const DATABASES: u16 = 0x01A8;
    /// `string` — a listed database's key.
    pub const LISTED_KEY: u16 = 0x01A9;
    /// `u32` — a listed database's id.
    pub const LISTED_DATABASE_ID: u16 = 0x01AA;
    /// `string` — a database's path on the Host.
    pub const PATH: u16 = 0x01AB;
    /// `u8` — a database is present in the registry.
    pub const PRESENT: u16 = 0x01AC;
    /// `u64` — DATABASE_STATUS: the MANIFEST's journal offset.
    pub const JOURNAL_OFFSET: u16 = 0x01AD;
    /// `u8` — DATABASE_DROP: 1.
    pub const DROPPED: u16 = 0x01AE;
}
