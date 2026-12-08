//! Test evidence: what a test launched, and what the product logged while
//! it ran — saved as a pair that can be matched one-to-one (owner request
//! 2026-12-08; TASKS.md T-509; ARCHITECTURE §12.1 for the log lines).
//!
//! A test that launches a product binary runs it through this module. When
//! `LATTICEDB_EVIDENCE_DIR` is unset — every ordinary `cargo test` run —
//! nothing is written and nothing changes: the command runs as the test
//! built it. When a report run sets it, every launch is recorded under
//! `<dir>/<test name>/`:
//!
//! - `test.jsonl` — the test's side, one line per launch: the case (the
//!   test's name — libtest names a test's thread after it), a step number,
//!   the argv, the UTC start and end, the exit status, the child's pid, the
//!   sizes, and the names of the two files below;
//! - `app/<step>.stderr.log` — the application's own log, exactly as the
//!   product wrote it (its log destination is stderr, ARCHITECTURE §12.1);
//! - `app/<step>.stdout` — the product's answers, as the test read them.
//!
//! **The pair is one launch to one log**, by construction: one process, one
//! stderr pipe, one file. Three attributes show the relation without taking
//! the construction on trust: the time window (every log line carries an
//! RFC 3339 UTC timestamp, and all of them fall between the recorded start
//! and end), the event sequence against the argv (a command that opens a
//! database begins with `kernel.opened`; one that checkpoints logs
//! `kernel.checkpoint` with its reason), and the ids the product answers
//! with against the ids it logs (`database_id`, `generation`, `last_lsn`).
//! `tools/test-evidence/run.py` checks all three and writes `pair.json`.
//!
//! The product's text log format carries ANSI colour; a report run sets
//! `NO_COLOR=1` on the child so the saved log is plain.
//!
//! Evidence never fails a test: a record that cannot be written is reported
//! on the test's stderr and the launch's result is returned as it was.

use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

/// Where a report run keeps this test binary's evidence; unset = record nothing.
pub const DIR: &str = "LATTICEDB_EVIDENCE_DIR";

fn enabled() -> Option<PathBuf> {
    std::env::var_os(DIR)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The test the current thread is running — libtest names a test's thread
/// after the test.
pub fn case() -> String {
    thread::current()
        .name()
        .unwrap_or("unnamed-thread")
        .to_string()
}

/// Is a report run asking this test binary for evidence?
pub fn recording() -> bool {
    enabled().is_some()
}

/// Each case's next step number.
fn steps() -> &'static Mutex<HashMap<String, u32>> {
    static STEPS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    STEPS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Where a product's log came from, for the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The recorder read the child's stderr pipe itself: the whole log.
    Pipe,
    /// The test drained the pipes and handed the log over.
    Test,
    /// Nobody captured it: the child's stderr went elsewhere.
    None,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Pipe => "pipe",
            Self::Test => "test",
            Self::None => "none",
        }
    }

    fn complete(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// A launch begun and not yet recorded.
struct Pending {
    case: String,
    dir: PathBuf,
    step: u32,
    argv: Vec<String>,
    start: SystemTime,
    pid: Option<u32>,
}

impl Pending {
    fn app_log(&self) -> String {
        format!("app/{:04}.stderr.log", self.step)
    }

    fn app_stdout(&self) -> String {
        format!("app/{:04}.stdout", self.step)
    }
}

fn report(what: &str, found: std::io::Result<()>) {
    if let Err(e) = found {
        eprintln!("evidence: {what}: {e}");
    }
}

/// Take the next step of this case and make the child's log plain. `None`
/// when nothing is being recorded.
fn begin<S: AsRef<OsStr>>(argv: &[S], command: &mut Command) -> Option<Pending> {
    let root = enabled()?;
    let case = case();
    let step = {
        let mut table = steps().lock().ok()?;
        let next = table.entry(case.clone()).or_insert(0);
        *next += 1;
        *next
    };
    // A product log line that arrives in colour is not the line the product
    // wrote; a report run reads plain text.
    command.env("NO_COLOR", "1");
    let dir = root.join(safe(&case));
    // A directory that cannot be made is reported where it is written.
    report(
        "cannot create the case directory",
        fs::create_dir_all(dir.join("app")),
    );
    Some(Pending {
        case,
        dir,
        step,
        argv: argv
            .iter()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned())
            .collect(),
        start: SystemTime::now(),
        pid: None,
    })
}

