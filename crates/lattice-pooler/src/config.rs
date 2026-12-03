//! The pooler's configuration (SPEC-02 §10: no hardcoded parameters — every
//! tunable is the host's, with a documented default) and its TOML file.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use lattice_wire::tls::{ClientMaterial, TlsMaterial};
use serde::Deserialize;

use crate::PoolerError;

/// How long a handshake may take, downstream and upstream.
pub const DEFAULT_HANDSHAKE: Duration = Duration::from_secs(30);
/// Between attempts to reach the upstream.
pub const DEFAULT_RECONNECT_INTERVAL: Duration = Duration::from_millis(100);
/// Clients served at once; one more is closed at once, by name in the log.
pub const DEFAULT_MAX_CLIENTS: usize = 1024;

/// Everything the pooler is told, as a test or an embedder hands it over.
#[derive(Clone)]
pub struct Config {
    /// The UDS socket clients connect to; `None`: no UDS listener.
    pub listen_uds: Option<PathBuf>,
    /// The TCP address clients connect to; `None`: no TCP listener.
    pub listen_tcp: Option<SocketAddr>,
    /// TLS on the TCP listener — the pooler terminates its clients' TLS
    /// (§12.28); `None`: the listener is plaintext.
    pub listen_tls: Option<TlsMaterial>,
    /// Where the upstream (the Host, or the load balancer in front of it) is.
    pub upstream_address: SocketAddr,
    /// The local address upstream connections are made from; `None`: any.
    pub upstream_local_address: Option<IpAddr>,
    /// The local address the pooler's own connections are made from — the
    /// ones on which it resumes a session; `None`: where every connection
    /// comes from (`upstream_local_address`).
    ///
    /// Why it exists: the Host's policy admits one method per connection
    /// class (§4: first match on listener, database, subject, source and TLS
    /// state, and that rule's method is the method). A pooler's upstream
    /// connection class needs two — the client's SCRAM it forwards, and its
    /// own `pooler_token` on a resume (§12.38) — and source is the one key
    /// that can tell them apart. So the Host's policy names two addresses:
    /// `resume_local_address` for `pooler_token`, and every other connection
    /// for the clients' method.
    pub upstream_resume_local_address: Option<IpAddr>,
    /// Who the upstream's certificate must name.
    pub upstream_server_name: String,
    /// The pooler's TLS towards the upstream: the CA it verifies, and the
    /// certificate it presents — the certificate its resumption credentials
    /// are bound to (§12.38).
    pub upstream_tls: ClientMaterial,
    /// A handshake's budget, either way.
    pub handshake_budget: Duration,
    /// Between attempts to reach the upstream when a connection is lost.
    pub reconnect_interval: Duration,
    /// How long to keep trying to resume a session after the upstream is
    /// lost; `None`: the session's own resume TTL, as PARAMS told it.
    pub resume_wait: Option<Duration>,
    /// Clients served at once.
    pub max_clients: usize,
    /// The largest frame forwarded, either way.
    pub max_frame_bytes: u64,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen_uds", &self.listen_uds)
            .field("listen_tcp", &self.listen_tcp)
            .field("listen_tls", &self.listen_tls.as_ref().map(|_| "…"))
            .field("upstream_address", &self.upstream_address)
            .field("upstream_local_address", &self.upstream_local_address)
            .field(
                "upstream_resume_local_address",
                &self.upstream_resume_local_address,
            )
            .field("upstream_server_name", &self.upstream_server_name)
            .field("handshake_budget", &self.handshake_budget)
            .field("reconnect_interval", &self.reconnect_interval)
            .field("resume_wait", &self.resume_wait)
            .field("max_clients", &self.max_clients)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .finish()
    }
}

