# Versioning and releases

> **Status: in force (owner, 2026-11-30).** §1–§9 are decided as written; §9's
> enforcement is implemented (`latticedb release`, CI `release-tag`). The normative meaning of each version axis is the spec that defines
> it; this page is how we use them.

## 1. Two different things called "v1"

| | What it is | Where | Changes |
|---|---|---|---|
| **Spec generation** | the contract: MANIFEST, ARCHITECTURE, the four specs — "frozen v1.0" | the documents | by a decision entry (DEC) only |
| **Product version** | the release number of what we ship: the Host binary, `latticedb-cli`, the crates | `[workspace.package] version` in `Cargo.toml` | at every tag |

Never derive one from the other. The specs' "v1" is the generation of the
*contract*; the product version says how *ready* an implementation of it is.
"LatticeDB 1.0.0" will be the first stable release of spec generation 1.

The roadmap's "V1 scope" keeps its meaning — the scope the 1.0 release
implements — but the product is **not** called 1.0 until it has earned it.

## 2. Stages: what a version number promises

Semantic Versioning 2.0.0, with the pre-release label naming the stage. One
pre-release line, `0.1.0`, runs from the first cut to the first stable release.

| Stage | Version | Entered when | Databases written by it |
|---|---|---|---|
| **Pre-alpha** | — (milestone tags only) | M0–M2: crates built and tested in isolation | n/a |
| **alpha** | `0.1.0-alpha.N` | **now** — the kernel is assembled and the full CLI drives it (M3) | may not open in the next alpha. Recreate, or rebuild from the journal. Every such change is a `BREAKING` line in the changelog |
| **beta** | `0.1.0-beta.N` | an outside developer can install it and use it through a supported client: the listeners and the Kotlin SDK exist, and the comprehensive test pass (T-320) is green | a newer beta opens an older beta's database, or says exactly how to rebuild it |
| **rc** | `0.1.0-rc.N` | M5 hardening passed the full acceptance gate (T-505) and the Supervisor signed it | same as 1.0 — no format change after rc without going back to beta |
| **stable** | `1.0.0` | the four gates in §7 | migration path for every later format change; never silent |

`N` grows by one at every tag. Between tags, `main` carries the *next*
version with its label — today `0.1.0-alpha.2`.

**Why not number minors by milestone (`0.3.0-alpha.1` for M3)?** It ties a
public number to an internal plan, and the plan already changed once (the
sequence re-cut). The pre-release number carries the progress; the changelog
says which milestone a cut belongs to.

## 2a. X.Y.Z — what each number means and when it moves

The product version is three numbers, `X.Y.Z`, read **major.minor.patch**,
plus the stage label before 1.0:

```
0 . 1 . 0 - alpha . 2
│   │   │          └ the cut: +1 at every tag
│   │   └─────────── the stage: alpha → beta → rc → (nothing)
│   │   └ the stage line stays 0.1.0 until 1.0.0
│   └─────────────── Z  PATCH
└─────────────────── (before 1.0.0 the first two numbers do not move)
```

| Number | Name | It moves when… | The question to ask |
|---|---|---|---|
| **X** | major | something a user depends on **changes incompatibly**: a database the previous version wrote needs a migration; a config that worked no longer starts; the wire protocol changes in a way old clients cannot talk; a CLI command or flag is removed or changes its meaning | *Did the user have to do anything?* |
| **Y** | minor | something **new and compatible**: a new command, a new schema op, a new config key, a new read shape, faster — and nothing that worked stops working | *Can the user do something new without changing anything?* |
| **Z** | patch | something **wrong is now right**, and nothing else changed: a bug fix, a clearer error message, a documentation fix | *Was it broken, is it fixed, is that all?* |

Examples from this project, once 1.0 exists: a new schema op → **Y**; a new
`latticedb-cli` flag → **Y**; a cursor that returned a wrong page → **Z**;
a journal layout change that makes old databases need a rebuild → **X**.

**Before 1.0.0 the rules are relaxed — by design.** While the first number
is `0`, users are told to expect anything: X and Y stay `0.1` and only the
stage label and the cut number move (`0.1.0-alpha.7` → `-alpha.8`). A change
that would be an **X** later is simply a `BREAKING` line in the changelog —
alpha promises nothing about databases, beta promises "newer opens older".
That is exactly why the product is not called 1.0 yet.

