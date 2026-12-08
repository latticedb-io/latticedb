# SPEC-02 — Wire Protocol Specification

> LatticeDB v1 · Emergenta · 2026-11-26 · Status: **FROZEN v1.0 — contract**
> All micro-decisions owner-confirmed (§12; TOML accepted for config/policy language).
> Post-freeze changes go through the decision-entry flow (architect pair), never silently.
> Constitution: MANIFEST v0.3 + ARCHITECTURE.md. Sibling: SPEC-01 Schema Graph (frozen).
> Normative keywords MUST / MUST NOT / SHOULD / MAY per RFC 2119.

---

## 1. Scope

The native protocol binds LatticeDB to clients at three reach distances: in-process
(function calls — no protocol), same-host (UDS), network (TCP+mTLS). The control plane
(DDL-adjacent ops, metrics, dry-run) rides gRPC/HTTP2 on a separate admin listener and is
specified in §11. QUIC is reserved (capability flag), not implemented in v1.

Design discipline (from the base report): Postgres-v3-style framing, capability
negotiation in-handshake, credit-based flow control, **pipelining** (never multiplexing —
poolers stay transparent), out-of-band cancellation, epoch-integrated resume tokens,
protocol-level keepalive, TLS terminates at the DB process.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-1.1 | transport matrix | same client, three bindings | identical command semantics over UDS, TCP+mTLS, and library calls (same journal LSN sequence for equivalent workloads) | integration |
| WPT-1.2 | admin isolation | data-plane listener refuses admin ops, admin listener refuses data ops | both rejected with wrong-plane error; no cross execution | integration |

## 2. Framing

```
frame := [u8 type][u32 len][payload]
```

- `len` = payload byte count (excludes the 5-byte header). Server/client MUST
  `read_exact` the full frame before interpreting — no incremental parsing.
- `len` bounds: 0 .. `max_frame` (negotiated, default **16 MiB**, cap 256 MiB). Frames
  exceeding the negotiated bound ⇒ connection closed with `FRAME_TOO_LARGE` (no recovery
  attempt — the stream is desynced by definition).
- Byte order: little-endian everywhere.
- Payload encodings: commands and small replies use **TLV** (`[u16 tag][u32 len][value]`
  sequences, little-endian, tags per §7–§10); bulk reads carry **Arrow IPC record-batch
  chunks** (capability `ARROW`). TLV is self-describing so any language binds without a
  code generator.

### Message type registry (closed; additive only via minor versions)

| Range | Class | Types |
|---|---|---|
| 0x00–0x0F | control | HELLO 0x01 · PARAMS 0x02 · AUTH 0x03 (bidirectional steps) · READY 0x05 · PING 0x06 · PONG 0x07 · CANCEL 0x08 · BYE 0x09 · ERROR 0x0A · RESUME 0x0B |
| 0x10–0x1F | transaction | TXN_BEGIN 0x10 · TXN_COMMIT 0x11 · TXN_ROLLBACK 0x12 |
| 0x20–0x2F | write | CREATE_NODE 0x20 · DELETE_NODE 0x21 · LINK 0x22 · UNLINK 0x23 · ATTR_SET 0x24 · ROW_APPEND 0x25 · CELLS_APPEND 0x26 · ACTION 0x27 · GRANT 0x28 · REVOKE 0x29 |
| 0x30–0x3F | read/meta | SNAPSHOT 0x30 · NODE_READ 0x31 · CURSOR_OPEN 0x32 · CURSOR_FETCH 0x33 · CURSOR_CLOSE 0x34 · BLOCKERS 0x35 · HISTORY 0x36 · SCHEMA_PLAN 0x37 · SCHEMA_TXN 0x38 |
| 0x40–0x4F | results | ACK 0x40 · DATA_ARROW 0x41 · EVENT 0x42 |
| 0x50–0x5F | watch | WATCH_SUB 0x50 · WATCH_UNSUB 0x51 · WATCH_EVENT 0x52 |

Every request carries `request_id: u64` (first TLV tag 0x0001, mandatory); every reply
(ACK / DATA_ARROW / ERROR) echoes it — pipelining correlation without multiplexing.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-2.1 | oversized frame | send frame with len > negotiated max | connection closed, `FRAME_TOO_LARGE`; server accepts new connections immediately after | integration |
| WPT-2.2 | read_exact discipline | corrupt/truncated payload | server closes stream; already-committed txns intact (journal LSN sequence unchanged) | integration |
| WPT-2.3 | request_id echo | pipeline 100 mixed commands | every reply carries its command's request_id; zero mismatches | integration |

## 3. Handshake and capability negotiation

```
C → HELLO    {protocol_version: u32, feature_flags: u64, client_random: 32B}
S → PARAMS   {server_version, capabilities: u64, resume_token_ttl_s, max_frame}
C → STARTTLS (TCP only, when PARAMS granted STARTTLS(7); UDS/library skip)
              — TLS handshake, TLS 1.2 min, 1.3 preferred
C → RESUME   {resume_token}                            (a reconnect only; §5)
C → AUTH     (SCRAM exchange per §4; 1..n frames)
S → READY    {session_id, resume_token?, server_random}
```

> STARTTLS comes **after PARAMS**, granted by its capability (`STARTTLS(7)`, in the
> registry below): a client learns from PARAMS whether TLS is offered before it sends
> anything that must be protected, and RESUME's token and AUTH travel inside TLS. The
> drawing shows this order since 2026-12-02 — it had shown STARTTLS between HELLO and
> PARAMS, which DEC-25 and §12.31 decided against; the owner confirmed the decision and
> asked for the sketch corrected (§12.31 (c)).

- **Capabilities** (u64 bitfield, named registry): `ARROW(0)` · `PROXY_V2(1)` ·
  `RESUME(2)` · `WATCH(3)` · `COMPRESSION_ZSTD(4)` · `QUIC(5, reserved)` ·
  `PIPELINE(6, always on v1)` · `STARTTLS(7)` (TCP listener with a certificate, §12.31).
  Client sets desired flags; server sets supported ∩ desired;
  both MUST NOT use unset capabilities. Unknown client flags are ignored (forward-compat);
  unknown *server-required* capability ⇒ client closes with `CAPABILITY_MISMATCH`.
- `protocol_version`: major.minor packed u32 (`major<<16|minor`). Major mismatch ⇒
  handshake fails `VERSION_MISMATCH`. Minor: server MUST accept lower minor; additive
  types only.
- **PROXY v2:** if the listener has `proxy_protocol = true`, the connection MUST begin
  with the 12-byte v2 signature, stripped before HELLO. If a listener has it **disabled**
  and the stream starts with the signature, the server MUST close immediately (footgun
  guard — never desync).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-3.1 | negotiation | client requests impossible flags | server masks to supported set; session functions using only common caps | unit |
| WPT-3.2 | major version gate | HELLO version 2.0 against 1.x server | `VERSION_MISMATCH`, no session state created | unit |
| WPT-3.3 | PROXY footgun | signature bytes on non-proxy listener | instant close; log records `PROXY_V2_UNEXPECTED` | unit |
| WPT-3.4 | proxy passthrough | PROXY v2 header on enabled listener | peer address from header used by policy table; header not visible to handlers | integration |

## 4. Authentication

Methods bound per listener by the **policy table** (host config, ordered rules, first
match, hot-reloadable):

```
rule := (listener: uds|tcp|admin, database: key|any, subject_pattern, source: cidr|any,
         tls_state: any|none|require|verify_ca|verify_full) → (methods, scope_bound)
methods := scram_sha_256 | scram_sha_256_plus (TCP+TLS channel binding) | client_cert
         | uds_peer | trust (library mode only) | pooler_token (a proxy's host-issued
         resumption credential, §12.38)
```

A rule names the **methods its connection class may authenticate by** — one
(`method = "scram_sha_256"`) or several (`method = ["scram_sha_256", "pooler_token"]`,
§12.40) — and its scope bound applies to each. First match stands, taken within a
method: among the rules matching the connection, the first that admits the method the
client attempts wins, and the others are passed over, not a refusal. A method still has
to be performed — each method's own proof runs as before — so a subject obtains only
what it can prove, under the bound of the rule that admitted that proof.

- **SCRAM-SHA-256** (RFC 7677): standard 3-step exchange inside AUTH frames; verifiers in
  host-managed secrets file (admin-managed; `pg_authid` pattern). On TCP with TLS, clients
  MUST offer channel binding `tls-server-end-point` when the server advertises
  `scram_plus`. Raw cleartext-password methods do not exist on TCP (TLS-only).
- **client_cert**: certificate chain validates against host CA; subject resolved via the
  identity map file (CN or SAN URI → subject), the `pg_ident` pattern. Cert auth implies
  `verify_full` TLS state.
- **uds_peer**: kernel SCM_CREDENTIALS `(uid, pid)` mapped to subject via host map file.
- **trust**: only in library mode (no wire).
- Authorization: resolved subject carries the bound scope set; every in-Database check is
  R11 (kernel, in-transaction); allow/deny decisions land in the journal (SPEC-01 §14).
- Authn failures: `AUTH_FAILED` (generic — no user-existence oracle), security log entry,
  counter in metrics. 5 consecutive failures ⇒ connection-source cooldown (host config,
  default 10 s).

**When the policy table applies, and for what.** It is evaluated **exactly once per
connection**, at the AUTH step of the handshake — never per command. It decides four
things: (1) whether the connection is accepted at all (listener/database/source/tls-state
gating), (2) which auth method the client must complete, (3) the **scope ceiling** bound
to the session (the ceiling for all in-Database R11 checks of that session), (4) cooldown
enforcement for the source address. Per-operation authorization is a *different* layer:
catalog Grants (SPEC-01 §14) are checked by R11 in-transaction on every operation and are
journaled. Policy-table changes (hot reload) affect **new sessions only**; in-session
permission changes go through catalog REVOKE (validated at sequencing, SGT-14.3).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-4.1 | SCRAM happy path | correct password over TCP+mTLS | READY + session; secrets file verifier never leaves host; wire captures contain no password bytes | integration |
| WPT-4.2 | SCRAM wrong password | brute attempt x6 | 5× `AUTH_FAILED` generic; 6th attempt inside cooldown refused without DB roundtrip; security log has 5 entries | integration |
| WPT-4.3 | cert identity | client cert CN=alice, map alice→svc_alice | session subject = svc_alice; journal author field = svc_alice | integration |
| WPT-4.4 | policy first-match | two overlapping rules | first rule wins (order-sensitive); changing rule order changes outcome; reload applies without restart | unit |
| WPT-4.5 | no user oracle | auth attempt against nonexistent subject | identical error code + timing profile as wrong-password (assert timings within noise band) | unit |
| WPT-4.7 | the pooler's credential is issued only where it belongs | an mTLS client on a listener that admits `pooler_token`, one that does not, and a client without a certificate | READY carries `pooler_token` in the first case only; every session starts all the same | integration |
| WPT-4.8 | the pooler's resume | a fresh connection from the pooler's address and certificate offers the client's token and AUTH `pooler_token` | the session is reattached under its subject; what accrued arrives; the connection writes as the subject; every other certificate, address, tampered or expired credential is the generic `AUTH_FAILED` | integration |

## 5. Sessions, pipelining, resume, keepalive, cancellation

- **Session = connection.** Frames pipeline: unlimited in-flight requests, replies MAY
  return out of order **only** when independent (rule: ACKs may reorder; effects of a
  transaction's commands are journaled in request order — the server MUST validate
  request-order dependencies at sequencing, rejecting `ORDER_CONFLICT` instead of
  guessing).
- **Transactions:** default auto-commit (command = journal txn). `TXN_BEGIN` → subsequent
  write commands join one journal txn → `TXN_COMMIT` (single LSN range) / `TXN_ROLLBACK`
  (client-side discard of queued commands; server never holds unvalidated state).
  Nested TXN_BEGIN ⇒ `TXN_NESTED` error.
- **Resume tokens:** opaque server-issued bytes in READY; client reconnect (same
  transport class) sends RESUME{token}; server reattaches transactional/watch state iff
  token unexpired (default ttl 300 s, negotiated). Watch streams re-deliver from the
  token's epoch — no gap. Expired/unknown ⇒ `RESUME_EXPIRED`, session restarts fresh.
- **Keepalive:** PING/PONG both directions; default idle interval 30 s, 3 misses ⇒ dead
  (TCP keepalive alone is insufficient — ~2 h Linux default).
- **Cancellation:** CANCEL frame carries `{session_secret, target_request_id}` and MAY be
  sent on the same connection or a dedicated control connection; the server aborts the
  target request's in-memory work at the next safe point, replies `CANCELLED` for the
  target, ACKs everything already committed (partial commits stay committed — journal is
  the law). CANCEL on another session's secret ⇒ ignored + security log.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-5.1 | pipelining integrity | 1000 pipelined writes + interleaved reads | final DB state equals serial replay; all request_ids answered | integration |
