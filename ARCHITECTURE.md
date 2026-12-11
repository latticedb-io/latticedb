# ARCHITECTURE — LatticeDB

> Emergenta · LatticeDB v1 · 2026-11-26 · Based on MANIFEST v0.3 (frozen)
> Specs (Schema Graph, Wire Protocol, Storage Format, MCP Surface) elaborate this document.

---

## 1. Overview & philosophy

One ledger, three event faces: **commands** (outer events — the only non-derivable input),
**derivations** (inner events — deterministic, replayable), **watches** (egress —
projections of the same journal from a single emission point).

Four minimality results the whole architecture rests on:

1. **Three write classes** — Δstructure · Δattributes · εactions. Nothing else enters;
   state is never written, only derived.
2. **Confluent propagation** — derived state is a unique monotone fixpoint
   (Kleene/Tarski); event order cannot change outcomes. This is what makes concurrent
   subtree writers safe.
3. **Schema-as-graph, compiled** — everything typed lives in the schema graph; a compiler
   turns it into dispatch masks, read-sets and the enabled-action index; runtime checks are
   bitmask tests; schema changes are journaled transactions.
4. **Journal = the only authority** — snapshot, columnar parts, indices, compiled masks
   are rebuildable projections; recovery replays to bit-identical state.

Design laws inherited from the manifest: kernel/shell split (P9) · compactness (P11) ·
domain neutrality (§7) · polyglot split (P10) · timer wheel as the only time source (P8).

## 2. Process decomposition

```
                       ┌─────────────────── Host process (latticedb) ───────────────────┐
 session/UX clients    │                                                                │
 (SDK, psql-like) ────►│  Wire listener (UDS/TCP, mTLS)  ──  Admin gRPC (DDL, metrics)  │
                       │        │ Session manager                │                      │
 pooler (sidecar) ────►│        ▼                                ▼                      │
 MCP gateway ────────► │  Transaction engine              Observability (metrics,       │
 REST/WS gateway ────► │   ├ validators R1–R13            audit export, dry-run)        │
                       │   ├ subtree U-locks                                            │
                       │   ├ SEQUENCER (journal LSN)                                    │
                       │   └ in-memory apply                                            │
                       │        │                                                       │
                       │        ▼                                                       │
                       │  Propagation engine                                            │
                       │   ├ worklist (fixpoint)         ── timer wheel (only clock)    │
                       │   ├ dependency algebra (8 kinds) ── stall detector             │
                       │   └ watch bus (single emission point)                          │
                       │        │                                                       │
                       │        ▼                                                       │
                       │  Schema compiler (per schema epoch: masks, read-sets,          │
                       │   enabled-action index, index defs)                            │
                       │        │                                                       │
                       │        ▼                                                       │
                       │  Storage engine: MANIFEST · snapshot · journal · parts         │
                       │   (self-healing: CRC + rebuild from journal)                   │
                       └────────────────────────────────────────────────────────────────┘
```

**Processes:**

- **`latticedb` (Host binary)** — everything above. Also usable as a **library** (in-process
  mode: plain function calls into the same crates; no sockets; trusted host-process subject).
- **Pooler (sidecar, first-party)** — identity translation (mTLS/SPIFFE → kernel subject +
  scopes), churn absorption, credential mapping, short-lived token issuance (phase v1.x).
  Thin, stateless besides credentials; connects upstream over few long-lived mTLS sessions.
  In v1 (SPEC-02 §12.28, §12.38 — BL-04, DEC-38) it is the churn absorber: one upstream
  connection per client, no pooling across subjects, no client credential in it; it
  terminates TLS for its clients, forwards the handshake and the AUTH exchange, and
  resumes a session on a fresh upstream connection with the host-issued resumption
  credential — the host's own statement that the subject authenticated, bound to the
  pooler's certificate and admitted by the policy table like any method.
- **MCP gateway** — Kotlin process on the SDK; speaks the wire protocol; maps MCP tools to
  commands; binds tool→scope.
