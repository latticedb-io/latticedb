//! A link either way of the pooler — a client's connection (UDS, TCP, or
//! TCP under TLS the pooler terminates) and the upstream's (TCP under TLS
//! the pooler initiates) — read a frame at a time under the caller's poll.
//!
//! A stream under TLS reads one record per socket read, and a record can
//! hold no plaintext for us (the handshake's end, a key update, an alert):
//! that reads as "nothing yet", and the caller polls again — it never waits
//! inside a blocking read for bytes that may not come.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;

use lattice_wire::frame::{Frame, HEADER_LEN, check_frame_bound, parse_frame};
use lattice_wire::tls::TlsStream;

/// What came of one socket read.
pub(crate) enum Pulled {
    /// A frame is whole.
    Frame(Frame),
    /// Bytes were taken, no frame is whole yet, or the record held nothing.
    Waiting,
    /// The peer ended, and nothing was cut.
    Ended,
    /// The peer cut a frame, sent one over the bound, or the socket failed.
    Fault(String),
}

pub(crate) enum Link {
    Uds(UnixStream),
    Tcp(TcpStream),
    Tls(Box<TlsStream>),
}

impl Link {
    pub(crate) fn fd(&self) -> RawFd {
        match self {
            Link::Uds(s) => s.as_raw_fd(),
            Link::Tcp(s) => s.as_raw_fd(),
            Link::Tls(s) => s.fd(),
        }
    }

    /// Whether the link already holds bytes for us that `poll(2)` cannot
    /// see: plaintext a TLS record carried.
    pub(crate) fn buffered(&self) -> bool {
        match self {
            Link::Uds(_) | Link::Tcp(_) => false,
            Link::Tls(s) => s.buffered(),
        }
    }

    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Link::Uds(s) => s.read(buf),
            Link::Tcp(s) => s.read(buf),
            Link::Tls(s) => s.read(buf),
        }
    }

    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Link::Uds(s) => s.write_all(bytes),
            Link::Tcp(s) => s.write_all(bytes),
            Link::Tls(s) => s.write_all(bytes),
        }
    }

    /// Tell the peer the connection ends, and make any read of it return.
    pub(crate) fn close(&self) {
        let _ = match self {
            Link::Uds(s) => s.shutdown(Shutdown::Both),
            Link::Tcp(s) => s.shutdown(Shutdown::Both),
            Link::Tls(s) => s.socket().shutdown(Shutdown::Both),
        };
    }
}

/// Frames out of a link, one socket read at a time.
pub(crate) struct Reader {
    buf: Vec<u8>,
    /// The whole length of the frame being read, once its header is in.
    wanted: Option<usize>,
    /// A frame taken from the buffer that does not parse: said by the next
    /// read, so the connection ends with the reason.
    fault: Option<String>,
}

impl Reader {
    pub(crate) fn new() -> Self {
        Self {
            buf: Vec::new(),
            wanted: None,
            fault: None,
        }
    }

    /// Whether a whole frame is already in hand — the socket need not be
    /// read to take it. Several frames can arrive in one socket read: the
    /// ones behind the first count. A frame only begun — its header in, its
    /// body still to come — does not: the socket must be read again, and
    /// until it can be, the other side of the connection is served (a loop
    /// that took a begun frame for a finished one would never poll again,
    /// and would starve the other side).
    pub(crate) fn pending(&self) -> bool {
        match self.total() {
            Some(total) => self.buf.len() >= total,
            None => false,
        }
    }

    /// The whole length of the frame at the front of the buffer: known once
    /// its header is in.
    fn total(&self) -> Option<usize> {
        if let Some(total) = self.wanted {
            return Some(total);
        }
        let header = self.buf.get(..HEADER_LEN)?;
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
        Some(HEADER_LEN + len as usize)
    }

    /// The frame at the front of the buffer, if it is whole — without
    /// touching the socket. Several frames can arrive in one socket read;
    /// this is how the ones behind the first are taken, for a socket read
    /// for bytes already in hand would wait for bytes that never come.
    pub(crate) fn take(&mut self) -> Option<Frame> {
        let total = self.total()?;
        if self.buf.len() < total {
            return None;
        }
        let whole: Vec<u8> = self.buf.drain(..total).collect();
        self.wanted = None;
        match parse_frame(whole[0], whole[HEADER_LEN..].to_vec()) {
            Ok(frame) => Some(frame),
            Err(e) => {
                // A frame that does not parse is a fault of the stream: it
                // is reported by the next pull, which sees the buffer empty
                // and the fault recorded here.
                self.fault = Some(format!("a frame that does not parse: {e}"));
                None
            }
        }
    }

    /// One socket read's worth, and the frame it completes, if it does.
    pub(crate) fn pull(&mut self, link: &mut Link, max_frame: u64) -> Pulled {
        if let Some(why) = self.fault.take() {
            return Pulled::Fault(why);
        }
        let mut chunk = [0u8; 64 * 1024];
        let taken = match link.read_some(&mut chunk) {
            Ok(0) => {
                return if self.buf.is_empty() {
                    Pulled::Ended
                } else {
                    Pulled::Fault("the peer ended inside a frame".into())
                };
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Pulled::Waiting,
            Err(e) => return Pulled::Fault(e.to_string()),
        };
        self.buf.extend_from_slice(&chunk[..taken]);
        if self.wanted.is_none() && self.buf.len() >= HEADER_LEN {
            let mut header = [0u8; HEADER_LEN];
            header.copy_from_slice(&self.buf[..HEADER_LEN]);
            match check_frame_bound(&header, max_frame) {
                Ok(len) => self.wanted = Some(HEADER_LEN + len as usize),
                Err(e) => return Pulled::Fault(format!("a frame over the bound: {e}")),
            }
        }
        match self.wanted {
            Some(total) if self.buf.len() >= total => {
                let whole: Vec<u8> = self.buf.drain(..total).collect();
                self.wanted = None;
                match parse_frame(whole[0], whole[HEADER_LEN..].to_vec()) {
                    Ok(frame) => Pulled::Frame(frame),
                    Err(e) => Pulled::Fault(format!("a frame that does not parse: {e}")),
                }
            }
            _ => Pulled::Waiting,
        }
    }
}
