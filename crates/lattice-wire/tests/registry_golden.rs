//! The registries, pinned to the spec (SPEC-02 §2, §7, §12.19, §12.22,
//! §12.23): frame types, the five tag families, the error codes, the value
//! codec's type bytes, the event kinds and the capability bits. Every row
//! below is a literal from the spec — a number that moves here is a wire
//! change and needs a DEC. A new tag adds a row in this file and in §12.23.

use lattice_core::value::Value;
use lattice_wire::commands::codes;
use lattice_wire::commands::column_tags as column;
use lattice_wire::commands::link_tags as link;
use lattice_wire::commands::tags as write;
use lattice_wire::control::operator_tags as operator;
use lattice_wire::control::tags as control;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::Capabilities;
use lattice_wire::reads::arrow_tags as arrow;
use lattice_wire::reads::cursor_tags as cursor;
use lattice_wire::reads::node_tags as node;
use lattice_wire::reads::notice_tags as notice;
use lattice_wire::reads::read_tags as read;
use lattice_wire::reads::result_tags as result;
use lattice_wire::schema::{op_fields, op_kinds, schema_tags};
use lattice_wire::value;
use lattice_wire::watches::EventKind;
use lattice_wire::watches::event_tags as evref;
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
    (control::TARGET_REQUEST_ID, 0x0025, "target_request_id"),
    (control::POOLER_TOKEN, 0x0026, "pooler_token"),
    (control::NONCE, 0x0030, "nonce"),
    (control::AUTH_METHOD, 0x0080, "auth_method"),
    (control::AUTH_STEP, 0x0081, "auth_step"),
    (control::AUTH_DATA, 0x0082, "auth_data"),
    (control::NODE, 0x0090, "reply: node"),
    (control::EDGE_ID, 0x0091, "reply: edge_id"),
    (control::FIRST_LSN, 0x0092, "reply: first_lsn"),
    (control::LAST_LSN, 0x0093, "reply: last_lsn"),
    (control::STATE, 0x0094, "reply: state"),
    // §12.55, DEC-45: the replies' additive fields.
    (control::FIRST_K, 0x0095, "reply: first_k"),
    (control::COUNT, 0x0096, "reply: count"),
    (control::FROM, 0x0097, "reply: from"),
    (control::SPAWNED, 0x0098, "reply: spawned"),
    (control::CANCELLED, 0x0099, "reply: cancelled"),
    (control::REASON, 0x009B, "reply: cancelled — reason"),
];

/// §12.54, DEC-44: the operator block.
const OPERATOR: &[(u16, u16, &str)] = &[
    (operator::TO_US, 0x0190, "to_us"),
    (operator::KEY, 0x0191, "key"),
    (operator::SERVER_VERSION, 0x0192, "server_version"),
    (operator::DATABASE_ID, 0x0193, "database_id"),
    (operator::GENERATION, 0x0194, "generation"),
    (operator::SNAPSHOT_ID, 0x0195, "snapshot_id"),
    (operator::SCHEMA_EPOCH, 0x0196, "schema_epoch"),
    (operator::LAST_LSN, 0x0197, "last_lsn"),
    (operator::LOGICAL_US, 0x0198, "logical_us"),
    (
        operator::JOURNAL_BYTES_SINCE_CHECKPOINT,
        0x0199,
        "journal_bytes_since_checkpoint",
    ),
    (operator::AUTO_CHECKPOINTS, 0x019A, "auto_checkpoints"),
    (operator::CHECKPOINT_FAILURES, 0x019B, "checkpoint_failures"),
    (operator::CURSORS_OPEN, 0x019C, "cursors_open"),
    (operator::INDEX_HITS, 0x019D, "index_hits"),
    (operator::INDEX_SCANS, 0x019E, "index_scans"),
    (operator::TXN, 0x019F, "txn"),
    (operator::PARTS, 0x01A0, "parts"),
    (operator::CELLS, 0x01A1, "cells"),
    (operator::CREATED_LSN, 0x01A2, "created_lsn"),
    (operator::FIRED, 0x01A3, "fired"),
    (operator::NODE, 0x01A4, "fired: node"),
    (operator::TRANSITION, 0x01A5, "fired: transition"),
    (operator::VIEWS, 0x01A6, "views"),
    (operator::REBUILDS, 0x01A7, "rebuilds"),
    (operator::DATABASES, 0x01A8, "databases"),
    (operator::LISTED_KEY, 0x01A9, "databases: key"),
    (
        operator::LISTED_DATABASE_ID,
        0x01AA,
        "databases: database_id",
    ),
    (operator::PATH, 0x01AB, "path"),
    (operator::PRESENT, 0x01AC, "present"),
    (operator::JOURNAL_OFFSET, 0x01AD, "journal_offset"),
    (operator::DROPPED, 0x01AE, "dropped"),
];

