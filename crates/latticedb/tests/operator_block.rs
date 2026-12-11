//! T-515 — the operator block over the wire (SPEC-02 §12.54–§12.55: DEC-44
//! and DEC-45), read through `lattice-client`. STATUS is any session's;
//! CHECKPOINT, ADVANCE_TIME and REINDEX ask `administer` — in the ceiling
//! AND by a grant — and a session without it is refused by name, the
//! refusal journaled as a denied read's is. PARAMS says the product's
//! version. The ACKs of ROW_APPEND and ACTION carry what the embedded tool
//! prints. The database lifecycle's frames are the Host's (§12.56, DEC-54):
//! a listener started without a registry authorizes them first — the
//! kernel's gate is every listener's — and then refuses them by name.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use arrow::array::types::UInt32Type;
use lattice_client::connect::parse as connection;
use lattice_client::read::{Answer as TypedAnswer, Read as TypedRead};
use lattice_client::request::node_of as created_node;
use lattice_client::request::{Ack, Actor, Row, Txn, ack_of};
use lattice_client::{ClientError, Credentials, Options, Request};
use lattice_schema::entities::{Effect, IndexDef, IndexKind, Transition, TransitionTiming};
use lattice_wire::ack::{Acted, Appended};
use lattice_wire::control::operator_tags as op;
use lattice_wire::operator::{Advanced, Txn as StandingTxn};

// -- sessions -------------------------------------------------------------------

type Stream = lattice_client::Stream;

fn client_options() -> Options {
    Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE
            | lattice_wire::handshake::Capabilities::ARROW,
        client_max_frame: 64 * 1024,
        budget: Duration::from_secs(10),
        resume: None,
        layout_sockets: None,
    }
}

fn open_as(fx: &Fixture, credentials: &Credentials<'_>) -> lattice_client::Session<Stream> {
    let string = connection(&format!("host={} dbname=db", fx.sock.display())).expect("the string");
    lattice_client::open(&string, credentials, &client_options()).expect("the session")
}

/// A session over the Unix socket as the peer — `alice`, every scope at
/// the database by the UDS map.
fn peer(fx: &Fixture) -> lattice_client::Session<Stream> {
    open_as(fx, &Credentials::Peer)
}

/// A session by SCRAM as `user`.
fn as_user(fx: &Fixture, user: &str, password: &str) -> lattice_client::Session<Stream> {
    open_as(
        fx,
        &Credentials::Password {
            username: user,
            password,
            binding: None,
        },
    )
}

/// A SCRAM rule on the UDS listener, for one subject and the ceiling named.
fn a_rule(subject: &str, ceiling: &[&str]) -> PolicyRule {
    PolicyRule {
        listener: "uds".into(),
        database: "db".into(),
        subject_pattern: subject.into(),
        source: "any".into(),
        tls_state: TlsState::Any,
        methods: vec![AuthMethod::ScramSha256],
        scope_bound: ceiling.iter().map(|s| s.to_string()).collect(),
    }
}

/// Every scope but `administer`.
const NO_ADMINISTER: [&str; 4] = [
    "read_subtree",
    "write_structure",
    "write_attribute",
    "invoke_action",
];

fn engine_of(rules: Vec<PolicyRule>, verifiers: &[(&str, &str)]) -> AuthEngine {
    let mut engine = AuthEngine::new(PolicyTable { rules });
    for (user, password) in verifiers {
        engine.set_verifier(user, password);
    }
    engine.nonce_fn = test_nonce;
    engine
}

/// Grants made in the fixture's database before the listener starts.
fn granted(fx: &Fixture, grants: &[(&str, &str)]) {
    let (mut kernel, _) = Kernel::open(&fx.dir, fx.options.clone()).expect("open the fixture");
    for (role, who) in grants {
        grant(&mut kernel, role, who);
    }
    kernel.close().expect("close");
}

/// Kernel options whose automatic checkpoint is due after every unit: the
/// journal is past its trigger at once (SPEC-03 §9.13).
fn checkpoint_after_every_unit() -> lattice_tx::KernelOptions {
    let mut options = options();
    options.limits.checkpoint_journal_bytes = 1;
    options
}

/// The session is ended and the database is back in the test's hands.
fn finished(handle: ServeHandle, session: lattice_client::Session<Stream>) -> Kernel {
    session.bye().expect("BYE");
    handle.shutdown().expect("the database back")
}

