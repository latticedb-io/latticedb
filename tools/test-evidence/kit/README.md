# LatticeDB — the command-line tool

Version {{VERSION}} · package built {{DATE}}

This package is for using LatticeDB the way a client does. It holds the
command-line tool, the same tool as a Docker image, this guide, and the logs
of the tests we ran against this build. Nothing here needs the source code.

## What is in the package

| Path | What it is |
|---|---|
| `latticedb-cli` | The tool, for Linux x86-64. It is the whole product in one file: a database is a directory, and the tool works on that directory directly — like `sqlite3`, not like `psql`. Nothing to install and no server to start. |
| `docker/` | The same tool as an image, with the database kept on a Docker volume. |
| `examples/` | The schema file, an example configuration, the command sequences used below, and `quickstart.out`: every command of this guide with the output it gave on this build. |
| `tests/` | The logs of the tests we ran against this build. |
| `SHA256SUMS` | Check the tool before you use it: `sha256sum -c SHA256SUMS`. |

## Run it in Docker

```
cd docker
docker compose build                                   # once
docker compose run --rm latticedb database create demo
docker compose run --rm latticedb database list
docker compose run --rm latticedb --db demo schema apply /work/schema.txt
docker compose run --rm latticedb --db demo script /work/tour.txt
docker compose run --rm latticedb --db demo read-node 0
```

- Every command sees what the previous ones wrote: the database lives in
  the Docker volume `latticedb-data`. `docker compose down -v` deletes it.
- `/work` inside the container is this package's `examples/` directory, read-only.
- A shell, when you want one:

  ```
  docker compose run --rm --entrypoint bash latticedb
  latticedb-cli --host /data --profile dev --db demo read-node 0
  ```

- Without compose:

  ```
  docker build -f docker/Dockerfile -t latticedb-cli:{{VERSION}} .
  docker run --rm -v latticedb-data:/data latticedb-cli:{{VERSION}} database list
  ```

## Run it directly

```
chmod +x latticedb-cli
./latticedb-cli --version
./latticedb-cli --help
```

Needs Linux x86-64 with glibc 2.34 or newer (Debian 12, Ubuntu 22.04 or
later releases).

## How every command is written

> **Since SPEC-02 §12.49 (DEC-49) the tool also finds its configuration by a search
> order** — `--config <file>`, `LATTICEDB_CONFIG`, `/etc/latticedb/config.toml`,
> `~/.config/latticedb/config.toml` — and the data through it (`host.data_dir`);
> `latticedb init --dir <dir>` writes a portable layout whose `--dir <dir>` then needs
> no `--profile`. The commands below show the older `--host <data> --profile dev` pair,
> which still works; the next kit is rewritten the new way.

```
latticedb-cli --host <data directory> --profile <name> [--db <key>] [--format text|json] <command> …
```

- `--host <dir>` — the data directory. It holds one or more databases.
- `--profile <name>` — a built-in set of size limits: `dev`, `laptop`,
  `server`, `analytics`. `dev` is right for a first look. One must be named;
  there is no default.
- `--config <file.toml>` — the same settings from a file of your own,
  instead of a profile (below, *Your own configuration*).
- `--db <key>` — the database a command works on. A key is lowercase
  letters, digits and `_`, starting with a letter, up to 64 characters.
- `--format json` — JSON Lines instead of aligned text (one object per record).
- Global flags come **before** the command.

The examples below write `--host <data>` for the data directory.

## First ten minutes

### 1. A database

```
$ latticedb-cli --host <data> --profile dev database create demo
key          demo
database_id  1
path         /data/demo

$ latticedb-cli --host <data> --profile dev database list
key   database_id  path  present
demo  1            demo  true
```

### 2. A schema

The schema is a text file, one operation per line. Save this as
`examples/schema.txt` (it is in the package):

```
graph create pm "Project management"
key-type create ordinal dense ordinal
attr create title string
attr create amount i64 --monotonicity increasing
set create task_meta scalar title amount
model create task_flow finalizing --initial open open running done@success failed@failure
transition add start --model task_flow --from open --to running --actor human
transition add complete --model task_flow --from running --to done --actor human
transition add fail --model task_flow --from running --to failed --actor human
node-type create project "Project" --model task_flow --key-type ordinal --set task_meta
```

`schema plan` checks a file and changes nothing; `schema apply` applies it as
one step — if any line is rejected, nothing is applied.

