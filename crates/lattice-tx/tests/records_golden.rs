//! T-313 — the durable record layouts (SPEC-03 §6 payloads) as golden bytes.
//!
//! The journal is the authority and its payload layout is a format contract:
//! once a record is on disk, every later version must decode it. These tests
//! pin each layout byte-for-byte and prove the decoder refuses anything that
//! is not exactly one well-formed record.

use lattice_core::value::{Decimal, RecordValue, Value};
use lattice_engine::algebra::GuardParams;
use lattice_schema::entities::{ActorClass, Grant, GrantTarget};
use lattice_schema::key::Key;
use lattice_schema::opslog;
use lattice_schema::txn::SchemaOp;
use lattice_storage::journal::RecordKind;
use lattice_tx::records::{Author, Row};
use lattice_tx::{Record, RecordData, RecordError};

fn key(s: &str) -> Key {
    Key::parse(s).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A `u64` as the layouts write it: little-endian.
fn le64(v: u64) -> String {
    hex(&v.to_le_bytes())
}

/// The bytes of a hex string.
fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let high = (pair[0] as char).to_digit(16).expect("hex digit");
            let low = (pair[1] as char).to_digit(16).expect("hex digit");
            (high * 16 + low) as u8
        })
        .collect()
}

fn golden(rec: Record, kind: RecordKind, want: &str) {
    assert_eq!(rec.kind(), kind);
    let bytes = rec.encode();
    assert_eq!(hex(&bytes), want, "layout of {kind:?}");
    let back = Record::decode(kind, &bytes).expect("golden bytes decode");
    assert_eq!(back, rec, "decode(encode(x)) == x");
}

#[test]
fn vertex_layout() {
    golden(
        Record::new(RecordData::AddVertex {
            node: 5,
            parent: None,
            graph: 1,
            node_type: key("task"),
            authored: Author::User,
        }),
        RecordKind::AddVertex,
        // node | NO_PARENT | graph | "task" | user
        "05000000ffffffff010004007461736b00",
    );
    golden(
        Record::new(RecordData::AddVertex {
            node: 6,
            parent: Some(5),
            graph: 1,
            node_type: key("task"),
            authored: Author::Engine,
        }),
        RecordKind::AddVertex,
        "0600000005000000010004007461736b01",
    );
    golden(
        Record::new(RecordData::DelVertex { node: 0x1122_3344 }),
        RecordKind::DelVertex,
        "44332211",
    );
}

#[test]
fn edge_layout() {
    golden(
        Record::new(RecordData::AddEdge {
            edge: 9,
            src: 1,
            dst: 2,
            kind: 4,
            aux: 3,
            guard: None,
        }),
        RecordKind::AddEdge,
        // edge | src | dst | kind | aux | no guard
        "09000000000000000100000002000000040300000000",
    );
    golden(
        Record::new(RecordData::AddEdge {
            edge: 9,
            src: 1,
            dst: 2,
            kind: 4,
            aux: 0,
            guard: Some(GuardParams::new(key("open"), key("auto_done"))),
        }),
        RecordKind::AddEdge,
        // … | guard | "open" | "auto_done" | flags (no lag, no predicate)
        "0900000000000000010000000200000004000000000104006f70656e09006175746f5f646f6e6500",
    );
    // DEC-13: the flags byte names what follows — bit 0 a lag (u64 ms), bit 1
    // a predicate key.
    let prefix = "0900000000000000010000000200000004000000000104006f70656e09006175746f5f646f6e65";
    let mut lagged = GuardParams::new(key("open"), key("auto_done"));
    lagged.lag_ms = Some(259_200_000);
    golden(
        Record::new(RecordData::AddEdge {
            edge: 9,
            src: 1,
            dst: 2,
            kind: 4,
            aux: 0,
            guard: Some(lagged),
        }),
        RecordKind::AddEdge,
        // … | flags 01 | lag 259 200 000 ms = three days
        &format!("{prefix}01{}", le64(259_200_000)),
    );
    let mut full = GuardParams::new(key("open"), key("auto_done"));
    full.lag_ms = Some(1_000);
    full.predicate = Some(key("has_title"));
    let with_rule = Record::new(RecordData::AddEdge {
        edge: 9,
        src: 1,
        dst: 2,
        kind: 4,
        aux: 0,
        guard: Some(full),
    });
    // … | flags 11 | lag 1000 | "has_title"
    let full_hex = format!("{prefix}03{}09006861735f7469746c65", le64(1_000));
    assert_eq!(hex(&with_rule.encode()), full_hex);
    assert_eq!(
        Record::decode(RecordKind::AddEdge, &with_rule.encode()).expect("round trip"),
        with_rule
    );
    // A record written before the flags byte existed ends after `tau`: it
    // decodes as no lag, no predicate.
    let decoded =
        Record::decode(RecordKind::AddEdge, &unhex(prefix)).expect("the T-313 layout decodes");
    assert_eq!(
        decoded.data,
        RecordData::AddEdge {
            edge: 9,
            src: 1,
            dst: 2,
            kind: 4,
            aux: 0,
            guard: Some(GuardParams::new(key("open"), key("auto_done"))),
        }
    );
    // An unknown flag bit is refused, never ignored.
    let mut bad_flag = with_rule.encode();
    let at = bad_flag.len() - 20;
    bad_flag[at] = 0b111;
    assert_eq!(
        Record::decode(RecordKind::AddEdge, &bad_flag),
        Err(RecordError::BadTag {
            field: "guard flags",
            tag: 0b111
        })
    );
    // A flags byte that names a field the payload does not carry is truncated.
    let mut truncated = with_rule.encode();
    truncated.truncate(truncated.len() - 20);
    truncated.extend_from_slice(&[0b01]);
    assert!(matches!(
        Record::decode(RecordKind::AddEdge, &truncated),
        Err(RecordError::Truncated { .. })
    ));
}

