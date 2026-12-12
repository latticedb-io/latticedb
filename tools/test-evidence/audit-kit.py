#!/usr/bin/env python3
"""The external audit kit (TASKS.md T-509, T-523; owner request 2026-12-08).

    tools/test-evidence/audit-kit.py [--report DIR] [--out DIR] [--name NAME] [--verify-docker]

What an auditor gets — and nothing else: the release server binary (`latticedb`),
the release CLI client (`latticedb-cli`), the Docker server+client stack, a
user-facing guide, runnable examples with their captured transcript on this
build, and the logs/evidence of the client-facing release test sets. No source
code, no internal vocabulary.

  <out>/<NNN>-<date>-<name>/
  ├── README.md              the guide (scanned for internal vocabulary)
  ├── latticedb              the server binary (release build)
  ├── latticedb-cli          the client & embedded tool (release build)
  ├── .dockerignore
  ├── SHA256SUMS
  ├── docker/                Dockerfile, entrypoint.sh, docker-compose.yml
  ├── examples/              schema.txt, tour.txt, audit-log.toml, quickstart.sh, quickstart.out
  └── tests/                 SUMMARY.md, and per set: SUMMARY.md, tests/, evidence/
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

# Client-facing release test sets packaged into the audit kit.
SETS = [
    ("latticedb-cli--client_server_e2e", "real server and CLI client across all four profiles, --config, UDS + TCP+STARTTLS, live shell watch, and server audit export"),
    ("latticedb-cli--client_mode", "dual-mode text and JSON parity across every verb, wire database lifecycle, and auth channels"),
    ("latticedb-cli--acceptance", "every command class on a real database, through the tool"),
    ("latticedb-cli--script_stream", "streaming piped scripts (`script -`) in embedded and client modes"),
    ("latticedb-cli--shell", "interactive shell: live pushed watches, multi-line transactions, cursor paging, keepalive, and .help"),
    ("latticedb-cli--database_cli", "databases: create, list, status, drop, rebuild-from-snapshot; refusals by name"),
    ("latticedb-cli--export_import_cli", "consistent backup export, verified restore import, and refusals"),
    ("latticedb-cli--user_cli", "subjects: create, passwd, list, drop, and key-grammar checks"),
    ("latticedb-cli--audit_cli", "security audit log export and verification"),
    ("latticedb-cli--audit_findings", "regression checks for vector snapshots, --config, guard predicates, trust docs, time-travel bounds, and error formatting"),
    ("latticedb-cli--connect", "connection-string parsing, password-on-CLI refusal, and mode exclusivity"),
    ("latticedb-cli--layout", "configuration search order and relative-path resolution"),
    ("latticedb--init_serve", "Host initialization across layouts and live server startup over UDS and STARTTLS"),
    ("latticedb--config_wpt10", "configuration show, strict validation, and autodetect"),
]

# Internal identifiers that must never leak into black-box kit documentation.
INTERNAL_VOCAB = re.compile(
    r"\b(?:SPEC-0[1-4]|DEC-\d+|TASKS\.md|BACKLOG\.md|BACKLOG|ED-\d+|SQ-\d+|SGT-\d+|WPT-\d+|SFT-\d+|MCT-\d+|T-5\d\d|ARCHITECTURE\.md|ARCHITECTURE\s+§)\b"
)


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


def latest_release_report(out):
    reports = sorted(p for p in out.iterdir() if (p / "INDEX.tsv").exists()) if out.exists() else []
    release = [
        p for p in reports
        if (p / "README.md").exists() and "Build profile: **release**" in (p / "README.md").read_text()
    ]
    if release:
        return release[-1]
    if reports:
        sys.exit(f"no RELEASE report under {out} — run `python3 tools/test-evidence/run.py --release` first")
    sys.exit(f"no report under {out} — run `python3 tools/test-evidence/run.py --release` first")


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
        "# The tests we ran against this release build",
        "",
        "Every test below drove the release binaries (`latticedb` and `latticedb-cli`) as "
        "separate processes, the way a client and operator use them. All passed.",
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
        if passed != len(rows):
            sys.exit(f"set `{slug}` had failing tests ({passed}/{len(rows)})")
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
        lines.append(f"| `{slug}` | {covers} | {len(rows)} | {passed} |")
        (target / "SUMMARY.md").write_text(
            f"# {slug}\n\n"
            f"{covers[0].upper()}{covers[1:]}.\n\n"
            f"{len(rows)} tests, {passed} passed.\n\n"
            "| test | result | seconds |\n|---|---|---|\n"
            + "".join(f"| `{n}` | {r} | {s:.2f} |\n" for n, r, s in rows)
            + "\n## The files here\n\n"
            "- `tests/` — every test's own log, one file per test.\n"
            "- `evidence/<test>/test.jsonl` — for every process the test started: the exact "
            "command line, when it started and ended, and its exit status.\n"
            "- `evidence/<test>/app/` — for every such process: what the binary wrote to its "
            "error stream (`NNNN.stderr.log`) and to its output (`NNNN.stdout`).\n"
        )
    lines += [
        f"| **total** | | **{total}** | **{total}** |",
        "",
        f"In all, {launches} processes of the release binaries were started by these tests; "
        "each has its command line paired beside its own log and output.",
    ]
    (kit_dir / "tests").mkdir(parents=True, exist_ok=True)
    (kit_dir / "tests" / "SUMMARY.md").write_text("\n".join(lines) + "\n")
    return total, launches


def scan_internal_vocab(kit_dir):
    """Fail if any user-facing kit document mentions internal spec/task/decision IDs."""
    checked = [
        kit_dir / "README.md",
        kit_dir / "tests" / "SUMMARY.md",
        kit_dir / "docker" / "Dockerfile",
        kit_dir / "docker" / "entrypoint.sh",
        kit_dir / "docker" / "docker-compose.yml",
        kit_dir / "examples" / "schema.txt",
        kit_dir / "examples" / "tour.txt",
        kit_dir / "examples" / "quickstart.sh",
    ]
    leaks = []
    for path in checked:
        text = path.read_text(errors="replace")
        for m in INTERNAL_VOCAB.finditer(text):
            leaks.append(f"{path.relative_to(kit_dir)}: `{m.group(0)}`")
    if leaks:
        sys.exit("internal vocabulary leaked into kit docs:\n  " + "\n  ".join(leaks))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--report", default=None, help="the release internal report (default: newest release report)")
    parser.add_argument("--out", default=str(DEFAULT_OUT))
    parser.add_argument("--name", default="second-audit-kit")
    parser.add_argument("--verify-docker", action="store_true", help="run verify-docker.sh against the built kit")
    args = parser.parse_args()

    out = pathlib.Path(args.out)
    report = pathlib.Path(args.report) if args.report else latest_release_report(out)
    if "Build profile: **release**" not in (report / "README.md").read_text():
        sys.exit(f"{report} is not a release-binary report — run `run.py --release` first")

    root = HERE.parent.parent
    server_bin = root / "target" / "release" / "latticedb"
    cli_bin = root / "target" / "release" / "latticedb-cli"
    for b, pkg in ((server_bin, "latticedb"), (cli_bin, "latticedb-cli")):
        if not b.exists():
            sys.exit(f"build the release binary first: cargo build --release -p {pkg}")

    version = subprocess.check_output([str(cli_bin), "--version"], text=True).splitlines()[0].split()[1]
    srv_version = subprocess.check_output([str(server_bin), "--version"], text=True).splitlines()[0].split()[1]
    if version != srv_version:
        sys.exit(f"binary version mismatch: latticedb={srv_version}, latticedb-cli={version}")

    date = datetime.date.today().isoformat()
    kit_dir = out / f"{next_number(out):03d}-{date}-{args.name}"
    if kit_dir.exists():
        sys.exit(f"{kit_dir} exists")

    (kit_dir / "docker").mkdir(parents=True)
    (kit_dir / "examples").mkdir()
    shutil.copy2(server_bin, kit_dir / "latticedb")
    shutil.copy2(cli_bin, kit_dir / "latticedb-cli")
    for name in ("Dockerfile", "entrypoint.sh", "docker-compose.yml"):
        text = (KIT / "docker" / name).read_text().replace("{{VERSION}}", version)
        (kit_dir / "docker" / name).write_text(text)
    (kit_dir / "docker" / "entrypoint.sh").chmod(0o755)
    for name in ("schema.txt", "tour.txt", "quickstart.sh"):
        shutil.copy2(KIT / "examples" / name, kit_dir / "examples" / name)
    shutil.copy2(root / "examples" / "audit-log.toml", kit_dir / "examples" / "audit-log.toml")
    shutil.copy2(KIT / ".dockerignore", kit_dir / ".dockerignore")
    (kit_dir / "examples" / "quickstart.sh").chmod(0o755)

    # Run the guide's sequence against the kit's own binaries and keep the transcript.
    transcript = subprocess.run(
        [str(kit_dir / "examples" / "quickstart.sh")],
        capture_output=True,
        text=True,
        env={"PATH": "/usr/bin:/bin", "HOME": str(pathlib.Path.home())},
    )
    if transcript.returncode != 0:
        sys.exit(
            f"the guide's sequence failed on this build (exit {transcript.returncode}):\n"
            f"STDOUT:\n{transcript.stdout[-2000:]}\nSTDERR:\n{transcript.stderr[-2000:]}"
        )
    (kit_dir / "examples" / "quickstart.out").write_text(transcript.stdout)

    tests, launches = copy_tests(report, kit_dir)

    readme = (KIT / "README.md").read_text()
    readme = (
        readme.replace("{{VERSION}}", version)
        .replace("{{DATE}}", date)
        .replace("{{TESTS}}", str(tests))
        .replace("{{SETS}}", str(len(SETS)))
        .replace("{{LAUNCHES}}", str(launches))
    )
    (kit_dir / "README.md").write_text(readme)

    # Verify --help of the packaged CLI also carries zero internal references.
    help_text = subprocess.check_output([str(kit_dir / "latticedb-cli"), "--help"], text=True)
    m = INTERNAL_VOCAB.search(help_text)
    if m:
        sys.exit(f"internal vocabulary `{m.group(0)}` leaked in `latticedb-cli --help`")

    scan_internal_vocab(kit_dir)

    digests = "".join(
        f"{sha256(path)}  {path.relative_to(kit_dir)}\n"
        for path in sorted(kit_dir.rglob("*"))
        if path.is_file() and path.name != "SHA256SUMS"
    )
    (kit_dir / "SHA256SUMS").write_text(digests)
    print(f"{kit_dir}")
    print(f"  latticedb + latticedb-cli {version}; {tests} tests across {len(SETS)} sets, {launches} launches logged")

    if args.verify_docker:
        subprocess.run([str(HERE / "verify-docker.sh"), str(kit_dir)], check=True)


if __name__ == "__main__":
    main()
