//! `latticedb serve` — the Host process over its registry (ARCHITECTURE §4,
//! §8; SPEC-02 §10, §12.24–§12.26, §12.29; SPEC-03 §9.12). Every registered
//! database opens on its own kernel thread, the listener serves them under
//! one policy table, one clock loop per database advances journal time from
//! the monotonic clock on the configured tick, and a signal — or
//! [`RunningHost::stop`] — ends it all cleanly: the clocks stop, the
//! listener shuts down, every kernel is closed.
//!
//! The database lifecycle over the wire is this process's (SPEC-02 §12.54,
//! §12.56 — DEC-44, DEC-54): the listener is started with the registry as
//! its [`Lifecycle`], and a database created while the Host runs is served
//! at once — its kernel thread, and a clock loop with it.
//!
//! The configuration is found by the search order (SPEC-02 §12.49 — DEC-49;
//! `crate::locate`): a flag, `LATTICEDB_CONFIG`, `/etc/latticedb/config.toml`,
//! the user's `config.toml`. It names the data directory (`host.data_dir`);
//! `--dir` overrides it. A relative path in the configuration is relative to
//! the directory of the configuration file — one rule, from any working
//! directory. The socket and the pid file are runtime files: `/run`, never
//! the data tree. The Host does not run as root.

use crate::clock::JournalClock;
use crate::config::{ConfigError, HostConfig, IdentityMap};
use crate::host::{Host, HostError};
use crate::kernel_options::{kernel_options, monotonic_clock};
use crate::layout;
use crate::locate::{self, Located};
use crate::serve::{
    AdminListen, Lifecycle, Live, Refusal, Retired, ServeError, ServeHandle, ServeOptions, Served,
    os_session_secret, serve_many,
};
use crate::tls::TlsMaterial;
use lattice_storage::manifest;
use lattice_tx::{KernelOptions, Reply};
use lattice_wire::auth::{AuthEngine, PolicyTable};
use lattice_wire::operator;
use lattice_wire::secrets::SecretsFile;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// SPEC-02 §12.24's trigger as §12.26 numbers it: a profile whose session
/// target is above this needs a runtime, and the threads model — the only
/// one today — refuses to serve it.
pub const THREADS_SESSION_CEILING: u32 = 4096;

#[derive(Debug)]
pub enum HostServeError {
    Usage(String),
    Config(String),
    Host(String),
    /// The process runs as root: a database belongs to a service user.
    Root {
        data_dir: std::path::PathBuf,
    },
    /// The profile asks for more sessions than the threads model carries.
    SessionTarget {
        target: u32,
        ceiling: u32,
    },
    Auth(String),
    Listener(String),
}

impl fmt::Display for HostServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(text) => write!(f, "{text}"),
            Self::Config(text) => write!(f, "config: {text}"),
            Self::Host(text) => write!(f, "host: {text}"),
            Self::Root { data_dir } => write!(
                f,
                "serve does not run as root: {} belongs to a service user — run it as that \
                 user (as postgres is run)",
                data_dir.display()
            ),
            Self::SessionTarget { target, ceiling } => write!(
                f,
                "network.session_target = {target} is above the {ceiling} the threads model \
                 carries (SPEC-02 §12.24, §12.26): this profile needs a session runtime, \
                 which this build does not have"
            ),
            Self::Auth(text) => write!(f, "auth: {text}"),
            Self::Listener(text) => write!(f, "listener: {text}"),
        }
    }
}

impl std::error::Error for HostServeError {}

impl From<ConfigError> for HostServeError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e.message)
    }
}

impl From<crate::host::HostError> for HostServeError {
    fn from(e: crate::host::HostError) -> Self {
        Self::Host(e.to_string())
    }
}

impl From<ServeError> for HostServeError {
    fn from(e: ServeError) -> Self {
        Self::Listener(e.to_string())
    }
}

pub const SERVE_USAGE: &str =
    "latticedb serve [--dir <dir>] [--profile <name> | --config <file.toml>] [--database <key>]...
  --dir <dir>         the Host's data directory, instead of the one the configuration names
                      (host.data_dir); --host is its older name
  --profile <name>    a shipped config profile: dev | laptop | server | analytics
  --config <file>     a host config file
  --database <key>    serve this database only (repeatable); default: every registered one
  With neither --profile nor --config the configuration is found by the search order:
  LATTICEDB_CONFIG, then /etc/latticedb/config.toml, then ~/.config/latticedb/config.toml
  (the first found). `latticedb init` writes one. Not as root.
  SIGINT or SIGTERM stops the Host cleanly";

