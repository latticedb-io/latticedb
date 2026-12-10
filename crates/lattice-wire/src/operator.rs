//! The operator block (SPEC-02 §12.54, DEC-44): what the operator verbs'
//! replies carry — built by the host, read by the client. One codec for
//! both halves, as the read plane's is.

use crate::commands::CommandError;
use crate::control::operator_tags as op;
use crate::tlv::{TlvMap, decode_list, encode_list};

fn malformed(hint: &str, detail: impl std::fmt::Display) -> CommandError {
    CommandError {
        code: crate::commands::codes::INTERNAL,
        hint: hint.to_string(),
        detail: detail.to_string(),
    }
}

fn need_u64(t: &TlvMap, tag: u16, what: &str) -> Result<u64, CommandError> {
    t.get_u64(tag).ok_or_else(|| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is missing"),
        )
    })
}

fn need_u32(t: &TlvMap, tag: u16, what: &str) -> Result<u32, CommandError> {
    let v = need_u64(t, tag, what)?;
    u32::try_from(v).map_err(|_| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is over 32 bits"),
        )
    })
}

fn need_byte(t: &TlvMap, tag: u16, what: &str) -> Result<u8, CommandError> {
    t.get(tag).and_then(|b| b.first()).copied().ok_or_else(|| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is missing"),
        )
    })
}

fn entry(pairs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut map = TlvMap::new();
    for (tag, value) in pairs {
        map.put(*tag, value.clone());
    }
    map.encode()
}

fn entries(bytes: &[u8], what: &str) -> Result<Vec<TlvMap>, CommandError> {
    decode_list(bytes)
        .map_err(|e| {
            malformed(
                "a reply of the operator block",
                format!("{what} is not a list: {e}"),
            )
        })?
        .into_iter()
        .map(|item| {
            TlvMap::decode(item).map_err(|e| {
                malformed(
                    "a reply of the operator block",
                    format!("an entry of {what} is not a TLV: {e}"),
                )
            })
        })
        .collect()
}

/// The session's explicit txn, as STATUS reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Txn {
    None,
    Open,
    /// Ended by a failure and not yet ended by name (DEC-53).
    Ended,
}

impl Txn {
    pub fn code(self) -> u8 {
        match self {
            Txn::None => 0,
            Txn::Open => 1,
            Txn::Ended => 2,
        }
    }

    fn of(code: u8) -> Option<Self> {
        match code {
            0 => Some(Txn::None),
            1 => Some(Txn::Open),
            2 => Some(Txn::Ended),
            _ => None,
        }
    }
}

/// The database's standing — STATUS's answer, the fields the embedded tool's
/// `status` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub database_id: u32,
    pub generation: u64,
    pub snapshot_id: u64,
    pub schema_epoch: u64,
    pub last_lsn: u64,
    pub logical_us: u64,
    pub journal_bytes_since_checkpoint: u64,
    pub auto_checkpoints: u64,
    pub checkpoint_failures: u64,
    pub cursors_open: u32,
    pub index_hits: u64,
    pub index_scans: u64,
    pub txn: Txn,
}

/// STATUS's fields, into the ACK that carries them.
pub fn put_standing(t: &mut TlvMap, standing: &Standing) {
    t.put(
        op::DATABASE_ID,
        u64::from(standing.database_id).to_le_bytes().to_vec(),
    );
    t.put_u64(op::GENERATION, standing.generation);
    t.put_u64(op::SNAPSHOT_ID, standing.snapshot_id);
    t.put_u64(op::SCHEMA_EPOCH, standing.schema_epoch);
    t.put_u64(op::LAST_LSN, standing.last_lsn);
    t.put_u64(op::LOGICAL_US, standing.logical_us);
    t.put_u64(
        op::JOURNAL_BYTES_SINCE_CHECKPOINT,
        standing.journal_bytes_since_checkpoint,
    );
    t.put_u64(op::AUTO_CHECKPOINTS, standing.auto_checkpoints);
    t.put_u64(op::CHECKPOINT_FAILURES, standing.checkpoint_failures);
    t.put(
        op::CURSORS_OPEN,
        u64::from(standing.cursors_open).to_le_bytes().to_vec(),
    );
    t.put_u64(op::INDEX_HITS, standing.index_hits);
    t.put_u64(op::INDEX_SCANS, standing.index_scans);
    t.put(op::TXN, vec![standing.txn.code()]);
}

/// STATUS's ACK payload.
pub fn standing_payload(standing: &Standing) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_standing(&mut t, standing);
    t.encode()
}