| WPT-5.2 | txn atomicity | TXN of 3 commands, middle invalid | TXN_ROLLBACK semantics: none of the 3 applied (single LSN range absent); error names the failing command | integration |
| WPT-5.3 | resume continuity | subscribe watch, disconnect, 20 events accrue, reconnect with token | exactly those 20 events delivered in epoch order; no gap, no duplicate | integration |
| WPT-5.4 | resume expiry | token past ttl | `RESUME_EXPIRED`; fresh session works; server-side watch state GC'd | unit |
| WPT-5.5 | cancellation under load | long cursor fetch + CANCEL from second connection | fetch replies `CANCELLED` ≤ 100 ms; committed prefix intact; server healthy | integration |
| WPT-5.6 | dead client | drop TCP without BYE | server reclaims session after keepalive misses; lease/lock state consistent | integration |
| WPT-5.7 | churn through the pooler | every upstream connection lost at once, then a request and a watch's units | the client's connection stays and its request is answered on it; its watch delivers every unit since, in order, none twice, as a direct client's does; READY carried no credential and PARAMS no STARTTLS; a client that stopped answering is not resumed | integration |

## 6. Flow control (credit-based)

- Client grants credits: `{frames: u32, bytes: u64}` windows; server MUST NOT exceed
  granted window; client renews on consumption (WINDOW_UPDATE analog).
- Defaults: 64 frames / 8 MiB initial window, per direction. A starved server queues,
  never drops (backpressure, not loss).
- Watch events and cursor fetches share the session window; a slow watch consumer cannot
  starve foreground replies — watches MAY be suspended (`WATCH_PAUSED` notice) after the
  session buffer exceeds its sub-limit (default 4 MiB), resuming on credit renewal.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-6.1 | server honors window | grant 2-frame window, demand 100-frame cursor | exactly 2 frames in flight until renewal; zero buffer growth beyond window | integration |
| WPT-6.2 | slow consumer isolation | stalled watch consumer + active foreground query | foreground replies latency unchanged (p99 within noise); watch paused with notice, resumes after credits | integration |

## 7. Write commands

TLV tags per command (v1; each command = one atomic op unless inside TXN):

- `CREATE_NODE {graph, type_key, parent: node_ref?, initial_attrs: [attr,val][]}` →
  ACK `{node_id}` — containment/type validation per SPEC-01 §11.
- `DELETE_NODE {node, cascade: bool}` → ACK — `HAS_DEPENDENTS` without cascade (SPEC-01 §3).
- `LINK {src, dst, kind, params}` / `UNLINK {edge}` — R1–R3 checks; ACK `{edge_id}`.
- `ATTR_SET {node, attr, value}` — scalar/enum/record set; `NOT_APPENDABLE` for vector attrs.
- `ROW_APPEND {node, table_set, rows: [{cells: [attr,val][], k_skip: u32?}]}` — table_set
  row semantics (SPEC-01 §6); `k_skip` supports gap-preserving appends; batch of rows in
  one journal record.
- `CELLS_APPEND {node, attr, cells: [(k?, val)]}` — point append to one column. (The two
  commands' tags are DEC-32's, §12.32 j.)
- `ACTION {node, transition_key, payload?, actor_hint}` — SPEC-01 §9 semantics;
  `REQUIREMENTS_UNMET` lists failing rule keys (machine hint, UVFlow pattern).
- `GRANT {role, subject, target}` / `REVOKE` — journaled authorization mutations (SPEC-01 §14).

**Error frames:** `[u16 code][hint: utf8][detail_len: utf8/json]`. Codes (v1 registry,
closed): `AUTH_FAILED 0x0301 · FORBIDDEN 0x0302 · NOT_FOUND 0x0303 · ALREADY_EXISTS
0x0304 · INVALID_KEY 0x0305 · SCHEMA 0x0306 · INVALID_KIND_PARAMS 0x0307 · CYCLE 0x0308 ·
MULTI_PARENT 0x0309 · CONTAINMENT 0x030A · HAS_DEPENDENTS 0x030B · REQUIREMENTS_UNMET
0x030C · TERMINAL 0x030D · NOT_APPENDABLE 0x030E · NOT_MONOTONE 0x030F · R13_IN_USE
0x0310 · BACKWARD_RANK 0x0311 · ORDER_CONFLICT 0x0312 · TXN_NESTED 0x0313 · RESUME_EXPIRED
0x0314 · VERSION_MISMATCH 0x0315 · CAPABILITY_MISMATCH 0x0316 · FRAME_TOO_LARGE 0x0317 ·
CANCELLED 0x0318 · LIMIT_EXCEEDED 0x0319 · NO_OPEN_TXN 0x031A (§12.19, §12.23) · WRONG_PLANE
0x031B (§1, §12.41) · INTERNAL 0x03FF`.

**Hint law:** where a rejection has enumerable alternatives, the hint MUST list them
(`unknown evidence-kind` pattern): unknown type key ⇒ hint lists existing types (capped
50); REQUIREMENTS_UNMET ⇒ lists failing rule keys; CONTAINMENT ⇒ names expected parent
type. Agents branch on hints without extra roundtrips.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-7.1 | row append batch | ROW_APPEND of 1000 rows, 3 columns with gaps | column reads return exactly written cells; k alignment per SPEC-01 §6; one journal record (assert via LSN delta) | integration |
| WPT-7.2 | hint enumerability | LINK with unknown type key + REQUIREMENTS_UNMET case | hints list valid alternatives (≤50) / failing rule keys; client retries successfully using hint only | unit |
| WPT-7.3 | cascade guard | DELETE_NODE of parent, cascade=false, live children | `HAS_DEPENDENTS`; nothing deleted; with cascade=true → subtree removed, journal shows ordered DelVertex records | integration |
| WPT-7.4 | action error shape | ACTION with 2 unmet rules | `REQUIREMENTS_UNMET` + failing rule keys; after satisfying them, same command succeeds — no schema change needed | integration |
| WPT-7.5 | grant round trip | GRANT → subject writes → REVOKE → subject writes | allow, then deny; both journal entries carry subject+decision | integration |

## 8. Read commands and cursors

- `SNAPSHOT {graph?, subtree?, at_epoch?}` → DATA_ARROW: nodes+states+edges+scalars
  (consistent as of epoch; at_epoch enables time-travel reads ≤ current).
- `NODE_READ {node}` → ACK + inline TLV (scalars, record cells, vector head/tail preview).
- `CURSOR_OPEN {index: by_state | attr_presence | shared_key | type_scan, params, filter:
  predicate TLV, order, window}` → ACK `{cursor_id}`; `CURSOR_FETCH {cursor_id, budget}`
  → DATA_ARROW batches (`budget` bytes/rows); `CURSOR_CLOSE`. Idle cursor TTL 60 s
  (server-side GC, `CURSOR_EXPIRED` on fetch).
- `BLOCKERS {node}` → ACK: concrete blocker set (pending guards, active inhibitions,
  deadlines, unmet requirement rules with names) — the agent debugging primitive.
- `HISTORY {node, range}` → ACK: journal-derived event list for the node (state motions,
  attr writes, actions, with authors).
- `SCHEMA_PLAN {ops}` → ACK: SPEC-01 §16 dry-run report (no commit) — per op, with the R13
  rule and live reference of a refusal, beside the unchanged schema epoch (§12.33).
- `SCHEMA_TXN {ops}` → ACK `{schema_epoch}` — atomic; the first refusal's error, nothing applied (§12.33).

> The read plane's tag numbers, frame shapes and fetch rules are DEC-32's (§12.32);
> `SCHEMA_READ {at_epoch?}` → `DATA_ARROW` is DEC-27's (§12.27). The schema plane's op
> encoding is DEC-33's (§12.33), with `LINK`'s guard parameters.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-8.1 | snapshot consistency | concurrent writers during SNAPSHOT | returned graph is exactly some past epoch (no torn mix); epoch marker ≤ start | integration |
| WPT-8.2 | time travel | writes → snapshot at_epoch=older | older view exact; replay of *current* state unchanged after travel read | integration |
| WPT-8.3 | cursor pagination | 1M-cell column, fetch 8 MiB windows | all cells in order, no dup/loss, Arrow schema stable across batches | integration |
| WPT-8.4 | blockers truth | node blocked by guard+inhibition+unmet rule | BLOCKERS names all three precisely; after removing them, list empties | integration |
| WPT-8.5 | dry-run no-commit | SCHEMA_PLAN with destructive op | report rejects; catalog epoch unchanged; then commit path behaves identically to plan | unit |

## 9. Watches

`WATCH_SUB {subtree?, kinds: [state|attr|struct|action|enabled|timer], min_epoch}` → ACK
`{watch_id, current_epoch}`; `WATCH_EVENT {epoch, kind, node, delta}` frames follow,
strictly epoch-ordered, resumable by token (§5). Filters are server-side (pre-dispatch).
`WATCH_UNSUB` stops delivery. Event payload shapes are stable per kind and documented in
the MCP Surface Spec (agents consume these).

> What an `EVENT` refers to is DEC-35's (§12.34): flat, optional tags in the `0x0180` pool,
> pinned where the event is emitted (DEC-34). `delta` is reserved, never written.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-9.1 | ordering | 500 concurrent mutations on watched subtree | events strictly epoch-ascending; no loss (compare with journal-derived set) | integration |
| WPT-9.2 | filter correctness | kinds=[state] subscription | only state-kind events delivered; attr mutations absent | unit |
| WPT-9.3 | multi-client fairness | 5 subscribers, 1k events | each receives all 1k, order preserved, no cross-starvation (WPT-6.2 mechanism) | integration |

## 10. Configuration system (no hardcoded parameters — owner law)

**Law: every tunable is a config parameter.** No module may carry a business-relevant
constant: limits, windows, thresholds, TTLs, pool sizes, arena sizes — all live in the
host configuration with documented default, safety clamp (absolute min/max), unit and
description. Defaults come from **profiles**, never from code literals.

**One host config file** (same language as the policy table; format per §12.4) holding:

| Group | Parameters (non-exhaustive) |
|---|---|
| `network` | max_frame, credit windows, keepalive interval/misses, resume ttl, cursor idle ttl, session caps per subject, listen backlog |
| `auth` | policy table, failure cooldown, verifier file path, identity maps |
| `engine` | worklist batch depth, timer wheel tick granularity, stall grace period, propagation queue caps |
| `storage` | group-commit window, fsync mode, CRC block size, part target size, merge trigger (count/bytes), staging buffer sizes, arena budgets (structure/parts/sessions) |
| `resources` | worker threads, sequencer queue depth, merge thread pool, memory budget shares |
| `observability` | metrics exposition interval, log levels, slow-cursor trace threshold |

**Profiles:** predefined `dev` / `laptop` / `server` / `analytics` (vector-heavy: larger
part budgets and cursor windows) shipped as versioned config sets; **`latticedb config
autodetect`** generates a tuned set from host resources (CPU/RAM/disk class) — the
pgtune pattern. Performance per config set is measured via the admin metrics plane
(WPT-11.1), enabling evidence-based tuning.

**Strict validation:** unknown or misspelled parameter keys are **startup errors naming
the offending key** — silent fallback to defaults is forbidden (typos must never masquerade
as configuration). Hot-reload applies to a documented safe class (keepalive, cooldown,
metrics, log levels, credit caps); restart-required parameters are marked and applied only
at restart. Internally, code may hold *safety clamps* (documented absolute bounds) but MUST
read every default from config.

> A host config as a FILE of one's own — printed by `latticedb config show <profile>`, an
> annotated example in `examples/audit-log.toml` — and the generated Host (`latticedb
> init`: the file, the first database and subject, the auth files) are DEC-47's (§12.47)
> and DEC-46's (§12.46).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-10.1 | host clamps | client requests max_frame above host clamp | PARAMS returns clamped value; over-clamp frame closes connection | unit |
| WPT-10.2 | session cap | 65th concurrent session for one subject (cap 64) | rejected `LIMIT_EXCEEDED`; first 64 unaffected | integration |
| WPT-10.3 | no-hardcoded law | set every tunable to a legal extreme (tiny/large) | behavior identical (results, journal equivalence), only latency/throughput shift; zero result divergence | integration |
| WPT-10.4 | autodetect determinism | same host specs → generated config | byte-identical generated sets across runs; profiles differ on divergent hosts | unit |
| WPT-10.5 | strict validation | typo'd parameter key `keepaliev` | startup fails naming the key and section; no silent default applied | unit |
| WPT-10.6 | hot-reload classes | reload with changed keepalive + changed max_frame | keepalive applies to new traffic live; max_frame marked restart-required and unchanged until restart | integration |

## 11. Admin plane (gRPC/HTTP2, separate listener)

Services (proto3; full .proto in implementation repo, shapes fixed here):
- `Health` — liveness/readiness, compaction state, journal lag.
- `Metrics` — Prometheus exposition: op counters, LSN rate, worklist depth, lock
  contention, part counts, memory arenas.
- `SchemaAdmin` — `PlanSchemaTxn` (same engine as wire §8), `ReloadPolicyTable`,
  `ListSubjects`.
- `Storage` — compaction trigger/status, audit export streaming (phase v1.x).
Admin auth: dedicated subjects + mTLS; admin MAY read, but data-plane write semantics
are never exposed here.

> The listener, its configuration and its policy rule, what "compaction state" and "journal
> lag" report, and the wrong-plane code of WPT-1.2 are DEC-41's (§12.41).
>
> The backup's file form and its restore, and the audit export's file, are DEC-42's
> (§12.42); the streaming named above stays v1.x.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| WPT-11.1 | metrics truth | run known workload (100 writes) | op counters exact; LSN rate matches journal inspection | integration |
| WPT-11.2 | admin auth | data-plane subject calls SchemaAdmin | denied; admin subject required; both attempts logged | integration |

## 12. Micro-decisions (status)

1. **TLV payloads for commands, Arrow IPC for bulk reads** — CONFIRMED (no codegen
   dependency; self-describing; Arrow where volume lives).
