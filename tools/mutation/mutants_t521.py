"""T-521 mutants: the first external audit's defects (BACKLOG ED-73…ED-79).

Kernel (K), the tool's snapshot (C), the guard grammar (G), `--help` and the
flush (A), the host config (F, P), reasons without a code (R, E), the log (L).
"""

K_READ = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_read_path", "a_snapshot_counts"]
K_AUTHZ = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_authz", "a_filtered_snapshot"]
C_F1 = ["cargo", "test", "-p", "latticedb-cli", "--test", "audit_findings", "f1_"]
G_F3 = ["cargo", "test", "-p", "latticedb-cli", "--test", "audit_findings", "f3_"]
A_F4 = ["cargo", "test", "-p", "latticedb-cli", "--test", "audit_findings", "f4_the_help"]
A_F2 = ["cargo", "test", "-p", "latticedb-cli", "--test", "audit_findings", "f2_the_shipped"]
F_CFG = ["cargo", "test", "-p", "latticedb", "--test", "config_wpt10", "an_error_names"]
P_CFG = ["cargo", "test", "-p", "latticedb", "--test", "config_wpt10", "config_show_prints"]
R_VAL = ["cargo", "test", "-p", "lattice-validate", "--test", "rules_r1_r13"]
E_ALG = ["cargo", "test", "-p", "lattice-engine", "--test", "algebra_sgt10", "a_param_error"]
# L01 — a flush that does not wait: the library's test sees the writer's worker
# thread gone after `flush` (a join is a fact; one unwritten line reaching the
# file first is a schedule). L02 and A01 — the tool's own call: eight short
# processes against one log file, each whole on disk (a kill by schedule:
# near-certain on a busy machine, not a proof — L01 is the proof).
L_LOG = ["cargo", "test", "-p", "latticedb", "--test", "logging"]

READ = "crates/lattice-tx/src/read.rs"
KERNEL = "crates/lattice-tx/src/kernel.rs"
CLI_READ = "cli/src/read.rs"
CLI_WRITE = "cli/src/write.rs"
CLI_APP = "cli/src/app.rs"
CONFIG = "crates/latticedb/src/config/mod.rs"
PROFILES = "crates/latticedb/src/config/profiles.rs"
RULES = "crates/lattice-validate/src/rules.rs"
ALGEBRA = "crates/lattice-engine/src/algebra.rs"
LOGGING = "crates/latticedb/src/logging.rs"

