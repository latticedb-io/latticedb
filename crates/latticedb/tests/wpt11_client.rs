//! WPT-1.1 in its full form (SPEC-02 §1; TASKS.md T-514): ONE client at
//! three reach distances — library calls, a Unix socket, TCP with TLS. The
//! same commands over each leave the same journal: each unit's records, by
//! LSN and by kind. The wire's two legs are `lattice-client` itself.

#![allow(dead_code)]

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use lattice_client::connect::parse as connection;
use lattice_client::{Credentials, Options};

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

/// A password's credentials, plain SCRAM.
fn password<'a>(user: &'a str, password: &'a str) -> Credentials<'a> {
    Credentials::Password {
        username: user,
        password,
        binding: None,
    }
}

/// The one workload WPT-1.1 runs at every reach distance, and what it
/// reads back. Every class §7 is in it: a create with a parent, the two
/// appends, an edge of two kinds (a GUARD's parameters with it), two
/// actions, a transaction that commits and one that fails, a grant and its
/// revoke, a schema txn, a delete and an unlink; then a node's detail and
/// a snapshot, read back typed (§8). The nodes take the ids 0, 1, 2, 3 in
/// this order on every distance.
mod workload {
    include!("support/workload.rs");
}

/// The three distances leave the same journal, and read the same state:
/// every command class, by `lattice-client` over the wire and through
/// library calls.
#[test]
fn one_client_at_three_reach_distances_leaves_the_same_journal() {
    let library = database("wpt-1-1-library");
    let wanted_facts = workload::by_library(&library);

    let uds = database("wpt-1-1-uds");
    let handle = start(&uds, Tune::default(), uds_peer_engine(), false);
    let string = connection(&format!("host={} dbname=db", uds.sock.display())).expect("the string");
    let mut session = lattice_client::open(&string, &Credentials::Peer, &client_options())
        .expect("the session over the Unix socket");
    let got = workload::by_wire(&mut session);
    session.bye().expect("BYE");
    assert_eq!(
        got, wanted_facts,
        "the Unix socket reads what the library reads"
    );
    handle.shutdown().expect("kernel back");

    let tcp = database("wpt-1-1-tcp");
    let pki = Pki::new();
    let ca = tcp.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &tcp,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");
    let mut session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the session over TLS");
    let got = workload::by_wire(&mut session);
    session.bye().expect("BYE");
    assert_eq!(
        got, wanted_facts,
        "TCP with TLS reads what the library reads"
    );
    handle.shutdown().expect("kernel back");

    let wanted = workload::shape(&library.dir);
    // Every command class left its unit, and each holds what it should: the
    // fixture's three, then one a command — the committed txn's one unit
    // holds both its records, the failed one nothing.
    let held: Vec<Vec<&str>> = wanted
        .iter()
        .map(|unit| {
            unit.iter()
                .map(|(_, kind)| kind.split('/').next().unwrap_or_default())
                .collect()
        })
        .collect();
    const UNITS: [&[&str]; 22] = [
        &["SchemaTxn"],
        &["SchemaTxn"],
        &["Grant"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["AddVertex", "Authz"],
        &["SetAttr", "Authz"],
        &["SetAttr", "Authz"],
        &["AppendCells", "Authz"],
        &["RowAppendBatch", "Authz"],
        &["AddEdge", "Authz"],
        &["AddEdge", "Authz"],
        &["Action", "Authz"],
        &["SetAttr", "Authz", "AppendCells", "Authz"],
        &["Grant", "Authz"],
        &["Revoke", "Authz"],
        &["SchemaTxn", "Authz"],
        &["DelVertex", "Authz"],
        &["DelEdge", "Authz"],
        &["SetAttr", "Authz"],
        &["Action", "Authz"],
    ];
    assert_eq!(
        held,
        UNITS.map(|unit| unit.to_vec()).to_vec(),
        "the workload's journal, unit by unit"
    );
    assert_eq!(
        workload::shape(&uds.dir),
        wanted,
        "the Unix socket leaves the same journal"
    );
    assert_eq!(
        workload::shape(&tcp.dir),
        wanted,
        "TCP with TLS leaves the same journal"
    );
}
/// The client's refusals are values: a wrong password, a server not trusted,
/// and a database that is not there.
#[test]
fn the_clients_refusals_are_values_that_name_the_reason() {
    let fx = database("wpt-1-1-refusals");
    let handle = start(
        &fx,
        Tune::default(),
        scram_engine(&[("alice", "pw")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let plain = connection(&format!(
        "latticedb://localhost:{}/db?tls=disable",
        addr.port()
    ))
    .expect("the string");

    // A wrong password: the server's refusal, by code.
    let refused = lattice_client::open(&plain, &password("alice", "wrong"), &client_options())
        .err()
        .expect("refused");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::AUTH_FAILED),
        "{refused}"
    );

    // A TLS state without a CA file that exists: said before anything connects.
    let missing = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_ca&tls_ca={}",
        addr.port(),
        fx.dir.join("no-such-ca.pem").display()
    ))
    .expect("the string");
    let refused = lattice_client::open(&missing, &password("alice", "pw"), &client_options())
        .err()
        .expect("refused");
    assert!(
        matches!(refused, lattice_client::ClientError::Config(_)),
        "{refused}"
    );

    // A port nobody listens on: the socket, by name.
    let nowhere = connection("latticedb://localhost:1/db?tls=disable").expect("the string");
    let refused = lattice_client::open(
        &nowhere,
        &password("alice", "pw"),
        &Options {
            budget: Duration::from_millis(300),
            ..client_options()
        },
    )
    .err()
    .expect("refused");
    assert!(
        matches!(
            refused,
            lattice_client::ClientError::Io(_) | lattice_client::ClientError::Idle { .. }
        ),
        "{refused}"
    );
    handle.shutdown().expect("kernel back");
}