/// The file, as it is written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    listen: Listen,
    upstream: Upstream,
    #[serde(default)]
    limits: Limits,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listen {
    #[serde(default)]
    uds: Option<String>,
    #[serde(default)]
    tcp: Option<String>,
    #[serde(default)]
    tls_cert_file: Option<String>,
    #[serde(default)]
    tls_key_file: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Upstream {
    address: String,
    server_name: String,
    ca_file: String,
    cert_file: String,
    key_file: String,
    #[serde(default)]
    local_address: Option<String>,
    #[serde(default)]
    resume_local_address: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    #[serde(default)]
    handshake_ms: Option<u64>,
    #[serde(default)]
    reconnect_ms: Option<u64>,
    /// `0`: the session's own resume TTL.
    #[serde(default)]
    resume_wait_ms: Option<u64>,
    #[serde(default)]
    max_clients: Option<usize>,
    #[serde(default)]
    max_frame_bytes: Option<u64>,
}

impl Config {
    /// Read the file at `path` into a configuration: strict (a key it does
    /// not know is refused by name), and everything it names is loaded — a
    /// certificate that does not read is refused here, not at the first
    /// connection.
    pub fn load(path: &Path) -> Result<Self, PoolerError> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            PoolerError::config(
                "pooler config",
                || path.display().to_string(),
                e.to_string(),
            )
        })?;
        Self::from_toml(&text)
    }

    /// The same, from the text.
    pub fn from_toml(text: &str) -> Result<Self, PoolerError> {
        let file: File =
            toml::from_str(text).map_err(|e| PoolerError::Config(format!("pooler config: {e}")))?;
        // What costs nothing is checked first: a limit is refused by name even
        // when a certificate does not read.
        let limits = file.limits;
        let max_clients = limits.max_clients.unwrap_or(DEFAULT_MAX_CLIENTS);
        if max_clients == 0 {
            return Err(PoolerError::Config(
                "pooler config: `limits.max_clients` is zero: no client could connect".into(),
            ));
        }
        let max_frame_bytes = limits
            .max_frame_bytes
            .unwrap_or(lattice_wire::frame::DEFAULT_MAX_FRAME);
        if max_frame_bytes == 0 || max_frame_bytes > lattice_wire::frame::ABSOLUTE_MAX_FRAME {
            return Err(PoolerError::Config(format!(
                "pooler config: `limits.max_frame_bytes` is {max_frame_bytes}: between 1 and {}",
                lattice_wire::frame::ABSOLUTE_MAX_FRAME
            )));
        }
        let listen_uds = match file.listen.uds.as_deref() {
            Some("") => None,
            Some(uds) => Some(PathBuf::from(uds)),
            None => None,
        };
        let listen_tcp = match file.listen.tcp.as_deref() {
            Some("") => None,
            Some(tcp) => Some(parse_address(tcp, "listen.tcp")?),
            None => None,
        };
        if listen_uds.is_none() && listen_tcp.is_none() {
            return Err(PoolerError::Config(
                "pooler config: no listener: `listen.uds` or `listen.tcp`".into(),
            ));
        }
        let listen_tls = match (
            file.listen.tls_cert_file.as_deref(),
            file.listen.tls_key_file.as_deref(),
        ) {
            (None, None) => None,
            (Some(cert), Some(key)) => {
                let material = TlsMaterial::load(Path::new(cert), Path::new(key), Path::new(""))
                    .map_err(|e| {
                        PoolerError::config(
                            "listen.tls_cert_file / listen.tls_key_file",
                            String::new,
                            e.to_string(),
                        )
                    })?;
                material.server_config(&[]).map_err(|e| {
                    PoolerError::config(
                        "listen.tls_cert_file / listen.tls_key_file",
                        String::new,
                        e.to_string(),
                    )
                })?;
                Some(material)
            }
            _ => {
                return Err(PoolerError::Config(
                    "pooler config: `listen.tls_cert_file` and `listen.tls_key_file` come together"
                        .into(),
                ));
            }
        };
        let upstream_tls = TlsMaterial::load(
            Path::new(&file.upstream.cert_file),
            Path::new(&file.upstream.key_file),
            Path::new(&file.upstream.ca_file),
        )
        .map_err(|e| PoolerError::config("upstream", String::new, e.to_string()))?;
        let upstream_tls = ClientMaterial {
            roots: upstream_tls.client_roots,
            chain: upstream_tls.chain,
            key: Some(upstream_tls.key),
        };
        upstream_tls
            .client_config()
            .map_err(|e| PoolerError::config("upstream", String::new, e.to_string()))?;
        let upstream_local_address = match file.upstream.local_address.as_deref() {
            Some("") | None => None,
            Some(address) => Some(address.parse::<IpAddr>().map_err(|e| {
                PoolerError::Config(format!(
                    "pooler config: `upstream.local_address`: {address:?}: {e}"
                ))
            })?),
        };
        let parse_ip = |key: &'static str, text: &str| -> Result<IpAddr, PoolerError> {
            text.parse::<IpAddr>()
                .map_err(|e| PoolerError::Config(format!("pooler config: `{key}`: {text:?}: {e}")))
        };
        let upstream_resume_local_address = match file.upstream.resume_local_address.as_deref() {
            Some("") | None => None,
            Some(address) => Some(parse_ip("upstream.resume_local_address", address)?),
        };
        Ok(Self {
            listen_uds,
            listen_tcp,
            listen_tls,
            upstream_address: parse_address(&file.upstream.address, "upstream.address")?,
            upstream_local_address,
            upstream_resume_local_address,
            upstream_server_name: file.upstream.server_name,
            upstream_tls,
            handshake_budget: Duration::from_millis(
                limits
                    .handshake_ms
                    .unwrap_or(DEFAULT_HANDSHAKE.as_millis() as u64),
            ),
            reconnect_interval: Duration::from_millis(
                limits
                    .reconnect_ms
                    .unwrap_or(DEFAULT_RECONNECT_INTERVAL.as_millis() as u64),
            ),
            resume_wait: match limits.resume_wait_ms {
                None | Some(0) => None,
                Some(ms) => Some(Duration::from_millis(ms)),
            },
            max_clients,
            max_frame_bytes,
        })
    }
}

fn parse_address(text: &str, key: &str) -> Result<SocketAddr, PoolerError> {
    text.parse::<SocketAddr>().map_err(|e| {
        PoolerError::Config(format!(
            "pooler config: `{key}`: {text:?} is not an address: {e}"
        ))
    })
}
