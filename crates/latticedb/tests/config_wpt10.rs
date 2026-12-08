//! T-001 acceptance: SPEC-02 §10 config subsystem, WPT-10.3–10.6 at the
//! config level (wire-level behavior of 10.3/10.6 lands with M3; the
//! config-level invariants — strict keys, clamps, determinism, reload
//! classes — are fully asserted here as data outcomes, per the testing law).

use latticedb::config::autodetect::{DiskClass, HostSpecs, autodetect, autodetect_validated};
use latticedb::config::profiles::{
    ANALYTICS_TOML, DEV_TOML, LAPTOP_TOML, SERVER_TOML, load_profile,
};
use latticedb::config::{
    AllocatorBackend, HostConfig, HostGroup, LogFormat, LogLevel, LogRotation, SyncMethod, ThpMode,
    parse_config, reload::plan_reload,
};
use latticedb::logging::{LogDest, LogFormat as SinkFormat, Rotation};

/// Every scalar parameter of the tree, as `section.key`, from the serialized
/// config itself.
fn toml_keys(config: &HostConfig) -> Vec<String> {
    fn walk(value: &toml::Value, prefix: &str, out: &mut Vec<String>) {
        let toml::Value::Table(table) = value else {
            out.push(prefix.to_string());
            return;
        };
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            walk(value, &path, out);
        }
    }
    let mut out = Vec::new();
    walk(
        &toml::Value::try_from(config).expect("the config serializes"),
        "",
        &mut out,
    );
    out.sort();
    out
}

/// The inventory: every scalar parameter of the tree, by section. The reload
/// test asserts that hot ∪ restart covers exactly these — and that the count
/// is the serialized tree's.
const INVENTORY: usize = 65;

/// Inventory: legal-extreme config, every field at its clamp minimum.
/// MUST differ from [`extremes_max`] in every field (reload completeness).
fn extremes_min() -> HostConfig {
    HostConfig {
        host: HostGroup {
            data_dir: "/var/lib/latticedb".into(),
        },
        network: latticedb::config::NetworkConfig {
            max_frame_bytes: 1024,
            credit_frames: 1,
            credit_bytes: 4096,
            keepalive_interval_ms: 100,
            keepalive_misses: 1,
            resume_ttl_s: 1,
            cursor_idle_ttl_s: 1,
            session_cap_per_subject: 1,
            listen_backlog: 1,
            cursor_window_rows: 0,
            cursor_window_bytes: 4096,
            listen_uds: "min.sock".into(),
            listen_tcp: String::new(),
            listen_admin: String::new(),
            session_target: 1,
            kernel_queue_bound: 1,
            proxy_protocol: false,
        },
        auth: latticedb::config::AuthConfig {
            policy_table_path: "min-policies.toml".into(),
            verifier_path: "min-secrets.toml".into(),
            failure_cooldown_ms: 0,
            failure_threshold: 1,
            identity_map_path: "min-identity.toml".into(),
            tls_cert_file: String::new(),
            tls_key_file: String::new(),
            tls_ca_file: String::new(),
        },
        engine: latticedb::config::EngineConfig {
            worklist_batch_depth: 1,
            timer_wheel_tick_ms: 1,
            stall_grace_ms: 0,
            propagation_queue_cap: 1,
            watch_buffer_events: 16,
            node_read_preview_cells: 1,
        },
        storage: latticedb::config::StorageConfig {
            group_commit_window_ms: 0,
            sync_method: SyncMethod::Fdatasync,
            crc_block_bytes: 4096,
            part_target_bytes: 1_048_576,
            merge_max_parts: 2,
            merge_staging_bytes: 1_048_576,
            arena_structure_bytes: 1_048_576,
            arena_parts_bytes: 2_097_152,
            arena_sessions_bytes: 3_145_728,
            journal_max_segment_bytes: 1_048_576,
            journal_max_record_bytes: 65_536,
            checkpoint_journal_bytes: 0,
            reader_grace_s: 0,
            zstd_level: 1,
            zstd_min_part_bytes: 0,
        },
        resources: latticedb::config::ResourcesConfig {
            worker_threads: 1,
            admin_threads: 1,
            sequencer_queue_depth: 16,
            merge_pool_threads: 0,
            memory_budget_shares: latticedb::config::MemoryShares {
                structure: 1,
                parts: 2,
                sessions: 3,
            },
            allocator: latticedb::config::AllocatorConfig {
                backend: AllocatorBackend::System,
                purge_delay_ms: 0,
                allow_thp: ThpMode::Off,
                huge_pages_gib: 0,
                eager_commit: false,
            },
        },
        observability: latticedb::config::ObservabilityConfig {
            metrics_interval_ms: 100,
            log_level: LogLevel::Trace,
            slow_cursor_trace_ms: 0,
            log_dest: "stderr".into(),
            log_format: LogFormat::Text,
            log_rotation: LogRotation::Hourly,
        },
    }
}