#[test]
fn attribute_layout() {
    golden(
        Record::new(RecordData::SetAttr {
            node: 3,
            attr: key("amount"),
            value: Value::I64(25),
        }),
        RecordKind::SetAttr,
        // node | "amount" | value: len 9, tag I64, 25
        "030000000600616d6f756e7409000000021900000000000000",
    );
    golden(
        Record::new(RecordData::AppendCells {
            node: 3,
            attr: key("log"),
            cells: vec![(0, Value::I64(1)), (2, Value::I64(2))],
        }),
        RecordKind::AppendCells,
        // node | "log" | 2 cells | (k=0, I64 1) | (k=2, I64 2)
        "0300000003006c6f6702000000000000000000000009000000020100000000000000020000000000000009000000020200000000000000",
    );
    golden(
        Record::new(RecordData::RowAppend {
            node: 1,
            set: key("t"),
            rows: vec![
                Row {
                    k_skip: 0,
                    cells: vec![(key("a"), Value::I64(1))],
                },
                Row {
                    k_skip: 2,
                    cells: Vec::new(),
                },
            ],
        }),
        RecordKind::RowAppendBatch,
        // node | "t" | 2 rows | (skip 0, 1 cell: "a" I64 1) | (skip 2, no cells)
        "01000000010074020000000000000001000000010061090000000201000000000000000200000000000000",
    );
}

#[test]
fn action_layout() {
    golden(
        Record::new(RecordData::Action {
            node: 4,
            transition: key("start"),
            actor: ActorClass::Human,
            subject: "alice".into(),
            payload: None,
            from: key("open"),
            to: key("running"),
            armed: None,
        }),
        RecordKind::Action,
        // node | "start" | human | "alice" | no payload | "open" | "running"
        "04000000050073746172740005000000616c6963650004006f70656e070072756e6e696e67",
    );
    golden(
        Record::new(RecordData::Action {
            node: 4,
            transition: key("start"),
            actor: ActorClass::Timer,
            subject: "timer".into(),
            payload: Some(Value::str("go").unwrap()),
            from: key("open"),
            to: key("running"),
            // A timer's record written before §9.15: no armed transition.
            armed: None,
        }),
        RecordKind::Action,
        // … | timer(3) | "timer" | payload: len 7 = tag Str, len 2, "go" | …
        "0400000005007374617274030500000074696d657201070000000502000000676f04006f70656e070072756e6e696e67",
    );
    golden(
        Record::new(RecordData::Action {
            node: 4,
            transition: key("expire"),
            actor: ActorClass::Timer,
            subject: "timer".into(),
            payload: None,
            from: key("pending"),
            to: key("expired"),
            armed: Some(key("approve")),
        }),
        RecordKind::Action,
        // … | "pending" | "expired" | armed: tag 1, then the key `approve` —
        // its u16 length (7) and its seven bytes (SPEC-03 §9.15)
        "040000000600657870697265030500000074696d657200070070656e64696e67070065787069726564010700617070726f7665",
    );
}

