# fuzz/

Determinism oracle + replay fuzz (cargo-fuzz targets), seeded at M2 (T-208),
expanded in M5 (T-502). Targets here are excluded from the root workspace;
cargo-fuzz manages this directory as its own workspace.

- SPEC-03 §1 D1–D4: replay identity, codec determinism, merge determinism.
- Entry points: `fuzz_targets/` (created with `cargo fuzz init` at T-208).

## The oracles that run in CI (T-502, 2026-11-30)

Two workspace tests carry the oracle between cargo-fuzz runs; both are seeded and
speak of seeds the same way (xorshift64*):

- `crates/lattice-storage/tests/determinism_oracle.rs` — the codecs and the journal
  (SFT-1.2, SFT-1.3, and SFT-1.1 at the storage level).
- `crates/lattice-tx/tests/kernel_oracle.rs` — the ASSEMBLED KERNEL: SFT-1.1 across
  1000 randomized logs (structure, edges with guards and lags, cells, actions, journal
  time, explicit txns with a racing session, checkpoints, schema txns, grants), each
  run twice from its seed in two fresh databases: identical transcripts, identical
  digests live and after a reopen, every file of the database byte-identical. The
  oracle checks its own coverage. `LATTICEDB_ORACLE_LOGS=<n>` overrides the count.

A cargo-fuzz target for the kernel is the same generator under `fuzz_targets/`,
reading the log from the fuzzer's bytes instead of the seed — not needed yet: the
generator's own seeds already cover the surface, and coverage-guided fuzzing of a
determinism property adds little to a two-run comparison.
