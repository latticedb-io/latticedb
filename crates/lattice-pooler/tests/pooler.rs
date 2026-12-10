//! T-405 — the pooler over live sockets (SPEC-02 §12.28, §12.38 — DEC-28,
//! DEC-38): a Host behind it, clients in front of it, and the churn it
//! exists for. Each test drives the real listener through the real proxy
//! and asserts the database through the kernel.
//!
//! The Host's policy keys on source, never on the method attempted: the
//! pooler's rule names the pooler's address, and every other connection is
//! a client's.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("../../latticedb/tests/support/harness.rs");

use lattice_pooler::{Config, PoolerHandle};
use lattice_wire::tls::ClientMaterial;
use std::time::Instant;

const POOLER_TOKEN: u16 = 0x0026;
const COL_CELLS: u16 = 0x0045;
const TARGET_REQUEST_ID: u16 = 0x0025;
/// The address the pooler's connections that carry a client's handshake are
/// made from.
const POOLER_IP: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));
/// The address the pooler's own connections are made from — the ones it
/// resumes a session on. The Host's policy admits `pooler_token` from here
/// and nothing else: a rule admits one method (§4), and a client's SCRAM
/// crosses the pooler's other address.
const RESUME_IP: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 3));
const CAPS: u64 = PIPELINE | WATCH | RESUME_CAP | STARTTLS_CAP;

struct Front {
    pki: Pki,
    addr: SocketAddr,
}

/// A Host whose TCP listener carries TLS and verifies clients' certificates;
/// SCRAM is admitted from anywhere, the pooler's method from `RESUME_IP`
/// alone.
fn host(name: &str, keepalive_ms: u64, keepalive_misses: u32) -> (Fixture, ServeHandle, Front) {
    host_with(
        name,
        keepalive_ms,
        keepalive_misses,
        vec![
            PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "*".into(),
                source: RESUME_IP.to_string(),
                tls_state: TlsState::VerifyCa,
                methods: vec![AuthMethod::PoolerToken],
                scope_bound: vec!["all".into()],
            },
            PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "*".into(),
                source: "any".into(),
                tls_state: TlsState::Require,
                methods: vec![AuthMethod::ScramSha256],
                scope_bound: vec!["all".into()],
            },
        ],
    )
}

/// A Host behind a pooler of one address (§12.40): the pooler's address
/// admits both methods — the clients' SCRAM and the pooler's own credential —
/// by one rule; everyone else authenticates by SCRAM.
fn host_one_address(
    name: &str,
    keepalive_ms: u64,
    keepalive_misses: u32,
) -> (Fixture, ServeHandle, Front) {
    host_with(
        name,
        keepalive_ms,
        keepalive_misses,
        vec![
            PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "*".into(),
                source: POOLER_IP.to_string(),
                tls_state: TlsState::VerifyCa,
                methods: vec![AuthMethod::ScramSha256, AuthMethod::PoolerToken],
                scope_bound: vec!["all".into()],
            },
            PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "*".into(),
                source: "any".into(),
                tls_state: TlsState::Require,
                methods: vec![AuthMethod::ScramSha256],
                scope_bound: vec!["all".into()],
            },
        ],
    )
}

/// A Host with the rules the test chooses, over TLS that verifies clients.
fn host_with(
    name: &str,
    keepalive_ms: u64,
    keepalive_misses: u32,
    rules: Vec<PolicyRule>,
) -> (Fixture, ServeHandle, Front) {
    let fx = database(name);
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        keepalive_ms,
        keepalive_misses,
        ..Tune::default()
    };
    let mut engine = AuthEngine::new(PolicyTable { rules });
    engine.set_verifier("alice", "a");
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    (fx.clone(), handle, Front { pki, addr })
}

/// The pooler in front of the Host: UDS for its clients, TLS to the Host
/// with its own certificate — from `POOLER_IP` for a client's handshake,
/// from `RESUME_IP` to resume.
fn pooler_for(
    name: &str,
    front: &Front,
    resume_wait: Option<Duration>,
) -> (PoolerHandle, latticedb_tests::scratch::Scratch) {
    pooler_from(name, front, resume_wait, Some(RESUME_IP))
}