/// SPEC-03 §9.15: the armed transition is a tagged tail — a record written
/// before it ends at `to` and decodes with none; an unknown tail tag, or an
/// armed transition on anything but the timer's record, is refused by name.
#[test]
fn the_armed_transition_is_a_tagged_tail() {
    let old = Record::new(RecordData::Action {
        node: 4,
        transition: key("expire"),
        actor: ActorClass::Timer,
        subject: "timer".into(),
        payload: None,
        from: key("pending"),
        to: key("expired"),
        armed: None,
    })
    .encode();
    let new = Record::new(RecordData::Action {
        node: 4,
        transition: key("expire"),
        actor: ActorClass::Timer,
        subject: "timer".into(),
        payload: None,
        from: key("pending"),
        to: key("expired"),
        armed: Some(key("approve")),
    })
    .encode();
    // The new record is the old one and ten bytes more: a tag, a u16
    // length, seven letters. Nothing else moved.
    assert_eq!(&new[..old.len()], &old[..]);
    assert_eq!(
        &new[old.len()..],
        &[1, 7, 0, b'a', b'p', b'p', b'r', b'o', b'v', b'e']
    );

    let decoded = |bytes: &[u8]| Record::decode(RecordKind::Action, bytes);
    let armed = |d: &RecordData| match d {
        RecordData::Action { armed, .. } => armed.clone(),
        other => panic!("an ACTION record, got {other:?}"),
    };
    assert_eq!(
        armed(&decoded(&old).expect("a record from before").data),
        None
    );
    assert_eq!(
        armed(&decoded(&new).expect("a record from after").data),
        Some(key("approve"))
    );

    // An unknown tail section.
    let mut bytes = old.clone();
    bytes.push(2);
    assert!(matches!(
        decoded(&bytes),
        Err(RecordError::BadTag {
            field: "armed",
            tag: 2
        })
    ));
    // A cut tail.
    let mut bytes = old.clone();
    bytes.extend_from_slice(&[1, 7, 0, b'a']);
    assert!(matches!(
        decoded(&bytes),
        Err(RecordError::Truncated { .. })
    ));
    // The armed transition on a subject's own action.
    let mut bytes = old.clone();
    // node (4), the key `expire` (2 + 6): the actor byte.
    bytes[12] = 0;
    bytes.extend_from_slice(&[1, 7, 0, b'a', b'p', b'p', b'r', b'o', b'v', b'e']);
    assert!(matches!(
        decoded(&bytes),
        Err(RecordError::NotTheTimer { actor: 0 })
    ));
}

#[test]
fn schema_and_grant_layouts_delegate_to_the_op_log() {
    let ops = vec![SchemaOp::CreateRole(lattice_schema::entities::Role {
        key: key("editor"),
        scopes: vec![lattice_schema::entities::Scope::WriteAttribute],
    })];
    let schema = Record::new(RecordData::SchemaTxn { ops: ops.clone() });
    assert_eq!(schema.kind(), RecordKind::SchemaTxn);
    assert_eq!(schema.encode(), opslog::encode_ops(&ops));
    assert_eq!(
        Record::decode(RecordKind::SchemaTxn, &schema.encode()).unwrap(),
        schema
    );

    let grant = Grant {
        role: key("editor"),
        subject: "alice".into(),
        target: GrantTarget::Graph(key("pm")),
    };
    let rec = Record::new(RecordData::Grant {
        grant: grant.clone(),
    });
    assert_eq!(rec.kind(), RecordKind::Grant);
    assert_eq!(
        rec.encode(),
        opslog::encode_ops(&[SchemaOp::GrantOp(grant.clone())])
    );
    assert_eq!(
        Record::decode(RecordKind::Grant, &rec.encode()).unwrap(),
        rec
    );

    let rec = Record::new(RecordData::Revoke {
        role: key("editor"),
        subject: "alice".into(),
        target: GrantTarget::Graph(key("pm")),
    });
    assert_eq!(rec.kind(), RecordKind::Revoke);
    assert_eq!(
        Record::decode(RecordKind::Revoke, &rec.encode()).unwrap(),
        rec
    );
}

