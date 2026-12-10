//! T-402 — TLS at origin and PROXY v2 live (SPEC-02 §3, §4, §10, §12.20,
//! §12.25): WPT-3.3 and WPT-3.4 against the real listener, WPT-1.1's
//! TCP+mTLS leg, WPT-4.1 over TCP+mTLS, WPT-4.3 (the client certificate's
//! identity), and the rules of STARTTLS, channel binding and the policy's
//! TLS state. Each test drives the listener over TLS with the `ring`
//! provider on both sides and asserts the database through the kernel and
//! the journal it leaves behind.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use std::time::Instant;
use tracing_subscriber::layer::SubscriberExt;

// -- the log, as the Host writes it ------------------------------------------------

/// Everything the listener logs, process-wide: the listener's threads are
/// not the test's, so a thread-scoped subscriber would miss their events.
static LOG: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

struct Sink;

impl std::io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match LOG.lock() {
            Ok(mut out) => {
                out.push_str(&String::from_utf8_lossy(buf));
                Ok(buf.len())
            }
            Err(_) => Err(std::io::Error::other("the log capture is poisoned")),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let layer = tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_writer(|| Sink);
        let installed =
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer));
        assert!(installed.is_ok(), "one subscriber per process");
        tracing::callsite::rebuild_interest_cache();
    });
}