/// Inventory: legal-extreme config, every field at its clamp maximum.
fn extremes_max() -> HostConfig {
    HostConfig {
        host: HostGroup {
            data_dir: "/srv/latticedb".into(),
        },
        network: latticedb::config::NetworkConfig {
            max_frame_bytes: 64 * 1024 * 1024,
            credit_frames: 1_048_576,
            credit_bytes: 1024 * 1024 * 1024,
            keepalive_interval_ms: 3_600_000,
            keepalive_misses: 100,
            resume_ttl_s: 86_400,
            cursor_idle_ttl_s: 86_400,
            session_cap_per_subject: 65_535,
            listen_backlog: 32_767,
            cursor_window_rows: 16_777_216,
            cursor_window_bytes: 1024 * 1024 * 1024,
            listen_uds: "max.sock".into(),
            listen_tcp: "127.0.0.1:65535".into(),
            listen_admin: "127.0.0.1:65535".into(),
            session_target: 1_048_576,
            kernel_queue_bound: 1_048_576,
            proxy_protocol: true,
        },
        auth: latticedb::config::AuthConfig {
            policy_table_path: "max-policies.toml".into(),
            verifier_path: "max-secrets.toml".into(),
            failure_cooldown_ms: 3_600_000,
            failure_threshold: 1000,
            identity_map_path: "max-identity.toml".into(),
            tls_cert_file: "max-cert.pem".into(),
            tls_key_file: "max-key.pem".into(),
            tls_ca_file: "max-ca.pem".into(),
        },
        engine: latticedb::config::EngineConfig {
            worklist_batch_depth: 1_048_576,
            timer_wheel_tick_ms: 1_000,
            stall_grace_ms: 3_600_000,
            propagation_queue_cap: 16_777_216,
            watch_buffer_events: 16_777_216,
            node_read_preview_cells: 1024,
        },
        storage: latticedb::config::StorageConfig {
            group_commit_window_ms: 1_000,
            sync_method: SyncMethod::OpenSync,
            crc_block_bytes: 1_048_576,
            part_target_bytes: 16 * 1024 * 1024 * 1024,
            merge_max_parts: 10_000,
            merge_staging_bytes: 256 * 1024 * 1024 * 1024,
            arena_structure_bytes: 1024 * 1024 * 1024 * 1024,
            arena_parts_bytes: 512 * 1024 * 1024 * 1024,
            arena_sessions_bytes: 128 * 1024 * 1024 * 1024,
            journal_max_segment_bytes: 64 * 1024 * 1024 * 1024,
            journal_max_record_bytes: 67_108_864,
            checkpoint_journal_bytes: 1024 * 1024 * 1024 * 1024,
            reader_grace_s: 86_400,
            zstd_level: 19,
            zstd_min_part_bytes: 1024 * 1024 * 1024,
        },
        resources: latticedb::config::ResourcesConfig {
            worker_threads: 1024,
            admin_threads: 1024,
            sequencer_queue_depth: 16_777_216,
            merge_pool_threads: 256,
            memory_budget_shares: latticedb::config::MemoryShares {
                structure: 1_000_000,
                parts: 999_999,
                sessions: 999_998,
            },
            allocator: latticedb::config::AllocatorConfig {
                backend: AllocatorBackend::Mimalloc,
                purge_delay_ms: 60_000,
                allow_thp: ThpMode::Full,
                huge_pages_gib: 1024,
                eager_commit: true,
            },
        },
        observability: latticedb::config::ObservabilityConfig {
            metrics_interval_ms: 3_600_000,
            log_level: LogLevel::Error,
            slow_cursor_trace_ms: 3_600_000,
            log_dest: "/var/log/latticedb/latticedb.log".into(),
            log_format: LogFormat::Json,
            log_rotation: LogRotation::Daily,
        },
    }
}

/// All shipped profiles parse+validate and are pairwise distinct (§10).
#[test]
fn profiles_load_and_differ() {
    for (name, text) in [
        ("dev", DEV_TOML),
        ("laptop", LAPTOP_TOML),
        ("server", SERVER_TOML),
        ("analytics", ANALYTICS_TOML),
    ] {
        let cfg = load_profile(name).unwrap_or_else(|e| panic!("profile {name} must load: {e}"));
        let reparsed =
            parse_config(text).unwrap_or_else(|e| panic!("profile {name} text must parse: {e}"));
        assert_eq!(cfg, reparsed, "profile {name} round-trips");
    }
    let set = [DEV_TOML, LAPTOP_TOML, SERVER_TOML, ANALYTICS_TOML];
    for i in 0..set.len() {
        for j in (i + 1)..set.len() {
            assert_ne!(set[i], set[j], "profiles {i} and {j} must differ");
        }
    }
}