```
$ latticedb-cli --host <data> --profile dev --db demo schema plan examples/schema.txt | head -3
op  accepted  error  r13
0   true
1   true

$ latticedb-cli --host <data> --profile dev --db demo schema apply examples/schema.txt
ops           10
schema_epoch  1
```

What it says: a graph named `pm`; two attributes, `title` (text) and
`amount` (a whole number that may only grow); a set of attributes
`task_meta` that a node carries; a life cycle `task_flow` with the states
`open`, `running`, `done` (a successful end) and `failed` (an unsuccessful
end), starting in `open`; three moves between them; and a node type
`project` that has the life cycle and the attributes.

### 3. Write

```
$ latticedb-cli --host <data> --profile dev --db demo create-node --graph pm --type project title="First project"
node  0
$ latticedb-cli --host <data> --profile dev --db demo create-node --graph pm --type project title="Second project"
node  1
```

Node ids start at 0. `set-attr` changes an attribute; `action` moves a node
along its life cycle:

```
$ latticedb-cli --host <data> --profile dev --db demo set-attr 1 amount 10
node  1
set   true

$ latticedb-cli --host <data> --profile dev --db demo action 1 start
node       1
from       open
to         running
spawned    []
cancelled  0
```

### 4. Read

```
$ latticedb-cli --host <data> --profile dev --db demo read-node 1
node    1
graph   0
type    project
state   running
epoch   4
parent
scalars:
attr    value
amount  10
title   "Second project"

$ latticedb-cli --host <data> --profile dev --db demo history 1
lsn  kind        detail                            author
…   (one line per change to this node, oldest first)
```

- `snapshot` — every node of a graph, or of one branch (`--subtree <id>`), with its attributes. A list (an attribute with several values) shows its first value and says how many it holds: `read-node` shows the first and the last, `cursor --attr` shows all of them. `--at-epoch <n>` shows the database as it was at that point. It goes back only to the last checkpoint (the automatic one after enough writes counts): an older epoch is refused, and the message names the oldest readable epoch.
- `read-node <id>` — one node: its type, its state, its attributes.
- `cursor --attr <name>` — every value of one attribute, across nodes.
- `history <id>` — what changed for a node, in order.
- `blockers <id>` — what keeps a node from moving right now (empty when nothing does).
- `watch [--since <lsn>]` — the changes of the current session, in order. In a one-shot command there are none; inside a script it reports what the lines above it did.

`epoch` and `lsn` are counters that grow with every change; they let two
people talk about the same moment of the database.

### 5. Several commands in one go

A script is a text file with one command per line; `#` starts a comment.
All its lines run in one session and stop at the first failure. This is
`examples/tour.txt` — a first database in one go, on a database that has the
schema above and nothing else:

```
$ latticedb-cli --host <data> --profile dev --db demo script tour.txt
node  0
node  1
node  1
set   true
node       1
from       open
to         running
spawned    []
cancelled  0
node    1
graph   0
type    project
state   running
epoch   4
parent
scalars:
attr    value
amount  10
title   "Second project"
lsn  kind        detail                            author
…
```

Inside a script only: `txn begin`, `txn commit`, `txn rollback` — a group of
commands that lands together or not at all; and `cursor open`, `cursor
fetch <id>`, `cursor close <id>` for reading an attribute one page at a time.

### 6. Machine-readable output

Add `--format text|json`: every command prints one JSON object per record
and nothing else on standard output.

```
$ latticedb-cli --host <data> --profile dev --db demo --format json read-node 1
{"epoch":4,"graph":0,"node":1,"parent":null,"scalars":{"amount":10,"title":"Second project"},"state":"running","type":"project","vectors":[]}

$ latticedb-cli --host <data> --profile dev --format json database list
{"database_id":1,"key":"demo","path":"demo","present":true}
```

### 7. Your own configuration: `--config`

Every command takes a host configuration. A built-in `--profile` is one way;
a file of your own with `--config <file.toml>` is the other. A file holds
every setting — nothing is defaulted inside a file, and a missing or
misspelled one is refused by name.

`examples/audit-log.toml` is a complete file: the `dev` profile with its log
written, as JSON, to a file — the form `audit export` reads. Its `log_dest`
is the one line to adapt to a place this user may write (in the Docker image,
`/data` is the volume, and the file is right as it is):