**Within one cut**, `main` carries the version the next tag will name, so a
build always knows what it is.

## 3. One product version, seven versioned parts

The product version is the one users see. These parts have their own
versions because each one gates something different:

| Part | Lives in | Bumped when | What it decides |
|---|---|---|---|
| product | `Cargo.toml` `[workspace.package] version`; `latticedb --version`, `latticedb-cli --version` | every tag | the release |
| wire protocol | `WIRE_PROTOCOL_MAJOR.MINOR` (SPEC-02 §3) | a DEC adds a message or field → minor; an incompatible change → major | a client and a server can talk: same major, client minor ≤ server minor |
| storage formats | snapshot `FORMAT_VERSION`, part `PART_VERSION`, the journal framing | a DEC changes a layout | can this binary open this database |
| host config | the TOML schema and `PROFILE_VERSION` | a key is added, renamed or removed | does an existing config file still start the server |
| catalog | per-database `schema_epoch` | every schema txn | internal — never a product version |
| template bundles | `Bundle.version` | a template changes (a new version is a new bundle) | idempotent install |
| specs | "v1" + the DEC logs | the architect pair | the contract |

Compatibility promises per stage:

| | alpha | beta | 1.0 |
|---|---|---|---|
| wire protocol | changes freely, noted | minor only; a client of beta.N talks to beta.N+1 | minor only, deprecated over two minors |
| storage formats | changes freely, noted | newer opens older, or rebuilds from the journal | migration path + release note; a major product version if ever broken |
| host config | changes freely, noted | a renamed key keeps its old name for one stage with a startup warning | same as beta |
| CLI grammar | changes freely, noted | flags may be added; removal is noted | removal only at a major version |

## 4. Tags and changelog

- **Version tags** `vX.Y.Z[-stage.N]` — annotated, pushed with the commit they
  name. **Milestone tags** (`m3-…`, AGENTS rule 9) stay: they mark review
  ranges for the Supervisor. A version tag is cut at each milestone completion
  and whenever an installable build is wanted in between.
- **`CHANGELOG.md`** (Keep a Changelog format). Every change a user could
  notice adds a line under *Unreleased* — Added / Changed / Fixed / Removed /
  Breaking — citing its task and DEC. A tag turns *Unreleased* into that
  version's section. Agent-facing changes that no user sees (a refactor, a
  test) do not go in.
- **`main` is always releasable**: CI green is the merge condition, so a tag
  can be cut from any commit on `main`.

## 5. GitHub

- **Badges** in `README.md`: CI, the version and stage, the license, the spec
  generation. The CI badge is the truth the others borrow.
- **CI** (`.github/workflows/ci.yml`): fmt, `clippy -D warnings`, every test —
  on `main` and on pull requests. The full acceptance gate (T-505) joins as a
  second workflow when it exists.
- **Releases**: a version tag gets a GitHub Release whose notes are the
  changelog section, with the binaries (`latticedb`, `latticedb-cli`,
  linux-x86_64) and a `SHA256SUMS` — from the first build that has the
  listeners (T-319). Until then a release is source-only.
- **crates.io**: not before 1.0.0. Betas are installed from a tag.

## 6. The release checklist

1. `cargo test --workspace`, `cargo fmt --check`, `cargo clippy --workspace
   --all-targets -- -D warnings` — green.
2. `CHANGELOG.md` *Unreleased* is complete; every `BREAKING` line says what to
   do.
3. `Cargo.toml` carries the version being cut; `latticedb --version` prints it.
4. `TASKS.md` and `STATE.md` are current.
5. Tag `v…` annotated with the changelog section; push the tag.
6. Open the GitHub Release with the same notes.
7. Bump `main` to the next version (`0.1.0-alpha.N+1`) and start a new
   *Unreleased* section.

## 7. The 1.0.0 gates — all four, none waived

1. **Tested:** the full acceptance gate T-505 is green — every SGT / WPT / SFT
   / MCT id in the four specs — and the Supervisor signed it.
2. **Used by others:** at least one external user ran a beta on real data and
   reported no loss or corruption.
