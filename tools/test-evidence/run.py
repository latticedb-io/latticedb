#!/usr/bin/env python3
"""Test evidence report (TASKS.md T-509; owner request 2026-12-08).

    tools/test-evidence/run.py [--out DIR] [--name NAME] [--jobs N] [--only REGEX]

Runs every test of the workspace — unit, integration, e2e, smoke and the
seeded oracles — and keeps a log for each, plus the canonical CI run:

  1. `cargo fmt --check`, `cargo clippy … -D warnings`, `cargo test
     --workspace` and `cargo test --workspace --doc`: the gates as CI runs
     them, each saved whole.
  2. Every test target built once (`cargo test --workspace --no-run`), every
     test function run alone in its own process (`--exact --nocapture`), its
     output, exit status and wall-clock window saved. Tests that launch a
     product binary do it through `latticedb_tests::evidence` with
     `LATTICEDB_EVIDENCE_DIR` set, so each launch leaves a PAIR: the test's
     record (`test.jsonl`: argv, start, end, exit, pid) and the
     application's own log (`app/<step>.stderr.log`).
  3. Every pair is checked on three attributes and written to `pair.json`:
     the time window (all log timestamps inside the recorded start..end),
     the event sequence against the argv (a command that opens a database
     logs `kernel.opened`, …), and the ids the product answers with against
     the ids it logs.

The report is a numbered, named directory of numbered, named sets:

    <out>/<NNN>-<date>-<name>/README.md          the run: totals, compliance
    <out>/<NNN>-<date>-<name>/INDEX.tsv          every set on one line
    <out>/<NNN>-<date>-<name>/logs/              the gates' logs
    <out>/<NNN>-<date>-<name>/sets/<NNN>-<level>-<package>--<target>/
        README.md     what the set covers, its pairs, its KNOWN GAPS
        tests/NN-<test>.log
        evidence/<test>/{test.jsonl,app/*}       pairs (e2e sets)
        pair.json

A gap note comes from `gaps.toml` beside this file (curated: what the test
does not show, and the task that closes it) and from the test's own source
(the ED-/SQ- entries it names, with their BACKLOG status).
"""

import argparse
import concurrent.futures
import datetime
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
DEFAULT_OUT = pathlib.Path.home() / "dev" / "isolated" / "latticedb-reports"
EVIDENCE = "LATTICEDB_EVIDENCE_DIR"
TEST_TIMEOUT_S = 900
GATE_TIMEOUT_S = 3600

# ---- what each test target is ------------------------------------------------
# (package, target) -> level, when the level is not "an integration test
# file" by default. A lib's or a bin's own test binary is a unit set.

UNIT_FILES = {
    ("latticedb-cli", "grammar_golden"),
    ("latticedb-cli", "value_golden"),
    ("lattice-tx", "records_golden"),
    ("latticedb", "ci_workflow"),
    ("latticedb-tests", "async_free_kernel"),
}
SMOKE_FILES = {
    ("latticedb", "smoke_sft1"),
    ("latticedb", "cli_smoke_binary"),
    ("latticedb-tests", "skeleton"),
}
# These drive a real product binary; each records pairs.
E2E_FILES = {
    ("latticedb-cli", "acceptance"),
    ("latticedb-cli", "audit_cli"),
    ("latticedb-cli", "audit_findings"),
    ("latticedb-cli", "client_mode"),
    ("latticedb-cli", "client_server_e2e"),
    ("latticedb-cli", "connect"),
    ("latticedb-cli", "database_cli"),
    ("latticedb-cli", "export_import_cli"),
    ("latticedb-cli", "layout"),
    ("latticedb-cli", "script_stream"),
    ("latticedb-cli", "shell"),
    ("latticedb-cli", "user_cli"),
    ("latticedb-cli", "wire_parity"),
    ("latticedb", "host_serve"),
    ("latticedb", "init_serve"),
    ("lattice-pooler", "binary"),
}
# The "fuzz" level of the specs, as this repository carries it: seeded oracles.
ORACLE_FILES = {
    ("lattice-tx", "kernel_oracle"),
    ("lattice-storage", "determinism_oracle"),
}
# A set that spawns a product binary in some tests only.
E2E_PARTIAL = {("latticedb", "config_wpt10")}
# In-process, over live sockets (the listener runs inside the test binary).
LIVE_SOCKETS = {
    ("latticedb", "serve"),
    ("latticedb", "reads"),
    ("latticedb", "tls"),
    ("latticedb", "wpt_sockets"),
    ("latticedb", "admin"),
    ("latticedb", "schema_plane"),
    ("latticedb", "event_references"),
    ("latticedb", "operator_block"),
    ("lattice-pooler", "pooler"),
}
LEVEL_ORDER = {"unit": 1, "integration": 2, "e2e": 3, "smoke": 4, "fuzz": 5}


