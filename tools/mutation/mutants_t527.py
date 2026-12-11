"""ED-52 step 1 mutants (TASKS.md T-527): the embedded tool's `served` field
and the Host's honest refusal + `host.database_unserved` log on HELLO.

C — `cli/src/app.rs`: `database create` and `database import` carry `served`.
S — `crates/latticedb/src/serve.rs`: HELLO distinguishes a registered-but-unserved
    database (present or missing directory) from an unknown one and logs it.
"""

DC = ["cargo", "test", "-p", "latticedb-cli", "--test", "database_cli"]
EI = ["cargo", "test", "-p", "latticedb-cli", "--test", "export_import_cli"]
HS = [
    "cargo",
    "test",
    "-p",
    "latticedb",
    "--test",
    "host_serve",
    "t527_wire_create_serves_at_once_while_embedded_registration_waits_for_restart",
]

APP = "cli/src/app.rs"
SV = "crates/latticedb/src/serve.rs"

MUTANTS = [
    (
        "C01",
        APP,
        '                ("path", s(created.path.display().to_string())),\n                ("served", s("when the Host next starts")),',
        '                ("path", s(created.path.display().to_string())),\n                ("served", s("at once")),',
        DC,
    ),
    (
        "C02",
        APP,
        '                ("verified", Value::Bool(true)),\n                ("served", s("when the Host next starts")),',
        '                ("verified", Value::Bool(true)),\n                ("served", s("at once")),',
        EI,
    ),
    (
        "S01",
        SV,
        "        let hint = match shared\n            .lifecycle\n            .as_ref()\n            .and_then(|host| host.status(&database).ok())",
        "        let hint = match None::<lattice_wire::operator::DatabaseStatus>",
        HS,
    ),
    (
        "S02",
        SV,
        "            Some(status) if status.present() => {",
        "            Some(status) if !status.present() => {",
        HS,
    ),
    (
        "S03",
        SV,
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = true,',
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = false,',
        HS,
    ),
    (
        "S04",
        SV,
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = false,',
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = true,',
        HS,
    ),
    (
        "S05",
        SV,
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = true,\n                    "a client asked for a registered database the Host is not serving; restart the Host to serve it"',
        '                    event = "host.other",\n                    database = %database,\n                    present = true,\n                    "a client asked for a registered database the Host is not serving; restart the Host to serve it"',
        HS,
    ),
    (
        "S06",
        SV,
        '                    event = "host.database_unserved",\n                    database = %database,\n                    present = false,\n                    "a client asked for a registered database whose directory is missing"',
        '                    event = "host.other",\n                    database = %database,\n                    present = false,\n                    "a client asked for a registered database whose directory is missing"',
        HS,
    ),
    (
        "S07",
        SV,
        '                "registered, not served; restart the Host to serve it"',
        '                "unknown database"',
        HS,
    ),
    (
        "S08",
        SV,
        '                "registered, not served; its directory is missing"',
        '                "unknown database"',
        HS,
    ),
]
