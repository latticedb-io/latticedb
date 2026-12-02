//! The registries, pinned to the spec (SPEC-02 §2, §7, §12.19, §12.22,
//! §12.23): frame types, the five tag families, the error codes, the value
//! codec's type bytes, the event kinds and the capability bits. Every row
//! below is a literal from the spec — a number that moves here is a wire
//! change and needs a DEC. A new tag adds a row in this file and in §12.23.

use lattice_core::value::Value;
use lattice_wire::commands::codes;
use lattice_wire::commands::tags as write;
use lattice_wire::control::tags as control;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::Capabilities;
use lattice_wire::reads::read_tags as read;
use lattice_wire::reads::{READ_CELL_COUNT_TAG, READ_COUNT_TAG};
use lattice_wire::value;
use lattice_wire::watches::EventKind;
use lattice_wire::watches::watch_tags as watch;

/// Every tag of a family with its spec number.
const CONTROL: &[(u16, u16, &str)] = &[
    (control::REQUEST_ID, 0x0001, "request_id"),
    (control::DATABASE, 0x0002, "database"),
    (control::ERROR_CODE, 0x0003, "error_code"),
    (control::ERROR_HINT, 0x0004, "error_hint"),
    (control::ERROR_DETAIL, 0x0005, "error_detail"),
    (control::RESUME_TTL, 0x0006, "resume_token_ttl_s"),
    (control::PROTOCOL_VERSION, 0x0010, "protocol_version"),
    (control::CAPABILITIES, 0x0011, "capabilities"),
    (control::MAX_FRAME, 0x0012, "max_frame"),
    (control::CREDIT, 0x0020, "credit"),
    (control::SESSION_SECRET, 0x0021, "session_secret"),
    (control::RESUME_TOKEN, 0x0022, "resume_token"),
    (control::CREDIT_BYTES, 0x0023, "credit_bytes"),
    (control::SESSION_ID, 0x0024, "session_id"),
    (control::NONCE, 0x0030, "nonce"),
    (control::AUTH_METHOD, 0x0080, "auth_method"),
    (control::AUTH_STEP, 0x0081, "auth_step"),
    (control::AUTH_DATA, 0x0082, "auth_data"),
    (control::NODE, 0x0090, "reply: node"),
    (control::EDGE_ID, 0x0091, "reply: edge_id"),
    (control::FIRST_LSN, 0x0092, "reply: first_lsn"),
    (control::LAST_LSN, 0x0093, "reply: last_lsn"),
    (control::STATE, 0x0094, "reply: state"),
];

const WRITE: &[(u16, u16, &str)] = &[
    (write::REQUEST_ID, 0x0001, "request_id"),
    (write::GRAPH, 0x0010, "graph"),
    (write::TYPE_KEY, 0x0011, "type_key"),
    (write::PARENT, 0x0012, "parent"),
    (write::INITIAL_ATTRS, 0x0013, "initial_attrs"),
    (write::NODE, 0x0020, "node"),
    (write::CASCADE, 0x0021, "cascade"),
    (write::SRC, 0x0030, "src"),
    (write::DST, 0x0031, "dst"),
    (write::KIND, 0x0032, "kind"),
    (write::EDGE_ID, 0x0033, "edge_id"),
    (write::AUX, 0x0034, "aux"),
    (write::ATTR, 0x0040, "attr"),
    (write::K, 0x0041, "k"),
    (write::VALUE, 0x0042, "value"),
    (write::TRANSITION, 0x0050, "transition"),
    (write::ACTOR_HINT, 0x0051, "actor_hint"),
    (write::PAYLOAD, 0x0052, "payload"),
    (write::GRANT_ROLE, 0x00A0, "grant: role"),
    (write::GRANT_SUBJECT, 0x00A1, "grant: subject"),
    (write::GRANT_TARGET, 0x00A2, "grant: target"),
];