```
$ latticedb-cli --host <data> --config examples/audit-log.toml --db demo status
key                             demo
version                         0.1.0-alpha.2
database_id                     1
…
```

Each day starts a new log file, named `<log_dest>.<date>`.

To start from another profile, print it as a file with the `latticedb`
binary of the same version, change what you need, and check it:

```
latticedb config show server > host.toml
latticedb config validate host.toml
```

### 8. Keep a copy, and restore it

```
$ latticedb-cli --host <data> --profile dev database export demo --to backup
key          demo
database_id  1
generation   2
snapshot_id  2
created_lsn  21
files        6
bytes        2929
list_crc     28bb030f
path         backup
```

`database export` takes a consistent copy of one database into a directory
that does not exist or is empty. `database import` checks such a copy and
restores it under its key — into **another** data directory at any time, or
into the same one only after the original database is gone:

```
$ latticedb-cli --host restore --profile dev database import demo --from backup
key          demo
database_id  1
generation   2
snapshot_id  2
created_lsn  21
files        6
bytes        2929
last_lsn     21
state        5a0959df48aaad95
path         restore/demo
verified     true
```

`state` is a short fingerprint of the database's content: the same content
always gives the same fingerprint. `verify` prints the fingerprint of a
database on its own.

### 9. A refused command

A command that cannot be done changes nothing, prints one line on standard
error and exits with status 1:

```
$ latticedb-cli --host <data> --profile dev --db demo action 1 start
latticedb-cli: ORDER_CONFLICT: transition fires from `open`, node is in `running`

$ latticedb-cli --host <data> --profile dev --db demo read-node 99
latticedb-cli: NOT_FOUND: node must exist — node 99 not found

$ latticedb-cli --host <data> --profile dev --db demo create-node --graph pm --type nosuch title="No such type"
latticedb-cli: NOT_FOUND: known types: project — node type `nosuch` is not declared

$ latticedb-cli --host <data> --profile dev --db demo link 0 1 --kind guard
latticedb-cli: CYCLE: offending path: 1 → 0 — `link 0 1 --kind guard`: edge 0→1 closes a dependency cycle
```

The word in capitals is the reason, named once; the text after the colon
says what was found instead. The last example needs a link from 1 to 0 first
(`link 1 0 --kind mirror`).

## Commands

| Area | Commands |
|---|---|
| Databases | `database create <key>` · `database list` · `database status <key>` · `database drop <key>` · `database export <key> --to <dir>` · `database import <key> --from <dir>` |
| Schema | `schema plan <file>` · `schema apply <file>` · `schema dump` · `schema bundle list` · `schema bundle install <name>` |
| Create, change, remove | `create-node --graph <g> --type <t> [--parent <id>] [attr=value …]` · `set-attr <id> <attr> <value>` · `delete-node <id> [--cascade]` · `link <src> <dst> --kind <k>` · `unlink <edge>` · `append-rows <id> --set <s> --rows "…"` · `append-cells <id> <attr> [k=]value …` · `action <id> <transition> [--actor human\|agent]` |
| Read | `snapshot [--graph <g>] [--subtree <id>] [--at-epoch <n>]` · `read-node <id>` · `cursor --attr <a> [selection] [filter]` · `blockers <id>` · `history <id> [--from <lsn>] [--to <lsn>]` · `watch [--since <lsn>]` |
| Maintenance | `status` · `checkpoint` · `reindex` · `verify` · `advance-time <to_us>` |
| Script only | `txn begin` · `txn commit` · `txn rollback` · `cursor open` · `cursor fetch <id>` · `cursor close <id>` |

`--help` prints every command with its flags. A selection narrows a read:
`--all` (default), `--subtree <id>`, `--graph <g>`, `--type <t>`,
`--state <type>,<state>`; a filter is a key or value range (`--k-min`,
`--k-max`, `--v-min <a>=<min> --v-max <a>=<max>`). `--max-rows <n>` bounds a
one-shot `cursor`.

A node carries the attributes of its type's sets. An attribute with one
value is set with `set-attr`; an attribute that is a **list** grows with
`append-cells` (one values line) or `append-rows` (one row of several
attributes at once) — `set-attr` on a list is refused.

### The schema file

One operation per line, `#` starts a comment, no control flow. Names are
lowercase letters, digits and `_`. Text in quotes.