/// A test name is a path of identifiers; anything else is made safe for a
/// file name.
fn safe(case: &str) -> String {
    if case
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
    {
        case.to_string()
    } else {
        case.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == ':' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }
}

/// (seconds, nanoseconds) since the Unix epoch.
fn unix(time: SystemTime) -> (u64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => (since.as_secs(), since.subsec_nanos()),
        Err(before) => {
            eprintln!("evidence: the clock is before the Unix epoch ({before})");
            (0, 0)
        }
    }
}

fn unix_ns(time: SystemTime) -> u128 {
    let (secs, nanos) = unix(time);
    u128::from(secs) * 1_000_000_000 + u128::from(nanos)
}

/// RFC 3339, UTC, nanoseconds.
fn rfc3339(time: SystemTime) -> String {
    let (secs, nanos) = unix(time);
    let (year, month, day) = civil(secs / 86_400);
    let clock = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{nanos:09}Z",
        clock / 3_600,
        clock / 60 % 60,
        clock % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) — Howard Hinnant's calendar.
fn civil(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    // `mp` is 0..=11 and `doy` a day of its year: both fit, by construction.
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn lines_of(bytes: &[u8]) -> usize {
    bytes.iter().filter(|b| **b == b'\n').count()
}

/// Write the record of one launch.
fn end(
    pending: Pending,
    status: Option<&ExitStatus>,
    stdout: &[u8],
    stderr: &[u8],
    source: Source,
) {
    let finished = SystemTime::now();
    let app_log = pending.dir.join(pending.app_log());
    let app_stdout = pending.dir.join(pending.app_stdout());
    report(
        "cannot write the application log",
        fs::write(&app_log, stderr).and_then(|()| fs::write(&app_stdout, stdout)),
    );
    let line = json!({
        "case": pending.case,
        "step": pending.step,
        "argv": pending.argv,
        "start": rfc3339(pending.start),
        "end": rfc3339(finished),
        "start_unix_ns": unix_ns(pending.start),
        "end_unix_ns": unix_ns(finished),
        "exit": status.and_then(ExitStatus::code),
        "signal": signal_of(status),
        "pid": pending.pid,
        "stdout_bytes": stdout.len(),
        "stdout": pending.app_stdout(),
        "stderr_bytes": stderr.len(),
        "app_log": pending.app_log(),
        "app_log_lines": lines_of(stderr),
        "app_log_source": source.name(),
        "app_log_complete": source.complete(),
    });
    let record = OpenOptions::new()
        .create(true)
        .append(true)
        .open(pending.dir.join("test.jsonl"))
        .and_then(|mut file| writeln!(file, "{line}"));
    report("cannot append the test record", record);
}

#[cfg(unix)]
fn signal_of(status: Option<&ExitStatus>) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.and_then(ExitStatus::signal)
}

#[cfg(not(unix))]
fn signal_of(_status: Option<&ExitStatus>) -> Option<i32> {
    None
}

fn command<S: AsRef<OsStr>>(argv: &[S]) -> Command {
    let program = argv.first().map_or_else(
        || std::ffi::OsString::from("missing-program"),
        |a| a.as_ref().to_os_string(),
    );
    let mut command = Command::new(program);
    command.args(argv.iter().skip(1));
    command
}

/// Run a product binary to completion — `argv[0]` is the program — and
/// record it: `run` gets the command prepared and executes it.
pub fn output<S: AsRef<OsStr>, F>(argv: &[S], run: F) -> io::Result<Output>
where
    F: FnOnce(&mut Command) -> io::Result<Output>,
{
    let mut prepared = command(argv);
    let Some(pending) = begin(argv, &mut prepared) else {
        return run(&mut prepared);
    };
    let output = run(&mut prepared)?;
    end(
        pending,
        Some(&output.status),
        &output.stdout,
        &output.stderr,
        Source::Pipe,
    );
    Ok(output)
}

/// A product binary started by the test and recorded when it ends. It is
/// the `Child` (every method), plus the record: `wait_with_output` when the
/// test piped nothing itself, `settle` when the test drained the pipes.
pub struct Spawned {
    child: Option<Child>,
    pending: Option<Pending>,
}

