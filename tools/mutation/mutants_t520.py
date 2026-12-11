"""T-520 mutants: `script -` streams line-by-line as input arrives and flushes
each command's output before reading the next line, while `script <file>`
remains whole-tokenized.

Retired as equivalent:
- Flushing `out` before returning `outcome?` inside `script::run_one`: `app.rs`
  flushes `stream` before returning `result?` immediately after `script::run`
  unwinds, so the process stdout is identical. The `app.rs` flush-before-error
  invariant is pinned by A01 below.
"""

SS = ["cargo", "test", "-p", "latticedb-cli", "--test", "script_stream"]
GG = ["cargo", "test", "-p", "latticedb-cli", "--test", "grammar_golden"]
AC = ["cargo", "test", "-p", "latticedb-cli", "--test", "acceptance"]

OUT = "cli/src/output.rs"
SCR = "cli/src/script.rs"
APP = "cli/src/app.rs"

MUTANTS = [
    (
        "O01",
        OUT,
        "        if !self.text.is_empty() {\n            writer.write_all(self.text.as_bytes())?;\n            self.text.clear();\n            writer.flush()?;\n        }",
        "        if true {\n            writer.write_all(self.text.as_bytes())?;\n            self.text.clear();\n            writer.flush()?;\n        }",
        GG,
    ),
    (
        "O02",
        OUT,
        "            self.text.clear();",
        "            // mutant: never clear buffer",
        GG,
    ),
    (
        "O03",
        OUT,
        "            writer.flush()?;",
        "            // mutant: never flush",
        GG,
    ),
    (
        "S01",
        SCR,
        "        if bytes == 0 {\n            break;\n        }",
        "        if bytes == 0 {\n            return Err(CliError::Internal(\"eof\".into()));\n        }",
        SS,
    ),
    (
        "S02",
        SCR,
        "            if e.kind() == io::ErrorKind::InvalidData {\n                CliError::Usage(format!(\"{path}: line {}: not UTF-8\", line_no + 1))",
        "            if false && e.kind() == io::ErrorKind::InvalidData {\n                CliError::Usage(format!(\"{path}: line {}: not UTF-8\", line_no + 1))",
        SS,
    ),
    (
        "S03",
        SCR,
        "        line_no += 1;",
        "        line_no += 2;",
        SS,
    ),
    (
        "S04",
        SCR,
        "        if words.is_empty() {\n            continue;\n        }",
        "        if false && words.is_empty() {\n            continue;\n        }",
        SS,
    ),
    (
        "S05",
        SCR,
        "        if reads_stdin(&words) {",
        "        if false && reads_stdin(&words) {",
        SS,
    ),
    (
        "S06",
        SCR,
        "        && matches!(words[1].as_str(), \"plan\" | \"apply\")",
        "        && words[1] == \"apply\"",
        SS,
    ),
    (
        "S07",
        SCR,
        "    if ran == 0 {\n        return Err(CliError::Usage(format!(\"{path}: no command\")));\n    }",
        "    if false && ran == 0 {\n        return Err(CliError::Usage(format!(\"{path}: no command\")));\n    }",
        SS,
    ),
    (
        "S08",
        SCR,
        "    let flushed = out\n        .flush_to(sink)\n        .map_err(|e| CliError::Internal(format!(\"stdout: {e}\")));",
        "    let _ = (out, sink);\n    let flushed: Result<(), CliError> = Ok(());",
        SS,
    ),
    (
        "A01",
        APP,
        "    // What ran is printed whatever happens to the rest: e.g. `schema plan`\n    // prints its rejection table before returning exit 1.\n    let flushed = stream\n        .flush_to(sink)\n        .map_err(|e| CliError::Internal(format!(\"stdout: {e}\")));\n    result?;\n    flushed",
        "    result?;\n    stream\n        .flush_to(sink)\n        .map_err(|e| CliError::Internal(format!(\"stdout: {e}\")))",
        AC,
    ),
]
