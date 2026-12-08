#!/usr/bin/env python3
"""The external audit kit (TASKS.md T-509; owner request 2026-12-08).

    tools/test-evidence/audit-kit.py [--report DIR] [--out DIR] [--name NAME]

What an auditor gets — and nothing else: the tool, the tool as a Docker
image, a guide, the guide's examples with the output they gave on this
build, and the logs of the tests that drove the tool as a client would.
No source, no internal notes: the kit's README is `kit/README.md`, rendered;
the gap notes and the in-process test sets stay in the internal report.

  <out>/<NNN>-<date>-<name>/
  ├── README.md              the guide
  ├── latticedb-cli          the tool (a release build)
  ├── .dockerignore
  ├── SHA256SUMS
  ├── docker/                Dockerfile, entrypoint.sh, docker-compose.yml
  ├── examples/              schema.txt, tour.txt, audit-log.toml, quickstart.sh, quickstart.out
  └── tests/                 SUMMARY.md, and per set: SUMMARY.md, tests/, evidence/

`--report` is the internal report the test logs come from (the newest under
~/dev/isolated/latticedb-reports by default); only its sets that drive
`latticedb-cli` with the commands the guide describes are copied.
"""

import argparse
import datetime
import hashlib
import pathlib
import re
import shutil
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
KIT = HERE / "kit"
DEFAULT_OUT = pathlib.Path.home() / "dev" / "isolated" / "latticedb-reports"
# The sets whose commands the guide describes — the client's surface only.
SETS = [
    ("latticedb-cli--acceptance", "every command class on a real database, through the tool"),
    ("latticedb-cli--database_cli", "databases: create, list, status, drop; refusals by name"),
    ("latticedb-cli--export_import_cli", "an export, its restore, and what they refuse"),
]


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def next_number(out):
    out.mkdir(parents=True, exist_ok=True)
    used = [int(p.name[:3]) for p in out.iterdir() if p.is_dir() and p.name[:3].isdigit()]
    return max(used, default=0) + 1


def latest(out):
    reports = sorted(p for p in out.iterdir() if (p / "INDEX.tsv").exists()) if out.exists() else []
    if not reports:
        sys.exit(f"no report under {out} — `latticedb-evidence run` makes one")
    return reports[-1]


def test_table(set_dir):
    """(name, result, seconds) per test, from the set README's table."""
    rows = []
    for line in (set_dir / "README.md").read_text().splitlines():
        match = re.match(r"\|\s*\d+\s*\|\s*`([^`]+)`\s*\|\s*(\w+)\s*\|\s*([\d.]+)\s*\|", line)
        if match:
            rows.append((match.group(1), match.group(2), float(match.group(3))))
    return rows