def classify(package, target, kinds):
    key = (package, target)
    if key in UNIT_FILES:
        return "unit"
    if key in SMOKE_FILES:
        return "smoke"
    if key in E2E_FILES or key in E2E_PARTIAL:
        return "e2e"
    if key in ORACLE_FILES:
        return "fuzz"
    if kinds == ["test"]:
        return "integration"
    return "unit"


# ---- building and listing -----------------------------------------------------


def repo_root():
    return pathlib.Path(
        subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
    )


def build(root, release=False):
    """Every test executable of the workspace: (package, target, kinds, path)."""
    cmd = ["cargo", "test", "--workspace", "--no-run", "--message-format=json"]
    if release:
        cmd.insert(3, "--release")
    run = subprocess.run(
        cmd,
        cwd=root,
        capture_output=True,
        text=True,
    )
    if run.returncode != 0:
        sys.exit(run.stderr[-4000:])
    found = {}
    names = {}

    def package_name(manifest):
        # The directory is not the name (`cli/` is `latticedb-cli`).
        if manifest not in names:
            names[manifest] = tomllib.loads(pathlib.Path(manifest).read_text())["package"]["name"]
        return names[manifest]

    for line in run.stdout.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        profile = message.get("profile") or {}
        if (
            message.get("reason") == "compiler-artifact"
            and profile.get("test")
            and message.get("executable")
            and str(message.get("package_id", "")).startswith("path+file://")
        ):
            package = package_name(message["manifest_path"])
            target = message["target"]["name"]
            found[(package, target, tuple(message["target"]["kind"]))] = message["executable"]
    sets = []
    for (package, target, kinds), exe in sorted(found.items()):
        kinds = list(kinds)
        level = classify(package, target, kinds)
        # A lib and its bin share a target name: the kind tells the sets apart.
        slug = f"{package}--{target}" + ("-" + "+".join(kinds) if kinds != ["test"] else "")
        sets.append(
            {
                "package": package,
                "target": target,
                "kinds": kinds,
                "exe": exe,
                "level": level,
                "slug": slug,
                "file": source_of(root, package, target, kinds),
            }
        )
    sets.sort(key=lambda s: (LEVEL_ORDER[s["level"]], s["package"], s["target"]))
    return sets


def source_of(root, package, target, kinds):
    """The test file (integration) or the package directory (unit)."""
    for manifest in root.rglob("Cargo.toml"):
        if "target" in manifest.parts:
            continue
        try:
            name = tomllib.loads(manifest.read_text())["package"]["name"]
        except Exception:
            continue
        if name != package:
            continue
        if kinds == ["test"]:
            found = manifest.parent / "tests" / f"{target}.rs"
            return found if found.exists() else None
        return manifest.parent
    return None


def list_tests(exe):
    run = subprocess.run([exe, "--list", "--format", "terse"], capture_output=True, text=True)
    if run.returncode != 0:
        sys.exit(f"{exe} --list failed: {run.stderr[-2000:]}")
    return [
        line[: -len(": test")]
        for line in run.stdout.splitlines()
        if line.endswith(": test")
    ]


# ---- running ------------------------------------------------------------------

ANSI = re.compile(r"\x1b\[[0-9;]*m")


def run_one(sets_dir, item, test, index):
    """Run one test alone, with evidence on; keep its log and its window."""
    evidence = sets_dir / "evidence"
    env = dict(os.environ, **{EVIDENCE: str(evidence)})
    argv = [item["exe"], "--exact", test, "--nocapture"]
    start = time.time_ns()
    status = "ok"
    try:
        run = subprocess.run(
            argv, env=env, capture_output=True, text=True, timeout=TEST_TIMEOUT_S
        )
        code, out = run.returncode, run.stdout + run.stderr
        if code != 0:
            status = "FAILED"
    except subprocess.TimeoutExpired as expired:
        def as_text(part):
            return part.decode(errors="replace") if isinstance(part, bytes) else (part or "")

        code = -1
        out = as_text(expired.stdout) + as_text(expired.stderr)
        out += f"\n[report] timed out after {TEST_TIMEOUT_S}s\n"
        status = "TIMEOUT"
    end = time.time_ns()
    log = sets_dir / "tests" / f"{index:02d}-{test}.log"
    log.parent.mkdir(parents=True, exist_ok=True)
    log.write_text(
        f"# {item['package']} / {item['target']} :: {test}\n"
        f"# {item['exe']} --exact {test} --nocapture\n"
        f"# start {ns_iso(start)}  end {ns_iso(end)}  exit {code}  {status}\n"
        + ANSI.sub("", out)
    )
    return {
        "name": test,
        "status": status,
        "exit": code,
        "start_ns": start,
        "end_ns": end,
        "seconds": (end - start) / 1e9,
        "log": str(log.relative_to(sets_dir)),
    }