/// `latticedb serve` as parsed: the configuration taken and the data
/// directory it names, and the databases to serve.
#[derive(Debug, Clone)]
pub struct ServeCommand {
    pub located: Located,
    /// The databases to serve by key; empty = every registered one present.
    pub databases: Vec<String>,
}

/// Parse the command line after `serve`.
pub fn parse_args(args: &[String]) -> Result<ServeCommand, HostServeError> {
    let usage = |text: String| HostServeError::Usage(format!("{text}\n{SERVE_USAGE}"));
    let mut dir = None;
    let mut profile = None;
    let mut config_file = None;
    let mut databases = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let Some(value) = args.get(i + 1) else {
            return Err(usage(format!("{flag} takes a value")));
        };
        match flag {
            "--dir" | "--host" => {
                if dir.is_some() {
                    return Err(usage(format!(
                        "{flag} names the data directory once (--dir and --host are one flag)"
                    )));
                }
                dir = Some(PathBuf::from(value));
            }
            "--profile" => profile = Some(value.clone()),
            "--config" => config_file = Some(PathBuf::from(value)),
            "--database" | "-d" => databases.push(value.clone()),
            other => {
                return Err(usage(format!("unknown argument `{other}` for `serve`")));
            }
        }
        i += 2;
    }
    let located = locate::locate(&locate::Request {
        config: config_file,
        profile,
        dir,
    })
    .map_err(|e| HostServeError::Usage(e.to_string()))?;
    Ok(ServeCommand { located, databases })
}

/// A Host that is serving.
pub struct RunningHost {
    handle: Arc<ServeHandle>,
    /// One clock loop per served database (SPEC-03 §9.12), by key.
    clocks: Arc<Clocks>,
    /// The pid file beside the socket, removed at a clean stop.
    pid_file: PathBuf,
}

impl RunningHost {
    /// The databases served, by key — as they stand: a database created
    /// while the Host runs is among them (SPEC-02 §12.56).
    pub fn databases(&self) -> Vec<String> {
        self.handle.keys()
    }

    /// The data plane's UDS socket.
    pub fn socket(&self) -> &Path {
        &self.handle.uds_path
    }

    /// Where the admin plane listens — `None` when none is configured.
    pub fn admin_address(&self) -> Option<std::net::SocketAddr> {
        self.handle.admin_address()
    }

    /// How many clock loops run — one per database the Host serves: one
    /// starts with a database created while the Host runs, and ends with one
    /// it drops (SPEC-02 §12.56).
    pub fn clock_loops(&self) -> usize {
        self.clocks.running()
    }

    /// The listener, for the clock and the tests.
    pub fn handle(&self) -> &ServeHandle {
        &self.handle
    }

    /// Stop the Host: the clock loops end, the listener shuts down (every
    /// kernel thread rolls back its open txns), and every kernel is closed.
    pub fn stop(self) -> Result<(), HostServeError> {
        self.clocks.stop_all()?;
        let handle = Arc::try_unwrap(self.handle)
            .map_err(|_| HostServeError::Host("the listener's handle is still held".into()))?;
        for (key, kernel) in handle.shutdown_all()? {
            kernel
                .close()
                .map_err(|e| HostServeError::Host(format!("closing database `{key}`: {e}")))?;
        }
        let _ = std::fs::remove_file(&self.pid_file);
        Ok(())
    }
}

/// The one rule for relative paths (SPEC-02 §12.49, DEC-49 D4): a path in
/// the configuration is relative to the directory of the configuration
/// file. `what` names the key in an error.
fn under(located: &Located, path: &str, what: &str) -> Result<PathBuf, HostServeError> {
    if Path::new(path).as_os_str().is_empty() {
        return Err(HostServeError::Config(format!("{what} is empty")));
    }
    Ok(located.resolve(path))
}

fn read(located: &Located, path: &str, what: &str) -> Result<String, HostServeError> {
    let file = under(located, path, what)?;
    std::fs::read_to_string(&file)
        .map_err(|e| HostServeError::Config(format!("{}: {}: {e}", what, file.display())))
}

