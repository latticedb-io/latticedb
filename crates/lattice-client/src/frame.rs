//! Frames on a transport (SPEC-02 §2): a five-byte header, then the payload.

use crate::error::ClientError;
use crate::transport::Transport;
use lattice_wire::frame::{Frame, HEADER_LEN, check_frame_bound, parse_frame};
use std::time::Duration;

/// Read one frame, refusing one above `max_frame` before its payload is
/// read: the bound is the client's own.
pub fn read_frame(
    t: &mut impl Transport,
    max_frame: u64,
    budget: Duration,
) -> Result<Frame, ClientError> {
    let mut header = [0u8; HEADER_LEN];
    t.receive_exact(&mut header, budget)?;
    let len = check_frame_bound(&header, max_frame)?;
    let mut payload = vec![0u8; len as usize];
    t.receive_exact(&mut payload, budget)?;
    Ok(parse_frame(header[0], payload)?)
}

/// Write one frame, whole.
pub fn send_frame(
    t: &mut impl Transport,
    frame: &Frame,
    budget: Duration,
) -> Result<(), ClientError> {
    t.send(&frame.encode(), budget)
}