def run_set(sets_root, number, item, jobs_per_set=1):
    sets_dir = sets_root / f"{number:03d}-{item['level']}-{item['slug']}"
    if sets_dir.exists():
        shutil.rmtree(sets_dir)
    (sets_dir / "tests").mkdir(parents=True)
    tests = list_tests(item["exe"])
    item = dict(item, number=number, dir=sets_dir, tests=[], tests_listed=len(tests))
    started = time.time_ns()
    for index, test in enumerate(tests, 1):
        item["tests"].append(run_one(sets_dir, item, test, index))
    item["seconds"] = (time.time_ns() - started) / 1e9
    return item


def gates(root, logs, release=False):
    """The CI gates, each saved whole."""
    logs.mkdir(parents=True, exist_ok=True)
    test_cmd = ["cargo", "test", "--workspace"] + (["--release"] if release else [])
    doc_cmd = ["cargo", "test", "--workspace", "--doc"] + (["--release"] if release else [])
    results = []
    for number, (name, argv) in enumerate(
        [
            ("cargo-fmt-check", ["cargo", "fmt", "--all", "--", "--check"]),
            (
                "cargo-clippy",
                ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
            ),
            ("cargo-test-workspace", test_cmd),
            ("cargo-test-doc", doc_cmd),
        ],
        1,
    ):
        start = time.time_ns()
        try:
            run = subprocess.run(argv, cwd=root, capture_output=True, text=True, timeout=GATE_TIMEOUT_S)
            code, text = run.returncode, run.stdout + run.stderr
        except subprocess.TimeoutExpired:
            code, text = -1, f"[report] timed out after {GATE_TIMEOUT_S}s\n"
        path = logs / f"{number:02d}-{name}.log"
        path.write_text(
            f"# {' '.join(argv)}\n# start {ns_iso(start)}  exit {code}\n" + ANSI.sub("", text)
        )
        results.append(
            {
                "name": name,
                "exit": code,
                "log": str(path.name),
                "seconds": (time.time_ns() - start) / 1e9,
                "test_result_lines": len(re.findall(r"^test result:", text, re.M)),
                "passed": sum(
                    int(m.group(1))
                    for m in re.finditer(r"^test result: \w+\. (\d+) passed", text, re.M)
                ),
                "failed_binaries": len(re.findall(r"^test result: FAILED", text, re.M)),
            }
        )
        print(f"gate {name}: exit {code}", flush=True)
    return results


# ---- time ---------------------------------------------------------------------

ISO = re.compile(r"(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)(?:\.(\d{1,9}))?Z")


def ns_iso(ns):
    seconds, rest = divmod(ns, 1_000_000_000)
    return (
        datetime.datetime.fromtimestamp(seconds, datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%S"
        )
        + f".{rest:09d}Z"
    )


def iso_ns(text):
    match = ISO.match(text or "")
    if not match:
        return None
    y, mo, d, h, mi, s, frac = match.groups()
    try:
        seconds = int(
            datetime.datetime(
                int(y), int(mo), int(d), int(h), int(mi), int(s), tzinfo=datetime.timezone.utc
            ).timestamp()
        )
    except ValueError:
        return None
    return seconds * 1_000_000_000 + int((frac or "0").ljust(9, "0"))


# ---- the application's log lines ---------------------------------------------

TEXT_LINE = re.compile(r"^\S*?(\d{4}-\d\d-\d\dT[\d:.]+Z)\s+(\w+)\s+(\S+?):\s?(.*)$")
FIELD = re.compile(r'(\w+)=("(?:[^"\\]|\\.)*"|\S+)')


def log_lines(path):
    """(timestamp_ns | None, target, event, fields) per line of a product log."""
    lines = []
    if not path.exists():
        return lines
    for raw in path.read_text(errors="replace").splitlines():
        raw = ANSI.sub("", raw).rstrip("\r")
        if not raw.strip():
            continue
        if raw.startswith("{"):
            try:
                value = json.loads(raw)
            except ValueError:
                lines.append((None, None, None, {}, raw))
                continue
            fields = {k: v for k, v in value.items() if k not in ("timestamp", "level", "target", "event", "message")}
            lines.append((iso_ns(value.get("timestamp")), value.get("target"), value.get("event"), fields, raw))
            continue
        match = TEXT_LINE.match(raw)
        if not match:
            lines.append((None, None, None, {}, raw))
            continue
        fields = {k: v.strip('"') for k, v in FIELD.findall(match.group(4))}
        lines.append((iso_ns(match.group(1)), match.group(3), fields.pop("event", None), fields, raw))
    return lines


