//! The operator block (SPEC-02 §12.54, DEC-44): what a client asks of its
//! database's standing and maintenance, typed — STATUS, CHECKPOINT, REINDEX
//! and ADVANCE_TIME. The database lifecycle's four frames are the Host's
//! and are not asked from here yet (TASKS.md T-515).
//!
//! The block came by a minor version: a client sends an operator frame only
//! to a host whose PARAMS say that minor or later — refused here, before a
//! frame leaves, otherwise.

use crate::error::ClientError;
use crate::session::Session;
use crate::transport::Transport;
use lattice_wire::frame::FrameType;
use lattice_wire::operator;
use lattice_wire::operator::{Advanced, Checkpoint, Reindexed, Standing};
use lattice_wire::tlv::TlvMap;

/// An operator's verb that is no command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// The database's standing — any authenticated session's to ask.
    Status,
    /// One checkpoint, and its report — `administer`.
    Checkpoint,
    /// Rebuild the declared indices' views — `administer`.
    Reindex,
}

/// What an operator's verb answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Standing(Standing),
    Checkpoint(Checkpoint),
    Reindexed(Reindexed),
}

/// The operator block came by a minor version (DEC-44): the frame leaves
/// only for a host whose PARAMS say that minor or later.
pub(crate) fn need_minor<T: Transport>(
    session: &Session<T>,
    verb: &'static str,
) -> Result<(), ClientError> {
    let host = session.host_minor();
    if host >= lattice_wire::handshake::WIRE_PROTOCOL_MINOR {
        return Ok(());
    }
    Err(ClientError::Minor {
        verb,
        need: lattice_wire::handshake::WIRE_PROTOCOL_MINOR,
        host,
    })
}

impl Operator {
    /// Its name, as the registry spells the frame.
    pub fn name(self) -> &'static str {
        match self {
            Operator::Status => "STATUS",
            Operator::Checkpoint => "CHECKPOINT",
            Operator::Reindex => "REINDEX",
        }
    }

    /// Its frame type.
    pub fn frame_type(self) -> FrameType {
        match self {
            Operator::Status => FrameType::Status,
            Operator::Checkpoint => FrameType::Checkpoint,
            Operator::Reindex => FrameType::Reindex,
        }
    }

    /// Send it, and the answer decoded; the server's refusal is the error.
    pub fn send_with<T: Transport>(self, session: &mut Session<T>) -> Result<Answer, ClientError> {
        need_minor(session, self.name())?;
        let reply = session.request(self.frame_type(), TlvMap::new())?;
        let wanted = match self {
            Operator::Status => "STATUS's ACK",
            Operator::Checkpoint => "CHECKPOINT's ACK",
            Operator::Reindex => "REINDEX's ACK",
        };
        if reply.frame_type != FrameType::Ack {
            return Err(ClientError::Unexpected {
                wanted,
                got: format!("{:?}", reply.frame_type),
            });
        }
        let answer = match self {
            Operator::Status => Answer::Standing(operator::decode_standing(&reply.payload)?),
            Operator::Checkpoint => {
                Answer::Checkpoint(operator::decode_checkpoint(&reply.payload)?)
            }
            Operator::Reindex => Answer::Reindexed(operator::decode_reindexed(&reply.payload)?),
        };
        Ok(answer)
    }
}

/// The database's standing (STATUS): what the embedded tool's `status`
/// prints, the session's own cursors and txn among it.
pub fn status<T: Transport>(session: &mut Session<T>) -> Result<Standing, ClientError> {
    match Operator::Status.send_with(session)? {
        Answer::Standing(standing) => Ok(standing),
        other => Err(ClientError::Unexpected {
            wanted: "STATUS's standing",
            got: format!("{other:?}"),
        }),
    }
}

/// One checkpoint (CHECKPOINT), and its report.
pub fn checkpoint<T: Transport>(session: &mut Session<T>) -> Result<Checkpoint, ClientError> {
    match Operator::Checkpoint.send_with(session)? {
        Answer::Checkpoint(report) => Ok(report),
        other => Err(ClientError::Unexpected {
            wanted: "CHECKPOINT's report",
            got: format!("{other:?}"),
        }),
    }
}

