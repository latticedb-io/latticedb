//! ARCHITECTURE §12.1 — the process subscriber: one per process, JSON lines,
//! every channel under the global level except `security`, live level changes.

use latticedb::logging::{
    LogDest, LogFormat, LoggingConfig, LoggingError, Rotation, flush, init, set_level,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn test_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-log-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The non-blocking writer flushes shortly after each event: wait for the
/// expected number of lines instead of sleeping a fixed time.
fn wait_for_lines(path: &std::path::Path, want: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.lines().count() >= want || Instant::now() > deadline {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn one_subscriber_json_lines_security_floor_and_live_level() {
    let dir = test_dir();
    let config = LoggingConfig {
        level: tracing::Level::INFO,
        format: LogFormat::Json,
        dest: LogDest::File {
            directory: dir.clone(),
            file_name: "latticedb.log".into(),
            rotation: Rotation::Never,
        },
    };
    init(&config).expect("the one init");
    assert_eq!(init(&config), Err(LoggingError::AlreadyInitialized));

    tracing::info!(target: "latticedb::kernel", event = "kernel.test", answer = 42);
    tracing::debug!(target: "latticedb::kernel", event = "kernel.debug_hidden");
    tracing::warn!(target: "latticedb::storage", event = "storage.test");
    tracing::info!(target: "other_crate", event = "other.untargeted");

    // Raise the global level to ERROR: kernel goes quiet, security stays audible.
    set_level(tracing::Level::ERROR).expect("live level");
    tracing::warn!(target: "latticedb::kernel", event = "kernel.hidden_at_error");
    tracing::info!(target: "latticedb::security", event = "security.still_captured");

    // Lower it to DEBUG: debug lines appear.
    set_level(tracing::Level::DEBUG).expect("live level");
    tracing::debug!(target: "latticedb::kernel", event = "kernel.debug_shown");

    // Four events pass the filter; `wait_for_lines` gives the writer time.
    let text = wait_for_lines(&dir.join("latticedb.log"), 4);
    let events: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            let start = l.find("\"event\":\"")? + "\"event\":\"".len();
            Some(&l[start..l[start..].find('"')? + start])
        })
        .collect();
    assert_eq!(
        events,
        vec![
            "kernel.test",
            "storage.test",
            "security.still_captured",
            "kernel.debug_shown",
        ],
        "{text}"
    );

    // T-521: what the process wrote is on disk once `flush` returns — the
    // file writer is non-blocking, and a one-shot command used to end before
    // its last lines were written (16 of 20 audit logs came out empty).
    // `flush` drops the writer's guard: the worker is told to stop, writes
    // what it holds, and is joined. The join is what a test holds on to —
    // whether one unwritten line reaches the file first is the worker's
    // schedule, not a fact. After the flush the worker's thread is gone (its
    // entry leaves /proc a moment after the join returns: the wait is bounded).
    const BURST: usize = 100;
    for i in 0..BURST {
        tracing::info!(
            target: "latticedb::security",
            event = "security.before_the_end",
            i
        );
    }
    let before = threads();
    flush().expect("flush");
    flush().expect("a second flush is nothing");
    let mut waited = Duration::ZERO;
    while threads() >= before && waited < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
        waited += Duration::from_millis(10);
    }
    assert!(
        threads() < before,
        "the writer's worker ended with the flush (joined, it has written all it held); \
         {before} threads before, {} after {waited:?}",
        threads()
    );
    let text = std::fs::read_to_string(dir.join("latticedb.log")).expect("the log");
    let events: Vec<&str> = text
        .lines()
        .filter_map(|l| {
            let start = l.find("\"event\":\"")? + "\"event\":\"".len();
            Some(&l[start..l[start..].find('"')? + start])
        })
        .collect();
    assert_eq!(events.len(), 4 + BURST, "every line, with no wait");
    assert_eq!(events.last().copied(), Some("security.before_the_end"));
}

/// The threads of this process (Linux: one entry per thread).
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("/proc/self/task")
        .count()
}