/// Whether an event was logged whose line carries every one of `marks` —
/// within `within`: the listener's thread writes its line as it closes the
/// connection, which the client may see first.
fn logged_within(marks: &[&str], within: Duration) -> bool {
    let started = Instant::now();
    loop {
        if logged(marks) {
            return true;
        }
        if started.elapsed() >= within {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether an event was logged whose line carries every one of `marks`.
fn logged(marks: &[&str]) -> bool {
    LOG.lock()
        .map(|out| {
            out.lines()
                .any(|line| marks.iter().all(|mark| line.contains(mark)))
        })
        .unwrap_or(false)
}

// -- PROXY v2 (SPEC-02 §12.20) ------------------------------------------------------

/// WPT-3.3: the PROXY v2 signature on a listener without
/// `network.proxy_protocol` is the footgun — the connection closes at once,
/// nothing is sent first, and the log records `PROXY_V2_UNEXPECTED` for the
/// peer. A connection that shares only the signature's first bytes is not a
/// header: it reaches the frame parser, which answers with an ERROR.
#[test]
fn wpt_3_3_the_signature_on_a_listener_without_the_flag_closes_at_once() {
    capture_logs();
    let fx = database("wpt-3-3");
    let handle = start(&fx, Tune::default(), uds_peer_engine(), true);
    let addr = handle.tcp.expect("a tcp listener");

    let mut conn = Conn::tcp(addr);
    conn.write(lattice_wire::handshake::PROXY_V2_SIGNATURE);
    assert!(
        conn.closes_within(Duration::from_secs(5)),
        "closed at once, nothing sent"
    );
    assert!(
        logged_within(
            &["host.proxy_v2_unexpected", "127.0.0.1"],
            Duration::from_secs(2)
        ),
        "the log records PROXY_V2_UNEXPECTED for the peer"
    );

    // Eleven of the twelve bytes: not the signature. The bytes stay in the
    // stream and the frame parser answers — the first frame is not HELLO.
    // Two writes, forty times: the listener answers before the second can
    // arrive, and the ERROR is still read, then the end of the stream — a
    // fault close is graceful (SPEC-02 §4, DEC-51; BACKLOG ED-86 saw the
    // second write reset once in nine suite runs).
    let mut near = lattice_wire::handshake::PROXY_V2_SIGNATURE.to_vec();
    near[11] ^= 0xFF;
    for round in 0..40 {
        let mut conn = Conn::tcp(addr);
        conn.write(&near);
        conn.write(&Frame::new(FrameType::Hello, Vec::new()).encode());
        let answer = conn
            .recv()
            .unwrap_or_else(|| panic!("round {round}: no ERROR"));
        assert_eq!(
            answer.frame_type,
            FrameType::Error,
            "round {round}: {}",
            describe(&answer)
        );
        assert!(
            conn.ends_cleanly(Duration::from_secs(5)),
            "round {round}: the stream was reset, not ended"
        );
    }
    handle.shutdown().expect("kernel back");
}

/// A fault close is graceful (SPEC-02 §4, DEC-51): a command pipelined
/// behind a mid-session protocol fault gets its ERROR, and the stream then
/// ends of itself. The listener had answered the fault and closed with the
/// rest of the pipeline unread — a socket closed that way sends a reset,
/// and the client's next call is reset instead of the ERROR.
#[test]
fn a_command_pipelined_behind_a_fault_gets_its_error_then_the_end_of_the_stream() {
    capture_logs();
    let fx = database("fault-pipelined");
    let handle = start(
        &fx,
        Tune::default(),
        scram_engine(&[("alice", "a")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let mut session = match scram_connect(Conn::tcp(addr), "alice", "a", PIPELINE, None, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    // PING, a frame of a type the wire does not have, then two more PINGs —
    // in one write, so the fault is found with input still unread.
    let mut bytes = Frame::new(FrameType::Ping, tlv(&[]).encode()).encode();
    bytes.extend([0x3F, 0, 0, 0, 0]);
    bytes.extend(Frame::new(FrameType::Ping, tlv(&[]).encode()).encode());
    bytes.extend(Frame::new(FrameType::Ping, tlv(&[]).encode()).encode());
    session.conn().write(&bytes);
    let pong = session
        .conn()
        .recv()
        .expect("the PING before the fault is answered");
    assert_eq!(pong.frame_type, FrameType::Pong, "{}", describe(&pong));
    let fault = session
        .conn()
        .recv()
        .expect("the ERROR for the fault, not a silent close");
    assert_eq!(fault.frame_type, FrameType::Error, "{}", describe(&fault));
    assert!(
        session.conn().ends_cleanly(Duration::from_secs(5)),
        "the stream was reset, not ended"
    );
    handle.shutdown().expect("kernel back");
}

/// The drain of a fault close is bounded by the keepalive budget (DEC-51):
/// a peer that reads its ERROR and never closes holds its socket no longer.
#[test]
fn a_peer_that_never_closes_is_released_when_the_keepalive_budget_ends() {
    capture_logs();
    let fx = database("fault-lingering");
    // interval × misses = 600 ms: the budget of the drain.
    let tune = Tune {
        keepalive_ms: 200,
        keepalive_misses: 3,
        ..Tune::default()
    };
    let handle = start(&fx, tune, uds_peer_engine(), true);
    let addr = handle.tcp.expect("a tcp listener");
    let mut near = lattice_wire::handshake::PROXY_V2_SIGNATURE.to_vec();
    near[11] ^= 0xFF;
    let mut conn = Conn::tcp(addr);
    conn.write(&near);
    conn.write(&Frame::new(FrameType::Hello, Vec::new()).encode());
    let answer = conn.recv().expect("the ERROR");
    assert_eq!(answer.frame_type, FrameType::Error, "{}", describe(&answer));
    assert!(
        conn.ends_cleanly(Duration::from_secs(5)),
        "the writing side closed first"
    );
    // The peer says nothing and does not close: within the budget the
    // listener is still reading what it may send.
    std::thread::sleep(Duration::from_millis(50));
    let ping = Frame::new(FrameType::Ping, tlv(&[]).encode()).encode();
    conn.try_write(&ping)
        .expect("within the budget the listener still reads");
    conn.try_write(&ping)
        .expect("within the budget the listener still reads");
    // After it, the socket is the listener's no longer: a write is refused.
    std::thread::sleep(Duration::from_millis(2_500));
    let mut refused = false;
    for _ in 0..5 {
        if conn.try_write(&ping).is_err() {
            refused = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        refused,
        "the socket is still held 3 s after a 600 ms budget"
    );
    handle.shutdown().expect("kernel back");
}

/// WPT-3.4: a PROXY v2 header on a listener with `network.proxy_protocol`.
/// The peer address it names is the connection's `source` — for the policy
/// table and for the cooldown alike — and the header never reaches a frame
/// parser: HELLO is the first frame, under plaintext and under TLS alike.
/// A connection that is not a header closes there, by name.
#[test]
fn wpt_3_4_the_header_names_the_source_and_stays_out_of_the_frame_stream() {
    capture_logs();
    let fx = database("wpt-3-4");
    let pki = Pki::new();
    let tune = Tune {
        proxy: true,
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let mut engine = scram_engine(&[("alice", "a")], TlsState::Any);
    let tcp = &mut engine.policy.rules[1];
    tcp.source = "203.0.113.9".into();
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    let header = |src: [u8; 4]| proxy_v2(src, 4242, [127, 0, 0, 1], 5432);

    // The address the policy admits: the exchange runs to READY.
    let mut conn = Conn::tcp(addr);
    conn.write(&header([203, 0, 113, 9]));
    let mut client = ScramClient::new("alice", "a");
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let frames = scram(&mut conn, &mut client);
    assert_eq!(frames.last().expect("frames").frame_type, FrameType::Ready);

    // Another address: no rule admits it — refused at AUTH's first step.
    let mut conn = Conn::tcp(addr);
    conn.write(&header([198, 51, 100, 7]));
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let frames = scram(&mut conn, &mut ScramClient::new("alice", "a"));
    let last = frames.last().expect("frames");
    assert_eq!(error_of(last).0, codes::AUTH_FAILED, "{}", describe(last));

    // No header, and a header cut short: closed before any frame, by name.
    let mut conn = Conn::tcp(addr);
    hello_bytes(&mut conn);
    assert!(
        conn.closes_within(Duration::from_secs(5)),
        "no header: closed"
    );
    let mut conn = Conn::tcp(addr);
    let mut cut = header([203, 0, 113, 9]);
    cut.truncate(16);
    conn.write(&cut);
    assert!(
        conn.closes_within(Duration::from_secs(5)),
        "cut short: closed"
    );
    assert!(
        logged_within(&["host.proxy_v2_refused"], Duration::from_secs(2)),
        "the log names the refused header"
    );

    // Under TLS, the header comes first and STARTTLS follows HELLO.
    let mut conn = Conn::tcp(addr);
    conn.write(&header([203, 0, 113, 9]));
    let config = pki.client_config(None, &latticedb::tls::protocol_versions());
    let params = hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(PIPELINE | WATCH | STARTTLS_CAP)
    );
    conn.send(FrameType::StartTls, &tlv(&[]));
    let conn = conn.start_tls(config);
    let session = match scram_after_hello(conn, "alice", "a", None, 2) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    session.bye();
    handle.shutdown().expect("kernel back");
}

/// The cooldown is keyed by the address the header names (§12.23): five
/// failures from one proxied source put that source in cooldown, and a
/// connection from another source — the same socket address throughout —
/// authenticates as usual.
#[test]
fn the_cooldown_is_keyed_by_the_address_the_header_names() {
    let fx = database("proxy-cooldown");
    let tune = Tune {
        proxy: true,
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let header = |src: [u8; 4]| proxy_v2(src, 4242, [127, 0, 0, 1], 5432);
    let attempt = |src: [u8; 4], password: &str| -> Frame {
        let mut conn = Conn::tcp(addr);
        conn.write(&header(src));
        hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
        let mut frames = scram(&mut conn, &mut ScramClient::new("alice", password));
        frames.pop().expect("READY or ERROR")
    };
    for _ in 0..5 {
        let last = attempt([203, 0, 113, 9], "wrong");
        assert_eq!(error_of(&last).0, codes::AUTH_FAILED);
    }
    let refused = attempt([203, 0, 113, 9], "a");
    assert_eq!(
        error_of(&refused).0,
        codes::AUTH_FAILED,
        "the source is in cooldown: the right password changes nothing"
    );
    let other = attempt([198, 51, 100, 7], "a");
    assert_eq!(other.frame_type, FrameType::Ready, "{}", describe(&other));
    handle.shutdown().expect("kernel back");
}

/// A HELLO frame, written raw: what a client that knows nothing of PROXY
/// v2 sends first.
fn hello_bytes(conn: &mut Conn) {
    let map = tlv(&[
        (REQUEST_ID, u64le(1)),
        (DATABASE, b"db".to_vec()),
        (PROTOCOL_VERSION, u32le(WIRE_PROTOCOL_VERSION)),
        (CAPABILITIES, u64le(PIPELINE | WATCH)),
        (MAX_FRAME, u64le(64 * 1024)),
    ]);
    conn.send(FrameType::Hello, &map);
}

// -- TLS at origin (SPEC-02 §3, §4, §12.25) -----------------------------------------

fn versions() -> Vec<&'static rustls::SupportedProtocolVersion> {
    latticedb::tls::protocol_versions().to_vec()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// WPT-4.1, over TCP with TLS: the correct password establishes the
/// session, TLS 1.3 is negotiated — and a TLS 1.2 client is served — and
/// the wire carries no password: every byte that left the socket is
/// ciphertext, with neither the password nor the username in it.
#[test]
fn wpt_4_1_scram_over_tcp_with_tls_establishes_a_session_and_the_wire_is_ciphertext() {
    let fx = database("wpt-4-1");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "s3cret-password")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");

    let mut session = tls_session(
        addr,
        pki.client_config(None, &versions()),
        "alice",
        "s3cret-password",
        1,
    );
    assert_eq!(
        session.conn().tls_version(),
        rustls::ProtocolVersion::TLSv1_3,
        "1.3 is preferred"
    );
    assert_eq!(
        session.create("project", None).frame_type,
        FrameType::Ack,
        "the session writes"
    );
    let wire = session.conn().written();
    assert!(!wire.is_empty(), "the client sent ciphertext");
    for plain in ["s3cret-password", "alice", "scram_sha_256", "n=alice"] {
        assert!(
            !contains(&wire, plain.as_bytes()),
            "`{plain}` is not on the wire in plaintext"
        );
    }

    let mut legacy = match scram_after_hello(
        tls_conn(
            addr,
            pki.client_config(None, &[&rustls::version::TLS12]),
            PIPELINE | WATCH,
        )
        .0,
        "alice",
        "s3cret-password",
        None,
        2,
    ) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    assert_eq!(
        legacy.conn().tls_version(),
        rustls::ProtocolVersion::TLSv1_2,
        "1.2 is the floor, and is served"
    );
    legacy.bye();
    // BYE ends the session, and the server says so in TLS: close_notify
    // before the socket closes.
    let conn = session.conn();
    conn.send(FrameType::Bye, &tlv(&[(REQUEST_ID, u64le(4))]));
    conn.timeout(Some(Duration::from_secs(5)));
    assert_eq!(
        conn.ends_with_close_notify(),
        Some(true),
        "the server sends close_notify"
    );
    handle.shutdown().expect("kernel back");
    assert!(
        journal_units(&fx.dir)
            .iter()
            .flatten()
            .any(|r| matches!(r, RecordData::AddVertex { .. })),
        "the write over TLS is in the journal"
    );
}

/// WPT-4.3: a client certificate `CN=alice`, mapped `alice → svc_alice`,
/// under a `verify_full` rule with method `client_cert` — the session's
/// subject is `svc_alice`, and the journal's author with it. A certificate
/// the map does not know, and a connection without one, are refused.
#[test]
fn wpt_4_3_a_client_certificate_names_its_subject() {
    let fx = database("wpt-4-3");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let mut engine = AuthEngine::new(PolicyTable {
        rules: vec![PolicyRule {
            listener: "tcp".into(),
            database: "db".into(),
            subject_pattern: "svc_*".into(),
            source: "any".into(),
            tls_state: TlsState::VerifyFull,
            methods: vec![AuthMethod::ClientCert],
            scope_bound: vec!["all".into()],
        }],
    });
    engine.cert_map.insert("alice".into(), "svc_alice".into());
    engine
        .cert_map
        .insert("spiffe://latticedb/sa/backup".into(), "svc_backup".into());
    // The two subjects hold a role in the catalog: R11 refuses a write
    // whatever the policy table admitted.
    let (mut kernel, _) = Kernel::open(&fx.dir, fx.options.clone()).expect("open");
    for who in ["svc_alice", "svc_backup"] {
        kernel
            .execute(
                0,
                &subject(),
                &Command::Grant {
                    grant: Grant {
                        role: key("writer"),
                        subject: who.into(),
                        target: GrantTarget::Database,
                    },
                },
            )
            .expect("the grant");
    }
    kernel.close().expect("close");
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    let cert_session =
        |common_name: &str, uris: &[&str], expected_id: u64| -> Result<Session, Frame> {
            let presented = pki.client(common_name, uris);
            let (mut conn, _) = tls_conn(
                addr,
                pki.client_config(Some(&presented), &versions()),
                PIPELINE | WATCH,
            );
            auth(&mut conn, "client_cert", 1, "");
            let last = conn.recv().expect("READY or ERROR");
            if last.frame_type == FrameType::Error {
                return Err(last);
            }
            Ok(Session::from_ready(conn, &decode(&last), expected_id))
        };

    let mut session = cert_session("alice", &[], 1).expect("READY by the CN");
    assert_eq!(session.create("project", None).frame_type, FrameType::Ack);
    session.bye();

    // A SAN URI the map knows names the subject as well as a CN does —
    // a common name the map does not know is passed over for it.
    let mut by_uri =
        cert_session("nobody", &["spiffe://latticedb/sa/backup"], 2).expect("READY by the SAN URI");
    assert_eq!(by_uri.create("project", None).frame_type, FrameType::Ack);
    by_uri.bye();
    // Nobody the map knows: the generic refusal.
    match cert_session("mallory", &[], 3) {
        Ok(_) => panic!("an unknown certificate authenticates"),
        Err(unknown) => assert_eq!(error_of(&unknown).0, codes::AUTH_FAILED),
    }

    // No certificate at all under a `verify_full` rule.
    let (mut conn, _) = tls_conn(addr, pki.client_config(None, &versions()), PIPELINE | WATCH);
    auth(&mut conn, "client_cert", 1, "");
    let last = conn.recv().expect("ERROR");
    assert_eq!(error_of(&last).0, codes::AUTH_FAILED);

    handle.shutdown().expect("kernel back");
    let units = journal_units(&fx.dir);
    let authors: Vec<(String, bool)> = units
        .iter()
        .flatten()
        .filter_map(|r| match r {
            RecordData::Authz { subject, allow, .. } => Some((subject.clone(), *allow)),
            _ => None,
        })
        .collect();
    assert_eq!(
        authors,
        vec![
            ("svc_alice".to_string(), true),
            ("svc_backup".to_string(), true)
        ],
        "every allow is journaled under the certificate's subject"
    );
    let adds = units
        .iter()
        .flatten()
        .filter(|r| matches!(r, RecordData::AddVertex { .. }))
        .count();
    assert_eq!(adds, 2, "each authenticated session wrote one node");
}

/// WPT-1.1, the TCP+mTLS leg: the same workload over UDS and over TCP with
/// TLS leaves the same state, the same bytes, the same journal.
#[test]
fn wpt_1_1_tcp_with_tls_leaves_what_uds_leaves() {
    let pki = Pki::new();
    let run = |name: &str, over_tls: bool| -> Vec<(PathBuf, Vec<u8>)> {
        let fx = database(name);
        let mut tune = Tune::default();
        let engine = if over_tls {
            tune.tls = Some(pki.server_config());
            scram_engine(&[("alice", "a")], TlsState::Require)
        } else {
            uds_peer_engine()
        };
        let handle = start(&fx, tune.clone(), engine, over_tls);
        let mut session = if over_tls {
            tls_session(
                handle.tcp.expect("a tcp listener"),
                pki.client_config(None, &versions()),
                "alice",
                "a",
                1,
            )
        } else {
            Session::connect_uds(&fx, &tune, 1)
        };
        let project = node_of(&session.create("project", None));
        let task = node_of(&session.create("task", Some(project)));
        assert_eq!(
            session.set_title(task, "written once").frame_type,
            FrameType::Ack
        );
        session.bye();
        handle.shutdown().expect("kernel back");
        tree(&fx.dir)
    };
    let uds = run("wpt-1-1-uds", false);
    let tls = run("wpt-1-1-tls", true);
    assert!(!uds.is_empty());
    assert_eq!(uds, tls, "the same state, the same bytes, the same journal");
}

/// STARTTLS is granted only where it can be done (§12.25): not on a
/// listener without a certificate, not to a client that did not ask in
/// HELLO, never on UDS, never after AUTH, never twice — each refusal is
/// `CAPABILITY_MISMATCH` naming STARTTLS, and a session goes on after it.
#[test]
fn starttls_is_refused_where_it_cannot_be_done() {
    let fx = database("starttls-rules");
    let pki = Pki::new();

    // No certificate: the capability is not granted.
    let plain = start(
        &fx,
        Tune::default(),
        scram_engine(&[("alice", "a")], TlsState::Any),
        true,
    );
    let mut conn = Conn::tcp(plain.tcp.expect("a tcp listener"));
    let params = hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(PIPELINE | WATCH),
        "no STARTTLS without a certificate"
    );
    conn.send(FrameType::StartTls, &tlv(&[]));
    let err = conn.recv().expect("an ERROR");
    let (code, hint, _) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);
    assert!(hint.contains("STARTTLS"), "{hint}");
    // On UDS the capability is not granted either, and the frame is refused.
    let mut conn = Conn::uds(&fx.sock);
    let params = hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    assert_eq!(params.get_u64(CAPABILITIES), Some(PIPELINE | WATCH));
    conn.send(FrameType::StartTls, &tlv(&[]));
    let err = conn.recv().expect("an ERROR");
    let (code, hint, detail) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);
    assert_eq!(hint, "STARTTLS");
    assert!(detail.contains("TCP"), "{detail}");
    plain.shutdown().expect("kernel back");

    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Any),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let config = pki.client_config(None, &versions());

    // Not asked for in HELLO: refused by name, the connection stays
    // plaintext and usable.
    let mut conn = Conn::tcp(addr);
    let params = hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    assert_eq!(params.get_u64(CAPABILITIES), Some(PIPELINE | WATCH));
    conn.send(FrameType::StartTls, &tlv(&[]));
    let err = conn.recv().expect("an ERROR");
    let (code, _, detail) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);
    assert!(detail.contains("capability"), "{detail}");

    // Twice: refused inside TLS too.
    let (mut conn, _) = tls_conn(addr, config.clone(), PIPELINE | WATCH);
    conn.send(FrameType::StartTls, &tlv(&[]));
    let err = conn.recv().expect("an ERROR");
    let (code, _, _) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);

    // After AUTH: refused, and the session goes on.
    let mut session = tls_session(addr, config, "alice", "a", 1);
    let err = session.request(FrameType::StartTls, tlv(&[]));
    let (code, _, detail) = error_of(&err);
    assert_eq!(code, codes::CAPABILITY_MISMATCH);
    assert!(detail.contains("before AUTH"), "{detail}");
    assert_eq!(session.ping().frame_type, FrameType::Pong);
    session.bye();
    handle.shutdown().expect("kernel back");
}

/// §4, §12.25: a rule under `require` admits no plaintext TCP connection —
/// AUTH is refused there — and admits the connection after STARTTLS; a
/// client certificate on that connection satisfies it as well.
#[test]
fn a_rule_that_requires_tls_admits_no_plaintext_and_the_starttls_connection() {
    let fx = database("tls-require");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let refused = |conn: Conn| {
        let mut conn = conn;
        hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
        let frames = scram(&mut conn, &mut ScramClient::new("alice", "a"));
        error_of(frames.last().expect("frames")).0
    };
    assert_eq!(refused(Conn::tcp(addr)), codes::AUTH_FAILED);

    tls_session(addr, pki.client_config(None, &versions()), "alice", "a", 1).bye();
    let presented = pki.client("alice", &[]);
    let (conn, _) = tls_conn(
        addr,
        pki.client_config(Some(&presented), &versions()),
        PIPELINE | WATCH,
    );
    match scram_after_hello(conn, "alice", "a", None, 2) {
        Reconnect::Attached(session) => session.bye(),
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    }
    handle.shutdown().expect("kernel back");
}

/// §4: `scram_sha_256_plus` takes only a client that binds the exchange to
/// the TLS channel; without TLS there is no channel to bind, whoever asks.
#[test]
fn scram_sha_256_plus_takes_only_a_client_bound_to_the_channel() {
    let fx = database("scram-plus");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let plus = |tls_rule: TlsState| {
        let mut engine = scram_engine(&[("alice", "a")], tls_rule);
        engine.policy.rules[1].methods = vec![AuthMethod::ScramSha256Plus];
        engine
    };
    let handle = start(&fx, tune, plus(TlsState::Require), true);
    let addr = handle.tcp.expect("a tcp listener");
    let config = pki.client_config(None, &versions());

    let (conn, _) = tls_conn(addr, config.clone(), PIPELINE | WATCH);
    let mut frames = scram(&mut { conn }, &mut ScramClient::new("alice", "a"));
    let last = frames.pop().expect("ERROR");
    // DEC-52 (D3): refused by name, apart from a failed password.
    let (code, hint, _) = error_of(&last);
    assert_eq!(
        code,
        codes::CAPABILITY_MISMATCH,
        "an unbound client under a binding rule"
    );
    assert!(hint.contains("SCRAM-SHA-256-PLUS"), "{hint}");
    let (conn, _) = tls_conn(addr, config, PIPELINE | WATCH);
    match scram_with(conn, ScramClient::bound("alice", "a"), None, 1) {
        Reconnect::Attached(session) => session.bye(),
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    }
    handle.shutdown().expect("kernel back");

    let plain = start(&fx, Tune::default(), plus(TlsState::Any), true);
    let addr = plain.tcp.expect("a tcp listener");
    let mut conn = Conn::tcp(addr);
    hello(&mut conn, PIPELINE | WATCH, 64 * 1024);
    let mut frames = scram(&mut conn, &mut ScramClient::bound("alice", "a"));
    let last = frames.pop().expect("ERROR");
    // DEC-52 (D3): refused by name here too.
    let (code, hint, _) = error_of(&last);
    assert_eq!(
        code,
        codes::CAPABILITY_MISMATCH,
        "no channel to bind on a plaintext connection"
    );
    assert!(hint.contains("SCRAM-SHA-256-PLUS"), "{hint}");
    plain.shutdown().expect("kernel back");
}

/// §12.25: a client certificate the host CA did not sign fails the
/// handshake — the connection ends there, before any AUTH, and the refusal
/// is on the security channel — and a client that sends STARTTLS and then
/// falls silent is closed when the keepalive budget runs out.
#[test]
fn an_untrusted_client_certificate_fails_the_handshake_and_a_silent_one_ends_at_the_budget() {
    capture_logs();
    let fx = database("tls-refusals");
    let pki = Pki::new();
    let mut tune = Tune {
        keepalive_ms: 200,
        keepalive_misses: 2,
        ..Tune::default()
    };
    tune.tls = Some(pki.server_config());
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");

    let other = Pki::new();
    let (cert, key) = other.client("mallory", &[]);
    let mut conn = Conn::tcp(addr);
    hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    conn.send(FrameType::StartTls, &tlv(&[]));
    // A TLS 1.3 client finishes its side before the server judges its
    // certificate: the refusal comes with the first exchange after it.
    let mut conn = conn
        .try_start_tls(pki.client_config(Some(&(cert, key)), &versions()))
        .expect("the client's side of the handshake");
    let client = ScramClient::new("alice", "a");
    let map = tlv(&[
        (REQUEST_ID, u64le(2)),
        (AUTH_METHOD, b"scram_sha_256".to_vec()),
        (AUTH_STEP, vec![1]),
        (AUTH_DATA, client.client_first().into_bytes()),
    ]);
    conn.send(FrameType::Auth, &map);
    assert!(
        conn.closes_within(Duration::from_secs(5)),
        "the server refuses the certificate: no AUTH is answered, the connection ends"
    );
    assert!(
        logged_within(&["security.tls_handshake_failed"], Duration::from_secs(2)),
        "the refusal is on the security channel"
    );

    // STARTTLS, then nothing: the handshake has the keepalive budget.
    let mut conn = Conn::tcp(addr);
    hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    conn.send(FrameType::StartTls, &tlv(&[]));
    let started = Instant::now();
    assert!(
        conn.closes_within(Duration::from_secs(5)),
        "the silent client is closed"
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(3),
        "at the budget: {elapsed:?}"
    );
    handle.shutdown().expect("kernel back");
}

/// A frame larger than one socket read travels whole under TLS: the rest of
/// it is already decrypted in the connection while the socket is empty.
#[test]
fn a_frame_larger_than_one_read_travels_whole_under_tls() {
    let fx = database("tls-big-frame");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let mut session = tls_session(
        handle.tcp.expect("a tcp listener"),
        pki.client_config(None, &versions()),
        "alice",
        "a",
        1,
    );
    let node = node_of(&session.create("project", None));
    let big = "x".repeat(48 * 1024);
    assert_eq!(
        session.set_title(node, &big).frame_type,
        FrameType::Ack,
        "48 KiB in one frame"
    );
    session.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(
        cells(&kernel, node, "title"),
        vec![(0, Value::str(big.as_str()).expect("value"))],
        "the value arrived whole"
    );
}

/// §12.23 inside §12.25: a RESUME offered after STARTTLS reattaches the
/// session the token was issued to.
#[test]
fn a_resume_token_offered_inside_tls_reattaches_the_session() {
    let fx = database("tls-resume");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let config = pki.client_config(None, &versions());
    let caps = PIPELINE | WATCH | RESUME_CAP;

    let first = match scram_after_hello(
        tls_conn(addr, config.clone(), caps).0,
        "alice",
        "a",
        None,
        1,
    ) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    assert!(
        !first.token().is_empty(),
        "a resumable session carries a token"
    );
    let token = first.crash();

    let (conn, params) = tls_conn(addr, config, caps);
    assert_eq!(
        params.get_u64(RESUME_TTL),
        Some(Tune::default().resume_ttl_s)
    );
    match scram_after_hello(conn, "alice", "a", Some(&token), 1) {
        Reconnect::Attached(session) => assert_eq!(session.session_id(), 1, "the same session"),
        Reconnect::Expired { error, .. } => panic!("reattached: {}", describe(&error)),
    }
    handle.shutdown().expect("kernel back");
}

// -- the Host: the files, the policy check, the served listener ---------------------

/// The Host serves TLS from `auth.tls_cert_file`, `auth.tls_key_file` and
/// `auth.tls_ca_file` — relative paths under the Host directory — and a
/// TCP client completes STARTTLS and SCRAM against a `require` rule. A
/// policy rule under `verify_full` without the CA file, or a certificate
/// file that is not there, keeps the Host from starting, naming the key.
#[test]
fn the_host_serves_tls_from_its_files_and_refuses_what_the_policy_needs() {
    let host_dir = test_dir("host-tls");
    let options = options();
    let mut host = latticedb::host::Host::open(&host_dir).expect("the Host");
    host.create_database("db", &options)
        .expect("create the database");
    let (mut kernel, _) = host
        .open_database("db", options.clone())
        .expect("open the database");
    install_fixture(&mut kernel);
    kernel.close().expect("close");

    let pki = Pki::new();
    let (cert, key, ca) = pki.write(&host_dir);
    std::fs::write(
        host_dir.join("policies.toml"),
        "# the data plane: UDS by the kernel's credentials, TCP only over TLS\n\
         [[rules]]\n\
         listener = \"uds\"\n\
         database = \"any\"\n\
         subject = \"*\"\n\
         source = \"any\"\n\
         tls = \"any\"\n\
         method = \"uds_peer\"\n\
         scope = [\"all\"]\n\n\
         [[rules]]\n\
         listener = \"tcp\"\n\
         database = \"any\"\n\
         subject = \"*\"\n\
         source = \"any\"\n\
         tls = \"require\"\n\
         method = \"scram_sha_256\"\n\
         scope = [\"all\"]\n",
    )
    .expect("the policy table");
    let mut secrets = lattice_wire::secrets::SecretsFile::default();
    secrets
        .set_password("alice", "a", &[0x42; 16])
        .expect("the verifier");
    secrets.save(&host_dir.join("secrets.toml")).expect("save");
    std::fs::write(host_dir.join("identity.toml"), "[uds]\n").expect("the identity map");

    // The run directory is beside the data (SPEC-02 §12.49), and goes with
    // it (TASKS.md T-525).
    host_dir.also_removes(format!("{}.run", host_dir.path().display()));
    let config = |cert: &str, key: &str, ca: &str| {
        let mut config = latticedb::config::profiles::load_profile("dev").expect("the dev profile");
        config.network.listen_tcp = "127.0.0.1:0".into();
        // The auth files this test wrote beside the data, and the socket in
        // a run directory of its own: runtime is not data (SPEC-02 §12.49).
        config.host.data_dir = ".".into();
        config.network.listen_uds = format!("{}.run/latticedb.sock", host_dir.display());
        config.auth.policy_table_path = "policies.toml".into();
        config.auth.verifier_path = "secrets.toml".into();
        config.auth.identity_map_path = "identity.toml".into();
        config.auth.tls_cert_file = cert.into();
        config.auth.tls_key_file = key.into();
        config.auth.tls_ca_file = ca.into();
        config
    };
    let serve = |config: &latticedb::config::HostConfig| {
        latticedb::host_serve::start(&latticedb::host_serve::ServeCommand {
            located: latticedb::locate::Located::from_parts(config.clone(), &host_dir, &host_dir),
            databases: vec!["db".into()],
        })
    };
    let relative = config("server-cert.pem", "server-key.pem", "client-ca.pem");
    let running = serve(&relative).expect("the Host starts with the files in place");
    let (mut conn, _) = tls_conn(
        running.handle().tcp.expect("the TCP listener"),
        pki.client_config(None, &versions()),
        PIPELINE | WATCH,
    );
    let mut client = ScramClient::new("alice", "a");
    let frames = scram(&mut conn, &mut client);
    assert_eq!(
        frames.last().expect("frames").frame_type,
        FrameType::Ready,
        "SCRAM over TLS against the Host"
    );
    conn.send(
        FrameType::CreateNode,
        &tlv(&[
            (REQUEST_ID, u64le(10)),
            (w::GRAPH, b"pm".to_vec()),
            (w::TYPE_KEY, b"project".to_vec()),
        ]),
    );
    let ack = conn.recv().expect("the ACK");
    assert_eq!(ack.frame_type, FrameType::Ack, "{}", describe(&ack));
    conn.send(FrameType::Bye, &tlv(&[(REQUEST_ID, u64le(11))]));
    running.stop().expect("the Host stops");

    // The same files by absolute path, and `network.proxy_protocol`
    // reaching the listener: the header is now the connection's first bytes.
    let mut proxied = config(
        &cert.display().to_string(),
        &key.display().to_string(),
        &ca.display().to_string(),
    );
    proxied.network.proxy_protocol = true;
    let running = serve(&proxied).expect("absolute paths serve too");
    let addr = running.handle().tcp.expect("the TCP listener");
    let mut conn = Conn::tcp(addr);
    conn.write(&proxy_v2([203, 0, 113, 9], 4242, [127, 0, 0, 1], 5432));
    let params = hello(&mut conn, PIPELINE | WATCH | STARTTLS_CAP, 64 * 1024);
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(PIPELINE | WATCH | STARTTLS_CAP),
        "the Host's listener grants STARTTLS from its files"
    );
    let mut bare = Conn::tcp(addr);
    bare.send(FrameType::Hello, &tlv(&[(REQUEST_ID, u64le(1))]));
    assert!(
        bare.closes_within(Duration::from_secs(5)),
        "without a header the connection closes before any frame"
    );
    running.stop().expect("the Host stops");

    let refused = |started: Result<
        latticedb::host_serve::RunningHost,
        latticedb::host_serve::HostServeError,
    >| match started {
        Ok(_) => panic!("the Host started"),
        Err(e) => e.to_string(),
    };
    let missing = config("absent.pem", "server-key.pem", "client-ca.pem");
    let err = refused(serve(&missing));
    assert!(err.contains("auth.tls_cert_file"), "{err}");

    std::fs::write(
        host_dir.join("policies.toml"),
        "# a rule the files cannot carry\n\
         [[rules]]\n\
         listener = \"tcp\"\n\
         database = \"any\"\n\
         subject = \"svc_*\"\n\
         source = \"any\"\n\
         tls = \"verify_full\"\n\
         method = \"client_cert\"\n\
         scope = [\"read_subtree\"]\n",
    )
    .expect("the policy table");
    let no_ca = config("server-cert.pem", "server-key.pem", "");
    let err = refused(serve(&no_ca));
    assert!(err.contains("auth.tls_ca_file"), "{err}");
    assert!(err.contains("verify_full"), "{err}");
}

// -- the pooler's resumption credential (SPEC-02 §12.38; T-405) ----------------------

const POOLER_TOKEN: u16 = 0x0026;
/// The address a pooler connects from: its policy rule is keyed on it.
const POOLER_IP: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));