- **REST/WS gateway** — Kotlin; same protocol client; serves the SPA read views.
- **CLI (`latticedb-cli`)** — drives a database: ops, the command registry (SPEC-02
  §7–§10), schema plan/apply, bundles — "ops and smoke tests; library mode + wire mode".
  Its shape is SPEC-02 §12.16: verbs, script mode, output forms.

Layering law: gateways are protocol *clients*; there is no second path into the core.

**Configuration subsystem (owner law: no hardcoded parameters).** Every tunable — limits,
flow-control windows, timer granularity, worklist depth, merge thresholds, arena budgets,
thread pools, TTLs — is a config parameter with documented default, safety clamp, unit and
description, held in **one host config file** together with the auth policy table.
Predefined profiles (`dev / laptop / server / analytics`) ship versioned;
`latticedb config autodetect` generates a tuned set from host CPU/RAM/disk; strict
validation fails startup on unknown keys (no silent defaults); hot-reload classes are
documented. Performance per config set is measurable through the admin metrics plane —
tuning is evidence-based (SPEC-02 §10).

## 3. Rust workspace layout

```
latticedb/                    (github.com/latticedb-io/latticedb)
├── crates/
│   ├── lattice-core/         SoA/CSR graph arrays, node-id spaces, epochs, attribute
│   │                         cells (in-memory), state codes. NO I/O, NO I/O deps.
│   ├── lattice-schema/       schema-graph entities + compiler → masks, read-sets,
│   │                         enabled-action index, index-def plans.  depends: core
│   ├── lattice-storage/      snapshot writer/reader (mmap), journal segments
│   │                         (append/replay), columnar parts + merges, manifest swap,
│   │                         CRC, codecs.                       depends: core
│   ├── lattice-engine/       FSM registry, transition/action dispatch, dependency
│   │                         algebra (AND OR KOFN GUARD INHIBIT XOR MIRROR WEIGHTED),
│   │                         worklist, timer wheel, stall detector.  depends: core, schema
│   ├── lattice-validate/     rules R1–R13 + kernel scope checks (R11). depends: core, schema
│   ├── lattice-tx/           transaction engine: subtree locks, staging, sequencer,
│   │                         write path orchestration.            depends: all above
│   ├── lattice-wire/         framing, handshake, policy table, SCRAM/cert/UDS auth,
│   │                         sessions, pipelining, cursors, Arrow IPC payloads,
│   │                         TLS material and streams both ways (listener and pooler).
│   │                                                              depends: tx, engine
│   ├── lattice-admin/        gRPC control plane: metrics, dry-run plan_schema_txn,
│   │                         health, audit export.                 depends: tx, storage
│   ├── lattice-pooler/       the sidecar: v1's churn absorber (SPEC-02 §12.28, §12.38 —
│   │                         one upstream connection a client, resumed by the host-issued
│   │                         credential; `docs/POOLER.md`).       depends: wire
│   ├── lattice-client/      the CLIENT of the wire: connect, handshake, STARTTLS,
│   │                         authentication, credit, typed requests and replies, the
│   │                         connection string.  (2026-12-08; opened by T-513 with the connection
│   │                         string, `connect` — SPEC-02 §12.43; T-514: the transport, the frames,
│   │                         SCRAM with the server's proof checked, the handshake, the session,
│   │                         typed requests and typed reads — blocking, every call bounded by a
│   │                         budget the caller gives. The test harness speaks on this crate: its
│   │                         handshake, SCRAM, RESUME, STARTTLS and every session.)
│   │                                                              depends: core, schema, wire
│   └── latticedb/            the Host binary: assembly + config.  depends: all
├── cli/                      latticedb-cli
├── fuzz/                     determinism oracle + replay fuzz (M5, seeded in M2; the
│                             oracles themselves are workspace tests — fuzz/README.md)
└── tests/                    property tests (algebra confluence, replay identity)
```