/// SPEC-02 §12.49 (DEC-49 D3): a profile IS the system layout's configuration —
/// it names the FHS's places absolutely — and `host.data_dir` is required and
/// non-empty like every key; `config autodetect` writes the same places.
#[test]
fn a_profile_is_the_system_layout_and_names_its_data() {
    for name in ["dev", "laptop", "server", "analytics"] {
        let cfg = load_profile(name).unwrap_or_else(|e| panic!("profile {name}: {e}"));
        assert_eq!(
            cfg.host.data_dir, "/var/lib/latticedb",
            "{name}: the data directory"
        );
        assert_eq!(
            cfg.network.listen_uds, "/run/latticedb/latticedb.sock",
            "{name}"
        );
        assert_eq!(
            cfg.auth.policy_table_path, "/etc/latticedb/policies.toml",
            "{name}"
        );
        assert_eq!(
            cfg.auth.identity_map_path, "/etc/latticedb/identity.toml",
            "{name}"
        );
        assert_eq!(
            cfg.auth.verifier_path, "/var/lib/latticedb/secrets.toml",
            "{name}"
        );
        assert_eq!(
            cfg.observability.log_dest, "stderr",
            "{name}: no file by default"
        );
    }
    let generated = autodetect(&HostSpecs {
        cpu_cores: 8,
        ram_gib: 16,
        disk_class: DiskClass::Nvme,
    })
    .expect("autodetect");
    let cfg = parse_config(&generated).expect("the generated set parses");
    assert_eq!(cfg.host.data_dir, "/var/lib/latticedb");
    assert_eq!(cfg.network.listen_uds, "/run/latticedb/latticedb.sock");
    let empty = DEV_TOML.replace("data_dir = \"/var/lib/latticedb\"", "data_dir = \"\"");
    let e = parse_config(&empty).expect_err("an empty data directory is no path");
    assert!(
        e.message.contains("host.data_dir") && e.message.contains("non-empty"),
        "{}",
        e.message
    );
    let gone = DEV_TOML.replace("data_dir = \"/var/lib/latticedb\"\n", "");
    let e = parse_config(&gone).expect_err("the key is required");
    assert!(
        e.message.contains("missing field `data_dir`"),
        "{}",
        e.message
    );
}

/// WPT-10.5: typo'd key / unknown section / missing section / out-of-clamp
/// value are all startup errors naming key and section; no silent defaults.
#[test]
fn wpt_10_5_strict_validation() {
    let typo = DEV_TOML.replace("keepalive_interval_ms", "keepaliev");
    let e = parse_config(&typo).expect_err("typo'd key must fail startup");
    assert!(
        e.message.contains("keepaliev"),
        "must name the key: {}",
        e.message
    );
    assert!(
        e.message.contains("network"),
        "must name the section: {}",
        e.message
    );

    let unknown_section = format!("{DEV_TOML}\n[resourcess]\nworker_threads = 4\n");
    let e = parse_config(&unknown_section).expect_err("unknown section must fail");
    assert!(
        e.message.contains("resourcess"),
        "must name the section: {}",
        e.message
    );

    let missing = DEV_TOML
        .split("[observability]")
        .next()
        .expect("dev profile has an observability section")
        .to_string();
    let e = parse_config(&missing).expect_err("missing section must fail");
    assert!(
        e.message.contains("observability"),
        "must name the missing section: {}",
        e.message
    );

    let over_clamp = DEV_TOML.replace(
        "max_frame_bytes = 1048576",
        "max_frame_bytes = 999999999999",
    );
    let e = parse_config(&over_clamp).expect_err("out-of-clamp value must fail");
    assert!(
        e.message.contains("max_frame_bytes"),
        "must name the key: {}",
        e.message
    );
    assert!(
        e.message.contains("safety clamp"),
        "must name the clamp: {}",
        e.message
    );
}

/// WPT-10.4: same host specs ⇒ byte-identical generated sets across runs;
/// divergent hosts ⇒ different sets; generated sets pass strict validation.
#[test]
fn wpt_10_4_autodetect_determinism() {
    let small = HostSpecs {
        cpu_cores: 4,
        ram_gib: 8,
        disk_class: DiskClass::Hdd,
    };
    let a1 = autodetect(&small).expect("autodetect must succeed");
    let a2 = autodetect(&small).expect("autodetect must succeed");
    let a3 = autodetect(&small).expect("autodetect must succeed");
    assert_eq!(a1, a2, "same specs ⇒ byte-identical output");
    assert_eq!(a2, a3, "same specs ⇒ byte-identical output");

    let cfg = autodetect_validated(&small).expect("generated set must pass strict validation");
    assert_eq!(
        cfg.resources.worker_threads, 4,
        "workers derive from cpu_cores"
    );
    assert_eq!(
        cfg.storage.group_commit_window_ms, 20,
        "Hdd ⇒ conservative commit window"
    );

    let large = HostSpecs {
        cpu_cores: 64,
        ram_gib: 512,
        disk_class: DiskClass::Nvme,
    };
    let b = autodetect(&large).expect("autodetect must succeed");
    assert_ne!(a1, b, "divergent hosts ⇒ different sets");
    let cfg_b = autodetect_validated(&large).expect("generated set must pass strict validation");
    assert_eq!(cfg_b.resources.worker_threads, 64);
    assert_eq!(
        cfg_b.storage.group_commit_window_ms, 1,
        "Nvme ⇒ tight commit window"
    );
    assert!(
        cfg_b.storage.arena_parts_bytes > cfg.storage.arena_parts_bytes,
        "more RAM ⇒ larger parts arena"
    );
}

