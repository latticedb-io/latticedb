# Changelog

All notable changes to LatticeDB are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning 2.0.0](https://semver.org/) with the stages defined in
[`docs/VERSIONING.md`](docs/VERSIONING.md). Each line cites its task (`TASKS.md`)
and, where a contract decision is involved, its DEC.

## [Unreleased]

### Added

- **Second external audit kit — launch and connect (T-523, T-512).** Removed
  internal spec/decision citations from `latticedb-cli --help` and interactive
  `.help` (pinned by `cli/tests/connect.rs`). Updated
  `tools/test-evidence/audit-kit.py` and `tools/test-evidence/kit/` to bundle
  both release binaries (`latticedb` and `latticedb-cli`), the client/server
  Docker image and Compose stack, a full launch-and-connect guide and
  `quickstart.sh` transcript, and 14 client-facing release test sets (97 tests,
  859 paired launches), with automatic internal-vocabulary scanning and
  `--verify-docker` verification from the kit alone. Assembled and verified
  `006-2026-12-12-second-audit-kit` (1,925 files verified by `SHA256SUMS`, 8/8
  live Docker Compose stages green).

- **Release-binary test evidence and full client/server + four-profile
  acceptance (T-522; BACKLOG ED-80).** `tools/test-evidence/run.py` now
  supports `--release` (running every test set and CI gate against the release
  binaries and recording the build profile in the report), classifies all 17
  e2e test sets, and accurately checks client-mode, `warn`-profile, and
  multi-command session pairs. Added `cli/tests/client_server_e2e.rs`
  exercising all four shipped profiles (`dev`, `laptop`, `server`, `analytics`),
  `--config`, real `latticedb init --tcp` + `latticedb serve` + `latticedb-cli
  --connect` over UDS SCRAM and TCP+STARTTLS (`verify_full`), live `shell`
  watch across two CLI processes, `audit export`/`verify` on the server
  binary's own flushed JSON log file, and `user` + backup/restore under
  `--config`. Produced release evidence report
  `004-2026-12-11-release-full-3eaf1a2` (929/929 tests, 879 pairs, 0 unpaired).

- **Server Docker image and client/server Compose stack (T-518; ARCHITECTURE
  §2; DEC-49; `docs/INSTALLATION.md` §5.5).** Replaced the embedded-only
  `latticedb-cli` image in `tools/test-evidence/kit/docker/` with a full
  `latticedb` server + CLI image (`debian:trixie-slim`, non-root service user
  `latticedb`, FHS layout `/etc/latticedb`, `/var/lib/latticedb`,
  `/run/latticedb`, socket+pid `HEALTHCHECK`). The entrypoint initializes empty
  volumes via `latticedb init --system` using `LATTICEDB_INIT_PASSWORD` or
  `LATTICEDB_INIT_PASSWORD_FILE` (refusing exit 2 if unset — no default
  password), validates the configuration, clears the bootstrap password from
  the environment, and `exec`s `latticedb serve` as PID 1. `docker-compose.yml`
  runs the `latticedb` server on persistent volumes beside a separate `client`
  container connecting over TCP + STARTTLS (`tls=require`, with `hostname:
  latticedb` in the generated certificate SAN for `tls=verify_full`). Added
  end-to-end Docker verification (`tools/test-evidence/verify-docker.sh`) and
  static manifest/shell validation in `crates/latticedb/tests/ci_workflow.rs`.

- **Interactive shell (`latticedb-cli shell`, T-519; SPEC-02 §5, §6, §9;
  BACKLOG ED-77, ED-97).** `latticedb-cli [GLOBAL] shell` holds one session
  open over `--connect` / `LATTICEDB_URL` or an embedded `--dir` / `--db`
  directory. Supports dot-commands (`.help`, `.format [text|json]`, `.watches`,
  `.quit` / `.exit`), live watches (`watch sub`, `watch unsub`, `watch list`)
  that print server-pushed `EVENT`s asynchronously while idle (and emit
  post-command events in embedded mode), multi-line explicit transactions with
  DEC-53 error recovery without closing the shell, page-by-page cursor fetching
  (`cursor open|fetch|close`), live `WATCH_PAUSED` credit auto-renewal, and
  idle keepalive `PING`/`PONG` handling across UDS, TCP, and TCP+TLS. No
  external line-editing dependency was added (canonical tty editing with prompts
  on stderr only when interactive). Also fixes **ED-97** in `lattice-client`:
  `Session::poll` now uses `read_frame_if_ready` so a short poll slice can
  never drop a partially received frame and desynchronize the stream.

- **Streaming piped scripts (`script -`, T-520; SPEC-02 §12.16; BACKLOG ED-77).**
  `latticedb-cli … script -` now reads and executes standard input line-by-line
  as lines arrive and flushes each command's output to stdout before reading
  the next line, in both embedded and network client modes. Transactions span
  lines, a failing or malformed line stops immediately without waiting for
  stdin EOF while preserving commits made before it (and rolling back any open
  explicit transaction), and `schema plan -` / `schema apply -` inside
  `script -` is refused cleanly (exit 2). `script <file>` keeps whole-file
  tokenization before execution so a malformed file never half-applies.

- **`latticedb-cli` as a network client (T-516; SPEC-02 §12.16, §12.22,
  §12.43, §12.54–§12.56; DEC-43, DEC-44, DEC-45, DEC-54).** `--connect` (or
  `LATTICEDB_URL`) now opens a live wire session through `lattice-client`
  over UDS (peer credentials or SCRAM), the layout socket (DEC-49 D8), or
  TCP + STARTTLS (SCRAM-SHA-256-PLUS or client certificate), resolving SCRAM
  passwords from `--password-file`, `LATTICEDB_PASSWORD_FILE`,
  `LATTICEDB_PASSWORD`, or a single tty prompt. Every data, schema (`plan`,
  `apply`, `bundle`, `dump`), read (`snapshot`, `read-node`, `cursor`,
  `blockers`, `history`), `watch`, operator (`status`, `checkpoint`,
  `reindex`, `advance-time`), transaction (`script` with `txn`), and
  database lifecycle (`database list|status|create|drop`, with `served: "at
  once"` on wire create) verb runs through one `Backend` with identical text
  and JSON output; embedded-only flags and file-only verbs (`verify`,
  `user *`, `audit *`, `database export|import|rebuild-from-snapshot`) are
  refused by name with exit 2. `lattice-wire::arrow` gains `decode_cell` and
  `decode_catalog` (all 14 `SCHEMA_READ` tables and 4 deprecation sets);
  `lattice-client` gains typed `schema_plan`, `schema_read`, `blockers`,
  `history`, `cursor_open`/`shared_cursor_open`/`cursor_fetch` (multi-frame
  stitching)/`cursor_close`, `watch_sub`/`watch_unsub`, `Snapshot::decode`,
  and `Request::Action { payload }`; `serve.rs` now decodes `ACTION` tag
  `0x0052` (`PAYLOAD`).

- **The wire's protocol is 1.1 — the operator block (T-515, DEC-44 and
  DEC-45, SPEC-02 §12.54–§12.55).** Eight frame types are assigned and
  pinned by the registry golden: `STATUS`, `CHECKPOINT`, `ADVANCE_TIME`,
  `REINDEX` and the database lifecycle (`DATABASE_LIST`, `DATABASE_STATUS`,
  `DATABASE_CREATE`, `DATABASE_DROP`), with their tags and the replies'
  additive fields. A 1.1 host takes a 1.0 client's HELLO as before; a 1.0
  host refuses a 1.1 client `VERSION_MISMATCH`. Every frame of the block
  answers since 2026-12-11, when T-515's last step landed.

- **An operator may advance journal time over the wire (T-515, DEC-44 —
  SPEC-02 §12.54).** `ADVANCE_TIME` from a session that holds `administer`
  at its database — in the ceiling AND by a grant — moves journal time to
  the word's µs: every deadline on the way fires in the word's own unit and
  the ACK lists them. Before, the kernel refused every grant-checked
  subject's `ADVANCE_TIME` ("journal time is the Host's to move"). A session
  without `administer` is refused `FORBIDDEN`, naming the scope, and the
  refusal is journaled as a denied read's is. At or before now is
  `NOT_MONOTONE`; inside an explicit txn it is refused and ends it (DEC-53).

