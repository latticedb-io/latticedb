//! The ops: `checkpoint` (SPEC-03 §7), `reindex` (SPEC-01 §12 — rebuild the
//! IndexDef views on request), `status` (the open database's live facts) and
//! `verify` (MANIFEST / snapshot / journal consistency, without opening the
//! database as a writer).

use crate::app::{CliError, Global};
use crate::session::Session;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_cli::args::{ArgError, Args};
use latticedb_cli::output::Out;
use serde_json::Value as Json;

fn arg(e: ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

pub fn dispatch(
    session: &mut Session<'_>,
    verb: &str,
    words: &[String],
    out: &mut Out,
) -> Result<(), CliError> {
    match verb {
        "checkpoint" => {
            Args::parse(words, &[], &[])
                .map_err(arg)?
                .no_positionals()
                .map_err(arg)?;
            let report = session.kernel.checkpoint()?;
            out.record(&[
                ("generation", Json::from(report.generation)),
                ("snapshot_id", Json::from(report.snapshot_id)),
                ("parts", Json::from(report.parts)),
                ("cells", Json::from(report.cells)),
                ("created_lsn", Json::from(report.created_lsn)),
            ]);
            Ok(())
        }
        "reindex" => {
            Args::parse(words, &[], &[])
                .map_err(arg)?
                .no_positionals()
                .map_err(arg)?;
            session.kernel.rebuild_indices()?;
            let indices = session.kernel.state().indices();
            out.record(&[
                ("views", Json::from(indices.views().len())),
                ("rebuilds", Json::from(indices.rebuilds())),
            ]);
            Ok(())
        }
        "status" => {
            Args::parse(words, &[], &[])
                .map_err(arg)?
                .no_positionals()
                .map_err(arg)?;
            status(session, out)
        }
        other => Err(usage(format!("unknown command `{other}`; try --help"))),
    }
}

fn status(session: &mut Session<'_>, out: &mut Out) -> Result<(), CliError> {
    let kernel = &mut session.kernel;
    let manifest = kernel.manifest();
    let (generation, snapshot_id) = (manifest.generation, manifest.snapshot_id);
    // The LIVE epoch: the MANIFEST's is the one at the last checkpoint.
    let schema_epoch = kernel.state().schema.catalog.schema_epoch;
    let (auto, failed) = kernel.auto_checkpoints();
    let stats = kernel.index_stats();
    let cursors = kernel.open_cursors().len();
    // No cursor is open in a one-shot; the session's explicit txn state is
    // the script's, and `status` reports it as it is.
    let in_txn = kernel.in_txn(0);
    out.record(&[
        (
            "key",
            Json::String(session.global.database().unwrap_or("").to_string()),
        ),
        (
            "version",
            Json::String(env!("CARGO_PKG_VERSION").to_string()),
        ),
        ("database_id", Json::from(kernel.database_id())),
        ("generation", Json::from(generation)),
        ("snapshot_id", Json::from(snapshot_id)),
        ("schema_epoch", Json::from(schema_epoch)),
        ("last_lsn", Json::from(kernel.last_lsn())),
        // Journal time (SPEC-03 §9.12): 0 until the first ADVANCE_TIME.
        ("logical_us", Json::from(kernel.logical_us())),
        (
            "journal_bytes_since_checkpoint",
            Json::from(kernel.journal_bytes_since_checkpoint()),
        ),
        ("auto_checkpoints", Json::from(auto)),
        ("checkpoint_failures", Json::from(failed)),
        ("cursors_open", Json::from(cursors)),
        ("index_hits", Json::from(stats.from_index)),
        ("index_scans", Json::from(stats.by_scan)),
        ("in_txn", Json::Bool(in_txn)),
    ]);
    Ok(())
}

/// Replay identity (SPEC-03 D2), the general form: the database is copied
/// twice to fresh directories and each copy is opened — MANIFEST → snapshot
/// → parts → journal replay, every CRC checked — and the two states must
/// digest the same. The live directory is not opened as a writer.
pub fn verify(global: &Global, out: &mut Out) -> Result<(), CliError> {
    let Some(key) = global.database() else {
        return Err(usage("verify acts on a database and needs --db <key>"));
    };
    let host = latticedb::host::Host::open(global.data_dir()?)?;
    let (_, path) = host.resolve(key)?;
    let config = global.config()?;
    let base = std::env::temp_dir().join(format!(
        "latticedb-verify-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = verify_copies(&path, &base, &config);
    let _ = std::fs::remove_dir_all(&base);
    let (last_lsn, tag) = result?;
    out.record(&[
        ("key", Json::String(key.to_string())),
        ("last_lsn", Json::from(last_lsn)),
        ("state", Json::String(tag)),
        ("copies", Json::from(2)),
        ("verified", Json::Bool(true)),
    ]);
    Ok(())
}

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn verify_copies(
    path: &std::path::Path,
    base: &std::path::Path,
    config: &latticedb::config::HostConfig,
) -> Result<(u64, String), CliError> {
    use lattice_tx::Kernel;
    let open = |copy: usize| -> Result<(u64, String), CliError> {
        let dir = base.join(format!("copy{copy}"));
        copy_dir(path, &dir).map_err(|e| CliError::Internal(format!("copy: {e}")))?;
        // A copy carries the original's LOCK file, unlocked: the copy is
        // this process's own.
        let (kernel, report) = Kernel::open(&dir, kernel_options(config, monotonic_clock()))
            .map_err(|e| CliError::Failed(format!("replay of copy {copy} failed: {e}")))?;
        let last_lsn = kernel.last_lsn();
        let tag = crate::digest::digest_tag(&crate::digest::state_digest(kernel.state()));
        let torn = report.torn_tail_dropped;
        kernel.close()?;
        if torn != 0 {
            return Err(CliError::Failed(format!(
                "copy {copy} had a torn tail of {torn} bytes — the last commit did not finish"
            )));
        }
        Ok((last_lsn, tag))
    };
    let first = open(0)?;
    let second = open(1)?;
    if first.1 != second.1 {
        return Err(CliError::Failed(format!(
            "two replays of the same database disagree: {} vs {}",
            first.1, second.1
        )));
    }
    Ok(first)
}

/// Copy a database directory tree.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
