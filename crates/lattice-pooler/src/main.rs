//! `lattice-pooler` — the sidecar's binary: `lattice-pooler --config <file>`.
//!
//! It reads one TOML file, listens where the file says, and serves until
//! `SIGINT` or `SIGTERM`; then it stops as [`lattice_pooler::PoolerHandle::shutdown`]
//! says — no connection accepted, every connection ended without a resume,
//! the socket file removed. What it logs goes to stderr, filtered by
//! `RUST_LOG`.

use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use lattice_pooler::{Config, PoolerError};

/// Set by the signal handler: the loop sees it and stops the pooler.
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_handlers() -> Result<(), String> {
    // SAFETY: `signal` is given the signal number and a function of the one
    // signature it takes; the handler only stores to an atomic.
    for signal in [libc::SIGINT, libc::SIGTERM] {
        if unsafe { libc::signal(signal, on_signal as *const () as libc::sighandler_t) }
            == libc::SIG_ERR
        {
            return Err(format!(
                "cannot install the handler for signal {signal}: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

fn run() -> Result<(), PoolerError> {
    let args: Vec<String> = std::env::args().collect();
    let config = match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("--config"), Some(path)) if args.len() == 3 => Config::load(Path::new(path))?,
        (Some("--help") | Some("-h"), None) => {
            eprintln!("usage: lattice-pooler --config <file.toml>");
            return Err(PoolerError::Config(String::new()));
        }
        _ => {
            eprintln!("usage: lattice-pooler --config <file.toml>");
            return Err(PoolerError::Config(
                "expected `--config <file.toml>` and nothing else".into(),
            ));
        }
    };
    install_handlers().map_err(PoolerError::Io)?;
    let handle = lattice_pooler::start(config)?;
    tracing::info!(
        target: "latticedb::pooler",
        event = "pooler.started",
        pid = std::process::id(),
        uds = handle.uds_path().map(|p| p.display().to_string()),
        tcp = handle.tcp_address().map(|a| a.to_string()),
        "the pooler is serving"
    );
    while !STOP.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    tracing::info!(target: "latticedb::pooler", event = "pooler.stopping", "a signal said stop");
    handle.shutdown()
}

fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let installed = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    if installed.is_err() {
        eprintln!("lattice-pooler: logging is already set up in this process");
        return ExitCode::FAILURE;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(PoolerError::Config(what)) => {
            if !what.is_empty() {
                eprintln!("lattice-pooler: {what}");
            }
            ExitCode::from(2)
        }
        Err(e) => {
            tracing::error!(target: "latticedb::pooler", event = "pooler.failed", reason = %e);
            eprintln!("lattice-pooler: {e}");
            ExitCode::FAILURE
        }
    }
}
