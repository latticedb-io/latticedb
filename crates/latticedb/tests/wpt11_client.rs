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
    fn password<'a>(user: &'a str, password: &'a str) -> Credentials<'a> {
        Credentials::Password {
            username: user,
            password,
            channel_binding: false,
        }
    }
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