impl Spawned {
    /// Wait for the end and take the output: the application's log is the
    /// child's stderr, whole.
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        let child = self.child.take();
        let pending = self.pending.take();
        let Some(child) = child else {
            return Err(io::Error::other("evidence: the process was already taken"));
        };
        let output = child.wait_with_output()?;
        if let Some(pending) = pending {
            end(
                pending,
                Some(&output.status),
                &output.stdout,
                &output.stderr,
                Source::Pipe,
            );
        }
        Ok(output)
    }

    /// Wait for the end. Nothing of the child's output was piped here: the
    /// application's log is recorded as not captured.
    pub fn wait(mut self) -> io::Result<ExitStatus> {
        let child = self.child.take();
        let pending = self.pending.take();
        let Some(mut child) = child else {
            return Err(io::Error::other("evidence: the process was already taken"));
        };
        let status = child.wait()?;
        if let Some(pending) = pending {
            end(pending, Some(&status), &[], &[], Source::None);
        }
        Ok(status)
    }

    /// The test drained the pipes itself and knows how the process ended
    /// (`status`, or `None` if it is still running): record that. The
    /// application's log is `drained`.
    pub fn settle(mut self, status: Option<ExitStatus>, drained: &[u8]) {
        let child = self.child.take();
        let pending = self.pending.take();
        let status = status.or_else(|| {
            child.and_then(|mut child| {
                child
                    .try_wait()
                    .map_err(|e| eprintln!("evidence: cannot ask the process: {e}"))
                    .ok()
                    .flatten()
            })
        });
        if let Some(pending) = pending {
            end(pending, status.as_ref(), &[], drained, Source::Test);
        }
    }
}

impl Deref for Spawned {
    type Target = Child;

    fn deref(&self) -> &Child {
        self.child.as_ref().unwrap_or_else(|| {
            // A `Spawned` always holds its child until one of `wait*` or
            // `settle` consumed it — and those take it by value.
            unreachable!("an evidence record without a process")
        })
    }
}

impl DerefMut for Spawned {
    fn deref_mut(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .unwrap_or_else(|| unreachable!("an evidence record without a process"))
    }
}

impl Drop for Spawned {
    /// A process the test never settled (it was killed and forgotten, or
    /// the test failed first): recorded as far as it can be known.
    fn drop(&mut self) {
        let (Some(child), Some(pending)) = (self.child.as_mut(), self.pending.take()) else {
            return;
        };
        let status = child
            .try_wait()
            .map_err(|e| eprintln!("evidence: cannot ask the process: {e}"))
            .ok()
            .flatten();
        end(pending, status.as_ref(), &[], &[], Source::None);
    }
}

