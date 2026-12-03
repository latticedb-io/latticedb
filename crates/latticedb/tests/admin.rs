//! T-401 — the admin plane's listener (SPEC-02 §11, §12.41): TLS at origin
//! with a client certificate mandatory, the `Health` and `Metrics` services,
//! a plain `GET /metrics` for a scraper, and WPT-1.2's isolation of the two
//! planes. Every test drives the real listener as a client does — tonic
//! over tokio-rustls — and asserts the database through the kernel and the
//! journal it leaves behind.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use http_body_util::BodyExt;
use lattice_admin::pb::latticedb::admin::v1::{
    DatabaseRequest, LivenessRequest, LivenessResponse, health_client::HealthClient,
    metrics_client::MetricsClient,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

// -- an admin host -----------------------------------------------------------------

/// The admin listener's rule: every subject by client certificate, the
/// scopes the test names.
fn admin_rule(scopes: &[&str]) -> PolicyRule {
    PolicyRule {
        listener: "admin".into(),
        database: "any".into(),
        subject_pattern: "*".into(),
        source: "any".into(),
        tls_state: TlsState::VerifyFull,
        methods: vec![AuthMethod::ClientCert],
        scope_bound: scopes.iter().map(|s| s.to_string()).collect(),
    }
}

type Client = (rcgen::Certificate, rcgen::KeyPair);

/// One TLS connection to the admin listener, as hyper's traits see it.
type Tls = hyper_util::rt::TokioIo<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

/// The wire listener over the fixture's database (UDS, peer credentials:
/// `alice`) and the admin listener beside it over mTLS: the certificate
/// `admin` names the subject `admin`, admitted on listener `admin`.
struct AdminHost {
    handle: ServeHandle,
    fx: Fixture,
    pki: Pki,
    admin: SocketAddr,
    runtime: tokio::runtime::Runtime,
    /// The listener's clock, moved by hand.
    clock: Arc<std::sync::atomic::AtomicU64>,
}

fn admin_host() -> AdminHost {
    admin_host_with(false, |_| {})
}

fn admin_host_with(tcp: bool, tune_engine: impl FnOnce(&mut AuthEngine)) -> AdminHost {
    capture_logs();
    let fx = database("admin");
    admin_host_over(fx, tcp, tune_engine)
}

fn admin_host_over(fx: Fixture, tcp: bool, tune_engine: impl FnOnce(&mut AuthEngine)) -> AdminHost {
    let pki = Pki::new();
    let mut engine = uds_peer_engine();
    engine.policy.rules.push(admin_rule(&["administer"]));
    engine.cert_map.insert("admin".into(), "admin".into());
    tune_engine(&mut engine);
    let tune = Tune {
        admin: Some("127.0.0.1:0".parse().expect("loopback")),
        admin_tls: Some(
            pki.material()
                .admin_server_config()
                .expect("the admin listener's TLS"),
        ),
        ..Tune::default()
    };
    let clock = tune.clock.clone();
    let handle = start(&fx, tune, engine, tcp);
    let admin = handle
        .admin_address()
        .expect("the admin listener's address");
    AdminHost {
        handle,
        fx,
        pki,
        admin,
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test's runtime"),
        clock,
    }
}

/// One TLS connection to the admin listener: the client's roots, its
/// certificate when it has one, the provider the Host runs.
async fn dial_tls(
    pki: &Pki,
    client: Option<&Client>,
    addr: SocketAddr,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String> {
    let config = pki.client_config(client, &latticedb::tls::protocol_versions());
    let tcp = tokio::net::TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let name = rustls::pki_types::ServerName::try_from("localhost".to_string())
        .map_err(|_| "the server name".to_string())?;
    tokio_rustls::TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .map_err(|e| format!("the handshake: {e}"))
}

/// An established TLS connection as tonic's channel takes it: one stream,
/// spent on the channel's first connection.
#[derive(Clone)]
struct Connected(Arc<std::sync::Mutex<Option<Tls>>>);

impl tonic::codegen::Service<tonic::transport::Uri> for Connected {
    type Response = Tls;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _uri: tonic::transport::Uri) -> Self::Future {
        let io = self.0.lock().ok().and_then(|mut slot| slot.take());
        Box::pin(async move {
            io.ok_or_else(|| std::io::Error::other("the test's one connection is spent"))
        })
    }
}

impl AdminHost {
    /// The admin subject's certificate.
    fn admin_client(&self) -> Client {
        self.pki.client("admin", &[])
    }

    /// A gRPC channel to the admin listener, presenting `client`'s
    /// certificate; the handshake's failure is the answer when it fails.
    async fn channel(&self, client: Option<&Client>) -> Result<tonic::transport::Channel, String> {
        let io: Tls = hyper_util::rt::TokioIo::new(dial_tls(&self.pki, client, self.admin).await?);
        tonic::transport::Endpoint::from_static("https://localhost:443")
            .connect_with_connector(Connected(Arc::new(std::sync::Mutex::new(Some(io)))))
            .await
            .map_err(|e| format!("the channel: {e}"))
    }

    fn health(&self, client: Option<&Client>) -> HealthClient<tonic::transport::Channel> {
        let channel = self
            .runtime
            .block_on(self.channel(client))
            .expect("the channel");
        HealthClient::new(channel)
    }

    /// Liveness through a channel presenting `client`'s certificate: `Err`
    /// when nothing of the admin plane answers.
    fn liveness(&self, client: Option<&Client>) -> Result<(), tonic::Status> {
        let channel = self
            .runtime
            .block_on(self.channel(client))
            .map_err(tonic::Status::unavailable)?;
        let mut health = HealthClient::new(channel);
        self.runtime
            .block_on(health.liveness(LivenessRequest {}))
            .map(|_| ())
    }

    fn metrics(&self, client: Option<&Client>) -> MetricsClient<tonic::transport::Channel> {
        let channel = self
            .runtime
            .block_on(self.channel(client))
            .expect("the channel");
        MetricsClient::new(channel)
    }

    /// The exposition the `Metrics` service answers for `key`.
    fn scrape(&self, client: Option<&Client>, key: &str) -> String {
        let mut metrics = self.metrics(client);
        let answer = self
            .runtime
            .block_on(metrics.scrape(DatabaseRequest { key: key.into() }))
            .expect("the scrape");
        answer.into_inner().exposition
    }

    /// `GET /metrics` as a scraper sends it: HTTP/2 over the same mTLS —
    /// the status, the content type and the text.
    fn get_metrics(&self, client: Option<&Client>) -> (hyper::http::StatusCode, String, String) {
        self.runtime.block_on(async {
            let io: Tls = hyper_util::rt::TokioIo::new(
                dial_tls(&self.pki, client, self.admin)
                    .await
                    .expect("the TLS connection"),
            );
            let (mut sender, connection) =
                hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
                    .handshake(io)
                    .await
                    .expect("the HTTP/2 handshake");
            let driven = tokio::spawn(async move {
                let _ = connection.await;
            });
            let request = hyper::Request::builder()
                .method("GET")
                .uri("https://localhost/metrics")
                .body(http_body_util::Empty::<hyper::body::Bytes>::new())
                .expect("the request");
            let response = sender.send_request(request).await.expect("the response");
            let status = response.status();
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let body = response
                .into_body()
                .collect()
                .await
                .expect("the body")
                .to_bytes();
            let text = String::from_utf8(body.to_vec()).expect("UTF-8 text");
            driven.abort();
            (status, content_type, text)
        })
    }
}

// -- the exposition, as a scraper reads it ------------------------------------------

/// Every sample of an exposition: `(metric, labels sorted, value)`.
fn samples(text: &str) -> Vec<(String, String, f64)> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (metric, value) = line
                .split_once(' ')
                .unwrap_or_else(|| panic!("a sample line: {line}"));
            let value: f64 = value
                .parse()
                .unwrap_or_else(|_| panic!("a sample value: {line}"));
            match metric.split_once('{') {
                Some((name, labels)) => {
                    let mut labels: Vec<&str> = labels.trim_end_matches('}').split(',').collect();
                    labels.sort_unstable();
                    (name.to_owned(), labels.join(","), value)
                }
                None => (metric.to_owned(), String::new(), value),
            }
        })
        .collect()
}

