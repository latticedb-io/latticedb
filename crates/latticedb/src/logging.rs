//! Host logging (ARCHITECTURE §12.1): ONE subscriber per process, owned by the
//! Host; kernel crates only emit `tracing` events.
//!
//! - Structured events: a stable dotted `event` name plus named fields.
//! - JSON lines by default (text for development); RFC 3339 UTC timestamps —
//!   wall-clock belongs to host output, never to the database (P8).
//! - Channels are tracing targets under `latticedb`. `latticedb::security` is
//!   the audit channel: a level floor of `info` that the global level cannot
//!   silence.
//! - `observability.log_level` is the one level knob; [`set_level`] applies a
//!   change live (hot-reload class, SPEC-02 §10).
//! - Destination: stderr (default) or a file with hourly / daily rotation.
//!   The file writer is non-blocking: a process that is about to end calls
//!   [`flush`], or its last lines are lost with it.
//! - Law: no secret ever reaches a log line.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::registry::Registry;
use tracing_subscriber::reload;

/// Every channel lives under this target prefix.
pub const CHANNEL_PREFIX: &str = "latticedb";
/// The audit channel (`ARCHITECTURE` §12.1).
pub const SECURITY_CHANNEL: &str = "latticedb::security";

/// Line format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Json,
}

/// When a file destination starts a new file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Never,
    Hourly,
    Daily,
}

/// Where lines go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogDest {
    /// The default (twelve-factor): the platform collects it.
    Stderr,
    File {
        directory: PathBuf,
        file_name: String,
        rotation: Rotation,
    },
}

/// What the Host passes in: the level from `observability.log_level`, the rest
/// from the Host's own options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingConfig {
    pub level: tracing::Level,
    pub format: LogFormat,
    pub dest: LogDest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoggingError {
    /// A subscriber is already installed in this process.
    AlreadyInitialized,
    /// [`set_level`] was called before [`init`].
    NotInitialized,
    Io(String),
}

impl fmt::Display for LoggingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInitialized => write!(f, "logging is already initialized"),
            Self::NotInitialized => write!(f, "logging is not initialized"),
            Self::Io(reason) => write!(f, "logging i/o: {reason}"),
        }
    }
}

impl std::error::Error for LoggingError {}

impl From<std::io::Error> for LoggingError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// `observability.log_level` → a tracing level.
impl From<crate::config::LogLevel> for LoggingConfig {
    fn from(level: crate::config::LogLevel) -> Self {
        use crate::config::LogLevel as L;
        use tracing::Level as T;
        Self {
            level: match level {
                L::Trace => T::TRACE,
                L::Debug => T::DEBUG,
                L::Info => T::INFO,
                L::Warn => T::WARN,
                L::Error => T::ERROR,
            },
            format: LogFormat::Json,
            dest: LogDest::Stderr,
        }
    }
}

static FILTER: OnceLock<reload::Handle<Targets, Registry>> = OnceLock::new();
/// Kept alive so the non-blocking writer's flush thread outlives `init`.
static WORKER: Mutex<Option<tracing_appender::non_blocking::WorkerGuard>> = Mutex::new(None);

/// The level filter for one global level: every channel follows it, the
/// audit channel never falls below `info`.
fn targets(level: tracing::Level) -> Targets {
    use tracing::Level;
    // `tracing::Level` orders by VERBOSITY, the reverse of severity:
    // `Error < Warn < Info < Debug < Trace`. "At least as verbose as INFO"
    // therefore means `level >= Info`; anything quieter (Warn, Error) is
    // lifted to INFO on the audit channel.
    let security = if level >= Level::INFO {
        level
    } else {
        Level::INFO
    };
    Targets::new()
        .with_target(CHANNEL_PREFIX, level)
        .with_target(SECURITY_CHANNEL, security)
}

type BoxedWriter = Box<dyn Write + Send>;
/// Creates one writer per event.
type BoxedMakeWriter = Box<dyn Fn() -> BoxedWriter + Send + Sync>;

/// The log writer, plus the non-blocking worker guard that keeps its
/// flush thread alive (`None` for stderr).
fn make_writer(
    dest: &LogDest,
) -> Result<
    (
        BoxedMakeWriter,
        Option<tracing_appender::non_blocking::WorkerGuard>,
    ),
    LoggingError,
> {
    Ok(match dest {
        LogDest::Stderr => (Box::new(|| Box::new(std::io::stderr())), None),
        LogDest::File {
            directory,
            file_name,
            rotation,
        } => {
            std::fs::create_dir_all(directory)?;
            let appender = match rotation {
                Rotation::Never => tracing_appender::rolling::never(directory, file_name),
                Rotation::Hourly => tracing_appender::rolling::hourly(directory, file_name),
                Rotation::Daily => tracing_appender::rolling::daily(directory, file_name),
            };
            let (writer, worker) = tracing_appender::non_blocking(appender);
            (
                Box::new(move || Box::new(writer.make_writer())),
                Some(worker),
            )
        }
    })
}

/// The formatted layer, generic over the subscriber it sits on.
fn fmt_layer<S>(
    format: LogFormat,
    writer: BoxedMakeWriter,
) -> Box<dyn tracing_subscriber::Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span> + 'static,
{
    use tracing_subscriber::fmt::time::UtcTime;
    let timer = UtcTime::rfc_3339();
    match format {
        LogFormat::Json => Box::new(
            tracing_subscriber::fmt::layer()
                .json()
                .flatten_event(true)
                .with_target(true)
                .with_file(false)
                .with_line_number(false)
                .with_timer(timer)
                .with_writer(writer),
        ),
        LogFormat::Text => Box::new(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_file(false)
                .with_line_number(false)
                .with_timer(timer)
                .with_writer(writer),
        ),
    }
}

/// Install the process subscriber. Once per process. A second call fails
/// WITHOUT disturbing the installed subscriber (its writer is kept).
pub fn init(config: &LoggingConfig) -> Result<(), LoggingError> {
    use tracing_subscriber::layer::SubscriberExt;
    let (writer, worker) = make_writer(&config.dest)?;
    let (filter, handle) = reload::Layer::new(targets(config.level));
    let layered = tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer(config.format, writer));
    tracing::subscriber::set_global_default(layered)
        .map_err(|_| LoggingError::AlreadyInitialized)?;
    // Installed: only now may the new writer's thread replace the old one.
    if let Some(worker) = worker {
        *WORKER
            .lock()
            .map_err(|_| LoggingError::Io("log writer state poisoned".into()))? = Some(worker);
    }
    let _ = FILTER.set(handle);
    Ok(())
}

/// Write out what is still in flight before the process ends. The file
/// writer is non-blocking and its worker guard lives in a static — and a
/// static is never dropped — so without this the last lines of a one-shot
/// command died with it: found by T-521, when 16 of 20 `user create` left
/// the day's file empty. Dropping the guard flushes and joins the worker;
/// a second call does nothing, and stderr needs none.
pub fn flush() -> Result<(), LoggingError> {
    let guard = WORKER
        .lock()
        .map_err(|_| LoggingError::Io("log writer state poisoned".into()))?
        .take();
    drop(guard);
    Ok(())
}

/// Apply a new global level live.
pub fn set_level(level: tracing::Level) -> Result<(), LoggingError> {
    let handle = FILTER.get().ok_or(LoggingError::NotInitialized)?;
    handle
        .modify(|current| *current = targets(level))
        .map_err(|_| LoggingError::NotInitialized)
}

/// Where a rotated file's current name starts, for tests and tooling.
pub fn current_file_prefix(directory: &Path, file_name: &str) -> PathBuf {
    directory.join(file_name)
}