#[test]
fn every_value_type_round_trips_inside_a_record() {
    let values = [
        Value::Bool(true),
        Value::I64(-7),
        Value::F64(2.5),
        Value::Decimal(Decimal::new(-3050, 10, 2).unwrap()),
        Value::str("naïve").unwrap(),
        Value::bytes(vec![0, 255, 7]).unwrap(),
        Value::Timestamp(1_700_000_000_000_000),
        Value::Duration(-99),
        Value::NodeRef(lattice_core::ids::NodeId(42)),
        Value::Enum(1),
        Value::Record(
            RecordValue::from_pairs(&[(0, Value::I64(5)), (2, Value::str("note").unwrap())])
                .unwrap(),
        ),
    ];
    for value in values {
        let rec = Record::new(RecordData::SetAttr {
            node: 1,
            attr: key("x"),
            value: value.clone(),
        });
        let bytes = rec.encode();
        let back = Record::decode(RecordKind::SetAttr, &bytes).expect("decodes");
        assert_eq!(back, rec, "{value:?}");
    }
}

#[test]
fn the_decoder_refuses_everything_that_is_not_exactly_one_record() {
    let rec = Record::new(RecordData::AddVertex {
        node: 5,
        parent: None,
        graph: 1,
        node_type: key("task"),
        authored: Author::User,
    });
    let bytes = rec.encode();

    // Truncated: a byte is missing.
    assert_eq!(
        Record::decode(RecordKind::AddVertex, &bytes[..bytes.len() - 1]),
        Err(RecordError::Truncated {
            need: bytes.len(),
            have: bytes.len() - 1
        })
    );
    // Trailing: a byte too many.
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(
        Record::decode(RecordKind::AddVertex, &long),
        Err(RecordError::Trailing { bytes: 1 })
    );
    // An author tag outside the registry.
    let mut bad_tag = bytes.clone();
    *bad_tag.last_mut().unwrap() = 7;
    assert_eq!(
        Record::decode(RecordKind::AddVertex, &bad_tag),
        Err(RecordError::BadTag {
            field: "author",
            tag: 7
        })
    );
    // A key that breaks the grammar.
    // node | parent | graph = 10 bytes, then the key length + bytes.
    let mut bad_key = rec.encode();
    bad_key.truncate(10);
    bad_key.extend_from_slice(&4u16.to_le_bytes());
    bad_key.extend_from_slice(b"Task");
    assert!(matches!(
        Record::decode(RecordKind::AddVertex, &bad_key),
        Err(RecordError::BadText { .. })
    ));
    // A payload read under the wrong kind.
    assert!(Record::decode(RecordKind::DelVertex, &bytes).is_err());
    // BEGIN/COMMIT are journal frames, never record content.
    assert_eq!(
        Record::decode(RecordKind::BeginTxn, &[]),
        Err(RecordError::BadTag {
            field: "kind",
            tag: RecordKind::BeginTxn as u8
        })
    );
    // A guard flag that is neither 0 nor 1.
    let edge = Record::new(RecordData::AddEdge {
        edge: 1,
        src: 1,
        dst: 2,
        kind: 4,
        aux: 0,
        guard: None,
    })
    .encode();
    let mut bad_guard = edge.clone();
    *bad_guard.last_mut().unwrap() = 5;
    assert_eq!(
        Record::decode(RecordKind::AddEdge, &bad_guard),
        Err(RecordError::BadTag {
            field: "guard",
            tag: 5
        })
    );
    // A GRANT record that carries something else.
    let ops = opslog::encode_ops(&[SchemaOp::CreateRule(lattice_schema::entities::NamedRule {
        key: key("r"),
        form: lattice_schema::entities::PredicateForm::AttrPresent { attr: key("a") },
    })]);
    assert!(matches!(
        Record::decode(RecordKind::Grant, &ops),
        Err(RecordError::BadOps { .. })
    ));
}

