//! A test's scratch directory (TASKS.md T-525; BACKLOG ED-87).
//!
//! Every test that needs a directory under the temp directory takes it
//! here. What was wrong with the copies this replaces: the name was
//! `<prefix>-<pid>-<seq>`, and pids come round — a run met a stale
//! directory of a dead run and removed it (40 379 stale directories were
//! under `/tmp` one morning); and a removal's error was ignored, so a
//! directory that could not be removed stayed without a word.
//!
//! - **The name is never met.** A name that exists is passed over, never
//!   removed: what a failed run left stays for whoever inspects it.
//! - **Removed when the test passes, kept when it fails.** The directory
//!   goes when the last [`Scratch`] of a test that returned normally is
//!   dropped; a test that is unwinding keeps its directory.
//! - **A removal that fails fails the test and names what held it**: a
//!   child of this process still holding the directory — a test that did
//!   not wait for what it launched; this process itself — a `Scratch`
//!   dropped while a kernel or a Host made from it is still alive, which
//!   would otherwise run on to deleted files; or the error, with what
//!   remains.
//!
//! A `Scratch` is a path: it dereferences to [`Path`], and its clones share
//! one directory.
//!
//! **The order that bites.** A `let`'s bindings drop in reverse order and a
//! tuple's fields in order, so what a scratch made — a kernel, a Host — is
//! bound AFTER the scratch in one `let` (`let (dir, kernel) = …`), never
//! before it, and never read off a whole tuple held as a temporary. The
//! release refuses a directory this process still holds open, so the wrong
//! order fails the test by name instead of leaving it to run on to deleted
//! files. What outlives the test by design — a log the process-wide
//! writer holds — is handed over with [`outlives`].

use std::fmt;
use std::hash::BuildHasher;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// This run's part of a name: random from the operating system, once a
/// process. `<pid>-<seq>` alone — the copies' name — repeats when a pid
/// comes round; with this a dead run's name is never this run's. Thirty-two
/// bits, eight characters, and no pid: a scratch's name is a socket's path
/// in some tests, and a Unix socket's path must be shorter than 108 bytes —
/// the guarantee that a name is never met is the claim's own pass-over.
fn run_id() -> u64 {
    static RUN: OnceLock<u64> = OnceLock::new();
    *RUN.get_or_init(|| std::collections::hash_map::RandomState::new().hash_one(0usize))
}

/// How many names one claim may pass over before it gives up.
const ATTEMPTS: u32 = 10_000;

/// A test's scratch directory: a path that removes itself when the test
/// that owns it passes.
pub struct Scratch(Arc<Held>);

struct Held {
    dir: PathBuf,
    /// What goes with it.
    also: Mutex<Vec<PathBuf>>,
    /// The process that claimed the directory. A forked child holds a copy
    /// of every guard its parent had: that copy removes nothing.
    owner: u32,
}

impl Scratch {
    /// A scratch directory that does not exist yet — for what makes it
    /// itself (a kernel refuses anything but an absent or an empty one).
    pub fn new(label: &str) -> Self {
        claim(
            &std::env::temp_dir(),
            label,
            || SEQ.fetch_add(1, Ordering::Relaxed),
            false,
        )
    }

    /// A scratch directory, made.
    pub fn made(label: &str) -> Self {
        claim(
            &std::env::temp_dir(),
            label,
            || SEQ.fetch_add(1, Ordering::Relaxed),
            true,
        )
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0.dir
    }

    /// A directory beside this one that goes with it — a Host's run
    /// directory, which is never inside its data (SPEC-02 §12.49). It is
    /// released with the scratch, and kept with it when the test fails.
    pub fn also_removes(&self, path: impl Into<PathBuf>) {
        self.0
            .also
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(path.into());
    }
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0.dir
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0.dir
    }
}

impl Clone for Scratch {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl fmt::Debug for Scratch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.dir.fmt(f)
    }
}

impl PartialEq for Scratch {
    fn eq(&self, other: &Self) -> bool {
        self.0.dir == other.0.dir
    }
}

impl Eq for Scratch {}

