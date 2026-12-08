"""T-517 (reworked) mutants: where LatticeDB lives (SPEC-02 §12.49, DEC-49).

L — the layout (roots, the socket's places, the runtime directory, root);
C — the configuration (the profile's absolute places, `host.data_dir`, the one rule);
F — finding the configuration and the data (the search order, the file beside the data);
I — `init` (the forms, the roots, the two-root cleanup);
S — `serve` (the socket's refusals, the pid file, the root refusal);
T — the tool (`--dir` alone, the pair, the log line).
"""

UNIT_LAYOUT = ["cargo", "test", "-p", "latticedb", "--lib", "layout::"]
UNIT_LOCATE = ["cargo", "test", "-p", "latticedb", "--lib", "locate::"]
UNIT_INIT = ["cargo", "test", "-p", "latticedb", "--lib", "init::"]
CFG = ["cargo", "test", "-p", "latticedb", "--test", "config_wpt10", "a_profile"]
PORTABLE = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "the_portable"]
USER = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "a_user_layout"]
SYSTEM = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "the_system"]
STRAY = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "a_stray_file"]
CLEANUP = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "a_failure_after"]
SERVE_REF = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "serve_refuses"]
CLI_LAYOUT = ["cargo", "test", "-p", "latticedb-cli", "--test", "layout"]

LAYOUT = "crates/latticedb/src/layout.rs"
INIT = "crates/latticedb/src/init.rs"
LOCATE = "crates/latticedb/src/locate.rs"
CONFIG = "crates/latticedb/src/config/mod.rs"
SERVE = "crates/latticedb/src/host_serve.rs"
PROFILE = "crates/latticedb/profiles/dev.toml"