/// A session resumes by its token — the same id, no second exchange; a
/// token the host no longer knows is refused by name, and a fresh session
/// follows (§12.24).
#[test]
fn a_session_resumes_by_its_token_or_starts_fresh_by_name() {
    let fx = database("wpt-1-1-resume");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");
    let options = Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE
            | lattice_wire::handshake::Capabilities::RESUME,
        ..client_options()
    };
    let first = lattice_client::open(&string, &password("alice", "pw"), &options)
        .expect("the first session");
    let id = first.session_id();
    let token = first.token().to_vec();
    assert_eq!(token.len(), 32, "a token: the RESUME capability was asked");
    // No BYE: the host keeps the session for its TTL.
    drop(first);

    let resumed = Options {
        resume: Some(token.clone()),
        ..options
    };
    let again = lattice_client::open(&string, &password("alice", "pw"), &resumed)
        .expect("the resumed session");
    assert_eq!(again.session_id(), id, "resumed: the same session");
    drop(again);

    let unknown = Options {
        resume: Some(vec![7; 32]),
        ..resumed
    };
    let fresh = lattice_client::open(&string, &password("alice", "pw"), &unknown)
        .expect("a fresh session after RESUME_EXPIRED");
    assert_ne!(
        fresh.session_id(),
        id,
        "a fresh session, not the one the token named"
    );
    fresh.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// The three TLS states verify what they say (DEC-43): `verify_full` the
