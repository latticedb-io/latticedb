//! T-409 — the schema plane's codec (SPEC-02 §8, §12.33): every op kind
//! crosses and comes back identical; the kind and field numbers are the
//! registry's; what is wrong with an op is named, never ignored.

use lattice_core::value::{Decimal, RecordValue, Value};
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::{OpResult, R13Violation, SchemaOp};
use lattice_wire::commands::codes;
use lattice_wire::schema::{
    decode_op, decode_ops, decode_results, encode_op, encode_ops, kind_of, op_fields, op_kinds,
    plan_payload, schema_ack_payload, schema_tags,
};
use lattice_wire::tlv::TlvMap;

fn key(s: &str) -> Key {
    Key::parse(s).expect("a key")
}

fn transition(timing: TransitionTiming, effects: Vec<Effect>) -> Transition {
    Transition::new(
        key("finish"),
        key("task_flow"),
        key("open"),
        key("done"),
        vec![key("has_title"), key("amount_gte_10")],
        vec![ActorClass::Human, ActorClass::Guard],
        Some(key("note")),
        timing,
        effects,
    )
    .expect("a transition")
}

/// One op of every kind the registry holds, with every field set.
fn every_op() -> Vec<SchemaOp> {
    let state = |k: &str, name: &str, success: bool, failure: bool| State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    };
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("pm"),
            display_name: "Projects".into(),
            created_at_us: 99,
        }),
        SchemaOp::DropGraph { key: key("old") },
        SchemaOp::CreateEnum(
            EnumType::new(key("prio"), vec![key("low"), key("high")]).expect("enum"),
        ),
        SchemaOp::AddEnumValue {
            enum_key: key("prio"),
            value: key("urgent"),
        },
        SchemaOp::DeprecateEnumValue {
            enum_key: key("prio"),
            value: key("low"),
        },
        SchemaOp::RemoveEnumValue {
            enum_key: key("prio"),
            value: key("low"),
        },
        SchemaOp::CreateRecord(
            RecordType::new(
                key("point"),
                vec![
                    (key("x"), ElemType::Scalar(ScalarType::F64)),
                    (key("s"), ElemType::Enum(key("prio"))),
                ],
            )
            .expect("record"),
        ),
        SchemaOp::AddRecordField {
            record_key: key("point"),
            name: key("y"),
            elem: ElemType::Scalar(ScalarType::Decimal {
                precision: 10,
                scale: 4,
            }),
        },
        SchemaOp::RemoveRecordField {
            record_key: key("point"),
            field: key("y"),
        },
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ts"),
            density: Density::Sparse,
            axis: AxisKind::Temporal,
        }),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("cost"),
            attr_type: AttrType::Scalar(ScalarType::Decimal {
                precision: 12,
                scale: 2,
            }),
            required: true,
            default: Some(Value::Decimal(Decimal::new(0, 12, 2).expect("decimal"))),
            codec_override: Some("zstd".into()),
            monotonicity: Monotonicity::Increasing,
            write_scope: Some("administer".into()),
        }),
        SchemaOp::AlterAttributeCodec {
            attr_key: key("title"),
            codec: "zstd".into(),
        },
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("audit"),
            kind: SetKind::TableSet,
            members: vec![key("who"), key("when")],
            write_scope: Some("administer".into()),
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("flow"),
                ModelClass::Finalizing,
                vec![
                    state("open", "Open", false, false),
                    state("done", "Done", true, false),
                    state("failed", "Failed", false, true),
                ],
                key("open"),
            )
            .expect("model"),
        ),
        SchemaOp::AddState {
            model_key: key("flow"),
            state: state("held", "Held", false, false),
        },
        SchemaOp::AddTransition(transition(
            TransitionTiming {
                lag_ms: Some(10),
                deadline_ms: Some(20),
                on_deadline: Some(key("expire")),
            },
            vec![
                Effect::Spawn {
                    instance_of: key("task"),
                },
                Effect::CancelSiblings,
            ],
        )),
        SchemaOp::AlterTransitionTiming {
            transition_key: key("finish"),
            timing: TransitionTiming {
                lag_ms: Some(5),
                deadline_ms: None,
                on_deadline: None,
            },
        },
        SchemaOp::DeprecateState {
            model_key: key("flow"),
            state_key: key("held"),
        },
        SchemaOp::RemoveState {
            model_key: key("flow"),
            state_key: key("held"),
        },
        SchemaOp::CreateNodeType(NodeType {
            key: key("sealed_task"),
            display_name: "Sealed task".into(),
            parent_type: Some(key("project")),
            state_model: key("task_flow"),
            attribute_sets: vec![key("task_meta"), key("task_table")],
            key_type: key("ordinal"),
            state_locks: vec![StateLock {
                state: key("running"),
                writable_sets: vec![key("task_table")],
            }],
        }),
        SchemaOp::DeprecateNodeType {
            type_key: key("legacy"),
        },
        SchemaOp::CreateIndex(IndexDef {
            key: key("by_open"),
            kind: IndexKind::ByState {
                type_key: key("task"),
            },
        }),
        SchemaOp::DropIndex {
            index_key: key("by_open"),
        },
        SchemaOp::CreateRule(NamedRule {
            key: key("has_title"),
            form: PredicateForm::AttrPresent { attr: key("title") },
        }),
        SchemaOp::RemoveRule {
            rule_key: key("has_title"),
        },
        SchemaOp::CreateRole(Role {
            key: key("auditor"),
            scopes: vec![Scope::ReadSubtree, Scope::InvokeAction],
        }),
        SchemaOp::GrantOp(Grant {
            role: key("reader"),
            subject: "bob".into(),
            target: GrantTarget::Graph(key("hr")),
        }),
        SchemaOp::Revoke {
            role: key("reader"),
            subject: "bob".into(),
            target: GrantTarget::Node(lattice_core::ids::NodeId(7)),
        },
        SchemaOp::DeprecateAttribute {
            attr_key: key("legacy"),
        },
        SchemaOp::RemoveAttribute {
            attr_key: key("legacy"),
        },
        SchemaOp::AlterNodeType {
            type_key: key("task"),
            add_sets: vec![key("audit")],
            remove_sets: vec![key("scores")],
        },
    ]
}

