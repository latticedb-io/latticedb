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

/// A `u32` of the block: four bytes, little-endian — the width the registry
/// declares, as every `u32` tag on the wire carries (SPEC-02 §12.56).
fn put_u32(t: &mut TlvMap, tag: u16, v: u32) {
    t.put(tag, v.to_le_bytes().to_vec());
}

fn need_u32(t: &TlvMap, tag: u16, what: &str) -> Result<u32, CommandError> {
    let bytes = t.get(tag).ok_or_else(|| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is missing"),
        )
    })?;
    <[u8; 4]>::try_from(bytes)
        .map(u32::from_le_bytes)
        .map_err(|_| {
            malformed(
                "a reply of the operator block",
                format!("`{what}` is not a u32: {} bytes, not 4", bytes.len()),
            )
        })
}

fn need_string(t: &TlvMap, tag: u16, what: &str) -> Result<String, CommandError> {
    let bytes = t.get(tag).ok_or_else(|| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is missing"),
        )
    })?;
    std::str::from_utf8(bytes).map(str::to_string).map_err(|_| {
        malformed(
            "a reply of the operator block",
            format!("`{what}` is not utf8"),
        )
    })
}

/// A flag of the block: exactly 0 or 1 (SPEC-02 §12.56).
fn need_flag(t: &TlvMap, tag: u16, what: &str) -> Result<bool, CommandError> {
    match t.get(tag) {
        Some(&[0]) => Ok(false),
        Some(&[1]) => Ok(true),
        Some(other) => Err(malformed(
            "a reply of the operator block",
            format!("`{what}` is not 0 or 1: {other:02x?}"),
        )),
        None => Err(malformed(
            "a reply of the operator block",
            format!("`{what}` is missing"),
        )),
    }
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
    put_u32(t, op::DATABASE_ID, standing.database_id);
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
    put_u32(t, op::CURSORS_OPEN, standing.cursors_open);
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
                (op::NODE, node.to_le_bytes().to_vec()),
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
        let node = need_u32(&one, op::NODE, "a fired deadline's node")?;
        let transition = need_string(&one, op::TRANSITION, "a fired deadline's transition")?;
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

fn decode(frame: &'static str, payload: &[u8]) -> Result<TlvMap, CommandError> {
    TlvMap::decode(payload)
        .map_err(|e| malformed(frame, format!("the payload does not decode as TLV: {e}")))
}

/// One database as DATABASE_LIST names it (SPEC-02 §12.54, DEC-44): the
/// registry's key, id and path — relative to the Host directory (§12.56,
/// DEC-54) — and whether it is present: its directory holds a created
/// database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub database_id: u32,
    pub path: String,
    pub present: bool,
}

/// DATABASE_LIST's entries, into the ACK that carries them.
pub fn put_databases(t: &mut TlvMap, databases: &[Listed]) {
    let items: Vec<Vec<u8>> = databases
        .iter()
        .map(|listed| {
            entry(&[
                (op::LISTED_KEY, listed.key.as_bytes().to_vec()),
                (
                    op::LISTED_DATABASE_ID,
                    listed.database_id.to_le_bytes().to_vec(),
                ),
                (op::PATH, listed.path.as_bytes().to_vec()),
                (op::PRESENT, vec![u8::from(listed.present)]),
            ])
        })
        .collect();
    t.put(op::DATABASES, encode_list(&items));
}

/// DATABASE_LIST's ACK payload.
pub fn databases_payload(databases: &[Listed]) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_databases(&mut t, databases);
    t.encode()
}

/// DATABASE_LIST's ACK, read back.
pub fn decode_databases(payload: &[u8]) -> Result<Vec<Listed>, CommandError> {
    decode_listed(&decode("DATABASE_LIST", payload)?)
}

