//! T-319 (the piece that waits on nothing) — the release check of
//! `docs/VERSIONING.md` §9: the version is derived from the changelog and
//! the previous tag, never chosen. Every rule of §2a as a test, the refusals
//! named, and one run over a real temporary git repository.

use latticedb::release::{
    self, Options, Stage, Unreleased, check, next_version, parse_unreleased, version_of_tag,
};
use semver::Version;

fn v(text: &str) -> Version {
    Version::parse(text).expect("a version")
}

fn unreleased(added: usize, breaking: usize) -> Unreleased {
    Unreleased {
        added,
        breaking,
        ..Unreleased::default()
    }
}

const SAMPLE: &str = "# Changelog\n\n## [Unreleased]\n\n### Added\n\n- **T-317: journal time.** One unit holds the time record.\n- `latticedb-cli advance-time <to_us>` (ops verb).\n\n### Changed\n\n- `status` reports `logical_us`.\n\n### Fixed\n\n- A script that failed midway lost the output.\n- **BREAKING (record layout 3):** `ADD_EDGE` of a GUARD gains a flags byte.\n\n## [0.1.0-alpha.1] — 2026-11-30\n\n### Added\n\n- Everything before.\n";

#[test]
fn the_unreleased_section_is_counted() {
    let got = parse_unreleased(SAMPLE).expect("parses");
    assert_eq!(
        (got.added, got.changed, got.fixed, got.removed),
        (2, 1, 2, 0)
    );
    assert_eq!(got.breaking, 1, "one BREAKING line, wherever it sits");
    assert!(!got.is_empty());
    // The notes are the section's own text, without the Unreleased heading
    // and without the released section below it.
    assert!(
        got.text.starts_with("### Added"),
        "{:?}",
        got.text.lines().next()
    );
    assert!(got.text.contains("**BREAKING (record layout 3):**"));
    assert!(
        !got.text.contains("[0.1.0-alpha.1]"),
        "the released section is not in it"
    );
    assert!(!got.text.contains("Everything before."));
}

#[test]
fn a_changelog_out_of_shape_is_refused() {
    let err = parse_unreleased("# Changelog\n\n## [0.1.0-alpha.1]\n").expect_err("no Unreleased");
    assert!(matches!(err, release::ReleaseError::Changelog(_)), "{err}");
    let err = parse_unreleased("## [Unreleased]\n\n### Deprecated\n\n- x\n")
        .expect_err("an unknown section");
    assert!(
        err.to_string()
            .contains("Added | Changed | Fixed | Removed"),
        "{err}"
    );
    let empty = parse_unreleased("## [Unreleased]\n\n## [0.1.0-alpha.1]\n")
        .expect("an empty section parses");
    assert!(empty.is_empty());
}

#[test]
fn before_1_0_0_the_line_is_0_1_0_and_only_the_stage_and_the_cut_move() {
    let first = next_version(None, &unreleased(1, 0), None).expect("the first cut");
    assert_eq!(first.to_string(), "0.1.0-alpha.1");
    let next =
        next_version(Some(&v("0.1.0-alpha.1")), &unreleased(1, 0), None).expect("the next cut");
    assert_eq!(
        next.to_string(),
        "0.1.0-alpha.2",
        "the cut grows, the stage stays"
    );
    let beta = next_version(
        Some(&v("0.1.0-alpha.9")),
        &unreleased(1, 0),
        Some(Stage::Beta),
    )
    .expect("beta");
    assert_eq!(
        beta.to_string(),
        "0.1.0-beta.1",
        "a new stage starts at cut 1"
    );
    let rc =
        next_version(Some(&v("0.1.0-beta.4")), &unreleased(1, 0), Some(Stage::Rc)).expect("rc");
    assert_eq!(rc.to_string(), "0.1.0-rc.1");
    let stable = next_version(
        Some(&v("0.1.0-rc.3")),
        &unreleased(1, 0),
        Some(Stage::Stable),
    )
    .expect("stable");
    assert_eq!(stable.to_string(), "1.0.0", "the stage ends at 1.0.0");
    // A break before 1.0.0 is a line in the changelog, not a number.
    let breaking =
        next_version(Some(&v("0.1.0-alpha.2")), &unreleased(0, 1), None).expect("a break is free");
    assert_eq!(breaking.to_string(), "0.1.0-alpha.3");
}

