# `latticedb-cli` — reference

> The CLI drives one LatticeDB database in library mode (ARCHITECTURE §2;
> SPEC-02 §12.16). This page is the user-facing reference; the textual
> grammar itself is code-owned by one module (`cli/src/syntax.rs`,
> `cli/src/args.rs`, `cli/src/value.rs`, `cli/src/schema.rs`) and pinned by
> the golden tests (`cli/tests/grammar_golden.rs`, `value_golden.rs`).

## Addressing

A Host has three roots (SPEC-02 §12.49; `docs/INSTALLATION.md`): a **data
directory** — one database directory per key and its registry `databases.toml`
(ARCHITECTURE §4), the secrets file and the TLS files; a **configuration
directory** — `config.toml`, which names the data directory (`host.data_dir`),
the policy table and the identity map; and a **runtime directory** — the
socket and the pid file. In the system layout they are `/var/lib/latticedb`,
`/etc/latticedb` and `/run/latticedb`; in a user's, the XDG directories; in the
portable layout the configuration sits beside the data.

```
/etc/latticedb/                  configuration — the administrator's
├── config.toml                  names its data: [host] data_dir = "/var/lib/latticedb"
├── policies.toml                the policy table
└── identity.toml                the identity map
/var/lib/latticedb/              data — the service user's, 0700
├── databases.toml              the registry: next_database_id, key → {database_id, path}
├── HOST.lock                   serializes registry mutations across processes
├── secrets.toml                the SCRAM verifiers, 0600
├── tls/                        the certificate and key, with TCP
└── pm/                         one database (SPEC-03 §1 layout)
/run/latticedb/                  runtime — gone at boot
├── latticedb.sock
└── latticedb.pid
```

The tool finds the configuration by the search order and, through it, the
data; `--dir <dir>` names the data directly (its older name: `--host`); a
command that acts on one database names it with `--db <key>`.

A database key is a key (SPEC-01 §2: `^[a-z][a-z0-9_]{0,63}$`). `database_id`
values come from a counter that never reissues: a dropped database's id stays
retired. A data directory with content and no registry is not a Host's — keep
scripts and schema files beside it, never inside it. (`config.toml` alone in a
directory — the portable layout before its registry — is no foreign content.)

## Invocation

```
latticedb-cli [GLOBAL] <command> [flags] [args]        one command, one process
latticedb-cli [GLOBAL] script <file> | script -        many commands, one session
latticedb-cli [GLOBAL] shell                           interactive session
```

Global flags come **before** the command.