const WRITE: &[(u16, u16, &str)] = &[
    (write::REQUEST_ID, 0x0001, "request_id"),
    (write::GRAPH, 0x0010, "graph"),
    (write::TYPE_KEY, 0x0011, "type_key"),
    (write::PARENT, 0x0012, "parent"),
    (write::INITIAL_ATTRS, 0x0013, "initial_attrs"),
    (column::TABLE_SET, 0x0014, "table_set"),
    (column::ROWS, 0x0015, "rows"),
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
    (column::K_SKIP, 0x0043, "k_skip"),
    (column::ROW_CELLS, 0x0044, "row: cells"),
    (column::CELLS, 0x0045, "cells"),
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

/// §12.32 (T-406): the read plane's requests and inline replies.
const READ: &[(u16, u16, &str)] = &[
    (read::AT_EPOCH, 0x0060, "at_epoch"),
    (read::CURSOR_ID, 0x0061, "cursor_id"),
    (read::GRAPH, 0x0062, "graph"),
    (read::SUBTREE, 0x0063, "subtree"),
    (read::NODE, 0x0064, "node"),
    (read::ATTR, 0x0065, "attr"),
    (read::KEY_TYPE, 0x0066, "key_type"),
    (read::ATTRS, 0x0067, "attrs"),
    (read::INDEX, 0x0068, "index"),
    (read::STATE, 0x0069, "state"),
    (read::TYPE_KEY, 0x006A, "type_key"),
    (read::SET_KEY, 0x006B, "set_key"),
    (read::SCOPE, 0x006C, "scope"),
    (read::ORDER, 0x006D, "order (reserved)"),
    (read::K_FROM, 0x006E, "k_from"),
    (read::K_TO, 0x006F, "k_to"),
];

/// §12.32: what a cursor adds — its kernel, its window, its budget, its
/// value ranges.
const CURSOR: &[(u16, u16, &str)] = &[
    (cursor::WINDOW_ROWS, 0x0140, "window_rows"),
    (cursor::WINDOW_BYTES, 0x0141, "window_bytes"),
    (cursor::BUDGET_ROWS, 0x0142, "budget_rows"),
    (cursor::BUDGET_BYTES, 0x0143, "budget_bytes"),
    (cursor::KERNEL, 0x0144, "kernel"),
    (cursor::KERNEL_K, 0x0145, "kernel_k"),
    (cursor::KERNEL_DIRECTION, 0x0146, "kernel_direction"),
    (cursor::KERNEL_FN, 0x0147, "kernel_fn"),
    (cursor::VALUE_FROM, 0x0148, "value_from"),
    (cursor::VALUE_TO, 0x0149, "value_to"),
    (cursor::VALUE_RANGES, 0x014A, "value_ranges"),
];

/// §12.32: BLOCKERS and HISTORY.
const RESULT: &[(u16, u16, &str)] = &[
    (result::RANGE_FROM, 0x0150, "range_from"),
    (result::RANGE_TO, 0x0151, "range_to"),
    (result::ENTRY, 0x0152, "entry"),
    (result::KIND, 0x0153, "kind"),
    (result::TRANSITION, 0x0154, "transition"),
    (result::DETAIL, 0x0155, "detail"),
    (result::LSN, 0x0156, "lsn"),
    (result::AUTHOR, 0x0157, "author"),
];

/// §12.32: NODE_READ's reply.
const NODE: &[(u16, u16, &str)] = &[
    (node::SCALARS, 0x00B0, "node: scalars"),
    (node::VECTORS, 0x00B1, "node: vectors"),
    (node::VALUE, 0x00B4, "node: value"),
    (node::COUNT, 0x00B5, "node: count"),
    (node::FIRST_K, 0x00B6, "node: first_k"),
    (node::LAST_K, 0x00B7, "node: last_k"),
    (node::HEAD, 0x00B8, "node: head"),
    (node::TAIL, 0x00B9, "node: tail"),
    (node::K, 0x00BA, "node: k"),
    (node::PARENT, 0x00BB, "node: parent"),
    // §12.55, DEC-45: the node's row epoch.
    (node::EPOCH, 0x00BC, "node: epoch"),
];

/// §12.32: a DATA_ARROW frame's header.
const ARROW: &[(u16, u16, &str)] = &[
    (arrow::EPOCH, 0x0110, "arrow: epoch"),
    (arrow::REMAINING, 0x0111, "arrow: remaining"),
    (arrow::MORE, 0x0112, "arrow: more"),
    (arrow::SCHEMA_EPOCH, 0x0113, "arrow: schema_epoch"),
];

/// §12.32: the data plane's notices.
const NOTICE: &[(u16, u16, &str)] = &[
    (notice::NOTICE, 0x0170, "notice: what"),
    (notice::WATCH_ID, 0x0171, "notice: watch_id"),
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
    (codes::WRONG_PLANE, 0x031B, "WRONG_PLANE"),
    (codes::IN_USE, 0x031C, "IN_USE"),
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
    check("cursor", CURSOR);
    check("result", RESULT);
    check("node", NODE);
    check("arrow", ARROW);
    check("notice", NOTICE);
    check("operator", OPERATOR);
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
    let node = check("node", NODE);
    let pinned: Vec<u16> = vec![0x0001, 0x0010, 0x0011, 0x0012, 0x0020, 0x0021, 0x0030];
    assert_eq!(overlaps(&control, &write), pinned);
    assert!(overlaps(&control, &watch).is_empty());
    assert!(overlaps(&control, &read).is_empty());
    assert!(overlaps(&write, &watch).is_empty());
    assert!(overlaps(&write, &read).is_empty());
    assert!(overlaps(&watch, &read).is_empty());
    for other in [&control, &write, &watch, &read] {
        assert!(
            overlaps(&node, other).is_empty(),
            "NODE_READ's tags stand alone"
        );
    }
    // Below 0x0100 only; 0x0100 and up are the reserved pools of §12.23.
    let mut all: Vec<u16> = control
        .iter()
        .chain(&write)
        .chain(&watch)
        .chain(&read)
        .chain(&node)
        .copied()
        .collect();
    all.sort();
    assert!(
        all.last().is_some_and(|n| *n < 0x0100),
        "0x0100+ is reserved"
    );
}

/// §12.34: the references an EVENT frame carries — the pool §12.23 held
/// "never handed out without a DEC".
const EVENT_REFS: &[(u16, u16, &str)] = &[
    (evref::FROM, 0x0180, "event: from"),
    (evref::TO, 0x0181, "event: to"),
    (evref::BY_SUBJECT, 0x0182, "event: by_subject"),
    (evref::ACTOR_CLASS, 0x0183, "event: actor_class"),
    (evref::CAUSE, 0x0184, "event: cause"),
    (evref::ATTR, 0x0185, "event: attr"),
    (evref::TYPE, 0x0186, "event: type"),
    (evref::PARENT, 0x0187, "event: parent"),
    (evref::WHAT, 0x0188, "event: what"),
    (evref::OTHER, 0x0189, "event: other"),
    (evref::MISSING, 0x018A, "event: missing"),
    (evref::ON_DEADLINE, 0x018B, "event: on_deadline"),
    (evref::CANCEL_SIBLINGS, 0x018C, "event: cancel_siblings"),
    (evref::ARMED, 0x018D, "event: armed"),
];

/// §12.33: the schema plane's envelope.
const SCHEMA: &[(u16, u16, &str)] = &[
    (schema_tags::OPS, 0x0120, "ops"),
    (schema_tags::KIND, 0x0121, "kind"),
    (schema_tags::RESULTS, 0x0122, "results"),
    (schema_tags::SCHEMA_EPOCH, 0x0123, "schema_epoch"),
    (schema_tags::OP_INDEX, 0x0124, "op_index"),
    (schema_tags::ACCEPTED, 0x0125, "accepted"),
    (schema_tags::ERROR, 0x0126, "error"),
    (schema_tags::RULE, 0x0127, "rule"),
    (schema_tags::PATH, 0x0128, "path"),
];

/// §12.33: the op kinds, in SPEC-01 §16's registry order.
const OP_KINDS: &[(u16, u16, &str)] = &[
    (op_kinds::CREATE_GRAPH, 0, "create_graph"),
    (op_kinds::DROP_GRAPH, 1, "drop_graph"),
    (op_kinds::CREATE_ENUM, 2, "create_enum"),
    (op_kinds::ADD_ENUM_VALUE, 3, "add_enum_value"),
    (op_kinds::DEPRECATE_ENUM_VALUE, 4, "deprecate_enum_value"),
    (op_kinds::REMOVE_ENUM_VALUE, 5, "remove_enum_value"),
    (op_kinds::CREATE_RECORD, 6, "create_record"),
    (op_kinds::ADD_RECORD_FIELD, 7, "add_record_field"),
    (op_kinds::REMOVE_RECORD_FIELD, 8, "remove_record_field"),
    (op_kinds::CREATE_KEY_TYPE, 9, "create_key_type"),
    (op_kinds::CREATE_ATTRIBUTE, 10, "create_attribute"),
    (op_kinds::ALTER_ATTRIBUTE_CODEC, 11, "alter_attribute_codec"),
    (op_kinds::CREATE_ATTRIBUTE_SET, 12, "create_attribute_set"),
    (op_kinds::CREATE_STATE_MODEL, 13, "create_state_model"),
    (op_kinds::ADD_STATE, 14, "add_state"),
    (op_kinds::ADD_TRANSITION, 15, "add_transition"),
    (
        op_kinds::ALTER_TRANSITION_TIMING,
        16,
        "alter_transition_timing",
    ),
    (op_kinds::DEPRECATE_STATE, 17, "deprecate_state"),
    (op_kinds::REMOVE_STATE, 18, "remove_state"),
    (op_kinds::CREATE_NODE_TYPE, 19, "create_node_type"),
    (op_kinds::DEPRECATE_NODE_TYPE, 20, "deprecate_node_type"),
    (op_kinds::CREATE_INDEX, 21, "create_index"),
    (op_kinds::DROP_INDEX, 22, "drop_index"),
    (op_kinds::CREATE_RULE, 23, "create_rule"),
    (op_kinds::REMOVE_RULE, 24, "remove_rule"),
    (op_kinds::CREATE_ROLE, 25, "create_role"),
    (op_kinds::GRANT, 26, "grant"),
    (op_kinds::REVOKE, 27, "revoke"),
    (op_kinds::DEPRECATE_ATTRIBUTE, 28, "deprecate_attribute"),
    (op_kinds::REMOVE_ATTRIBUTE, 29, "remove_attribute"),
    (op_kinds::ALTER_NODE_TYPE, 30, "alter_node_type"),
];

/// §12.33: an op's fields — one meaning a number, whatever op it sits on.
const OP_FIELDS: &[(u16, u16, &str)] = &[
    (op_fields::KEY, 0x0200, "key"),
    (op_fields::DISPLAY_NAME, 0x0201, "display_name"),
    (op_fields::CREATED_AT_US, 0x0202, "created_at_us"),
    (op_fields::VALUES, 0x0203, "values"),
    (op_fields::ENUM_KEY, 0x0204, "enum_key"),
    (op_fields::VALUE_KEY, 0x0205, "value_key"),
    (op_fields::FIELDS, 0x0206, "fields"),
    (op_fields::NAME, 0x0207, "name"),
    (op_fields::TYPE, 0x0208, "type"),
    (op_fields::RECORD_KEY, 0x0209, "record_key"),
    (op_fields::FIELD, 0x020A, "field"),
    (op_fields::DENSITY, 0x020B, "density"),
    (op_fields::AXIS, 0x020C, "axis"),
    (op_fields::REQUIRED, 0x020D, "required"),
    (op_fields::DEFAULT, 0x020E, "default"),
    (op_fields::CODEC, 0x020F, "codec"),
    (op_fields::MONOTONICITY, 0x0210, "monotonicity"),
    (op_fields::WRITE_SCOPE, 0x0211, "write_scope"),
    (op_fields::SET_KIND, 0x0212, "set_kind"),
    (op_fields::MEMBERS, 0x0213, "members"),
    (op_fields::CLASS, 0x0214, "class"),
    (op_fields::INITIAL, 0x0215, "initial"),
    (op_fields::STATES, 0x0216, "states"),
    (op_fields::STATE_KEY, 0x0217, "state_key"),
    (op_fields::STATE, 0x0218, "state"),
    (op_fields::SUCCESS_TERMINAL, 0x0219, "success_terminal"),
    (op_fields::FAILURE_TERMINAL, 0x021A, "failure_terminal"),
    (op_fields::MODEL_KEY, 0x021B, "model_key"),
    (op_fields::FROM, 0x021C, "from"),
    (op_fields::TO, 0x021D, "to"),
    (op_fields::REQUIREMENTS, 0x021E, "requirements"),
    (op_fields::ACTORS, 0x021F, "actors"),
    (op_fields::PAYLOAD_TYPE, 0x0220, "payload_type"),
    (op_fields::TIMING, 0x0221, "timing"),
    (op_fields::EFFECTS, 0x0222, "effects"),
    (op_fields::TRANSITION_KEY, 0x0223, "transition_key"),
    (op_fields::LAG_MS, 0x0224, "lag_ms"),
    (op_fields::DEADLINE_MS, 0x0225, "deadline_ms"),
    (op_fields::ON_DEADLINE, 0x0226, "on_deadline"),
    (op_fields::EFFECT, 0x0227, "effect"),
    (op_fields::INSTANCE_OF, 0x0228, "instance_of"),
    (op_fields::TYPE_KEY, 0x0229, "type_key"),
    (op_fields::PARENT_TYPE, 0x022A, "parent_type"),
    (op_fields::STATE_MODEL, 0x022B, "state_model"),
    (op_fields::KEY_TYPE, 0x022C, "key_type"),
    (op_fields::ATTRIBUTE_SETS, 0x022D, "attribute_sets"),
    (op_fields::STATE_LOCKS, 0x022E, "state_locks"),
    (op_fields::WRITABLE_SETS, 0x022F, "writable_sets"),
    (op_fields::LOCK_STATE, 0x0230, "lock_state"),
    (op_fields::INDEX_KIND, 0x0231, "index_kind"),
    (op_fields::ON, 0x0232, "on"),
    (op_fields::FORM, 0x0233, "form"),
    (op_fields::ATTR, 0x0234, "attr"),
    (op_fields::OP, 0x0235, "op"),
    (op_fields::VALUE, 0x0236, "value"),
    (op_fields::K, 0x0237, "k"),
    (op_fields::MIN, 0x0238, "min"),
    (op_fields::AGE_US, 0x0239, "age_us"),
    (op_fields::SUCCESS, 0x023A, "success"),
    (op_fields::EXPECT_ALL, 0x023B, "expect_all"),
    (op_fields::SET, 0x023C, "set"),
    (op_fields::TEXT, 0x023D, "text"),
    (op_fields::ROLE, 0x023E, "role"),
    (op_fields::SUBJECT, 0x023F, "subject"),
    (op_fields::TARGET, 0x0240, "target"),
    (op_fields::ADD_SETS, 0x0241, "add_sets"),
    (op_fields::REMOVE_SETS, 0x0242, "remove_sets"),
    (op_fields::SCOPES, 0x0243, "scopes"),
    (op_fields::STATE_NAME, 0x0244, "state_name"),
];

/// §12.33: `LINK`'s GUARD parameters, beside `aux`.
const LINK: &[(u16, u16, &str)] = &[
    (link::GUARD_SIGMA, 0x0035, "link: guard_sigma"),
    (link::GUARD_TAU, 0x0036, "link: guard_tau"),
    (link::GUARD_LAG_MS, 0x0037, "link: guard_lag_ms"),
    (link::GUARD_PREDICATE, 0x0038, "link: guard_predicate"),
];

/// §12.34: the event references — contiguous in their pool, clear of every
/// other family, and written only where carried: 13 tags for 13 references,
/// and `0x0078` still nothing.
#[test]
fn the_event_references_are_the_registry() {
    let refs = check("event reference", EVENT_REFS);
    let mut numbers = refs.to_vec();
    numbers.sort();
    assert_eq!(numbers, (0x0180..=0x018D).collect::<Vec<u16>>());
    for (name, table) in [
        ("control", CONTROL),
        ("write", WRITE),
        ("watch", WATCH),
        ("read", READ),
        ("cursor", CURSOR),
        ("result", RESULT),
        ("node", NODE),
        ("arrow", ARROW),
        ("notice", NOTICE),
        ("schema", SCHEMA),
        ("op field", OP_FIELDS),
        ("link", LINK),
    ] {
        assert!(
            overlaps(&refs, &check(name, table)).is_empty(),
            "an event reference shares a number with the {name} family"
        );
    }
    let mut written = lattice_wire::tlv::TlvMap::new();
    lattice_wire::watches::put_references(
        &mut written,
        &lattice_tx::References {
            from: Some(lattice_schema::key::Key::parse("open").expect("a key")),
            to: Some(lattice_schema::key::Key::parse("done").expect("a key")),
            subject: Some("alice".into()),
            actor: Some(lattice_schema::entities::ActorClass::Guard),
            cause: Some(lattice_tx::Cause::Guard),
            attr: Some(lattice_schema::key::Key::parse("title").expect("a key")),
            node_type: Some(lattice_schema::key::Key::parse("task").expect("a key")),
            parent: Some(lattice_core::ids::NodeId(1)),
            what: Some(lattice_tx::StructKind::EdgeLinked),
            other: Some(lattice_core::ids::NodeId(2)),
            missing: vec![lattice_schema::key::Key::parse("has_title").expect("a key")],
            on_deadline: Some(lattice_schema::key::Key::parse("expire").expect("a key")),
            cancelled: vec![lattice_core::ids::NodeId(3)],
            armed: Some(lattice_schema::key::Key::parse("linger").expect("a key")),
        },
    );
    let mut keys = written.keys();
    keys.sort();
    assert_eq!(keys, numbers, "every reference, under its own number");
    assert!(
        written.get(0x0078).is_none(),
        "the reserved tag is never written"
    );
    let read = lattice_wire::watches::references_of(&written).expect("round trips");
    assert_eq!(read.from.as_deref(), Some("open"));
    assert_eq!(read.actor_class.as_deref(), Some("guard"));
    assert_eq!(read.what.as_deref(), Some("edge_linked"));
    assert_eq!(read.cancel_siblings, vec![3]);
    assert_eq!(read.armed.as_deref(), Some("linger"));
}

/// §12.23's pools above 0x0100: each family inside the pool §12.32 gives
/// it, and no two families in one pool.
#[test]
fn the_pools_above_zero_are_where_the_spec_puts_them() {
    let in_pool = |name: &str, numbers: &[u16], (low, high): (u16, u16)| {
        for n in numbers {
            assert!(
                (low..=high).contains(n),
                "{name}: {n:#06x} is outside {low:#06x}–{high:#06x}"
            );
        }
    };
    let arrow = check("arrow", ARROW);
    let cursor = check("cursor", CURSOR);
    let result = check("result", RESULT);
    let notice = check("notice", NOTICE);
    in_pool("arrow", &arrow, (0x0110, 0x011F));
    in_pool("cursor", &cursor, (0x0140, 0x014F));
    in_pool("result", &result, (0x0150, 0x015F));
    in_pool("notice", &notice, (0x0170, 0x017F));
    assert!(overlaps(&arrow, &cursor).is_empty());
    assert!(overlaps(&arrow, &result).is_empty());
    assert!(overlaps(&cursor, &result).is_empty());
    assert!(overlaps(&notice, &result).is_empty());
    // The notice kinds are two.
    assert_eq!((notice::WATCH_PAUSED, notice::WATCH_RESUMED), (1, 2));

    // §12.54, DEC-44: the operator block is one contiguous run, and shares
    // no number with any other family.
    let operator = check("operator", OPERATOR);
    in_pool("operator", &operator, (0x0190, 0x01AE));
    for other in [&arrow, &cursor, &result, &notice] {
        assert!(
            overlaps(&operator, other).is_empty(),
            "the operator block stands alone ({other:#06x?})"
        );
    }
}

/// §12.33: the schema plane's numbers, the op kinds in registry order, and
/// every op field with the one name its number means.
#[test]
fn the_schema_plane_is_the_registry() {
    let schema = check("schema", SCHEMA);
    let fields = check("op field", OP_FIELDS);
    let link = check("link", LINK);
    assert!(overlaps(&schema, &fields).is_empty());
    assert!(overlaps(&schema, &link).is_empty());
    assert!(overlaps(&fields, &link).is_empty());
    // Fields sit in their own pool, one meaning a number, contiguous.
    let mut numbers: Vec<u16> = fields.to_vec();
    numbers.sort();
    assert_eq!(numbers, (0x0200..=0x0244).collect::<Vec<u16>>());
    for n in &fields {
        assert!(
            (0x0200..=0x02FF).contains(n),
            "{n:#06x} is outside the pool"
        );
    }
    // Kinds are 0..30, in the order SPEC-01 §16 lists them, each named.
    let kinds: Vec<u16> = OP_KINDS.iter().map(|(k, _, _)| *k).collect();
    assert_eq!(kinds, (0..op_kinds::COUNT).collect::<Vec<u16>>());
    for (k, _, name) in OP_KINDS {
        assert_eq!(op_kinds::name(*k), Some(*name), "kind {k}");
    }
    assert_eq!(op_kinds::names().len(), usize::from(op_kinds::COUNT));
    assert!(link.iter().all(|n| (0x0035..=0x0038).contains(n)));
    // `LINK`'s parameters sit beside `aux`, clear of the write tags.
    let write = check("write", WRITE);
    assert!(overlaps(&write, &link).is_empty());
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
        (FrameType::Notice, 0x0E),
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
        (FrameType::SchemaRead, 0x39),
        (FrameType::Ack, 0x40),
        (FrameType::DataArrow, 0x41),
        (FrameType::Event, 0x42),
        (FrameType::WatchSub, 0x50),
        (FrameType::WatchUnsub, 0x51),
        // §12.54, DEC-44: the operator block.
        (FrameType::Status, 0x60),
        (FrameType::Checkpoint, 0x61),
        (FrameType::AdvanceTime, 0x62),
        (FrameType::Reindex, 0x63),
        (FrameType::DatabaseList, 0x64),
        (FrameType::DatabaseStatus, 0x65),
        (FrameType::DatabaseCreate, 0x66),
        (FrameType::DatabaseDrop, 0x67),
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
    // reply is EVENT 0x42), the operator block's own reserve (DEC-44), and
    // the rest of the blocks. (0x0D went to STARTTLS by §12.25, 0x0E to
    // NOTICE by §12.32 and 0x60–0x67 to the operator block by DEC-44.)
    for unused in [0x04u8, 0x0F, 0x52, 0x68, 0x6F, 0x70, 0xA0, 0xFF] {
        assert_eq!(
            FrameType::from_byte(unused),
            None,
            "{unused:#04x} is not a frame type"
        );
    }
}

/// §12.22, §12.32: the inline value codec's type bytes — the eleven
/// carried, everything else refused.
#[test]
fn the_inline_value_codec_is_the_registry() {
    use lattice_core::value::{Decimal, RecordValue};
    assert_eq!(
        (
            value::BOOL,
            value::I64,
            value::F64,
            value::DECIMAL,
            value::STRING,
            value::TIMESTAMP,
            value::DURATION,
            value::BYTES,
            value::NODE_REF,
            value::ENUM,
            value::RECORD,
        ),
        (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11)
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
        value::decode_inline(&[10, 0]).expect("the enum's index"),
        Value::Enum(0),
        "the enum byte carries the dictionary index"
    );
    assert_eq!(value::decode_inline(&[]), Err(value::ValueError::Empty));
    assert_eq!(
        value::decode_inline(&[12]),
        Err(value::ValueError::UnknownType(12)),
        "nothing is reserved any more: 1..11 are the codec"
    );
    assert_eq!(
        value::decode_inline(&[4]),
        Err(value::ValueError::Short {
            ty: 4,
            expected: 18,
            got: 0
        }),
        "a decimal is carried since §12.32"
    );
    assert_eq!(
        value::decode_inline(&[5, 0xFF]),
        Err(value::ValueError::NotUtf8)
    );
    // Every kind crosses: the codec is one, for writes, reads and filters.
    let record = Value::Record(RecordValue::from_pairs(&[(0, Value::I64(1))]).expect("record"));
    for value_ in [
        Value::Decimal(Decimal::new(-25, 8, 2).expect("decimal")),
        Value::str("text").expect("string"),
        Value::Timestamp(5),
        Value::Duration(6),
        Value::bytes(vec![1, 2]).expect("bytes"),
        Value::NodeRef(lattice_core::ids::NodeId(9)),
        Value::Enum(4),
        record,
    ] {
        assert_eq!(
            value::decode_inline(&value::inline(&value_)),
            Ok(value_.clone()),
            "{value_:?}"
        );
    }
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
