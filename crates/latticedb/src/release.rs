//! The release check (`docs/VERSIONING.md` §9): the version is DERIVED, never
//! chosen. One command reads `CHANGELOG.md`'s *Unreleased* section and the
//! previous `v…` tag, computes the next version by the rules of §2a, and
//! refuses to tag anything else — including a silent change to a golden
//! test, and a tag that does not name its own commit's version.
//!
//! The rules, as code:
//! - before 1.0.0 the line stays `0.1.0`; the stage is the previous tag's
//!   unless another is asked for, and never backwards (alpha < beta < rc);
//!   the cut number grows by one;
//! - from 1.0.0 on: a `BREAKING` line or a *Removed* section ⇒ the major;
//!   an *Added* section ⇒ the minor; otherwise the patch;
//! - a golden test changed since the previous tag needs a `BREAKING` line;
//! - `main` carries the version being cut: `Cargo.toml` must already say it;
//! - a stable cut needs the four 1.0.0 gates confirmed on the command line —
//!   the command cannot check them, so it refuses to guess.

use semver::{BuildMetadata, Prerelease, Version};
use std::cmp::Ordering;
use std::fmt;

/// The stages of `docs/VERSIONING.md` §2, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Alpha,
    Beta,
    Rc,
    Stable,
}

impl Stage {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "alpha" => Some(Stage::Alpha),
            "beta" => Some(Stage::Beta),
            "rc" => Some(Stage::Rc),
            "stable" => Some(Stage::Stable),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Stage::Alpha => "alpha",
            Stage::Beta => "beta",
            Stage::Rc => "rc",
            Stage::Stable => "stable",
        }
    }

    /// The stage a version's pre-release label names; `Stable` for none —
    /// from 1.0.0 on. A `0.x` version without a label is off the line: before
    /// 1.0.0 every cut carries its stage (`docs/VERSIONING.md` §2).
    pub fn of(version: &Version) -> Result<Self, ReleaseError> {
        if version.pre.is_empty() {
            if version.major == 0 {
                return Err(ReleaseError::Version(format!(
                    "{version}: a cut before 1.0.0 carries its stage — `0.1.0-alpha.N`"
                )));
            }
            return Ok(Stage::Stable);
        }
        let label = version.pre.as_str();
        let (name, cut) = label
            .split_once('.')
            .ok_or_else(|| ReleaseError::Version(format!("`{label}` has no cut number")))?;
        let stage = Stage::parse(name).ok_or_else(|| {
            ReleaseError::Version(format!(
                "`{label}` is not a stage of docs/VERSIONING.md §2 (alpha | beta | rc)"
            ))
        })?;
        if cut.is_empty() || !cut.chars().all(|c| c.is_ascii_digit()) {
            return Err(ReleaseError::Version(format!(
                "`{label}`: the cut is a number"
            )));
        }
        Ok(stage)
    }
}

#[derive(Debug)]
pub enum ReleaseError {
    /// The changelog is not in Keep-a-Changelog's shape.
    Changelog(String),
    /// A version text that is not `X.Y.Z[-stage.N]`.
    Version(String),
    /// The rules refuse this cut; the message says what to do.
    Refused(String),
    /// `git` failed or is absent.
    Git(String),
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReleaseError::Changelog(m) => write!(f, "CHANGELOG.md: {m}"),
            ReleaseError::Version(m) => write!(f, "version: {m}"),
            ReleaseError::Refused(m) => write!(f, "refused: {m}"),
            ReleaseError::Git(m) => write!(f, "git: {m}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

/// What *Unreleased* holds.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unreleased {
    pub added: usize,
    pub changed: usize,
    pub fixed: usize,
    pub removed: usize,
    /// Lines that start with `**BREAKING` — the §2a promise that a user has
    /// something to do.
    pub breaking: usize,
    /// The section's own text, for the tag and the release notes.
    pub text: String,
}

impl Unreleased {
    pub fn is_empty(&self) -> bool {
        // A BREAKING line is content wherever it was counted.
        self.added + self.changed + self.fixed + self.removed + self.breaking == 0
    }
}

/// The `## [Unreleased]` section of a Keep-a-Changelog file: every bullet
/// under each `###` heading counted, the heading text itself left out.
pub fn parse_unreleased(changelog: &str) -> Result<Unreleased, ReleaseError> {
    let mut lines = changelog.lines();
    let start = lines
        .position(|l| l.trim() == "## [Unreleased]")
        .ok_or_else(|| ReleaseError::Changelog("no `## [Unreleased]` heading".into()))?;
    let mut section = Unreleased::default();
    let mut heading: Option<&str> = None;
    let mut text = Vec::new();
    for line in changelog.lines().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            break;
        }
        if let Some(name) = trimmed.strip_prefix("### ") {
            heading = Some(name.trim());
            text.push(line.to_string());
            continue;
        }
        if trimmed.starts_with("- ") {
            let count = match heading {
                Some("Added") => &mut section.added,
                Some("Changed") => &mut section.changed,
                Some("Fixed") => &mut section.fixed,
                Some("Removed") => &mut section.removed,
                _ => {
                    return Err(ReleaseError::Changelog(format!(
                        "a bullet under `### {}` — the sections are Added | Changed | Fixed | Removed",
                        heading.unwrap_or("(none)")
                    )));
                }
            };
            *count += 1;
            let body = trimmed.trim_start_matches("- ").trim();
            if body.starts_with("**BREAKING") {
                section.breaking += 1;
            }
            text.push(line.to_string());
        }
    }
    section.text = text.join("\n");
    Ok(section)
}

