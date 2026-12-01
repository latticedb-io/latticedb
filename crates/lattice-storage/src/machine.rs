//! `machine.v<N>` — the machine-local facts beside a snapshot (SPEC-03
//! §9.12b). Journal time, the journal's `ADVANCE_TIME` table, every GUARD
//! edge's params and arming moment, and the timer wheel's entries live only
//! in `Machine` memory; a checkpoint writes them here, a reopen reads them
//! back instead of scanning the journal from LSN 1. Derived state: every byte
//! is recomputable from the journal, and nothing in it enters the state
//! digest. One frame: a little-endian body closed by its CRC32C.

use crate::crc32c::crc32c_of;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: [u8; 4] = *b"LDBM";
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineFactsError {
    Io(String),
    Corrupt { reason: String },
}

impl fmt::Display for MachineFactsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(reason) => write!(f, "machine facts i/o: {reason}"),
            Self::Corrupt { reason } => write!(f, "machine facts corrupt: {reason}"),
        }
    }
}

impl std::error::Error for MachineFactsError {}

/// One timer as the wheel holds it; `ms` is the lag or the deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WheelFact {
    pub node: u32,
    pub transition: Vec<u8>,
    /// 1 = a transition's lag, 2 = a deadline, 3 = a GUARD edge's lag.
    pub kind: u8,
    /// A deadline's `on_deadline` key; a GUARD lag's `aux` as 4 bytes; empty
    /// for a transition's lag.
    pub extra: Vec<u8>,
    pub armed_us: u64,
    pub ms: u64,
}

/// One GUARD edge as the machine holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardFact {
    pub edge: u64,
    pub aux: u32,
    /// The op-log encoding of `GuardParams` (sigma, tau, lag, predicate).
    pub params: Vec<u8>,
    pub armed_us: Option<u64>,
}

/// The facts of one checkpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineFacts {
    pub logical_us: u64,
    /// `(record lsn, to_us)` of every `ADVANCE_TIME` — a cell's `written_us`
    /// is the time of the last one before its LSN.
    pub times: Vec<(u64, u64)>,
    pub guards: Vec<GuardFact>,
    pub wheel: Vec<WheelFact>,
}

struct W<'a>(&'a mut Vec<u8>);
impl W<'_> {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
}

struct R<'a> {
    data: &'a [u8],
    at: usize,
}
impl R<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], MachineFactsError> {
        let end = self.at + n;
        if end > self.data.len() {
            return Err(MachineFactsError::Corrupt {
                reason: "truncated".into(),
            });
        }
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, MachineFactsError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, MachineFactsError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| bad("u32"))?,
        ))
    }
    fn u64(&mut self) -> Result<u64, MachineFactsError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(|_| bad("u64"))?,
        ))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, MachineFactsError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn count(&mut self) -> Result<usize, MachineFactsError> {
        // A count can never exceed the bytes left: refuse a corrupt length
        // before allocating for it.
        let n = self.u32()? as usize;
        if n > self.data.len() - self.at {
            return Err(MachineFactsError::Corrupt {
                reason: format!("a count of {n} exceeds the file"),
            });
        }
        Ok(n)
    }
}

fn bad(what: &str) -> MachineFactsError {
    MachineFactsError::Corrupt {
        reason: format!("a {what} does not decode"),
    }
}

