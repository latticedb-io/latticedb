//! Host configuration subsystem (SPEC-02 §10 — the "no hardcoded parameters"
//! owner law).
//!
//! Contract points implemented here:
//! - One host config file, TOML (SPEC-02 §12.4), six groups (§10 table).
//! - Strict validation: unknown or misspelled keys are startup errors naming
//!   the offending key **and** its section (WPT-10.5); no silent defaults.
//! - Safety clamps: documented absolute min/max per parameter; values outside
//!   a clamp are startup errors, never silently corrected (§10).
//! - Defaults come from profiles (never code literals): `dev`, `laptop`,
//!   `server`, `analytics` shipped as versioned TOML sets (§10).
//! - `config autodetect`: generates a tuned set from host CPU/RAM/disk class
//!   (pgtune pattern); same host specs ⇒ byte-identical output (WPT-10.4).
//! - Hot-reload classes: a documented safe class (keepalive, cooldown, credit
//!   caps, metrics, log levels) applies live; everything else is
//!   restart-required (WPT-10.6). See [`reload`].
//!
//! All scalar parameters of the tree are inventoried in the tests
//! (`tests/config_wpt10.rs`), which keeps the hot/restart classification and
//! the clamp table from drifting out of sync with the types.
//!
//! Which code reads which key (BACKLOG ED-36 — a key promises an effect):
//! the kernel takes `storage.journal_*`, `storage.checkpoint_journal_bytes`,
//! `storage.reader_grace_s`, `storage.zstd_*`, `engine.watch_buffer_events`,
//! `engine.node_read_preview_cells` and `network.cursor_*` through
//! [`crate::kernel_options`]; the Host's logging takes
//! `observability.log_*`. The listener (T-319) reads the rest of `network`
//! and `auth`; the background assembler (T-501) reads `part_target_bytes`
//! and `merge_*`.

pub mod autodetect;
pub mod profiles;
pub mod reload;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// TOML text of one host config file (SPEC-02 §12.4).
pub fn parse_config(text: &str) -> Result<HostConfig, ConfigError> {
    let cfg: HostConfig = toml::from_str(text).map_err(|e| annotate(text, &e))?;
    cfg.validate()?;
    Ok(cfg)
}

/// Where a configuration was taken from (SPEC-02 §12.49, DEC-49 D5): a
/// flag, the environment, the system layout, the user's layout — in that
/// order, the first found — or a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    Flag(PathBuf),
    Environment(PathBuf),
    System(PathBuf),
    User(PathBuf),
    /// The portable layout: the configuration beside the data that `--dir`
    /// named.
    Beside(PathBuf),
    Profile(String),
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag(path) => write!(f, "--config {}", path.display()),
            Self::Environment(path) => write!(f, "LATTICEDB_CONFIG={}", path.display()),
            Self::System(path) => write!(f, "{} (the system layout)", path.display()),
            Self::User(path) => write!(f, "{} (the user's layout)", path.display()),
            Self::Beside(path) => write!(f, "{} (beside the data: --dir)", path.display()),
            Self::Profile(name) => write!(f, "--profile {name}"),
        }
    }
}

/// A configuration as it was taken (SPEC-02 §12.49, DEC-49 D4): the
/// configuration, the file it came from, and the directory every relative
/// path in it is relative to — the directory of the file. One rule, for
/// `serve` and for the tool, from any working directory; a profile, which
/// is no file, has the system configuration directory for its base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    pub config: HostConfig,
    /// The file; empty for a profile.
    pub path: PathBuf,
    pub source: ConfigSource,
}

impl ConfigFile {
    /// A profile: no file, the system configuration directory for its base.
    pub fn profile(config: HostConfig, name: &str) -> Self {
        Self {
            config,
            path: PathBuf::new(),
            source: ConfigSource::Profile(name.to_string()),
        }
    }