const WATCH: &[(u16, u16, &str)] = &[
    (watch::WATCH_ID, 0x0070, "watch_id"),
    (watch::CURRENT_EPOCH, 0x0071, "current_epoch"),
    (watch::SUBTREE, 0x0072, "subtree"),
    (watch::KINDS, 0x0073, "kinds"),
    (watch::MIN_EPOCH, 0x0074, "min_epoch"),
    (watch::EVENT_EPOCH, 0x0075, "event: epoch"),
    (watch::EVENT_KIND, 0x0076, "event: kind"),
    (watch::EVENT_NODE, 0x0077, "event: node"),
    (watch::EVENT_DELTA, 0x0078, "event: delta (reserved)"),
    (watch::EVENT_TRANSITION, 0x0079, "event: transition"),
    (watch::EVENT_ENABLED, 0x007A, "event: enabled"),
];

/// As the wire crate carries them today; final with T-406's decision.
const READ: &[(u16, u16, &str)] = &[
    (read::AT_EPOCH, 0x0060, "at_epoch"),
    (read::CURSOR_ID, 0x0061, "cursor_id"),
    (read::BUDGET, 0x0062, "budget"),
    (read::INDEX_KIND, 0x0063, "index_kind"),
    (read::PARAMS, 0x0064, "params"),
    (read::STATE, 0x0065, "state"),
    (read::TYPE_CODE, 0x0066, "type_code"),
    (read::ATTR, 0x0067, "attr"),
    (read::SHARED_KEY, 0x0068, "shared_key"),
    (read::RANGE_FROM, 0x0069, "range_from"),
    (read::RANGE_TO, 0x006A, "range_to"),
    (read::OPS, 0x006B, "ops"),
    (READ_COUNT_TAG, 0x006C, "read_count"),
    (READ_CELL_COUNT_TAG, 0x006D, "read_cell_count"),
];

const CODES: &[(u16, u16, &str)] = &[
    (codes::AUTH_FAILED, 0x0301, "AUTH_FAILED"),
    (codes::FORBIDDEN, 0x0302, "FORBIDDEN"),
    (codes::NOT_FOUND, 0x0303, "NOT_FOUND"),
    (codes::ALREADY_EXISTS, 0x0304, "ALREADY_EXISTS"),
    (codes::INVALID_KEY, 0x0305, "INVALID_KEY"),
    (codes::SCHEMA, 0x0306, "SCHEMA"),
    (codes::INVALID_KIND_PARAMS, 0x0307, "INVALID_KIND_PARAMS"),
    (codes::CYCLE, 0x0308, "CYCLE"),
    (codes::MULTI_PARENT, 0x0309, "MULTI_PARENT"),
    (codes::CONTAINMENT, 0x030A, "CONTAINMENT"),
    (codes::HAS_DEPENDENTS, 0x030B, "HAS_DEPENDENTS"),
    (codes::REQUIREMENTS_UNMET, 0x030C, "REQUIREMENTS_UNMET"),
    (codes::TERMINAL, 0x030D, "TERMINAL"),
    (codes::NOT_APPENDABLE, 0x030E, "NOT_APPENDABLE"),
    (codes::NOT_MONOTONE, 0x030F, "NOT_MONOTONE"),
    (codes::R13_IN_USE, 0x0310, "R13_IN_USE"),
    (codes::BACKWARD_RANK, 0x0311, "BACKWARD_RANK"),
    (codes::ORDER_CONFLICT, 0x0312, "ORDER_CONFLICT"),
    (codes::TXN_NESTED, 0x0313, "TXN_NESTED"),
    (codes::RESUME_EXPIRED, 0x0314, "RESUME_EXPIRED"),
    (codes::VERSION_MISMATCH, 0x0315, "VERSION_MISMATCH"),
    (codes::CAPABILITY_MISMATCH, 0x0316, "CAPABILITY_MISMATCH"),
    (codes::FRAME_TOO_LARGE, 0x0317, "FRAME_TOO_LARGE"),
    (codes::CANCELLED, 0x0318, "CANCELLED"),
    (codes::LIMIT_EXCEEDED, 0x0319, "LIMIT_EXCEEDED"),
    (codes::NO_OPEN_TXN, 0x031A, "NO_OPEN_TXN"),
    (codes::INTERNAL, 0x03FF, "INTERNAL"),
];

