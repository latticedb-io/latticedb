//! WPT-1.1 in its full form (SPEC-02 §1; TASKS.md T-514): ONE client at
//! three reach distances — library calls, a Unix socket, TCP with TLS. The
//! same commands over each leave the same journal: each unit's records, by
//! LSN and by kind. The wire's two legs are `lattice-client` itself.

#![allow(dead_code)]

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use lattice_client::connect::parse as connection;
use lattice_client::{Credentials, Options, Request, Stream};
use lattice_tx::Subject;
use lattice_validate::RequiredScope;

/// What the journal holds: per unit, each record's LSN and kind.
fn shape(dir: &std::path::Path) -> Vec<Vec<(u64, String)>> {
    let mut out = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != lattice_storage::journal::RecordKind::Commit)
                .map(|r| {
                    let kind = format!(
                        "{:?}/{:?}",
                        r.kind,
                        std::mem::discriminant(
                            &Record::decode(r.kind, &r.payload).expect("decodes").data,
                        )
                    );
                    (r.lsn, kind)
                })
                .collect(),
        );
    })
    .expect("the journal recovers");
    out
}

fn client_options() -> Options {
    Options {
        capabilities: lattice_wire::handshake::Capabilities::WATCH
            | lattice_wire::handshake::Capabilities::PIPELINE,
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
        channel_binding: false,
    }
}

/// The workload over the wire, by `lattice-client`.
fn by_wire(mut session: lattice_client::Session<Stream>) {
    let root =
        Request::create_node(&mut session, "pm", "project", None).expect("the first project");
    session
        .call(Request::AttrSet {
            node: root,
            attr: "title".into(),
            value: Value::str("one").expect("title"),
        })
        .expect("the first title");
    let child =
        Request::create_node(&mut session, "pm", "task", Some(root)).expect("the task under it");
    session
        .call(Request::AttrSet {
            node: child,
            attr: "title".into(),
            value: Value::str("two").expect("title"),
        })
        .expect("the second title");
    session
        .call(Request::Action {
            node: root,
            transition: "start".into(),
            actor: "human".into(),
        })
        .expect("the action");
    assert_eq!(
        session.ping().expect("a PING answered"),
        6,
        "the nonce comes back"
    );
    session.bye().expect("BYE");
}

/// The same workload through library calls.
fn by_library(fx: &Fixture) {
    let mut kernel = opened(fx);
    // The same subject the wire's legs authenticate as, checked against the
    // catalog's grants as every wire session is (SPEC-02 §12.18): the
    // authorization of each command is journaled on both sides.
    let who = Subject::scoped(
        "alice",
        vec![
            RequiredScope::ReadSubtree,
            RequiredScope::WriteStructure,
            RequiredScope::WriteAttribute,
            RequiredScope::InvokeAction,
            RequiredScope::Administer,
        ],
    );
    let create = |kernel: &mut Kernel, parent| match kernel
        .execute(
            0,
            &who,
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent,
                attrs: Vec::new(),
            },
        )
        .expect("create")
    {
        lattice_tx::Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    let root = create(&mut kernel, None);
    kernel
        .execute(
            0,
            &who,
            &Command::AttrSet {
                node: root,
                attr: key("title"),
                value: Value::str("one").expect("title"),
            },
        )
        .expect("the first title");
    let child = match kernel
        .execute(
            0,
            &who,
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("task"),
                parent: Some(root),
                attrs: Vec::new(),
            },
        )
        .expect("create")
    {
        lattice_tx::Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    kernel
        .execute(
            0,
            &who,
            &Command::AttrSet {
                node: child,
                attr: key("title"),
                value: Value::str("two").expect("title"),
            },
        )
        .expect("the second title");
    kernel
        .execute(
            0,
            &who,
            &Command::Action {
                node: root,
                transition: key("start"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect("the action");
    kernel.close().expect("close");
}

/// The three distances leave the same journal.
#[test]
fn one_client_at_three_reach_distances_leaves_the_same_journal() {
    let library = database("wpt-1-1-library");
    by_library(&library);

    let uds = database("wpt-1-1-uds");
    let handle = start(&uds, Tune::default(), uds_peer_engine(), false);
    let string = connection(&format!("host={} dbname=db", uds.sock.display())).expect("the string");
    let session = lattice_client::open(&string, &Credentials::Peer, &client_options())
        .expect("the session over the Unix socket");
    by_wire(session);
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
    let session = lattice_client::open(
        &string,
        &Credentials::Password {
            username: "alice",
            password: "pw",
            channel_binding: false,
        },
        &client_options(),
    )
    .expect("the session over TLS");
    by_wire(session);
    handle.shutdown().expect("kernel back");

    let wanted = shape(&library.dir);
    assert!(!wanted.is_empty(), "the library distance wrote a journal");
    assert_eq!(
        shape(&uds.dir),
        wanted,
        "the Unix socket leaves the same journal"
    );
    assert_eq!(
        shape(&tcp.dir),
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

/// Channel binding (§4, §12.31): under TLS the exchange may bind the channel
/// (`scram_sha_256_plus`, `p=tls-server-end-point`), and the server's proof
/// is still checked. Asked without TLS, it is refused before anything
/// connects.
#[test]
fn the_exchange_may_bind_the_tls_channel() {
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
    let bound = Credentials::Password {
        username: "alice",
        password: "pw",
        channel_binding: true,
    };
    let mut session = lattice_client::open(&string, &bound, &client_options())
        .expect("the bound exchange completes");
    session.ping().expect("a PING answered");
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
    let refused = lattice_client::open(&string, &bound, &client_options())
        .err()
        .expect("no channel to bind");
    assert!(
        matches!(refused, lattice_client::ClientError::Config(_)),
        "{refused}"
    );
    handle.shutdown().expect("kernel back");
}

/// A chain to another CA is not a chain to the CA the client trusts.
#[test]
fn a_chain_to_another_ca_is_refused_under_verify_ca() {
    let fx = database("wpt-1-1-another-ca");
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
    let another = Pki::new();
    let another_ca = fx.dir.join("another-ca.pem");
    std::fs::write(&another_ca, another.ca.pem()).expect("the other CA's file");
    let string = connection(&format!(
        "latticedb://127.0.0.1:{}/db?tls=verify_ca&tls_ca={}",
        addr.port(),
        another_ca.display()
    ))
    .expect("the string");
    let refused = lattice_client::open(&string, &password("alice", "pw"), &client_options())
        .err()
        .expect("the chain leads to a CA the client does not trust");
    assert!(
        matches!(refused, lattice_client::ClientError::Tls(_)),
        "{refused}"
    );
    handle.shutdown().expect("kernel back");
}

/// The grant is renewed as it is spent: two hundred replies, more than READY
/// granted. A request the server refuses comes back as the refusal.
#[test]
fn the_grant_is_renewed_and_a_refused_request_is_the_refusal() {
    let fx = database("wpt-1-1-grant");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), false);
    let string = connection(&format!("host={} dbname=db", fx.sock.display())).expect("the string");
    let mut session =
        lattice_client::open(&string, &Credentials::Peer, &client_options()).expect("the session");
    for round in 0..200 {
        session
            .ping()
            .unwrap_or_else(|e| panic!("round {round}: {e}"));
    }
    let refused = Request::create_node(&mut session, "pm", "no-such-type", None)
        .expect_err("refused by name");
    assert!(
        matches!(refused, lattice_client::ClientError::Refused { .. }),
        "{refused}"
    );
    session.bye().expect("BYE");
    handle.shutdown().expect("kernel back");
}
