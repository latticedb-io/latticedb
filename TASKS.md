# TASKS — LatticeDB V1 (the ledger)

> Contract: MANIFEST v0.3 · ARCHITECTURE.md · SPEC-01…04 (all frozen v1.0)
> Scope: **V1 = single development stage spanning M1–M4** (M5 hardening = Supervisor gates).
> **Re-cut (owner, 2026-12-08):** the SDKs and gateways are not part of V1 — they follow the
> second external audit (M7, below). The client/server product is M4 (MANIFEST §8, §10).
> Every task cites spec sections + test IDs. No task without spec refs; no spec section
> without tasks. New ideas go to `BACKLOG.md`, never into V1 silently.

## Process law

- **Roles.** Architect pair (owner + opencode) — decisions only via decision entries
  (DEC-x in the owning spec / manifest). opencode = engineer + QA. **Supervisor**
  (independent agent, separate sessions) — reviews every completed task against spec refs
  and acceptance criteria; gates quality; never implements.
- **Testing law (strict).** Every test — unit included — is a real functional test:
  verifies data consistency, mutation, state outcome, replay identity. "Exit 0 = passed"
  is forbidden. Spec Test Definitions (purpose / principal target / expected outcome /
  level) are binding.
- **Definition of Done.** spec refs cited → acceptance tests green → Supervisor sign-off
  → ledger status updated → no unplanned features.
- **Statuses:** `pending → in_progress → review (Supervisor) → done` (+ `blocked`).

---

## M0 — bootstrap (pre-M1)

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-000 | Repo skeleton: workspace per ARCHITECTURE §3, CI (fmt/clippy/test), toolchain files | ARCH §3 | CI green on empty crates | — | done (m0-bootstrap) |
| T-001 | Config subsystem: TOML parse, strict validation, profiles, autodetect skeleton | SPEC-02 §10 | WPT-10.3–10.6 | T-000 | review (Supervisor, deferred to V1 gate) |

## M1 — graph core + storage + schema graph

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-101 | `lattice-core`: identifiers, epochs, node-id spaces, SoA/CSR arrays, cell types (scalars, records + presence bitmask) | ARCH §4; SPEC-01 §3, §5 | cell round-trip tests; array invariants | T-001 | done (m1-graph-core) |
| T-102 | `lattice-schema` entities: full catalog inventory, key grammar | SPEC-01 §2–§15 | SGT-2.1–2.3 | T-101 | done (m1-graph-core) |
| T-103 | Schema compiler: masks, read-sets, enabled-action index, ranks | ARCH §7; SPEC-01 §7, §9 | compile/recompile identity tests | T-102 | done (m1-graph-core) |
| T-104 | Schema transactions: op registry, R13, dry-run | SPEC-01 §16 | SGT-16.1–16.3 | T-103 | done (m1-graph-core) |
| T-105 | Journal: segments, framing, LSN, rotation, torn tail | SPEC-03 §6 | SFT-6.1–6.4 | T-101 | done (m1-graph-core) |
| T-106 | Snapshot: header/arrays/catalog blob/footer, CRC | SPEC-03 §3 | SFT-3.1–3.3 | T-105 | done (m1-graph-core) |
| T-107 | Parts: format, run directory, presence, zone maps | SPEC-03 §4 | SFT-4.1, 4.3, 4.4 | T-101, T-108 | done (m1-graph-core) |
| T-108 | Codec registry + chains + determinism | SPEC-03 §5 | SFT-5.1–5.3 | T-101 | done (m1-graph-core) |
| T-109 | MANIFEST swap + GC + archive retention | SPEC-03 §2 | SFT-2.1–2.2, 6.3 | T-106 | done (m1-graph-core) |
| T-110 | Scalar-as-column (k=0) + LSN overwrite resolution | SPEC-03 §4.1/§9.1 | SFT-4.2 | T-107 | done (m1-graph-core) |
| T-111 | M1 CLI smoke: create → write → restart → replay verify | ARCH §13 M1 | SFT-1.1 (seed mode); exit criteria met | T-104, T-106–T-110 | done (m1-graph-core) |
| T-112 | Template bundle installer + 3 bundles v0 | SPEC-01 §17 | SGT-17.1–17.3 | T-104 | done (m1-graph-core) |

## M2 — semantics engine

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-201 | FSM registry, ranks, backward prohibition | SPEC-01 §8 | SGT-8.1–8.5 | T-103 | done (m2-semantics-engine) |
| T-202 | Transition/action dispatch: requirements, actors, effects | SPEC-01 §9 | SGT-9.1–9.2, 9.5–9.7 | T-201 | done (m2-semantics-engine) |
| T-203 | Dependency algebra: 8 kind handlers | SPEC-01 §10; base report §3 | SGT-10.1–10.3 + algebra property tests | T-201 | done (m2-semantics-engine) |
| T-204 | Worklist propagation + read-set dirty tracking | ARCH §5.1, §8 | confluence property tests (permutation convergence) | T-202, T-203 | done (m2-semantics-engine) |
| T-205 | Timer wheel: lag, deadline, on_deadline | SPEC-01 §9 | SGT-9.3–9.4 | T-204 | done (m2-semantics-engine) |
| T-206 | Stall detector + blockers computation | SPEC-02 §8 | MCT-4.2 (core level) | T-204 | done (m2-semantics-engine) |
| T-207 | Validator suite R1–R13 complete | SPEC-01 §16; SPEC-02 §7 | SGT-13.x–15.x | T-101, T-102, T-104 (tests: T-202) | done (m2-semantics-engine) |
| T-208 | Determinism oracle + fuzz seeded | SPEC-03 §1 D1–D4 | SFT-1.1–1.3 | T-111 | done (m2-semantics-engine) |
| T-209 | Active meta-schema e2e | SPEC-01 §17 | SGT-17.4 | T-103, T-104, T-112, T-202 | done (m2-semantics-engine) |

Deps cells for T-207 and T-209 were malformed in the original ledger (self-referential);
corrected 2026-11-28 from the crate manifests and test imports — Supervisor verifies.

## M3 — kernel assembly + full CLI + wire

> **M3 closed 2026-12-01 — tag `m3-kernel-cli-wire`.** Exit criteria (ARCHITECTURE §13)
> against the evidence: the full CLI drives every command class on a real database
> with restart/replay identity (T-316); every kernel-level SGT ID is tested through the
> assembled kernel (T-313, T-315, T-317, T-318, T-321, T-324, T-325; the coverage audit
> below); pipelined sessions and subtree-locked parallel writes (T-310 on the durable
> kernel, T-319, T-320); the integration-level WPTs green over live connections for
> everything the data plane carries without TLS and Arrow (T-319, T-320). The WPTs that
> need TLS or Arrow — 1.1's TCP+mTLS leg, 3.3–3.4, 4.1 over mTLS, 5.5, 6.1, 7.1, 8.x —
> are ARCHITECTURE §13's M4 row (TLS-at-origin, Arrow payloads): the TLS-gated ones
> closed in T-402 (2026-12-02), the Arrow-gated ones close in T-406. The tasks sit in review for the Supervisor's sign-off (deferred to the V1 gate
> at the owner's instruction, 2026-12-01).