# What a successful command makes the product log, by binary and subcommand.
# `argv[0]` is the program: only the CLI opens a database on a data command.
def expected_events(argv):
    program = pathlib.PurePath(argv[0]).name if argv and argv[0] else ""
    args = argv[1:]

    def after(word):
        at = args.index(word)
        return args[at + 1] if at + 1 < len(args) else None

    if "--help" in args or "--version" in args:
        return []
    if program.endswith("lattice-pooler"):
        return ["pooler.started"] if "--config" in args else []
    warn_profile = (
        ("--profile" in args and after("--profile") in ("server", "analytics"))
        or any(
            tag in arg
            for arg in args
            for tag in ("serve-server", "serve-analytics")
        )
    )
    if program == "latticedb":
        first = args[0] if args else ""
        if first == "serve":
            return [] if warn_profile else ["kernel.opened"]
        if first == "init":
            return (
                ["security.subject_created"]
                if warn_profile
                else ["kernel.created", "security.subject_created"]
            )
        return []
    # Client-mode CLI connects over the wire and opens no local kernel.
    if "--connect" in args:
        return []
    # A custom `--config` file may set `log_level = "warn"` or redirect
    # `log_dest` to a file rather than stderr.
    if "--config" in args:
        return []
    embedded = any(flag in args for flag in ("--dir", "--host", "--profile"))
    if "database" in args:
        if not embedded or warn_profile:
            return []
        return {
            "create": ["kernel.created"],
            "export": ["kernel.opened", "kernel.checkpoint"],
            "import": ["kernel.opened"],
            "rebuild-from-snapshot": ["kernel.opened"],
        }.get(after("database"), [])
    if "user" in args:
        return {
            "create": ["security.subject_created"],
            "passwd": ["security.subject_password_changed"],
            "drop": ["security.subject_dropped"],
        }.get(after("user"), [])
    if "audit" in args:
        return []
    if "checkpoint" in args or "reindex" in args or "status" in args:
        return ["kernel.opened"] if (embedded and not warn_profile) else []
    if "verify" in args or "script" in args or "shell" in args:
        # `verify` opens copies under the temp dir in-process; a script or
        # shell is one session whose commands are not logged one by one.
        return []
    if "--profile" in args and not warn_profile:
        return ["kernel.opened"]
    return []


def stdout_objects(path):
    """JSON Lines the product answered with, when it did."""
    objects = []
    if not path.exists():
        return objects
    for raw in path.read_text(errors="replace").splitlines():
        if raw.startswith("{"):
            try:
                value = json.loads(raw)
            except ValueError:
                continue
            if isinstance(value, dict):
                objects.append(value)
    return objects


IDS = ("database_id", "generation", "snapshot_id", "created_lsn", "last_lsn")


def pair_step(case_dir, record):
    app_log = case_dir / record["app_log"]
    stdout = case_dir / record["stdout"]
    lines = log_lines(app_log)
    timestamps = [t for t, *_ in lines if t is not None]
    start, end = record["start_unix_ns"], record["end_unix_ns"]
    inside = sum(1 for t in timestamps if start <= t <= end)
    # The event name carries its channel (`kernel.opened`, `security.auth_failed`).
    events = [event for _, _, event, _, _ in lines if event]
    expected = expected_events(record["argv"]) if record["exit"] == 0 else []
    missing = [event for event in expected if event not in events]
    # Ids: the product's answers against what it logged. Multi-command
    # sessions (`script` / `shell`) advance LSNs and generations after
    # `kernel.opened`, so only immutable `database_id` is checked across them.
    multi_cmd = "script" in record["argv"][1:] or "shell" in record["argv"][1:]
    checked_ids = ("database_id",) if multi_cmd else IDS
    logged = {}
    for _, _, _, fields, _ in lines:
        for key in checked_ids:
            if key in fields:
                logged.setdefault(key, set()).add(fields[key])
    id_checks = []
    for answer in stdout_objects(stdout):
        for key in checked_ids:
            if key in answer and key in logged:
                wanted = answer[key]
                id_checks.append(
                    {
                        "key": key,
                        "answered": wanted,
                        "logged": sorted(logged[key], key=str),
                        "match": str(wanted) in {str(v) for v in logged[key]},
                    }
                )
    complete = record.get("app_log_complete", False)
    if record.get("app_log_source") == "test":
        verdict = "paired (the test drained the pipes and handed the log over)"
    elif not complete:
        verdict = "UNPAIRED (nobody captured the product's log)"
    elif record["stderr_bytes"] == 0:
        verdict = "paired (the product logged nothing)"
    elif timestamps and inside == len(timestamps):
        verdict = "paired"
    elif not timestamps:
        verdict = "paired (no timestamps to check; a non-log answer on stderr)"
    else:
        verdict = "UNPAIRED (log lines outside the launch's window)"
    return {
        "step": record["step"],
        "case": record["case"],
        "argv": record["argv"],
        "exit": record["exit"],
        "pid": record.get("pid"),
        "start": record["start"],
        "end": record["end"],
        "app_log": record["app_log"],
        "app_log_lines": record.get("app_log_lines", 0),
        "window": {
            "log_lines_with_timestamp": len(timestamps),
            "inside_start_end": inside,
        },
        "events_in_order": events,
        "expected_events": expected,
        "events_missing": missing,
        "id_checks": id_checks,
        "verdict": verdict,
    }