    /// The directory relative paths resolve against.
    pub fn base(&self) -> PathBuf {
        if self.path.as_os_str().is_empty() {
            return PathBuf::from(crate::layout::SYSTEM_CONFIG_DIR);
        }
        match self.path.file_name() {
            Some(_) => self
                .path
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            None => self
                .path
                .parent()
                .map_or_else(|| PathBuf::from("."), |parent| parent.to_path_buf()),
        }
    }

    /// One rule for relative paths (DEC-49 D4): a relative path in a
    /// configuration file is relative to the directory of that file; an
    /// absolute one is taken as it is. An empty path is returned empty.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.as_os_str().is_empty() || path.is_absolute() {
            return path.to_path_buf();
        }
        self.base().join(path)
    }

    /// The Host's data directory: `host.data_dir`, by the same rule.
    pub fn data_dir(&self) -> PathBuf {
        self.resolve(&self.config.host.data_dir)
    }
}

/// Read and validate a configuration file, from where it was taken.
pub fn parse_config_file(path: &Path, source: ConfigSource) -> Result<ConfigFile, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|e| ConfigError {
        message: format!("{}: {e}", path.display()),
    })?;
    Ok(ConfigFile {
        config: parse_config(&text)?,
        path: path.to_path_buf(),
        source,
    })
}

/// Parse/validate error. Message is user-facing: names key and section.
#[derive(Debug)]
pub struct ConfigError {
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

fn err(msg: impl Into<String>) -> ConfigError {
    ConfigError {
        message: msg.into(),
    }
}

/// Augment a TOML error with the place its key sits in (WPT-10.5: startup
/// errors must name the offending key and section). The TOML reader reports
/// a missing field at its table — the root table as an empty span at the
/// document's start, a `[header]` table at its header's key — and every
/// other error at the key, the value or the token it rejects.
fn annotate(text: &str, e: &toml::de::Error) -> ConfigError {
    let base = e.message().to_string();
    let Some(span) = e.span() else {
        return err(base);
    };
    let start = floor_boundary(text, span.start);
    // The root table's own error: a top-level field. Line 0 may open a
    // table — that table is not where a top-level key belongs.
    if span.start == 0 && span.is_empty() {
        let missing = base
            .strip_prefix("missing field `")
            .and_then(|rest| rest.split_once('`'))
            .map(|(field, _)| field);
        return err(match missing {
            Some(field) => format!("{base} (at the top level: the file has no `[{field}]` table)"),
            None => format!("{base} (at the top level)"),
        });
    }
    let line = line_at(text, start);
    match header_of(line) {
        // The header's own key is the error: a table that lacks a field, or
        // a table that is not known (`unknown field` on a header line).
        Some(path) if e.message().starts_with("unknown field") => {
            let place = match path.rsplit_once('.') {
                Some((parent, _)) => format!("not a table of `[{parent}]`"),
                None => "not a top-level table".to_string(),
            };
            err(format!("{base} (the table header `[{path}]`: {place})"))
        }
        Some(path) => err(format!("{base} (in section `[{path}]`)")),
        None => match section_above(text, start) {
            Some(path) => err(format!("{base} (in section `[{path}]`)")),
            None => err(format!("{base} (at the top level)")),
        },
    }
}

/// `offset`, moved back to the character it is inside.
fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut at = offset.min(text.len());
    while !text.is_char_boundary(at) {
        at = at.saturating_sub(1);
    }
    at
}

/// The line holding `offset`, without its end of line.
fn line_at(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    &text[start..end]
}

/// The table path a header line opens — `[auth]`, `[resources.allocator]`,
/// `[[rules]]` — else `None`. A header line holds its header and at most a
/// comment after it.
fn header_of(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('[')?;
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    let end = rest.find(']')?;
    let after = rest[end + 1..].trim_start();
    let after = after.strip_prefix(']').unwrap_or(after).trim_start();
    (after.is_empty() || after.starts_with('#')).then(|| rest[..end].trim())
}