- **The operator verbs answer over the wire, and `lattice-client` asks
  them (T-515, DEC-44 and DEC-45).** `STATUS` — any session's: the
  database's standing and the session's own open cursors and explicit
  txn (none, open, or ended by a failure and not yet ended by name).
  `CHECKPOINT` and `REINDEX` — `administer`: their reports. PARAMS says
  the product's version the host runs (`server_version`). The ACKs of
  `ROW_APPEND` and `ACTION` carry what the embedded tool prints — the
  first key and how many rows; where the node came from, what an effect
  spawned, which siblings it cancelled and why. In `lattice-client`:
  `Operator`, `Request::AdvanceTime`, the `Ack`'s new fields,
  `Session::status`, `checkpoint`, `reindex`, `advance_time`, and the
  minor's guard (`ClientError::Minor`): no operator frame leaves for a
  host whose PARAMS say an older minor.

- **The database lifecycle goes over the wire (T-515, DEC-54 — SPEC-02
  §12.56; R1; ED-52's live-registry half).** A session that holds
  `administer` at its database reads the Host's registry and changes it:
  `DATABASE_LIST` (every database in key order, served or not — its key,
  id, path relative to the Host directory and whether it is present) and
  `DATABASE_STATUS` (the same, and what the last checkpoint's MANIFEST
  says of it); `DATABASE_CREATE`, which makes a database **born owned** —
  a role `owner` holding every scope, granted to the creating session's
  subject, as `init` grants its first database — and serves it at once,
  under a clock loop of its own; `DATABASE_DROP`, which closes what the
  Host serves and removes it by the embedded `database drop`'s own rules.
  **Not under a session:** a database with a session open on it is refused
  with the new code `IN_USE` (`0x031C`), naming how many — so a session
  cannot drop the database it is connected to. Every refusal keeps the
  embedded refusal's own words and has its code (`INVALID_KEY`,
  `NOT_FOUND` with the known databases in the hint, `ALREADY_EXISTS`,
  `IN_USE`, `INTERNAL`). A listener started without a registry — `serve`
  in a process that carries none — refuses the four `INTERNAL` by name,
  after the session's database has authorized them. In `lattice-client`:
  `Session::database_list`, `database_status`, `database_create`,
  `database_drop`.

- **The read plane carries what the tool prints (T-515, DEC-45 (3)–(6) —
  SPEC-02 §12.55).** A snapshot's `DATA_ARROW` frame carries five streams
  from protocol 1.1 — nodes (each with its row `epoch`), edges (each with
  the registry's `kind_id`), scalars, then the long `cell_lsns` (the LSN
  that wrote each scalar cell) and `vector_spans` (every vector a node
  holds cells of, with how many and on which keys). A column cursor's page
  carries `lsn` after the attribute's column; a key-aligned page carries
  `<attr>.lsn` after each selected attribute, null where the attribute is
  absent. NODE_READ carries the node's `epoch`. `lattice-client` reads all
  of it typed. This is the minor version DEC-13 left room for ("LSN is not
  a wire column in v1 …; a minor version may add it"); a reader that
  insists on three streams is a reader of 1.0.

- **T-514: the client library, `lattice-client` — the client half of the wire.**
  `lattice_client::open` takes a connection string, credentials (the socket's
  peer, a password by SCRAM-SHA-256, or a certificate) and an options value,
  and returns a session: connect over a Unix socket or TCP, STARTTLS under
  `verify_full`, `verify_ca` or `require`, AUTH, READY. A session sends typed
  requests — every write class of §7: `CREATE_NODE` with its first cells,
  `DELETE_NODE`, `LINK` with a GUARD's parameters, `UNLINK`, `ATTR_SET`,
  `ROW_APPEND`, `CELLS_APPEND`, `ACTION`, `GRANT`, `REVOKE`, `SCHEMA_TXN`,
  and a transaction's three frames — and reads an ACK by its fields; it asks
  the typed reads `SNAPSHOT` (its three Arrow batches and the epoch) and
  `NODE_READ` (the scalars and a preview of every vector). It renews its
  credit, answers the server's keepalive, keeps events and notices, pings,
  says BYE, and cancels a request — from a connection of its own, or on the
  session's own connection. SCRAM checks the server's proof. A session resumes by
  its token. `verify_full`, `verify_ca` and `require` each verify what DEC-43
  says. While nothing is asked, `poll` answers the host's keepalive. Every
  error is a value; no timeout, port or default is invented. WPT-1.1 in its
  full form: the same workload through library calls, a Unix socket and TCP
  with TLS leaves the same journal — every command class in it, twenty-two
  units — and reads the same node and the same snapshot back, the wire's two
  legs driven by this crate — and so is the shipped server binary:
  `latticedb init`, `latticedb serve`, and this crate over its sockets.
  A caller that sits beside a session reads a refusal as the frame it came
  as (`reply_frame`), asks whether a reply is waiting (`reply_waiting`),
  reaches the session's wire (`transport`) and sets the credit by hand
  (`set_credit`); a SCRAM exchange names the method it runs under. The test
  harness speaks on the crate: its handshake, SCRAM, RESUME and STARTTLS,
  and every session's requests, replies and credit.

- **T-514, step 0: a database belongs to the process that opened it —
  DEC-50 (SPEC-03 §8).** The kernel records the identity of the process that
  opened it (its pid and start time) and refuses, with a typed error naming
  both processes, to read or to write from any other — a forked child
  inherits neither the right to write nor a way to the journal. After the
  lock is taken the kernel writes its pid into `LOCK`; a refused open says
  which process last took it.

- **T-513: the connection string — DEC-43 (SPEC-02 §12.43).** One string
  names a database: `latticedb://[user@][host][:port][/database][?key=value…]`
  or `key=value` words; a Unix socket is `host=<path>`; no port has a default;
  no host named means the layout's socket; `tls` is `disable`, `require`,
  `verify_ca` or `verify_full` — no `prefer`; a TCP host has no default `tls`
  (a string that says none is refused by name); every malformed string is
  refused by name.
  The crate `lattice-client` opens with it (`lattice_client::connect`). The
  tool reads `--connect "<string>"`, else `LATTICEDB_URL`, before any command
  and **refuses a password in the string**, naming where it goes instead; the
  client mode itself is T-516's (a well-formed string is answered with what it
  names).
- **T-317: the attribute and evolution rules, enforced in the kernel.**
  R13 against live data: an enum value a live cell holds, a record field a live
  cell holds, a state a live node occupies cannot be removed (`R13_IN_USE`).
- **Deprecation stops new use** and touches nothing existing — for enum values,
  node types, states and attributes (SPEC-01 §16; reading recorded in
  `docs/MODEL.md` §6).
- **DEC-07 / DEC-08 ops**: `attr deprecate`, `attr remove`, `node-type alter
  --add-set/--remove-set` (SPEC-01 §19); a set can be attached to a live type
  and its existing nodes take writes to the new attributes at once. Op-log tags
  29–31; a catalog blob from an earlier alpha still decodes.
- **DEC-06 in the kernel** (SPEC-01 §19): `required` gates leaving the initial
  state (`REQUIREMENTS_UNMET`); `default` is returned for an absent cell and
  never stored; a payload must conform to `payload_type`; `write_scope` must
  name a kernel scope (its enforcement is T-318).
- **ED-19**: only the last state of a model is removable. **ED-17**: a spawn
  lands under its declared parent type — refused at compile when no type of the
  model can host it, `CONTAINMENT` at the sequencing point when the acting node
  cannot.
- **T-317: journal time (SPEC-03 §9.12).** `ADVANCE_TIME {to_us}` is the
  fourteenth record kind; `Command::AdvanceTime` → `Kernel::advance_time` /
  `Kernel::logical_us`. Monotone (`NOT_MONOTONE` otherwise, nothing appended);
  one unit holds the time record and every deadline it fired as timer-authored
  `ACTION` records; a dropped deadline (node moved, requirements unmet) writes
  nothing. It never joins an explicit txn. Open rebuilds `logical_us` and every
  restored cell's `written_us` from the journal's `ADVANCE_TIME` records, so
  `epoch_gte`, lag gates and deadlines read the same time after a restart —
  with or without a checkpoint.
