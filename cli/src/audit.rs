//! `audit export|verify` (SPEC-02 §12.28, §12.42 — DEC-42): the `security`
//! channel's events of the Host's JSON log as one export, and the reading
//! of one back — count and digest verified.
//!
//! - `audit export --log <file>… --to <file>`: the log files in the order
//!   given (a rotated log's oldest first); the destination must not exist.
//! - `audit verify <file>`: an export read back; the exit status says
//!   whether it is whole.
//!
//! Neither opens a database or needs a config — an export is a file made
//! from files — and nothing here is itself an audit event: no subject, no
//! authentication.

use crate::app::CliError;
use latticedb::audit::{self, AuditError};
use latticedb_cli::args::{ArgError, Args};
use latticedb_cli::output::Out;
use serde_json::Value as Json;
use std::path::Path;

const SUBS: &str = "audit takes: export --log <file>… --to <file> | verify <file>";

impl From<AuditError> for CliError {
    fn from(e: AuditError) -> Self {
        match e {
            // The CLI's law: 1 refused, 3 i/o.
            AuditError::Io(_) => Self::Internal(e.to_string()),
            other => Self::Failed(other.to_string()),
        }
    }
}

fn arg(e: ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

pub fn run(words: &[String], out: &mut Out) -> Result<(), CliError> {
    let Some((sub, rest)) = words.split_first() else {
        return Err(usage(SUBS));
    };
    match sub.as_str() {
        "export" => export(rest, out),
        "verify" => verify(rest, out),
        other => Err(usage(format!("unknown audit subcommand `{other}`; {SUBS}"))),
    }
}

fn export(rest: &[String], out: &mut Out) -> Result<(), CliError> {
    let args = Args::parse_with(rest, &["to"], &[], &["log"]).map_err(arg)?;
    args.no_positionals().map_err(arg)?;
    let logs = args.all("log");
    if logs.is_empty() {
        return Err(usage(
            "`audit export` needs --log <file>, repeatable: the Host's JSON log, its rotated \
             files oldest first",
        ));
    }
    let Some(to) = args.flag("to") else {
        return Err(usage(
            "`audit export` needs --to <file>: where the export goes (it must not exist)",
        ));
    };
    let exported = audit::export_files_to(logs, Path::new(to))?;
    let header = exported.header()?;
    out.record(&[
        ("records", Json::from(exported.records().len())),
        ("digest", Json::String(header.digest)),
        ("first", header.first.map_or(Json::Null, Json::String)),
        ("last", header.last.map_or(Json::Null, Json::String)),
        ("logs", Json::from(logs.len())),
        ("lines", Json::from(exported.lines)),
        ("skipped", Json::from(exported.skipped)),
        ("path", Json::String(to.to_string())),
    ]);
    Ok(())
}

fn verify(rest: &[String], out: &mut Out) -> Result<(), CliError> {
    let args = Args::parse(rest, &[], &[]).map_err(arg)?;
    let file = args.one_positional("audit export file").map_err(arg)?;
    let imported = audit::import_file(Path::new(file))?;
    out.record(&[
        ("records", Json::from(imported.header.records)),
        ("digest", Json::String(imported.header.digest)),
        (
            "first",
            imported.header.first.map_or(Json::Null, Json::String),
        ),
        (
            "last",
            imported.header.last.map_or(Json::Null, Json::String),
        ),
        ("path", Json::String(file.to_string())),
        ("verified", Json::Bool(true)),
    ]);
    Ok(())
}
