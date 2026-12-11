//! A password's input (SPEC-02 §12.15, §12.46): from stdin, or typed twice
//! on the tty with the echo off — never an argument. One implementation for
//! `latticedb-cli user …` and `latticedb init`, so both read a password the
//! same way and say the same thing when they cannot.

use std::fmt;
use std::io::{BufRead, BufReader, Write};

/// Why a password could not be read.
#[derive(Debug)]
pub enum PasswordError {
    /// It cannot be taken this way — the message says what to do.
    Refused(String),
    /// The terminal could not be put back, or an I/O error.
    Failed(String),
}

impl fmt::Display for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(text) | Self::Failed(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for PasswordError {}

/// One password: one line of stdin with `stdin`, else typed twice on the
/// tty. Nothing is returned when the two differ.
pub fn read(stdin: bool) -> Result<String, PasswordError> {
    if stdin {
        return read_stdin();
    }
    let first = read_tty("password: ")?;
    let again = read_tty("again: ")?;
    if first != again {
        return Err(PasswordError::Refused("the two passwords differ".into()));
    }
    Ok(first)
}

/// Prompt once for a password on the tty with echo off (client login).
pub fn prompt_once(prompt: &str) -> Result<String, PasswordError> {
    read_tty(prompt)
}

fn read_stdin() -> Result<String, PasswordError> {
    let mut line = String::new();
    let read = std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| PasswordError::Failed(format!("i/o: {e}")))?;
    if read == 0 {
        return Err(PasswordError::Refused(
            "--password-stdin needs a password on stdin".into(),
        ));
    }
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// Read a password from the tty with echo off, then restore the terminal —
/// whatever happens to the read.
#[cfg(unix)]
fn read_tty(prompt: &str) -> Result<String, PasswordError> {
    use std::os::fd::AsRawFd;
    let refused = |text: String| PasswordError::Refused(text);
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|e| {
            refused(format!(
                "no tty for a password prompt ({e}); use --password-stdin"
            ))
        })?;
    let fd = tty.as_raw_fd();
    // SAFETY: `fd` is an open terminal's descriptor and `term` is a
    // zero-initialized `termios` of the size `tcgetattr` expects.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::tcgetattr(fd, &mut term) } != 0 {
        return Err(refused(
            "cannot read the terminal mode; use --password-stdin".into(),
        ));
    }
    let mut quiet = term;
    quiet.c_lflag &= !libc::ECHO;
    // SAFETY: as above; `quiet` is `term` with ECHO cleared.
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) } != 0 {
        return Err(refused("cannot turn echo off; use --password-stdin".into()));
    }
    // The prompt and the line; the terminal is put back on every path below.
    let mut line = String::new();
    let outcome = tty
        .write_all(prompt.as_bytes())
        .and_then(|()| tty.flush())
        .and_then(|()| BufReader::new(&mut tty).read_line(&mut line));
    // SAFETY: restoring the mode that was read from this same descriptor.
    let restored = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &term) } == 0;
    let _ = tty.write_all(b"\n");
    let read = outcome.map_err(|e| PasswordError::Failed(format!("i/o: {e}")))?;
    if !restored {
        return Err(PasswordError::Failed(
            "the terminal's echo could not be restored".into(),
        ));
    }
    if read == 0 {
        return Err(refused("no password was given".into()));
    }
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

#[cfg(not(unix))]
fn read_tty(_prompt: &str) -> Result<String, PasswordError> {
    Err(PasswordError::Refused(
        "a password prompt needs a unix tty here; use --password-stdin".into(),
    ))
}
