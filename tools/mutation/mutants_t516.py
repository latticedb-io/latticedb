"""T-516 mutants: the tool as a network client — Arrow catalog/cell decoders,
wire ACTION payload (0x0052), multi-frame cursor fetch, credential & door
guards, catalog refresh, watch backlog drain, and `served: "at once"`.
"""

AP = ["cargo", "test", "-p", "lattice-wire", "--test", "arrow_payload"]
LC = ["cargo", "test", "-p", "lattice-client", "--lib"]
CN = ["cargo", "test", "-p", "latticedb-cli", "--test", "connect"]
CM = ["cargo", "test", "-p", "latticedb-cli", "--test", "client_mode"]

AR = "crates/lattice-wire/src/arrow.rs"
SV = "crates/latticedb/src/serve.rs"
RD = "crates/lattice-client/src/read.rs"
CC = "cli/src/connect.rs"
APP = "cli/src/app.rs"
SS = "cli/src/session.rs"

MUTANTS = [
    (
        "A01",
        AR,
        "        DataType::Int64 => Value::I64(array.as_primitive::<Int64Type>().value(row)),",
        "        DataType::Int64 => return Ok(None),",
        AP,
    ),
    (
        "A02",
        AR,
        "                    if dep.value(i) {\n                        deprecations.attributes.insert(key.clone());\n                    }",
        "                    if false && dep.value(i) {\n                        deprecations.attributes.insert(key.clone());\n                    }",
        AP,
    ),
    (
        "A03",
        AR,
        "                    for dep in list_keys(&deprecated.value(i))? {\n                        deprecations.enum_values.insert((key.clone(), dep));\n                    }",
        "                    for _dep in list_keys(&deprecated.value(i))? {}",
        AP,
    ),
    (
        "P01",
        SV,
        "            let payload = match t.get(wire::PAYLOAD) {\n                Some(bytes) => Some(\n                    lattice_wire::value::decode_inline(bytes)\n                        .map_err(|e| invalid(\"ACTION: payload\", &e.to_string()))?,\n                ),\n                None => None,\n            };",
        "            let payload = None;",
        CM,
    ),
    (
        "R01",
        RD,
        "        if !more {\n            break;\n        }\n        frame = session.reply()?;",
        "        if true {\n            break;\n        }\n        frame = session.reply()?;",
        LC,
    ),
    (
        "R02",
        RD,
        "                parent: (!n_parents.is_null(i)).then(|| n_parents.value(i)),",
        "                parent: None,",
        CM,
    ),
    (
        "C01",
        CC,
        "    if conn.dbname.is_none() {\n        return Err(CliError::Usage(",
        "    if false && conn.dbname.is_none() {\n        return Err(CliError::Usage(",
        CN,
    ),
    (
        "C02",
        CC,
        "    if let Some(path) = password_file_path(flag) {",
        "    if let Some(path) = password_file_path(flag).filter(|_| false) {",
        CM,
    ),
    (
        "C03",
        CC,
        "    if let Ok(pw) = std::env::var(\"LATTICEDB_PASSWORD\") {\n        return Ok(pw);\n    }",
        "    if let Some(pw) = std::env::var(\"LATTICEDB_PASSWORD\").ok().filter(|_| false) {\n        return Ok(pw);\n    }",
        CM,
    ),
    (
        "C04",
        CC,
        "    if has_password_source {\n        return Err(CliError::Usage(",
        "    if false && has_password_source {\n        return Err(CliError::Usage(",
        CN,
    ),
    (
        "C05",
        CC,
        "        Host::Tcp { .. } => Err(CliError::Usage(\n            \"a TCP connection requires credentials: name `user=<name>` for SCRAM (with \\\n             LATTICEDB_PASSWORD, --password-file, or a tty prompt) or `tls_cert` + `tls_key` \\\n             for client-certificate authentication\"\n                .into(),\n        )),",
        "        Host::Tcp { .. } => Err(CliError::Internal(\"skipped\".into())),",
        CN,
    ),
    (
        "M01",
        APP,
        "    if leading.has(\"dir\") || leading.has(\"host\") {\n        return Err(CliError::Usage(",
        "    if false && (leading.has(\"dir\") || leading.has(\"host\")) {\n        return Err(CliError::Usage(",
        CN,
    ),
    (
        "M02",
        APP,
        "        if leading.has(flag) {\n            return Err(CliError::Usage(format!(\n                \"--{flag} cannot be used with --connect: {why}\"\n            )));\n        }",
        "        if false && leading.has(flag) {\n            return Err(CliError::Usage(format!(\n                \"--{flag} cannot be used with --connect: {why}\"\n            )));\n        }",
        CN,
    ),
    (
        "M03",
        APP,
        "            Some(existing) if existing != db => {",
        "            Some(existing) if false && existing != db => {",
        CN,
    ),
    (
        "M04",
        APP,
        "        \"verify\" => Some(\"it opens the database's files as no writer — run it on the Host\"),",
        "        \"verify\" => None,",
        CN,
    ),
    (
        "M05",
        APP,
        "                (\"served\", s(\"at once\")),",
        "                (\"served\", s(\"when the Host next starts\")),",
        CM,
    ),
    (
        "M06",
        APP,
        "    if leading.has(\"password-file\") {\n        return Err(CliError::Usage(",
        "    if false && leading.has(\"password-file\") {\n        return Err(CliError::Usage(",
        CN,
    ),
    (
        "S01",
        SS,
        "                if refresh {\n                    // Refresh cached catalog only when not inside an open txn\n                    // (a SCHEMA_TXN never joins a txn; a GRANT/REVOKE inside a\n                    // txn takes effect on commit, where commit_txn refreshes).\n                    let _ = self.refresh_client_schema();\n                }",
        "                let _ = refresh;",
        CM,
    ),
    (
        "S02",
        SS,
        "                        if presence != attr {\n                            return Err(CliError::Usage(format!(",
        "                        if false && presence != attr {\n                            return Err(CliError::Usage(format!(",
        CM,
    ),
    (
        "S03",
        SS,
        "                let min_epoch = Some(since.unwrap_or(*opened_epoch).max(1));",
        "                let min_epoch = None;",
        CM,
    ),
]