/// The entries of a DATABASE_LIST's ACK, from its fields.
pub fn decode_listed(t: &TlvMap) -> Result<Vec<Listed>, CommandError> {
    let mut out = Vec::new();
    for one in entries(t.get(op::DATABASES).unwrap_or(&[]), "`databases`")? {
        out.push(Listed {
            key: need_string(&one, op::LISTED_KEY, "a listed database's key")?,
            database_id: need_u32(&one, op::LISTED_DATABASE_ID, "a listed database's id")?,
            path: need_string(&one, op::PATH, "a listed database's path")?,
            present: need_flag(&one, op::PRESENT, "a listed database's present")?,
        });
    }
    Ok(out)
}

/// What a database's MANIFEST says of it (DEC-44): the last checkpoint's
/// standing, as `database status` reads it without opening the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestStanding {
    pub generation: u64,
    pub snapshot_id: u64,
    pub schema_epoch: u64,
    pub journal_offset: u64,
    pub parts: u64,
}

/// DATABASE_STATUS's answer: the registry's row of one database — its key,
/// id and path, and whether it is present — and, present, what its MANIFEST
/// says (§12.56: `present` always, the MANIFEST's fields exactly when it is
/// 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStatus {
    pub key: String,
    pub database_id: u32,
    pub path: String,
    /// `None`: the database is registered and has no MANIFEST.
    pub manifest: Option<ManifestStanding>,
}

impl DatabaseStatus {
    /// Whether the database is present: its MANIFEST is there.
    pub fn present(&self) -> bool {
        self.manifest.is_some()
    }
}

/// DATABASE_STATUS's fields, into the ACK that carries them.
pub fn put_database_status(t: &mut TlvMap, status: &DatabaseStatus) {
    t.put_str(op::KEY, &status.key);
    put_u32(t, op::DATABASE_ID, status.database_id);
    t.put_str(op::PATH, &status.path);
    t.put(op::PRESENT, vec![u8::from(status.present())]);
    if let Some(manifest) = &status.manifest {
        t.put_u64(op::GENERATION, manifest.generation);
        t.put_u64(op::SNAPSHOT_ID, manifest.snapshot_id);
        t.put_u64(op::SCHEMA_EPOCH, manifest.schema_epoch);
        t.put_u64(op::JOURNAL_OFFSET, manifest.journal_offset);
        t.put_u64(op::PARTS, manifest.parts);
    }
}

/// DATABASE_STATUS's ACK payload.
pub fn database_status_payload(status: &DatabaseStatus) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_database_status(&mut t, status);
    t.encode()
}

/// DATABASE_STATUS's ACK, read back.
pub fn decode_database_status(payload: &[u8]) -> Result<DatabaseStatus, CommandError> {
    let t = decode("DATABASE_STATUS", payload)?;
    let key = need_string(&t, op::KEY, "key")?;
    let database_id = need_u32(&t, op::DATABASE_ID, "database_id")?;
    let path = need_string(&t, op::PATH, "path")?;
    let present = need_flag(&t, op::PRESENT, "present")?;
    let manifest = if present {
        Some(ManifestStanding {
            generation: need_u64(&t, op::GENERATION, "generation")?,
            snapshot_id: need_u64(&t, op::SNAPSHOT_ID, "snapshot_id")?,
            schema_epoch: need_u64(&t, op::SCHEMA_EPOCH, "schema_epoch")?,
            journal_offset: need_u64(&t, op::JOURNAL_OFFSET, "journal_offset")?,
            parts: need_u64(&t, op::PARTS, "parts")?,
        })
    } else {
        let said = [
            op::GENERATION,
            op::SNAPSHOT_ID,
            op::SCHEMA_EPOCH,
            op::JOURNAL_OFFSET,
            op::PARTS,
        ]
        .into_iter()
        .find(|tag| t.get(*tag).is_some());
        if let Some(tag) = said {
            return Err(malformed(
                "DATABASE_STATUS",
                format!("a database that is not present carries `{tag:#06x}`"),
            ));
        }
        None
    };
    Ok(DatabaseStatus {
        key,
        database_id,
        path,
        manifest,
    })
}

