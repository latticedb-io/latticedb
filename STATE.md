# STATE — session handoff (volatile; durable rules live in AGENTS.md)

> Updated: 2026-11-29 · Read this first after any restart, then continue from "Next".

## Where we are

M0–M2 tagged. M3 in progress under the re-cut order (MANIFEST §10 "Sequence re-cut",
2026-11-28): core first, then listeners, external surfaces last.

- **T-313 kernel assembly — `review`** (committed `04342fd`, pushed).
- **T-314 kernel read path — `review`** (committed and pushed after T-313; see
  `git log`). The database now reads as well as it writes in library mode:
  snapshot / time travel / node read / cursors over parts ⊕ staging / blockers /
  history.
- **T-315 indices + `shared_key` cursor — `review` (2026-11-29, committed; the owner
  approved the research-pass proposals — follow-ups land as their own commits).** Declared
  IndexDef views are maintained by the mutation path and served to `by_state` /
  `attr_presence` / `set_presence` selectors (scan as fallback, same answer); the
  key-aligned cursor `Read::SharedCursorOpen` spans several nodes sharing a KeyType and
  several vectors at once. Whole workspace: **294 tests green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets -- -D warnings` clean.**

All three wait for the Supervisor (deferred to the V1 gate).

**Model re-read (owner-mandated, 2026-11-28):** `docs/MODEL.md` is required reading
(AGENTS rules 10, 11: a name is not a definition; [S]/[D]/[O] labels; guess audit §11).
Fixed two name-based guesses (ED-29 row-append key axis, ED-30 `shared_key`). Second
pass after the owner's review: a node is NOT a table — relational words are an analogy
for `k`; a scalar is one value stored internally as the k = 0 cell. Full gap audit M1–M5:
39 open decisions queued in BACKLOG (TASKS.md "Gap audit").

## Decided this session (2026-11-28)

- **T-311 toolchain (owner):** Gradle Kotlin DSL · JDK 21 LTS · coroutines-first ·
  JUnit 5 + kotlin-test. Valid whenever the SDK (now M4) is scheduled.
- **Working rule (owner):** re-read MANIFEST / ARCHITECTURE / specs before every task
  and refine the live docs → AGENTS.md rule 10.
- **Sequence (owner):** workable DB core + full CLI first → listeners → external
  surfaces last (SDK, MCP, gRPC admin, REST/WS, SPA, pooler).

## Decisions — the queue (BACKLOG "Spec questions")

The owner gave a blanket go-ahead on the decision queue (2026-11-28). Rows 1–8, 12–15, 24
(logging half), 30 are DECIDED and recorded as DECs: SPEC-01 §19 DEC-02…DEC-06, SPEC-03
§9.10–9.11, SPEC-02 §12.10–12.11. Implemented and tested: SQ-17, SQ-23, SQ-24 (defects);
logging (ARCHITECTURE §12.1). Decided but NOT yet implemented: DEC-06 (`required`,
`default`, `write_scope`, `payload_type` → T-317/T-318).
Decided since (owner's go-ahead on items 1–4): SQ-01 (DEC-07), SQ-02 (DEC-08),
SQ-09/27 (SPEC-03 §9.12 — `ADVANCE_TIME` + timer actions), SQ-13 (SPEC-02 §12.12 —
`shared_key` spans several nodes). SQ-43 DECIDED (owner): the numbers stand, as config with defaults. Cuts are allowed on the composition axis only (SQ-46, decided). Six RESEARCH tasks before M6 — R-1..R-6 in `docs/SHARDING.md` §7.2 — each must end as an options paper + recommendation; the owner wants researched recommendations, not open questions.
Sharding: research + plan in `docs/SHARDING.md` (M6 planned, not scheduled; new
SQ-44…SQ-52; readiness seams listed in its §6 — none is a feature).
Still open: SQ-53 (new, T-315 — where persisted index bytes would live; recommendation:
nowhere in v1, ED-32), SQ-33's Arrow half (field types, `window` — the kernel shapes are
pinned), SQ-43 numbers, SQ-12 (memory model), SQ-26, SQ-25, SQ-22, SQ-21 (AUTHZ
record), SQ-31, SQ-07, SQ-32–33, SQ-04/05/10, and the M4/M5 rows.
The next session reads the queue top-down and keeps deciding; every DEC goes into its SQ
entry + the owning spec + `docs/MODEL.md`.

## Next (in order = TASKS.md M3 ID order)

1. **T-316 full CLI** (`latticedb-cli`, library mode) — rule-10 re-read first: ARCH §2,
   §13; SPEC-02 §7–§10; SPEC-01 §16–§17; SPEC-03 §7; SQ-26 (checkpoint policy), SQ-25
   (zstd ON), SQ-22 (subjects), SQ-31 (CLI command set) are its open queue rows; ED-31
   asks for `observability.log_dest` / `log_format` in the config registry. The CLI maps
   onto `lattice_tx::{Command, Read}` — including `Read::SharedCursorOpen`.
2. T-317 / T-318 kernel semantics completion (incl. DEC-06, the schema ops DEC-07/08,
   journal time SPEC-03 §9.12, ED-34 GUARD-at-link) → T-319 listeners (re-points the
   wire cursor kinds onto the kernel: `Selection`, `AlignedBatch`) → T-320 WPT pass.

## T-315 notes (for whoever reviews or continues)

**Indices** (`crates/lattice-tx/src/index.rs`): one membership rule (`IndexStore::refresh`
per node), two triggers — `EngineState` marks touched nodes on its one mutation path and
`end_unit` refreshes them; `rebuild` is the same rule over every node, run at open (in
`load()`, after parts → cells), after every applied schema txn (`apply_schema_ops`) and on
request (`Kernel::rebuild_indices`). The state digest (`tests/common::digest`) includes
the views, so the replay oracle covers them. `select_nodes_from` returns
`Selection::{Index, Scan, EveryLive}`; `Kernel::index_stats` counts the two paths.
Not persisted (ED-32) — SGT-12.2's corrupt-bytes half is open until SQ-53 is decided.

**`shared_key` cursor** (`kernel.rs`: `shared_cursor_open`, `plan_shared`,
`next_aligned_node`, `stream_aligned`): `Cursor` is now `{session, body: Column |
Aligned, last_touch_us}`; `ColumnReader::new` takes `arrays` + `graph` (ED-33 fix) and
has `peek_node`. Two-phase read per node: value-filtered columns first, then the rest
only if the node has a row. The [D] readings (default columns, row set, filter form,
inherited sets, scope narrows) are in `docs/MODEL.md` §5 and SQ-13 — the owner may
overturn any of them; each is one place in `plan_shared` / `index.rs`.

**Tests:** `lattice-tx` `kernel_indices.rs` (6) + `shared_key_cursor.rs` (8). Both were
mutation-checked (21 breaks, each caught); when re-running such a check under zsh remember
it does not word-split `$VAR` commands.

## T-313 notes (for whoever reviews or continues)

**Law of the assembly:** one mutation primitive. `EngineState::plan(command) → records`
validates read-only; `EngineState::apply(record, lsn)` serves BOTH live execution and
journal replay. Write path in `Kernel::commit_unit`: plan → journal (`BEGIN` + records +
`COMMIT` in one `JournalWriter::write_txn`) → apply each record with its own LSN →
quiesce → publish events → sync. Any failure after the journal write poisons the kernel.

**Explicit txn (SPEC-02 §5):** `begin_txn(session)` clones the engine state into a
scratch; the session's commands are planned+applied on the scratch and buffered; a
failing command aborts the txn (WPT-5.2); `commit_txn` journals + applies the buffered
records on live, refused `ORDER_CONFLICT` if live moved meanwhile. One per database (ED-25).

**Record payloads:** `lattice_tx::records` (golden-tested in `records_golden.rs`);
types/attrs/transitions/graphs by KEY; engine-authored spawn vertices follow the ACTION
as `ADD_VERTEX{author=engine}`.

**Where things live:** `crates/lattice-tx/src/{error,records,command,state,kernel,handle,lock}.rs`.
The legacy in-memory fact path (`gate.rs`, `sequencer.rs`, `writer.rs`) is deleted.
Tests: `crates/lattice-tx/tests/{kernel_write_path,kernel_recovery,records_golden,
parallel_confluence}.rs` + `tests/common/mod.rs` (fixture catalog, `digest(state)`).
Seam tests: engine `kernel_seams.rs`, validate `type_conformance.rs`, schema `lineage.rs`,
storage `storage_seams.rs` + `part_default_chains.rs`, core `value_codec.rs` unit tests.

**Defects fixed in earlier crates (details in BACKLOG):** ED-14 lineage of ids/codes,
ED-21 core value codec, ED-22 part LSN column, ED-23 empty op-log replay, ED-24 lock
table poison handling.

**Known gaps, decided not absorbed:** timer path (SQ-09); guard params rebuilt from the
journal at open because the snapshot format cannot hold them (ED-15); journal horizon
never advances (ED-16); wire command layer still placeholder-grade until T-319 (ED-18).

## Environment facts

- Repo `/home/sergey/dev/latticedb`, remote `origin` = SSH
  `git@github.com:latticedb-io/latticedb.git`; `main` == `origin/main` at `7e5feaf`
  (everything after is uncommitted: T-315).
- `~/dev/sdk-kotlin` does not exist; `gh` is logged out (the owner creates remotes).
- JDK 21 + 25 installed; Gradle 9.9.2 cached in `~/.gradle/wrapper/dists`; no
  `gradle`/`mvn`/`kotlinc` on PATH.
- Roles: owner + lead agent = architect pair; lead agent = engineer + QA; Supervisor =
  separate sessions, review-only (deferred to the V1 gate so far).

## DoD reminder (per AGENTS.md)

spec refs cited → acceptance tests green → Supervisor sign-off → TASKS.md updated →
no unplanned features. Every test is functional (data/state assertions), never "exit 0".