/// The same, saying from which address the pooler's own connections are
/// made: `None`, the same address as the clients' — one address for both.
/// The pooler's directory comes back with it (TASKS.md T-525): it holds
/// the socket, and is removed when the test that keeps it passes.
fn pooler_from(
    name: &str,
    front: &Front,
    resume_wait: Option<Duration>,
    resume_from: Option<std::net::IpAddr>,
) -> (PoolerHandle, latticedb_tests::scratch::Scratch) {
    let fx_dir = latticedb_tests::scratch::Scratch::made(&format!("{name}-pooler"));
    let (cert, key) = front.pki.client("pooler", &[]);
    let started = lattice_pooler::start(Config {
        listen_uds: Some(fx_dir.join("pool.sock")),
        listen_tcp: None,
        listen_tls: None,
        upstream_address: front.addr,
        upstream_local_address: Some(POOLER_IP),
        upstream_resume_local_address: resume_from,
        upstream_server_name: "localhost".into(),
        upstream_tls: ClientMaterial {
            roots: vec![front.pki.ca.der().clone()],
            chain: vec![cert.der().clone()],
            key: Some(rustls::pki_types::PrivateKeyDer::Pkcs8(
                key.serialize_der().into(),
            )),
        },
        handshake_budget: Duration::from_secs(10),
        reconnect_interval: Duration::from_millis(20),
        resume_wait,
        max_clients: 64,
        max_frame_bytes: lattice_wire::frame::DEFAULT_MAX_FRAME,
    })
    .expect("the pooler starts");
    (started, fx_dir)
}

/// SCRAM through the pooler, on a fresh connection: the PARAMS the client
/// was offered, the READY it got, and the session.
fn through(pooler: &PoolerHandle, expected_id: u64) -> (Session, TlvMap, TlvMap) {
    through_caps(pooler, expected_id, CAPS)
}

/// The same, with the capabilities the test chooses.
fn through_caps(pooler: &PoolerHandle, expected_id: u64, caps: u64) -> (Session, TlvMap, TlvMap) {
    let mut conn = Conn::uds(pooler.uds_path().expect("a UDS listener"));
    let params = hello(&mut conn, caps, 64 * 1024);
    let mut client = ScramClient::new("alice", "a");
    let mut frames = scram(&mut conn, &mut client);
    let ready = frames.pop().expect("READY or ERROR");
    assert_eq!(ready.frame_type, FrameType::Ready, "{}", describe(&ready));
    let ready = decode(&ready);
    (
        Session::from_ready(conn, &ready, expected_id),
        ready,
        params,
    )
}

/// SCRAM through the pooler, offering a token.
fn back(pooler: &PoolerHandle, token: &[u8], expected_id: u64) -> Session {
    let mut conn = Conn::uds(pooler.uds_path().expect("a UDS listener"));
    hello(&mut conn, CAPS, 64 * 1024);
    conn.send(
        FrameType::Resume,
        &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, token.to_vec())]),
    );
    let last = scram(&mut conn, &mut ScramClient::new("alice", "a"))
        .pop()
        .expect("READY or ERROR");
    assert_eq!(
        last.frame_type,
        FrameType::Ready,
        "the session resumes: {}",
        describe(&last)
    );
    Session::from_ready(conn, &decode(&last), expected_id)
}

/// A client of the Host itself, over TLS with no certificate: a witness of
/// what the Host delivers.
fn direct(front: &Front, user: &str, password: &str, expected_id: u64) -> Session {
    tls_session(
        front.addr,
        front.pki.client_config(None, &versions()),
        user,
        password,
        expected_id,
    )
}

fn epochs(events: &[TlvMap], watch: u64) -> Vec<u64> {
    let mut seen: Vec<u64> = events
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch))
        .map(|e| e.get_u64(EVENT_EPOCH).expect("an epoch"))
        .collect();
    seen.dedup();
    seen
}