# Retired as equivalent, 2026-12-08: C07 — `PathBuf::join` with an absolute path
# replaces the base, so the `is_absolute` branch of `resolve` changes nothing
# (`base.join("/x") == "/x"`). Not testable unprivileged, recorded in
# tools/test-evidence/gaps.toml: I09 — `check_dir`'s ownership refusal needs a
# directory owned by another user; the root refusal (`init`/`serve` as root).
MUTANTS = [
    # -- the layout -----------------------------------------------------------------
    ("L01", LAYOUT, 'pub const SYSTEM_DATA_DIR: &str = "/var/lib/latticedb";', 'pub const SYSTEM_DATA_DIR: &str = "/var/lib/latticedb/data";', UNIT_LAYOUT),
    ("L02", LAYOUT, 'pub const SYSTEM_RUNTIME_DIR: &str = "/run/latticedb";', 'pub const SYSTEM_RUNTIME_DIR: &str = "/var/run/latticedb";', UNIT_LAYOUT),
    ("L03", LAYOUT, "    euid == 0\n", "    euid == 1\n", UNIT_INIT),
    ("L04", LAYOUT, "            if !mine || mode & 0o077 != 0 || !meta.is_dir() {\n", "            if !mine {\n", UNIT_LAYOUT),
    ("L05", LAYOUT, "            if !mine || mode & 0o077 != 0 || !meta.is_dir() {\n", "            if mode & 0o077 != 0 || !meta.is_dir() {\n", UNIT_LAYOUT),
    ("L06", LAYOUT, "        if canonical == Path::new(tmp) {\n", "        if false && canonical == Path::new(tmp) {\n", SERVE_REF),
    ("L07", LAYOUT, "    if canonical.starts_with(&data) {\n", "    if false && canonical.starts_with(&data) {\n", SERVE_REF),
    ("L08", LAYOUT, "    let hex: String = digest[..8].iter().map(|b| format!(\"{b:02x}\")).collect();\n", "    let hex: String = String::from(\"constant\");\n", UNIT_LAYOUT),
    ("L09", LAYOUT, '        let dir = std::env::temp_dir().join(format!("latticedb-{uid}"));\n', '        let dir = std::env::temp_dir();\n', UNIT_LAYOUT),

    # -- the configuration ------------------------------------------------------------
    ("C01", PROFILE, 'data_dir = "/var/lib/latticedb"', 'data_dir = "/srv/latticedb"', CFG),
    ("C02", PROFILE, 'listen_uds = "/run/latticedb/latticedb.sock"', 'listen_uds = "latticedb.sock"', CFG),
    ("C03", PROFILE, 'policy_table_path = "/etc/latticedb/policies.toml"', 'policy_table_path = "policies.toml"', CFG),
    ("C04", PROFILE, 'verifier_path = "/var/lib/latticedb/secrets.toml"', 'verifier_path = "secrets.toml"', CFG),
    ("C05", CONFIG, '        non_empty("host", "data_dir", &self.host.data_dir)?;\n', "", CFG),
    ("C06", CONFIG, "            return PathBuf::from(crate::layout::SYSTEM_CONFIG_DIR);\n", "            return PathBuf::from(\".\");\n", UNIT_LOCATE),
    ("C08", CONFIG, "        self.base().join(path)\n", "        PathBuf::from(path)\n", UNIT_LOCATE),

    # -- finding the configuration and the data ---------------------------------------
    ("F01", LOCATE, "        (Some(path), _) => parse_config_file(path, ConfigSource::Flag(path.clone()))?,\n", "        (Some(_), _) => ConfigFile::profile(crate::config::profiles::load_profile(\"dev\")?, \"dev\"),\n", UNIT_LOCATE),
    ("F02", LOCATE, "            if beside.is_file() {\n", "            if false {\n", PORTABLE),
    ("F03", LOCATE, "            if let Some(value) = std::env::var_os(CONFIG_ENV) {\n", "            if let Some(value) = std::env::var_os(\"LATTICEDB_CONFIG_NEVER\") {\n", SYSTEM),
    ("F04", LOCATE, "                found.data_source = DataSource::Flag;\n", "                found.data_source = DataSource::Config;\n", SYSTEM),
    ("F05", LOCATE, "            Some(dir) => Self {\n                config_file,\n                data_dir: dir,\n", "            Some(dir) => Self {\n                config_file,\n                data_dir: dir.join(\"elsewhere\"),\n", UNIT_LOCATE),

    # -- init --------------------------------------------------------------------------
    ("I02", INIT, '    config.host.data_dir = if roots.config_dir == roots.data_dir {\n        ".".to_string()\n', '    config.host.data_dir = if false {\n        ".".to_string()\n', PORTABLE),
    ("I03", INIT, "    config.auth.policy_table_path = POLICY_FILE.to_string();\n", "    config.auth.policy_table_path = roots.config_dir.join(POLICY_FILE).display().to_string();\n", PORTABLE),
    ("I04", INIT, "    check_dir(&roots.data_dir, \"the data directory\")?;\n", "", STRAY),
    ("I05", INIT, "    check_dir(&roots.config_dir, \"the configuration directory\")?;\n", "", STRAY),
    ("I06", INIT, "    builder.mode(mode).recursive(true);\n", "    builder.recursive(true);\n", SYSTEM),
    ("I07", INIT, "            remove(&files, &roots.data_dir);\n", "            let _ = (&files, &roots.data_dir);\n", CLEANUP),
    ("I08", INIT, "    };\n    if nested(&roots.config_dir, &roots.data_dir) || nested(&roots.data_dir, &roots.config_dir) {\n", "    };\n    if false {\n", SYSTEM),

    # -- serve -------------------------------------------------------------------------
    ("S01", SERVE, "    if let Some(why) = layout::unsafe_socket_dir(&socket, &located.data_dir) {\n", "    if let Some(why) = None::<String> {\n", SERVE_REF),
    ("S03", SERVE, "    std::fs::write(&pid_file, format!(\"{}\\n\", std::process::id()))\n", "    std::fs::write(&pid_file, \"0\\n\")\n", PORTABLE),
    ("S04", SERVE, "        let _ = std::fs::remove_file(&self.pid_file);\n", "", PORTABLE),
]