# A verifier, or a secret named with a value beside it. The report names the
# file and the shape, never the match.
SECRET_SHAPES = {
    "scram-verifier": re.compile(r"SCRAM-SHA-256\$\d+:[A-Za-z0-9+/]{8,}", re.I),
    "secret-with-value": re.compile(
        r"(?:password|passwd|verifier|proof|session_secret|resume_token|pooler_token|auth_data|credential)"
        r"[\"']?\s*[=:]\s*[\"']?[A-Za-z0-9+/=_-]{6,}",
        re.I,
    ),
}


def scan_secrets(sets_dir):
    """[(file, shape)] for every secret-shaped string in product logs/outputs."""
    hits = []
    for path in sorted(sets_dir.rglob("*")):
        # `test.jsonl` records the test harness's own input `argv` (e.g.
        # negative tests that pass `password=...` to verify CLI refusal); scan
        # every product log, stdout capture, and test log.
        if not path.is_file() or path.name == "test.jsonl" or path.suffix not in (".log", ".stdout"):
            continue
        text = path.read_text(errors="replace")
        for shape, pattern in SECRET_SHAPES.items():
            if pattern.search(text):
                hits.append({"file": str(path.relative_to(sets_dir)), "shape": shape})
    return hits


def pairs_of(sets_dir):
    evidence = sets_dir / "evidence"
    found = []
    if not evidence.exists():
        return found
    for record_file in sorted(evidence.glob("*/test.jsonl")):
        for raw in record_file.read_text().splitlines():
            try:
                record = json.loads(raw)
            except ValueError:
                continue
            found.append(pair_step(record_file.parent, record))
    return found


# ---- the report ---------------------------------------------------------------


def read_gaps():
    path = HERE / "gaps.toml"
    return tomllib.loads(path.read_text()) if path.exists() else {}


def backlog_status(root):
    """ED-n / SQ-n -> the status cell of its BACKLOG row."""
    status = {}
    backlog = root / "BACKLOG.md"
    if not backlog.exists():
        return status
    for line in backlog.read_text().splitlines():
        cells = [c.strip() for c in line.split("|")]
        if len(cells) >= 6 and re.fullmatch(r"(ED|SQ)-\d+(, SQ-\d+)*", cells[2]):
            ids = re.findall(r"(?:ED|SQ)-\d+", cells[2])
            for ident in ids:
                status[ident] = cells[-2][:160]
    return status


SPEC_ID = re.compile(r"\b(?:SGT|WPT|SFT|MCT)-\d+\.\d+[a-z]?\b")
CARRIED = re.compile(r"\b((?:ED|SQ)-\d+)\b")


def source_notes(item, status):
    """Spec IDs and carried entries the test source names."""
    file = item.get("file")
    text = ""
    if file and file.is_file():
        text = ANSI.sub("", file.read_text(errors="replace"))
    elif file and file.is_dir():
        # A unit set: its sources are the package's.
        text = "\n".join(p.read_text(errors="replace") for p in sorted(file.rglob("src/*.rs")))
    spec_ids = sorted(set(SPEC_ID.findall(text)))
    carried = {}
    for line in text.splitlines():
        for ident in CARRIED.findall(line):
            carried.setdefault(ident, line.strip().lstrip("/").strip()[:200])
    return spec_ids, [
        {"id": ident, "where": note, "status": status.get(ident, "not in the BACKLOG tables")}
        for ident, note in sorted(carried.items(), key=lambda kv: (kv[0][:2], int(re.sub(r"\D", "", kv[0]))))
    ]


def purpose(item):
    """The module doc's first sentence(s)."""
    if not item.get("file") or not item["file"].is_file():
        return ""
    lines = []
    for line in item["file"].read_text(errors="replace").splitlines():
        if line.startswith("//!"):
            lines.append(line[3:].strip())
        elif lines:
            break
        elif line.strip() == "":
            continue
        else:
            break
    return " ".join(lines)


def curated(gaps, item):
    own = gaps.get("set", {}).get(f"{item['package']}.{item['target']}", {})
    level = gaps.get("level", {}).get(item["level"], {})
    notes = list(own.get("notes", [])) + [n for n in level.get("notes", []) if n not in own.get("notes", [])]
    return notes