#[test]
fn the_stage_never_goes_backwards_and_the_first_cut_is_not_stable() {
    let err = next_version(
        Some(&v("0.1.0-beta.1")),
        &unreleased(1, 0),
        Some(Stage::Alpha),
    )
    .expect_err("backwards");
    assert!(err.to_string().contains("never goes backwards"), "{err}");
    let err = next_version(Some(&v("0.1.0-alpha.1")), &Unreleased::default(), None)
        .expect_err("nothing to cut");
    assert!(err.to_string().contains("nothing to cut"), "{err}");
    let err = next_version(None, &unreleased(1, 0), Some(Stage::Stable))
        .expect_err("no 1.0.0 out of nothing");
    assert!(err.to_string().contains("not 1.0.0"), "{err}");
    let err =
        next_version(Some(&v("0.2.0-alpha.1")), &unreleased(1, 0), None).expect_err("off the line");
    assert!(err.to_string().contains("the line is 0.1.0"), "{err}");
}

#[test]
fn from_1_0_0_on_breaking_added_and_fix_move_the_major_minor_and_patch() {
    let one = v("1.0.0");
    assert_eq!(
        next_version(Some(&one), &unreleased(0, 1), None)
            .expect("")
            .to_string(),
        "2.0.0",
        "a BREAKING line"
    );
    let removed = Unreleased {
        removed: 1,
        ..Unreleased::default()
    };
    assert_eq!(
        next_version(Some(&one), &removed, None)
            .expect("")
            .to_string(),
        "2.0.0",
        "a Removed section"
    );
    assert_eq!(
        next_version(Some(&one), &unreleased(1, 0), None)
            .expect("")
            .to_string(),
        "1.1.0",
        "Added"
    );
    let fixes = Unreleased {
        fixed: 2,
        changed: 1,
        ..Unreleased::default()
    };
    assert_eq!(
        next_version(Some(&v("1.1.0")), &fixes, None)
            .expect("")
            .to_string(),
        "1.1.1",
        "fixes and changes only"
    );
    let err = next_version(Some(&v("1.1.0-beta.1")), &unreleased(1, 0), None)
        .expect_err("no stage after 1.0.0");
    assert!(err.to_string().contains("the stage ends at 1.0.0"), "{err}");
}

#[test]
fn a_tag_names_a_version_on_the_line() {
    assert_eq!(
        version_of_tag("v0.1.0-alpha.2").expect("").to_string(),
        "0.1.0-alpha.2"
    );
    assert_eq!(version_of_tag("v1.2.3").expect("").to_string(), "1.2.3");
    for (tag, why) in [
        ("m3-core", "does not start with `v`"),
        ("v0.1.0", "carries its stage"),
        ("v0.1.0-nightly.1", "not a stage"),
        ("v0.1.0-alpha", "has no cut number"),
        ("v0.1.0-alpha.one", "the cut is a number"),
    ] {
        let err = version_of_tag(tag).expect_err(tag);
        assert!(err.to_string().contains(why), "{tag}: {err}");
    }
    assert_eq!(Stage::of(&v("1.0.0")).expect(""), Stage::Stable);
    assert_eq!(Stage::of(&v("0.1.0-beta.3")).expect(""), Stage::Beta);
}

