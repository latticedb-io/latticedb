# BACKLOG — ideas parked out of V1 scope

> Entry format: `BL-NN · title · rationale · origin (architect/owner/agent)`.
> Anything entering here MUST NOT be implemented in V1 without an architect-pair
> decision that amends the contract (MANIFEST §10 decision log + spec DEC entry).

---

**BL-01 · Replication seam (v2 target) · owner + architect pair, 2026-11-27**

v1 excludes replication (MANIFEST §4: no distributed multi-master; per-graph sharding
seam documented, no work) — but the architecture must not foreclose it. The seam, as
already shaped by the frozen contract:

- **Replicas = journal followers.** Journal = only authority (P7) + bit-identical replay
  (SPEC-03 §1 D1–D4, SFT-1.1) ⇒ replication protocol = journal shipping; **LSN is the
  replication offset**; failover = promote the follower with the latest durable LSN.
  Single-writer sequencer (P15) is the primary's identity; replicas are read-only
  projections.
- **Watches are the CDC feed** (P16: epoch-ordered, resumable, filterable, single
  emission point at the journal append).
- **Determinism invariants are the replication contract.** Implementation constraints
  that must never erode (mechanically enforced by M2 property tests: replay identity,
  permutation convergence): (a) all derived state rebuildable from the journal — never
  persist non-rebuildable state as authority; (b) zero wall-clock in semantics (P8);
  (c) byte-deterministic serialization and codecs (SPEC-03 D-invariants) so replica
  snapshots are byte-comparable; (d) no hidden process-local state in kernel crates
  (`lattice-core` zero-I/O rule).

Any v2 replication design starts from this seam; no V1 work is authorized.

**BL-02 · Sharding and replication (M6, planned) · owner + architect pair, 2026-11-28**

`docs/SHARDING.md` holds the analysis, the prior art and the phased plan (M6.0–M6.5).
Summary: a shard is a cut in the composition forest; a long vector is split into sibling
nodes of the same type (never a second key axis); horizontal sharding = sibling
segments, vertical = attribute groups sharing a key, domain = graph → shard group; a
derived OLAP graph is a materialized view (M6 scope — the v1 non-goal on materialized rollups ends with M5). Not
started; opens only when SQ-43 says so.

**BL-03 · A persisted image of the IndexDef views · architect pair, 2026-11-29 (SQ-53 → DEC-09)**

Not in v1: the views are derived state, rebuilt in full at open and after every schema
txn (DEC-09), and open already loads every cell (SQ-12), so an image buys no open speed
while costing bytes and a CRC surface. **Revisit trigger:** open stops being O(cells) —
SQ-12 option (b), or ED-26's epoch views — or a measured open at the SQ-43 scale shows the
view rebuild dominating (0.61 s per 1 M nodes for 4 views today, release build). Then: a
DEC naming the image's home in SPEC-03 (a CRC-scoped blob in the snapshot, or
`indices.v<N>` beside it), the corrupt-image → rebuild-and-log path of the original
SGT-12.2, built with T-506. The precedent for the order is the systems that rebuild a
derived structure from their log first and persist a position only when replay becomes
expensive (RocksDB's memtable from the WAL; Kafka Streams' state stores from the changelog
plus a `.checkpoint` — from memory).

---

## Spec questions (owner decisions pending — no silent drift)

> **Decision queue.** Every open decision, ordered by the milestone it blocks. "Rec." is
> the architect pair's recommendation; the entry below it has the reasoning. Nothing in
> this queue may be implemented as if it were settled.