// -- typed requests, as a test sends them ---------------------------------------

fn schema(session: &mut lattice_client::Session<Stream>, ops: Vec<SchemaOp>) {
    let reply = Request::SchemaTxn { ops }
        .send_with(session)
        .expect("SCHEMA_TXN");
    assert!(ack_of(&reply).expect("the ACK").schema_epoch.is_some());
}

/// The one view the tests declare: tasks by state.
fn task_state_index() -> SchemaOp {
    SchemaOp::CreateIndex(IndexDef {
        key: key("idx_task_state"),
        kind: IndexKind::ByState {
            type_key: key("task"),
        },
    })
}

fn create(
    session: &mut lattice_client::Session<Stream>,
    node_type: &str,
    parent: Option<u32>,
    title: &str,
) -> u32 {
    let reply = Request::CreateNode {
        graph: "pm".into(),
        node_type: node_type.into(),
        parent,
        attrs: vec![("title".into(), Value::str(title).expect("a string"))],
    }
    .send_with(session)
    .expect("CREATE_NODE");
    created_node(&reply).expect("the node")
}

fn action(session: &mut lattice_client::Session<Stream>, node: u32, transition: &str) -> Ack {
    let reply = Request::Action {
        node,
        transition: transition.into(),
        actor: Actor::Human,
        payload: None,
    }
    .send_with(session)
    .unwrap_or_else(|e| panic!("ACTION `{transition}` on {node}: {e}"));
    ack_of(&reply).expect("the ACK")
}

/// Rows of `log` (I64), the first at key `skip` when it is not zero.
fn append(
    session: &mut lattice_client::Session<Stream>,
    node: u32,
    skip: u32,
    values: &[i64],
) -> Ack {
    let rows: Vec<Row> = values
        .iter()
        .enumerate()
        .map(|(i, value)| Row {
            k_skip: if i == 0 { skip } else { 0 },
            cells: vec![("log".into(), Value::I64(*value))],
        })
        .collect();
    let reply = Request::RowAppend {
        node,
        table_set: "task_table".into(),
        rows,
    }
    .send_with(session)
    .expect("ROW_APPEND");
    ack_of(&reply).expect("the ACK")
}

fn state_over_wire(session: &mut lattice_client::Session<Stream>, node: u32) -> Option<String> {
    match session.read(TypedRead::Node { node }).expect("NODE_READ") {
        TypedAnswer::Node(read) => read.state,
        other => panic!("NODE_READ answered {other:?}"),
    }
}

/// A column cursor over `attr`, narrowed by the `by_state` view: tasks of
/// `node_type` in `state`. The cursor's id.
fn by_state(
    session: &mut lattice_client::Session<Stream>,
    attr: &str,
    node_type: &str,
    state: &str,
) -> u32 {
    let mut map = TlvMap::new();
    map.put_str(rt::ATTR, attr);
    map.put(rt::INDEX, vec![0]);
    map.put_str(rt::TYPE_KEY, node_type);
    map.put_str(rt::STATE, state);
    let reply = session
        .request(FrameType::CursorOpen, map)
        .expect("CURSOR_OPEN");
    let t = decode(&reply);
    u32::try_from(t.get_u64(rt::CURSOR_ID).expect("a cursor id")).expect("a cursor id")
}

/// Every page of a column cursor, drained: the node of each of its rows.
fn nodes_of(session: &mut lattice_client::Session<Stream>, cursor: u32) -> Vec<u32> {
    let mut out = Vec::new();
    loop {
        let mut map = TlvMap::new();
        map.put_u64(rt::CURSOR_ID, u64::from(cursor));
        let frame = session
            .request(FrameType::CursorFetch, map)
            .expect("CURSOR_FETCH");
        let (header, batches) = arrow_of(&frame);
        let batch = &batches[0][0];
        let nodes = batch.column(0).as_primitive::<UInt32Type>();
        out.extend((0..batch.num_rows()).map(|i| nodes.value(i)));
        if !flag(&header, A_MORE) {
            return out;
        }
    }
}

fn close(session: &mut lattice_client::Session<Stream>, cursor: u32) {
    let mut map = TlvMap::new();
    map.put_u64(rt::CURSOR_ID, u64::from(cursor));
    session
        .request(FrameType::CursorClose, map)
        .expect("CURSOR_CLOSE");
}

