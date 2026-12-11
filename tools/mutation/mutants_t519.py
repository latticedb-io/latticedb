"""T-519 mutants: interactive shell (`shell`), live watch subscriptions,
client-side poll framing safety (ED-97), keepalive & disconnect handling,
dot-commands, error resilience, and mode guards.
"""

LC = ["cargo", "test", "-p", "lattice-client", "--lib"]
SH = ["cargo", "test", "-p", "latticedb-cli", "--test", "shell"]

FR = "crates/lattice-client/src/frame.rs"
CS = "crates/lattice-client/src/session.rs"
SL = "cli/src/shell.rs"
RD = "cli/src/read.rs"
SS = "cli/src/session.rs"

MUTANTS = [
    (
        "F01",
        FR,
        "    t.receive_exact(&mut header[1..], frame_budget)?;",
        "    if let Err(ClientError::Idle { .. }) = t.receive_exact(&mut header[1..], frame_budget) { return Ok(None); }",
        LC,
    ),
    (
        "F02",
        FR,
        "    t.receive_exact(&mut payload, frame_budget)?;",
        "    if let Err(ClientError::Idle { .. }) = t.receive_exact(&mut payload, frame_budget) { return Ok(None); }",
        LC,
    ),
    (
        "F03",
        FR,
        "    match t.receive_exact(&mut header[..1], first_byte) {\n        Ok(()) => {}\n        Err(ClientError::Idle { .. }) => return Ok(None),\n        Err(e) => return Err(e),\n    }",
        "    t.receive_exact(&mut header[..1], first_byte)?;",
        LC,
    ),
    (
        "P01",
        CS,
        "            let left = deadline.saturating_duration_since(std::time::Instant::now());\n            if left.is_zero() {\n                return Ok(handled);\n            }",
        "            let left = deadline.saturating_duration_since(std::time::Instant::now());\n            if true || left.is_zero() {\n                return Ok(handled);\n            }",
        SH,
    ),
    (
        "H01",
        SL,
        "    if !session.is_client() {\n        return Ok(rx.recv().ok());\n    }",
        "    if true {\n        return Ok(rx.recv().ok());\n    }",
        SH,
    ),
    (
        "H02",
        SL,
        "        let (events, notices) = session.poll_live(POLL_SLICE)?;",
        "        let (events, notices): (Vec<LiveEvent>, Vec<LiveNotice>) = (Vec::new(), Vec::new());",
        SH,
    ),
    (
        "H03",
        SL,
        "    if words[0].starts_with('.') {\n        return handle_dot(session, &words, out, sink);\n    }",
        "    if false && words[0].starts_with('.') {\n        return handle_dot(session, &words, out, sink);\n    }",
        SH,
    ),
    (
        "H04",
        SL,
        "    if reads_stdin(&words) {\n        eprintln!(\n            \"latticedb-cli: `{} -` cannot read stdin inside `shell`: name a file\",\n            words[..2].join(\" \")\n        );\n        return Ok(Control::Continue);\n    }",
        "    if false && reads_stdin(&words) {\n        return Ok(Control::Continue);\n    }",
        SH,
    ),
    (
        "H05",
        SL,
        "        Err(err) => {\n            eprintln!(\"latticedb-cli: {err}\");\n        }",
        "        Err(err) => {\n            return Err(err);\n        }",
        SH,
    ),
    (
        "H06",
        SL,
        "        \".quit\" | \".exit\" => {\n            if !rest.is_empty() {\n                eprintln!(\"latticedb-cli: `{cmd}` takes no argument\");\n                return Ok(Control::Continue);\n            }\n            Ok(Control::Quit)\n        }",
        "        \".quit\" | \".exit\" => Ok(Control::Continue),",
        SH,
    ),
    (
        "H07",
        SL,
        "                    Some(fmt) => out.set_format(fmt),",
        "                    Some(_fmt) => {},",
        SH,
    ),
    (
        "H08",
        SL,
        "    let (events, notices) = session.drain_live()?;",
        "    let (events, notices): (Vec<LiveEvent>, Vec<LiveNotice>) = (Vec::new(), Vec::new());",
        SH,
    ),
    (
        "H09",
        SL,
        "        if out.is_json() {\n            out.record(&[\n                (\"event\", Json::String(\"watch\".into())),",
        "        if false && out.is_json() {\n            out.record(&[\n                (\"event\", Json::String(\"watch\".into())),",
        SH,
    ),
    (
        "R01",
        RD,
        "            if mode == Mode::Shell && page_rows == 0 && !remaining {\n                out.note(\"(end of cursor)\");\n            }",
        "            if false && mode == Mode::Shell && page_rows == 0 && !remaining {\n                out.note(\"(end of cursor)\");\n            }",
        SH,
    ),
    (
        "R02",
        RD,
        "        if mode != Mode::Shell {\n            return Err(usage(format!(\n                \"`watch {first}` lives inside an interactive `shell` session — start one with `latticedb-cli … shell`\"\n            )));\n        }",
        "        if false && mode != Mode::Shell {\n            return Err(usage(format!(\"`watch {first}`\")));\n        }",
        SH,
    ),
    (
        "W01",
        SS,
        "                if self.watches.len() == before {\n                    return Err(CliError::Refused(lattice_tx::KernelError::new(",
        "                if false && self.watches.len() == before {\n                    return Err(CliError::Refused(lattice_tx::KernelError::new(",
        SH,
    ),
    (
        "W02",
        SS,
        "                    if last_lsn > sub.cursor_lsn {\n                        sub.cursor_lsn = last_lsn;\n                    }",
        "                    let _ = last_lsn;",
        SH,
    ),
    (
        "W03",
        SS,
        "        let _ = c.poll(within).map_err(client_error)?;",
        "        let _ = c.poll(within);",
        SH,
    ),
]