**Dependency rules:** strictly downward; `wire` never touches `storage` directly; `core`
has zero I/O (keeps library mode pure and fuzzing fast); Kotlin side lives in a separate
repo (`sdk-kotlin`, `gateway-mcp`, `gateway-rest`) consuming the wire protocol only —
one repository per non-Rust SDK (SQ-62, owner 2026-11-30). The contract they consume is
produced by THIS repository: the specs, a machine-readable frame schema and the
conformance suite. A Rust client, if ever, is a workspace crate.
No async runtime in kernel crates — `wire`/`admin` own tokio/tonic and hand commands to
blocking kernel APIs via bounded queues (SPEC-02 §12.8; the data-plane listener's session
tasks are threads until SPEC-02 §12.24's trigger — then a host configuration); the global allocator is
mimalloc by default behind a build feature, its tunables surfaced as §10 config
(SPEC-02 §12.9).

## 4. Containment & addressing

```
Host ─► Database (isolated: catalog, journal, node-id space)
          ├─ Catalog: schema graph (types, models, transitions, keys, rules, policies)
          └─ Graph schema (namespace) ─► composition forest (multiple roots) ─► nodes
```

| Identifier | Scope | Type | Notes |
|---|---|---|---|
| `database_id` | Host | u32 | assigned at CREATE DATABASE |
| `node_id` | Database | u32 | **one space across all graphs**; graphs own subsets |
| `attr_id` | Catalog | u16 | stable per schema epoch lineage |
| `k` | Node (KeyType) | u64 | dense sequence by default; sparse if KeyType declares |
| `epoch` | Node | u64 | monotone change counter; snapshot marker |
| `LSN` | Database journal | u64 | total order of all committed facts incl. schema txns |
| `schema_epoch` | Database | u64 | bumped by journaled schema transactions |
| `graph_id` | Database | u16 | namespace partition; rides in zone maps |

Node addressing = `(database, node_id)`; cell addressing = `(database, node_id, attr_id, k)`.

**The Host directory and its registry (DEC 2026-11-29, owner — BACKLOG SQ-07).** A Host
that hosts several Databases keeps them under ONE Host directory: `<host>/<key>/` is one
database directory (SPEC-03 §1) and `<host>/databases.toml` is the registry — a HOST
file, so SPEC-03 §2's "the only mutable file" stays true inside every database:

```toml
next_database_id = 3          # the next id CREATE DATABASE assigns; never reissued

[databases.pm]
database_id = 1
path = "pm"                   # relative to the Host directory
```

The registry is the id authority: `database_id` is allocated from `next_database_id`
and never reused, the registry is replaced by write → fsync → atomic rename (the
SPEC-03 §2 discipline), and a Host-level lock serializes registry mutations across
processes. A database key follows the SPEC-01 §2 key grammar — clients type it (the
policy table and HELLO match a database by key). `CREATE DATABASE` creates the
directory first and registers it second, so a crash can leave an unregistered directory
(garbage, visible to the operator) but never a registered database that does not exist;
`DROP DATABASE` unregisters first and removes the directory second.

**Over the wire, and live (SPEC-02 §12.54, §12.56 — DEC-44, DEC-54).** A session holding
`administer` at its database reads the registry (`DATABASE_LIST`, `DATABASE_STATUS`) and
changes it (`DATABASE_CREATE`, `DATABASE_DROP`); the embedded tool's `database` verbs are
the law for every refusal. A database created while the Host runs is served at once — a
kernel thread and a clock loop join the running listener — and is **born owned**: the
Host, as the trusted host, grants the role `owner` (every scope) to the creating
session's subject before the database is registered, as `init` does for its first
database. A database the Host serves is not dropped under a session: `DROP` closes the
Host's own kernel first (the Host is the writer, and steps aside) and refuses `IN_USE`
while a connected session holds the database. A database the *embedded tool* registers
under a serving Host is not served until a restart — the registry reload trigger is
BACKLOG ED-52's remainder.

**The Host's three roots (SPEC-02 §12.49, DEC-49; `docs/INSTALLATION.md`).** A Host is
not one directory: its **configuration** (`config.toml` — a profile as a file, naming its
data directory, `policies.toml`, `identity.toml`), its **data** (the registry above,
every `<key>/`, `secrets.toml` — the SCRAM verifiers, mode 0600 — and, for TCP, the
certificate and key under `tls/`) and its **runtime files** (the socket, the pid file)
live apart, by the FHS:

| | system layout | a user's layout | portable |
|---|---|---|---|
| configuration | `/etc/latticedb/` | `$XDG_CONFIG_HOME/latticedb/` | `<dir>/` |
| data | `/var/lib/latticedb/` | `$XDG_DATA_HOME/latticedb/` | `<dir>/` |
| runtime | `/run/latticedb/` | `$XDG_RUNTIME_DIR/latticedb/` | the user's runtime directory |

`latticedb init` writes all of it and the first database with the first subject's grant —
the system layout (not as root: an administrator makes the directories and the service
user runs it), `--user`, or `--dir <dir>` for a portable one. The configuration finds
the data (`host.data_dir`) and every command finds the configuration by the search order
(a flag, `LATTICEDB_CONFIG`, `/etc/latticedb/config.toml`, the user's `config.toml`); a
relative path in a configuration file is relative to the directory of that file. The
registry discipline above is kept by the same `CREATE DATABASE` code.
`config.toml` alone in a directory is no foreign content: it is the Host's own file, and
the first `CREATE DATABASE` completes the registry. The socket is never inside the data
directory and never directly in `/tmp`.
**One writer per
database:** the kernel holds an exclusive advisory lock on `<db_dir>/LOCK` from open to
close — two writers on one journal would interleave frames with duplicate LSNs, which
recovery must refuse rather than heal (SPEC-03 §8) — so a second open of the same
database fails instead. **A database belongs to the process that opened it**
(SPEC-03 §8, DEC-50): a forked child inherits neither the right to write nor a
way to the journal — the kernel refuses, from any other process, by a check of
the process identity it recorded at open — and the lock names the process that
last took it. A process that embeds LatticeDB does not fork while a database
is open; the product's own processes fork nothing while one is.

## 5. Data flow

### 5.1 Write path (the spine)

```
command (Δstruct | Δattr | εaction)
  → parse, authenticate (policy table)            [wire]
  → authorize: kernel scopes (R11)                [validate]
  → validate R1–R13 vs compiled masks             [validate]   ← node-local only
  → acquire subtree U-lock (conflict domain: target node + parent for Δstruct)
  → SEQUENCER: assign LSN, journal append (group commit, batched vector appends)
  → in-memory apply (arrays + staging buffers for parts/index deltas)
  → propagation worklist: guards fire, aggregations recompute, requirements
    re-evaluate (read-set dirty tracking), enabled-action index update,
    MIRROR copies, timer wheel arms/deadlines
  → fixpoint quiesce (guaranteed: monotone operators)
  → emit watches (same append point, epoch-ordered)
```

Validation happens **at the sequencing point** — replay then reproduces validity exactly
(per-node fact order preserved in the journal). Derived recomputation is order-insensitive
(confluence), so concurrent writers only affect throughput, never semantics.

An event carries its references as it is emitted (SPEC-02 §12.34, DEC-34): read there from
the unit's own records and the state at the emission point — the motion and its author, the
attribute, a structure event's type and parent, the rules a disabled action misses — never
looked up afterwards. Events are a projection of the committed unit (P16): nothing of
theirs is journaled, and replay emits the same ones.

The schema plane rides the same spine (SPEC-02 §12.33): a `SCHEMA_TXN` is a `Δstruct`
whose ops arrive as typed entries — validated whole, applied whole or not at all. A
`SCHEMA_PLAN` is the same validation with no sequencing: the catalog's plan and the
kernel's own checks (R6, R13) fold into one verdict an op, and nothing is journaled but
a denial. The schema-file DSL is the CLI's, compiled client-side (SQ-70).

### 5.2 Read path

Session → read epoch marker → lock-free access: structural arrays + columnar parts.
Cursors compose the kernel set (scan → filter (zone-map pushdown) → aggregate /
merge-join-on-key / latest-per-node / top-k) over fixed vectorized batches; fetch frames
carry Arrow IPC chunks. Subtree/blocker/schema reads traverse CSR in O(result).

Over the wire (T-406, SPEC-02 §12.32): the listener turns a read frame into a
`lattice_tx::read::Read` and runs it on the kernel thread as the session's subject (R11 by
the kernel, §12.18); the reply is one `DATA_ARROW` frame — a TLV header and Arrow IPC
streams built by `lattice_wire::arrow` from the kernel's shapes and `CellType` — or an
inline ACK (NODE_READ, BLOCKERS, HISTORY). A cursor fetch is pull-shaped: the connection
thread asks for one frame's worth at a time, each page bounded by the credit its window
holds, so nothing is buffered beyond the window (§6) and a CANCEL drops nothing; fetches
are served one at a time, in request order. The kernel owns the cursors' life (a session's
go with it; idle ones are swept). `SCHEMA_READ` is the catalog's tables, narrowed to the
subject's grants. `lattice_wire::value` is the one inline value codec (eleven type bytes),
for `ATTR_SET`, the column commands, NODE_READ and cursor filters alike.