#[test]
fn the_check_refuses_what_the_rules_refuse() {
    let previous = v("0.1.0-alpha.1");
    // The number in Cargo.toml is the derived one.
    check(
        Some(&previous),
        &unreleased(1, 0),
        None,
        false,
        "0.1.0-alpha.2",
        false,
    )
    .expect("it matches");
    let err = check(
        Some(&previous),
        &unreleased(1, 0),
        None,
        false,
        "0.1.0-alpha.1",
        false,
    )
    .expect_err("not bumped");
    assert!(
        err.to_string()
            .contains("main carries the version being cut"),
        "{err}"
    );
    let err = check(
        Some(&previous),
        &unreleased(1, 0),
        None,
        false,
        "0.2.0-alpha.1",
        false,
    )
    .expect_err("wrong line");
    assert!(err.to_string().contains("ask for 0.1.0-alpha.2"), "{err}");
    // A golden change is a compatibility change.
    let err = check(
        Some(&previous),
        &unreleased(1, 0),
        None,
        false,
        "0.1.0-alpha.2",
        true,
    )
    .expect_err("silent golden change");
    assert!(err.to_string().contains("compatibility contract"), "{err}");
    check(
        Some(&previous),
        &unreleased(1, 1),
        None,
        false,
        "0.1.0-alpha.2",
        true,
    )
    .expect("a BREAKING line covers it");
    // Nothing to cut.
    let err = check(
        Some(&previous),
        &Unreleased::default(),
        None,
        false,
        "0.1.0-alpha.2",
        false,
    )
    .expect_err("empty");
    assert!(err.to_string().contains("nothing to cut"), "{err}");
    // The 1.0.0 gates are confirmed by a human, never assumed.
    let rc = v("0.1.0-rc.1");
    let err = check(
        Some(&rc),
        &unreleased(1, 0),
        Some(Stage::Stable),
        false,
        "1.0.0",
        false,
    )
    .expect_err("gates");
    assert!(err.to_string().contains("--gates-confirmed"), "{err}");
    let plan = check(
        Some(&rc),
        &unreleased(1, 1),
        Some(Stage::Stable),
        true,
        "1.0.0",
        false,
    )
    .expect("confirmed");
    assert_eq!(plan.next.to_string(), "1.0.0");
    assert!(plan.breaking);
}

#[test]
fn every_crate_of_this_repository_inherits_the_one_version() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("the repository root");
    release::every_crate_inherits(&root).expect("one number, one place");
    let version = release::cargo_version(&root).expect("the version");
    assert!(
        version.starts_with("0.1.0-"),
        "the pre-1.0.0 line: {version}"
    );
    // And the real repository passes its own check today.
    let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).expect("the changelog");
    let unreleased = parse_unreleased(&changelog).expect("it is in shape");
    assert!(!unreleased.is_empty(), "main carries work to release");
}

/// A git repository with a changelog, a Cargo.toml on the line and commits —
/// the check and the cut over the real thing.
/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn repo(name: &str) -> latticedb_tests::scratch::Scratch {
    use std::process::Command;
    let dir = latticedb_tests::scratch::Scratch::made(&format!("release-{name}"));
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Release Test"]);
    git(&["config", "user.email", "release@test.invalid"]);
    git(&["commit", "-q", "--allow-empty", "-m", "root"]);
    dir
}

fn write(dir: &std::path::Path, path: &str, text: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("the directories");
    std::fs::write(file, text).expect("write");
}