/// DATABASE_CREATE's answer (DEC-44): the database as the registry now
/// holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub key: String,
    pub database_id: u32,
    pub path: String,
}

/// DATABASE_CREATE's fields, into the ACK that carries them.
pub fn put_created(t: &mut TlvMap, created: &Created) {
    t.put_str(op::KEY, &created.key);
    put_u32(t, op::DATABASE_ID, created.database_id);
    t.put_str(op::PATH, &created.path);
}

/// DATABASE_CREATE's ACK payload.
pub fn created_payload(created: &Created) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_created(&mut t, created);
    t.encode()
}

/// DATABASE_CREATE's ACK, read back.
pub fn decode_created(payload: &[u8]) -> Result<Created, CommandError> {
    let t = decode("DATABASE_CREATE", payload)?;
    Ok(Created {
        key: need_string(&t, op::KEY, "key")?,
        database_id: need_u32(&t, op::DATABASE_ID, "database_id")?,
        path: need_string(&t, op::PATH, "path")?,
    })
}

/// DATABASE_DROP's answer (DEC-44): what went — a dropped database's id is
/// never reissued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub key: String,
    pub database_id: u32,
}

/// DATABASE_DROP's fields, into the ACK that carries them.
pub fn put_dropped(t: &mut TlvMap, dropped: &Dropped) {
    t.put_str(op::KEY, &dropped.key);
    put_u32(t, op::DATABASE_ID, dropped.database_id);
    t.put(op::DROPPED, vec![1]);
}

/// DATABASE_DROP's ACK payload.
pub fn dropped_payload(dropped: &Dropped) -> Vec<u8> {
    let mut t = TlvMap::new();
    put_dropped(&mut t, dropped);
    t.encode()
}