/// A host whose TCP listener carries TLS. SCRAM is admitted from anywhere;
/// with `admitted`, the pooler's method is admitted from `POOLER_IP` alone
/// — the policy keys on source, never on the method attempted (§4), so the
/// pooler's address is what tells its connections from everyone else's.
struct Front {
    pki: Pki,
    addr: SocketAddr,
    tune: Tune,
}

fn front_pooler(name: &str, admitted: bool) -> (Fixture, ServeHandle, Front) {
    let fx = database(name);
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let mut rules = Vec::new();
    if admitted {
        rules.push(PolicyRule {
            listener: "tcp".into(),
            database: "any".into(),
            subject_pattern: "*".into(),
            source: POOLER_IP.to_string(),
            tls_state: TlsState::VerifyCa,
            methods: vec![AuthMethod::PoolerToken],
            scope_bound: vec!["all".into()],
        });
    }
    rules.push(PolicyRule {
        listener: "tcp".into(),
        database: "any".into(),
        subject_pattern: "*".into(),
        source: "any".into(),
        tls_state: TlsState::Require,
        methods: vec![AuthMethod::ScramSha256],
        scope_bound: vec!["all".into()],
    });
    let mut engine = AuthEngine::new(PolicyTable { rules });
    engine.set_verifier("alice", "a");
    let handle = start(&fx, tune.clone(), engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    (fx.clone(), handle, Front { pki, addr, tune })
}

/// HELLO and STARTTLS from `local`, presenting `client` when given.
fn tls_from(
    local: Option<std::net::IpAddr>,
    front: &Front,
    client: Option<&(rcgen::Certificate, rcgen::KeyPair)>,
) -> Conn {
    let mut conn = Conn::tcp_from(local, front.addr);
    let params = hello(
        &mut conn,
        PIPELINE | WATCH | RESUME_CAP | STARTTLS_CAP,
        64 * 1024,
    );
    assert_eq!(
        params.get_u64(CAPABILITIES),
        Some(PIPELINE | WATCH | RESUME_CAP | STARTTLS_CAP)
    );
    conn.send(FrameType::StartTls, &tlv(&[]));
    conn.start_tls(front.pki.client_config(client, &versions()))
}

/// SCRAM over `conn`: the session its READY starts, and that READY.
fn scram_ready(conn: Conn, user: &str, password: &str, expected_id: u64) -> (Session, TlvMap) {
    let mut conn = conn;
    let mut client = ScramClient::new(user, password);
    let mut frames = scram(&mut conn, &mut client);
    let last = frames.pop().expect("READY or ERROR");
    assert_eq!(last.frame_type, FrameType::Ready, "{}", describe(&last));
    let ready = decode(&last);
    (Session::from_ready(conn, &ready, expected_id), ready)
}

fn base64(bytes: &[u8]) -> String {
    lattice_wire::crypto::base64_encode(bytes)
}

/// WPT-4.7: the credential is issued in READY — only where the policy
/// admits the method, only to a connection that presented a certificate the
/// host CA verified — and a session starts all the same without one.
#[test]
fn wpt_4_7_a_verified_client_receives_the_credential_where_the_policy_admits_it() {
    capture_logs();
    for admitted in [true, false] {
        let (_fx, handle, front) = front_pooler(&format!("pooler-token-{admitted}"), admitted);
        let pooler = front.pki.client("pooler", &[]);
        let with = front.pki.client_config(Some(&pooler), &versions());
        let without = front.pki.client_config(None, &versions());

        let (mut session, ready) =
            scram_ready(tls_from(None, &front, Some(&pooler)), "alice", "a", 1);
        let credential = ready.get(POOLER_TOKEN);
        if admitted {
            assert_eq!(
                credential.map(<[u8]>::len),
                Some(lattice_wire::pooler::MIN_LEN + "alice".len()),
                "the host's statement about the subject that authenticated"
            );
            assert!(
                logged_within(
                    &[
                        "security.auth_succeeded",
                        "\"method\":\"scram_sha_256\"",
                        "\"subject\":\"alice\""
                    ],
                    Duration::from_secs(2)
                ),
                "the security log names the subject and the method (ARCHITECTURE §12)"
            );
        } else {
            assert!(
                credential.is_none(),
                "no rule admits the method: nothing is issued"
            );
        }
        assert_eq!(session.create("project", None).frame_type, FrameType::Ack);
        session.bye();

        // No certificate: no binder, so no credential — whichever the policy says.
        let (mut session, ready) = scram_ready(tls_from(None, &front, None), "alice", "a", 2);
        assert!(
            ready.get(POOLER_TOKEN).is_none(),
            "no certificate, no credential"
        );
        assert_eq!(session.create("project", None).frame_type, FrameType::Ack);
        session.bye();
        let _ = (with, without, handle.shutdown().expect("kernel back"));
    }
}

/// WPT-4.8: the pooler's fresh connection — from its own address, with its
/// own certificate — offers the client's token and authenticates with the
/// credential. The session is reattached under its own subject: what
/// accrued while the client was away arrives, the pooler's connection
/// writes as that subject, and the READY carries a fresh token, secret and
/// credential.
#[test]
fn wpt_4_8_the_credential_resumes_the_session_from_the_poolers_address_and_certificate() {
    capture_logs();
    let (fx, handle, front) = front_pooler("pooler-resume", true);
    let pooler = front.pki.client("pooler", &[]);

    // The client's own connection.
    let (mut session, ready) = scram_ready(tls_from(None, &front, Some(&pooler)), "alice", "a", 1);
    let session_id = session.session_id();
    let token = ready.get(RESUME_TOKEN).expect("a token").to_vec();
    let credential = ready.get(POOLER_TOKEN).expect("the credential").to_vec();
    let sub = decode(&session.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    let project = node_of(&session.create("project", None));
    drop(session);
    settle();

    // While the client is away, another session's unit accrues.
    let (mut other, _) = scram_ready(tls_from(None, &front, None), "alice", "a", 2);
    let accrued = node_of(&other.create("task", Some(project)));
    other.bye();
    settle();

    // The pooler's fresh connection: RESUME, then AUTH by the credential.
    let mut conn = tls_from(Some(POOLER_IP), &front, Some(&pooler));
    conn.send(
        FrameType::Resume,
        &tlv(&[(REQUEST_ID, u64le(2)), (RESUME_TOKEN, token.clone())]),
    );
    auth(&mut conn, "pooler_token", 1, &base64(&credential));
    let ready = conn.recv().expect("READY or ERROR");
    assert_eq!(ready.frame_type, FrameType::Ready, "{}", describe(&ready));
    let ready = decode(&ready);
    assert_eq!(
        ready.get_u64(SESSION_ID),
        Some(session_id),
        "the same session, reattached"
    );
    assert_ne!(
        ready.get(RESUME_TOKEN),
        Some(token.as_slice()),
        "a fresh token"
    );
    let fresh = ready.get(POOLER_TOKEN).expect("a fresh credential");
    assert_ne!(fresh, credential.as_slice());
    let mut resumed = Session::from_ready(conn, &ready, session_id);

    // What accrued arrives, and the connection acts as the subject.
    let written = node_of(&resumed.create("task", Some(project)));
    assert_eq!(resumed.ping().frame_type, FrameType::Pong);
    let events = resumed.events();
    assert!(
        events.iter().any(|e| {
            e.get_u64(WATCH_ID) == Some(watch)
                && get_u32(e, EVENT_NODE) == Some(accrued)
                && e.get(EVENT_KIND) == Some(&[KIND_STRUCT][..])
        }),
        "the unit that committed while the client was away: {}",
        events
            .iter()
            .map(|e| format!("{e:?}"))
            .collect::<Vec<_>>()
            .join("; ")
    );
    assert!(
        logged_within(
            &[
                "security.auth_succeeded",
                "\"method\":\"pooler_token\"",
                "\"subject\":\"alice\""
            ],
            Duration::from_secs(2)
        ),
        "the security log names the method and the subject it carried"
    );
    resumed.bye();
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 3, "project, the other's task, the pooler's");
    assert_eq!(state_of(&kernel, written), key("open").as_str());
    let units = journal_units(&fx.dir);
    let last_allow = units
        .iter()
        .flatten()
        .filter_map(|r| match r {
            RecordData::Authz { subject, allow, .. } => Some((subject.clone(), *allow)),
            _ => None,
        })
        .next_back();
    assert_eq!(
        last_allow,
        Some(("alice".to_string(), true)),
        "the pooler's connection is authorized, and journaled, as its subject"
    );
}

/// Every fault of a credential is the one generic answer (§4, WPT-4.5) —
/// another certificate, the wrong address, no certificate, a flipped bit,
/// not a credential at all — and each counts towards the source's cooldown.
#[test]
fn every_fault_of_a_credential_is_the_generic_refusal() {
    capture_logs();
    let (_fx, handle, front) = front_pooler("pooler-refusals", true);
    let a = front.pki.client("pooler-a", &[]);
    let b = front.pki.client("pooler-b", &[]);
    let (session, ready) = scram_ready(tls_from(None, &front, Some(&a)), "alice", "a", 1);
    let credential = ready.get(POOLER_TOKEN).expect("the credential").to_vec();
    session.bye();
    let refused = |local: Option<std::net::IpAddr>,
                   client: Option<&(rcgen::Certificate, rcgen::KeyPair)>,
                   what: &str,
                   data: String| {
        let mut conn = tls_from(local, &front, client);
        auth(&mut conn, "pooler_token", 1, &data);
        let reply = conn.recv().expect("READY or ERROR");
        assert_eq!(
            reply.frame_type,
            FrameType::Error,
            "{what}: {}",
            describe(&reply)
        );
        assert_eq!(error_of(&reply).0, codes::AUTH_FAILED, "{what}");
    };
    refused(
        None,
        Some(&a),
        "the client's address, where the rule wants SCRAM",
        base64(&credential),
    );
    // Five times over: a fault the listener answers before the engine is
    // cheap and cannot succeed, so it is no authentication failure — the
    // source's count does not move.
    for _ in 0..5 {
        refused(
            Some(POOLER_IP),
            None,
            "no certificate to bind to",
            base64(&credential),
        );
    }
    refused(
        Some(POOLER_IP),
        Some(&a),
        "not base64",
        "!not base64!".to_string(),
    );
    // None of those reached the engine, so none counts: a good credential
    // is still admitted from the source.
    let mut conn = tls_from(Some(POOLER_IP), &front, Some(&a));
    auth(&mut conn, "pooler_token", 1, &base64(&credential));
    let ready = conn.recv().expect("READY or ERROR");
    assert_eq!(
        ready.frame_type,
        FrameType::Ready,
        "no failure counted yet: {}",
        describe(&ready)
    );
    let admitted = Session::from_ready(conn, &decode(&ready), 2);
    admitted.bye();
    // What reaches the engine and fails counts. First the binder's own
    // refusal: the same credential from another certificate the same CA
    // signed.
    refused(
        Some(POOLER_IP),
        Some(&b),
        "another certificate",
        base64(&credential),
    );
    // Then tampered credentials, until the source is in cooldown — and a
    // good one is refused before the credential is read at all.
    let min_len = lattice_wire::pooler::MIN_LEN;
    for at in [
        9,
        20,
        min_len - 1,
        credential.len() - 1,
        credential.len() - 2,
    ] {
        let mut tampered = credential.clone();
        tampered[at] ^= 0x80;
        refused(
            Some(POOLER_IP),
            Some(&a),
            &format!("a flipped bit at {at}"),
            base64(&tampered),
        );
    }
    refused(
        Some(POOLER_IP),
        Some(&a),
        "the cooldown",
        base64(&credential),
    );
    assert!(logged(&[
        "security.auth_failed",
        "\"method\":\"pooler_token\""
    ]));
    assert!(logged(&["security.cooldown_active"]));
    assert!(
        !logged(&["security.auth_failed", "\"subject\":\"alice\""]),
        "a failure never names the subject it attempted"
    );
    handle.shutdown().expect("kernel back");
}

/// A credential past its TTL is refused like any other — on the engine's
/// own clock, with nothing else against the source.
#[test]
fn a_credential_past_its_ttl_is_refused() {
    capture_logs();
    let fx = database("pooler-expired");
    let pki = Pki::new();
    let tune = Tune {
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let mut engine = AuthEngine::new(PolicyTable {
        rules: vec![
            PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "*".into(),
                source: POOLER_IP.to_string(),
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
    });
    engine.set_verifier("alice", "a");
    let now = Arc::new(std::sync::atomic::AtomicU64::new(5_000));
    let clock = Arc::clone(&now);
    engine.now_ms = Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst));
    let ttl_ms = tune.resume_ttl_s.saturating_mul(1000);
    let handle = start(&fx, tune, engine, true);
    let addr = handle.tcp.expect("a tcp listener");
    let front = Front {
        pki,
        addr,
        tune: Tune::default(),
    };
    let pooler = front.pki.client("pooler", &[]);
    let (session, ready) = scram_ready(tls_from(None, &front, Some(&pooler)), "alice", "a", 1);
    let credential = ready.get(POOLER_TOKEN).expect("the credential").to_vec();
    session.bye();
    let present = |what: &str| {
        let mut conn = tls_from(Some(POOLER_IP), &front, Some(&pooler));
        auth(&mut conn, "pooler_token", 1, &base64(&credential));
        let reply = conn.recv().expect("READY or ERROR");
        assert_eq!(
            reply.frame_type,
            FrameType::Ready,
            "{what}: {}",
            describe(&reply)
        );
        Session::from_ready(conn, &decode(&reply), 2)
    };
    // Inside its life: a session of its subject, on the pooler's connection.
    let mut inside = present("inside the TTL");
    assert_eq!(inside.create("project", None).frame_type, FrameType::Ack);
    inside.bye();
    // The TTL is the resume TTL; past it, refused.
    now.fetch_add(ttl_ms + 1, std::sync::atomic::Ordering::SeqCst);
    let mut conn = tls_from(Some(POOLER_IP), &front, Some(&pooler));
    auth(&mut conn, "pooler_token", 1, &base64(&credential));
    let reply = conn.recv().expect("READY or ERROR");
    assert_eq!(error_of(&reply).0, codes::AUTH_FAILED, "past the TTL");
    handle.shutdown().expect("kernel back");
}

/// The same over TLS (SPEC-02 §4, DEC-51): the end of the TLS stream is
/// said first — `close_notify`, then the socket's writing side — and the
/// drain is bounded by the keepalive budget, as it is without TLS.
#[test]
fn over_tls_a_fault_close_says_the_end_first_and_is_bounded_by_the_budget() {
    capture_logs();
    let fx = database("fault-lingering-tls");
    let pki = Pki::new();
    let tune = Tune {
        keepalive_ms: 200,
        keepalive_misses: 3,
        tls: Some(pki.server_config()),
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune,
        scram_engine(&[("alice", "a")], TlsState::Require),
        true,
    );
    let addr = handle.tcp.expect("a tcp listener");
    let config = pki.client_config(None, &latticedb::tls::protocol_versions());
    let (conn, _) = tls_conn(addr, config, PIPELINE);
    let mut session = match scram_after_hello(conn, "alice", "a", None, 1) {
        Reconnect::Attached(session) => session,
        Reconnect::Expired { error, .. } => panic!("{}", describe(&error)),
    };
    let mut bytes = Frame::new(FrameType::Ping, tlv(&[]).encode()).encode();
    bytes.extend([0x3F, 0, 0, 0, 0]);
    bytes.extend(Frame::new(FrameType::Ping, tlv(&[]).encode()).encode());
    bytes.extend(Frame::new(FrameType::Ping, tlv(&[]).encode()).encode());
    session.conn().write(&bytes);
    let pong = session
        .conn()
        .recv()
        .expect("the PING before the fault is answered");
    assert_eq!(pong.frame_type, FrameType::Pong, "{}", describe(&pong));
    let fault = session.conn().recv().expect("the ERROR for the fault");
    assert_eq!(fault.frame_type, FrameType::Error, "{}", describe(&fault));
    assert!(
        session.conn().ends_cleanly(Duration::from_secs(5)),
        "close_notify, then the end of the stream — not a reset"
    );
    std::thread::sleep(Duration::from_millis(50));
    let ping = Frame::new(FrameType::Ping, tlv(&[]).encode()).encode();
    session
        .conn()
        .try_write_socket(&ping)
        .expect("within the budget the listener still reads");
    session
        .conn()
        .try_write_socket(&ping)
        .expect("within the budget the listener still reads");
    std::thread::sleep(Duration::from_millis(2_500));
    let mut refused = false;
    for _ in 0..5 {
        if session.conn().try_write_socket(&ping).is_err() {
            refused = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        refused,
        "the socket is still held 3 s after a 600 ms budget"
    );
    handle.shutdown().expect("kernel back");
}