fn check(name: &str, table: &[(u16, u16, &str)]) -> Vec<u16> {
    let mut numbers = Vec::new();
    for (constant, spec, tag) in table {
        assert_eq!(
            *constant, *spec,
            "{name} {tag}: the code moved off the spec"
        );
        assert!(
            !numbers.contains(constant),
            "{name}: {tag} shares {constant:#06x} with another tag of its family"
        );
        numbers.push(*constant);
    }
    numbers
}

fn overlaps(a: &[u16], b: &[u16]) -> Vec<u16> {
    let mut shared: Vec<u16> = a.iter().copied().filter(|n| b.contains(n)).collect();
    shared.sort();
    shared
}

/// §12.19, §12.22, §12.23: every number as the spec lists it, and no number
/// in two tags of one family.
#[test]
fn every_number_is_the_specs() {
    check("control", CONTROL);
    check("write", WRITE);
    check("watch", WATCH);
    check("read", READ);
    check("codes", CODES);
    for (code, _, name) in CODES {
        assert_eq!(codes::name(*code), *name, "the registry names its codes");
    }
}

/// The only numbers two families share are §12.19's own: `request_id` is
/// one tag on every frame, and the handshake, session and ping tags were
/// numbered before the write tags existed. Everything else is disjoint —
/// one tag table an SDK can hold as one enum.
#[test]
fn families_are_disjoint_except_the_pinned_overlaps() {
    let control = check("control", CONTROL);
    let write = check("write", WRITE);
    let watch = check("watch", WATCH);
    let read = check("read", READ);
    let pinned: Vec<u16> = vec![0x0001, 0x0010, 0x0011, 0x0012, 0x0020, 0x0021, 0x0030];
    assert_eq!(overlaps(&control, &write), pinned);
    assert!(overlaps(&control, &watch).is_empty());
    assert!(overlaps(&control, &read).is_empty());
    assert!(overlaps(&write, &watch).is_empty());
    assert!(overlaps(&write, &read).is_empty());
    assert!(overlaps(&watch, &read).is_empty());
    // Below 0x0100 only; 0x0100 and up are the reserved pools of §12.23.
    let mut all: Vec<u16> = control
        .iter()
        .chain(&write)
        .chain(&watch)
        .chain(&read)
        .copied()
        .collect();
    all.sort();
    assert!(
        all.last().is_some_and(|n| *n < 0x0100),
        "0x0100+ is reserved"
    );
}

/// §12.19: the frame-type registry, and the numbers nobody uses.
#[test]
fn frame_types_are_the_registry() {
    let byte = |ft: FrameType| Frame::new(ft, Vec::new()).encode()[0];
    let table = [
        (FrameType::Hello, 0x01),
        (FrameType::Params, 0x02),
        (FrameType::Auth, 0x03),
        (FrameType::Ready, 0x05),
        (FrameType::Ping, 0x06),
        (FrameType::Pong, 0x07),
        (FrameType::Cancel, 0x08),
        (FrameType::Bye, 0x09),
        (FrameType::Error, 0x0A),
        (FrameType::Resume, 0x0B),
        (FrameType::WindowUpdate, 0x0C),
        // §12.25: STARTTLS takes the control block's last free type.
        (FrameType::StartTls, 0x0D),
        (FrameType::TxnBegin, 0x10),
        (FrameType::TxnCommit, 0x11),
        (FrameType::TxnRollback, 0x12),
        (FrameType::CreateNode, 0x20),
        (FrameType::DeleteNode, 0x21),
        (FrameType::Link, 0x22),
        (FrameType::Unlink, 0x23),
        (FrameType::AttrSet, 0x24),
        (FrameType::RowAppend, 0x25),
        (FrameType::CellsAppend, 0x26),
        (FrameType::Action, 0x27),
        (FrameType::Grant, 0x28),
        (FrameType::Revoke, 0x29),
        (FrameType::Snapshot, 0x30),
        (FrameType::NodeRead, 0x31),
        (FrameType::CursorOpen, 0x32),
        (FrameType::CursorFetch, 0x33),
        (FrameType::CursorClose, 0x34),
        (FrameType::Blockers, 0x35),
        (FrameType::History, 0x36),
        (FrameType::SchemaPlan, 0x37),
        (FrameType::SchemaTxn, 0x38),
        (FrameType::Ack, 0x40),
        (FrameType::DataArrow, 0x41),
        (FrameType::Event, 0x42),
        (FrameType::WatchSub, 0x50),
        (FrameType::WatchUnsub, 0x51),
    ];
    let mut seen = Vec::new();
    for (ft, spec) in table {
        let b = byte(ft);
        assert_eq!(b, spec, "{ft:?}");
        assert_eq!(FrameType::from_byte(b), Some(ft), "{ft:?} round-trips");
        assert!(!seen.contains(&b));
        seen.push(b);
    }
    // Reserved, unused: the AUTH continuation, §2's WATCH_EVENT (the event
    // reply is EVENT 0x42), and the rest of the blocks. (0x0D was here until
    // §12.25 gave it to STARTTLS.)
    for unused in [0x04u8, 0x0E, 0x52, 0x60, 0xA0, 0xFF] {
        assert_eq!(
            FrameType::from_byte(unused),
            None,
            "{unused:#04x} is not a frame type"
        );
    }
}

