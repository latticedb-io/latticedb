//! The command table every line goes through — a one-shot command and a
//! script line share it (SPEC-02 §12.16). `mode` keeps what only a script
//! may do: an explicit txn is one session's, and a cursor id lives only as
//! long as the process that opened it.

use crate::app::CliError;
use crate::ops;
use crate::read;
use crate::schema;
use crate::session::Session;
use crate::write;
use latticedb_cli::output::Out;
use serde_json::Value as Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    OneShot,
    Script,
}

pub fn dispatch(
    session: &mut Session<'_>,
    mode: Mode,
    words: &[String],
    out: &mut Out,
) -> Result<(), CliError> {
    let Some((verb, rest)) = words.split_first() else {
        return Err(CliError::Usage("no command on this line".into()));
    };
    if verb.starts_with("--") {
        return Err(CliError::Usage(format!(
            "global flags come before the command (`script`), not inside it: `{verb}`"
        )));
    }
    match verb.as_str() {
        "create-node" | "delete-node" | "link" | "unlink" | "set-attr" | "append-rows"
        | "append-cells" | "action" | "grant" | "revoke" | "advance-time" => {
            write::dispatch(session, verb, rest, out)
        }
        "snapshot" | "read-node" | "cursor" | "blockers" | "history" | "watch" => {
            if mode == Mode::OneShot
                && verb == "cursor"
                && rest.first().is_some_and(|w| w == "open")
            {
                return Err(CliError::Usage(
                    "`cursor open` pages inside a script; a one-shot `cursor` opens, drains and closes"
                        .into(),
                ));
            }
            read::dispatch(session, verb, rest, out)
        }
        "schema" => schema::dispatch(session, rest, out),
        "checkpoint" | "reindex" | "status" => ops::dispatch(session, verb, rest, out),
        "txn" => {
            if mode == Mode::OneShot {
                return Err(CliError::Usage(
                    "`txn` exists inside a script only — one process is one session".into(),
                ));
            }
            txn(session, rest, out)
        }
        "verify" => Err(CliError::Usage(
            "`verify` opens no writer and takes no script line; run it on its own".into(),
        )),
        other => Err(CliError::Usage(format!(
            "unknown command `{other}`; try --help"
        ))),
    }
}

/// `txn begin|commit|rollback` (SPEC-02 §5): the session's explicit txn. A
/// failing command inside it aborts it — the kernel's rule (WPT-5.2).
fn txn(session: &mut Session<'_>, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let Some((sub, rest)) = words.split_first() else {
        return Err(CliError::Usage(
            "txn takes: begin | commit | rollback".into(),
        ));
    };
    if !rest.is_empty() {
        return Err(CliError::Usage(format!("`txn {sub}` takes no argument")));
    }
    let fields: Vec<(&str, Json)> = match sub.as_str() {
        "begin" => {
            session.kernel.begin_txn(0)?;
            vec![("txn", Json::String("open".into()))]
        }
        "commit" => {
            let lsns = session.kernel.commit_txn(0)?;
            vec![
                ("txn", Json::String("committed".into())),
                ("first_lsn", Json::from(lsns.first)),
                ("last_lsn", Json::from(lsns.last)),
            ]
        }
        "rollback" => {
            session.kernel.rollback_txn(0)?;
            vec![("txn", Json::String("rolled_back".into()))]
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown txn subcommand `{other}`; begin | commit | rollback"
            )));
        }
    };
    out.record(&fields);
    Ok(())
}