> **Re-cut 2026-11-28** (MANIFEST §10 "Sequence re-cut"): the core is assembled and proven
> through the full CLI before the listeners; T-311/T-312 (Kotlin SDK, MCP gateway) moved to
> M4. T-301–T-310 were accepted at codec/unit level against fakes (BACKLOG ED-12); the
> kernel-level and socket-level forms are completed by T-313–T-320, T-322. Execution
> order = ID order — with three stated exceptions: T-321 runs between T-318 and T-319
> (owner, 2026-11-29), because T-319 encodes its wire form; T-322 runs BEFORE T-316
> (owner, 2026-11-29), so the CLI addresses databases by key from day one; T-323 runs
> between T-317 and T-318 (owner, 2026-11-30), so the grant model is decided before
> its enforcement is built.

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-301 | Framing, type registry, TLV | SPEC-02 §2 | WPT-2.1–2.3 | T-111 | done (codec level; live forms → T-319/T-320) |
| T-302 | Handshake, capabilities, PROXY v2 | SPEC-02 §3 | WPT-3.1–3.4 | T-301 | done (unit level; live forms → T-319/T-320; byte order: SQ-05) |
| T-303 | Auth: policy table, SCRAM, cert, UDS | SPEC-02 §4 | WPT-4.1–4.5 | T-302 | done (in-process; live forms → T-319/T-320, the TLS forms → T-402) |
| T-304 | Sessions, pipelining, TXN frames | SPEC-02 §5 | WPT-5.1–5.2 | T-302 | done (codec level; kernel form → T-313, wire form → T-320) |
| T-305 | Resume, keepalive, cancellation | SPEC-02 §5 | WPT-5.3–5.6 | T-304 | done (5.3/5.4 codec level; 5.5/5.6 untested → T-319/T-320) |
| T-306 | Credit flow control | SPEC-02 §6 | WPT-6.1–6.2 | T-304 | done (codec level; live forms → T-320) |
| T-307 | Write commands + hint law | SPEC-02 §7 | WPT-7.1–7.5 | T-304, M2 | done (core forms vs fake engine; kernel forms → T-313, T-318, T-320) |
| T-308 | Reads, cursors, time travel | SPEC-02 §8 | WPT-8.1–8.5 | T-307 | done (codec level vs fake; kernel forms → T-314, wire forms → T-320) |
| T-309 | Watches | SPEC-02 §9 | WPT-9.1–9.3 | T-305, T-308 | done (codec level vs fake; live forms → T-313, T-320) |
| T-310 | Concurrent subtree-locked writers + sequencer | ARCH §8 | confluence under parallel load; WPT-5.1 parallel variant | T-307 | done (in-memory fact path replaced by the durable kernel in T-313; its 5 tests ported) |
| T-313 | **Kernel assembly**: library-mode database — create/open/recover/checkpoint/close; write path validate → U-lock → sequencer → durable journal → apply → propagation → quiesce → watches; full fact set (structure incl. edges, attributes incl. row append, actions, schema txns, grants); multi-command txns | ARCH §5.1, §5.3, §8; SPEC-02 §5; SPEC-03 §1 (D2), §3, §6; SPEC-01 §9, §16 | WPT-5.2, WPT-7.1, WPT-7.3, WPT-7.4 (kernel forms); SGT-1.1, SGT-3.3, SGT-9.2, SGT-9.5 (kernel / journal forms); SFT-1.1 (kernel form: live = replay, 3 fresh copies); SFT-3.1; SFT-6.4 | T-104–T-110, T-202–T-208, T-310 | review (Supervisor, deferred to V1 gate) — tests: `lattice-tx` kernel_write_path, kernel_recovery, records_golden, parallel_confluence |
| T-314 | **Kernel read path**: snapshot (epoch-consistent, at_epoch), node read, cursors over arrays/parts, blockers, history | ARCH §5.2; SPEC-02 §8; SPEC-01 §6 | WPT-8.1–8.4 (kernel forms); SGT-6.2; SFT-4.3 (kernel form) | T-313, T-206 | review (Supervisor, deferred to V1 gate) — tests: `lattice-tx` kernel_read_path |
| T-315 | **Secondary indices + key-aligned cursor**: IndexDef views (by_state, attr_presence, set_presence) — rebuildable from the journal; index-backed cursor selectors replace T-314's scans; the `shared_key` key-aligned cursor (vectors sharing a node key fetched as records — `docs/MODEL.md` §5; parameters SQ-13) | SPEC-01 §6, §12; ARCH §5.2; SPEC-02 §8, §12.12 | SGT-12.1, SGT-12.2, SGT-6.1 (aligned form) | T-314, SQ-13 (decided: SPEC-02 §12.12) | review (Supervisor, deferred to V1 gate) — tests: `lattice-tx` kernel_indices, shared_key_cursor, cursor_readers, guard_arming |
| T-322 | **Host database registry** (runs before T-316): a Host directory — `<host>/<key>/` per database + `databases.toml`; `database_id` assignment, never reissued; registry replaced by write → fsync → atomic rename under a Host lock; ONE writer per database (the kernel holds `<db_dir>/LOCK`); the CLI's database addressing (`--host <dir> --db <key>`) and `database create|list|drop|status` | P6; ARCH §4 (Host directory and registry); SPEC-03 §1–§2, §8; SPEC-01 §2 (key grammar) | registry: ids never reissued across create → drop → create; a crash between create and register leaves no registered ghost (reversed bytes of the registry never parse); concurrent Hosts under the lock lose no update; lock: a second open of one database is refused while the first keeps writing, a crashed writer's lock is gone; CLI-driven e2e on the real binary: two databases by key with distinct ids, writes land in the right one, drop, id not reissued | T-313 | review (Supervisor, deferred to V1 gate) — tests: `lattice-tx` single_writer (4), `latticedb` host_registry (9), `latticedb-cli` database_cli (4) + grammar_golden (9) |
| T-316 | **Full CLI** (`latticedb-cli`, library mode): admin ops + the SPEC-02 §7–§10 command registry + schema plan/apply + bundles; script mode; text + JSON Lines output (SPEC-02 §12.16). Carries the config completion it is the first consumer of: `observability.log_dest|log_format|log_rotation` (ED-31), the cursor window (DEC §12.13), the kernel limits as config + the journal-bytes checkpoint trigger (SPEC-03 §9.13), and the codec default chain with zstd on (SPEC-03 §9.14 — owner: inside T-316) | ARCH §2, §13; SPEC-02 §7–§10, §12.15–16; SPEC-01 §16–§17; SPEC-03 §5, §7, §9.13–14 | CLI-driven end-to-end on the real binary: SGT-17.1–17.3; SGT-16.3; WPT-7.1, WPT-7.3, WPT-7.4; WPT-8.2; restart/replay identity. Plus: SFT-5.2, SFT-5.3 (the default chain, zstd on); WPT-10.3 at config level for the new parameters; the checkpoint trigger fires at the configured journal size and never changes replay output (determinism oracle) | T-313, T-314, T-315, T-322 | review (Supervisor, deferred to V1 gate) — tests: `latticedb-cli` acceptance (11: SGT-17.1–17.3, SGT-16.3, WPT-7.1/7.3/7.4, WPT-8.2, replay identity), database_cli (4), user_cli (6), grammar_golden (10), value_golden (10); `lattice-tx` checkpoint_trigger (5), codec_chain (5); `lattice-storage` part_zstd_frame (7); `lattice-wire` secrets_file (9); `latticedb` kernel_options (3), config_wpt10 (8) |
| T-317 | **Kernel semantics completion I — attributes & key axis**: enum/record lifecycle, sparse axis, monotone guard, predicate whitelist, tightening, replay across epochs; DEC-06 (`required`, `default`, `write_scope`, `payload_type`), DEC-07/08 (the three new ops), journal time (SPEC-03 §9.12) | SPEC-01 §1, §3–§7, §13, §16, §19 DEC-06–08; SPEC-03 §9.12 | SGT-4.1–4.3, 5.2, 5.4, 6.1, 6.3, 6.4, 7.1, 7.3, 13.1, 16.4, 16.5 | T-313, T-314 | review (Supervisor) — tests: `lattice-tx` kernel_semantics (31: every SGT id of the row incl. 5.2, SGT-9.3 kernel form, DEC-06 ×5, ED-17, ED-19, journal time ×8), records_golden (8: `ADVANCE_TIME` layout + the kind registry), guard_arming (6: a guard onto a τ with a lag — DEC-12, ED-39), `latticedb` journal_clock (3), `latticedb-cli` acceptance (13: `advance-time` through the binary). Journal time: `RecordKind::AdvanceTime = 14`, `Command::AdvanceTime`, recovery of `logical_us` + `written_us` (D2 digest carries both), Host clock `latticedb::clock`. Decided 2026-11-30: SQ-58 → SPEC-01 DEC-15, SQ-59 → DEC-14 (the SGT-13.1 row corrected), SQ-60 → DEC-11 (T-324), SQ-61 → DEC-13 (T-325), SQ-10 → SPEC-02 §12.17 |
| T-323 | **Access-control research** (after T-317, before T-318's authorization half; owner request 2026-11-30): the grant model over the containment tree — database, graph, subtree, node — simple but covering every case; an options paper with a recommendation and a proposed DEC for SPEC-01 §14 | SPEC-01 §11, §14; SPEC-02 §4 (the session's scope ceiling), §7 WPT-7.5; MANIFEST P9; ARCHITECTURE §9; BACKLOG SQ-57, SQ-21 | the paper `docs/ACCESS-CONTROL.md`: ≥ 2 options with trade-offs; one recommended model; a case table covering every §7 command and §8 read against every boundary (cross-grant edges, derived effects, spawn, cascade, revoke in flight, grants of grants, the attribute `write_scope`); prior art (PostgreSQL, Neo4j, MongoDB, Kafka, AWS IAM, Zanzibar); the owner's decisions recorded as DECs | T-315, T-317 | done (2026-12-01) — `docs/ACCESS-CONTROL.md`; the owner approved D1–D9 as recommended: SPEC-01 §19 DEC-16 (targets and inheritance), DEC-17 (administer database-wide; who grants), DEC-18 (no deny, no attribute grants, the boundary rules), SPEC-02 §12.18 (trusted vs grant-checked; FORBIDDEN + hint; the ancestor walk), SPEC-03 §9.12a (`AUTHZ`); the reading in `docs/MODEL.md` §6a |
| T-318 | **Kernel semantics completion II — authorization, aggregation, graph edges**: R11 scope checks + grants, children_state aggregation, cross-graph dependency edges | SPEC-01 §13–§15; SPEC-02 §7 | SGT-13.4, 14.1–14.3, 15.1, 15.2; WPT-7.5 | T-317; the authorization half also T-323 (the grant model's DEC) | in_progress — the half that waits on nothing landed 2026-11-30: `children_state` is re-read when a child moves, is created or is deleted (a guard blocked by an aggregation fires when the block clears — DEC-10; the parent's `Enabled` flips are announced, from a derived motion too), the enabled-action index is kept between units and warmed at open, composition never crosses a graph (SGT-15.2; before, a child was accepted and journaled in one graph while held in another). Tests: `lattice-tx` kernel_aggregation (6: SGT-13.4, SGT-15.1, 15.2, 15.3 and the re-evaluation cases); six mutations killed. The authorization half (R11 + grants, SGT-14.1–14.3, WPT-7.5) waits on `docs/ACCESS-CONTROL.md` §9 — decisions D1–D9 || review (Supervisor) — 2026-12-01. The half that waits on nothing: `children_state` re-read on a child's motion / creation / deletion, the enabled-action index kept between units, composition never crossing a graph — tests `lattice-tx` kernel_aggregation (6). The authorization half, on the owner's approval of `docs/ACCESS-CONTROL.md` D1–D9 (SPEC-01 DEC-16/17/18, SPEC-02 §12.18, SPEC-03 §9.12a): `lattice_tx::authz` — a grant covers its target and everything below it (the ancestor walk), trusted vs grant-checked subjects (`Subject::trusted` / `Subject::scoped`), every write command checked before it is planned (edges at both ends, `write_scope` as a second scope, `administer` database-wide only, journal time the Host's), reads refused by name or filtered (`Kernel::read_as`, `watch_events_since_as`), every decision journaled as `AUTHZ` (kind 15: an allow closes the unit, a deny is a unit of one, a trusted subject writes none, the digest ignores it) — tests `lattice-tx` kernel_authz (12: SGT-14.1–14.3, WPT-7.5 and the case table), records_golden (9); `GrantTarget::Database` in the op log and the CLI (`--target database`). Fifteen mutations killed |
| T-325 | **GUARD edge params (DEC-13)**, in two stages. (1) `predicate` on the edge: `LINK` takes `{sigma, tau, predicate?}`; R1 validates the rule; the guard's condition is "σ on the source AND the rule on the source", evaluated at DEC-10's points; ED-40 — every GUARD edge on a pair is evaluated, never only the first. (2) `lag_ms` on the edge, counted from arming (the source entering σ, or the edge asserted while the condition holds); armed and blocked while it runs; disarms and forgets if the condition stops holding; its elapsing is an evaluation point (`Dirty::Lag`); the arming moment is made durable together with the timers (ED-15). Record layout 3 gains optional fields (a `BREAKING` line); `BLOCKERS` names both waits; the CLI `--guard` grammar; the wire `LINK` params are re-pointed with T-319 (ED-18) | SPEC-01 §10, §13, §19 DEC-10/12/13; SPEC-03 §6 (layout 3); BACKLOG SQ-61, ED-15, ED-40 | SGT-10.3 extended (an unresolved predicate); the two SQ-61 examples as kernel tests — the over-limit report is not auto-paid; the kickoff lands three days after the signing in BOTH orders; a source leaving σ inside the lag disarms; two parallel guards both fire; replay identity across a checkpoint and a restart | T-317; ran before T-318 (DEC-13 was decided; nothing in it waits on T-318) | review (Supervisor) — tests: `lattice-tx` guard_params (9: the two SQ-61 examples — the over-limit report is not auto-paid, the kickoff lands three days after the signing in both orders; the predicate re-read on a cell write; disarm-and-forget; both gates; the arming moment replayed and, after a checkpoint, counted from the open; ED-40; the marker dies with its edge and its source; an unresolved predicate refused), records_golden (8: the flags byte, the lag and the predicate layouts, the T-313 layout still decodes), guard_arming (6 unchanged); `lattice-engine` timer_sgt9 (7: the marker is its own timer); `latticedb-cli` acceptance (14: the grammar through the binary). 15 mutations killed |
| T-324 | **Effects on engine-fired transitions** (DEC-11, SPEC-01 §19): a timer-fired or guard-fired transition executes its `spawn` / `select_branch` / `cancel_siblings` like an invoked one. Timer path: the spawn is journaled as engine-authored `ADD_VERTEX` records after the timer's `ACTION` (the T-317 planner already journals what the engine reports) and meets R2 containment (ED-17). Guard path: the effects are derived state — the propagation fixpoint applies them, node ids are assigned deterministically, and replay reproduces them without a journal record; the design of id assignment for derived spawns is written down first (`docs/MODEL.md` §6) and passes the determinism oracle | SPEC-01 §9, §19 DEC-11; SPEC-03 §1 D1–D4; MANIFEST P7, P9 | SGT-9.2, 9.5–9.7 at kernel level for each firing kind; replay identity with a spawned child from a guard firing and from a deadline firing; the determinism oracle | T-317; after T-318 (both touch the derived path) | T-317; ran before T-318 (DEC-11 was decided and nothing in it waits on T-318) | review (Supervisor) — tests: `lattice-tx` kernel_semantics (34: `dec_11_a_deadline_fires_the_transition_s_spawn_as_engine_authored_vertices` — the unit `[ADVANCE_TIME, ACTION, ADD_VERTEX]`, an unhostable spawn refuses the time unit; `dec_11_a_guard_fired_transition_spawns_as_derived_state` — no record for the child, replay and a second run digest the same; `dec_11_a_guard_fired_transition_cancels_siblings_as_derived_state` — XOR branches, the cancellation replayed; `select_branch_needs_an_invoker`). The design of derived ids is in `docs/MODEL.md` §6. Ten mutations killed |
| T-321 | **Cursor kernels**: `latest_per_node`, `top_k`, `aggregate` over the cursor batches the kernel already produces; `cells_head` maps onto `latest_per_node` | MANIFEST P14; ARCH §5.2; D-10.4; SPEC-02 §8, §12.14; SPEC-04 §4 | MCT-4.3 (kernel form); parity: `latest_per_node` = the last cell of a column cursor per node, `top_k`/`aggregate` = a fold over the drained cursor, on parts ⊕ staging and across a checkpoint | T-315; ran after T-318's first half (it waits on nothing) | review (Supervisor) — tests: `lattice-tx` cursor_kernels (7: each kernel against a fold over the drained cursor — pages of 1, 2, 100; a `k` filter before the kernel; the tail and the parts, and a staged cell over a part's; a refused overflow; MCT-4.3 in kernel form — 100 000 cells yield 16 rows plus the count and the latest key); `latticedb-cli` acceptance (15: `--kernel` through the binary). Found and fixed: ED-43, a quadratic merge in the column reader. Twelve mutations killed |
| T-319 | **Listeners**: UDS + TCP data plane, session manager, Host `serve`; the Host clock loop (`latticedb::clock::JournalClock`, SPEC-03 §9.12); the release command and the tag check of `docs/VERSIONING.md` §9 — the first release with binaries | ARCH §2, §8; SPEC-02 §1–§6; SPEC-03 §9.12; `docs/VERSIONING.md` §4, §6, §9 | WPT-1.1; WPT-2.1, 2.2; WPT-3.2–3.4; WPT-4.1–4.2; WPT-5.3–5.6; WPT-10.1, 10.2; a deadline fires under the served Host clock; the release command refuses a wrong number and a silent golden change | T-301–T-306, T-313, T-314, T-322, SPEC-02 §12.19–12.21 (SQ-04, SQ-05, SQ-30 — decided 2026-12-01) | in progress — **the listener's first slice landed 2026-12-01**: `latticedb::serve` over UDS (+TCP) — HELLO/PARAMS/AUTH/READY, `uds_peer` (`SO_PEERCRED`) and `scram_sha_256` over AUTH frames (`trust` refused on the wire), the session cap, keepalive reclaim, CANCEL's secret, TXN_BEGIN/COMMIT/ROLLBACK, the §7 writes the provisional codec covers, WATCH_SUB/UNSUB with per-subscriber credit-bounded queues (§12.21: `min_epoch` redelivery, kinds filter, `RESUME_EXPIRED` when fallen behind), replies held for credit until WINDOW_UPDATE, a clean shutdown. RESUME across connections (SPEC-02 §12.23: the token between PARAMS and AUTH, evaluated after AUTH; same session id, fresh secret and single-use token, watches rewound to what was sent, an open txn kept, the cap slot kept until the TTL; WPT-5.3, WPT-5.4). The registries reconciled and pinned (SPEC-02 §12.22–§12.23, SQ-32/SQ-64): one watch tag set, one error registry, one inline value codec, `NO_OPEN_TXN 0x031A`, pools reserved at `0x0100+`. §12.21 read exactly: a full window stalls, `Kernel::watch_cache_floor` decides when the subscriber is told. Tests: `latticedb` serve (real sockets, state asserted through the returned kernel), `lattice-wire` registry_golden 5. **The remainder (2026-12-01, in progress):** several databases per Host (`serve_many`, HELLO's key picks one), the kernel's wakeup of an idle connection, the Host clock's call through the kernel thread, `network.listen_uds` / `listen_tcp` / `session_target` in the config and profiles (SPEC-02 §12.26), ED-50 fixed; serve 32, 45 mutations killed. **`latticedb serve` landed (2026-12-01):** the Host process over its registry — every database present on its own kernel thread, the policy table, the secrets file and the identity map from the config's paths, one clock loop per database (SPEC-03 §9.12), SIGINT/SIGTERM; a deadline fires under the served clock and reaches a watch; WPT-5.6 (a silent TCP client reclaimed, its txn rolled back). Tests: `latticedb` host_serve 5, serve 33; 53 mutations killed in all. Status: **review (Supervisor)** for everything the data plane carries without TLS — the TLS- and Arrow-gated IDs of this row (WPT-1.1's TCP+mTLS leg, WPT-3.3–3.4, WPT-4.1 over mTLS, WPT-5.5 under load) close in T-402 and T-406, whose acceptance lists carry the same IDs. Tag `t319-listeners`. Fixed on the way: the SCRAM policy match ignored the TLS state; `state_key_of` of a never-applied node panicked; `read_codes`/`watch_codes` collided with the §7 registry. **Remaining**: the Host `serve` command and clock loop (with the event wakeup, §12.24); WPT-1.1's TCP+mTLS leg, WPT-3.3–3.4, WPT-5.5 (T-402); ED-44–ED-46. The release check landed early (2026-11-30, it waits on nothing): `latticedb release [--cut [--push]] [--verify-tag v…]`, CI job `release-tag`; tests `latticedb` release_check (11, over a temporary git repository; nine mutations killed). The listeners' contract is decided (§12.19–12.21); SQ-32 (where the write/read registries live) is still the owner's |
| T-320 | **WPT socket-level integration pass** over live connections | SPEC-02 §2–§10 (integration-level tables) | WPT-2.3, 5.1–5.2, 6.1–6.2, 7.1–7.5, 8.1–8.4, 9.1, 9.3, 10.3, 10.6; closes ED-02, ED-12, ED-13 | T-319, T-307–T-309 | review (Supervisor) — 2026-12-01: every ID the data plane reaches without TLS and Arrow runs over live sockets (`latticedb` wpt_sockets 11, the harness shared through `tests/support/harness.rs`): 2.3, 5.1 (1000 pipelined writes = serial replay, bytes identical), 5.2 (pipelined; SPEC-02 §12.30), 5.3/5.4/5.6 (in T-319's serve), 6.2 (isolation and resume; the §6 notice is ED-51), 7.2–7.5, 9.1, 9.3, 10.3, 10.6 (`ServeHandle::reload`). Found and fixed: a watch could lose an event at a page boundary. ED-02, ED-13 closed; ED-12 closed for these IDs; ED-45 measured (0.26 s for 1000 units × 5 subscribers), open for T-508. The TLS- and Arrow-gated IDs — 1.1 (TCP+mTLS), 3.3–3.4, 4.1 over mTLS, 5.5, 6.1, 7.1, 8.1–8.4 — close in T-402 and T-406, whose acceptance lists carry them |

## M4 — the client/server product (re-cut 2026-12-08) + TLS + pooler + admin plane

> **Sequence (owner, 2026-12-01):** the Rust track first, without breaks — T-402 → T-406 →
> T-405 → T-401 → T-407, after M3 closes (T-319 remainder, T-320). The Kotlin track
> (T-311 → T-312 → T-408 → T-403 → T-404, in the owner's `sdk-kotlin` / `gateway-*` repos)
> and the Supervisor sign-off come after all of it. T-406's Rust side does not wait for
> the SDK; its JVM acceptance test does. The admin plane (T-401) is planned and drafted
> by the architect pair (delegated 2026-12-01; AGENTS rule 14). M5 is an independent
> stage: its scale targets are refined by T-508 right before it.

> **Re-cut (owner, 2026-12-08; MANIFEST §10):** "full CLI" is a full command-line client
> tool, not an embedded one. The V1 database and its CLI tools are completed before any
> SDK: a server that starts from the shipped files, a tool that connects over the socket
> or the network (a connection string), and a default manifest generator (SQ-77). Then the
> second audit; only after it passes, the first SDK — Java/Kotlin — then Rust, Python,
> Node.js, C++ and others. The Kotlin rows below and the "protocol clients" wording are
> re-cut at the planning session after the first audit's report. **Until then nothing is
> implemented:** the owner is waiting for that report, and `~/dev/isolated/` is not to be
> touched.

> **Remaining in M4's Rust track (2026-12-03):** T-401 (review — the admin gRPC plane,
> DEC-41 with it; awaiting Supervisor sign-off) → T-407 (audit export seed) → M4 close
> (T-405b is done).
> **2026-12-07:** the machine lost power on 2026-12-04 (twice more on the 5th); nothing
> of the repository was lost — the last session had ended on the 3rd at 20:59, HEAD was
> pushed and tagged, 706 tests green on the recovered tree. T-407 is done the same day (review). What remains in the Rust
> track is the M4 close.
> **Decided by the owner 2026-12-02:** SQ-68 (STARTTLS after PARAMS — the sketch corrected),
> SQ-69 (the read plane's seven readings, all confirmed), SQ-75 (a rule may admit several
> methods — DEC-40, T-405b).

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-401 | Admin gRPC: health, metrics, SchemaAdmin, storage ops | SPEC-02 §11 | WPT-11.1–11.2, WPT-1.2 | T-308, T-319, T-402 | review (2026-12-03; awaiting Supervisor sign-off) — rule-10 re-read done; the plan is the architect pair's (SQ-35, delegated), drafted in **DEC-41** with the implementation: tonic on the admin listener with mTLS (the owner's choice); `protoc` vendored in the build (SQ-76 — none on the dev machine); the proto's shapes and the metric list as §11 names them; every RPC behind `administer` resolved from the verified client certificate (WPT-11.2); a metrics registry in the kernel (op counters by command kind, committed and refused; LSN and its rate; worklist depth; lock contention; part counts; staging and arena sizes); reads and dry runs only — no data-plane write is exposed. **(1/3) done 2026-12-03:** the kernel's metrics registry (`Kernel::metrics()`, `lattice_tx::MetricsSnapshot`); 5 tests, WPT-11.1's kernel half green. **(2/3) done 2026-12-03:** the admin listener over mTLS (`network.listen_admin`, `resources.admin_threads`; DEC-41), gRPC `Health` + `Metrics.Scrape`, `GET /metrics`, WPT-1.2 (`WRONG_PLANE 0x031B`), the policy's admin rule, the tokio dependency fence; 12 tests, WPT-11.1's Host half green. **(3/3) done 2026-12-03:** `SchemaAdmin` (`PlanSchemaTxn` = the wire's dry run, R11 with the catalog's grant; `ReloadPolicyTable`; `ListSubjects`) and `Storage.TriggerCompaction`, the control actions bound to `administer`, every call logged; 12 admin tests in all — WPT-11.1, WPT-11.2, WPT-1.2 green; 238 mutations killed; 706 tests x3 |
| T-402 | TLS-at-origin + PROXY v2 live | SPEC-02 §3, §4, §10, §12.20, §12.25, §12.31 | WPT-3.3–3.4 in real TLS setup; WPT-1.1 (TCP+mTLS leg), WPT-4.1, WPT-4.3 live | T-302, T-319 | review (Supervisor) — 2026-12-02: rustls (`ring`) on the listener's blocking sockets, `STARTTLS` after PARAMS granted by capability `STARTTLS(7)`, client certificates verified and optional, `client_cert` by CN then SAN URI, `scram_sha_256_plus` channel binding enforced, PROXY v2 live (`network.proxy_protocol`; the footgun guard peeks and closes). Host keys `auth.tls_cert_file`/`tls_key_file`/`tls_ca_file` (restart-required; a `verify_ca`/`verify_full` rule without the CA keeps the Host from starting). Found and fixed: three TLS stream faults (MODEL §11), the exact `tls_state` match, a PROXY header read as its signature. Tests: `latticedb` tls 13, lib tls 6, config_wpt10 11, `lattice-wire` auth_wpt4 12; 85 mutations killed in all; 589 workspace tests × 3 under contention. DEC-31 (delegated) records four readings; SQ-68 asks the owner to confirm STARTTLS's place |
| T-405 | Pooler sidecar: churn absorption (v1 scope, SPEC-02 §12.28) | ARCH §2, §10; SPEC-02 §12.28, §12.23 | WPT-5 churn variant through pooler: a lost upstream is replaced and the session resumed by its token, the client unaware | T-305, T-319, T-402 | review (Supervisor) — 2026-12-02, the whole of it: **WPT-5.7** (every upstream connection lost at once; the client's connection stays, its request is answered on it, its watch is the Host's, READY carried no credential and PARAMS no STARTTLS), a client coming back by its own token (RESUME and CANCEL translated), a Host that stays away, a client that stops answering (not resumed; one keepalive in flight is), the methods a TLS-terminating pooler cannot carry (refused by name), a 20 000-cell fetch through the pooler, the configuration's refusals by key, and the binary's start, run and clean stop; DEC-39 and `docs/POOLER.md`; 8 + 3 tests, M198–M213 (M207 retired as equivalent). Before that, landed in steps: step 1: TLS streams both ways in `lattice_wire::tls` — the listener's `accept`, the pooler's `connect`, a client's mTLS material — in the crate ARCH §3 gives the pooler to depend on; 5 unit tests, M181; Rust (SQ-06); no cross-subject pooling, no credential in the pooler; identity translation by token is BL-04 (v1.x). SQ-72 DECIDED 2026-12-02 (owner): **(b), BL-04 in v1** — the pooler's fresh upstream connection is authenticated by a method of its own, `pooler_token`, with a Host-issued resumption credential bound to the pooler's TLS certificate (DEC-38); the churn variant is the acceptance test. SQ-75 presented to the owner 2026-12-02: may a rule admit several methods (T-405b if approved) |
| T-405b | **A policy rule may admit several methods** (SQ-75 — the owner's confirmation 2026-12-02): `method = ["scram_sha_256", "pooler_token"]`; first match unchanged within a method, a one-method rule as before; additive to §4's grammar; the pooler then keeps one address (`upstream.resume_local_address` stays, optional) | SPEC-02 §4, §12.39, §12.40 (DEC-40) | WPT-4.4 extended: two overlapping rules across methods, order deciding; the pooler on one address passes WPT-5.7 | T-405 | review (Supervisor) — 2026-12-02: `PolicyRule::methods` (a list; `admits`, `primary`), `PolicyRule::covers` (the five keys, one place), `resolve_scopes(…, attempted)` — first match within a method, the rest passed over; SCRAM asks for either variant at both steps and at the ceiling lookup; `lattice-pooler`: `resume_local_address` absent means the clients' address, applied where the connection is made. Tests: auth_wpt4 +3 (several methods, order within a method, passed over; the parser's refusals; both SCRAM variants in one rule), pooler +1 (one address, WPT-5.7, the Host's log naming both methods from that address); the existing suites unchanged in their expectations (321); 682 workspace tests green, three runs under 3× contention; 199 mutations killed in a copy of the tree, each by a test that ran (M214–M221 new; M16, M17, M188–M192 re-pointed to where the code moved). DEC-40. Recorded with it, the owner's confirmations of 2026-12-02: SQ-68 (the handshake sketch in §3 corrected, §12.31 (c)) and SQ-69 (§12.32 as written) |
| T-406 | Arrow payload completion — the live reads over the wire (`DATA_ARROW` for SNAPSHOT / NODE_READ / CURSOR_FETCH, BLOCKERS and HISTORY shapes, `SCHEMA_READ 0x39`), the read tags pinned by DEC | SPEC-02 §2, §8, §12.13, §12.18, §12.27, §12.32; D-10.6 | WPT-8.1–8.4 over live sockets from Rust; the zero-copy JVM read test (WPT-8.3 via SDK) follows with T-311 | T-308, T-319 | review (Supervisor) — 2026-12-02: the read plane over live sockets — `latticedb` reads 15 (WPT-8.1: 40 snapshots under 40×40 concurrent commits, each equal to the kernel's view at its own epoch marker; WPT-8.2 time travel; WPT-8.3: 20 000 cells in four 5 000-row windows, five frames each, one schema, no dup/loss; WPT-8.4 over the wire; WPT-6.1: two frames in flight, one a renewal; WPT-5.5: CANCEL from a control connection, `CANCELLED` ≤ 100 ms, the cursor continuing exactly where it stopped; the §6 notice; the kernels, filters, index kinds and `shared_key`; NODE_READ inline with every value kind; SCHEMA_READ's tables and grant filter; DEC-18's refusals and filters; the refusals) and 5 at the kernel (`lattice-tx` read_plane_kernel). Also carried: `ROW_APPEND`/`CELLS_APPEND` (WPT-7.1's column half) over the completed inline value codec (eleven type bytes, ED-18's enum shape), `NOTICE 0x0E`, `CANCEL`'s `target_request_id 0x0025` and the control connection. DEC-32 (delegated) pins every number and shape; SQ-69 asks the owner to confirm seven readings. Found and fixed on the way: ED-58 (`aux` read as u64), ED-59 (WATCH_SUB's ACK without request_id), ED-60 (a watch on an uncovered subtree was registered), ED-61 (cursors outlived their session), ED-62 (a fetch read ahead and a CANCEL dropped a page). Found and proposed: ED-57 + ED-63 (T-409), ED-46 re-scoped (T-410). 119 mutations killed in all; 623 workspace tests green, three runs under 3× contention |
| T-407 | Audit export seed | SPEC-02 §11, §12.28, §12.42 (DEC-42); SPEC-03 §6, §8 | segment export → reimport verify (SFT-6.3) | T-401 | review (2026-12-07; awaiting Supervisor sign-off) — rule-10 re-read done. The task is DEC-28's two halves, and neither had a reading in `docs/MODEL.md`; **DEC-42** (delegated under AGENTS rule 14) records both with the implementation, and MODEL §8a the reading. **(a) The backup.** `Kernel::export`: one checkpoint, then the live file set — MANIFEST, snapshot and sidecar, every listed part, every journal segment — beside `EXPORT`, their lengths and CRC32Cs (`lattice-storage::backup`; the form pinned by a literal golden, §12.22's regime). A destination that holds anything is refused before the checkpoint. **The restore.** `Host::import_database` (`database import <key> --from <dir>`): the export verified whole, copied, opened once under SPEC-03 §8 and found to be what `EXPORT` says, registered only then, under the export's own id; the CLI replays it twice as `verify` does. Refused by name: a damaged export (the file, what differs), a key with another id, an id another key holds, a key whose directory is there — a restore never replaces a database. **(b) The audit export.** `latticedb::audit`: the `security` channel's events of a JSON log as canonical JSON Lines with a versioned header — record count and SHA-256 over the records; `audit export` / `audit verify`; the import verifies count, digest, the form of every line and the bounds; a secret-named field refuses the export and the import alike; a log line that is not a JSON object refuses the export by file and line. **SFT-6.3, its level integration:** its export's half is green here — `latticedb-cli` export_import_cli (3: the round trip on the real binary — the restored database answers the source's own replay-identity tag at the same last LSN, under the same id, and goes on; the sealed segments in the export, replaying to the same LSNs and transactions as the source's; every refusal by name) and `lattice-storage` backup_export (9: the golden, the live set alone, every damage by name, the file list as a list, the segments importable). Its retention half — the kernel retiring sealed segments at a checkpoint by `audit_retain` — needs ED-16's horizon and is T-503's (M5, where the owner placed it). Also: `latticedb` host_import 5 (the restore whole; the refusals, nothing left behind; the export the one writer's; the trigger's zero), audit_export 7 (the golden with a digest the test computes itself; the import's refusals; the law's vocabulary; the real subscriber's own lines exported), `latticedb-cli` audit_cli 3 (the binary's own audit lines through a JSON config). 86 mutations: 85 killed in a clean re-run (the first run killed 84; of the rest, one had not compiled — which is not a kill, ED-65 — and was re-pointed, one had survived — a CRC in upper case in a file line — and the test it lacked was written), 1 retired as equivalent (the explicit key sort, beside a serde_json that iterates sorted — the feature state is pinned by a test). The mutation runner was rebuilt after the power-off (STATE.md; ED-71) |
| T-409 | **The rest of the write plane**: the schema plane over the wire (`SCHEMA_PLAN`/`SCHEMA_TXN`'s op encoding — the `0x0120` pool, with a golden) and `LINK`'s GUARD parameters (σ, τ, lag, predicate — four tags beside `aux`) | SPEC-02 §7–§8, §12.23; SPEC-01 §16, §19 DEC-13 | WPT-8.5 live; a schema txn planned, applied and journaled over a socket; the two SQ-61 examples' edges made over the wire | T-406 | review (Supervisor) — 2026-12-02: the schema plane over live sockets — `lattice-wire` schema_ops 5 (every op kind and every predicate form round trips; refusals name the op, the field and what is wrong; the plan and the ACK cross; types and values as the read side writes them) and the registry golden's seventh test (the envelope `0x0120–0x0128`, 31 kinds in registry order, 69 fields `0x0200–0x0244`, `LINK`'s `0x0035–0x0038`); `latticedb` schema_plane 3 (WPT-8.5: a dry run refuses a destructive op by its R13 rule and live reference with the epoch unmoved, and the commit refuses with the same rule; SQ-61: the schema built by one wire txn, a predicate guard's BLOCKERS detail, a lag guard firing after the timer wheel's advance — both over a socket; administer `FORBIDDEN`, journaled; malformed ops named); `lattice-tx` read_plane_kernel 6 (`a_dry_run_says_what_the_commit_would`). DEC-33 (delegated) pins the encoding, the dry-run rule and the guard tags; the schema-file DSL stays the CLI's (the owner, 2026-12-02 — SQ-70). Found and fixed on the way: ED-57 (GUARD parameters never crossed), ED-63, ED-64 (a dry run missed the kernel's own refusals). Found on the full mutation run: ED-65 (three mutations were false kills — they failed to compile; repaired, and one repair showed a resume behavior no test covered). 132 mutations killed in all, each by a test that ran; 633 workspace tests green, three runs under 3× contention |
| T-410 | **The event references** SPEC-04 §6's shapes need over the wire: `state_changed {from, to, cause, actor}`, `attr_updated {attr}`, `node_added/removed {type, parent}`, `action_disabled {missing}` — references, never values (SPEC-04 DEC-06) | SPEC-02 §9; SPEC-04 §6 | MCT-6.1–6.3's wire half | T-320, T-406 | review (Supervisor) — 2026-12-02: the event references over the wire — `lattice-tx` event_references 8 (an action's motion and who made it; attribute and structure events; a guard's firing and a mirror's copy; a spawned node; a cancelled sibling; a deadline as the timer; a disabling's missing rules; replay emits the same references, event for event); `latticedb` event_references 5 (MCT-6.1's wire half — three `action_enabled`, an `action_disabled` naming both rules it misses, a firing with `state_changed` and `action_fired`; MCT-6.2's wire half — a subject granted one subtree hears nothing from outside it across 500 mutations, on a watch naming the subtree and on one asking for everything; structure and attribute references over a socket; a guard, a mirror and a deadline; an absent reference is absent, a malformed one refused) and the registry golden's eighth test; MCT-6.3's wire half is WPT-5.3's (`serve.rs`). DEC-35 pins the pool `0x0180–0x018C` under the owner's law DEC-34. Found and fixed on the way: ED-67 (a spawned node had no `node_added`). SQ-71 asks the owner about `deadline_fired`'s `transition`. ED-45 re-measured: the references cost the fan-out nothing (0.24–0.39 s for 1,000 units to 5 subscribers). 154 mutations killed in all, each by a test that ran; 647 workspace tests green, three runs under 3× contention. CI then failed WPT-5.6: ED-68 (the listener answered a client's PONG "unexpected frame") and ED-69 (Nagle left on every TCP connection — `TCP_NODELAY`, DEC-36) found and fixed; +2 serve tests, M172–M173; 649 × 3, 156 mutations. SQ-71 decided by the owner the same day — the armed transition is the timer's record's field (SPEC-03 §9.15: `ACTION {…, armed?}`, a tagged tail; no earlier byte sequence changes) and the wire's `0x018D armed` (DEC-37); records golden +1, M174–M179; 650 × 3, 162 mutations |

## M6 — sharding and replication (planned, not scheduled — `docs/SHARDING.md`)

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-601 | Replica sets per shard group: journal followers, failover, read replicas | `docs/SHARDING.md` §5.2; BL-01 | per-shard replay identity; failover loses no committed LSN | M5, SQ-49 | planned |
| T-602 | Segment chains: sibling segments for long vectors inside one shard | §5.2; SPEC-01 §6, §18.1 | chain reads return the sequence in order; split is journaled | SQ-13, SQ-44, SQ-45 | planned |
| T-603 | Shard groups: a Database across several journals; graph placement | §5.2; SQ-07 | cross-group reads; placement metadata | SQ-07, SQ-47, SQ-50, SQ-51 | planned |
| T-604 | Horizontal sharding across groups; append routing; whole-segment migration | §5.2 | no loss/dup across groups; migration with live traffic | T-602, T-603 | planned |
| T-605 | Vertical sharding: attribute groups on different groups | §5.2 | aligned cross-group reads | T-603, SQ-48 | planned |
| T-606 | Subtree cuts that sever dependencies: ingress facts, remote effects | §5.3 | per-shard determinism oracle; cross-shard action outcomes | SQ-46 | planned |

**Readiness seams for M1–M5** (no sharding features — `docs/SHARDING.md` §6): the
`shared_key` cursor takes several nodes sharing a KeyType (SQ-13); every new record kind
is attributable to nodes or is database-wide by design; an LSN is never stored as a
database-wide identity; SQ-07 is decided with shard groups in mind.

## M5 — hardening (Supervisor-gated)

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-508 | **Research: the scale and performance targets refined** (SQ-43, owner 2026-12-01) — measured against the finished M3/M4 implementation, then discussed with the owner; sets M5's gates | SQ-43 | the numbers as a DEC | M3, M4 | pending — M5's first task |
| T-501 | Compaction under load | SPEC-03 §7 | SFT-7.1–7.4 under sustained parallel write load | M3, T-508 | pending |
| T-502 | Fuzz expansion: full oracle | SPEC-03 §1 | SFT-1.1 across 1000 randomized logs | T-208 | review (Supervisor) — ran early (2026-11-30; it depends only on T-208): the kernel-level oracle `lattice-tx` kernel_oracle — 1000 seeded logs × 40 commands over the whole command surface, each run twice in fresh databases: identical transcripts (every reply and refusal), identical state digests live and after a reopen (D2), every file on disk byte-identical (D4; the snapshot and parts after a checkpoint — D3); the oracle asserts its own coverage (≈ 4 850 nodes, 820 actions, 1 240 deadline firings, 36 spawns, 550 txn commits, 880 ORDER_CONFLICT commits, 11 refusal codes per 1000 logs); two mutations killed (a random value in `written_us`; a reopen losing journal time). ~27 s; `LATTICEDB_ORACLE_LOGS` overrides the count |
| T-503 | Audit export complete | SPEC-02 §11 | archive/reimport cycle green | T-407 | pending |
| T-504 | Index-module seam validation | ARCH §13 M5 | seam contract tests (ANN/BM25 stubs) | T-308 | pending |
| T-505 | Supervisor regression gate: full acceptance run | all specs | every SGT/WPT/SFT/MCT ID green, signed by Supervisor | all | pending |
| T-506 | Kernel completion: corruption detection and self-healing | SPEC-03 §8 | SFT-8.1–8.3 | T-313, T-314 | review (Supervisor) — ran early (2026-11-30; depends only on T-313, T-314). SPEC-03 §8 as written: SFT-8.1 a damaged part is rebuilt from the journal at open (a fresh generation at once, `storage.part_rebuilt` per part, every read correct); SFT-8.2 a corrupt frame with intact frames behind it refuses to start — in the active segment too (found: before, any bad frame there was silently dropped as a crash tail) — while a crash tail is still dropped; `Kernel::open_rebuild_from_snapshot` + `latticedb-cli database rebuild-from-snapshot --yes` recover the last good snapshot, quarantine the journal from the rotation on (nothing deleted) and report the lost LSN range; SFT-8.3 a damaged MANIFEST falls back to `MANIFEST.tmp.*` then `MANIFEST.prev` (kept at every swap), each trusted only when its files exist. Refused, not guessed: a damaged prefix (SQ-63). Tests: `lattice-tx` corruption_sft8 (6), `latticedb-cli` database_cli (5); eight mutations killed |
| T-507 | **The machine-facts sidecar (SPEC-03 §9.12b)**: a checkpoint writes `machine.v<N>` beside the snapshot — journal time, every GUARD edge's arming moment, the timer wheel's entries — swapped with the snapshot and the MANIFEST; open uses it when present and falls back to the full-journal scan; the operator's rebuild from the snapshot then tolerates a damaged journal prefix (quarantined, reported) — closing SQ-63 and ED-15's "no durable home"; ED-16's horizon stays for M5 | SPEC-03 §8, §9.12b; BACKLOG SQ-63, ED-15, ED-16 | SFT-8.2 extended: a damaged sealed segment before the snapshot no longer refuses the rebuild; SFT-1.1: the sidecar changes no digest (it is derived); a checkpoint's sidecar round-trips; a missing sidecar falls back to the scan | T-506 | review (Supervisor) — 2026-12-01. `machine.v<N>` beside every snapshot (`lattice-storage::machine`: LDBM magic, version, body, CRC32C; written before the MANIFEST names the snapshot, old ones collected with their snapshots); open uses it when present and reads the journal only from the checkpoint's rotation on (`journal::recover_from`, `JournalWriter::open_from`), else the full scan as before; restores journal time, the cells' place on it, every GUARD edge's params and arming moment, and the timer wheel — timers now survive a restart. Tests: `lattice-tx` machine_sidecar (5: reproducible bytes and reopen identity; a deadline survives a restart with and without a checkpoint; a missing sidecar falls back; a damaged sidecar refuses; gc), corruption_sft8 (6: a damaged prefix is unread with a sidecar, refused without one), guard_params (9: the arming moment survives a checkpoint); seven mutations killed |
| T-509 | **Test evidence reports** (owner request 2026-12-08): every test runs and keeps its log; every launch of a product binary is a pair — the test's record and the application's own log — matched on its time window, its event sequence and its ids; numbered, named sets under `~/dev/isolated/latticedb-reports/`, each with its known gaps | AGENTS rules 2, 3, 15; ARCHITECTURE §12.1; SPEC-02 §12.16; `docs/TEST-EVIDENCE.md` | every test target runs — each test alone in its own process, and the whole suite as CI runs it; 0 unpaired pairs or each explained; a secrets scan of every saved log; a README with gaps per set | T-316, T-319, T-407 | review (2026-12-08) — `latticedb_tests::evidence` records one launch as one pair (a `test.jsonl` line, `app/<step>.stderr.log`, the answers) and is a passthrough unless `LATTICEDB_EVIDENCE_DIR` is set; the nine test files that spawn `latticedb-cli`, `latticedb` or `lattice-pooler` go through them. `tools/test-evidence/run.py` + `gaps.toml` run every test alone, keep the gates' logs, check each pair on three attributes, scan for secret shapes and write numbered, named sets with their gaps. **Compliance findings — the tests did not meet the goal before:** no test that launched the product kept its log or recorded one correlation attribute (every spawn helper threw stderr away or filtered it; one sent it to `/dev/null`) — fixed. **Recorded, not fixed (T-510):** the in-process kernel and listener tests emit their log events to no subscriber, so they have no application log to pair. Report `001-2026-12-08-full-suite-3d8daf6`: 737 tests, all passed (alone and as CI runs them), 108 sets, 321 pairs, 0 unpaired, 90 id checks with 0 mismatches, no secret shape in any log. Tests: `latticedb-tests` lib 4 (the recorder launches the test binary as a product, four ways). 14 mutations killed. **The command** `latticedb-evidence` (`~/.local/bin`, which runs `tools/test-evidence/cli.py`): `summary`, `run`, `list`, `show`, `pair`, `gaps`, `check` — so an audit session reads a report from a shell. **The external audit kit** (the owner's second reading: the database tool and a working database for a black-box audit): `tools/test-evidence/audit-kit.py` builds `~/dev/isolated/latticedb-reports/<NNN>-<date>-external-audit-kit/` — the tool as a release binary, the same tool as a Docker image (the database on a volume), the guide with its examples and their real output on the build, and the 23 tests that drove the tool as a client does (252 launches, each with its command line beside the tool's own output); its documents carry the client's vocabulary only. Checked from the kit alone: 564 files match the checksums, the image builds, the guide's commands run, data persists across containers. What it cannot audit is T-512's |
| T-510 | **In-process test logs** — the application's own log for every test that runs the database inside the test process, paired with that test the way the real-binary tests are. It is the report's largest gap: 77 integration sets have no application log. *Design.* One subscriber per test process is the law (`tracing::subscriber::set_global_default`, once). Today three test binaries install a private global capture and ignore a failed install — `lattice-tx` `tests/common` (`install_capture_subscriber`, read by kernel_indices and kernel_recovery), `latticedb` `tests/tls.rs` and `tests/admin.rs` — so a blanket evidence subscriber would leave those tests reading nothing. T-510 replaces the three with ONE subscriber in `latticedb_tests::evidence`: the registry, a file layer (JSON Lines in the Host's own line shape, ARCHITECTURE §12.1, plus the thread name — libtest names a test's thread after the test, and that is the correlation attribute), and a reloadable capture layer the three sites read through. The runner then slices the process log by thread into `evidence/<test>/process.jsonl` beside a synthesized record (the test's window) and pairs it like any launch: time window, event sequence (`kernel.opened` with its `database_id`…), ids. *Steps.* (1) the subscriber in `latticedb_tests::evidence` — `install_process_log`: idempotent; the file only when `LATTICEDB_EVIDENCE_DIR` is set, the capture slot always — with its own test. (2) Convert the three capture sites to it; kernel_indices, kernel_recovery, tls and admin keep their assertions unchanged. (3) Call it from the fixtures every in-process database test goes through: `lattice-tx` `tests/common` (`kernel`, `reopen`), `latticedb` `tests/support/harness.rs` (`database`, `start`), the pooler's and the Host's in-process fixtures. (4) The runner: slice by thread, synthesize the record, match, and report "in-process sets without an application log" as a number that must reach the two by design (`logging` and `audit_export` install `latticedb::logging::init` themselves). (5) A report run: the 77 sets gain pairs, 0 unpaired, no secret shape — the `security` channel's lines are among those captured, so the no-secrets law gets its widest test. (6) Mutations, ledgers, docs. *Risk:* an event emitted before the fixture installs the subscriber is lost — the install goes at the top of each fixture, and the report shows each test's first event | ARCHITECTURE §12.1; SPEC-02 §12.8 (kernel crates stay runtime-free; the subscriber is test-only); `docs/TEST-EVIDENCE.md` | every integration set that opens a database in-process records an application log per test and a pair; the four converted capture tests read the same lines as before; `logging` and `audit_export` still install their own; a report counts the in-process sets without a log at exactly the two by design; no secret shape in any captured line | T-509 | proposed with this plan (2026-12-08) — for the architect pair to schedule; about one session |
| T-511 | **Fuzz campaign — coverage-guided fuzzing of every decoder** (proposed 2026-12-08, on the owner's question). *What it is:* a fuzzer (libFuzzer through cargo-fuzz) mutates bytes, measures which code they reach, keeps the inputs that reach new code and runs for hours; a panic, an abort or a hang stops the run with the input that caused it, and that input becomes a regression test. The seeded oracles are not that: they build VALID logs from a seed and compare two runs, and never hand a decoder damaged or hostile bytes. `fuzz/README.md` records that a determinism target "adds little to a two-run comparison" — true — and that `fuzz_targets/` would be created at T-208; it was not. What nothing tests today is the law "refuse, never guess" on malformed input (SPEC-03 §8; AGENTS "Rust rules"). *Targets:* the journal frame reader (SPEC-03 §6), the part reader and its codecs (§4–§5), the snapshot (§3), the machine sidecar (§9.12b), the MANIFEST (§2); on the wire the frame, the TLV map, the inline value codec, the Arrow payload and the schema op-log (SPEC-02 §2, §6, §8). *Steps.* (1) Prerequisites: the nightly toolchain and `cargo-fuzz` — neither on the dev machine; the CI job installs them. (2) `cargo fuzz init` in `fuzz/`, one target per decoder; each must return `Ok` or a typed error for any bytes — never panic. (3) Seeds from the fixtures the existing tests already build. (4) A local pass of ten minutes per target and triage of the first findings — each a defect entry and a regression test in the owning crate. (5) A CI job (`fuzz-smoke`: minutes per target) on every pull request, a longer one nightly. (6) Re-read the three spec rows that say "fuzz" (SFT-1.1, SFT-5.1, SFT-7.1) and record in `fuzz/README.md` which of them a campaign satisfies and which stays with the oracles. (7) Ledgers. *Not in it:* fuzzing the kernel's determinism — the README's judgment stands unless the owner overrules it | SPEC-03 §1, §2–§6, §8, §9.12b; SPEC-02 §2, §6, §8; `fuzz/README.md`; AGENTS "Rust rules" | every decoder target runs its budget with no panic, abort or hang; every finding is a regression test; the CI job is green; the README says what runs and what does not | T-208, T-502 (the oracles it seeds from) | proposed with this plan (2026-12-08) — the owner's call: schedule in M5, or decline |
| T-512 | **Black-box readiness of the client/server surface** (proposed 2026-12-08, on the owner's plan for an external audit "as with PostgreSQL"). *What an auditor cannot do today — found by running the two release binaries with nothing else:* (1) `latticedb-cli` has no network option. It works on the database directory directly, so it cannot connect to a running `latticedb serve`; the only client of the wire protocol is the Rust test harness inside the repository, and the first real client is the Kotlin SDK (T-311, not started). (2) `latticedb serve --host <dir> --profile dev` refuses to start without `policies.toml` and the other auth files, and no shipped command creates them. (3) `latticedb-cli --help` cites internal document numbers to an end user ("SPEC-02 §12.16", "SPEC-01 §16–§17"). (4) No attribute can be declared with a record type from the CLI, though `record create` is accepted and `--help` lists a record as a value. *Steps.* (a) Decide the client: a wire mode for `latticedb-cli` (`--connect <socket|address>`, the wire crate the test harness already speaks, made a product surface) — or the Kotlin SDK first. (b) An out-of-the-box `serve`: a command, or a documented minimal set, that creates the policy table and the auth files (`user create` already writes the secrets file). (c) `--help` without internal references. (d) Record-typed attributes: declarable from the CLI, or `--help` saying plainly they are not available. (e) The kit rebuilt with a server image and a client that connects: the guide's "Run it in Docker" becomes launch-and-connect. | SPEC-02 §4, §11, §12.15–§12.16, §12.26; SPEC-01 §16 | an auditor with no source starts the server from the kit's image, connects the tool from another container, and runs the guide's sequence over the connection; `serve` starts from the kit's files alone; `--help` names no internal document | T-319, T-402; T-311 if the SDK is the client  *Why it happened (2026-12-08, on the owner's question):* (i) the client over the network was always the Kotlin SDK (T-311), sequenced after the Rust track on 2026-12-01 — the server half was built and proven by a client that lives only in the repository's tests (`tests/support/harness.rs`), and nothing flagged that this leaves no client a person can use until the SDK exists; (ii) no task ever had "a user starts the server and connects" as its acceptance — T-319's tests wrote `policies.toml` and the auth files by hand, so the server passed every test while being unstartable from the shipped tool, and no re-read (T-401, T-407) caught it; (iii) a connection string — how a client names an endpoint, a database, its credentials and TLS — was never specified: the wire carries each of them (HELLO's database key, AUTH, STARTTLS; `network.listen_uds` / `listen_tcp`), SQ-40 listed the SDK's calls and no connection object, and the contract nowhere defines one (the first occurrence of the words is this row). The plan listed the mechanisms; it never listed what a user can do with them. | DECIDED by the owner 2026-12-08 (MANIFEST §10, "Sequence re-cut (2026-12-08)") — the tool is the full CLI: a client that connects (a connection string), and a server that starts from the shipped files; all of it before any SDK. SPLIT (2026-12-08) into T-513…T-523 by the approved plan — see "The client/server plan" below |
| T-513 | **The connection string** (D1): a URL form and a `key=value` form, as PostgreSQL's; a password never on the tool's command line | SPEC-02 §1, §3–§4, §10, §12.43 (DEC-43) | every component and every refusal by name; a string round-trips to the same settings and back; the tool refuses a password typed on its command line and says where it goes instead. Tests: `lattice-client` `connect_string` (9), `latticedb-cli` `connect` (5, the real binary); **800 in the workspace; 74 mutants, 74 killed** (`tools/mutation/mutants_t513.py`; three retired as equivalent, two removed as redundant code). The client mode itself is T-516's: until then a well-formed string is answered with what it names. Amended 2026-12-09 by the owner's confirmation of DEC-43's four readings: a TCP host has no default `tls` | `lattice-client` (opened here: `connect`), `latticedb-cli` (`connect`) | | review (2026-12-09) |
| T-514 | **The client library — a new crate, `lattice-client`** (D2): the client half of the wire as a product. Connect over a Unix socket or TCP; the handshake; STARTTLS; authentication by password, certificate or peer credentials; credit and windows; keepalive; NOTICE; CANCEL; RESUME. Typed requests and typed replies; every error a value | ARCHITECTURE §3; SPEC-02 §2–§9, §12.19–§12.24 | WPT-1.1 in its full form — ONE client at three reach distances (library calls, Unix socket, TCP with TLS): the same command semantics and the same journal LSN sequence. The client drives the running server binary over live sockets with no test code between them | T-513 | review (2026-12-09) — steps 0–1; then the crate's core — transport, frames, SCRAM with the server's proof checked, the handshake, the session, typed requests, `open`; WPT-1.1 in its full form (`latticedb` `wpt11_client`, 7: the same journal at three distances; the refusals as values; RESUME by a token and a fresh session after `RESUME_EXPIRED`; `verify_full`, `verify_ca` and `require` each verifying what it says, a chain to another CA refused; `poll` answering the keepalive; channel binding; the grant renewed over two hundred replies; DEC-52 — the bound exchange offered under TLS with nothing said, the plain one when disabled, no channel without TLS, a bound-only rule's named refusal while a wrong password stays `AUTH_FAILED`, the host's AUTH frames naming the variant that ran); the harness's SCRAM client is the crate's, its `Conn` implements the crate's `Transport` and its HELLO → PARAMS runs through the crate's handshake; `lattice-client` lib tests 15 (SCRAM against the wire crate's server half, the handshake without and with the server's proof on a scripted transport, the frame bound, a session over a script: the refusal as the frame, the reply that waits, the wire, the floor by hand, the peer's end); **827 in the workspace; 15 mutants, 15 killed** (`tools/mutation/mutants_t514b.py`) **and 8 of 8 for DEC-52** (`tools/mutation/mutants_dec52.py`). **The harness speaks on the crate (2026-12-09, later):** its SCRAM exchange, READY, RESUME and STARTTLS run through the crate, and every harness session's requests, replies, credit and renewals are `lattice_client::Session`'s — the tests keep their assertions (126 on the harness, ten test binaries); what the crate read through the harness's connection is kept whole for a test to inspect; the harness's tags are the wire crate's numbers, aliased — none is a copy; `lattice-client` lib 15 (`reply_frame`, `reply_waiting`, `transport`, `set_credit`, `Scram::method`); **833 in the workspace, 3/3 runs**. **Typed reads, typed requests and the workload in full (2026-12-09, later):** `Request` carries every write class of §7 — a create with its first cells, a delete, a link with a guard's parameters, an unlink, a set, rows, cells, an action by its actor class, a grant and a revoke by their target, a schema txn, a transaction's three frames — and `ack_of` reads an ACK's fields; `Read::{Snapshot, Node}` ask the typed reads and decode their answers (`read.rs`; `arrow_of` takes a `DATA_ARROW` frame apart); the crate's unit tests read every encoder through the wire crate's own decoders, the ones the host runs (lib 22). WPT-1.1's workload now holds every command class — twenty-two journal units, pinned unit by unit — and reads a node and a snapshot back at three distances, equal. **Found by it:** ED-88 (the ACK of a transaction frame echoed no request id — FIXED in the host; `wpt_sockets`' WPT-5.2 asserts it) and SQ-81 (a write behind a failed command in an explicit txn: refused over the wire, auto-commit through library calls — OPEN, the owner's; the comparison is written to hold either way). **840 in the workspace, 3/3 runs; 26 mutants, 26 killed** (`tools/mutation/mutants_t514g.py`). **The server BINARY driven (2026-12-09, later; the plan's step 6):** `init_serve`'s `the_server_binary_is_driven_by_the_client_crate` — `latticedb init --dir` (and `--tcp`), `latticedb serve`, `lattice_client::open` over the Unix socket by SCRAM and over TCP under STARTTLS with the bound exchange; no test server in process and no test code between the client and the host; the catalog goes in over the wire; the workload's units are the library's, each moved by exactly what the Host's own `ADVANCE_TIME` units took (`workload::same_commands` — a running Host's LSNs are not a library caller's, SPEC-03 §9.12), and the state read back is equal. **CANCEL driven (WPT-5.5):** `wpt11_client`'s `a_cancel_ends_a_stalled_fetch_from_a_control_connection_and_on_the_session` — a fetch stalled on a one-frame grant is ended from a control connection (answered `CANCELLED` in under 100 ms, the cursor continuing from the page that left) and on the session's own connection (the target first, the CANCEL's ACK after it — data); `Session::cancel` takes only its own ACK, `Session::cancel_here` sends the other form; another session's secret is never answered. **Found by the binary distance, OPEN — the owner's:** SQ-82 (the Host's clock tick inside an explicit txn refuses its commit `ORDER_CONFLICT`; the workload retries, bounded). **Nothing is left open in this task.** **Totals:** `lattice-client` lib 24 and `connect_string` 9; `wpt11_client` 8; `init_serve` 10; **844 in the workspace, 3/3 runs; mutants 9 + 26 + 7 = 42, 42 killed** (`tools/mutation/mutants_t514{f,g,h}.py`). **Counts corrected by the re-read:** this row said `wpt11_client` had 8 tests and STATE.md 12 — it had 7. SQ-80 is DEC-52, implemented here. Step 0 = DEC-50: the kernel's process check at nine entries and at `close`, the holder's pid in `LOCK`; `lattice-tx` `forked_child` (1, a real fork), `single_writer` (+2), lib `process` (1); 811 in the workspace; 15 mutants, 15 killed — `tools/mutation/mutants_t514a.py`) |
| T-515 | **The wire's completion for what a client needs** (D7, D8): additive frames for `status`, `checkpoint`, `advance-time`, `reindex` and the database lifecycle; the reply fields the embedded tool prints and the wire did not carry | SPEC-02 §7–§8, §12.19–§12.23, §12.54–§12.55 (DEC-44, DEC-45) | the registry golden grows with every number; each new verb is refused without `administer` and answered with it; the tool over the wire prints what it prints in embedded mode, field for field | T-319, T-320, T-402, T-406 | | review (2026-12-11) — **step 1: the numbers.** DEC-44 (SPEC-02 §12.54): the operator block `0x60–0x6F` — `STATUS 0x60 · CHECKPOINT 0x61 · ADVANCE_TIME 0x62 · REINDEX 0x63 · DATABASE_LIST 0x64 · DATABASE_STATUS 0x65 · DATABASE_CREATE 0x66 · DATABASE_DROP 0x67`; tags `0x0190–0x01AE` (requests, PARAMS' `server_version`, every reply's fields); who may send them (R2 on DEC-41's reading: `status` — any session; the rest — `administer` in the ceiling AND the catalog's grant; a deny is `FORBIDDEN`, journaled as a denied read's). DEC-45 (§12.55): the replies' additive fields — ROW_APPEND's `first_k`/`count`, ACTION's `from`/`spawned`/`cancelled`, NODE_READ's `epoch`, and the Arrow additions (nodes `epoch`, edges `kind_id`, a column page's `lsn`, a `shared_key` page's per-attribute `lsn`, a snapshot's `cell_lsns` and `vector_spans` streams). **The protocol's minor is 1.** Code: `FrameType`'s eight, `control::tags`' five, `control::operator_tags`, `node_tags::EPOCH`; `registry_golden` grows with each (the operator block is one contiguous run, `0x0190–0x01AE`, and shares no number with any other family). **Step 2 (2026-12-10; tag `t515b-operator-block`): the operator block end to end.** Found on the re-read and fixed first: the kernel refused EVERY grant-checked subject's `ADVANCE_TIME` ("journal time is the Host's to move", pinned by a test) against DEC-44 — now `administer` at the database through the command's own gate (`kernel_authz::write_scope_administer_and_journal_time`; MODEL §11); and the Host's clock loop stopped on any tick error — an operator's word ahead of the clock would have frozen journal time — now a tick refused `NOT_MONOTONE` re-anchors the clock (`host_serve::an_operators_advance_time_moves_journal_time_and_the_host_clock_follows`, fails in 10 s without it; ED-91). `Kernel::authorize_admin` (an allow writes nothing, a deny is its own `AUTHZ` unit) and `cursors_of`, with tests. The wire's codecs (`lattice_wire::operator`, `::ack`); the server's arms for STATUS, ADVANCE_TIME (the write path), CHECKPOINT and REINDEX, the ACKs' additive fields, PARAMS' `server_version`; the lifecycle frames refused by name until the Host's arms exist. The client: `Operator` (`Status`, `Checkpoint`, `Reindex`), `Request::AdvanceTime`, `Ack`'s `appended`/`acted`/`advanced`, `Params::server_version`, and the minor's guard — `ClientError::Minor`: no operator frame leaves for a host whose PARAMS say an older minor; `Session::status|checkpoint|reindex|advance_time`. DEC-44 and DEC-45 made precise on the evidence of tests (DEC-45: ACTION's `cancelled` entries are `{node, reason}` — the engine's string, the tag is `REASON`; ROW_APPEND's `count` is rows). Tests: `latticedb` `operator_block` (9), `host_serve` (1), `kernel_authz` (16, 3 new or rewritten), the clock's unit test, the client's unit tests (5). **883 green ×3; 66/66 mutants** (`tools/mutation/mutants_t515b.py`; two first came out BROKEN and were rewritten to be real mutations). **Step 3 (2026-12-10; tag `t515c-arrow-additions`): the Arrow additions and NODE_READ's `epoch` (DEC-45 (3)–(6)).** `lattice_wire::arrow`: a column page carries `lsn` after the attribute's column; a key-aligned page carries `<attr>.lsn` after each selected attribute (a dot no attribute key can carry — the name is never another attribute's; DEC-45 says so now); a snapshot's nodes batch carries `epoch`, its edges batch the registry's `kind_id`; `snapshot_batches` is five — then the long `cell_lsns` (one row per scalar cell, in the scalars batch's row order) and `vector_spans` (every vector a node holds cells of, a vector with no cell at `k = 0` among them). NODE_READ carries the node's row epoch. `lattice-client::read` reads five streams and the epoch typed. Tests: `arrow_payload` (a view with cells, vectors and an unnamed attribute), `reads_wpt8`, `latticedb` `reads` (the LSNs are the kernel's own, cell for cell — column and key-aligned; the long batches are the view's own), the pooler's page shape, and WPT-1.1's facts at every distance now carry each node's epoch, the kind's number, each cell's LSN and each vector's span. **885 green ×3; 18/18 mutants** (`tools/mutation/mutants_t515c.py`). **Step 4 (2026-12-10; tag `t515e-tool-parity`): the embedded tool against the wire, field for field.** `latticedb-cli` `tests/wire_parity.rs`: the REAL tool — `--format json`, one script, so one open and one session as a served session is — against `lattice-client`: the ACKs of the writes on two copies of one database (the tool is trusted and a wire session is grant-checked: their journals differ by the allow records, and the test says where that shows), and the reads on ONE database — by the wire while it is served, by the tool once the listener has stopped — where every field is equal, the LSNs among them: `status`, `read-node`, `snapshot` (each node's epoch, each edge's `kind_id`, every scalar cell's LSN, every vector's span), a column cursor's `lsn`, a key-aligned page's `<attr>.lsn`, an index kind served from its view. Found and fixed on the way: ED-92 (the tool printed a node's graph as an internal id) and ED-93 (a snapshot was refused over the wire when a vector had no cell at `k = 0` anywhere; tag `t515d-snapshot-vectors`). **886 green ×3; 20/20 mutants** (`tools/mutation/mutants_t515e.py` — one first survived, `reindex`'s `views` with no index declared, and the fixture gained one). **Step 5 (2026-12-11; tag `t515f-host-arms`): the lifecycle verbs' Host arms — T-515 is whole.** The re-read found what DEC-44 left open or said twice, decided and recorded before any code as **DEC-54 (SPEC-02 §12.56)**: `0x01AD` is `journal_offset` (the text named `0x01AE` twice); `path` is the registry's (relative to the Host directory); every refusal has its code and the embedded refusal's own words — and a new one, `IN_USE 0x031C`, for a removal something live holds; a database created over the wire is **born owned** (the role `owner`, every scope, granted to the creating session's subject — `init`'s first grant, now `host::first_grant`, made between the create and the register) and **served at once** under a clock loop of its own, whatever `--database` narrowed; DROP of a served database closes it first (kernel, writer lock, clock loop) and runs the embedded drop, **never under a session** (`IN_USE`, naming how many — a session cannot drop the database it is connected to), a registered entry with no directory unregisters (ED-94), and one unregistered-but-unremovable leaves what the embedded leaves; a listener without a registry authorizes first, then refuses `INTERNAL` by name; and **a `u32` of the block is four bytes** — T-515's own first steps wrote eight (MODEL §11). Code: the listener's served databases became a shared map behind `Live` (`attach`, `retire`, the clock's `advance_time` typing `Away`), `Request::{Authorize, Retire}`, `Db::retired` (a connection that picked a database just before its drop is answered `NOT_FOUND`, never closed without a word), the `Lifecycle` trait (`ServeOptions::lifecycle`) and its arm; `host_serve::Registry` (the Host's arm: `Clocks` by key — `RunningHost::clock_loops` — re-serve after a refused drop); `host::HostError::SessionsOpen`, `refusal()`, `relative_path`, `create_database_owned`, `drop_database` of an absent entry; the wire's lifecycle codecs (`operator::{Listed, DatabaseStatus, ManifestStanding, Created, Dropped}`), four bytes for every `u32` there and in `ack.rs`; `lattice-client`'s `database_list | status | create | drop`. Tests: `latticedb` `host_serve` +6 over a REAL Host (the registry as the embedded tool reads it; born owned and served at once; DROP under a session, by count, the own database named; a directory that will not go; a narrowed Host by the embedded rules, `IN_USE` under another writer; all four refused without `administer`, four denials journaled), `host_registry` +2 (born owned; the absent entry), `serve` +2 (a database joins a running listener and leaves it — the late connection, `Away`; nothing joins or leaves a stopping listener), `operator_block`'s registry-less listener (and the frame's own fault before any gate), `lattice-wire`'s unit tests (each reply, the widths), `lattice-client`'s. **899 green ×3; 62/62 mutants** (`tools/mutation/mutants_t515f.py` — two first survived and one was BROKEN: a fixture whose MANIFEST fields were all zero, a guard `Session::request` had already passed, and a closure whose error type could not be inferred; the tests followed and the three were re-run, with four more for what the review found uncovered). ED-52's live-registry half closes; its reload trigger stays the admin plane's |
| T-516 | **The tool as a network client** (D3): `latticedb-cli` reaches a database by a connection string; every verb over the wire | SPEC-02 §12.16, §12.22 (tag `0x0052`), §12.43; `docs/CLI.md` | the tool's own acceptance — SGT-17.x, SGT-16.3, WPT-7.1, 7.3, 7.4, WPT-8.2 — passes in BOTH modes with identical text and identical JSON (`database create` carries `served: "at once"` over the wire vs `"when the Host next starts"` embedded, T-527) | T-514, T-515, T-527, T-528, T-529 | review (2026-12-11) — the REAL binary in both modes against twin databases and, at the end, against ONE database read by both. **Step 1, `lattice-client`:** typed `schema_read` (Arrow → `Catalog` + `Deprecations` through the new `lattice_wire::arrow::decode_catalog`, all 14 tables and the 4 deprecation sets), `schema_plan` (`request::plan_of`), `blockers`, `history`, `cursor_open` / `shared_cursor_open` / `cursor_fetch` (stitches every `more` frame into one page) / `cursor_close`, `watch_sub` / `watch_unsub` / `decode_watch_event`, `Snapshot::decode`; `Request::Action { payload }` carries SPEC-02 §12.22's tag `0x0052`, and `serve.rs` decodes it (it used to force `payload: None`). **Step 2, the tool:** `Session` is one front over an enum `Backend { Embedded { kernel }, Client { session, cached SchemaState } }` — `execute`, `schema_plan`, `begin/commit/rollback_txn`, `checkpoint`, `reindex`, `status`, `snapshot`, `node_read`, `blockers`, `history`, `cursor_*`, `watch`, `attr_type`, `next_k`; the command modules (`write`, `read`, `schema`, `ops`, `command`, `script`) ask it and never touch a kernel. `cli/src/connect.rs` resolves credentials: `user` + `--password-file` / `LATTICEDB_PASSWORD_FILE` / `LATTICEDB_PASSWORD` / one tty prompt → SCRAM (PLUS under TLS); `tls_cert`+`tls_key` → `client_cert`; a Unix socket with no user → `uds_peer`; a string naming no host → the layout's socket (DEC-49 D8; `layout_sockets` given). `client_mode` in `app.rs` refuses the embedded-only flags (`--dir/--host/--profile/--config/--secrets/--subject`), a `--db` that contradicts the string, a password without a user, TCP without credentials, and the file-only verbs (`verify`, `user *`, `audit *`, `database export|import|rebuild-from-snapshot`) by name, exit 2; `--password-file` without `--connect` is a usage error. A wire create prints `served: "at once"`. **Step 3, found on the way:** `latticedb::init::run_with_password` (an in-process caller has the password already); `latticedb::password::prompt_once` (one echo-off read). **Step 4, tests:** `latticedb-cli` `client_mode` (3): the acceptance IDs and every verb class through the REAL binary in both modes — byte-identical stdout where LSNs cannot differ, JSON-identical ignoring LSN where the wire journals `AUTHZ` allow records a trusted subject never writes (SPEC-03 §9.12a), and ONE database read by both modes byte-for-byte in text and JSON (15 read commands); `action --payload` proved in the journal; the lifecycle over the wire (`served: "at once"`, born-owned at once, `IN_USE`, `FORBIDDEN`); credentials and transports (`--password-file`, `LATTICEDB_PASSWORD_FILE`, `LATTICEDB_URL` + `--db`, the layout socket, TCP + STARTTLS `verify_full`, a wrong password `AUTH_FAILED` and never printed). `connect` (5, rewritten for the live mode: guards, local-only verbs, missing inputs). `lattice-wire` `arrow_payload` (+1 `decode_cell` over every value kind; `decode_catalog` round-trips all four deprecation sets), `lattice-client` lib (+1 cursors/blockers/history/watch). **913 green ×3 (135 s a run); fmt + clippy clean; 20/20 mutants killed** (`tools/mutation/mutants_t516.py` — two survived and one was BROKEN on the first run; the tests followed) |
| T-517 | **The default manifest generator** (D5): one command writes everything a Host needs to start, and `serve` starts from that and nothing else | SPEC-02 §4, §10, §12.15, §12.26, §12.29, §12.46 (DEC-46), §12.49 (DEC-49) | from an EMPTY directory with the shipped binaries only: generate → start → the listener answers and the tool connects | T-319, T-401, T-402 | review (2026-12-08; **reworked the same day under SQ-79 → DEC-49, the owner's D1–D8**) — rule-10 re-read done. `latticedb init [--system | --user | --dir <dir>]` writes a Host in its layout: **system** (`/etc/latticedb` the configuration — `config.toml`, `policies.toml`, `identity.toml`; `/var/lib/latticedb` the data — the registry, the first database `demo`, `secrets.toml`, `tls/`; `/run/latticedb` the socket and the pid file), **user** (the XDG directories), **portable** (configuration beside the data, the socket in the user's runtime directory); never as root; `--config-dir`, `--data-dir`, `--socket` move a root. `config.toml` names its data (`host.data_dir`, the 65th key); `serve` and the tool find the configuration by the search order (a flag, `LATTICEDB_CONFIG`, the system file, the user's file; `--dir` alone takes the file beside the data); one rule for relative paths (the directory of the configuration file). The role `owner` (every scope) is granted to the first subject `admin`; the policy table is SCRAM on UDS and SCRAM under `tls = "require"` with `--tcp`; a self-signed development certificate (`rcgen`); `0.0.0.0`, `::`, multicast and broadcast refused; the socket is refused inside the data tree or directly in `/tmp`. **Acceptance:** the real `init` in each layout, then the real `serve` (with `--dir`, with no flag at all, with `LATTICEDB_CONFIG`), then the repository's wire client over the real socket — SCRAM as the first subject, a schema txn, a write and a read, on UDS and over STARTTLS; no file written by hand; the tool's own connection is T-516's. Tests: `latticedb` init_serve (9), lib init (7), layout (3), locate (3), host_registry and host_serve and tls and config_wpt10 updated; `latticedb-cli` layout (4), audit_findings and database_cli and user_cli updated; **786 in the workspace. Mutations: 31 — 31 killed, 0 survived, 0 broken** (`tools/mutation/mutants_t517b.py`; two retired: one equivalent, one that needs another user's directory). Still tasks: the system package (proposed) and the image (T-518) |
| T-518 | **The server as a Docker image — launch, then connect** | ARCHITECTURE §2 | from the kit alone: `docker compose up` starts the server with its data on a volume; the tool connects from ANOTHER container and runs the guide's sequence | T-516, T-517 | review (2026-12-11) — `tools/test-evidence/kit/docker/{Dockerfile,entrypoint.sh,docker-compose.yml}` + `.dockerignore` + `tools/test-evidence/verify-docker.sh`. Image (`debian:trixie-slim`, glibc 2.41 matching release `latticedb` weak `GLIBC_2.39` symbols) carries `/usr/bin/latticedb`, `/usr/bin/latticedb-cli`, FHS layout (`/etc/latticedb`, `/var/lib/latticedb` 0700, `/run/latticedb`), non-root `USER latticedb` (`docs/INSTALLATION.md` §5.5, DEC-49), and zero-noise `HEALTHCHECK` on socket + pid file. Entrypoint runs `latticedb init --system --tcp <ip>:<port> --password-stdin` on empty volumes using `LATTICEDB_INIT_PASSWORD` / `LATTICEDB_INIT_PASSWORD_FILE` (refuses exit 2 if absent; never a default password), switches `listen_tcp` to `0.0.0.0:<port>` so persisted volumes survive new container IPs while preserving the generated TLS cert (`hostname: latticedb` SAN), validates config, unsets `LATTICEDB_INIT_PASSWORD`, and `exec`s `latticedb serve` as PID 1. `docker-compose.yml` defines `latticedb` (server, volumes `latticedb-data`, `latticedb-config`, `latticedb-run`) and a separate `client` service (`profiles: [client]`) connecting over TCP + STARTTLS (`tls=require`). Verified end-to-end against real Docker 29.9.3 / Compose v5.7.1 via `tools/test-evidence/verify-docker.sh` (all 8 stages: empty-password refusal, compose launch, non-root/PID 1/no env secret, separate-container guide sequence, interactive shell + piped `script -`, wire `database create` + `tls=verify_full` with generated cert, `down && up` volume persistence) + static test in `crates/latticedb/tests/ci_workflow.rs` |
| T-519 | **The interactive session** (D6): a shell over a connection or a data directory — a session held open, a live `watch`, cursors paged, transactions across lines | SPEC-02 §5, §6, §9 | in the shell: an event pushed by the server prints as it happens; a transaction spans several lines; a cursor is fetched page by page; `.help` lists the commands | T-516 | review (2026-12-11) — `latticedb-cli [GLOBAL] shell` (`cli/src/shell.rs`) in BOTH client (`--connect`) and embedded (`--dir`) modes. **Rule-14 line-editing decision:** zero new crate dependency (MANIFEST P11): OS canonical line editing on ttys with prompts on stderr (`latticedb(<db>)> `, `*` in open txn, `!` in aborted txn) only when stdin & stderr are ttys, and a dedicated stdin-reader thread paired with a 25 ms client `poll_live` loop so live server-pushed `EVENT`s, `NOTICE`s (`WATCH_PAUSED` auto-renewing credit, SPEC-02 §6) and keepalive `PING`s work across UDS, TCP and TCP+TLS while idle. Dot-commands: `.help`, `.format [text|json]`, `.watches`, `.quit`/`.exit`. Live watches: `watch sub [--since lsn] [--kinds …] [--subtree id]`, `watch unsub <id>`, `watch list` (refused outside `shell`); one-shot `watch` preserves active live-watch events. Transactions span lines (DEC-53 errors return to the prompt instead of killing the shell); `cursor open|fetch|close` pages row-by-row (`(end of cursor)` in text mode); `database list|status|create|drop` work in client shell. **Found and fixed (ED-97):** `lattice_client::frame::read_frame_if_ready` reads byte 0 under the short poll slice and finishes begun frames under the full session budget (client half of ED-50). Tests: `cli/tests/shell.rs` (4: client live pushed watch while idle + `.help`/`.watches`/`watch unsub`/multi-line txn/DEC-53 recovery/page-by-page cursor/`.format`/`.quit`; embedded live watch + cursor advance + backlog + txn + cursor + EOF; 120 ms keepalive answered while idle + server shutdown exit 3; text live watch + `(end of cursor)` + mode guards) + `lattice_client::frame::tests::poll_read_never_drops_a_partial_frame` (1). 18/18 mutants killed (`tools/mutation/mutants_t519.py`) |
| T-520 | **Scripts run as they are read** (the audit's F5) | SPEC-02 §12.16 | a script piped in prints its output before its input ends; a transaction spans lines; a failure keeps what ran before it | T-316 | review (2026-12-11) — `script -` now reads and executes line-by-line from locked stdin (`BufRead::read_line`), flushing `Out::flush_to(sink)` straight to stdout after each command before reading the next line, in both embedded and client modes; `script <file>` keeps whole-file tokenization so a broken file runs nothing while still flushing line-by-line during execution. `app.rs` writes through `&mut dyn Write` (flushing `stream` even on error, e.g. `schema plan` rejections). `schema plan/apply -` inside `script -` is refused by name (exit 2); non-UTF-8 lines exit 2 naming the line while keeping prior commits. Tests: `cli/tests/script_stream.rs` (6: embedded & client streaming before stdin EOF with multi-line txns; immediate stop on refusal without EOF in both modes keeping prior commits & aborting open txn; syntax error on later line; file-vs-stdin contrast; empty script, missing file, `schema plan/apply -` conflict, `schema plan` rejection flush, CRLF + text streaming + uncommitted txn at EOF + non-UTF-8 line) + `grammar_golden::out_flush_to_writes_clears_and_flushes_the_sink` (1). 12/12 mutants killed (`tools/mutation/mutants_t520.py`; 1 retired equivalent) |
| T-521 | **The auditor's defects**: F1 (a snapshot hides a vector's cells), F2 (`--config` cannot be produced), F3 (`--guard` and a predicate's commas), F4 (the embedded mode's trust, said plainly), F6 (retention, documented), F7 (a code printed twice) | SPEC-02 §10, §12.16, §12.47 (DEC-47); SPEC-01 §19 DEC-13; AGENTS "Rust rules" | each with a test that failed before the fix | — | review (2026-12-08) — rule-10 re-read done; DEC-47 is the record (SPEC-02 §12.47), delegated under AGENTS rule 14. **F1:** `GraphView.vectors` — per node and vector attribute `count`, `first_k`, `last_k`, as of the epoch and inside the scope, filtered by grants like the rows; the tool prints a vector's row as `kind: "vector"` with the three fields (text: `10 (the first cell of a vector of 4, k 0…3)`), and a vector with no cell at `k = 0`, invisible before, is listed too. **F2:** `latticedb config show <profile>` prints a profile as a file that reads back; `examples/audit-log.toml` ships (the kit carries it); an error names the place of its key (a missing top-level table is at the top level); `--help` names the way. **F3 (R4):** the grammar is unchanged — a rule's key; `--help` says so, and a call on the flag is refused naming the call and `rule create`. **F4, F6:** said in `--help`, `docs/CLI.md` and the kit's guide; `docs/MODEL.md` §7 carries the bound's reading. **F7:** a reason names no code — R2, R3, R7, R11, R12 and the engine's `ParamError` (the same mechanism had doubled `CONTAINMENT` and a GUARD's `SCHEMA` reference). **Found on the way:** ED-81 — a one-shot command's last log lines were lost with it when the log is a file (16 of 20 empty; fixed: `latticedb::logging::flush`); ED-82 (the file log is lossy at capacity) and ED-83 (no key reference a client reads) are open. Tests: `latticedb-cli` audit_findings (15 — 11 failed before the fixes), `lattice-tx` kernel_read_path +1, kernel_authz +1, `latticedb` config_wpt10 +3, logging extended, `lattice-validate` rules_r1_r13 +1, `lattice-engine` algebra_sgt10 +1; 758 in the workspace. Mutations: see the T-521 entry in STATE.md |
| T-522 | **Evidence to match the product**: the release binaries, all four profiles, `--config`, and the client/server acceptance of T-512 | AGENTS rules 2, 3, 15; `docs/TEST-EVIDENCE.md` | a report run from RELEASE binaries (the audit's point: the evidence documented a debug build); 0 unpaired pairs; among them the server binary and the tool connecting to it | T-516 … T-521 | review (2026-12-11) — `tools/test-evidence/run.py` gains `--release` (builds and runs all test targets and CI gates in `--release` mode, stamps `Build profile: release` in `README.md`, classifies all 17 e2e targets, handles client-mode `--connect` / `warn`-level profiles / `--config` / `init` expectations, skips mutable session-progress ids on multi-command `script`/`shell` sessions, and scans only product logs/outputs so negative CLI password-refusal tests do not false-positive on `test.jsonl`). New e2e suite `cli/tests/client_server_e2e.rs` (3 tests, debug + release): all four shipped profiles (`dev`, `laptop`, `server`, `analytics`) via `config show`, `config validate`, `--config`, `init`, `serve`, and `--connect`; zero-hand-written-files client/server acceptance (`init --dir --tcp` → `serve` with JSON file logging → `latticedb-cli --connect` over UDS SCRAM and TCP+STARTTLS `verify_full` running schema, writes, streaming `script -`, live pushed `shell` watch across two CLI processes, wire `database create`, `AUTH_FAILED`, `SIGTERM`, and `audit export` + `audit verify` on the server binary's own flushed log file); `user` + `database export|import|verify` under `--config`. Full release evidence report produced: `~/dev/isolated/latticedb-reports/004-2026-12-11-release-full-3eaf1a2` — **929/929 tests passed in 124 sets, 879 pairs (0 unpaired, 0 unmet event expectations, 128 id checks / 0 mismatched, 0 secret hits), all 4 CI gates exit 0, `latticedb-evidence check` whole**. Closes BACKLOG ED-80 |
| T-523 | **The second audit kit — launch and connect** | — | checked from the kit alone: the server starts from the image, the tool connects from another container, the guide's sequence runs end to end | T-518, T-522 | review (2026-12-12) — cleaned internal doc citations out of `latticedb-cli --help` and `SHELL_HELP` (T-512 (3)–(4), pinned by `cli/tests/connect.rs`), updated `tools/test-evidence/kit/{README.md,examples/quickstart.sh,examples/tour.txt,docker/*}` and `tools/test-evidence/audit-kit.py` to package BOTH release binaries (`latticedb` + `latticedb-cli`), require a release-profile report, bundle all 14 client-facing release test sets, scan all user-facing docs and `--help` for internal vocabulary, capture `examples/quickstart.out`, generate `SHA256SUMS`, and run `--verify-docker` directly against the assembled kit. Produced release evidence report `005-2026-12-11-release-full-00a6ddf` (929/929 green, 879 pairs, 0 unpaired, 0 secret hits) and assembled + verified `~/dev/isolated/latticedb-reports/006-2026-12-12-second-audit-kit` (97 tests across 14 sets, 859 launches logged, 1,925 files verified by `sha256sum -c SHA256SUMS`, all 8 Docker Compose launch-and-connect + persistence stages green from the kit alone) |
| T-524 | **A fault close is graceful** (ED-86 → DEC-51): after an ERROR that ends the connection the listener half-closes and reads and discards until the peer closes or the keepalive budget ends; the silent PROXY v2 close is unchanged | SPEC-02 §2–§4, §12.51 (DEC-51) | `tls::wpt_3_3` in its two-write form reads its ERROR and then the end of the stream, every time; a command pipelined behind a mid-session protocol fault gets the ERROR, not a reset; a peer that never closes is released when the keepalive budget ends (a small budget); the PROXY v2 close still closes at once. Tests: `tls` (`wpt_3_3` forty times with a clean end, a pipelined fault over TCP, a peer that never closes over TCP and over TLS), `latticedb` lib `serve::tests` (3), `lattice-wire` lib (1); **807 in the workspace; 10 mutants, 10 killed** (`tools/mutation/mutants_t524.py`; two retired as equivalent) | — | review (2026-12-09) |
| T-525 | **Test scratch: names that cannot repeat, removed when the test passes, kept when it fails** (the leftover of ED-87): one shared helper in the tests crate replaces the 18 copies; a stale directory is never met and a failed removal is reported, never ignored; a directory that cannot be removed on a passing test fails that test and names what holds it | — (test infrastructure; AGENTS rules 2, 15) | no `latticedb-*` directory is left under `/tmp` by a green suite run; a failing test's directory is still there to inspect; two runs of one binary never meet the same name (pids made to come round); a leaked child holding files fails its test by name | — | | review (2026-12-10) — `latticedb_tests::scratch` (`tests/src/scratch.rs`): `Scratch::new(label)` — a name not yet taken, for what makes the directory itself — and `Scratch::made(label)`. The name is `latticedb-<label>-<seq>-<run>`, the run's part 32 random bits from the operating system once a process (`std`'s `RandomState`; no dependency — `tempfile` stays not taken); a name that exists is passed over, never met, never removed. The directory goes when the last `Scratch` of a test that returned normally is dropped, and stays when the test is unwinding. A removal that cannot be made fails the test and names what holds it: a live child of the process with its working directory or an open descriptor under it (read from `/proc`), this process itself (a guard dropped while what it made is alive), or the error with what remains. A forked child's copy removes nothing; a directory that must live beside a scratch (a Host's run directory — runtime is not data) goes with it (`also_removes`); what outlives the test by design (the process-wide log writer) is handed over (`outlives`) and swept when the process ends. **The copies are gone:** 30 helper functions and 20 inline sites in all — 15 by one exact-shape transformer, the rest by hand — across `latticedb`, `latticedb-cli`, `lattice-tx`, `lattice-storage`, `lattice-wire`, `lattice-pooler`, `lattice-client` and the tests crate; the kernel crates take `latticedb-tests` as a dev-dependency and neither fence objects. **Acceptance, measured:** `cargo test --workspace` — 855 passed, and `latticedb-*` under `/tmp` 38 138 before the run and 38 138 after (it was +1 a run until the last copy was found: a `Host` opened on a temporary). A failing test's directory stays with what it wrote, to inspect. Two runs never meet a name: a stale one put under this run's own id is passed over and left (`scratch::tests::a_name_is_never_met`). A child holding the directory fails its test by name; an unreaped child that holds nothing is not named. Tests: `latticedb-tests` lib 2, `tests/tests/scratch.rs` 9. **10 mutants, 10 killed** (`tools/mutation/mutants_t525.py`; four not mutated, each with its reason). **Found on the way:** ED-90 (the product's own scratch under `/tmp` — open, T-516's); three latent test defects, each a kernel or a Host running on a directory already removed (`kernel_indices::fresh`, `checkpoint_trigger`'s probe, `host_registry`'s empty Host) — fixed. **Lessons.** (1) A `let`'s bindings drop in reverse and a tuple's fields in order: what a scratch made is bound AFTER it (`let (dir, kernel) = …`) — 54 tests failed on that at once, and the helper's own check was what named them. (2) A scratch's name can be a socket's path: `UnixListener::bind` needs it shorter than 108 bytes — the pid left the name for that. (3) A process mid-`execve` cannot have `/proc/<pid>/fd` listed even by its parent, and one that ended mid-scan answers `ESRCH` |
| T-526 | **One rule for a failed explicit txn — DEC-53** (SQ-81, the owner's approval of 2026-12-10): the kernel keeps a session's explicit txn ended after a failing command until that session's `rollback_txn` or `commit_txn`; a command of the session, a `begin_txn` and a `commit_txn` are refused `NO_OPEN_TXN` meanwhile; the listener's own latch goes — it names the request, the kernel holds the rule | SPEC-02 §5, §12.30, §12.53 (DEC-53); MODEL §8a | `lattice-tx`: the write behind a failure inside a txn is refused with the journal and the state unmoved, `begin` refused, `commit` refused and ending, `rollback` acknowledged and ending, then the session transacts; another session untouched; a failure outside a txn latches nothing; a command that never joins a txn ends it; a denied command ends it; a frame the host could not read ends it (`fail_txn`). WPT-5.2 over the sockets keeps its text. WPT-1.1: the library leg sends the wire legs' sequence — refused at three distances. The determinism oracle rolls back after a failure | — | | review (2026-12-10) — `lattice_tx::Kernel` keeps, per session, the txn a failing command ended and what ended it: `txn_ended(session)` says it; `execute`, `begin_txn` and `commit_txn` refuse `NO_OPEN_TXN` with the hint `txn aborted` (`TXN_ABORTED`) naming the command until the session's `rollback_txn` (acknowledged) or `commit_txn` (refused: "nothing was committed") ends it; `fail_txn(session, what)` ends it for a frame the host could not read; `ended_refusal(session)` hands a host the refusal before it reads the command. Any refusal while the session's txn is open ends it — a denial, a failed plan, the record limit, and a command that never joins one (`SCHEMA_TXN`, `ADVANCE_TIME`), which used to leave the txn open. Another session is untouched; two sessions may each hold a failed txn. The listener holds no latch of its own now: it records the failing request's number for the hint (§12.30's text is unchanged), ends a txn through `fail_txn` for a frame the kernel never reads, refuses a frame behind the failure before reading it, and releases a dead session's failed txn. Tests: `lattice-tx` `txn_ended` 7 (each of the row's lines, on journal LSNs, the state digest and the titles actually held), `kernel_authz` extended (a denial ends the txn and it stays ended), `kernel_semantics` `advance_time_never_joins_an_explicit_txn` now says the refusal ends the txn; `wpt_sockets` +1 (a frame the host cannot read behind a failure is refused as nothing running, by the failing request's name; the same frame inside an open txn fails by its own fault and ends it; a failed txn does not outlive its session); WPT-5.2's two socket tests unchanged in their text; WPT-1.1's library leg sends the wire legs' sequence and is refused at three distances. The determinism oracle (1000 logs, twice each) walks the rule on purpose — an `ADVANCE_TIME` inside its own txn, ≥ 5 times per 1000, then the rollback — and otherwise does not ask for time inside its txn: **found on the way:** its filler command was `ADVANCE_TIME`, which the old kernel refused while keeping the txn, so commits per 1000 logs fell from 554 to 334 under the rule; with a client that knows the rule they are back above the floor. **863 in the workspace, 3/3 runs** (and once more after the last test); **20 mutants, 20 killed** (`tools/mutation/mutants_t526.py`; one not mutated, with its reason). One mutant survived a first run — an assertion of mine checked only the prefix of a message — and the assertion was tightened |
| T-527 | **ED-52's remainder — observability now, registry-write trigger as the deferred target** (owner-confirmed 2026-12-11, option 1B). *Step 1 (now, before T-516):* (a) `latticedb-cli`'s embedded `database create` and `database import` carry the field `served: "when the Host next starts"` in text and JSON (wire `DATABASE_CREATE` carries `served: "at once"` in T-516); (b) when a client connects (`HELLO`) to a registered-but-unserved database, the Host refuses `NOT_FOUND` by name (`registered, not served; restart the Host to serve it` — or `its directory is missing` when absent) and logs `host.database_unserved`; (c) a test pins the asymmetry (wire-created served at once; embedded-registered refused by name and logged, served after restart; the "until restart" half carries `t527` in its name). *Target (deferred to the admin-plane reload task, DEC at implementation):* one rule for both channels — the registry's own atomic write is the trigger (the Host watches its registry file and attaches what appeared through the same internal attach both channels use, option 1B) | SPEC-02 §12.56 (DEC-54); ARCHITECTURE §4, §12.1; BACKLOG ED-52 | `latticedb-cli` `database_cli` and `export_import_cli` assert `served` in text and JSON; `latticedb` `host_serve` pins wire-at-once vs tool-registered refused by name + `host.database_unserved` logged vs truly unknown vs served after restart; mutants killed | T-515 | review (2026-12-11) — step 1 done (target 1B deferred to admin-plane reload task, DEC at implementation). `cli/src/app.rs` `database create`/`import` carry `served: "when the Host next starts"`; `crates/latticedb/src/serve.rs` HELLO checks `shared.lifecycle` for a missing served database, logs `host.database_unserved` (`present: true|false`) and refuses `NOT_FOUND` by name (`registered, not served; restart the Host to serve it` / `its directory is missing`). Tests: `database_cli`, `export_import_cli` (text + JSON), `host_serve::t527_wire_create_serves_at_once_while_embedded_registration_waits_for_restart`. **900 green; fmt + clippy clean; 10/10 mutants killed** (`tools/mutation/mutants_t527.py`) |
| T-528 | **A refusal is not a writer — DEC-55** (SQ-83 + ED-95, owner-approved 2026-12-11, option 2A + P2 fix at once): one rule by record kind, live and replay alike — the conflict clock (`write_seq`) counts only units that change state; a unit made of `AUTHZ` decision records alone does not advance it (P9, SPEC-03 §9.12a, D6, WPT-7.5, SGT-14.1, SGT-14.3 unchanged). Shipped in the same change: the P2 fix (ED-95) — a refusal ends only the refusing session's own explicit txn (DEC-53's letter); remove the unconditional `self.txn = None` in `execute_inner`'s deny arm and guard `end_failed_txn`. 2B deferred to M5 as SQ-84 | SPEC-02 §5, §12.53 (DEC-53), §12.57 (DEC-55); SPEC-03 §1, §9.12a; BACKLOG SQ-83, ED-95, SQ-84 | `lattice-tx`: own refused read inside txn commits; another session's refused command or read leaves open txn intact (not dropped, no auto-commit) and commits; own refused operator verb (`authorize_admin`, `schema_plan_as`) inside txn commits; refused read → ROLLBACK → clean new txn; SGT-14.3 (REVOKE) still conflicts; replay identity (digest + `write_seq`) on a journal with denials inside txns; determinism oracle (`kernel_oracle`) gains refused reads and commands from a second subject; mutants killed | T-526 | review (2026-12-11) — **DEC-55** (SPEC-02 §12.57, §5 pointer, SPEC-03 §9.12a pointer; MODEL §8a + §11). `lattice-tx/src/kernel.rs`: `unit_changes_state` gates `write_seq += 1` in both `commit_unit` and `Recovery::on_txn` (an `AUTHZ`-only unit does not advance the conflict clock); ED-95 (P2) fixed by removing `self.txn = None` in `Verdict::Deny` and guarding `end_failed_txn` by `self.in_txn(session)` (re-pointed K09 in `mutants_t526.py`). Tests: `kernel_authz` +4 (own refused reads across every read path + watch; P1 + P2/ED-95 + DEC-53 own-deny rollback metric; P3 operator verbs + P4 rollback + SGT-14.3 REVOKE conflict; replay identity digest + `write_seq`), `kernel_oracle` extended with grant-less `STRANGER` refused reads and commands interleaved inside/outside txns across 1000 logs. **904 green; fmt + clippy clean; 9/9 mutants killed** (`tools/mutation/mutants_t528.py`) |
| T-529 | **Time is not a write — DEC-56** (SQ-82, owner-approved 2026-12-11, option 1): an `ADVANCE_TIME` unit that fired nothing and popped no timer from the wheel (`due_timers == 0`, no fact record other than `ADVANCE_TIME` / optional `AUTHZ`) does not advance the conflict clock (`write_seq`), live and replay alike; a tick that fired a deadline or elapsed any timer (deadline, lag, guard lag) still advances it and conflicts `ORDER_CONFLICT`. An open explicit txn keeps its `BEGIN` snapshot time for planning (so two commands in one txn never disagree on `written_us`/`armed_us` and poison at commit); every time-dependent check (`EpochGte`, `lag_ok`) is monotone so commit applies cleanly at the live time | SPEC-02 §5, §12.58 (DEC-56); SPEC-03 §1, §9.12; BACKLOG SQ-82 | `lattice-tx`: quiet tick (host or grant-checked operator) inside open txn commits with live == replay digest and `write_seq`; deadline firing conflicts; elapsed lag / guard lag / dropped deadline conflicts; poison-guard regression (`BEGIN` → node/cell with lag/age → quiet tick → `ACTION` refused, never poisons on commit); `latticedb` `wpt11_client` removes the SQ-82 retry workaround and commits cleanly under a real Host's 1 ms `server` clock; mutants killed | T-528 | review (2026-12-11) — **DEC-56** (SPEC-02 §12.58, §5 pointer, SPEC-03 §9.12 pointer; MODEL §8a + §11). `EngineState::apply` returns `Result<usize, TxError>` (elapsed timer count on `AdvanceTime`); `apply_unit` + `Recovery::on_txn` accumulate `due_timers` and gate `write_seq += 1` through `unit_changes_state(records, due_timers)`. An untouched open scratch (`open.records.is_empty()`) tracks a quiet tick via `restore_logical_us(to_us)`, while a staged scratch keeps its planning instant so two commands in one atomic txn can never falsely pass `lag_ok`/`EpochGte` and poison at commit. Removed the SQ-82 200-retry workaround from `workload.rs` and closed its `gaps.toml` note. **Found by `kernel_oracle` and fixed (ED-96):** `plan_create_node` indexed `arrays.graph_of(p)` before `type_key_of(p)?` — an out-of-range parent id panicked instead of returning `NOT_FOUND`. Tests: `kernel_semantics` (+2 + `advance_time_never_joins_an_explicit_txn` updated), `kernel_write_path` (+1 ED-96), `kernel_oracle` (RACER mixes `advance_time` + real writes across 1000 logs), `host_serve::dec_56_explicit_txn_commits_without_retry_under_server_1ms_clock` (10 multi-RT txns under 1 ms `server` clock, 0 retries). **908 green ×3 (125–135 s a run); fmt + clippy clean; 9/9 mutants killed** (`tools/mutation/mutants_t529.py`; `mutants_t528.py` anchors updated) |

---


## M7 — SDKs and gateways (after the second audit of V1; MANIFEST §8, §10 — 2026-12-08)

> **Order (owner, 2026-12-08):** V1 complete (M1–M4; whether all of M5's gates precede the audit
> is the owner's to confirm) → the second external audit →
> the FIRST SDK, Java/Kotlin (T-311) → Rust (T-706) → Python (T-707) → Node.js (T-708) → C++
> (T-709) → others. The MCP server, the REST/WS gateway and the SPA read views follow the first
> SDK. **No SDK starts before V1 is complete and the second audit has passed.** Every SDK
> connects by the one connection string (SPEC-02 §12.43, DEC-43 — TASKS.md T-513) and is built
> on the client library's design (`lattice-client`, T-514). These rows were M4's until the
> re-cut; their scope is unchanged.

| ID | Task | Spec refs | Acceptance | Deps | Status |
|---|---|---|---|---|---|
| T-311 | Kotlin SDK core (`sdk-kotlin` repo) | SPEC-02 (client side) | mirrors WPT-2–5 acceptance from JVM | T-301–T-305, T-319 | pending (moved from M3, DEC 2026-11-28; toolchain decided — STATE.md). Client law: SPEC-02 §12.31 — STARTTLS after PARAMS by capability, close if not granted, bind SCRAM under TLS. **2026-12-08 (owner, MANIFEST §10):** starts only after V1 is complete and has passed the second audit; it is the first SDK — Java/Kotlin — followed by Rust, Python, Node.js, C++ and others |
| T-312 | MCP gateway: 16 tools | SPEC-04 §3–§7 | MCT-3.1–3.3, 4.x, 5.x, 6.1–6.3, 7.1–7.2 | T-308–T-310, T-319 | pending (moved from M3, DEC 2026-11-28) — Kotlin, `gateway-mcp` repo (ARCH §3), after T-311; `schema_read` is the wire read `SCHEMA_READ` (SPEC-02 §12.27) |
| T-408 | **Research: REST/WS and SPA shapes** (SQ-37, owner 2026-12-01) — a paper with options and a recommendation, discussed with the owner before T-403 | SPEC-04 | the owner's decision recorded as a DEC | T-311, T-312 | pending (the Kotlin track) |
| T-403 | REST/WS gateway (Kotlin) | SPEC-04 shapes over REST | parity tests vs MCP reads | T-312, T-408 | pending |
| T-404 | SPA read views (minimal) | SPEC-04 §4 shapes | visual + parity vs wire reads | T-403 | pending |
| T-706 | Rust SDK — the second SDK | SPEC-02 (client side); §12.43 | mirrors the tool's acceptance from Rust; `lattice-client` is its core | T-311, T-514, T-523 | pending — after the second audit and the first SDK |
| T-707 | Python SDK | SPEC-02 (client side); §12.43 | mirrors the first SDK's acceptance from Python | T-706 | pending |
| T-708 | Node.js SDK | SPEC-02 (client side); §12.43 | mirrors the first SDK's acceptance from JavaScript | T-707 | pending |
| T-709 | C++ SDK | SPEC-02 (client side); §12.43 | mirrors the first SDK's acceptance from C++ | T-708 | pending |
| T-710 | Further SDKs | SPEC-02 (client side); §12.43 | proposed when a platform is named | T-709 | pending |

## The client/server plan (2026-12-08) — read before T-513…T-523

> Decided by the owner on 2026-12-08, after the first external audit (MANIFEST §10,
> "Sequence re-cut (2026-12-08)"): "full CLI" is a client tool, and decisions D1–D8 were
> approved with the lead agent's recommendations. Nothing here widens the schema or the
> data model — the audit's advice and the owner's agreement: a SQL-like query surface is
> a later grand stage, research first (BACKLOG BL-06). The audit's report is the
> auditor's file in `~/dev/isolated/latticedb-reports/003-…-external-audit-kit/AUDIT-REPORT.md`
> (not copied into the repository); its findings F1–F8 are BACKLOG ED-73…ED-80.

**Order.** Each task on its own: the rule-10 re-read → the plan in its row → implement →
tests that failed before → mutations → ledgers → commit → push.

    T-521 → T-517 → T-513 → T-524 → T-514 → T-525 → T-526 → T-515 → T-527 → T-528 → T-529 → T-516 → T-520 → T-519 → T-518 → T-522 → T-523


> **2026-12-10:** SQ-81 → DEC-53 (SPEC-02 §12.53) opened **T-526** between T-525 and T-515;
> it is done at once — T-516's tool sends transactions over the wire and meets the rule.
> **2026-12-11:** three owner confirmations opened **T-527** (ED-52's remainder, step 1 + 1B
> target), **T-528** (SQ-83 + ED-95 → DEC-55, 2A + P2 fix) and **T-529** (SQ-82 → DEC-56,
> option 1) between T-515 and T-516.
**SQ-79 (2026-12-08, the owner): the file system layout — DECIDED and implemented.**
On ED-84 the owner asked for the application's lifecycle — install → configure → run —
by the FHS (`docs/INSTALLATION.md`); D1–D8 are approved as recommended, SPEC-02 §12.49
(DEC-49) is the record, and T-517 is reworked by it. T-513 takes the client's default
socket (D8).

*Why:* T-521 first — small, independent, and it exercises the whole toolchain in a fresh
session. T-517 next — the server starts from shipped files, which every later "connect"
test needs. Then the client (T-513, T-514) and the wire (T-515), which meet in the tool
(T-516); the session work (T-520, T-519); the image (T-518); the evidence and the kit.
*Size, roughly, in sessions:* T-521 1 · T-517 1 · T-513 under 1 · T-514 2–3 · T-515 1–2 ·
T-516 2–3 · T-520 under 1 · T-519 1–2 · T-518 1 · T-522 1 · T-523 under 1.

**After this plan:** M5's gates (hardening, Supervisor), then the second external audit
(T-523 is its kit), and only after it passes the first SDK — M7, above. Whether M5
precedes the second audit in full is the owner's to confirm; it is not decided here.

### Decisions made under AGENTS rule 14 — the owner is told in the next report

- **R1 — the database lifecycle goes over the wire** (inside D7's "a few additive control
  frames"): `database list`, `status`, `create`, `drop` by an authenticated session whose
  rule grants `administer`; a database created while the Host runs is served at once (this
  closes ED-52's live-registry half). Without it a client that has connected cannot create
  a database, as a client of any server database can. *(2026-12-11: what R1 left open is
  DEC-54, SPEC-02 §12.56 — the database is born owned by its creator, and is not dropped
  under a session.)*
- **R2 — who may run the operator verbs over the wire.** `status`: any authenticated
  session. `checkpoint`, `advance-time`, `reindex` and R1's verbs: `administer` in the
  session's ceiling, as the admin plane's two control actions ask (DEC-41).
- **R3 — the generator's shape.** `latticedb init --host <dir> [--profile <name>]`: writes
  into the directory a materialized configuration (`config.toml` — the profile as a file,
  so nothing is defaulted silently), the registry, the policy table with one rule per
  enabled listener, an empty identity map, the first subject (password from the tty or
  stdin, never an argument), and — for development, said so in its output — a self-signed
  certificate and key when a TCP listener is asked for; then prints how to start and how
  to connect. `latticedb serve --host <dir>` then needs no profile: it reads the file the
  operator generated. Production brings its own certificate.
- **R4 — a guard's predicate stays a rule key** (F3). The audit tried
  `predicate=attr_cmp(amount,gte,5)`; an inline predicate on a command line would be a
  schema definition inline (P3). What changes: `--help` says "a rule's key", and the
  refusal of a call names the way out (`rule create`).
- **R5 — how the tool is addressed.** One tool, two reach ways, chosen by its flags:
  `--host <dir>` is the embedded mode (library mode, SPEC-02 §1); `--connect "<string>"`
  or the environment variable `LATTICEDB_URL` is the client mode. Given both: a usage
  error naming the two.
- **R6 — the connection string's content** (D1's shape, to be pinned verbatim in DEC-43):
  `latticedb://[user@][host][:port][/database][?key=value…]` and
  `key=value [key=value…]` (`host`, `port`, `dbname`, `user`, `tls`, `tls_ca`, `tls_cert`,
  `tls_key`, `connect_timeout_ms`). A Unix socket is `host=<socket path>` (the URL form
  then has no authority) — PostgreSQL's own way. No default port (no number is invented).
  `tls` is `disable`, `require`, `verify_ca` or `verify_full` — no `prefer`: a silent
  fallback is a silent default (SPEC-02 §10). The library accepts a `password` setting;
  the TOOL never takes it from its command line — a prompt, `LATTICEDB_PASSWORD`, or a
  password file — and refuses the string that carries one.

### Facts the survey established (2026-12-08) — do not re-derive

- **The only client of the wire is test code:** `crates/latticedb/tests/support/harness.rs`
  (1 910 lines; `include!`d by seven test files). Its generic client half is about 990
  lines: `Conn` (387–692: Unix socket / TCP / TLS, framing, timeouts), `Session` (732–988:
  HELLO → PARAMS → AUTH → READY; `request`; credit), the reads (`Answer`, `fetch`,
  `open_column`: 1517–1604), `ScramClient` (1169–1235), RESUME (1294–1385), STARTTLS
  (529–569). Test-only in it: hard-coded fixtures, `expect`/`panic` on every path, a
  deterministic nonce (`test_nonce`), the server name `"localhost"`, credit constants
  (64 frames, 1 MiB), no CANCEL method, no correlation of `request_id`, about 70 tags
  re-declared instead of `control::tags`.
- **`lattice-wire` holds the SERVER's half:** decoders for commands (`CommandDispatch`,
  commands.rs:146–516) and reads (`decode_read`, reads.rs:451), encoders for replies.
  Client-usable today: `Frame::encode`, `TlvMap`, `Capabilities`,
  `client_check_capabilities`, `schema::encode_ops` and `decode_results` (`PlanRow`),
  `TlsStream::connect` (TCP) and `ClientMaterial::client_config`, the `crypto` primitives.
  **To write:** a `Command` → (frame type, TLV) encoder; a `Read` → TLV encoder; typed
  decoders for ERROR (→ `KernelError`), the ACK's fields, NODE_READ, BLOCKERS, HISTORY,
  SCHEMA_READ; Arrow batches → rows; a SCRAM CLIENT with an entropy nonce (the crate has
  the server only); a PEM loader for client material; WATCH_SUB's encoder and EVENT's
  decoder. No type in the crate represents a connection.
- **The tool calls the engine in-process:** `cli/src/session.rs` (`Session { global,
  kernel, window }`); every data verb parses its values against the in-process catalog
  (`session.catalog()`, `value::parse(literal, &ty, catalog)`). A typed catalog decoded
  from SCHEMA_READ is therefore a prerequisite of the client mode.
- **What the wire cannot carry today:** `advance-time` (no frame); `watch --since` (the
  wire is WATCH_SUB and pushed EVENT); `checkpoint` (the admin plane's gRPC only);
  `reindex`, `status` (no frames); `schema bundle install|list` (typed schema state);
  `schema dump` (SCHEMA_READ is carried as Arrow, with no decoder). **Reply fields the
  embedded tool prints and the wire lacks:** the append ACK's `first_k` and `count`; the
  action ACK's `from`, `spawned`, `cancelled` (and the server forces `payload` to none);
  a snapshot's node `epoch` and scalar `lsn`; `read-node`'s `epoch`; a cursor cell's
  `lsn`. **File-based by design, not over the wire:** `verify`, export/import,
  `rebuild-from-snapshot`, `user *` (out of band), `audit *`.
- **What `serve` needs to start:** `databases.toml` with one present database;
  `policies.toml` (`[[rules]]` with `listener`, `database`, `subject`, `source`, `tls`,
  `method`, `scope` — a hand-rolled LINE parser: no inline comments, no multi-line lists;
  written by NO command); `identity.toml` (may be empty; written by no command); optional
  `secrets.toml` (`user create` writes it) and TLS PEM files. On success it prints one
  line: `latticedb {version} serving {keys} on {socket} (SIGINT or SIGTERM stops it)`.
- **The configuration has no defaults by design** (SPEC-02 §10): all 66 keys are required
  of `--config`. `HostConfig` serializes: `toml::to_string(&load_profile(name)?)` is a
  profile dump that no command prints. A missing parent table is reported in its child's
  section (`annotate` / `section_at` in `config/mod.rs:69-90`).
- **Evidence and release:** the tests reach the binaries through `CARGO_BIN_EXE_*`, so
  `cargo test --release` exercises the release builds; `tools/test-evidence/run.py` does
  not have a `--release` yet.

### The tasks, step by step

**T-521 — the auditor's defects** (BACKLOG ED-73…ED-79). F1: a text `snapshot` says how
many cells a vector attribute holds (`cli/src/read.rs:124-199` prints `view.scalars`, the
cells at `k = 0` only). F2: a command prints a profile as TOML (`HostConfig` serializes);
an example configuration ships in the repository; a missing section is reported as that
section (`config/mod.rs:69-90`); `--help` names the way to a valid file. F3: R4. F4:
`--help` and `docs/CLI.md` say plainly that the embedded mode trusts the operating-system
user — `--subject` attributes, it does not authenticate — and that authentication and
grants act on network sessions. F6: the guide documents time travel's bound (the oldest
readable epoch is the retained one). F7: the code is printed once (`lattice-validate`
`rules.rs:268,273` puts `NOT_MONOTONE:` into the reason; `cli/src/app.rs:114` prints
`code: detail`). *Done 2026-12-08 — DEC-47 (SPEC-02 §12.47), ED-73…ED-79 closed in
BACKLOG.* Three findings of the implementation are recorded beside them: the F7 mechanism
doubled `CONTAINMENT` and a GUARD's `SCHEMA` reference too; the example's test found the
file log losing a one-shot's last lines (ED-81, fixed with it); a vector with no cell at
`k = 0` had no snapshot row at all (now listed).

**T-517 — the default manifest generator** (R3). (1) Re-read SPEC-02 §4 (the policy
table), §10, §12.15, §12.26, §12.29. (2) `latticedb init`: the files of R3; every
refusal by name (a directory that is not empty; a key outside the grammar). (3) `serve`
reads `<dir>/config.toml`; `--profile` and `--config` still override it, explicitly.
(4) The DEC in SPEC-02 (§12.46): the generated set and its names. (5) Acceptance on the
binaries: an empty directory → `init` → `serve` → the tool connects — no file written by
hand. (6) Mutations; ledgers.

*Rule-10 re-read, 2026-12-08 — found before any code; decided by the lead agent under
AGENTS rule 14 and recorded in DEC-46:* (a) The acceptance's "the tool connects" cannot
be met by the tool at T-517: its client mode is T-516, which the owner's order places
after T-513, T-514 and T-515. T-517 proves "the listener answers" with the wire client
the repository has — the test harness over the real socket, SCRAM as the first subject,
a schema txn, a write and a read against the real `latticedb serve` binary — and T-516's
own acceptance ("in BOTH modes") closes the tool's half. (b) R3's set needs a first
DATABASE: `serve` refuses a registry with nothing present, and a session with no grant
reads nothing (ACCESS-CONTROL §5.2) — so `init` creates one and, as the trusted host,
makes the first grant (D8: "the first grants are made through it"): a role holding every
scope, granted to the first subject on the database. (c) The generated UDS rule
authenticates by `scram_sha_256`, not `uds_peer`: R3's identity map is empty, so
`uds_peer` would resolve nobody; a TCP rule, when one is asked for, is `scram_sha_256`
under `tls = "require"`. (d) A self-signed certificate needs a generator: `rcgen` —
already in the tree as a dev-dependency for the tests' PKI — becomes a dependency of
the `latticedb` crate (the alternatives: an external `openssl`, or X.509 built by hand
over `ring`). (e) `init`'s names, said in its output and in DEC-46: profile `dev`,
database `demo`, subject `admin`, role `owner`; `--tcp <ip:port>` is how a TCP listener
is asked for (no port is invented).

**T-513 — the connection string** (R6). (1) DEC-43 in SPEC-02: the two forms, the
settings, percent-encoding, the refusals. (2) The parser where T-514's crate will hold
it (the crate may be created here with the parser as its first module). (3) Tests: every
setting; the round trip; every malformed string refused by name; a string with a password
refused BY THE TOOL.

**T-514 — `lattice-client`.** (0) DEC-50 (BACKLOG ED-85, the owner's "B + D - approved!" 2026-12-09): the Kernel remembers the process that opened it and refuses, by a typed error, in any other process; its pid is written into `LOCK` after the lock is taken and a refused open names it; a test forks for real and proves the child is refused and the parent's journal is unchanged. (1) ARCHITECTURE §3 gains the crate (the diagram line is
there, marked T-514); the workspace's layout fence (`tests/tests/skeleton.rs`) lists it;
the dependency fence (`async_free_kernel`) covers it. (2) Move the harness's generic
half: `Conn`, `Session`, the reads, the SCRAM client, RESUME, STARTTLS — every `expect`
becomes an error of the crate's own type. (3) Write what is missing (the list above).
(4) The harness then USES the crate (the tests keep their assertions; the duplicated
client code goes). (5) WPT-1.1 in its full form: one client, library calls, Unix socket,
TCP with TLS — the same replies and the same LSN sequence. (6) The server binary driven
by the crate, no test server in process. (7) Mutations; ledgers.

**T-515 — the wire's completion** (R1, R2, D8). (1) Re-read the registry law (SPEC-02
§12.19, §12.22–§12.23): numbers are assigned there, never guessed. (2) DEC-44: the
control frames and who may send them. (3) DEC-45: the reply fields, additive tags. (4)
The server's arms; the client's encoders and decoders. (5) The registry golden grows with
every number. (6) A session without `administer` is refused by name; with it, answered;
the refusals are journaled as the other authorization decisions are. (7) ED-52's
live-registry half closes — DEC-54 (§12.56) says what the Host's arms do; the reload
trigger (a database the embedded tool registers under a serving Host) stays the admin
plane's. *Done 2026-12-11.*

**For T-516 (the tool as a client), found on T-515's last step:** the embedded `database
list` prints the registry's path (relative) and `database status` and `database create` the
directory they joined (absolute); the wire carries the registry's in all three (DEC-54
(2)). In client mode the tool prints what the wire says; whether the embedded tool's three
verbs are aligned to it is T-516's to decide. The embedded `database create` makes no
grant; one created over the wire is born owned (DEC-54 (5)) — the two modes differ there
on purpose.

**T-516 — the tool as a client** (R5). (1) The typed catalog from SCHEMA_READ, so values
parse as they do in embedded mode. (2) A `Backend` the command modules talk to — the
embedded one is today's code; the client one goes through `lattice-client`. (3) Every
verb; the same text and the same JSON. (4) The acceptance runs twice: `--host <dir>` and
`--connect`. (5) The verbs that stay local say so when used in client mode (a usage
error naming the way: the server's files).

**T-520, T-519 — the session work.** `script -` executes line by line as input arrives.
The shell: a session held open; a live `watch`; `fetch`; `txn` across lines; `.help`.
Line editing: a small dependency or none — decided in T-519 and recorded.

**T-518, T-522, T-523 — the product as a client sees it.** A server image (the server
binary, the tool, an entry point that runs `init` on an empty volume and then `serve`)
and a compose file with the data on a volume. `run.py --release`. The kit builder makes
the launch-and-connect kit. Every example run before it is written down.

## Traceability checklists

- SPEC-01: SGT-1…17 → T-102–T-104, T-112, T-201–T-209, T-313, T-317, T-318, T-312
- SPEC-02: WPT-1…11 → T-301–T-309, T-313, T-314, T-319, T-320, T-401–T-402, T-311–T-312; WPT-1.1 in its full form → T-514; the tool's acceptance in both modes → T-516
- SPEC-03: SFT-1…8 → T-105–T-110, T-208, T-313, T-501–T-502, T-506; T-407 (SFT-6.3, the export's half)
- SPEC-04: MCT-1…8 → T-312, T-403–T-404, T-505

## Spec test coverage audit (2026-11-28)

> Method: every test ID defined in the frozen specs was matched against the repo —
> by-ID test function names and ID mentions. **Untested** = no test anywhere carries the
> ID or asserts its expected outcome. Binding test levels are unchanged. This is the
> punch list behind "tested and fixed before anything external is wired" (MANIFEST §10).

- **Untested, kernel — closed by T-313/T-317/T-318:**
  SPEC-01 SGT-4.1, 4.2, 4.3, 5.2, 5.4, 6.1, 6.3, 6.4, 7.1, 7.3, 12.1, 12.2,
  13.1, 13.4, 14.1, 14.2, 14.3, 15.1, 15.2, 16.4, 16.5 (21 IDs; indices → T-315);
  SPEC-02 WPT-7.5 (T-307 ran "core forms" against a fake engine).
  **Closed by T-313 at kernel level:** SGT-1.1, 3.3, 9.2, 9.5; WPT-5.1 (parallel
  variant), 5.2, 7.1, 7.3, 7.4.
  **Closed by T-315 at kernel level:** SGT-12.1; SGT-12.2 (in its DEC-09 form — the
  original "corrupt index bytes" has no object in v1); SGT-6.1 (the aligned READ form —
  the write-side form stays with T-317).
- **Untested, need the listener — closed by T-319/T-320:**
  WPT-1.1, 5.3, 5.5, 5.6, 10.1, 10.2.
- **Untested, admin plane — closed by T-401:** WPT-1.2, 11.1, 11.2.
- **SFT-6.3 at the integration level — its export's half closed by T-407**
  (`database export` → `database import` on the real binary, the sealed segments
  present and importable, the restore opened under SPEC-03 §8 and verified); its
  retention half is ED-16's, T-503's (M5).
- **Untested, hardening — closed by M5:** SFT-7.1–7.4 (T-501), SFT-8.1–8.3 (T-506).
  SFT-4.3 (zone pushdown) was here as "mention only"; closed at kernel level by T-314.
- **Codec/unit level only while the binding level is integration (ED-12 → T-320):**
  WPT-2.1–2.3, 4.1–4.3, 5.1–5.2, 6.1–6.2, 7.x, 8.1–8.4, 9.1, 9.3, 10.3, 10.6.
- **Carried by tests not named after the ID — Supervisor verifies at the gate:**
  SGT-1.2, 3.1, 3.2, 3.4, 5.1, 5.3, 7.2, 7.3, 11.1, 13.3, 15.3, 16.2; WPT-4.4, 5.4.
- **Hygiene:** `sft_8_4_runtime_backward_prohibition` renamed to
  `sgt_8_4_runtime_backward_prohibition` (T-313) — SFT-8.4 does not exist.

## T-313 delivery notes (2026-11-28)

**Law:** one mutation primitive. `plan(command) → records` validates read-only;
`apply(record, lsn)` serves BOTH live execution and journal replay, so live = replay by
construction. Write path: plan → journal (`BEGIN` + records + `COMMIT`, one call) → apply
→ quiesce → publish events → sync. A failure after the journal write poisons the kernel.
Module docs: `crates/lattice-tx/src/{state,kernel,handle,records}.rs`.

**Delivered:** `lattice-tx` rebuilt as the kernel — `error` (one code registry; the wire
crate re-exports it), `records` (durable layouts, golden-tested), `command` (typed
commands every surface builds), `state` (EngineState: R2/R3/R6/R7/R12 + state locks +
action checks), `kernel` (create/open/recover/checkpoint/close, write path, explicit
txns, watch emission), `handle` (sequencer thread + writer pool). The in-memory fact path
(`gate`/`sequencer`/`writer`) is removed; T-310's tests are ported to the durable kernel.

**Defects found in earlier crates by the kernel tests, fixed here (BACKLOG):** core value
codec decoded I64/F64/Timestamp/Duration as 0, panicked on NodeRef, skipped 16 bytes past
Decimal (ED-21); part builder encoded its LSN column with the value codec, so no default
chain could build (ED-22); empty op-log replay committed a phantom schema txn (ED-23);
lock table read a poisoned mutex as "nothing held" (ED-24); node-type codes and attr ids
were not lineage-stable across a restart (ED-14).

**Not in T-313 (decided, recorded):** the timer path — logical time has no journal record
(SQ-09); state-lock refusals map to `FORBIDDEN` pending a code decision (SQ-10); guard
params are rebuilt from the journal at open because the snapshot format cannot hold them
(ED-15).

## T-314 delivery notes (2026-11-28)

**Model.** Reads run between committed units on the sequencer thread, so a read sees
exactly one epoch — never a torn mix (WPT-8.1). The epoch marker is the COMMIT LSN of
the last unit the read saw. Cursors read COLUMNAR DATA from the parts ⊕ the staging tail
(cells written since the last checkpoint); a run excluded by liveness, selection, the run
directory or the zone maps is never decoded, and each node's cells are decoded once per
cursor whatever the page size. The engine keeps its own in-memory cell store for
predicates; "cursor == engine store" is a tested invariant in every layer state (tail
only, parts only, both, reopened). `at_epoch` is a time-travel read: a throwaway state is
rebuilt read-only from the retained snapshot + parts + journal prefix (WPT-8.2).

**API.** `lattice_tx::{Read, ReadReply}` — `Snapshot{graph?, subtree?, at_epoch?}`,
`NodeRead`, `CursorOpen{attr, selector, filter}` / `CursorFetch{cursor, budget{rows,
bytes}}` / `CursorClose`, `Blockers`, `History{node, range}`. `Kernel::read(session, ..)`
honours a session's explicit txn (read-your-writes). `KernelOptions` carries the limits,
the cursor idle ttl and a Host-injected clock (ephemeral session state only — P8 keeps
wall-clock out of predicates and stored bytes).

**Defects the read tests caught in the read path itself, fixed before commit:** a paged
cursor re-emitted its first page forever (the reader never sought past the resume point);
staged-only nodes bypassed node selection; part cells of I64 storage were not re-typed
(`node_ref`/`timestamp`/`duration`); an upper-bound typo in the value filter.

**Not in T-314 (decided, recorded in BACKLOG):** reads are serialized with writes, not
lock-free (ED-26); no `order` parameter and single-column cursors (ED-27); parts are read
into a cache, not mmap'd, and a cursor is not a snapshot across fetches (ED-28);
`CURSOR_EXPIRED` has no registered code — mapped to `NOT_FOUND` + hint (SQ-11); cursor
selectors scan the column — index-backed selection is T-315; the `shared_key` cursor
(the key-aligned cursor, `docs/MODEL.md` §5) waits for SQ-13's parameters; the engine holds
every cell in memory (SQ-12).

## T-315 delivery notes (2026-11-29)

**Indices.** An IndexDef view is derived state under the same law as everything else:
`lattice_tx::index` materializes each declared IndexDef as a node set; every mutation on
the one `apply` path marks the node it touched, `end_unit` re-derives exactly those
nodes' membership, and a full rebuild (at open after the cells load, after every schema
txn, or on request — `Kernel::rebuild_indices`) is the same rule applied to every node.
So "rebuild source = journal" is by construction and the replay oracle covers the views:
the state digest includes them. One membership rule, three kinds — `by_state` (state code
→ nodes), `attr_presence` (≥ 1 cell), `set_presence` (effective sets: own or inherited,
`docs/MODEL.md` §5). A selector is served from a view when one is declared for it and by
scan otherwise; `Selection::{Index, Scan}` and `Kernel::index_stats` say which path
answered, and the tests assert both paths give the same nodes. Not persisted (ED-32).

**`shared_key` cursor.** `Read::SharedCursorOpen {key_type, attrs, scope, filter}` →
`ReadReply::AlignedBatch {schema, rows: {node, k, cells: [Some(cell) | absent]}}` through
the same `CursorFetch` / `CursorClose` as every cursor. One `ColumnReader` per
(attribute, graph); the least node among the readers is the next in ONE `(node_id, k)`
sequence across graphs. Each node's runs are decoded once per cursor whatever the page
size; value-filtered columns are read first and decide whether the other columns' runs
are decoded at all; `k` ranges and value ranges push down to the run directory and the
zone maps. The single-attribute cursor of T-314 is its one-column case — tested equal
(cells, LSNs, filters, page sizes, every layer state).

**Readings recorded, not guessed** (`docs/MODEL.md` §5, all [D] with reasoning; owner
review welcome): default columns = the union of effective vector attributes, key order;
row set = every `k` some selected vector has; the filter is T-314's cursor filter per
column; `set_presence` counts inherited sets; the scope only narrows.

**Rule-10 findings** (BACKLOG): SQ-53 — "index bytes" of SGT-12.2 have no home in
SPEC-03; SQ-33 — the kernel shapes are pinned, Arrow types / `window` are the owner's;
ED-33 — T-314's column cursor read staged cells once per graph (fixed here, regression
test verified by mutation); ED-34 — a GUARD armed after its condition holds waits.

**Follow-ups (2026-11-29, owner-approved research pass; one commit each):** DEC-09 —
SGT-12.2 reworded to the derived-view fact (SQ-53 closed; `kernel.index_rebuilt` logged);
DEC-10 + ED-34 fix — a GUARD / MIRROR is evaluated when the edge is asserted and on every
later input change (`guard_arming.rs`, 5 tests); ED-33 — every cursor is one set of aligned
columns read by ONE lazy reader per stream whose state lives in the cursor: column cursors
are in the same `(node_id, k)` sequence as `shared_key`, nothing is re-read per fetch
(`cursor_readers.rs`, 3 tests); ED-35 — grant / revoke-only schema txns skip the IndexDef
rebuild; DEC-13 / DEC-14 (SPEC-02 §12.13–14) — read shapes and the cursor-kernel
parameter; T-321 opened. Before DEC-09 the corrupt-bytes half of SGT-12.2 was open.

**Testing note.** Both suites were mutation-checked: 21 deliberate breaks of the index
maintenance, the merge, the filters, the pushdown and the scope logic each fail at least
one test; sources restored byte-identical afterwards. One check caught a weak test: the
two-graph regression compared sets and hid the very duplicates it exists to catch.

## T-322 delivery notes (2026-11-30)

**A Host is a directory.** `<host>/<key>/` is one database (SPEC-03 §1 layout);
`<host>/databases.toml` is the registry — a HOST file, so SPEC-03 §2's "the only
mutable file" stays true inside every database. The registry is the id authority:
`database_id` comes from `next_database_id`, which never reissues. Registry text is a
pure function of its content (BTreeMap order, header first) and is replaced by write →
fsync → atomic rename → fsync directory; bytes that are not a well-formed registry
never load (reversed bytes, an id not below the counter, a path that leaves the Host,
an unknown field — all refused by name, never repaired).

**Order of the two mutations.** `CREATE DATABASE` reserves the id (registry write),
creates the directory, registers it: a crash can leave an UNREGISTERED directory and a
burned id — never a registered database that does not exist. `DROP DATABASE`
unregisters first and removes the directory second, holding the database's own writer
lock meanwhile. A database open in another writer is refused by name, not dropped.

**One writer per database (ED-37, fixed).** Before T-322 nothing stopped a second
process from opening a database: two writers would interleave frames with duplicate
LSNs, which recovery refuses by design. The kernel now holds an exclusive advisory lock
on `<db_dir>/LOCK` from create / open to close (`TxError::DatabaseLocked`); a crashed
writer's lock dies with its file descriptor.

**Two races the concurrency test caught in `Host::open`** (both fixed, then 0 failures
in 300 runs): it garbage-collected `databases.toml.tmp` without the Host lock — deleting
a temporary another process was writing — and its "registry absent? → scan for foreign
content" was check-then-act, so a scan could see a database directory a concurrent
FIRST create had just registered. Opening now changes nothing on disk; the stale
temporary is collected under the lock and a scan that finds content re-checks for the
registry once.

**The CLI (`docs/CLI.md`).** `latticedb-cli [GLOBAL] database create|list|drop|status`,
text and JSON Lines, exit 0/1/2/3 (SPEC-02 §12.16). One grammar module shared by command
lines and script lines, golden-tested (SQ-55). The host config is explicit (`--profile`
or `--config`): every kernel tunable comes from it, and a default profile would be a
silent default.

**Config completion, landed on the way (the CLI is its first consumer — ED-36).** 40 →
53 parameters: the kernel limits (`storage.journal_max_segment_bytes`,
`storage.journal_max_record_bytes`, `storage.reader_grace_s`,
`engine.watch_buffer_events`, `engine.node_read_preview_cells`), the checkpoint trigger
(`storage.checkpoint_journal_bytes`), the codec parameters (`storage.zstd_level`,
`storage.zstd_min_part_bytes`), the cursor window (`network.cursor_window_rows|bytes`)
and the log destination (`observability.log_dest|log_format|log_rotation`).
`latticedb::kernel_options` is the one `HostConfig → KernelOptions` mapping. The
trigger and the codec parameters are registered and validated; their readers land with
the next T-316 commits.

## T-316 delivery notes (2026-11-30)

**The CLI is the first consumer of the host config** (ED-36): 40 → 53 parameters, every
kernel tunable in the six SPEC-02 §10 groups (SPEC-03 §9.13), `latticedb::kernel_options`
the one `HostConfig → KernelOptions`, `HostConfig::logging_config` the subscriber.

**Automatic checkpoint** (SPEC-03 §9.13): after each committed unit, journal bytes since
the last checkpoint above `storage.checkpoint_journal_bytes` → a synchronous checkpoint
on the sequencer; a failing one is logged (`kernel.checkpoint_failed`), counted and
retried — never the command's error. The measure is a function of the journal alone:
identical workloads checkpoint at identical LSNs, and the placement changes the storage
layout, never the state (`checkpoint_trigger.rs`).

**The codec default chain** (SPEC-03 §5 as §9.14 reads it): zstd over the data section's
64 KiB blocks, decided after the value stage from `storage.zstd_min_part_bytes` /
`zstd_level`; the value codec follows the attribute's KIND (Timestamp / Duration →
delta-of-delta); an `AttributeDef` override pins the whole chain. ED-09 closed — the
feature-on path had never compiled or run (ED-09 entry). The whole kernel suite runs
through framed parts.

**Subjects** (SPEC-02 §12.15): `lattice-wire::secrets` — TOML, mode 0600, atomic
replace, the PostgreSQL / libpq verifier string, a golden cross-checked against an
independent PBKDF2; `user create|passwd|drop|list`, passwords from the tty or stdin
only, three `security.*` audit events, `drop` refused `HAS_DEPENDENTS` while a grant
exists.

**The command registry** (SPEC-02 §12.16, `docs/CLI.md`): every §7 write, every §8 read
and the §9 watch, `schema plan|apply|bundle|dump`, the ops, and a script mode with
`txn`. One grammar module shared by command lines and script lines (SQ-55,
golden-tested); values are parsed against the attribute's declared type and render back
as literals. Two findings the acceptance pass fixed: string cells inside `--rows` kept
their quotes (a cell of a row is not tokenized on its own — unquoted like a record
field), and a script that failed midway lost the output of the lines that ran.

**`verify`** is replay identity on two fresh copies (SPEC-03 D2) — it first wrongly
reused `latticedb::smoke::verify`, which is the M1 exit smoke hard-wired to its own
workload. **`schema plan` numbers steps, not lines** (a set is two — SQ-56); plan and
commit agree (SGT-16.3). The Host binary takes `latticedb config validate|autodetect`.

**Open, recorded, not absorbed:** an unknown `--codec` name is accepted at schema
commit and refused when a part is written (T-317 validates names at commit); DEC-06's
`required` / `write_scope` have no flags on `attr create` until T-317 gives them
semantics; `schema dump` prints rules with `{:?}` until a predicate renderer is worth
its bytes.

## T-317 delivery notes (2026-11-30, first part)

**What was missing.** Of the task's eleven spec test ids only three were named
by any test, and the kernel looked at live data for exactly one schema op
(`DropGraph`). The schema layer checked catalog references — rules, transitions,
indices — but nothing looked at cells or nodes: an enum value a cell still
held, a record field a cell still held, or a state a node still sat in could be
removed. Now `R13_IN_USE`, with the drain discipline asked first.

**Deprecation means something.** The spec gives "deprecate → drain → remove"
and "tightening binds future writes only" but not the first step's effect.
Read `[D]` (BACKLOG, MODEL §6): new use is refused, existing data untouched. Two
mutation checks confirm the tests see it.

**DEC-07 / DEC-08.** `DeprecateAttribute`, `RemoveAttribute`, `AlterNodeType`
in the schema layer and the op-log (tags appended, 29–31: a catalog blob from
an earlier alpha decodes with no deprecated attributes), in the kernel (live
cells block removal and detachment — on child types too, they inherit the set),
and in the CLI grammar. Finding: an attribute that ever joined a set can never
be removed in v1 — no op edits a set's members and no command deletes a cell
(SQ-58).

**What the tests taught about the model.** Every comparison predicate needs an
attribute with declared `monotonicity` (SGT-13.2 is enforced at rule creation);
a grant is a schema txn and costs an epoch (SPEC-01 §14/§16); ops inside one
schema txn are checked in order, so a rule goes before the enum value it names.

**Not yet:** DEC-06's `required` / `default` / `payload_type` and the
`write_scope` vocabulary at commit, SGT-5.2, journal time (SPEC-03 §9.12) with
the timer path, ED-17 (spawn containment), ED-19 (state-code lineage), SQ-10.

## Model errata (2026-11-28, after the owner's review)

A re-read of the whole contract with the architect's hat (`docs/MODEL.md`, now required
reading — AGENTS rules 10 and 11) found two concepts that had been implemented from
their names:

- **Row append used one `k` counter per table set.** The contract's counter is per node:
  one key axis per node (SPEC-01 §6, §18.1). Fixed in T-313's code; fixture gained a
  second table set; test `one_key_axis_per_node_spans_every_table_set` (ED-29).
- **`shared_key` was implemented as "nodes whose scalar attribute equals a value".** It
  is the key-aligned cursor over the vectors that share a node key. The wrong selector is
  removed from the kernel; the right cursor is T-315 work and waits for SQ-13's
  parameters (ED-30).

Open points the re-read surfaced: SQ-14 (first `k` of a vector axis), SQ-15 (point
append at `k == current_max`), SQ-16 (unit of the global epoch marker).

## Gap audit (2026-11-28, owner-mandated: every gap from M1 to M5)

The owner asked for every gap that could stop work for a decision, so that they are
closed up front. Result: **39 open decisions**, listed as a queue at the top of BACKLOG's
"Spec questions" section (SQ-01…SQ-43), each ordered by the milestone it blocks and each
with a recommendation. Two of them are defects to fix regardless of the decision:

- **SQ-23** — the journal frame cap is enforced only on recovery; a record over the cap
  is written and then unreadable.
- **SQ-24** — `DropGraph` ignores live nodes.
- **SQ-17** — a record field's position is taken from its key's trailing digits.

Also corrected in the same pass: `docs/MODEL.md` no longer describes a node as a table —
the relational words are an analogy for `k` only; a scalar is one value stored, internally,
as the k = 0 cell of its attribute.

Work continues on what is already decided while the queue is worked through.

## Logging (2026-11-28) — delivered alongside the gap audit

ARCHITECTURE §12.1 (DEC in MANIFEST §10) defines logging; it is implemented:
`latticedb::logging` owns the one process subscriber (`tracing`, JSON lines by default,
RFC 3339 UTC, `observability.log_level` applied live, `latticedb::security` audit channel
with an `info` floor, stderr or rotating file). Events exist where the contract asks for
them today: `kernel.created/opened/checkpoint/poisoned`, `storage.torn_tail_dropped`,
`security.auth_failed/auth_succeeded/cooldown_active/auth_refused_cooldown`. Tests:
`latticedb` `logging.rs`, `lattice-tx` `kernel_recovery.rs` (torn tail),
`lattice-wire` `security_log.rs` (audit channel + no-secrets law). Remaining: ED-31.

### Queue progress (2026-11-28)

Decided and recorded (SPEC-01 §19 DEC-02…06, SPEC-03 §9.10–11, SPEC-02 §12.10–11): SQ-11,
14, 15, 16, 17, 18 (in principle), 19 (in principle), 20 (in principle), 23, 24, 28, 29, 42.
Fixed with tests: SQ-17 (record field position), SQ-23 (journal record limit on write +
`journal_max_record_bytes`), SQ-24 (`DropGraph` with live nodes). Logging delivered
(ARCHITECTURE §12.1). Implementation of DEC-06 is scheduled in T-317 / T-318.