/// name and the chain, `verify_ca` the chain alone, `require` nothing. The
/// host's certificate names `localhost`; by address, only the last two
/// connect.
#[test]
fn the_three_tls_states_verify_what_they_say() {
    let fx = database("wpt-1-1-tls-states");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let by_address = |state: &str| {
        connection(&format!(
            "latticedb://127.0.0.1:{}/db?tls={state}&tls_ca={}",
            addr.port(),
            ca.display()
        ))
        .expect("the string")
    };

    let refused = lattice_client::open(
        &by_address("verify_full"),
        &password("alice", "pw"),
        &client_options(),
    )
    .err()
    .expect("the address is not a name the certificate carries");
    assert!(
        matches!(refused, lattice_client::ClientError::Tls(_)),
        "{refused}"
    );

    let mut session = lattice_client::open(
        &by_address("verify_ca"),
        &password("alice", "pw"),
        &client_options(),
    )
    .expect("the chain alone is checked");
    assert!(session.ping().is_ok());
    session.bye().expect("BYE");

    let require = connection(&format!(
        "latticedb://127.0.0.1:{}/db?tls=require",
        addr.port()
    ))
    .expect("the string");
    let session = lattice_client::open(&require, &password("alice", "pw"), &client_options())
        .expect("nothing is verified");
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// While nothing is asked, `poll` answers the host's keepalive (§5): the
/// session outlives misses × interval of idleness and still answers.
#[test]
fn poll_answers_the_keepalive_while_nothing_is_asked() {
    let fx = database("wpt-1-1-poll");
    let handle = start(
        &fx,
        Tune {
            keepalive_ms: 50,
            keepalive_misses: 3,
            ..Tune::default()
        },
        uds_peer_engine(),
        false,
    );
    let string = connection(&format!("host={} dbname=db", fx.sock.display())).expect("the string");
    let mut session =
        lattice_client::open(&string, &Credentials::Peer, &client_options()).expect("the session");
    let began = std::time::Instant::now();
    let mut answered = 0;
    while began.elapsed() < Duration::from_millis(500) {
        answered += session.poll(Duration::from_millis(40)).expect("poll");
    }
    assert!(answered > 0, "the host's PINGs arrived and were answered");
    assert!(session.events().is_empty(), "nothing was watched");
    session
        .ping()
        .expect("the session is alive after 10 intervals of idleness");
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// Channel binding as DEC-52 says. Under TLS and with nothing said, the
/// bound exchange is offered and the session says it is bound — the host's
/// rule names the plain method alone and takes the bound exchange (binding
/// is optional). Said disabled, the plain exchange is offered. Without TLS
/// there is no channel to bind.
#[test]
fn the_bound_exchange_is_offered_under_tls_unless_disabled() {
    let fx = database("wpt-1-1-bound");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "pw")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");

    let mut session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("nothing said: the bound exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::Bound
    );
    session.ping().expect("a PING answered");
    session.bye().expect("BYE");

    let disabled = Credentials::Password {
        username: "alice",
        password: "pw",
        binding: Some(lattice_client::Binding::Disable),
    };
    let session = lattice_client::open(&string, &disabled, &client_options())
        .expect("said disabled: the plain exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::NotBound
    );
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");

    let plain = database("wpt-1-1-bound-plain");
    let handle = start(
        &plain,
        Tune::default(),
        scram_engine(&[("alice", "pw")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=disable",
        addr.port()
    ))
    .expect("the string");
    let session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the session");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::NotApplicable,
        "no TLS, no channel to bind"
    );
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}

/// A binding the host will not run is refused by name, apart from a failed
/// password (DEC-52 D3); the host's frames name what ran (D6).
#[test]
fn a_refused_binding_is_refused_by_name_and_the_frames_name_what_ran() {
    let fx = database("wpt-1-1-binding-refused");
    let pki = Pki::new();
    let ca = fx.dir.join("the-ca.pem");
    std::fs::write(&ca, pki.ca.pem()).expect("the CA's file");
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    // The rule admits the bound variant only.
    let mut engine = scram_engine(&[("alice", "pw")], TlsState::Require);
    engine.policy.rules[1].methods = vec![AuthMethod::ScramSha256Plus];
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    let string = connection(&format!(
        "latticedb://localhost:{}/db?tls=verify_full&tls_ca={}",
        addr.port(),
        ca.display()
    ))
    .expect("the string");

    // The plain exchange, offered to a rule that admits only the bound one.
    let plain = Credentials::Password {
        username: "alice",
        password: "pw",
        binding: Some(lattice_client::Binding::Disable),
    };
    let refused = lattice_client::open(&string, &plain, &client_options())
        .err()
        .expect("refused by name");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::CAPABILITY_MISMATCH),
        "{refused}"
    );
    assert!(
        refused.to_string().contains("SCRAM-SHA-256-PLUS"),
        "{refused}"
    );

    // A failed password stays AUTH_FAILED — apart from a refused binding.
    let refused = lattice_client::open(&string, &password("alice", "wrong"), &client_options())
        .err()
        .expect("refused");
    assert!(
        refused.is_refused(lattice_wire::commands::codes::AUTH_FAILED),
        "{refused}"
    );

    // The bound exchange is taken, and the host's frames name it.
    let session = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .expect("the bound exchange completes");
    assert_eq!(
        session.channel_binding(),
        lattice_client::ChannelBinding::Bound
    );
    session.bye().expect("BYE");
    let (mut conn, _) = tls_conn(
        addr,
        pki.client_config(None, &latticedb::tls::protocol_versions()),
        PIPELINE | WATCH,
    );
    let mut client = ScramClient::bound("alice", "pw");
    let frames = scram(&mut conn, &mut client);
    let names: Vec<String> = frames
        .iter()
        .filter(|f| f.frame_type == FrameType::Auth)
        .filter_map(|f| decode(f).get_str(AUTH_METHOD).map(str::to_string))
        .collect();
    assert_eq!(
        names,
        ["scram_sha_256_plus", "scram_sha_256_plus"],
        "the server-first and the server-final name the bound variant"
    );
    drop(conn);
    handle.shutdown().expect("kernel back");
}