// -- the tests ------------------------------------------------------------------

/// PARAMS says the product's version the host runs and the protocol's
/// minor — what a client's `status` prints, and what says which frames
/// the host has (SPEC-02 §12.54, DEC-44).
#[test]
fn params_carry_the_product_s_version_and_the_minor() {
    let fx = database("operator-params");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let session = peer(&fx);
    let params = session.params().clone();
    assert_eq!(
        params.server_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION")),
        "the one version the workspace carries"
    );
    assert_eq!((params.major(), params.minor()), (1, 1));
    // The frame carries the tag itself.
    let mut conn = Conn::uds(&fx.sock);
    let raw = hello(&mut conn, PIPELINE, 64 * 1024);
    assert_eq!(
        raw.get_str(op::SERVER_VERSION),
        Some(env!("CARGO_PKG_VERSION"))
    );
    drop(conn);
    drop(session);
    handle.shutdown().expect("the database back");
}

/// STATUS is any authenticated session's, and says what the kernel holds —
/// the database's standing, the automatic checkpoints among it, and the
/// session's own facts: its open cursors, its explicit txn (open, ended by
/// a failure, none), the index's hits.
#[test]
fn status_answers_the_standing_and_the_session_s_own_facts() {
    let fx = database_with("operator-status", checkpoint_after_every_unit());
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    let session_id = session.session_id();

    schema(&mut session, vec![task_state_index()]);
    let project = create(&mut session, "project", None, "P");

    // Each unit takes its automatic checkpoint here: one more of them, the
    // standing moved by one, the journal counted from that checkpoint.
    let first = session.status().expect("STATUS asks for no scope");
    assert!(first.auto_checkpoints > 0, "{first:?}");
    assert_eq!(first.checkpoint_failures, 0);
    let task = create(&mut session, "task", Some(project), "a");
    let second = session.status().expect("STATUS");
    assert_eq!(second.auto_checkpoints, first.auto_checkpoints + 1);
    assert_eq!(second.generation, first.generation + 1);
    assert_eq!(second.snapshot_id, first.snapshot_id + 1);
    assert_eq!(
        second.journal_bytes_since_checkpoint, 0,
        "nothing is journaled since that checkpoint"
    );

    action(&mut session, task, "start");
    let before = session.status().expect("STATUS");
    assert_eq!(before.txn, StandingTxn::None);
    assert_eq!(before.cursors_open, 0, "nothing is open");
    // A cursor is the session's while it is open — and a read served by a
    // declared view is a hit, never a scan.
    let cursor = by_state(&mut session, "title", "task", "running");
    let during = session.status().expect("STATUS");
    assert_eq!(during.cursors_open, 1);
    assert_eq!(during.index_hits, before.index_hits + 1);
    assert_eq!(during.index_scans, before.index_scans);
    assert_eq!(during.last_lsn, before.last_lsn, "a read moves no LSN");
    close(&mut session, cursor);
    assert_eq!(
        session.status().expect("STATUS").cursors_open,
        0,
        "a closed cursor is not open"
    );

    // The session's explicit txn: open; ended by a failing command until
    // the session ends it by name (DEC-53); then none.
    Request::Txn(Txn::Begin)
        .send_with(&mut session)
        .expect("TXN_BEGIN");
    assert_eq!(session.status().expect("STATUS").txn, StandingTxn::Open);
    let failed = Request::Action {
        node: task,
        transition: "complete".into(),
        actor: Actor::Human,
        payload: None,
    }
    .send_with(&mut session)
    .expect_err("`complete` needs an amount");
    assert!(
        matches!(failed, ClientError::Refused { .. }),
        "a refusal: {failed}"
    );
    assert_eq!(
        session.status().expect("STATUS").txn,
        StandingTxn::Ended,
        "a failed command ends the txn, until the session ends it by name"
    );
    // "Ended" is a fact about what runs next: nothing does.
    let behind = Request::AttrSet {
        node: task,
        attr: "title".into(),
        value: Value::str("late").expect("a string"),
    }
    .send_with(&mut session)
    .expect_err("nothing runs behind a failed command");
    assert!(
        matches!(
            &behind,
            ClientError::Refused { hint, .. } if hint == lattice_tx::TXN_ABORTED
        ),
        "the latch names itself: {behind}"
    );
    Request::Txn(Txn::Rollback)
        .send_with(&mut session)
        .expect("TXN_ROLLBACK");
    let last = session.status().expect("STATUS");
    assert_eq!(last.txn, StandingTxn::None);

    // What STATUS said is what the kernel holds.
    let kernel = finished(handle, session);
    assert_eq!(last.database_id, kernel.database_id());
    assert_eq!(last.generation, kernel.manifest().generation);
    assert_eq!(last.snapshot_id, kernel.manifest().snapshot_id);
    assert_eq!(
        last.schema_epoch,
        kernel.state().schema.catalog.schema_epoch
    );
    assert_eq!(last.last_lsn, kernel.last_lsn());
    assert_eq!(last.logical_us, kernel.logical_us());
    assert_eq!(
        last.journal_bytes_since_checkpoint,
        kernel.journal_bytes_since_checkpoint()
    );
    let (auto, failures) = kernel.auto_checkpoints();
    assert_eq!(
        (last.auto_checkpoints, last.checkpoint_failures),
        (auto, failures)
    );
    let stats = kernel.index_stats();
    assert_eq!(
        (last.index_hits, last.index_scans),
        (stats.from_index, stats.by_scan)
    );
    assert_eq!(
        kernel.cursors_of(session_id),
        0,
        "with the session go its cursors"
    );
}

