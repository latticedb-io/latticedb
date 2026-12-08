# Where LatticeDB lives on a file system — install, configure, run

> **Status: DECIDED 2026-12-08 — the owner approved D1–D8 as recommended ("Approved!
> Go ahead!"), and they are implemented** (SPEC-02 §12.49 — DEC-49; the rework of
> T-517). What the implementation added inside the decisions: `init`'s
> `--config-dir`, `--data-dir` and `--socket` move a root of the system or user
> layout; `--dir <dir>` alone takes the configuration beside the data when it is
> there; the registry's verbs of the tool (`database list|status|drop`) need no
> configuration when `--dir` names the data; the pid file sits beside the socket.
> §8 lists what changed in the contract. The packaging (deb/rpm, the unit, sysusers,
> tmpfiles) and the image (§5.4, §5.5) are tasks still: T-518 and a proposed
> packaging task.
>
> **The owner's words.** An application should meet the FHS — executables in a standard
> place, system configuration under `/etc/<app>`, living data under `/var/lib/…`, shared
> resources under `/usr/share`, a user's configuration in `~/.config/<app>`, cache in
> `~/.cache`. There is a lifecycle every application has: *install* (system-wide or local
> user) → *configure* (the config file in the right place) → *run* (the living data in the
> right place). "We are working on the model software." And of ED-84's sentence — "serve
> resolves them against the Host directory, the tool against the working directory" — the
> owner's reading: it looks as if we do not know where we store the application's data
> at all. That reading is right.

## 1. The question

LatticeDB writes eleven kinds of things (§4) and the contract says where one of them
lives: ARCHITECTURE §4 names **the Host directory** — one directory holding the registry,
the databases and the Host lock. Everything else was placed beside it as it was built: the
configuration, the policy table, the identity map, the secrets file, the TLS files, even
the Unix socket. T-517's `latticedb init --host <dir>` then made that one directory the
default. That is the layout of a scratch database (`initdb -D /tmp/pg`), and it is right
for one — and wrong as *the* layout of an installed database. ED-84 was its first
symptom: with no notion of "configuration here, data there", each command had to invent
where a relative path lands.

The model software does not. PostgreSQL, MariaDB, ClickHouse and Redis all keep
configuration, data, runtime files and logs in four different places, and they do it the
same way because a standard says so.

## 2. What the standards say

| Standard | What it is |
|---|---|
| **FHS 3.0** | The Filesystem Hierarchy Standard, 3 June 2015 — the latest edition. Republished on 6 November 2025 by freedesktop.org, which has since maintained it. |
| **UAPI.9 "Linux File System Hierarchy"** | The UAPI Group's description of a modern Linux system — "an evolution of the historical UNIX layout" that includes FHS 3.0, `hier(7)` and the XDG specifications, and is *stricter*: it separates vendor defaults from local configuration, and static installed files from persistent data and ephemeral runtime files. systemd "implements and expects the layout described in this specification" (its `file-hierarchy(7)` points at it). |
| **XDG Base Directory Specification 0.8** | Where a *user's* program keeps its files: `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME`, `$XDG_RUNTIME_DIR`, `~/.local/bin`. |

What they prescribe for a package (UAPI.9's own tables, "System package variable files
locations" and "User package variable files locations"):

| Kind of file | A system package | A user's install |
|---|---|---|
| commands run from a shell | `/usr/bin/` | `~/.local/bin/` |
| private static resources, a daemon binary | `/usr/lib/<package>/` | `~/.local/lib/<package>/` |
| architecture-independent resources, documentation | `/usr/share/<package>/`, `/usr/share/doc/<package>/` | `~/.local/share/<package>/` |
| pristine vendor defaults (copied into place, never read from here) | `/usr/share/factory/etc/<package>/` | — |
| **configuration** | `/etc/<package>/` | `$XDG_CONFIG_HOME/<package>/` (`~/.config/<package>/`) |
| **persistent private data** | `/var/lib/<package>/` | `$XDG_DATA_HOME/<package>/` (`~/.local/share/<package>/`) |
| **runtime data: sockets, pid files** | `/run/<package>/` | `$XDG_RUNTIME_DIR/<package>/` |
| logs | `/var/log/<package>/` (or the journal) | `$XDG_STATE_HOME/<package>/` (`~/.local/state/…`) |
| cache | `/var/cache/<package>/` | `$XDG_CACHE_HOME/<package>/` (`~/.cache/…`) |

The sentences that decide our case:

- `/var/lib/<package>/` — "Persistent private data of the package. This is the primary
  place to put persistent data that does not fall into the other categories. Packages
  should be able to create the necessary subdirectories in this tree on their own."
- `/run/` — "a `tmpfs` file system for system packages to place runtime data, socket
  files, and similar … flushed on boot"; and, stricter, "`/run/` shall be the only
  location to place sockets and FIFOs."
- `/etc/` — "System-specific configuration … no binaries" (FHS 3.0); UAPI.9 adds that a
  program must work with safe fallbacks when it is missing.
- Unprivileged write access is the exception: a service creates its `/var/lib` and
  `/run` directories "via the `StateDirectory=` and `RuntimeDirectory=` directives of
  service units" (systemd; it also has `ConfigurationDirectory=`, `LogsDirectory=`,
  `CacheDirectory=`), or a `tmpfiles.d(5)` fragment.
