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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::Scripted;
    use lattice_wire::frame::FrameType;

    /// A frame above the bound is refused before its payload is read.
    #[test]
    fn a_frame_above_the_bound_is_refused_before_its_payload_is_read() {
        let mut wire = Scripted::default();
        wire.push(&Frame::new(FrameType::Ping, vec![0; 100]));
        let refused = read_frame(&mut wire, 64, Duration::from_secs(1)).expect_err("refused");
        assert!(matches!(refused, ClientError::Frame(_)), "{refused}");
        assert!(wire.sent.is_empty());

        let mut wire = Scripted::default();
        wire.push(&Frame::new(FrameType::Ping, vec![0; 64]));
        let frame = read_frame(&mut wire, 64, Duration::from_secs(1)).expect("at the bound");
        assert_eq!(frame.frame_type, FrameType::Ping);
    }
}
