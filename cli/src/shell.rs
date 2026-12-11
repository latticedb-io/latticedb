//! Interactive session (`latticedb-cli [GLOBAL] shell`; SPEC-02 §5, §6, §9;
//! TASKS.md T-519, D6; BACKLOG ED-77): holds ONE open session (network client
//! or embedded), executes commands line-by-line, spans transactions across
//! lines, pages cursors by id, receives and prints server-pushed watch events
//! asynchronously while idle, answers server keepalives, and recovers from
//! command errors without terminating the session.
//!
//! Line editing (Rule 14 decision): no external line-editing crate is taken
//! (MANIFEST P11 — Compact). On a tty, canonical OS line editing runs with
//! prompts written to stderr (`latticedb(<db>)> `, `*` in open txn, `!` in
//! aborted txn waiting for rollback/commit); when piped, zero prompts are
//! written so stdout carries pure text or JSON Lines.

use crate::app::{CliError, Global};
use crate::command::{self, Mode};
use crate::connect::ClientTarget;
use crate::read;
use crate::session::{LiveEvent, LiveNotice, Session, TxnPrompt};
use latticedb_cli::args::Args;
use latticedb_cli::output::{Format, FormatError, Out};
use latticedb_cli::syntax::split_line;
use serde_json::Value as Json;
use std::io::{self, BufRead, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

/// Poll slice for server-pushed watch events and keepalive PINGs while idle.
const POLL_SLICE: Duration = Duration::from_millis(25);

pub const SHELL_HELP: &str = "\
SHELL COMMANDS
    .help                                   this list
    .format [text|json]                     show or switch output format
    .watches                                list active live watch subscriptions
    .quit | .exit                           close the session and leave

LIVE WATCHES (SPEC-02 §9)
    watch sub [--since lsn] [--kinds state,attr,struct,action,enabled,timer] [--subtree id]
    watch unsub <watch_id>
    watch list
    watch [--since lsn] [--kinds …] [--subtree id] [--max n]   one-shot drain

TRANSACTIONS & CURSORS (SPEC-02 §5, §8)
    txn begin | txn commit | txn rollback
    cursor open <flags> · cursor fetch <id> [--rows n] [--bytes n] · cursor close <id>

WRITES, READS, SCHEMA & OPS
    create-node · delete-node · link · unlink · set-attr · append-rows · append-cells
    action · grant · revoke · advance-time
    snapshot · read-node · cursor · blockers · history
    schema plan <file> · schema apply <file> · schema bundle install|list · schema dump
    checkpoint · reindex · status · database list|status|create|drop (client mode)
";

pub fn run(
    global: &Global,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    parse_args(words)?;
    let session = Session::open_embedded(global)?;
    run_loop(session, out, sink)
}

pub fn run_client(
    target: &ClientTarget,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<(), CliError> {
    parse_args(words)?;
    let session = Session::open_client(target)?;
    run_loop(session, out, sink)
}

fn parse_args(words: &[String]) -> Result<(), CliError> {
    Args::parse(words, &[], &[])
        .map_err(|e| CliError::Usage(e.to_string()))?
        .no_positionals()
        .map_err(|e| CliError::Usage(e.to_string()))
}

enum Input {
    Line(String),
    InvalidUtf8,
    Io(io::Error),
    Eof,
}

fn spawn_stdin_reader() -> Receiver<Input> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        let mut buf = String::new();
        loop {
            buf.clear();
            match reader.read_line(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(Input::Eof);
                    break;
                }
                Ok(_) => {
                    if tx.send(Input::Line(std::mem::take(&mut buf))).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    if tx.send(Input::InvalidUtf8).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Input::Io(e));
                    break;
                }
            }
        }
    });
    rx
}

#[cfg(unix)]
fn tty_prompt() -> bool {
    // SAFETY: `isatty` takes plain POSIX file descriptors and has no side effects.
    unsafe { libc::isatty(libc::STDIN_FILENO) != 0 && libc::isatty(libc::STDERR_FILENO) != 0 }
}

