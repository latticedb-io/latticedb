//! What the client speaks on: a Unix socket, TCP, TCP under TLS (SPEC-02
//! §1, §12.25). Blocking calls, each bounded by a budget the caller gives.

use crate::error::ClientError;
use lattice_wire::tls::TlsStream;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The wire under the frames. Every call is bounded by `budget`.
pub trait Transport {
    fn send(&mut self, bytes: &[u8], budget: Duration) -> Result<(), ClientError>;
    /// Fill `buf` whole; [`ClientError::Eof`] when the peer ends first,
    /// [`ClientError::Idle`] when the budget ends first.
    fn receive_exact(&mut self, buf: &mut [u8], budget: Duration) -> Result<(), ClientError>;
    /// STARTTLS: the TLS handshake on this stream, in place.
    fn upgrade_tls(&mut self, tls: &Tls, budget: Duration) -> Result<(), ClientError>;
}

/// What a TLS client needs: its configuration, and who the server must be.
pub struct Tls {
    pub config: Arc<rustls::ClientConfig>,
    pub server_name: String,
}

/// The product's stream: what a connection string names (DEC-43).
pub enum Stream {
    Uds(UnixStream),
    Tcp(TcpStream),
    Tls(Box<TlsStream>),
}

impl Stream {
    pub fn connect_unix(path: &Path) -> Result<Self, ClientError> {
        Ok(Self::Uds(UnixStream::connect(path)?))
    }

    pub fn connect_tcp(addr: SocketAddr, budget: Duration) -> Result<Self, ClientError> {
        let sock = TcpStream::connect_timeout(&addr, budget)
            .map_err(|e| io::Error::other(format!("connect {addr}: {e}")))?;
        // DEC-36: no Nagle — a request and the frame behind it are not held apart.
        sock.set_nodelay(true)?;
        Ok(Self::Tcp(sock))
    }

    /// Whether the stream runs under TLS.
    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }
}

/// A socket whose reads and writes can be bounded.
trait Socket: Read + Write {
    fn bound(&self, budget: Duration) -> io::Result<()>;
}

impl Socket for UnixStream {
    fn bound(&self, budget: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(budget))?;
        self.set_write_timeout(Some(budget))
    }
}

impl Socket for TcpStream {
    fn bound(&self, budget: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(budget))?;
        self.set_write_timeout(Some(budget))
    }
}

impl Socket for TlsStream {
    fn bound(&self, budget: Duration) -> io::Result<()> {
        self.socket().set_read_timeout(Some(budget))?;
        self.socket().set_write_timeout(Some(budget))
    }
}

/// A socket error: a timeout is `Idle`, anything else is the socket's.
fn timed(e: io::Error, waiting_for: &'static str) -> ClientError {
    if matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        ClientError::Idle { waiting_for }
    } else {
        ClientError::Io(e)
    }
}

fn fill<S: Socket>(
    sock: &mut S,
    buf: &mut [u8],
    budget: Duration,
    waiting_for: &'static str,
) -> Result<(), ClientError> {
    let deadline = std::time::Instant::now() + budget;
    sock.bound(budget)?;
    let mut at = 0;
    while at < buf.len() {
        match sock.read(&mut buf[at..]) {
            Ok(0) => return Err(ClientError::Eof),
            Ok(n) => at += n,
            // Under TLS a record may carry no plaintext of ours — a session
            // ticket, a key update — and the stream answers `WouldBlock`:
            // read on, until the budget ends.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Err(ClientError::Idle { waiting_for });
                }
                sock.bound(left)?;
            }
            Err(e) => return Err(ClientError::Io(e)),
        }
    }
    Ok(())
}

fn put<S: Socket>(sock: &mut S, bytes: &[u8], budget: Duration) -> Result<(), ClientError> {
    sock.bound(budget)?;
    sock.write_all(bytes)
        .map_err(|e| timed(e, "the socket to take a frame"))
}

impl Transport for Stream {
    fn send(&mut self, bytes: &[u8], budget: Duration) -> Result<(), ClientError> {
        match self {
            Stream::Uds(s) => put(s, bytes, budget),
            Stream::Tcp(s) => put(s, bytes, budget),
            Stream::Tls(s) => put(s.as_mut(), bytes, budget),
        }
    }

    fn receive_exact(&mut self, buf: &mut [u8], budget: Duration) -> Result<(), ClientError> {
        match self {
            Stream::Uds(s) => fill(s, buf, budget, "a frame"),
            Stream::Tcp(s) => fill(s, buf, budget, "a frame"),
            Stream::Tls(s) => fill(s.as_mut(), buf, budget, "a frame"),
        }
    }

    fn upgrade_tls(&mut self, tls: &Tls, budget: Duration) -> Result<(), ClientError> {
        let Stream::Tcp(sock) = self else {
            return Err(ClientError::Unexpected {
                wanted: "a TCP stream under STARTTLS",
                got: "a stream that is not TCP".into(),
            });
        };
        // The TLS stream takes a second descriptor of the same socket, and
        // replaces the plain one in place.
        let second = sock.try_clone()?;
        let stream = TlsStream::connect(second, Arc::clone(&tls.config), &tls.server_name, budget)?;
        *self = Stream::Tls(Box::new(stream));
        Ok(())
    }
}
