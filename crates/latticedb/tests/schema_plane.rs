//! T-409 — the rest of the write plane over live sockets (SPEC-02 §8, §12.33;
//! SPEC-01 §16, §19 DEC-13): the schema plane — `SCHEMA_PLAN` as the dry run
//! with a per-op report, `SCHEMA_TXN` atomic, `administer` by name — and
//! `LINK`'s GUARD parameters, with SQ-61's predicate and lag examples made
//! over a socket. Every op is encoded by `lattice_wire::schema` and the
//! catalog is asserted back through `SCHEMA_READ` and the kernel.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use lattice_wire::schema::{self, encode_ops};
use lattice_wire::value;

use common::{options_with, test_clock};

const OPS: u16 = 0x0120;
const SCHEMA_EPOCH: u16 = 0x0123;
const A_SCHEMA_EPOCH: u16 = 0x0113;
const GUARD_SIGMA: u16 = 0x0035;
const GUARD_TAU: u16 = 0x0036;
const GUARD_LAG_MS: u16 = 0x0037;
const GUARD_PREDICATE: u16 = 0x0038;
const KIND_GUARD: u8 = 4;
const KIND_AND: u8 = 1;

fn scalar(k: &str, monotonicity: Monotonicity) -> SchemaOp {
    SchemaOp::CreateAttribute(AttributeDef {
        key: key(k),
        attr_type: AttrType::Scalar(ScalarType::I64),
        required: false,
        default: None,
        codec_override: None,
        monotonicity,
        write_scope: None,
    })
}

fn tr(k: &str, model: &str, from: &str, to: &str, actors: Vec<ActorClass>) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key(k),
            key(model),
            key(from),
            key(to),
            Vec::new(),
            actors,
            None,
            TransitionTiming::default(),
            Vec::new(),
        )
        .expect("shape"),
    )
}

fn ntype(k: &str, model: &str, sets: &[&str]) -> SchemaOp {
    SchemaOp::CreateNodeType(NodeType {
        key: key(k),
        display_name: k.into(),
        parent_type: None,
        state_model: key(model),
        attribute_sets: sets.iter().map(|s| key(s)).collect(),
        key_type: key("ordinal"),
        state_locks: Vec::new(),
    })
}

/// SQ-61's schema, in the fixture's catalog: reports and their payments, a
/// sensor that goes active and back.
fn guard_schema() -> Vec<SchemaOp> {
    let human = || vec![ActorClass::Human];
    let st = |k: &str, name: &str, success: bool, failure: bool| State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    };
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("g"),
            display_name: "G".into(),
            created_at_us: 0,
        }),
        scalar("rep_amount", Monotonicity::Increasing),
        scalar("rep_budget", Monotonicity::Decreasing),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("rep_owner"),
            attr_type: AttrType::Scalar(ScalarType::NodeRef),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("rep_amount_lte_1000"),
            form: PredicateForm::AttrCmp {
                attr: key("rep_amount"),
                op: CmpOp::Lte,
                value: Value::I64(1000),
            },
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("rep_budget_gte_1000"),
            form: PredicateForm::AttrCmp {
                attr: key("rep_budget"),
                op: CmpOp::Gte,
                value: Value::I64(1000),
            },
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("has_rep_owner"),
            form: PredicateForm::AttrPresent {
                attr: key("rep_owner"),
            },
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("report_meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("rep_amount")],
            write_scope: None,
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("sensor_meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("rep_owner")],
            write_scope: None,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("report_flow"),
                ModelClass::Finalizing,
                vec![
                    st("submitted", "Submitted", false, false),
                    st("approved", "Approved", true, false),
                    st("rejected", "Rejected", false, true),
                ],
                key("submitted"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("payment_flow"),
                ModelClass::Finalizing,
                vec![
                    st("waiting", "Waiting", false, false),
                    st("paid", "Paid", true, false),
                    st("cancelled", "Cancelled", false, true),
                ],
                key("waiting"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("sensor_flow"),
                ModelClass::Endless,
                vec![
                    st("idle", "Idle", false, false),
                    st("active", "Active", false, false),
                ],
                key("idle"),
            )
            .expect("model"),
        ),
        tr("approve", "report_flow", "submitted", "approved", human()),
        tr("reject", "report_flow", "submitted", "rejected", human()),
        tr("auto_pay", "payment_flow", "waiting", "paid", Vec::new()),
        tr("pay", "payment_flow", "waiting", "paid", human()),
        tr("cancel", "payment_flow", "waiting", "cancelled", human()),
        tr("go_active", "sensor_flow", "idle", "active", human()),
        ntype("report", "report_flow", &["report_meta"]),
        ntype("payment", "payment_flow", &[]),
        ntype("sensor", "sensor_flow", &["sensor_meta"]),
    ]
}

