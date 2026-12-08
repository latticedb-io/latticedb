# AGENTS.md — LatticeDB project rules (binding for every agent working in this repo)

## Project

**LatticeDB** (by Emergenta) — multi-graph, schema-typed, stateful graph database with
scalar + vector attributes and deterministic derived state. Repo codename: `uvdb`.

## Contract (frozen, change only via decision entries)

1. `MANIFEST.md` — v0.3, constitution: 16 pillars, non-goals, decision log.
2. `ARCHITECTURE.md` — components, crate layout, data flows, concurrency, security.
3. `docs/specs/SPEC-01-schema-graph.md` — FROZEN v1.0.
4. `docs/specs/SPEC-02-wire-protocol.md` — FROZEN v1.0.
5. `docs/specs/SPEC-03-storage-format.md` — FROZEN v1.0.
6. `docs/specs/SPEC-04-mcp-surface.md` — FROZEN v1.0.
7. `docs/MODEL.md` — the ONE reading of the contract, every statement labelled
   **[S]** stated / **[D]** derived / **[O]** open. Required reading before any task.
   It is kept in step with the contract by the architect pair; when a concept is
   misread or guessed, the fix is BOTH in the code AND in `docs/MODEL.md` §11.

Post-freeze spec changes REQUIRE a decision entry (`DEC-x` in the owning spec's
decision log or MANIFEST §10) approved by the architect pair. **No silent spec drift.**

## Roles

- **Architect pair**: repo owner + lead agent. Spec/manifest changes, DEC entries,
  architecture judgments.
- **Engineer + QA** (lead agent): implements tasks, writes and runs all tests.
- **Supervisor** (independent agent, separate sessions): reviews completed tasks against
  spec references and acceptance criteria; signs off or returns with findings. The
  Supervisor never implements and never shares session context with the engineer.

## Working rules

1. **Spec-locked development.** Take tasks only from `TASKS.md`. Every task cites spec
   sections + acceptance test IDs. Do not implement anything absent from TASKS.md —
   propose a TASKS/BACKLOG entry to the architects instead.
2. **Testing law (strict).** Every test — unit included — must be a real functional test:
   assert data consistency, mutation, state outcomes, replay identity. "Process exited 0"
   is not a passing test. Spec Test Definition tables are binding: purpose, principal
   target, expected outcome, level.
3. **Definition of Done:** spec refs cited → acceptance tests green → Supervisor
   sign-off → TASKS.md status updated → no unplanned features.
4. **Scope guard.** New feature ideas go to `BACKLOG.md` with rationale. V1 scope is
   frozen: M1–M4 (+ M5 hardening under Supervisor gates).
5. **Pillars are law.** MANIFEST P1–P16 apply to every change: no hardcoded parameters
   (SPEC-02 §10), no state-write APIs (P2), no schema inline definitions (P3), journal is
   the only authority (P7), timer wheel is the only clock (P8), compactness (P11).
6. **Determinism is sacred.** Any change that could affect replay output MUST be covered
   by the determinism oracle (SPEC-03 §1 D1–D4, SFT-1.1) before merge.
7. **Status ledger.** Update TASKS.md statuses in real time; keep notes terse. Volatile
   session state goes to `STATE.md` (create on first use), durable rules here.
8. **Language (owner-mandated, strict).** English only — ALWAYS, in EVERY output: replies
   to the owner, code, docs, comments, commit messages, questions, summaries, TODO lists.
   NEVER use any other language, even when the owner writes in one: a message in Russian
   is read and answered in English. This rule is binding on the whole project, every
   agent, every session; it does not expire and is not scoped to a conversation.
   **Why the procedure below is needed (2026-11-29: five violations in a row, session
   restarted):** the language of a reply follows the text it continues — above all the
   agent's OWN previous reply — not the rule text and not the owner's latest message. The
   first violation mirrored a turn that opened with a Russian message; the next four all
   answered ENGLISH owner messages, each continuing the agent's own Russian reply before
   it. It is one-way: an English message does not pull back once the agent's last reply
   was Russian; only removing those replies from the context (a restart) does. Code,
   commands and tool output stayed English because they continue English text — only prose
   addressed to the owner slipped. Each violation fed the next; apologies were not a
   control.
   **Procedure — before sending EVERY reply:** if the owner's message, anything quoted in
   it, or the agent's own previous reply contains a word that is not English, write the
   reply in English anyway; then re-read its first and last sentence — any non-English
   word, rewrite the whole reply in English. An apology for a violation is itself a reply.
   Commit style: concise imperative, reference task ID (`T-107: part run directory + zone
   maps`).
