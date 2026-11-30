//! The kernel's options as the host config fixes them (SPEC-03 §9.13: the
//! kernel limits are host configuration — "Library callers pass them
//! explicitly; the Host derives them from its config").
//!
//! The one place a `HostConfig` becomes a [`KernelOptions`]. The cursor
//! window and the codec parameters join as their readers land (T-316).

use crate::config::HostConfig;
use lattice_tx::{KernelLimits, KernelOptions};

/// Derive the kernel options from a validated host config. `clock` is the
/// Host's microsecond clock for EPHEMERAL session state only (cursor idle
/// expiry) — never a stored byte (P8).
pub fn kernel_options(config: &HostConfig, clock: lattice_tx::Clock) -> KernelOptions {
    let network = &config.network;
    let engine = &config.engine;
    let storage = &config.storage;
    KernelOptions {
        limits: KernelLimits {
            journal_max_segment_bytes: storage.journal_max_segment_bytes,
            watch_buffer_events: engine.watch_buffer_events as usize,
            reader_grace_secs: storage.reader_grace_s,
            node_read_preview_cells: engine.node_read_preview_cells as usize,
            journal_max_record_bytes: storage.journal_max_record_bytes,
            checkpoint_journal_bytes: storage.checkpoint_journal_bytes,
            zstd_level: storage.zstd_level,
            zstd_min_part_bytes: storage.zstd_min_part_bytes,
        },
        cursor_idle_ttl_us: network.cursor_idle_ttl_s.saturating_mul(1_000_000),
        clock,
    }
}

/// A monotonic microsecond clock from the OS — what a Host or a one-shot CLI
/// process injects. Wall-clock belongs to host output (ARCHITECTURE §12.1);
/// this never reaches a predicate or a stored byte (P8).
pub fn monotonic_clock() -> lattice_tx::Clock {
    let start = std::time::Instant::now();
    std::sync::Arc::new(move || u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX))
}