### 5.3 Recovery path

MANIFEST (atomic pointer) → mmap snapshot + valid parts → journal replay from committed
offset: schema txns recompile the compiler at each schema epoch; facts validated/derived
identically to live traffic; worklist rerun → quiesce → open for service. Corrupt part
(CRC) → transparent rebuild from journal. Timer wheel re-arms deadlines from journal facts.

### 5.4 Timer path

The timer wheel is an **engine actor**: firing emits a scheduled action or deadline-miss
fact and enters the same write path (author = `system/timer`). Deadlines and lags are
journal facts; re-derivable at replay; wall-clock never enters predicates.

## 6. Storage design summary

- Per Database: `MANIFEST` (atomic swap: snapshot id + journal offset + generation),
  `snapshot.v<N>` (structural arrays + catalog, CRC32C per 64 KiB block, mmap-able),
  `journal.log` segments (length-prefixed CRC'd records: BeginTxn / AddVertex / DelVertex /
  AddEdge / DelEdge / SetAttr / AppendCells / Action / SchemaTxn / Commit), `parts/`
  (immutable columnar units keyed by (graph, attribute), cells sorted by (node_id, k)).
- Codecs per scalar type: delta, delta-of-delta (timestamps), Gorilla (floats), dict/RLE
  (enums/tags), bit-pack (bool), zstd at part level; codec overridable per attribute.
