# STATE — session handoff (volatile; durable rules live in AGENTS.md)

> Updated: 2026-11-29 · Read this first after any restart, then continue from "Next".

> **READ FIRST — ENGLISH ONLY (AGENTS.md rule 8, owner-mandated, strict, whole project).**
> Every reply to the owner is in English, ALWAYS — even when the owner writes in Russian.
> The previous session broke this four times in a row by mirroring the owner's language and
> was restarted for it. Check the language of every reply before sending it. No exceptions,
> no "for this session": the rule is binding on every agent and every session.

## Where we are

M0–M2 tagged. M3 in progress under the re-cut order (MANIFEST §10 "Sequence re-cut",
2026-11-28): core first, then listeners, external surfaces last.

- **T-313 kernel assembly — `review`** (committed `04342fd`, pushed).
- **T-314 kernel read path — `review`** (committed and pushed after T-313).
- **T-315 indices + `shared_key` cursor — `review`, COMMITTED through `15d9939`, not pushed** (owner
  approved the research pass on 2026-11-29):
  - `93ac4e0` T-315 as delivered (IndexDef views, `shared_key`, ED-33a fix).
  - `d145317` DEC-09 (SGT-12.2 reworded; `kernel.index_rebuilt`) + DEC-10 (GUARD/MIRROR
    evaluated at assertion and on every later input change — ED-34 fixed).
  - `ce16c5f` one lazy reader per cursor: column cursors ride the `(node_id, k)` reader,
    reader STATE lives in the cursor, a checkpoint re-seeks by binary search (ED-33).
  - `ac3dfe8` + `b6e765a` grant/revoke-only schema txns skip the IndexDef rebuild (ED-35).
  - `1765cfd` DEC-13/14 (SPEC-02 §12.13–14: read shapes, cursor kernels), T-321 opened
    between T-318 and T-319.
  - `c071813` AGENTS.md rule 8 made strict and project-wide (English only).
  Whole workspace at `b6e765a`: **303 tests green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets -- -D warnings` clean.**
  Tests: `lattice-tx` kernel_indices (8), shared_key_cursor (8), cursor_readers (3),
  guard_arming (5).

All three tasks wait for the Supervisor (deferred to the V1 gate).

**Session lessons (2026-11-29, the hard way):** `timeout` takes SECONDS — never give a
check more than it needs, and never pipe a long run through `rg | head` (nothing shows
until the end). Every test drain loop is bounded now (a regression fails, it does not
hang). A mutation that hangs a test IS a caught mutation — record it, do not re-run it.
Gate a commit on clippy's exit status explicitly (`; rc=$?; if …`), not on a pipeline.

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

## Next (in order = TASKS.md M3 ID order, one exception)

1. **T-316 full CLI** (`latticedb-cli`, library mode) — rule-10 re-read first: ARCH §2,
   §13; SPEC-02 §7–§10; SPEC-01 §16–§17; SPEC-03 §7. Its open queue rows need the owner's
   decision before the parts they govern are built (researched recommendations next):
   SQ-26 (checkpoint / merge policy), SQ-25 (zstd ON), SQ-22 (who creates subjects),
   SQ-31 (CLI command set and output). ED-31 asks for `observability.log_dest` /
   `log_format` in the config registry; SQ-33 adds the two `network` cursor-window
   parameters (page rows / bytes). The CLI maps onto `lattice_tx::{Command, Read}` —
   every cursor kind is `(node_id, k)`-ordered and shares one reader.
2. T-317 / T-318 kernel semantics completion (DEC-06, DEC-07/08, journal time SPEC-03
   §9.12; T-317's lag path must honour DEC-10's arming rule) → **T-321 cursor kernels**
   (SPEC-02 §12.14) → T-319 listeners (wire re-pointed onto the kernel: `Selection`,
   `AlignedBatch`, `window` / `budget` per §12.13) → T-320 WPT pass.
3. Later: T-406 Arrow payloads per §12.13; T-501 the per-op IndexDef rebuild with
   evidence; BL-03 (a persisted index image) only if its trigger fires.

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
  `git@github.com:latticedb-io/latticedb.git`; `origin/main` = `7e5feaf`; `main` is 10
  commits AHEAD of it at `15d9939` (T-315 + its follow-ups, DEC-13/14, AGENTS rule 8) —
  all committed, NOT pushed. Push only when the owner asks.
- `~/dev/sdk-kotlin` does not exist; `gh` is logged out (the owner creates remotes).
- JDK 21 + 25 installed; Gradle 9.9.2 cached in `~/.gradle/wrapper/dists`; no
  `gradle`/`mvn`/`kotlinc` on PATH.
- Roles: owner + lead agent = architect pair; lead agent = engineer + QA; Supervisor =
  separate sessions, review-only (deferred to the V1 gate so far).

## DoD reminder (per AGENTS.md)

spec refs cited → acceptance tests green → Supervisor sign-off → TASKS.md updated →
no unplanned features. Every test is functional (data/state assertions), never "exit 0".