/// §12.22: the inline value codec's type bytes — the five carried, one
/// reserved, everything else refused.
#[test]
fn the_inline_value_codec_is_the_registry() {
    assert_eq!(
        (
            value::BOOL,
            value::I64,
            value::F64,
            value::STRING,
            value::ENUM
        ),
        (1, 2, 3, 5, 10)
    );
    assert_eq!(
        value::decode_inline(&[1, 1]).expect("bool"),
        Value::Bool(true)
    );
    assert_eq!(
        value::decode_inline(&[2, 7, 0, 0, 0, 0, 0, 0, 0]).expect("i64"),
        Value::I64(7)
    );
    assert_eq!(
        value::decode_inline(&[3, 0, 0, 0, 0, 0, 0, 0xF8, 0x3F]).expect("f64"),
        Value::F64(1.5)
    );
    assert_eq!(
        value::decode_inline(&[5, b'a', b'b']).expect("string"),
        Value::str("ab").expect("value")
    );
    assert_eq!(value::decode_inline(&[]), Err(value::ValueError::Empty));
    assert_eq!(
        value::decode_inline(&[10, 0]),
        Err(value::ValueError::Reserved(10))
    );
    assert_eq!(
        value::decode_inline(&[4]),
        Err(value::ValueError::UnknownType(4))
    );
    assert_eq!(
        value::decode_inline(&[2, 1, 2]),
        Err(value::ValueError::Short {
            ty: 2,
            expected: 8,
            got: 2
        })
    );
    assert_eq!(
        value::decode_inline(&[5, 0xFF]),
        Err(value::ValueError::NotUtf8)
    );
}

/// §9: the event kinds are wire bit positions; `timer` (bit 5) is reserved.
#[test]
fn event_kinds_and_capabilities_are_the_registry() {
    let kinds = [
        (EventKind::State, 0),
        (EventKind::Attr, 1),
        (EventKind::Struct, 2),
        (EventKind::Action, 3),
        (EventKind::Enabled, 4),
    ];
    for (kind, bit) in kinds {
        assert_eq!(kind as u8, bit, "{kind:?}");
    }
    let caps = Capabilities(
        Capabilities::ARROW
            | Capabilities::PROXY_V2
            | Capabilities::RESUME
            | Capabilities::WATCH
            | Capabilities::COMPRESSION_ZSTD
            | Capabilities::QUIC_RESERVED
            | Capabilities::PIPELINE
            | Capabilities::STARTTLS,
    );
    assert_eq!(caps.0, 0b1111_1111, "bits 0–7 in the registry's order");
    assert_eq!(
        Capabilities::QUIC_RESERVED,
        1 << 5,
        "reserved, never negotiated"
    );
}
