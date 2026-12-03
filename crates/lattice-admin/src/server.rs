//! The admin listener (SPEC-02 §11, §12.41): one TCP address, TLS at origin
//! with a mandatory client certificate, HTTP/2 only.
//!
//! The listener owns its accept loop, the TLS handshake and the first byte
//! of every connection: a wire-protocol frame arriving here is refused on
//! the wire's own terms (`WRONG_PLANE`, WPT-1.2) and never reaches HTTP/2.
//! Everything past that byte is HTTP/2 — the gRPC services and a plain
//! `GET /metrics` for a scraper — served per connection by hyper, as
//! tonic's own server loop serves it, so each connection's authenticated
//! subject is bound to its requests and to nothing else.
//!
//! No call runs on the runtime's threads: every one reaches a database
//! through [`AdminSource::call`], which blocks — on the kernel thread's
//! bounded queue — on a blocking thread (ARCHITECTURE §8).

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::task::JoinSet;
use tokio_rustls::rustls::ServerConfig;
use tonic::{Request, Response, Status};
use tower::util::ServiceExt;
use tracing::{debug, warn};

use crate::pb::latticedb::admin::v1::{
    CompactionState, DatabaseRequest, LivenessRequest, LivenessResponse, ReadinessResponse,
    ScrapeResponse, StatusResponse, health_server::HealthServer, metrics_server::MetricsServer,
    schema_admin_server::SchemaAdminServer, storage_server::StorageServer,
};

/// The listener's parameters — every one a host configuration value
/// (SPEC-02 §10).
#[derive(Clone)]
pub struct AdminOptions {
    /// `network.listen_admin`.
    pub address: SocketAddr,
    /// The listener's TLS (§12.41): built by `TlsMaterial::admin_server_config`
    /// — a client certificate is mandatory.
    pub tls: Arc<ServerConfig>,
    /// `resources.admin_threads`: the runtime's worker threads.
    pub workers: usize,
    /// What one call gets to answer: the listener's keepalive budget
    /// (`network.keepalive_interval_ms` × `network.keepalive_misses`).
    pub call_budget: Duration,
    /// The host's frame clamp (`network.max_frame_bytes`): what a refused
    /// wire frame may claim before it is cut off.
    pub max_frame_bytes: u64,
}

/// An authenticated connection: the subject its certificate names, and the
/// scope bound of the policy rule that admitted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub subject: String,
    pub source: SocketAddr,
    pub scopes: Vec<String>,
}

/// The database's standing, as its kernel thread reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseStatus {
    pub last_lsn: u64,
    /// `None` until a checkpoint stands — this open's or an earlier one's.
    pub checkpoint: Option<StandingCheckpoint>,
    /// The journal lag: bytes of journal a recovery would replay.
    pub journal_bytes_since_checkpoint: u64,
    pub lsns_since_checkpoint: u64,
    pub checkpoints_auto: u64,
    pub checkpoint_failures: u64,
}

/// What a checkpoint left: the MANIFEST's own standing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandingCheckpoint {
    pub generation: u64,
    pub snapshot_id: u64,
    pub parts: u64,
    pub created_lsn: u64,
}

/// What an RPC asks of the Host — a read, a dry run, or one of the two
/// control actions (the policy table, a checkpoint); never a data write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminCall {
    /// The database's standing.
    Status,
    /// The Prometheus exposition.
    Metrics,
    /// The dry run (§12.33): `ops` as `SCHEMA_TXN` carries them.
    PlanSchemaTxn { ops: Vec<u8> },
    /// Re-read the policy table.
    ReloadPolicyTable,
    /// The subjects the Host can authenticate.
    ListSubjects,
    /// The explicit checkpoint.
    TriggerCompaction,
}

impl AdminCall {
    /// Its name in the log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Metrics => "metrics",
            Self::PlanSchemaTxn { .. } => "plan_schema_txn",
            Self::ReloadPolicyTable => "reload_policy_table",
            Self::ListSubjects => "list_subjects",
            Self::TriggerCompaction => "trigger_compaction",
        }
    }
}