trait SchemaOpOps {
    fn as_str(&self) -> &'static str;
}

impl SchemaOpOps for SchemaOp {
    fn as_str(&self) -> &'static str {
        op_kinds::name(kind_of(self)).expect("a named kind")
    }
}

/// Every op kind crosses and comes back identical — the whole registry.
#[test]
fn every_op_kind_round_trips() {
    let ops = every_op();
    assert_eq!(ops.len(), usize::from(op_kinds::COUNT), "one an op kind");
    for (index, op) in ops.iter().enumerate() {
        assert_eq!(
            usize::from(kind_of(op)),
            index,
            "{} is in registry order",
            op.as_str()
        );
        let entry = TlvMap::decode(&encode_op(op)).expect("an entry");
        assert_eq!(decode_op(&entry).as_ref(), Ok(op), "{}", op.as_str());
    }
    let list = encode_ops(&ops);
    assert_eq!(decode_ops(&list), Ok(ops.clone()));
    // An empty list is a list.
    assert_eq!(decode_ops(&encode_ops(&[])), Ok(vec![]));
}

/// Every predicate form crosses with its own fields.
#[test]
fn every_predicate_form_round_trips() {
    let forms = vec![
        PredicateForm::AttrCmp {
            attr: key("amount"),
            op: CmpOp::Gte,
            value: Value::I64(10),
        },
        PredicateForm::AttrPresent { attr: key("title") },
        PredicateForm::CellCountGte {
            attr: key("log"),
            k: 3,
        },
        PredicateForm::CellFieldCountGte {
            attr: key("evidence"),
            field: key("f0"),
            value: Value::I64(1),
            min: 2,
        },
        PredicateForm::LatestCmp {
            attr: key("reading"),
            op: CmpOp::Lt,
            value: Value::F64(1.5),
        },
        PredicateForm::EpochGte {
            attr: key("when"),
            age_us: -5,
        },
        PredicateForm::ChildrenState {
            success: true,
            expect_all: false,
        },
        PredicateForm::SetMember {
            attr: key("prio"),
            values: vec![Value::Enum(0), Value::Enum(1)],
        },
        PredicateForm::StrEq {
            attr: key("title"),
            value: "done".into(),
        },
        PredicateForm::StrPrefix {
            attr: key("title"),
            value: "bug:".into(),
        },
    ];
    for (index, form) in forms.iter().enumerate() {
        assert_eq!(form.index(), index as u16, "declaration order");
        let op = SchemaOp::CreateRule(NamedRule {
            key: key("r"),
            form: form.clone(),
        });
        let entry = TlvMap::decode(&encode_op(&op)).expect("an entry");
        assert_eq!(entry.get_u64(op_fields::FORM), Some(index as u64));
        assert_eq!(decode_op(&entry).as_ref(), Ok(&op), "{form:?}");
    }
    assert_eq!(op_kinds::names().len(), usize::from(op_kinds::COUNT));
}

