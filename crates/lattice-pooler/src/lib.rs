//! The pooler — a first-party sidecar (SPEC-02 §12.28, §12.38 — DEC-28,
//! DEC-38; ARCHITECTURE §2, §10; T-405).
//!
//! It is the churn absorber of v1: each client is bound to one upstream
//! connection of its own subject, nothing is pooled across subjects, and no
//! client credential lives here. It terminates its clients' TLS, forwards
//! the handshake and the AUTH exchange, and when the upstream connection is
//! lost it resumes the session on a fresh one — authenticated by the
//! host-issued resumption credential, bound to the pooler's certificate —
//! so the client never learns.
//!
//! Threads, not a runtime (DEC-24): one per listener, one per connection.

pub mod config;
mod link;
mod proxy;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread::JoinHandle;

pub use config::Config;
pub use proxy::start;

/// Why the pooler did not start, or did not stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolerError {
    /// The configuration names something wrong, missing, or unreadable —
    /// by key.
    Config(String),
    /// A socket, a file, or a thread the host refused.
    Io(String),
}

impl std::fmt::Display for PoolerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(what) => write!(f, "{what}"),
            Self::Io(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for PoolerError {}

impl PoolerError {
    pub(crate) fn config(key: &'static str, path: impl Fn() -> String, reason: String) -> Self {
        let path = path();
        Self::Config(if path.is_empty() {
            format!("`{key}`: {reason}")
        } else {
            format!("`{key}` (`{path}`): {reason}")
        })
    }
}

/// A running pooler.
pub struct PoolerHandle {
    pub(crate) inner: std::sync::Arc<proxy::Inner>,
    pub(crate) threads: Mutex<Vec<JoinHandle<()>>>,
    pub(crate) uds_path: Option<PathBuf>,
    pub(crate) tcp_address: Option<SocketAddr>,
}