def set_readme(item, gaps, status):
    spec_ids, carried = source_notes(item, status)
    pairs = item.get("pairs", [])
    passed = sum(1 for t in item["tests"] if t["status"] == "ok")
    launched = len(pairs)
    unpaired = [p for p in pairs if p["verdict"].startswith("UNPAIRED")]
    with_log = [p for p in pairs if p["app_log_lines"] > 0]
    expectations_unmet = [p for p in pairs if p["events_missing"]]
    lines = [
        f"# {item['number']:03d} · {item['level']} · `{item['package']}` / `{item['target']}`",
        "",
        "## What this set is",
        "",
        purpose(item) or "(no module doc in the source)",
        "",
        f"- Level: **{item['level']}**"
        + (" — in-process, over live sockets" if (item["package"], item["target"]) in LIVE_SOCKETS else "")
        + (" — drives a real product binary" if (item["package"], item["target"]) in E2E_FILES | E2E_PARTIAL else "")
        + (" — a seeded oracle (the specs' fuzz level)" if (item["package"], item["target"]) in ORACLE_FILES else ""),
        f"- Tests: **{len(item['tests'])}**"
        + (" — this test binary holds no test function (a library or a binary without unit tests); "
           "it is built and listed, and that is all it can show."
           if not item["tests"] else
           f" — {passed} passed, {len(item['tests']) - passed} not passed; "
           f"{item['seconds']:.1f} s in this run (each test alone in its own process)"),
        f"- Spec test IDs named in the source: {', '.join(spec_ids) if spec_ids else 'none by ID'}",
        "",
    ]
    lines += ["## Tests", "", "| # | test | result | s | log |", "|---|---|---|---|---|"]
    for index, test in enumerate(item["tests"], 1):
        lines.append(
            f"| {index} | `{test['name']}` | {test['status']} | {test['seconds']:.2f} | `{test['log']}` |"
        )
    lines += ["", "## The application's logs — pairs", ""]
    if not launched:
        lines += [
            "This set launches no product binary through the recorder, so it has no pair: "
            "the code under test runs inside the test process"
            + (" and its log events reach no subscriber (see the gaps)." if item["level"] != "unit" else ".")
        ]
    else:
        lines += [
            f"**{launched} launch(es), one pair each** — the test's record (`evidence/<test>/test.jsonl`) "
            f"and the application's own log (`app/<step>.stderr.log`). {len(with_log)} carry log lines; "
            f"the rest are commands the product does not log for. "
            f"Unpaired: **{len(unpaired)}**.",
            "",
            "Three attributes tie each pair, and `pair.json` records each check:",
            "",
            "1. **The time window** — every log line's RFC 3339 timestamp falls between the "
            "launch's recorded start and end.",
            "2. **The event sequence against the argv** — e.g. `database create` logs "
            "`kernel.created`; `database export` logs `kernel.opened` then `kernel.checkpoint`.",
            "3. **The ids** — what the product answered (`database_id`, `generation`, `last_lsn`…) "
            "against what it logged.",
            "",
            "| test | step | command | exit | log lines | in window | first event | verdict |",
            "|---|---|---|---|---|---|---|---|",
        ]
        for p in pairs:
            command = " ".join(p["argv"][1:])[:70]
            first = p["events_in_order"][0] if p["events_in_order"] else "—"
            w = p["window"]
            lines.append(
                f"| `{p['case'][:44]}` | {p['step']} | `{command}` | {p['exit']} | {p['app_log_lines']} | "
                f"{w['inside_start_end']}/{w['log_lines_with_timestamp']} | `{first}` | {p['verdict']} |"
            )
        checks = [c for p in pairs for c in p["id_checks"]]
        lines += [
            "",
            f"Event expectations unmet: **{len(expectations_unmet)}**. Ids checked: "
            f"**{len(checks)}**, of which mismatched: **{sum(1 for c in checks if not c['match'])}**.",
            "",
        ]
    lines += ["", "## Secrets in this set's logs", ""]
    hits = item.get("secret_hits", [])
    lines += (
        [
            f"- `{hit['file']}` — a `{hit['shape']}` shape (the file is kept as it is; look before sharing)."
            for hit in hits
        ]
        if hits
        else [
            "None found: no verifier, and no secret named with a value beside it, in any log of this set."
        ]
    )
    lines += ["", "## Known gaps", ""]
    notes = curated(gaps, item)
    if not launched and item["level"] in ("integration", "fuzz"):
        notes = gaps.get("structural", {}).get("in_process_no_subscriber", []) + notes
    if not notes and not carried:
        lines += ["None recorded beyond the carried entries below."]
    for note in notes:
        lines.append(f"- {note}")
    if carried:
        lines += ["", "Entries this test's source carries (the gap, and its status in BACKLOG.md):", ""]
        for c in carried:
            lines.append(f"- **{c['id']}** — {c['where']}")
            lines.append(f"  - status: {c['status']}")
    lines += [
        "",
        "## Layout",
        "",
        "```",
        f"{item['number']:03d}-{item['level']}-{item['slug']}/",
        "├── README.md          this file",
        "├── tests/NN-<test>.log   the test's own log: libtest output and everything it printed",
    ]
    if launched:
        lines += [
            "├── pair.json          every pair with its three checks",
            "└── evidence/<test>/",
            "    ├── test.jsonl            the test's record, one line per launch",
            "    └── app/NNNN.stderr.log   the application's own log for that launch",
            "        NNNN.stdout          the application's answers",
        ]
    lines += ["```", ""]
    return "\n".join(lines)