#[cfg(not(unix))]
fn tty_prompt() -> bool {
    false
}

fn write_prompt(session: &Session) {
    let mark = match session.txn_prompt() {
        TxnPrompt::None => "",
        TxnPrompt::Open => "*",
        TxnPrompt::Aborted => "!",
    };
    let mut stderr = io::stderr();
    let _ = write!(stderr, "latticedb({}){mark}> ", session.database_key());
    let _ = stderr.flush();
}

enum Control {
    Continue,
    Quit,
}

fn run_loop(mut session: Session, out: &mut Out, sink: &mut dyn Write) -> Result<(), CliError> {
    let rx = spawn_stdin_reader();
    let interactive = tty_prompt();
    let mut line_no: usize = 0;
    let mut fatal: Option<CliError> = None;

    if interactive {
        write_prompt(&session);
    }

    loop {
        let input = match next_input(&mut session, &rx, out, sink, interactive) {
            Ok(Some(input)) => input,
            Ok(None) => break,
            Err(err) => {
                fatal = Some(err);
                break;
            }
        };

        match input {
            Input::Eof => {
                if interactive {
                    eprintln!();
                }
                break;
            }
            Input::InvalidUtf8 => {
                line_no += 1;
                eprintln!("latticedb-cli: line {line_no}: not UTF-8");
            }
            Input::Io(e) => {
                fatal = Some(CliError::Internal(format!("stdin: {e}")));
                break;
            }
            Input::Line(raw) => {
                line_no += 1;
                let line = raw.strip_suffix('\n').unwrap_or(&raw);
                let line = line.strip_suffix('\r').unwrap_or(line);
                match handle_line(&mut session, line_no, line, out, sink) {
                    Ok(Control::Continue) => {}
                    Ok(Control::Quit) => break,
                    Err(err) => {
                        fatal = Some(err);
                        break;
                    }
                }
            }
        }

        if interactive {
            write_prompt(&session);
        }
    }

    if let Some(err) = fatal {
        // Transport or stdout already failed; best-effort cleanup, return the fatal error.
        let _ = session.close();
        return Err(err);
    }
    session.close()
}

/// Wait for the next input event while polling the wire socket (in client mode)
/// for live server-pushed watch events, notices, and keepalive PINGs.
fn next_input(
    session: &mut Session,
    rx: &Receiver<Input>,
    out: &mut Out,
    sink: &mut dyn Write,
    interactive: bool,
) -> Result<Option<Input>, CliError> {
    if !session.is_client() {
        return Ok(rx.recv().ok());
    }
    loop {
        match rx.try_recv() {
            Ok(input) => return Ok(Some(input)),
            Err(TryRecvError::Disconnected) => return Ok(None),
            Err(TryRecvError::Empty) => {}
        }
        let (events, notices) = session.poll_live(POLL_SLICE)?;
        if !events.is_empty() || !notices.is_empty() {
            if interactive {
                eprintln!();
            }
            render_live(&events, &notices, out);
            out.flush_to(sink)
                .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;
            if interactive {
                write_prompt(session);
            }
        }
    }
}