/// The socket's place is a runtime directory (DEC-49 D1): never directly
/// in `/tmp` or `/var/tmp`, never inside the data tree; its directory is
/// created when missing, as a package creates its `/run` subdirectory.
fn socket_path(
    located: &Located,
    config: &HostConfig,
) -> Result<(PathBuf, PathBuf), HostServeError> {
    let socket = under(located, &config.network.listen_uds, "network.listen_uds")?;
    if let Some(why) = layout::unsafe_socket_dir(&socket, &located.data_dir) {
        return Err(HostServeError::Config(format!(
            "network.listen_uds: {why} — put the socket in a runtime directory \
             (/run/latticedb for the system layout)"
        )));
    }
    let dir = socket
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| {
        HostServeError::Config(format!("network.listen_uds: {}: {e}", dir.display()))
    })?;
    let pid = dir.join(layout::PID_FILE);
    Ok((socket, pid))
}

/// Start the Host: open every database to serve, load the policy table,
/// the secrets file and the identity map, start the listener and one clock
/// loop per database.
pub fn start(command: &ServeCommand) -> Result<RunningHost, HostServeError> {
    let ServeCommand { located, databases } = command;
    let config = located.config();
    // A database belongs to a service user, never to root (DEC-49).
    if layout::running_as_root() {
        return Err(HostServeError::Root {
            data_dir: located.data_dir.clone(),
        });
    }
    // §12.26: never serve below the profile's target silently.
    if config.network.session_target > THREADS_SESSION_CEILING {
        return Err(HostServeError::SessionTarget {
            target: config.network.session_target,
            ceiling: THREADS_SESSION_CEILING,
        });
    }
    let host_dir = located.data_dir.as_path();
    let host = Host::open(host_dir)?;
    let registered = host.list();
    let keys: Vec<String> = if databases.is_empty() {
        registered
            .iter()
            .filter(|d| d.present)
            .map(|d| d.key.clone())
            .collect()
    } else {
        let known: Vec<&str> = registered.iter().map(|d| d.key.as_str()).collect();
        let mut keys = Vec::new();
        for key in databases {
            if !known.contains(&key.as_str()) {
                return Err(HostServeError::Host(format!(
                    "database `{key}` is not registered under {}",
                    host_dir.display()
                )));
            }
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys
    };
    if keys.is_empty() {
        return Err(HostServeError::Host(format!(
            "no database to serve: {} registers none that is present",
            host_dir.display()
        )));
    }

    let options = kernel_options(config, monotonic_clock());
    let tick_ms = config.engine.timer_wheel_tick_ms;
    let mut served = Vec::new();
    let mut origins = Vec::new();
    for key in &keys {
        let (kernel, _report) = host.open_database(key, options.clone())?;
        origins.push((key.clone(), kernel.logical_us()));
        served.push(Served {
            key: key.clone(),
            kernel,
        });
    }

    let engine = load_auth_engine(located, config)?;
    // The listener's TLS (§12.25) is read and checked against the policy
    // table before anything listens.
    let material = load_tls_material(located, config, &engine.policy)?;
    let tls = if material.present() {
        Some(
            material
                .server_config(&[])
                .map_err(|e| HostServeError::Config(e.to_string()))?,
        )
    } else {
        None
    };
    let network = &config.network;
    let (uds_path, pid_file) = socket_path(located, config)?;
    let tcp =
        if network.listen_tcp.trim().is_empty() {
            None
        } else {
            Some(network.listen_tcp.trim().parse().map_err(|_| {
                HostServeError::Config("network.listen_tcp is not an address".into())
            })?)
        };
    // The admin plane's listener (§11, §12.41): the data plane's own TLS
    // material, a client certificate mandatory — a missing file names its key.
    let admin = if network.listen_admin.trim().is_empty() {
        None
    } else {
        let address =
            network.listen_admin.trim().parse().map_err(|_| {
                HostServeError::Config("network.listen_admin is not an address".into())
            })?;
        let tls = material
            .admin_server_config()
            .map_err(|e| HostServeError::Config(e.to_string()))?;
        Some(AdminListen {
            address,
            threads: config.resources.admin_threads as usize,
            tls,
        })
    };
    // The database lifecycle is the Host's (SPEC-02 §12.54, §12.56): the
    // listener is started with the registry, and serves what it creates.
    let clocks = Arc::new(Clocks::default());
    let registry = Arc::new(Registry {
        dir: host_dir.to_path_buf(),
        options: options.clone(),
        tick_ms,
        clocks: Arc::clone(&clocks),
    });
    let handle = Arc::new(serve_many(
        served,
        engine,
        ServeOptions {
            lifecycle: Some(registry),
            uds_path,
            tcp,
            database: String::new(),
            listen_backlog: network.listen_backlog,
            max_frame_bytes: network.max_frame_bytes,
            credit_frames: network.credit_frames,
            credit_bytes: network.credit_bytes,
            keepalive_interval_ms: network.keepalive_interval_ms,
            keepalive_misses: network.keepalive_misses,
            resume_ttl_s: network.resume_ttl_s,
            session_cap_per_subject: network.session_cap_per_subject,
            queue_bound: network.kernel_queue_bound as usize,
            cursor_window_rows: network.cursor_window_rows,
            cursor_window_bytes: network.cursor_window_bytes,
            clock: monotonic_clock(),
            secret_fn: os_session_secret,
            tls,
            proxy_protocol: network.proxy_protocol,
            admin,
            policy_table_path: Some(under(
                located,
                &config.auth.policy_table_path,
                "auth.policy_table_path",
            )?),
        },
    )?);

    // One clock loop per database: journal time follows the monotonic clock
    // on the timer wheel's tick (SPEC-03 §9.12).
    for (key, logical_us) in origins {
        if let Err(e) = clocks.start(handle.live(), &key, logical_us, tick_ms) {
            // A Host that cannot tick stops what it started.
            if let Ok(handle) = Arc::try_unwrap(handle) {
                let _ = clocks.stop_all();
                let _ = handle.shutdown_all();
            }
            return Err(e);
        }
    }
    // The pid file beside the socket: what a service manager reads.
    std::fs::write(&pid_file, format!("{}\n", std::process::id()))
        .map_err(|e| HostServeError::Config(format!("{}: {e}", pid_file.display())))?;
    Ok(RunningHost {
        handle,
        clocks,
        pid_file,
    })
}

/// The policy table, the secrets file and the identity map as one engine,
/// with the cooldown and the threshold of the config — the Host's auth, for
/// `serve` and for anyone embedding the listener.
pub fn load_auth_engine(
    located: &Located,
    config: &HostConfig,
) -> Result<AuthEngine, HostServeError> {
    let auth = &config.auth;
    let policy = PolicyTable::from_toml(&read(
        located,
        &auth.policy_table_path,
        "auth.policy_table_path",
    )?)
    .map_err(|e| HostServeError::Auth(format!("policy table: {e}")))?;
    let secrets = SecretsFile::load(&under(located, &auth.verifier_path, "auth.verifier_path")?)
        .map_err(|e| HostServeError::Auth(format!("secrets file: {e}")))?;
    let identity = IdentityMap::parse(&read(
        located,
        &auth.identity_map_path,
        "auth.identity_map_path",
    )?)?;
    let mut engine = AuthEngine::new(policy);
    engine.scram_verifiers = secrets.into_map();
    engine.uds_map = identity.uds;
    engine.cert_map = identity.certs;
    engine.failure_threshold = auth.failure_threshold;
    engine.failure_cooldown_ms = auth.failure_cooldown_ms;
    Ok(engine)
}

/// The listener's TLS material — `auth.tls_cert_file`, `auth.tls_key_file`
/// and `auth.tls_ca_file`, PEM files under the Host directory (SPEC-02
/// §10, §12.25) — checked against the policy table: a rule under
/// `verify_ca` or `verify_full` takes the client CA file, or the Host does
/// not start.
pub fn load_tls_material(
    located: &Located,
    config: &HostConfig,
    policy: &PolicyTable,
) -> Result<TlsMaterial, HostServeError> {
    let auth = &config.auth;
    let path = |key: &'static str, value: &str| -> Result<PathBuf, HostServeError> {
        Ok(if value.trim().is_empty() {
            PathBuf::new()
        } else {
            under(located, value, key)?
        })
    };
    let cert = path("auth.tls_cert_file", &auth.tls_cert_file)?;
    let key = path("auth.tls_key_file", &auth.tls_key_file)?;
    let ca = path("auth.tls_ca_file", &auth.tls_ca_file)?;
    let material =
        TlsMaterial::load(&cert, &key, &ca).map_err(|e| HostServeError::Config(e.to_string()))?;
    material
        .check_policy(policy)
        .map_err(|e| HostServeError::Config(e.to_string()))?;
    Ok(material)
}

