use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("repo root must resolve from the tests crate")
}

fn workspace_manifest() -> String {
    fs::read_to_string(repo_root().join("Cargo.toml")).expect("workspace Cargo.toml must exist")
}

/// The workspace members must match ARCHITECTURE §3 exactly.
#[test]
fn workspace_layout_matches_architecture_s3() {
    let manifest = workspace_manifest();
    assert!(
        manifest.contains("members = [\"crates/*\", \"cli\", \"tests\"]"),
        "workspace members must cover crates/*, cli, tests"
    );

    for name in [
        "lattice-core",
        "lattice-schema",
        "lattice-storage",
        "lattice-engine",
        "lattice-validate",
        "lattice-tx",
        "lattice-wire",
        "lattice-admin",
        "lattice-client",
        "lattice-pooler",
        "latticedb",
    ] {
        let pkg = repo_root().join("crates").join(name).join("Cargo.toml");
        let text =
            fs::read_to_string(&pkg).unwrap_or_else(|e| panic!("missing manifest {pkg:?}: {e}"));
        assert!(
            text.contains(&format!("name = \"{name}\"")),
            "crates/{name}/Cargo.toml must declare package {name}"
        );
    }

    let cli = fs::read_to_string(repo_root().join("cli").join("Cargo.toml"))
        .expect("cli/Cargo.toml must exist");
    assert!(
        cli.contains("name = \"latticedb-cli\""),
        "cli package must be latticedb-cli"
    );
}

/// Toolchain file must pin rustfmt + clippy so CI and local runs agree (T-000).
#[test]
fn toolchain_pins_rustfmt_and_clippy() {
    let text = fs::read_to_string(repo_root().join("rust-toolchain.toml"))
        .expect("rust-toolchain.toml must exist");
    assert!(
        text.contains("components = [\"rustfmt\", \"clippy\"]"),
        "rust-toolchain.toml must include rustfmt and clippy components"
    );
}
