//! LatticeDB CLI: drives a database in library mode (ARCHITECTURE §2;
//! SPEC-02 §12.16) — ops, the command registry, schema plan/apply, bundles.
//! The textual grammar lives in the library target, golden-tested.

mod app;
mod user;

fn main() -> std::process::ExitCode {
    let code = app::run(std::env::args().skip(1).collect());
    std::process::ExitCode::from(code)
}