/// The Host's clock loops, one per served database (SPEC-03 §9.12), by
/// key: one starts with a database the Host comes to serve and ends with one
/// it stops serving — a database created or dropped while the Host runs
/// (SPEC-02 §12.56).
/// One clock loop: its flag and its thread.
type ClockLoop = (Arc<AtomicBool>, JoinHandle<()>);

#[derive(Default)]
struct Clocks {
    loops: Mutex<BTreeMap<String, ClockLoop>>,
}

impl Clocks {
    /// Start the clock loop of `key`, from the journal time the database
    /// stands at.
    fn start(
        &self,
        live: &Arc<Live>,
        key: &str,
        logical_us: u64,
        tick_ms: u64,
    ) -> Result<(), HostServeError> {
        self.stop(key);
        let clock = JournalClock::new(logical_us, tick_ms)
            .map_err(|e| HostServeError::Config(format!("engine.timer_wheel_tick_ms: {e}")))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name(format!("latticedb-clock-{key}"))
            .spawn({
                let live = Arc::clone(live);
                let stop = Arc::clone(&stop);
                let key = key.to_string();
                move || clock_loop(live, key, clock, stop)
            })
            .map_err(|e| HostServeError::Host(format!("the clock loop: {e}")))?;
        locked(&self.loops).insert(key.to_string(), (stop, thread));
        Ok(())
    }