/// WPT-5.7: the churn the pooler exists for. Every upstream connection is
/// lost at once — as a Host that restarts loses them — and the client never
/// learns: its next request is answered on the same connection, its watch
/// delivers every unit since, in order, with none twice, exactly as a
/// client of the Host itself sees them. READY offered the client no
/// credential, and PARAMS no STARTTLS. One limit, the protocol's own: the
/// resume rewinds to what the Host SENT — written to the pooler's
/// connection, never received by the client — so frames still in the
/// upstream's socket when it breaks are gone, as they are for a direct
/// client (§5, §12.23).
#[test]
fn wpt_5_7_a_lost_upstream_is_replaced_and_the_client_never_learns() {
    let (_fx, handle, front) = host("pooler-churn", 3_600_000, 500);
    let (pooler, _pooler_dir) = pooler_for("pooler-churn", &front, None);
    let (mut client, ready, params) = through(&pooler, 1);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(CAPS & !STARTTLS_CAP),
        "the pooler terminates TLS itself: no STARTTLS is offered through it"
    );
    assert!(
        ready.get(POOLER_TOKEN).is_none(),
        "the pooler's credential is the pooler's"
    );
    let sub = decode(&client.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");

    let mut witness = direct(&front, "alice", "a", 2);
    let sub = decode(&witness.request(FrameType::WatchSub, TlvMap::new()));
    let witness_watch = sub.get_u64(WATCH_ID).expect("watch id");

    let project = node_of(&client.create("project", None));
    // What the client has been given before the loss — read before the
    // connection goes: the protocol's resume rewinds to what the Host
    // SENT, and sent means written, never received; what is still in the
    // upstream's socket when it breaks is gone, for a direct client (§5)
    // and for the pooler alike.
    let before = epochs(&client.drain(), watch);
    assert_eq!(before, vec![13], "the first unit, before the loss");
    assert_eq!(pooler.drop_upstreams(), 1, "one connection, one upstream");

    // The client's next request is answered — on the connection it has.
    assert_eq!(client.ping().frame_type, FrameType::Pong);
    let task = node_of(&client.create("task", Some(project)));
    assert_eq!(client.session_id(), 1, "the same session");

    let after = epochs(&client.drain(), watch);
    let truth = epochs(&witness.drain(), witness_watch);
    let mut seen = before.clone();
    seen.extend(after);
    assert_eq!(seen, truth, "what the Host delivers, the pool delivers");
    assert_eq!(seen, vec![13, 17], "both units, once each: {seen:?}");
    assert_eq!(
        pooler.upstream_replacements(),
        1,
        "one upstream was replaced"
    );
    assert_eq!(
        pooler.connections(),
        1,
        "the client's connection, and nothing else"
    );

    client.bye();
    witness.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 2);
    assert_eq!(state_of(&kernel, task), key("open").as_str());
    pooler.shutdown().expect("the pooler stops");
}