/// The last header opened before the line holding `offset`.
fn section_above(text: &str, offset: usize) -> Option<&str> {
    let before = &text[..offset];
    let mut end = before.rfind('\n')?;
    loop {
        let start = before[..end].rfind('\n').map_or(0, |i| i + 1);
        if let Some(path) = header_of(&before[start..end]) {
            return Some(path);
        }
        if start == 0 {
            return None;
        }
        end = start - 1;
    }
}

// ---------------------------------------------------------------------------
// Typed tree. Field order = TOML output order (deterministic autodetect);
// every struct denies unknown fields.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub host: HostGroup,
    pub network: NetworkConfig,
    pub auth: AuthConfig,
    pub engine: EngineConfig,
    pub storage: StorageConfig,
    pub resources: ResourcesConfig,
    pub observability: ObservabilityConfig,
}

/// Where the Host lives (SPEC-02 §12.49, DEC-49; `docs/INSTALLATION.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostGroup {
    /// The directory of the Host's DATA: the registry, the databases, the
    /// secrets file, the TLS files. Every command finds the data through
    /// the configuration. A relative path is relative to the directory of
    /// the configuration file — the portable layout writes `.`; a profile
    /// names the system layout's directory.
    pub data_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    /// Max frame payload bytes; server-side restart-required cap (WPT-10.6).
    pub max_frame_bytes: u64,
    /// Credit flow-control window, frames (hot-reloadable).
    pub credit_frames: u32,
    /// Credit flow-control window, bytes (hot-reloadable).
    pub credit_bytes: u64,
    /// PING/PONG idle interval (hot-reloadable).
    pub keepalive_interval_ms: u64,
    /// Missed keepalives before the session is dead (hot-reloadable).
    pub keepalive_misses: u32,
    /// Resume token lifetime.
    pub resume_ttl_s: u64,
    /// Idle cursor eviction.
    pub cursor_idle_ttl_s: u64,
    /// Concurrent session cap per subject.
    pub session_cap_per_subject: u32,
    /// Listener accept backlog.
    pub listen_backlog: u32,
    /// Largest page a cursor returns, rows; 0 = no row bound (SPEC-02 §12.13).
    pub cursor_window_rows: u32,
    /// Largest page a cursor returns, bytes (SPEC-02 §6: the default window
    /// is 8 MiB).
    pub cursor_window_bytes: u64,
    /// The data plane's UDS socket; a relative path resolves against the
    /// Host directory (ARCHITECTURE §4). Restart-required.
    pub listen_uds: String,
    /// The data plane's TCP listener, `ip:port`; empty = none. Plaintext TCP
    /// is admitted only where the policy table says so; TLS is T-402's
    /// (SPEC-02 §12.25). Restart-required.
    pub listen_tcp: String,
    /// The admin plane's listener (SPEC-02 §11, §12.41), `ip:port`; empty =
    /// none. TLS at origin with a client certificate mandatory — the data
    /// plane's own `auth.tls_*` files — and only the subjects the policy
    /// table admits on listener `admin`. Restart-required.
    pub listen_admin: String,
    /// Sessions this profile targets on one Host — §12.24's trigger, read by
    /// the Host at start (SPEC-02 §12.26). Restart-required.
    pub session_target: u32,
    /// Requests of one database waiting for its kernel thread at once.
    /// Restart-required.
    pub kernel_queue_bound: u32,
    /// The TCP listener sits behind a sender of PROXY v2 headers (SPEC-02
    /// §12.20): the header is read before HELLO and the address it names is
    /// the connection's source. Restart-required.
    pub proxy_protocol: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// pg_hba-style ordered policy table, TOML (SPEC-02 §4, §12.4).
    pub policy_table_path: String,
    /// SCRAM verifier store, host-managed (the pg_authid pattern).
    pub verifier_path: String,
    /// Cooldown after consecutive failures for a source (hot-reloadable).
    pub failure_cooldown_ms: u64,
    /// Consecutive failures before the cooldown (§4: 5). Restart-required.
    pub failure_threshold: u32,
    /// Identity map file: cert CN/SAN URI → subject; UDS (uid,pid) → subject.
    pub identity_map_path: String,
    /// The listener's certificate chain, PEM; a relative path resolves
    /// against the Host directory; empty = the listener carries no TLS
    /// (SPEC-02 §12.25). Restart-required.
    pub tls_cert_file: String,
    /// The certificate's key, PEM; named together with `tls_cert_file`.
    /// Restart-required.
    pub tls_key_file: String,
    /// The CAs whose client certificates are verified when a client
    /// presents one; empty = none are verified. A policy rule under
    /// `verify_ca` or `verify_full` requires it. Restart-required.
    pub tls_ca_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// Propagation worklist batch depth (§8 fixpoint).
    pub worklist_batch_depth: u32,
    /// Timer wheel tick granularity (P8: the only clock).
    pub timer_wheel_tick_ms: u64,
    /// Stall-detector grace period.
    pub stall_grace_ms: u64,
    /// Propagation queue cap.
    pub propagation_queue_cap: u32,
    /// Retained watch events; the oldest are dropped first and counted.
    pub watch_buffer_events: u32,
    /// NODE_READ head / tail cells per vector (SPEC-04 §4: 16).
    pub node_read_preview_cells: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Group-commit window for journal fsync (0 = per-commit). SPEC-03 §9.8.
    pub group_commit_window_ms: u64,
    /// Journal sync method; `fdatasync` default per SPEC-03 §9.8.
    pub sync_method: SyncMethod,
    /// CRC block size for snapshot/part block tables (power of two).
    pub crc_block_bytes: u32,
    /// Target size of one immutable columnar part.
    pub part_target_bytes: u64,
    /// Size-tiered merge trigger: parts per (graph, attr).
    pub merge_max_parts: u32,
    /// Staging buffer budget before a merge is forced.
    pub merge_staging_bytes: u64,
    /// Arena budget: structural arrays.
    pub arena_structure_bytes: u64,
    /// Arena budget: columnar parts.
    pub arena_parts_bytes: u64,
    /// Arena budget: sessions.
    pub arena_sessions_bytes: u64,
    /// Journal rotation threshold (SPEC-03 §6 `journal.max_segment_bytes`).
    pub journal_max_segment_bytes: u64,
    /// Largest journal record the kernel admits — never above the format
    /// constant (SPEC-03 §9.10).
    pub journal_max_record_bytes: u64,
    /// Journal bytes appended since the last checkpoint that trigger the
    /// next one; 0 = explicit checkpoints only (SPEC-03 §9.13).
    pub checkpoint_journal_bytes: u64,
    /// Reader-grace window before a superseded snapshot or part is
    /// unlinked (SPEC-03 §2).
    pub reader_grace_s: u64,
    /// zstd level of a part's frame stage — a codec parameter (SPEC-03 §9.14).
    pub zstd_level: u32,
    /// Value-stage bytes above which a part gets its zstd frame; 0 = always
    /// (SPEC-03 §9.14).
    pub zstd_min_part_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncMethod {
    Fdatasync,
    Fsync,
    OpenDatasync,
    OpenSync,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcesConfig {
    /// Kernel worker threads (subtree U-locks; disjoint from async runtime).
    pub worker_threads: u32,
    /// The admin plane's runtime threads (tonic/tokio, SPEC-02 §12.8) —
    /// disjoint from the kernel's pools. Restart-required.
    pub admin_threads: u32,
    /// Sequencer queue depth (single sequencer thread — P15).
    pub sequencer_queue_depth: u32,
    /// Background merge pool size (0 = merges inline; not for production).
    pub merge_pool_threads: u32,
    /// Memory budget shares between arenas (normalized at use).
    pub memory_budget_shares: MemoryShares,
    /// Global allocator tuning (SPEC-02 §12.9; backend applied per build
    /// feature, defaults to mimalloc).
    pub allocator: AllocatorConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryShares {
    pub structure: u32,
    pub parts: u32,
    pub sessions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocatorConfig {
    /// `mimalloc` (default, feature `allocator-mimalloc`) or `system`.
    pub backend: AllocatorBackend,
    /// mimalloc purge delay, ms (0 = purge immediately).
    pub purge_delay_ms: u32,
    /// Transparent huge pages: `off` | `on` | `full` (never split THP).
    pub allow_thp: ThpMode,
    /// Reserve N 1-GiB huge pages at startup.
    pub huge_pages_gib: u32,
    /// Eager arena commit.
    pub eager_commit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AllocatorBackend {
    Mimalloc,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThpMode {
    Off,
    On,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservabilityConfig {
    /// Metrics exposition interval (hot-reloadable).
    pub metrics_interval_ms: u64,
    /// Log level (hot-reloadable).
    pub log_level: LogLevel,
    /// Slow-cursor trace threshold (hot-reloadable).
    pub slow_cursor_trace_ms: u64,
    /// `stderr` (the twelve-factor default) or a log file path
    /// (ARCHITECTURE §12.1).
    pub log_dest: String,
    /// `json` (the §12.1 default) or `text`.
    pub log_format: LogFormat,
    /// When a file destination starts a new file: `hourly` or `daily`.
    pub log_rotation: LogRotation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Json,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogRotation {
    Hourly,
    Daily,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

// ---------------------------------------------------------------------------
// Validation: safety clamps (documented absolute bounds, SPEC-02 §10).
// Values outside a clamp are startup errors — never silently corrected.
// ---------------------------------------------------------------------------

fn clamp_u64(
    section: &str,
    key: &str,
    v: u64,
    min: u64,
    max: u64,
    unit: &str,
) -> Result<(), ConfigError> {
    if v < min || v > max {
        return Err(err(format!(
            "parameter `{section}.{key}` = {v} {unit} outside safety clamp [{min}, {max}] {unit}"
        )));
    }
    Ok(())
}

fn clamp_u32(
    section: &str,
    key: &str,
    v: u32,
    min: u32,
    max: u32,
    unit: &str,
) -> Result<(), ConfigError> {
    clamp_u64(
        section,
        key,
        u64::from(v),
        u64::from(min),
        u64::from(max),
        unit,
    )
}

fn non_empty(section: &str, key: &str, v: &str) -> Result<(), ConfigError> {
    if v.trim().is_empty() {
        return Err(err(format!(
            "parameter `{section}.{key}` must be a non-empty path"
        )));
    }
    Ok(())
}

impl HostConfig {
    /// This configuration as the TOML of a `--config` file: every key, no
    /// comments, the key order of the type — checked to read back as the
    /// same configuration before it is given out (SPEC-02 §12.46: nothing
    /// is defaulted inside a file, so a file must hold all of it).
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        let text = toml::to_string(self)
            .map_err(|e| err(format!("the configuration does not serialize: {e}")))?;
        if parse_config(&text)? != *self {
            return Err(err(
                "the configuration does not read back as itself once serialized",
            ));
        }
        Ok(text)
    }

    /// Strict semantic validation (clamps, powers of two, non-empty paths).
    pub fn validate(&self) -> Result<(), ConfigError> {
        non_empty("host", "data_dir", &self.host.data_dir)?;
        let n = &self.network;
        clamp_u64(
            "network",
            "max_frame_bytes",
            n.max_frame_bytes,
            1024,
            64 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u32(
            "network",
            "credit_frames",
            n.credit_frames,
            1,
            1_048_576,
            "frames",
        )?;
        clamp_u64(
            "network",
            "credit_bytes",
            n.credit_bytes,
            4096,
            1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "network",
            "keepalive_interval_ms",
            n.keepalive_interval_ms,
            100,
            3_600_000,
            "ms",
        )?;
        clamp_u32(
            "network",
            "keepalive_misses",
            n.keepalive_misses,
            1,
            100,
            "misses",
        )?;
        clamp_u64("network", "resume_ttl_s", n.resume_ttl_s, 1, 86_400, "s")?;
        clamp_u64(
            "network",
            "cursor_idle_ttl_s",
            n.cursor_idle_ttl_s,
            1,
            86_400,
            "s",
        )?;
        clamp_u32(
            "network",
            "session_cap_per_subject",
            n.session_cap_per_subject,
            1,
            65_535,
            "sessions",
        )?;
        clamp_u32(
            "network",
            "listen_backlog",
            n.listen_backlog,
            1,
            32_767,
            "connections",
        )?;
        clamp_u32(
            "network",
            "cursor_window_rows",
            n.cursor_window_rows,
            0,
            16_777_216,
            "rows",
        )?;
        clamp_u64(
            "network",
            "cursor_window_bytes",
            n.cursor_window_bytes,
            4096,
            1024 * 1024 * 1024,
            "bytes",
        )?;
        non_empty("network", "listen_uds", &n.listen_uds)?;
        if !n.listen_tcp.trim().is_empty()
            && n.listen_tcp.trim().parse::<std::net::SocketAddr>().is_err()
        {
            return Err(err(
                "parameter `network.listen_tcp` must be empty or an `ip:port` address".to_string(),
            ));
        }
        if !n.listen_admin.trim().is_empty()
            && n.listen_admin
                .trim()
                .parse::<std::net::SocketAddr>()
                .is_err()
        {
            return Err(err(
                "parameter `network.listen_admin` must be empty or an `ip:port` address"
                    .to_string(),
            ));
        }
        clamp_u32(
            "network",
            "session_target",
            n.session_target,
            1,
            1_048_576,
            "sessions",
        )?;
        clamp_u32(
            "network",
            "kernel_queue_bound",
            n.kernel_queue_bound,
            1,
            1_048_576,
            "requests",
        )?;

        non_empty("auth", "policy_table_path", &self.auth.policy_table_path)?;
        non_empty("auth", "verifier_path", &self.auth.verifier_path)?;
        clamp_u64(
            "auth",
            "failure_cooldown_ms",
            self.auth.failure_cooldown_ms,
            0,
            3_600_000,
            "ms",
        )?;
        clamp_u32(
            "auth",
            "failure_threshold",
            self.auth.failure_threshold,
            1,
            1000,
            "failures",
        )?;
        non_empty("auth", "identity_map_path", &self.auth.identity_map_path)?;
        let a = &self.auth;
        let cert = !a.tls_cert_file.trim().is_empty();
        let key = !a.tls_key_file.trim().is_empty();
        let ca = !a.tls_ca_file.trim().is_empty();
        if cert != key {
            return Err(err(format!(
                "parameters `auth.tls_cert_file` and `auth.tls_key_file` name a certificate \
                 and its key together — `{}` is missing",
                if cert {
                    "auth.tls_key_file"
                } else {
                    "auth.tls_cert_file"
                }
            )));
        }
        if !cert && ca {
            return Err(err(
                "parameter `auth.tls_ca_file` names client CAs but no certificate is \
                 configured: `auth.tls_cert_file` and `auth.tls_key_file`"
                    .to_string(),
            ));
        }

        let e = &self.engine;
        clamp_u32(
            "engine",
            "worklist_batch_depth",
            e.worklist_batch_depth,
            1,
            1_048_576,
            "items",
        )?;
        clamp_u64(
            "engine",
            "timer_wheel_tick_ms",
            e.timer_wheel_tick_ms,
            1,
            1_000,
            "ms",
        )?;
        clamp_u64(
            "engine",
            "stall_grace_ms",
            e.stall_grace_ms,
            0,
            3_600_000,
            "ms",
        )?;
        clamp_u32(
            "engine",
            "propagation_queue_cap",
            e.propagation_queue_cap,
            1,
            16_777_216,
            "items",
        )?;
        clamp_u32(
            "engine",
            "watch_buffer_events",
            e.watch_buffer_events,
            16,
            16_777_216,
            "events",
        )?;
        clamp_u32(
            "engine",
            "node_read_preview_cells",
            e.node_read_preview_cells,
            1,
            1024,
            "cells",
        )?;

        let s = &self.storage;
        clamp_u64(
            "storage",
            "group_commit_window_ms",
            s.group_commit_window_ms,
            0,
            1_000,
            "ms",
        )?;
        clamp_u32(
            "storage",
            "crc_block_bytes",
            s.crc_block_bytes,
            4096,
            1_048_576,
            "bytes",
        )?;
        if !s.crc_block_bytes.is_power_of_two() {
            return Err(err(format!(
                "parameter `storage.crc_block_bytes` = {} must be a power of two",
                s.crc_block_bytes
            )));
        }
        clamp_u64(
            "storage",
            "part_target_bytes",
            s.part_target_bytes,
            1_048_576,
            16 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u32(
            "storage",
            "merge_max_parts",
            s.merge_max_parts,
            2,
            10_000,
            "parts",
        )?;
        clamp_u64(
            "storage",
            "merge_staging_bytes",
            s.merge_staging_bytes,
            1_048_576,
            256 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "arena_structure_bytes",
            s.arena_structure_bytes,
            1_048_576,
            1024 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "arena_parts_bytes",
            s.arena_parts_bytes,
            1_048_576,
            1024 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "arena_sessions_bytes",
            s.arena_sessions_bytes,
            1_048_576,
            1024 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "journal_max_segment_bytes",
            s.journal_max_segment_bytes,
            1_048_576,
            64 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "journal_max_record_bytes",
            s.journal_max_record_bytes,
            65_536,
            lattice_storage::journal::MAX_RECORD_BYTES,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "checkpoint_journal_bytes",
            s.checkpoint_journal_bytes,
            0,
            1024 * 1024 * 1024 * 1024,
            "bytes",
        )?;
        clamp_u64(
            "storage",
            "reader_grace_s",
            s.reader_grace_s,
            0,
            86_400,
            "s",
        )?;
        clamp_u32("storage", "zstd_level", s.zstd_level, 1, 19, "level")?;
        clamp_u64(
            "storage",
            "zstd_min_part_bytes",
            s.zstd_min_part_bytes,
            0,
            1024 * 1024 * 1024,
            "bytes",
        )?;

        let r = &self.resources;
        clamp_u32(
            "resources",
            "worker_threads",
            r.worker_threads,
            1,
            1024,
            "threads",
        )?;
        clamp_u32(
            "resources",
            "admin_threads",
            r.admin_threads,
            1,
            1024,
            "threads",
        )?;
        clamp_u32(
            "resources",
            "sequencer_queue_depth",
            r.sequencer_queue_depth,
            16,
            16_777_216,
            "items",
        )?;
        clamp_u32(
            "resources",
            "merge_pool_threads",
            r.merge_pool_threads,
            0,
            256,
            "threads",
        )?;
        let m = &r.memory_budget_shares;
        clamp_u32(
            "resources.memory_budget_shares",
            "structure",
            m.structure,
            1,
            1_000_000,
            "share",
        )?;
        clamp_u32(
            "resources.memory_budget_shares",
            "parts",
            m.parts,
            1,
            1_000_000,
            "share",
        )?;
        clamp_u32(
            "resources.memory_budget_shares",
            "sessions",
            m.sessions,
            1,
            1_000_000,
            "share",
        )?;
        let a = &r.allocator;
        clamp_u32(
            "resources.allocator",
            "purge_delay_ms",
            a.purge_delay_ms,
            0,
            60_000,
            "ms",
        )?;
        clamp_u32(
            "resources.allocator",
            "huge_pages_gib",
            a.huge_pages_gib,
            0,
            1024,
            "GiB",
        )?;

        let o = &self.observability;
        clamp_u64(
            "observability",
            "metrics_interval_ms",
            o.metrics_interval_ms,
            100,
            3_600_000,
            "ms",
        )?;
        clamp_u64(
            "observability",
            "slow_cursor_trace_ms",
            o.slow_cursor_trace_ms,
            0,
            3_600_000,
            "ms",
        )?;
        non_empty("observability", "log_dest", &o.log_dest)?;
        Ok(())
    }

    /// The Host's logging as this config fixes it (ARCHITECTURE §12.1):
    /// `observability.log_level` is the one level knob, `log_dest` is
    /// `stderr` or a file path, `log_format` and `log_rotation` the rest.
    pub fn logging_config(&self) -> Result<crate::logging::LoggingConfig, ConfigError> {
        use crate::logging::{LogDest, LogFormat, LoggingConfig, Rotation};
        let o = &self.observability;
        let level = match o.log_level {
            LogLevel::Trace => tracing::Level::TRACE,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Error => tracing::Level::ERROR,
        };
        let format = match o.log_format {
            self::LogFormat::Json => LogFormat::Json,
            self::LogFormat::Text => LogFormat::Text,
        };
        let rotation = match o.log_rotation {
            LogRotation::Hourly => Rotation::Hourly,
            LogRotation::Daily => Rotation::Daily,
        };
        let dest =
            if o.log_dest == "stderr" {
                LogDest::Stderr
            } else {
                let path = PathBuf::from(&o.log_dest);
                let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    err("parameter `observability.log_dest` names no file (use `stderr` or a path \
                         ending in a file name)")
                })?;
                let directory = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
                LogDest::File {
                    directory,
                    file_name,
                    rotation,
                }
            };
        Ok(LoggingConfig {
            level,
            format,
            dest,
        })
    }
}

/// Who a credential names (SPEC-02 §4: the pg_ident pattern) — the host's
/// identity map file (`auth.identity_map_path`):
///
/// ```toml
/// [uds]                  # a UDS peer's kernel credentials → subject
/// "1000" = "alice"       # by uid: every process of that user
/// "1001:4242" = "bob"    # by uid:pid: that process alone (it wins)
///
/// [certs]                # a client certificate's CN or SAN URI → subject
/// "alice" = "svc_alice"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityMap {
    #[serde(default)]
    pub uds: BTreeMap<String, String>,
    #[serde(default)]
    pub certs: BTreeMap<String, String>,
}

/// A map value names a subject, and a subject's name is a key (SPEC-01 §2;
/// SPEC-02 §12.48): any other value is a startup error naming the table.
fn subject_key(table: &str, subject: &str) -> Result<(), ConfigError> {
    lattice_schema::key::Key::parse(subject)
        .map(|_| ())
        .map_err(|e| {
            err(format!(
                "identity map: `[{table}]` names subject `{subject}`, which is not a key \
             (SPEC-01 §2): {e}"
            ))
        })
}

impl IdentityMap {
    /// Strict: a malformed document, an unknown table or key, a `[uds]` key
    /// that is not a `uid` or a `uid:pid`, or an empty subject is refused
    /// by name.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let map: Self = toml::from_str(text).map_err(|e| err(format!("identity map: {e}")))?;
        map.validate()?;
        Ok(map)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for (credential, subject) in &self.uds {
            let parts: Vec<&str> = credential.split(':').collect();
            let numbers = parts.iter().all(|part| part.parse::<u32>().is_ok());
            if !numbers || parts.is_empty() || parts.len() > 2 {
                return Err(err(format!(
                    "identity map: a `[uds]` key is a uid or a `uid:pid`, not `{credential}`"
                )));
            }
            subject_key("uds", subject)?;
        }
        for (credential, subject) in &self.certs {
            if credential.trim().is_empty() {
                return Err(err(
                    "identity map: a `[certs]` key is a certificate's CN or SAN URI",
                ));
            }
            subject_key("certs", subject)?;
        }
        Ok(())
    }
}
