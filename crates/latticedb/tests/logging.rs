//! ARCHITECTURE §12.1 — the process subscriber: one per process, JSON lines,
//! every channel under the global level except `security`, live level changes.

use latticedb::logging::{
    LogDest, LogFormat, LoggingConfig, LoggingError, Rotation, init, set_level,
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
}
