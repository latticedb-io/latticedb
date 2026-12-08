"""T-521 → T-517 mutants: `latticedb init` and `serve` reading it (SPEC-02 §12.46, DEC-46).

I — init (the set, its names, the refusals, the cleanup, the certificate);
S — `serve` and the generated config; H — the Host directory's own file.
"""

EMPTY = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "from_an_empty"]
TCP = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "a_tcp_listener"]
REFUSE = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "init_refuses"]
SERVE = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "serve_reads"]
CLEAN = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "a_failure_after"]
SALT = ["cargo", "test", "-p", "latticedb", "--test", "init_serve", "every_init"]
UNIT = ["cargo", "test", "-p", "latticedb", "--lib", "init::"]
HOSTREG = ["cargo", "test", "-p", "latticedb", "--test", "host_registry", "nothing_is_adopted"]

INIT = "crates/latticedb/src/init.rs"
SERVE_RS = "crates/latticedb/src/host_serve.rs"
HOST = "crates/latticedb/src/host.rs"

MUTANTS = [
    # -- the names of the set ---------------------------------------------------
    ("I01", INIT, 'pub const DEFAULT_PROFILE: &str = "dev";', 'pub const DEFAULT_PROFILE: &str = "server";', EMPTY),
    ("I02", INIT, 'pub const DEFAULT_DATABASE: &str = "demo";', 'pub const DEFAULT_DATABASE: &str = "other";', EMPTY),
    ("I03", INIT, 'pub const DEFAULT_SUBJECT: &str = "admin";', 'pub const DEFAULT_SUBJECT: &str = "root";', EMPTY),

    # -- the first grant ----------------------------------------------------------
    ("I04", INIT, "                    Scope::Administer,\n", "                    Scope::ReadSubtree,\n", EMPTY),
    ("I05", INIT, "                target: GrantTarget::Database,\n", '                target: GrantTarget::Graph(Key::parse("pm").expect("a key")),\n', EMPTY),
    ("I06", INIT, "                subject: plan.subject.to_string(),\n", '                subject: "nobody".to_string(),\n', EMPTY),

    # -- the policy table ---------------------------------------------------------
    ("I07", INIT, 'method = \\"scram_sha_256\\"', 'method = \\"uds_peer\\"', EMPTY),
    ("I08", INIT, '        text.push_str(&rule("tcp", "require"));\n', '        text.push_str(&rule("tcp", "any"));\n', TCP),
    ("I09", INIT, '    text.push_str(&rule("uds", "any"));\n', '    text.push_str(&rule("any", "any"));\n', TCP),
    ("I10", INIT, "    if tcp {\n", "    if false {\n", TCP),

    # -- the certificate ----------------------------------------------------------
    ("I11", INIT, "        write_file(&key_path, key, true)?;\n", "        write_file(&key_path, key, false)?;\n", TCP),
    ("I12", INIT, "        config.auth.tls_cert_file = TLS_CERT_FILE.into();\n", '        config.auth.tls_cert_file = "tls/no-such.pem".into();\n', TCP),
    ("I13", INIT, "        config.network.listen_tcp = addr.to_string();\n", "        config.network.listen_tcp = String::new();\n", TCP),
    ("I14", INIT, '        dns("localhost")?,\n', "", TCP),
    ("I15", INIT, "        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),\n", "", UNIT),

    # -- the refusals -------------------------------------------------------------
    ("I16", INIT, "    if addr.port() == 0 {\n", "    if false {\n", REFUSE),
    ("I17", INIT, "    let unspecified = addr.ip().is_unspecified();\n", "    let unspecified = false;\n", REFUSE),
    ("I18", INIT, '    if database == "tls" {\n', "    if false {\n", REFUSE),
    ("I19", INIT, "    check_empty(host_dir)?;\n", "", REFUSE),
    ("I20", INIT, "    if password.is_empty() {\n", "    if false {\n", REFUSE),
    ("I21", INIT, "    let outside = path.is_absolute()\n", "    let outside = false\n", UNIT),

    # -- the order of the law, and the salt ---------------------------------------
    ("I22", INIT, "            remove(&files, host_dir);\n", "            let _ = (&files, host_dir);\n", CLEAN),
    ("I23", INIT, "    let salt = random_salt()?;\n", "    let salt = vec![7u8; 16];\n", SALT),

    # -- serve and the generated config -------------------------------------------
    ("S01", SERVE_RS, "    let overridden = ((profile.is_some() || config_file.is_some()) && generated.is_file())\n        .then_some(generated.clone());\n", "    let overridden: Option<PathBuf> = None;\n", SERVE),
    ("S02", SERVE_RS, "            let text = std::fs::read_to_string(&generated).map_err(|_| {\n", '            let text = std::fs::read_to_string(host_dir.join("init.toml")).map_err(|_| {\n', SERVE),
    ("S03", SERVE_RS, "            (parse_config(&text)?, ConfigSource::Generated(generated))\n", '            (parse_config(&text)?, ConfigSource::Profile("dev".into()))\n', SERVE),

    # -- the Host directory's own file --------------------------------------------
    ("H01", HOST, '                        && name != GENERATED_CONFIG_FILE\n', '                        && name != "never-a-name"\n', HOSTREG),
]