/// WPT-10.3 (config level): every tunable set to a legal extreme (tiny/large)
/// parses, validates, and round-trips byte-exactly through TOML — zero value
/// divergence. Full behavioral equivalence (journal-level) is the M3
/// integration variant.
#[test]
fn wpt_10_3_legal_extremes_roundtrip() {
    for (label, cfg) in [("min", extremes_min()), ("max", extremes_max())] {
        let text = toml::to_string(&cfg).expect("serialize extremes");
        let parsed =
            parse_config(&text).unwrap_or_else(|e| panic!("{label} extremes must validate: {e}"));
        assert_eq!(
            parsed, cfg,
            "{label} extremes must round-trip with zero divergence"
        );
    }

    let over = extremes_max();
    let mut broken = over.clone();
    broken.network.credit_frames = 1_048_577; // one past the clamp
    let text = toml::to_string(&broken).expect("serialize");
    let e = parse_config(&text).expect_err("beyond-clamp value must be rejected");
    assert!(e.message.contains("credit_frames"), "{}", e.message);
}

/// WPT-10.6 (config level): reload applies the documented safe class live
/// (keepalive, cooldown, credit caps, metrics, log level, trace threshold);
/// `max_frame` and everything else is restart-required and untouched until
/// restart. Completeness: with all 58 parameters differing, every one is
/// classified exactly once (hot ∪ restart = the full tree, no drift).
#[test]
fn wpt_10_6_hot_reload_classes() {
    let mut live = extremes_min();
    let next = extremes_max();
    let before = live.clone();

    let outcome = plan_reload(&mut live, &next);

    let applied_expected: Vec<String> = [
        "network.credit_frames",
        "network.credit_bytes",
        "network.keepalive_interval_ms",
        "network.keepalive_misses",
        "auth.failure_cooldown_ms",
        "observability.metrics_interval_ms",
        "observability.log_level",
        "observability.slow_cursor_trace_ms",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(
        outcome.applied, applied_expected,
        "safe class applied, in field order"
    );

    // Live config: hot fields now equal `next`; restart-required unchanged.
    assert_eq!(live.network.credit_frames, next.network.credit_frames);
    assert_eq!(
        live.network.keepalive_interval_ms,
        next.network.keepalive_interval_ms
    );
    assert_eq!(live.observability.log_level, next.observability.log_level);
    assert_eq!(live.auth.failure_cooldown_ms, next.auth.failure_cooldown_ms);
    assert_eq!(
        live.network.max_frame_bytes, before.network.max_frame_bytes,
        "max_frame NOT applied"
    );
    assert_eq!(
        live.resources.worker_threads, before.resources.worker_threads,
        "workers NOT applied"
    );
    assert_eq!(
        live.storage.sync_method, before.storage.sync_method,
        "sync_method NOT applied"
    );

    // Completeness / anti-drift: hot ∪ restart covers every parameter once
    // — against the tree itself, serialized: the inventory cannot drift from
    // the struct (2026-12-01: two parameters were added and the hand-kept
    // count had to be corrected twice in one afternoon).
    let mut all = outcome.applied.clone();
    all.extend(outcome.restart_required.iter().cloned());
    all.sort();
    all.dedup();
    let tree = toml_keys(&next);
    assert_eq!(tree.len(), INVENTORY, "the inventory is the tree");
    assert_eq!(
        all,
        tree,
        "every parameter classified exactly once: {:?}",
        tree.iter().filter(|k| !all.contains(k)).collect::<Vec<_>>()
    );
    assert_eq!(
        outcome.restart_required.len(),
        INVENTORY - 8,
        "all restart-required keys listed (everything but the 8 hot keys)"
    );
    for key in [
        "network.cursor_window_rows",
        "network.cursor_window_bytes",
        "network.listen_uds",
        "network.listen_tcp",
        "network.listen_admin",
        "network.session_target",
        "network.kernel_queue_bound",
        "auth.failure_threshold",
        "engine.watch_buffer_events",
        "engine.node_read_preview_cells",
        "storage.journal_max_segment_bytes",
        "storage.journal_max_record_bytes",
        "storage.checkpoint_journal_bytes",
        "storage.reader_grace_s",
        "storage.zstd_level",
        "storage.zstd_min_part_bytes",
        "resources.admin_threads",
        "observability.log_dest",
        "observability.log_format",
        "observability.log_rotation",
    ] {
        assert!(
            outcome.restart_required.contains(&key.to_string()),
            "{key} is read when a database or the subscriber is opened — restart-required"
        );
    }
    assert!(
        outcome.restart_required.iter().all(|k| k.contains('.')),
        "restart keys are section.key paths"
    );
}

/// Reload with an identical config is a no-op on data, not on types.
#[test]
fn reload_identical_is_noop() {
    let mut live = load_profile("dev").expect("dev loads");
    let snapshot = live.clone();
    let outcome = plan_reload(&mut live, &snapshot);
    assert!(outcome.applied.is_empty() && outcome.restart_required.is_empty());
    assert_eq!(live, snapshot);
}

/// ED-31: the config fixes the log subscriber (ARCHITECTURE §12.1) — the
/// level, the format, the destination and its rotation; a destination
/// without a file name is refused by key.
#[test]
fn logging_config_comes_from_the_config() {
    let dev = load_profile("dev").expect("dev");
    let logging = dev.logging_config().expect("maps");
    assert_eq!(logging.level, tracing::Level::INFO);
    assert_eq!(logging.format, SinkFormat::Text, "dev reads text");
    assert_eq!(logging.dest, LogDest::Stderr, "twelve-factor default");

    let server = load_profile("server").expect("server");
    let logging = server.logging_config().expect("maps");
    assert_eq!(logging.level, tracing::Level::WARN);
    assert_eq!(
        logging.format,
        SinkFormat::Json,
        "JSON lines are the default"
    );

    let mut file = dev.clone();
    file.observability.log_dest = "/var/log/latticedb/latticedb.log".into();
    file.observability.log_rotation = LogRotation::Hourly;
    file.observability.log_level = LogLevel::Error;
    file.observability.log_format = LogFormat::Json;
    let logging = file.logging_config().expect("maps");
    assert_eq!(
        logging.dest,
        LogDest::File {
            directory: "/var/log/latticedb".into(),
            file_name: "latticedb.log".into(),
            rotation: Rotation::Hourly,
        }
    );
    assert_eq!(logging.level, tracing::Level::ERROR);
    assert_eq!(logging.format, SinkFormat::Json);

    file.observability.log_dest = "latticedb.log".into();
    assert_eq!(
        file.logging_config().expect("maps").dest,
        LogDest::File {
            directory: ".".into(),
            file_name: "latticedb.log".into(),
            rotation: Rotation::Hourly,
        },
        "a bare file name lives in the working directory"
    );
    file.observability.log_dest = "/".into();
    let err = file.logging_config().expect_err("no file name");
    assert!(
        err.message.contains("observability.log_dest"),
        "{}",
        err.message
    );
}

/// SPEC-02 §10 names `latticedb config autodetect`: the Host binary takes the
/// verb form. `config validate` is the strict parse — a typo'd key fails the
/// process naming the key (WPT-10.5, on the real binary).
#[test]
fn the_host_binary_takes_the_config_verbs() {
    let out = |args: &[&str]| {
        // Through the evidence recorder (TASKS.md T-509).
        let mut argv = vec![env!("CARGO_BIN_EXE_latticedb").to_string()];
        argv.extend(args.iter().map(|arg| (*arg).to_string()));
        let out = latticedb_tests::evidence::output(&argv, |command| command.output())
            .expect("binary spawns");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, stdout, _) = out(&["config", "autodetect"]);
    assert_eq!(code, 0);
    let detected = parse_config(&stdout).expect("autodetect output is a valid config");
    assert_eq!(
        detected.resources.worker_threads,
        std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1)
            .clamp(1, 1024),
        "workers derive from this host's CPUs"
    );

    let dir = std::env::temp_dir().join(format!("latticedb-config-verb-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let good = dir.join("good.toml");
    std::fs::write(&good, DEV_TOML).expect("write");
    let (code, stdout, stderr) = out(&["config", "validate", good.to_str().expect("utf8")]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("config OK"), "{stdout}");

    let bad = dir.join("bad.toml");
    std::fs::write(&bad, DEV_TOML.replace("keepalive_interval_ms", "keepaliev")).expect("write");
    let (code, stdout, stderr) = out(&["config", "validate", bad.to_str().expect("utf8")]);
    assert_eq!(code, 1, "a typo'd key fails startup: {stdout}");
    assert!(
        stderr.contains("keepaliev") && stderr.contains("network"),
        "{stderr}"
    );
    assert!(stderr.contains("config INVALID"), "{stderr}");
    assert!(
        stdout.is_empty(),
        "a failure writes nothing to stdout: {stdout}"
    );

    let (code, stdout, _) = out(&["--config", "x.toml"]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("usage") && stdout.contains("config validate"),
        "one form: the verb: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Host binary, through the evidence recorder (TASKS.md T-509).
fn host(args: &[&str]) -> (i32, String, String) {
    let mut argv = vec![env!("CARGO_BIN_EXE_latticedb").to_string()];
    argv.extend(args.iter().map(|arg| (*arg).to_string()));
    let out = latticedb_tests::evidence::output(&argv, |command| command.output())
        .expect("the Host binary spawns");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// The `[observability]` table of a profile's file, complete.
fn observability_of(profile: &str) -> String {
    let start = profile
        .find("[observability]")
        .expect("a profile has the table");
    profile[start..].to_string()
}

/// T-521 (the audit's F2, BACKLOG ED-74): `latticedb config show <profile>`
/// prints a profile as the TOML of a `--config` file — every key, and
/// reading back as the same configuration — for each of the four; a name
/// that is no profile is refused with the four that are.
#[test]
fn config_show_prints_a_profile_as_a_file_that_reads_back() {
    for name in ["dev", "laptop", "server", "analytics"] {
        let (code, stdout, stderr) = host(&["config", "show", name]);
        assert_eq!(code, 0, "{name}: {stderr}");
        assert!(
            stdout
                .lines()
                .next()
                .is_some_and(|first| first.starts_with("# latticedb config show")),
            "{name}: {stdout}"
        );
        let tables = |text: &str| text.lines().filter(|line| line.starts_with('[')).count();
        assert_eq!(tables(&stdout), 9, "{name}: every table is in the file");
        let shown = parse_config(&stdout).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(shown, load_profile(name).expect("the profile"), "{name}");
        let keys = toml_keys(&shown);
        assert_eq!(keys.len(), INVENTORY, "{name}: every key is in the file");
    }
    let (code, stdout, stderr) = host(&["config", "show", "production"]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("unknown profile `production`")
            && stderr.contains("dev, laptop, server, analytics"),
        "{stderr}"
    );
    let (code, usage, _) = host(&[]);
    assert_eq!(code, 0);
    assert!(usage.contains("config show <profile>"), "{usage}");
    let (code, stdout, _) = host(&["config", "show"]);
    assert!(
        code == 0 && stdout.contains("config show <profile>"),
        "the usage: {stdout}"
    );
}

/// T-521 (the audit's F2): an error names the place its key is in. A
/// top-level table that is missing was reported in the section of whatever
/// table opened the file (WPT-10.5: the key AND its section).
#[test]
fn an_error_names_the_place_of_its_key() {
    let at_top = "missing field `host` (at the top level: the file has no `[host]` table)";
    // The audit's file: complete tables, and not `network` — the table that
    // opens the file is not the section a top-level key belongs to.
    let observability = observability_of(DEV_TOML);
    let auth = DEV_TOML
        [DEV_TOML.find("[auth]").expect("auth")..DEV_TOML.find("[engine]").expect("engine")]
        .to_string();
    for text in [
        observability.clone(),
        format!("{auth}{observability}"),
        String::new(),
        String::from("# a comment, and nothing else\n"),
        format!("\n\n{observability}"),
    ] {
        let err = parse_config(&text).expect_err("no network");
        assert_eq!(err.message, at_top, "{text:?}");
    }
    // A key missing inside a table: that table — whichever it is.
    for (key, section) in [
        ("credit_frames", "network"),
        ("verifier_path", "auth"),
        ("purge_delay_ms", "resources.allocator"),
    ] {
        let line = DEV_TOML
            .lines()
            .find(|line| line.starts_with(&format!("{key} =")))
            .expect("the key is in the profile");
        let without = DEV_TOML
            .lines()
            .filter(|l| *l != line)
            .collect::<Vec<_>>()
            .join("\n");
        let err = parse_config(&without).expect_err("a key is missing");
        assert_eq!(
            err.message,
            format!("missing field `{key}` (in section `[{section}]`)"),
            "{key}"
        );
    }
    let err = parse_config(&DEV_TOML.replace("parts = 4\n", ""))
        .expect_err("a key of a nested table is missing");
    assert_eq!(
        err.message,
        "missing field `parts` (in section `[resources.memory_budget_shares]`)"
    );
    // A key that is not known, a value of the wrong type: the section they sit in.
    let err = parse_config("[network]\nmax_frame_byte = 1\n").expect_err("typo");
    assert!(
        err.message.starts_with("unknown field `max_frame_byte`")
            && err.message.ends_with("(in section `[network]`)"),
        "{}",
        err.message
    );
    let err = parse_config("[network]\nkeepalive_misses = \"3\"\n").expect_err("type");
    assert!(
        err.message.starts_with("invalid type: string \"3\"")
            && err.message.ends_with("(in section `[network]`)"),
        "{}",
        err.message
    );
    let err = parse_config("foo = 1\n").expect_err("root key");
    assert!(
        err.message.starts_with("unknown field `foo`")
            && err.message.ends_with("(at the top level)"),
        "{}",
        err.message
    );
    // A table that is not known is named as the table it claims to be.
    let err = parse_config("[networ]\nmax_frame_bytes = 1\n").expect_err("typo'd table");
    assert!(
        err.message.starts_with("unknown field `networ`")
            && err
                .message
                .ends_with("(the table header `[networ]`: not a top-level table)"),
        "{}",
        err.message
    );
    let err = parse_config("[[rules]]\nlistener = \"x\"\n").expect_err("an array of tables");
    assert!(
        err.message.starts_with("unknown field `rules`")
            && err
                .message
                .ends_with("(the table header `[rules]`: not a top-level table)"),
        "{}",
        err.message
    );
    let err =
        parse_config("[resources.allocatr]\nbackend = \"mimalloc\"\n").expect_err("typo'd table");
    assert!(
        err.message
            .ends_with("(the table header `[resources.allocatr]`: not a table of `[resources]`)"),
        "{}",
        err.message
    );
}

/// T-521: the example that ships is the `dev` profile with two lines changed
/// — where the log goes, and its format — and the Host binary accepts it.
#[test]
fn the_shipped_example_is_the_dev_profile_with_a_file_log() {
    let path = repo_root().join("examples").join("audit-log.toml");
    let text = std::fs::read_to_string(&path).expect("examples/audit-log.toml ships");
    let mut example = parse_config(&text).expect("the example is a valid host config");
    assert_eq!(
        (
            example.observability.log_dest.as_str(),
            example.observability.log_format
        ),
        ("/var/log/latticedb/latticedb.log", LogFormat::Json),
        "the log is a file in the FHS's place, as JSON"
    );
    example.observability.log_dest = "stderr".into();
    example.observability.log_format = LogFormat::Text;
    assert_eq!(
        example,
        load_profile("dev").expect("dev"),
        "two lines differ, no more"
    );
    assert!(
        text.contains("# Every key is required"),
        "the example says a file has no defaults"
    );

    let (code, stdout, stderr) = host(&["config", "validate", path.to_str().expect("utf8")]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("config OK"), "{stdout}");
}

/// The listener's parameters (T-319; SPEC-02 §12.26): the UDS socket is
/// required, the TCP listener is an address or absent, the session target is
/// clamped — every refusal names its key; and the profiles carry §12.26's
/// targets.
#[test]
fn listener_parameters_are_strict_and_the_profiles_carry_the_targets() {
    for (line, replacement, needle) in [
        (
            "listen_tcp = \"\"",
            "listen_tcp = \"not an address\"",
            "network.listen_tcp",
        ),
        (
            "listen_uds = \"/run/latticedb/latticedb.sock\"",
            "listen_uds = \"\"",
            "network.listen_uds",
        ),
        (
            "session_target = 64",
            "session_target = 0",
            "network.session_target",
        ),
        (
            "session_target = 64",
            "session_target = 1048577",
            "network.session_target",
        ),
        (
            "listen_admin = \"\"",
            "listen_admin = \"not an address\"",
            "network.listen_admin",
        ),
        (
            "admin_threads = 1",
            "admin_threads = 0",
            "resources.admin_threads",
        ),
        (
            "admin_threads = 1",
            "admin_threads = 1025",
            "resources.admin_threads",
        ),
    ] {
        let text = DEV_TOML.replacen(line, replacement, 1);
        assert_ne!(text, DEV_TOML, "{line} is in the dev profile");
        let e = parse_config(&text).expect_err("a bad listener parameter is refused");
        assert!(e.message.contains(needle), "{needle}: {}", e.message);
    }
    let tcp = DEV_TOML.replacen("listen_tcp = \"\"", "listen_tcp = \"127.0.0.1:5432\"", 1);
    let cfg = parse_config(&tcp).expect("an address is accepted");
    assert_eq!(cfg.network.listen_tcp, "127.0.0.1:5432");
    // The admin listener (§11, §12.41): absent in every profile, an address
    // when named — with its runtime threads inside the clamp.
    let admin = DEV_TOML.replacen(
        "listen_admin = \"\"",
        "listen_admin = \"127.0.0.1:5051\"",
        1,
    );
    let cfg = parse_config(&admin).expect("an admin address is accepted");
    assert_eq!(cfg.network.listen_admin, "127.0.0.1:5051");

    for (profile, target) in [
        ("dev", 64),
        ("laptop", 256),
        ("server", 2048),
        ("analytics", 512),
    ] {
        let cfg = load_profile(profile).expect("profile");
        assert_eq!(cfg.network.session_target, target, "{profile}");
        assert!(!cfg.network.listen_uds.is_empty(), "{profile}");
        assert!(
            cfg.network.listen_admin.is_empty(),
            "{profile}: no admin listener by default"
        );
        assert!(
            (1..=1024).contains(&cfg.resources.admin_threads),
            "{profile}"
        );
    }
}

/// The identity map (SPEC-02 §4, the pg_ident pattern): strict — a `[uds]`
/// key is a uid or a `uid:pid`, an empty subject is refused, an unknown
/// table is refused; each refusal names the file.
#[test]
fn the_identity_map_is_strict() {
    use latticedb::config::IdentityMap;
    let ok = IdentityMap::parse(
        "[uds]\n\"1000\" = \"alice\"\n\"1001:4242\" = \"bob\"\n[certs]\n\"alice\" = \"svc_alice\"\n",
    )
    .expect("a well-formed map");
    assert_eq!(ok.uds.get("1000").map(String::as_str), Some("alice"));
    assert_eq!(ok.uds.get("1001:4242").map(String::as_str), Some("bob"));
    assert_eq!(ok.certs.get("alice").map(String::as_str), Some("svc_alice"));
    assert_eq!(
        IdentityMap::parse("").expect("an empty map"),
        IdentityMap::default()
    );

    for (text, needle) in [
        ("[uds]\n\"alice\" = \"svc\"\n", "uid"),
        ("[uds]\n\"1000:\" = \"svc\"\n", "uid"),
        ("[uds]\n\"1000:1:2\" = \"svc\"\n", "uid"),
        ("[uds]\n\"1000\" = \"\"\n", "identity map"),
        ("[certs]\n\"\" = \"svc\"\n", "certificate"),
        // SPEC-02 §12.48: a map value names a subject, and a subject's name
        // is a key — the table, the value and the grammar are named.
        (
            "[uds]\n\"1000\" = \"Bad Name\"\n",
            "`[uds]` names subject `Bad Name`, which is not a key",
        ),
        (
            "[certs]\n\"alice\" = \"svc.alice\"\n",
            "`[certs]` names subject `svc.alice`, which is not a key",
        ),
        ("[users]\n\"1000\" = \"svc\"\n", "identity map"),
        (
            "[uds]\n1000 = \"svc\"\n[certs]\n\"a\" = \"b\"\n[extra]\n",
            "identity map",
        ),
    ] {
        let e = IdentityMap::parse(text).expect_err("refused");
        assert!(e.message.contains(needle), "{needle:?} in: {}", e.message);
    }
}

/// SPEC-02 §12.25 (T-402): the TLS files are named together — a
/// certificate without its key, a key without its certificate, client CAs
/// without either — is a startup error naming the key that is missing; the
/// profiles carry no TLS and no PROXY v2 by default, and the new keys are
/// restart-required on reload.
#[test]
fn the_tls_files_are_named_together() {
    let dev = parse_config(DEV_TOML).expect("the dev profile");
    assert!(
        dev.auth.tls_cert_file.is_empty()
            && dev.auth.tls_key_file.is_empty()
            && dev.auth.tls_ca_file.is_empty(),
        "no TLS by default"
    );
    assert!(!dev.network.proxy_protocol, "no PROXY v2 by default");

    let set = |cert: &str, key: &str, ca: &str| {
        parse_config(
            &DEV_TOML
                .replace(
                    "tls_cert_file = \"\"",
                    &format!("tls_cert_file = \"{cert}\""),
                )
                .replace("tls_key_file = \"\"", &format!("tls_key_file = \"{key}\""))
                .replace("tls_ca_file = \"\"", &format!("tls_ca_file = \"{ca}\"")),
        )
    };
    for (cert, key, ca, missing) in [
        ("cert.pem", "", "", "auth.tls_key_file"),
        ("", "key.pem", "", "auth.tls_cert_file"),
        ("", "", "ca.pem", "auth.tls_ca_file"),
    ] {
        let e = set(cert, key, ca).expect_err("the keys are named together");
        assert!(
            e.message.contains(missing),
            "names the missing key: {}",
            e.message
        );
    }
    let both = set("cert.pem", "key.pem", "").expect("a certificate and its key");
    assert_eq!(both.auth.tls_cert_file, "cert.pem");
    assert!(both.auth.tls_ca_file.is_empty(), "client CAs stay optional");
    let all = set("cert.pem", "key.pem", "ca.pem").expect("with client CAs");
    assert_eq!(all.auth.tls_ca_file, "ca.pem");

    // Restart-required on reload: the files and the PROXY v2 switch.
    let mut live = all.clone();
    live.network.proxy_protocol = false;
    let mut next = live.clone();
    next.auth.tls_ca_file = "other-ca.pem".into();
    next.network.proxy_protocol = true;
    let outcome = plan_reload(&mut live, &next);
    assert!(outcome.applied.is_empty(), "nothing of TLS is hot");
    assert_eq!(
        outcome.restart_required,
        vec![
            "network.proxy_protocol".to_string(),
            "auth.tls_ca_file".to_string()
        ],
        "listed for a restart, in the config's order"
    );
    assert!(!live.network.proxy_protocol, "not applied");
}