/// One op of a dry run: what the commit would do with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpPlan {
    pub op_index: u32,
    pub accepted: bool,
    /// Why not, when refused.
    pub error: String,
    /// R13: the rule and the live reference's path; empty otherwise.
    pub rule: String,
    pub path: String,
}

/// A dry run's answer: each op's outcome, and the schema epoch the catalog
/// stands at — unchanged, for a dry run writes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub ops: Vec<OpPlan>,
    pub schema_epoch: u64,
}

/// A call's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminAnswer {
    Status(DatabaseStatus),
    Metrics(String),
    Plan(Plan),
    /// The rules of the policy table now in force.
    PolicyRules(usize),
    Subjects(Vec<String>),
    /// What the checkpoint left — `None` when the MANIFEST holds none.
    Checkpoint(Option<StandingCheckpoint>),
}

/// Why a call did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminError {
    /// No database of that key is served.
    NotFound(String),
    /// The subject may not make that call.
    Denied {
        subject: String,
        reason: String,
    },
    /// The database's kernel thread is gone, or did not answer in time.
    Unavailable(String),
    /// What the call carried does not parse or does not hold: an `ops`
    /// payload the wire's decoder refuses, a policy table that does not
    /// load. Nothing changed.
    InvalidArgument(String),
    Internal(String),
}

impl AdminError {
    /// The gRPC status a caller sees. The text names the reason; nothing is
    /// swallowed into a generic code.
    pub fn status(&self) -> Status {
        match self {
            Self::NotFound(reason) => Status::not_found(reason.clone()),
            Self::Denied { subject, reason } => {
                Status::permission_denied(format!("{subject}: {reason}"))
            }
            Self::Unavailable(reason) => Status::unavailable(reason.clone()),
            Self::InvalidArgument(reason) => Status::invalid_argument(reason.clone()),
            Self::Internal(reason) => Status::internal(reason.clone()),
        }
    }
}

impl fmt::Display for AdminError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(reason) => write!(f, "not found: {reason}"),
            Self::Denied { subject, reason } => write!(f, "denied {subject}: {reason}"),
            Self::Unavailable(reason) => write!(f, "unavailable: {reason}"),
            Self::InvalidArgument(reason) => write!(f, "invalid argument: {reason}"),
            Self::Internal(reason) => write!(f, "internal: {reason}"),
        }
    }
}

impl std::error::Error for AdminError {}

/// The host's side of the admin plane: who a certificate is, and the one
/// door through which a call reaches a database. Both block; both are
/// called off the runtime's threads. The implementor logs every attempt,
/// allowed and denied (SPEC-02 §11, WPT-11.2).
pub trait AdminSource: Send + Sync + 'static {
    /// The subject a verified client certificate names, admitted on the
    /// admin listener's policy — or why not.
    fn authenticate(
        &self,
        certificate: &tokio_rustls::rustls::pki_types::CertificateDer<'_>,
        source: SocketAddr,
    ) -> Result<Caller, AdminError>;

    /// The databases served, by key.
    fn databases(&self) -> Vec<String>;

    /// Make the call as `caller` on the database `key` names, answered
    /// before `deadline`. `key` is empty for the calls that are the Host's
    /// rather than a database's. The implementor decides who may: the two
    /// control actions and the dry run need `administer`.
    fn call(
        &self,
        caller: &Caller,
        key: &str,
        call: AdminCall,
        deadline: Instant,
    ) -> Result<AdminAnswer, AdminError>;
}

/// Why the listener did not start.
#[derive(Debug)]
pub enum AdminServerError {
    /// The address would not bind.
    Bind(io::Error),
    /// The runtime's thread could not start.
    Runtime(io::Error),
}

impl fmt::Display for AdminServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind(e) => write!(f, "the admin listener did not bind: {e}"),
            Self::Runtime(e) => write!(f, "the admin plane's thread did not start: {e}"),
        }
    }
}

impl std::error::Error for AdminServerError {}