fn commit(dir: &std::path::Path, message: &str) {
    use std::process::Command;
    for args in [&["add", "-A"][..], &["commit", "-q", "-m", message][..]] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

const ONE_LINE: &str = "## [Unreleased]\n\n### Added\n\n- one thing.\n";

#[test]
fn over_a_real_repository_the_check_passes_the_cut_tags_and_the_rules_bite() {
    let dir = repo("flow");
    write(
        &dir,
        "Cargo.toml",
        "[workspace.package]\nversion = \"0.1.0-alpha.1\"\n",
    );
    write(&dir, "CHANGELOG.md", &format!("# Changelog\n{ONE_LINE}"));
    write(&dir, "crates/x/src/lib.rs", "pub fn f() {}\n");
    write(
        &dir,
        "crates/x/Cargo.toml",
        "[package]\nname = \"x\"\nversion.workspace = true\n",
    );
    commit(&dir, "the first cut's work");
    let report = release::run(&dir, Options::default()).expect("the first cut passes");
    assert!(
        report.contains("next 0.1.0-alpha.1 (previous none"),
        "{report}"
    );

    // The cut: an annotated tag carrying the notes.
    let report = release::run(
        &dir,
        Options {
            cut: true,
            ..Options::default()
        },
    )
    .expect("cut");
    assert!(report.contains("tagged v0.1.0-alpha.1"), "{report}");
    let notes = std::process::Command::new("git")
        .args(["tag", "-l", "-n99", "v0.1.0-alpha.1"])
        .current_dir(&dir)
        .output()
        .expect("git");
    let notes = String::from_utf8_lossy(&notes.stdout);
    assert!(
        notes.contains("one thing."),
        "the tag message is the release notes: {notes}"
    );
    assert!(
        release::run(
            &dir,
            Options {
                cut: true,
                ..Options::default()
            }
        )
        .is_err(),
        "a tag exists; nothing new to cut — Cargo still says alpha.1"
    );

    // CI's form on the tagged commit.
    let report = release::run(
        &dir,
        Options {
            verify_tag: Some("v0.1.0-alpha.1"),
            ..Options::default()
        },
    )
    .expect("the tag names this commit");
    assert!(report.contains("verified"), "{report}");
    // A golden file changes with no BREAKING line: refused.
    write(
        &dir,
        "CHANGELOG.md",
        "# Changelog\n## [Unreleased]\n\n### Fixed\n\n- a fix.\n",
    );
    write(&dir, "crates/x/tests/value_golden.rs", "changed\n");
    commit(&dir, "a silent golden change");
    write(
        &dir,
        "Cargo.toml",
        "[workspace.package]\nversion = \"0.1.0-alpha.2\"\n",
    );
    commit(&dir, "bump");
    let err = release::run(&dir, Options::default()).expect_err("silent golden change");
    assert!(err.to_string().contains("compatibility contract"), "{err}");
    // …and with the line: the check passes again.
    write(
        &dir,
        "CHANGELOG.md",
        "# Changelog\n## [Unreleased]\n\n### Fixed\n\n- a fix.\n- **BREAKING:** what changed and what to do.\n",
    );
    commit(&dir, "say it");
    let report = release::run(&dir, Options::default()).expect("said, so allowed");
    assert!(
        report.contains("next 0.1.0-alpha.2 (previous 0.1.0-alpha.1)"),
        "{report}"
    );

    // A cut is taken from a commit: a dirty tree is refused.
    write(&dir, "crates/x/src/lib.rs", "pub fn g() {}\n");
    let err = release::run(
        &dir,
        Options {
            cut: true,
            ..Options::default()
        },
    )
    .expect_err("dirty");
    assert!(err.to_string().contains("uncommitted changes"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_crate_with_a_version_of_its_own_is_refused() {
    let dir = repo("own-version");
    write(
        &dir,
        "Cargo.toml",
        "[workspace.package]\nversion = \"0.1.0-alpha.1\"\n",
    );
    write(
        &dir,
        "crates/own/Cargo.toml",
        "[package]\nname = \"own\"\nversion = \"9.9.9\"\n",
    );
    let err = release::every_crate_inherits(&dir).expect_err("two numbers");
    assert!(err.to_string().contains("crates/own/Cargo.toml"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_tag_naming_another_version_or_no_commit_is_refused_by_name() {
    let dir = repo("wrong-tag");
    write(
        &dir,
        "Cargo.toml",
        "[workspace.package]\nversion = \"0.1.0-alpha.1\"\n",
    );
    write(&dir, "CHANGELOG.md", &format!("# Changelog\n{ONE_LINE}"));
    commit(&dir, "work");
    release::run(
        &dir,
        Options {
            cut: true,
            ..Options::default()
        },
    )
    .expect("the cut");
    // A tag naming a version this commit does not have is refused by name;
    // a tag that does not exist is a git error naming it.
    std::process::Command::new("git")
        .args(["tag", "-a", "v0.1.0-alpha.9", "-m", "wrong"])
        .current_dir(&dir)
        .output()
        .expect("git");
    let err = release::run(
        &dir,
        Options {
            verify_tag: Some("v0.1.0-alpha.9"),
            ..Options::default()
        },
    )
    .expect_err("a tag that is not this version");
    assert!(
        err.to_string()
            .contains("names 0.1.0-alpha.9, this commit says 0.1.0-alpha.1"),
        "{err}"
    );
    let err = release::run(
        &dir,
        Options {
            verify_tag: Some("v0.1.0-alpha.7"),
            ..Options::default()
        },
    )
    .expect_err("no such tag");
    assert!(err.to_string().contains("v0.1.0-alpha.7"), "{err}");

    // A golden file changes with no BREAKING line: refused.
    write(
        &dir,
        "CHANGELOG.md",
        "# Changelog\n## [Unreleased]\n\n### Fixed\n\n- a fix.\n",
    );
    std::fs::remove_dir_all(&dir).ok();
}