/// After a replaced upstream the pool holds a newer token and secret than
/// the client does. A client that goes away and comes back offers the token
/// it holds — and its session is resumed, with what accrued while it was
/// away; a CANCEL it sends proves with the secret it holds, and is answered.
#[test]
fn a_client_that_comes_back_after_an_upstream_loss_resumes_by_its_own_token() {
    let (fx, handle, front) = host("pooler-come-back", 3_600_000, 500);
    let (pooler, _pooler_dir) = pooler_for("pooler-come-back", &front, None);
    let (mut client, _, _) = through(&pooler, 1);
    let sub = decode(&client.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let project = node_of(&client.create("project", None));
    let token = client.token().to_vec();
    let secret = client.secret().to_vec();

    // The churn; then a CANCEL with the secret the client holds.
    assert_eq!(pooler.drop_upstreams(), 1);
    assert_eq!(client.ping().frame_type, FrameType::Pong);
    assert_eq!(pooler.upstream_replacements(), 1);
    let cancel_id = client.send(
        FrameType::Cancel,
        tlv(&[
            (SESSION_SECRET, secret.clone()),
            (TARGET_REQUEST_ID, u64le(0)),
        ]),
    );
    let reply = client
        .conn()
        .recv_within(Duration::from_secs(2))
        .expect("the CANCEL is answered: the secret the client holds is translated");
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    assert_eq!(decode(&reply).get_u64(REQUEST_ID), Some(cancel_id));

    // The client goes away without BYE; a unit accrues meanwhile.
    let mut b = direct(&front, "alice", "a", 2);
    drop(client);
    let by = Instant::now() + Duration::from_secs(2);
    while pooler.remembered_sessions() != 1 {
        assert!(
            Instant::now() < by,
            "the client's token is kept for its TTL"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let accrued = node_of(&b.create("task", Some(project)));
    b.bye();
    assert_eq!(
        pooler.remembered_sessions(),
        1,
        "the client's token is kept for its TTL"
    );

    // It comes back with the token it holds.
    let mut back = back(&pooler, &token, 1);
    assert_eq!(back.session_id(), 1, "its own session");
    assert_eq!(back.ping().frame_type, FrameType::Pong);
    let events = back.drain();
    assert!(
        events.iter().any(|e| {
            e.get_u64(WATCH_ID) == Some(watch) && get_u32(e, EVENT_NODE) == Some(accrued)
        }),
        "what accrued while it was away: {}",
        events
            .iter()
            .map(|e| format!("{e:?}"))
            .collect::<Vec<_>>()
            .join("; ")
    );
    assert_eq!(
        pooler.remembered_sessions(),
        0,
        "the client holds the current token now"
    );
    back.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 2, "{:?}", fx.dir);
    pooler.shutdown().expect("the pooler stops");
}

/// A Host that goes away — its listener gone and the connection lost: the
/// pooler keeps trying for the resume TTL, then ends the client's
/// connection — it reconnects, or starts fresh, by its own AUTH. Nothing is
/// resumed, and nothing is left behind.
#[test]
fn a_host_that_stays_away_ends_the_clients_connection() {
    let (_fx, handle, front) = host("pooler-host-away", 3_600_000, 500);
    let (pooler, _pooler_dir) =
        pooler_for("pooler-host-away", &front, Some(Duration::from_millis(400)));
    let (mut client, _, _) = through(&pooler, 1);
    node_of(&client.create("project", None));
    // The Host goes: its listener closes, and the connection is lost.
    handle.shutdown().expect("kernel back");
    assert_eq!(pooler.drop_upstreams(), 1);
    // The client's next request finds no upstream; the pooler tries, then
    // ends.
    let started = Instant::now();
    client.send(FrameType::Ping, tlv(&[(NONCE, u64le(1))]));
    assert!(
        client.conn().closes_within(Duration::from_secs(5)),
        "the client's connection ends"
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(400),
        "the pooler tried first: {waited:?}"
    );
    assert_eq!(pooler.upstream_replacements(), 0);
    assert_eq!(pooler.remembered_sessions(), 0, "nothing to come back to");
    pooler.shutdown().expect("the pooler stops");
}

/// A client that stops answering the server's keepalive is why the server
/// ended the upstream: the pooler does not resume on its behalf — the
/// client's connection ends, and nothing is held for it.
#[test]
fn a_client_that_stops_answering_is_not_resumed() {
    // The reclaim needs the short interval; the handshake of a loaded
    // machine needs a budget wider than 40 ms × 3 (as WPT-5.6's test says).
    let (_fx, handle, front) = host("pooler-silent", 40, 25);
    let (pooler, _pooler_dir) = pooler_for("pooler-silent", &front, None);
    // A raw connection that authenticates and then reads nothing.
    let mut conn = Conn::uds(pooler.uds_path().expect("a UDS listener"));
    hello(&mut conn, CAPS, 64 * 1024);
    let last = scram(&mut conn, &mut ScramClient::new("alice", "a"))
        .pop()
        .expect("READY");
    assert_eq!(last.frame_type, FrameType::Ready);
    // The server's keepalives reach it, unanswered; then its connection
    // ends — 25 intervals in, a second at most.
    let by = Instant::now() + Duration::from_secs(6);
    let mut kept = Vec::new();
    while let Some(f) = conn.recv_within(Duration::from_millis(300)) {
        kept.push(f.frame_type);
        assert!(Instant::now() < by, "kept: {kept:?}");
    }
    assert!(
        kept.iter().all(|ft| *ft == FrameType::Ping),
        "keepalives, and nothing else: {kept:?}"
    );
    assert!(
        kept.iter().all(|ft| *ft == FrameType::Ping),
        "keepalives, and nothing else: {kept:?}"
    );
    assert!(
        conn.closes_within(Duration::from_secs(2)),
        "its connection ends"
    );
    assert!(
        kept.len() >= 24,
        "the server asked until its misses ran out: {}",
        kept.len()
    );
    assert_eq!(
        pooler.upstream_replacements(),
        0,
        "nothing was resumed for it"
    );
    let by = Instant::now() + Duration::from_secs(2);
    while pooler.connections() != 0 {
        assert!(Instant::now() < by, "nothing is held");
        std::thread::sleep(Duration::from_millis(10));
    }
    handle.shutdown().expect("kernel back");
    pooler.shutdown().expect("the pooler stops");
}

/// The methods a TLS-terminating pooler cannot carry are refused by name,
/// before anything reaches the Host.
#[test]
fn the_methods_a_pooler_cannot_carry_are_refused_by_name() {
    let (_fx, handle, front) = host("pooler-refusals", 3_600_000, 500);
    let (pooler, _pooler_dir) = pooler_for("pooler-refusals", &front, None);
    for (method, why) in [
        ("uds_peer", "the peer would be the pooler"),
        ("client_cert", "the pooler's certificate, not the server's"),
        (
            "scram_sha_256_plus",
            "the pooler's certificate, not the server's",
        ),
        ("pooler_token", "does not chain"),
        ("trust", "not carried"),
    ] {
        let mut conn = Conn::uds(pooler.uds_path().expect("a UDS listener"));
        hello(&mut conn, CAPS, 64 * 1024);
        auth(&mut conn, method, 1, "");
        let reply = conn.recv_within(Duration::from_secs(2)).expect("an ERROR");
        assert_eq!(reply.frame_type, FrameType::Error, "{method}");
        let (code, _, detail) = error_of(&reply);
        assert_eq!(code, codes::AUTH_FAILED, "{method}: {detail}");
        assert!(
            detail.contains(method) && detail.contains(why),
            "{method}: {detail}"
        );
        assert!(
            conn.closes_within(Duration::from_secs(2)),
            "{method}: the connection ends"
        );
    }
    handle.shutdown().expect("kernel back");
    pooler.shutdown().expect("the pooler stops");
}

/// The configuration is strict and names what is wrong — nothing is left
/// to the first connection to discover.
#[test]
fn the_configuration_names_what_is_wrong() {
    let refused = |text: &str, needle: &str| {
        let err = Config::from_toml(text).expect_err("refused");
        assert!(
            matches!(err, lattice_pooler::PoolerError::Config(_)),
            "{err}"
        );
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    };
    let good = format!(
        "[listen]\nuds = \"/tmp/opencode/pooler-config.sock\"\n[upstream]\naddress = \"127.0.0.1:5432\"\nserver_name = \"db\"\nca_file = \"{ca}\"\ncert_file = \"{cert}\"\nkey_file = \"{key}\"\n",
        ca = "no-such-ca.pem",
        cert = "no-such-cert.pem",
        key = "no-such-key.pem"
    );
    let upstream_only = good
        .split("[upstream]")
        .nth(1)
        .expect("the upstream section")
        .to_string();
    refused(&format!("[upstream]{upstream_only}"), "no listener");
    refused(
        &good.replace("[listen]\n", "[listen]\nbogus = 1\n"),
        "bogus",
    );
    // A certificate that does not read: refused by key, here.
    refused(&good, "upstream");
    let mut zero = good.clone();
    zero.push_str("[limits]\nmax_clients = 0\n");
    refused(&zero, "max_clients");
    let mut huge = good.clone();
    huge.push_str("[limits]\nmax_frame_bytes = 0\n");
    refused(&huge, "max_frame_bytes");
    refused(
        &good.replace("[listen]\n", "[listen]\ntls_cert_file = \"a.pem\"\n"),
        "come together",
    );
}

fn versions() -> Vec<&'static rustls::SupportedProtocolVersion> {
    lattice_wire::tls::protocol_versions().to_vec()
}

/// A client with one keepalive in flight — the server asked, and the answer
/// has not come yet — is not a silent client: its upstream is replaced like
/// any other's. Only a client that let two pass is given up.
#[test]
fn a_client_with_one_keepalive_unanswered_is_still_resumed() {
    let (_fx, handle, front) = host("pooler-one-ping", 100, 500);
    let (pooler, _pooler_dir) = pooler_for("pooler-one-ping", &front, None);
    let (mut client, _, _) = through(&pooler, 1);
    node_of(&client.create("project", None));
    // The first keepalive reaches the client and stays unread; the second
    // is a whole interval away when the upstream is lost.
    let by = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = client
            .conn()
            .recv_within(Duration::from_millis(200))
            .expect("the server's keepalive reaches the client");
        if frame.frame_type == FrameType::Ping {
            break;
        }
        assert!(Instant::now() < by, "a keepalive in time");
    }
    assert_eq!(pooler.drop_upstreams(), 1);
    assert_eq!(
        client.ping().frame_type,
        FrameType::Pong,
        "answered on the same connection"
    );
    assert_eq!(pooler.upstream_replacements(), 1);
    client.bye();
    handle.shutdown().expect("kernel back");
    pooler.shutdown().expect("the pooler stops");
}