2. **request_id correlation + reordered-ACK allowance with ORDER_CONFLICT guard** — CONFIRMED.
3. **Auto-commit default; explicit TXN frames for batches; rollback = client-side discard**
   — CONFIRMED.
4. **Config language: TOML** — CONFIRMED (owner accepted). One language for the entire
   host config (policy table + all tunables, §10); strict parse, order-preserving, zero-ambiguity.
5. **5-failure auth cooldown** — CONFIRMED.
6. **No hardcoded parameters; full configuration system with profiles + host autodetect**
   — CONFIRMED as owner law, implemented as §10 (supersedes the original fixed-limits table).
7. **Error-code registry + hint law** — CONFIRMED.
8. **Wire runtime: tokio, confined to the non-kernel crates** — CONFIRMED
   (2026-11-27, owner). `lattice-wire` (+ `lattice-admin` via tonic) own the tokio
   multi-threaded runtime; kernel crates expose blocking APIs only and must not depend
   on any async runtime (CI-enforced dependency check; ARCH §3). Session tasks hand
   parsed commands to the kernel via bounded queues at the sequencing point. Rationale:
   socket-facing concurrency (many cheap sessions, pipelining, credit windows) is
   tokio's exact workload, and its LTS backport program suits a database dependency;
   tonic (tokio-family) is already the admin gRPC stack, keeping one runtime family.
   io_uring stacks rejected for v1 — tokio-uring self-described "very young" upstream,
   glommio is a Linux-only thread-per-core executor (io_uring-only, memlock rlimits,
   kernel ≥ 5.8) that would impose its scheduler on the whole process — seam documented
   for post-v1 if latency evidence demands. Runtime worker counts are §10 `resources`
   parameters, disjoint from kernel thread pools.
9. **Global allocator: mimalloc by default, selectable at build time, tunables in §10
   config** — CONFIRMED (2026-11-27, owner). `#[global_allocator]` = mimalloc (feature
   `allocator-mimalloc`, default); `allocator-system` escape hatch for debug/ASan/valgrind
   builds; jemalloc not carried (one alternative allocator is enough — T-505 benchmark
   gate may revisit with metrics evidence). Rationale: free-list sharding + eager page
   purging target exactly long-running multithreaded servers; bounded worst-case;
   actively maintained upstream (v3 line, first-class Rust bindings). Mimalloc runtime
   options (purge delay, THP, huge/large pages, eager commit) surface as
   `resources.allocator.*` §10 parameters applied at startup — never via environment
   variables (upstream ignores env in elevated processes; strict-validation law applies).
   Allocator choice affects memory layout only: stored bytes stay D1–D4 deterministic.
   Allocator statistics exposed via the admin metrics plane.