/// The one sample of `metric` with exactly `labels`; panics when absent or
/// duplicated — an exposition a scraper cannot read is not one.
fn sample(text: &str, metric: &str, labels: &str) -> f64 {
    let found: Vec<f64> = samples(text)
        .into_iter()
        .filter(|(name, found, _)| name == metric && found == labels)
        .map(|(_, _, value)| value)
        .collect();
    assert_eq!(found.len(), 1, "{metric}{{{labels}}} once in:\n{text}");
    found[0]
}

const DB: &str = "database=\"db\"";

/// The journal's own span over its last `units` transactions, read back
/// after the kernel closed: the first frame of the first of them, the last
/// frame of the last, and the frames in between — BEGIN and COMMIT frames
/// included.
fn journal_units_span(dir: &Path, units: usize) -> (u64, u64, u64) {
    let mut spans = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        spans.push((txn.first_lsn, txn.last_lsn));
    })
    .expect("the journal recovers");
    let tail = spans.split_at(spans.len().saturating_sub(units)).1;
    assert_eq!(tail.len(), units, "the journal holds that many units");
    (
        tail[0].0,
        tail[tail.len() - 1].1,
        tail.iter().map(|(first, last)| last - first + 1).sum(),
    )
}

/// A wire HELLO as the harness sends it, for a connection the test reads
/// itself: the bytes of the frame.
fn hello_bytes() -> Vec<u8> {
    let map = tlv(&[
        (REQUEST_ID, u64le(7)),
        (DATABASE, b"db".to_vec()),
        (PROTOCOL_VERSION, u32le(WIRE_PROTOCOL_VERSION)),
        (CAPABILITIES, u64le(0)),
        (MAX_FRAME, u64le(64 * 1024)),
    ]);
    Frame::new(FrameType::Hello, map.encode()).encode()
}