/// WPT-5.5 through the crate (SPEC-02 §5): a fetch stalled on its window is
/// the slow request. A CANCEL from a control connection — the session
/// named, proved by its secret — ends it at once: the target is answered
/// `CANCELLED`, what already left stays sent, and the cursor continues from
/// there. On the session's own connection the target is answered first and
/// the CANCEL's ACK after it — data, waiting for credit like any reply. A
/// CANCEL with another session's secret is never answered.
#[test]
fn a_cancel_ends_a_stalled_fetch_from_a_control_connection_and_on_the_session() {
    use arrow::array::AsArray;
    use arrow::array::types::UInt64Type;
    use lattice_client::frame::{read_frame, send_frame};
    use lattice_client::{Request, Stream};
    use lattice_wire::control::tags as c;
    use lattice_wire::reads::arrow_tags as at;
    use lattice_wire::reads::read_tags as rt;

    let fx = database("wpt-1-1-cancel");
    let mut tune = Tune {
        // A one-frame grant: with the client renewing, one frame is always
        // allowed; with the renewals off, one page leaves and the rest
        // waits on the window. A stalled session has no credit for the
        // host's PING either, so the keepalive is set far out: the stall
        // is under test, not the budget.
        credit_frames: 1,
        cursor_window_rows: 100_000,
        keepalive_ms: 60_000,
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 22;
    let handle = start(&fx, tune, uds_peer_engine(), false);
    let string = connection(&format!("host={} dbname=db", fx.sock.display())).expect("the string");
    let mut session =
        lattice_client::open(&string, &Credentials::Peer, &client_options()).expect("the session");

    /// The next reply, within `within` — when it came is the caller's to
    /// measure.
    fn next_reply(
        session: &mut lattice_client::Session<Stream>,
        within: Duration,
    ) -> lattice_wire::frame::Frame {
        let by = std::time::Instant::now() + within;
        while !session.reply_waiting() {
            assert!(std::time::Instant::now() < by, "no reply within {within:?}");
            session.poll(Duration::from_millis(20)).expect("poll");
        }
        session.reply_frame().expect("the reply")
    }
    /// What leaves before `quiet` passes with nothing.
    fn leaving(
        session: &mut lattice_client::Session<Stream>,
        quiet: Duration,
    ) -> Vec<lattice_wire::frame::Frame> {
        let mut out = Vec::new();
        while session.poll(quiet).expect("poll") > 0 || session.reply_waiting() {
            while session.reply_waiting() {
                out.push(session.reply_frame().expect("the reply"));
            }
        }
        out
    }
    fn keys_of(page: &lattice_wire::frame::Frame) -> Vec<u64> {
        let (_, streams) = arrow_of(page);
        let batch = &streams[0][0];
        (0..batch.num_rows())
            .map(|row| batch.column(1).as_primitive::<UInt64Type>().value(row))
            .collect()
    }
    fn open_column(session: &mut lattice_client::Session<Stream>) -> u64 {
        let id = session
            .send(
                FrameType::CursorOpen,
                &mut tlv(&[(rt::ATTR, b"log".to_vec())]),
            )
            .expect("sent");
        let ack = session.reply_frame().expect("the cursor");
        assert_eq!(ack.frame_type, FrameType::Ack);
        assert_eq!(decode(&ack).get_u64(REQUEST_ID), Some(id));
        decode(&ack).get_u64(rt::CURSOR_ID).expect("a cursor id")
    }
    let fetch = |cursor: u64| tlv(&[(rt::CURSOR_ID, u64le(cursor))]);

    // A column of six thousand cells, five hundred a command.
    let project = Request::create_node(&mut session, "pm", "project", None).expect("the project");
    let task = Request::create_node(&mut session, "pm", "task", Some(project)).expect("the task");
    for from in (0..6_000u64).step_by(500) {
        let cells: Vec<(u64, Value)> = (from..from + 500)
            .map(|k| (k, Value::I64(k as i64)))
            .collect();
        Request::CellsAppend {
            node: task,
            attr: "log".into(),
            cells,
        }
        .send_with(&mut session)
        .unwrap_or_else(|e| panic!("the cells from {from}: {e}"));
    }

    // The fetch stalls: one page leaves — the window's one frame — then
    // the rest waits for credit.
    let cursor = open_column(&mut session);
    session.set_auto_renew(false);
    let target = session
        .send(FrameType::CursorFetch, &mut fetch(cursor))
        .expect("sent");
    let page = next_reply(&mut session, Duration::from_secs(2));
    assert_eq!(page.frame_type, FrameType::DataArrow);
    let sent = keys_of(&page);
    assert_eq!(
        sent,
        (0..1_083).collect::<Vec<_>>(),
        "the first page, whole"
    );
    assert!(
        leaving(&mut session, Duration::from_millis(400)).is_empty(),
        "the fetch waits on its window"
    );

    // The control connection: the CANCEL ends the fetch at once.
    let mut control = Stream::connect_unix(&fx.sock).expect("the control connection");
    let began = std::time::Instant::now();
    session
        .cancel(&mut control, target, Duration::from_secs(2))
        .expect("the CANCEL is acknowledged");
    let answer = next_reply(&mut session, Duration::from_secs(2));
    let elapsed = began.elapsed();
    assert_eq!(answer.frame_type, FrameType::Error, "{}", describe(&answer));
    let refused = lattice_client::handshake::refused(&answer).expect("the ERROR decodes");
    assert!(refused.is_refused(codes::CANCELLED), "{refused}");
    assert_eq!(
        decode(&answer).get_u64(REQUEST_ID),
        Some(target),
        "the target request is what is answered"
    );
    assert!(
        elapsed <= Duration::from_millis(100),
        "at the next safe point: {elapsed:?}"
    );
    assert!(
        leaving(&mut session, Duration::from_millis(400)).is_empty(),
        "nothing more of the fetch leaves"
    );

    // Healthy: the cursor continues from what was sent — the committed
    // prefix stays, and the column arrives whole, nothing twice.
    session.renew().expect("the renewal");
    session.set_auto_renew(true);
    let again = session
        .send(FrameType::CursorFetch, &mut fetch(cursor))
        .expect("sent");
    let mut rest = Vec::new();
    let by = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            std::time::Instant::now() < by,
            "the column's pages: {}",
            rest.len()
        );
        let mut over = false;
        for page in leaving(&mut session, Duration::from_millis(400)) {
            assert_eq!(page.frame_type, FrameType::DataArrow, "{}", describe(&page));
            let (header, _) = arrow_of(&page);
            assert_eq!(header.get_u64(REQUEST_ID), Some(again));
            rest.extend(keys_of(&page));
            over |= !flag(&header, at::MORE);
        }
        if over {
            break;
        }
    }
    assert_eq!(rest[0], 1_083, "from the cell after the page that left");
    let whole: Vec<u64> = (0..6_000).collect();
    let mut all = sent.clone();
    all.extend(&rest);
    assert_eq!(
        all, whole,
        "what left, then the rest: the whole column, in order"
    );

    // On the session's own connection: the target is answered first, then
    // the CANCEL itself — its ACK is data, and waits for credit.
    let cursor = open_column(&mut session);
    session.set_auto_renew(false);
    let target = session
        .send(FrameType::CursorFetch, &mut fetch(cursor))
        .expect("sent");
    let page = next_reply(&mut session, Duration::from_secs(2));
    assert_eq!(
        page.frame_type,
        FrameType::DataArrow,
        "one page, then the window"
    );
    let cancel_id = session.cancel_here(target).expect("the CANCEL");
    assert!(
        cancel_id > target,
        "the CANCEL's own id, taken after the target's: {cancel_id}"
    );
    let answer = next_reply(&mut session, Duration::from_secs(2));
    assert_eq!(answer.frame_type, FrameType::Error);
    assert_eq!(decode(&answer).get_u64(REQUEST_ID), Some(target));
    assert_eq!(error_of(&answer).0, codes::CANCELLED);
    session.renew().expect("the renewal");
    let ack = next_reply(&mut session, Duration::from_secs(2));
    assert_eq!(ack.frame_type, FrameType::Ack, "{}", describe(&ack));
    assert_eq!(
        decode(&ack).get_u64(REQUEST_ID),
        Some(cancel_id),
        "the CANCEL's own ACK"
    );
    assert!(
        leaving(&mut session, Duration::from_millis(400)).is_empty(),
        "nothing more of it leaves"
    );

    // Another session's secret: ignored and logged, never answered — the
    // control connection closes — and the session it named is untouched.
    let mut stranger = Stream::connect_unix(&fx.sock).expect("a connection");
    let cancel = tlv(&[
        (c::REQUEST_ID, u64le(1)),
        (c::SESSION_ID, u64le(session.session_id())),
        (c::SESSION_SECRET, vec![7u8; 32]),
        (c::TARGET_REQUEST_ID, u64le(99)),
    ]);
    send_frame(
        &mut stranger,
        &Frame::new(FrameType::Cancel, cancel.encode()),
        Duration::from_secs(2),
    )
    .expect("sent");
    assert!(
        matches!(
            read_frame(&mut stranger, 64 * 1024, Duration::from_secs(2)),
            Err(lattice_client::ClientError::Eof)
        ),
        "nothing is answered; the control connection closes"
    );
    session.renew().expect("the renewal");
    session.set_auto_renew(true);
    assert!(session.ping().is_ok(), "the session goes on");
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}