10. **Read-side pins — DEC (2026-11-28, architect pair — proposed on the decision queue (BACKLOG), owner's go-ahead).** (a) The global epoch marker is the COMMIT LSN of the
    last committed txn a read saw; `at_epoch` takes such an LSN. (b) CASCADE delete removes
    the subtree's dependency edges in both directions and is refused `HAS_DEPENDENTS` while
    any node outside the subtree holds a `node_ref` into it. (c) One explicit txn per
    database in v1: its commands run on a private copy of the state; commit is refused
    `ORDER_CONFLICT` when another writer changed the database meanwhile; a failing command
    aborts the txn. (d) Record too large for the journal ⇒ `LIMIT_EXCEEDED`, nothing written.
11. **Cursor codes — DEC (2026-11-28, architect pair — proposed on the decision queue (BACKLOG), owner's go-ahead).** An unknown or idle-expired cursor is `NOT_FOUND` with an
    "expired" hint; a malformed cursor request is `INVALID_KEY`. No code outside the §7
    registry is emitted.
12. **`shared_key` cursor — DEC (2026-11-28, architect pair — owner's go-ahead on queue items 1–4, SQ-13).** It is the key-aligned cursor over vectors
    that share a KeyType: parameters `key_type` (selects every node whose type declares it),
    an optional attribute list (default: the vector attributes effective for those nodes),
    a node scope (`node` | `subtree` | every node of the key type), a filter, and `order`
    (`asc` by `(node_id, k)` only in v1). It returns, per `k`, the cells of all selected
    vectors. Several nodes sharing a KeyType — including a chain of sibling segments — are
    combined in `(node_id, k)` order.
13. **Read shapes — DEC (2026-11-29, architect pair — researched on the T-315 pass (BACKLOG SQ-33), owner's go-ahead).** (a) *Order.* Every cursor kind returns ONE
    ascending `(node_id, k)` sequence over every graph. v1 has no `order` field: a
    `CURSOR_OPEN` that carries one is `INVALID_KEY` ("only ascending exists in v1"); the
    field is reserved for a minor version. (b) *Window.* `window` is a SIZE, as §6 and §10
    use the word: `CURSOR_OPEN.window = {rows?, bytes?}` is the largest page the cursor
    returns, defaulting to the profile's cursor window (§10 `network`). `CURSOR_FETCH.budget`
    is the per-fetch allowance — what the client's credits permit now: omitted → the
    window; larger than the window → `LIMIT_EXCEEDED`, never a silent clamp. (c) *Arrow
    fields* (nullable unless marked): `node_id` UInt32 (not null) · `k` UInt64 (not null) ·
    Bool → Boolean · I64 → Int64 · F64 → Float64 · Decimal(p,s) → Decimal128(p,s) · String →
    Utf8 · Bytes → Binary · Timestamp → Timestamp(Microsecond, no timezone) · Duration →
    Duration(Microsecond) · NodeRef → UInt32 · enum → Dictionary<UInt8, Utf8> whose
    dictionary is the enum type's values in declaration order (a cell stores the dictionary
    index) · record → Struct of its fields in declaration order (SPEC-01 DEC-02), each with
    its own validity. A column batch is `node_id`, `k`, one field per attribute; a
    `shared_key` batch is `node_id`, `k`, one field per selected attribute in the cursor's
    column order, absent = null; a snapshot is three record batches in one DATA_ARROW frame
    — nodes, edges, scalars — keyed by `node_id`. Schema metadata: `latticedb.kind`,
    `latticedb.key_type`. LSN is not a wire column in v1 (it stays in the kernel API; a minor
    version may add it). The kernel already returns these shapes
    (`lattice_tx::{Batch, AlignedBatch, GraphView}`); the wire encoding is T-319, the
    payloads T-406.
14. **Cursor kernels — DEC (2026-11-29, architect pair — found on the T-315 research pass (BACKLOG SQ-54), owner's go-ahead).** The closed kernel set (MANIFEST P14, D-10.4) gets its
    request surface: `CURSOR_OPEN` and MCP `query` (SPEC-04 §4) take an optional `kernel` —
    `latest_per_node` (the cell with the greatest `k` per node), `top_k {k, direction:
    greatest | least}` (the k greatest / least cells per node), `aggregate {fn: sum | avg |
    min | max | count | first | latest}` (one value per node) — over the same batches;
    omitted = `scan` + `filter`, as today. Additive (a minor version).
    `graph_snapshot.cells_head` (SPEC-04 §4) is `latest_per_node` with a preview size.
    Implementation: T-321.
15. **Subjects and verifiers — DEC (2026-11-29, architect pair — researched on the T-316 re-read (BACKLOG SQ-22), owner's go-ahead).** Subjects are created OUT OF BAND, by
    the Host operator through the CLI on the host (`latticedb-cli user
    create|passwd|drop|list`, on `auth.verifier_path`) — never over the data plane and
    never on the admin plane, which only lists them (§11; the PostgreSQL `CREATE ROLE`
    precedent). The secrets file is TOML (§12.4), one table per subject, file mode 0600:
    ```toml
    [subjects.alice]
    scram_sha_256 = "SCRAM-SHA-256$4096:<salt b64>$<StoredKey b64>:<ServerKey b64>"
    ```
    The verifier string is the one PostgreSQL and libpq exchange (RFC 5802 §9 StoredKey
    and ServerKey; RFC 7677's fixed 4096 iterations — a protocol constant, not a
    tunable). A fresh salt on every `create` and `passwd`; the file is replaced by write
    → fsync → atomic rename; the server refuses a secrets file readable by group or
    other. The password is read from the tty or stdin, never from an argument. One
    parser and one writer in `lattice-wire`, golden-tested: the listener loads exactly
    what the CLI writes. `user drop` is refused `HAS_DEPENDENTS` while the database
    named on the command line holds a grant for the subject — REVOKE first. Audit:
    `security.subject_created`, `security.subject_password_changed`,
    `security.subject_dropped` (subject name and file path; never a verifier). Library
    mode stays `trust`: the CLI's database commands run as the trusted host subject,
    and `--subject` names only the author recorded in `ACTION` records (default
    `host`, a constant — never a value derived from the host, D4).
16. **The CLI in library mode — DEC (2026-11-29, architect pair — researched on the T-316 re-read (BACKLOG SQ-31, SQ-55), owner's go-ahead).** ARCHITECTURE §2's
    "ops and smoke tests; library mode + wire mode" takes this shape. *Binaries:*
    `latticedb` is the Host (config; `serve` with the listeners) — `latticedb config
    validate|autodetect` (§10 names `config autodetect`); `latticedb-cli` drives a
    database. *Invocation:* one-shot (`latticedb-cli --host <dir> --db <key> <command>`
    opens, runs, closes) and script (`latticedb-cli … script <file|->`: one open, one
    session, one line per command — the library-mode analogue of a session). A script
    has NO control flow — no variables, loops or conditionals (MANIFEST §4 "no migration
    DSL" binds it too). *Verbs, one per registry entry:* ops `create`, `status`,
    `verify`, `checkpoint`, `reindex`; schema `schema plan`, `schema apply`,
    `schema bundle install`, `schema bundle list`, `schema dump` (SPEC-01 §16–§17);
    the §7 write commands (`create-node`, `delete-node`, `link`, `unlink`, `set-attr`,
    `append-rows`, `append-cells`, `action`, `grant`, `revoke`); `txn
    begin|commit|rollback` (§5; scripts only — one process is one session); the §8 reads
    (`snapshot`, `read-node`, `cursor`, `blockers`, `history`) — a one-shot `cursor`
    opens, drains every page in `(node_id, k)` order and closes, `cursor
    open|fetch|close` by id exist in scripts; `watch` (§9 — in library mode a drain of
    the retained event buffer from an LSN; the long-running subscription is the wire's);
    `user …` (§12.15). *Ops*, as built with the registry (ARCHITECTURE §4, T-322):
    `database create|list|drop|status` — a database is addressed by key under a Host
    directory — plus `checkpoint`, `reindex`, `status` and `verify` (replay identity:
    two fresh copies must digest the same, SPEC-03 D2). *Schema files:* one op per
    SPEC-01 §16 line, no control flow, types resolved against the catalog as the file
    builds it. *Output:* aligned text by default and ONE machine form,
    `--format json` = JSON Lines, one object per record, carrying the fields of §12.13
    (c) plus the LSN; data on stdout, diagnostics on stderr. *Exit status:* 0 ok · 1
    refused (stderr: `CODE: hint — detail`, a §7 registry name) · 2 usage · 3 I/O or
    internal. *Grammar:* the textual forms — value literals resolved against the
    attribute's declared type, rows, schema-op lines — are code-owned by one parser
    module with a golden test, documented in `--help` and `docs/CLI.md`; this DEC pins
    the verb set and the output forms.
17. **A state-locked write — DEC (2026-11-30, architect pair — found T-313 (BACKLOG
    SQ-10), owner's go-ahead).** A write to an attribute the node's state locks is
    `FORBIDDEN`; the hint says why — "state lock: `<attr>` is not writable while the node
    is in state `<state>`". No dedicated code. **Registry discipline (owner):** one code
    per KIND of failure, and the hint always carries the specific reason — so
    near-synonyms of an existing code are not added (the §12.11 precedent: `NOT_FOUND` +
    hint). A new code needs a kind of failure nothing existing describes — one a client
    must branch on.
18. **Authorization — DEC (2026-12-01, architect pair — `docs/ACCESS-CONTROL.md` §5.2, §5.4 j, §5.7, §9 D4/D7/D8, the owner's approval).** (a) *Subjects.* The library-mode host is TRUSTED (the `trust` method, §4): it holds every scope in its ceiling database-wide and is never checked against catalog grants; every wire session is GRANT-CHECKED — for a resource `r` and a scope `s`, allowed = `s` in the session ceiling AND some grant of the subject covers `r` with a role holding `s`. (b) *Naming an uncovered node* — `NODE_READ`, `BLOCKERS`, `HISTORY`, a named `subtree:X` / graph scope, a watch on a subtree — is `FORBIDDEN` with a hint naming the node and the missing scope, never an empty answer (an id-existence oracle on sequential ids is accepted: `node_ref` values inside any grant already name nodes outside it). Cursors, snapshots and watches are FILTERED to the covered nodes; an unscoped read is the union of what the subject may read and may be empty. (c) *Cost:* the check is an ancestor walk of the containment tree at the sequencing point — O(depth × grants) per touched node; a derived covering view only if a profile demands it.
19. **The control-plane wire contract — DEC (2026-12-01, architect pair — BACKLOG SQ-04, SQ-32; the owner's approval of option (a)).** The frame-type registry, as the code has carried it since T-301 and as it is binding from here: control `HELLO 0x01 · PARAMS 0x02 · AUTH 0x03 · READY 0x05 · PING 0x06 · PONG 0x07 · CANCEL 0x08 · BYE 0x09 · ERROR 0x0A · RESUME 0x0B · WINDOW_UPDATE 0x0C`; transactions `TXN_BEGIN 0x10 · TXN_COMMIT 0x11 · TXN_ROLLBACK 0x12`; writes 0x20–0x29 and reads 0x30–0x38 as §7–§8 number them; replies `ACK 0x40 · DATA_ARROW 0x41 · EVENT 0x42`; watches `WATCH_SUB 0x50 · WATCH_UNSUB 0x51`. `0x04` is reserved (the AUTH continuation, should SCRAM ever need one). The control-plane TLV tags: `0x0001 request_id (u64)` — on every request and every reply; `0x0002 database (string)`; `0x0010 protocol_version (u32)`; `0x0011 capabilities (u64)`; `0x0012 max_frame (u64)`; `0x0020 credit (u32)`; `0x0021 session_secret (bytes)`; `0x0022 resume_token (bytes)`; `0x0030 nonce (u64)`. Seven points, each as the listener (T-319) must build it: (1) `HELLO {protocol_version, capabilities, max_frame, database}` — the `database` is what the policy table (§4) matches on; without it the connection is refused before AUTH. (2) *Credit renewal:* `WINDOW_UPDATE {credit}` — `0x0C` — from either side, at any time after READY; it ADDS to the receiver's allowance; a client that never sends it is stopped after the credit READY granted (the §6 default), so an SDK MUST send it. (3) `READY` carries `session_secret` (§5); `CANCEL` carries it and the server refuses a CANCEL whose secret does not match the session. (4) `ERROR` is `[u16 code][hint: utf8][detail: utf8]` with `request_id` — the §7 registry code, for EVERY refusal, `TXN_NESTED`, `NO_OPEN_TXN`, `VERSION_MISMATCH` and `CAPABILITY_MISMATCH` included; nothing is signalled only by closing the connection. (5) `TXN_BEGIN` carries `request_id` and is answered by `ACK` or `ERROR`. (6) `PING`/`PONG` are TLV frames — `request_id` and a `nonce` the PONG echoes — never a raw integer. (7) The write and read tags of §7–§8 stay code-owned until SQ-32 is decided (golden tests keep them); the control-plane numbers above are the contract.
20. **PROXY v2 follows the upstream byte order — DEC (2026-12-01, architect pair — BACKLOG SQ-05; the owner's approval of option (a)).** §2's "little-endian everywhere" governs LatticeDB's own framing. The PROXY v2 header is an EXTERNAL protocol on the MANIFEST §6 path (L4 load balancer → Host) and is parsed as its specification defines it (haproxy.org `proxy-protocol.txt`): the 16-bit length in network byte order; TLV extensions after the address block are part of that length and are skipped; `LOCAL` (0x20) health-check connections are accepted and report no peer address. FIXED in T-302's parser the same day (it had read the length little-endian and refused every standard sender).
21. **Watch delivery is bounded by credit, never by a ring — DEC (2026-12-01, architect pair — BACKLOG SQ-30; the owner's approval of option (a)).** §6's "queues, never drops" holds literally: each subscriber's events are held in a per-subscriber queue whose size is the subscriber's credit window (§6; the initial credit is granted in READY and renewed with `WINDOW_UPDATE`); a subscriber that stops renewing stalls its own delivery — nothing of its events is dropped while credit remains — and never another's. The kernel's event buffer remains what it is today, a bounded resume cache for `WATCH_SUB {min_epoch}` and re-subscription by token (§9); a subscriber that falls behind the cache is told so (`RESUME_EXPIRED`, §12.11), never silently truncated. Implementation: T-319 (the listener owns the queues).

22. **The registries — DEC (2026-12-01, architect pair — BACKLOG SQ-32; the owner's approval of option (c)).** The test for "does a number need a spec" is whether a reader exists outside this repository. *Wire tags are the spec's:* every TLV tag a frame carries is pinned here and kept in step by one golden test (`lattice-wire` registry_golden) — the §7 write tags as the code has carried them: `0x0001 request_id · 0x0010 graph · 0x0011 type_key · 0x0012 parent · 0x0013 initial_attrs · 0x0020 node · 0x0021 cascade · 0x0030 src · 0x0031 dst · 0x0032 kind · 0x0033 edge_id · 0x0034 aux (LINK's params, u32; absent = none) · 0x0040 attr · 0x0041 k · 0x0042 value · 0x0050 transition · 0x0051 actor_hint · 0x0052 payload · 0x00A0 grant_role · 0x00A1 grant_subject · 0x00A2 grant_target` (`database` | `graph:<key>` | `node:<id>`); the read plane's tags are provisional in the `0x0060–0x006F` block as the wire crate carries them and are pinned by T-406's decision. *The inline value codec is the spec's:* `[type byte][bytes]`, little-endian, `1` bool (one byte) · `2` i64 (eight) · `3` f64 (eight) · `5` string (utf8, the rest); `10` the enum's index (DEC-32 e, with `4` and `6`–`9` and `11`); every other byte, an empty value, a short fixed field and non-utf8 are `INVALID_KEY` — never a default. One decoder (`lattice_wire::value`). *The journal's byte layouts stay code-owned:* its record kinds and fields are SPEC-03's (its DECs name them); the encoding lives in `lattice_tx::records` with a mandatory golden file — a layout change is additive and lands with a new golden file, the format version moving only for a non-additive change. **Registry law:** a new wire tag or code is a row of §12.23 by DEC; no number is ever reused across frame types except the seven §12.19 shares (`request_id`, and the handshake, session and ping tags numbered before the write tags existed); the error-code registry is the kernel's alone — `read_codes` and `watch_codes` (which collided with `TXN_NESTED`…`CANCELLED` on six numbers) are retired, cursor and watch refusals answering `NOT_FOUND` / `INVALID_KEY` / `CAPABILITY_MISMATCH` per §12.11 and §12.18.

23. **The remaining control tags, the audit, the reservations, RESUME — DEC (2026-12-01, architect pair — BACKLOG SQ-64; the owner's approval of option (a) with reservations, and of (b) for RESUME).** *Tag numbers are scoped per frame type:* an AUTH frame's `0x0080` is `auth_method`, a write frame's `0x0040` is `attr`; outside §12.19's seven shares no two families share a number, so an SDK holds one enum. The control plane, as the listener carries it: core `0x0001 request_id · 0x0002 database · 0x0003 error_code (u16) · 0x0004 error_hint · 0x0005 error_detail · 0x0006 resume_token_ttl_s (PARAMS, u64)`; handshake `0x0010 protocol_version · 0x0011 capabilities · 0x0012 max_frame`; session `0x0020 credit (u32) · 0x0021 session_secret · 0x0022 resume_token · 0x0023 credit_bytes (u64) · 0x0024 session_id (u64)`; ping `0x0030 nonce`; AUTH `0x0080 auth_method (uds_peer | scram_sha_256) · 0x0081 auth_step (1 client-first, 2 server-first / client-final, 3 server-final) · 0x0082 auth_data`; replies `0x0090 node (u32) · 0x0091 edge_id (u64) · 0x0092 first_lsn · 0x0093 last_lsn · 0x0094 state (ACTION's ACK)`. Watches: `0x0070 watch_id · 0x0071 current_epoch · 0x0072 subtree (u32) · 0x0073 kinds (u64 bitmask, 1 << kind, 0 = every kind) · 0x0074 min_epoch · 0x0075 event_epoch · 0x0076 event_kind (u8) · 0x0077 event_node (u32) · 0x0078 event_delta — RESERVED (ED-46) · 0x0079 event_transition · 0x007A event_enabled (u8)`. **`credit_bytes` is required beside `credit` wherever credit is granted or renewed** (§6's window is `{frames, bytes}`); a WINDOW_UPDATE without it renews frames only. **Codes:** `NO_OPEN_TXN = 0x031A` (§12.19 (4) names it). **The audit — what moved before pinning, nothing having shipped:** the listener's watch tags `0x0054–0x0059` → the wire crate's `0x0070` block (two code-owned sets existed; the older, complete one stays); AUTH `0x0040–0x0042` → `0x0080–0x0082`, reply tags `0x0050–0x0054` → `0x0090–0x0094`, grants `0x0060–0x0062` → `0x00A0–0x00A2` (no cross-family overlap); `resume_token_ttl_s` `0x0013` → `0x0006`. **Weak reservations (a pool lapses if its feature leaves v1; numbering inside a pool is its own DEC's):** `0x0060–0x006F` the read plane (provisional, T-406); `0x0080–0x008F` AUTH; `0x0090–0x009F` replies; `0x00A0–0x00AF` authorization; `0x00B0–0x00FF` free below the pools; `0x0100–0x010F` TLS at origin (STARTTLS, channel binding for `scram_plus` — T-402); `0x0110–0x011F` Arrow payload metadata and compression frames (T-406); `0x0120–0x013F` the schema plane over the wire (SCHEMA_PLAN / SCHEMA_TXN — op kinds and their fields, the largest family); `0x0140–0x014F` cursor kernels and windows (§12.13–§12.14); `0x0150–0x015F` BLOCKERS / HISTORY result shapes; `0x0160–0x016F` the pooler's identity translation (T-405); `0x0170–0x017F` data-plane notices (§6's `WATCH_PAUSED` — unnumbered until WPT-6.2 is built); `0x0180–0x018F` the references an EVENT frame carries (§12.34, DEC-35); `0x0190–0x01FF` never handed out without a DEC. Frame types: `0x04` stays reserved (§12.19); `0x52` — §2's table lists `WATCH_EVENT` there while the reply is `EVENT 0x42` — stays unused; `0x60–0xFF` has no planned family. Event kinds: bit 5 `timer` is reserved (§9's list); record kinds ≥ 16 and codes ≥ `0x031B` by DEC only. **RESUME (§3, §5):** the client sends `RESUME {request_id, resume_token}` between PARAMS and AUTH — the only placement where READY still follows AUTH directly for a fresh client; confirmed by the owner 2026-12-01 — and the server evaluates it once AUTH has admitted the connection (§4: the policy runs once per connection; a reconnect is a new connection). A token the server still holds, offered by its own subject over the same transport class, reattaches the session: the same `session_id`, a fresh `session_secret`, a fresh single-use token in the READY, the watches rewound to what the connection SENT (whole units — a unit that was cut is delivered again), an open explicit txn still open; a resumable session keeps its place under the session cap until it is reattached or its TTL passes (the listener's clock, checked whenever the table is touched). Any other offer — unknown, expired, another subject's, another transport's, spent — is the same `RESUME_EXPIRED`, byte for byte, followed by a fresh READY: the session restarts fresh. A connection that ended by BYE is gone; one that ended otherwise is resumable; without the RESUME capability no token is issued and a disconnect ends the session. **§12.21, read exactly:** a subscriber whose window cannot hold the next unit whole STALLS — the watch keeps its place, nothing is dropped — and continues when credit comes; it is told (`RESUME_EXPIRED`, the watch named) only when the kernel's cache no longer holds its place. The cache's floor is `Kernel::watch_cache_floor`: nothing at or before the LSN the buffer started from was ever held, and after the first drop only the oldest held event's predecessor is a complete starting point; LSN gaps between units are not losses.

24. **Session tasks are threads until a trigger — DEC (2026-12-01, architect pair — BACKLOG SQ-65; the owner's decision; amends §12.8 for the data-plane listener).** §12.8 chose tokio for the wire crate. The target applications are services using LatticeDB as an internal database, not a public database with external users: the session counts that justified async are not the v1 target, and no async runtime is in the workspace. The listener's session tasks are therefore threads — one per connection over blocking I/O, the kernel behind its bounded queue — and an event for an idle connection arrived at its next request or keepalive tick until a wakeup was added — it landed with T-319 the same day: the kernel thread writes the connection's wakeup pipe whenever it pushes events for it, and a begun frame is never cut by a keepalive tick (it has the keepalive budget to complete). **The model is host configuration, not a product feature:** when the second model exists it is a value of the same `network` parameter (§10) — `threads` today, a runtime tomorrow. **The trigger:** a profile's session target (to be written into the profiles — none exists today) that threads cannot carry, or QUIC un-reserved; multitenancy may reach it even for an internal database. When it fires, §12.8 stands again for the data plane; the kernel crates stay runtime-free either way (ARCH §8, §3).

25. **TLS at origin — DEC (2026-12-01, architect pair — BACKLOG SQ-34; the owner's approval of the recommendation, `STARTTLS = 0x0D` named).** `STARTTLS` is frame type `0x0D` (the control block; `0x04` stays reserved as §12.19 says). The client sends it after PARAMS on a TCP listener, never on UDS (§3: the library and UDS skip it); the server answers nothing — the TLS handshake follows the frame at once — and a `STARTTLS` on a UDS listener, or after AUTH, is `CAPABILITY_MISMATCH`. A listener's policy decides whether plaintext is admitted at all (§4's `tls_state`): where every matching rule requires TLS, a connection that sends AUTH before `STARTTLS` is refused there. The implementation is **rustls** — pure Rust, no system OpenSSL, and it runs on blocking sockets, so §12.24's threads hold until its trigger: TLS 1.2 minimum, 1.3 preferred (§3 as written). Certificates: `auth.tls_cert_file`, `auth.tls_key_file`, `auth.tls_ca_file` — PEM paths in the host config (§10), restart-required. A policy table with a rule under `verify_ca` or `verify_full` requires `tls_ca_file`; a missing file is a startup error naming the key, never a fall-back to a weaker state. The client certificate's identity (CN or SAN URI) reaches the policy table through `authenticate_cert` (§4). ALPN: `h2` on the admin listener only; the data plane negotiates none — its framing is its own. PROXY v2 (§12.20) is read before HELLO on a listener with `proxy_protocol`, under TLS or plaintext alike, and the peer address it names is the connection's `source` (§12.23). Implementation: T-402.

26. **Session targets per profile — DEC (2026-12-01, architect pair — BACKLOG SQ-65's trigger; the owner's approval of (a)).** `network.session_target` is a host parameter (§10), restart-required, in every profile: `dev` 64, `laptop` 256, `server` 2 048, `analytics` 512 — the order of magnitude a service's internal database needs, not a public database's. §12.24's trigger reads: a profile whose target exceeds 4 096 needs a runtime. Under the threads model — the only one today — the Host refuses at start to serve such a profile, naming §12.24; it never serves below the profile's target silently. (A utilisation-based trigger may be added by DEC; this one needs none.)

27. **`SCHEMA_READ` is a wire read — DEC (2026-12-01, architect pair — BACKLOG SQ-36; the owner's approval of (a)).** Reading the catalog crosses the wire like every other read: `SCHEMA_READ` is frame type `0x39` (the read block), answered by `DATA_ARROW` carrying the catalog's tables — graphs, node types with their sets and state models, attributes, transitions with their requirements, actors and timing, rules, roles — as of the current epoch or `at_epoch`, filtered to the graphs the subject holds a grant for (a database-wide grant sees all; §12.18's rule for reads). Its TLV tags are the read plane's, in the `0x0060–0x006F` pool, pinned with the rest of that pool by T-406's decision. The MCP gateway (T-312) stays a protocol client (P12): it never opens a database in library mode.

28. **Backup, audit export and the pooler's v1 — DEC (2026-12-01, architect pair — BACKLOG SQ-39, SQ-38; the owner's approvals of (a) and of (a) with (c) at v1.x).** *Backup (SQ-39):* a full backup is one checkpoint followed by a copy of the database's file set — consistent because parts are immutable and the MANIFEST swap is atomic — plus every journal segment sealed after that checkpoint, which makes a restore a point-in-time one. The copy carries a manifest of its files with their CRCs; its file form is code-owned with a golden file (§12.22's regime). A restore opens the copy under SPEC-03 §8's rules and runs `verify`: "segment export → reimport verify" (SFT-6.3) is exactly that. *Audit export:* JSON Lines, one record per event of the `security` channel (ARCHITECTURE §12: subject, source, method, outcome — never a secret), a versioned header line first; reimport verifies count and digest. Implementation: T-407 (the seed), T-503 (complete). *Pooler v1 (SQ-38):* the first-party pooler is a churn absorber. It terminates TLS for its clients, forwards HELLO, PARAMS, RESUME and the AUTH exchange verbatim, and binds each authenticated client to one upstream connection; when an upstream connection is lost the client's connection stays and the pooler resumes the session by its token on a fresh one (§12.23), authenticating that connection by the host-issued credential of §12.38 — BL-04, which this makes v1's (SQ-72). It pools across subjects in no way: every upstream session is the client's own subject, grant-checked as always (§12.18), and no credential lives in the pooler. Identity translation by a pooler token upstream is v1.x (BACKLOG BL-04). Implementation: T-405, in Rust (ARCHITECTURE §3).

29. **The identity map file — DEC (2026-12-01, architect pair — delegated under AGENTS rule 14; BACKLOG SQ-67).** §4 names the host map files ("UDS peer-cred map", "the identity map file (CN or SAN URI → subject)") and §10 gives `auth.identity_map_path`, but no form was written. It is TOML, the host config's language: a `[uds]` table whose keys name a UDS peer's kernel credentials and whose values are subjects — `"1000" = "alice"` by uid (every process of that user), `"1001:4242" = "bob"` by `uid:pid` (that process alone; the exact entry wins) — and a `[certs]` table whose keys are a client certificate's CN or SAN URI (`"alice" = "svc_alice"`). Strict: an unknown table, a `[uds]` key that is not a uid or a `uid:pid`, or an empty subject is a startup error naming the file (§10's law). The engine's cooldown and threshold come from the config as §10 says — `auth.failure_cooldown_ms` (hot-reloadable, already listed) and `auth.failure_threshold` (restart-required; §4's 5): a cooldown lasts its configured time on the engine's monotonic clock and then the source starts over, its failure count with it (until now a cooldown never ended — ED-44).

30. **A failed command ends the explicit txn — DEC (2026-12-01, architect pair — delegated under AGENTS rule 14; T-320's WPT-5.2 over live sockets, ED-13).** §5 gives a txn one outcome per command class and WPT-5.2 says "TXN of 3 commands, middle invalid → none of the 3 applied". A client pipelines; so the server's rule is: when a command inside an explicit txn fails, the txn is aborted at once (the kernel ends it; a command that fails before the kernel sees it ends it just the same) and **stays ended until the client's TXN_ROLLBACK or TXN_COMMIT**: every write command behind the failure is refused `NO_OPEN_TXN` with a hint naming the request that aborted the txn — it does not run on its own as an auto-commit — and so is a TXN_BEGIN. TXN_ROLLBACK is acknowledged (nothing was applied); TXN_COMMIT is refused `NO_OPEN_TXN`, "nothing was committed". After either, the session transacts as usual. The LSN range of the aborted txn is absent from the journal, as the row demands.

31. **What T-402 found TLS needed written down — DEC (2026-12-02, architect pair — delegated under AGENTS rule 14; found on T-402, reported to the owner).** Four readings, each from the contract as it stands. *(a) STARTTLS's place and grant.* DEC-25's "after PARAMS" governs where §3's drawing and MANIFEST §6's sketch put STARTTLS between HELLO and PARAMS: the order is HELLO → PARAMS → STARTTLS → [RESUME] → AUTH, and those two drawings are amended. The reason is the one §3 gives capabilities — "both MUST NOT use unset capabilities": the registry gains **`STARTTLS(7)`**; the server sets it in PARAMS iff its TCP listener carries a certificate (`auth.tls_cert_file`), the client sets it in HELLO to say it will send STARTTLS. A STARTTLS the server did not grant — no certificate, HELLO without the bit, a UDS listener, a connection that already carries TLS, anything after AUTH — is `CAPABILITY_MISMATCH` naming STARTTLS; and a client that asked for the capability and did not get it MUST close rather than authenticate in plaintext — that is the downgrade guard. HELLO and PARAMS travel in plaintext; nothing in them is a secret (RESUME's token and AUTH travel inside TLS). *(b) A rule's `tls_state` is the connection's minimum.* `any` asks nothing; `none` asks for plaintext; `require` and `verify_ca` are satisfied by a connection that carries more than they ask — a client certificate does not fail a rule that wanted TLS only; `verify_full` only a `client_cert` session. *(c) Channel binding.* `scram_sha_256_plus` takes only a client whose gs2 flag is `p=tls-server-end-point` (RFC 5929), on a connection under STARTTLS; on a connection without TLS there is no channel to bind, so the flag is refused whatever the rule; a plain `scram_sha_256` rule takes a binding client. Clients under STARTTLS offer the binding always. A refusal is the generic `AUTH_FAILED`. *(d) PROXY v2 live.* `network.proxy_protocol` is the TCP listener's (the UDS socket is local by construction). With it the header is the connection's first bytes and the address it names — without its port, as a direct connection's — is the `source` for the policy table and the cooldown; a connection that is not a header closes before any frame, and the log says so. Without it the signature is §3's footgun: the listener peeks — never reads — the first bytes and closes at once on `0D 0A`, logging `PROXY_V2_UNEXPECTED`. The peek is positional by necessity: `0D` is also STARTTLS's type byte (DEC-25), and a connection's first frame is HELLO (`01`), which never begins `0D 0A`. Implementation: T-402. **(c) 2026-12-02, the owner confirmed (a) and asked for the sketch corrected:** §3's drawing now shows STARTTLS after PARAMS, with RESUME after it; it had shown STARTTLS between HELLO and PARAMS, with a pointer here.

32. **The read plane's numbers and shapes — DEC (2026-12-02, architect pair — delegated under AGENTS rule 14; T-406; what DEC-22 left provisional; owner-confirmed the same day, SQ-69).** *Tag numbers are scoped per family (§12.23), and every list is `[u32 count]` then `[u32 len][bytes]` an item.* *(a) The read plane, `0x0060–0x006F`, requests and inline replies:* `0x0060 at_epoch (u64: SNAPSHOT, SCHEMA_READ) · 0x0061 cursor_id (u64) · 0x0062 graph (string) · 0x0063 subtree (u32: a root) · 0x0064 node (u32) · 0x0065 attr (string) · 0x0066 key_type · 0x0067 attrs (list<string>) · 0x0068 index (u8: 0 by_state, 1 attr_presence, 2 shared_key, 3 type_scan, 4 set_presence) · 0x0069 state · 0x006A type_key · 0x006B set_key · 0x006C scope (u8: 0 key_type, 1 subtree, 2 node) · 0x006D order — RESERVED, and a request that carries it is `INVALID_KEY` (§12.13 a) · 0x006E k_from · 0x006F k_to (u64, inclusive; the two ends come together)`. A column cursor names its column with `attr` and takes ONE node set — an index with its parameters, or a subtree, or a graph; both an index and a scope is `INVALID_KEY`. *(b) What a cursor adds, `0x0140–0x014F`:* `0x0140 window_rows (u32) · 0x0141 window_bytes (u64) · 0x0142 budget_rows (u32) · 0x0143 budget_bytes (u64) · 0x0144 kernel (u8: 1 latest_per_node, 2 top_k, 3 aggregate) · 0x0145 kernel_k (u32) · 0x0146 kernel_direction (u8: 0 greatest, 1 least) · 0x0147 kernel_fn (string) · 0x0148 value_from · 0x0149 value_to (inline values; on the column, or on the attribute `attr` names) · 0x014A value_ranges (list of entries `{attr, value_from, value_to}` — a `shared_key` cursor's range per attribute)`. *(c) BLOCKERS and HISTORY, `0x0150–0x015F`:* `0x0150 range_from · 0x0151 range_to (u64: HISTORY's LSN range, inclusive; omitted: everything) · 0x0152 entry (list: one a row) · 0x0153 kind · 0x0154 transition (a blocker's, when it names one) · 0x0155 detail · 0x0156 lsn (an event's) · 0x0157 author (an action's)`. *(d) NODE_READ's reply, `0x00B0–0x00BF`:* the node's row (`node`, `graph`, `type_key`, `state`, `0x00BB parent`) and `0x00B0 scalars` — a list of entries `{attr, 0x00B4 value}` — and `0x00B1 vectors` — a list of entries `{attr, 0x00B5 count, 0x00B6 first_k, 0x00B7 last_k, 0x00B8 head, 0x00B9 tail}`, `head` and `tail` lists of entries `{0x00BA k, value}`. *(e) A `DATA_ARROW` frame* is `[u32 header_len][TLV header][[u32 len][Arrow IPC stream]…]`: the header is the reply's control fields — always `request_id`, then `0x0110 epoch` (SNAPSHOT, SCHEMA_READ: the COMMIT LSN the read saw — DEC-10 a), `0x0111 remaining` (u8: rows wait in the cursor), `0x0112 more` (u8: this fetch has more frames), `0x0113 schema_epoch` (SCHEMA_READ). Each stream is in the stream format with ONE schema. A cursor page is one stream of one batch; a snapshot is three — nodes, edges, scalars; a schema read is one per catalog table, each named in its schema's metadata (`latticedb.table`), in this order and only with rows: graphs, key_types, enums, records, attributes, sets, groups, state_models, transitions, node_types, indices, rules, roles, grants. *(f) The Arrow shapes* (§12.13 c's fields): a column page is `node_id`, `k`, the attribute's field (named for it); a `shared_key` page is `node_id`, `k`, one field per selected attribute in the cursor's column order, absent = null; the nodes batch is `node_id`, `graph`, `type`, `state`, `parent`; the edges batch `edge_id`, `src`, `dst`, `kind` (the registry's name — its bytes are the engine's own, 1-based), `aux`; the scalars batch is `node_id` and one typed field per attribute in key order, one row per node of the nodes batch, null where the node has no cell. The catalog's tables carry keys as Utf8, tokens as the wire's names (`finalizing`, `human`, `read_subtree`, `eq`, `attr_cmp`…), lists as `List<Utf8>`, a rule's or an attribute's default's value as Binary — the inline codec — and every other column typed as it is. *(g) The fetch* (§12.13 b): a `CURSOR_FETCH`'s budget is resolved at its first frame — a half that is omitted is the cursor's window's, and a budget above the window is `LIMIT_EXCEEDED`, never clamped. The frames of one fetch follow as the window allows: a page is made only when the credit can take it (nothing is buffered beyond the window — §6), so a fetch whose window is past the frame clamp is several frames, each saying `more`; fetches are served one at a time, in request order; an exhausted cursor answers one empty page. *(h) CANCEL* (§5, §12.19): `0x0025 target_request_id` names the request it aborts. On the session's own connection it is acknowledged; on a connection of its own — a control connection, on either transport, whose first frame it is — it also names the session by `0x0024 session_id` and proves its right with `0x0021 session_secret`, and is acknowledged; with another session's secret it is ignored and logged, never answered. The target is answered `CANCELLED` at the next safe point — a fetch in hand ends there, and nothing it had not sent is lost to the cursor. A CANCEL's own ACK is data: it waits for credit like any reply. *(i) NOTICE, frame type `0x0E`* — §6's notice: `0x0170 notice (u16: 1 WATCH_PAUSED, 2 WATCH_RESUMED) · 0x0171 watch_id (u64)`. It is control: it goes out whatever the credit, since the subscriber it tells has none — once per stall, and once when the credit that resumes delivery comes. *(j) The column commands* (§7), now that the value codec is whole: `ROW_APPEND {0x0020 node, 0x0014 table_set, 0x0015 rows}`, a row `{0x0043 k_skip?, 0x0044 cells}`, a cell `{0x0040 attr, 0x0042 value}`; `CELLS_APPEND {node, attr, 0x0045 cells}`, a cell `{0x0041 k, value}`. *(k) What the frame clamp meets:* a snapshot, a node's detail or a catalog larger than `max_frame` is `LIMIT_EXCEEDED`, naming the size, the clamp and the way out (a snapshot is scoped by graph or subtree); v1 pages cursors, not snapshots. *(l) `event_delta 0x0078` stays reserved* — SPEC-04 DEC-06 carries references, not values, and its shapes are their own task. Implementation: T-406.

33. **The schema plane over the wire, and `LINK`'s guard parameters — DEC (2026-12-02, architect pair — BACKLOG ED-57, ED-63; the owner's approvals of decisions 1–3, 2026-12-02).** *Op encoding.* `SCHEMA_TXN` and `SCHEMA_PLAN` carry `{request_id, 0x0120 ops}`, a list of entries — one a `SchemaOp`. An entry is `{0x0121 kind (u16: SPEC-01 §16's registry, in registry order: 0 create_graph · 1 drop_graph · 2 create_enum · 3 add_enum_value · 4 deprecate_enum_value · 5 remove_enum_value · 6 create_record · 7 add_record_field · 8 remove_record_field · 9 create_key_type · 10 create_attribute · 11 alter_attribute_codec · 12 create_attribute_set · 13 create_state_model · 14 add_state · 15 add_transition · 16 alter_transition_timing · 17 deprecate_state · 18 remove_state · 19 create_node_type · 20 deprecate_node_type · 21 create_index · 22 drop_index · 23 create_rule · 24 remove_rule · 25 create_role · 26 grant · 27 revoke · 28 deprecate_attribute · 29 remove_attribute · 30 alter_node_type)}` and the op's fields. *Field numbers have ONE meaning each, whatever op they sit on* (§12.23: "an SDK holds one enum"): `0x0200 key · 0x0201 display_name · 0x0202 created_at_us (i64) · 0x0203 values (list<string>) · 0x0204 enum_key · 0x0205 value_key · 0x0206 fields (list<entry {name, type}>) · 0x0207 name · 0x0208 type · 0x0209 record_key · 0x020A field · 0x020B density (dense | sparse) · 0x020C axis (ordinal | temporal) · 0x020D required (`true` | `false`; `1` | `0` read the same) · 0x020E default (inline) · 0x020F codec · 0x0210 monotonicity (none | increasing | decreasing) · 0x0211 write_scope · 0x0212 set_kind (scalar | table) · 0x0213 members (list<string>) · 0x0214 class (finalizing | endless) · 0x0215 initial · 0x0216 states (list<entry {key, state_name, success_terminal, failure_terminal}>) · 0x0217 state_key · 0x0218 state (entry) · 0x0219 success_terminal · 0x021A failure_terminal · 0x021B model_key · 0x021C from · 0x021D to · 0x021E requirements · 0x021F actors (list<string>) · 0x0220 payload_type · 0x0221 timing (entry {lag_ms?, deadline_ms?, on_deadline?}) · 0x0222 effects (list<entry {effect, instance_of?}>) · 0x0223 transition_key · 0x0224 lag_ms · 0x0225 deadline_ms · 0x0226 on_deadline · 0x0227 effect · 0x0228 instance_of · 0x0229 type_key · 0x022A parent_type · 0x022B state_model · 0x022C key_type · 0x022D attribute_sets · 0x022E state_locks (list<entry {lock_state, writable_sets}>) · 0x022F writable_sets · 0x0230 lock_state · 0x0231 index_kind (by_state | attr_presence | set_presence) · 0x0232 on · 0x0233 form (u64: 0 attr_cmp · 1 attr_present · 2 cell_count_gte · 3 cell_field_count_gte · 4 latest_cmp · 5 epoch_gte · 6 children_state · 7 set_member · 8 str_eq · 9 str_prefix) · 0x0234 attr · 0x0235 op (eq | ne | gt | gte | lt | lte) · 0x0236 value (inline) · 0x0237 k (u64) · 0x0238 min (u64) · 0x0239 age_us (i64) · 0x023A success · 0x023B expect_all · 0x023C set (list<inline>) · 0x023D text · 0x023E role · 0x023F subject · 0x0240 target (`database` | `graph:<key>` | `node:<id>`, the `GRANT` frame's form) · 0x0241 add_sets · 0x0242 remove_sets · 0x0243 scopes · 0x0244 state_name`. *The write side mirrors the read side* (§12.32 f): an attribute's `type` is the string `read::type_name` writes (`i64`, `decimal(10,2)`, `enum:prio`, `record:evidence`, `vector<i64>`), a record field's the `read::elem_name` one, and every token — a choice — is the name the catalog's tables carry (`finalizing`, `human`, `read_subtree`, `gte`, `spawn`, `dense`, `none`…), never a positional number; the one number is `create_rule`'s `form`, the form's index. Strict: an op's field the op's kind does not read, a missing one, a token outside its set — each is `INVALID_KEY` naming the op, the field and what was wrong; an unknown kind lists the registry. *The dry run.* `SCHEMA_PLAN` is answered by an ACK `{0x0122 results (list<entry {0x0124 op_index, 0x0125 accepted, 0x0126 error?, 0x0127 rule?, 0x0128 path?}>), 0x0123 schema_epoch}` — one entry an op, in order; `rule` and `path` for a guarded-evolution refusal (the R13 rule and the live reference). The dry run says what the commit would: it runs the catalog's plan and the kernel's own checks — a declared default that does not conform (R6), a live reference (R13) — so an op it accepts commits, and one it refuses is refused by the commit with the same rule and reference (WPT-8.5). `administer` is checked as a `SCHEMA_TXN` checks it: the refusal is `FORBIDDEN` by name and journaled; a dry run writes nothing else. *The commit.* `SCHEMA_TXN` is answered by an ACK `{0x0123 schema_epoch}` — the epoch it brought — or the first refusal: the registry's code (`SCHEMA`, `R13_IN_USE`…), the hint the live reference, the detail `op[i]: …`; nothing applies. *`LINK`'s guard parameters* (SPEC-01 §19 DEC-13; ED-57): on a GUARD edge `0x0035 guard_sigma` (a state key) and `0x0036 guard_tau` (a transition key) are required, `0x0037 guard_lag_ms` (u64) and `0x0038 guard_predicate` (a rule key) optional; on any other kind the kernel refuses them `INVALID_KIND_PARAMS`. *The schema-file DSL is not a wire format* (the owner, 2026-12-02): the CLI's one-op-a-line grammar stays the CLI's — a client-side format compiled locally into these entries, its errors shown locally; the server sees the entries only. Implementation: T-409.

34. **An event's references are pinned at emission time — DEC (2026-12-02, the owner's law, given on T-410's approval).** §9's `WATCH_EVENT` carries what is known where the event is emitted — the unit's own records and the state at the emission point — and nothing else: a reference the emission point does not know is absent, and **a later lookup is never equivalent** (the state may have moved on by the time anyone looks). So no enrichment of an event is resolved afterwards by a read — not by the server, not by a gateway: what an event needs, it is born with. This keeps events a projection of the committed unit — deterministic, identical on replay — and makes §12.21's delivery the whole of the watch contract. Implementation: T-410.

35. **An event's references — DEC (2026-12-02, architect pair — BACKLOG ED-46 re-scoped; the owner's approval of the design, 2026-12-01–07; implementation T-410).** *The law is DEC-34's.* §9's `EVENT` gains a family of its own, the pool §12.23 held back — `0x0180–0x018F` — flat and optional on the EVENT frame: `0x0180 from · 0x0181 to` (strings: state keys — `state_changed`'s motion) `· 0x0182 by_subject` (string: the ACTION record's subject; `guard` or `timer` when the engine is the author) `· 0x0183 actor_class` (string: `human` | `agent` | `system` | `timer` | `guard`) `· 0x0184 cause` (string: `action` | `timer` | `guard` | `mirror` | `effect`) `· 0x0185 attr` (string) `· 0x0186 type` (string: the node's type key) `· 0x0187 parent` (`u32`; absent for a root) `· 0x0188 what` (string: `node_added` | `node_removed` | `edge_linked` | `edge_unlinked`) `· 0x0189 other` (`u32`: an edge event's other endpoint — the event's node is the source) `· 0x018A missing` (`list<string>`: `action_disabled`'s requirement rules that did not hold) `· 0x018B on_deadline` (string) `· 0x018C cancel_siblings` (`list<u32>`)`. *What each kind carries.* `state` — `from`, `to`, `type`; when an ACTION record moved it, `by_subject` and `actor_class`, with `cause: action` — or `timer` when the timer authored the record. A GUARD's firing — `cause: guard`, the actor `guard`; a MIRROR's copy — `cause: mirror`, by no one; an effect's doing (a spawn's initial state, a cancelled sibling) — `cause: effect`. A node's initial state carries no cause: it is the node's creation, which the unit's `node_added` says. `attr` — `attr`. `struct` — `what`, `type`, `parent`, and for an edge `other`; a node's type and parent are read before it dies. `action` — the transition (`0x0079`), `by_subject`, `actor_class`; a deadline's — `actor_class: timer` and `on_deadline`, the transition that fired in the armed one's place (it is also the transition: the armed one is not in the journal's record, so by DEC-34 it is not on the wire — SQ-71); a guard's firing that cancelled siblings — `cancel_siblings`. `enabled` — on a disabling, `missing`: the requirement rules that did not hold, read at the flip (`Machine::blockers`); an enabled transition carries none, nor does one a state change alone closed. *An event is a real flip* (SPEC-01 §9): a transition disabled from a node's birth is no event. *Absent is the answer:* a reference the emission point does not know is not written — never a default, never an empty list — and a client reads an absent tag as "none"; nothing is looked up afterwards, by the server or by a gateway. *Strict:* a reference of the wrong shape, or a token outside its set, is `INVALID_KEY` naming the tag. `0x0078 event_delta` stays reserved — never written (SPEC-04 §9 (6): references, not values). The engine reports what only it knows where it happens — `Derivation::GuardFired` the target's `from`/`to` and the author, `Derivation::Mirrored` the state the target left, `EngineFact::CancelSibling` a cancelled sibling's motion — and nothing is journaled: events are a projection of the committed unit (P16), emitted identically at replay. SPEC-04 §6's shapes gain `cause: mirror` and `effect`, structure events' `what`, and `cancel_siblings` (SPEC-04 §9 (8)).

36. **`TCP_NODELAY`, both ends — DEC (2026-12-02, architect pair — BACKLOG ED-69, found on the owner's CI run; delegated under AGENTS rule 14).** §5's frames are small and go out in bursts: a reply and the events of its unit behind it, a `READY` beside a keepalive, an `ERROR` after the frame it refuses. Nagle's algorithm holds the second of two back-to-back small segments until the first is acknowledged, and a client that is only reading acknowledges late — measured on loopback, **40.9 ms a pair** (the delayed-ACK timer) against 0.0 ms with `TCP_NODELAY`. So a listener sets `TCP_NODELAY` on every TCP connection it accepts — before the handshake; the same socket carries STARTTLS — and a client sets it on every connection it opens. A listener that cannot set it drops the connection at once and logs why, rather than serving it slowly. **A client's PONG is taken** (§5: PING/PONG both directions): answered with nothing. The keepalive measures silence — any frame from the client clears the misses; the nonce is the client's to match its PINGs by, not the server's to check (ED-68).

37. **`deadline_fired` names the transition that was armed — DEC (2026-12-02, the owner's direction on BACKLOG SQ-71; amends §12.35's last sentence on the deadline).** §12.35 said the armed transition "is not in the journal's record, so by DEC-34 it is not on the wire". It is in the record now (SPEC-03 §9.15: `ACTION {…, armed?}`), and so it is on the wire: one more reference in the event pool, `0x018D armed` (string) — on a deadline's action event, the transition the timer was armed for, in whose place `0x018B on_deadline` fired; `event_transition` (`0x0079`) stays the transition that fired. SPEC-04 §6's `deadline_fired {node, transition, on_deadline}` takes its `transition` from `armed` and its `on_deadline` from `on_deadline`. The pool is `0x0180–0x018D`, fourteen tags. A record written before SPEC-03 §9.15 raises the event without `armed` — absent, as the law says (DEC-34).

38. **The pooler's resumption credential — `pooler_token` — DEC (2026-12-02, architect pair — BACKLOG SQ-72 and SQ-74; the owner's decision for (b): BL-04 is v1's, inside T-405).** *Why.* §12.28 promises that a pooler resumes the session on a fresh upstream connection after a loss, holding no credential. But a RESUME follows AUTH by the session's own subject (§12.23), and the pooler has nothing to authenticate that connection with: not the client's password (DEC-28 forbids it), not a replay of the client's SCRAM (a fresh server nonce), not itself (the subject check fails). *What.* One more method in §4's registry, `pooler_token`: a single AUTH frame whose `auth_data` is the credential, base64. The credential is the **host's own signed statement** — *subject S authenticated, until T* — never the pooler's assertion: the pooler relays it, and the policy table admits the method like any other, by a rule with a scope bound and an audit line. *Format (version 1):* `[1 version][8 expires_ms][2 subject_len][subject][32 binder][16 nonce][32 tag]`, `tag = HMAC-SHA-256(host_key, everything before it)`. `expires_ms` is on the auth engine's clock; `binder` is SHA-256 of the DER of the leaf certificate the connection presented when the credential was issued. The host key is random per process: no credential outlives the host that issued it, as no session does. *Issued* in READY, tag `0x0026 pooler_token` (the session pool), for `resume_token_ttl_s`, when two things hold — the connection presented a certificate the host CA verified (there is a binder), and the listener's policy has a rule admitting `pooler_token`. So nothing is issued unless the operator configured the method, and a rule that admits it must ask for at least `verify_ca` TLS: the policy file is refused by name otherwise. A client that is not a pooler ignores the tag; a pooler never forwards it. *Presented* on a connection whose verified client certificate has the binder's hash. Verified in this order — signature, version, expiry, binder — and every fault is the one generic `AUTH_FAILED` (WPT-4.5), counted towards the source's cooldown like any failure that reaches the engine; a fault the listener answers before the engine (no certificate, data that is not base64) is cheap and cannot succeed, and counts for nothing. Then the policy decides for the credential's subject as for any method, and the rule must admit this one. The policy keys on listener, database, subject, source and TLS state, never on the method attempted: a listener that serves both direct clients and poolers tells them apart by one of those — the pooler's address, as a rule with `source` placed first. *What it authorizes:* a connection authenticated as its subject — a RESUME of that subject's session (§12.23 unchanged: evaluated after AUTH, by the session's subject, over the same transport) or a fresh session of that subject's — within the TTL and the rule's scope bound. *Rejected:* RESUME without AUTH from a trusted proxy (SQ-72's option (a)) — a carve-out in §12.23 that made the proxy an authority over sessions and let it vouch for a subject it did not own; the pooler holding client credentials (DEC-28); the client resuming itself (SQ-72's option (c)) — kept only as failure handling: a resume the server refuses (a credential past its TTL, a host that restarted) ends the client's connection, and the client reconnects and resumes, or starts fresh, by its own AUTH. *§12.28 amended:* its upstream-loss resume stands, authenticated as this decision says; identity translation is v1's — BL-04 moves from v1.x, and ARCHITECTURE §13's M4 criterion "pooler identity translation live" stands (SQ-74). Tests: WPT-4.7, WPT-4.8, and the credential's unit tests. Implementation: T-405.

39. **The pooler's side of the wire — DEC (2026-12-02, architect pair — T-405; DEC-28 and DEC-38 carried out; the operator's document is `docs/POOLER.md`).** *The upstream leg speaks the wire as a client does:* HELLO in plaintext, PARAMS, then STARTTLS (§3, §12.31) — the Host's TCP listener carries no implicit TLS — and a replaced upstream repeats that, then RESUME by the Host's token and AUTH `pooler_token`. An upstream that grants no STARTTLS stays plaintext, and nothing on it can be resumed. *Four edits, and no others:* PARAMS, upstream → client, loses the `STARTTLS` capability (the pooler's TLS listener is the TLS path); AUTH, client → upstream, lets `scram_sha_256` cross and refuses `uds_peer` (the peer would be the pooler), `client_cert` and `scram_sha_256_plus` (both bind to the pooler's certificate, not the Host's), `pooler_token` (one pooler does not chain another) and `trust` by name, before anything reaches the Host; READY, upstream → client, has the credential kept and never forwarded, its token and secret remembered; RESUME and CANCEL, client → upstream, are rewritten to the Host's token and secret once a replaced upstream has made them differ from the client's. *Two addresses.* (Since §12.40 a rule may admit several methods and a pooler needs one address: `docs/POOLER.md` names that the recommended way, and the two addresses remain valid.) §4 admits one method per connection class, and a pooler's class needs two — the client's SCRAM it forwards, and its own `pooler_token` — so the Host's policy names two sources: the pooler's `upstream.resume_local_address` for `pooler_token`, every other address for the clients' method (the pooler's half is that key; SQ-75 asks whether a rule may admit several methods). *When a client's connection ends:* a client that went away without BYE is remembered by the token it holds, for the resume TTL, when the Host's token has moved past it — it comes back with what it holds and is resumed. *When the pooler gives up:* a client that left two server keepalives unanswered is why the Host ended the upstream — its connection ends, nothing is resumed for it (one in flight is not silence); a resume the Host refuses, or an upstream that stays unreachable for the resume TTL, ends the client's connection — it reconnects, or starts fresh, by its own AUTH (SQ-72's (c), as failure handling only). *The guarantee, and its limit:* the client's watch is the Host's — every unit since, in order, none twice — with the protocol's own limit (§5, §12.23): the resume rewinds to what the Host SENT, and sent means written to the pooler's connection, never received by the client; frames still in the upstream's socket when it breaks are gone, as they are for a direct client. *One thread a connection, both sockets polled:* a frame already in hand is taken before the socket is read for more, a frame only begun does not count as one — a loop that read the socket for bytes already in its buffer waited for bytes that never came, and one that took a begun frame for a finished one never polled again (MODEL §11). Tests: WPT-5.7; the coming-back client (its own token, a CANCEL by its own secret); a Host that stays away; the client that stops answering; the one keepalive in flight; the refused methods; a 20 000-cell fetch through the pooler; the configuration's refusals; the binary's start, run and stop.

40. **A policy rule may admit several methods — DEC (2026-12-02, architect pair — BACKLOG SQ-75; the owner's confirmation of the recommendation; implementation T-405b).** *Why.* §4 took the first rule matching a connection's five keys and made that rule's method THE method. A pooler's upstream connection needs two — the client's SCRAM it forwards on a first connect, and its own `pooler_token` on a resume (§12.38) — with the same listener, database, subject and TLS state; within §4 as it stood only `source` could tell them apart, which is why §12.39 gave a pooler two addresses. *What.* A rule's `method` is one name or a list: `method = "scram_sha_256"` as before, or `method = ["scram_sha_256", "pooler_token"]`. The rule's `scope` bound applies to each of its methods. First match stands, **taken within a method**: among the rules matching the connection's five keys, the first that admits the method the client attempts wins, and the others are passed over — not a refusal. No rule matching the connection is `NoMatchingRule`; rules matching and none admitting the method is `MethodMismatch`, naming the first rule's first method — to the client the same generic `AUTH_FAILED` as ever (WPT-4.5). A method still has to be **performed**: each method's own proof runs unchanged — the password, the certificate, the peer credentials, the resumption credential — so a subject obtains only what it can prove, under the bound of the rule that admitted that proof. A rule naming both SCRAM variants leaves the choice to the client's channel-binding flag; one naming only `scram_sha_256_plus` still takes nothing else; the ceiling after authentication is looked up by what the rule admitted (either SCRAM variant, for a SCRAM exchange). The list is never empty, and every name in it known — refused by name when the policy loads, as a list naming `pooler_token` below `verify_ca` is. A rule with one method behaves exactly as before (the existing tests, unchanged in their expectations, are the proof). A pooler then needs one address (`upstream.resume_local_address` stays, optional). Tests: WPT-4.4 extended (a rule with several methods; order deciding within a method; passed over, not refused; a mismatch named), the parser's refusals, both SCRAM variants in one rule, WPT-5.7 again on one address with the Host's log naming both methods from that address. Implementation: T-405b.
41. **The admin plane's listener, and the wrong-plane code — DEC (2026-12-03, architect pair — SQ-35 delegated under AGENTS rule 14; implementation T-401, step 2 of 3).** *Why.* §11 names four services and its law, and §4's grammar already names listener `admin`, and WPT-1.2 demands a wrong-plane error — but the registry had no such code, the configuration had no admin listener, nothing said what "compaction state" and "journal lag" report, and nothing held tokio to its crates once it arrived. *What.* (1) **The listener.** `network.listen_admin` (`ip:port`; empty = none — every profile ships it empty): one TCP listener, TLS at origin, HTTP/2 only, `h2` offered by ALPN. Its TLS is the data plane's own material (`auth.tls_cert_file`, `auth.tls_key_file`) with a client certificate **mandatory** (`auth.tls_ca_file`): a missing file is an error naming its key, and the Host does not start. The runtime is `resources.admin_threads` tokio workers (§12.8: disjoint from the kernel's pools), confined to `lattice-admin`; kernel crates stay runtime-free, and the dependency check §12.8 asked for is now a test that walks every kernel crate's dependencies through the workspace's path dependencies. One call gets the listener's keepalive budget — `network.keepalive_interval_ms` × `network.keepalive_misses` — to answer. (2) **Authentication.** A rule on listener `admin` names `database = "any"` (a connection there names no database) and `method = "client_cert"` only; both are checked when the policy loads, as is every rule's `listener` (`uds`, `tcp`, `admin`, `any`). The verified certificate names a subject through the identity map, admitted **only by a rule that names listener `admin`** — a rule on `any` listener never reaches the admin plane; the connection stands at `verify_full` (§4: cert auth implies it), and the rule's `scope` bound travels with it. In TLS 1.3 a client's handshake completes from its own side before the listener's verdict: the refusal meets its first byte, as an alert — no application data crosses, no call is served. (3) **How a call reaches a database.** As a wire request does: through the kernel thread's bounded queue, never around it; a full queue or a silent thread is `UNAVAILABLE`, by name. (4) **The services, as §11 names them.** `Health`: `Liveness` (the admin plane's own threads), `Readiness` (the database is served and its kernel thread answers; an unknown key is not ready, by name), `Status` — the last LSN, the **compaction state** (the MANIFEST's standing: generation, snapshot id, parts, the last LSN the checkpoint folded in; and the automatic checkpoints run and failed since open) and the **journal lag** (the bytes and the LSNs of journal beyond the last checkpoint: what a recovery would replay). `Metrics.Scrape`: the Prometheus text exposition (format 0.0.4) of the kernel's counters, labeled `database="<key>"`; and a plain `GET /metrics` on the same listener for a scraper — every database, the same text, under the same mTLS; one database failing fails the scrape, no partial text. Memory arenas are not exposed: `resources.allocator.*` and `storage.arena_*_bytes` are parsed and applied nowhere yet (BACKLOG ED-70), and no number is invented. Lock contention is the library handle's table; the wire path takes none and reads zero. `SchemaAdmin`: `PlanSchemaTxn` carries `ops` as `SCHEMA_TXN` carries them (§12.33 — one encoding, the wire's own decoder; a payload it refuses is `INVALID_ARGUMENT`, and nothing reaches the kernel) and is answered per op — accepted, the refusal's text, R13's rule and path — with the schema epoch, unchanged. **It is the wire's dry run, checks included** (§4, §12.18): the admin rule's `scope` bound is a ceiling like any session's, and the catalog's grant of `administer` at the database is the right — a subject the rule admits without that grant is refused by the kernel, and the refusal is journaled like any denied authorization (R11). `ReloadPolicyTable` re-reads `auth.policy_table_path`: a table that does not load is `INVALID_ARGUMENT` with its text and leaves the one in force; a loaded one applies to new connections only. `ListSubjects` names who the Host can authenticate — by password, by certificate, by peer credentials — each once, sorted; nothing is created or changed here (§12.15). `Storage.TriggerCompaction` is the explicit checkpoint (SPEC-03 §7, §9.13), answered with what it left. **The two control actions are the Host's**, not a database's: they need `administer` in the admin rule's bound, checked by the Host and logged — `admin.compact`, `admin.reload_config` (ARCHITECTURE §12) — and nothing runs for a refused caller. Every call is logged on the `admin` channel, allowed and denied alike (`admin.call`: subject, method, database, outcome). (5) **The wrong plane (WPT-1.2).** A registry code, `WRONG_PLANE 0x031B`. The HTTP/2 client preface on a data-plane listener — UDS or plaintext TCP — is answered by the wire's own ERROR frame with that code, and the connection ends before any AUTH could be read: no session opens. A wire HELLO on the admin listener is answered by the same frame on that listener's TLS, echoing the request's id, and the connection ends: nothing of it reaches HTTP/2. (A TLS-at-origin client on the data plane's TCP listener meets no handshake at all: that listener speaks STARTTLS after PARAMS, §12.25.) §7's closed list now also names `NO_OPEN_TXN 0x031A`, which §12.19 and §12.23 added to the registry without the line following. *Tests.* `latticedb` admin, 12: the listener is mTLS (a plaintext client gets a TLS alert; without a certificate no call is served; another CA's certificate is served nothing; an identity the map does not know is refused and the refusal logged; the admitted attempt logged too); liveness, readiness and status against the kernel and the journal — an automatic checkpoint's standing equals the kernel's own; WPT-11.1's Host half — a hundred writes over the data plane, the counters exact, the last LSN the journal's, the rate the journal's LSN span over the Host clock's own, to the last bit; WPT-1.2 — both directions, both data transports, each refusal logged, both planes serving on; `GET /metrics` — the status, the content type, the labeled text, nothing without a certificate; a taken address is an error at start and leaves nothing running; a missing file names its key. `lattice-wire`: the mandatory configuration refuses on both sides and offers `h2`; the admin rule's refusals at load, and admission by its own rule only. `host_serve`: the key starts the plane and names the missing files. config_wpt10: the two keys' validation, clamps and profiles. WPT-11.2: a data-plane subject admitted on the admin listener to read is refused by the kernel — `PERMISSION_DENIED`, the denial journaled with `administer` as the missing scope — the admin subject's dry run answers and writes nothing, and both attempts are logged; the admin dry run equals the wire's `SCHEMA_PLAN` per op and epoch; the control actions refuse a read-only subject by name and run for the admin (the checkpoint folds everything in — a reopen replays nothing); `ListSubjects`; `ReloadPolicyTable` (new connections only; a bad table refused, the last good one in force); an `ops` payload the wire refuses. 28 mutations, all killed.

42. **The backup's file form, the restore, the audit export — DEC (2026-12-07, lead agent under AGENTS rule 14 — DEC-28 left both file forms to the implementation; implementation T-407, the seed).** *Why.* §12.28 says what a backup and an audit export are and leaves their file forms to the code with a golden; nothing said which surface carries them in v1, what a restore does with the registry's ids, where SFT-6.3's retention half belongs — and the T-407 row's title, "audit export seed", named one of two things. *What.* **(1) The export.** `Kernel::export` is DEC-28's sequence — one checkpoint, then a copy of the database's live file set: the MANIFEST, the snapshot it names and its sidecar when it has one, every part the MANIFEST lists, every journal segment (those the checkpoints sealed among them — present, and importable). `EXPORT` beside them is nine `key = value` lines — `format`, `version`, `database_id`, `generation`, `snapshot_id`, `created_lsn`, `files`, `bytes`, `list_crc` — then one `file = <len> <crc32c> <path>` line per file, in path order; `list_crc` is the CRC32C of those lines, so the list itself is checked before any file. The files are written first and `EXPORT` last (tmp → fsync → rename → fsync directory): a directory without a whole `EXPORT` is not an export, whatever else it holds. Nothing else leaves — not `LOCK`, `MANIFEST.prev`, a superseded snapshot or part, `journal/quarantine/`, `journal/archive/`. A destination that holds anything is refused **before** the checkpoint, and never overwritten. The form is `lattice-storage::backup`'s, pinned by a literal golden (§12.22's regime). **(2) The restore.** `Host::import_database` — the CLI's `database import <key> --from <dir>` — verifies the export whole (`EXPORT`, every file's length and CRC32C, nothing unlisted), copies it under the key, opens the copy once under SPEC-03 §8's rules and finds it to be what `EXPORT` says (database, generation, snapshot), and **registers it only then**: a registered database always opens. The CLI replays the restored database twice more, as `verify` does, and answers with the replay-identity tag — the source's own, for a faithful export. **The database keeps the export's own id** — it is the database that id was issued to: the registry's counter moves past it, and a following `create` takes the next. Refused by name: an export that does not verify; a key registered with another database's id; an id another key holds; a key whose directory is there — a restore never replaces a database, not even by its own backup (remove or rename the directory first, and keep it: it may be the only copy of what was lost). A failed import removes what it made. **(3) The surface.** The CLI's — the operator's v1 surface, beside `checkpoint`, `verify` and `rebuild-from-snapshot`. §11 keeps the admin plane's audit export streaming at v1.x, and an online export of a served database is that streaming's: the seed exports through the database's one writer. **(4) The audit export.** `latticedb::audit`: the `security` channel's events of a Host log — `observability.log_dest` as a file in the JSON format, its rotated files oldest first — as one JSON Lines file that stands on its own. Line 1 is the header, canonical JSON with `channel`, `digest`, `first`, `format`, `last`, `records` and `version`; then one line per event: the log line's `timestamp`, `level`, `event` and the event's named fields — never `target` (the header names the channel) and never `message` (free text; a consumer filters on `event` — ARCHITECTURE §12.1). Canonical: sorted keys, no whitespace, LF after every line. `digest` is `sha256:<hex>` over every record line with its LF, in order; `first` and `last` are the timestamps of the first and the last record (`null` when there are none). `audit export --log <file>… --to <file>` writes one — to a destination that does not exist; `audit verify <file>` reads one back: the count against the lines, the digest against the records, the form of every line, the bounds — or the refusal that says which one failed. **The no-secrets law holds structurally:** a record with a field named as ARCHITECTURE §12.1's secrets are — passwords, proofs, verifiers, nonces, salts, session secrets, resume tokens, the credentials and keys they are made of (`audit::SECRET_FIELDS`; a name added is a decision) — refuses the export and the import alike, by event and field; never carried, never dropped. A log line that is not a JSON object refuses the export by file and line: nothing is skipped as unreadable. The lines of other channels are passed over and counted. The seed holds an export's records in memory. **(5) SFT-6.3's two halves.** In DEC-28's reading — the export carrying the sealed segments, present and importable; the restore opened under §8 and verified — the test holds at the integration level from T-407 (`latticedb-cli` export_import_cli; `lattice-storage` backup_export). Its **retention half** — the kernel retiring sealed segments at a checkpoint by `audit_retain`, the `false` branch deleting them at the horizon — needs ED-16's horizon (the prefix is what SFT-8.1's part rebuild and the no-sidecar fallback read) and is T-503's, in M5, where the owner placed it. Neither opens a question: every reading above is DEC-28's or ARCHITECTURE §12.1's, applied.

46. **The generated Host — `latticedb init` — DEC (2026-12-08, lead agent under AGENTS rule 14; the owner's D5 and the plan's R3, TASKS.md T-517; BACKLOG SQ-77).** *The command.* `latticedb init --host <dir> [--profile <name>] [--database <key>] [--subject <name>] [--tcp <ip:port>] [--password-stdin]`, into an absent or an EMPTY directory — anything else there is refused by name and touched by nothing. *The set it writes, and its names:* **(1) `config.toml`** — the profile as a file (`HostConfig::to_toml`: every key, checked to read back as itself), under a header that says what it is and how relative paths resolve; `--profile` defaults to `dev`. **(2) The registry and the first database** — `--database`, default `demo`; `tls` is refused as a key, the directory keeping `tls/` for its certificate. **(3) In that database, the role `owner`** holding all five scopes, granted to the first subject on the `Database` target: the trusted host's first grant (DEC-18 (a), `docs/ACCESS-CONTROL.md` §5.2). **(4) The policy table** at `auth.policy_table_path` — one rule per enabled listener, each `database = "any"`, `subject = "*"`, `source = "any"`, `scope = ["all"]`, `method = "scram_sha_256"`; the UDS rule under `tls = "any"`, a TCP rule under `tls = "require"`. The UDS rule is not `uds_peer`: the identity map is generated empty, and `uds_peer` would resolve nobody. **(5) The identity map** at `auth.identity_map_path`, empty, its two tables described in comments. **(6) The secrets file** at `auth.verifier_path`: the first subject's SCRAM verifier — `--subject`, default `admin`, its name in the SPEC-01 §2 key grammar (SQ-78 asks whether every subject's is); the password is one line of stdin with `--password-stdin`, else typed twice on the tty — never an argument, never empty; `security.subject_created` is logged. **(7) For TCP** — asked for by `--tcp <ip:port>`, one address with a port (`0.0.0.0`, `::`, multicast and broadcast are refused: a development Host listens on one address), or by a profile's `listen_tcp` — `tls/server-cert.pem` and `tls/server-key.pem` (mode 0600): a SELF-SIGNED server certificate (`rcgen`, the generator the tests' PKI already used; valid 1975–4096 by its defaults — a development certificate is replaced, not renewed) for `localhost`, the machine's name, both loopback addresses and the address listened on. `auth.tls_cert_file` and `auth.tls_key_file` name the two files; `auth.tls_ca_file` stays empty. The output says the certificate is self-signed, for development only; a Host on a network brings its own. The admin listener is never generated (DEC-41: dedicated subjects and mTLS are the operator's). *Every path is the Host directory's own:* a profile naming an absolute path, or one that leaves the directory, is refused by key. *The order of the law:* nothing is written before everything is checked — the names, the address, the password; a failure after that removes what was written and nothing else (`config.toml` alone in a directory is no foreign content to `Host::open`: the registry may not have been written yet). *`serve` reads it:* with neither `--profile` nor `--config`, `latticedb serve --host <dir>` reads `<dir>/config.toml`; a flag overrides it explicitly, and `host.config` is logged with the source and what it overrode; a directory without it names `latticedb init`. *The tool, for now:* `latticedb-cli` resolves a config's relative paths against the working directory, not against the Host directory as `serve` does, so `init`'s output names `--secrets <dir>/secrets.toml` for a second subject; one rule for both is T-516's (R5; BACKLOG ED-84). *Acceptance (T-517):* from an empty directory with the binaries only — `init`, then `serve` with no flag, and a client of the wire is answered: the repository's wire client over the real socket, SCRAM as the first subject, a schema txn, a write and a read against the real binary. The tool's own connection is T-516's, and `to connect` becomes the connection string with DEC-43.
47. **The first audit's defects on the tool's surface — DEC (2026-12-08, lead agent under AGENTS rule 14; the external audit's F1, F2, F3, F7 = BACKLOG ED-73…ED-75, ED-79, and what the fix of ED-74 found; implementation T-521).** Numbers 43–46 stay the client/server plan's (TASKS.md: T-513, T-515, T-517). DEC-16's surface changes by exactly this. **(1) `latticedb config show <profile>`.** The Host binary prints one of §10's four profiles as the TOML of a `--config` file — every key, no comments, a three-line header — and refuses to print text that does not read back as the same configuration: it is how a file of one's own starts, §10's "no defaults inside a file" standing. An annotated example ships in the repository (`examples/audit-log.toml`: `dev` with its log as JSON in a file). An error names the place of its key (WPT-10.5): a missing top-level table is *at the top level*, a key missing inside a table is *in* that table's section, a table header that is not known is named as that header. **(2) A snapshot says what a vector holds.** `GraphView.vectors`, by `(node, attr)`, carries `count`, `first_k` and `last_k` — as of the epoch read, inside the scope asked, and filtered like `scalars` by §12.18 (b). In the tool's output a vector's row is `kind: "vector"` with the three fields: the row of its cell at `k = 0` (the text: *the first cell of a vector of N*), or, when it has no cell there, a row with null `k`, `lsn` and `value`. The wire carries none of it yet: the count is DEC-45's to add, as an additive field (T-515). **(3) A guard's predicate is a rule's key.** `--guard …,predicate=<key>` names a rule a schema file declared (`rule create`); a predicate call written there is a usage error that names the call and the way out. Nothing in the grammar changed — a predicate is schema (P3), never defined on a command line; recorded because the audit read `predicate=<rule>` as a call. **(4) The log is written before the process ends.** ARCHITECTURE §12.1's file destination writes through a non-blocking worker; a process about to end flushes it (`latticedb::logging::flush` — the tool after every command, the Host after its stop). Without it a one-shot command's last lines were lost: 16 of 20 `user create` left the day's file empty. **(5) A reason names no wire code.** A validator's or the engine's reason states what was found; the code is the `KernelError`'s alone (§7; §12.17's discipline: one code per kind of failure, the hint carries the reason). `NOT_MONOTONE: NOT_MONOTONE: …` was a reason that carried the code its error names — and the same mechanism doubled `CONTAINMENT` and a GUARD's unresolved reference. **Said plainly, nothing changed:** the embedded mode trusts the operating-system user (§4 `trust`; DEC-18 (a)) — `--subject` names an author and authenticates nobody, `user` and `grant` act on network sessions — and time travel's bound is the retained snapshot's (`Kernel`'s `at_epoch`: the oldest readable epoch is the MANIFEST's `created_lsn`, refused `NOT_FOUND` naming it). Both are in `--help`, `docs/CLI.md` and the audit kit's guide.

48. **A subject's name is a key — DEC (2026-12-08, the owner's decision on BACKLOG SQ-78: "of course we need it for each subject … based on already defined common rules and principles").** Every subject — one §12.15 creates with a password, the identity a `[uds]` or `[certs]` entry of §12.29 resolves to, the grantee of a grant, the author `--subject` names — is named in the key grammar of SPEC-01 §2 (`^[a-z][a-z0-9_]{0,63}$`): one grammar for every name a client types, so SCRAM's `n=` never needs RFC 5802's `saslname` escaping, a secrets file never needs TOML's quoted table names, and nothing is ambiguous in front of a policy pattern's trailing `*`. No new rule is invented: the rule of §2 is applied to one more kind of name. **Enforced where a name is born, and nowhere guessed:** `user create` and `user passwd` refuse another name as a usage error, before the secrets file is touched, and `user drop` likewise; `latticedb init` takes it for the first subject (DEC-46); the secrets file refuses to write a subject outside the grammar and refuses to load a file that holds one — naming the subject and what is wrong with the name; the identity map refuses a value that is not a key, naming the table and the value; the kernel refuses `GRANT` and `REVOKE` for a subject outside the grammar as `INVALID_KEY` before anything is planned, so no path makes a right for a subject that cannot exist; `--subject` refuses it as a usage error. The SCRAM exchange is unchanged: a client may send any `n=`, and only a name the verifiers hold authenticates. The timer's own subject, `timer` (SPEC-03 §9.12), is a key. **BREAKING for an alpha file** that holds a subject outside the grammar — the file is refused by name; the subject is created again under a key (`user create`, then `grant`).
