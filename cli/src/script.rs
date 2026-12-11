//! `script <file> | script -` (SPEC-02 §12.16; T-520): ONE open, ONE session,
//! one command per line — in embedded mode or over a network connection. No
//! control flow: no variables, loops or conditionals (MANIFEST §4 "no
//! migration DSL" binds it too).
//!
//! `script -` runs AS IT IS READ (BACKLOG ED-77): each line is executed as it
//! arrives and its output is written out before the next line is read, so a
//! script piped in prints before its input ends, a txn spans lines, and a
//! failing line ends the script without waiting for the end of the input.
//! `script <file>` has its whole input already: it is tokenized whole first,
//! so a line that does not tokenize refuses the file before line 1 runs.
//!
//! A line that fails stops the script and names its line; what committed
//! before it stands, and an open explicit txn is rolled back with the session.

use crate::app::{CliError, Global};
use crate::command::{self, Mode};
use crate::connect::ClientTarget;
use crate::session::Session;
use latticedb_cli::args::Args;
use latticedb_cli::output::Out;
use latticedb_cli::syntax::{split_line, split_script};
use std::io::{self, BufRead, Write};

pub fn run(
    global: &Global,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    let script = open_script(words)?;
    let session = Session::open_embedded(global)?;
    run_script(session, &script, out, sink)
}

pub fn run_client(
    target: &ClientTarget,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    let script = open_script(words)?;
    let session = Session::open_client(target)?;
    run_script(session, &script, out, sink)
}

/// Where a script's lines come from.
enum Script {
    /// A file: tokenized whole before anything runs.
    File {
        path: String,
        lines: Vec<(usize, Vec<String>)>,
    },
    /// Standard input: read one line at a time, as it arrives.
    Stdin { path: String },
}

fn open_script(words: &[String]) -> Result<Script, CliError> {
    let args = Args::parse(words, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
    let path = args
        .one_positional("a script file, or - for stdin")
        .map_err(|e| CliError::Usage(e.to_string()))?
        .to_string();
    if path == "-" {
        return Ok(Script::Stdin { path });
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| CliError::Usage(format!("{path}: {e}")))?;
    let lines = split_script(&text).map_err(|e| CliError::Usage(format!("{path}: {e}")))?;
    if lines.is_empty() {
        return Err(CliError::Usage(format!("{path}: no command")));
    }
    Ok(Script::File { path, lines })
}

fn run_script(
    mut session: Session,
    script: &Script,
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    let result = match script {
        Script::File { path, lines } => lines.iter().try_for_each(|(line_no, words)| {
            run_one(&mut session, path, *line_no, words, out, sink)
        }),
        Script::Stdin { path } => run_stdin(&mut session, path, out, sink),
    };
    // Close whatever happened: the journal is synced (embedded) or BYE is sent (client).
    let closed = session.close();
    result?;
    closed?;
    Ok(())
}

fn run_stdin(
    session: &mut Session,
    path: &str,
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut raw = String::new();
    let mut line_no: usize = 0;
    let mut ran: usize = 0;
    loop {
        raw.clear();
        let bytes = reader.read_line(&mut raw).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                CliError::Usage(format!("{path}: line {}: not UTF-8", line_no + 1))
            } else {
                CliError::Internal(format!("stdin: {e}"))
            }
        })?;
        if bytes == 0 {
            break;
        }
        line_no += 1;
        let line = raw.strip_suffix('\n').unwrap_or(&raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let words =
            split_line(line_no, line).map_err(|e| CliError::Usage(format!("{path}: {e}")))?;
        if words.is_empty() {
            continue;
        }
        if reads_stdin(&words) {
            return Err(CliError::Usage(format!(
                "{path}: line {line_no}: `{} -` cannot read stdin while `script -` is reading \
                 it: name a file",
                words[..2].join(" ")
            )));
        }
        ran += 1;
        run_one(session, path, line_no, &words, out, sink)?;
    }
    if ran == 0 {
        return Err(CliError::Usage(format!("{path}: no command")));
    }
    Ok(())
}

/// A line that would read the same stdin the script itself is reading.
fn reads_stdin(words: &[String]) -> bool {
    words.len() >= 3
        && words[0] == "schema"
        && matches!(words[1].as_str(), "plan" | "apply")
        && words[2..].iter().any(|w| w == "-")
}

/// Run one line, and write its output out before the caller reads the next.
fn run_one(
    session: &mut Session,
    path: &str,
    line_no: usize,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    let outcome = command::dispatch(session, Mode::Script, words, out)
        .map_err(|e| at_line(e, path, line_no, words));
    // What the line printed leaves before the next one is read — also when
    // the line failed: a script that stops at line n shows lines 1..n.
    let flushed = out
        .flush_to(sink)
        .map_err(|e| CliError::Internal(format!("stdout: {e}")));
    outcome?;
    flushed
}

/// Put the file and the line in front of a line's own reason.
fn at_line(err: CliError, path: &str, line_no: usize, words: &[String]) -> CliError {
    match err {
        CliError::Usage(message) => CliError::Usage(format!("{path}: line {line_no}: {message}")),
        CliError::Failed(message) => CliError::Failed(format!("{path}: line {line_no}: {message}")),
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
    }
}