    /// How many loops run.
    fn running(&self) -> usize {
        locked(&self.loops).len()
    }

    /// End the clock loop of `key`, and wait for its last look.
    fn stop(&self, key: &str) {
        let Some((stop, thread)) = locked(&self.loops).remove(key) else {
            return;
        };
        stop.store(true, Ordering::SeqCst);
        let _ = thread.join();
    }

    /// End them all — the Host stops — after every loop has seen its flag.
    fn stop_all(&self) -> Result<(), HostServeError> {
        let loops: Vec<ClockLoop> = std::mem::take(&mut *locked(&self.loops))
            .into_values()
            .collect();
        for (stop, _) in &loops {
            stop.store(true, Ordering::SeqCst);
        }
        for (_, thread) in loops {
            thread
                .join()
                .map_err(|_| HostServeError::Host("a clock loop panicked".into()))?;
        }
        Ok(())
    }
}

/// The Host's arms of the database lifecycle (SPEC-02 §12.54, §12.56 —
/// DEC-44, DEC-54): the registry under the Host's data directory, the
/// options a database is created with, and the clock loops. A database
/// created while the Host runs is served at once; one dropped leaves the
/// listener before its directory goes.
struct Registry {
    /// The Host's data directory, where `databases.toml` is.
    dir: PathBuf,
    options: KernelOptions,
    tick_ms: u64,
    clocks: Arc<Clocks>,
}

/// A poisoned lock: the data is recovered, the panic that poisoned it is a
/// sibling thread's, already logged.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Registry {
    /// Serve `key` from now on: its kernel joins the listener, and a clock
    /// loop advances its journal time from where the database stands.
    fn serve(&self, live: &Arc<Live>, key: &str) -> Result<(), HostError> {
        let host = Host::open(&self.dir)?;
        let (kernel, _) = host.open_database(key, self.options.clone())?;
        let origin = kernel.logical_us();
        live.attach(key.into(), kernel)
            .map_err(|e| HostError::Kernel {
                key: key.into(),
                reason: format!("the listener did not take it: {e}"),
            })?;
        self.clocks
            .start(live, key, origin, self.tick_ms)
            .map_err(|e| HostError::Kernel {
                key: key.into(),
                reason: format!("its clock loop did not start: {e}"),
            })
    }

    /// A database that left the listener and is still registered: the Host
    /// says so, loudly — nothing serves it until the Host restarts.
    fn unserved(&self, key: &str, reason: impl std::fmt::Display) {
        tracing::error!(
            target: "latticedb::host",
            event = "host.database_unserved",
            database = %key,
            reason = %reason,
            "a registered database is not served: restart the Host to serve it again"
        );
    }
}

impl Lifecycle for Registry {
    fn list(&self) -> Result<Vec<operator::Listed>, Refusal> {
        let host = Host::open(&self.dir)?;
        Ok(host
            .list()
            .into_iter()
            .map(|database| operator::Listed {
                key: database.key,
                database_id: database.database_id,
                path: database.path.display().to_string(),
                present: database.present,
            })
            .collect())
    }