/// SCHEMA_TXN / SCHEMA_PLAN: the ops as a frame's payload.
fn ops_frame(ops: &[SchemaOp]) -> TlvMap {
    tlv(&[(OPS, encode_ops(ops))])
}

/// The schema epoch a `SCHEMA_READ` reports.
fn catalog_epoch(s: &mut Session) -> u64 {
    match s.read(FrameType::SchemaRead, TlvMap::new()) {
        Answer::Arrow(header, _) => header.get_u64(A_SCHEMA_EPOCH).expect("a schema epoch"),
        other => panic!("{}", answer_describe(&other)),
    }
}

/// A node with initial attributes, created over the wire in graph `g`.
fn node_in(s: &mut Session, node_type: &str, attrs: &[(&str, Value)]) -> u32 {
    let mut initial = Vec::new();
    for (name, value) in attrs {
        initial.extend_from_slice(&(name.len() as u32).to_le_bytes());
        initial.extend_from_slice(name.as_bytes());
        let encoded = value::inline(value);
        initial.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
        initial.extend_from_slice(&encoded);
    }
    let map = tlv(&[
        (w::GRAPH, b"g".to_vec()),
        (w::TYPE_KEY, node_type.as_bytes().to_vec()),
        (w::INITIAL_ATTRS, initial),
    ]);
    node_of(&s.request(FrameType::CreateNode, map))
}

fn blockers_of(s: &mut Session, node: u32) -> Vec<(String, String)> {
    match s.read(FrameType::Blockers, tlv(&[(R_NODE, u32le(node))])) {
        Answer::Ack(t) => entries_of(&t, X_ENTRY)
            .into_iter()
            .map(|e| {
                (
                    e.get_str(X_KIND).expect("a kind").to_string(),
                    e.get_str(X_DETAIL).expect("a detail").to_string(),
                )
            })
            .collect(),
        other => panic!("{}", answer_describe(&other)),
    }
}