/// What is wrong with an op is named: the kind, the field, the token.
#[test]
fn op_refusals_name_what_is_wrong() {
    let refused = |entry: &TlvMap| decode_op(entry).expect_err("refused");
    let mut e = TlvMap::new();
    assert!(refused(&e).hint.contains("kind"));
    e.put(schema_tags::KIND, 99u16.to_le_bytes().to_vec());
    let err = refused(&e);
    assert_eq!(err.code, codes::INVALID_KEY);
    assert!(
        err.hint.contains("create_graph") && err.hint.contains("alter_node_type"),
        "{}",
        err.hint
    );

    let mut e = TlvMap::new();
    e.put(
        schema_tags::KIND,
        op_kinds::DROP_GRAPH.to_le_bytes().to_vec(),
    );
    let err = refused(&e);
    assert!(err.hint.contains("drop_graph: key"), "{}", err.hint);
    e.put_str(op_fields::KEY, "not a key!");
    assert!(refused(&e).hint.contains("key"));
    e.put_str(op_fields::KEY, "old");
    e.put_u64(op_fields::DISPLAY_NAME, 1);
    let err = refused(&e);
    assert!(
        err.hint.contains("display_name is not a field of it"),
        "nothing is ignored: {err}"
    );

    for (field, text, what) in [
        (op_fields::DENSITY, "heavy", "dense | sparse"),
        (op_fields::AXIS, "sideways", "ordinal | temporal"),
    ] {
        let mut e = TlvMap::new();
        e.put(
            schema_tags::KIND,
            op_kinds::CREATE_KEY_TYPE.to_le_bytes().to_vec(),
        );
        e.put_str(op_fields::KEY, "k");
        e.put_str(op_fields::DENSITY, "dense");
        e.put_str(op_fields::AXIS, "ordinal");
        e.put_str(field, text);
        let err = refused(&e);
        assert!(err.hint.contains(what), "{what}: {err}");
    }

    let mut e = TlvMap::new();
    e.put(
        schema_tags::KIND,
        op_kinds::CREATE_ATTRIBUTE.to_le_bytes().to_vec(),
    );
    e.put_str(op_fields::KEY, "c");
    e.put_str(op_fields::TYPE, "decimal(10)");
    e.put_str(op_fields::REQUIRED, "true");
    e.put_str(op_fields::MONOTONICITY, "none");
    let err = refused(&e);
    assert!(
        err.hint.contains("type") && err.detail.contains("decimal(10)"),
        "{err}"
    );

    let mut e = TlvMap::new();
    e.put(schema_tags::KIND, op_kinds::GRANT.to_le_bytes().to_vec());
    e.put_str(op_fields::ROLE, "reader");
    e.put_str(op_fields::SUBJECT, "bob");
    e.put_str(op_fields::TARGET, "universe");
    assert!(refused(&e).hint.contains("target"));

    // A list that is not, an entry that is not.
    assert!(decode_ops(&[7, 0]).is_err());
    assert!(decode_ops(&[1, 0, 0, 0, 2, 0, 0, 0, 0xEE, 0xFF]).is_err());
}

