//! The CI workflow is code (`.github/workflows/ci.yml`): it is parsed here,
//! and every `run` step is checked by `sh -n`, so a quoting error fails
//! `cargo test` — instead of a red badge nobody sees for two days
//! (2026-12-01: the `release-tag` job's command was never parsed by anything
//! local; its single-quoted YAML scalar held single quotes of its own).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn workflow() -> yaml_rust2::Yaml {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml");
    let text = std::fs::read_to_string(&path).expect("the workflow file");
    let mut docs = yaml_rust2::YamlLoader::load_from_str(&text)
        .unwrap_or_else(|e| panic!("ci.yml is not YAML: {e}"));
    assert_eq!(docs.len(), 1, "one document");
    docs.pop().expect("the document")
}

fn steps(job: &yaml_rust2::Yaml) -> &Vec<yaml_rust2::Yaml> {
    job["steps"].as_vec().expect("steps:")
}

/// The file parses; every job runs somewhere and every step acts.
#[test]
fn the_ci_workflow_parses_and_every_job_is_well_formed() {
    let workflow = workflow();
    let jobs = workflow["jobs"].as_hash().expect("jobs:");
    assert!(
        jobs.len() >= 3,
        "fmt, clippy-test, release-tag: {}",
        jobs.len()
    );
    for (name, job) in jobs {
        let name = name.as_str().expect("a job name");
        assert!(
            job["runs-on"].as_str().is_some_and(|s| !s.is_empty()),
            "{name}: runs-on"
        );
        let steps = steps(job);
        assert!(!steps.is_empty(), "{name}: steps");
        for step in steps {
            assert!(
                step["uses"].as_str().is_some() || step["run"].as_str().is_some(),
                "{name}: every step uses an action or runs a command"
            );
        }
    }
    // The tag job runs on `v…` tags only.
    assert_eq!(
        workflow["jobs"]["release-tag"]["if"].as_str(),
        Some("startsWith(github.ref, 'refs/tags/v')")
    );
}

/// Every command a job runs is shell the shell accepts — checked by the
/// shell itself.
#[test]
fn every_run_step_is_shell_the_shell_accepts() {
    let workflow = workflow();
    let mut checked = 0;
    for (name, job) in workflow["jobs"].as_hash().expect("jobs:") {
        for step in steps(job) {
            let Some(script) = step["run"].as_str() else {
                continue;
            };
            let mut sh = Command::new("sh")
                .arg("-n")
                .stdin(Stdio::piped())
                .spawn()
                .expect("sh");
            sh.stdin
                .take()
                .expect("the shell's stdin")
                .write_all(script.as_bytes())
                .expect("the script");
            let out = sh.wait_with_output().expect("sh -n");
            assert!(
                out.status.success(),
                "{}: `sh -n` refuses `{script}`: {}",
                name.as_str().expect("a job name"),
                String::from_utf8_lossy(&out.stderr)
            );
            checked += 1;
        }
    }
    assert!(checked >= 3, "the commands were checked: {checked}");
}

/// docs/VERSIONING.md §9 step 4: the tag job verifies the tag with the
/// release check, built from this commit.
#[test]
fn the_tag_job_runs_the_release_check_with_the_tag_name() {
    let workflow = workflow();
    let script = steps(&workflow["jobs"]["release-tag"])
        .iter()
        .filter_map(|s| s["run"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        script.contains("cargo run --release -p latticedb -- release --verify-tag"),
        "the release check of this commit: {script}"
    );
    assert!(
        script.contains("\"${GITHUB_REF_NAME}\""),
        "the tag's name: {script}"
    );
}

/// T-518: the shipped Docker image and compose stack follow DEC-49 /
/// docs/INSTALLATION.md §5.5 (FHS layout, non-root `latticedb`, both binaries,
/// healthcheck, valid YAML, valid shell scripts).
#[test]
fn the_docker_kit_files_are_valid_and_follow_fhs_layout() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let docker = root.join("tools/test-evidence/kit/docker");

    let dockerfile = std::fs::read_to_string(docker.join("Dockerfile")).expect("kit Dockerfile");
    for required in [
        "COPY latticedb /usr/bin/latticedb",
        "COPY latticedb-cli /usr/bin/latticedb-cli",
        "USER latticedb",
        "/etc/latticedb",
        "/var/lib/latticedb",
        "/run/latticedb",
        "HEALTHCHECK",
        "ENTRYPOINT",
    ] {
        assert!(
            dockerfile.contains(required),
            "Dockerfile missing `{required}`"
        );
    }

    let compose_text = std::fs::read_to_string(docker.join("docker-compose.yml"))
        .expect("kit docker-compose.yml")
        .replace("{{VERSION}}", "0.1.0-alpha.2");
    let docs = yaml_rust2::YamlLoader::load_from_str(&compose_text)
        .unwrap_or_else(|e| panic!("docker-compose.yml is not valid YAML: {e}"));
    assert_eq!(docs.len(), 1);
    let compose = &docs[0];
    assert!(
        !compose["services"]["latticedb"].is_badvalue(),
        "compose defines latticedb server service"
    );
    assert!(
        !compose["services"]["client"].is_badvalue(),
        "compose defines separate client service"
    );
    assert!(
        !compose["volumes"]["latticedb-data"].is_badvalue(),
        "compose declares persistent data volume"
    );

    // Every shipped container/verification script parses cleanly under its shell.
    for (shell, rel) in [
        ("sh", "tools/test-evidence/kit/docker/entrypoint.sh"),
        ("bash", "tools/test-evidence/kit/examples/quickstart.sh"),
        ("bash", "tools/test-evidence/verify-docker.sh"),
    ] {
        let path = root.join(rel);
        let out = Command::new(shell)
            .arg("-n")
            .arg(&path)
            .output()
            .unwrap_or_else(|e| panic!("spawn {shell} -n {rel}: {e}"));
        assert!(
            out.status.success(),
            "`{shell} -n {rel}` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