    fn status(&self, key: &str) -> Result<operator::DatabaseStatus, Refusal> {
        let host = Host::open(&self.dir)?;
        let (database_id, path) = host.resolve(key)?;
        let manifest = if path.join("MANIFEST").exists() {
            Some(
                manifest::read_manifest(&path).map_err(|e| HostError::Kernel {
                    key: key.into(),
                    reason: format!("its MANIFEST does not read: {e}"),
                })?,
            )
        } else {
            None
        };
        Ok(operator::DatabaseStatus {
            key: key.into(),
            database_id,
            path: host.relative_path(key)?.display().to_string(),
            manifest: manifest.map(|manifest| operator::ManifestStanding {
                generation: manifest.generation,
                snapshot_id: manifest.snapshot_id,
                schema_epoch: manifest.schema_epoch,
                journal_offset: manifest.journal_offset,
                parts: manifest.parts.len() as u64,
            }),
        })
    }

    fn create(
        &self,
        live: &Arc<Live>,
        key: &str,
        owner: &str,
    ) -> Result<operator::Created, Refusal> {
        let mut host = Host::open(&self.dir)?;
        // Born owned (§12.56): the first grant is the trusted host's, made
        // before the database is registered.
        let created = host.create_database_owned(key, &self.options, owner)?;
        // Served at once, whatever `--database` narrowed at start.
        if let Err(e) = self.serve(live, key) {
            self.unserved(key, &e);
            return Err(HostError::Kernel {
                key: key.into(),
                reason: format!(
                    "the database is created and registered, but the Host does not serve it: {e}"
                ),
            }
            .into());
        }
        tracing::info!(
            target: "latticedb::host",
            event = "host.database_created",
            database = %key,
            database_id = created.database_id,
            subject = owner,
            "a database created over the wire is registered, owned and served"
        );
        Ok(operator::Created {
            key: created.key,
            database_id: created.database_id,
            path: host.relative_path(key)?.display().to_string(),
        })
    }

    fn drop_database(
        &self,
        live: &Arc<Live>,
        key: &str,
        from: &str,
    ) -> Result<operator::Dropped, Refusal> {
        // Served here: the Host is its writer, and steps aside — the kernel
        // is closed first, the writer lock with it, and its clock loop ends
        // with it. Not under a session.
        let served_here = match live.retire(key) {
            Ok(Retired::Closed) => {
                self.clocks.stop(key);
                true
            }
            Ok(Retired::NotServed) => false,
            Err(ServeError::SessionsOpen { sessions, .. }) => {
                return Err(HostError::SessionsOpen {
                    key: key.into(),
                    sessions,
                    own: key == from,
                }
                .into());
            }
            Err(e) => {
                self.clocks.stop(key);
                return Err(HostError::Kernel {
                    key: key.into(),
                    reason: format!("its kernel did not close for the drop: {e}"),
                }
                .into());
            }
        };
        let mut host = Host::open(&self.dir)?;
        let dropped = host.drop_database(key);
        match dropped {
            Ok(dropped) => {
                tracing::info!(
                    target: "latticedb::host",
                    event = "host.database_dropped",
                    database = %key,
                    database_id = dropped.database_id,
                    "a database dropped over the wire is unregistered and removed"
                );
                Ok(operator::Dropped {
                    key: dropped.key,
                    database_id: dropped.database_id,
                })
            }
            Err(e) => {
                // Past the kernel's closing, the registry says which failure
                // this was. Still registered: the drop was refused before it
                // wrote — another writer holds the directory, taken in the
                // instant it was unlocked — and a database this Host served
                // is served again, as it was. Unregistered: the directory
                // would not go, and it stays as the embedded leaves it — the
                // entry gone, the directory there, visible — with the refusal
                // saying why.
                let registered = served_here && host.resolve(key).is_ok();
                if registered && let Err(again) = self.serve(live, key) {
                    self.unserved(key, &again);
                    let (code, hint) = e.refusal();
                    return Err(Refusal {
                        code,
                        hint,
                        detail: format!(
                            "{e}; it is registered, but the Host does not serve it: {again}"
                        ),
                    });
                }
                Err(e.into())
            }
        }
    }
}