/// `ADVANCE_TIME {to_us}` (SPEC-03 §9.12): the fourteenth kind — appended
/// after the frozen thirteen, so every earlier tag keeps its number — and
/// exactly one little-endian µs value.
#[test]
fn advance_time_layout() {
    // The registry as frozen (SPEC-03 §6) and the new kind at its end.
    let numbered = [
        (RecordKind::BeginTxn, 1u8),
        (RecordKind::AddVertex, 2),
        (RecordKind::DelVertex, 3),
        (RecordKind::AddEdge, 4),
        (RecordKind::DelEdge, 5),
        (RecordKind::SetAttr, 6),
        (RecordKind::AppendCells, 7),
        (RecordKind::RowAppendBatch, 8),
        (RecordKind::Action, 9),
        (RecordKind::SchemaTxn, 10),
        (RecordKind::Grant, 11),
        (RecordKind::Revoke, 12),
        (RecordKind::Commit, 13),
        (RecordKind::AdvanceTime, 14),
        (RecordKind::Authz, 15),
    ];
    for (kind, tag) in numbered {
        assert_eq!(kind as u8, tag, "{kind:?}");
        assert_eq!(RecordKind::from_u8(tag), Some(kind));
    }
    assert_eq!(RecordKind::from_u8(0), None);
    assert_eq!(RecordKind::from_u8(16), None);

    golden(
        Record::new(RecordData::AdvanceTime {
            to_us: 0x0000_00C8_0000_0001,
        }),
        RecordKind::AdvanceTime,
        // to_us
        "01000000c8000000",
    );
    golden(
        Record::new(RecordData::AdvanceTime { to_us: 0 }),
        RecordKind::AdvanceTime,
        "0000000000000000",
    );

    // Strictly eight bytes.
    let bytes = Record::new(RecordData::AdvanceTime { to_us: 7 }).encode();
    assert_eq!(bytes.len(), 8);
    assert_eq!(
        Record::decode(RecordKind::AdvanceTime, &bytes[..7]),
        Err(RecordError::Truncated { need: 8, have: 7 })
    );
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(
        Record::decode(RecordKind::AdvanceTime, &long),
        Err(RecordError::Trailing { bytes: 1 })
    );
}

/// `AUTHZ` (SPEC-03 §9.12a): text, a decision byte, text, two counted text
/// lists, a missing-scope flag. Pinned byte for byte.
#[test]
fn authz_layout() {
    let allow = Record::new(RecordData::Authz {
        subject: String::from("bob"),
        allow: true,
        command: String::from("ATTR_SET"),
        scopes: vec![String::from("write_attribute")],
        targets: vec![String::from("node 7")],
        missing: None,
    });
    assert_eq!(rec_kind(&allow), RecordKind::Authz);
    let bytes = allow.encode();
    // "bob" | 01 | "ATTR_SET" | 1 | "write_attribute" | 1 | "node 7" | 00
    assert_eq!(
        hex(&bytes),
        "03000000626f620108000000415454525f534554010000000f00000077726974655f61747472696275746501000000060000006e6f6465203700"
    );
    assert_eq!(
        Record::decode(RecordKind::Authz, &bytes).expect("round trip"),
        allow
    );
    let deny = Record::new(RecordData::Authz {
        subject: String::from("bob"),
        allow: false,
        command: String::from("ACTION"),
        scopes: vec![String::from("invoke_action")],
        targets: vec![String::from("node 7")],
        missing: Some(String::from("invoke_action")),
    })
    .encode();
    let text = |t: &str| {
        let mut b = (t.len() as u32).to_le_bytes().to_vec();
        b.extend_from_slice(t.as_bytes());
        b
    };
    let mut want = text("bob");
    want.push(0);
    want.extend(text("ACTION"));
    want.extend(1u32.to_le_bytes());
    want.extend(text("invoke_action"));
    want.extend(1u32.to_le_bytes());
    want.extend(text("node 7"));
    want.push(1);
    want.extend(text("invoke_action"));
    assert_eq!(deny, want, "a deny carries the missing scope last");
    // A decision byte that is neither.
    let mut bad = bytes.clone();
    bad[7] = 7;
    assert_eq!(
        Record::decode(RecordKind::Authz, &bad),
        Err(RecordError::BadTag {
            field: "decision",
            tag: 7
        })
    );
}

fn rec_kind(rec: &Record) -> RecordKind {
    rec.kind()
}