/// CHECKPOINT is one checkpoint: its report, the standing moved by exactly
/// it, the journal counted from it — and the database stands after it.
#[test]
fn checkpoint_answers_its_report_and_the_database_stands_after_it() {
    let fx = database("operator-checkpoint");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    let project = create(&mut session, "project", None, "P");
    let task = create(&mut session, "task", Some(project), "a");
    append(&mut session, task, 2, &[1, 2, 3]);

    let before = session.status().expect("STATUS");
    assert!(
        before.journal_bytes_since_checkpoint > 0,
        "commands are journaled since the last checkpoint"
    );
    let report = session.checkpoint().expect("CHECKPOINT");
    assert_eq!(
        (report.generation, report.snapshot_id),
        (before.generation + 1, before.snapshot_id + 1),
        "one checkpoint moves each by one"
    );
    assert_eq!(report.created_lsn, before.last_lsn);
    assert!(report.parts > 0, "a database with cells has parts");
    assert!(
        report.cells >= 3,
        "the three cells are among them: {}",
        report.cells
    );
    let after = session.status().expect("STATUS");
    assert_eq!(
        (after.generation, after.snapshot_id),
        (report.generation, report.snapshot_id)
    );
    assert_eq!(
        after.journal_bytes_since_checkpoint, 0,
        "the journal is counted from the checkpoint"
    );
    assert_eq!(
        after.last_lsn, before.last_lsn,
        "a checkpoint writes no journal unit"
    );

    // The database stands after it: writes land, and a reopen has all.
    append(&mut session, task, 0, &[4, 5]);
    let last = session.status().expect("STATUS");
    assert!(last.journal_bytes_since_checkpoint > 0);
    let kernel = finished(handle, session);
    assert_eq!(kernel.manifest().generation, report.generation);
    assert_eq!(kernel.manifest().parts.len() as u64, report.parts);
    assert_eq!(kernel.last_lsn(), last.last_lsn);
    let wanted: Vec<(u64, Value)> = (1..=5i64).map(|n| (n as u64 + 1, Value::I64(n))).collect();
    assert_eq!(cells(&kernel, task, "log"), wanted);
    kernel.close().expect("close");
    let (reopened, _) = Kernel::open(&fx.dir, fx.options.clone()).expect("reopen");
    assert_eq!(reopened.manifest().generation, report.generation);
    assert_eq!(reopened.last_lsn(), last.last_lsn, "the LSN continues");
    assert_eq!(cells(&reopened, task, "log"), wanted, "replayed, whole");
    reopened.close().expect("close");
}