/// The Host clock loop of one database: one `ADVANCE_TIME` per tick of the
/// timer wheel, until the Host stops or the database is dropped. It sleeps a
/// fraction of the tick between looks — the fraction is the tick's own,
/// not a parameter.
fn clock_loop(live: Arc<Live>, key: String, mut clock: JournalClock, stop: Arc<AtomicBool>) {
    let look = (clock.interval() / 8).max(Duration::from_millis(1));
    while !stop.load(Ordering::SeqCst) {
        if let Some(to_us) = clock.next_tick() {
            match live.advance_time(&key, to_us) {
                Ok(Reply::Advanced { fired, .. }) if !fired.is_empty() => {
                    tracing::debug!(
                        target: "latticedb::clock",
                        event = "clock.deadlines_fired",
                        database = %key,
                        to_us,
                        fired = fired.len()
                    );
                }
                Ok(_) => {}
                Err(ServeError::ClockBehind { now_us }) => {
                    // An operator's `ADVANCE_TIME` moved journal time ahead
                    // of the clock (SPEC-02 §12.54, DEC-44). The clock
                    // follows: its origin moves to where time is, and the
                    // next tick lands ahead of the operator's word.
                    tracing::info!(
                        target: "latticedb::clock",
                        event = "clock.re_anchored",
                        database = %key,
                        now_us,
                        tick_us = to_us,
                        "journal time is ahead of the clock: an operator moved it"
                    );
                    clock.re_anchor(now_us);
                }
                Err(ServeError::Away { .. }) => {
                    // The database is being dropped, or its kernel thread
                    // is gone (SPEC-02 §12.56): nothing to advance until it
                    // is served again or the Host stops it — the loop
                    // outlives the instant, so a refused drop finds it.
                    tracing::debug!(
                        target: "latticedb::clock",
                        event = "clock.waiting",
                        database = %key,
                        "the database is not served right now"
                    );
                }
                Err(e) => {
                    // The tick was refused for a reason of the database's
                    // own: nothing to advance any more.
                    tracing::debug!(target: "latticedb::clock", event = "clock.stopped", database = %key, reason = %e);
                    break;
                }
            }
        }
        std::thread::sleep(look);
    }
}

/// Set by the signal handlers [`catch_signals`] installs.
static SIGNALED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    SIGNALED.store(true, Ordering::SeqCst);
}

/// SIGINT and SIGTERM end the Host: [`signaled`] turns true.
pub fn catch_signals() -> Result<(), HostServeError> {
    // SAFETY: `on_signal` is an `extern "C"` fn (c_int) that only stores to
    // an atomic — all that a signal handler may do.
    let handler = on_signal as *const () as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `signal` sets the handler for a valid signal number.
        if unsafe { libc::signal(signal, handler) } == libc::SIG_ERR {
            return Err(HostServeError::Host(format!(
                "cannot catch signal {signal}: {}",
                std::io::Error::last_os_error()
            )));
        }
    }
    Ok(())
}

/// Has a caught signal asked the Host to stop?
pub fn signaled() -> bool {
    SIGNALED.load(Ordering::SeqCst)
}

/// `latticedb serve`: logging from the config, the Host, the signals, and
/// the wait for one — then a clean stop. What the process prints is one
/// line per database and the socket.
pub fn run(args: &[String]) -> Result<(), HostServeError> {
    let command = parse_args(args)?;
    let logging = command.located.config().logging_config()?;
    crate::logging::init(&logging).map_err(|e| HostServeError::Host(format!("logging: {e}")))?;
    // Which configuration, which data, and where the socket is.
    tracing::info!(
        target: "latticedb::host",
        event = "host.config",
        source = %command.located.source(),
        data = %command.located.data_dir.display(),
        data_from = match command.located.data_source {
            locate::DataSource::Config => "host.data_dir",
            locate::DataSource::Flag => "--dir",
        }
    );
    let host = start(&command)?;
    println!(
        "latticedb {} serving {} on {} (SIGINT or SIGTERM stops it)",
        env!("CARGO_PKG_VERSION"),
        host.databases().join(", "),
        host.socket().display()
    );
    catch_signals()?;
    // How often the wait looks for the signal bounds the stop's latency;
    // it is not a parameter of the database.
    let look = Duration::from_millis(50);
    while !signaled() {
        std::thread::sleep(look);
    }
    let stopped = host.stop();
    // The last lines — every kernel's closing — are still in flight.
    crate::logging::flush().map_err(|e| HostServeError::Host(format!("logging: {e}")))?;
    stopped
}