/// The version a tag names: `v` and the rest, parsed as `X.Y.Z[-stage.N]`.
pub fn version_of_tag(tag: &str) -> Result<Version, ReleaseError> {
    let text = tag
        .strip_prefix('v')
        .ok_or_else(|| ReleaseError::Version(format!("`{tag}` does not start with `v`")))?;
    let version =
        Version::parse(text).map_err(|e| ReleaseError::Version(format!("`{tag}`: {e}")))?;
    if !version.build.is_empty() {
        return Err(ReleaseError::Version(format!(
            "`{tag}`: a product version carries no build metadata"
        )));
    }
    Stage::of(&version)?;
    Ok(version)
}

/// The next version by `docs/VERSIONING.md` §2a.
///
/// `previous` is the last tag's version (`None`: the first cut). `stage` is
/// the stage to cut in; when it is `None` the previous tag's stage is kept
/// (alpha for the first cut).
pub fn next_version(
    previous: Option<&Version>,
    unreleased: &Unreleased,
    stage: Option<Stage>,
) -> Result<Version, ReleaseError> {
    if unreleased.is_empty() {
        return Err(ReleaseError::Refused(
            "*Unreleased* is empty — nothing to cut".into(),
        ));
    }
    let Some(previous) = previous else {
        let stage = stage.unwrap_or(Stage::Alpha);
        if stage == Stage::Stable {
            return Err(ReleaseError::Refused(
                "the first cut of the product is not 1.0.0 — the gates of docs/VERSIONING.md §7 are not met".into(),
            ));
        }
        return staged(0, 1, 0, stage, 1);
    };
    let previous_stage = Stage::of(previous)?;
    let stage = stage.unwrap_or(previous_stage);
    if stage < previous_stage {
        return Err(ReleaseError::Refused(format!(
            "a stage never goes backwards: the previous tag is `{}`, `{}` was asked for",
            previous_stage.name(),
            stage.name()
        )));
    }
    if previous.major == 0 {
        // Before 1.0.0 the line stays 0.1.0: only the stage and the cut move.
        if previous.minor != 1 || previous.patch != 0 {
            return Err(ReleaseError::Refused(format!(
                "before 1.0.0 the line is 0.1.0 (docs/VERSIONING.md §2), not {previous}"
            )));
        }
        if stage == Stage::Stable {
            return Ok(Version::new(1, 0, 0));
        }
        let cut = if stage == previous_stage {
            cut_of(previous)? + 1
        } else {
            1
        };
        return staged(0, 1, 0, stage, cut);
    }
    if previous_stage != Stage::Stable {
        return Err(ReleaseError::Refused(format!(
            "{previous} is 1.0.0 or later with a stage label — the stage ends at 1.0.0"
        )));
    }
    let breaking = unreleased.breaking > 0 || unreleased.removed > 0;
    let next = if breaking {
        Version::new(previous.major + 1, 0, 0)
    } else if unreleased.added > 0 {
        Version::new(previous.major, previous.minor + 1, 0)
    } else {
        Version::new(previous.major, previous.minor, previous.patch + 1)
    };
    Ok(next)
}