/// REINDEX rebuilds the declared indices' views: it says how many it has
/// and how many rebuilds this state has seen — and a rebuilt view answers.
#[test]
fn reindex_answers_its_views_and_counts_the_rebuild() {
    let fx = database("operator-reindex");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    schema(&mut session, vec![task_state_index()]);
    let project = create(&mut session, "project", None, "P");
    let running = create(&mut session, "task", Some(project), "a");
    let _open = create(&mut session, "task", Some(project), "b");
    action(&mut session, running, "start");

    let first = session.reindex().expect("REINDEX");
    let second = session.reindex().expect("REINDEX");
    assert_eq!(
        (first.views, second.views),
        (1, 1),
        "one IndexDef is declared"
    );
    assert_eq!(second.rebuilds, first.rebuilds + 1, "each is one rebuild");

    // The rebuilt view answers what it holds — from the index.
    let hits = session.status().expect("STATUS").index_hits;
    let cursor = by_state(&mut session, "title", "task", "running");
    assert_eq!(
        session.status().expect("STATUS").index_hits,
        hits + 1,
        "served from the view"
    );
    assert_eq!(nodes_of(&mut session, cursor), vec![running]);
    close(&mut session, cursor);

    let kernel = finished(handle, session);
    let indices = kernel.state().indices();
    assert_eq!(indices.views().len() as u64, second.views);
    assert_eq!(indices.rebuilds(), second.rebuilds);
}

/// A session that lacks `administer` — by its ceiling or by its grant — is
/// refused FORBIDDEN, naming the scope and whose lack it is; STATUS still
/// answers; and every refusal is journaled as a denied read's is: an AUTHZ
/// record, a unit of its own. Nothing of what was refused happened.
#[test]
fn a_session_without_administer_is_refused_by_name_and_the_refusal_is_journaled() {
    let fx = database("operator-refused");
    // `bob` holds the grant and not the ceiling; `carol` the ceiling and
    // not the grant.
    granted(&fx, &[("all_scopes", "bob"), ("writer", "carol")]);
    let engine = engine_of(
        vec![a_rule("bob", &NO_ADMINISTER), a_rule("carol", &["all"])],
        &[("bob", "pw"), ("carol", "pw")],
    );
    let handle = start(&fx, Tune::default(), engine, false);
    let mut said = Vec::new();
    for (who, lacks, words) in [
        ("bob", "the session's ceiling does not hold it", "ceiling"),
        ("carol", "no grant covering", "grant"),
    ] {
        let mut session = as_user(&fx, who, "pw");
        assert_eq!(
            session.status().expect("STATUS asks for no scope").txn,
            StandingTxn::None
        );
        let refused = [
            ("CHECKPOINT", session.checkpoint().err()),
            ("REINDEX", session.reindex().err()),
            ("ADVANCE_TIME", session.advance_time(1_000).err()),
        ];
        for (verb, refused) in refused {
            let Some(refused) = refused else {
                panic!("{verb} was not refused")
            };
            let ClientError::Refused { code, hint, detail } = refused else {
                panic!("{verb}: {refused:?}")
            };
            assert_eq!(code, codes::FORBIDDEN, "{verb}: {hint} — {detail}");
            assert!(
                hint.contains("`administer`"),
                "{verb} names the scope: {hint} — {detail}"
            );
            assert!(
                detail.contains(words),
                "{verb} does not say it is the {lacks}: {detail}"
            );
            said.push((who, verb));
        }
        drop(session);
    }
    assert_eq!(
        said,
        vec![
            ("bob", "CHECKPOINT"),
            ("bob", "REINDEX"),
            ("bob", "ADVANCE_TIME"),
            ("carol", "CHECKPOINT"),
            ("carol", "REINDEX"),
            ("carol", "ADVANCE_TIME"),
        ]
    );

    // Nothing of it happened.
    let kernel = handle.shutdown().expect("the database back");
    assert_eq!(kernel.logical_us(), 0, "a refused word moves no time");
    assert_eq!(
        kernel.manifest().generation,
        1,
        "a refused CHECKPOINT takes none"
    );
    let units = journal_units(&fx.dir);
    let denies: Vec<Vec<RecordData>> = units
        .into_iter()
        .filter(|unit| matches!(unit.first(), Some(RecordData::Authz { allow: false, .. })))
        .collect();
    assert_eq!(denies.len(), 6, "one unit of one record per refusal");
    for (unit, (who, verb)) in denies.iter().zip(&said) {
        assert_eq!(unit.len(), 1, "a deny is a unit of one record");
        let RecordData::Authz {
            subject,
            allow,
            command,
            scopes,
            targets,
            missing,
        } = &unit[0]
        else {
            panic!("{unit:?}")
        };
        assert!(!*allow);
        assert_eq!((subject.as_str(), command.as_str()), (*who, *verb));
        assert_eq!(scopes, &vec!["administer".to_string()]);
        assert_eq!(targets, &vec!["the database".to_string()]);
        assert_eq!(missing.as_deref(), Some("administer"));
    }
}