3. **Used by us:** another project runs LatticeDB in real work (dogfooding)
   across at least one version upgrade without losing data. That project is
   named when beta starts; what it hits is filed in `BACKLOG.md`.
4. **Promised in writing:** the 1.0 column of §3 is the policy, and every
   known limitation is in the release notes.

## 8. The owner's decisions (2026-11-30)

| # | Question | Decision |
|---|---|---|
| 1 | The naming line | as recommended: `0.1.0-alpha.N → -beta.N → -rc.N → 1.0.0` (§2), not milestone-numbered minors |
| 2 | When beta starts | as recommended: when an outsider can install and use it — listeners + Kotlin SDK, after T-320 (end of M4) |
| 3 | crates.io | as recommended: at 1.0.0; betas from tags |
| 4 | A rule for AGENTS.md | agreed — AGENTS.md rule 13, "Version discipline" |
| 5 | The dogfooding project | named after v1 (M5 passed), when the owner picks the project; until then gate 3 of §7 is open by design |

## 9. Making it binding — in force 2026-11-30 (the owner's question: "how to strongly implement it")

A version rule that depends on remembering is not a rule. Six steps turn §2–§6 into
things a machine refuses to violate:

1. **One number, one place** — done: `[workspace.package] version`, every crate
   `version.workspace = true`. A test asserts no crate carries a version of its own.
2. **The number is derived, never chosen.** One command (`cargo run -p latticedb --
   release`, or an xtask) computes the next version from `CHANGELOG.md` *Unreleased*
   and the previous tag, and refuses to tag anything else: before 1.0.0 the line stays
   `0.1.0`, the stage is the one §2 says we are in, the cut grows by one; from 1.0.0 on,
   a `BREAKING` line or a *Removed* section ⇒ `X+1.0.0`, an *Added* section ⇒
   `X.Y+1.0`, otherwise ⇒ `X.Y.Z+1`.
3. **A golden file is a compatibility contract.** Any change under a `*golden*` test
   since the previous tag (the CLI grammar, value literals, record layouts) requires a
   `BREAKING` line — the command refuses otherwise. "Z is only a fix" becomes
   checkable.
4. **A tag names its own commit.** CI, on every `v*` tag, builds and checks that
   `latticedb --version` and `latticedb-cli --version` print the tag; a mismatch fails
   the tag.
5. **The checklist is the command.** §6's steps 1–3 and 5–7 are what it runs; a human
   cannot skip them, only decide to run it.
6. **A rule in AGENTS.md** ("Version discipline", §8 #4) so every session follows it
   between releases: a changelog line per visible change, `main` always releasable.

Steps 2–5 are one command and one CI job, **in force since 2026-11-30** (landed
ahead of the listeners, which it waits on nothing for):

```
latticedb release                 # the check: derive the next version, verify the repository
latticedb release --cut [--push]  # tag HEAD with it (the notes as the tag message), push
latticedb release --verify-tag v… # CI's form: the tag names this commit and its version
    [--stage alpha|beta|rc|stable] [--gates-confirmed]
```

It reads `CHANGELOG.md` and the previous `v…` tag, derives the version, and refuses:
a `Cargo.toml` that is not the derived version; a golden test changed with no
`**BREAKING …**` line; a stage going backwards; a stable cut without
`--gates-confirmed` (the four gates of §7 are a human's to confirm); a dirty tree
at a cut; a crate carrying a version of its own; a tag naming another commit's
version (the CI job `release-tag`, on every `v…` tag). Tests:
`crates/latticedb/tests/release_check.rs` (11, over a temporary git repository).
Step 6 is AGENTS.md rule 13.

**When minors start.** After `1.0.0` — the owner's reading, confirmed. Until then X and
Y stay `0.1` (§2a): a breaking change costs a `BREAKING` line, nothing more, which is
exactly what the pre-1.0 stage is for. The first compatible addition after 1.0.0 is
`1.1.0`; the first fix after it is `1.1.1`; anything we already know will break
compatibility should therefore land before 1.0.0, where it is free.

## 10. Done on 2026-11-30

This page; `CHANGELOG.md`; the README badges; the product version set to
`0.1.0-alpha.1` and the first version tag `v0.1.0-alpha.1` cut at that commit.