/// The plan's reply carries, a result, whether the catalog takes the op and
/// — for a refusal — the rule and the path; the txn's ACK carries the epoch.
#[test]
fn the_plan_and_the_ack_cross() {
    let results = vec![
        OpResult {
            op_index: 0,
            accepted: true,
            error: None,
            r13: None,
        },
        OpResult {
            op_index: 1,
            accepted: false,
            error: Some(SchemaError::AlreadyExists {
                namespace: "graph",
                key: key("pm"),
            }),
            r13: Some(R13Violation {
                rule: "R13_IN_USE",
                path: "node_type `task` reads attribute `title`".into(),
            }),
        },
    ];
    let t = TlvMap::decode(&plan_payload(&results, 7)).expect("tlv");
    assert_eq!(t.get_u64(schema_tags::SCHEMA_EPOCH), Some(7));
    let rows = decode_results(&t).expect("the results");
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].op_index, rows[0].accepted), (0, true));
    assert!(rows[0].error.is_none() && rows[0].r13.is_none());
    assert_eq!((rows[1].op_index, rows[1].accepted), (1, false));
    assert!(rows[1].error.as_deref().is_some_and(|e| e.contains("pm")));
    let r13 = rows[1].r13.as_ref().expect("the rule");
    assert_eq!(
        (r13.0.as_str(), r13.1.as_str()),
        ("R13_IN_USE", "node_type `task` reads attribute `title`")
    );
    let ack = TlvMap::decode(&schema_ack_payload(8)).expect("tlv");
    assert_eq!(ack.get_u64(schema_tags::SCHEMA_EPOCH), Some(8));
}

/// A record's type is written as it is read, and a value of every kind rides
/// an op's field.
#[test]
fn types_and_values_cross_as_the_read_side_writes_them() {
    let op = SchemaOp::CreateAttribute(AttributeDef {
        key: key("evidence"),
        attr_type: AttrType::Record(key("evidence")),
        required: false,
        default: Some(Value::Record(
            RecordValue::from_pairs(&[(0, Value::I64(7)), (1, Value::str("why").expect("s"))])
                .expect("record"),
        )),
        codec_override: None,
        monotonicity: Monotonicity::None,
        write_scope: None,
    });
    let entry = TlvMap::decode(&encode_op(&op)).expect("tlv");
    assert_eq!(entry.get_str(op_fields::TYPE), Some("record:evidence"));
    assert_eq!(decode_op(&entry).as_ref(), Ok(&op));
    for (ty, name) in [
        (
            AttrType::Vector {
                elem: ElemType::Scalar(ScalarType::I64),
            },
            "vector<i64>",
        ),
        (AttrType::Enum(key("prio")), "enum:prio"),
        (
            AttrType::Vector {
                elem: ElemType::Enum(key("prio")),
            },
            "vector<enum:prio>",
        ),
        (AttrType::Scalar(ScalarType::Timestamp), "timestamp"),
    ] {
        let op = SchemaOp::CreateAttribute(AttributeDef {
            key: key("x"),
            attr_type: ty.clone(),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        });
        let entry = TlvMap::decode(&encode_op(&op)).expect("tlv");
        assert_eq!(entry.get_str(op_fields::TYPE), Some(name));
        assert_eq!(decode_op(&entry).as_ref(), Ok(&op), "{name}");
    }
}