/// STATUS's ACK, read back.
pub fn decode_standing(payload: &[u8]) -> Result<Standing, CommandError> {
    let t = TlvMap::decode(payload)
        .map_err(|e| malformed("STATUS", format!("the payload does not decode as TLV: {e}")))?;
    Ok(Standing {
        database_id: need_u32(&t, op::DATABASE_ID, "database_id")?,
        generation: need_u64(&t, op::GENERATION, "generation")?,
        snapshot_id: need_u64(&t, op::SNAPSHOT_ID, "snapshot_id")?,
        schema_epoch: need_u64(&t, op::SCHEMA_EPOCH, "schema_epoch")?,
        last_lsn: need_u64(&t, op::LAST_LSN, "last_lsn")?,
        logical_us: need_u64(&t, op::LOGICAL_US, "logical_us")?,
        journal_bytes_since_checkpoint: need_u64(
            &t,
            op::JOURNAL_BYTES_SINCE_CHECKPOINT,
            "journal_bytes_since_checkpoint",
        )?,
        auto_checkpoints: need_u64(&t, op::AUTO_CHECKPOINTS, "auto_checkpoints")?,
        checkpoint_failures: need_u64(&t, op::CHECKPOINT_FAILURES, "checkpoint_failures")?,
        cursors_open: need_u32(&t, op::CURSORS_OPEN, "cursors_open")?,
        index_hits: need_u64(&t, op::INDEX_HITS, "index_hits")?,
        index_scans: need_u64(&t, op::INDEX_SCANS, "index_scans")?,
        txn: Txn::of(need_byte(&t, op::TXN, "txn")?)
            .ok_or_else(|| malformed("STATUS", "`txn` is not 0, 1 or 2"))?,
    })
}

/// CHECKPOINT's answer: what one checkpoint left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    pub generation: u64,
    pub snapshot_id: u64,
    pub parts: u64,
    pub cells: u64,
    pub created_lsn: u64,
}

/// CHECKPOINT's fields, into the ACK that carries them.
pub fn put_checkpoint(t: &mut TlvMap, report: &Checkpoint) {
    t.put_u64(op::GENERATION, report.generation);
    t.put_u64(op::SNAPSHOT_ID, report.snapshot_id);
    t.put_u64(op::PARTS, report.parts);
    t.put_u64(op::CELLS, report.cells);
    t.put_u64(op::CREATED_LSN, report.created_lsn);
}

/// CHECKPOINT's ACK payload.
pub fn checkpoint_payload(report: &Checkpoint) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_checkpoint(&mut t, report);
    t.encode()
}

/// CHECKPOINT's ACK, read back.
pub fn decode_checkpoint(payload: &[u8]) -> Result<Checkpoint, CommandError> {
    let t = TlvMap::decode(payload).map_err(|e| {
        malformed(
            "CHECKPOINT",
            format!("the payload does not decode as TLV: {e}"),
        )
    })?;
    Ok(Checkpoint {
        generation: need_u64(&t, op::GENERATION, "generation")?,
        snapshot_id: need_u64(&t, op::SNAPSHOT_ID, "snapshot_id")?,
        parts: need_u64(&t, op::PARTS, "parts")?,
        cells: need_u64(&t, op::CELLS, "cells")?,
        created_lsn: need_u64(&t, op::CREATED_LSN, "created_lsn")?,
    })
}

/// ADVANCE_TIME's answer: the time reached, and every deadline that fired,
/// in firing order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advanced {
    pub to_us: u64,
    pub fired: Vec<(u32, String)>,
}

/// ADVANCE_TIME's fields, into the ACK that carries them.
pub fn put_advanced(t: &mut TlvMap, advanced: &Advanced) {
    let fired: Vec<Vec<u8>> = advanced
        .fired
        .iter()
        .map(|(node, transition)| {
            entry(&[
                (op::NODE, u64::from(*node).to_le_bytes().to_vec()),
                (op::TRANSITION, transition.as_bytes().to_vec()),
            ])
        })
        .collect();
    t.put_u64(op::TO_US, advanced.to_us);
    t.put(op::FIRED, encode_list(&fired));
}

/// ADVANCE_TIME's ACK payload.
pub fn advanced_payload(advanced: &Advanced) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_advanced(&mut t, advanced);
    t.encode()
}

/// ADVANCE_TIME's ACK, read back.
pub fn decode_advanced(payload: &[u8]) -> Result<Advanced, CommandError> {
    let t = TlvMap::decode(payload).map_err(|e| {
        malformed(
            "ADVANCE_TIME",
            format!("the payload does not decode as TLV: {e}"),
        )
    })?;
    Ok(Advanced {
        to_us: need_u64(&t, op::TO_US, "to_us")?,
        fired: decode_fired(&t)?,
    })
}

