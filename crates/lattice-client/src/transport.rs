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

#[cfg(test)]
pub(crate) mod scripted {
    //! A transport that is a script: what it receives is pushed ahead, what
    //! is sent is kept, and a hook may answer a frame as it goes out. A
    //! script with nothing left stays silent — `Idle` — until it is told
    //! to end ([`Scripted::close`]).
    use super::Transport;
    use crate::error::ClientError;
    use lattice_wire::frame::{Frame, HEADER_LEN};
    use std::collections::VecDeque;
    use std::time::Duration;

    #[derive(Default)]
    pub struct Scripted {
        incoming: VecDeque<u8>,
        pub sent: Vec<Frame>,
        last: Vec<u8>,
        closed: bool,
    }

    impl Scripted {
        /// A copy with a hook: called after each frame the client sends.
        pub fn with_hook(hook: impl FnMut(&mut Self) + 'static) -> Hooked<Self> {
            Hooked {
                inner: Self::default(),
                hook: Box::new(hook),
            }
        }

        pub fn push(&mut self, frame: &Frame) {
            self.incoming.extend(frame.encode());
        }

        pub fn push_raw(&mut self, bytes: &[u8]) {
            self.incoming.extend(bytes);
        }

        /// The peer ends the stream once the script has run.
        pub fn close(&mut self) {
            self.closed = true;
        }
    }

    pub struct Hooked<T> {
        pub inner: T,
        hook: Box<dyn FnMut(&mut T)>,
    }

    impl Transport for Scripted {
        fn send(&mut self, bytes: &[u8], _: Duration) -> Result<(), ClientError> {
            self.feed_out(bytes)
        }
        fn receive_exact(&mut self, buf: &mut [u8], _: Duration) -> Result<(), ClientError> {
            self.take_in(buf)
        }
        fn upgrade_tls(&mut self, _: &super::Tls, _: Duration) -> Result<(), ClientError> {
            Err(ClientError::Unexpected {
                wanted: "a stream that can be upgraded",
                got: "a script".into(),
            })
        }
    }

    impl<T: Feed> Transport for Hooked<T> {
        fn send(&mut self, bytes: &[u8], budget: Duration) -> Result<(), ClientError> {
            self.inner.feed_out(bytes)?;
            (self.hook)(&mut self.inner);
            let _ = budget;
            Ok(())
        }
        fn receive_exact(&mut self, buf: &mut [u8], budget: Duration) -> Result<(), ClientError> {
            let _ = budget;
            self.inner.take_in(buf)
        }
        fn upgrade_tls(&mut self, _: &super::Tls, _: Duration) -> Result<(), ClientError> {
            Err(ClientError::Unexpected {
                wanted: "a stream that can be upgraded",
                got: "a script".into(),
            })
        }
    }

    /// What a scripted transport keeps.
    pub trait Feed {
        fn feed_out(&mut self, bytes: &[u8]) -> Result<(), ClientError>;
        fn take_in(&mut self, buf: &mut [u8]) -> Result<(), ClientError>;
    }

    impl Feed for Scripted {
        fn feed_out(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
            self.last.extend_from_slice(bytes);
            while self.last.len() >= HEADER_LEN {
                let len =
                    u32::from_le_bytes([self.last[1], self.last[2], self.last[3], self.last[4]])
                        as usize;
                if self.last.len() < HEADER_LEN + len {
                    return Ok(());
                }
                let payload = self.last[HEADER_LEN..HEADER_LEN + len].to_vec();
                let frame = lattice_wire::frame::parse_frame(self.last[0], payload)?;
                self.last.drain(..HEADER_LEN + len);
                self.sent.push(frame);
            }
            Ok(())
        }

        fn take_in(&mut self, buf: &mut [u8]) -> Result<(), ClientError> {
            for slot in buf.iter_mut() {
                let Some(next) = self.incoming.pop_front() else {
                    return Err(if self.closed {
                        ClientError::Eof
                    } else {
                        ClientError::Idle {
                            waiting_for: "a frame",
                        }
                    });
                };
                *slot = next;
            }
            Ok(())
        }
    }
}