- **The Host clock**: `latticedb::clock::JournalClock` — one tick per
  `engine.timer_wheel_tick_ms`, continuing from the restored time (the loop
  itself is T-319's `serve`).
- `latticedb-cli advance-time <to_us>` (ops verb).
- **T-325: a GUARD edge carries `{sigma, tau, lag_ms?, predicate?}`** (SPEC-01 §19
  DEC-13). `predicate` is a NamedRule evaluated on the SOURCE; `lag_ms` counts from the
  moment the condition holds and starts over if it stops holding; τ's own lag gates too.
  `blockers` names the rule that does not hold and the edge's lag with what remains.
  `latticedb-cli link … --guard <sigma>,<tau>[,lag=<ms>][,predicate=<rule>]`.
- **T-324: effects on engine-fired transitions (SPEC-01 §19 DEC-11).** A transition
  fired by a deadline or by a guard now spawns and cancels siblings like an invoked
  one. A deadline's spawn is journaled after its `ACTION`; a guard's spawn is derived
  state that replay recreates with the same node id.
- The compiler refuses `select_branch` where no invoker can supply the branch: on an
  engine-only transition, and on an `on_deadline` target.
- `link --kind guard` refuses a τ whose spawn the target's type can never host
  (`CONTAINMENT`, at the link); a deadline whose spawn its node cannot host refuses
  the `advance-time` unit instead of poisoning the database.
- **T-318: authorization** (SPEC-01 §14, §19 DEC-16–18; SPEC-02 §12.18). Grants over
  the containment tree — `database`, `graph:<key>`, `node:<id>`, a grant covering
  everything below its target. A wire session is checked on every write before it is
  planned (`FORBIDDEN`, the hint naming the subject, the scope and the node), reads
  are refused by name or filtered, and every decision is journaled as an `AUTHZ`
  record. The library-mode CLI is the trusted subject and is never checked.
  `grant`/`revoke --target database`.
- **T-318 (part): `children_state` is live** (SPEC-01 §13). A rule over a node's
  children is re-read when a child moves, is created or is deleted: a guard blocked by
  it fires when the last child succeeds, and a watch sees the parent's `enabled`
  flips exactly when they happen — after a reopen too.
- **Composition stays inside a graph** (SPEC-01 §15, SGT-15.2): creating a child under
  a parent of another graph is refused `CONTAINMENT`. Before, it was accepted and
  journaled in one graph while held in another.
- **T-321: the cursor kernels** (SPEC-02 §12.14). A column cursor takes a `kernel` —
  `latest_per_node`, `top_k {k, direction}` (the last / first `k` cells of each node),
  `aggregate {sum | avg | min | max | count | first | latest}` — and folds each node's
  cells instead of listing them, one node at a time whatever the vector's size.
  `latticedb-cli cursor --attr a --kernel latest | top:<k>:<greatest|least> | agg:<fn>`.
- **`latticedb release`** — the release check of `docs/VERSIONING.md` §9. The next
  version is derived from the changelog and the previous tag and anything else is
  refused: a `Cargo.toml` not at the derived version, a golden test changed with no
  `BREAKING` line, a stage going backwards, a stable cut without the 1.0.0 gates
  confirmed, a crate with a version of its own. `--cut` tags, `--verify-tag` is the
  CI form (job `release-tag`, on every `v…` tag).
- **T-323 scheduled**: the access-control research (grants on a graph, a subtree,
  a node), between T-317 and T-318.
- **Versioning**: `docs/VERSIONING.md`, this changelog, README badges;
  `latticedb-cli --version`; `status` reports the binary version;
  `docs/VERSIONING.md` §2a says what X, Y and Z mean and when each moves.

- **T-319, the listener's first slice (SPEC-02 §1–§6, §9; §12.19–12.21).**
  `latticedb::serve` listens on a UDS socket and, when asked, TCP, and hands
  the kernel to one thread: HELLO → PARAMS → AUTH → READY; `uds_peer` (the
  kernel's `SO_PEERCRED`) and `scram_sha_256` over AUTH frames; `trust` is
  library mode only. Sessions are capped per subject, reclaimed after the
  keepalive misses, and end cleanly — an open txn rolls back at BYE, at a
  drop and at shutdown. Writes run as the AUTH'd, grant-checked subject;
  replies wait for the client's credit and resume on WINDOW_UPDATE. Watches
  deliver other sessions' events in epoch order through per-subscriber queues
  bounded by credit; `min_epoch` redelivers from the kernel's cache; a
  subscriber that falls behind is told `RESUME_EXPIRED`, never truncated.
  Reads over the wire, ROW_APPEND and CELLS_APPEND are refused by name
  until their slices.
- **RESUME across connections (SPEC-02 §12.23, SQ-64).** A connection that ends
  without BYE leaves its session resumable by its token for the TTL — its
  watches, an open txn, its place under the cap. The reconnect offers the token
  between PARAMS and AUTH; after AUTH the session comes back under the same id
  with a fresh secret and a fresh single-use token, and the watches deliver
  exactly the units the connection did not send — whole units, in order. Any
  other offer gets the same `RESUME_EXPIRED` and a fresh session.
- **The wire registries pinned (SPEC-02 §12.22–§12.23, SQ-32, SQ-64).** Every
  frame type, tag, code, the inline value codec's type bytes, the event kinds
  and the capability bits are one registry each, checked against the spec by
  `lattice-wire` registry_golden. Tag numbers are scoped per frame type; no two
  families share a number outside the seven §12.19 already shares. Pools at
  `0x0100+` are reserved for the features the specs name. `credit_bytes` is
  required wherever credit is granted; `NO_OPEN_TXN = 0x031A` is a code.
- **Watches stall, they do not fall (SPEC-02 §12.21).** A subscriber whose
  credit window cannot hold the next unit whole keeps its place — nothing is
  dropped, units are never cut — and continues on renewal; it is told
  `RESUME_EXPIRED` (the watch named) only when the kernel's cache no longer
  holds that place (`Kernel::watch_cache_floor`).
- **Session tasks are threads until a trigger (SPEC-02 §12.24, SQ-65).** The
  data-plane listener runs one thread per connection; the model becomes a host
  configuration when an async one exists — the trigger is a profile's session
  target or QUIC. Amends §12.8, ARCHITECTURE §3/§8 and the MANIFEST.
  Tests: `latticedb` serve over real sockets; `lattice-wire` registry_golden.
- **The Host listener serves several databases** — one kernel thread each —
  and HELLO's key picks one (`serve_many`, `ServeHandle::shutdown_all`,
  `ServeHandle::advance_time` for the Host clock). **The kernel wakes an
  idle connection** the moment it pushes events for it (a wakeup pipe);
  delivery no longer waits for the client's next request or a keepalive
  tick. **New host parameters:** `network.listen_uds`, `network.listen_tcp`
  (empty = none), `network.session_target` (SPEC-02 §12.26), in every
  profile; the configured `listen_backlog` is applied to both listeners.
- **A cooldown ends** (ED-44): `auth.failure_cooldown_ms` is honored on the
  engine's monotonic clock and the source then starts over;
  `auth.failure_threshold` replaces a hardcoded 5. The identity map file has
  a form (SPEC-02 §12.29): `[uds]` by uid or `uid:pid`, `[certs]` by CN/SAN
  URI. New: `network.kernel_queue_bound`. The config inventory test now
  derives its count from the serialized tree.
- **A frame that paused inside itself past the keepalive interval desynced
  the stream** (ED-50): the read timed out mid-frame, the partial bytes were
  dropped and the rest was read as a new frame. A begun frame now has the
  keepalive budget — interval × misses — to complete and is never cut by a
  tick; past the budget the connection ends.
  Tests: `latticedb` serve, 33; `lattice-wire` registry_golden, 5.
- **`latticedb serve`** — the Host process (ARCHITECTURE §4, §8; SPEC-02 §10):
  every registered database on its own kernel thread, the listener over them,
  the policy table, the secrets file and the identity map loaded from the
  config's paths (relative to the Host directory), one clock loop per
  database advancing journal time on the timer wheel's tick (SPEC-03 §9.12),
  SIGINT or SIGTERM for a clean stop. A profile above the threads ceiling is
  refused at start (SPEC-02 §12.26). The clock's ticks now reach watches
  like any committed unit. WPT-5.6: a silent TCP client is reclaimed after
  the keepalive misses, its open txn rolled back.
  Tests: `latticedb` host_serve, 5 (two databases, a deadline fires under the
  served clock, the binary stopped by SIGTERM); 53 mutations killed in all.
- **T-320, the WPT pass over live sockets** (SPEC-02 §2–§10): WPT-2.3, 5.1,
  5.2, 6.2, 7.2–7.5, 9.1, 9.3, 10.3 and 10.6 run against the real listener —
  a thousand pipelined writes equal their serial replay to the byte; a txn
  whose middle command fails applies none of its commands even when pipelined
  (SPEC-02 §12.30: the failed txn stays ended until COMMIT or ROLLBACK);
  hints list every alternative and a retry built from the hint succeeds; the
  cascade guard, the journal's AUTHZ records, 500 concurrent mutations and
  five subscribers × a thousand events lossless and in order, a stalled
  consumer that slows no one, every tunable at its legal extreme with the
  same result, and the keepalive reloading live while the frame clamp waits
  for a restart (`ServeHandle::reload`).
- **A watch could lose one event at a page boundary**: a committed unit
  the kernel's 64-event page cut in two was advanced past on its first
  half, and its remaining events were skipped forever. Units are now read
  whole — the page grows until they are.
  Tests: `latticedb` wpt_sockets, 11; 59 mutations killed in all.
- **T-402, TLS at origin** (SPEC-02 §12.25, §12.31): the TCP listener
  carries TLS — rustls over `ring`, on the same blocking sockets, no
  runtime. `STARTTLS` follows PARAMS, granted by the new capability
  `STARTTLS(7)` (a client that asks and is not granted closes instead of
  authenticating in plaintext; UDS, a second STARTTLS and anything after
  AUTH are `CAPABILITY_MISMATCH`). Client certificates are verified when a
  CA is configured and are optional; `client_cert` reads the subject from
  the certificate's CN, then its SAN URIs, through the identity map.
  `scram_sha_256_plus` now takes only a client bound to the TLS channel
  (`p=tls-server-end-point`), and a rule's `tls_state` is the connection's
  minimum: a `require` rule no longer refuses a client that presents a
  certificate. A session ends with `close_notify`; the handshake has the
  keepalive budget. **New host parameters:** `auth.tls_cert_file`,
  `auth.tls_key_file`, `auth.tls_ca_file` (PEM, named together; a policy
  rule under `verify_ca`/`verify_full` without the CA keeps the Host from
  starting) — all restart-required, empty in every profile.
- **PROXY v2 live** (SPEC-02 §12.20): `network.proxy_protocol` makes the
  header the TCP connection's first bytes and the address it names the
  connection's source — for the policy table and the cooldown. Without it
  the signature is the footgun §3 names: the listener closes at once and
  logs `PROXY_V2_UNEXPECTED`.
  Tests: `latticedb` tls, 13 (WPT-3.3, 3.4, 1.1's TCP+mTLS leg, 4.1, 4.3
  over live TLS; STARTTLS's rules, channel binding, a certificate the CA
  did not sign, a silent handshake, a 48 KiB frame, RESUME inside TLS, the
  Host from its files); lib `tls`, 6 (the identity reader, cut at every
  byte); config_wpt10, 11; `lattice-wire` auth_wpt4, 12; 85 mutations
  killed in all.
- **T-401 (1/3): the kernel's metrics registry.** `Kernel::metrics()` returns
  the counters SPEC-02 §11 names: ops by command kind (attempted = committed
  + refused + rolled back, exactly), reads by kind, units committed and
  failed, the LSN span and its rate over the kernel's clock, journal bytes,
  the worklist's depth and propagation steps, lock contention; with a
  Prometheus text exposition. Tests: `lattice-tx` metrics, 5 (WPT-11.1's
  kernel half — a hundred writes counted against the journal's own frames
  and the clock's own span; the outcome partition; a discarded txn; reads
  and the exposition; contention); 11 mutations killed in all.
- **T-401 (2/3): the admin plane's listener** (SPEC-02 §11, DEC-41).
  `network.listen_admin` starts it — TLS at origin with a client certificate
  mandatory, HTTP/2 only, `resources.admin_threads` workers — admitting a
  subject only by a policy rule on listener `admin`. It serves gRPC `Health`
  (`Liveness`, `Readiness`, `Status`: the last LSN, the compaction state and
  the journal lag) and `Metrics.Scrape` (the Prometheus exposition, labeled by
  database), and a plain `GET /metrics` for a scraper. New registry code
  `WRONG_PLANE` (0x031B): each listener refuses the other's plane (WPT-1.2).
  Policy tables are stricter at load: a rule's `listener` must be `uds`,
  `tcp`, `admin` or `any`, and an `admin` rule names `database = "any"` and
  `client_cert` only. First tokio in the workspace, confined to
  `lattice-admin`; a workspace test now walks every kernel crate's
  dependencies and fails on an async runtime (replacing the text search).
  Tests: `latticedb` admin, 6 (WPT-11.1's Host half, WPT-1.2); host_serve, 1;
  `lattice-wire` auth_wpt4, 1, and the mandatory TLS config; config_wpt10
  (two keys); the dependency fence, 3; 18 mutations killed in all.
- **T-401 (3/3): `SchemaAdmin` and `Storage`.** `PlanSchemaTxn` is the
  wire's dry run over gRPC — the same engine, the same checks (the catalog's
  grant of `administer`, journaled refusal; WPT-11.2), answered per op;
  `ReloadPolicyTable` re-reads the policy table (new connections only; a bad
  table is refused and the last good one stays); `ListSubjects`;
  `Storage.TriggerCompaction` is the explicit checkpoint. The two control
  actions need `administer` in the admin rule's bound. Every call is logged
  on the `admin` channel, allowed and denied alike. Tests: `latticedb` admin,
  12 in all; 10 more mutations killed.
- **T-407: the backup and its restore** (SPEC-02 §12.28, §12.42 — DEC-42).
  `latticedb-cli database export <key> --to <dir>` takes one checkpoint and
  then the database's live file set — the MANIFEST, the snapshot and its
  sidecar, every listed part, every journal segment — beside `EXPORT`, their
  lengths and CRC32Cs. `database import <key> --from <dir>` verifies the
  export whole, copies it, opens it once under SPEC-03 §8, registers it only
  then — under the export's own database id — and replays it twice as
  `verify` does. An export never overwrites its destination, and refuses it
  before the checkpoint; a restore never replaces a database; a failed import
  leaves nothing behind. Library: `Kernel::export`, `Host::import_database`,
  `lattice_storage::backup`. Tests: `lattice-storage` backup_export, 9;
  `latticedb` host_import, 5; `latticedb-cli` export_import_cli, 3.
- **T-407: the audit export** (SPEC-02 §12.28, §12.42 — DEC-42;
  ARCHITECTURE §12.1). `latticedb-cli audit export --log <file>… --to <file>`
  writes the `security` channel's events of a JSON log as one JSON Lines
  file — a versioned header with the record count and a SHA-256 over the
  canonical record lines; `audit verify <file>` reads one back checking
  count, digest, form and bounds. An event with a field named as a secret is
  refused by event and field, at the export and at the verify alike; a log
  line that is not a JSON object refuses the export by file and line.
  Library: `latticedb::audit`. Tests: `latticedb` audit_export, 7;
  `latticedb-cli` audit_cli, 3. 86 mutations in all: 85 killed in a clean
  run, 1 retired as equivalent.
- **SFT-6.3, its export's half, at the integration level** (T-407,
  DEC-42 (5)): the segments the checkpoints sealed are in the export —
  present, and importable; the restore is opened under SPEC-03 §8 and
  verified. The retention half stays with T-503 (BACKLOG ED-16).