- Zone maps per run-block (min/max, graph id) — cursor filter pushdown.
- Merges: background size-tiered; deterministic sort-merge; concurrent with epoch readers;
  orphaned cell bytes (post-schema-drain) physically purged at merge.
- Full byte layouts → **Storage Format Spec**.

## 7. Schema compiler & guarded evolution

- Compile inputs: schema-graph entities (manifest §5 inventory).
- Outputs: `(type, state) → writable attribute-set mask`; `(type, transition) →
  requirement read-set mask + predicate handles + actor mask + effects plan`; enabled-action
  index (per node bitset); physical secondary indices from IndexDefs.
- **Schema transaction flow:** `plan_schema_txn(ops)` (dry-run: per-op accept/reject with
  live-reference paths and impact counts) → R13 reference-count validation → journal
  SchemaTxn → incremental recompile → `schema_epoch++`.
- Evolution rules (D-4.x): additive free with absence semantics; tightening binds future
  writes only; deprecate → drain → remove; logical deletion forever; migrations = resumable
  transaction scripts with epoch checkpoints.

## 8. Concurrency model

- **Writers:** N worker threads; U-lock per subtree (granularity: graph-coarse default,
  subtree-fine opt-in); conflict domain = target node (+ parent for Δstructure).
- **Sequencer:** single thread; assigns LSN; appends journal; preserves per-node fact
  order (dense `k` assignment depends on it).
- **Staging:** per-partition staging buffers → background assembler → parts; mergers
  concurrent with readers (immutable parts).
- **Readers:** lock-free epoch snapshots (mmap + atomic manifest swap; LMDB discipline).
- **Execution model:** one process, no edge↔kernel IPC. The Host binary owns the
  wire/admin listeners; async session tasks multiplex sockets, parse frames, and submit
  commands to the synchronous kernel through bounded queues at the sequencing point
  (session tasks: threads until SPEC-02 §12.24's trigger — a profile's session target or
  QUIC — then async, as a value of the host configuration).
  Kernel crates (core/engine/storage/tx) run on dedicated OS thread pools, expose
  blocking APIs only, and contain no async runtime. This topology is forced by the v1
  auth design (UDS SCM_CREDENTIALS and TLS-at-origin identify the client only when the
  DB process itself terminates the connection) and by the layering law (P12: gateways
  are protocol clients; there is no second path into the core). Pool sizes and budgets
  are SPEC-02 §10 config parameters, sized by profiles/autodetect.