/// One frame read off a TLS connection, byte for byte.
async fn read_frame(io: &mut tokio_rustls::client::TlsStream<tokio::net::TcpStream>) -> Frame {
    let mut header = [0u8; 5];
    io.read_exact(&mut header).await.expect("a frame header");
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    let mut payload = vec![0u8; len];
    io.read_exact(&mut payload).await.expect("a frame body");
    Frame::new(
        FrameType::from_byte(header[0]).expect("a known frame type"),
        payload,
    )
}

// -- the listener ------------------------------------------------------------------

/// §11, §12.41: the admin listener is TLS at origin and asks for a client
/// certificate outright. A plaintext client is cut off; a TLS client without
/// a certificate, or with one another CA signed, fails the handshake; a
/// certificate the identity map does not know completes the handshake, is
/// refused by name in the log, and gets no channel. The admitted subject's
/// attempt is logged too.
#[test]
fn the_admin_listener_is_tls_with_a_mandatory_client_certificate() {
    let host = admin_host();
    let client = host.admin_client();

    // Plaintext: the HTTP/2 preface on a TLS listener is no handshake —
    // the listener answers a TLS alert, then the connection ends.
    {
        let mut conn = Conn::tcp(host.admin);
        conn.write(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        conn.timeout(Some(Duration::from_secs(5)));
        let Conn::Tcp(sock) = &mut conn else {
            panic!("the plaintext connection")
        };
        let mut alert = [0u8; 8];
        let n = sock.read(&mut alert).expect("the listener answers");
        assert!(
            n >= 2 && alert[0] == 0x15 && alert[1] == 0x03,
            "a TLS alert, not HTTP: {:?}",
            &alert[..n]
        );
        assert!(
            conn.closes_within(Duration::from_secs(5)),
            "the connection ends after the alert"
        );
    }

    // TLS without a client certificate: the listener refuses. In TLS 1.3 the
    // client's own handshake stands, so the refusal meets its first byte —
    // and no call of it is ever served.
    assert!(
        host.liveness(None).is_err(),
        "no certificate, no call is served"
    );

    // A certificate another CA signed: the listener refuses it likewise.
    let stranger = Pki::new().client("admin", &[]);
    assert!(
        host.liveness(Some(&stranger)).is_err(),
        "a certificate the CA did not sign is served nothing"
    );

    // A certificate the CA signed that the identity map does not know: the
    // handshake stands, the policy refuses, the log says which.
    let unknown = host.pki.client("nobody", &[]);
    host.runtime
        .block_on(dial_tls(&host.pki, Some(&unknown), host.admin))
        .expect("the handshake itself stands");
    assert!(
        logged_within(
            &["\"event\":\"admin.auth\"", "\"outcome\":\"denied\""],
            Duration::from_secs(5)
        ),
        "the refused attempt is logged:\n{}",
        LOG.lock().map(|out| out.clone()).unwrap_or_default()
    );
    assert!(
        host.liveness(Some(&unknown)).is_err(),
        "a refused certificate is served nothing"
    );

    // The admitted subject: a channel, an answer, a log line.
    let mut health = host.health(Some(&client));
    let answer = host
        .runtime
        .block_on(health.liveness(LivenessRequest {}))
        .expect("liveness answers");
    assert_eq!(answer.get_ref(), &LivenessResponse {});
    assert!(
        logged_within(
            &[
                "\"event\":\"admin.auth\"",
                "\"outcome\":\"allowed\"",
                "\"subject\":\"admin\""
            ],
            Duration::from_secs(5)
        ),
        "the admitted attempt is logged:\n{}",
        LOG.lock().map(|out| out.clone()).unwrap_or_default()
    );
    let _ = health;
    let _ = host.handle.shutdown().expect("shutdown");
}

/// §11: liveness answers from the listener itself; readiness and status come
/// from the kernel thread and say what the kernel says — an unknown key is
/// not ready, by name; the LSN is the journal's; a database whose journal
/// crossed its checkpoint budget shows the checkpoint that ran.
#[test]
fn liveness_readiness_and_status_say_what_the_kernel_says() {
    capture_logs();
    let mut options = options();
    // Small enough that a few writes cross it (SPEC-03 §9.13).
    options.limits.checkpoint_journal_bytes = 4 * 1024;
    let fx = database_with("admin-status", options);
    let host = admin_host_over(fx, false, |_| {});
    let client = host.admin_client();
    let mut health = host.health(Some(&client));

    let unknown = host
        .runtime
        .block_on(health.readiness(DatabaseRequest { key: "nope".into() }))
        .expect("a readiness answer");
    assert!(!unknown.get_ref().ready);
    assert!(
        unknown
            .get_ref()
            .reason
            .contains("no database `nope` is served"),
        "{}",
        unknown.get_ref().reason
    );
    let ready = host
        .runtime
        .block_on(health.readiness(DatabaseRequest { key: "db".into() }))
        .expect("a readiness answer");
    assert!(ready.get_ref().ready, "{}", ready.get_ref().reason);
    assert!(
        ready.get_ref().reason.is_empty(),
        "nothing to explain when ready"
    );

    let fresh = host
        .runtime
        .block_on(health.status(DatabaseRequest { key: "db".into() }))
        .expect("a status answer")
        .into_inner();
    // The catalog the fixture installed is behind it. The MANIFEST stands
    // at the database's first snapshot — an empty one, made at creation —
    // and no checkpoint ran since open.
    let compaction = fresh.compaction.expect("the compaction state");
    let initial = compaction.last_checkpoint.expect("the initial snapshot");
    assert_eq!((initial.created_lsn, initial.parts), (0, 0));
    assert_eq!(compaction.checkpoints_auto, 0);
    assert_eq!(compaction.checkpoint_failures, 0);

    // Forty writes over the data plane; the first begins one frame after
    // where the status stood.
    let mut session = Session::connect_uds(&host.fx, &Tune::default(), 1);
    for _ in 0..40 {
        let reply = session.create("project", None);
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        let node = node_of(&reply);
        let reply = session.set_title(node, "a cell the checkpoint folds into a part");
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    }
    session.bye();

    let status = host
        .runtime
        .block_on(health.status(DatabaseRequest { key: "db".into() }))
        .expect("a status answer")
        .into_inner();
    assert!(status.last_lsn > 0);
    let compaction = status.compaction.expect("the compaction state");
    let checkpoint = compaction
        .last_checkpoint
        .expect("the journal crossed its budget: a checkpoint ran");
    assert!(compaction.checkpoints_auto >= 1, "{compaction:?}");
    assert_eq!(compaction.checkpoint_failures, 0);
    assert!(checkpoint.snapshot_id > initial.snapshot_id);
    assert!(
        checkpoint.created_lsn > 0 && checkpoint.parts > 0,
        "the checkpoint folded cells into parts: {checkpoint:?}"
    );
    assert!(checkpoint.created_lsn <= status.last_lsn);
    assert_eq!(
        compaction.lsns_since_checkpoint,
        status.last_lsn - checkpoint.created_lsn
    );

    // What the admin plane said is what the kernel says once it is back.
    let kernel = host.handle.shutdown().expect("shutdown");
    let standing = kernel.standing();
    assert_eq!(status.last_lsn, standing.last_lsn);
    let own = standing.checkpoint.expect("a checkpoint stands");
    assert_eq!(checkpoint.generation, own.generation);
    assert_eq!(checkpoint.snapshot_id, own.snapshot_id);
    assert_eq!(checkpoint.parts, own.parts);
    assert_eq!(checkpoint.created_lsn, own.created_lsn);
    assert_eq!(
        compaction.journal_bytes_since_checkpoint,
        standing.journal_bytes_since_checkpoint
    );
    assert_eq!(
        compaction.lsns_since_checkpoint,
        standing.lsns_since_checkpoint
    );
    assert_eq!(
        (compaction.checkpoints_auto, compaction.checkpoint_failures),
        (standing.checkpoints_auto, standing.checkpoint_failures)
    );
    kernel.close().expect("close");
    // Eighty units over the data plane: forty creates, forty attribute sets.
    let (first, last, _) = journal_units_span(&host.fx.dir, 80);
    assert_eq!(status.last_lsn, last, "the LSN is the journal's last frame");
    assert_eq!(
        fresh.last_lsn + 1,
        first,
        "before the writes: the frame before the first unit's"
    );
}

/// WPT-11.1 (SPEC-02 §11), the Host's half: a hundred writes over the data
/// plane as the Host's clock moves seven milliseconds a write; the counters
/// the admin plane exposes are exact, the last LSN is the journal's, and the
/// LSN rate is the journal's own frames over the clock's own span — to the
/// last bit.
#[test]
fn wpt_11_1_the_metrics_the_admin_plane_exposes_are_the_journal_s_truth() {
    capture_logs();
    // The kernel's clock and the listener's are one here, moved by hand.
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
    let fx = database_with("admin-wpt11", common::options_with(Arc::clone(&clock)));
    let host = admin_host_over(fx, false, |_| {});
    let mut session = Session::connect_uds(&host.fx, &Tune::default(), 1);
    for written in 0..100 {
        let reply = session.create("project", None);
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
        // The clock moves after every write but the last: 0.693 s in all,
        // not a round number of seconds, so a rate that ignored the clock
        // would read as a different number.
        if written < 99 {
            clock.fetch_add(7_000, Ordering::SeqCst);
        }
    }
    let text = host.scrape(Some(&host.admin_client()), "db");

    assert_eq!(
        sample(
            &text,
            "latticedb_ops_committed",
            &format!("{DB},op=\"create_node\"")
        ),
        100.0
    );
    assert_eq!(
        sample(
            &text,
            "latticedb_ops_refused",
            &format!("{DB},op=\"create_node\"")
        ),
        0.0
    );
    assert_eq!(
        sample(
            &text,
            "latticedb_ops_rolled_back",
            &format!("{DB},op=\"create_node\"")
        ),
        0.0
    );
    assert_eq!(sample(&text, "latticedb_units_committed_total", DB), 100.0);
    let rate = sample(&text, "latticedb_lsn_rate_per_second", DB);

    session.bye();
    let kernel = host.handle.shutdown().expect("shutdown");
    kernel.close().expect("close");
    let (first, last, frames) = journal_units_span(&host.fx.dir, 100);
    assert_eq!(sample(&text, "latticedb_lsn_last", DB), last as f64);
    assert!(
        frames >= 3 * 100,
        "BEGIN, the record, COMMIT: {frames} frames"
    );
    // The rate is the span of LSNs from the first unit's first frame to the
    // journal's last, over the clock's own span.
    assert_eq!(rate, ((last - first) as f64) / 0.693);
}

/// WPT-1.2 (SPEC-02 §1): each listener refuses the other's plane by name,
/// and nothing crosses. The HTTP/2 preface on a data-plane listener — UDS or
/// TCP — is answered `WRONG_PLANE` and the connection ends there, before any
/// AUTH could be read, so no session opens; a wire HELLO on the admin
/// listener is answered the same code, echoing the request's id, and
/// nothing but the end of the connection follows it — no HTTP/2 — and both
/// planes serve on.
#[test]
fn wpt_1_2_each_listener_refuses_the_other_plane() {
    let host = admin_host_with(true, |_| {});
    const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    // The data plane, over UDS.
    let mut conn = Conn::uds(&host.fx.sock);
    conn.write(PREFACE);
    let frame = conn.recv().expect("an ERROR frame");
    let (code, hint, _) = error_of(&frame);
    assert_eq!(code, codes::WRONG_PLANE);
    assert!(hint.contains("admin plane"), "{hint}");
    assert!(conn.closes_within(Duration::from_secs(5)));

    // The data plane, over TCP.
    let mut conn = Conn::tcp(host.handle.tcp.expect("the TCP listener"));
    conn.write(PREFACE);
    let frame = conn.recv().expect("an ERROR frame");
    assert_eq!(error_of(&frame).0, codes::WRONG_PLANE);
    assert!(conn.closes_within(Duration::from_secs(5)));
    assert!(
        logged_within(
            &["\"event\":\"host.wrong_plane\"", "\"listener\":\"uds\""],
            Duration::from_secs(5)
        ),
        "the UDS listener's refusal is logged:\n{}",
        LOG.lock().map(|out| out.clone()).unwrap_or_default()
    );
    assert!(
        logged_within(
            &["\"event\":\"host.wrong_plane\"", "\"listener\":\"tcp\""],
            Duration::from_secs(5)
        ),
        "the TCP listener's refusal is logged:\n{}",
        LOG.lock().map(|out| out.clone()).unwrap_or_default()
    );

    // The admin listener: a wire HELLO over its mTLS.
    let client = host.admin_client();
    host.runtime.block_on(async {
        let mut io = dial_tls(&host.pki, Some(&client), host.admin)
            .await
            .expect("the handshake");
        io.write_all(&hello_bytes()).await.expect("the HELLO");
        let frame = read_frame(&mut io).await;
        let (code, hint, _) = error_of(&frame);
        assert_eq!(code, codes::WRONG_PLANE);
        assert!(hint.contains("admin listener"), "{hint}");
        assert_eq!(
            decode(&frame).get_u64(REQUEST_ID),
            Some(7),
            "the reply echoes the request's id"
        );
        let mut byte = [0u8; 1];
        assert!(
            matches!(io.read(&mut byte).await, Ok(0)),
            "the connection ends after the ERROR"
        );
    });
    assert!(
        logged_within(&["\"event\":\"admin.wrong_plane\""], Duration::from_secs(5)),
        "the admin listener's refusal is logged:\n{}",
        LOG.lock().map(|out| out.clone()).unwrap_or_default()
    );

    let mut health = host.health(Some(&client));
    let answer = host
        .runtime
        .block_on(health.liveness(LivenessRequest {}))
        .expect("the admin plane serves on");
    assert_eq!(answer.get_ref(), &LivenessResponse {});
    let mut session = Session::connect_uds(&host.fx, &Tune::default(), 1);
    let reply = session.create("project", None);
    assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    session.bye();
    let _ = health;
    let _ = host.handle.shutdown().expect("shutdown");
}

/// §11: a scraper reads the same exposition over plain HTTP/2 — every
/// database's, labeled by key, in the text format's content type.
#[test]
fn get_metrics_serves_the_exposition_to_a_scraper() {
    let host = admin_host();
    let mut session = Session::connect_uds(&host.fx, &Tune::default(), 1);
    for _ in 0..3 {
        let reply = session.create("project", None);
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    }
    let (status, content_type, text) = host.get_metrics(Some(&host.admin_client()));
    assert_eq!(status, hyper::http::StatusCode::OK);
    assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
    assert!(text.contains("# TYPE latticedb_ops_committed counter\n"));
    assert_eq!(
        sample(
            &text,
            "latticedb_ops_committed",
            &format!("{DB},op=\"create_node\"")
        ),
        3.0
    );
    assert_eq!(
        sample(&text, "latticedb_lsn_last", DB),
        sample(
            &host.scrape(Some(&host.admin_client()), "db"),
            "latticedb_lsn_last",
            DB
        )
    );
    // Without a certificate no call is served.
    assert!(host.liveness(None).is_err());

    session.bye();
    let _ = host.handle.shutdown().expect("shutdown");
}

/// §12.41: a taken address is an error at start, and nothing is left running;
/// a missing certificate or client CA file is an error naming its key — the
/// admin listener never starts weaker than mTLS.
#[test]
fn a_taken_address_or_a_missing_file_refuses_to_start() {
    capture_logs();
    let host = admin_host();
    let fx = database("admin-taken");
    let pki = Pki::new();
    let mut engine = uds_peer_engine();
    engine.policy.rules.push(admin_rule(&["administer"]));
    let tune = Tune {
        admin: Some(host.admin),
        admin_tls: Some(
            pki.material()
                .admin_server_config()
                .expect("the admin listener's TLS"),
        ),
        ..Tune::default()
    };
    let error = match try_start(&fx, tune, engine, false) {
        Ok(_) => panic!("a taken address is refused at start"),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(
        text.contains("admin plane") && text.contains("bind"),
        "{text}"
    );
    // The kernel thread that had started is stopped: the writer's lock is free.
    let kernel = Kernel::open(&fx.dir, fx.options.clone())
        .expect("the database is not held")
        .0;
    kernel.close().expect("close");

    let none = TlsMaterial::none()
        .admin_server_config()
        .expect_err("no certificate")
        .to_string();
    assert!(none.contains("auth.tls_cert_file"), "{none}");
    let mut no_ca = pki.material();
    no_ca.client_roots.clear();
    let missing = no_ca
        .admin_server_config()
        .expect_err("no client CA")
        .to_string();
    assert!(missing.contains("auth.tls_ca_file"), "{missing}");
    // The data plane's listener takes the same material as it stands.
    assert!(
        no_ca.server_config(&[]).is_ok(),
        "the data plane verifies client certificates only when a CA is configured"
    );
    let _ = host.handle.shutdown().expect("shutdown");
}