- **T-509: test evidence reports** (owner request 2026-12-08; AGENTS rules
  2, 3, 15; `docs/TEST-EVIDENCE.md`). `latticedb_tests::evidence` records
  every launch of a product binary as a pair — the test's record and the
  application's own log — when `LATTICEDB_EVIDENCE_DIR` is set, and is a
  plain passthrough otherwise; every test that launches `latticedb-cli`,
  `latticedb` or `lattice-pooler` goes through it. `tools/test-evidence/
  run.py` runs every test alone, keeps the CI gates' logs, matches each pair
  on its time window, its event sequence and its ids, scans the logs for
  secret shapes, and writes numbered, named report sets with their known
  gaps. First report: 737 tests, 321 pairs, 0 unpaired. Tests:
  `latticedb-tests` lib, 4; 14 mutations killed. The command
  `latticedb-evidence` (`run`, `list`, `show`, `pair`, `gaps`, `check`) reads a
  report from a shell — for an audit session.
- **T-509: the external audit kit** (`tools/test-evidence/audit-kit.py`): the
  command-line tool as a release binary, the same tool as a Docker image, a
  guide whose every example is run on the build, and the logs of the tests that
  drove the tool as a client does. Built for a black-box audit: its documents
  name nothing of the inside.
- **T-521: the first external audit's defects** (BACKLOG ED-73…ED-79;
  SPEC-02 §12.47 — DEC-47). **`latticedb config show <profile>`** prints one
  of the four profiles as the TOML of a `--config` file — every key, checked
  to read back as the same configuration: how a file of one's own starts.
  **An example ships**: `examples/audit-log.toml`, the `dev` profile with its
  log written as JSON to a file — the form `audit export` reads; the audit
  kit carries it and its guide has a section on it. **A snapshot says what a
  vector holds** (the audit's F1): `GraphView.vectors` carries each node's
  `count`, `first_k` and `last_k` per vector attribute; the tool prints a
  vector's row as `kind: "vector"` with the three fields, and in text
  `10 (the first cell of a vector of 4, k 0…3)` — a vector with no cell at
  `k = 0`, invisible before, is listed with its count. **`latticedb::logging::flush`**
  writes the log out before a process ends (below). **Said plainly**, in
  `--help`, `docs/CLI.md` and the audit kit's guide: the embedded mode trusts
  the operating-system user (`--subject` names an author and authenticates
  nobody; `user` and `grant` act on network sessions), and time travel reads
  back to the last checkpoint only. Tests: `latticedb-cli` audit_findings
  (15), `lattice-tx` kernel_read_path +1 and kernel_authz +1,
  `latticedb` config_wpt10 +3 and logging extended, `lattice-validate`
  rules_r1_r13 +1, `lattice-engine` algebra_sgt10 +1.
- **T-517: `latticedb init` — the generated Host** (SPEC-02 §12.46 — DEC-46).
  One command writes everything a Host needs to start into an absent or an
  empty directory, so `latticedb serve --host <dir>` needs no flag:
  `config.toml` (the profile as a file — `dev` unless `--profile` names one),
  the registry and the first database (`demo`, or `--database`), the role
  `owner` holding every scope and granted to the first subject (`admin`, or
  `--subject`) on that database, the policy table (SCRAM on the Unix socket;
  with `--tcp <ip:port>`, SCRAM under `tls = "require"`), an empty identity
  map, the secrets file with the first subject's verifier, and — asked for
  with `--tcp` — a self-signed certificate under `tls/` for development, said
  so in the output. The password is one line of stdin (`--password-stdin`) or
  typed twice on the tty, never an argument. Nothing is written before
  everything is checked (a directory that is not empty, a key outside the
  grammar, `tls` as a database key, an address without a port or one that
  names every interface, an empty password are refused by name); a failure
  after that removes what was written and nothing else. `--tcp` invents no
  port. The admin listener is never generated.
- **T-517 (reworked; SPEC-02 §12.49 — DEC-49, the owner's D1–D8): where
  LatticeDB lives.** A Host has three roots, never one directory: configuration
  (`config.toml`, `policies.toml`, `identity.toml`), data (the registry, the
  databases, `secrets.toml`, the TLS files) and runtime (the socket, the pid
  file). The system layout: `/etc/latticedb`, `/var/lib/latticedb`,
  `/run/latticedb`. A user's: the XDG directories. Portable: configuration
  beside the data, the socket in the user's runtime directory.
  `latticedb init` takes three forms — `--system` (the default), `--user`,
  `--dir <dir>` — and never runs as root; `--config-dir`, `--data-dir` and
  `--socket` move a root. `config.toml` names its data directory (`host.data_dir`,
  the sixty-fifth key), and `latticedb serve` and `latticedb-cli` find the
  configuration by a search order — `--config`, `LATTICEDB_CONFIG`,
  `/etc/latticedb/config.toml`, `~/.config/latticedb/config.toml` — the first
  found. One rule for relative paths: relative to the directory of the
  configuration file. `serve` writes a pid file beside the socket.

### Changed

- **Time is not a write — DEC-56 (SPEC-02 §12.58, SPEC-03 §9.12; BACKLOG
  SQ-82; T-529).** A quiet `ADVANCE_TIME` unit — carrying only
  `ADVANCE_TIME` (and optional `AUTHZ` allow) and popping zero timers from
  the wheel — no longer advances the conflict clock (`write_seq`), live and
  replay alike. Multi-round-trip explicit transactions over the wire now
  commit cleanly across the Host's clock ticks (including the `server`
  profile's 1 ms clock loop) without retrying `ORDER_CONFLICT`. Any tick
  that fires a deadline or elapses a timer (deadline, transition lag, or
  guard lag) still advances the conflict clock and conflicts open explicit
  transactions.

- **A decision is not a writer — DEC-55 (SPEC-02 §12.57, SPEC-03 §9.12a;
  BACKLOG SQ-83; T-528).** Authorization denials remain journaled as units
  of one `AUTHZ` record (P9, D6, WPT-7.5 and SGT-14.1 unchanged), keeping
  the LSN gap-free, while the conflict clock (`write_seq`, compared at
  `TXN_COMMIT`) now counts only units that change state — live execution and
  replay apply the same rule. A refused read, a refused operator verb
  (`authorize_admin`, `schema_plan_as`), or another session's refused read or
  command no longer causes an open explicit transaction's `COMMIT` to fail
  `ORDER_CONFLICT`. `REVOKE` still advances the conflict clock (SGT-14.3
  unchanged).

- **Embedded `database create` / `database import` report `served`, and the
  Host names registered-but-unserved databases on HELLO (T-527; BACKLOG
  ED-52).** The embedded tool's `database create` and `database import`
  records now carry `served: "when the Host next starts"` in text and JSON.
  When a client connects (`HELLO`) to a database that is registered in the
  Host's registry but not served by the running Host, the Host answers
  `NOT_FOUND` naming it (`registered, not served; restart the Host to serve
  it`, or `its directory is missing` when absent) instead of `"unknown
  database"`, and logs `host.database_unserved` (`present: true|false`).

- **A failed command inside an explicit txn keeps it ended — at every reach
  distance (DEC-53, SPEC-02 §12.30 revised and §12.53; BACKLOG SQ-81;
  T-526). Breaking for an alpha library caller.** Through library calls the
  session's next command used to run as auto-commit after a command failed
  inside its explicit txn; over the wire it was already refused until the
  client's rollback or commit. The rule is the kernel's now: any refusal
  while the session's txn is open ends it, and the session's commands, a
  `begin_txn` and a `commit_txn` are refused `NO_OPEN_TXN` until its
  `rollback_txn` (acknowledged) or `commit_txn` (refused: nothing was
  committed). Another session is untouched. A command that never joins a
  txn (`SCHEMA_TXN`, `ADVANCE_TIME`) asked inside one ends it too, where it
  used to leave it open. The tool is unaffected: a failing line stops a
  script, and each invocation is its own process.

- **Channel binding is negotiated by the offer — DEC-52 (SPEC-02 §4;
  BACKLOG SQ-80).** A client under TLS offers `scram_sha_256_plus` unless the
  caller disabled binding. A host that will not run an exchange because of
  binding refuses it by name — `CAPABILITY_MISMATCH` with the hint
  `SCRAM-SHA-256-PLUS` — where before every SCRAM failure at the first step
  left as the same unnamed `AUTH_FAILED`. The caller states a policy
  (`lattice_client::Binding::Require` or `Disable`, or nothing): `require`
  aborts on that refusal, otherwise one plain attempt follows under a verified
  TLS peer and none under `tls = require`. The session reports whether it is
  bound (`Session::channel_binding`), and the host's decision and AUTH frames
  name the variant that ran.

- `schema dump` prints `required` and `deprecated` as JSON booleans.
- `status` reports `logical_us`; `verify`'s state digest carries journal time and
  every cell's place on it.
- **BREAKING (record layout 3):** `ADD_EDGE` of a GUARD gains a flags byte after
  `(sigma, tau)`, naming an optional lag and predicate. This build opens every earlier
  database; a database it has written a GUARD into does not open in an earlier build
  (T-325, DEC-13).
- **T-521: a snapshot's vector row** (SPEC-02 §12.47 (2)). In JSON a vector's
  row is `kind: "vector"` and carries `count`, `first_k` and `last_k`; it was
  `kind: "scalar"`, indistinguishable from a scalar's one value. A scalar's
  row is unchanged. **BREAKING for a reader that took every `kind: "scalar"`
  row of a snapshot as a scalar.**
- **T-521: `--guard …,predicate=<key>`** (the plan's R4): `--help` and
  `docs/CLI.md` say the predicate is the key of a rule declared in a schema
  file; a predicate call written on the flag is refused as usage, naming the
  call and `rule create`. The grammar is unchanged.
- **T-521: a host config error names the place of its key** (WPT-10.5): a
  missing top-level table is `at the top level: the file has no `[network]`
  table` — it was reported in the section of whatever table opened the file;
  a table header that is not known is named as that header. The section is
  quoted: `(in section `[auth]`)`.
- **T-521: refusal reasons name no code.** `NOT_MONOTONE: attribute declares
  increasing — lower value rejected`, `SCHEMA: sigma must be a state of … —
  GUARD reference `predicate=…` unresolved`: a reason no longer repeats the
  code the error names. A containment refusal's reason is what was found
  (`the parent node is of type `project``); what the type requires is the
  hint beside it, once (`CONTAINMENT: type `task` requires parent type
  `project` — `task` is nested under a node of type `task``).
- **T-517: `latticedb serve --host <dir>` reads `<dir>/config.toml** when
  neither `--profile` nor `--config` is given (the two flags are now
  optional); a flag overrides the generated file explicitly, and the log's
  `host.config` line names the source and what it overrode. A directory
  without the file names `latticedb init`.
- **T-517: a Host directory may hold `config.toml` before its registry**: the
  generated configuration is the Host's own file, not foreign content, so an
  `init` stopped before the registry leaves a Host that the first
  `database create` completes.
- **T-517: `rcgen` is a dependency of the `latticedb` crate** (it was a
  dev-dependency of the tests' PKI): the development certificate's generator.
- **SQ-78: a subject's name is a key** (SPEC-02 §12.48 — DEC-48; the
  owner's decision): the SPEC-01 §2 grammar — a lowercase letter, then
  lowercase letters, digits or `_`, up to 64 characters — holds for every
  subject. `user create|passwd|drop` and `--subject` refuse another name as
  a usage error before any file is touched; a grant or a revoke to one is
  refused `INVALID_KEY`; a secrets file or an identity map that holds one
  is refused by name. **BREAKING for an alpha secrets file** with a subject
  outside the grammar: the file is refused by name — create the subject
  again under a key, then grant it what it held.
- **T-517 (reworked): `--dir` is the data flag; `--host` stays as its older
  name.** `latticedb serve` needs no flag on an installed machine;
  `latticedb-cli --db <key> …` likewise.
- **T-517 (reworked): a profile is the system layout's configuration** (profile
  set v2): it names `/var/lib/latticedb` for the data and the system's other
  paths absolutely. `--profile <name>` read directly serves the data directory
  named by `--dir`, or its own.
- **T-517 (reworked): `serve` refuses the socket inside the data directory or
  directly in `/tmp` or `/var/tmp`, and refuses to run as root** — as
  PostgreSQL's `initdb` and `postgres` do.
- **T-517 (reworked): the shipped example is the system layout's** `dev`
  profile, its log at `/var/log/latticedb/latticedb.log`.

### Fixed

- **`CREATE_NODE` with a nonexistent or out-of-range parent returns
  `NOT_FOUND` instead of panicking (ED-96; T-529).** `plan_create_node`
  indexed `arrays.graph_of(p)` before checking whether `p` existed, so an
  out-of-bounds parent id panicked the kernel thread. Existence is now
  checked first (`type_key_of(p)?`).

- **Another session's refused command no longer drops an open explicit
  transaction (ED-95; T-528, DEC-55).** `Kernel::execute_inner`'s deny arm
  cleared `self.txn = None` unconditionally, whichever session held the
  transaction, without entering `txns_ended` (breaking DEC-53 and WPT-5.2)
  and causing the owning session's subsequent writes to auto-commit. A
  refusal now ends only the refusing session's own transaction, and
  `end_failed_txn` counts staged ops as rolled back for the owning session
  only.

- **`database drop` removes a registered database whose directory is gone
  (ED-94).** It opened the database's `LOCK` in a directory that is not
  there and failed with an I/O error, so the registry's entry could be
  removed by hand only. It now unregisters and answers dropped — nothing
  is there to lock or to remove.

- **T-515: the operator block's `u32` fields are four bytes on the wire
  (DEC-54, SPEC-02 §12.56).** DEC-44 and DEC-45 declare `database_id`,
  `cursors_open`, a fired deadline's `node`, ROW_APPEND's `count` and the
  entries of ACTION's `spawned` and `cancelled` as `u32`; the first steps
  of T-515 wrote and read them in eight — a private agreement of the two
  halves that a client written from the spec could not have joined. Four
  bytes both ways now, the width every other `u32` tag carries; the
  eight-byte form does not decode. DEC-44's reply list also named
  `0x01AE` twice (`journal_offset` and `dropped`): the registry's
  `0x01AD` for `journal_offset` stands, and the text says so.

- **The embedded tool prints a node's graph by its key (ED-92).**
  `read-node` and `snapshot` printed the graph's internal id (`0`) where the
  wire carries the key.

- **T-515: a snapshot is no longer refused when a vector attribute has no
  cell at `k = 0` on any node (ED-93).** The `vector_spans` stream looked
  an attribute's key up among the attributes the scalar cells hold — a
  vector none of whose cells sits at `k = 0` is not among them, and the
  whole snapshot was refused. The view now names every vector its spans
  refer to (`GraphView::vector_attrs`).

- **T-515: the Host's clock no longer stops behind an operator's
  `ADVANCE_TIME` (ED-91).** The clock loop read any error from a tick as
  "the kernel thread is gone" and ended — at debug level. The Host's own
  clock never lands behind the journal, so nothing reached it; with an
  operator's word ahead of the clock, the Host's next tick was
  `NOT_MONOTONE` and journal time would have stood still for the rest of the
  Host's life. Now the kernel thread names the case (`TickRefused::Behind`)
  and the clock re-anchors where time is.

- **T-514: the ACK of a transaction frame echoes the request's id (SPEC-02 §2,
  §12.19).** `TXN_BEGIN`, `TXN_COMMIT` and `TXN_ROLLBACK` were answered with
  an ACK that carried no `request_id` — an empty payload, or two LSNs — so a
  client that pipelined could not pair the reply with its request; every
  other ACK echoed it. Found by the client library, which reads the id of
  every ACK (BACKLOG ED-88).

- **T-524: a fault close is graceful — DEC-51 (SPEC-02 §4).** After an ERROR
  that ends a session the listener half-closes its writing side (`close_notify`
  first under TLS) and reads and discards whatever the peer still sends, until
  the peer closes or the keepalive budget ends: the peer always reads the
  ERROR it was owed, then the end of the stream — never a reset first. Before,
  a socket closed with input unread sent a reset, and a frame refused from its
  header alone, or commands pipelined behind a fault, lost the ERROR to it
  (BACKLOG ED-86).

- **The tests of a binary that both opens databases and launches processes
  run one at a time** (`latticedb_tests::alone`; found on T-513's gate —
  BACKLOG ED-85). A launched process is a forked child, and between its fork
  and its exec it holds a copy of every descriptor open in the test process,
  the writer lock included: a thread that had just closed a database and
  opened it again was refused as "open in another writer" — one suite run in
  three. The product forks nothing while a database is open and is not
  affected.
- **The mutation runner kills a hung test whole** (`tools/mutation/mutate2.py`;
  BACKLOG ED-87): a test that hung under a mutant was killed at the cap and
  the server it had started outlived it — three held their locks for a day.
  A test now runs in a session of its own and the session is killed.

- **T-521: a one-shot command's last log lines were lost with it** (found by
  the example configuration's test; SPEC-02 §12.47 (4)). With
  `observability.log_dest` a file, the log is written by a non-blocking
  worker whose guard sat in a static — never dropped, never flushed: 16 of 20
  `user create` left the day's file empty, so the audit channel a file log
  exists for was unreachable. The tool flushes after every command and the
  Host after its stop (`latticedb::logging::flush`): 40 of 40 whole.
- **T-521: a code printed twice** (the audit's F7): `latticedb-cli:
  NOT_MONOTONE: NOT_MONOTONE: …` — the validator's reason carried the code
  the tool prints in front of it. The reasons of R2, R3, R7, R11, R12 and of
  the engine's `ParamError` state what was found; the code is the
  `KernelError`'s alone. The same mechanism had doubled `CONTAINMENT` and a
  GUARD's unresolved reference.
- **T-521: a vector hid its cells in a text `snapshot`** (the audit's F1): the
  row of a vector's first cell read as the attribute's one value. It now says
  it is the first of how many, and a vector whose first cell is not at
  `k = 0` is listed where it had no row at all.
- **T-521: the wait tool gave up on a running suite** (`tools/mutation`): the
  stress runner's `finished` marker was appended below `running`, where the
  wait never looked, and the wait told a run in flight by a process name it
  did not match. Each runner now leaves its pid in a file and replaces
  `running` on line 1 when it ends.
- **The SCRAM path ignored the connection's TLS state**: the policy was matched
  with `any`, so a `tls = require` rule never admitted a TLS connection and a
  `tls = none` rule never admitted plaintext. The engine now takes the state
  (found by T-319; a `require` rule refuses plaintext at step 1).
- `uds_peer` failures count toward the source's cooldown, like SCRAM's (§4).
- **The files a database left behind depended on the clock** (found by CI,
  2026-12-01): the reader-grace GC read a superseded snapshot's age in whole
  seconds, so with a grace of zero the previous snapshot survived a fast run
  and not a slow one — the determinism oracle's D4 failed on a slow runner
  (seed 462). A zero grace now removes at once; a timed one is read in full.
  That fix exposed a second accident: the `MANIFEST.prev` fallback (SPEC-03
  §8) had worked only because the previous snapshot lingered by that clock
  error. The generation `MANIFEST.prev` names — snapshot, sidecar, parts —
  is now kept whole until the next swap replaces it (SPEC-03 §9.12c).
- **The CI workflow did not parse** — since the release check landed (2026-11-30):
  the tag job's command was a single-quoted YAML scalar holding single quotes of
  its own, so every CI run failed before starting. The job now runs
  `cargo run --release -p latticedb -- release --verify-tag "${GITHUB_REF_NAME}"`;
  `latticedb` ci_workflow parses the file and checks every `run` with `sh -n`.
- **A second error-code registry** (`read_codes`, `watch_codes`) collided with
  the §7 registry on six numbers (`TXN_NESTED`…`CANCELLED`); it is retired —
  cursor and watch refusals answer `NOT_FOUND` / `INVALID_KEY` /
  `CAPABILITY_MISMATCH` as §12.11 and §12.18 say (SPEC-02 §12.22).
- **`LINK`'s params had two code-owned readings** (ED-47): `AUX 0x0034` is the
  one; the wire crate's decoder read a byte of `EDGE_ID`.
- **`Machine::state_key_of` of a node nothing ever applied panicked** (a
  rolled-back txn's id): `DispatchError::UnknownNode`, `NOT_FOUND` on the wire.
- A script that failed midway lost the output of the lines that had run.
- String cells inside a `--rows` list kept their quotes.
- **The engine's timer path (ED-38)**, hidden until journal time moved:
  `on_deadline` fires whatever actors it declares (SPEC-01 §9); a deleted node's
  timers die with it; a transition may carry both a lag and a deadline. A timer
  found on a dead node is now an invariant violation — never fired, never skipped.
- **Two guards with the same σ on one source and target: only the first was ever
  fired (ED-40).** Every edge on a pair is now its own guard.
- **Reading a node with many cells was quadratic** (ED-43): the column reader merged
  a node's staged cells with a linear search per cell. One node with 70 000 staged
  cells took 12.6 s to load; it now takes milliseconds.
- **PROXY v2 headers from a standard load balancer are accepted** (SPEC-02 §12.20,
  SQ-05): the parser read the header's length little-endian and refused every
  standard sender. Upstream byte order now; TLV extensions are skipped; `LOCAL`
  health-check connections are accepted.
- **Timers survive a restart** (SPEC-03 §9.12b, T-507). Every checkpoint writes
  the machine-local facts — journal time, each GUARD edge's arming moment, the
  timer wheel — beside the snapshot; a reopen restores them and reads the
  journal only from the checkpoint on. A deadline armed before a close fires at
  its true time after the reopen; a damaged journal segment before the last
  snapshot no longer stops the database from opening.
- **Corruption and self-healing** (SPEC-03 §8, T-506). A part whose bytes do not
  verify is rebuilt from the journal when the database opens — transparently, logged
  as `storage.part_rebuilt`, every read correct. A damaged MANIFEST falls back to the
  previous generation. `latticedb-cli database rebuild-from-snapshot <key> --yes` is
  the operator's override when the journal is corrupt: it recovers the last good
  snapshot, keeps the damaged journal segments under `journal/quarantine/`, and
  reports the LSNs it lost.
- **A corrupt frame inside committed transactions no longer opens silently.** In the
  active journal segment any bad frame used to be treated as a crash tail and
  dropped — committed transactions after it were lost without a word. Now a bad
  frame with intact frames behind it refuses to start; only a real crash tail (nothing
  intact behind it) is still dropped.
- **A guard on a transition that carries a lag poisoned the database (ED-39, DEC-12).**
  The link failed with "kernel invariant broken" and nothing could re-evaluate the
  guard when the lag elapsed. Now the guard is armed and waits, `BLOCKERS` reports
  `lag_pending` with the time remaining, and it fires when journal time passes the lag.
- **Three faults in the listener's TLS stream** (ED-56, found by T-402's
  live tests): a socket read was fed to rustls once and the rest dropped
  (an 8 KiB frame stalled to the keepalive, a 20 KiB one ended
  `BadRecordMac`); the frame reader polled the socket before reading
  plaintext the connection already held; a written frame waited in the
  connection because `write_all` does not flush. All three are fixed and
  pinned by mutations.
- **A `require` policy rule refused a client that presented a certificate**
  (ED-53): `tls_state` matched exactly. A rule's state is now the
  connection's minimum (SPEC-02 §12.31).
- **The PROXY v2 footgun guard was codec-level only** (ED-54): the live
  listener parsed a proxy's header as a frame. It now peeks the first
  bytes and closes at once, by name.
- **T-406, the reads over live sockets** (SPEC-02 §8, §12.27, §12.32):
  `SNAPSHOT`, `NODE_READ`, `CURSOR_OPEN`/`FETCH`/`CLOSE`, `BLOCKERS`,
  `HISTORY` and `SCHEMA_READ` are answered on the wire. Bulk answers are
  `DATA_ARROW` frames — a TLV header and Arrow IPC streams whose fields
  follow the types (an enum a dictionary in declaration order, a record a
  struct, a decimal `Decimal128(p, s)`); a snapshot is three batches keyed
  by `node_id`, with one typed field per attribute; the catalog crosses as
  one table a stream. A fetch pages by a window (`network.cursor_window_*`,
  or the one `CURSOR_OPEN` names): a budget above the window is
  `LIMIT_EXCEEDED`, never clamped; a page is made only when the credit can
  take it, so the window bounds what is buffered (§6); the kernel set
  (`latest_per_node`, `top_k`, `aggregate`) and every filter and index
  kind cross. `CANCEL` names its target and may come from a control
  connection; a stalled subscriber is told `WATCH_PAUSED`/`WATCH_RESUMED`
  (§6). `SCHEMA_READ` shows a subject what it holds a grant for.
  **New host parameters:** none — the read plane is bound by
  `network.cursor_window_rows`/`cursor_window_bytes`, which existed.
  **New wire tags and frames:** the read plane `0x0060–0x006F`, the cursor
  pool `0x0140–0x014A`, BLOCKERS/HISTORY `0x0150–0x0157`, NODE_READ
  `0x00B0–0x00BB`, the Arrow header `0x0110–0x0113`, notices `0x0170`,
  `CANCEL`'s `target_request_id 0x0025`, frame types `SCHEMA_READ 0x39`
  and `NOTICE 0x0E` (SPEC-02 §12.32).
- **The inline value codec is whole** (SPEC-02 §12.22, §12.32 e — ED-18's
  enum shape decided): `4` decimal, `6` timestamp, `7` duration, `8`
  bytes, `9` node_ref, `10` the enum's index, `11` a record. With it
  **`ROW_APPEND` and `CELLS_APPEND` cross the wire** (WPT-7.1: a thousand
  rows, gaps preserved, one journal record).
  Tests: `latticedb` reads, 15 (WPT-8.1–8.4, 6.1, 5.5, 7.1 live); `lattice-tx`
  read_plane_kernel, 5; `lattice-wire` arrow_payload 8, reads_wpt8 3, and
  the codec's unit tests; 119 mutations killed in all.
- **T-409, the rest of the write plane** (SPEC-02 §7, §12.33): the schema plane
  crosses the wire. `SCHEMA_PLAN` and `SCHEMA_TXN` carry every schema op as a
  typed entry — 31 kinds, 69 fields with one meaning each — strict by name; an
  attribute's type and every token are the names the read side writes. A dry run
  answers an op a row — accepted, or the refusal's rule and live reference —
  beside the unchanged schema epoch, and says what the commit would: the
  kernel's own checks are folded in (ED-64). `LINK` carries a GUARD edge's
  parameters (ED-57). The schema-file DSL stays the CLI's, compiled client-side.
  **New wire tags:** the schema envelope `0x0120–0x0128`, op fields
  `0x0200–0x0244`, `LINK`'s guard parameters `0x0035–0x0038` (DEC-33).
  **New host parameters:** none.
  Tests: `lattice-wire` schema_ops 5 and the registry golden 7; `latticedb`
  schema_plane 3 (WPT-8.5 and SQ-61 live); `lattice-tx` read_plane_kernel 6; `latticedb` serve, one more (a watch that
  sent nothing resumes from where it was subscribed).
  132 mutations killed in all, each by a test that ran.
- **`LINK`'s GUARD parameters did not cross the wire** (ED-57): every LINK was
  built without them, so the kernel refused each GUARD link and no guard edge
  could be made over a socket. Four tags beside `aux` carry them now; on any
  other edge kind the kernel refuses them.
- **A dry run missed the kernel's own refusals** (ED-64): it ran the catalog's
  plan alone, so an op with a live reference was accepted by the plan and
  refused by the commit. The dry run folds the kernel's checks.
- **Three mutations were false kills** (ED-65): their anchors had gone stale
  under T-406 and T-409, so they failed to compile and were counted as
  killed. Repaired; one of them then survived until a test covered a watch
  that sent nothing resuming from where it was subscribed (§5). The mutation
  script now reports a mutant no test ran against as broken, not killed.
- **A policy rule may admit several methods** (SQ-75, DEC-40): `method` is one
  name or a list — `method = ["scram_sha_256", "pooler_token"]` — with the rule's
  scope bound for each. First match stands within a method: among the rules
  matching a connection, the first that admits the method the client attempts
  wins, and the rest are passed over. Each method's own proof is unchanged. A
  pooler now needs one address (`upstream.resume_local_address` is optional).
  A rule with one method behaves exactly as before.
- **The pooler — `lattice-pooler`, the sidecar** (SPEC-02 §12.28, §12.38,
  §12.39 — DEC-38, DEC-39; BL-04, moved from v1.x; `docs/POOLER.md`): v1's
  churn absorber. Each client gets one upstream connection of its own
  subject; nothing is pooled across subjects and no client credential lives
  in it. It terminates its clients' TLS, forwards the handshake and the AUTH
  exchange, and when the upstream connection is lost it resumes the session
  on a fresh one by the host-issued credential — the client never learns
  (WPT-5.7). New auth method `pooler_token`; new wire tag `pooler_token
  0x0026` in READY. The Host's policy admits one method a connection class,
  so the pooler connects from two addresses (`upstream.resume_local_address`).
  **New binary:** `lattice-pooler --config <file.toml>` (SIGINT/SIGTERM to
  stop).
- **T-410, an event's references** (SPEC-02 §9, §12.34, DEC-34 and DEC-35;
  SPEC-04 §6): a watch's `EVENT` carries what it refers to, read where the
  event is emitted and never looked up afterwards — `state_changed` with the
  motion and who made it (`from`, `to`, `by_subject`, `actor_class`,
  `cause`: action | timer | guard | mirror | effect), `attr_updated` with the
  attribute, `node_added`/`node_removed` with the type and parent,
  `edge_linked`/`edge_unlinked` with the other endpoint, `action_disabled`
  with the requirement rules it misses, a deadline's action as the timer's
  (`actor_class: timer`, `on_deadline`), a guard's firing with the siblings
  it cancelled. What the emission point does not know is absent — never a
  default. Replay emits the same references, event for event.
  **New wire tags:** the event references `0x0180–0x018C` (DEC-35).
  **New host parameters:** none.
  **`deadline_fired` names the transition that was armed** (SQ-71, the
  owner's decision; SPEC-03 §9.15, SPEC-02 §12.37): the timer-authored
  `ACTION` record carries `armed` — a tagged tail, written only where
  carried, so no record written before changes a byte; the event carries it
  as `0x018D armed`. A record that names an armed transition for any actor
  but the timer is refused by name. A database in which a deadline has
  fired cannot be opened by a version from before this change (the format
  has no version byte; it is refused at that record, never applied wrong).
  Tests: `lattice-tx` event_references 8; `latticedb` event_references 5
  (MCT-6.1's and MCT-6.2's wire halves); the registry golden 8. 154
  mutations killed in all, each by a test that ran.
- **A node spawned by an action had no `node_added`** (ED-67): a guard's
  spawn raised one, an action's did not. Both do, with the type and parent.
- **The listener answered a client's PONG with an ERROR** (ED-68): §5 says
  PING/PONG both directions, but the session loop had no arm for a PONG.
  A client that answered a keepalive got a frame it never asked for, and one
  that pairs replies in order got that ERROR as its next reply (found on CI
  by WPT-5.6). A PONG is taken, answered with nothing.
- **Nagle was left on every TCP connection** (ED-69): a reply and the frames
  behind it are two small segments, and the second waited for the client's
  delayed ACK — 40.9 ms a pair, measured. The listener sets `TCP_NODELAY` on
  every connection it accepts, and SPEC-02 §12.36 asks clients to do the same.
- **`LINK`'s `aux` was read as a `u64`** (ED-58): the spec's `u32` read as
  0, silently. It is read as the `u32` it is, and a wrong width is
  `INVALID_KEY`.
- **`WATCH_SUB`'s ACK carried no `request_id`** (ED-59).
- **A watch on a subtree the subject may not read was registered** (ED-60):
  delivery was filtered, the refusal §12.18 requires was missing. It is
  `FORBIDDEN` by name now, and journaled.
- **Cursors outlived their session** (ED-61): a session that ended with
  cursors open kept them for the process's life — §8's server-side GC had
  no sweep. A session's cursors go with it, and idle ones are swept.
- **An edge's kind was named one off in a snapshot**: the engine's kind bytes
  are 1-based and the name was read as the byte's index. Found by the live
  test before anything shipped (`docs/MODEL.md` §11).

## [0.1.0-alpha.1] — 2026-11-30

The first cut of the **alpha** stage: the kernel is assembled and the full CLI
drives every command class on a real database. No network listener yet (T-319).

### Added

- **The kernel**: one database under its durable journal — create, open,
  recover, checkpoint, close; the full write path (validate → journal → apply →
  propagate → quiesce → watches); explicit transactions; watches (T-313).
- **The read path**: epoch-consistent snapshots, time travel, node reads, cursors
  over parts ⊕ staging, blockers, history (T-314).
- **Secondary indices** as derived views (`by_state`, `attr_presence`,
  `set_presence`) and the key-aligned `shared_key` cursor (T-315).
- **Automatic checkpoints** when the journal grows past
  `storage.checkpoint_journal_bytes` (SPEC-03 §9.13, DEC).
- **The codec default chain with zstd**, at block level; the value codec follows
  the attribute's type (SPEC-03 §9.14, DEC).
- **A Host directory with a database registry**: databases are addressed by key;
  `database create|list|drop|status`; a database id is never reissued; one writer
  per database — a second open is refused (T-322; ARCHITECTURE §4, DEC).
- **`latticedb-cli`**: every SPEC-02 §7 write, every §8 read, the §9 watch,
  `schema plan|apply|bundle install|bundle list|dump`, a script mode with `txn`,
  the ops `checkpoint|reindex|status|verify` (T-316; SPEC-02 §12.16, DEC).
  Reference: [`docs/CLI.md`](docs/CLI.md).
- **Subjects**: `user create|passwd|drop|list`; the secrets file (TOML, mode
  0600, the PostgreSQL / libpq verifier string); three `security.*` audit events
  (SPEC-02 §12.15, DEC).
- **`latticedb config validate <file>`** and **`latticedb config autodetect`**.
- **Type-directed value literals** on the CLI; a cell prints as the literal that
  parses back to it.
- **Structured logging**: JSON lines by default, channels per concern, the
  `security` audit channel with an `info` floor (ARCHITECTURE §12.1).
- **The host config is read**: 53 parameters — the kernel limits, the checkpoint
  trigger, the zstd level and threshold, the cursor window, the log destination,
  format and rotation.

### Changed

- The Host binary's `--config` / `--autodetect` flags became `config validate` /
  `config autodetect` (SPEC-02 §10 names the verb form).
- Identifier lineage for node types, graphs and attributes (SPEC-03 §9.11); a
  vector's first cell is `k = 0` (DEC-03); a point append at the greatest `k` is
  refused (DEC-04); dropping a graph with live nodes is refused (DEC-05); GUARD
  and MIRROR edges are evaluated when asserted (DEC-10).

### Fixed

- Defects the kernel tests found in earlier crates: the core value codec decoded
  five types as zero (ED-21); a part's LSN column was encoded with the value
  codec (ED-22); an empty journal replay committed a phantom schema txn (ED-23);
  a poisoned lock table read as "nothing held" (ED-24); node-type codes were not
  stable across a restart (ED-14).
- Cursor defects: staged cells read once per graph (ED-33); a paged cursor
  re-emitted its first page; staged-only nodes bypassed node selection.

### Breaking — alpha

- This is the first release that opens a database at all; a database is a
  directory under a Host directory.
- The journal, snapshot and part layouts are those of this release. A later
  alpha may change them: recreate the database or rebuild it from its journal.

## Pre-alpha — M0–M2 (2026-11-26 – 2026-11-27)

Built and tested in isolation, before anything was assembled:

- **M0**: the repository skeleton, CI (fmt, clippy, tests), the config subsystem
  (strict validation, profiles, autodetect).
- **M1**: `lattice-core`, `lattice-schema`, `lattice-storage` and their formats;
  the first CLI smoke — create, write, restart, replay verified.
- **M2**: `lattice-engine` — state machines, the dependency algebra, propagation,
  the timer wheel, blockers; the validators R1–R13; the determinism oracle.

[Unreleased]: https://github.com/latticedb-io/latticedb/compare/v0.1.0-alpha.1...HEAD
[0.1.0-alpha.1]: https://github.com/latticedb-io/latticedb/releases/tag/v0.1.0-alpha.1