/// The cut number of a staged version — `Stage::of` has validated the label.
fn cut_of(version: &Version) -> Result<u64, ReleaseError> {
    version
        .pre
        .as_str()
        .rsplit('.')
        .next()
        .and_then(|cut| cut.parse::<u64>().ok())
        .ok_or_else(|| {
            ReleaseError::Version(format!(
                "{}: the pre-release label has no cut number",
                version.pre
            ))
        })
}

fn staged(
    major: u64,
    minor: u64,
    patch: u64,
    stage: Stage,
    cut: u64,
) -> Result<Version, ReleaseError> {
    let pre = Prerelease::new(&format!("{}.{}", stage.name(), cut))
        .map_err(|e| ReleaseError::Version(format!("stage `{}`: {e}", stage.name())))?;
    Ok(Version {
        major,
        minor,
        patch,
        pre,
        build: BuildMetadata::EMPTY,
    })
}

/// What the check decided, for the operator to read before a cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub next: Version,
    pub previous: Option<Version>,
    pub breaking: bool,
}

/// Check the repository against the rules: `cargo_version` is what
/// `Cargo.toml` says (main carries the version being cut),
/// `golden_changed` says whether any `*golden*` path changed since the
/// previous tag.
pub fn check(
    previous: Option<&Version>,
    unreleased: &Unreleased,
    stage: Option<Stage>,
    gates_confirmed: bool,
    cargo_version: &str,
    golden_changed: bool,
) -> Result<Plan, ReleaseError> {
    let next = next_version(previous, unreleased, stage)?;
    if next.pre.is_empty() && !gates_confirmed {
        return Err(ReleaseError::Refused(
            "a stable cut needs the four 1.0.0 gates of docs/VERSIONING.md §7 confirmed with `--gates-confirmed`"
                .into(),
        ));
    }
    let cargo = Version::parse(cargo_version)
        .map_err(|e| ReleaseError::Version(format!("Cargo.toml says `{cargo_version}`: {e}")))?;
    if cargo != next {
        return Err(ReleaseError::Refused(format!(
            "Cargo.toml says {cargo}, the changelog and the previous tag ask for {next} — main carries the version being cut (docs/VERSIONING.md §2a)"
        )));
    }
    if golden_changed && unreleased.breaking == 0 {
        return Err(ReleaseError::Refused(
            "a golden test changed since the previous tag: a golden file is a compatibility contract, so *Unreleased* needs a `**BREAKING …**` line saying what to do"
                .into(),
        ));
    }
    Ok(Plan {
        next,
        previous: previous.cloned(),
        breaking: unreleased.breaking > 0,
    })
}

/// Order two versions the way tags are picked: semver precedence — a
/// pre-release sorts before the release it precedes.
pub fn cmp_versions(a: &Version, b: &Version) -> Ordering {
    a.cmp(b)
}

// -- the repository -----------------------------------------------------------------

