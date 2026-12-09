//! SPEC-02 §12.8, ARCHITECTURE §3: the kernel crates expose blocking APIs
//! only and depend on no async runtime — tokio is confined to `lattice-admin`
//! (and to the tests that drive it as a client). The check walks every
//! dependency of each kernel crate's manifest, through the workspace's path
//! dependencies, and names each runtime it meets with the chain that led
//! there. It replaced T-000's text search of the six manifests (direct
//! references only): the admin plane (T-401) brought the first tokio into
//! the workspace, and a fence is worth what it can prove.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The crates that hold the kernel: no runtime of any kind reaches them.
const KERNEL_CRATES: [&str; 7] = [
    "lattice-core",
    "lattice-schema",
    "lattice-validate",
    "lattice-engine",
    "lattice-storage",
    "lattice-tx",
    // The client of the wire is the kernel's reach at a distance (T-514):
    // blocking calls, no runtime.
    "lattice-client",
];

/// The async runtimes a dependency may name.
const RUNTIMES: [&str; 7] = [
    "tokio",
    "async-std",
    "smol",
    "glommio",
    "monoio",
    "tokio-uring",
    "may",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("repo root must resolve from the tests crate")
}

/// Every dependency a manifest names, with the manifest of a path
/// dependency: `(name, path manifest)`.
fn dependencies(manifest: &Path) -> Vec<(String, Option<PathBuf>)> {
    let text = fs::read_to_string(manifest).expect("a manifest reads");
    let value: toml::Table = toml::from_str(&text).expect("a manifest parses");
    let mut out = Vec::new();
    for table in ["dependencies", "build-dependencies", "dev-dependencies"] {
        let Some(toml::Value::Table(deps)) = value.get(table) else {
            continue;
        };
        for (name, spec) in deps {
            let path = spec
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(|p| p.as_str())
                .map(|path| {
                    manifest
                        .parent()
                        .expect("a manifest has a directory")
                        .join(path)
                        .join("Cargo.toml")
                        .canonicalize()
                        .unwrap_or_else(|_| {
                            panic!("{} names a path dependency", manifest.display())
                        })
                });
            out.push((name.clone(), path));
        }
    }
    out
}

/// The runtimes reached from `start`, each with the chain of crates that
/// led to it: `tokio (a → b)`.
fn runtimes_reached(start: &Path) -> BTreeSet<String> {
    let mut met = BTreeSet::new();
    let mut queue = vec![(String::new(), start.to_path_buf())];
    let mut seen = BTreeSet::new();
    while let Some((chain, manifest)) = queue.pop() {
        if !seen.insert(manifest.clone()) {
            continue;
        }
        let name = manifest
            .parent()
            .and_then(|dir| dir.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let chain = if chain.is_empty() {
            name.clone()
        } else {
            format!("{chain} → {name}")
        };
        for (dependency, path) in dependencies(&manifest) {
            if path.is_none() && RUNTIMES.contains(&dependency.as_str()) {
                met.insert(format!("{dependency} ({chain})"));
            }
            if let Some(path) = path {
                queue.push((chain.clone(), path));
            }
        }
    }
    met
}

fn manifest_of(root: &Path, name: &str) -> PathBuf {
    ["crates", "cli", "tests"]
        .iter()
        .map(|dir| root.join(dir).join(name).join("Cargo.toml"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is in the workspace"))
}

/// No kernel crate reaches an async runtime, directly or through a path
/// dependency.
#[test]
fn no_kernel_crate_reaches_an_async_runtime() {
    let root = repo_root();
    let mut met = BTreeSet::new();
    for name in KERNEL_CRATES {
        met.extend(runtimes_reached(&manifest_of(&root, name)));
    }
    assert!(
        met.is_empty(),
        "an async runtime reached a kernel crate (SPEC-02 §12.8): {}",
        met.into_iter().collect::<Vec<_>>().join(", ")
    );
}

/// The fence is not vacuous: a runtime two path dependencies away is met,
/// with the chain that led to it.
#[test]
fn the_fence_meets_a_runtime_two_path_dependencies_away() {
    let dir = std::env::temp_dir().join(format!("latticedb-fence-{}", std::process::id()));
    let crate_dir = |name: &str, manifest: &str| {
        let dir = dir.join(name);
        fs::create_dir_all(&dir).expect("a crate directory");
        fs::write(dir.join("Cargo.toml"), manifest).expect("a manifest");
        dir
    };
    crate_dir(
        "leaf",
        "[package]\nname = \"leaf\"\n[dependencies]\ntokio = \"1\"\n",
    );
    crate_dir(
        "middle",
        "[package]\nname = \"middle\"\n[dependencies]\nleaf = { path = \"../leaf\" }\n",
    );
    let top = crate_dir(
        "top",
        "[package]\nname = \"top\"\n[dependencies]\nmiddle = { path = \"../middle\" }\n",
    );
    let met = runtimes_reached(&top.join("Cargo.toml"));
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        met.into_iter().collect::<Vec<_>>(),
        vec!["tokio (top → middle → leaf)".to_owned()]
    );
}

/// The fence has something to keep in: tokio is in the workspace, held by
/// the admin plane's crate and by the host crate's tests alone.
#[test]
fn tokio_lives_in_the_admin_plane_and_the_tests_that_drive_it() {
    let root = repo_root();
    let mut holders = Vec::new();
    for entry in fs::read_dir(root.join("crates")).expect("the crates directory") {
        let entry = entry.expect("an entry");
        let manifest = entry.path().join("Cargo.toml");
        if manifest.is_file()
            && dependencies(&manifest)
                .iter()
                .any(|(name, _)| name == "tokio")
        {
            holders.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    holders.sort();
    assert_eq!(
        holders,
        vec!["lattice-admin".to_owned(), "latticedb".to_owned()],
        "tokio belongs to lattice-admin (the admin plane) and to latticedb's tests"
    );
}