/// Start a product binary — `argv[0]` is the program — and record it when
/// it ends; `run` gets the command prepared and spawns it.
pub fn start<S: AsRef<OsStr>, F>(argv: &[S], run: F) -> io::Result<Spawned>
where
    F: FnOnce(&mut Command) -> io::Result<Child>,
{
    let mut prepared = command(argv);
    let pending = begin(argv, &mut prepared);
    let child = run(&mut prepared)?;
    let pid = child.id();
    Ok(Spawned {
        child: Some(child),
        pending: pending.map(|mut pending| {
            pending.pid = Some(pid);
            pending
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::Stdio;

    /// The record is written by the test binary itself, launched as a
    /// product would be — the environment is the launch's, never the
    /// process's (a test must not move `DIR` under the other tests).
    const CHILD: &str = "LATTICEDB_EVIDENCE_SELF_TEST";
    /// The child that runs WITHOUT a directory.
    const PLAIN: &str = "LATTICEDB_EVIDENCE_SELF_TEST_PLAIN";
    /// Set on every launch of this test binary as a product. The test binary
    /// is the "product" here: a launch that lost its `--list` would run these
    /// tests again, and again — in product mode every test returns at once,
    /// so that run ends instead of multiplying (a depth counter did not
    /// suffice: the plain child's launch was not counted).
    const PRODUCT: &str = "LATTICEDB_EVIDENCE_SELF_TEST_PRODUCT";

    fn product() -> bool {
        std::env::var_os(PRODUCT).is_some()
    }
    const CASE: &str = "evidence::tests::a_launch_is_recorded_as_a_pair";

    #[test]
    fn the_calendar_is_the_gregorian_one() {
        if product() {
            return;
        }
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19), (1970, 1, 20));
        assert_eq!(civil(11_016), (2000, 2, 29), "a leap day");
        assert_eq!(civil(20_795), (2026, 12, 8));
    }

    #[test]
    fn the_clock_is_rfc3339_in_utc() {
        if product() {
            return;
        }
        // 2026-12-08T09:30:05Z is 1_796_722_205 seconds after the epoch.
        let time = UNIX_EPOCH + std::time::Duration::new(1_796_722_205, 123_456_789);
        assert_eq!(rfc3339(time), "2026-12-08T09:30:05.123456789Z");
        assert_eq!(unix_ns(time), 1_796_722_205_123_456_789);
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00.000000000Z");
    }

    /// Not recording: the launch is the test's own, byte for byte, and
    /// nothing is written anywhere. The child runs without the directory —
    /// even when a report run gave this process one.
    #[test]
    fn without_a_directory_nothing_is_recorded() {
        if product() {
            return;
        }
        if std::env::var_os(PLAIN).is_none() {
            let exe = std::env::current_exe().expect("the test binary");
            let child = Command::new(&exe)
                .args([
                    "--exact",
                    "evidence::tests::without_a_directory_nothing_is_recorded",
                    "--nocapture",
                ])
                .env_remove(DIR)
                .env(PLAIN, "1")
                .output()
                .expect("the plain child runs");
            assert!(
                child.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        }
        assert!(
            std::env::var_os(DIR).is_none(),
            "an ordinary run sets no directory"
        );
        let exe = std::env::current_exe().expect("the test binary");
        let exe_str = exe.to_str().expect("utf8");
        let output = output(&[exe_str, "--list"], |command| {
            // The command is the test's own: nothing was added to it.
            assert_eq!(color_of(command), None, "no NO_COLOR when not recording");
            command.env(PRODUCT, "1").stdin(Stdio::null()).output()
        })
        .expect("it runs");
        assert!(output.status.success());
        let list = String::from_utf8_lossy(&output.stdout);
        assert!(
            list.contains("without_a_directory_nothing_is_recorded"),
            "{list}"
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!recording());
    }

    /// The child half of the pair test: four launches, four ways.
    #[test]
    fn a_launch_is_recorded_as_a_pair() {
        if std::env::var_os(CHILD).is_none() {
            parent();
            return;
        }
        assert!(recording());
        if product() {
            return;
        }
        let exe = std::env::current_exe().expect("the test binary");
        let exe_str = exe.to_str().expect("utf8");
        // 1. `output`: the pipes were the recorder's.
        let first = output(&[exe_str, "--list", "--format", "terse"], |command| {
            // A report run asks the product for plain logs.
            assert_eq!(
                color_of(command),
                Some("1".to_string()),
                "NO_COLOR=1 on the child when recording"
            );
            command.env(PRODUCT, "1").stdin(Stdio::null()).output()
        })
        .expect("it runs");
        assert!(first.status.success());
        // 2. `start` then `wait_with_output`: the pid was known, the pipes
        //    the recorder's.
        let child = start(&[exe_str, "--list"], |command| {
            command
                .env(PRODUCT, "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("it starts");
        assert!(child.id() > 0);
        let second = child.wait_with_output().expect("it ends");
        assert!(second.status.success());
        // 3. `start`, the test drains the pipes and hands the log over.
        let mut child = start(&[exe_str, "--list"], |command| {
            command
                .env(PRODUCT, "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("it starts");
        let mut drained = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            stdout.read_to_end(&mut drained).expect("the stdout");
        }
        if let Some(mut stderr) = child.stderr.take() {
            stderr.read_to_end(&mut drained).expect("the stderr");
        }
        let status = loop {
            if let Some(status) = child.try_wait().expect("the child") {
                break status;
            }
        };
        child.settle(Some(status), &drained);
        // 4. `start` then `wait`: nothing was piped, so nothing is captured —
        //    and the record says so.
        let child = start(&[exe_str, "--list"], |command| {
            command.env(PRODUCT, "1").spawn()
        })
        .expect("it starts");
        assert!(child.wait().expect("it ends").success());
    }

    /// `NO_COLOR` as the command would hand it to the child.
    fn color_of(command: &Command) -> Option<String> {
        command
            .get_envs()
            .find(|(key, _)| key.to_str() == Some("NO_COLOR"))
            .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    /// The parent half: launch the child test as a product, then read what
    /// it recorded — and check the window the parent measured itself.
    fn parent() {
        let dir = std::env::temp_dir().join(format!("latticedb-evidence-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let exe = std::env::current_exe().expect("the test binary");
        let before = SystemTime::now();
        let output = Command::new(&exe)
            .args(["--exact", CASE, "--nocapture"])
            .env(CHILD, "1")
            .env(DIR, &dir)
            .output()
            .expect("the child test runs");
        let after = SystemTime::now();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let case = dir.join(CASE);
        let text = fs::read_to_string(case.join("test.jsonl")).expect("the test record");
        let records: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect();
        assert_eq!(records.len(), 4, "four launches, four lines: {text}");
        for (at, record) in records.iter().enumerate() {
            assert_eq!(record["step"], at + 1);
            assert_eq!(record["case"], CASE);
            assert_eq!(record["argv"][0], exe.to_str().expect("utf8"));
            assert_eq!(record["exit"], 0);
            assert!(record["signal"].is_null());
            assert_eq!(record["app_log"], format!("app/{:04}.stderr.log", at + 1));
            assert_eq!(record["stdout"], format!("app/{:04}.stdout", at + 1));
            // The time window: the record's start and end lie inside the
            // window the parent measured around the whole child.
            let start = u128::from(record["start_unix_ns"].as_u64().expect("start"));
            let end = u128::from(record["end_unix_ns"].as_u64().expect("end"));
            assert!(
                unix_ns(before) <= start && start <= end && end <= unix_ns(after),
                "{record}"
            );
            let time =
                UNIX_EPOCH + std::time::Duration::from_nanos(u64::try_from(start).expect("a time"));
            assert_eq!(record["start"], rfc3339(time));
            // The application's side: each file is as long as the record says.
            let log = fs::read(case.join(record["app_log"].as_str().expect("path")))
                .expect("the application log");
            assert_eq!(
                log.len() as u64,
                record["stderr_bytes"].as_u64().expect("bytes")
            );
            // Counted here, on its own — not with the function under test.
            assert_eq!(
                record["app_log_lines"].as_u64().expect("lines"),
                log.iter().filter(|b| **b == b'\n').count() as u64
            );
            let answers =
                fs::read(case.join(record["stdout"].as_str().expect("path"))).expect("the answers");
            assert_eq!(
                answers.len() as u64,
                record["stdout_bytes"].as_u64().expect("bytes")
            );
            // A launch whose stdout the recorder captured keeps the product's
            // answer beside its log; `settle` kept none (the test had it).
            if record["stdout_bytes"].as_u64().expect("bytes") > 0 {
                assert!(
                    String::from_utf8_lossy(&answers).contains("a_launch_is_recorded_as_a_pair"),
                    "the product's answer is saved beside its log"
                );
            }
        }
        // 1. `output`: no pid to give.
        assert_eq!(records[0]["app_log_source"], "pipe");
        assert_eq!(records[0]["app_log_complete"], true);
        assert!(records[0]["pid"].is_null());
        assert_eq!(records[0]["stderr_bytes"], 0, "this product logs nothing");
        // 2. `start` + `wait_with_output`: the pid was known.
        assert_eq!(records[1]["app_log_source"], "pipe");
        assert!(records[1]["pid"].as_u64().expect("a pid") > 0);
        assert!(records[1]["stdout_bytes"].as_u64().expect("bytes") > 0);
        // 3. `settle`: the test kept nothing of the pipes and handed the
        //    drained stdout over as the log — the same bytes the pipes gave.
        assert_eq!(records[2]["app_log_source"], "test");
        assert_eq!(records[2]["stdout_bytes"], 0);
        assert_eq!(
            records[2]["stderr_bytes"], records[1]["stdout_bytes"],
            "what the test drained and handed over is what the pipes carried"
        );
        assert_eq!(
            fs::read(case.join("app/0003.stderr.log")).expect("the handed-over log"),
            fs::read(case.join("app/0002.stdout")).expect("the piped answers")
        );
        // 4. `start` + `wait`: nothing was piped — recorded as not captured.
        assert_eq!(records[3]["app_log_source"], "none");
        assert_eq!(records[3]["app_log_complete"], false);
        assert_eq!(records[3]["stderr_bytes"], 0);
        assert!(records[3]["pid"].as_u64().expect("a pid") > 0);
        assert_eq!(
            fs::read_dir(&case).expect("the case").count(),
            2,
            "the record and the app directory"
        );
        assert_eq!(
            fs::read_dir(case.join("app")).expect("app").count(),
            8,
            "two files for each of the four launches"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