/// Run `git` in `dir` and take its stdout; a failure names the command.
fn git(dir: &Path, args: &[&str]) -> Result<String, ReleaseError> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| ReleaseError::Git(format!("git {}: {e}", args.join(" "))))?;
    if !out.status.success() {
        return Err(ReleaseError::Git(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The highest `v…` tag — the previous cut — by version order; `None` when
/// the repository has none yet. `except` is left out: when CI verifies a tag
/// on its own commit, that tag is the cut being verified, not a previous one.
pub fn previous_tag(
    dir: &Path,
    except: Option<&str>,
) -> Result<Option<(String, Version)>, ReleaseError> {
    let list = git(dir, &["tag", "--list", "v*"])?;
    let mut best: Option<(String, Version)> = None;
    for tag in list.lines().map(str::trim).filter(|t| !t.is_empty()) {
        if Some(tag) == except {
            continue;
        }
        let Ok(version) = version_of_tag(tag) else {
            continue; // not a product-version tag: a milestone tag never starts with `v`
        };
        if best
            .as_ref()
            .is_none_or(|(_, v)| cmp_versions(&version, v) == Ordering::Greater)
        {
            best = Some((tag.to_string(), version));
        }
    }
    Ok(best)
}

/// Did any golden test change between `tag` and `HEAD`? A golden file is a
/// compatibility contract (`docs/VERSIONING.md` §9 step 3).
pub fn golden_changed_since(dir: &Path, tag: &str) -> Result<bool, ReleaseError> {
    let changed = git(dir, &["diff", "--name-only", &format!("{tag}..HEAD")])?;
    Ok(changed
        .lines()
        .map(str::trim)
        .any(|path| path.contains("golden")))
}

/// The one product version: `[workspace.package] version`.
pub fn cargo_version(dir: &Path) -> Result<String, ReleaseError> {
    let doc = read_manifest(&dir.join("Cargo.toml"))?;
    let version = doc
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| {
            ReleaseError::Refused("Cargo.toml has no `[workspace.package] version`".into())
        })?;
    Ok(version.to_string())
}

/// Every crate inherits the workspace version — the "one number, one place"
/// rule as a check (`docs/VERSIONING.md` §9 step 1).
pub fn every_crate_inherits(dir: &Path) -> Result<(), ReleaseError> {
    let mut offenders = Vec::new();
    for manifest in crate_manifests(dir)? {
        let doc = read_manifest(&manifest)?;
        let version = doc.get("package").and_then(|p| p.get("version"));
        let inherits = version
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get("workspace"))
            .and_then(toml::Value::as_bool)
            == Some(true);
        let literal = version.and_then(toml::Value::as_str).is_some();
        if literal && !inherits {
            offenders.push(manifest.display().to_string());
        }
    }
    if offenders.is_empty() {
        Ok(())
    } else {
        Err(ReleaseError::Refused(format!(
            "these crates carry a version of their own instead of `version.workspace = true`: {}",
            offenders.join(", ")
        )))
    }
}

/// A manifest as a table, with its path in every error.
fn read_manifest(path: &Path) -> Result<toml::Table, ReleaseError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ReleaseError::Refused(format!("{}: {e}", path.display())))?;
    toml::from_str(&text).map_err(|e| ReleaseError::Refused(format!("{}: {e}", path.display())))
}

/// `Cargo.toml` of the workspace and of every member (`crates/*/`, `cli/`,
/// `tests/`) — by walking, so a new member is covered without a list.
fn crate_manifests(dir: &Path) -> Result<Vec<std::path::PathBuf>, ReleaseError> {
    let mut found = vec![dir.join("Cargo.toml")];
    for parent in ["crates", "cli", "tests"] {
        let Ok(read) = std::fs::read_dir(dir.join(parent)) else {
            continue;
        };
        for entry in read.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file() {
                found.push(manifest);
            }
        }
    }
    Ok(found)
}

/// Does the tree have uncommitted changes? A cut is taken from a commit.
pub fn worktree_clean(dir: &Path) -> Result<bool, ReleaseError> {
    let status = git(dir, &["status", "--porcelain"])?;
    Ok(status.trim().is_empty())
}

/// `HEAD` — the commit a tag made now would point to.
pub fn head(dir: &Path) -> Result<String, ReleaseError> {
    Ok(git(dir, &["rev-parse", "HEAD"])?.trim().to_string())
}

/// The commit a tag points to.
pub fn tag_commit(dir: &Path, tag: &str) -> Result<String, ReleaseError> {
    let commit = git(dir, &["rev-list", "-n", "1", &format!("{tag}^{{commit}}")])?;
    Ok(commit.trim().to_string())
}

/// An annotated tag with the release notes as its message.
pub fn make_tag(dir: &Path, tag: &str, message: &str) -> Result<(), ReleaseError> {
    git(dir, &["tag", "-a", tag, "-m", message])?;
    Ok(())
}

/// Push one tag.
pub fn push_tag(dir: &Path, tag: &str) -> Result<(), ReleaseError> {
    git(dir, &["push", "origin", tag])?;
    Ok(())
}

use std::path::Path;

// -- the command --------------------------------------------------------------------

/// What `latticedb release` was asked to do.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    pub cut: bool,
    pub push: bool,
    pub stage: Option<Stage>,
    pub gates_confirmed: bool,
    pub verify_tag: Option<&'a str>,
}