/// A running admin listener: where it listens and the handle that stops it.
pub struct AdminServer {
    pub address: SocketAddr,
    stop: Option<tokio::sync::watch::Sender<bool>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AdminServer {
    /// Bind `options.address` and serve on a runtime of `options.workers`
    /// threads. A taken address is an error here, at start — never a
    /// silent retry.
    pub fn start(
        source: Arc<dyn AdminSource>,
        options: AdminOptions,
    ) -> Result<Self, AdminServerError> {
        let std_listener =
            std::net::TcpListener::bind(options.address).map_err(AdminServerError::Bind)?;
        std_listener
            .set_nonblocking(true)
            .map_err(AdminServerError::Bind)?;
        let address = std_listener.local_addr().map_err(AdminServerError::Bind)?;
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let workers = options.workers.max(1);
        let thread = std::thread::Builder::new()
            .name("latticedb-admin".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(workers)
                    .enable_all()
                    .build();
                let runtime = match runtime {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        warn!(
                            target: "latticedb::admin",
                            event = "admin.runtime_failed",
                            reason = %e,
                            "the admin plane's runtime did not start"
                        );
                        return;
                    }
                };
                runtime.block_on(serve(std_listener, source, options, stopped));
            })
            .map_err(AdminServerError::Runtime)?;
        Ok(Self {
            address,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// Stop the listener: the socket closes, open connections are cut —
    /// every call is a read, so nothing is left half-done — and the
    /// runtime's thread ends.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for AdminServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn serve(
    std_listener: std::net::TcpListener,
    source: Arc<dyn AdminSource>,
    options: AdminOptions,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) {
    let listener = match tokio::net::TcpListener::from_std(std_listener) {
        Ok(listener) => listener,
        Err(e) => {
            warn!(
                target: "latticedb::admin",
                event = "admin.listener_failed",
                reason = %e,
                "the admin listener did not open"
            );
            return;
        }
    };
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::clone(&options.tls));
    let mut connections: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            _ = stopped.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((tcp, peer)) => {
                    let _ = tcp.set_nodelay(true);
                    let acceptor = acceptor.clone();
                    let source = Arc::clone(&source);
                    connections.spawn(handle(tcp, peer, acceptor, source, options.clone()));
                }
                Err(e) => {
                    warn!(
                        target: "latticedb::admin",
                        event = "admin.accept_failed",
                        reason = %e,
                        "the admin listener did not accept a connection"
                    );
                    // The queue is drained or the table is full: give the
                    // kernel a moment before asking again.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            },
        }
    }
    drop(listener);
    connections.abort_all();
}

/// Serve one connection: the handshake, the subject, the first byte, then
/// HTTP/2 until the connection ends.
async fn handle(
    tcp: tokio::net::TcpStream,
    peer: SocketAddr,
    acceptor: tokio_rustls::TlsAcceptor,
    source: Arc<dyn AdminSource>,
    options: AdminOptions,
) {
    let mut tls = match acceptor.accept(tcp).await {
        Ok(tls) => tls,
        Err(e) => {
            debug!(
                target: "latticedb::admin",
                event = "admin.tls_failed",
                peer = %peer,
                reason = %e,
                "a connection did not complete the admin listener's handshake"
            );
            return;
        }
    };
    // The configuration verifies clients (`TlsMaterial::admin_server_config`):
    // a completed handshake carries a certificate.
    let certificate = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .cloned();
    let Some(certificate) = certificate else {
        warn!(
            target: "latticedb::admin",
            event = "admin.no_certificate",
            peer = %peer,
            "a connection completed the admin listener's handshake without a client certificate"
        );
        return;
    };
    let caller = match source.authenticate(&certificate, peer) {
        Ok(caller) => caller,
        Err(_) => return,
    };
    let mut first = [0u8; 1];
    if tls.read_exact(&mut first).await.is_err() {
        return;
    }
    if first[0] == lattice_wire::frame::FrameType::Hello.byte() {
        refuse_wire(&mut tls, &options).await;
        return;
    }
    // Not the wire's: the byte is the stream's again, and HTTP/2 reads on.
    let stream = Peeked {
        inner: tls,
        head: first.to_vec(),
    };
    let services = Services {
        source: Arc::clone(&source),
        budget: options.call_budget,
    };
    let mut routes = tonic::service::Routes::builder();
    routes
        .add_service(HealthServer::new(services.clone()))
        .add_service(MetricsServer::new(services.clone()))
        .add_service(SchemaAdminServer::new(services.clone()))
        .add_service(StorageServer::new(services));
    let routes = routes
        .routes()
        .into_axum_router()
        .route("/metrics", axum::routing::get(metrics))
        .layer(axum::Extension(MetricsContext {
            source,
            budget: options.call_budget,
        }))
        .layer(axum::Extension(caller.clone()));
    let hyper_service = hyper_util::service::TowerToHyperService::new(routes.map_request(
        |request: hyper::Request<hyper::body::Incoming>| request.map(axum::body::Body::new),
    ));
    let http2 = hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new())
        .http2_only();
    let connection =
        http2.serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(stream), hyper_service);
    if let Err(e) = connection.await {
        debug!(
            target: "latticedb::admin",
            event = "admin.connection_failed",
            subject = %caller.subject,
            reason = %e,
            "an admin connection ended in an HTTP/2 error"
        );
    }
}