| Flag | Meaning |
|---|---|
| `--dir <dir>` | the Host's data directory, instead of the one the configuration names (`host.data_dir`); `--host` is its older name |
| `--db <key>` | the database to act on |
| `--profile <name>` | a shipped config profile: `dev`, `laptop`, `server`, `analytics` — the system layout's configuration, with its absolute paths |
| `--config <file.toml>` | a host config file of your own (`--profile` or `--config`) |
| `--format text\|json` | `text` (default) or `json` — JSON Lines, one object per record |
| `--subject <name>` | the author named in `ACTION` records (default `host`) — a label, not a login (below); a subject's name is a key (SPEC-01 §2) |
| `--secrets <file>` | the secrets file (default: the config's `auth.verifier_path`) |
| `--connect "<string>"` | the client mode (SPEC-02 §12.43 — DEC-43; T-516): a connection string — `latticedb://[user@][host][:port][/database][?key=value…]` or `key=value` words; `LATTICEDB_URL` when the flag is absent. **A password in the string is refused** (below) |
| `--password-file <file>` | file holding the client-mode SCRAM password (or `LATTICEDB_PASSWORD_FILE`) |
| `--help` | the usage text |

Global flags come **before** the command.

**The search order.** With neither `--profile` nor `--config`, the
configuration is the first found of: `--config <file>`; `LATTICEDB_CONFIG=<file>`;
`/etc/latticedb/config.toml`; `$XDG_CONFIG_HOME/latticedb/config.toml`
(`~/.config/latticedb/config.toml`). Nothing is merged; when nothing is
found, every place tried is named, with `latticedb init`. With `--dir <dir>`
alone, the configuration beside the data (`<dir>/config.toml`) is taken when
it is there — the portable layout. The tool's log says which configuration it
took and where the data is (`host.config`).

**One rule for relative paths.** A relative path in a configuration file is
relative to the directory of that file — for `latticedb serve` and for the
tool, from any working directory. The files of the data directory are named
absolutely, except in the portable layout, where the data is beside the file.

**A file of your own.** A `--config` file holds **every key** of the host
config (SPEC-02 §10), the `host` group with `data_dir` among them: nothing is
defaulted inside a file, and a missing or misspelled key is refused by name,
with the section it belongs to — a top-level table that is missing is said to
be so. To write one, print a profile as a file and change what you need:

```
latticedb config show dev > host.toml      # a profile as a file: dev | laptop | server | analytics
latticedb config validate host.toml        # the strict check, before use
latticedb-cli --config host.toml --db <key> status
```

`examples/audit-log.toml` ships as an annotated example: the system layout's
`dev` profile with its log written as JSON to a file — the form `audit export`
reads. The log file of a rotated destination is `<log_dest>.<date>`. Before
the tool ends it writes its log out (`latticedb::logging::flush`): a one-shot
command's last lines reach the file.

The host config is **explicit** — there is no default profile. Every kernel
tunable comes from it (SPEC-03 §9.13), and a default would be a silent one.
Loading it also installs the log subscriber it fixes (`observability.log_*`,
ARCHITECTURE §12.1): the kernel's and audit events go to the log's
destination — **stderr** by default (text or JSON lines per the config), data
to stdout.

## The client mode's door: `--connect` (SPEC-02 §12.43 — DEC-43)

```
latticedb-cli --connect "latticedb://alice@/demo" …            # the layout's socket
latticedb-cli --connect "latticedb:///demo?host=/run/latticedb/latticedb.sock" …
latticedb-cli --connect "latticedb://db.example.com:5432/demo?tls=verify_full&tls_ca=/etc/ca.pem" …
latticedb-cli --connect "host=db.example.com port=5432 dbname=demo user=alice tls=verify_full" …
LATTICEDB_URL="latticedb:///demo" latticedb-cli …               # the variable when the flag is absent
```

The string is read before any command. Its keys are `host`, `port`, `dbname`,
`user`, `tls`, `tls_ca`, `tls_cert`, `tls_key`, `connect_timeout_ms`.

- **A password is never on the command line.** A string that carries one —
  `password=…`, in either form — is refused with exit 2, and the password
  itself is not printed. A password goes to a prompt, to
  `LATTICEDB_PASSWORD`, or to a password file.
- **A Unix socket is `host=<path>`**; a host with no `/` is TCP. A string that
  names no host means the layout's socket: `/run/latticedb/latticedb.sock`,
  else `$XDG_RUNTIME_DIR/latticedb/latticedb.sock`.
- **No port has a default:** name it, or leave the decision to the server.
- **`tls` is a choice:** `disable`, `require`, `verify_ca` or `verify_full` —
  there is no `prefer`, and no default: a TCP host must have its `tls` said,
  or the string is refused with the four states. A Unix socket carries no
  TLS. With `require` the client closes rather than fall back to plaintext
  when the server offers none; `disable` asks for plaintext.
- **A malformed string is refused by name** — the key, the value, the escape.

**Client mode (T-516).** With `--connect` or `LATTICEDB_URL`, the tool
connects to a running `latticedb serve` through `lattice-client` and runs
every data, schema, cursor, watch, operator and lifecycle verb over the wire
with the same text and JSON shapes (`database create` reports `served: "at
once"`, where embedded mode reports `"when the Host next starts"`, T-527).
Credentials resolve from `user` + `--password-file` /
`LATTICEDB_PASSWORD_FILE` / `LATTICEDB_PASSWORD` / a single tty prompt
(SCRAM-SHA-256 or SCRAM-SHA-256-PLUS under TLS), `tls_cert` + `tls_key`
(`client_cert`), or UDS peer credentials (`uds_peer` when no `user` is named
on a Unix socket). Embedded-only flags (`--dir`, `--host`, `--profile`,
`--config`, `--secrets`, `--subject`) and file-only verbs (`verify`,
`user *`, `audit *`, `database export|import|rebuild-from-snapshot`) are
refused with exit 2 naming the reason.

## Commands

### Databases (ARCHITECTURE §4)

| Command | Does |
|---|---|
| `database create <key>` | creates `<host>/<key>/` and registers it with the next id |
| `database list` | the registry: `key`, `database_id`, `path`, `present` |
| `database status <key>` | the registry entry and the database's MANIFEST, without opening it |
| `database drop <key>` | unregisters, then removes the directory — a registered key whose directory is gone unregisters |
| `database export <key> --to <dir>` | the backup: one checkpoint, then the database's live file set — into a directory that must be empty or absent (below) |
| `database import <key> --from <dir>` | a restore from an export: verified, copied, opened, replayed twice, registered (below) |

Refused by name: an unknown key (the message lists what is registered), a
key outside the grammar (exit 2), an unregistered directory in the way,
`drop` of a database open in another writer, a directory with content and no
`databases.toml`.

**Over the wire (SPEC-02 §12.54, §12.56 — DEC-44, DEC-54).** The same four
verbs are frames of the operator block — `DATABASE_LIST`, `DATABASE_STATUS`,
`DATABASE_CREATE`, `DATABASE_DROP` — asked by a session that holds
`administer` at its database (`lattice-client`: `Session::database_list`,
`database_status`, `database_create`, `database_drop`), and refused with
these verbs' own words, each under its code. Two things differ on purpose. A
database created **over the wire is born owned**: the Host grants the role
`owner` (every scope) to the creating session's subject, where the embedded
tool's create makes no grant — the tool is the trusted host itself and
grants explicitly. And a database the Host serves is **not dropped under a
session**: `IN_USE`, naming how many are open on it — a session cannot drop
the database it is connected to. The embedded tool has no session; it is
refused for an open writer, as before. The tool's own client mode is T-516.

### Backup and restore (SPEC-02 §12.28, §12.42)

`database export <key> --to <dir>` is the backup. It takes one checkpoint —
so everything committed is in the snapshot and the parts — and then copies
the database's live file set into `<dir>`: the `MANIFEST`, the snapshot it
names and its machine-facts sidecar, every part the `MANIFEST` lists, and
every journal segment (those the checkpoints sealed among them — the whole
history is kept, nothing is retired in v1). Beside them it writes `EXPORT`,
the list of those files with their lengths and CRC32Cs. The record answers
`generation`, `snapshot_id`, `created_lsn` (what the checkpoint folded in),
`files`, `bytes`, `list_crc` and the path. The database is the export's one
writer: it is refused if a Host or another CLI holds it, and a destination
that holds anything is refused before the checkpoint — an export never
overwrites.

`database import <key> --from <dir>` is the restore. The export is verified
whole — `EXPORT`, every file's length and CRC32C, nothing it does not list —
then copied under `<key>`, opened once under SPEC-03 §8's rules and found to
be what `EXPORT` says, and **only then registered**: a registered database
always opens. The CLI then opens two fresh copies of the restored database
and requires the same digest (what `verify` does), answering with that
`state` tag, `last_lsn` and `verified: true`. For a faithful export the tag
is the source database's own — compare it with the source's `verify`.

The restored database keeps the export's **own** `database_id` — it is the
database that id was issued to; a following `database create` takes the next
id. Refused by name, with nothing copied or registered: an export that does
not verify (the file and what differs is named), a key registered with
another database's id, an id another key holds, and a key whose directory is
there — **a restore never replaces a database**, not even by its own backup:
remove or rename the directory first (and keep it — it may be the only copy
of what was lost). A database lost after its registration restores under its
own key with its own id.

Nothing else leaves with an export: not `LOCK`, `MANIFEST.prev`, a
superseded snapshot or part, `journal/quarantine/`. A directory without a
whole `EXPORT` is not an export, whatever else it holds.

### The audit export (SPEC-02 §12.28, §12.42; ARCHITECTURE §12.1)

| Command | Does |
|---|---|
| `audit export --log <file>… --to <file>` | the `security` channel's events of the Host's JSON log as one export; `--log` is repeatable — a rotated log's files oldest first |
| `audit verify <file>` | an export read back: the count, the digest, the form of every line, the bounds — `verified: true`, or exit 1 naming what failed |

Neither needs a Host, a database or a config: an export is a file made from
files, and nothing it does is itself an audit event. The log is the Host's
file destination in the JSON format (`observability.log_dest`,
`log_format = "json"`); a line that is not a JSON object refuses the whole
export by file and line — nothing is skipped as unreadable — and the lines
of other channels are passed over and counted (`lines`, `skipped`).

An export is JSON Lines. The first line is its header — `channel`,
`digest`, `first`, `format`, `last`, `records`, `version` — and then one
line per event: the log line's `timestamp`, `level`, `event` and the event's
named fields, with their keys sorted and no whitespace (never `target`: the
header names the channel; never `message`: a consumer filters on `event`).
`digest` is `sha256:<hex>` over the record lines in order. `--to` must not
exist: an export never overwrites.

The no-secrets law holds structurally: an event with a field named as a
secret is refused — at the export and at the verify alike — by event and
field; it is never carried and never silently dropped.

### Ops

| Command | Does |
|---|---|
| `checkpoint` | the explicit checkpoint (SPEC-03 §7): generation, snapshot, parts, cells |
| `reindex` | rebuilds the IndexDef views on request (SGT-12.2) |
| `advance-time <to_us>` | moves journal time (SPEC-03 §9.12): absolute µs, forward only — `NOT_MONOTONE` at or before now; the reply lists the deadlines that fired. The Host moves time on its own in `serve`; this verb moves it by hand |
| `status` | the open database's live facts: epochs, journal time (`logical_us`), last LSN, journal bytes since the checkpoint, automatic checkpoints, index hits |
| `verify` | replay identity (SPEC-03 D2): two fresh copies are opened and must digest the same |
| `grant` / `revoke` `--target` | `database`, `graph:<key>` or `node:<id>` — a grant covers its target and everything below it (SPEC-01 §19 DEC-16). The CLI runs as the trusted library-mode host: it is never checked itself; the grants it writes bind wire sessions |
| `rebuild-from-snapshot <key> --yes` | the operator's override when the journal is corrupt (SPEC-03 §8): recovers the last good snapshot and its parts, moves the journal segments from the checkpoint's rotation on intact to `journal/quarantine/`, and reports the LSNs lost — every txn committed after that snapshot. Refuses without `--yes`; refuses when the snapshot's own parts are damaged or the damage is before the snapshot |

`verify` opens copies under the system temp dir, never the live directory as
a writer. Its `state` tag is the same for any two databases that hold the same
state — the restart / replay identity check.

### Writes (SPEC-02 §7)

| Command | Shape |
|---|---|
| `create-node` | `--graph <g> --type <t> [--parent <id>] [attr=value …]` |
| `delete-node` | `<id> [--cascade]` |
| `link` | `<src> <dst> --kind and\|or\|kofn\|guard\|inhibit\|xor\|mirror\|weighted [--aux <n>] [--guard <sigma>,<tau>[,lag=<ms>][,predicate=<key>]]` — a GUARD's σ first, τ second; `lag` counts from the moment its condition holds (the source reaching σ, or the link when it already holds) and starts over if the condition stops holding; `predicate` is the **key of a rule** declared in the schema, a NamedRule evaluated on the SOURCE (SPEC-01 §19 DEC-13) |
| `unlink` | `<edge id>` |
| `set-attr` | `<id> <attr> <value>` |
| `append-rows` | `<id> --set <table_set> --rows "<cells>[;<cells>…]"` — cells `,`-separated `attr=value`; a row may open with `skip=<n>` |
| `append-cells` | `<id> <attr> [k=]value …` — a bare value takes the next `k` |
| `action` | `<id> <transition> [--actor human\|agent] [--payload <record>]` |
| `grant` / `revoke` | `--role <r> --subject <s> --target graph:<key>\|node:<id>` |

A reply is a record: the created node id, the edge id, the first `k` and the
count of a row append, an action's `from`/`to`/spawned/cancelled.

A guard's predicate is **a rule's key, never a predicate call**. A predicate
is schema (P3: none is defined on a command line): it is declared once in a
schema file — `rule create amount_gte_5 attr_cmp(amount,gte,5)` — applied
with `schema apply`, and the link names its key:

```
latticedb-cli … link 1 2 --kind guard --guard failed,auto_settle,predicate=amount_gte_5,lag=5000
```

`--guard` separates its parts with commas, so a call written there is cut by
them; the refusal names the call and the line that declares it.

### Reads (SPEC-02 §8) and watches (§9)

| Command | Shape |
|---|---|
| `snapshot` | `[--graph <g>] [--subtree <id>] [--at-epoch <lsn>]` — nodes, edges and the cells at `k = 0` as of one epoch; a vector's row says how many cells it holds (below); `--at-epoch` reads back to the last checkpoint (below) |
| `read-node` | `<id>` — the node, its scalars, a head/tail preview of every vector |
| `cursor` | `--attr <a>` (one column) or `--key-type <kt>` (key-aligned) — one-shot: opens, drains, closes. With `--attr`, `--kernel latest` (the cell with the greatest key per node), `--kernel top:<k>:<greatest\|least>` (the last / first `k` cells per node) or `--kernel agg:<sum\|avg\|min\|max\|count\|first\|latest>` (one value per node over its cells) folds each node's cells instead of listing them (SPEC-02 §12.14); `sum`/`avg` need a numeric attribute, `avg` never a decimal; a sum that does not fit is refused `LIMIT_EXCEEDED` |
| `blockers` | `<id>` — kind, transition, detail |
| `history` | `<id> [--from <lsn>] [--to <lsn>]` — lsn, kind, detail, author |
| `watch` | `[--since <lsn>] [--kinds state,attr,struct,action,enabled] [--subtree <id>]` |

A one-shot `cursor` takes `--max-rows <n>`, one selector (`--all` by default,
`--subtree`, `--graph`, `--type`, `--state <type>,<state>`,
`--attr-presence`, `--set`), a key range (`--k-min`, `--k-max`) and a value
range (`--v-min` and `--v-max` together, on a column cursor). The
key-aligned cursor takes `--attrs a,b`, `--scope all|node:<id>|subtree:<id>`
and any number of `--where <attr>=<min>..<max>`. Every cursor is ONE
ascending `(node_id, k)` sequence over every graph (SPEC-02 §12.13).

In a script, `cursor open <flags>` prints a cursor id, `cursor fetch <id>
[--rows n] [--bytes n]` pages it, `cursor close <id>` closes it.

`watch` in library mode drains the retained event buffer from an LSN; the
long-running subscription is the wire's (T-319).

**A snapshot and a vector.** `snapshot` lists the cell at `k = 0` of every
attribute a node holds. A scalar's row is `kind: scalar`. A vector's row is
`kind: "vector"` and carries `count`, `first_k` and `last_k`: the cell shown
is the first of `count`, and a vector with no cell at `k = 0` (a row append
that opened with `skip=<n>`, explicit keys) is listed by its count alone —
`k`, `lsn` and `value` are null, and the text says `none at k = 0`. In text
the marker is in the value column:

```
scalar  1     title  0  10   "T"
vector  1     log    0  13   10 (the first cell of a vector of 4, k 0…3)
vector  2     log         (a vector of 1 cell, k 2…2 — none at k = 0)
```

`read-node <id>` shows each vector's count and its first and last cells;
`cursor --attr <name>` lists every cell.

**Time travel's bound.** `--at-epoch <lsn>` answers the state as of the last
committed transaction at or before `lsn`. The **oldest readable epoch is the
retained snapshot's**: the LSN of the last checkpoint (`created_lsn`) — an
explicit `checkpoint`, or the automatic one `storage.checkpoint_journal_bytes`
triggers. An epoch before it is refused `NOT_FOUND`, and the message names
the oldest readable epoch; an epoch after the current one is `INVALID_KEY`.
Without a checkpoint, every epoch of the journal is readable.

### Schema (SPEC-01 §16–§17)

| Command | Does |
|---|---|
| `schema plan <file>` | the dry run: one verdict per planned step; exit 1 when any is rejected |
| `schema apply <file>` | ONE schema txn — atomic: a rejected op applies nothing |
| `schema bundle install <name>` | a shipped bundle, idempotent |
| `schema bundle list` | the shipped bundles and which are installed |
| `schema dump` | the catalog, section by section |

A schema file is **one op per line** — one line per §16 registry op — with no
control flow (MANIFEST §4 "no migration DSL" binds the file too). Types in a
file resolve against the catalog **as the file builds it**: a predicate may
name an attribute the line above declared. A file is read from `-` (stdin) or
a path.

The file is the CLI's own format: `schema plan` and `schema apply` compile it locally
into typed ops (SPEC-01 §16's registry — what `SCHEMA_PLAN`/`SCHEMA_TXN` carry,
SPEC-02 §12.33) and show a file's errors locally. The file itself never crosses a wire
(SQ-70).

```text
graph create pm "Project management"
key-type create ordinal dense ordinal
enum create prio low high
record create evidence amount:i64 note:string
attr create title string --required
attr create amount i64 --monotonicity increasing
attr create budget decimal(10,2) --default 0
attr create log vector<i64>
set create task_meta scalar title amount budget
set create task_table table log
model create task_flow finalizing --initial open open running done@success failed@failure
state add task_flow paused "Paused"            # `@success` / `@failure` mark a terminal class
transition add start --model task_flow --from open --to running --require has_title --actor human
transition add remind --model task_flow --from open --to open --lag 86400000 --on-deadline fail
node-type create task "Task" --model task_flow --key-type ordinal --parent project --set task_meta --set task_table
node-type create sealed "Sealed" --model task_flow --key-type ordinal --lock running=task_table
index create tasks_open by-state --type task
rule create has_title attr_present(title)
rule create amount_gte_10 attr_cmp(amount,gte,10)
role create writer invoke-action write-attribute
grant --role writer --subject alice --target graph:pm
```

Types: `bool i64 f64 string bytes timestamp duration node_ref decimal(<p>,<s>)
enum:<key>`, and `vector<…>` for an attribute. Predicates (the SPEC-01 §13
whitelist, in call form): `attr_present(attr)`, `attr_cmp(attr,op,value)` with
`op` one of `eq ne gt gte lt lte`, `cell_count_gte(attr,k)`,
`cell_field_count_gte(attr,field,value,min)`, `latest_cmp(attr,op,value)`,
`epoch_gte(attr,age_us)`, `children_state(success|failure,all|any)`,
`set_member(attr,v…)`, `str_eq(attr,text)`, `str_prefix(attr,text)`.
Effects: `spawn:<type>`, `select_branch`, `cancel_siblings`.

The plan numbers ITS steps — a `set create` is two (the set, then its
members) — and the commit names the same indices.

### Subjects (SPEC-02 §12.15)

| Command | Does |
|---|---|
| `user create <name>` | a new subject; the password is asked for twice |
| `user passwd <name>` | a new verifier — a fresh salt, the same subject |
| `user drop <name> --db <key>` | removes the subject; refused while the named database holds a grant for it |
| `user list` | the subjects |

The password is read from the tty (echo off), or from stdin with
`--password-stdin` (scripts, tests). It is never an argument. `user drop`
needs `--db <key>`: the database whose grants are checked — REVOKE first.

**A subject's name is a key** (SPEC-02 §12.48): lowercase letters, digits
and `_`, starting with a letter, up to 64 characters — the grammar of every
key in a schema (SPEC-01 §2), applied to one more kind of name. It holds
for every subject: the `user` verbs, the author `--subject` names, the
`--subject` of a grant, and the subject an identity map's entry resolves
to. Another name is a usage error (exit 2) before any file is touched; a
secrets file or an identity map that holds one is refused by name; a grant
to one is refused `INVALID_KEY`.

The secrets file is TOML, mode 0600, replaced atomically:

```toml
[subjects.alice]
scram_sha_256 = "SCRAM-SHA-256$4096:<salt>$<StoredKey>:<ServerKey>"
```

— the verifier string PostgreSQL and libpq exchange. A file readable by group
or other is refused. Every change is one audit event
(`security.subject_created`, `security.subject_password_changed`,
`security.subject_dropped`) naming the subject and the file — never a
verifier.

### Scripts

`script <file>` opens the database ONCE and runs one command per line — the
single-session batch form, in both embedded and client modes. `#` starts a
comment. No control flow: no variables, loops or conditionals. A file is
tokenized whole before line 1 runs, so a syntax error anywhere refuses the file
without partial writes. `script -` reads from standard input **as lines
arrive**: each line executes and flushes its output before the next line is
read, so a piped producer sees replies before closing stdin and a failing line
stops immediately without waiting for EOF. A line that fails stops the script,
names the file and the line, rolls back any open explicit transaction, and the
exit status is the command's; what committed before it stands and its output
has already been printed.

Script-only commands: `txn begin | txn commit | txn rollback` (SPEC-02 §5 —
one process is one session; a failing command inside the txn aborts it,
nothing applied) and `cursor open | fetch | close`.

### Interactive shell (T-519)

`latticedb-cli [GLOBAL] shell` opens ONE session — over `--connect` /
`LATTICEDB_URL` (client mode) or `--dir` / `--db` (embedded mode) — and holds
it open until `.quit`, `.exit`, or EOF (Ctrl-D). On a tty, canonical OS line
editing runs with a prompt on stderr (`latticedb(<db>)> `, `*` while an
explicit transaction is open, `!` while a failed transaction waits for
`txn rollback` or `txn commit`); no external line-editing dependency is taken.
When stdin is piped, no prompts are emitted so stdout carries pure text or JSON
Lines.

- **Dot-commands:** `.help` lists every shell command and session verb;
  `.format [text|json]` shows or switches output format live; `.watches` lists
  active live watch subscriptions; `.quit` / `.exit` closes the session cleanly.
- **Live watches (`watch sub | unsub | list`):** `watch sub [--since <lsn>]
  [--kinds state,attr,struct,action,enabled,timer] [--subtree <id>]` subscribes
  and stays open. In client mode, the shell polls the socket while idle,
  printing server-pushed `EVENT` frames as they arrive (`[watch <id>] lsn=...`
  in text, `{"event":"watch",...}` in JSON), auto-renewing flow-control credit
  on `WATCH_PAUSED` notices, and answering server keepalive `PING`s. In
  embedded mode, live subscriptions emit events produced by the shell's own
  writes immediately after each command. `watch unsub <id>` stops delivery.
- **Transactions and cursors:** `txn begin | commit | rollback` span arbitrary
  lines, and `cursor open | fetch | close` pages results page by page (printing
  `(end of cursor)` in text mode when a cursor is exhausted).
- **Error resilience:** syntax errors, usage errors, and server/kernel refusals
  print on stderr and return to the prompt without ending the session. A lost
  server connection prints the error on stderr and exits 3.

## Values

A value is parsed against the attribute's **declared type**, so `42` is an
i64, a decimal or a timestamp only once the attribute is known:

| Type | Literal |
|---|---|
| bool | `true` · `false` |
| i64 | decimal |
| f64 | float syntax |
| decimal(p, s) | `12.34` — at most `s` fractional digits |
| string | the word as written; `"…"` when it has spaces (the five escapes `\"` `\\` `\n` `\t` `\r`) |
| bytes | `0x` + hex |
| timestamp | RFC 3339 (`2026-12-24T00:00:00Z`, `…+01:00`) → microseconds |
| duration | `1h30m` · `300ms` · `5s`; a bare integer is µs |
| node_ref | `node:<id>` |
| enum | the VALUE key, through the attribute's `EnumType` |
| record | `{ f0 = 1, f1 = "x" }` — a TOML inline table; omitted fields are absent; quote the whole word when it has spaces |

## Output

Aligned text for humans; `--format json` for machines. Both carry the same
fields; JSON keys are sorted. Data goes to stdout, diagnostics to stderr.

```
$ latticedb-cli --dir /data/latticedb database list
key  database_id  path  present
ops  2            ops   true
pm   1            pm    true

$ latticedb-cli --dir /data/latticedb --format json database list
{"database_id":2,"key":"ops","path":"ops","present":true}
{"database_id":1,"key":"pm","path":"pm","present":true}
```

A snapshot is three sections (`nodes:`, `edges:`, `scalars:`) with a `kind`
per line in JSON — `node`, `edge`, and for a cell `scalar` or `vector` (the
row of a vector's first cell, or of a vector with none at `k = 0`; above).
A key-aligned row carries each present cell as
`value@lsn` (text) or `{"lsn","value"}` (JSON); an absent cell is empty
(text) or `null` (JSON). A cell's text is the literal that parses back to it.

## Exit status

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | refused — `CODE: hint — detail` on stderr, a SPEC-02 §7 registry name, named once; a plan with rejections; a failed `verify` |
| 2 | usage — the command line, a key, a value, or the host config does not parse |
| 3 | I/O or internal |

## The textual grammar

One grammar for a command line and for a script line: words separated by
whitespace; `"…"` with the escapes `\"` `\\` `\n` `\t` `\r`; `'…'` literal;
`#` starts a comment where a word would start; `--` ends the flags.

Flags: `--name value`, `--name=value`, a switch `--name`. A flag the command
does not define is an error that names it and lists what the command takes;
nothing is silently ignored. A flag's value never starts with `--`. A
repeatable flag (`--require`, `--actor`, `--effect`, `--set`, `--lock`,
`--where`) may be given many times.

## The embedded mode trusts the operating-system user

The tool works on the database's files directly, with the rights of the user
running it — as any program does that opens a file this user owns. **It asks
for no password and checks no grant**: what the operating system lets that
user do to the directory, the tool does.

- `--subject <name>` only names the author recorded in `ACTION` records — a
  label on the record, not a login. A write `--subject bob` needs no
  credentials; nothing is authenticated, and nothing is authorized.
- `user create`, `user passwd`, `user drop` define **subjects of the server**
  (SPEC-02 §12.15), and `grant` / `revoke` the **rights of a network session**:
  both act on the sessions of `latticedb serve`, where every connection is
  authenticated by the policy table and every command is checked against the
  subject's grants (SPEC-02 §12.18). Here they are bookkeeping: the tool runs
  as the trusted library-mode host (SPEC-02 §4, `trust`) and is never checked
  itself; the grants it writes bind wire sessions.
- Access to the data is the directory's: give the directory to the users who
  may read or change the database, and to nobody else.

## One process, one writer

Every CLI command opens the database as its writer. A database served by a
Host process, or held open by another CLI, is refused by name — never read
through, never written twice.

## Starting a Host: `latticedb init`

```
latticedb init [--system | --user | --dir <dir>] [--profile <name>] [--database <key>] [--subject <name>] [--tcp <ip:port>] [--password-stdin]
```

One command writes everything a Host needs to start (SPEC-02 §12.46, §12.49)
— in the layout it is installed in:

| Form | Configuration | Data | The socket |
|---|---|---|---|
| `latticedb init` (the system layout) | `/etc/latticedb/` | `/var/lib/latticedb/` | `/run/latticedb/latticedb.sock` |
| `latticedb init --user` | `~/.config/latticedb/` | `~/.local/share/latticedb/` | `$XDG_RUNTIME_DIR/latticedb/latticedb.sock` |
| `latticedb init --dir <dir>` (portable) | `<dir>/` | `<dir>/` | the user's runtime directory, named after `<dir>` |

Each directory `init` writes into is absent or **empty** — anything else there
is refused by name and touched by nothing. The system layout is not run as
root: an administrator makes its directories and gives the data one to the
service user, which runs `init` (as `initdb` is run as `postgres`); when a
directory cannot be made, or is another user's, `init` says so with the
commands:

```
sudo useradd --system --home-dir /var/lib/latticedb --shell /usr/sbin/nologin latticedb
sudo mkdir -p /etc/latticedb /var/lib/latticedb /run/latticedb
sudo chown latticedb:latticedb /etc/latticedb /var/lib/latticedb /run/latticedb
sudo -u latticedb latticedb init
```

What it writes, and what it is:

| What | Where | Says |
|---|---|---|
| the host config | the configuration directory: `config.toml` | the `--profile` (default `dev`) as a file: every key; `[host] data_dir` names the data directory (`.` in the portable layout) |
| the policy table, the identity map | beside `config.toml` | named relatively in the configuration |
| the registry, the first database | the data directory: `databases.toml`, `<key>/` | `--database`, default `demo` |
| the first grant | in that database | the role `owner` — every scope — granted to `--subject` (default `admin`) |
| the secrets file | the data directory: `secrets.toml`, 0600 | the first subject's SCRAM verifier |
| a certificate, with `--tcp` | the data directory: `tls/` | self-signed, for development |

The data directory is created at 0700 and owned by the user that runs `init`;
the configuration directory at 0755 — it holds no secret. The password is one
line of stdin with `--password-stdin`, or typed twice on the tty (`password:`,
`again:`); it is never an argument and never empty. The output lists what was
written and says how to start and how to connect — the run of this build:

```
$ sudo -u latticedb latticedb init --password-stdin < password-file
config        /etc/latticedb/config.toml
profile       dev   as config.toml, every key in the file
data          /var/lib/latticedb
database      demo   id 1
subject       admin   the role `owner`: every scope, on `demo`
socket        /run/latticedb/latticedb.sock

to start:   latticedb serve
to connect: database `demo` as `admin`, by scram_sha_256 with its password, on the socket above
a second subject: latticedb-cli user create <name>
```

For a portable Host the last three lines name `--dir <dir>`:

```
to start:   latticedb serve --dir /work/scratch
to connect: database `demo` as `admin`, by scram_sha_256 with its password, on the socket above
a second subject: latticedb-cli --dir /work/scratch user create <name>
```

- `--config-dir <dir>`, `--data-dir <dir>` and `--socket <path>` move a root
  of the system or user layout (the data on another volume, the socket
  elsewhere); they are refused with `--dir`. `--tcp <ip:port>` asks for a TCP
  listener with STARTTLS: **no port is invented**, and the address is one to
  listen on — `0.0.0.0` and `::` are refused, as multicast and broadcast are.
  The certificate is self-signed, for development: a client trusts the file or
  asks for `tls = require`; a Host on a network brings its own certificate
  (`auth.tls_cert_file`, `auth.tls_key_file`). Without `XDG_RUNTIME_DIR` the
  socket of a user's or portable Host goes to a replacement directory private
  to the user, and the output says so.
- The first subject owns the first database: a session of that subject may
  change the schema and grant roles there. Every later subject starts with no
  right at all (`grant` gives them).
- Nothing is written — no directory is even made — before everything is
  checked (the names by their grammar, the profile, the address, the password,
  then the directories); a failure after that removes what was written, from
  both directories, and nothing else.
- The admin listener (below) is never generated: its subjects and its
  certificate are the operator's.

## The Host process: `latticedb serve`

```
latticedb serve [--dir <dir>] [--profile <name> | --config <file.toml>] [--database <key>]…
```

The Host binary (not the CLI) serves a Host over the wire (SPEC-02 §1–§6,
§12.49; ARCHITECTURE §4, §8): it takes a configuration by the search order (a
flag, `LATTICEDB_CONFIG`, `/etc/latticedb/config.toml`, the user's
`config.toml`; with `--dir <dir>`, the one beside the data when it is there),
finds the data directory through it (`host.data_dir`; `--dir` overrides it and
the log says so), opens every registered database that is present on its own
kernel thread, and serves them on the config's UDS socket — and TCP address,
when `network.listen_tcp` is set. One clock loop per database advances journal
time on `engine.timer_wheel_tick_ms` (SPEC-03 §9.12); SIGINT or SIGTERM stops
it cleanly: every kernel closed, the socket and the pid file removed. The CLI
refuses a database a served Host holds (above). **It does not run as root.**

- The log's `host.config` line names the configuration's source, the data
  directory and whether it came from `host.data_dir` or `--dir`.
- A database created **over the wire** while the Host runs is served at
  once, on a kernel thread and a clock loop of its own. A database created
  or imported with the embedded `database create` / `database import`
  reports `served: "when the Host next starts"` (in text and JSON); if a
  client connects to a registered database the running Host does not serve,
  the Host answers `NOT_FOUND` naming it (`registered, not served; restart
  the Host to serve it` — or `its directory is missing` when absent) and
  logs `host.database_unserved`.
- The data directory must already be a Host's — `latticedb init`, or
  `latticedb-cli --dir <dir> database create <key>`: a directory with files and
  no registry is refused, never adopted. The auth files are
  `auth.policy_table_path`, `auth.verifier_path`, `auth.identity_map_path`
  (SPEC-02 §12.29), by the one rule for relative paths: relative to the
  directory of the configuration file.
- The socket (`network.listen_uds`) and the pid file beside it are runtime
  files: the socket's directory is created when missing, and the socket is
  refused inside the data directory or directly in `/tmp` or `/var/tmp`.
- The admin plane (SPEC-02 §11, §12.41): `network.listen_admin` is the admin
  listener's `ip:port` — empty (every profile) means none. It is TLS at origin
  with a client certificate **mandatory**, over the data plane's own
  `auth.tls_*` files (all three are required: a missing one names its key),
  and admits a subject only by a policy rule on listener `admin`
  (`database = "any"`, `method = "client_cert"`, its `scope` bound), on
  `resources.admin_threads` runtime threads. It serves gRPC — `Health`,
  `Metrics`, `SchemaAdmin` (`PlanSchemaTxn`, `ReloadPolicyTable`,
  `ListSubjects`), `Storage` (`TriggerCompaction`) — and `GET /metrics` for
  a scraper, under the same mTLS. A dry run needs the catalog's grant of
  `administer` too (make it with the CLI, as for any subject); the two
  control actions need it in the admin rule's bound. A wire client on it, or HTTP/2 on a data-plane
  listener, is refused `WRONG_PLANE`.
- TLS at origin (SPEC-02 §12.25): `auth.tls_cert_file` and `auth.tls_key_file`
  name the listener's certificate and key, PEM, together; `auth.tls_ca_file`
  the CAs whose client certificates are verified (a policy rule under
  `verify_ca` or `verify_full` requires it, or the Host does not start).
  Relative paths resolve under the Host directory; empty means no TLS. The
  TCP listener then grants `STARTTLS` after PARAMS.
- `network.proxy_protocol = true` when a PROXY v2 sender sits in front of
  the TCP listener: the header is the connection's first bytes and the
  address it names is the connection's source (SPEC-02 §12.20).
- `network.cursor_window_rows` / `network.cursor_window_bytes` bound a
  cursor's page; a `CURSOR_OPEN` may name a smaller window, and a fetch's
  budget is never above it (SPEC-02 §12.13 b, §12.32). `network.max_frame`
  bounds a snapshot: a larger one is `LIMIT_EXCEEDED`, named with the way
  out (scope it by graph or subtree).
- A profile whose `network.session_target` is above the threads ceiling
  (4 096 — SPEC-02 §12.26) is refused at start by name: it needs a session
  runtime this build does not have.
- `--database <key>` serves that database only (repeatable).
