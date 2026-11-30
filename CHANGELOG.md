# Changelog

All notable changes to LatticeDB are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning 2.0.0](https://semver.org/) with the stages defined in
[`docs/VERSIONING.md`](docs/VERSIONING.md). Each line cites its task (`TASKS.md`)
and, where a contract decision is involved, its DEC.

## [Unreleased]

Nothing yet.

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