def next_number(out):
    out.mkdir(parents=True, exist_ok=True)
    used = [int(p.name[:3]) for p in out.iterdir() if p.is_dir() and p.name[:3].isdigit()]
    return max(used, default=0) + 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", default=str(DEFAULT_OUT))
    parser.add_argument("--name", default="full-suite")
    parser.add_argument("--jobs", type=int, default=4, help="sets run concurrently (tests within a set run one by one)")
    parser.add_argument("--only", default=None, help="run only the sets whose package--target matches this regex")
    parser.add_argument("--release", action="store_true", help="build and run tests in --release mode (release product binaries)")
    parser.add_argument("--skip-gates", action="store_true", help="skip fmt/clippy/cargo test (a re-run of single sets)")
    args = parser.parse_args()

    root = repo_root()
    number = next_number(pathlib.Path(args.out))
    date = datetime.date.today().isoformat()
    head = subprocess.check_output(["git", "rev-parse", "--short", "HEAD"], cwd=root, text=True).strip()
    report = pathlib.Path(args.out) / f"{number:03d}-{date}-{args.name}-{head}"
    if report.exists():
        sys.exit(f"{report} exists")
    logs = report / "logs"
    sets_root = report / "sets"
    sets_root.mkdir(parents=True)
    print(f"report -> {report}", flush=True)

    gate_results = [] if args.skip_gates else gates(root, logs, release=args.release)

    items = build(root, release=args.release)
    if args.only:
        pattern = re.compile(args.only)
        items = [item for item in items if pattern.search(item["slug"])]
    print(f"{len(items)} test sets, built", flush=True)

    status_file = report / "progress.status"
    done = 0
    started = time.time()
    results = []

    def finished(item):
        nonlocal done
        done += 1
        elapsed = time.time() - started
        remaining = elapsed / done * (len(items) - done)
        passed = sum(1 for t in item["tests"] if t["status"] == "ok")
        line = (
            f"[{done}/{len(items)}] {item['level']} {item['slug']}: {passed}/{len(item['tests'])} passed, "
            f"{item['seconds']:.1f} s — {int(elapsed // 60)}m{int(elapsed % 60):02d} elapsed, "
            f"~{int(remaining // 60)}m{int(remaining % 60):02d} remaining"
        )
        print(line, flush=True)
        with status_file.open("a") as handle:
            handle.write(line + "\n")

    # Sets in parallel, tests one by one inside a set: the evidence of a case
    # stays its own, and the numbers stay readable under load.
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        futures = [pool.submit(run_set, sets_root, index, item) for index, item in enumerate(items, 1)]
        for future in concurrent.futures.as_completed(futures):
            item = future.result()
            item["pairs"] = pairs_of(item["dir"])
            item["secret_hits"] = scan_secrets(item["dir"])
            results.append(item)
            finished(item)
    results.sort(key=lambda s: s["number"])

    gaps = read_gaps()
    status = backlog_status(root)
    index_rows = [
        "set\tlevel\tpackage\ttarget\ttests\tpassed\tnot_passed\tseconds\tlaunches\tunpaired\twith_log_lines"
    ]
    for item in results:
        passed = sum(1 for t in item["tests"] if t["status"] == "ok")
        pairs = item["pairs"]
        unpaired = sum(1 for p in pairs if p["verdict"].startswith("UNPAIRED"))
        with_log = sum(1 for p in pairs if p["app_log_lines"] > 0)
        item["dir"].joinpath("README.md").write_text(set_readme(item, gaps, status))
        if pairs:
            item["dir"].joinpath("pair.json").write_text(json.dumps(pairs, indent=1) + "\n")
        index_rows.append(
            f"{item['number']:03d}-{item['level']}-{item['slug']}\t{item['level']}\t{item['package']}\t"
            f"{item['target']}\t{len(item['tests'])}\t{passed}\t{len(item['tests']) - passed}\t"
            f"{item['seconds']:.1f}\t{len(pairs)}\t{unpaired}\t{with_log}"
        )
    (report / "INDEX.tsv").write_text("\n".join(index_rows) + "\n")
    (report / "README.md").write_text(top_readme(report, results, gate_results, gaps, release=args.release))
    with status_file.open("a") as handle:
        handle.write("finished\n")
    print(f"done -> {report}", flush=True)