/// The deadlines ADVANCE_TIME fired, from its ACK — in firing order. None
/// listed: none fired.
pub fn decode_fired(t: &TlvMap) -> Result<Vec<(u32, String)>, CommandError> {
    let mut fired = Vec::new();
    for one in entries(t.get(op::FIRED).unwrap_or(&[]), "`fired`")? {
        let node = u32::try_from(need_u64(&one, op::NODE, "a fired deadline's node")?)
            .map_err(|_| malformed("ADVANCE_TIME", "a fired deadline's node is over 32 bits"))?;
        let transition =
            std::str::from_utf8(one.get(op::TRANSITION).ok_or_else(|| {
                malformed("ADVANCE_TIME", "a fired deadline names no transition")
            })?)
            .map_err(|_| malformed("ADVANCE_TIME", "a fired deadline's transition is not utf8"))?
            .to_string();
        fired.push((node, transition));
    }
    Ok(fired)
}

/// REINDEX's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reindexed {
    pub views: u64,
    pub rebuilds: u64,
}

/// REINDEX's fields, into the ACK that carries them.
pub fn put_reindexed(t: &mut TlvMap, reindexed: &Reindexed) {
    t.put_u64(op::VIEWS, reindexed.views);
    t.put_u64(op::REBUILDS, reindexed.rebuilds);
}

/// REINDEX's ACK payload.
pub fn reindexed_payload(reindexed: &Reindexed) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_reindexed(&mut t, reindexed);
    t.encode()
}

/// REINDEX's ACK, read back.
pub fn decode_reindexed(payload: &[u8]) -> Result<Reindexed, CommandError> {
    let t = TlvMap::decode(payload).map_err(|e| {
        malformed(
            "REINDEX",
            format!("the payload does not decode as TLV: {e}"),
        )
    })?;
    Ok(Reindexed {
        views: need_u64(&t, op::VIEWS, "views")?,
        rebuilds: need_u64(&t, op::REBUILDS, "rebuilds")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each reply reads back as it was built, and a missing field is
    /// named — never defaulted.
    #[test]
    fn the_operator_replies_round_trip_and_name_what_is_missing() {
        let standing = Standing {
            database_id: 7,
            generation: 3,
            snapshot_id: 9,
            schema_epoch: 2,
            last_lsn: 41,
            logical_us: 5_000,
            journal_bytes_since_checkpoint: 8192,
            auto_checkpoints: 4,
            checkpoint_failures: 1,
            cursors_open: 2,
            index_hits: 30,
            index_scans: 12,
            txn: Txn::Ended,
        };
        assert_eq!(decode_standing(&standing_payload(&standing)), Ok(standing));
        let checkpoint = Checkpoint {
            generation: 4,
            snapshot_id: 10,
            parts: 6,
            cells: 1_200,
            created_lsn: 77,
        };
        assert_eq!(
            decode_checkpoint(&checkpoint_payload(&checkpoint)),
            Ok(checkpoint)
        );
        let advanced = Advanced {
            to_us: 9_000,
            fired: vec![(3, "close".into()), (8, "expire".into())],
        };
        assert_eq!(decode_advanced(&advanced_payload(&advanced)), Ok(advanced));
        assert_eq!(
            decode_advanced(&advanced_payload(&Advanced {
                to_us: 1,
                fired: Vec::new()
            })),
            Ok(Advanced {
                to_us: 1,
                fired: Vec::new()
            })
        );
        let reindexed = Reindexed {
            views: 5,
            rebuilds: 2,
        };
        assert_eq!(
            decode_reindexed(&reindexed_payload(&reindexed)),
            Ok(reindexed)
        );

        let mut bare = TlvMap::new();
        bare.put_u64(op::GENERATION, 1);
        let err = decode_standing(&bare.encode()).expect_err("no database_id");
        assert!(
            format!("{} {}", err.hint, err.detail).contains("`database_id` is missing"),
            "{err:?}"
        );
        let mut bad = TlvMap::new();
        bad.put(op::TXN, vec![9]);
        for tag in [
            op::DATABASE_ID,
            op::GENERATION,
            op::SNAPSHOT_ID,
            op::SCHEMA_EPOCH,
            op::LAST_LSN,
            op::LOGICAL_US,
            op::JOURNAL_BYTES_SINCE_CHECKPOINT,
            op::AUTO_CHECKPOINTS,
            op::CHECKPOINT_FAILURES,
            op::CURSORS_OPEN,
            op::INDEX_HITS,
            op::INDEX_SCANS,
        ] {
            bad.put_u64(tag, 1);
        }
        let err = decode_standing(&bad.encode()).expect_err("txn 9");
        assert!(err.detail.contains("`txn` is not 0, 1 or 2"), "{err:?}");
    }
}
