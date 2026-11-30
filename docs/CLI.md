# `latticedb-cli` — reference

> The CLI drives one LatticeDB database in library mode (ARCHITECTURE §2;
> SPEC-02 §12.16). This page is the user-facing reference; the textual
> grammar itself is code-owned by one module (`cli/src/syntax.rs`,
> `cli/src/args.rs`) and pinned by `cli/tests/grammar_golden.rs`.

## Addressing

A **Host directory** holds one database directory per key and its registry
`databases.toml` (ARCHITECTURE §4). Every command names the Host with
`--host <dir>`; a command that acts on one database names it with `--db <key>`.

```
<host>/
├── databases.toml        the registry: next_database_id, key → {database_id, path}
├── HOST.lock             serializes registry mutations across processes
├── pm/                   one database (SPEC-03 §1 layout)
└── ops/
```

A database key is a key (SPEC-01 §2: `^[a-z][a-z0-9_]{0,63}$`). `database_id`
values come from a counter that never reissues: a dropped database's id stays
retired.

## Invocation

```
latticedb-cli [GLOBAL] <command> [args]
```

Global flags come **before** the command.

| Flag | Meaning |
|---|---|
| `--host <dir>` | the Host directory |
| `--db <key>` | the database to act on |
| `--profile <name>` | host config: `dev`, `laptop`, `server`, `analytics` |
| `--config <file.toml>` | host config from a file (`--profile` or `--config`) |
| `--format text\|json` | `text` (default) or `json` — JSON Lines, one object per record |
| `--subject <name>` | the author recorded in `ACTION` records (default `host`) |
| `--secrets <file>` | the secrets file (default: the config's `auth.verifier_path`) |
| `--help` | the usage text |

The host config is **explicit** — there is no default profile. Every kernel
tunable comes from it (SPEC-03 §9.13), and a default would be a silent one.
Loading it also installs the log subscriber it fixes (`observability.log_*`,
ARCHITECTURE §12.1): the kernel's and audit events go to **stderr** (text or
JSON lines per the config), data to stdout.

## Commands

### Databases

| Command | Does |
|---|---|
| `database create <key>` | creates `<host>/<key>/` and registers it with the next id |
| `database list` | the registry: `key`, `database_id`, `path`, `present` |
| `database status <key>` | the registry entry and the database's MANIFEST, without opening it |
| `database drop <key>` | unregisters, then removes the directory |

`database create` needs a host config (the new database is created with its
kernel limits); `list`, `status` and `drop` do not.

What is refused, and why:

- an unknown key — the message lists what IS registered;
- a key outside the grammar (exit 2);
- a directory with that name that is not registered — a `create` that did not
  finish, or something put there by hand; remove it, then create again;
- `drop` of a database that is open in another writer — one writer per
  database (the kernel's `LOCK`); close it first;
- a directory with content and no `databases.toml` — not a Host; never adopted.

### Subjects

Who may connect over the wire (SPEC-02 §12.15). Out of band by design —
never over the data plane, never on the admin plane.

| Command | Does |
|---|---|
| `user create <name>` | a new subject; the password is asked for twice |
| `user passwd <name>` | a new verifier — a fresh salt, the same subject |
| `user drop <name> --db <key>` | removes the subject; refused while the named database holds a grant for it |
| `user list` | the subjects |

The password is read from the tty, or from stdin with `--password-stdin`
(scripts, tests). It is never an argument. `user drop` needs `--db <key>`:
the database whose grants are checked — REVOKE first (the drain discipline).

The secrets file is TOML, mode 0600, replaced atomically:

```toml
[subjects.alice]
scram_sha_256 = "SCRAM-SHA-256$4096:<salt>$<StoredKey>:<ServerKey>"
```

— the verifier string PostgreSQL and libpq exchange. A file readable by
group or other is refused. Every change is one audit event
(`security.subject_created`, `security.subject_password_changed`,
`security.subject_dropped`) naming the subject and the file — never a
verifier.

## Output

Aligned text for humans; `--format json` for machines. Both carry the same
fields; JSON keys are sorted. Data goes to stdout, diagnostics to stderr.

```
$ latticedb-cli --host /data/latticedb database list
key  database_id  path  present
ops  2            ops   true
pm   1            pm    true

$ latticedb-cli --host /data/latticedb --format json database list
{"database_id":2,"key":"ops","path":"ops","present":true}
{"database_id":1,"key":"pm","path":"pm","present":true}
```

Strings print bare; numbers, booleans and absence print in JSON's spelling
(`1`, `true`, `null`).

## Exit status

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | refused — `CODE: hint — detail` on stderr, a SPEC-02 §7 registry name |
| 2 | usage — the command line, a key, or the host config does not parse |
| 3 | I/O or internal |

## The textual grammar

One grammar for a command line and for a script line: words separated by
whitespace; `"…"` with the escapes `\"` `\\` `\n` `\t` `\r`; `'…'` literal;
`#` starts a comment where a word would start; `--` ends the flags.

Flags: `--name value`, `--name=value`, a switch `--name`. A flag the command
does not define is an error that names it and lists what the command takes;
nothing is silently ignored. A flag's value never starts with `--`.

## One process, one writer

Every CLI command opens the database as its writer. A database served by a
Host process, or held open by another CLI, is refused by name — never read
through, never written twice.