/// WPT-8.5: a dry run of a txn whose second op is destructive — the report
/// refuses it by its R13 rule and live-reference path, the catalog epoch does
/// move; the commit of the same ops refuses the same op and applies nothing;
/// the commit of the accepted op alone applies it, as the plan said.
#[test]
fn wpt_8_5_a_dry_run_rejects_a_destructive_op_and_the_commit_matches_it() {
    let fx = database("wpt-8-5");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let before = catalog_epoch(&mut s);
    // A live node in `pm`: dropping it now would delete it (rule 12).
    assert_eq!(node_of(&s.create("project", None)), 0);
    let good = SchemaOp::CreateGraph(GraphSchema {
        key: key("hr"),
        display_name: "HR".into(),
        created_at_us: 7,
    });
    let destructive = SchemaOp::DropGraph { key: key("pm") };
    let Answer::Ack(plan) = s.read(
        FrameType::SchemaPlan,
        ops_frame(&[good.clone(), destructive.clone()]),
    ) else {
        panic!("SCHEMA_PLAN is an ACK")
    };
    assert_eq!(
        plan.get_u64(SCHEMA_EPOCH),
        Some(before),
        "a dry run moves nothing"
    );
    let rows = schema::decode_results(&plan).expect("the report");
    assert_eq!(rows.len(), 2, "an op a row");
    assert_eq!((rows[0].op_index, rows[0].accepted), (0, true));
    assert!(rows[0].error.is_none() && rows[0].r13.is_none());
    assert_eq!(
        (rows[1].op_index, rows[1].accepted),
        (1, false),
        "the destructive op is refused"
    );
    // A live-reference refusal carries its rule and the reference's path
    // (here the kernel's hint); a catalog refusal carries its error.
    assert!(
        rows[1].r13.is_some() || rows[1].error.is_some(),
        "{:?}",
        rows[1]
    );
    assert!(
        rows[1].r13.is_some(),
        "an R13 refusal: {:?} / {:?}",
        rows[1].error,
        rows[1].r13
    );
    let (rule, path) = rows[1].r13.clone().expect("an R13 refusal");
    assert_eq!(rule, "R13_IN_USE");
    assert!(path.contains("pm"), "the live reference is named: {path}");
    assert_eq!(catalog_epoch(&mut s), before, "the catalog did not move");

    // The commit of the same two ops: the same refusal, nothing applied.
    let reply = s.request(
        FrameType::SchemaTxn,
        ops_frame(&[good.clone(), destructive]),
    );
    let (code, hint, detail) = error_of(&reply);
    assert_eq!(code, codes::R13_IN_USE);
    assert_eq!(hint, path, "the same live reference");
    assert!(detail.starts_with("op[1]:"), "{detail}");
    assert_eq!(
        catalog_epoch(&mut s),
        before,
        "atomic: the good op did not apply either"
    );

    // The accepted op alone applies: one epoch forward.
    let Answer::Ack(ack) = s.read(FrameType::SchemaTxn, ops_frame(&[good])) else {
        panic!("SCHEMA_TXN is an ACK")
    };
    assert_eq!(ack.get_u64(SCHEMA_EPOCH), Some(before + 1));
    assert_eq!(catalog_epoch(&mut s), before + 1);
    let Answer::Arrow(_, streams) = s.read(FrameType::SchemaRead, TlvMap::new()) else {
        panic!()
    };
    let graphs = table_of(&streams, "graphs");
    let mut names = column_strings(graphs, "key");
    names.sort();
    assert_eq!(names, vec!["hr", "pm"]);

    // What the catalog took once, it refuses now: an empty plan plans nothing.
    let Answer::Ack(again) = s.read(
        FrameType::SchemaPlan,
        ops_frame(&[SchemaOp::CreateGraph(GraphSchema {
            key: key("hr"),
            display_name: "HR".into(),
            created_at_us: 8,
        })]),
    ) else {
        panic!()
    };
    let rows = schema::decode_results(&again).expect("the report");
    assert_eq!((rows.len(), rows[0].accepted), (1, false));
    assert!(rows[0].r13.is_none(), "an ordinary duplicate: no rule");
    assert!(rows[0].error.as_deref().is_some_and(|e| e.contains("hr")));
    let Answer::Ack(empty) = s.read(FrameType::SchemaPlan, ops_frame(&[])) else {
        panic!()
    };
    assert!(
        schema::decode_results(&empty)
            .expect("the report")
            .is_empty()
    );
    s.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(kernel.state().schema.catalog.graphs.len(), 2);
}

