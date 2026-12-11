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

/// Read one frame when one begins within `first_byte`, returning `Ok(None)`
/// iff zero bytes arrived before `first_byte` expired. Once byte 0 arrives,
/// the rest of the frame is read with the full `frame_budget`, so a short
/// poll slice can never cut a begun frame in half and desynchronize the
/// stream (the client half of ED-50; BACKLOG ED-97).
pub fn read_frame_if_ready(
    t: &mut impl Transport,
    max_frame: u64,
    first_byte: Duration,
    frame_budget: Duration,
) -> Result<Option<Frame>, ClientError> {
    let mut header = [0u8; HEADER_LEN];
    match t.receive_exact(&mut header[..1], first_byte) {
        Ok(()) => {}
        Err(ClientError::Idle { .. }) => return Ok(None),
        Err(e) => return Err(e),
    }
    t.receive_exact(&mut header[1..], frame_budget)?;
    let len = check_frame_bound(&header, max_frame)?;
    let mut payload = vec![0u8; len as usize];
    t.receive_exact(&mut payload, frame_budget)?;
    Ok(Some(parse_frame(header[0], payload)?))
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

    /// ED-97: `read_frame_if_ready` returns `Ok(None)` only when zero bytes
    /// arrived; once byte 0 has been read, a stall mid-header or mid-payload
    /// returns `Err(Idle)` and never silently drops a partial frame.
    #[test]
    fn poll_read_never_drops_a_partial_frame() {
        let mut wire = Scripted::default();
        assert!(
            read_frame_if_ready(
                &mut wire,
                64,
                Duration::from_millis(5),
                Duration::from_secs(1),
            )
            .expect("empty is idle none")
            .is_none()
        );

        let full = Frame::new(FrameType::Ping, vec![1, 2, 3, 4]).encode();
        // Push only 2 bytes of header -> byte 0 arrived, remaining header stalls.
        wire.push_raw(&full[..2]);
        let err = read_frame_if_ready(
            &mut wire,
            64,
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .expect_err("truncated header must error, not Ok(None)");
        assert!(matches!(err, ClientError::Idle { .. }), "{err}");

        // Push complete header + half payload -> payload stalls.
        let mut wire2 = Scripted::default();
        wire2.push_raw(&full[..HEADER_LEN + 2]);
        let err = read_frame_if_ready(
            &mut wire2,
            64,
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .expect_err("truncated payload must error, not Ok(None)");
        assert!(matches!(err, ClientError::Idle { .. }), "{err}");

        // Complete frame decodes cleanly.
        let mut wire3 = Scripted::default();
        wire3.push_raw(&full);
        let got = read_frame_if_ready(
            &mut wire3,
            64,
            Duration::from_millis(5),
            Duration::from_secs(1),
        )
        .expect("ok")
        .expect("some frame");
        assert_eq!(got.frame_type, FrameType::Ping);
        assert_eq!(got.payload, vec![1, 2, 3, 4]);
    }
}