impl MachineFacts {
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        let mut w = W(&mut body);
        w.u64(self.logical_us);
        w.u32(self.times.len() as u32);
        for (lsn, to_us) in &self.times {
            w.u64(*lsn);
            w.u64(*to_us);
        }
        w.u32(self.guards.len() as u32);
        for g in &self.guards {
            w.u64(g.edge);
            w.u32(g.aux);
            w.bytes(&g.params);
            match g.armed_us {
                Some(us) => w.u64(us),
                None => w.u64(u64::MAX),
            }
        }
        w.u32(self.wheel.len() as u32);
        for t in &self.wheel {
            w.u32(t.node);
            w.bytes(&t.transition);
            w.u8(t.kind);
            w.bytes(&t.extra);
            w.u64(t.armed_us);
            w.u64(t.ms);
        }
        let mut out = Vec::with_capacity(body.len() + 12);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32c_of(&out).to_le_bytes());
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self, MachineFactsError> {
        if data.len() < 12 || data[..4] != MAGIC {
            return Err(MachineFactsError::Corrupt {
                reason: "not a machine-facts file".into(),
            });
        }
        let (body, crc) = data.split_at(data.len() - 4);
        if crc32c_of(body) != u32::from_le_bytes(crc.try_into().map_err(|_| bad("crc"))?) {
            return Err(MachineFactsError::Corrupt {
                reason: "crc mismatch".into(),
            });
        }
        let mut r = R { data: body, at: 4 };
        if r.u32()? != VERSION {
            return Err(MachineFactsError::Corrupt {
                reason: "an unknown version".into(),
            });
        }
        let logical_us = r.u64()?;
        let mut times = Vec::new();
        for _ in 0..r.count()? {
            times.push((r.u64()?, r.u64()?));
        }
        let mut guards = Vec::new();
        for _ in 0..r.count()? {
            let edge = r.u64()?;
            let aux = r.u32()?;
            let params = r.bytes()?;
            let armed = r.u64()?;
            guards.push(GuardFact {
                edge,
                aux,
                params,
                armed_us: (armed != u64::MAX).then_some(armed),
            });
        }
        let mut wheel = Vec::new();
        for _ in 0..r.count()? {
            let node = r.u32()?;
            let transition = r.bytes()?;
            let kind = r.u8()?;
            let extra = r.bytes()?;
            let armed_us = r.u64()?;
            let ms = r.u64()?;
            wheel.push(WheelFact {
                node,
                transition,
                kind,
                extra,
                armed_us,
                ms,
            });
        }
        if r.at != body.len() {
            return Err(MachineFactsError::Corrupt {
                reason: "trailing bytes".into(),
            });
        }
        Ok(Self {
            logical_us,
            times,
            guards,
            wheel,
        })
    }
}

pub fn machine_path(dir: &Path, snapshot_id: u64) -> PathBuf {
    dir.join(format!("machine.v{snapshot_id}"))
}

/// Write the facts atomically: a temporary file, fsync, rename over the
/// destination, fsync of the directory — the MANIFEST's own protocol.
pub fn write_machine(
    dir: &Path,
    snapshot_id: u64,
    facts: &MachineFacts,
) -> Result<(), MachineFactsError> {
    let path = machine_path(dir, snapshot_id);
    let tmp = dir.join(format!("machine.tmp.{snapshot_id}"));
    let bytes = facts.encode();
    let io = |e: std::io::Error| MachineFactsError::Io(e.to_string());
    {
        let mut f = File::create(&tmp).map_err(io)?;
        f.write_all(&bytes).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    fs::rename(&tmp, &path).map_err(io)?;
    File::open(dir).map_err(io)?.sync_all().map_err(io)?;
    Ok(())
}

/// The facts of a snapshot, `None` when it has none (written before
/// SPEC-03 §9.12b, or removed).
pub fn read_machine(
    dir: &Path,
    snapshot_id: u64,
) -> Result<Option<MachineFacts>, MachineFactsError> {
    let path = machine_path(dir, snapshot_id);
    if !path.exists() {
        return Ok(None);
    }
    let mut data = Vec::new();
    File::open(&path)
        .map_err(|e| MachineFactsError::Io(e.to_string()))?
        .read_to_end(&mut data)
        .map_err(|e| MachineFactsError::Io(e.to_string()))?;
    MachineFacts::decode(&data).map(Some)
}

/// Unlink the `machine.v<N>` files of snapshots nobody keeps — the same
/// generations [`crate::manifest::retained_generations`] keeps: the live
/// snapshot and the one `MANIFEST.prev` names (a sidecar goes with its
/// snapshot). Returns the ids removed.
pub fn gc_machine(dir: &Path, keep: u64) -> Result<Vec<u64>, MachineFactsError> {
    let retained = crate::manifest::retained_generations(dir, keep);
    let mut removed = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| MachineFactsError::Io(e.to_string()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stem) = name.strip_prefix("machine.v") else {
            continue;
        };
        let Ok(id) = stem.parse::<u64>() else {
            continue;
        };
        if !retained.contains(&id) {
            fs::remove_file(entry.path()).map_err(|e| MachineFactsError::Io(e.to_string()))?;
            removed.push(id);
        }
    }
    Ok(removed)
}