def top_readme(report, results, gate_results, gaps, release=False):
    tests = [t for item in results for t in item["tests"]]
    passed = sum(1 for t in tests if t["status"] == "ok")
    pairs = [p for item in results for p in item["pairs"]]
    unpaired = [p for p in pairs if p["verdict"].startswith("UNPAIRED")]
    unmet = [p for p in pairs if p["events_missing"]]
    mismatched = [c for p in pairs for c in p["id_checks"] if not c["match"]]
    by_level = {}
    for item in results:
        level = by_level.setdefault(item["level"], [0, 0, 0, 0])
        level[0] += 1
        level[1] += len(item["tests"])
        level[2] += sum(1 for t in item["tests"] if t["status"] == "ok")
        level[3] += len(item["pairs"])
    lines = [
        f"# Test evidence — {report.name}",
        "",
        "Produced by `tools/test-evidence/run.py` (TASKS.md T-509). Every test of the "
        "workspace ran alone in its own process with the evidence recorder on; the CI gates "
        "ran whole beside them.",
        "",
        "## Totals",
        "",
        f"- Build profile: **{'release' if release else 'debug'}**.",
        f"- Tests: **{len(tests)}** — **{passed} passed**, {len(tests) - passed} not passed, in "
        f"{len(results)} sets.",
        f"- Launches of a product binary recorded as a pair: **{len(pairs)}**; unpaired: "
        f"**{len(unpaired)}**; with log lines: {sum(1 for p in pairs if p['app_log_lines'] > 0)}.",
        f"- Pair checks — event expectations unmet: **{len(unmet)}**; id checks: "
        f"{sum(len(p['id_checks']) for p in pairs)}, mismatched: **{len(mismatched)}**.",
        "",
        "| level | sets | tests | passed | pairs |",
        "|---|---|---|---|---|",
    ]
    for level in ("unit", "integration", "e2e", "smoke", "fuzz"):
        if level in by_level:
            s, n, ok, pr = by_level[level]
            lines.append(f"| {level} | {s} | {n} | {ok} | {pr} |")
    lines += ["", "## The CI gates, as CI runs them", "", "| gate | exit | passed | failed binaries | s | log |", "|---|---|---|---|---|---|"]
    for gate in gate_results:
        lines.append(
            f"| `{gate['name']}` | {gate['exit']} | {gate['passed']} | {gate['failed_binaries']} | "
            f"{gate['seconds']:.0f} | `logs/{gate['log']}` |"
        )
    not_ok = [t for t in tests if t["status"] != "ok"]
    lines += ["", "## Tests not passing in this run", ""]
    lines += [f"- `{t['name']}` — {t['status']} (`{t['log']}`)" for t in not_ok] or ["None."]
    lines += [
        "",
        "## How a pair is read",
        "",
        "A test that launches `latticedb-cli`, `latticedb` or `lattice-pooler` does it through "
        "`latticedb_tests::evidence`. One launch is one pair: the test's record line (argv, UTC "
        "start and end, exit, pid) and the application's own log — the binary's stderr, exactly as "
        "it wrote it. `pair.json` checks each pair on its time window, its event sequence against "
        "the argv, and the ids the product answered with against the ones it logged.",
        "",
        "## Sets",
        "",
        "Numbered by level (unit, integration, e2e, smoke, fuzz), then package and target. "
        "Each set's README carries what it covers and its **known gaps** — what the tests do not "
        "show, and the task that closes it.",
        "",
        "| set | level | tests | passed | pairs | unpaired |",
        "|---|---|---|---|---|---|",
    ]
    for item in results:
        ok = sum(1 for t in item["tests"] if t["status"] == "ok")
        un = sum(1 for p in item["pairs"] if p["verdict"].startswith("UNPAIRED"))
        lines.append(
            f"| [`{item['number']:03d}-{item['level']}-{item['slug']}`](sets/{item['number']:03d}-{item['level']}-{item['slug']}/README.md) | {item['level']} | "
            f"{len(item['tests'])} | {ok} | {len(item['pairs'])} | {un} |"
        )
    lines += [
        "",
        "## Secrets in the saved logs",
        "",
    ]
    secret_hits = [(item, hit) for item in results for hit in item.get("secret_hits", [])]
    if not secret_hits:
        lines.append(
            "A scan for secret shapes (a SCRAM verifier; a secret named with a value beside it) found "
            "**none** in any log of this report."
        )
    else:
        lines.append(
            f"The scan found **{len(secret_hits)}** secret-shaped strings — read these before sharing the report: "
            + "; ".join(
                f"`{item['number']:03d}-{item['level']}-{item['slug']}/{hit['file']}` ({hit['shape']})"
                for item, hit in secret_hits
            )
        )
    lines += [
        "",
        "## Gaps known across the whole suite",
        "",
    ]
    for note in gaps.get("suite", {}).get("notes", []):
        lines.append(f"- {note}")
    lines.append("")
    return "\n".join(lines)


if __name__ == "__main__":
    main()