/// A column of `count` cells on `node`'s `attr`, `per` a command: cell `k`
/// holds `k`.
fn append_cells(s: &mut Session, node: u32, attr: &str, count: u64, per: u64) {
    let mut k = 0;
    while k < count {
        let end = (k + per).min(count);
        let cells: Vec<Vec<u8>> = (k..end)
            .map(|k| {
                tlv(&[
                    (w::K, u64le(k)),
                    (w::VALUE, lattice_wire::value::inline(&Value::I64(k as i64))),
                ])
                .encode()
            })
            .collect();
        let reply = s.request(
            FrameType::CellsAppend,
            tlv(&[
                (w::NODE, u32le(node)),
                (w::ATTR, attr.as_bytes().to_vec()),
                (COL_CELLS, lattice_wire::tlv::encode_list(&cells)),
            ]),
        );
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        k = end;
    }
}

/// A bulk read through the pooler (WPT-8.3's column, and WPT-5.1's
/// pipelining behind it): a fetch pages by a window, the client's
/// WINDOW_UPDATEs cross upstream while pages larger than one TLS record
/// stream down, and every cell comes back once, in order — a page begun on
/// one side never holds the other side's frames.
#[test]
fn a_bulk_fetch_through_the_pooler_completes() {
    let (_fx, handle, front) = host("pooler-bulk", 3_600_000, 500);
    let (pooler, _pooler_dir) = pooler_for("pooler-bulk", &front, None);
    let (mut client, ready, _) = through_caps(&pooler, 1, CAPS | ARROW_CAP);
    assert!(
        ready.get(POOLER_TOKEN).is_none(),
        "no credential downstream"
    );
    let project = node_of(&client.create("project", None));
    let task = node_of(&client.create("task", Some(project)));
    append_cells(&mut client, task, "log", 20_000, 500);
    // 5 000 rows a window: past the 64 KiB frame clamp, so a fetch is
    // several frames.
    let (cursor, window) = client.open_column("log", Some((5_000, 1 << 20)));
    assert_eq!(window, (5_000, 1 << 20));
    let mut keys = Vec::new();
    let mut frames = 0;
    let mut fetches = 0;
    let mut waiting = true;
    while waiting {
        let pages = client.fetch(cursor, None, None).expect("the pages");
        assert!(
            pages.len() >= 2,
            "a window past the clamp is several frames: {}",
            pages.len()
        );
        for (i, (header, batch)) in pages.iter().enumerate() {
            let last = i + 1 == pages.len();
            assert_eq!(
                flag(header, A_MORE),
                !last,
                "more on every frame but a fetch's last"
            );
            waiting = flag(header, A_REMAINING);
            let (page_keys, fields) = page_of(batch);
            assert_eq!(
                fields,
                vec![
                    "node_id:UInt32".to_string(),
                    "k:UInt64".to_string(),
                    "log:Int64".to_string(),
                    // The LSN that wrote each cell (SPEC-02 §12.55, DEC-45).
                    "lsn:UInt64".to_string()
                ]
            );
            keys.extend(page_keys);
            frames += 1;
        }
        fetches += 1;
        assert!(fetches <= 4, "5 000 rows a window: the column is 20 000");
    }
    assert_eq!(fetches, 4, "four windows read the column");
    assert!(frames > 4, "pages of several frames: {frames}");
    let expected: Vec<(u32, u64)> = (0..20_000u64).map(|k| (task, k)).collect();
    assert_eq!(keys, expected, "every cell once, in order");
    assert_eq!(pooler.upstream_replacements(), 0, "nothing was lost");
    client.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 2);
    pooler.shutdown().expect("the pooler stops");
}