/// The HTTP/2 client preface is not a wire frame's shape; a wire HELLO is
/// `0x01`. Answer a wire client in the wire's own terms: the registry code
/// for the wrong plane (WPT-1.2), then the connection ends.
async fn refuse_wire(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    options: &AdminOptions,
) {
    use lattice_wire::control::tags::{ERROR_CODE, ERROR_DETAIL, ERROR_HINT, REQUEST_ID};
    use lattice_wire::tlv::TlvMap;

    let mut rest = [0u8; 4];
    let request_id = if stream.read_exact(&mut rest).await.is_ok() {
        let len = u32::from_le_bytes(rest) as u64;
        let mut header = [0u8; lattice_wire::frame::HEADER_LEN];
        header[0] = lattice_wire::frame::FrameType::Hello.byte();
        header[1..].copy_from_slice(&rest);
        if lattice_wire::frame::check_frame_bound(&header, options.max_frame_bytes).is_err() {
            0
        } else {
            let mut payload = vec![0u8; len as usize];
            if stream.read_exact(&mut payload).await.is_err() {
                return;
            }
            TlvMap::decode_request(&payload)
                .ok()
                .and_then(|t| t.request_id_value())
                .unwrap_or(0)
        }
    } else {
        return;
    };
    let mut t = TlvMap::new();
    t.put_u64(REQUEST_ID, request_id);
    t.put(
        ERROR_CODE,
        lattice_tx::error::codes::WRONG_PLANE.to_le_bytes().to_vec(),
    );
    t.put_str(
        ERROR_HINT,
        "this is the admin listener: the data plane listens on its own socket",
    );
    t.put_str(ERROR_DETAIL, "");
    tracing::info!(
        target: "latticedb::admin",
        event = "admin.wrong_plane",
        "the data plane's protocol arrived on the admin listener: refused WRONG_PLANE"
    );
    let frame = lattice_wire::frame::Frame::new(lattice_wire::frame::FrameType::Error, t.encode());
    let _ = stream.write_all(&frame.encode()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

/// What the plain `GET /metrics` route works with: the source and what one
/// call gets to answer.
#[derive(Clone)]
struct MetricsContext {
    source: Arc<dyn AdminSource>,
    budget: Duration,
}

/// The HTTP status of a failed scrape — the gRPC status's own class.
fn http_status(error: &AdminError) -> axum::http::StatusCode {
    use axum::http::StatusCode;
    match error {
        AdminError::NotFound(_) => StatusCode::NOT_FOUND,
        AdminError::Denied { .. } => StatusCode::FORBIDDEN,
        AdminError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        AdminError::InvalidArgument(_) => StatusCode::BAD_REQUEST,
        AdminError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// `GET /metrics`: every database's exposition, labeled by key — what a
/// scraper reads. One database failing fails the scrape: no partial text.
async fn metrics(
    axum::Extension(caller): axum::Extension<Caller>,
    axum::Extension(context): axum::Extension<MetricsContext>,
) -> Result<([(axum::http::HeaderName, &'static str); 1], String), (axum::http::StatusCode, String)>
{
    const TEXT: &str = "text/plain; version=0.0.4; charset=utf-8";
    let MetricsContext { source, budget } = context;
    let deadline = Instant::now() + budget;
    let keys = source.databases();
    let mut out = String::new();
    for key in keys {
        let answer = tokio::task::spawn_blocking({
            let source = Arc::clone(&source);
            let caller = caller.clone();
            let key = key.clone();
            move || source.call(&caller, &key, AdminCall::Metrics, deadline)
        })
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (http_status(&e), e.to_string()))?;
        match answer {
            AdminAnswer::Metrics(text) => out.push_str(&with_label(&text, "database", &key)),
            other => {
                return Err((
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    format!("`{key}` answered {other:?} to a metrics call"),
                ));
            }
        }
    }
    let content_type = axum::http::HeaderName::from_static("content-type");
    Ok(([(content_type, TEXT)], out))
}

/// The exposition with one label on every sample: a host serves several
/// databases, and a scraper must tell their series apart.
fn with_label(exposition: &str, name: &str, value: &str) -> String {
    let value = value.replace('\\', "\\\\").replace('"', "\\\"");
    let label = format!("{name}=\"{value}\"");
    exposition
        .lines()
        .map(|line| {
            if line.is_empty() || line.starts_with('#') {
                return line.to_owned();
            }
            match line.split_once(' ') {
                Some((metric, rest)) => match metric.split_once('{') {
                    Some((bare, labels)) => format!("{bare}{{{label},{labels} {rest}"),
                    None => format!("{metric}{{{label}}} {rest}"),
                },
                None => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// A stream that yields a few read-ahead bytes before the stream itself.
struct Peeked {
    inner: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    head: Vec<u8>,
}

impl AsyncRead for Peeked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.head.is_empty() {
            let n = self.head.len().min(buf.remaining());
            let head = self.head.drain(..n).collect::<Vec<_>>();
            buf.put_slice(&head);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Peeked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The gRPC services over the source.
#[derive(Clone)]
struct Services {
    source: Arc<dyn AdminSource>,
    budget: Duration,
}

impl Services {
    async fn call<T>(
        &self,
        request: &Request<T>,
        key: String,
        call: AdminCall,
    ) -> Result<AdminAnswer, Status> {
        let caller = request
            .extensions()
            .get::<Caller>()
            .cloned()
            .ok_or_else(|| {
                Status::unauthenticated("no authenticated subject on this connection")
            })?;
        let deadline = Instant::now() + self.budget;
        let started = Instant::now();
        let method = call.name();
        let answer = tokio::task::spawn_blocking({
            let source = Arc::clone(&self.source);
            let caller = caller.clone();
            let database = key.clone();
            move || source.call(&caller, &database, call, deadline)
        })
        .await
        .map_err(|e| Status::internal(format!("the call's thread ended: {e}")))?
        .map_err(|e| {
            tracing::info!(
                target: "latticedb::admin",
                event = "admin.call",
                subject = %caller.subject,
                method,
                database = %key,
                outcome = "denied",
                reason = %e,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "an admin call did not answer"
            );
            e.status()
        })?;
        tracing::info!(
            target: "latticedb::admin",
            event = "admin.call",
            subject = %caller.subject,
            method,
            database = %key,
            outcome = "allowed",
            elapsed_ms = started.elapsed().as_millis() as u64,
            "an admin call answered"
        );
        Ok(answer)
    }
}

fn status_of(status: DatabaseStatus) -> StatusResponse {
    StatusResponse {
        last_lsn: status.last_lsn,
        compaction: Some(CompactionState {
            last_checkpoint: status.checkpoint.map(|checkpoint| {
                crate::pb::latticedb::admin::v1::Checkpoint {
                    generation: checkpoint.generation,
                    snapshot_id: checkpoint.snapshot_id,
                    parts: checkpoint.parts,
                    created_lsn: checkpoint.created_lsn,
                }
            }),
            journal_bytes_since_checkpoint: status.journal_bytes_since_checkpoint,
            lsns_since_checkpoint: status.lsns_since_checkpoint,
            checkpoints_auto: status.checkpoints_auto,
            checkpoint_failures: status.checkpoint_failures,
        }),
    }
}

#[tonic::async_trait]
impl crate::pb::latticedb::admin::v1::health_server::Health for Services {
    async fn liveness(
        &self,
        _request: Request<LivenessRequest>,
    ) -> Result<Response<LivenessResponse>, Status> {
        Ok(Response::new(LivenessResponse {}))
    }

    async fn readiness(
        &self,
        request: Request<DatabaseRequest>,
    ) -> Result<Response<ReadinessResponse>, Status> {
        let key = request.get_ref().key.clone();
        match self.call(&request, key.clone(), AdminCall::Status).await {
            Ok(_) => Ok(Response::new(ReadinessResponse {
                ready: true,
                reason: String::new(),
            })),
            Err(status) => Ok(Response::new(ReadinessResponse {
                ready: false,
                reason: status.message().to_owned(),
            })),
        }
    }

    async fn status(
        &self,
        request: Request<DatabaseRequest>,
    ) -> Result<Response<StatusResponse>, Status> {
        let key = request.get_ref().key.clone();
        match self.call(&request, key, AdminCall::Status).await? {
            AdminAnswer::Status(status) => Ok(Response::new(status_of(status))),
            other => Err(Status::internal(format!(
                "the database answered {other:?} to a status call"
            ))),
        }
    }
}

#[tonic::async_trait]
impl crate::pb::latticedb::admin::v1::metrics_server::Metrics for Services {
    async fn scrape(
        &self,
        request: Request<DatabaseRequest>,
    ) -> Result<Response<ScrapeResponse>, Status> {
        let key = request.get_ref().key.clone();
        match self.call(&request, key.clone(), AdminCall::Metrics).await? {
            AdminAnswer::Metrics(text) => Ok(Response::new(ScrapeResponse {
                exposition: with_label(&text, "database", &key),
            })),
            other => Err(Status::internal(format!(
                "the database answered {other:?} to a metrics call"
            ))),
        }
    }
}

/// The admin plane's checkpoint, in the proto's terms.
fn checkpoint_of(checkpoint: StandingCheckpoint) -> crate::pb::latticedb::admin::v1::Checkpoint {
    crate::pb::latticedb::admin::v1::Checkpoint {
        generation: checkpoint.generation,
        snapshot_id: checkpoint.snapshot_id,
        parts: checkpoint.parts,
        created_lsn: checkpoint.created_lsn,
    }
}

#[tonic::async_trait]
impl crate::pb::latticedb::admin::v1::schema_admin_server::SchemaAdmin for Services {
    async fn plan_schema_txn(
        &self,
        request: Request<crate::pb::latticedb::admin::v1::PlanSchemaTxnRequest>,
    ) -> Result<Response<crate::pb::latticedb::admin::v1::PlanSchemaTxnResponse>, Status> {
        let database = request.get_ref().database.clone();
        let ops = request.get_ref().ops.clone();
        let answer = self
            .call(&request, database, AdminCall::PlanSchemaTxn { ops })
            .await?;
        match answer {
            AdminAnswer::Plan(plan) => Ok(Response::new(
                crate::pb::latticedb::admin::v1::PlanSchemaTxnResponse {
                    schema_epoch: plan.schema_epoch,
                    ops: plan
                        .ops
                        .into_iter()
                        .map(|op| crate::pb::latticedb::admin::v1::OpPlan {
                            op_index: op.op_index,
                            accepted: op.accepted,
                            error: op.error,
                            rule: op.rule,
                            path: op.path,
                        })
                        .collect(),
                },
            )),
            other => Err(Status::internal(format!(
                "the database answered {other:?} to a dry run"
            ))),
        }
    }

    async fn reload_policy_table(
        &self,
        request: Request<crate::pb::latticedb::admin::v1::ReloadPolicyTableRequest>,
    ) -> Result<Response<crate::pb::latticedb::admin::v1::ReloadPolicyTableResponse>, Status> {
        match self
            .call(&request, String::new(), AdminCall::ReloadPolicyTable)
            .await?
        {
            AdminAnswer::PolicyRules(rules) => Ok(Response::new(
                crate::pb::latticedb::admin::v1::ReloadPolicyTableResponse {
                    rules: rules as u32,
                },
            )),
            other => Err(Status::internal(format!(
                "the Host answered {other:?} to a policy reload"
            ))),
        }
    }

    async fn list_subjects(
        &self,
        request: Request<crate::pb::latticedb::admin::v1::ListSubjectsRequest>,
    ) -> Result<Response<crate::pb::latticedb::admin::v1::ListSubjectsResponse>, Status> {
        match self
            .call(&request, String::new(), AdminCall::ListSubjects)
            .await?
        {
            AdminAnswer::Subjects(subjects) => Ok(Response::new(
                crate::pb::latticedb::admin::v1::ListSubjectsResponse { subjects },
            )),
            other => Err(Status::internal(format!(
                "the Host answered {other:?} to a subject listing"
            ))),
        }
    }
}

#[tonic::async_trait]
impl crate::pb::latticedb::admin::v1::storage_server::Storage for Services {
    async fn trigger_compaction(
        &self,
        request: Request<DatabaseRequest>,
    ) -> Result<Response<crate::pb::latticedb::admin::v1::Checkpoint>, Status> {
        let key = request.get_ref().key.clone();
        match self
            .call(&request, key, AdminCall::TriggerCompaction)
            .await?
        {
            AdminAnswer::Checkpoint(Some(checkpoint)) => {
                Ok(Response::new(checkpoint_of(checkpoint)))
            }
            AdminAnswer::Checkpoint(None) => Err(Status::internal(
                "the checkpoint left no standing in the MANIFEST",
            )),
            other => Err(Status::internal(format!(
                "the database answered {other:?} to a checkpoint"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The database label reaches every sample of an exposition — after the
    /// metric's own labels when it has them — and nothing else.
    #[test]
    fn a_label_reaches_every_sample_and_nothing_else() {
        let text = "# HELP a help.\n# TYPE a counter\na{op=\"x\"} 1\nb 2.5\nc{k=\"v\"} 0\n";
        let labeled = with_label(text, "database", "db");
        assert_eq!(
            labeled,
            "# HELP a help.\n\
             # TYPE a counter\n\
             a{database=\"db\",op=\"x\"} 1\n\
             b{database=\"db\"} 2.5\n\
             c{database=\"db\",k=\"v\"} 0\n"
        );
        // A label value is escaped; a text with no samples gains none.
        assert_eq!(
            with_label("x 1\n", "database", "a\"b").trim_end(),
            "x{database=\"a\\\"b\"} 1"
        );
        assert_eq!(
            with_label("# only a comment\n", "database", "db"),
            "# only a comment\n"
        );
    }

    /// An error's gRPC status is its class, with its reason as the message;
    /// the plain HTTP status follows the same class.
    #[test]
    fn an_error_keeps_its_class_and_its_reason() {
        let not_found = AdminError::NotFound("no database `x` is served".into());
        assert_eq!(not_found.status().code(), tonic::Code::NotFound);
        assert_eq!(not_found.status().message(), "no database `x` is served");
        assert_eq!(http_status(&not_found), axum::http::StatusCode::NOT_FOUND);

        let denied = AdminError::Denied {
            subject: "alice".into(),
            reason: "no rule".into(),
        };
        assert_eq!(denied.status().code(), tonic::Code::PermissionDenied);
        assert_eq!(denied.status().message(), "alice: no rule");
        assert_eq!(http_status(&denied), axum::http::StatusCode::FORBIDDEN);

        let gone = AdminError::Unavailable("the kernel thread is gone".into());
        assert_eq!(gone.status().code(), tonic::Code::Unavailable);
        assert_eq!(
            http_status(&gone),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );

        let broken = AdminError::Internal("a bug".into());
        assert_eq!(broken.status().code(), tonic::Code::Internal);
        assert_eq!(
            http_status(&broken),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