| Operation | Line |
|---|---|
| Graph | `graph create <key> "<title>"` |
| Key type | `key-type create <key> dense\|sparse ordinal` |
| Enum | `enum create <key> <value> …` |
| Attribute | `attr create <key> <type> [--required] [--default <value>] [--monotonicity increasing\|decreasing]` |
| Set of attributes | `set create <key> scalar <attr> …` or `set create <key> table <attr> …` |
| Life cycle | `model create <key> finalizing --initial <state> <state> … [<end>@success\|failure …]` |
| Move | `transition add <key> --model <m> --from <state> --to <state> [--require <rule>] … [--actor human\|agent] [--lag <ms>] [--on-deadline <transition>]` |
| Node type | `node-type create <key> "<title>" --model <m> --key-type <k> [--parent <type>] [--set <set>] … [--lock <state>=<set>]` |
| Rule | `rule create <key> <predicate>` |
| Role | `role create <key> <right> …` |
| Index | `index create <key> by-state --type <type>` |

A rule's predicate is written as a call, for example
`attr_present(title)` or `attr_cmp(amount,gte,10)` (`eq ne gt gte lt lte`).
A rule is declared once, here — a guard then names it by its key:
`link <src> <dst> --kind guard --guard <state>,<transition>[,lag=<ms>][,predicate=<key>]`.
A predicate cannot be written on the command line.
A `--lag <ms>` move happens by itself once the node has waited that long in
`--from`, unless it moves first; `--on-deadline` names the move that fires
then. Every state must be reachable from the first one — a state no move
enters is rejected, and with it the whole file.

Attribute types: `bool`, `i64`, `f64`, `string`, `bytes`, `timestamp`,
`duration`, `node_ref`, `decimal(<p>,<s>)`, `enum:<key>`, and
`vector<…>` for a list of values.

**Not available in this version:** an attribute whose type is a record.
(`record create` is accepted, but no attribute can be declared with it.)

Three ready-made schemas ship with the tool — `schema bundle list` names
them (`process-mgmt`, `state-driver`, `analytics`); `schema bundle install
<name>` adds one, `schema dump` shows what is defined.

## Values

| Type | How it is written |
|---|---|
| bool | `true` · `false` |
| i64 | `42` |
| f64 | `1.5` |
| decimal(p, s) | `12.34` — at most `s` fractional digits |
| string | the word as written; `"…"` when it has spaces (`\"` `\\` `\n` `\t` `\r` are the escapes) |
| bytes | `0x` + hex |
| timestamp | RFC 3339: `2026-12-24T00:00:00Z` |
| duration | `1h30m` · `300ms` · `5s`; a bare integer is microseconds |
| node_ref | `node:<id>` |
| enum | one of the value names declared for it |

In text output a value is printed the way it is written. In JSON output a
timestamp or a duration is a number of microseconds, and a decimal is a
string.

## Output, errors, exit status

- Data goes to standard output; diagnostics and the tool's own log go to
  standard error. The log lines start with a timestamp.
- Exit status: `0` done · `1` refused (one `CODE: reason` line on standard
  error) · `2` the command line is wrong · `3` an I/O error.

## Rules to know before you test

- **One process per data directory at a time.** A second process is refused
  with a message; run commands one after another.
- **A refused command changes nothing.** A script stops at its first failure;
  what ran before it is kept.
- **Nothing is overwritten or dropped in passing.** `database drop` is
  refused while the database is in use; an export never overwrites its
  destination; an import never replaces an existing database.
- **There is no default profile and no default data directory.** Both are
  named on every command line.
- **The tool does not ask who you are.** It works on the data directory's
  files directly, with the rights of the user running it — as any program
  does that opens a file you own. No password is asked and no grant is
  checked: what that user may do to the directory, the tool does.
  `--subject <name>` only labels the author of an action. `user create` and
  `grant` define subjects and rights that act on the sessions of the server
  (`latticedb serve`), not on this tool.
- **Node ids start at 0.**

## The test logs

`tests/` holds what we ran against this exact build: {{TESTS}} tests that
drove `latticedb-cli` as separate processes, with the commands this guide
describes — all passed. Start with `tests/SUMMARY.md`. Each folder there has
`tests/` with every test's own log, and `evidence/` with, for every process a
test launched, the command line it used (`test.jsonl`) beside that process's
own output (`app/`).