- XDG: `$XDG_RUNTIME_DIR` "user-specific non-essential runtime files … (such as
  sockets, named pipes, …) … mode 0700"; when it is not set, an application falls back to
  a replacement directory "and print a warning message".

## 3. What the model software does

### 3.1 PostgreSQL

**Upstream, from a tarball.** "In file system terms, a database cluster is a single
directory under which all data will be stored … It is completely up to you where you
choose to store your data. There is no default." `initdb -D <dir>` (or `PGDATA`)
creates it and **refuses a directory that already contains files**; it revokes access
from everyone but the PostgreSQL user (0700 directories, 0600 files); it takes the
superuser's password with `-W`/`--pwfile`, never as an argument; it does not run as
root. The configuration (`postgresql.conf`, `pg_hba.conf`, `pg_ident.conf`) sits in the
data directory unless `config_file` says otherwise; so does `postmaster.pid`. And:
"If you are using a pre-packaged version of PostgreSQL, it may well have a specific
convention for where to place the data directory … you should use that script in
preference to running `initdb` directly."

**Debian (`postgresql-common`) — the packaged layout, one cluster per `<version>/<name>`:**

| Kind | Where |
|---|---|
| configuration | `/etc/postgresql/<version>/<cluster>/` — `postgresql.conf`, `pg_hba.conf`, `pg_ident.conf`, `start.conf`, `pg_ctl.conf`, a `log` symlink |
| data | `/var/lib/postgresql/<version>/<cluster>/`, named by `data_directory` **in the configuration** |
| runtime | the Unix socket in `/var/run/postgresql/`; `/tmp` is allowed for other users and called unsafe — "everybody can create a socket there and impersonate the database server" |
| logs | `/var/log/postgresql/postgresql-<version>-<cluster>.log` |
| host-wide files | `/etc/postgresql-common/` — `createcluster.conf` (the defaults every new cluster takes), `root.crt` |

`pg_createcluster` makes all of it; the package creates the `main` cluster when it is
installed; "a cluster must not be owned by root"; the first free port from 5432 is
chosen and written into the configuration; SSL is on with the system's **self-signed**
"snakeoil" certificate until the operator brings one.

**Red Hat:** `PGDATA=/var/lib/pgsql/<version>/data`, the configuration inside it — the
tarball convention, applied by the package.

**Clients.** libpq needs no argument for a local server: a compiled-in socket directory
(`/tmp` upstream, `/var/run/postgresql` on Debian), port 5432, the operating system's
user name and a database of the same name; `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`
and a service file override them.

### 3.2 MariaDB / MySQL

Option files are read **all, in order**, a later one overriding an earlier one:
`/etc/my.cnf`, `/etc/mysql/my.cnf`, `$MARIADB_HOME/my.cnf`, `~/.my.cnf`; `!includedir`
pulls in `/etc/my.cnf.d/`; `--defaults-file`, `--no-defaults` and `--print-defaults`
(print what would be used, and leave) select or show them; the `[client-server]` group
holds what the clients and the server share — the socket, the port. The data is
`/var/lib/mysql`, **users and grants included** (`mysql.global_priv`, in the data
directory); the socket `/run/mysqld/mysqld.sock`.

### 3.3 ClickHouse

