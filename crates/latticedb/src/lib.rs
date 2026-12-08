//! LatticeDB Host: assembly + configuration (ARCHITECTURE §3).
//!
//! The lib target exposes the config subsystem for tests and for future
//! embedders; `main.rs` is the Host binary itself.

/// The audit export (SPEC-02 §12.28, §12.42): the `security` channel as JSON Lines.
pub mod audit;
pub mod bundles;
/// The Host clock over journal time (SPEC-03 §9.12).
pub mod clock;
pub mod config;
/// The Host directory and its database registry (ARCHITECTURE §4).
pub mod host;
/// `latticedb serve`: the Host process over its registry.
pub mod host_serve;
/// `latticedb init`: what a Host needs to start, from an empty directory (SPEC-02 §12.46).
pub mod init;
/// `HostConfig` → `KernelOptions` (SPEC-03 §9.13).
pub mod kernel_options;
/// Where LatticeDB lives: the three roots of a Host (SPEC-02 §12.49, DEC-49).
pub mod layout;
/// Finding the configuration by the search order, and the data through it (DEC-49).
pub mod locate;
/// Process logging (ARCHITECTURE §12.1) — the Host owns the subscriber.
pub mod logging;
/// A password's input (SPEC-02 §12.15, §12.46): stdin or the tty, never an argument.
pub mod password;
/// The release check (`docs/VERSIONING.md` §9): the version is derived, never chosen.
pub mod release;
/// The Host listener (SPEC-02 §1–§6, §12.19–21): UDS + TCP data planes over the kernel.
pub mod serve;
pub mod smoke;
/// TLS at origin (SPEC-02 §3, §12.25): the listener's material and a client certificate's identity.
pub use lattice_wire::tls;