/// An operator's word on journal time: monotone, never inside an explicit
/// txn, and every deadline on the way fires in the word's own unit — the
/// ACK lists them in firing order, and the watches hear them.
#[test]
fn an_operators_advance_time_moves_journal_time_and_fires_what_is_due() {
    let fx = database("operator-time");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    // `escalate` within 20 ms of `running`, else `fail` fires.
    schema(
        &mut session,
        vec![SchemaOp::AddTransition(
            Transition::new(
                key("escalate"),
                key("task_flow"),
                key("running"),
                key("done"),
                Vec::new(),
                vec![ActorClass::Human],
                None,
                TransitionTiming {
                    lag_ms: None,
                    deadline_ms: Some(20),
                    on_deadline: Some(key("fail")),
                },
                Vec::new(),
            )
            .expect("shape"),
        )],
    );
    let project = create(&mut session, "project", None, "P");
    let first = create(&mut session, "task", Some(project), "a");
    let second = create(&mut session, "task", Some(project), "b");
    let watch = session
        .request(FrameType::WatchSub, TlvMap::new())
        .expect("WATCH_SUB");
    assert_eq!(watch.frame_type, FrameType::Ack);
    assert_eq!(session.status().expect("STATUS").logical_us, 0);

    // The first deadline is armed at 0 µs and falls due at 20 ms.
    action(&mut session, first, "start");
    assert_eq!(
        session.advance_time(10_000).expect("ADVANCE_TIME"),
        Advanced {
            to_us: 10_000,
            fired: vec![],
        }
    );
    assert_eq!(
        state_over_wire(&mut session, first).as_deref(),
        Some("running")
    );
    // The second is armed at 10 ms and falls due at 30 ms.
    action(&mut session, second, "start");
    session
        .poll(Duration::from_millis(200))
        .expect("the earlier events");
    session.events();

    let advanced = session.advance_time(1_000_000).expect("ADVANCE_TIME");
    assert_eq!(advanced.to_us, 1_000_000);
    assert_eq!(
        advanced.fired,
        vec![(first, "fail".to_string()), (second, "fail".to_string())],
        "every deadline on the way, in firing order"
    );
    assert_eq!(
        state_over_wire(&mut session, first).as_deref(),
        Some("failed")
    );
    assert_eq!(
        state_over_wire(&mut session, second).as_deref(),
        Some("failed")
    );
    assert_eq!(
        session.status().expect("STATUS").logical_us,
        1_000_000,
        "STATUS says where the word left time"
    );
    // The watches heard both firings.
    session
        .poll(Duration::from_millis(200))
        .expect("the events");
    // Each firing is one action event — `fail`, by the timer.
    let mut fired: Vec<(u32, String)> = session
        .events()
        .into_iter()
        .filter(|event| event.get(EVENT_KIND).and_then(|k| k.first()) == Some(&KIND_ACTION))
        .filter_map(|event| {
            let node = <[u8; 4]>::try_from(event.get(EVENT_NODE)?).ok()?;
            Some((
                u32::from_le_bytes(node),
                event.get_str(EVENT_TRANSITION)?.to_string(),
            ))
        })
        .collect();
    fired.sort();
    assert_eq!(fired, vec![(first, "fail".into()), (second, "fail".into())]);

    // Monotone: at or before now is refused, and nothing moves.
    for back in [1_000_000, 999_999, 0] {
        let refused = session.advance_time(back).expect_err("NOT_MONOTONE");
        assert!(
            refused.is_refused(codes::NOT_MONOTONE),
            "{back} µs: {refused}"
        );
    }
    assert_eq!(session.status().expect("STATUS").logical_us, 1_000_000);
    // Never inside an explicit txn: refused, and the refusal ends it (DEC-53).
    Request::Txn(Txn::Begin)
        .send_with(&mut session)
        .expect("TXN_BEGIN");
    let inside = session
        .advance_time(2_000_000)
        .expect_err("time never joins a txn");
    assert!(inside.is_refused(codes::INVALID_KEY), "{inside}");
    assert_eq!(session.status().expect("STATUS").txn, StandingTxn::Ended);
    assert_eq!(session.status().expect("STATUS").logical_us, 1_000_000);
    Request::Txn(Txn::Rollback)
        .send_with(&mut session)
        .expect("TXN_ROLLBACK");

    let kernel = finished(handle, session);
    assert_eq!(kernel.logical_us(), 1_000_000, "the journal holds the word");
    assert_eq!(state_of(&kernel, first), "failed");
    assert_eq!(state_of(&kernel, second), "failed");
}