9. **Tag discipline (owner-mandated).** Every milestone completion gets an annotated
   tag `m<N>-<slug>` (e.g. `m0-bootstrap`, `m1-graph-core`) pushed to origin as part of
   that milestone's Definition of Done; task-level checkpoints may use `t<NNN>-<slug>`
   (e.g. `t000-skeleton`). Tags are never skipped or retro-batched — the Supervisor uses
   them as review ranges (`git diff <prev-tag>..<tag>`).
10. **Contract re-read before every task (owner-mandated).** Before starting any task,
    re-read `docs/MODEL.md` (the shared reading — especially the sections the task
    touches), MANIFEST §8 (milestones), ARCHITECTURE §13 (milestone mapping + exit
    criteria) and the spec sections the task cites. Check that the task still maps to
    the contract — dependency order, binding test *level* (unit vs integration), exit
    criteria — and that the live docs (TASKS.md, BACKLOG.md, STATE.md) match the repo.
    Findings are recorded (BACKLOG SQ/ED, TASKS.md) and decided before implementation;
    they are never absorbed silently. Live docs are refined as part of this check.
11. **A name is not a definition (owner-mandated).** Understand the architecture, do
    not reconstruct it from identifiers. A schema/wire/cursor name whose semantics are
    not written down — or are marked **[O]** in `docs/MODEL.md` — is an open question
    (BACKLOG SQ) to put to the architect pair, NEVER an implementation choice. When a
    concept turns out to have been guessed, fix the code AND record it in
    `docs/MODEL.md` §11 so it is not guessed again after a restart.
12. **Schema updates never delete data (owner-mandated).** A schema txn may add,
    deprecate, tighten, restructure and remove definitions; it never deletes a cell, a
    node or an edge. A removal is refused `R13_IN_USE` while live data depends on it
    (SPEC-01 §19 DEC-15); data dies only with an explicit data command. Every new schema
    op states its live-data guard or deletes nothing, and a test proves it.
13. **Version discipline (owner-mandated).** One product version — the workspace's in
    `Cargo.toml`. Every change a user could notice adds a line to `CHANGELOG.md` under
    *Unreleased*, citing its task and DEC. `main` is always releasable. A version is cut
    only as an annotated, pushed `v…` tag, by the checklist in `docs/VERSIONING.md`;
    before 1.0.0 only the stage label and the cut number move.

## Rust rules (owner-mandated)

1. **Zero `unwrap()` / `expect()` outside tests.** Errors are values: every
   fallible operation returns `Result` with its module's error type.
2. **Error structs per trait/module.** Every trait declares a dedicated
   error type (`type Err` / `*Error` struct) and every fallible method is
   bound to it; every module exposes its own typed error enum implementing
   `Display + std::error::Error`; composition goes through `From`.
3. **Explicit exception processing.** No silent fallbacks: errors are
   propagated (`?`), mapped with context, or asserted as documented
   invariants (`assert!`/`debug_assert!`) — never swallowed, never defaulted.

## Non-goals (do not build)

No SQL, no query planner, no general OLAP engine, no JSON type, no document store, no
state-write API, no arbitrary user code, no wall-clock predicates, no ANN/BM25 in core
v1, no multi-master distribution, no manual state management. Full list: MANIFEST §4.

14. **Delegated decisions and milestone discipline (owner-mandated, 2026-12-01).**
    Inside a task, an option that is not a major architectural change is analysed,
    decided and recorded (a DEC or a BACKLOG entry with the reasoning) by the lead
    agent without waiting for the owner; the owner is told in the next report. A
    major architectural change — a pillar, a spec's frozen body, the crate layout,
    a milestone's scope — stops and asks. Milestones are independent stages: while
    one is in progress, a later milestone's questions are not raised; they are
    researched right before their milestone and decided then.

15. **Long runs show their progress (owner-mandated, 2026-12-02).** A test or
    mutation run that takes minutes is never a silent line in a process list. It
    runs detached (`setsid nohup … &`), never inside the call that started it — an
    interrupted wait must not kill it — and it reports as it goes: how many of what
    are done, the time elapsed, the time remaining (an estimate from the average so
    far). The wait for it is polled in short slices that print that line, so the
    owner sees movement and can stop at any point without losing the run. The
    mutation runner works in a copy of the tree (`tools/mutation/mutsync.sh`, then
    `tools/mutation/mutate2.py` run against `/tmp/opencode/mutcopy` with
    `CARGO_TARGET_DIR=/tmp/opencode/mut-target`) and writes
    `/tmp/opencode/mutate.status`; `tools/mutation/wait_on.sh <mutate|stress>
    <slice-seconds>` shows it, and `tools/mutation/stress.sh <runs>` runs the whole
    suite N times the same way. The scripts live in the repository since 2026-12-08 —
    the copies in `/tmp` died with the power-off (BACKLOG ED-71); only their scratch
    (the copy, the build directory, the status files) is under `/tmp/opencode`. The
    `timeout` on such a run is a cap of last resort against a hanging mutant, never
    the plan.

