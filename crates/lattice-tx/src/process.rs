//! The identity of the process a database belongs to (SPEC-03 §8, DEC-50).
//!
//! A database belongs to the process that opened it. A forked child holds a
//! copy of the kernel — and of the lock's descriptor — but is not that
//! process: the kernel compares this identity before it touches anything.
//! The pid alone tells a child from its parent; the start time says whether
//! a pid is the same process *instance* (pids come round).

use std::fs::File;
use std::io::Read;

/// One running process: its pid, and when it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Clock ticks since boot at the process's start (Linux,
    /// `/proc/self/stat`, field 22).
    pub started: u64,
}

impl Process {
    /// This process. Read without the heap: a forked child calls here before
    /// it is refused, and must not wait for a lock another thread held.
    pub fn current() -> Result<Self, String> {
        Ok(Self {
            pid: std::process::id(),
            started: started_ticks()?,
        })
    }
}

/// Field 22 of `/proc/self/stat`. The command name (field 2) sits in
/// parentheses and may hold spaces, so the fields are counted after the
/// last `)`.
fn started_ticks() -> Result<u64, String> {
    let mut file = File::open("/proc/self/stat").map_err(|e| format!("/proc/self/stat: {e}"))?;
    let mut buf = [0u8; 512];
    let mut len = 0;
    loop {
        let n = file
            .read(&mut buf[len..])
            .map_err(|e| format!("/proc/self/stat: {e}"))?;
        if n == 0 {
            break;
        }
        len += n;
        if len == buf.len() {
            break;
        }
    }
    let text =
        std::str::from_utf8(&buf[..len]).map_err(|_| "/proc/self/stat is not UTF-8".to_string())?;
    let after = text
        .rfind(')')
        .filter(|at| at + 1 < text.len())
        .ok_or_else(|| "/proc/self/stat has no command name".to_string())?
        + 1;
    let field = text[after..]
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| "/proc/self/stat has no start time".to_string())?;
    field
        .parse::<u64>()
        .map_err(|_| "/proc/self/stat: the start time is not a number".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start time is field 22, counted after the command name: the
    /// field before it is the process's state, one letter.
    #[test]
    fn the_start_time_is_the_twenty_second_field() {
        let stat = std::fs::read_to_string("/proc/self/stat").expect("/proc/self/stat");
        let after = stat.rfind(')').expect("the command name") + 1;
        let fields: Vec<&str> = stat[after..].split_whitespace().collect();
        assert!(
            ["R", "S", "D", "Z", "T", "t", "X", "x", "W", "P", "I"].contains(&fields[0]),
            "the field after the command name is the state: {}",
            fields[0]
        );
        let me = Process::current().expect("this process");
        assert_eq!(me.pid, std::process::id());
        assert_eq!(me.started, fields[19].parse::<u64>().expect("field 22"));
        assert_ne!(me.started, fields[18].parse::<u64>().expect("field 21"));
    }
}