impl Drop for Held {
    fn drop(&mut self) {
        // A failing test keeps its directory: what it left is there to
        // inspect. Nothing is removed on the way out of a panic, so
        // nothing here can turn the unwinding into an abort.
        if std::thread::panicking() {
            return;
        }
        if std::process::id() != self.owner {
            return;
        }
        if let Err(what) = release(&self.dir) {
            panic!("{what}");
        }
        let also = std::mem::take(
            &mut *self
                .also
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for path in &also {
            if let Err(what) = release(path) {
                panic!("{what}");
            }
        }
    }
}

/// Claim a scratch directory under `base`: `latticedb-<label>-<seq>-<run>`,
/// the first name `next_seq` hands out that does not exist — should a stale
/// one ever be there, it is passed over, never met, never removed. `create`
/// makes it; otherwise nothing touches it.
fn claim(base: &Path, label: &str, mut next_seq: impl FnMut() -> u64, create: bool) -> Scratch {
    // A label is one path component: a separator would nest, and a name
    // is what tells one scratch from another.
    assert!(
        !label.is_empty() && !label.contains('/'),
        "a scratch label is one name, not `{label}`"
    );
    for _ in 0..ATTEMPTS {
        let seq = next_seq();
        let dir = base.join(format!("latticedb-{label}-{seq}-{:08x}", run_id()));
        if dir.exists() {
            continue;
        }
        let made = if create {
            std::fs::create_dir_all(&dir)
        } else {
            Ok(())
        };
        match made {
            Ok(()) => {
                return Scratch(Arc::new(Held {
                    dir,
                    also: Mutex::new(Vec::new()),
                    owner: std::process::id(),
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
    panic!("no free name for `{label}` under {}", base.display());
}

/// The directories handed over: who to, is who may sweep them.
static HANDED_OVER: Mutex<Vec<(u32, PathBuf)>> = Mutex::new(Vec::new());
static REGISTERED: Once = Once::new();

/// Hand a directory over to what outlives the test: the process-wide log
/// writer, which holds its file until the process ends. The last `Scratch`
/// of it is taken here — the directory is removed when the process ends,
/// and never by a forked child.
pub fn outlives(scratch: Scratch) {
    REGISTERED.call_once(|| {
        // SAFETY: `at_exit` touches only this module's statics.
        let refused = unsafe { libc::atexit(at_exit) };
        assert!(
            refused == 0,
            "the process-end handler is not registered: {refused}"
        );
    });
    let Scratch(held) = scratch;
    HANDED_OVER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push((held.owner, held.dir.clone()));
    // Not dropped: nothing releases it before the process ends.
    std::mem::forget(held);
}

/// Remove what was handed over, by the process that handed it over.
pub fn sweep() {
    let mine = std::process::id();
    let kept = std::mem::take(
        &mut *HANDED_OVER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    for (owner, dir) in kept {
        // A forked child that ends by `exit` runs this too: it is not the
        // owner's to remove.
        if owner == mine {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

extern "C" fn at_exit() {
    sweep();
}

/// Remove a scratch directory a passing test leaves — or say what holds
/// it: a child of this process that still has it open, or the error and
/// what remains.
pub fn release(dir: &Path) -> Result<(), String> {
    match holder(dir) {
        Err(e) => {
            return Err(format!(
                "{}: not removed — who holds it could not be read: {e}",
                dir.display()
            ));
        }
        Ok(Some(who)) => {
            return Err(format!(
                "{}: kept — {who} still holds it: the test did not wait for what it launched",
                dir.display()
            ));
        }
        Ok(None) => {}
    }
    let listed = descriptors(Path::new("/proc/self")).map_err(|e| {
        format!(
            "{}: not removed — this process's descriptors could not be listed: {e}",
            dir.display()
        )
    })?;
    let mut open: Vec<std::ffi::OsString> = Vec::new();
    for descriptor in listed {
        if let Ok(target) = std::fs::read_link(&descriptor)
            && target.starts_with(dir)
        {
            open.push(target.into_os_string());
        }
    }
    if !open.is_empty() {
        open.sort();
        open.truncate(4);
        let named: Vec<String> = open
            .iter()
            .map(|target| target.to_string_lossy().into_owned())
            .collect();
        return Err(format!(
            "{}: kept — this process itself still holds {} under it: {} — the `Scratch` was dropped while what it made is alive: return it with what it made, or drop that first",
            dir.display(),
            if named.len() == 1 {
                "a descriptor"
            } else {
                "descriptors"
            },
            named.join(", ")
        ));
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "{}: not removed — {e}; what remains: {}",
            dir.display(),
            remaining(dir)
        )),
    }
}

/// A child of this process — not a zombie, which holds nothing — whose
/// working directory or an open descriptor is under `dir`.
fn holder(dir: &Path) -> io::Result<Option<String>> {
    let me = std::process::id();
    for entry in std::fs::read_dir("/proc")? {
        let entry = match entry {
            Ok(entry) => entry,
            // A process that ended while `/proc` was being read.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Some(comm) = child_name(pid, me) else {
            continue;
        };
        let process = entry.path();
        let under =
            |link: &Path| std::fs::read_link(link).is_ok_and(|target| target.starts_with(dir));
        if under(&process.join("cwd")) {
            return Ok(Some(format!(
                "process {pid} (`{comm}`), its working directory"
            )));
        }
        for descriptor in descriptors(&process)? {
            if under(&descriptor) {
                return Ok(Some(format!(
                    "process {pid} (`{comm}`), an open descriptor"
                )));
            }
        }
    }
    Ok(None)
}

/// How long a listing refused because the process is mid-`exec` is
/// retried before it is taken for a refusal.
const EXEC_WINDOW: Duration = Duration::from_millis(50);

/// The descriptors of process `pid` under `/proc`: empty when it is gone.
/// For the duration of an `execve` the kernel marks a process non-dumpable
/// and even its parent cannot list these — a window of microseconds,
/// waited out here; a refusal that stays is the error.
fn descriptors(process: &Path) -> io::Result<Vec<PathBuf>> {
    let by = std::time::Instant::now() + EXEC_WINDOW;
    loop {
        match std::fs::read_dir(process.join("fd")) {
            Ok(open) => {
                let mut paths = Vec::new();
                for descriptor in open {
                    match descriptor {
                        Ok(descriptor) => paths.push(descriptor.path()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    }
                }
                return Ok(paths);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if std::time::Instant::now() >= by {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
}

/// `ESRCH` on Linux: a process that ended while `/proc` was being read
/// answers it where a path that was never there answers `NotFound`.
const NO_SUCH_PROCESS: i32 = 3;

/// Whether an error says the process is gone — either way the kernel says
/// it.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(NO_SUCH_PROCESS)
}

/// The name of process `pid` when it is a live child of `parent` — `None`
/// when it is no process, another's, or a zombie (which holds nothing).
/// An error other than a vanished process is propagated.
fn child_name(pid: u32, parent: u32) -> Option<String> {
    let read = std::fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat"));
    let stat = match read {
        Ok(stat) => stat,
        Err(e) if gone(&e) => return None,
        Err(e) => panic!("/proc/{pid}/stat: {e}"),
    };
    // `comm` sits in parentheses and may hold spaces: the fields counted
    // from 3 follow its closing one — 3 the state, 4 the parent.
    let after = stat.split_once('(')?.1;
    let (comm, after) = after.rsplit_once(')')?;
    let mut fields = after.split_whitespace();
    let state = fields.next();
    let ppid = fields.next().and_then(|ppid| ppid.parse::<u32>().ok());
    if ppid != Some(parent) || state == Some("Z") {
        return None;
    }
    Some(comm.to_string())
}

/// The names directly under `dir`, for a message.
fn remaining(dir: &Path) -> String {
    let names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .take(8)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(e) => return format!("(not listed: {e})"),
    };
    if names.is_empty() {
        "(nothing directly under it)".into()
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A label is one name: a separator, or nothing at all, is refused.
    #[test]
    fn a_label_is_one_name() {
        let base = Scratch::made("scratch-label");
        for bad in ["", "a/b"] {
            let refused = std::panic::catch_unwind(|| claim(&base, bad, || 0, false));
            assert!(refused.is_err(), "the label `{bad}` is refused");
        }
    }

    /// A name is never met. Should a stale directory ever sit under a name
    /// this run would take — a dead run's, with this run's own id put on
    /// it to make the case — it is passed over and left as it was, and the
    /// claim lands on a name of its own.
    #[test]
    fn a_name_is_never_met() {
        let base = Scratch::made("scratch-round");
        let run = format!("{:08x}", run_id());
        for seq in [7, 8] {
            let stale = base.join(format!("latticedb-round-{seq}-{run}"));
            std::fs::create_dir_all(&stale).expect("a dead run's directory");
            std::fs::write(stale.join("what-it-left"), b"to inspect").expect("a file");
        }
        let names = |from: u64| {
            let mut seq = from;
            move || {
                let next = seq;
                seq += 1;
                next
            }
        };

        let first = claim(&base, "round", names(7), false);
        assert_eq!(first.path(), base.join(format!("latticedb-round-9-{run}")));
        drop(first);
        for seq in [7, 8] {
            assert_eq!(
                std::fs::read_to_string(
                    base.join(format!("latticedb-round-{seq}-{run}"))
                        .join("what-it-left")
                )
                .expect("kept"),
                "to inspect",
                "a stale directory is passed over, never removed"
            );
        }

        // Made, too: an existing one is never written into.
        let made = claim(&base, "round", names(7), true);
        assert_eq!(made.path(), base.join(format!("latticedb-round-9-{run}")));
        assert!(made.is_dir());
    }
}