/// ROW_APPEND's ACK says where the rows landed: the first key written and
/// how many — and they are there, on the node's one key axis (SPEC-02
/// §12.55, DEC-45).
#[test]
fn an_appends_ack_names_the_first_key_and_how_many_rows() {
    let fx = database("operator-append");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    let project = create(&mut session, "project", None, "P");
    let task = create(&mut session, "task", Some(project), "a");

    let ack = append(&mut session, task, 2, &[1, 2, 3]);
    assert_eq!(ack.node, Some(task));
    assert_eq!(
        ack.appended,
        Some(Appended {
            first_k: 2,
            count: 3
        })
    );
    assert_eq!(ack.acted, None, "an append is no action");
    assert_eq!(ack.advanced, None);
    // The axis is the node's: the next rows land after its last key.
    let ack = append(&mut session, task, 0, &[4, 5]);
    assert_eq!(
        ack.appended,
        Some(Appended {
            first_k: 5,
            count: 2
        })
    );

    let kernel = finished(handle, session);
    let wanted: Vec<(u64, Value)> = vec![
        (2, Value::I64(1)),
        (3, Value::I64(2)),
        (4, Value::I64(3)),
        (5, Value::I64(4)),
        (6, Value::I64(5)),
    ];
    assert_eq!(
        cells(&kernel, task, "log"),
        wanted,
        "the ACK named what landed"
    );
}

/// ACTION's ACK says where the node came from, what an effect spawned and
/// which siblings it cancelled (SPEC-02 §12.55, DEC-45) — and each is a
/// fact in the database.
#[test]
fn an_actions_ack_carries_where_it_came_from_what_it_spawned_and_what_it_cancelled() {
    let fx = database("operator-action");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    // `win` cancels the acting task's XOR siblings.
    schema(
        &mut session,
        vec![SchemaOp::AddTransition(
            Transition::new(
                key("win"),
                key("task_flow"),
                key("running"),
                key("done"),
                Vec::new(),
                vec![ActorClass::Human],
                None,
                TransitionTiming::default(),
                vec![Effect::CancelSiblings],
            )
            .expect("shape"),
        )],
    );
    let project = create(&mut session, "project", None, "P");

    // A spawn: `spawn_sub` makes a subtask under the acting task.
    let parent = create(&mut session, "task", Some(project), "parent");
    let ack = action(&mut session, parent, "spawn_sub");
    assert_eq!(ack.node, Some(parent));
    assert_eq!(ack.state.as_deref(), Some("running"));
    let acted = ack.acted.clone().expect("ACTION says where it came from");
    assert_eq!(acted.from, "open");
    assert_eq!(acted.cancelled, vec![]);
    assert_eq!(acted.spawned.len(), 1);
    let spawned = acted.spawned[0];
    match session
        .read(TypedRead::Node { node: spawned })
        .expect("NODE_READ")
    {
        TypedAnswer::Node(read) => {
            assert_eq!(read.type_key.as_deref(), Some("subtask"));
            assert_eq!(read.parent, Some(parent));
        }
        other => panic!("NODE_READ answered {other:?}"),
    }
    assert_eq!(ack.appended, None);
    assert_eq!(ack.advanced, None);

    // A cancellation: two running branches of one decision node.
    let first = create(&mut session, "task", Some(project), "first");
    let second = create(&mut session, "task", Some(project), "second");
    for task in [first, second] {
        action(&mut session, task, "start");
        Request::Link {
            src: project,
            dst: task,
            kind: lattice_engine::dispatch::kinds::XOR,
            aux: 0,
            guard: None,
        }
        .send_with(&mut session)
        .expect("LINK");
    }
    let ack = action(&mut session, first, "win");
    assert_eq!(ack.node, Some(first));
    assert_eq!(ack.state.as_deref(), Some("done"));
    assert_eq!(
        ack.acted,
        Some(Acted {
            from: "running".into(),
            spawned: vec![],
            cancelled: vec![(
                second,
                format!("cancel_siblings: superseded by NodeId({first})"),
            )],
        })
    );
    assert_eq!(
        state_over_wire(&mut session, second).as_deref(),
        Some("failed"),
        "the cancelled sibling made its motion"
    );

    let kernel = finished(handle, session);
    assert!(kernel.state().arrays().is_alive(NodeId(spawned)));
    assert_eq!(state_of(&kernel, second), "failed");
    assert_eq!(state_of(&kernel, first), "done");
}