`/etc/clickhouse-server/config.xml` with fragments in `config.d/` (the packaged file
is kept pristine, customization goes in fragments), `users.xml` with `users.d/`;
`--config-file` names another. With none, the server looks in the working directory,
then starts with the configuration embedded in the binary. The data is
`/var/lib/clickhouse/`; the logs `/var/log/clickhouse-server/`. ClickHouse also writes
the configuration **as it took effect** into the data directory
(`preprocessed_configs/`), for the operator to read.

### 3.4 Others, in one line each

- **Redis:** `/etc/redis/redis.conf`, `/var/lib/redis/`, the pid file and the socket
  path under `/run/redis/` (the socket switched off by default),
  `/var/log/redis/redis-server.log` (Debian's package).
- **etcd:** `/etc/etcd/etcd.conf`, `/var/lib/etcd`.
- **SQLite, DuckDB** — the embedded case: a file wherever its owner puts it; nothing
  is installed or configured. This is LatticeDB's library mode (SPEC-02 §1).

### 3.5 The lessons

1. **Two roots, never one.** Configuration and data live apart, and in every packaged
   layout the data directory holds no configuration. PostgreSQL upstream's
   config-in-PGDATA is the tarball convention — and PostgreSQL itself says to prefer the
   package's layout when there is one.
2. **Runtime files go to `/run`.** Sockets and pid files: ephemeral, on a `tmpfs`, never
   in the data tree, never in `/tmp`.
3. **One directory per package** under each root.
4. **Identity is state.** Roles live with the data: PostgreSQL's `pg_authid`,
   MariaDB's `mysql.global_priv`. They change while the system runs, by the system's own
   commands; they are not files an administrator edits.
5. **The server's private key is data**: in the data directory at 0600 (PostgreSQL's
   `server.key`), or under `/etc/ssl/private` — never where a second user can read it.
6. **Tools find the server by convention first**, then by environment, then by flags —
   and can say which they used (`--print-defaults`).
7. **Never as root.** A service account owns the data (0700); `initdb` refuses a
   non-empty directory; the first password is prompted for or piped, never an argument.
8. **A container keeps the data at the standard place** on a volume
   (`/var/lib/postgresql/data`, `/var/lib/mysql`) and takes its configuration from the
   environment at start; inside, the packaged layout still applies.

## 4. Where LatticeDB stands

**Today: one directory for everything.** `latticedb init --host <dir>` (T-517) writes
into a single Host directory `config.toml`, `policies.toml`, `identity.toml`,
`secrets.toml`, `tls/`, `databases.toml`, the first database and `HOST.lock` — and
`serve` puts the Unix socket there too. `serve` resolves the configuration's relative
paths against that directory; `latticedb-cli` resolves them against its working
directory (ED-84). Nothing in the contract says where an installed LatticeDB lives:
ARCHITECTURE §4 names the Host directory, §10 lists deployment topologies, and no
document has the lifecycle.

**The files, by what they are:**

| File | What it is | Why |
|---|---|---|
| `config.toml` | configuration | written once by `init` or the operator; read by every command |
| `policies.toml` | configuration | the policy table — SPEC-02 §4 calls it host configuration, hot-reloadable |
| `identity.toml` | configuration | the operator's map of credentials to subjects (§12.29) |
| `databases.toml`, `HOST.lock` | **data** | the registry: changed by `database create/drop/import` as the system runs (ARCHITECTURE §4) |
| `<key>/…` | **data** | MANIFEST, snapshot, journal, parts: the database |
| `secrets.toml` | **data** | the SCRAM verifiers: changed by `user create/passwd/drop` as the system runs — PostgreSQL's `pg_authid`, MariaDB's `mysql.global_priv` (lesson 4) |
| `tls/server-key.pem`, `tls/server-cert.pem` | **data** (D2) | the server's private key: lesson 5. A production certificate is installed by the operator, a development one is generated by `init` |
| the Unix socket | runtime | lesson 2 |
| the log file | logs | `observability.log_dest`; stderr (the journal) by default |
| the copies `verify` and `database import` make | temporary | the system temp directory today |
| the bundled schemas | vendor resources | embedded in the binary today |

## 5. The proposal

### 5.1 The lifecycle, three ways to install

**Installed as a system package** (deb, rpm — a later task; the layout is what matters
now):

