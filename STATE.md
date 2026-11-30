# STATE — session handoff (volatile; durable rules live in AGENTS.md)

> Updated: 2026-11-30 · Read this first after any restart, then continue from "Next".

> **READ FIRST — ENGLISH ONLY (AGENTS.md rule 8, owner-mandated, strict, whole project).**
> Every reply to the owner is in English, ALWAYS — even when the owner writes in Russian.
> The previous session broke this four times in a row by mirroring the owner's language and
> was restarted for it. Check the language of every reply before sending it. No exceptions,
> no "for this session": the rule is binding on every agent and every session.

## Where we are

M0–M2 tagged. M3 in progress under the re-cut order (MANIFEST §10 "Sequence re-cut",
2026-11-28): core first, then listeners, external surfaces last. Second exception
(2026-11-29): **T-322 runs before T-316**.

- **T-313, T-314, T-315 — `review`**, committed and PUSHED (origin/main was 10 behind;
  pushed 2026-11-30 with the DEC commit).
- **T-316 rule-10 re-read — done** (BACKLOG SQ-07/22/25/26/31/55 researched; ED-36/37
  recorded). Owner decided all six 2026-11-29: DECs in SPEC-03 §9.13–14, SPEC-02
  §12.15–16, ARCH §4 + §12.1, MANIFEST §10, `docs/MODEL.md`; T-322 opened.
- **T-322 Host database registry — `review`**: kernel single-writer lock
  (`<db_dir>/LOCK`, ED-37), `latticedb::host` (`databases.toml`, ids never reissued,
  Host lock), `latticedb-cli` skeleton + `database create|list|drop|status`
  (`docs/CLI.md`). Tests: `single_writer` (4), `host_registry` (9), `database_cli` (4),
  `grammar_golden` (9).
- **T-316 full CLI — in progress.** Landed: the config completion (40 → 53 parameters;
  `HostConfig → KernelOptions`; WPT-10.3 in kernel form). Remaining, in order:
  (1) journal-bytes checkpoint trigger in the kernel; (2) the codec default chain with
  zstd on (owner: inside T-316); (3) the secrets file + `user` verbs; (4) the command
  registry (writes, reads, cursors, txn, watch, schema plan/apply/bundle/dump, script
  mode) + Host binary `config validate|autodetect`; (5) acceptance e2e.
- Workspace at the T-322 commit: **333 tests green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets -- -D warnings` clean.**

**Session lessons (2026-11-29, the hard way).** `timeout` takes SECONDS — never give a
check more than it needs, and never pipe a long run through `rg | head` (nothing shows
until the end). Every test drain loop is bounded now (a regression fails, it does not
hang). A mutation that hangs a test IS a caught mutation — record it, do not re-run it.
Gate a commit on clippy's exit status explicitly (`; rc=$?; if …`), not on a pipeline.

**Session lessons (2026-11-30).** COMMIT a finished unit before mutating it for a
mutation check — `git checkout <file>` as the "restore" wiped the uncommitted lock
implementation once (re-applied). A concurrency test that passes once proves nothing:
loop it (the `Host::open` races showed 4 in 20) — run the test BINARY in a loop, it is
seconds. Never chain a manual CLI check after a build with `&&` and then rely on shell
variables set in that chain: a failed build leaves them empty (`rm -rf $H` with an empty
`H`). Guard: `rm -rf "${H:?}"`.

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

## Next (in order = TASKS.md M3 ID order, two exceptions)

1. **Finish T-316**, in this order (each its own commit, push after each):
   (1) `KernelLimits.checkpoint_journal_bytes` + the trigger in `commit_unit`
   (SPEC-03 §9.13) + a determinism test; (2) the codec default chain per SPEC-03 §5
   as §9.14 reads it — frame stage decided after the value stage, Timestamp/Duration →
   delta-of-delta, `zstd` feature on by default, `zstd_level`/`zstd_min_part_bytes`
   threaded from config; SFT-5.2/5.3; (3) `lattice-wire` secrets file (parser +
   writer + golden; SPEC-02 §12.15) + `user create|passwd|drop|list` + the three
   `security.*` events; (4) the command registry in the CLI (`lattice_tx::{Command,
   Read}` — every cursor kind is `(node_id, k)`-ordered; script mode with no control
   flow) + Host binary `latticedb config validate|autodetect`; (5) acceptance on the
   real binary: SGT-17.1–17.3, SGT-16.3, WPT-7.1/7.3/7.4, WPT-8.2, restart/replay
   identity.
2. T-317 / T-318 kernel semantics completion (DEC-06, DEC-07/08, journal time SPEC-03
   §9.12; T-317's lag path must honour DEC-10's arming rule) → **T-321 cursor kernels**
   (SPEC-02 §12.14) → T-319 listeners (wire re-pointed onto the kernel: `Selection`,
   `AlignedBatch`, `window` / `budget` per §12.13; `database` in HELLO resolves through
   the T-322 registry) → T-320 WPT pass.
3. Later: T-406 Arrow payloads per §12.13; T-501 the per-op IndexDef rebuild with
   evidence and the background assembler (gives `merge_*` / `part_target_bytes` their
   readers — ED-36); BL-03 (a persisted index image) only if its trigger fires.

Open for the owner's eye (recorded, not blocking): the §9.14 reading of "temporal" =
a Timestamp / Duration attribute, and bool → bit-pack with no frame stage (MODEL §4).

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
  `git@github.com:latticedb-io/latticedb.git`. The owner's standing instruction
  (2026-11-30): commit each finished unit AND push — tags at milestones (rule 9).
- `~/dev/sdk-kotlin` does not exist; `gh` is logged out (the owner creates remotes).
- JDK 21 + 25 installed; Gradle 9.9.2 cached in `~/.gradle/wrapper/dists`; no
  `gradle`/`mvn`/`kotlinc` on PATH.
- Roles: owner + lead agent = architect pair; lead agent = engineer + QA; Supervisor =
  separate sessions, review-only (deferred to the V1 gate so far).

## DoD reminder (per AGENTS.md)

spec refs cited → acceptance tests green → Supervisor sign-off → TASKS.md updated →
no unplanned features. Every test is functional (data/state assertions), never "exit 0".