MUTANTS = [
    # -- the kernel's counts ---------------------------------------------------
    ("K01", READ, "            span.count += 1;\n", "            span.count += 2;\n", K_READ),
    ("K02", READ, "            span.first_k = span.first_k.min(k.0);\n", "            span.first_k = span.first_k.max(k.0);\n", K_READ),
    ("K03", READ, "            span.last_k = span.last_k.max(k.0);\n", "            span.last_k = span.last_k.min(k.0);\n", K_READ),
    ("K04", READ, "                .is_some_and(|def| matches!(def.attr_type, AttrType::Vector { .. }))\n", "                .is_some_and(|def| !matches!(def.attr_type, AttrType::Vector { .. }))\n", K_READ),
    ("K05", READ, "        if !arrays.is_alive(n) || !in_scope(n.0) {\n", "        if !arrays.is_alive(n) {\n", K_READ),
    ("K06", READ, "                first_k: k.0,\n                last_k: k.0,\n", "                first_k: 0,\n                last_k: k.0,\n", K_READ),
    ("K07", READ, "        if k.0 == 0 {\n", "        if k.0 <= 1 {\n", K_READ),
    ("K08", KERNEL, "                    view.vectors.retain(|(node, _), _| readable.contains(node));\n", "                    let _ = &view.vectors;\n", K_AUTHZ),

    # -- the tool's snapshot rows ----------------------------------------------
    ("C01", CLI_READ, '            (Some(s), Some(_)) => (\n                "vector",\n', '            (Some(s), Some(_)) => (\n                "scalar",\n', C_F1),
    ("C02", CLI_READ, '                    "the first cell of a vector of {}, k {}…{}",\n', '                    "a cell of a vector of {}, k {}…{}",\n', C_F1),
    ("C03", CLI_READ, '                    "a vector of {}, k {}…{} — none at k = 0",\n', '                    "a vector of {}, k {}…{}",\n', C_F1),
    ("C04", CLI_READ, '                    ("count", Json::from(s.count)),\n', '                    ("count", Json::from(s.count + 1)),\n', C_F1),
    ("C05", CLI_READ, '                ("kind", Json::String(kind.into())),\n', '                ("kind", Json::String("scalar".into())),\n', C_F1),
    ("C06", CLI_READ, "        by_key.entry(*key).or_insert(None);\n", "        let _ = key;\n", C_F1),
    ("C07", CLI_READ, '                    marker.map_or_else(absent, |m| Dual(Json::Null, format!("({m})")))\n', '                    marker.map_or_else(absent, |m| Dual(Json::Null, format!("{m}")))\n', C_F1),
    ("C08", CLI_READ, '        1 => "1 cell".to_string(),\n', '        1 => "1 cells".to_string(),\n', C_F1),
    ("C09", CLI_READ, '                ("lsn", cell.map_or(Json::Null, |c| Json::from(c.lsn))),\n', '                ("lsn", cell.map_or(Json::Null, |c| Json::from(c.k))),\n', C_F1),
    ("C10", CLI_READ, '                    ("last_k", Json::from(s.last_k)),\n', '                    ("last_k", Json::from(s.first_k)),\n', C_F1),
    ("C11", CLI_READ, '            (Some(s), None) => (\n                "vector",\n', '            (Some(s), None) => (\n                "scalar",\n', C_F1),

    # -- the guard grammar -----------------------------------------------------
    ("G01", CLI_WRITE, "            if value.contains('(') {\n", "            if value.contains(')') {\n", G_F3),
    ("G02", CLI_WRITE, "                    .position(|later| later.contains(')'))\n", "                    .position(|later| later.contains('('))\n", G_F3),
    ("G03", CLI_WRITE, '                    call.strip_prefix("predicate=").unwrap_or(&call),\n', "                    &call,\n", G_F3),
    ("G04", CLI_WRITE, "         A predicate is declared once, in a schema file — `rule create <key> {call}` — \\\n", "         A predicate is declared once, in a schema file — `rule create <key>` — \\\n", G_F3),
    ("G06", CLI_WRITE, '        "`--guard …,predicate=` takes a rule\'s key, not a predicate call: `{call}`. \\\n', '        "`--guard …,predicate=` takes a key, not a predicate call: `{call}`. \\\n', G_F3),
    ("G07", CLI_WRITE, "                let call = parts[index..=end].join(\",\");\n", "                let call = parts[index..].join(\",\");\n                #[allow(unused_variables)]\n                let end = end;\n", G_F3),

    # -- --help and the flush --------------------------------------------------
    ("A01", CLI_APP, "    if let Err(e) = latticedb::logging::flush() {\n", "    if let Err(e) = Ok::<(), latticedb::logging::LoggingError>(()) {\n", A_F2),
    ("A02", CLI_APP, "This mode trusts the operating-system user. The tool works on the database's\n", "This mode trusts the user. The tool works on the database's\n", A_F4),
    ("A03", CLI_APP, "the author named in ACTION records (default: host): a label, not a login\n", "the author named in ACTION records (default: host): a label\n", A_F4),

    # -- the host config -------------------------------------------------------
    ("F01", CONFIG, "    if span.start == 0 && span.is_empty() {\n", "    if false && span.start == 0 && span.is_empty() {\n", F_CFG),
    ("F02", CONFIG, '        Some(path) if e.message().starts_with("unknown field") => {\n', '        Some(path) if e.message().starts_with("unknown fields") => {\n', F_CFG),
    ("F03", CONFIG, '            Some(field) => format!("{base} (at the top level: the file has no `[{field}]` table)"),\n', '            Some(field) => format!("{base} (at the top level: the file has a `[{field}]` table)"),\n', F_CFG),
    ("F04", CONFIG, '            let place = match path.rsplit_once(\'.\') {\n', '            let place = match path.rsplit_once(\';\') {\n', F_CFG),
    ("F05", CONFIG, '        Some(path) => err(format!("{base} (in section `[{path}]`)")),\n        None => match section_above(text, start) {\n', '        Some(path) => err(format!("{base} (in the table `[{path}]`)")),\n        None => match section_above(text, start) {\n', F_CFG),
    ("P01", PROFILES, "    let body = toml::to_string(&config).map_err(|e| ConfigError {\n", '    let body = toml::to_string(&load_profile("server")?).map_err(|e| ConfigError {\n', P_CFG),

    # -- a reason names no code ------------------------------------------------
    ("R01", RULES, '                "attribute declares increasing — lower value rejected",\n', '                "NOT_MONOTONE: attribute declares increasing — lower value rejected",\n', R_VAL),
    ("R02", RULES, '                format!("`{child_type}` is nested under a node of type `{parent_node_type}`"),\n', '                format!("CONTAINMENT: `{child_type}` is nested under a node of type `{parent_node_type}`"),\n', R_VAL),
    ("R03", RULES, "            Some(pt) if pt == parent_node_type => Ok(()),\n", "            Some(pt) if pt != parent_node_type => Ok(()),\n", R_VAL),
    ("E01", ALGEBRA, '                write!(f, "{kind} reference `{reference}` unresolved")\n', '                write!(f, "SCHEMA: {kind} reference `{reference}` unresolved")\n', E_ALG),
    ("E02", ALGEBRA, '                write!(f, "{kind} edge: {reason}")\n', '                write!(f, "INVALID_KIND_PARAMS: {kind}: {reason}")\n', E_ALG),

    # -- the log is written before the process ends ----------------------------
    ("L01", LOGGING, "    drop(guard);\n    Ok(())\n", "    std::mem::forget(guard);\n    Ok(())\n", L_LOG),
    ("L02", LOGGING, "    drop(guard);\n    Ok(())\n", "    std::mem::forget(guard);\n    Ok(())\n", A_F2),
]