/// §12.40, the reason a rule may admit several methods (WPT-5.7 again, on
/// one address): the pooler needs no second address. The Host's policy gives
/// its one address both methods — the clients' SCRAM it forwards, and its
/// own credential — and the churn is absorbed exactly as with two: the
/// security log shows both methods cross that address.
#[test]
fn the_pooler_on_one_address_absorbs_the_churn() {
    common::install_capture_subscriber();
    let (_fx, handle, front) = host_one_address("pooler-one-address", 3_600_000, 500);
    let (pooler, _pooler_dir) = pooler_from("pooler-one-address", &front, None, None);
    let (mut client, ready, _) = through(&pooler, 1);
    assert!(
        ready.get(POOLER_TOKEN).is_none(),
        "no credential downstream"
    );
    let sub = decode(&client.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let project = node_of(&client.create("project", None));
    let before = epochs(&client.drain(), watch);
    assert_eq!(
        before.len(),
        1,
        "the first unit, before the loss: {before:?}"
    );

    assert_eq!(pooler.drop_upstreams(), 1, "one connection, one upstream");
    assert_eq!(
        client.ping().frame_type,
        FrameType::Pong,
        "on the same connection"
    );
    let task = node_of(&client.create("task", Some(project)));
    assert_eq!(client.session_id(), 1, "the same session");
    let after = epochs(&client.drain(), watch);
    assert_eq!(after.len(), 1, "the second unit, after: {after:?}");
    assert_eq!(pooler.upstream_replacements(), 1);

    // Both methods crossed the pooler's one address: the client's SCRAM on
    // the first connection, the pooler's credential on the replacement.
    let saw = |markers: &[&str]| {
        common::captured_lines(markers[0])
            .iter()
            .any(|line| markers.iter().all(|marker| line.contains(marker)))
    };
    let by = Instant::now() + Duration::from_secs(3);
    for markers in [
        [
            "security.auth_succeeded",
            "\"method\":\"scram_sha_256\"",
            "\"source\":\"127.0.0.2\"",
        ],
        [
            "security.auth_succeeded",
            "\"method\":\"pooler_token\"",
            "\"source\":\"127.0.0.2\"",
        ],
        ["pooler.upstream_resumed", "connection", "resumes"],
    ] {
        while !saw(&markers) {
            assert!(Instant::now() < by, "the log has a line with {:?}", markers);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    client.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 2);
    assert_eq!(state_of(&kernel, task), key("open").as_str());
    pooler.shutdown().expect("the pooler stops");
}