- **A database joins a running listener, and leaves it (SPEC-02 §12.56):** the served
  databases are one shared map behind the listener's live part (`Live`). A create hands
  it an open kernel — a thread and a bounded queue of its own start; a drop asks the
  kernel thread to *retire* its database: refused while a connected session holds it,
  otherwise the thread closes the kernel itself (the writer lock goes with it) and
  reports; at a stop every thread reports exactly once, so the accounting is the threads'.
  The check for sessions and the end are one step on the kernel thread. A connection that
  picked a database just before it left is refused by name (`NOT_FOUND`).
- **The Host clock waits:** a tick on a database that is away — being dropped, or its
  thread gone — is `Away`, not a fault: the loop lives on until the Host stops it, so a
  refused drop finds it running.
- **Correctness:** validation node-local (sequencing-time) + confluent derivations ⇒
  any interleave converges to the journal's own replay. Property-tested: (a) replay
  identity, (b) permutation-convergence of derivations.

## 9. Security model

- Subjects {user | agent | service} × scope sets {read-subtree, write-structure,
  write-attribute, invoke-action, administer}; grants bound to Database/Graph/subtree
  (journaled, audited).
- Host-level policy table: `(listener, database, subject-pattern, source, tls-state) →
  (method, scope bound)`; first match; hot-reloadable config.
- Phase v1: SCRAM-SHA-256 · client-cert (CN→subject map) · UDS peer-cred map · TLS
  require/verify-ca/verify-full · admin listener with dedicated subjects + mTLS.
  Phases v1.x (OIDC/LDAP gateway federation, short-lived pooler tokens) and v2 (SPIFFE,
  IAM) per `research/identity-auth-survey.md`.
- Authn failures → security log; in-DB allow/deny → journal. TLS terminates at the DB
  process; handshake tolerates PROXY v2.
- **TLS at origin (T-402, SPEC-02 §12.25, §12.31):** rustls over the `ring` provider —
  no system OpenSSL, no runtime: TLS runs on the listener's blocking sockets under
  §12.24's threads. `STARTTLS` follows PARAMS on a TCP listener that carries
  `auth.tls_cert_file`/`auth.tls_key_file` and granted the capability; a client
  certificate, when `auth.tls_ca_file` is set, is verified and optional — `client_cert`
  is a policy method, its identity read from the certificate's CN then SAN URIs. The
  listener reads one socket read's worth at a time, polls only when the connection
  holds nothing, and pumps every write; the handshake has the keepalive budget; a
  session ends with `close_notify`. `network.proxy_protocol` makes the PROXY v2 header
  the TCP connection's first bytes (the address it names is the source); without it the
  listener peeks the first bytes and closes on the signature.

## 10. Deployment topologies

**The lifecycle (SPEC-02 §12.49, DEC-49; `docs/INSTALLATION.md`).** *Install* puts the
commands where a shell finds them (`/usr/bin/` for a system package, `~/.local/bin/` for
a user) and the architecture-independent resources under `/usr/share/latticedb/`
(the profiles as files, the examples, the documentation; pristine defaults under
`/usr/share/factory/etc/latticedb/`). *Configure* is `latticedb init`: it writes the
configuration (a profile as a file) beside the policy table and the identity map, names
the data directory in it, and makes the first database and its owner. *Run* is
`latticedb serve`: it finds the configuration by the search order, the data through it,
puts the socket and the pid file in the runtime directory, and runs as the service user
that owns the data — never as root. Three ways to install, one set of binaries: the
system layout (`/etc/latticedb`, `/var/lib/latticedb`, `/run/latticedb`), a user's (the
XDG directories), and a portable one (configuration beside the data, for development and
tests). A container keeps the layout: the data at `/var/lib/latticedb` on a volume, the
configuration in `/etc/latticedb`, running as `latticedb`.