/// The whole check over the repository at `dir`, returning the report to
/// print. Every step is one of `docs/VERSIONING.md` §9's; a refusal says
/// which and what to do.
pub fn run(dir: &Path, options: Options<'_>) -> Result<String, ReleaseError> {
    let mut report = String::new();
    // Step 1 — one number, one place.
    every_crate_inherits(dir)?;
    let cargo_version = cargo_version(dir)?;
    // CI's form comes first: the tag names this commit, and this commit's
    // version — whatever the rules would derive.
    if let Some(tag) = options.verify_tag {
        let version = version_of_tag(tag)?;
        if version.to_string() != cargo_version {
            return Err(ReleaseError::Refused(format!(
                "tag `{tag}` names {version}, this commit says {cargo_version}"
            )));
        }
        let commit = tag_commit(dir, tag)?;
        if commit != head(dir)? {
            return Err(ReleaseError::Refused(format!(
                "tag `{tag}` points at commit {commit}, not at this commit"
            )));
        }
    }
    // The previous cut, and the notes being released. A tag being verified is
    // the cut, not a previous one: CI runs on its own commit, where the
    // changelog's *Unreleased* section is that tag's release notes.
    let verifying = options.verify_tag;
    let previous = previous_tag(dir, verifying)?;
    let notes = match verifying {
        Some(tag) => unreleased_at_tag(dir, tag)?,
        None => {
            let changelog = std::fs::read_to_string(dir.join("CHANGELOG.md"))
                .map_err(|e| ReleaseError::Changelog(format!("cannot read it: {e}")))?;
            parse_unreleased(&changelog)?
        }
    };
    let golden_changed = match (&previous, verifying) {
        (Some((tag, _)), None) => golden_changed_since(dir, tag)?,
        _ => false,
    };
    // Step 2 — the number is derived.
    let plan = check(
        previous.as_ref().map(|(_, v)| v),
        &notes,
        options.stage,
        options.gates_confirmed,
        &cargo_version,
        golden_changed,
    )?;
    report.push_str(&format!(
        "next {} (previous {})\n",
        plan.next,
        plan.previous
            .map(|v| v.to_string())
            .unwrap_or_else(|| "none — the first cut".into())
    ));
    report.push_str(&format!(
        "the release notes: {} added, {} changed, {} fixed, {} removed, {} breaking line(s); golden tests changed since the previous tag: {}\n",
        notes.added,
        notes.changed,
        notes.fixed,
        notes.removed,
        notes.breaking,
        if golden_changed { "yes" } else { "no" }
    ));
    report.push_str(&format!(
        "Cargo.toml: {cargo_version} — the version being cut\n"
    ));
    if let Some(tag) = verifying {
        report.push_str(&format!(
            "tag {tag} names this commit and its version, and the rules derive it — verified\n"
        ));
        return Ok(report);
    }
    if options.cut {
        // The checklist's steps: a clean tree, then the tag with the notes.
        if !worktree_clean(dir)? {
            return Err(ReleaseError::Refused(
                "the working tree has uncommitted changes — a cut is taken from a commit".into(),
            ));
        }
        let tag = format!("v{}", plan.next);
        let message = format!(
            "LatticeDB {} — see CHANGELOG.md\n\n{}",
            plan.next, notes.text
        );
        make_tag(dir, &tag, &message)?;
        report.push_str(&format!("tagged {tag} at commit {}\n", head(dir)?));
        if options.push {
            push_tag(dir, &tag)?;
            report.push_str(&format!("pushed {tag}\n"));
        } else {
            report.push_str(&format!("push it with: git push origin {tag}\n"));
        }
        report.push_str(&format!(
            "then (docs/VERSIONING.md §6): open the GitHub Release with the same notes; rename *Unreleased* to [{0}] in CHANGELOG.md, bump Cargo.toml to the next version and start a new *Unreleased* section\n",
            plan.next
        ));
    } else {
        report.push_str("the check passes — `latticedb release --cut` tags it\n");
    }
    Ok(report)
}

/// The *Unreleased* section as the tagged commit's changelog had it — on
/// that commit the section IS the tag's release notes (the follow-up commit
/// renames it).
fn unreleased_at_tag(dir: &Path, tag: &str) -> Result<Unreleased, ReleaseError> {
    let text = git(dir, &["show", &format!("{tag}:CHANGELOG.md")])?;
    parse_unreleased(&text)
}