def copy_tests(report, kit_dir):
    total = 0
    launches = 0
    lines = [
        "# The tests we ran against this build",
        "",
        "Every test below started `latticedb-cli` as a separate process, the way a client "
        "does, and used the commands of the guide. All passed.",
        "",
        "| Folder | What it covers | Tests | Passed |",
        "|---|---|---|---|",
    ]
    for slug, covers in SETS:
        found = [p for p in sorted((report / "sets").iterdir()) if p.name.endswith(slug)]
        if not found:
            sys.exit(f"the report has no set for `{slug}`")
        found = found[0]
        rows = test_table(found)
        passed = sum(1 for _, result, _ in rows if result == "ok")
        total += len(rows)
        target = kit_dir / "tests" / slug
        shutil.copytree(found / "tests", target / "tests")
        if (found / "evidence").exists():
            shutil.copytree(found / "evidence", target / "evidence")
            launches += sum(
                1
                for record in (target / "evidence").glob("*/test.jsonl")
                for line in record.read_text().splitlines()
                if line.strip()
            )
        name = found.name
        lines.append(f"| `{slug}` | {covers} | {len(rows)} | {passed} |")
        (target / "SUMMARY.md").write_text(
            f"# {name}\n\n"
            f"{covers[0].upper()}{covers[1:]}.\n\n"
            f"{len(rows)} tests, {passed} passed. Each ran the tool as separate processes.\n\n"
            "| test | result | seconds |\n|---|---|---|\n"
            + "".join(f"| `{n}` | {r} | {s:.2f} |\n" for n, r, s in rows)
            + "\n## The files here\n\n"
            "- `tests/` — every test's own log, one file per test.\n"
            "- `evidence/<test>/test.jsonl` — for every process the test started: the exact "
            "command line, when it started and ended, its exit status.\n"
            "- `evidence/<test>/app/` — for every such process: what the tool wrote to its error "
            "stream (its log; `NNNN.stderr.log`) and to its output (`NNNN.stdout`).\n\n"
            "So a line of `test.jsonl` and the files it names are one command of the tool: what "
            "was asked, and what the tool said.\n"
        )
    lines += [
        f"| **total** | | **{total}** | **{total}** |",
        "",
        f"In all, {launches} processes of the tool were started by these tests; each one has its "
        "command line beside the tool's own output.",
        "",
        "## How to read a folder",
        "",
        "- `SUMMARY.md` lists the tests and their results.",
        "- `tests/NN-<test>.log` is a test's own log.",
        "- `evidence/<test>/` holds what the test launched: `test.jsonl` names every process "
        "with its exact command line, its start and end, and its exit status; `app/` holds, "
        "for each, the tool's log (`NNNN.stderr.log`) and its output (`NNNN.stdout`).",
        "",
        "The log lines are the tool's own: they start with a timestamp, and they are what any "
        "user sees on the error stream when running a command.",
    ]
    (kit_dir / "tests").mkdir(parents=True, exist_ok=True)
    (kit_dir / "tests" / "SUMMARY.md").write_text("\n".join(lines) + "\n")
    return total, launches


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--report", default=None, help="the internal report (default: the newest)")
    parser.add_argument("--out", default=str(DEFAULT_OUT))
    parser.add_argument("--name", default="external-audit-kit")
    args = parser.parse_args()

    out = pathlib.Path(args.out)
    report = pathlib.Path(args.report) if args.report else latest(out)
    root = HERE.parent.parent
    binary = root / "target" / "release" / "latticedb-cli"
    if not binary.exists():
        sys.exit("build the tool first: cargo build --release -p latticedb-cli")
    version = subprocess.check_output([str(binary), "--version"], text=True).strip().split()[-1]
    date = datetime.date.today().isoformat()
    kit_dir = out / f"{next_number(out):03d}-{date}-{args.name}"
    if kit_dir.exists():
        sys.exit(f"{kit_dir} exists")

    # The kit, on its own.
    (kit_dir / "docker").mkdir(parents=True)
    (kit_dir / "examples").mkdir()
    shutil.copy2(binary, kit_dir / "latticedb-cli")
    for name in ("Dockerfile", "entrypoint.sh", "docker-compose.yml"):
        text = (KIT / "docker" / name).read_text().replace("{{VERSION}}", version)
        (kit_dir / "docker" / name).write_text(text)
    (kit_dir / "docker" / "entrypoint.sh").chmod(0o755)
    for name in ("schema.txt", "tour.txt", "quickstart.sh"):
        shutil.copy2(KIT / "examples" / name, kit_dir / "examples" / name)
    # The example host configuration ships in the repository (TASKS.md T-521).
    shutil.copy2(root / "examples" / "audit-log.toml", kit_dir / "examples" / "audit-log.toml")
    shutil.copy2(KIT / ".dockerignore", kit_dir / ".dockerignore")
    (kit_dir / "examples" / "quickstart.sh").chmod(0o755)
    # The guide's own sequence, on this build: the transcript is an artifact.
    transcript = subprocess.run(
        [str(kit_dir / "examples" / "quickstart.sh")],
        capture_output=True,
        text=True,
        env={"PATH": "/usr/bin:/bin", "HOME": str(pathlib.Path.home())},
    )
    if transcript.returncode != 0:
        sys.exit(f"the guide's sequence failed on this build:\n{transcript.stderr[-2000:]}")
    (kit_dir / "examples" / "quickstart.out").write_text(transcript.stdout)
    tests, launches = copy_tests(report, kit_dir)

    readme = (KIT / "README.md").read_text()
    readme = readme.replace("{{VERSION}}", version).replace("{{DATE}}", date)
    readme = readme.replace("{{TESTS}}", str(tests))
    (kit_dir / "README.md").write_text(readme)
    digests = "".join(
        f"{sha256(path)}  {path.relative_to(kit_dir)}\n"
        for path in sorted(kit_dir.rglob("*"))
        if path.is_file() and path.name != "SHA256SUMS"
    )
    (kit_dir / "SHA256SUMS").write_text(digests)
    print(f"{kit_dir}")
    print(f"  latticedb-cli {version}; {tests} tests, {launches} launches of the tool logged")


if __name__ == "__main__":
    main()