fn handle_line(
    session: &mut Session,
    line_no: usize,
    line: &str,
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<Control, CliError> {
    let words = match split_line(line_no, line) {
        Ok(words) => words,
        Err(e) => {
            eprintln!("latticedb-cli: {e}");
            return Ok(Control::Continue);
        }
    };
    if words.is_empty() {
        return Ok(Control::Continue);
    }

    if words[0].starts_with('.') {
        return handle_dot(session, &words, out, sink);
    }

    if reads_stdin(&words) {
        eprintln!(
            "latticedb-cli: `{} -` cannot read stdin inside `shell`: name a file",
            words[..2].join(" ")
        );
        return Ok(Control::Continue);
    }

    let outcome = command::dispatch(session, Mode::Shell, &words, out);
    out.flush_to(sink)
        .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;

    match outcome {
        Ok(()) => {}
        Err(err @ CliError::Internal(_)) if session.is_client() => return Err(err),
        Err(err) => {
            eprintln!("latticedb-cli: {err}");
        }
    }

    // Deliver any live events produced by this command (embedded) or received
    // ahead of its reply (client).
    let (events, notices) = session.drain_live()?;
    if !events.is_empty() || !notices.is_empty() {
        render_live(&events, &notices, out);
        out.flush_to(sink)
            .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;
    }
    Ok(Control::Continue)
}

fn handle_dot(
    session: &Session,
    words: &[String],
    out: &mut Out,
    sink: &mut dyn Write,
) -> Result<Control, CliError> {
    let cmd = words[0].as_str();
    let rest = &words[1..];
    match cmd {
        ".help" => {
            if !rest.is_empty() {
                eprintln!("latticedb-cli: `.help` takes no argument");
                return Ok(Control::Continue);
            }
            sink.write_all(SHELL_HELP.as_bytes())
                .and_then(|()| sink.flush())
                .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;
            Ok(Control::Continue)
        }
        ".quit" | ".exit" => {
            if !rest.is_empty() {
                eprintln!("latticedb-cli: `{cmd}` takes no argument");
                return Ok(Control::Continue);
            }
            Ok(Control::Quit)
        }
        ".format" => {
            match rest {
                [] => {}
                [value] => match Format::parse(value) {
                    Some(fmt) => out.set_format(fmt),
                    None => {
                        eprintln!("latticedb-cli: {}", FormatError(value.clone()));
                        return Ok(Control::Continue);
                    }
                },
                _ => {
                    eprintln!("latticedb-cli: `.format` takes: text | json");
                    return Ok(Control::Continue);
                }
            }
            let name = match out.format() {
                Format::Text => "text",
                Format::Json => "json",
            };
            out.record(&[("format", Json::String(name.into()))]);
            out.flush_to(sink)
                .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;
            Ok(Control::Continue)
        }
        ".watches" => {
            if !rest.is_empty() {
                eprintln!("latticedb-cli: `.watches` takes no argument");
                return Ok(Control::Continue);
            }
            read::list_watches(session, out);
            out.flush_to(sink)
                .map_err(|e| CliError::Internal(format!("stdout: {e}")))?;
            Ok(Control::Continue)
        }
        other => {
            eprintln!("latticedb-cli: unknown shell command `{other}`; try .help");
            Ok(Control::Continue)
        }
    }
}

fn reads_stdin(words: &[String]) -> bool {
    words.len() >= 3
        && words[0] == "schema"
        && matches!(words[1].as_str(), "plan" | "apply")
        && words[2..].iter().any(|w| w == "-")
}

fn render_live(events: &[LiveEvent], notices: &[LiveNotice], out: &mut Out) {
    for n in notices {
        if out.is_json() {
            out.record(&[
                ("event", Json::String("notice".into())),
                ("notice", Json::String(n.kind.into())),
                ("watch_id", Json::from(n.watch_id)),
            ]);
        } else {
            out.note(&format!("[notice] watch {} {}", n.watch_id, n.kind));
        }
    }
    for e in events {
        if out.is_json() {
            out.record(&[
                ("event", Json::String("watch".into())),
                ("watch_id", Json::from(e.watch_id)),
                ("lsn", Json::from(e.lsn)),
                ("kind", Json::String(e.kind.into())),
                ("node", Json::from(e.node)),
                (
                    "transition",
                    e.transition
                        .as_ref()
                        .map_or(Json::Null, |t| Json::String(t.clone())),
                ),
                ("enabled", e.enabled.map_or(Json::Null, Json::Bool)),
            ]);
        } else {
            let mut line = format!(
                "[watch {}] lsn={} kind={} node={}",
                e.watch_id, e.lsn, e.kind, e.node
            );
            if let Some(tr) = &e.transition {
                line.push_str(&format!(" transition={tr}"));
            }
            if let Some(en) = e.enabled {
                line.push_str(&format!(" enabled={en}"));
            }
            out.note(&line);
        }
    }
}
