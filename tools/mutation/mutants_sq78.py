"""SQ-78 → DEC-48 mutants: a subject's name is a key (SPEC-02 §12.48) — every gate
where a name is born: the secrets file (writer, parser), the identity map, the kernel's
GRANT and REVOKE, the CLI's `user` verbs and `--subject`.
"""

SECRETS = ["cargo", "test", "-p", "lattice-wire", "--test", "secrets_file", "a_subject"]
MAP = ["cargo", "test", "-p", "latticedb", "--test", "config_wpt10", "the_identity_map"]
KERNEL = ["cargo", "test", "-p", "lattice-tx", "--test", "kernel_authz", "a_grant_names"]
USER = ["cargo", "test", "-p", "latticedb-cli", "--test", "user_cli", "a_subject"]

WIRE = "crates/lattice-wire/src/secrets.rs"
CONFIG = "crates/latticedb/src/config/mod.rs"
STATE = "crates/lattice-tx/src/state.rs"
USER_RS = "cli/src/user.rs"
APP = "cli/src/app.rs"

MUTANTS = [
    ("N01", WIRE, "            check_name(&name)?;\n", "", SECRETS),
    ("N02", WIRE, "        check_name(name)?;\n", "", SECRETS),
    ("N03", WIRE, "    lattice_schema::key::Key::parse(name)\n", "    lattice_schema::key::Key::parse(\"alice\")\n", SECRETS),
    ("N04", CONFIG, '            subject_key("uds", subject)?;\n', "", MAP),
    ("N05", CONFIG, '            subject_key("certs", subject)?;\n', "", MAP),
    ("N06", STATE, "                check_subject_name(&grant.subject)?;\n", "", KERNEL),
    ("N07", STATE, "                check_subject_name(grantee)?;\n", "", KERNEL),
    ("N08", USER_RS, "            crate::session::parse_subject(&name)?;\n", "", USER),
    ("N09", APP, "        crate::session::parse_subject(subject)?;\n", "", USER),
]