```
/usr/bin/latticedb, /usr/bin/latticedb-cli, /usr/bin/lattice-pooler     commands
/usr/share/latticedb/            the profiles as files, the examples
/usr/share/doc/latticedb/, /usr/share/man/man1/                       documentation
/usr/lib/systemd/system/latticedb.service, sysusers.d, tmpfiles.d     the service

/etc/latticedb/                  CONFIGURATION — the administrator's
    config.toml
    policies.toml
    identity.toml
/var/lib/latticedb/              DATA — the service user's, 0700
    databases.toml, HOST.lock
    <database>/…
    secrets.toml                 0600
    tls/server-cert.pem, tls/server-key.pem
/run/latticedb/                  RUNTIME — created at start, gone at boot
    latticedb.sock
```

**Installed by a user** (no privilege): `~/.local/bin/` for the commands,
`~/.config/latticedb/` for the configuration, `~/.local/share/latticedb/` for the
data, `$XDG_RUNTIME_DIR/latticedb/` for the socket, `~/.local/state/latticedb/` for a
log file.

**Portable** — a scratch database for development and tests, a directory anywhere:
configuration and data **in one directory**, as `init` writes today. PostgreSQL
upstream's tarball convention, for the same use.

### 5.2 One rule for paths

*A relative path in a configuration file is relative to the directory of that file.* It
is the rule that makes a configuration movable and that ends ED-84: `policies.toml`
and `identity.toml` sit beside `config.toml` and are named relatively; the state files
live in the data directory and are named absolutely by `init` (`auth.verifier_path`,
`auth.tls_*_file`). One rule, for `serve`, for the tool, from any working directory.

### 5.3 The commands

- **`latticedb init`** — the system layout, for the service user (the package, or the
  administrator, has made `/etc/latticedb` and `/var/lib/latticedb` and given the
  second to that user — as `initdb` is run as `postgres` after `root` made the
  directory); **`latticedb init --user`** — the user layout; **`latticedb init --dir
  <dir>`** — the portable one. None runs as root. The flags of DEC-46 stay
  (`--profile`, `--database`, `--subject`, `--tcp`, `--password-stdin`).
- **`latticedb serve`** finds the Host by a search order (D5): a flag, then
  `LATTICEDB_CONFIG`, then the system layout, then the user layout — the first found;
  the configuration names its data directory (D3); `/run/latticedb/` is created at
  start. It says which configuration it took (`host.config`, as today).
- **`latticedb-cli`** uses the same search order, so `latticedb-cli --db demo status`
  needs no flag on an installed machine; `--config <file>` and `--dir <dir>` still
  name one.
- **`latticedb config paths`** (new, optional): print the layout — each kind's
  directory, whether it exists, which configuration the commands would take — MariaDB's
  `--print-defaults`.

### 5.4 The service user, permissions, systemd

A system user `latticedb` owns `/var/lib/latticedb` (0700) and nothing else;
`/etc/latticedb` is the administrator's; `/run/latticedb` is the service's. The unit:

```
[Service]
User=latticedb
ConfigurationDirectory=latticedb
StateDirectory=latticedb
RuntimeDirectory=latticedb
ExecStart=/usr/bin/latticedb serve
```

### 5.5 Containers

The image keeps the layout: the data at `/var/lib/latticedb` on a volume, the socket
at `/run/latticedb/latticedb.sock`, the configuration in `/etc/latticedb` — written by
the entry point on an empty volume (`latticedb init`, as PostgreSQL's image runs
`initdb`), the first subject's password from the environment, never an argument. The
process runs as `latticedb`, not as root.

### 5.6 Development and tests

The portable layout, in a temporary directory — what every test does today.

## 6. Where there is a real choice

- **What the configuration and the data know of each other (D3).** *(a) The
  configuration names the data directory* — a `[host] data_dir` key, as Debian's
  `postgresql.conf` carries `data_directory`: one flag (`--config`) or one search is
  enough for every command, and the tool — which needs the configuration for the
  kernel's tunables anyway (SPEC-03 §9.13) — finds the data through it. *(b) The data
  directory is the primary object* (`--dir`, `PGDATA`), and the configuration is
  searched for: one idea fewer in the configuration, but every command needs both, and
  "which configuration goes with this data" has no written answer. **(a) is
  recommended.**
- **The secrets file (D2).** With the data (recommended: lesson 4, and it is written by
  the system's own commands) or under `/etc/latticedb` (it is a password file, as
  `/etc/shadow` is — but `/etc/shadow` is not written by the database).
