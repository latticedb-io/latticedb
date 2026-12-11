//! `script <file> | script -` (SPEC-02 §12.16): ONE open, ONE session, one
//! command per line — in embedded mode or over a network connection. No
//! control flow: no variables, loops or conditionals (MANIFEST §4 "no
//! migration DSL" binds it too).
//!
//! A line that fails stops the script and names its line; what ran before it
//! is committed, an open explicit txn is rolled back with the session.

use crate::app::{CliError, Global};
use crate::command::{self, Mode};
use crate::connect::ClientTarget;
use crate::session::Session;
use latticedb_cli::args::Args;
use latticedb_cli::output::Out;
use latticedb_cli::syntax::split_script;

pub fn run(global: &Global, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let (path, lines) = load_script(words)?;
    let session = Session::open_embedded(global)?;
    run_on(session, &path, &lines, out)
}

pub fn run_client(target: &ClientTarget, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let (path, lines) = load_script(words)?;
    let session = Session::open_client(target)?;
    run_on(session, &path, &lines, out)
}

type ScriptLines = Vec<(usize, Vec<String>)>;

fn load_script(words: &[String]) -> Result<(String, ScriptLines), CliError> {
    let args = Args::parse(words, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
    let path = args
        .one_positional("a script file, or - for stdin")
        .map_err(|e| CliError::Usage(e.to_string()))?
        .to_string();
    let text = if path == "-" {
        use std::io::Read;
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| CliError::Internal(format!("stdin: {e}")))?;
        text
    } else {
        std::fs::read_to_string(&path).map_err(|e| CliError::Usage(format!("{path}: {e}")))?
    };
    let lines = split_script(&text).map_err(|e| CliError::Usage(format!("{path}: {e}")))?;
    if lines.is_empty() {
        return Err(CliError::Usage(format!("{path}: no command")));
    }
    Ok((path, lines))
}

fn run_on(
    mut session: Session,
    path: &str,
    lines: &[(usize, Vec<String>)],
    out: &mut Out,
) -> Result<(), CliError> {
    let result = lines.iter().try_for_each(|(line_no, words)| {
        command::dispatch(&mut session, Mode::Script, words, out).map_err(|e| match e {
            CliError::Usage(message) => {
                CliError::Usage(format!("{path}: line {line_no}: {message}"))
            }
            CliError::Failed(message) => {
                CliError::Failed(format!("{path}: line {line_no}: {message}"))
            }
            CliError::Refused(mut err) => {
                // The kernel's own reason stays; the line is put in front of it.
                let reason = std::mem::take(&mut err.detail);
                err.detail = match reason.is_empty() {
                    true => format!("{path}: line {line_no}: `{}`", words.join(" ")),
                    false => format!("{path}: line {line_no}: `{}`: {reason}", words.join(" ")),
                };
                CliError::Refused(err)
            }
            other => other,
        })
    });
    // Close whatever happened: the journal is synced (embedded) or BYE is sent (client).
    let closed = session.close();
    result?;
    closed?;
    Ok(())
}