/// SQ-61's examples over a socket: the schema is built by one `SCHEMA_TXN`,
/// the reports and payments are created, and a GUARD edge carries its σ, τ,
/// predicate and lag — so the small report pays itself, the large one waits
/// with BLOCKERS naming the rule, and a lag keeps the guard waiting until
/// journal time passes. An unresolved predicate is refused at the link.
#[test]
fn the_sq_61_schema_and_its_guards_are_made_over_a_socket() {
    let mut tune = Tune {
        clock: test_clock(),
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 20;
    let fx = database_with("sq-61-wire", options_with(Arc::clone(&tune.clock)));
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut s = arrow_session(&fx, &tune, 1);
    let before = catalog_epoch(&mut s);
    let schema = guard_schema();
    let schema_reply = s.read(FrameType::SchemaTxn, ops_frame(&schema));
    let Answer::Ack(ack) = schema_reply else {
        panic!("SCHEMA_TXN: {}", answer_describe(&schema_reply))
    };
    assert_eq!(
        ack.get_u64(SCHEMA_EPOCH),
        Some(before + 1),
        "one txn, one epoch"
    );
    assert_eq!(catalog_epoch(&mut s), before + 1);

    // Example 1: the predicate keeps the €12 000 report's payment waiting.
    let small = node_in(&mut s, "report", &[("rep_amount", Value::I64(500))]);
    let large = node_in(&mut s, "report", &[("rep_amount", Value::I64(12_000))]);
    let pay_small = node_in(&mut s, "payment", &[]);
    let pay_large = node_in(&mut s, "payment", &[]);
    let guard = |s: &mut Session, src: u32, dst: u32, predicate: &str| {
        let reply = s.request(
            FrameType::Link,
            tlv(&[
                (w::SRC, u32le(src)),
                (w::DST, u32le(dst)),
                (w::KIND, vec![KIND_GUARD]),
                (GUARD_SIGMA, b"approved".to_vec()),
                (GUARD_TAU, b"auto_pay".to_vec()),
                (GUARD_PREDICATE, predicate.as_bytes().to_vec()),
            ]),
        );
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    };
    guard(&mut s, small, pay_small, "rep_amount_lte_1000");
    guard(&mut s, large, pay_large, "rep_amount_lte_1000");
    assert_eq!(s.action(small, "approve").frame_type, FrameType::Ack);
    assert_eq!(s.action(large, "approve").frame_type, FrameType::Ack);
    // The large report's payment waits: BLOCKERS names the predicate that holds it.
    assert_eq!(
        blockers_of(&mut s, pay_large),
        vec![(
            "pending_guard".to_string(),
            format!(
                "guard pending for `auto_pay`: rule `rep_amount_lte_1000` does not hold on source {large}"
            )
        )],
        "BLOCKERS names the predicate that holds the payment"
    );
    assert!(
        blockers_of(&mut s, pay_small).is_empty(),
        "the small one is paid"
    );

    // The edge's lag counts from arming: linked first, armed by `go_active`.
    let sensor = node_in(
        &mut s,
        "sensor",
        &[(
            "rep_owner",
            Value::NodeRef(lattice_core::ids::NodeId(small)),
        )],
    );
    let pay_lag = node_in(&mut s, "payment", &[]);
    let lag_ms = 3 * 24 * 3_600_000u64;
    let reply = s.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(sensor)),
            (w::DST, u32le(pay_lag)),
            (w::KIND, vec![KIND_GUARD]),
            (GUARD_SIGMA, b"active".to_vec()),
            (GUARD_TAU, b"auto_pay".to_vec()),
            (GUARD_LAG_MS, u64le(lag_ms)),
        ]),
    );
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    assert_eq!(s.action(sensor, "go_active").frame_type, FrameType::Ack);
    let waiting = blockers_of(&mut s, pay_lag);
    assert!(
        waiting.iter().any(|(k, _)| k == "lag_pending"),
        "BLOCKERS names the edge's lag: {waiting:?}"
    );
    // Journal time is microseconds: ten days of it pass the three-day lag.
    let day_us = 24 * 3_600 * 1_000_000u64;
    handle
        .advance_time("db", 10 * day_us)
        .expect("journal time passes");
    assert!(
        blockers_of(&mut s, pay_lag).is_empty(),
        "the lag elapsed: the guard fired"
    );

    // An unresolved predicate is refused at the link, by name.
    let reply = s.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(small)),
            (w::DST, u32le(pay_large)),
            (w::KIND, vec![KIND_GUARD]),
            (GUARD_SIGMA, b"approved".to_vec()),
            (GUARD_TAU, b"auto_pay".to_vec()),
            (GUARD_PREDICATE, b"no_such_rule".to_vec()),
        ]),
    );
    let (code, _, detail) = error_of(&reply);
    assert_eq!(code, codes::SCHEMA, "{detail}");
    assert!(detail.contains("no_such_rule"), "{detail}");
    // Guard parameters on a plain edge: the kind refuses them.
    let reply = s.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(small)),
            (w::DST, u32le(large)),
            (w::KIND, vec![KIND_AND]),
            (GUARD_SIGMA, b"approved".to_vec()),
            (GUARD_TAU, b"auto_pay".to_vec()),
        ]),
    );
    let (code, _, _) = error_of(&reply);
    assert_eq!(code, codes::INVALID_KIND_PARAMS);
    s.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(state_of(&kernel, pay_small), "paid");
    assert_eq!(state_of(&kernel, pay_large), "waiting");
    assert_eq!(state_of(&kernel, pay_lag), "paid");
}