- **`init`'s forms (D6).** Three explicit forms (recommended) or one form that picks
  by privilege.
- **Several Hosts on one machine (D7).** One per layout in v1; named instances —
  PostgreSQL's `<version>/<cluster>` — are a later decision, and the layout leaves
  room for them (a level under each root).

## 7. The decisions — for the owner

| # | Decision | Recommendation |
|---|---|---|
| **D1** | **Three roots.** Configuration in `/etc/latticedb/`, data in `/var/lib/latticedb/`, runtime in `/run/latticedb/` (the socket, the pid file); the XDG directories for a user's install; never a socket in the data tree or in `/tmp` | yes |
| **D2** | **What is configuration and what is data.** Configuration: `config.toml`, `policies.toml`, `identity.toml`. Data: the registry, the databases, the secrets file, the TLS key and certificate | yes |
| **D3** | **The configuration names the data directory** — a `[host] data_dir` key in `config.toml`, written by `init` — and every command finds the data through the configuration | yes, (a) |
| **D4** | **One rule for relative paths**: relative to the directory of the configuration file — for `serve` and for the tool, from any working directory | yes |
| **D5** | **The search order**: a flag, then `LATTICEDB_CONFIG`, then `/etc/latticedb/config.toml`, then `$XDG_CONFIG_HOME/latticedb/config.toml`; the first found; the commands say which they took | yes |
| **D6** | **`init`'s forms**: `latticedb init` (the system layout), `--user`, `--dir <dir>` (the portable one: configuration beside data); none as root | yes |
| **D7** | **One Host per layout in v1**; named instances later | yes |
| **D8** | **The client's default**: a connection string with no host names the layout's socket — `/run/latticedb/latticedb.sock`, else `$XDG_RUNTIME_DIR/latticedb/latticedb.sock` — as libpq's default socket directory | yes |

With them: a service user `latticedb` that owns the data and nothing else; 0700 and
0600 as PostgreSQL; the systemd unit of §5.4; the image of §5.5.

## 8. What the decisions change

- **ARCHITECTURE §4**: the Host is three directories, not one; **§10** gains the
  lifecycle (install → configure → run) and the three ways to install.
- **SPEC-02 §10**: the `[host]` group (`data_dir`); **§12.46 (DEC-46)** is revised —
  `init`'s set, its names and its forms; **§12.47 (DEC-47 (4))** gives way to D4;
  **§12.16**: `--host <dir>` becomes `--dir <dir>`, optional on an installed machine;
  **DEC-43** (T-513): D8's default socket.
- **T-517** is reworked to the three forms (the acceptance — an empty directory, the
  binaries only, `init` → `serve` → a client answered — stays); **T-513/T-514/T-516**
  take D8; **T-518** (the image) and the kit (T-523) take §5.5; a **packaging task**
  (deb/rpm, the unit, sysusers, tmpfiles) is proposed. `docs/CLI.md`, `docs/MODEL.md`.
- **A Host made by today's `init`** is a portable-layout Host (`--dir`): nothing to
  migrate in an alpha.

## 9. Sources

- FHS 3.0 — <https://specifications.freedesktop.org/fhs/> (republished 6 November 2025;
  the 2015 text at <https://refspecs.linuxfoundation.org/FHS_3.0/>).
- UAPI Group, *UAPI.9 Linux File System Hierarchy* —
  <https://uapi-group.org/specifications/specs/linux_file_system_hierarchy/>;
  `file-hierarchy(7)` — <https://man7.org/linux/man-pages/man7/file-hierarchy.7.html>.
- *XDG Base Directory Specification* 0.8 —
  <https://specifications.freedesktop.org/basedir-spec/latest/>.
- PostgreSQL 18, §18.2 *Creating a Database Cluster*, §18.3 *Starting the Database
  Server* — <https://www.postgresql.org/docs/18/creating-cluster.html>,
  <https://www.postgresql.org/docs/18/server-start.html>.
- `pg_createcluster(1)`, postgresql-common 295 (Debian) —
  <https://manpages.debian.org/testing/postgresql-common/pg_createcluster.1.en.html>.
- MariaDB, *Configuring MariaDB with Option Files* —
  <https://mariadb.com/kb/en/configuring-mariadb-with-mycnf/>.
- ClickHouse, *Configuration Files* — <https://clickhouse.com/docs/operations/configuration-files>.