| # | SQ | Blocks | One line | Status / recommendation |
|---|---|---|---|---|
| 1 | SQ-17 | T-317 | record field position taken from the key's digits, not declaration order | DECIDED — DEC-02; FIXED |
| 2 | SQ-23 | now | journal frame cap only on recovery → large records become unreadable | DECIDED — SPEC-03 §9.10; FIXED |
| 3 | SQ-24 | T-317 | `DropGraph` ignores live nodes | DECIDED — DEC-05; FIXED |
| 4 | SQ-14 | T-315 | first `k` of a vector axis | DECIDED — DEC-03: first k = 0 (row's earlier advice of 1 was wrong) |
| 5 | SQ-15 | T-317 | point append at `k == current_max` | DECIDED — DEC-04: refuse |
| 6 | SQ-18 | T-317 | `required` / `default` undefined | DECIDED in principle — DEC-06; implement T-317 |
| 7 | SQ-20 | T-317 | `payload_type` not enforced | DECIDED in principle — DEC-06; implement T-317 |
| 8 | SQ-19 | T-318 | `write_scope` vocabulary | DECIDED in principle — DEC-06; implement T-318 |
| 9 | SQ-01 | T-317 | no RemoveAttribute / DeprecateAttribute op | DECIDED — DEC-07; implement T-317 |
| 10 | SQ-02 | T-317 | no AlterNodeType (attach a set to a live type) | DECIDED — DEC-08; implement T-317 |
| 11 | SQ-09, SQ-27 | T-317/318 | no journal record for time; timer path has no task | DECIDED — SPEC-03 §9.12; implement T-317 + T-319 |
| 12 | SQ-16 | T-314 review | unit of the global epoch marker | DECIDED — SPEC-02 §12.10 |
| 13 | SQ-42 | T-313 review | lineage of codes / ids not in the specs | DECIDED — SPEC-03 §9.11 |
| 14 | SQ-28 | T-313 review | cascade delete vs outside edges and refs | DECIDED — SPEC-02 §12.10 |
| 15 | SQ-29 | T-319 | one explicit txn per database, optimistic commit | DECIDED — SPEC-02 §12.10 |
| 16 | SQ-30 | T-319 | watch buffer drops oldest vs "never drops" | DECIDED 2026-12-01 — SPEC-02 §12.21: per-subscriber queues bounded by credit; the kernel buffer is the resume cache |
| 17 | SQ-13 | T-315 | `shared_key` cursor parameters | DECIDED — SPEC-02 §12.12 |
| 18 | SQ-33 | T-319, T-406 | Arrow schemas, `order`, `window` undefined | DECIDED — SPEC-02 §12.13: one `(node_id, k)` order, no `order` field in v1, `window` = largest page / `budget` = per-fetch allowance, Arrow field table |
| 19 | SQ-12 | T-315, SQ-43 | engine holds every cell in memory | decided by SQ-43 targets |
| 20 | SQ-43 | SQ-12, M5 | no scale / performance targets | DECIDED 2026-11-28 — config with defaults; the proposed numbers CONFIRMED 2026-12-01 as written, to be refined at M5 by T-508 (research + the owner's discussion) |
| 21 | SQ-26 | T-316 | when checkpoints and merges run | DECIDED 2026-11-29 — SPEC-03 §9.13: explicit + `storage.checkpoint_journal_bytes`, synchronous; kernel limits = config in the six existing groups (T-316) |
| 22 | SQ-25 | T-316 | zstd ON in spec, OFF in build | DECIDED 2026-11-29 — SPEC-03 §9.14: ON as the spec says, implemented INSIDE T-316 (owner) — size threshold, temporal chain, config level |
| 23 | SQ-22 | T-316, T-319 | who creates subjects and verifiers | DECIDED 2026-11-29 — SPEC-02 §12.15: CLI `user …` writes a TOML secrets file; the PostgreSQL / RFC 5802 verifier string (T-316) |
| 24 | SQ-21 | T-318 | logging facility DELIVERED (ARCH §12.1); allow/deny journal record still open | DECIDED 2026-12-01 and IMPLEMENTED (T-318) — SPEC-03 §9.12a: `AUTHZ` record kind 15; an allow closes the unit it authorized, a deny is a unit of one, trusted subjects write none |
| 25 | SQ-31 | T-316 | CLI command set and output | DECIDED 2026-11-29 — SPEC-02 §12.16: verbs = the §7–§10 registry + schema + bundles + ops; aligned text, `--format json`; a script mode with no control flow |
| 26 | SQ-07 | T-316, T-319 | Host → Database has no task | DECIDED 2026-11-29 — MANIFEST §10 + ARCH §4: new task T-322 (Host database registry) BEFORE T-316; T-319 depends on it |
| 27 | SQ-32 | T-319 | tag and record registries only in code | DECIDED 2026-12-01 — (c): wire tags, codes and the inline value codec are SPEC-02 §12.22's with one golden test (`registry_golden`); journal byte layouts code-owned with golden files; IMPLEMENTED |
| 28 | SQ-04 | T-319 | control-frame wire contract unpinned | DECIDED 2026-12-01 — SPEC-02 §12.19: the frame-type and control TLV registry, WINDOW_UPDATE, READY's session_secret, ERROR with a code for every refusal, TXN_BEGIN answered, TLV ping, HELLO's database |
| 29 | SQ-10 | T-317 | no code for a state-locked write | DECIDED 2026-11-30 — SPEC-02 §12.17: `FORBIDDEN` + hint, no new code; one code per kind of failure |
| 30 | SQ-11 | T-319 | `CURSOR_EXPIRED` has no code | DECIDED — SPEC-02 §12.11 |
| 31 | SQ-05 | T-319 | PROXY v2 length read little-endian | DECIDED 2026-12-01 — SPEC-02 §12.20: upstream byte order; FIXED in the parser (TLV tail skipped, LOCAL accepted) |
| 32 | SQ-34 | T-402 | TLS design | DECIDED 2026-12-01 — SPEC-02 §12.25: `STARTTLS 0x0D`, rustls, TLS 1.2 min / 1.3 preferred, certificate paths in `auth`, ALPN `h2` admin only |
| 33 | SQ-35 | T-401 | admin gRPC has no proto | DECIDED 2026-12-01 — (a) in the order (c): after the data plane; the proto and metric list are the architect pair's draft (delegated by the owner), a DEC for review |
| 34 | SQ-36 | T-312 | `schema_read` has no source | DECIDED 2026-12-01 — (a): SPEC-02 §12.27, `SCHEMA_READ 0x39`, tags with T-406's |
| 35 | SQ-37 | T-403, T-404 | REST/WS and SPA shapes | DECIDED 2026-12-01 — (c) then (a): T-408 researches and the owner discusses before T-403 |
| 36 | SQ-06, SQ-38 | T-405 | pooler language and v1 scope | SQ-38 DECIDED 2026-12-01 — (a) for v1 (SPEC-02 §12.28), (c) at v1.x (BL-04); language Rust per ARCH §3 |
| 37 | SQ-39 | T-407 | backup and audit export formats | DECIDED 2026-12-01 — (a): SPEC-02 §12.28 — checkpoint + file set + sealed segments; audit export JSON Lines. The forms, the surface and SFT-6.3's halves: DEC-42 (SPEC-02 §12.42 — T-407, 2026-12-07) |
| 38 | SQ-40 | T-311 | Kotlin SDK surface | DECIDED 2026-12-01 — (a): typed commands, suspend calls, `Flow` over Arrow; 2026-12-08: every SDK connects by the one connection string (SPEC-02 §12.43, DEC-43 — T-513) and follows the second audit (TASKS.md M7); a DSL is v1.x (BL-05); starts after the Rust track |
| 39 | SQ-41 | T-504 | index-module seam undefined | DECIDED 2026-12-01 — (a): an in-process trait registered by name, contract-tested with stubs; no dynamic loading in v1; T-504 at M5 |
| 40 | SQ-44, SQ-45 | T-315, M6.1 | segment chains: order and append routing | RESEARCH R-1, R-2 — first-pass recommendation in `docs/SHARDING.md` §7.2 |
| 41 | SQ-13 | T-315 | `shared_key` must span several nodes sharing a KeyType | DECIDED — SPEC-02 §12.12 |
| 42 | SQ-47, SQ-50, SQ-51, SQ-49 | M6 | LSN scope, placement metadata, id allocation, replication protocol | RESEARCH R-5, R-6 — first-pass recommendation in §7.2 |
| 43 | SQ-46, SQ-48, SQ-52 | M6.5 | cross-shard effects; derived graphs; milestone | RESEARCH R-3, R-4 — first-pass recommendation in §7.2; cuts on the composition axis only (DECIDED) |
| 44 | SQ-53 | T-315 review | SGT-12.2 corrupts "index bytes" — SPEC-03 has no index artifact | DECIDED — DEC-09: SGT-12.2 reworded to the derived-view fact; no index image in v1 (revisit trigger: BL-03) |
| 45 | SQ-54 | T-321 | the kernels `aggregate`, `latest-per-node`, `top-k` have no task and no request surface | DECIDED — SPEC-02 §12.14; IMPLEMENTED in T-321 (2026-11-30) |
| 46 | SQ-55 | T-316 | the CLI's textual grammar (value literals, rows, schema-op lines) has no definition | DECIDED 2026-11-29, with SQ-31 — type-directed literals resolved against the catalog; one code-owned parser, golden-tested (SPEC-02 §12.16) |
| 49 | SQ-56 | T-316 review | `schema plan` numbers planned steps, a set is two — not file lines | RECORDED 2026-11-30 — recommendation (a): keep, documented in `docs/CLI.md` |
| 50 | SQ-25 | T-316 review | the §9.14 readings — "temporal" = a Timestamp / Duration attribute; bool has no frame stage | CONFIRMED by the owner 2026-11-30 |
| 51 | SQ-57 | T-318 | the grant model over the containment tree — graph, subtree, node — and its edge cases are not written down | DECIDED 2026-12-01 and IMPLEMENTED in T-318 — SPEC-01 DEC-16/17/18, SPEC-02 §12.18, SPEC-03 §9.12a; `docs/MODEL.md` §6a |
| 52 | SQ-58 | T-317 review | no op edits a set's members, and no command deletes a cell — so an attribute that ever joined a set can never be removed | DECIDED 2026-11-30 — SPEC-01 §19 DEC-15: a schema update never deletes data; (a) for v1; v2 lifecycle ED-41 |
| 53 | SQ-59 | T-317 review | SGT-13.1 names a code the §7 registry does not have (`NON_MONOTONE_PREDICATE`) | DECIDED 2026-11-30 — SPEC-01 §19 DEC-14; the row is corrected in place |
| 47 | ED-36 | T-501 | the whole host config is parsed and read by nothing; three `storage` keys can have no effect in v1 | RECORDED 2026-11-29 — T-316 wires the kernel limits; the rest lands with its task |
| 48 | ED-37 | T-322 | a database directory has no single-writer lock — two opens corrupt the journal | RECORDED 2026-11-29 — FIXED in T-322 (kernel-held `LOCK`, ARCH §4) |
| 54 | SQ-60 | T-324 | engine-fired transitions execute no effects — state motion only | DECIDED 2026-11-30 — SPEC-01 §19 DEC-11; IMPLEMENTED in T-324 the same day |
| 55 | SQ-61 | T-318 | a GUARD edge's `lag_ms` / `deadline_ms` / `predicate` have no kernel surface | DECIDED 2026-11-30 — SPEC-01 §19 DEC-13; IMPLEMENTED in T-325 the same day |
| 56 | ED-38 | T-317 review | three defects on the engine's timer path, hidden while journal time never moved | FIXED in T-317 |
| 61 | SQ-63 | T-507 | damage in the journal BEFORE the last snapshot: the rebuild-from-snapshot cannot restore the prefix's machine-local facts, and the journal cannot start above LSN 1 | DECIDED 2026-12-01 — SPEC-03 §9.12b: a `machine.v<N>` sidecar at every checkpoint (option (b)); the horizon (ED-16) is re-studied on the M5 evidence; implement T-507 |
| 60 | ED-42 | T-318 | `children_state` was never re-read; a parent's `Enabled` flips were never announced; a child was accepted in a foreign graph | FIXED in T-318 (2026-11-30) — the half that waits on nothing |
| 57 | ED-39 | T-317 review | a guard on a τ with a lag poisoned the kernel; a lag elapsing was no evaluation point | FIXED in T-317 (SPEC-01 §19 DEC-12) |
| 58 | ED-40 | T-318 | two GUARD edges with the same σ between one source and target — only the first is ever fired | FIXED in T-325 — every matching edge is evaluated, each with its own lag |
| 59 | SQ-62 | M4 (the Kotlin SDK) | where the SDKs live — one repository or one each | DECIDED 2026-11-30 — (b): the Rust workspace stays, one repository per non-Rust SDK, the contract produced here (ARCHITECTURE §3) |
| 62 | SQ-64 | T-319 | the control TLVs §12.19 does not pin, RESUME's place in the handshake, `NO_OPEN_TXN` missing from the registry | DECIDED 2026-12-01 — (a) with reservations + RESUME (b): SPEC-02 §12.23 (…, RESUME between PARAMS and AUTH — CONFIRMED 2026-12-01); IMPLEMENTED |
| 63 | SQ-65 | T-319 | ARCH §8 says async session tasks; the listener is one thread per connection | DECIDED 2026-12-01 — (a): SPEC-02 §12.24 amends §12.8 — threads until a profile's session target (§12.26, CONFIRMED 2026-12-01) or QUIC requires a runtime; the model becomes host configuration |
| 64 | ED-44 | T-303 | the SCRAM cooldown never ends (no clock in `cooldowns`) | FIXED 2026-12-01 — the cooldown lasts `auth.failure_cooldown_ms` on the engine's clock, then the source starts over; `auth.failure_threshold` is config (`lattice-wire` auth_wpt4 +1) |
| 65 | ED-45 | T-319 | watch fan-out resolves `readable_nodes` per session per committed unit | MEASURED 2026-12-01 (T-320): 1000 units to 5 subscribers in 0.26 s, ~50 µs per fan-out call at ~1000 nodes; O(nodes) per call — stays open for T-508's scale targets; RE-MEASURED 2026-12-02 (T-410, events carrying their references): 0.24–0.39 s over five runs, median 0.28 s — no cost to the fan-out |
| 67 | ED-47 | T-319 | `LINK`'s params: `AUX 0x0034` in the listener, a byte of `EDGE_ID` in the wire crate's decoder | FIXED in T-319 (SPEC-02 §12.22: `AUX 0x0034`, the decoder re-pointed) |
| 68 | ED-48 | CI | the workflow file was never parsed by anything local — the tag job's YAML scalar was invalid for two days (found by the owner 2026-12-01) | FIXED — the job runs `cargo run … -- release --verify-tag`; `latticedb` ci_workflow parses the file and `sh -n`s every `run` |
| 69 | ED-49 | T-109 | the reader-grace GC read a superseded file's age in whole seconds — with a zero grace the previous snapshot survived a fast run and not a slow one (P8); found by CI 2026-12-01 (the oracle's D4, seed 462) | FIXED — a zero grace removes at once, a timed one is read in full; and the previous generation is kept whole for the §8 fallback (SPEC-03 §9.12c); `storage_seams` 4, `kernel_oracle` 1, `machine_sidecar` 1 updated |
| 71 | ED-51 | T-320 | §6's `WATCH_PAUSED` notice is not carried: a stalled subscriber is not told that the server waits for its credit (its events simply wait) | RECORDED 2026-12-01 — a NOTICE frame (control `0x0E`, the last free type in the block) with T-406; WPT-6.2's isolation half is proven without it |
| 72 | ED-52 | T-319, T-527 | the Host process has no reload trigger (`ServeHandle::reload` exists; nothing calls it) and does not pick up databases registered while it serves | **ED-52: deferred to the admin-plane task (owner-confirmed 2026-12-11, option 1B).** Correctness intact, observability lacking. Live-registry half closed 2026-12-11 (T-515; SPEC-02 §12.56, DEC-54): wire `DATABASE_CREATE` serves at once. Mitigations (T-527): the tool's result names it (`served` field), the Host's refusal names it and logs `host.database_unserved`, a test pins it. Target: a database is served at once through both channels — the registry's own atomic write as the trigger, and the same internal attach for both channels (1B). DEC at implementation |
| 73 | ED-53 | T-303 | a policy rule's `tls_state` matched the connection's exactly, so a `require` rule refused a client that presented a certificate | FIXED 2026-12-02 (T-402): a rule's state is the connection's minimum — SPEC-02 §12.31 (b) |
| 74 | ED-54 | T-319 | the PROXY v2 footgun guard (WPT-3.3) was codec-level only: the live listener parsed the signature as a frame header and answered `expected HELLO` | FIXED 2026-12-02 (T-402): the listener peeks the first bytes and closes at once, logging `PROXY_V2_UNEXPECTED` |
| 75 | ED-55 | T-402 | the crypto provider behind rustls is `ring`, not rustls's default `aws-lc-rs`: leaner builds, no cmake, the same TLS 1.2/1.3 | RECORDED 2026-12-02 — revisit only if a release ever needs FIPS (then `aws-lc-rs` with its `fips` feature; a one-line change in `tls::provider`) |
| 76 | ED-56 | T-402 | three faults in the listener's TLS stream, each invisible below ~4 KiB: a socket read fed once (rustls takes 4 096 bytes), a poll before reading plaintext the connection held, a frame left in the connection (`write_all` never flushes) | FIXED 2026-12-02 — found by the live tests at 8 KiB, 20 KiB and 48 KiB; MODEL §8a states the discipline; mutations M67–M69 |
| 78 | ED-57 | T-325/T-319 | `LINK`'s GUARD parameters (σ, τ, lag, predicate — DEC-13) do not cross the wire: the listener builds every LINK with `guard: None`, though T-325's row says they were re-pointed with T-319 | FIXED 2026-12-02 (T-409): four tags beside `aux` (`0x0035–0x0038`) decoded into `Command::Link {guard}`; on any other edge kind the kernel refuses them `INVALID_KIND_PARAMS` — SPEC-02 §12.33 |
| 79 | ED-58 | T-402 | `LINK`'s `aux` was read as a `u64`; §12.22 pins it a `u32`, so a conforming client's params read as 0, silently | FIXED 2026-12-02 (T-406): read as the `u32` it is, a wrong width `INVALID_KEY` |
| 80 | ED-59 | T-319 | `WATCH_SUB`'s ACK carried no `request_id` (§12.19: every reply does) | FIXED 2026-12-02 (T-406) |
| 81 | ED-60 | T-319 | a watch on a subtree was registered without a grant check: delivery was filtered by subject, but the refusal §12.18 (b) requires was missing | FIXED 2026-12-02 (T-406): `Kernel::authorize_watch` — `FORBIDDEN` by name, journaled |
| 82 | ED-61 | T-406 | cursors were removed only by a fetch of their own session: a session that ended with cursors open kept them for the process's life | FIXED 2026-12-02: `Kernel::forget_cursors` at session end, `gc_cursors` past the idle TTL (§8's server-side GC) |
| 77 | ED-62 | T-406 | a fetch read one page ahead; a CANCEL dropped the pending page and the cursor had moved past rows the client never saw | FIXED before merge (2026-12-02): a page is sized to the credit there is before it is made (MODEL §5) |
| 83 | ED-63 | T-308 | no task carries `SCHEMA_PLAN`/`SCHEMA_TXN` over the wire — the op encoding (the `0x0120` pool, "the largest family") exists only against a fake; an SDK or the MCP gateway cannot change a schema remotely | FIXED 2026-12-02 (T-409): both frames carried — 31 kinds, 69 fields with one meaning a number; the registry golden pins every number — SPEC-02 §12.33 (DEC-33) |
| 84 | ED-64 | T-409 | a dry run ran the catalog's plan alone: an op with a live reference (R13) — or a default that does not conform (R6) — was accepted by the plan and refused by the commit | FIXED before merge 2026-12-02 (T-409): `EngineState::fold_kernel_refusals` folds the kernel's checks into the plan's rows (`rule`, `path`), so the dry run says what the commit would — SPEC-02 §12.33 |
| 85 | ED-65 | T-320/T-406/T-409 | three mutations (M22, M22b, M26) were false kills: their anchors went stale under T-406 and T-409, they failed to compile, and the script counted a compile failure as a kill — so three behaviors were believed covered when no test ran against the mutant | FIXED 2026-12-02 (T-409's full run): the three re-pointed so they compile; M22b then survived until `a_watch_that_sent_nothing_resumes_from_its_start` was written; the script reports a mutant no test ran against as `BROKEN`, never as killed |
| 86 | ED-66 | T-319/T-402 | `a_frame_in_two_parts_survives_a_wake_in_between` left its watched session idle and unattended for the whole setup of a second connection, with a 300 ms keepalive budget: on a machine whose disk stalls, the server closed the silent session before the half frame was written, and the test died `BrokenPipe` — the server doing what §5 says | FIXED 2026-12-02: the writer connects first, the budget is twenty intervals, and a keepalive PING is answered, not treated as a fault; M45–M47 still killed |
| 130 | ED-46 | T-319 | `EVENT` carries no `delta` | CLOSED 2026-12-02 (T-410): the references SPEC-04 §6's shapes need are on the wire — SPEC-02 §12.34 (DEC-35), the `0x0180` pool, pinned at emission (DEC-34); `event_delta 0x0078` stays reserved, never written |
| 87 | ED-67 | T-410 | a node spawned by an action's effect (an engine-authored `ADD_VERTEX`) raised a state event and no `node_added`, while a guard's spawn raised both | FIXED 2026-12-02 (T-410): the spawn's `node_added` carries its type and parent, and its initial state `cause: effect` — SPEC-02 §12.34 |
| 88 | ED-68 | T-319 | the listener answered a client's PONG with `ERROR "unexpected frame"`: the session loop had no arm for it, so a client answering a keepalive got a frame it never asked for — and one pairing replies in order got it as its next reply | FIXED 2026-12-02: a PONG is taken, answered with nothing; SPEC-02 §12.36; `a_pong_answering_the_keepalive_is_taken_and_leaves_nothing_on_the_stream`, M172 |
| 107 | SQ-79 | T-517 (rework), T-513, T-516, T-518 | **The file system layout of a LatticeDB installation — the lifecycle.** The owner (2026-12-08, on ED-84): an application meets the FHS (executables, `/etc/<app>`, `/var/lib/…`, `/usr/share`, `~/.config/<app>`, `~/.cache`); it has a lifecycle install → configure → run, and we were redefining it ad hoc. `docs/INSTALLATION.md` is the research (FHS 3.0, UAPI.9, XDG; PostgreSQL upstream and Debian, MariaDB, ClickHouse, Redis) and the proposal: three roots (configuration `/etc/latticedb`, data `/var/lib/latticedb`, runtime `/run/latticedb`; XDG for a user), one rule for relative paths, a search order, `init`'s three forms | DECIDED 2026-12-08 (the owner: "Approved! Go ahead!") — D1–D8 as recommended; SPEC-02 §12.49 (DEC-49); implemented in T-517's rework. Still tasks: the system package (deb/rpm, the unit, sysusers, tmpfiles — proposed) and the image (T-518). **Erratum (2026-12-09, the owner's option 1):** commit `ce3c106`'s message says "SQ-49 (SQ-79)" — it pointed at a wrong SQ-49 instead of SQ-79; SQ-49 does not exist. The history is not rewritten; DEC-49 is the record |
| 106 | ED-84 | T-516 | `latticedb-cli` resolves a config's relative paths (`auth.verifier_path`, `observability.log_dest`) against the WORKING directory; `latticedb serve` resolves them against the Host directory. A Host that `init` made names `secrets.toml` relatively, so a `user create` run from another directory writes a second secrets file there — found on T-517 by running the hint `init` printed | CLOSED 2026-12-08 (SQ-79 → DEC-49): one rule for relative paths — relative to the directory of the configuration file — for `serve` and for the tool, from any working directory; `latticedb-cli` finds the configuration by the same search order |
| 108 | ED-85 | T-514, M5 | **A writer lock outlives its owner in a process that forks.** Found on T-513's gate (2026-12-09): `host_serve`'s tests failed one suite run in three with "open in another writer" on a database the same thread had just closed. A forked child holds a copy of every descriptor open in the parent until it execs — `<database>/LOCK` included — so `close` → `open` in one thread can be refused while a child of another thread is between its fork and its exec; a std-only probe reproduces it in seconds | FIXED for the tests: a test that holds a lock and a test that launches a process do not overlap (`latticedb_tests::alone`, in the six binaries that do both — 3 × 800 green after). DECIDED 2026-12-09 (the owner: "B + D - approved!") — SPEC-03 §8, DEC-50: the rule in the contract, the kernel's process check (B) and the holder's pid in `LOCK` (D); a bounded wait was considered and not taken; implementation: T-514, step 1, with a test that forks for real |
| 109 | ED-86 | T-514 | **A protocol-error close can reset the peer before it reads the ERROR frame.** Found on T-513's gate (2026-12-09): `tls::wpt_3_3_the_signature_on_a_listener_without_the_flag_closes_at_once` failed one suite run in nine with `write: Connection reset by peer` — the listener answered ERROR for a first frame that is not HELLO and closed with input still unread, which sends an RST (RFC 1122 §4.2.2.13); whether the client's next call is the write or the read is a race of microseconds. Pre-existing: neither the test nor `serve.rs` changed since before T-517 | FIXED 2026-12-09 (**T-524**): the listener half-closes and drains up to the keepalive budget, and says `close_notify` first under TLS; `tls::wpt_3_3` runs its two-write form forty times with a clean end, a pipelined fault and a peer that never closes are driven over TCP and over TLS. DECIDED 2026-12-09 (the owner: "3 - Approved") — SPEC-02 §4 and §12.51, DEC-51: after an ERROR that ends the session the listener half-closes and reads and discards until the peer closes or the keepalive budget ends (existing keys; none added); the silent PROXY v2 close is unchanged. Not taken: fixing the test alone; a contract-only reading. Implementation: **T-524**, before T-514 |
| 110 | ED-87 | — | **The mutation runner leaked what a hung test had started.** Found 2026-12-09, after the owner's note that the session had paused overnight: `subprocess.run(timeout=…)` killed the test it had started, never the test's own children — three `latticedb serve` processes from the 2026-12-08 runs were alive the next day, each holding a database's writer lock (BACKLOG ED-65's cap was the cause) | FIXED 2026-12-09: `tools/mutation/mutate2.py` starts every test in a session of its own (`start_new_session`) and kills the session at the cap and at the end — the three were killed. **DECIDED 2026-12-09 (the owner: "3- approved") — T-525:** the test scratch names are `<name>-<pid>-<seq>`, and pids come round (4 194 304 of them; a lap took about an hour on the dev machine) with the removal's error ignored — 40 379 stale `latticedb-*` directories (4.6 GB) were under `/tmp`, removed by hand, and 11 202 more after one day's runs. One shared helper: a name that cannot repeat, a removal whose failure is reported, a directory removed when its test passes and kept when it fails. Not taken: a sweep by the run scripts (added if crashes become common); the `tempfile` crate (a dependency for seventy lines). **DONE 2026-12-10 (T-525):** `latticedb_tests::scratch` — every test that needs a directory under `/tmp` takes it there (the copies: 30 helper functions and 20 inline sites, across `latticedb`, `latticedb-cli`, `lattice-tx`, `lattice-storage`, `lattice-wire`, `lattice-pooler`, `lattice-client` and the tests crate); a whole-suite run leaves no `latticedb-*` entry under `/tmp` (38 138 before it, 38 138 after). The backlog of the old names — 38 138 entries on 2026-12-10 — stays until swept: not taken here, as decided |
| 116 | ED-90 | T-516, T-503 | **The product makes its own scratch under `/tmp` the way the old tests did.** Found 2026-12-10 on T-525, while replacing the copies: `latticedb-cli`'s `verify` (`cli/src/ops.rs`, `latticedb-verify-{pid}-{counter}`), its `database import` (`cli/src/app.rs`, `latticedb-import-{pid}-{id}`) and the kernel's prefix check (`lattice-tx/src/kernel.rs`, `latticedb-prefix-check-{pid}-{rotation}`) each name a directory by a pid that comes round and drop the removal's error. Measured: none leaked — 0 of each kind against 38 138 stale test directories | OPEN. For T-516 (the tool as a client) and T-503: whether the product keeps a scratch under the temp directory at all, and if it does, under a name that cannot be met and with a removal whose failure is reported. The test helper is not the product's (it is test infrastructure) |
| 117 | ED-91 | T-515 | **The Host's clock loop stopped on any error from a tick.** Found 2026-12-10 on T-515's re-read, before wiring an operator's `ADVANCE_TIME`: `host_serve.rs`'s `clock_loop` read every `Err` from `handle.advance_time` as "the listener is shutting down, or the kernel thread is gone" and broke out of the loop — a `debug!` line and nothing else. The Host's own monotonic clock never lands behind the journal, so nothing reached it; but DEC-44 lets a client holding `administer` move journal time ahead of the clock, and its next tick is then refused `NOT_MONOTONE` — journal time would have stood still for the rest of the Host's life, deadlines never firing, with no warning | FIXED 2026-12-10 (T-515): the kernel thread names the case — `TickRefused::Behind { now_us }` when the tick is at or behind journal time, `TickRefused::Other` for the rest — `ServeError::ClockBehind` carries it to the loop, and `JournalClock::re_anchor(now_us)` moves the clock's origin to where time is (a full interval of quiet first; the next tick is ahead of the operator's word). Said at info: `clock.re_anchored`. Test: `latticedb` `host_serve`'s `an_operators_advance_time_moves_journal_time_and_the_host_clock_follows` — a real Host, a real operator, a deadline armed after the word; it fails in 10 s without the fix. MODEL §11 has the guess |
| 118 | ED-93 | T-515 | **A snapshot was refused over the wire when a vector attribute had no cell at `k = 0` on any node.** Found 2026-12-10 on T-515, while designing the tool-parity test — by reading `graph_view`, before a fixture met it: `GraphView::attributes` names the attributes the SCALAR cells hold ("what the scalar cells hold, for a wire that lays them out by type"), while `vectors` counts every cell at any key. The long `vector_spans` (DEC-45 (6); commit `f079b4d`) resolved an attribute's key through `attributes` — so a vector none of whose cells sat at `k = 0` had a span and no name, and the whole SNAPSHOT was refused ("a vector of an attribute the view does not name"). No fixture of step 3 held such a vector; the embedded tool was never affected (it resolves the key through the lineage) | FIXED 2026-12-10 (T-515): `GraphView::vector_attrs` — the key of every vector attribute the spans name — filled by `graph_view` from the compiled ids, and read by `arrow::snapshot_batches`. Regression test: `latticedb` `reads::a_snapshots_long_batches_say_what_the_kernel_holds` — a `reading` vector no node holds at `k = 0`; the snapshot was refused before the fix. MODEL §11 |
| 119 | ED-92 | T-515 | **The embedded tool printed a node's graph as an internal id.** Found 2026-12-10 on T-515, by running the REAL tool for the parity test (SPEC-02 §12.55, "Tests"): `read-node` printed `"graph":0` and a snapshot's node rows `graph 0` — the graph's numeric id — where the wire carries the key (SPEC-02 §12.32: `graph (string)`); `NodeView.graph` holds the key and nothing read it. Never met before because no test compared a graph field across the two | FIXED 2026-12-10 (T-515): both print the key. Test: `latticedb-cli` `wire_parity::every_field_the_tool_prints_is_what_the_wire_answers` — the tool's JSON against the wire's replies, field for field |
| 120 | ED-94 | T-515 | **The embedded `database drop` could not remove a registered database whose directory was gone.** Found 2026-12-11 on T-515's re-read, before wiring DROP over the wire: `Host::drop_database` opened `<dir>/LOCK` with `create` in a directory that is not there — an I/O error, `cannot open …/LOCK` — so the entry went away by hand only, where the registry header says never by hand. Never met: the embedded tests drop what they create | FIXED 2026-12-11 (T-515): a registered database with no directory unregisters and answers dropped — nothing is there to lock or to remove (SPEC-02 §12.56 (7)). Tests: `latticedb` `host_registry::a_registered_database_with_no_directory_unregisters`, and over the wire `host_serve::the_registry_is_read_over_the_wire_as_the_embedded_tool_reads_it` |
| 121 | ED-95 | T-528 | **Another session's refused command silently drops the open explicit transaction.** Found 2026-12-11 by a kernel probe (P2) while analyzing SQ-83: `Kernel::execute_inner`'s `Verdict::Deny` arm ran `self.txn = None` unconditionally, whichever session held the txn — without inserting into `txns_ended` (breaking DEC-53 and WPT-5.2). The victim's next write then auto-committed and its `COMMIT` failed `NO_OPEN_TXN`. Abusable by any subject with no grant | FIXED 2026-12-11 (**T-528**, with DEC-55): removed unconditional `self.txn = None` in `Verdict::Deny` and guarded `end_failed_txn` by `self.in_txn(session)`; pinned by `kernel_authz::dec_55_and_ed_95_another_sessions_refusal_leaves_open_txn_intact_and_commits` and `kernel_oracle` (1000 logs) |
| 122 | SQ-83 | T-528 (references SQ-82) | **A refusal inside an explicit transaction and the conflict clock.** Found 2026-12-11 (probe P1–P4, beside SQ-82): a refused read, another session's refused read/command, or a refused operator verb (`authorize_admin`, `schema_plan_as`) journals a deny unit (`AUTHZ`, SPEC-03 §9.12a / P9), and `commit_unit` + replay bumped `write_seq` on every unit — causing a live explicit txn's COMMIT to fail `ORDER_CONFLICT` even though a decision changes no state. P2 also dropped another session's open txn (ED-95) | DECIDED & DONE 2026-12-11 (owner: **2A approved**, with P2 / ED-95 fixed in the same change) — **DEC-55** ("a decision is not a writer", SPEC-02 §12.57 / SPEC-03 §9.12a): one rule by record kind, live and replay alike (`unit_changes_state`) — a unit of `AUTHZ` decision records alone does not advance `write_seq`. P9, §9.12a, D6, WPT-7.5, SGT-14.1, SGT-14.3 unchanged. 2B deferred to M5 as **SQ-84**. Implemented in **T-528** |
| 123 | SQ-84 | M5 hardening (2B deferred from SQ-83) | **Should a refused attempt cost a journal unit?** Known cost of 2A (SQ-83 / DEC-55): every authorization denial writes one journal unit (`AUTHZ`, SPEC-03 §9.12a / P9) and syncs, so a subject with no grant can grow the journal by flooding refusals. Alternative 2B moves denials from the journal to the `security` log (`audit export`), amending P9, SPEC-01 §14, SPEC-03 §9.12a, WPT-7.5 and SGT-14.1, adding a kernel security-event emitter, and depending on ED-82 (the file log is lossy at capacity) | OPEN — deferred deliberately to M5 (owner 2026-12-11): revisit with measurements and after ED-82 |
| 124 | ED-96 | T-529 (`kernel_oracle`) | **`CREATE_NODE` with a nonexistent or out-of-range parent panicked the kernel.** Found 2026-12-11 by `kernel_oracle` under T-529 (when a racing session created node 0 while an open txn's scratch held 0 nodes): `EngineState::plan_create_node` indexed `self.arrays().graph_of(p)` BEFORE calling `self.type_key_of(p)?` (which checks `is_alive(p)`), causing an index-out-of-bounds panic on any out-of-range parent id (reachable by any wire client sending `CREATE_NODE { parent: Some(999) }`) | FIXED 2026-12-11 (**T-529**): moved `type_key_of(p)?` before `graph_of(p)`; pinned by `kernel_write_path::ed_96_create_node_with_nonexistent_or_deleted_parent_is_not_found_never_a_panic` and `kernel_oracle` (1000 logs); mutant E01 killed |
| 125 | ED-97 | T-519 (`lattice-client`) | **`Session::poll(within)` could drop a partial frame and desynchronize the stream (client half of ED-50).** Found 2026-12-11 while designing T-519's idle poll loop: `Session::poll` swapped `self.budget = left` before `read_frame` and mapped `Err(ClientError::Idle)` to `Ok(handled)`. If byte 0 arrived just before the short poll slice expired, `receive_exact` timed out mid-header or mid-payload, discarded the consumed bytes, and returned `Ok(0)` | FIXED 2026-12-11 (**T-519**): `read_frame_if_ready` reads byte 0 under `first_byte` (`Ok(None)` iff 0 bytes arrived) and finishes `header[1..]` + payload under the full `self.budget` (propagating mid-frame stalls as `Err(Idle)`). Pinned by `lattice_client::frame::tests::poll_read_never_drops_a_partial_frame` and mutants F01–F03 |
| 111 | SQ-80 | T-514, T-516 | **How does a client learn that the host offers `scram_plus`?** Found on T-514 (rule 11: a name is not a definition). SPEC-02 §4 says a client MUST offer channel binding (`tls-server-end-point`) when the server advertises `scram_plus` — but PARAMS carries no list of methods (it carries the protocol version, the capabilities granted, the frame clamp and the resume TTL), and no capability bit says it. Today the crate's caller says whether to bind (`Credentials::Password { channel_binding }`); the tool (T-516) would have to guess | DECIDED 2026-12-09 (the owner's direction, four points answered) — SPEC-02 §4 and §12.52, DEC-52: the mechanism negotiation is the advertisement, no new wire element. The client offers `scram_sha_256_plus` under TLS unless binding is disabled; the host completes what was offered or refuses it by name (`CAPABILITY_MISMATCH`, hint `SCRAM-SHA-256-PLUS` — apart from `AUTH_FAILED`); `require` aborts on that refusal, otherwise one plain attempt on a new connection under a verified TLS peer and none under `tls = require`; a plain-only rule takes a bound exchange; the caller states a policy (`require`, `disable`, nothing) and no key joins the connection string in v1; the host's decision and AUTH frames name the variant that ran. Implemented in T-514 |
| 112 | SQ-81 | T-514 (WPT-1.1), T-516 | **A write behind a failed command inside an explicit txn: one rule at every reach distance?** Found 2026-12-09 by WPT-1.1's three-distance comparison in T-514, on the first workload that continued past a failure. Today the same command sequence diverges. Over the wire (SPEC-02 §12.30, T-320) the host answers the next write `NO_OPEN_TXN` until the client's TXN_ROLLBACK or TXN_COMMIT — the rule is the **server**'s, written for a client that pipelines and may not have seen the failure. Through library calls the kernel ended the txn at the failure (WPT-5.2: `kernel_write_path`'s "a failing command aborts the txn", `commit_txn` and `rollback_txn` then `NO_OPEN_TXN` — there is nothing left to end) and the next `execute` **runs as auto-commit**. So "identical command semantics over UDS, TCP+mTLS and library calls" (WPT-1.1) has one exception for a caller that goes on after a failure it has seen — and T-516's tool ("identical text in both modes") meets it too: an embedded script's next write commits, the same line over the wire is refused. **Options.** (1) *One rule in the kernel:* after a failing command in an explicit txn the session's txn stays ended until `rollback_txn` / `commit_txn`; a write and a `begin_txn` are refused `NO_OPEN_TXN` meanwhile (a per-session flag the two calls clear). For: the same sequence means the same thing at every distance — WPT-1.1 without a caveat, T-516 without a special case; the hazard §12.30 guards against — a write meant to be transactional running as auto-commit after an error the caller ignored — is a library caller's hazard just the same. Against: library ergonomics (one call the caller must not forget, refused by name if it does); a kernel change outside T-514's row — a small task of its own, with `kernel_write_path`'s WPT-5.2 test extended and MODEL §8a / SPEC-02 §12.30's scope sentence amended. (2) *Keep both rules and write the asymmetry down* (MODEL §8a, §12.30): a library caller's command after a seen failure is an auto-commit command; a wire session's is refused until it ends the txn; the tool's client backend sends TXN_ROLLBACK at a failure to keep its text identical, and `lattice-client`'s documentation says so. For: no kernel change; the wire's rule was written for the wire. Against: the headline property carries a caveat; an SDK built on the client library behaves differently from the same code embedded. (3) *The client crate mirrors the library* for a synchronous caller: it remembers an open explicit txn and sends TXN_ROLLBACK itself when a request in it is refused — never while requests of its own are still in flight. For: library semantics through the wire. Against: a protocol step hidden; two behaviours inside one client, split by an in-flight count a caller cannot see. **Rec. (1)**, as its own small task before T-516. Until it is decided, T-514's comparison holds either way: both distances do `begin, the failing command, rollback`; the wire leg alone asserts §12.30 (a write behind the failure is `NO_OPEN_TXN`), **DECIDED 2026-12-10 (the owner: "WPT-1.1 - first option approved!") — DEC-53 (SPEC-02 §12.53): the rule is the kernel's.** Any refusal while the session's explicit txn is open ends the txn, and it stays ended until that session's `rollback_txn` (acknowledged) or `commit_txn` (refused `NO_OPEN_TXN`, "nothing was committed"): a command of the session and a `begin_txn` are refused `NO_OPEN_TXN` meanwhile, at every reach distance; another session is untouched. On the wire the listener keeps only the request's number. Implementation: **T-526** |
| 113 | ED-88 | T-514 | **The ACK of a transaction frame echoed no `request_id`.** Found 2026-12-09 by T-514's typed client (`ack_of` reads the id of every ACK; the harness reads replies strictly in order and had never looked): `serve.rs` framed the ACK of `TXN_BEGIN`, `TXN_COMMIT` and `TXN_ROLLBACK` from what the kernel answered alone — an empty map, or two LSNs — while every other ACK goes through `ack_payload(request_id, …)`. SPEC-02 §2 and §12.19 (5) bind every reply to echo its request's id; a client that pipelined could not pair the ACK | FIXED 2026-12-09 (T-514): the id is put into the ACK. `wpt_sockets`' WPT-5.2 asserts it — on BEGIN's ACK, on COMMIT's refusal, and on a committed txn's two ACKs paired by id (it failed before the fix); T-514's three-distance workload reads every ACK through `ack_of` |
| 114 | SQ-82 | T-516 (and every SDK); T-317/T-322's txn semantics | **Does the Host's own clock count as "another writer" to an open explicit txn?** Found 2026-12-09 by T-514's binary-distance test (WPT-1.1 against the real `latticedb serve`): an explicit txn was refused at COMMIT with `ORDER_CONFLICT` about one run in two. The Host's clock loop commits an `ADVANCE_TIME` unit every `engine.timer_wheel_tick_ms` (SPEC-03 §9.12: 10 ms in `dev`, 5 in `laptop`, 1 in `server` and `analytics`), every committed unit moves `write_seq`, and `commit_txn` refuses when `write_seq != base_seq` (`kernel.rs`, `commit_txn_inner`) — so a tick that fired nothing between a client's TXN_BEGIN and TXN_COMMIT reads as another writer. Over the wire a txn is at least three round trips. Library calls never saw it (no clock loop in-process, a window of microseconds), nor did the socket tests (the in-process listener has no clock loop). Under the `server` profile nearly every multi-round-trip txn would be refused: T-516's `txn` over the wire and every SDK's transaction meet it. **Options.** (1) *Time is not a write:* an `ADVANCE_TIME` unit that fired nothing moves every open scratch's clock with the live one and is not a conflict; a tick that fired something (timer-authored actions) is a write like any other and still conflicts. For: a global fact stops reading as a rival writer; the common case — a tick with nothing to fire — conflicts with nobody; replay is unchanged, the records applying in journal order. Against: a kernel change — a scratch's `logical_us` follows the live one through a tick, commands planned before a tick keep the time they were planned at — a small task with a DEC (SPEC-03 §9.12, and §5's reading of `ORDER_CONFLICT`), `kernel_write_path` and a binary-distance test extended. (2) *Keep the rule; clients retry:* the hint already says so, and `lattice-client` would gain a `transaction(..)` that replays a txn on `ORDER_CONFLICT`, bounded. For: no kernel change. Against: at a 1 ms tick a txn of several round trips retries many times and can starve; every SDK must reimplement it. (3) *Conflict by domain* — the subtree locks' conflict domains in place of one `write_seq`: finer, but a time unit is still a unit, and it is the larger change. **Rec. (1)**, as its own task before T-516. Until it is decided T-514's workload retries the commit on `ORDER_CONFLICT`, bounded, and the binary-distance test is deterministic in its outcome. *Found 2026-12-11 (T-515), by a probe in `kernel_authz`:* the same holds for a refusal the session's own txn did not cause to end — a denied READ, or a refused operator verb (`CHECKPOINT`, the lifecycle verbs): its deny unit moves `write_seq` (22 → 25 by the probe) while the txn stays open, and the session's own COMMIT is then `ORDER_CONFLICT` — its own refusal is "another writer" to it. An `AUTHZ` unit is a unit; whichever way SQ-82 is decided, that unit is the same case — split into **SQ-83** (DEC-55). **DECIDED & DONE 2026-12-11 (owner: option (1) accepted):** "time is not a write" — **DEC-56** (SPEC-02 §12.58 / SPEC-03 §9.12); implemented in **T-529** (quiet `ADVANCE_TIME` with `due_timers == 0` does not advance `write_seq`, live and replay alike; untouched open scratch tracks `logical_us`, staged scratch keeps its planning instant to avoid `apply_journaled` poisoning on commit; `workload.rs` retry loop removed) |
| 115 | ED-89 | T-509 (the evidence reports) | **`tools/test-evidence/gaps.toml` did not parse.** Found 2026-12-09 on T-514, while editing the `latticedb.wpt11_client` set: a note written that day holds `SPEC-02 §1's "library calls"` inside a double-quoted string, unescaped — `tomllib` refuses the file ("Unclosed array"), so `tools/test-evidence/run.py`'s `load_gaps` would raise on the next report, and no report was run since the note was written | FIXED 2026-12-09 (T-514): the quotes are escaped; the file loads again (31 sets). Not taken: a test of the file in the suite — the evidence runner has none of its own; `python3 -c "import tomllib,sys; tomllib.load(open('tools/test-evidence/gaps.toml','rb'))"` is the check |
| 105 | SQ-78 | T-516 | **A subject name's grammar.** None is written: `user create` takes any non-empty name, SCRAM's `n=` is a `saslname` that must escape `=` and `,` (RFC 5802), the policy table matches a subject exactly or by a trailing `*`, and the journal's `AUTHZ` records carry it. `latticedb init` takes the SPEC-01 §2 key grammar for its first subject and says so (DEC-46) | DECIDED 2026-12-08 (the owner: "of course we need it for each subject … based on already defined common rules and principles") — the SPEC-01 §2 key grammar for EVERY subject; SPEC-02 §12.48 (DEC-48); implemented: `user create|passwd|drop`, `--subject`, `init`, the secrets file's writer and parser, the identity map, the kernel's `GRANT`/`REVOKE` |
| 104 | ED-83 | — | the host config's 64 keys have no reference a client reads: the units are in the key names, the clamps and the meanings only in code and in `config_wpt10`'s tables; `latticedb config show` prints a profile without its files' comments, and `config validate` says only that a value is outside a clamp | OPEN 2026-12-08 (found on T-521) — proposed: a per-key reference (unit, clamp, meaning, reload class) beside the set T-517 generates; the owner's call where it lives |
| 103 | ED-82 | T-503 | the log written to a file is LOSSY at capacity: `tracing_appender::non_blocking` drops a line when its channel is full (128 lines by default) — on the `security` channel too, which an audit must not lose | OPEN 2026-12-08 (found on T-521) — `lossy(false)` would exert backpressure on the writer (the kernel thread would wait on a slow disk); the dropped-line counter is exposed by the crate and by no metric. For the architect pair: which, and whether the admin plane reports the counter. Proposed for T-503 (audit export complete) |
| 102 | ED-81 | T-521 | a one-shot command's last log lines were lost with it when `observability.log_dest` is a file: the writer is non-blocking and its guard sat in a static — never dropped, never flushed — so 16 of 20 `user create` left the day's file empty, and the audit channel a file log exists for was unreachable | FIXED 2026-12-08 (T-521): `latticedb::logging::flush` — the tool after every command, the Host after its stop; 40 of 40 logs whole — SPEC-02 §12.47 (4); `f2_the_shipped_example_…` (eight processes, each log whole), `latticedb` logging |
| 101 | ED-80 | T-522 | the shipped evidence exercised `--profile dev` and the DEBUG binary only (the audit's F8): the other three profiles, `--config`, `audit`, `user`, the network settings and the release binary are untested in what a client sees | CLOSED 2026-12-11 (**T-522**) — `run.py --release`, `cli/tests/client_server_e2e.rs` (all four profiles `dev`/`laptop`/`server`/`analytics`, `--config`, `init --tcp` + `serve` + `latticedb-cli --connect` over UDS & TCP+STARTTLS `verify_full`, `script -`, live `shell` watch, server JSON file log → `audit export`/`verify`, `user` + backup/restore under `--config`), release report `004-2026-12-11-release-full-3eaf1a2` (929/929 green, 879 pairs, 0 unpaired, 0 secret hits) |
| 100 | ED-79 | T-521 | `NOT_MONOTONE: NOT_MONOTONE: …` (the audit's F7): the validator puts the code into the reason text and the tool prints the code and the reason | FIXED 2026-12-08 (T-521) — a reason names no code: R2, R3, R7, R11 and R12 in `lattice-validate`, and the engine's `ParamError`; the code is the `KernelError`'s alone. The same mechanism had doubled `CONTAINMENT` and a GUARD's `SCHEMA` reference — SPEC-02 §12.47 (5); `a_reason_names_no_code`, `a_param_error_names_no_code`, `f7_a_refusal_names_its_code_once` |
| 99 | ED-78 | T-521 | time travel's bound — the oldest readable epoch is the retained one — is real and documented nowhere a client reads (the audit's F6) | CLOSED 2026-12-08 (T-521) — said in `docs/CLI.md`, the kit's guide and `--help`; read in `docs/MODEL.md` §7. The bound is the MANIFEST's `created_lsn`: a CLI test takes a checkpoint and is refused `NOT_FOUND` below it, naming the oldest readable epoch (`f6_time_travel_reaches_back_to_the_last_checkpoint_only`) |
| 98 | ED-77 | T-520, T-519 | `script` reads its whole input before it executes, and there is no long-lived session: `watch` and transactions work in bursts only (the audit's F5) | CLOSED 2026-12-11 — **T-520** (`script -` streams line-by-line with immediate flush) and **T-519** (`latticedb-cli shell` interactive session over network or embedded directory with live `watch sub|unsub|list`, multi-line txns, page-by-page cursors, keepalive while idle, `.help`/`.format`/`.watches`/`.quit`) |
| 97 | ED-76 | T-521 | in the embedded mode a write `--subject bob` succeeds with no credentials and is attributed to bob; the commands suggest security that does not act there and nothing says so (the audit's F4) | CLOSED 2026-12-08 (T-521) — by design (SPEC-02 §4 `trust`, DEC-18 (a)), now said plainly in `--help`, `docs/CLI.md` ("The embedded mode trusts the operating-system user") and the kit's guide: no password is asked, no grant is checked; `--subject` is a label, not a login; `user` and `grant` act on the server's sessions. `f4_…` pins the words and the behaviour |
| 96 | ED-75 | T-521 | `link --guard …,predicate=attr_cmp(amount,gte,5)` exits 2: the grammar splits on the commas, and `--help` says `predicate=r` without saying it is a rule's key (the audit's F3) | FIXED 2026-12-08 (T-521, the plan's R4) — the grammar is unchanged: a guard's predicate is a rule's key. `--help` and `docs/CLI.md` say so; a call on the flag is a usage error naming the call and the way out (`rule create <key> <call>`) — SPEC-02 §12.47 (3); `f3_a_…`, `f3_b_…`, `f3_c_…` |
| 95 | ED-74 | T-521 | `--config` requires all 66 keys (by design), nothing prints a profile as TOML, no example ships, and a missing parent table is reported in its child's section — the auditor could not produce a valid file in six attempts, so the audit channel is unreachable from a client (the audit's F2) | FIXED 2026-12-08 (T-521) — `latticedb config show <profile>` prints a profile as a TOML file that reads back as the same configuration; `examples/audit-log.toml` ships (the kit carries it, the guide has a section); an error names the place of its key (a missing top-level table is at the top level); `--help` names the way — SPEC-02 §12.47 (1). The file holds 64 keys (`config_wpt10`'s inventory). Found by the example's test: ED-82 |
| 94 | ED-73 | T-521 | a text `snapshot` prints only the cell at `k = 0` of a vector attribute, with no count: a client reading text believes there is one value (the audit's F1) | FIXED 2026-12-08 (T-521) — `GraphView.vectors`: per node and vector attribute `count`, `first_k`, `last_k`, as of the epoch and inside the scope, filtered by grants like the rows. The tool's row of a vector is `kind: "vector"` with the three fields; in text `10 (the first cell of a vector of 4, k 0…3)`; a vector with no cell at `k = 0`, invisible before, is listed too — SPEC-02 §12.47 (2); `f1_a_…`…`f1_c_…`, `a_snapshot_counts_each_vectors_cells_…`, `a_filtered_snapshot_counts_no_vector_…` |
| 93 | SQ-77 | T-512 | **"default manifest generator"** — the owner's words (2026-12-08) for a part of the V1 CLI tools that precedes every SDK. A name is not a definition (AGENTS rule 11): which manifest — the project's `MANIFEST.md`, a database's `MANIFEST` (SPEC-03 §2), or a default set of files a server needs before it starts (the policy table and the auth files, which no shipped command creates)? | DECIDED 2026-12-08 (owner: (a)) — the command that writes what a Host needs to start: a materialized configuration, the registry, the policy table, the identity map, the first subject, development TLS material; TASKS.md T-517 ; **DONE 2026-12-08 (T-517)** — `latticedb init`, SPEC-02 §12.46 (DEC-46) |
| 92 | ED-72 | T-509 | `tests/kernel_options.rs` at the `tests` package root was a dead, older duplicate of `crates/latticedb/tests/kernel_options.rs` (369 lines; not a cargo target, never compiled, differing from the live copy) | CLOSED 2026-12-08 — found by the test survey of T-509; removed. The live copy's 3 tests run (`latticedb` kernel_options) |
| 91 | ED-71 | every task | the mutation runner (`mutate2.py`, `mutsync.sh`, `wait_on.sh`) lives in `/tmp/opencode` and died with the 2026-12-04 power-off; rebuilt 2026-12-07. A second hazard, found the same day: a sync that preserves mtimes (`rsync -a`) puts the tree's old mtimes back over artifacts cargo built from a mutated file — the copy kept the last mutants' binaries after a re-sync, and two unmutated baselines failed until the copy's sources were touched | CLOSED 2026-12-08 — the scripts live in the repository: `tools/mutation/` (`mutsync.sh`, `mutate2.py`, `wait_on.sh`, `stress.sh`, a task's `mutants_tNNN.py`, a README), decided by the lead agent under AGENTS rule 14 (test tooling, not a feature); AGENTS rule 15 points there; only the scratch stays under `/tmp/opencode` |
| 90 | ED-70 | T-401 | `resources.allocator.*` (mimalloc, purge delay, THP, huge pages, eager commit) and `storage.arena_structure_bytes` / `arena_parts_bytes` / `arena_sessions_bytes` are parsed, validated and read by no code: no allocator is installed, no arena sized — and SPEC-02 §12.9's "allocator statistics exposed via the admin metrics plane" and §11's "memory arenas" have nothing true to expose | OPEN 2026-12-03 (found on T-401's re-read): the admin exposition names no arena metric rather than invent one (DEC-41 (4)); for the architects — which task wires the allocator and the arenas |
| 89 | ED-69 | T-319/T-402 | Nagle was left on every accepted TCP connection: a reply and the frames behind it are two small segments, and the second waited for the client's delayed ACK — 40.9 ms a pair, measured on loopback | FIXED 2026-12-02: `TCP_NODELAY` at accept, on both ends by SPEC-02 §12.36 (DEC-36); `a_tcp_reply_and_the_frames_behind_it_go_out_back_to_back`, M173 |
| 70 | ED-50 | T-319 | a read that timed out mid-frame dropped the partial bytes; the rest was read as a new frame — a desync for a client that paused inside a frame past the keepalive interval | FIXED 2026-12-01 — a begun frame has the keepalive budget to complete, a tick never cuts it; `wpt_sockets` 2 |
| 64 | SQ-66 | T-319 | the listener's addresses had no config home (`listen_backlog` existed, no socket path or TCP address) | DECIDED 2026-12-01 (delegated, AGENTS rule 14) — `network.listen_uds` (a relative path resolves against the Host directory) and `network.listen_tcp` (empty = none), restart-required, in every profile |
| 65 | SQ-67 | T-319 | the identity map file (`auth.identity_map_path`) had no written form | DECIDED 2026-12-01 (delegated, AGENTS rule 14) — SPEC-02 §12.29: TOML, `[uds]` by uid or `uid:pid`, `[certs]` by CN/SAN URI; strict |


**SQ-01 · RemoveAttribute op missing from the §16 registry · found T-209 ·
owner decision required.** **DECIDED 2026-11-28 (DEC-07):** both ops added; T-317. SPEC-01 §16's closed op registry (28 ops) has
RemoveEnumValue / RemoveRecordField / RemoveState / RemoveRule — but NO
RemoveAttribute (and no DeprecateAttribute). Yet the R13 text explicitly
contemplates "remove attribute referenced by any rule/transition/index/set" as
a rejection reason, which presupposes an attribute-removal path. Current v1
behavior: attributes are eternal (created, codec-altered, never removed) —
consistent with P11 compactness but in tension with the R13 text. Options:
(a) add DeprecateAttribute + RemoveAttribute ops (full lifecycle symmetry);
(b) declare attributes eternal in §16 and reword R13; (c) defer to v2.
Owner call required; any choice = DEC entry.

**SQ-02 · No AlterNodeType / SetAttach op — set-list evolution requires type
replacement · found T-209 · owner decision required.** **DECIDED 2026-11-28 (DEC-08):** `AlterNodeType`; T-317. The §16 registry has
CreateNodeType + DeprecateNodeType but no op to alter a live type's
attribute_sets (attach a new set to an existing type). SPEC-01 §7's active
meta-schema promise ("tenant mutates the catalog whenever needed") currently
forces the deprecate → drain → create-replacement cycle for what should be an
additive change (SPEC-01 §16: "additive ops are free"). Options: (a) add
AlterNodeType {type_key, add_sets, remove_sets} with R13 reference counting;
(b) keep type replacement as the only path and document the migration pattern.
Affects SGT-17.4 ergonomics directly.

**SQ-03 · Data-plane listener has no task (M3 mapping gap) · found T-311 · owner
decision required.** ARCH §13 M3 = `wire` (UDS+TCP full); MANIFEST §8 = "UDS + TCP".
TASKS.md T-301–T-310 delivered codec/state-machine libraries only: `lattice-wire` has
no tokio dependency (SPEC-02 §12.8 assigns it one), no accept loop, no session manager,
no production `CommandSink` (only the test `FakeSink`), and the Host CLI has no `serve`.
Test docs deferred socket-level variants to "T-304's session layer", then to "T-310's
listener" — neither built one. Consequences: M3 exit criteria "pipelined sessions" and
"MCP tool demo" unreachable; T-311/T-312 cannot test against a live server; ED-02 cannot
resolve. Options: (a) new task — listener + session manager + engine adapter + `serve`,
then a WPT socket-level pass (ED-12), sequenced before T-311/T-312; (b) build T-311 on
codec-level mirrors now, live interop later. Any choice = TASKS.md change.
**Resolution (2026-11-28, owner):** option (a), after the core — listeners T-319, WPT
socket-level pass T-320; DEC in MANIFEST §10 "Sequence re-cut".

**SQ-04 · Client-visible control-frame wire contract is unpinned · found T-311 ·
owner decision required.** SPEC-02 §2 says TLV tags are "per §7–§10", but no section
numbers the control-plane tags; the Rust side takes unpacked scalars (`process_hello`) and
its tests call AUTH a "placeholder". Unpinned: (1) TLV tags for HELLO / PARAMS / AUTH /
READY / RESUME / CANCEL; (2) credit renewal — §6 requires the client to renew, the closed
type registry has no WINDOW_UPDATE, Rust grants credit only in-process, so a wire client
stalls after the 64-frame default; (3) `session_secret` — CANCEL requires it, READY never
issues it; (4) ERROR frame — §7 text is `[u16 code][hint][detail]`, Rust emits TLV
request_id + hint string with no code (`CommandSink::execute` flattens errors to
`String`); (5) TXN_BEGIN carries no request_id and gets no reply; TXN_NESTED / NO_OPEN_TXN
surface as Rust `Result` values, not ERROR frames; (6) PING/PONG carry a raw u64, not
TLV; (7) HELLO has no `database` field although the policy table (§4) matches on it (P6).
No SDK or listener can be written without these. Decision = DEC entries in SPEC-02 §12.
**Prerequisite (2026-11-28): must be decided before T-319 (listeners).**

**SQ-05 · PROXY v2 length read little-endian · found T-311 · defect, owner decision
required.** `handshake.rs::parse_proxy_v2_header` reads the 16-bit address length as LE;
the PROXY protocol spec (haproxy.org `proxy-protocol.txt` §2.2) defines it in network
byte order (reference code uses `ntohs`). A standard sender emits `00 0C`; the parser
reads 3072 and fails `ProxyV2Malformed`. The T-302 unit test passes because its fixture
is built with `to_le_bytes()`. Also: a TLV tail after the address block is rejected
instead of skipped, and LOCAL (`0x20`) health-check connections are rejected. SPEC-02 §2
"little-endian everywhere" governs LatticeDB framing; the PROXY header is an external
protocol on the MANIFEST §6 path (L4 LB → LatticeDB). Options: (a) DEC — PROXY v2 follows
the upstream byte order; fix parser + fixtures before T-319 (live PROXY passthrough) and
T-402; (b) keep LE and require LatticeDB-specific proxies.

**SQ-06 · Pooler implementation language · found T-311 · doc contradiction, owner
decision required.** ARCH §3 places `lattice-pooler/` in the Rust workspace ("sidecar
binary … depends: wire") and names only `sdk-kotlin`, `gateway-mcp`, `gateway-rest` as
Kotlin repos. TASKS.md T-405 depends on T-311 (Kotlin SDK); STATE.md described the pooler
as Kotlin. Options: (a) Rust per ARCH §3 as written (reuses the `lattice-wire` codec and
SCRAM client); (b) Kotlin, via DEC amending ARCH §3.

**SQ-07 · Host → Database (P6) has no task · found T-311 · owner decision required.** **DECIDED 2026-11-29 (MANIFEST §10, ARCH §4):** multi-Database in v1 — new task T-322, built BEFORE T-316 (owner).
ARCH §4: `database_id` "assigned at CREATE DATABASE"; P6 / MANIFEST §5: one Host hosts
many Databases (own catalog, journal, node-id space). The repo has `database_id` only as a
snapshot-header field: no database registry, no create/open/list, one database directory
per process, no wire field naming the target database. Options: (a) V1 task (Host
database registry + `database` in HELLO) — milestone to be chosen; (b) V1 = one Database
per Host, recorded here as a declared deferral.
**Research (2026-11-29, T-316 re-read) — (a), as a new task.** The owner went further than the
recommendation on order: T-322 first, so the CLI addresses databases by key from day one.
T-322 also takes the single-writer lock — none existed (**ED-37**). The kernel takes the
id from its caller (`Kernel::create(dir, database_id, _)`), keeps it in the snapshot header
and on every `kernel.*` event; the policy table (SPEC-02 §4) and HELLO's `database` (SQ-04)
match a database by KEY. So a Host needs exactly what a path-addressed directory cannot
give: a key → directory map and an id that is never reissued. **Proposed task T-322 "Host
database registry"** (M3; T-319 depends on it): a Host directory holds one database
directory per key (the key grammar is T-322's to pin — clients type it, so the SPEC-01 §2
key grammar is the natural candidate) and one Host-level `databases.toml`
(`next_database_id`, `key → {database_id, path}`), written tmp → fsync → atomic rename —
the SPEC-03 §2 discipline. It is a HOST file, so "MANIFEST is the only mutable file" (per
database) is untouched. The registry is the id authority; CLI `database create|list|drop`
on `--host <dir>`. **T-316 is not blocked:** it addresses one database by directory
(`--db <dir>`) — the form a registry entry resolves to — and `create` takes
`--database-id` until T-322 assigns ids. Option (b) is one small task cheaper but
contradicts a pillar (P6) and leaves T-319's `database` field with nothing to resolve.

**SQ-08 · Kernel never assembled: no Database facade, no full CLI · found T-311
re-read · owner direction given 2026-11-28.** The kernel crates are tested in isolation,
but no code path runs a command through the ARCH §5.1 spine. Evidence: (1) `JournalSink`
is implemented only by `MemoryJournal` — the sequencer has never written the durable
journal (`sequencer.rs:35` defers the adapter to "the Host binary"); one journal txn per
fact, private `encode_fact` bytes; (2) `FactPayload` carries AttrSet / CellsAppend /
CreateNode / DeleteNode only — no actions, edges, RowAppend, grants or schema txns, and
`MachineGate` only liveness-checks CreateNode / DeleteNode (`gate.rs:101`: "replay through
the arrays path in the host"); (3) the gate does not call `lattice-validate` (R1–R13),
does not run propagation to quiesce, and emits no watches; (4) the M1 exit smoke
(`smoke.rs`) imports core/schema/storage only — it bypasses engine, validate and tx;
(5) the determinism oracle covers storage + schema replay, not engine + tx; (6)
`latticedb-cli` is an empty binary that prints its version, while ARCH §2 defines it as
"ops and smoke tests; library mode + wire mode". **Owner direction:** core + full CLI
first, listeners next, external surfaces (gRPC admin, Kotlin SDK, MCP, REST/WS, SPA,
pooler) last. MANIFEST §8 / ARCH §13 placed the SDK and MCP inside M3.
**Resolution (2026-11-28, owner):** sequence re-cut recorded in MANIFEST §10 and
ARCH §13; kernel assembly T-313 (delivered, in review), read path T-314, full CLI T-316;
the untested kernel spec IDs found by the coverage audit (TASKS.md) are closed by T-313,
T-317, T-318.

**SQ-09 · Logical time has no journal record — timers cannot survive a restart ·
found T-313 re-read · owner decision required.** **DECIDED 2026-11-28 (SPEC-03 §9.12):** `ADVANCE_TIME` record + timer-fired `ACTION`s; Host clock on a configured interval; T-317/T-319. P8 / ARCH §5.4: time enters only
through the timer wheel; "deadlines and lags are journal facts; re-derivable at replay".
But SPEC-03 §6's closed record-type list has no time-advance record, `Machine::logical_us`
is never persisted, and timers are armed at `logical_us` on state entry. Consequences: after
a restart the wheel is empty and `written_us` of restored cells is 0, so `epoch_gte`
predicates and lag/deadline timing diverge from the pre-restart process. T-313 therefore
keeps the timer path out of the journaled write path (no `advance_time` on the kernel) and
does not re-arm timers at open. For the same reason a graph's `created_at_us` ("a
journal-authored timestamp fact") is still supplied by the caller of `SCHEMA_TXN`. Options: (a) DEC adding an `ADVANCE_TIME {to_us}` record
to SPEC-03 §6; timer firings then enter the write path as ACTION records (author=timer);
(b) stamp journal time on every record and derive. Any choice = DEC in SPEC-03.

**SQ-09 · IMPLEMENTED 2026-11-30 (T-317, as decided).** `RecordKind::AdvanceTime = 14`
(appended after the frozen thirteen) and `Command::AdvanceTime {to_us}` →
`Kernel::advance_time` / `Kernel::logical_us`. One unit = the time record + every
deadline firing as a timer-authored `ACTION`. Open rebuilds `logical_us` and every
restored cell's `written_us` from the journal's `ADVANCE_TIME` records (pre-checkpoint
included — the same scan T-313 uses for GUARD params), so `epoch_gte`, lag gates and
deadlines read the same time after a restart and the D2 digest carries both. What remains
open is the wheel: timers armed before a restart are still lost at open (ED-15).

**SQ-10 · No wire code for a state-locked attribute write · found T-313 · owner
decision required.** SPEC-01 §7/§11: attribute locking is a consequence of state
(SGT-7.3) but the closed code registry (SPEC-02 §7) has no code for it and SGT-7.3 names
none. T-313 maps the rejection to `FORBIDDEN` with a "state lock" hint so agents are not
told to request a grant for a lock. Options: (a) keep `FORBIDDEN` + hint; (b) DEC adding a
dedicated code (e.g. `ATTR_LOCKED`). **DECIDED 2026-11-30 (owner): (a) — SPEC-02 §12.17:
`FORBIDDEN` + hint, no new code.** The rule behind it: one code per KIND of failure, and
the hint always carries the specific reason — near-synonyms of an existing code are not
added (the SQ-11 precedent).

**SQ-11 · `CURSOR_EXPIRED` has no code in the closed registry · found T-314 · owner
decision required.** **DECIDED 2026-11-28 (SPEC-02 §12.11):** `NOT_FOUND` + hint; no new code. SPEC-02 §8 says an idle cursor is server-side GC'd and a later fetch
gets `CURSOR_EXPIRED` — but the §7 registry (closed) lists no such code, and T-308's
private value for it collides (ED-20). The kernel reports an expired or unknown cursor as
`NOT_FOUND` with an "expired after N µs idle" hint and a malformed cursor request as
`INVALID_KEY`. Options: (a) keep the mapping and reword §8; (b) DEC adding cursor codes.

**SQ-12 · The engine holds every cell in memory · found T-314 · owner decision required.**
ARCHITECTURE §5.2 / P14 put attribute truth in columnar parts read lock-free (P1: mmap);
the engine's working state is a `BTreeMap` of ALL cells (`Machine::cells`) because
predicates (`attr_cmp`, `latest_cmp`, `cell_count_gte`, …) evaluate over cells. T-314 made
cursors read parts ⊕ staging (so parts are read truth and parity with the engine store is
a tested invariant), but memory still scales with data. Options: (a) v1 keeps the
in-memory store as the engine's working set and states it in ARCHITECTURE; (b) the engine
reads through the column store (a real re-architecture; needed for OLAP-lite sizes).

**SQ-13 · `shared_key` cursor: meaning and parameters · found T-314, corrected by the
owner 2026-11-28 · parameters need owner confirmation.** **DECIDED 2026-11-28 (SPEC-02 §12.12):** key_type · columns? · scope · filter · order(asc). SPEC-02 §8 lists `shared_key`
among the cursor index kinds without defining it. Two implementations GUESSED, both
wrong: T-308's TLV decoder (`SharedKey { key: String }` — a node-set selector) and T-314
("nodes whose scalar attribute equals a value" — removed from the kernel). The model
(`docs/MODEL.md` §5): every other index kind selects a NODE SET; `shared_key` is about
the KEY — the vectors that share a node's key (one KeyType axis per node, SPEC-01 §6)
and, across nodes, the vectors of nodes whose types declare the same KeyType. The
`shared_key` cursor is key-aligned cursor — the `merge-join-on-key` kernel (D-10.4) over
those columns, yielding `(node, k) → {column: value}` records with absent cells, for one
node or for several nodes combined into one columnar table keyed by `(node_id, k)`.
**Proposed parameters (owner to confirm before T-315 builds it):** `key_type` (selects
the nodes by their type's KeyType) · optional column list (default: the vector
attributes effective for those nodes) · node scope (one node / subtree / every node of
that key type) · filter · order. To be pinned in SPEC-02 §8 by DEC.
**Kernel form delivered by T-315 (2026-11-29); readings labelled [D] in `docs/MODEL.md`
§5 — owner review welcome.** `Read::SharedCursorOpen {key_type, attrs, scope, filter}`
→ rows `{node, k, cells}` in `(node_id, k)` order. Default attribute list = the union of
the effective vector attributes over the selected nodes' types (one stable batch
schema); row set = every `k` at which at least one selected vector has a cell, absent
elsewhere. "Filter" has no form of its own in the DEC, so it is the kernel cursor filter
of T-314 per column — a `k` range on the shared axis plus an optional inclusive value
range per attribute; a row whose filtered attribute is absent or out of range does not
match.

**SQ-14 · First `k` of a vector axis · found on the model re-read 2026-11-28 · owner
decision required.** **DECIDED 2026-11-28 (DEC-03):** first `k` = 0 — SPEC-03 §9.1 puts a vector's first element at k = 0 just as a scalar's single cell is at k = 0; the queue's earlier advice (1) was wrong. The kernel numbers a vector's first row `k = 0`; scalars sit at
`k = 0` too (SPEC-03 §9.1). The contract does not say whether the first vector row shares
`k = 0` with the scalar row or starts at `k = 1`. Options: (a) keep 0 and state it; (b)
vectors start at 1 so `k = 0` is only ever the scalar row.

**SQ-15 · Point append at exactly `k == current_max` · found on the model re-read
2026-11-28 · owner decision required.** **DECIDED 2026-11-28 (DEC-04):** refused `NOT_APPENDABLE`. SPEC-01 §6 rejects ks "below current max" and
allows "explicit `k > current_max`"; `k == max` is unnamed. `Validators::r12_append_only`
rejects only `k < max`; the kernel refuses `k <= max` (append-only: the top cell is never
overwritten). Decide and pin one rule.

**SQ-16 · The global epoch marker's unit · found on the model re-read 2026-11-28 · owner
decision required.** **DECIDED 2026-11-28 (SPEC-02 §12.10):** COMMIT LSN. "Epoch" is both the per-node change counter and "the global snapshot
marker" (ARCHITECTURE §4). The contract does not name the marker's unit; the kernel uses
the COMMIT LSN of the last unit a read saw. Confirm, and pin it in SPEC-02 §8
(`at_epoch` takes an LSN).

**SQ-17 · Record field position: declaration order vs the key's trailing digits · found
on the model re-read 2026-11-28 · defect, owner confirmation.** **RESOLVED 2026-11-28:** DEC-02 (SPEC-01 §19) — position = declaration order; fixed in the engine; test `record_fields_are_addressed_by_declaration_order`. SPEC-01 §5: a record cell
carries "a presence bitmask (u64, one bit per declared field position)"; fields added
later read as absent. The engine (`dispatch.rs::field_index`) takes a field's position
from the digits at the END OF ITS KEY (`f0`, `f1`) — a bundle convention — and returns
`usize::MAX` otherwise, so a record with fields `amount`/`note` can never satisfy
`cell_field_count_gte`. Recommendation: position = declaration order (resolve through the
record type), never the key text.

**SQ-18 · `required` and `default` on AttributeDef have no defined behaviour · found on
the model re-read 2026-11-28 · owner decision required.** Both are serialized and never
used. Recommendation: `required` = the attribute must have a value before the node leaves
its initial state (enforced on transitions, not on creation); `default` = returned by
reads when the cell is absent, never stored (SPEC-01 §5 says this for record fields).

**SQ-19 · `write_scope` values · found on the model re-read 2026-11-28 · owner decision
required.** AttributeDef and AttributeSet carry `write_scope: scope?` ("an extra scope
required to write", SGT-7.2). Are the values the five kernel scopes, or free-form names
defined by Roles? Recommendation: kernel scopes only (`invoke_action`, `administer`, …) —
a free-form vocabulary would be a second authorization model.

**SQ-20 · Action `payload_type` is not enforced · found on the model re-read 2026-11-28 ·
owner confirmation.** A transition may declare `payload_type: record_key`; the compiler
checks the record exists, dispatch never checks the payload against it. Recommendation:
reject a non-conforming payload with `SCHEMA` at the check step.

**SQ-21 · Authorization decisions must be journaled · logging facility delivered 2026-11-28 ·
owner decision still required for the record.** P9 / SPEC-01 §14: "every allow/deny decision
lands in the journal". SPEC-03 §6 has `GRANT` / `REVOKE` records but no record type for a
decision. Recommendation: one DEC adding an `AUTHZ` journal record (subject, scope,
target, decision, LSN). **Proposed in detail 2026-11-30 (`docs/ACCESS-CONTROL.md`
§5.6, decision D6):** allow = one `AUTHZ` record in the unit it authorized; deny = a
unit of one `AUTHZ`; trusted subjects write none; replay skips it. Found while
writing it: only `ACTION` records carry a subject today, so an allow cannot ride on
existing records. — The rest of this entry is DONE: the logging facility
(`tracing`, structured JSON events, channels, `security` audit channel with an `info`
floor, no-secrets law) is designed in ARCHITECTURE §12.1 and implemented (`latticedb::logging`,
events on `kernel` / `storage` / `security`); post-v1 items are ED-31.

**SQ-22 · Subjects and credentials: who creates them, where · found on the model re-read
2026-11-28 · owner decision required.** SCRAM needs verifiers in a "host-managed secrets
file (admin-managed; `pg_authid` pattern)"; the policy table names subjects. No command,
plane or file format is defined for creating a user / setting a password. Blocks the CLI
(T-316) and the listeners (T-319). Recommendation: CLI `user create|passwd|drop` writing
the secrets file; file format pinned in SPEC-02 §4. **DECIDED 2026-11-29 (SPEC-02 §12.15)** — the
recommendation below as written.
**Research (2026-11-29, T-316 re-read).** What exists:
`auth.verifier_path` (profiles: `secrets.toml`), `ScramVerifier {salt, iterations,
stored_key, server_key}` with RFC 7677's 4096 iterations (`DEFAULT_ITERATIONS` — a
protocol constant, not a tunable), and NO file parser, writer or text form anywhere:
verifiers are set programmatically (`AuthEngine::set_verifier`). The admin plane LISTS
subjects (`ListSubjects`, SPEC-02 §11) and creates none, and data-plane write semantics
are never exposed there — so subjects are created out of band, as in PostgreSQL (`CREATE
ROLE` is a catalog write by an administrator, never a data-plane fact). Proposal:
- **Who:** the Host operator, through the CLI on the host — `latticedb-cli user
  create|passwd|drop|list` on `auth.verifier_path`. The password is read from the tty or
  stdin, never from an argument (`ps`, shell history).
- **Where, in what form:** the secrets file is TOML (the one host-config language, §12.4),
  one table per subject, file mode 0600:
  ```toml
  [subjects.alice]
  scram_sha_256 = "SCRAM-SHA-256$4096:<salt b64>$<StoredKey b64>:<ServerKey b64>"
  ```
  — the verifier string PostgreSQL and libpq exchange (RFC 5802 §9 StoredKey / ServerKey;
  RFC 7677's fixed 4096), so existing tooling can provision it. A fresh salt on every
  `create` / `passwd`; written tmp → fsync → rename; the server refuses a file readable by
  group or other (PostgreSQL's private-key permission rule). ONE parser and ONE writer, in
  `lattice-wire`, golden-tested — the listener (T-319) loads what the CLI writes.
- **Drop** is refused `HAS_DEPENDENTS` while the database named by `--db` holds a grant for
  the subject — the per-database check PostgreSQL makes (`pg_auth_members` is
  per-database); REVOKE first (the drain discipline).
- **Audit:** `security.subject_created`, `security.subject_password_changed`,
  `security.subject_dropped` — subject name and file path, never a verifier (added to
  ARCHITECTURE §12.1's `security` examples by the DEC).
- **Library mode** stays `trust` (§4): the CLI's database commands run as the trusted host
  subject; `--subject <name>` only names the author recorded in ACTION records — default
  `host`, a constant, never the OS user (a stored byte must not depend on the host, D4).

**SQ-23 · Journal frame cap is enforced only on recovery · found on the model re-read
2026-11-28 · defect.** **RESOLVED 2026-11-28:** fixed — the writer refuses (`FrameTooLarge`) before any byte reaches the segment; the kernel refuses the command `LIMIT_EXCEEDED` before anything is journaled; host limit `journal_max_record_bytes` ≤ the format constant. SPEC-03 §9.10. `journal::recover` treats a frame over 64 MiB as corrupt/torn; the
writer has no cap. A record over 64 MiB (e.g. a row-append batch of large `bytes` values)
is written and then unreadable at the next open — silent data loss. The cap is also a
hardcoded parameter. Recommendation: reject at append with `LIMIT_EXCEEDED`, cap from
`storage` config, batch split in the row-append planner.

**SQ-24 · `DropGraph` ignores live nodes · found on the model re-read 2026-11-28 ·
defect.** **RESOLVED 2026-11-28:** DEC-05 — the kernel rejects `DropGraph` with `R13_IN_USE` while the graph has live nodes; test `a_graph_with_live_nodes_cannot_be_dropped`. The op rejects only when grants reference the graph; nodes of that graph stay
with a `graph_id` that no longer exists. Recommendation: R13 `R13_IN_USE` while the graph
has live nodes (deprecate → drain → remove).

**SQ-25 · zstd: the spec says ON, the build is OFF · found on the model re-read
2026-11-28 · owner decision required.** SPEC-03 §9.5 "Default zstd stage ON for parts
above size threshold — CONFIRMED"; ED-09 keeps the feature off by default. Decide which
is right for v1 and align the other. **DECIDED 2026-11-29 (SPEC-03 §9.14):** ON as the spec says,
implemented INSIDE T-316 — the owner folded it into the CLI task, not a separate one.
**Research (2026-11-29, T-316 re-read).** The frozen text is unambiguous and owner-CONFIRMED (§9.5; §5 "Default
zstd stage ON for parts above size threshold"), so ED-09 was a staging deferral, not a rival
reading. But "turn the feature on" is NOT conformance. Measured against §5, the chain
selection differs three ways: (1) **no size threshold** — with the feature on every part
gets a zstd frame: `default_chain` fixes the frame stage before anything is encoded and
the header is written before the data, where §5 says the default chain is identity *unless
part bytes > threshold*; (2) **no temporal chain** — the chain is chosen by the storage
`ColumnType`, which does not tell a Timestamp / Duration column from an i64 (§5: "temporal
→ delta-of-delta + zstd"; code: every I64 → delta); (3) **a code literal** —
`zstd_compress` hardcodes level 3 (`codecs.rs`: "the config-tunable lands with parts
(T-107)" — it never did), against the SPEC-02 §10 law. Dependencies: the `zstd` crate
compiles libzstd from source (`cc`; fine on the CI image). Determinism scope: D3 holds
"given identical codec parameters" and the level IS a codec parameter — so it is config
(`storage.zstd_level`, clamp 1..=19) and so is the threshold (`storage.zstd_min_part_bytes`);
Cargo.lock pins libzstd, and byte identity holds per pinned version + config (a decoder
never needs the level: frames are self-describing and the header records the chain).
**Recommendation: ON, as the spec says** (proposed as its own task; the owner put it in T-316) (the frame stage decided after the value stage is encoded; temporal →
delta-of-delta; the two parameters in the profiles; SFT-5.3's ratio bound becomes a real
gate and SFT-5.2's override is honoured against a compressing default), not folded into
T-316: it changes part bytes and the builder, and the CLI work is independent of it.

**SQ-26 · Checkpoint and merge policy · found on the model re-read 2026-11-28 · owner
decision required.** T-313 writes parts and a snapshot only on an explicit, synchronous
`checkpoint()`. ARCH §8 / SPEC-03 §7 describe staging buffers → a background assembler →
parts, size-tiered background merges, and triggers by part count / staging bytes. Nothing
says WHEN a checkpoint runs. Decide: (a) v1 = explicit checkpoints (CLI / admin) plus one
automatic trigger (journal bytes since the last checkpoint, a config value), synchronous;
(b) the background assembler now. Also: which host-config group owns the kernel limits
added in T-314 (watch buffer, preview cells, reader grace). **DECIDED 2026-11-29 (SPEC-03 §9.13)** —
option (a), kernel limits in the six existing groups.
**Research (2026-11-29, T-316 re-read).**
State: `Kernel::checkpoint()` is explicit and synchronous — merge-all (ONE part per
`(graph, attribute)` holding every live cell) + snapshot + journal rotation + MANIFEST
swap; cells written since live in the staging tail (`parts ⊕ staging`). So
`storage.merge_max_parts` can never fire (never more than one part per column) and
`storage.merge_staging_bytes` is read by nothing (ED-36). Precedent in single-writer
databases: TigerBeetle checkpoints when its WAL reaches a size threshold, synchronously
inside the state machine (clients wait); PostgreSQL checkpoints on `max_wal_size` or
`checkpoint_timeout` or `CHECKPOINT`; SQLite auto-checkpoints its WAL at a page count,
from the committing writer. Proposal:
- **Triggers (v1):** explicit (`checkpoint` — CLI now, admin plane T-401) plus ONE
  automatic trigger — **journal bytes appended since the last checkpoint >
  `storage.checkpoint_journal_bytes`** (0 = never). Evaluated on the sequencer after each
  committed unit; the checkpoint runs there, synchronously, before the next unit is
  admitted. A unit is acked after its journal write and apply as today; a checkpoint it
  triggered delays only the NEXT unit. Journal bytes rather than a timer: it is the exact
  durable size of everything staged and the quantity that bounds open's replay time, and
  it is a pure function of the journal — identical workloads checkpoint at identical LSNs,
  which a wall-clock trigger (P8) could not promise.
- **Cost, stated:** a v1 checkpoint is O(live cells) — every column is rewritten — so the
  trigger bounds replay time, not write amplification. Incremental parts (staging → small
  parts → size-tiered background merges) are T-501; that is when `merge_max_parts` /
  `merge_staging_bytes` become live. Until then a profile's trigger should be generous.
- **Kernel limits are config** (SPEC-02 §10; today only library callers pass them, as
  literals — and no code outside the config subsystem reads ANY `HostConfig` value,
  ED-36). They go into the six existing groups: SPEC-03's `journal.*` and `merge.*` names
  describe parameters, they are not a seventh and eighth group — SPEC-02 §10 already lists
  "merge trigger (count/bytes), staging buffer sizes" under `storage`, and the registry
  flattened `merge.*` that way. `storage.journal_max_segment_bytes` (§6: default 256 MiB),
  `storage.journal_max_record_bytes` (§9.10: at most the 64 MiB format constant),
  `storage.reader_grace_s`, `engine.watch_buffer_events`,
  `engine.node_read_preview_cells` (SPEC-04 §4: 16). `network.cursor_idle_ttl_s` is
  already registered and is the cursor idle ttl.
- **Journal horizon:** unchanged — ED-16 stands (segments are never retired), so the
  trigger shortens replay, not disk use.

**SQ-27 · The timer path has no task and no time source · found on the model re-read
2026-11-28 · owner decision required (extends SQ-09).** Timers exist in the engine
(T-205) but nothing advances journal time in a running database, timer-fired transitions
never reach the journal, and no TASKS row covers it. Decide: who advances time (a host
thread on a monotonic clock, journaled), and where the work lands (T-317, T-318 or a new
row). **DONE 2026-11-30 (T-317):** the kernel moves time (`Command::AdvanceTime`);
`latticedb::clock::JournalClock` derives one tick per `engine.timer_wheel_tick_ms`
(`to_us` = restored time + monotonic elapsed, so a restart never moves time back);
the Host loop that runs the clock lands with T-319's `serve`. The interval is the
configured timer-wheel tick — no new parameter.

**SQ-28 · Cascade delete: what happens to edges and references from outside · found on
the model re-read 2026-11-28 · owner confirmation.** **DECIDED 2026-11-28 (SPEC-02 §12.10):** as implemented. T-313 removes the subtree's
dependency edges (both directions) and refuses the delete while any node outside the
subtree holds a `node_ref` into it. The contract says only "subtree removed". Confirm or
change.

**SQ-29 · Explicit transactions as implemented · found on the model re-read 2026-11-28 ·
owner confirmation.** **DECIDED 2026-11-28 (SPEC-02 §12.10):** confirmed for v1. One explicit txn per database; its commands run on a private clone
of the engine state; commit is refused `ORDER_CONFLICT` when another writer changed the
database meanwhile (ED-25). SPEC-02 §5 does not say whether two sessions may hold explicit
txns at once. Confirm for v1.

**SQ-30 · Watch delivery: bounded buffer vs credit windows · found on the model re-read
2026-11-28 · owner decision required.** SPEC-02 §6: the server "queues, never drops"
behind the client's credit window. The kernel keeps a bounded event buffer and drops the
oldest (a config size). Reconcile before the listener (T-319): the kernel buffer becomes a
per-subscriber queue bounded by credit, or the ring stays and the wire layer pages it.

**SQ-31 · The CLI's command set and output · found on the model re-read 2026-11-28 ·
owner decision required.** T-316 says "full CLI" with no command list or output format.
Recommendation: `init|open|verify|checkpoint|compact`, `schema plan|apply|bundle`, `user
…` (SQ-22), every write command, `txn begin|commit|rollback`, every read, `watch`;
output = aligned text for humans, one documented flag for a machine-readable form.
**DECIDED 2026-11-29 (SPEC-02 §12.16)** — the proposal below as written.
**Research (2026-11-29, T-316 re-read).** The
ledger already bounds the set ("admin ops + the SPEC-02 §7–§10 command registry + schema
plan/apply + bundles") and ARCH §2 makes the CLI "ops and smoke tests; library mode + wire
mode". Open: the verbs, the invocation model, the output. Proposal:
- **Two binaries, two jobs (ARCH §3):** `latticedb` = the Host (config; `serve` at T-319);
  `latticedb-cli` drives a database. `latticedb config validate|autodetect` takes the
  spec's verb form (SPEC-02 §10 says `latticedb config autodetect`; the binary has
  `--config` / `--autodetect`). `--smoke` / `--verify` stay — they are T-111's M1 exit
  smoke.
- **Invocation:** one-shot — `latticedb-cli --db <dir> <command>` opens, runs, closes —
  and **script** — `latticedb-cli script <file|->`: ONE open, ONE session, one line per
  command; the library-mode analogue of a session and the workhorse for restart / replay
  identity. No control flow — no variables, loops or conditionals: the non-goal "no
  migration DSL" (MANIFEST §4) binds the script too. `txn begin … txn
  commit|rollback` groups lines (SPEC-02 §5) and exists in scripts only (one process = one
  session).
- **Verbs = the frames, kebab-case, one per registry entry.** Ops: `create <dir>`,
  `status`, `verify`, `checkpoint`, `reindex`. Schema: `schema plan <file>`,
  `schema apply <file>`, `schema bundle install <name>`, `schema bundle list`,
  `schema dump` (SGT-17.1's catalog dump). Writes (§7): `create-node`, `delete-node`,
  `link`, `unlink`, `set-attr`, `append-rows`, `append-cells`, `action`, `grant`,
  `revoke`. Txn: `txn begin|commit|rollback`. Reads (§8): `snapshot`, `read-node`,
  `cursor`, `blockers`, `history` — a one-shot `cursor` opens, drains every page in
  `(node_id, k)` order (`--max-rows` bounds it) and closes; `cursor open|fetch|close` by
  id exist in scripts. Watch (§9): `watch --since <lsn> [--kinds …] [--subtree …]` — in
  library mode a DRAIN of the retained event buffer from an LSN; the long-running
  subscription is the wire's (T-319). Subjects (SQ-22): `user create|passwd|drop|list`.
- **Output:** aligned text (default) and ONE machine form — `--format json` = JSON Lines,
  one object per record, the fields SPEC-02 §12.13 pins for the Arrow batches (`node_id`,
  `k`, one per attribute, absent = null; LSN included — the kernel API carries it). The
  non-goal "no JSON type" is about the data model, not tool output. Data → stdout,
  diagnostics → stderr. Exit status: 0 ok · 1 refused (stderr `CODE: hint — detail`, the
  §7 registry name) · 2 usage · 3 I/O or internal.
- **Author:** `--subject <name>` names the trusted host subject recorded in ACTION records
  (default `host`, a constant — SQ-22).
- **Ownership of the grammar:** SQ-55 — the DEC pins the verb set and the output forms;
  the textual grammar is code, golden-tested.

**SQ-32 · Tag and record registries exist only in code · found on the model re-read
2026-11-28 · owner decision required.** SPEC-02 §2 says TLV tags are "per §7–§10", but
§7–§10 name no numbers: command tags live in `lattice_wire::commands::tags`, wire value
encoding in a placeholder decoder (ED-18), journal record layouts in `lattice_tx::records`.
Decide: (a) write both registries into the specs by DEC (golden tests keep code in step);
(b) declare them code-owned with mandatory golden tests. Either way one registry per kind.
**DECIDED 2026-12-01 (owner: (c), mixed) — SPEC-02 §12.22; IMPLEMENTED the same day:** the wire
tag table, the codes and the inline value codec are the spec's, pinned by `lattice-wire`
`registry_golden`; journal byte layouts stay code-owned with golden files. The audit found
more than the tags: the listener's own watch tag set beside the wire crate's, and
`read_codes` / `watch_codes` — a second error registry colliding with `TXN_NESTED`…
`CANCELLED` on six numbers, against §12.11/§12.18. Both retired.

**SQ-55 · The CLI's textual grammar has no definition · found on the T-316 re-read
2026-11-29 · owner decision required (with SQ-31).** **DECIDED 2026-11-29 (SPEC-02 §12.16):** (a) —
code-owned, one parser, golden-tested. Nothing says how a command line
spells a `Value`, a row, a selector, a filter or a `SchemaOp`. Two readings: a
type-directed grammar, or TOML files for everything. **Recommendation — type-directed
literals, resolved against the catalog before a command is built** ([D]: a cell must
conform to its attribute's declared type, SPEC-01 §3–§7 — a bare `42` is I64, Decimal or
Timestamp only once the attribute is known): bool `true|false` · i64 decimal · f64 float
syntax · decimal `12.34` scaled to the declared `(p, s)` · string — TOML basic / literal
string syntax · bytes `0x…` · timestamp RFC 3339 → µs · duration `300ms|5s|1h30m` → µs ·
node_ref `node:<id>` · enum = the VALUE key, resolved through the attribute's EnumType
(declared and not deprecated) · record `{ f0 = 1, f1 = "x" }` — a TOML inline table;
omitted fields are absent. Rows: `k=v, …` pairs with `--k-skip <n>` between them. A
schema file is one op per line and `schema apply` is ONE txn: `graph create <key>
"<display>"`, `attr create <key> <type>`, `node-type create <key> --parent … --model …
--sets …`, `transition add <key> <model> <from> <to> --require … --actor …` — one line
per SPEC-01 §16 op. Not TOML `[[ops]]`: the op registry is a 31-variant enum over eight
entity types with no serialization today, and a second syntax for what the script already
spells is the drift SQ-32 describes. **Ownership — the owner's call:** (a) code, ONE
parser module with a golden test, documented in `--help` and `docs/CLI.md` (recommended —
the SQ-32 (b) precedent); (b) written into a spec by DEC.

**SQ-33 · Arrow schemas, `order`, `window` · found on the model re-read 2026-11-28 ·
owner decision required.** "Arrow schema stable across batches" (WPT-8.3) names no
schema; `CURSOR_OPEN {…, order, window}` names no values. Needed before T-315 finishes
and before T-319 encodes DATA_ARROW: the Arrow schemas for snapshot / cursor /
`shared_key` batches, the legal `order` values, and what `window` is.
**T-315 pins the kernel half (2026-11-29); the Arrow half is T-319 / T-406.** Kernel
shapes a wire schema is derived from: a column batch = one attribute's cells
(`lattice_tx::ColumnSchema`); a `shared_key` batch = `node_id: u32`, `k: u64`, then one
column per selected attribute (`lattice_tx::AlignedSchema`) — the caller's order for an
explicit attribute list, attribute-key order for the default list. No cursor takes an
`order` at kernel level: `(node_id, k)` ascending is the only order (ED-27; DEC §12.12),
so nothing can be silently ignored. `window` is not modelled. **Recommendation for the
owner:** Arrow fields `node_id` → `uint32` not null, `k` → `uint64` not null, each
attribute → a nullable field named by its key and typed from `read::type_name` (bool,
int64, float64, utf8, binary, decimal128, timestamps as int64 µs); `order` = `asc` only
for every cursor kind in v1 (anything else `INVALID_KEY`); `window` = the key-axis range
— the kernel filter's `k` — and `budget` = the page size, which is what T-314 built.
**Research (2026-11-29) — the contract settles most of it itself.**
- `window` is a SIZE, not a key range. SPEC-02 §6: credits are "`{frames, bytes}` windows",
  "cursor fetches share the session window", default "64 frames / 8 MiB"; §10 lists "credit
  windows" under `network` and "cursor windows" as a per-profile quantity ("`analytics` …
  larger part budgets and cursor windows"); WPT-8.3 says "fetch 8 MiB **windows**" — 8 MiB
  is the §6 default window; WPT-6.1 ties a cursor to a 2-frame window. A key range is
  already `filter` (the kernel filter's `k`).
- `order`: SPEC-02 §12.12 pins `asc` for `shared_key`; MANIFEST P14 / D-10.4 give
  `latest-per-node` and `top-k` for "the last N" — a descending scan is not the contract's
  tool for that. No requirement asks for `desc`.
- Arrow (format 1.5, arrow.apache.org/docs/format/Columnar.html, read 2026-11-29):
  validity bitmaps are 1 bit per slot — the analog of SPEC-01 §18.10's presence bitmask;
  Timestamp and Duration are parametric in a unit; Decimal128 is 16 bytes; dictionary
  indices are 8–64-bit integers into a shared dictionary; Struct fields are ordered and
  named; schema-level custom metadata exists; field nullability is part of the schema.

**DECIDED 2026-11-29 — the DEC below is SPEC-02 §12.13 (landed now; wire at T-319).**

**Proposed DEC (SPEC-02 §12.13) — to land with T-319.**
- *Order.* Every cursor kind has ONE order, `(node_id, k)` ascending. `CURSOR_OPEN` carries
  no `order` field in v1; a frame that carries one is `INVALID_KEY` ("only asc exists").
- *Window.* `CURSOR_OPEN.window = {rows?, bytes?}` is the largest page this cursor returns,
  defaulting to the profile's cursor window (a §10 `network` parameter). `CURSOR_FETCH.budget`
  is the per-fetch allowance (what the client's credits permit now); omitted → the window;
  larger than the window → `LIMIT_EXCEEDED`, never a silent clamp. The kernel keeps its
  per-fetch `Budget` unchanged; this is wire + config only.
- *Arrow fields* (nullable unless marked): `node_id` UInt32 (not null) · `k` UInt64 (not
  null) · Bool→Boolean · I64→Int64 · F64→Float64 · Decimal(p,s)→Decimal128(p,s) ·
  String→Utf8 · Bytes→Binary · Timestamp→Timestamp(Microsecond, tz = null) ·
  Duration→Duration(Microsecond) · NodeRef→UInt32 · enum→Dictionary<UInt8, Utf8> with the
  enum type's values in declaration order (the stored index IS the dictionary index) ·
  record→Struct<fields in declaration order> with per-field validity (DEC-02). A column
  batch = `node_id`, `k`, one field per attribute; a `shared_key` batch = `node_id`, `k`,
  one field per selected attribute in the cursor's column order (absent = null); a snapshot
  = three record batches in one DATA_ARROW frame — nodes, edges, scalars — keyed `node_id`.
  Schema metadata: `latticedb.kind`, `latticedb.key_type`. LSN is NOT a wire column in v1
  (it stays in the kernel API; a minor version may add it).
**When:** the DEC text as soon as approved (it blocks T-319's DATA_ARROW encoding and
T-406); the two `network` cursor-window parameters registered with the other config gaps
at T-316 (ED-31); column cursors unified onto the `(node_id, k)` reader now (ED-33).

**SQ-34 · TLS design · found on the model re-read 2026-11-28 · owner decision required
(blocks T-402).** The handshake shows `C → STARTTLS` but the message registry has no
STARTTLS type (0x04 is unassigned). Unpinned: the frame, the TLS implementation
(recommendation: rustls), minimum 1.2 / preferred 1.3, where certificates and the CA come
from in host config, ALPN for the admin listener.

**SQ-35 · Admin gRPC has no proto · found on the model re-read 2026-11-28 · owner
decision required (blocks T-401).** SPEC-02 §11 lists four services in prose ("full
.proto in implementation repo, shapes fixed here" — the shapes are bullets). Metric names
are also unnamed. The proto must be designed with you: methods, messages, metric list.

**SQ-36 · `schema_read` has no source · found on the model re-read 2026-11-28 · owner
decision required (blocks T-312).** MCP tool 6 `schema_read` maps to "(admin read /
catalog dump)": the wire has no command that returns the catalog. Admin plane (M4) or a
wire read command? Recommendation: a wire read (`SCHEMA_READ`), so the gateway stays a
pure protocol client (P12).

**SQ-37 · REST/WS gateway and SPA have no shapes · found on the model re-read 2026-11-28
· owner decision required (blocks T-403, T-404).** "SPEC-04 shapes over REST" and "SPEC-04
§4 shapes" give tool names only. Needed: the resource model, the WebSocket channel
contract, and which views the "minimal" SPA must show.

**SQ-38 · Pooler v1 scope and wire details · found on the model re-read 2026-11-28 ·
owner decision required (blocks T-405; language is SQ-06).** "Identity translation, churn
absorption, credential mapping": how the client authenticates to the pooler, how the
pooler authenticates upstream (SCRAM with a pooler-held credential, or a token — tokens
are v1.x), whether the pooler terminates TLS.

**SQ-39 · Backup and audit export formats · found on the model re-read 2026-11-28 ·
owner decision required (blocks T-407, T-503).** "Each Database owns a complete,
independently back-upable file set" — no procedure says how (checkpoint + copy?).
"Segment export → reimport verify" names no export format.

**SQ-40 · Kotlin SDK surface · found on the model re-read 2026-11-28 · owner decision
required (blocks T-311).** "Kotlin SDK core" with no API definition. Needed: typed
commands mirroring `lattice_tx::Command`/`Read`, coroutine API shape, how Arrow batches
are exposed, error mapping. (Toolchain is decided — STATE.md.)

**SQ-41 · The index-module seam is undefined · found on the model re-read 2026-11-28 ·
owner decision required (blocks T-504).** "Index-module seam validated (ANN/BM25
stubs)": no seam — trait, registration point, or lifecycle — is written anywhere.

**SQ-42 · Lineage of node-type codes, graph ids and attribute ids is not in the specs ·
found on the model re-read 2026-11-28 · owner confirmation.** **DECIDED 2026-11-28 (SPEC-03 §9.11):** first appearance, pinned. Snapshots store a type code
per node and parts store attribute ids, so the assignment must be rebuildable. T-313
implemented "index of first appearance in the schema-op history" (ED-14). Confirm and pin
it in SPEC-03 §3.

**SQ-43 · Scale and performance targets · found on the model re-read 2026-11-28 · owner
decision required.** **DECIDED 2026-11-28 (owner):** the numbers stand as database configuration with defaults — nothing hardcoded. **PROPOSED v1 single-shard targets (owner to confirm):** 10 M nodes and 10⁹ cells per Database; 10⁶ cells in one vector before a segment split would matter; node read and single-command write p99 < 10 ms on the `laptop` profile; ≥ 10 k committed commands/s on one sequencer; cursor throughput ≥ 1 M cells/s. If these hold, M6 waits. No targets exist for nodes per Database, cells per node, or
latency. They decide SQ-12 (memory model), the M5 gates, and whether mmap matters.

**SQ-44 · Segment chains: how a split sequence names its order · 2026-11-28 · owner
decision required (before T-315 finishes `shared_key`).** Recommendation: an explicit
sequence attribute on the segment type (sequence id + index), never creation order — a
re-run instance would break it.

**SQ-45 · Split policy and append routing · 2026-11-28 · owner decision required.**
Recommendation: size policy from config; appends go to the chain's tail; the kernel
creates the next segment as an engine-authored vertex (the spawn-effect pattern).

**SQ-46 · Cross-shard effects and derivations · 2026-11-28 · M6.5.** Phase 1 cuts only
where no dependency edge crosses. Later: remote effects (spawn, cancel-siblings, guards)
and ingress facts with versions; partial aggregates per shard.

**SQ-47 · LSN scope across shard groups · 2026-11-28.** One journal per shard group means
the LSN stops being database-wide; time travel and history become per group.

**SQ-48 · Derived OLAP graphs · 2026-11-28 · research R-4.** Domain sharding's
OLTP → OLAP path is M6 scope — the v1 non-goal on materialized rollups ends
with M5 and does not apply; nothing is lifted. Open (research R-4): how the derived
graph is fed and where it lives.

**SQ-49 · Replication protocol · 2026-11-28.** Journal-shipping primary/backup on the BL-01
seam, or a Raft group per shard group (the research dialog's design).

**SQ-50 · Placement metadata: where the cut tree and the shard → group map live ·
2026-11-28.**

**SQ-51 · Node-id allocation across shards · 2026-11-28.** Ids stay unique per Database;
disjoint ranges per shard group, or a global allocator.

**SQ-52 · Milestone commitment · 2026-11-28.** M6 as planned, gated on SQ-43.

**SQ-53 · "Index bytes" have no home — SGT-12.2 cannot be staged as written · found on
the T-315 re-read 2026-11-29 · owner decision required.** **DECIDED 2026-11-29 (DEC-09, SPEC-01 §19):** an IndexDef view is derived state, never
persisted in v1; SGT-12.2 is reworded to the derived-view fact (every selector answers
identically across drop + recreate, reopen and an explicit rebuild; each rebuild of the
live views is a `kernel.index_rebuilt` event). A persisted image returns only by a later
DEC naming its home, when the trigger in BL-03 fires. SPEC-01 §12 SGT-12.2 ("corrupt
index bytes → query still correct after auto-rebuild; CRC violation logged") presupposes
a persisted, CRC'd image of an IndexDef view. SPEC-03 §1's file set has no such artifact
(MANIFEST, snapshot, journal, parts); §3 says "snapshot = structure + catalog"; MANIFEST
§5 groups "secondary indices and compiled masks = derived views". ED-10 already settled
the compiled-mask blob: not persisted in v1, rebuilt deterministically at open. T-315
gives IndexDef views the same treatment (ED-32): they live in memory, are maintained by
the one mutation path and are rebuilt in full at open — "rebuild source = journal" holds
by construction and there are no index bytes to corrupt. Options: (a) keep it so and
reword SGT-12.2 by DEC to the derived-view fact (a dropped or reopened index answers
identically after its automatic rebuild from the journal; the rebuild is logged) —
**recommendation**: persisting index images buys no open speed while open is O(cells)
anyway (SQ-12); (b) persist them at checkpoint as a CRC'd blob in the snapshot (§3
change) or as `indices.v<N>` (§1 change) — either is a DEC in SPEC-03, and the
corrupt-bytes half then belongs with the self-healing family (T-506, SFT-8.1–8.3), where
the kernel first heals anything. Until decided: SGT-12.2's rebuild half is delivered
(T-315), its corrupt-bytes half is open.
**Research (2026-11-29).** (1) *Prior art, verified:* PostgreSQL's `amcheck` verifies an
index against the heap by rebuilding it in memory — "there is no cross-checking of indexes
against their heap relations during normal operation", and "a REINDEX may not be effective
in repairing corruption" (postgresql.org/docs/current/amcheck.html). The heap is the truth;
the index is checked, never trusted. That is exactly the kernel's position, with the
journal-derived state as the heap. (2) *Prior art, from memory — verify before use
outside the repo:* RocksDB/LevelDB rebuild the memtable from the WAL at every open and
never persist it; Kafka rebuilds a segment's `.index`/`.timeindex` by re-reading the
segment; Kafka Streams rebuilds RocksDB state stores from the changelog topic and only
then persists a `.checkpoint` position to shorten the NEXT replay. Three systems, one
pattern: a derived structure is rebuilt from the log until that becomes expensive, and
only then is an image persisted. (3) *Why an image buys nothing in v1:* `load()` already
decodes every part into the engine's cell store (SQ-12), so open is O(cells) with or
without an image; a view costs 0.61 s per 1 M nodes for 4 views (measured, release build,
linear) against an open that loads every cell first. (4) *What SGT-12.2 protects* — that
no answer depends on the index being intact — holds a fortiori when no index bytes exist;
a corrupt INPUT (part, snapshot block) is the SPEC-03 §8 family's subject (SFT-3.2, SFT-8.1,
T-506), and the views are rebuilt from the healed inputs at open by construction.
**Recommendation: option (a), by DEC-09 (SPEC-01 §19).** SGT-12.2 becomes: "rebuild safety |
the index is a derived view — dropped and recreated, reopened, rebuilt on request | every
selector answers identically before and after; the kernel logs the rebuild | integration".
No index image is persisted in v1. **Trigger to revisit** (then a DEC on its home — a
snapshot blob or `indices.v<N>` — plus SFT-8.x-style CRC handling, with T-506): open stops
being O(cells) (SQ-12 option b, or ED-26's epoch views), or a measured open at the SQ-43
scale shows the view rebuild dominating. **When:** DEC-09 now, with T-315's commit — the
delivered tests already prove the reworded outcome.

**SQ-54 · The kernel set `aggregate`, `latest-per-node`, `top-k` has no task and no request
surface · found on the T-315 research pass 2026-11-29 · owner decision required.** MANIFEST
P14, ARCHITECTURE §5.2 and D-10.4 define a closed kernel set of `scan, filter, aggregate
(sum/avg/min/max/count/first/latest), merge-join-on-key, latest-per-node, top-k`. Delivered:
`scan` + `filter` (T-314) and `merge-join-on-key` (T-315, as `shared_key`). Undelivered and
in no task: `aggregate`, `latest-per-node`, `top-k` — the ledger's own law is "no spec
section without tasks". Nor can anything ask for them: `CURSOR_OPEN {index, params, filter,
order, window}` (SPEC-02 §8) and MCP `query {index, params, filter?, order?, budget?}`
(SPEC-04 §4) carry no kernel parameter; only `graph_snapshot.cells_head` ("the last N cells
per vector", MCT-4.3 — T-312, M4) implies one. Consequence for SQ-33: without `latest-per-node`
/ `top-k`, "give me the latest N" has no contract-conform answer, which is the real reason a
descending `order` gets asked for. **DECIDED 2026-11-29 (SPEC-02 §12.14):** an optional, additive `kernel` parameter
(`latest_per_node` | `top_k` | `aggregate`) on `CURSOR_OPEN` and MCP `query`; new task
T-321, scheduled between T-318 and T-319 (owner-approved ID-order exception). The entry's
original recommendation, kept for the record: a DEC adding an optional, additive
kernel parameter to both surfaces — `CURSOR_OPEN {…, kernel?: latest_per_node | top_k |
aggregate, k?: u32, direction?: greatest | least, aggregate?: sum | avg | min | max | count |
first | latest}` over the same batches — and a new M3 task **T-321 "Cursor kernels"** that
implements the three operators over the cursor batches the kernel already produces (each
is a per-node pass over an aligned buffer) and maps `cells_head` onto `latest-per-node`.
**When:** between T-318 and T-319, so the listener encodes its wire form once (an ID-order
exception in the ledger, stated in the row); if the owner prefers the ID order kept, it
runs after T-320 and before T-312.
---

## Engineering debt register (tracked deferrals from M0/M1 implementation)

> Format: `ED-NN · item · origin · target gate`. Each item must be resolved or
> re-confirmed at its target gate; the register is reviewed at every milestone tag.

**ED-01 · Autodetect disk-class probing is stubbed (`Hdd` conservative) · T-001 · M4
packaging.** Host probes CPU + RAM only; disk class needs M4 deployment tooling
(cgroup-aware RAM accounting also lands there). Config-level determinism (WPT-10.4)
already covered by `HostSpecs` being an explicit input.

**ED-02 · WPT-10.3 / WPT-10.6 wire-level variants deferred · T-001 · T-320.**
Config-level semantics fully tested now; the behavioral halves (journal equivalence
under extreme tunables; live keepalive vs restart-required `max_frame`) need the wire
stack and land with the WPT socket-level pass.

**ED-03 · Compiler recompiles from scratch per epoch · T-103 · M2/M5 performance gate.**
ARCH §7 says "the compiler rebuilds masks incrementally". Current `compile()` is a pure
full rebuild (deterministic, tested for recompile identity). Incremental rebuild is a
performance optimization — measure first via the admin metrics plane, then optimize if
schema-epoch churn is hot.

**ED-04 · CSR mutations are O(n) vector inserts/removes · T-101 · M5 compaction-under-
load gate.** Correct + invariant-tested; staging buffers and amortized structures
(slot allocation, free lists) are a measured-optimization concern, per P11 and the
no-hardcoded-law (sizing via config).

**ED-05 · Deleted nodes keep their array slots (tombstones, never reclaimed) · T-101 ·
M5.** Memory is reclaimed only via snapshot rebuild. Acceptable while node churn is
low; slot compaction must be replay-deterministic — design note required before any
change (determinism oracle gate).

**ED-06 · Enum-deprecation registries are catalog-level maps · T-104 · M1 review.**
`deprecated_enum_values` / `deprecated_states` / `deprecated_node_types` live beside
the catalog rather than inside entities — keeps SPEC-01 §2–§15 entity shapes frozen.
Serialize with the catalog snapshot (T-106); revisit placement only via DEC entry.

**ED-07 · Schema-txn validation clones the full schema state per op · T-104 · M2/M5
performance gate.** `apply_op` works on a trial clone so rejected ops never pollute
subsequent validation and every accepted prefix compiles (P3). Schema txns are rare;
measure via admin metrics before optimizing (delta-apply or undo-log).

**ED-08 · R13 checks are catalog-level; live-cell counts belong to the tx engine ·
T-104 · M2 (T-207 validator suite).** Schema-level R13 scans cover catalog references
(rules, defaults, transitions, grants, locks). Cell-level usage (enum values in live
cells, occupied states) is enforced by the engine's R6/R13 validators at sequencing —
the two layers compose; the split is documented here so the M2 suite tests both.

**ED-09 · zstd frame codec behind a cargo feature, default off in M1 · T-108 ·
CLOSED in T-316 (SPEC-03 §9.14).** Codec id 0x07 was registered and chain-parsing honored
it; with the feature off, default chains shipped `frame = None`. **Found when turning it
on (2026-11-30): the feature-on path had never compiled or run.** `PartBuilder` never
applied a frame stage at all — with the feature on it would have written headers claiming
`ZSTD` over plain bytes — the reader ignored the frame byte, `zstd::decode_all` was called
with a second argument the function does not take, and the "config-tunable level" was a
code literal `3`. T-316 built the stage for real: zstd over the data section's 64 KiB
blocks (the §5 table's "block level"), decided after the value stage is encoded from
`storage.zstd_min_part_bytes` / `storage.zstd_level`, a framed part's footer carrying each
block's stored length and CRC, the value codec chosen from the attribute's KIND
(Timestamp / Duration → delta-of-delta), and an `AttributeDef` override pinning the whole
chain. The feature is on by default; the whole kernel suite runs through framed parts
(`zstd_min_part_bytes: 0` in the fixture). Tests: `part_zstd_frame` (7), `codec_chain`
(5), SFT-5.3 with the frame. **Left for T-317:** the override NAME is validated when a
part is written (the checkpoint fails by name), not at schema commit.

**ED-10 · Compiled-mask blob is not persisted in snapshots; open always recompiles ·
T-106 · M5 open-speed gate.** SPEC-03 §3 keeps a compiled-mask blob "for open speed,
ignored if CRC fails → recompile". v1 writes the blob as absent and recompiles from
the catalog blob deterministically (recompile identity is already acceptance-tested,
T-103). Persisting the compiled bytes is an open-latency optimization — measure first.

**ED-11 · Actor-class model research: the MachineOnlyActorSet restriction ·
owner-flagged 2026-11-27 · DISCUSSION AFTER M5 GATE.** SPEC-01 §9 currently pins:
a transition with ONLY machine classes (system/timer/guard) in its actor set is
schema-rejected (`MachineOnlyActorSet`) — engine-driven motion must declare
EMPTY actors. This bit implementation twice (state-driver bundle T-112; dispatch
fixture T-202). Owner observation: "we now have some pinned actors" — the model
conflates two orthogonal concerns: (a) WHO MAY INVOKE (authorization — human/
agent) and (b) WHAT ARMED THE TRANSITION (engine mechanics — guard/timer/system).
Research questions for the post-M5 discussion: should (b) move to a separate
`arming` field (transition declares its driver; actors declare only invokers)?
Should system/timer actors be first-class invokables for agent workflows (a
system service invoking an action)? Impact: schema entities (§9), op registry,
compiler masks (actor mask), dispatch law, journal Action records (actor_class),
MCP tool bindings. Any change = DEC entry + SPEC-01 §9 amendment; NOT
implementable inside V1.

**ED-12 · SPEC-02 integration-level WPTs accepted in codec/unit form · T-301–T-309 ·
M3 gate.** Binding test level per SPEC-02 tables vs what runs: 2.1, 2.2, 2.3 (integration)
run against the encoders with a fake peer; 4.1, 4.2 (integration) run against
`AuthEngine` in-process; 5.1–5.6, 6.1, 6.2 (integration) run against `Session` with
`FakeSink`; 7.x, 8.x, 9.1, 9.3 (integration) run against a fake `CommandExecutor`; WPT-1.1
(transport matrix) has no test at all. Resolution (2026-11-28, owner): the socket-level
pass over live connections is T-320; binding test levels stay as written.

**ED-13 · WPT-5.2 expected outcome not asserted by the test carrying its ID · T-304 ·
M3 gate (Supervisor to verify).** `wpt_5_2_txn_frames` (wire crate) exercises frame handling against
`FakeSink`; "TXN of 3 commands, middle invalid → none applied, single LSN range absent,
error names the failing command" is not asserted there.
`failing_command_mid_txn_is_error_frame` asserts that a command before the failing one
stays applied inside an open txn — the opposite of §5.2 atomicity; an artifact of
`FakeSink` executing immediately. Resolution (2026-11-28): kernel form delivered in T-313
(`lattice-tx` `wpt_5_2_txn_atomicity_none_applied_and_error_names_the_failing_command`),
wire form in T-320.

**ED-14 · Node-type codes were not lineage-stable · found T-313 · fixed in T-313.**
`Machine::new` / `recompile` assigned node-type codes by catalog enumeration order, so a
type added later with an earlier-sorting key re-typed every existing node, and nothing
persisted the key→code map that snapshots (`node_type[u16·V]`) rely on. Fix: code = index
of first appearance in the committed schema-op history (`SchemaState::node_type_codes`),
rebuildable from the op-log; graph ids follow the same rule.

**ED-15 · Machine-local state is outside the snapshot format · found T-313 · M5 kernel
completion (T-506) or DEC.** `guard_params` (GUARD sigma/tau), the timer wheel and
`logical_us` live only in `Machine` memory; SPEC-03 §3's snapshot carries structure +
catalog only. T-313 rebuilds guard params at open by scanning the full journal for
`ADD_EDGE` records of live GUARD edges — correct only while the journal is never
truncated. Timers/time: SQ-09. A durable home (snapshot field or DEC) is still needed.
**2026-11-30 (T-317):** `logical_us` and every cell's `written_us` are now rebuilt at
open from the journal's `ADVANCE_TIME` records, by the same full-journal scan; only the
timer wheel is still outside every durable form. **T-325's interim rule
(2026-11-30):** a GUARD edge's arming moment is machine-local state too. Without a
checkpoint replay reproduces it exactly (the records re-evaluate in order); after a
checkpoint and a reopen the restored edge counts its lag from the OPEN — the side that
never fires early (`EngineState::settle_restored_guards`). A durable home for the wheel
and the arming moments — a snapshot field or a journal record — is still the owner's
decision.

**DECIDED 2026-12-01 (SPEC-03 §9.12b) and IMPLEMENTED in T-507:** the durable home is a sidecar, `machine.v<N>` beside the snapshot — journal time, the `ADVANCE_TIME` table, GUARD params with their arming moments, the timer wheel. Open uses it and reads the journal from the rotation on; the full-journal scan stays as the fallback for a snapshot without one. Timers and arming moments now survive a restart. ED-16 (the horizon) is left for M5's compaction evidence, as the owner asked.

**ED-16 · Journal horizon cannot advance · found T-313 · M5.** `recover()` starts at LSN 1
and fails with `LsnGap` if early segments are missing, so the kernel never retires
segments: checkpoints rotate and swap the MANIFEST but `audit_retain` is effectively always
true. Needs a horizon-aware recovery (start at `MANIFEST.created_lsn`) before SFT-6.3's
"removed at horizon" branch can hold end-to-end.

**2026-12-07 (T-407, DEC-42 (5)):** SFT-6.3's export's half is green at the integration level — `database export` carries every segment, the sealed ones among them, and `database import` opens the copy under SPEC-03 §8 and verifies it. The retention half is unchanged and is T-503's: no kernel code calls `retire_segments`, and `audit_retain` has no config key yet; both wait on the horizon above, in M5 as the owner placed them.

**ED-17 · Spawn effect skips containment (R2) · found T-313 · T-317/T-318.** `apply_action`'s
`spawn` creates the child without checking `instance_of.parent_type` against the acting
node's type (SPEC-01 §11 "enforced at node creation"); the shipped bundles and the SGT-9.5
fixture declare root types only. Decide: schema-commit-time check (P3) or runtime
`CONTAINMENT`.

**ED-18 · Wire command layer is placeholder-grade · found T-313 · T-319.**
`lattice_wire::commands` decodes unknown/empty values as `Bool(false)` (silent fallback,
Rust rule 3), maps every engine error of ATTR_SET to `NOT_MONOTONE` and every LINK failure
to `CYCLE`, passes GRANT/REVOKE through as no-ops, never dispatches ROW_APPEND, and takes
the LSN as a caller-supplied argument (the sequencer must assign it). T-319 re-points the
wire dispatch onto the kernel command API and deletes this path.

**ED-19 · State codes are declaration-order indices · found T-313 · T-317/T-318 (verify).**
`RemoveState` on a model would shift the codes of later states and re-type live nodes the
way ED-14 did for node types. Verify R13 occupancy checks make it unreachable, or make
codes lineage-stable.

**ED-20 · Wire-layer error codes collide with the closed registry · found T-313, extended
T-314 · T-319.** `lattice-wire/src/watches.rs` defines `WATCH_NOT_FOUND = 0x0317` and
`BAD_WATCH_PARAMS = 0x0318` — the registry (SPEC-02 §7) assigns those values to
`FRAME_TOO_LARGE` and `CANCELLED`. `lattice-wire/src/reads.rs` defines `CURSOR_EXPIRED =
0x0313`, `CURSOR_NOT_FOUND = 0x0314`, `BAD_CURSOR_PARAMS = 0x0315`, `NOT_READABLE =
0x0316` — the registry assigns them to `TXN_NESTED`, `RESUME_EXPIRED`,
`VERSION_MISMATCH`, `CAPABILITY_MISMATCH`. Not yet fixed; T-319 maps them onto registered
codes (the kernel already does: unknown/expired cursor → `NOT_FOUND`, malformed cursor
request → `INVALID_KEY`) or raises a DEC for new codes.

**ED-21 · Core value codec mis-decoded five types · found T-313 · FIXED in T-313.**
`lattice-core::value_codec::decode_value` read its fixed-width integers from the padding
of a scratch buffer: every `I64` / `F64` / `Timestamp` / `Duration` decoded as 0, `NodeRef`
panicked, and `Decimal` advanced the cursor 16 bytes too far. No test round-tripped those
tags (storage tests use typed columns). Fixed with per-tag tests
(`value_codec.rs` unit tests). Any journal or record cell written before the fix would
have decoded wrong — none exist outside tests.

**ED-22 · Part builder could not build default chains · found T-313 · FIXED in T-313.**
`PartBuilder::finish` encoded the per-run LSN column with the VALUE column's codec, so a
dictionary / bitpack / Gorilla chain failed with "codec does not apply to column type
I64" — i.e. no string, bool or float part could be written with its default chain. Every
existing part test used an identity chain. The LSN column now takes the I64 value codec;
regression test `lattice-storage` `part_default_chains.rs`.

**ED-23 · Empty op-log replay committed a phantom schema txn · found T-313 · FIXED in
T-313.** `opslog::replay_ops(&[])` committed an empty txn: one recorded schema txn and an
epoch bump for a fresh catalog. Surfaced when the kernel reopened a database whose initial
snapshot has no ops. Fixed in `replay_ops`; test in `lattice-schema` `lineage.rs`.

**ED-24 · Lock table read a poisoned mutex as "nothing held" · found T-313 · FIXED in
T-313.** `SubtreeLockTable::{stats, is_held, held_count}` returned defaults on poison and
`acquire` skipped the stats update silently (Rust rule 3). They now return
`TxError::LockPoisoned`, and `acquire` hands back the keys instead of succeeding uncounted.

**ED-25 · Explicit-txn concurrency is deliberately simple in v1 · T-313 design ·
T-319/T-320 to exercise.** One explicit txn per database; its commands run on a
session-private clone of the engine state (O(state) per BEGIN); commit is refused
`ORDER_CONFLICT` if any other unit reached the live state meanwhile. Correct and simple;
throughput of concurrent explicit txns was never a requirement in the spec — revisit with
evidence once the listener runs real sessions.

**ED-26 · Kernel reads are serialized with writes, not lock-free · T-314 design ·
T-319.** ARCHITECTURE §5.2 / §8 describe lock-free epoch-snapshot readers. T-314 reads run
on the sequencer thread between committed units: perfectly consistent (WPT-8.1 holds by
construction) and fine for the single-session CLI, but a read blocks writes and vice
versa. A lock-free read path (an immutable epoch view shared with reader threads) is
needed before concurrent sessions exist.

**ED-27 · Cursor v1 limits: no `order`, one column, no snapshot across fetches · T-314 ·
revisit with the listener.** SPEC-02 §8 gives `CURSOR_OPEN` an `order` parameter; the
kernel cursor is `(node, k)`-ascending only and has no order parameter (nothing is
silently ignored — the parameter does not exist yet). A cursor pages ONE attribute column
(the wire layer's multi-column cursor can open one per column). Each fetch sees the
latest committed state; cells of the node being paged are not re-read, so a cursor is not
a snapshot across fetches.

**ED-28 · Parts are read into a cache, not mmap'd · T-314 · M5.** P1 names mmap reads.
Parts are `read()` + parsed into an in-process cache on first use (dropped at checkpoint);
correct, costs memory. The checkpoint also parses every part twice (cells, then the read
cache). mmap and a single parse are hardening work with evidence.

**ED-29 · Row append advanced one counter per TABLE SET · T-313, found on the model
re-read 2026-11-28 · FIXED.** `EngineState::row_ks` took the next `k` from the addressed
set's members only. The contract's counter is per NODE — one key axis per node
(SPEC-01 §6, §18.1; `docs/MODEL.md` §3) — so a row appended to a second table set must
continue the node's axis. Invisible in every earlier test because no fixture had a node
type with two table sets. Fixed; the fixture gained a second table set (`scores`) and
`one_key_axis_per_node_spans_every_table_set` fails on the old logic.

**ED-30 · Wire cursor kinds were guessed from names · T-308, found T-314 · T-319.**
`lattice-wire/src/reads.rs` models `shared_key` as a node-set selector carrying one
string (`CursorKind::SharedKey { key: String }`). Per `docs/MODEL.md` §5 it is the record
cursor over vectors sharing a node key. T-319 re-points the wire cursor kinds onto the
kernel read API; until then the wire codec's `shared_key` is wrong by construction.

**ED-31 · Logging: post-v1 items and a config gap · T-313/314 (logging work), 2026-11-28 ·
the config gap CLOSED in T-316 (2026-11-30).** `observability.log_dest`, `log_format` and
`log_rotation` are registered (53 parameters), `HostConfig::logging_config` maps them
(WPT-10 `logging_config_comes_from_the_config`), and the CLI installs the subscriber a
config fixes before its first kernel or audit event. Still post-v1: retention of rotated
files, size-based rotation, OpenTelemetry export; the `session`, `slow` and `admin`
channels are instrumented as their tasks land. Testing note: `tracing` caches callsite
interest process-wide — a test that captures events with `with_default` must call
`tracing::callsite::rebuild_interest_cache()` after installing its subscriber, or a
callsite first hit on another thread stays disabled (the capture helpers do).

**SQ-56 · `schema plan` reports planned STEPS, not file ops · found on the T-316
acceptance pass 2026-11-30 · owner decision required (cosmetic).** The dry run numbers
its steps and a `CreateAttributeSet` is two of them (the set, then its members — T-104),
so a four-line file plans as five steps and the commit names `op[4]` for a rejection on
line 3. Plan and commit agree — SGT-16.3 holds — but a reader counting lines is
surprised. Options: (a) keep, and say it in `docs/CLI.md` (done); (b) report the
plan's steps grouped under the op that produced them (a `plan` API change in
`lattice-schema`). Recommendation: (a) for v1. **DECIDED 2026-11-30 (owner): (a).** The
owner also confirmed, the same day: the §9.14 readings (SQ-25), `schema plan`
reporting failure to the shell when an op would be rejected, the explicit config
(no default profile), the `host` default author, and `verify` as replay identity
on two fresh copies.

**ED-32 · IndexDef views are not persisted; open rebuilds them · T-315 · SQ-53.** SPEC-01
§12: IndexDefs are "declared, rebuildable derived views (never journaled)". The kernel
keeps each declared view in memory (`lattice_tx::index`), refreshed per unit for the
nodes the unit touched, and rebuilt in full at open and after every schema txn. No index
bytes reach disk — the ED-10 precedent, and nothing is lost: open already loads every
cell. Persisting an image for open speed, with the CRC handling SGT-12.2 describes, is
SQ-53 (needs a DEC for its home in SPEC-03).

**ED-33 · Column cursor read the staged cells of EVERY graph, once per graph · T-314, found
and FIXED in T-315; its order and resume-cost halves FIXED in the T-315 follow-up.** `ColumnReader::new` took the staging tail's runs of an attribute
without regard to the node's graph, while a column cursor walks its graphs one after
another — so an attribute held by nodes in two graphs returned each staged cell once per
graph (WPT-8.3 "no dup/loss" broken for multi-graph columns with a staged tail). Invisible
in every T-314 test: the fixture has one graph. Fixed: a reader takes the staged runs of
its own graph only (`shared_key_cursor.rs`
`a_column_shared_by_two_graphs_is_read_once_per_cell` fails on the old reader — verified by
mutation). Two residuals were recorded with it — (a) the column cursor walked graph by
graph, (b) a reader was rebuilt per fetched node — and both are FIXED in the follow-up
below.
****(a) + (b) FIXED (2026-11-29, owner's angle: "one lazy reader per cursor — treat the
root").** Every cursor is now one set of aligned columns over a node set — a column
cursor is the one-column case — read by ONE lazy reader per (column, graph) whose STATE
lives in the cursor (`StreamPosition`: part id, run index, the first staging key not yet
examined). A fetch re-attaches it to the live part and the staging tail in O(1) + O(log);
nothing is stepped over or collected twice; only a stream whose part a checkpoint
replaced seeks again, by binary search on the run directory (`Part::run_index_at_or_after`)
and by key on the staging map. The reader OBJECT cannot live in the cursor — it borrows
the part and the staging tail, which the kernel must mutate between fetches — so its
state does; that is what "a reader living inside the cursor" comes to in Rust. Order:
one ascending `(node_id, k)` sequence for every cursor kind, across graphs (the DEC for
SQ-33 makes it the wire's promise). Tests: `cursor_readers.rs` (3) — one seek per stream
however many fetches, a re-seek exactly once after a checkpoint with the drain still
exact, `(node, k)` order across graphs; T-314's suite unchanged and green through the
new reader. Mutation-checked (5 breaks, each caught; the sixth hangs a test — which is
the detection — and is not re-run).

**(c) Measured (2026-11-29, release build), for the record — the cost the fix removes.** A reader is rebuilt for
every node a fetch starts and then steps over every earlier run and scans the staging map:
from parts, 2.9 µs → 2.9 µs → 3.8 µs per fetch at 500 / 1 000 / 2 000 nodes (≈ 1 ns per
stepped run); from a staging tail, 4.8 → 6.2 → 12.5 µs per fetch (≈ 6 ns per staged run) —
a full drain in one-node pages is quadratic in the node count: 25 ms at 2 000 staged nodes,
about a minute at 10⁵, hours at 10⁶. Large pages hide it (a 10⁹-cell drain in 8 MiB pages
costs ≈ 1 s of stepping in total). Removed by (b): a reader is opened when the cursor
moves to a node — once per node, never per fetch, whatever the page size.

**ED-34 · A GUARD edge linked while its source already sits in σ does not fire · found
T-315 · FIXED in the T-315 follow-up (DEC-10); the lag path is T-317's.** Propagation evaluates a GUARD on
`State(source)` (and on cell writes the guard's predicate reads); `ADD_EDGE` puts no
dirty item on the worklist. So a guard armed after its condition already holds waits for
the source's next motion — SPEC-01 §10 says "when the source reaches σ" and does not say
whether "has reached" counts. Options: (a) `ADD_EDGE` of a GUARD evaluates the new edge at
once (the requirement-gate precedent: a rule already met enables at once); (b) keep, and
state it in MODEL §6. **It is a P15 defect, not a choice.** Probed (2026-11-29): with the source already
`failed`, LINK of a GUARD (σ = `failed`) leaves the target in `running`; `BLOCKERS` then
reports NO pending guard for `auto_done` — the stall detector treats a guard as
level-triggered (armed while σ holds), the firing path is edge-triggered; and an UNRELATED
title edit on the source fires it (any cell write the source's rules read re-evaluates its
outgoing guards). MIRROR behaves alike: linked while the states differ, it copies nothing
until the source moves. So two independent writes — the motion and the edge — give different
outcomes in different orders, which ARCHITECTURE §5.1 and the algebra's own module law
forbid ("derived recomputation is order-insensitive"); and a guard armed on a source in a
TERMINAL σ can never fire at all. **Recommendation:** option (a) for both kinds, by DEC-10
(SPEC-01 §19): a GUARD is armed at the earliest moment the edge exists AND the source is in
σ; a MIRROR copies at the earliest moment the edge exists and the states differ; lag is
measured from arming (T-317's timer path must honour it). Fix: `apply(ADD_EDGE)` puts the
source on the propagation worklist for a GUARD / the target for a MIRROR — replay runs the
same code. Tests: fire at link for a terminal σ, equality of link-before / link-after
orders, MIRROR copy at link, blockers agree with firing. **When:** now, as a T-315
follow-up — it is a confluence hole in the write path T-313 put under review, and T-316's
CLI would let a user arm a guard that silently never fires.


**ED-35 · Every schema txn rebuilds every IndexDef view — grants included · T-315, measured
on the research pass 2026-11-29 · the grant skip FIXED in the T-315 follow-up; the precise
per-op form waits for evidence.**
`apply_schema_ops` rebuilds all views after ANY committed schema txn. Measured (release
build): 55 ms per 100 000 nodes and 0.61 s per 1 M nodes for 4 views — and one `GRANT`
record costs exactly the same. Linear: ≈ 6 s per schema txn at the SQ-43 target of 10 M
nodes with 4 views, ≈ 12 s with 8 — for an operation that changed nothing a view reads.
**Done (2026-11-29).** A txn whose every op is a `GrantOp` or `Revoke` skips the rebuild
(`kernel_indices.rs` `grants_do_not_rebuild_the_index_views`: no rebuild, no rebuild event,
views byte-identical; a txn carrying a grant AND another op rebuilds once). **With
evidence (T-501, SQ-43 scale):** rebuild only what a txn can touch — a `CreateIndex` fills its own view, a
`DropIndex` drops it, and the full rebuild stays the default for every op not proven
view-irrelevant, so a new op kind (DEC-07/08) can never go stale by omission. Never by
op-by-op whitelist of the relevant ones: stale-by-default is the safe direction.

**SQ-57 · Access control: grants on a graph, a subtree, a node — the model and
its edge cases · owner request 2026-11-30 · PAPER WRITTEN the same day
(`docs/ACCESS-CONTROL.md`): three options, the subtree-covering model recommended,
the case table and the prior art the task asked for; decisions D1–D9 proposed in its
§9 and awaiting the owner before T-318's authorization half.** The owner's ask: "something similar with grant on
graph/subgraph (like grant on table) … it should be simple but care about every
case", because the database has a composition forest and other entities.

*What the contract already pins [S]:* a **Role** is a named set of the five
kernel scopes — `read_subtree`, `write_structure`, `write_attribute`,
`invoke_action`, `administer` (SPEC-01 §14); a **Grant** binds a role to a
host-level subject at a target that is a graph key or a node reference, is
journaled, and "every allow/deny decision lands in the journal next to the
operation" (P9); the host policy table gives a session its scope CEILING and
catalog grants are checked by R11 in-transaction on every operation (SPEC-02
§4); an attribute's `write_scope` names one of the five scopes as an extra
requirement (DEC-06). Tests that bind the shape: SGT-14.1 (a read-only subject
invoking an action is `FORBIDDEN` and the journal holds the deny), SGT-14.2 (a
grant scoped to subtree S: writes inside S allowed, a sibling subtree
rejected), SGT-14.3 (a revoke applies to the next command; one in flight
completes), WPT-7.5 (grant → allow → revoke → deny, both journal entries carry
subject + decision).

*What the code has:* `r11_scope(subject_scopes, required)` checks a flat scope
list; `GrantTarget::{Graph(Key), Node(NodeId)}`; GRANT / REVOKE records; no
enforcement against a target yet (T-318). The kernel's `Subject` is the
trusted host process in library mode.

*The questions the research answers (each with the options and a
recommendation):*
1. **Resources and inheritance.** Is a grant's target a node of the
   containment tree — the Database, a graph, the subtree rooted at a node —
   with a grant covering everything below it (SGT-14.2's "inside S")? Is there
   a database-level target, and is `administer` database-wide only (schema
   txns are)?
2. **What each scope allows, operation by operation** — the full §7 command
   list plus the §8 reads: create / delete (cascade), link / unlink, set /
   append, action, the cursors and snapshots (does `read_subtree` filter a
   cursor's node set, and does naming a node outside the grant fail or return
   nothing?).
3. **Boundaries.** An edge from inside a grant to a node outside it; a GUARD
   or MIRROR whose derived effect lands on a node outside; a spawn effect; a
   cascade delete that reaches a sub-subtree the subject has no grant on.
   Which side needs which scope — and which changes are the ENGINE's (author
   `system`) and therefore not the subject's to be allowed?
4. **Membership over time.** Can a node ever move between parents (no command
   does it today — confirm, it is what keeps a subtree's membership stable)?
   Creation inside, deletion inside, and what a grant on a deleted node means.
5. **Several grants, denies, escalation.** Roles union; default deny; no
   explicit deny in v1? Who may GRANT / REVOKE (administer on the covering
   resource), and may a subject grant a scope it does not hold?
6. **The attribute dimension.** How `write_scope` (DEC-06) and a subtree grant
   combine; whether an attribute-level grant is wanted at all in v1.
7. **The journal.** SQ-21: an allow rides on the operation's record (it
   already carries the subject); a deny is one `AUTHZ` record — what goes in
   it, and what that costs in LSNs and replay.
8. **Cost at the sequencing point.** Ancestors per node are few (the forest's
   depth): an O(depth) walk per touched node, or a derived "nodes reachable
   from grant g" view maintained like an IndexDef view (T-315's path).
9. **The host ceiling.** Effective scopes = the policy-table ceiling ∩ the
   union of the grant's role scopes — stated, tested, and what the CLI's
   trusted subject means for it.

*Prior art to read for the paper:* PostgreSQL (object hierarchy database →
schema → table → column, role membership, `PUBLIC`, `GRANT OPTION`, default
privileges, implicit deny), Neo4j (`GRANT … ON GRAPH`, `ON NODES`, the
`TRAVERSE` privilege — the closest analogue to a forest), MongoDB (resource =
database / collection, built-in and custom roles), Apache Kafka (literal and
prefixed resource patterns), AWS IAM (allow / deny statements, explicit deny
wins), and Zanzibar / SpiceDB (relationship-based access — the general form of
"inside a subtree"; our composition tree makes it an ancestor walk instead).

*First-pass recommendation (to be argued in the paper, not decided here):*
**a grant is a scope set attached to a node of the containment tree, covering
that node and every descendant; a command is allowed when the session's
ceiling and some covering grant both hold the scope the command needs on
every node it changes; engine-derived changes are not checked; `administer`
is database-wide; default deny, no explicit denies in v1.** It is the
directory-permission model on the composition forest: one rule, few cases.

*Deliverable:* `docs/ACCESS-CONTROL.md` — the model, the case table (every
command × every boundary), the options with trade-offs, the recommendation,
and the proposed DEC text for SPEC-01 §14 — then the owner's decisions, then
T-318's authorization half.

**SQ-58 · An attribute that ever joined a set can never be removed · found on
the T-317 pass 2026-11-30 · owner decision required (not blocking).** DEC-07
makes `RemoveAttribute` `R13_IN_USE` while a rule, an index or a SET references
the attribute or a live cell holds it. Two facts of the v1 registry make that
permanent for every usable attribute: (1) an attribute reaches a node type only
through a set, and no op edits a set's members — so a set member is referenced
forever; (2) no command deletes a cell — `ATTR_SET` overwrites, nothing clears —
so "drain the cells" of an attribute means deleting the nodes that hold them.
In practice `RemoveAttribute` removes an attribute that was declared and never
used. Options: (a) leave it for v1 and say so (the removal of a USED attribute
is a v2 lifecycle: `AlterAttributeSet {add, remove}` + a cell delete);
(b) add both ops now. Recommendation: (a) — it is what the frozen registry
says, and a schema change that deletes data deserves its own decision.

**DECIDED 2026-11-30 (owner): (a) for v1 — and the rule behind it is now
written: a schema update never deletes data (SPEC-01 §19 DEC-15; `docs/MODEL.md`
§6; AGENTS.md rule 12).** The owner's reading: the database is non-destructive
storage as well — an attribute any node instance ever used stays while that node
exists; data dies with an explicit command (the node's deletion), never with a
schema update. Audited the same day: every removing or altering op in the registry
is guarded by live data or touches none; none deletes a cell, a node or an edge.
The v2 lifecycle — `AlterAttributeSet` and the question of clearing a cell — is
ED-41.

**SQ-59 · `NON_MONOTONE_PREDICATE` is not a code the registry has · found on the
T-317 pass 2026-11-30 · owner decision required (wording).** SGT-13.1 expects a
rule with an unknown form or an embedded expression to be "rejected
`NON_MONOTONE_PREDICATE`". SPEC-02 §7's closed registry has no such code, and
the whitelist is a Rust enum — an unknown form cannot be built at all. What
the kernel does: a transition naming a rule key that does not exist is refused
`SCHEMA` at the schema txn; the CLI grammar refuses an unknown form or an
expression at parse (exit 2), naming the whitelist. Options: (a) reword the
test row to "`SCHEMA` at commit; refused at the grammar" (recommendation);
(b) add the code to the registry by DEC. **DECIDED 2026-11-30 (owner): (a) —
SPEC-01 §19 DEC-14; the SGT-13.1 row is corrected in place.**

**A reading for the owner's eye — what DEPRECATION does (T-317, 2026-11-30).**
SPEC-01 §16 gives the discipline "deprecate → drain → remove" and the law
"tightening binds future writes only" but never says what the first step
does. Implemented as `[D]`: deprecation refuses NEW use — a cell holding a
deprecated enum value or attribute, an action entering a deprecated state, a
node of a deprecated type, a rule reading a deprecated attribute, a set with a
deprecated member — and touches nothing that exists: cells keep their values,
a node may still LEAVE a deprecated state (that is the drain), existing nodes
take writes to their other attributes. Removal stays the step that needs the
drain to be finished. `docs/MODEL.md` §6 says the same.

**SQ-60 · Engine-fired transitions execute no effects · found on the T-317 journal-time
pass 2026-11-30 · DECIDED 2026-11-30 (owner: agreed with the recommendation) — SPEC-01
§19 DEC-11; IMPLEMENTED in T-324 the same day.** T-324: `Machine::fire_engine` is the
invocation's check minus the actor gate plus the same apply (`check_ungated` +
`apply_checked`), so a timer-fired or guard-fired transition spawns and cancels
siblings like an invoked one; the timer path journals the spawns as engine-authored
`ADD_VERTEX` records after the `ACTION`, the guard path leaves them to the propagation
(derived; `Derivation::GuardFired` carries them for events; replay recreates the same
ids). Written down with it (`docs/MODEL.md` §6, §7): `select_branch` needs an invoker
(compiler rule); a guard's τ whose spawn the target cannot host is refused at the link;
a deadline's unhostable spawn refuses the time unit. Tests: `kernel_semantics`
`dec_11_*` (3) and `select_branch_needs_an_invoker`; ten mutations killed. The
finding, as recorded before the decision: The engine's derived
path — `on_deadline` (T-205) and guard-fired τ (T-204) — moves the state and returns
`engine_facts: []`: a transition that declares `spawn` / `select_branch` /
`cancel_siblings` executes them when a user invokes it and not when the engine fires
it. Nothing records that as a decision: SPEC-01 §9 defines effects on the TRANSITION
("creates a child instance under the acting node"; "Engine-applied structure ops are
journal facts authored by the engine") and says of timing only "the engine fires the
`on_deadline` transition". T-317's journal-time path mirrors the engine (state motion
only) and pins it with a test; it does not choose. Options: (a) effects apply to every
firing — for timers the journaled path already carries spawns as engine-authored
`ADD_VERTEX` records and must add ED-17 containment; for GUARD firings the propagation
fixpoint would create nodes whose ids and cancellation effects replay must reproduce
(P7/P9: derived state is re-derived, not journaled) — a real design item, its own task;
(b) DEC: engine-fired transitions are state motion only, and the compiler refuses
effects on an engine-only transition. Recommendation: (a) is the plain reading of §9
and what a schema author expects of an escalation deadline; decide it together with
SQ-61 before T-318, since both touch the derived path.

**SQ-61 · A GUARD edge's lag / deadline / predicate have no kernel surface · found on
the T-317 pass 2026-11-30 · DECIDED 2026-11-30 (owner: "agreed with A", after the two
worked examples) — SPEC-01 §19 DEC-13: `{sigma, tau, lag_ms?, predicate?}`; T-325 in
two stages.** The finding and the reasoning, as recorded before the decision:

*What the contract says.* SPEC-01 §10 gives a GUARD edge the params
`{sigma: state_key, tau: transition_key, lag_ms?, deadline_ms?, predicate: rule_key?}`
(validated R1); §13 says a NamedRule is "referenced by transitions, GUARD …". DEC-10
(§19) makes the guard's truth depend on "σ's predicate" and closes with "`lag_ms` is
measured from arming (§9)". Nothing says what a GUARD's `deadline_ms` does: §9's
deadline belongs to a transition and names an `on_deadline` transition to fire — an
edge has no such field.

*What the code does today, layer by layer.*
- Wire and CLI: `LINK {src, dst, kind, params}` (SPEC-02 §7); the grammar is
  `link <src> <dst> --kind guard --guard <sigma>,<tau>` — two keys and nothing else.
- Kernel: `Command::Link { guard: Option<(Key, Key)> }`.
- Journal: `ADD_EDGE` (record layout 3) carries `guard: Option<(Key, Key)>`; open
  rebuilds the params by scanning the journal for those records (ED-15).
- Engine: `KindParams::Guard { sigma, tau, lag_ms, deadline_ms, predicate }` exists;
  `validate_guard_params` is always called with `predicate = None` and returns
  `lag_ms: None, deadline_ms: None`; the machine stores `(sigma, tau)` per edge.
- Firing: propagation compares the source's current state key with σ by equality
  (`guard_tau_for`); a predicate on the source is never evaluated, and a guard fires
  the moment σ is reached.
- Lag: the only lag a guard can honour is τ's OWN `timing.lag_ms` (SPEC-01 §9),
  measured from the target entering τ's from-state. DEC-12 + ED-39 (T-317) make that
  path work: armed-but-blocked at the link, `BLOCKERS` reports `lag_pending`, and the
  lag elapsing re-evaluates the guards on the node.

*What cannot be expressed today.*
1. `predicate` — "fire τ when the source is in σ AND rule P holds on the source". τ's
   own `requirements` are evaluated on the TARGET, so a source-side condition has no
   other home; the workaround is an extra state in the source's model, reached by a
   transition that requires P.
2. A per-edge delay — two guards from different sources onto the same τ cannot wait
   different times. The workaround is one τ per source (a second transition with the
   same from → to and its own `timing`; the schema allows several per pair), which
   puts the delay on the TARGET transition, counted from the target's state entry —
   not from σ being reached.
3. `deadline_ms` — neither expressible nor defined.

*Options.*
(a) The full §10 shape on the edge: `LINK` GUARD params `{sigma, tau, lag_ms?,
    deadline_ms?, predicate?}`. Costs: record layout 3 gains optional fields (a
    `BREAKING` line while in alpha); the wire grammar and the CLI flag; R1 validation;
    full params stored per edge; propagation evaluates the predicate at DEC-10's
    points (the source's state and every cell the predicate reads on the source — the
    read-set index exists); the arming moment is recorded on the edge (asserted while
    σ holds, or the source moving into σ) and the lag counts from it; ED-15's scan
    widens. `deadline_ms` needs a DEC first — there is nothing for it to fire.
(b) Timing stays on the transition τ — one arming rule for the whole engine (§9:
    entering the from-state); the edge carries `{sigma, tau, predicate?}`; `lag_ms`
    and `deadline_ms` leave the GUARD entity by DEC. Costs: the predicate only — one
    optional key in record layout 3, the R1 validation that already exists, one rule
    evaluated on the source at DEC-10's points. Lost against (a): a delay counted
    from "σ reached" instead of from "the target entered its state" — (a) waits
    longer whenever the target was already waiting before σ was reached.
(c) v1 keeps exactly `(sigma, tau)`; the three fields leave the entity by DEC.
    Cheapest; loses the source-side predicate.

*Recommendation: (b).* It leaves one clock and one arming rule in the engine, and keeps
the one part of §10 that cannot be had any other way — the predicate. (a) is the right
shape the day someone needs "wait N after σ, not after the target's state entry", and
that DEC should then also define the edge's deadline.

**IMPLEMENTED 2026-11-30 (T-325).** `GuardParams {sigma, tau, lag_ms?, predicate?}`
rides `Command::Link`, record layout 3 (a flags byte after `(sigma, tau)`; records
written before it still decode), the CLI (`--guard s,t[,lag=ms][,predicate=rule]`) and
the engine (`GuardState {source, params, armed_us}`; `evaluate_guard` per edge; a
`GuardLag` marker on the wheel; `BLOCKERS`: `pending_guard` with the rule, `lag_pending`
with the edge's lag). Both examples below are kernel tests now
(`crates/lattice-tx/tests/guard_params.rs`, 9; `lattice-engine` timer_sgt9 +1; records
golden; CLI acceptance +1).

**Two worked examples, run on the kernel for today's behaviour (2026-11-30).** The
owner asked what each option does in practice. "Today" below is verified by a scratch
run (not committed — the behaviour it pins is what SQ-61 changes); (a) and (b) are by
design.

*Example 1 — auto-pay small expense reports.* `report`: `submitted → approved |
rejected`; `payment`: `waiting → paid | cancelled`; the rule "when a report is
approved and its amount is ≤ 1000, pay automatically" (τ = `auto_pay`).
- Today, with the natural model (one `approved` state): the guard keys on a state, so
  approving a €12,000 report fires `auto_pay` as well — its payment is `paid`. Wrong
  money movement, no error anywhere.
- Today, with the workaround (two approved states: `approve_small` requires
  `amount_lte_1000` → `approved_small`, `approve_large` → `approved_large`; σ =
  `approved_small`): only the small payment is `paid`; the large one stays `waiting`
  for the human `pay`. Correct — at the price of one extra state and one extra
  transition per condition; two independent conditions would need four.
- (a) and (b): σ = `approved`, `predicate = amount_lte_1000`; the kernel evaluates the
  rule on the source when σ is reached (and whenever a cell it reads is written).
  Small → `paid`; large → not armed, `waiting`. No split states.

*Example 2 — start the project three days after the contract is signed.* `contract`:
`draft → signed`; `project`: `planned → running`; τ = `kickoff`. "Three days after
signing" is a lag; the question is what it counts from.
- Order A — the project exists first (created at day 0), the contract is signed at day
  10. Today, ONE guard with `kickoff` carrying `lag_ms = 3d`: the lag counts from the
  project entering `planned` (day 0), so it elapsed on day 3 — at the signing the
  project is `running` at once. The cooling-off is skipped, silently.
- Order C — the contract is signed first (day 10), the project is created at day 10:
  ONE guard, the same τ: armed and blocked at the link, `running` exactly on day 13.
  Correct.
- Order A with the catch-then-wait workaround — TWO guards on the pair (`enter_cooling`
  without a lag, `kickoff` with a 3-day lag), an extra `cooling` state and its own
  model line (SGT-8.4: a model cannot carry both the direct and the delayed route): at
  the signing the project is `cooling` — and still `cooling` thirty days later. The
  second guard is never evaluated (ED-40).
- Order A with a deadline as the timer — ONE guard (`enter_cooling`), then in
  `cooling` a human `abort` whose 3-day deadline fires `kickoff` as its `on_deadline`:
  `cooling` at the signing, `running` exactly on day 13. Correct — at the price of a
  state, a model line and a transition that exists only to carry a deadline.
- (b): the same as "today" in every order — τ's lag counts from the target's state
  entry. Right in C, silently wrong in A unless the schema carries catch-then-wait.
- (a): ONE guard with `lag_ms = 3d` on the edge, counted from arming — the source
  moving into σ (A), or the edge's assertion while σ holds (C). `running` on day 13 in
  both orders. To define in the DEC: what the lag does when σ stops holding before it
  elapses (proposal: the guard disarms and the elapsed time is forgotten —
  level-triggered, like DEC-10 and `BLOCKERS`).

*What the examples changed.* Under (b) and (c) both everyday patterns end in a
SILENT wrong outcome when the schema does not carry a workaround — an invoice paid
that should not be, a cooling-off skipped. That is the one thing this project does not
accept elsewhere. **Recommendation refined to (a−): the predicate AND the edge lag
from arming; only `deadline_ms` leaves the entity.** Cost: record layout 3 gains
optional fields; the arming moment becomes machine-local state on the edge (it inherits
ED-15 — timers do not survive a restart yet — and is solved with them); the lag's
elapsing is an evaluation point (the T-317 `Dirty::Lag` mechanism). Stage it: the
predicate first (it is common to (a−) and (b) and cannot be had any other way), then
the edge lag — so the owner can stop at (b) if the second step proves too costly.
ED-40 is fixed with either: every matching edge is evaluated, not the first.

**ED-36 · The host config is validated and read by nothing; three keys cannot act in v1 ·
found on the T-316 re-read 2026-11-29 · T-316 wires the kernel limits; the rest lands with
its own task.** A scan for every `HostConfig` field outside `config/` finds no reader:
the 40 parameters are parsed, clamped, profiled — and the kernel takes `KernelOptions`
built by hand (the tests pass literals). So the SPEC-02 §10 law holds in the direction it
was written (no module carries a business-relevant literal) but its promise — a key has
an effect — does not hold yet. Three keys cannot act even once wired: `merge_max_parts`
and `merge_staging_bytes` (a v1 checkpoint merges all: never more than one part per
column — SQ-26) and `part_target_bytes` (a checkpoint writes one part per column whatever
its size). T-501 gives all three their reader (incremental parts, size-tiered merges).
The kernel limits (segment / record cap, reader grace, watch buffer, preview cells, the
cursor idle ttl, the cursor window) get theirs at T-316 through
`KernelOptions::from_config`; every other key is read by the task that builds its
subsystem (listener: network + auth; Host assembly: engine + resources + arenas). Until
then the profile files say so, key by key, so an operator is not misled.

**ED-37 · A database directory has no single-writer lock · found on the T-316 re-read
2026-11-29 · FIXED in T-322.** `Kernel::open` opens the active journal segment in append
mode and `JournalWriter` numbers LSNs from its own recovery pass; nothing stops a second
process — or a second `Kernel` in one process — from opening the same directory. Two
writers then append interleaved frames with duplicate LSNs to one segment, and the next
open refuses them (SPEC-03 §8: corruption inside the journal is never auto-healed) — the
database is lost, by design. No earlier task could hit it: every kernel test uses a
private directory and nothing could open a database twice. The CLI makes it one command
away (two terminals, one `--db`) — and a read-only CLI verb that opened the kernel as a
writer would have truncated another process's in-flight append as a "torn tail". Fix
(T-322, ARCHITECTURE §4): the kernel holds an exclusive advisory lock on `<db_dir>/LOCK`
from create / open to close; a second open is refused; a crashed writer's lock dies with
its file descriptor. A load that opens no writer (time travel's read-only path) takes no
lock.

**ED-38 · Three defects on the engine's timer path, hidden because nothing moved journal
time · found T-317 · FIXED in T-317.** Until `ADVANCE_TIME` existed, `logical_us` was
always 0 in the kernel and the timer path ran only in engine tests: (1) `on_deadline`
was fired through the derived path's actor gate, so a deadline could only target an
engine-armed transition (SPEC-01 §9: the engine fires it, whatever its actors); (2)
nothing cancelled a deleted node's timers — a dead node's deadline would fire; (3) the
wheel held ONE slot per (node, transition), so a transition with both a lag and a
deadline (§9 `timing`) could not arm the second. All three are fixed, each with a
kernel test, and recorded in `docs/MODEL.md` §11.

**ED-39 · A guard on a transition with a lag poisoned the kernel, and a lag elapsing was no evaluation point · found T-317 · FIXED in T-317 (SPEC-01 §19 DEC-12).** STATE.md asked T-317's lag path to honour DEC-10's arming rule, and no test covered a guard onto a τ that carries `timing.lag_ms`. Probed: `LINK` of such a GUARD while the lag had not elapsed failed with "kernel invariant broken: propagation failed: … lag 100ms not elapsed" and poisoned the database — `fire_guard_if_armed` mapped every dispatch error but `RequirementsUnmet` and `StateMismatch` onto a propagation error, and the kernel treats one as a post-sequencing fault. Had the link succeeded, the guard would never have fired either: DEC-10's evaluation points are the edge, the source's motion and cell writes — not time — so nothing re-evaluated the guard when its lag elapsed. Both fixed: a lag-blocked guard is armed and waits (`BLOCKERS`: `lag_pending` with what remains), and the `ADVANCE_TIME` unit that pops a lag marker puts the node on the worklist as `Dirty::Lag`, which re-evaluates the guards pointing at it — live and replay alike. Test: `guard_arming::a_guard_fired_transition_respects_its_lag_and_fires_when_the_lag_elapses` (four mutations killed). Before T-317 nothing could hit it twice over: `logical_us` never moved, so a lag never elapsed.

**ED-40 · Two GUARD edges with the same σ between one source and target — only the first is ever fired · found on the SQ-61 worked examples 2026-11-30 · for T-325 (DEC-13).** `Machine::guard_tau_for` walks the source's outgoing GUARD edges and returns the τ of the FIRST edge whose σ equals the source's current state; `fire_guard_if_armed` fires that one and never looks at the next. Verified: "catch, then wait" on a project — one guard into a `cooling` state, a second onto the same σ with a 3-day lag — left it in `cooling` thirty days later, while the same lagged τ behind ONE guard fires on time (`guard_arming`). No test covered a pair with two guards. A defect, not a reading: DEC-10 evaluates every edge. T-325 evaluates every matching edge, each with its own lag. **FIXED in T-325
(2026-11-30):** `Machine::guard_edges(source, target)` and `evaluate_guard` per edge;
test `guard_params::ed_40_two_guards_on_one_pair_are_both_evaluated` (the catch-then-wait
project now reaches `running` on time).

**SQ-62 · Where the SDKs live — one repository, or one each · the owner's question 2026-11-30 · DECIDED the same day (owner: agreed with the recommendation): (b) — which ARCHITECTURE §3 already said; the shared contract is now named there.** The question and the reasoning: Facts: the product is one Rust workspace today (kernel, Host, CLI, wire, pooler, admin); the Kotlin SDK is M4 (SQ-40); the wire protocol is versioned apart from the product (SPEC-02 §3; `docs/VERSIONING.md` §3); an SDK is published to its language's channel (Maven Central, npm, PyPI) on its own cadence. Options: (a) everything in one repository; (b) the Rust workspace stays, each non-Rust SDK gets its own repository, and the CONTRACT is shared — the specs, a machine-readable frame schema and the conformance suite, produced here and consumed there; (c) one separate repository for all the SDKs. How it is usually done: databases keep the server — and sometimes one reference driver — in the main repository and the other drivers in their own, tied together by a shared driver-conformance suite; a company with a monorepo practice keeps SDKs as directories. Recommendation: (b). An SDK versions against the WIRE protocol, not the product; its toolchain, CI, release channel and issue tracker are its own; the core repository stays Rust-only; an SDK contributor never clones the database. A Rust client, if ever, is the exception — same toolchain, a workspace crate. The cost of (b) is coordination on a protocol change, and the wire version rule ("same major, client minor ≤ server minor") plus the conformance suite are what pay it. When decided: wording in ARCHITECTURE §2 and §13.

**ED-41 · The attribute lifecycle after v1 — editing a set's members, and clearing a cell · from SQ-58 · owner 2026-11-30: after v1.** `AlterAttributeSet {set_key, add, remove}` — a reference edit, refused `R13_IN_USE` while a live cell of the member exists on a node of a type carrying the set — is what lets an unused attribute leave its set and then be removed (DEC-15). Separate, and a DATA command that needs its own decision: clearing a cell, so an attribute can be drained on nodes that stay. Until it exists, "ever used by a live node" and "holds a live cell" are the same fact; the day it exists, removal must say which of the two it means.

**ED-42 · `children_state` was evaluated and never re-read; a parent's `Enabled` flips were never announced; a child was accepted in a foreign graph · found on the T-318 re-read 2026-11-30 · FIXED in T-318 (the half that waits on nothing).** (a) The aggregation form (SPEC-01 §13 rule 7) read `children_of(node)` correctly, but DEC-10's evaluation points did not cover it: a child's motion put nothing on the worklist for the PARENT, so a guard on the parent armed and blocked by `children_state` never fired when the last child succeeded; nor did a child's creation or deletion. Now a child's motion, creation and deletion mark the parent (`Dirty::Aggregation`), and the parent's guards are evaluated again. (b) The enabled-action "index" was a per-unit before/after over the unit's own nodes: a parent's flip — caused by a child — was never announced, and nothing was kept between units. It is now kept (`enabled_index`), re-derived for the nodes a unit touched, their parents, and every node a derived motion moved or created; rebuilt for every live node at open so a reopen announces no phantom flip. (c) SGT-15.2 says composition never crosses a graph, but `CREATE_NODE {graph: B, parent ∈ A}` was accepted: the arrays put the child in the parent's graph (`add_child` copies it) while the journaled record said B — the journal and the memory disagreed, silently. Now `CONTAINMENT`. One existing test relied on the lenient behaviour to build a two-graph cursor (`cursor_readers::a_column_cursor_spans_graphs_in_node_k_order`); it now creates a project per graph. Tests: `kernel_aggregation` (6); six mutations killed.

**ED-43 · The column reader merged a node's staged cells with a linear search per cell — quadratic in a node's cells · found by T-321's MCT-4.3 test 2026-11-30 · FIXED in T-321.** `ColumnReader::next_run` collected a node's cells and, for every staged cell, ran `cells.iter_mut().find(...)` over what it had collected so far. Every cursor test used 5 cells per node, so nobody saw it; MCT-4.3's shape (one node, a huge vector) did: measured in the debug build, the fetch that loads one node's buffer took 0.26 s at 10 000 staged cells, 2.3 s at 30 000, 12.6 s at 70 000 — ×9 and ×49 for ×3 and ×7; at 1 000 000 (the test row's size) about 40 minutes, for a kernel cursor and a plain one alike. The writes were never the problem (≈ 8 µs per cell, linear). Fix: the part's run and the staged run are each in `k` order, so they are merged in one pass (`read::merge_by_k`; a staged cell still wins at an equal `k`). The same fetch is now milliseconds; T-321's 100 000-cell test went from 52 s to 2.6 s, almost all of it the appends.

**SQ-63 · Damage in the journal BEFORE the last snapshot — the rebuild-from-snapshot cannot restore the prefix · found on T-506 2026-11-30 · owner decision required (not blocking: the case is refused with a message naming it).** SPEC-03 §8's operator override "rebuilds parts/catalog from last good snapshot, losing only post-snapshot txns". That is exact when the damage is AFTER the snapshot: the snapshot and its parts are the state, the rotation's segment and anything after it are quarantined, the loss is reported. When a SEALED segment — before the checkpoint — is damaged, two things the prefix carries are gone with it: (1) the machine-local facts that live outside the snapshot and are rebuilt at open from the full journal (ED-15: GUARD params, the arming moments, journal time); (2) the journal's own starting point — `recover()` replays from LSN 1 and refuses an `LsnGap` (ED-16), so after quarantining the damaged prefix the journal would start above LSN 1 and no ordinary open could read it. T-506 refuses this case rather than guessing. Options: (a) a durable home for the machine-local facts in the snapshot (ED-15's answer — a snapshot field: `logical_us`, GUARD params with their arming moments, the wheel) plus a journaled horizon record that lets `recover()` start at the checkpoint's LSN (ED-16's answer); then a damaged prefix is quarantined like the tail and nothing machine-local is lost; (b) keep refusing: a damaged prefix means the storage beneath the journal is failing — the operator restores from backup. Recommendation: (a), as one DEC on SPEC-03 §3/§8 — it is the same decision ED-15 and ED-16 wait on, and SFT-8.1's part rebuild depends on the journal being complete from LSN 1 for exactly as long as (a) is not made.


**SQ-64 · The control TLVs §12.19 does not pin, RESUME's place in the handshake, and a code §12.19 names that the registry lacks · found on T-319 2026-12-01 · owner decision required.** §12.19 pins nine control tags; the listener needs more and carries them code-owned until decided: `ERROR`'s `0x0003 code / 0x0004 hint / 0x0005 detail`; `0x0013 resume_token_ttl_s` (PARAMS); `0x0023 credit_bytes (u64)` beside the pinned `0x0020 credit (u32)` — §6's window is `{frames, bytes}` and without a bytes tag a client could never renew it; `0x0024 session_id` (READY — §3 lists it, §12.19 does not); `AUTH`'s `0x0040 method / 0x0041 step / 0x0042 data` (the server-first and the server-final are AUTH frames, steps 2 and 3); `WATCH_SUB`'s `0x0056 kinds (u64 bitmask, 0 = all) / 0x0055 min_epoch / 0x0057 subtree`, its ACK's `0x0054 watch_id`, `EVENT`'s `0x0054 watch_id / 0x0055 epoch / 0x0056 kind / 0x0020 node (u32) / 0x0058 transition / 0x0059 enabled`; `GRANT`'s `0x0060 role / 0x0061 subject / 0x0062 target`. Three more points: (a) where RESUME sits — §3 has READY right after AUTH, §5 has RESUME{token} on the reconnect; the listener advertises no RESUME until this is decided; (b) `NO_OPEN_TXN` is named by §12.19 (4) but the registry has no such code — the kernel answers `INVALID_KEY "no open txn"`; (c) `EVENT`'s `delta` is not carried (ED-46). Recommendation: one DEC on SPEC-02 §12 pinning exactly what `crates/latticedb/src/serve.rs` carries, adding `NO_OPEN_TXN 0x031A`, and placing RESUME after AUTH, before READY. Subordinate to SQ-32 (where the registries live).
**DECIDED 2026-12-01 (owner: (a) for the tags with weak reservations at `0x0100+`, `credit_bytes` required, an audit of the current numbers; (b) for RESUME) — SPEC-02 §12.23; IMPLEMENTED the same day.** The audit moved three unshipped families so that no two share a number outside §12.19's own seven shares (watch → `0x0070`, AUTH → `0x0080`, replies → `0x0090`, grants → `0x00A0`), retired the second error registry, and reserved pools for the features the specs already name. RESUME's frame goes between PARAMS and AUTH — the only placement where READY still follows AUTH directly for a fresh client — and is evaluated after AUTH. Writing the tests for §12.21 showed the first reading was wrong: a full window STALLS a subscriber (nothing dropped, units whole); it is told `RESUME_EXPIRED` only when the kernel's cache no longer holds its place — the cache's floor is `Kernel::watch_cache_floor`.

**SQ-65 · The session-task model: threads now, async per ARCHITECTURE §8 · found on T-319 2026-12-01 · owner decision required (not blocking).** ARCH §8: "async session tasks multiplex sockets". No async runtime is in the workspace, and the kernel crates may hold none (blocking APIs only). The listener's first slice runs one thread per connection over blocking I/O. One consequence: an event for an idle connection is delivered at its next request or keepalive tick — there is no wakeup. Options: (a) keep threads and add a writer thread per connection (or a wakeup pipe) for immediate pushes; (b) move the Host to an async runtime when T-402 brings TLS — the larger change, the one ARCH §8 describes. Recommendation: decide before T-402; until then (a), with the tick latency recorded here.
**DECIDED 2026-12-01 (owner: (a), with the trigger to (b) explicit) — SPEC-02 §12.24, amending §12.8; ARCH §3/§8 and MANIFEST §10 amended the same day.** The target is services using LatticeDB as an internal database, not a public one with external users, so the session counts behind the async choice are not the v1 target — multitenancy may still reach them, hence the trigger: a profile's session target (none is written today) or QUIC. The model becomes a value of the host configuration when the second one exists. Found on the re-read: §12.8 (2026-11-27, CONFIRMED) had already chosen tokio for the wire crate — the first slice was built without re-reading it (MODEL §11).

**ED-44 · The SCRAM cooldown never ends · T-303 · T-320 (WPT-4.2).** `AuthEngine::cooldowns` is a set with no clock: a source in cooldown stays there for the process's life (§4: "default 10 s, host config"). The listener's test checks only that the sixth attempt is refused before an exchange.

**ED-45 · Watch fan-out resolves `readable_nodes` per session per committed unit · T-319 · T-320 (WPT-9.3: 5 subscribers, 1k events).** `fan_out` calls `Kernel::watch_events_since_as` per watch, which builds the subject's readable set each time — correct, and O(sessions × units) where it should be O(sessions) per unit. Measure at WPT-9.3; resolve before T-320.

**ED-46 · `EVENT` carries no `delta` · T-319 · T-406.** §9's `WATCH_EVENT {epoch, kind, node, delta}`: the listener carries epoch, kind, node, transition and the `Enabled` flag; an attribute event's new value waits for the Arrow/value codec (ED-18, SQ-33). `event_delta 0x0078` is reserved by SPEC-02 §12.23.

**Closed 2026-12-02 (T-410).** The correction to the paragraph above: the references were never a value codec's to carry (SPEC-04 §9 (6) — references, not values), and nothing of an event's is journaled. They are the kernel's event model's: `lattice_tx::References` on every `Event`, read where the event is emitted (SPEC-02 §12.34, DEC-35; the owner's law, DEC-34) and written as flat optional tags `0x0180–0x018C`. `event_delta 0x0078` stays reserved and is never written.

**ED-67 · A spawned node had no `node_added` · found by T-410's first kernel test · fixed 2026-12-02.** Two spawn paths emitted differently. A guard's firing creates its children in the propagation, and `quiesce` raised for each a state event and a structure event. An action's `Effect::Spawn` creates the child inside `apply_journaled`, and the journal acknowledges it as an engine-authored `ADD_VERTEX` record — which `apply` answered with a state event alone. So an agent watching `node_added` never learned of a node an action spawned, though it learned of one a guard did. Fixed: the engine-authored record raises `node_added` (with the type and the parent the record names) beside the initial state, whose cause is the effect's. Found in passing: the two paths agree now, and `replay_emits_the_same_references_event_for_event` pins that replay raises the same.

**ED-68 · The listener answered a client's PONG with an ERROR · T-319 · found by the owner's CI run 2026-12-02 (WPT-5.6, `serve`: 33 passed, 1 failed) · fixed the same day.** §5: "PING/PONG both directions." The session loop had arms for a client's PING, BYE, CANCEL, WINDOW_UPDATE, the reads and the writes — and none for a PONG, which fell to the last arm: `INTERNAL "unexpected frame"`, `Pong`. So a conforming client that answered a keepalive received a frame it never asked for. A client that pairs replies in order (the test harness does) then took that stale ERROR as its next request's reply. On a fast machine a reply beats the keepalive interval and no PING lands inside a request sequence; on CI's runner one did — at the end of a SCRAM handshake over TCP, where Nagle (ED-69) held the `READY` for a delayed ACK and let the session idle past its 40 ms interval. Fixed: a PONG is taken and answered with nothing; any frame from the client already cleared the misses, and the nonce is the client's to match its PINGs by, not the server's to check. `a_pong_answering_the_keepalive_is_taken_and_leaves_nothing_on_the_stream` fails on the old code deterministically; M172.

**ED-69 · Nagle was left on every TCP connection · T-319/T-402 · found on ED-68's trail · measured and fixed 2026-12-02.** `set_nodelay` appeared nowhere — not in the listener, not in a client, not in the spec. The wire's frames are small and go out in bursts: a reply and the events of its unit behind it, a `READY` beside a keepalive, an `ERROR` after the frame it refuses. Nagle holds the second of two back-to-back small segments until the first is acknowledged, and a client that is only reading acknowledges late. Measured on loopback with a warmed-up connection: **40.9 ms a pair** (40.86–41.06 over seven creates) against 0.0 ms with `TCP_NODELAY`; a fresh connection shows nothing, Linux acknowledging its first segments at once — which is why no local run ever saw it. Fixed: the listener sets `TCP_NODELAY` on every connection it accepts, before the handshake (the same socket carries STARTTLS); the test harness's client sets it too; SPEC-02 §12.36 asks it of every client. `a_tcp_reply_and_the_frames_behind_it_go_out_back_to_back` measures the gap (median under 20 ms; Nagle gives 41); M173. The Kotlin SDK and the pooler inherit the requirement.

**ED-71 · The mutation runner has no home · found on the 2026-12-07 recovery · OPEN.** AGENTS rule 15 names `/tmp/opencode/mutsync.sh`, `mutate2.py` and `wait_on.sh`; `/tmp` did not survive the power-off, and they were rebuilt from the rule's description and STATE.md's lessons. The rebuild found one more way a run can lie: a sync that preserves mtimes (`rsync -a`) makes a restored file look older than the binary cargo built from its mutant, so the copy kept the last two mutants' artifacts after a re-sync — the unmutated baselines of `host_import` and `audit_cli` failed until every source in the copy was touched. The runner now copies by checksum without mtimes (a rewritten file is newer than any artifact), reports `BROKEN` when no test ran (ED-65), `TIMEOUT` when a mutant hangs, `SKIP` when its pattern is not found exactly once, and its status file carries the tally. Proposed: the three scripts move into the repository (a `tests/tools/` directory, named in AGENTS rule 15) — the architect pair's call, since the repository carries no scripts today.

**ED-72 · A dead duplicate of a test file at the package root · found on T-509's survey 2026-12-08 · CLOSED.** `tests/kernel_options.rs` (the `latticedb-tests` package root) was an older draft of `crates/latticedb/tests/kernel_options.rs`: 369 lines, not under `tests/tests/`, so not a cargo target and never compiled. Nothing referenced it, and it differed from the live copy (the live one is the newer: `Row`, the `Path` import). A reader taking it for the test would believe three tests live in the workspace crate. Removed; the live copy's 3 tests are the `latticedb` `kernel_options` set of every report.

**2026-12-08 (T-509) — two more ways a run can hurt.** (1) **A test that launches its own test binary as the product can become a fork bomb.** Mutant E16 (`argv.iter().skip(2)`) made the recorder drop `--list`; the "product" then ran the test binary's tests again, each of them launching it again: 65 000 processes before it was killed. A depth counter did not suffice — one launch path (the plain child's) was not counted. The guard that holds: every such launch carries a `…SELF_TEST_PRODUCT` environment, and every test in that binary returns at once in product mode — proved by hand under the mutant (0.01 s, nothing left) before the runner touched it again. (2) **`pkill -f <pattern>` kills the shell that runs it** when the pattern matches its own command line; write `[m]utate2\.py`. The runner's per-mutant timeout is 300 s. `tools/test-evidence/` is a home in the repository for the report runner; the mutation scripts still have none.

**ED-70 · The allocator and the arenas are configuration without code · T-401 · found on the T-401 re-read 2026-12-03 (SPEC-02 §10, §12.9, §11).** `resources.allocator.backend` (mimalloc by default, `system`), `purge_delay_ms`, `allow_thp`, `huge_pages_gib`, `eager_commit`, and `storage.arena_structure_bytes` / `arena_parts_bytes` / `arena_sessions_bytes` are parsed, clamped and profiled — and nothing reads them: the workspace has no `#[global_allocator]`, and no arena is allocated to a size. SPEC-02 §12.9 promises "Allocator statistics exposed via the admin metrics plane" and §11 lists "memory arenas" among the Metrics; both would be lies if the exposition carried numbers for them. DEC-41 (4) therefore exposes none: no arena metric appears until the allocator is wired, and the task that wires it decides what can be measured truthfully. No task owns it today; proposed for M5's hardening or a task of its own — the architects' call.

**SQ-71 · What `deadline_fired.transition` names · found on T-410's implementation · DECIDED 2026-12-02 (delegated under AGENTS rule 14, within DEC-34's law; the owner is asked to confirm).** SPEC-04 §6's shape is `deadline_fired {node, transition, on_deadline}`. The timer-authored ACTION record carries one transition — the `on_deadline` one, the one that fired; the transition that was armed (whose deadline elapsed) is in no record, and the wheel has dropped it by the time the record applies. By DEC-34 it is therefore not on the wire. Decided: the wire's action event carries `transition` = the one that fired, `actor_class: timer` and `on_deadline` = the same key; the gateway's `deadline_fired` takes its `transition` from it. If agents need the armed transition's name, that is a journal record's field — SPEC-03's frozen body — and the owner's decision, not a lookup afterwards. Recorded in SPEC-02 §12.35 and SPEC-04 §9 (8).

**Closed 2026-12-02 — the owner: a journal record's field, not an event's; "propose the best solution for `armed` based on our architecture and implement it."** Chosen: `ACTION` gains one optional field, `armed` — the transition the timer was armed for — written only where carried as a tagged tail (`[1][key]`) after `to` (SPEC-03 §9.15). No byte sequence written before changes; `armed` is legal only on the timer's record, and anything else in the tail is refused by name; replay ignores it for state, and the event raised at the record's application carries it (wire `0x018D armed`, SPEC-02 §12.37; the gateway's `deadline_fired.transition` is it). Rejected, with the reasons: reading the armed transition off the wheel at application (implicit, order-coupled, dependent on sidecar-restored state — the record would not say why the action happened); a context record before the ACTION (two records a firing); a record kind of its own (against §9.12). Compatibility: no version byte in the format, so a binary from before refuses a newer journal at the first deadline's record — by name, never silently — as it refuses an unknown record kind; accepted before 1.0.0, as it was for `ADVANCE_TIME` and `AUTHZ`. Tests: `records_golden` (the layouts from before unchanged, the armed one pinned, the tail's refusals), `a_deadline_fires_as_the_timer` (the journal says why; replay reads it back), the socket test, the registry golden's fourteenth tag; M174–M179.

**ED-47 · `LINK`'s params have two code-owned readings · T-319 · SQ-32.** The listener reads `AUX 0x0034` (a u32); the wire crate's own command decoder reads a byte of `EDGE_ID 0x0033` (the placeholder-grade layer, ED-18). The listener's is the one a client can use; fold the other into SQ-32's decision. **FIXED in T-319 (SPEC-02 §12.22):** `AUX 0x0034` is `LINK`'s params; the decoder reads it.


**Decisions of 2026-12-01 (owner) — the M3/M4 queue, recorded together.** SQ-34 → SPEC-02 §12.25 (`STARTTLS 0x0D`, rustls; the frame type named by the owner, the rest the recommendation approved with it). SQ-36 → §12.27 (`SCHEMA_READ 0x39`; its tags are pinned with T-406's read pool — one DEC). SQ-39 and SQ-38 → §12.28 (backup = checkpoint + file set + sealed segments; audit export JSON Lines; the pooler as a churn absorber, identity translation by token at v1.x — BL-04). SQ-35: (a) in the order (c) — and the owner then delegated the admin plane's plan itself to the architect pair (T-401, last in M4's Rust track). SQ-40: (a), a DSL at v1.x (BL-05). SQ-37: (c) then (a), researched in T-408 and discussed with the owner before T-403. SQ-41: (a), at M5 (T-504). SQ-43: confirmed as written; M5 is an independent stage — its numbers are refined by T-508's research right before M5, not now. SQ-65's trigger: the session targets are §12.26 (dev 64, laptop 256, server 2 048, analytics 512; above 4 096 a runtime is needed). RESUME's placement: confirmed, §12.23. **Why the order:** the owner's instruction of the day — finish everything in M3/M4 except the Kotlin SDK, without breaks; M5's questions wait for M5. The Rust track (T-319 remainder, T-320, T-402, T-406, T-405, T-401, T-407) runs first; the Kotlin track (T-311, T-312, T-408, T-403, T-404) and the Supervisor sign-off come after it (AGENTS rule 14).

**BL-04 · Identity translation by a pooler token · v1.x · architect pair, 2026-12-01 (SQ-38 (c), the owner: "don't forget it").** The pooler authenticates upstream with a token that carries the client's identity, so it can pool connections across clients without holding anyone's credential. Needs a new auth method in §4's registry and a token format; until then the pooler is the churn absorber of SPEC-02 §12.28. Open when a second pooler consumer or a churn measurement asks for cross-client pooling.

**DONE 2026-12-02 (T-405; SQ-72): BL-04 is v1's, not v1.x's.** The method is `pooler_token` (SPEC-02 §4, §12.38 — DEC-38): the host's own signed statement that a subject authenticated, bound to the pooler's certificate, admitted by the policy table like any method. What remains of this entry is its last sentence — cross-client pooling — which v1's pooler does not do (DEC-28: one upstream connection a client).

**BL-05 · A Kotlin DSL for the SDK · v1.x · architect pair, 2026-12-01 (SQ-40).** The SDK ships typed commands and suspend calls (T-311); a builder DSL on top of them is a later ergonomics layer, designed with the SDK's first users.

**BL-06 · A SQL-like query surface — the next grand development stage after V1 · owner, 2026-12-08.** The first external audit (its item 4) recommended a declarative, SELECT-like query surface and joins across graphs. The owner's decision: MANIFEST §4's non-goal stands for V1 — "no SQL, no query planner, no general OLAP engine (OLAP-lite = cursors + kernels)"; the cursor's selection, filters and kernels ARE V1's query surface and are documented as such; a SQL-like concept is a BIG research first and the next grand development stage after V1. Nothing is designed now; the research task is opened when that stage is scheduled.

**ED-48 · The CI workflow was never parsed by anything local · found by the owner 2026-12-01 (GitHub: "Invalid workflow file") · FIXED the same day.** The `release-tag` job (58fd7d4, 2026-11-30) ran the binary through `cargo metadata` in a single-quoted YAML `run:` scalar that held single quotes of its own (`['target_directory']`): the scalar ended early and the file has been invalid since — every push red before any job started. Nothing local parses the file: the release check's tests cover the library, not the workflow. Fixed twice: the job is now `cargo run --release -p latticedb -- release --verify-tag "${GITHUB_REF_NAME}"` (no path lookup, no quoting), and `latticedb` ci_workflow parses `.github/workflows/ci.yml` with `yaml-rust2` and runs `sh -n` over every `run` step — the testing law applies to the workflow as to any other code (MODEL §11).

**ED-49 · The reader-grace GC truncated a file's age to whole seconds · found by CI 2026-12-01 (the determinism oracle's D4 on seed 462: two runs of one log left different files) · FIXED the same day.** `manifest.rs` unlinked a superseded snapshot (and an orphan part) when `mtime_age(path).as_secs() > reader_grace_secs`. With a grace of zero — the oracle's, and the reading "no window" — that is "older than a whole second": on a fast machine both runs of a log keep `snapshot.v1` (the checkpoints are milliseconds apart), on a slow runner one run crosses a second boundary between its two checkpoints and loses it. Wall-clock time decided a file's presence (P8), invisible locally, regular under a loaded CI runner. Fixed in `past_grace`: a zero grace keeps nothing — the file goes at once, whatever the clock says; a timed grace is wall-clock by design and is now read in full (`Duration`, not truncated seconds). Tests: `storage_seams` (a zero grace removes at once; a timed grace is read in full), `kernel_oracle` (the files a log leaves do not depend on how long it took — a 1.2 s pause changes nothing); the old reading fails all three. The oracle ran three times in parallel afterwards: green. **The fix then broke SFT-8.3 (CI, minutes later, and locally — the whole suite had not been rerun before the push):** the `MANIFEST.prev` fallback of SPEC-03 §8 (T-506) had worked only because the previous snapshot lingered by this very clock accident; the sidecar GC removed the previous sidecar at once all along. Read together, §3 and §8 give one rule — the generation `MANIFEST.prev` names stays whole (snapshot, sidecar, parts) until the next swap replaces it, older ones go after the reader grace — recorded as SPEC-03 §9.12c (delegated under AGENTS rule 14; the owner is told). Tests: `storage_seams` (the previous generation's snapshot and parts stay), `kernel_oracle` (the oldest goes, the previous stays, whatever the clock), `machine_sidecar` (current + previous); three mutations killed.

**ED-50 · A frame that paused inside itself desynced the stream · T-319's first slice · found by the wakeup's own test 2026-12-01 · FIXED.** The read was a `read_exact` under the keepalive timeout: a client that sent part of a frame and paused past the interval got that read timed out — the partial bytes were gone — and the next read took the remainder as a new frame's header. Rare before the wakeup (whole frames go out in one write), easy to hit with a pipe that rouses the reader. Now the keepalive measures time between frames only: once the first byte of a frame has arrived the frame has the keepalive budget (interval × misses) to complete, a tick never cuts it, and the wake is heeded at frame boundaries only; past the budget the connection ends and nothing else was sent. Tests: `a_frame_in_two_parts_survives_a_wake_in_between` (a pause past one interval, inside the budget), `a_frame_that_never_completes_ends_the_connection_within_the_budget`.

**SQ-66 · The listener's addresses had no configuration home · found on T-319's remainder 2026-12-01 · DECIDED the same day (delegated under AGENTS rule 14).** SPEC-02 §10's `network` group listed "listen backlog" but no socket: `ServeOptions` took a UDS path and a TCP address from nowhere. `network.listen_uds` — a path, relative to the Host directory when not absolute (ARCHITECTURE §4: the Host directory is the root) — and `network.listen_tcp` — `ip:port`, empty meaning no TCP listener (a plaintext listener is admitted only where the policy table says so; TLS is T-402's) — in every profile; restart-required; strict validation names the key.

**SQ-67 · The identity map file had no written form · found on T-319's remainder 2026-12-01 · DECIDED the same day (delegated under AGENTS rule 14).** `auth.identity_map_path` existed in the config and nothing read it; §4 named "the identity map file (CN or SAN URI → subject)" and a "UDS peer-cred map", and the engine's `uds_map` was keyed `uid:pid` — unusable for a real host, where a client's pid changes with every run. Decided (SPEC-02 §12.29): TOML; a `[uds]` key is a uid (every process of that user is the subject) or a `uid:pid` (that process alone, and it wins over the uid entry); a `[certs]` key is a certificate's CN or SAN URI; strict parsing names the file. Also on this pass: `auth.failure_threshold` (the engine's 5 was a code literal) and `network.kernel_queue_bound` (the listener's queue had no config home) — the inventory is now checked against the serialized tree itself (`config_wpt10`), after two hand-kept counts went wrong in one afternoon.

**ED-51 · §6's `WATCH_PAUSED` notice is not carried · found on T-320's WPT-6.2 · recorded 2026-12-01.** §6: "watches MAY be suspended (`WATCH_PAUSED` notice) after the session buffer exceeds its sub-limit". The listener's suspension is the credit stall of §12.21: the subscriber's events wait in order, nothing is dropped, and delivery resumes on the next WINDOW_UPDATE — but nothing tells a silent subscriber that the server is waiting for it. A client that renews on consumption never notices (it always has unread frames when its credit runs out); a client that renews on a timer never notices either. The notice needs a frame type: `NOTICE 0x0E` — the last free type in the control block after `STARTTLS 0x0D` — with `{notice: u16 (1 = WATCH_PAUSED, 2 = WATCH_RESUMED), watch_id}`, sent when a queue first stalls and when it resumes; it takes its place in the outbox like any frame. Recommended for T-406, when the watch stream gets its Arrow-side siblings; WPT-6.2's binding half — foreground latency unchanged, resume after credit — is proven without it (`wpt_sockets`).

**ED-52 · The Host process has no reload trigger and no live registry · found on T-319/T-320 · recorded 2026-12-01 · the live-registry half closed 2026-12-11 (T-515, SPEC-02 §12.56 — DEC-54) · remainder deferred 2026-12-11 (owner: option 1B accepted; T-527).** `ServeHandle::reload` applies the hot class (WPT-10.6) but no signal and no command calls it, and a database created under a serving Host is not served until a restart (`Host::reload` exists for a Host that outlives one command). ARCHITECTURE §12 names the event `admin.reload_config` — the admin plane (T-401) is the trigger; the registry reload belongs to the same task. Until then a Host is restarted for either. **2026-12-11 (owner-confirmed):** ED-52: deferred to the admin-plane task. Correctness intact, observability lacking. Mitigations (T-527): the tool's result names it (`served` field: `"when the Host next starts"`, matching wire CREATE's `"at once"`), the Host's refusal names it (`"registered, not served; restart the Host to serve it"`) and logs `host.database_unserved`, a test pins it. Target: a database is served at once through both channels — the registry's own atomic write as the trigger (the Host watches its registry file and attaches what appeared using the same internal attach both channels use; 1B). DEC at implementation.

**ED-94 · `database drop` of a registered database with no directory was an I/O error · found on T-515's re-read 2026-12-11, before the Host's arms of the lifecycle · FIXED the same day.** `Host::drop_database` opened `<dir>/LOCK` with `create` before anything else; with the directory gone (removed by hand, or never created) that is `cannot open …/LOCK: No such file or directory` — and the registry's entry stayed, in the way of a re-create (`AlreadyExists`), removable by hand only, which the registry's own header forbids. Never met: the embedded tests drop what they create. Now a registered database with no directory unregisters and answers dropped (SPEC-02 §12.56 (7)): nothing is there to lock or to remove. The wire made it worth finding — a remote operator has no hand to edit the file with.

**SQ-68 · STARTTLS's place was drawn two ways · found on T-402's rule-10 re-read 2026-12-02 · DECIDED the same day (delegated under AGENTS rule 14) · CONFIRMED by the owner 2026-12-02, with the sketch corrected (§3's drawing now shows STARTTLS after PARAMS — §12.31 (c)).** SPEC-02 §3's frozen drawing and MANIFEST §6's sketch put `STARTTLS` between HELLO and PARAMS; DEC-25 — approved by the owner on 2026-12-01 — says "after PARAMS"; T-302's module doc had followed the drawing. They cannot both hold. **Decision (SPEC-02 §12.31 (a)):** after PARAMS, granted by a new capability bit `STARTTLS(7)`, so that a client learns before AUTH whether TLS is offered and closes rather than downgrade — the capability rule §3 itself states ("both MUST NOT use unset capabilities"). RESUME's token and AUTH travel inside TLS; HELLO and PARAMS carry no secret. §3's drawing and the MANIFEST line now carry a pointer. If the owner prefers the drawing's order, the change is in one place: the listener reads one frame earlier, and DEC-25's sentence changes — nothing journaled or stored depends on it.

**ED-53 · A rule's `tls_state` matched exactly · found on T-402 · fixed 2026-12-02.** T-303's engine matched a rule's `tls_state` against the connection's state with `==` (or `any`), so under TLS a `require` rule refused a client that also presented a certificate — the stricter connection failed the weaker rule. A rule's state is now the connection's minimum (SPEC-02 §12.31 (b)): `any` asks nothing, `none` is plaintext only, `require`/`verify_ca`/`verify_full` are floors.

**ED-54 · The PROXY v2 footgun guard was codec-level only · found on T-402 · fixed 2026-12-02.** WPT-3.3 passed against a helper function; the live listener of T-319 never looked: a proxy's header was parsed as a frame header (`0D` is a frame type, STARTTLS's since DEC-25) and answered `expected HELLO`. The listener now peeks — never reads — a TCP connection's first bytes and closes at once on the signature, logging `PROXY_V2_UNEXPECTED`; with `network.proxy_protocol` the 16-byte header is read first and names the source (WPT-3.3, WPT-3.4 live).

**ED-55 · The crypto provider is `ring` · recorded 2026-12-02.** rustls's default is `aws-lc-rs` (a C/asm build with cmake on some platforms, minutes on a cold cache); `ring` builds in seconds with `cc` alone and carries the same TLS 1.2/1.3. Named in `latticedb::tls::provider`, not installed as a process default. FIPS, if a release ever needs it, is the one-line switch to `aws-lc-rs` with its `fips` feature.

**ED-56 · Three faults in the listener's TLS stream · found by T-402's live tests · fixed 2026-12-02.** Each hid below ~4 KiB of traffic. (1) A socket read was fed to rustls once; rustls takes 4 096 bytes per `read_tls`, and the rest of a 17 KiB read was dropped — 8 KiB stalled to the keepalive, 20 KiB ended `BadRecordMac`. (2) The frame reader polled the socket before every read; under TLS the rest of a frame can be decrypted in the connection while the socket is empty — a body waited for a poll that never fired. (3) `Write::write_all` does not flush; a frame encrypted into the connection waited there for the next read — the server-first of SCRAM never left. The discipline is in `docs/MODEL.md` §8a and pinned by mutations M67–M69; the tests are `latticedb` tls (`a_frame_larger_than_one_read_travels_whole_under_tls` and the SCRAM flows).

**SQ-69 · What T-406 had to read into the read plane · found on T-406's rule-10 re-read 2026-12-02 · DECIDED the same day (delegated under AGENTS rule 14) · CONFIRMED by the owner 2026-12-02, all seven readings as written (§12.32).** DEC-22 left the read plane's tags "provisional … pinned by T-406's decision". Seven readings are now SPEC-02 §12.32: (a) a snapshot wider than `max_frame` is `LIMIT_EXCEEDED` naming the way out — v1 pages cursors, not snapshots (a paged snapshot is a minor version's); (b) a fetch is several frames when its window is past the frame clamp, `more` saying so, and fetches are served one at a time per connection; (c) a page is made only when the credit can take it — §6's "never buffer beyond the window" holds for reads too; (d) a CANCEL from a connection of its own names the session by id and proves its right with the secret, on either transport; its own ACK is data; (e) `NOTICE` is control, uncharged — the subscriber it tells has no credit; (f) `SCHEMA_READ` shows a graph grant its graph and the grants on it, a node grant its graph, and the definitions to everyone with a grant; (g) the catalog's tables' columns (DEC-32 f). Two neighbours were found unowned and are proposed as tasks: ED-57 + ED-63 (T-409: the schema plane's op encoding and LINK's GUARD parameters) and ED-46's real content (T-410: the event references SPEC-04 §6's shapes need).

**ED-57 · `LINK`'s GUARD parameters do not cross the wire · found on T-406's WPT-8.4 · open 2026-12-02.** T-325 gave GUARD edges σ, τ, an optional lag and predicate (SPEC-01 §19 DEC-13), and its row ends "the wire `LINK` params are re-pointed with T-319 (ED-18)". They were not: `decode_command` builds `Command::Link { guard: None }` for every LINK. A client can make a GUARD edge with no parameters and nothing more. Proposed with ED-63 as **T-409** — four tags beside `aux` (`0x0035–0x0038`: `guard_sigma`, `guard_tau`, `guard_lag_ms`, `guard_predicate`), the decode, and a mutation-pinned test. Until then the live WPT-8.4 makes its guard through the library.

**Closed 2026-12-02 (T-409)** — with a correction to the paragraph above, found by T-409's first live test: the kernel never admitted a parameterless GUARD edge. The listener built the LINK without its parameters and the kernel refused it `INVALID_KIND_PARAMS`; so over the wire no GUARD edge could be made at all — not one without parameters. Now `0x0035 guard_sigma` and `0x0036 guard_tau` are required on a GUARD edge, `0x0037 guard_lag_ms` and `0x0038 guard_predicate` optional, decoded into `Command::Link {guard}`; on any other edge kind the kernel refuses them by name (SPEC-02 §12.33; SQ-61's socket test; mutations M135–M137, M143).

**ED-58 · `LINK`'s `aux` read as a `u64` · found on T-406's snapshot-shape test · fixed 2026-12-02.** §12.22 pins `aux` a `u32`; T-319's listener read it with `get_u64`, and a 4-byte value fell to the `None => 0` arm — a conforming client's params were dropped without a word. Read as the `u32` it is now; a wrong width is `INVALID_KEY` naming it.

**ED-59 · `WATCH_SUB`'s ACK carried no `request_id` · found on T-406's notice test · fixed 2026-12-02.** §12.19 (1): "on every request and every reply". The ACK carried `watch_id` and `current_epoch` only. It carries the request's id now.

**ED-60 · A watch on an uncovered subtree was registered · found on T-406's authorization test · fixed 2026-12-02.** §12.18 (b) lists "a watch on a subtree" among the reads that name a node: no grant covering it is `FORBIDDEN` by name. The kernel thread registered the watch unchecked; delivery was filtered by subject (`watch_events_since_as`), so nothing leaked — but the refusal was missing, and an empty watch answered a probe with "accepted". `Kernel::authorize_watch` now refuses by name and journals the denial like every other.

**ED-61 · Cursors outlived their session · found on T-406's refusals test · fixed 2026-12-02.** A cursor was removed only by a fetch of its own session (the idle check lived there): a session that ended with cursors open kept them for the process's life — §8's "idle cursor TTL 60 s (server-side GC)" had no sweep. `Kernel::forget_cursors(session)` at session end, `Kernel::gc_cursors()` past the TTL, called as cursors open.

**ED-62 · A fetch read one page ahead, and a CANCEL dropped it · found on T-406's WPT-5.5 · fixed before merge 2026-12-02.** The first pull loop made a page, then looked for credit; short of it, the page waited as "pending". A CANCEL dropped the pending page — but the kernel's cursor had already moved past its rows, and the fetch that followed skipped them (the test saw 1 083 keys missing). A page is now bounded by the credit's bytes before it is made; the kernel's byte estimate being at least the Arrow encoding's, a page so bounded always leaves, and nothing is ever pending. MODEL §5 states the discipline; mutations M91 and M93 pin it.

**ED-63 · Nothing carries the schema plane over the wire · found on T-406's rule-10 re-read · open 2026-12-02.** `SCHEMA_PLAN` and `SCHEMA_TXN` are frame types `0x37`/`0x38` with a `0x0120–0x013F` pool reserved for "op kinds and their fields, the largest family" (§12.23); T-308's codec passes `ops` as opaque bytes to a fake, and no task owns the encoding. An SDK or the MCP gateway cannot change a schema remotely; the admin plane plans but does not apply (ARCHITECTURE §11). Both are `CAPABILITY_MISMATCH` by name until **T-409** (proposed: the op encoding, its golden, and ED-57's four tags).

**Closed 2026-12-02 (T-409).** SPEC-02 §12.33 (DEC-33): an op crosses as a typed entry — `{kind}` in SPEC-01 §16's registry order, `0..=30`, and the op's fields; a field number has ONE meaning whatever op it sits on (`0x0200–0x0244`, 69 of them), every choice a token the catalog's tables carry by name, and the write side mirrors the read side (an attribute's `type` is the string `read::type_name` writes). Strict: an op's field its kind does not read, a missing one, a token outside its set — `INVALID_KEY` naming the op, the field and what was wrong. A dry run answers an op a row — accepted, or the rule and the live reference — beside the unchanged epoch (ED-64: it runs the kernel's checks too). The registry golden pins every number. An SDK and the MCP gateway can change a schema remotely.

**ED-64 · A dry run missed the kernel's own refusals · found by T-409's WPT-8.5 before merge · fixed 2026-12-02.** `Kernel::schema_plan` ran the catalog's plan alone. The catalog's plan sees what the catalog sees — an unknown key, a duplicate, a cycle — and not what the kernel checks at commit: a live reference (R13 — a transition an edge still uses, an attribute an index still names) or a declared default that does not conform to its attribute (R6). So an op with a live reference was *accepted* by the dry run and *refused* by the commit: the dry run did not say what the commit would (WPT-8.5's law). Fixed: `EngineState::fold_kernel_refusals` folds the kernel's checks into the plan's rows, for every op the catalog's plan still accepts — `rule` (`R13_IN_USE` | `R6_INVALID_DEFAULT`) and `path` (the live reference); `Kernel::schema_plan_as(subject, ops)` authorizes as a `SCHEMA_TXN` does (administer; a denial is journaled) and writes nothing. Pinned at the kernel (`a_dry_run_says_what_the_commit_would`) and over a socket (WPT-8.5); mutations M130–M134.

**SQ-70 · Is the schema-file DSL a wire format? · found on T-409's design · DECIDED by the owner 2026-12-02.** The op encoding had two candidates: (A) typed entries — a kind and typed fields, one meaning a number; (B) the CLI's one-op-a-line grammar carried as text and parsed on the server. Decided (A): the DSL is the CLI's client-side format, compiled locally into entries, its errors shown locally; the server sees entries only. A server that parses text is a second grammar to keep in step with the first, and a file's errors belong where the file is. Recorded in SPEC-02 §12.33 (DEC-33) and `docs/CLI.md`.

**ED-65 · Three mutations were false kills · found by T-409's full mutation run · fixed 2026-12-02.** The full set reported 132 killed and none survived, but three lines read `tests run: 0`: M22 (a resume rewinds to what was sent), M22b (a watch that sent nothing rewinds to its start) and M26 (BYE ends the session). Each failed to compile — `delivered` moved, a `BTreeMap` given a method it does not have, a field renamed — because T-406 and T-409 changed the code under their anchors, and the script counted any non-passing run as a kill. So three of §5's behaviors were believed covered while no test ran against the mutant. Fixed: the three re-pointed so they compile. M22 and M26 were killed at once; **M22b survived** — no test covered "a watch that sent nothing resumes from where it was subscribed", and the first test written for it passed under the mutant too, because a unit still in the session's queue is delivered from the queue whatever the cursor says; the behavior shows only when the unit has left the queue for the connection's outbox and dies there unsent (`a_watch_that_sent_nothing_resumes_from_its_start`: credit spent to zero by hand, a unit committed, nothing sent, the crash, the resume — the unit comes, whole, and nothing from before the subscription). The script now reports a mutant no test ran against as `BROKEN` and lists it with the survivors, never as killed.

**ED-66 · A test's idle window was unguarded · found by the owner's run 2026-12-02 (`serve`: 33 passed, 1 failed) · fixed the same day.** `a_frame_in_two_parts_survives_a_wake_in_between` (§5: a keepalive tick never cuts a frame that has begun) wrote half a PING on session `a`, then — before the other half — connected a second session and created a node to push an event. All of that stood between `a`'s last frame and the half frame, with `a` silent and reading nothing; the interval was 100 ms and the budget three intervals. A session silent for its budget is closed (§5, WPT-5.6) — correctly. Unloaded the setup takes ~380 µs; under 96 CPU burners ≤ 11 ms; under a 3× workspace stress run ≤ 14 ms, 367 runs and none failed — the failure needs a stall of the kernel thread itself (its journal fsync) of 300 ms or more, which a disk saturated by build and test I/O can produce. The owner's run overlapped one of the lead agent's 3× stress runs on the same machine and working tree. The fault was the test's: it measured a tick, and left everything else to the machine. Fixed: the writer connects before `a`'s last frame, so nothing but one round trip stands before the half frame; the budget is twenty intervals (2 s), as WPT-5.6 already asked for its handshake ("a loaded machine needs a budget wider"); and a keepalive PING from the server is answered as any client would instead of failing the test — control traffic is not a cut. What the test proves is unchanged: M45 (a wake read only at a frame boundary), M46 (a begun frame cut by the tick) and M47 (a begun frame with no budget) are each still killed by it.

**SQ-72 · How the pooler authenticates the fresh upstream connection · found on T-405's rule-10 re-read 2026-12-02 · DECIDED the same day (owner: (b), BL-04 in v1).** SPEC-02 §12.28 (DEC-28) makes the pooler a churn absorber: "when an upstream connection is lost the client's connection stays and the pooler resumes the session by its token on a fresh one (§12.23)", with "no credential lives in the pooler". Read together with §12.23 these cannot both hold in v1. A RESUME is sent between PARAMS and AUTH and evaluated after AUTH, and "the token must be one it still holds, offered by its own subject over the same transport" (MODEL §8a). On the fresh upstream connection the pooler has the token and nothing to authenticate with: not the client's password (DEC-28 forbids it), not a replay of the client's SCRAM messages (a fresh server nonce invalidates the proof), not its own identity (the subject check fails — that is identity translation, BL-04, v1.x). So the upstream-loss resume as promised needs one more decision. **Options.** (a) *A trusted proxy may RESUME without AUTH*: §12.23 admits a RESUME offered with no AUTH only over TLS from a proxy identity the Host is configured to trust (`auth.resume_proxies`, nothing by default); the connection takes the session's subject from the token. The token becomes a session credential inside the proxy's channel — it already is for anyone holding it who can AUTH as the subject; this narrows who must AUTH to a configured mTLS identity. No new auth method, no token format change. (b) *BL-04 now*: a pooler token as a §4 auth method with a token format — the long-term shape, and it unlocks cross-client pooling; the largest change (§4 registry, token format, Host verification). (c) *The client resumes itself*: nothing in the spec; on upstream loss the pooler closes the client connection, the client reconnects with its token, and the pooler maps it to the current upstream token — the session survives (watches, open txn), but the client is aware: one reconnect. Weaker than DEC-28's promise. (d) *The pooler holds client credentials* — rejected by DEC-28. **First recommendation (a), withdrawn the same day — the owner's reading stands.** (a) was chosen for the smallest spec delta, and the carve-out was described as "narrowing who must AUTH"; it is not a narrowing. (1) It breaks §12.23's invariant by exception: a RESUME with no AUTH by the session's subject. (2) It makes the proxy an authority over sessions, not a relay — a TLS-terminating pooler already controls its clients' live traffic, but (a) would let it resume sessions with no client present, and one compromised proxy would hold that power for every session routed through it. (3) The pooler would vouch for a subject it does not own — the anti-pattern DEC-34 names in another place: a connection the subject did not authenticate is not the subject's, whoever says so. (4) A carve-out and a registry of proxy identities are hard to retract. (5) BL-04 would supersede it while it lived on as a legacy path. Its one merit is that the client is unaware. **Recommendation now: (b) — BL-04 in v1**, the honest shape: the fresh upstream connection is authenticated by a method of its own in §4's registry — a policy rule, a scope bound, an audit line, like any other — not by a rule standing outside the policy table. Concretely: a **Host-issued resumption credential**, the Host's own signed statement that subject S authenticated as this session until T, bound to the proxy's TLS identity, which the pooler presents as its AUTH on the fresh connection. The pooler asserts nothing and relays the Host's assertion; an ephemeral per-process key suffices (resume state is in memory and dies with the Host); a policy that admits no such rule switches the path off — reversible by configuration; and cross-client pooling later builds on the same method and token format, so there is no legacy path. (c) is not replaced by it: the client reconnecting and resuming itself stays as the fallback when the credential is refused or past its TTL, and it is built first, since it needs no spec change. What does not depend on the answer: TLS both ways (landed), the verbatim proxy with one upstream per client, the refusals a TLS-terminating proxy implies (`uds_peer`, channel-bound SCRAM, STARTTLS), and the client's own RESUME through the pooler — its AUTH travels with it. DEC-28's text needs the correction the decision picks.

**DECIDED 2026-12-02 (owner): (b), now — BL-04 is v1's, inside T-405.** The owner's words: "(b) right now … it will go with V1." The lead agent's advice had been (c) now and (b) next, on effort — (b) roughly doubles the pooler's work and adds a security surface M5 must harden; the owner chose the stronger design knowingly. One correction stands: a resume the server refuses (a credential past its TTL, a Host restart) still ends the client's connection — failure handling of a few lines, not (c) built as a feature. SQ-74 resolves with it: ARCHITECTURE §13's M4 criterion "pooler identity translation live" stands, and BL-04 moves from v1.x into M4.

**SQ-73 · Where the TLS stream lives · found on T-405's first step · DECIDED 2026-12-02 (delegated under AGENTS rule 14).** ARCH §3 gives `lattice-pooler` one dependency, `lattice-wire`; TLS material and the stream were in `latticedb`. Moving them to `lattice_wire::tls` keeps the crate list and the stated dependency (`latticedb::tls` re-exports); the stream gained the client's side for the pooler and a budget by a timed read in place of a poll. A new crate was the alternative and would have changed ARCH §3's tree. Ten mutants followed the code (M67–M69, M74, M77–M80, M86–M87), re-pointed; M181 pins that a handshake read waits.

**SQ-74 · M4's exit criteria name identity translation; BL-04 defers it to v1.x · found on SQ-72's re-read 2026-12-02 · owner decision required (decided by the answer to SQ-72).** ARCHITECTURE §13's M4 row ends "gateway matrix demo; MCP tool demo; pooler identity translation live". BL-04 (2026-12-01, SQ-38) places identity translation by a pooler token at v1.x, leaving v1's pooler a churn absorber. One of the two is stale: if §13 stands, BL-04 is M4's planned scope and SQ-72's (b) is its delivery; if BL-04 stands, §13's M4 row must say "churn absorber". Not absorbed silently: the row is amended whichever way the owner decides.

**CLOSED 2026-12-02, with SQ-72:** (b) was chosen — BL-04 is v1's, inside T-405 — so ARCHITECTURE §13's M4 criterion "pooler identity translation live" stands as written, and nothing is amended: the criterion is met by `pooler_token` (SPEC-02 §12.38) and the pooler (§12.39, `docs/POOLER.md`).

**SQ-75 · A policy rule admits one method; a pooler's connection class needs two · found on T-405's implementation 2026-12-02 · DECIDED 2026-12-02 (the owner confirmed the recommendation: a rule may admit several methods — SPEC-02 §12.40, DEC-40; T-405b; the pooler on one address).** §4's table takes the first rule matching (listener, database, subject, source, TLS state), and that rule's method is THE method. A pooler's upstream connection needs two: the client's SCRAM it forwards on a first connect, and its own `pooler_token` on a resume — same listener, database, subject and TLS state. Within §4 as it stands the only key that can tell them apart is `source`, so v1 gives the pooler two addresses (`upstream.resume_local_address`, SPEC-02 §12.39) and the Host's policy names both. That works behind a load balancer only when the balancer says the client's address (PROXY v2, which the Host carries, §12.20). **Proposed, for the owner:** let a rule admit several methods — `method = ["scram_sha_256", "pooler_token"]` — first match unchanged within a method, a rule admitting one method as before; additive to §4's grammar, and it would let a pooler keep one address. The two addresses were v1's way for a day; since DEC-40 `docs/POOLER.md` names one address with a rule admitting both methods the recommended way, and keeps the two for a Host whose policy must give a rule one method.

**SQ-76 · `protoc` is nowhere: the admin plane's code generation · found on T-401's rule-10 re-read 2026-12-02 · DECIDED the same day (delegated under AGENTS rule 14; the owner is told).** §11's gRPC plane is tonic on the admin listener (the owner, SQ-35). tonic's code comes from the `.proto` through `protoc` at build time — and `protoc` is installed neither on the dev machine nor guaranteed on a runner. Decided: the build vendors it (`protoc-bin-vendored`, named by `build.rs`) — no system package to install, the same build here and in CI; the `.proto` lives in the repository as §11 says ("full .proto in implementation repo"), and the generated code is not committed. The alternative — a system package — would make a fresh checkout depend on what the machine has, which the §10 law (nothing hardcoded, everything said) rejects for configuration and good sense rejects for builds.