/// The schema plane is the administrator's (§5.3): a subject without
/// `administer` is `FORBIDDEN by name on both frames, and the refusal is
/// journaled; a malformed op is `INVALID_KEY` naming the field.
#[test]
fn the_schema_plane_needs_administer_and_names_what_is_wrong() {
    let fx = database("schema-plane-authz");
    let tune = Tune::default();
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a"), ("bob", "b")], TlsState::Any),
        false,
    );
    let mut alice = scram_arrow(&fx, "alice", "a", 1);
    let grant = tlv(&[
        (w::GRANT_ROLE, b"reader".to_vec()),
        (w::GRANT_SUBJECT, b"bob".to_vec()),
        (w::GRANT_TARGET, b"database".to_vec()),
    ]);
    assert_eq!(
        alice.request(FrameType::Grant, grant).frame_type,
        FrameType::Ack
    );
    let mut bob = scram_arrow(&fx, "bob", "b", 2);
    let op = SchemaOp::CreateGraph(GraphSchema {
        key: key("hr"),
        display_name: "HR".into(),
        created_at_us: 0,
    });
    for ft in [FrameType::SchemaTxn, FrameType::SchemaPlan] {
        let (code, hint, detail) = match bob.read(ft, ops_frame(std::slice::from_ref(&op))) {
            Answer::Refused(f) => error_of(&f),
            other => panic!("{ft:?}: {}", answer_describe(&other)),
        };
        assert_eq!(code, codes::FORBIDDEN, "{ft:?}");
        assert!(
            format!("{hint} {detail}").contains("administer"),
            "{ft:?} names the scope: {hint} / {detail}"
        );
    }
    // Alice may: the reader's grant she just made is in the catalog.
    let before = catalog_epoch(&mut alice);
    let Answer::Ack(ack) = alice.read(FrameType::SchemaTxn, ops_frame(std::slice::from_ref(&op)))
    else {
        panic!()
    };
    assert_eq!(ack.get_u64(SCHEMA_EPOCH), Some(before + 1));

    // Malformed: the kind, the field, the token — each named.
    let mut e = TlvMap::new();
    e.put(schema::schema_tags::KIND, 99u16.to_le_bytes().to_vec());
    let reply = alice.request(
        FrameType::SchemaTxn,
        tlv(&[(OPS, lattice_wire::tlv::encode_list(&[e.encode()]))]),
    );
    let (code, hint, _) = error_of(&reply);
    assert_eq!(code, codes::INVALID_KEY);
    assert!(
        hint.contains("create_graph") && hint.contains("alter_node_type"),
        "{hint}"
    );
    let mut e = TlvMap::new();
    e.put(
        schema::schema_tags::KIND,
        schema::op_kinds::CREATE_KEY_TYPE.to_le_bytes().to_vec(),
    );
    e.put_str(schema::op_fields::KEY, "ts");
    e.put_str(schema::op_fields::DENSITY, "heavy");
    e.put_str(schema::op_fields::AXIS, "ordinal");
    let reply = alice.request(
        FrameType::SchemaTxn,
        tlv(&[(OPS, lattice_wire::tlv::encode_list(&[e.encode()]))]),
    );
    let (code, hint, _) = error_of(&reply);
    assert_eq!(code, codes::INVALID_KEY);
    assert!(hint.contains("density: dense | sparse"), "{hint}");
    let reply = alice.request(FrameType::SchemaTxn, TlvMap::new());
    let (code, _, detail) = error_of(&reply);
    assert_eq!(code, codes::INVALID_KEY, "{detail}");
    assert!(
        detail.contains("0x0120"),
        "the missing list is named: {detail}"
    );
    alice.bye();
    bob.bye();
    let kernel = handle.shutdown().expect("kernel back");
    let _ = kernel;
    let units = journal_units(&fx.dir);
    let denied: Vec<&Vec<RecordData>> = units
        .iter()
        .filter(|u| {
            matches!(
                u.as_slice(),
                [RecordData::Authz {
                    subject,
                    allow: false,
                    ..
                }] if subject == "bob"
            )
        })
        .collect();
    assert_eq!(denied.len(), 2, "each refusal is journaled");
}