/// The declared indices' views rebuilt (REINDEX).
pub fn reindex<T: Transport>(session: &mut Session<T>) -> Result<Reindexed, ClientError> {
    match Operator::Reindex.send_with(session)? {
        Answer::Reindexed(reindexed) => Ok(reindexed),
        other => Err(ClientError::Unexpected {
            wanted: "REINDEX's report",
            got: format!("{other:?}"),
        }),
    }
}

/// An operator's word on journal time (ADVANCE_TIME): the time reached and
/// every deadline that fired on the way, in firing order. `administer` at
/// the database; at or before now is `NOT_MONOTONE`; inside an explicit
/// txn it is refused and ends it (DEC-53).
pub fn advance_time<T: Transport>(
    session: &mut Session<T>,
    to_us: u64,
) -> Result<Advanced, ClientError> {
    crate::request::Request::AdvanceTime { to_us }
        .send_with(session)
        .and_then(|reply| crate::request::ack_of(&reply))
        .and_then(|ack| {
            ack.advanced.ok_or(ClientError::Field {
                frame: "ADVANCE_TIME's ACK",
                field: "to_us",
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake::Params;
    use crate::transport::scripted::Scripted;
    use lattice_wire::commands::codes;
    use lattice_wire::control::operator_tags as op;
    use lattice_wire::control::tags as c;
    use lattice_wire::frame::Frame;
    use std::time::Duration;

    const BUDGET: Duration = Duration::from_secs(5);

    /// PARAMS of a host of the minor before the operator block — it says
    /// no version of the product either.
    fn old_params() -> Params {
        let mut t = TlvMap::new();
        t.put(c::PROTOCOL_VERSION, ((1u32) << 16).to_le_bytes().to_vec());
        t.put_u64(c::CAPABILITIES, 0);
        t.put_u64(c::MAX_FRAME, 64 * 1024);
        Params::of_payload(&t.encode()).expect("PARAMS")
    }

    fn over(params: &Params, wire: Scripted) -> Session<Scripted> {
        let mut ready = TlvMap::new();
        ready.put_u64(c::SESSION_ID, 7);
        ready.put(c::SESSION_SECRET, vec![9; 32]);
        ready.put(c::CREDIT, 64u32.to_le_bytes().to_vec());
        Session::from_ready(wire, &ready, params, 64 * 1024, BUDGET).expect("the session")
    }

    /// A session whose host answers `frame` to the first request.
    fn answering(params: &Params, frame: Frame) -> Session<Scripted> {
        let mut wire = Scripted::default();
        wire.push(&frame);
        over(params, wire)
    }

    /// An ACK of request 1 carrying `fields`.
    fn ack(fields: impl FnOnce(&mut TlvMap)) -> Frame {
        let mut t = TlvMap::new();
        t.put_u64(c::REQUEST_ID, 1);
        fields(&mut t);
        Frame::new(FrameType::Ack, t.encode())
    }

    /// The operator block came by minor 1 (DEC-44): to a host whose PARAMS
    /// say an older minor no operator frame leaves — the error says which
    /// verb, which minor it needs and which the host has.
    #[test]
    fn no_operator_frame_leaves_for_a_host_of_an_older_minor() {
        let params = old_params();
        assert_eq!((params.major(), params.minor()), (1, 0));
        assert_eq!(
            params.server_version, None,
            "a host of that minor says no version"
        );
        let mut session = over(&params, Scripted::default());
        assert_eq!(session.host_minor(), 0);
        let mut said = Vec::new();
        for (verb, refused) in [
            ("STATUS", Operator::Status.send_with(&mut session).err()),
            (
                "CHECKPOINT",
                Operator::Checkpoint.send_with(&mut session).err(),
            ),
            ("REINDEX", Operator::Reindex.send_with(&mut session).err()),
            (
                "ADVANCE_TIME",
                crate::Request::AdvanceTime { to_us: 5 }
                    .send_with(&mut session)
                    .err(),
            ),
        ] {
            match refused {
                Some(ClientError::Minor {
                    verb: got,
                    need,
                    host,
                }) => {
                    assert_eq!((got, need, host), (verb, 1, 0));
                    said.push(got);
                }
                other => panic!("{verb}: {other:?}"),
            }
        }
        assert_eq!(
            said,
            vec!["STATUS", "CHECKPOINT", "REINDEX", "ADVANCE_TIME"]
        );
        assert!(
            session.transport().sent.is_empty(),
            "not one frame left for the old host"
        );
        assert_eq!(
            ClientError::Minor {
                verb: "STATUS",
                need: 1,
                host: 0
            }
            .to_string(),
            "STATUS needs protocol minor 1; the host's PARAMS say minor 0 — not sent"
        );
    }

    /// The server's refusal is the error, whole; and an ACK a field is
    /// missing from is not read as zeroes — it is an error naming the field.
    #[test]
    fn a_refusal_is_the_error_and_a_malformed_ack_names_its_field() {
        let mut error = TlvMap::new();
        error.put_u64(c::REQUEST_ID, 1);
        error.put(c::ERROR_CODE, codes::FORBIDDEN.to_le_bytes().to_vec());
        error.put_str(
            c::ERROR_HINT,
            "subject `bob` may not `administer`: the database",
        );
        error.put_str(
            c::ERROR_DETAIL,
            "no grant covering the database with `administer`",
        );
        let mut session = answering(
            &crate::handshake::own_params(),
            Frame::new(FrameType::Error, error.encode()),
        );
        match Operator::Checkpoint.send_with(&mut session) {
            Err(ClientError::Refused { code, hint, detail }) => {
                assert_eq!(code, codes::FORBIDDEN);
                assert_eq!(hint, "subject `bob` may not `administer`: the database");
                assert_eq!(detail, "no grant covering the database with `administer`");
            }
            other => panic!("{other:?}"),
        }
        // STATUS's ACK with one field of thirteen: an error, never a
        // standing of zeroes.
        let mut session = answering(
            &crate::handshake::own_params(),
            ack(|t| {
                t.put_u64(op::DATABASE_ID, 1);
            }),
        );
        match status(&mut session) {
            Err(ClientError::Frame(text)) => {
                assert!(
                    text.contains("generation"),
                    "the missing field is named: {text}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    /// Each answer is read as it was written — one codec for both halves —
    /// and each request is the frame the registry says.
    #[test]
    fn the_answers_are_read_as_they_were_written() {
        let params = crate::handshake::own_params();
        let standing = Standing {
            database_id: 1,
            generation: 4,
            snapshot_id: 3,
            schema_epoch: 2,
            last_lsn: 90,
            logical_us: 1_000,
            journal_bytes_since_checkpoint: 512,
            auto_checkpoints: 0,
            checkpoint_failures: 0,
            cursors_open: 2,
            index_hits: 7,
            index_scans: 1,
            txn: operator::Txn::Ended,
        };
        let mut session = answering(&params, ack(|t| operator::put_standing(t, &standing)));
        assert_eq!(status(&mut session).expect("STATUS"), standing);
        let sent = session.transport().sent.clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].frame_type, FrameType::Status);
        let payload = TlvMap::decode(&sent[0].payload).expect("TLV");
        assert_eq!(payload.request_id_value(), Some(1));
        assert_eq!(payload.len(), 1, "STATUS carries `request_id` alone");

        let report = Checkpoint {
            generation: 5,
            snapshot_id: 4,
            parts: 3,
            cells: 12,
            created_lsn: 91,
        };
        let mut session = answering(&params, ack(|t| operator::put_checkpoint(t, &report)));
        assert_eq!(checkpoint(&mut session).expect("CHECKPOINT"), report);

        let reindexed = Reindexed {
            views: 2,
            rebuilds: 6,
        };
        let mut session = answering(&params, ack(|t| operator::put_reindexed(t, &reindexed)));
        assert_eq!(reindex(&mut session).expect("REINDEX"), reindexed);

        let advanced = Advanced {
            to_us: 9_000,
            fired: vec![(3, "fail".to_string())],
        };
        let mut session = answering(&params, ack(|t| operator::put_advanced(t, &advanced)));
        assert_eq!(
            advance_time(&mut session, 9_000).expect("ADVANCE_TIME"),
            advanced
        );
        let sent = session.transport().sent.clone();
        assert_eq!(sent[0].frame_type, FrameType::AdvanceTime);
        let payload = TlvMap::decode(&sent[0].payload).expect("TLV");
        assert_eq!(payload.get_u64(op::TO_US), Some(9_000));
    }
}