/// The database lifecycle is the Host's (DEC-44, DEC-54). A listener
/// started without a registry — `serve` in a process that carries none —
/// authorizes the verb first, at the session's database, and then refuses
/// it `INTERNAL`, naming the frame and what it lacks; an allow writes
/// nothing. A session without `administer` is refused before that, by the
/// kernel's gate; a request without its `key` is refused before either.
#[test]
fn a_listener_without_a_registry_refuses_the_database_lifecycle_by_name() {
    let fx = database("operator-lifecycle");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let mut session = peer(&fx);
    let before = session.status().expect("STATUS").last_lsn;
    for (verb, asked) in [
        ("DATABASE_LIST", session.database_list().err()),
        ("DATABASE_STATUS", session.database_status("db").err()),
        ("DATABASE_CREATE", session.database_create("another").err()),
        ("DATABASE_DROP", session.database_drop("db").err()),
    ] {
        let ClientError::Refused { code, hint, detail } = asked.expect(verb) else {
            panic!("{verb} was not refused")
        };
        assert_eq!(code, codes::INTERNAL, "{verb}");
        assert_eq!(hint, verb, "the refusal names its frame");
        assert!(
            detail.starts_with("this listener was started without a Host's registry"),
            "{verb}: {detail}"
        );
    }
    assert_eq!(
        session.status().expect("STATUS").last_lsn,
        before,
        "an allow writes nothing, and nothing was created or dropped"
    );

    // A request without the key its frame carries: refused before anything
    // is authorized.
    let id = session
        .send(FrameType::DatabaseCreate, &mut TlvMap::new())
        .expect("sent");
    let reply = session.reply_frame().expect("the reply");
    let (code, hint, detail) = error_of(&reply);
    assert_eq!(
        decode(&reply).get_u64(REQUEST_ID),
        Some(id),
        "the id echoes"
    );
    assert_eq!(code, codes::INVALID_KEY);
    assert_eq!(hint, "DATABASE_CREATE");
    assert_eq!(
        detail,
        "the request carries no `key`: it names the database"
    );

    // The kernel's gate is every listener's: a ceiling without `administer`
    // is refused there first — journaled, as a denied read's.
    drop(session);
    drop(handle.shutdown().expect("the database back"));
    granted(&fx, &[("all_scopes", "bob")]);
    let handle = start(
        &fx,
        Tune::default(),
        engine_of(vec![a_rule("bob", &NO_ADMINISTER)], &[("bob", "pw")]),
        false,
    );
    let mut bob = as_user(&fx, "bob", "pw");
    for asked in [
        bob.database_list().err(),
        bob.database_status("db").err(),
        bob.database_create("another").err(),
        bob.database_drop("db").err(),
    ] {
        let ClientError::Refused { code, hint, detail } = asked.expect("refused") else {
            panic!("not refused")
        };
        assert_eq!(code, codes::FORBIDDEN, "{hint} — {detail}");
        assert!(
            detail.contains("the session's ceiling does not hold it"),
            "{detail}"
        );
    }
    // The frame's own fault comes before any gate: a keyless request is
    // `INVALID_KEY` for bob too — not a denial, and none is journaled.
    let id = bob
        .send(FrameType::DatabaseCreate, &mut TlvMap::new())
        .expect("sent");
    let reply = bob.reply_frame().expect("the reply");
    let (code, hint, _) = error_of(&reply);
    assert_eq!(decode(&reply).get_u64(REQUEST_ID), Some(id));
    assert_eq!(
        (code, hint.as_str()),
        (codes::INVALID_KEY, "DATABASE_CREATE")
    );
    drop(bob);
    let kernel = handle.shutdown().expect("the database back");
    let denies = journal_units(&fx.dir)
        .into_iter()
        .filter(|unit| matches!(unit.first(), Some(RecordData::Authz { allow: false, .. })))
        .count();
    assert_eq!(
        denies, 4,
        "one denial per verb, journaled before any registry"
    );
    kernel.close().expect("close");
}
