//! Workspace-level integration tests: skeleton invariants (T-000,
//! ARCHITECTURE §3, SPEC-02 §12.8). Property tests (algebra confluence,
//! replay identity) land here from M2 per TASKS.md.

/// Test evidence — what a test launched and what the product logged (TASKS.md T-509).
pub mod alone;
pub mod evidence;
/// A test's scratch directory (TASKS.md T-525).
pub mod scratch;