1. **Embedded/library** — in-process, no network surface; host app = trusted subject.
2. **Single host** — binary + UDS for local agents; TCP optional.
3. **Cluster (canonical)** — app pods → UDS → first-party pooler sidecar → mTLS →
   L4 LB (NLB / Gateway API TLSRoute) → Host. Gateways (MCP/REST) as separate pods.
4. **Process-per-tenant** — hard isolation variant for strict tenancy; same binaries.

## 11. Failure model & determinism strategy

- Crash → journal replay (bit-identical by construction; property-tested).
- Corruption → CRC blocks → transparent rebuild; MANIFEST swap is the only atomic rename.
- **Determinism oracle:** the fuzz suite replays randomized transaction logs and asserts
  byte-identical state across runs and across process restarts (TigerBeetle VOPR ethos);
  seeded from M2, expanded in M5. Algebra property tests: confluence, monotonicity,
  absorbing terminals, absence semantics.

## 12. Observability

- Admin gRPC (SPEC-02 §11, §12.41): health, metrics (Prometheus exposition — `Metrics.Scrape`
  and a plain `GET /metrics`), `plan_schema_txn` dry-run, compaction controls, audit journal
  streaming/export (phase v1.x), slow-cursor traces. Its listener is `network.listen_admin`:
  TLS at origin with a client certificate mandatory, HTTP/2 only, on `resources.admin_threads`
  tokio workers confined to `lattice-admin` (§3); a rule on listener `admin` admits a subject,
  and every call crosses the kernel thread's bounded queue like a wire request.
- The backup and the audit export as files are DEC-42's (SPEC-02 §12.42; T-407),
  and the CLI's — the operator's v1 surface: `database export` / `database import`
  (the export is one checkpoint and then the live file set; a restore registers
  only what opened under SPEC-03 §8), and `audit export` / `audit verify` (the
  `security` channel's events of a JSON log as JSON Lines, count and digest
  verified on the way back). The streaming above stays v1.x.
- Watch bus doubles as the audit feed: every state motion, action, and authorization
  decision is an epoch-ordered event.

### 12.1 Logging (DEC 2026-11-28 — the practice of PostgreSQL 16+, CockroachDB, ClickHouse)