/// DATABASE_DROP's ACK, read back.
pub fn decode_dropped(payload: &[u8]) -> Result<Dropped, CommandError> {
    let t = decode("DATABASE_DROP", payload)?;
    if !need_flag(&t, op::DROPPED, "dropped")? {
        return Err(malformed("DATABASE_DROP", "`dropped` is not 1"));
    }
    Ok(Dropped {
        key: need_string(&t, op::KEY, "key")?,
        database_id: need_u32(&t, op::DATABASE_ID, "database_id")?,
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
            op::GENERATION,
            op::SNAPSHOT_ID,
            op::SCHEMA_EPOCH,
            op::LAST_LSN,
            op::LOGICAL_US,
            op::JOURNAL_BYTES_SINCE_CHECKPOINT,
            op::AUTO_CHECKPOINTS,
            op::CHECKPOINT_FAILURES,
            op::INDEX_HITS,
            op::INDEX_SCANS,
        ] {
            bad.put_u64(tag, 1);
        }
        for tag in [op::DATABASE_ID, op::CURSORS_OPEN] {
            put_u32(&mut bad, tag, 1);
        }
        let err = decode_standing(&bad.encode()).expect_err("txn 9");
        assert!(err.detail.contains("`txn` is not 0, 1 or 2"), "{err:?}");
    }

    /// A `u32` of the block is four bytes on the wire — the width the
    /// registry declares, as every `u32` tag's (SPEC-02 §12.56) — and the
    /// eight-byte form does not decode: no second encoding.
    #[test]
    fn a_u32_of_the_operator_block_is_four_bytes() {
        let standing = Standing {
            database_id: 0x0102_0304,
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
            txn: Txn::None,
        };
        let raw = TlvMap::decode(&standing_payload(&standing)).expect("TLV");
        let four = |t: &TlvMap, tag: u16| -> [u8; 4] {
            <[u8; 4]>::try_from(t.get(tag).expect("the tag is there"))
                .expect("four bytes, never eight")
        };
        assert_eq!(four(&raw, op::DATABASE_ID), 0x0102_0304u32.to_le_bytes());
        assert_eq!(four(&raw, op::CURSORS_OPEN), 2u32.to_le_bytes());

        let advanced = Advanced {
            to_us: 9_000,
            fired: vec![(3, "close".into())],
        };
        let raw = TlvMap::decode(&advanced_payload(&advanced)).expect("TLV");
        let fired = decode_list(raw.get(op::FIRED).expect("the list")).expect("a list");
        let one = TlvMap::decode(fired[0]).expect("an entry");
        assert_eq!(four(&one, op::NODE), 3u32.to_le_bytes());

        let created = Created {
            key: "pm".into(),
            database_id: 7,
            path: "pm".into(),
        };
        let raw = TlvMap::decode(&created_payload(&created)).expect("TLV");
        assert_eq!(four(&raw, op::DATABASE_ID), 7u32.to_le_bytes());
        let mut eight = TlvMap::new();
        put_created(&mut eight, &created);
        eight.put(op::DATABASE_ID, 7u64.to_le_bytes().to_vec());
        let err = decode_created(&eight.encode()).expect_err("eight bytes where four are declared");
        assert!(
            format!("{} {}", err.hint, err.detail)
                .contains("`database_id` is not a u32: 8 bytes, not 4"),
            "{err:?}"
        );
        let mut none = TlvMap::new();
        none.put_str(op::KEY, "pm");
        none.put_str(op::PATH, "pm");
        let err = decode_created(&none.encode()).expect_err("no id");
        assert!(
            format!("{} {}", err.hint, err.detail).contains("`database_id` is missing"),
            "{err:?}"
        );
    }

    /// The database lifecycle's replies read back as they were written, and
    /// a malformed one is refused by name: a flag is 0 or 1, an absent
    /// database carries no MANIFEST, `dropped` is 1, a missing field is
    /// named — never defaulted.
    #[test]
    fn the_database_lifecycle_replies_round_trip_and_refuse_what_is_malformed() {
        let listed = vec![
            Listed {
                key: "ops".into(),
                database_id: 2,
                path: "ops".into(),
                present: true,
            },
            Listed {
                key: "pm".into(),
                database_id: 1,
                path: "pm".into(),
                present: false,
            },
        ];
        assert_eq!(decode_databases(&databases_payload(&listed)), Ok(listed));
        assert_eq!(
            decode_databases(&databases_payload(&[])),
            Ok(Vec::new()),
            "no database is an empty list, present"
        );

        let fresh = ManifestStanding {
            generation: 1,
            snapshot_id: 1,
            schema_epoch: 0,
            journal_offset: 0,
            parts: 0,
        };
        // One that says something in every field: each is read from its
        // own tag.
        let after = ManifestStanding {
            generation: 4,
            snapshot_id: 3,
            schema_epoch: 2,
            journal_offset: 8_192,
            parts: 6,
        };
        let checkpointed = DatabaseStatus {
            key: "ops".into(),
            database_id: 2,
            path: "ops".into(),
            manifest: Some(after),
        };
        assert_eq!(
            decode_database_status(&database_status_payload(&checkpointed)),
            Ok(checkpointed.clone())
        );
        let raw = TlvMap::decode(&database_status_payload(&checkpointed)).expect("TLV");
        assert_eq!(raw.get_u64(op::JOURNAL_OFFSET), Some(8_192));
        assert_eq!(raw.get_u64(op::PARTS), Some(6));

        let present = DatabaseStatus {
            key: "pm".into(),
            database_id: 1,
            path: "pm".into(),
            manifest: Some(fresh),
        };
        assert!(present.present());
        assert_eq!(
            decode_database_status(&database_status_payload(&present)),
            Ok(present.clone())
        );
        // The raw reply carries `present` as 1 and the five fields.
        let raw = TlvMap::decode(&database_status_payload(&present)).expect("TLV");
        assert_eq!(raw.get(op::PRESENT), Some(&[1][..]));
        for tag in [
            op::KEY,
            op::DATABASE_ID,
            op::PATH,
            op::PRESENT,
            op::GENERATION,
            op::SNAPSHOT_ID,
            op::SCHEMA_EPOCH,
            op::JOURNAL_OFFSET,
            op::PARTS,
        ] {
            assert!(raw.get(tag).is_some(), "{tag:#06x} is carried");
        }
        assert_eq!(raw.len(), 9, "and nothing else");

        let absent = DatabaseStatus {
            manifest: None,
            ..present.clone()
        };
        assert!(!absent.present());
        assert_eq!(
            decode_database_status(&database_status_payload(&absent)),
            Ok(absent.clone())
        );
        let raw = TlvMap::decode(&database_status_payload(&absent)).expect("TLV");
        assert_eq!(raw.get(op::PRESENT), Some(&[0][..]));
        assert_eq!(raw.len(), 4, "key, id, path, present");

        let created = Created {
            key: "ops".into(),
            database_id: 2,
            path: "ops".into(),
        };
        assert_eq!(
            decode_created(&created_payload(&created)),
            Ok(created.clone())
        );
        let dropped = Dropped {
            key: "ops".into(),
            database_id: 2,
        };
        assert_eq!(
            decode_dropped(&dropped_payload(&dropped)),
            Ok(dropped.clone())
        );

        // Malformed, each refused by name.
        let mut one = TlvMap::new();
        one.put_str(op::LISTED_KEY, "pm");
        put_u32(&mut one, op::LISTED_DATABASE_ID, 1);
        one.put_str(op::PATH, "pm");
        one.put(op::PRESENT, vec![2]);
        let mut t = TlvMap::new();
        t.put(op::DATABASES, encode_list(&[one.encode()]));
        let err = decode_listed(&t).expect_err("`present` is 2");
        assert!(
            format!("{} {}", err.hint, err.detail)
                .contains("`a listed database's present` is not 0 or 1: [02]"),
            "{err:?}"
        );
        let mut no_path = TlvMap::new();
        no_path.put_str(op::LISTED_KEY, "pm");
        put_u32(&mut no_path, op::LISTED_DATABASE_ID, 1);
        no_path.put(op::PRESENT, vec![1]);
        let mut t = TlvMap::new();
        t.put(op::DATABASES, encode_list(&[no_path.encode()]));
        let err = decode_listed(&t).expect_err("no path");
        assert!(
            format!("{} {}", err.hint, err.detail)
                .contains("`a listed database's path` is missing"),
            "{err:?}"
        );

        let mut t = TlvMap::new();
        put_database_status(&mut t, &absent);
        t.put_u64(op::GENERATION, 1);
        let err = decode_database_status(&t.encode()).expect_err("absent with a generation");
        assert!(err.detail.contains("not present carries"), "{err:?}");
        let mut t = TlvMap::new();
        put_database_status(&mut t, &present);
        t.put(op::PRESENT, vec![0]);
        let err = decode_database_status(&t.encode()).expect_err("not present with fields");
        assert!(err.detail.contains("not present carries"), "{err:?}");

        let mut t = TlvMap::new();
        put_dropped(&mut t, &dropped);
        t.put(op::DROPPED, vec![0]);
        let err = decode_dropped(&t.encode()).expect_err("`dropped` is 0");
        assert!(err.detail.contains("`dropped` is not 1"), "{err:?}");
        let mut t = TlvMap::new();
        t.put(op::DROPPED, vec![1]);
        put_u32(&mut t, op::DATABASE_ID, 2);
        let err = decode_dropped(&t.encode()).expect_err("no key");
        assert!(
            format!("{} {}", err.hint, err.detail).contains("`key` is missing"),
            "{err:?}"
        );
    }
}