**Structured events, not free text.** Every log line is one event with a stable dotted
`event` name and named fields (`event`, `message`, plus context such as `database_id`,
`lsn`, `generation`, `session_id`, `request_id`). JSON lines are the default format
(`jsonlog` in PostgreSQL 16, CockroachDB's structured logs); a text format exists for
development. Consumers filter on `event`, never on message text.

**Channels** — tracing targets, each with its own level and a stable prefix:

| Channel (`latticedb::…`) | Carries | Examples |
|---|---|---|
| `kernel` | database lifecycle | `kernel.created`, `kernel.opened` (generation, last LSN, txns replayed, index rebuilds), `kernel.checkpoint` (reason: `explicit` \| `journal_bytes` — SPEC-03 §9.13), `kernel.checkpoint_failed` (reason, bytes, error — the command that triggered it stays committed), `kernel.poisoned`, `kernel.index_rebuilt` (reason, views, entries — SGT-12.2) |
| `storage` | durability events | `storage.torn_tail_dropped`, later `storage.part_rebuilt`, `storage.manifest_swapped` |
| `session` | session lifecycle (T-319) | `session.opened`, `session.closed`, `session.expired` |
| `security` | **audit channel** | `security.auth_failed`, `security.auth_succeeded`, `security.cooldown_active`, `security.cancel_foreign_secret`, `security.subject_created`, `security.subject_password_changed`, `security.subject_dropped` (SPEC-02 §12.15) |
| `slow` | above `observability.slow_cursor_trace_ms` | `slow.cursor_fetch` |
| `admin` | control-plane actions (T-401) | `admin.reload_config`, `admin.compact` |
| `host` | the Host process and its listener (T-319, T-515) | `host.config` (which configuration, which data), `host.operator_refused` (an operator verb the kernel's gate refused), `host.database_refused` (the Host's own refusal of a lifecycle verb, past that gate), `host.database_created`, `host.database_dropped` (over the wire, under the subject that asked), `host.database_unserved` (a registered database the Host does not serve — restart it), `host.accept_failed`, `host.acceptor_not_woken`, `host.admin_without_rule` |
| `clock` | the Host clock (SPEC-03 §9.12) | `clock.deadlines_fired`, `clock.re_anchored` (an operator's `ADVANCE_TIME` was ahead — ED-91), `clock.waiting` (the database is away), `clock.stopped` |

**Laws.**
- The `security` channel has a level floor of `info`: a lower global level never silences
  it (an audit channel that can be turned off is not one — the pgAudit / AUDIT-channel rule).
- **No secret ever reaches a log line**: passwords, SCRAM proofs, verifiers and nonces,
  session secrets, resume tokens. Events carry the subject name, the source address, the
  method and the outcome — nothing that could authenticate anyone.
- Log timestamps are wall-clock (RFC 3339, UTC). Wall-clock never enters the database
  (P8): logs are host output, like stdout.
- Logging is side-effect-free for storage: no stored byte depends on whether a log line
  was emitted (determinism oracle unaffected). `lattice-core` stays dependency-free and
  logs nothing; kernel crates emit events through `tracing`, the Host owns the one
  subscriber.

**Configuration.** `observability.log_level` (existing, hot-reloadable) is the global
level; the Host applies it to every channel except the `security` floor. Destination and
format (`stderr` — the default, twelve-factor — or a file with hourly / daily rotation)
are Host parameters registered in the config with the CLI task (T-316). Retention of
rotated files, size-based rotation, and OpenTelemetry export are post-v1 (ED-31).

## 13. Milestone mapping

| Milestone | Components | Exit criteria |
|---|---|---|
| M1 | `core`, `storage`, `schema` (compiler skeleton), config subsystem (profiles + autodetect skeleton), `latticedb` bin skeleton, CLI | CLI smoke: build graph, write cells, restart, verify replay; config strict-validation test green |
| M2 | `engine` (algebra, FSMs, timers, worklist), `validate` (R1–R13), dry-run API | determinism fuzz green; algebra property tests green |
| M3 | kernel assembly (`tx` write path over the durable journal, `latticedb` library-mode API, kernel read path, secondary indices), full CLI (library mode), kernel semantics completion, `wire` (UDS+TCP full), concurrent writers + sequencer | full CLI drives every command class on a real database with restart/replay identity; every kernel-level SGT ID tested through the assembled kernel; pipelined sessions; subtree-locked parallel writes; every integration-level WPT green over live connections |
| M4 | the client/server product (re-cut 2026-12-08): `lattice-client` (the wire's client half), the full CLI as a client and embedded, an interactive session, a Host that starts from generated files, the server as an image; with it `admin`, TLS-at-origin, PROXY v2, pooler, Arrow payloads | a user with the shipped files only starts the server and connects the tool to it (T-517, T-518); WPT-1.1 in its full form — one client at three reach distances (T-514); the tool's acceptance passes in both modes with identical output (T-516); the launch-and-connect kit checked from the kit alone (T-523) |
| M5 | hardening: compaction under load, audit export, fuzz expansion, index-module seam | load + fuzz gates; seam documented for ANN/BM25 (post-beta) |
| M7 (after the second audit) | SDKs — Java/Kotlin first, then Rust, Python, Node.js, C++ and others — and the gateways built on the first (MCP, REST/WS, SPA) | each SDK mirrors the tool's acceptance from its platform; none starts before V1 is complete and the second external audit has passed |
| M6 (planned) | sharding and replication: replica sets per shard group, segment chains, graph/domain/horizontal/vertical/subtree sharding — `docs/SHARDING.md` | opens only when scale targets (BACKLOG SQ-43) demand it |

Sharding (M6, planned) has its own design outline in `docs/SHARDING.md` — phases,
the rules that keep a shard deterministic, and the readiness seams for M1–M5.

Re-cut 2026-11-28 (MANIFEST §10, "Sequence re-cut"): kernel assembly, the kernel read
path and the full CLI were added to M3; the Kotlin SDK and the MCP gateway moved to M4.
The core is proven through library mode before any external surface is wired to it.
