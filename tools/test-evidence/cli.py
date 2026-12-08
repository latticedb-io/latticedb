#!/usr/bin/env python3
"""latticedb-evidence — the test evidence report as a command (TASKS.md T-509).

    latticedb-evidence                       the latest report: where, and its totals
    latticedb-evidence run [--name NAME]     produce a report: every test alone, the gates, the pairs
    latticedb-evidence list [REPORT]         the sets of a report on one table
    latticedb-evidence show SET [REPORT]     a set's README: what it covers, its pairs, its gaps
    latticedb-evidence show SET --test NAME  one test's own log
    latticedb-evidence pair SET CASE [STEP]  one launch: the test's record beside the application's log
                                            (--report DIR for an older report)
    latticedb-evidence gaps [REPORT]         every gap of every set, deduplicated
    latticedb-evidence check [REPORT]        is the report whole? (exit 1 when it is not)

REPORT is a report directory; by default the newest under
~/dev/isolated/latticedb-reports. SET is a set's number (`096`), its name,
or any unambiguous part of it.
"""

import argparse
import importlib.util
import json
import pathlib
import re
import sys

HERE = pathlib.Path(__file__).resolve().parent
DEFAULT_OUT = pathlib.Path.home() / "dev" / "isolated" / "latticedb-reports"


def runner():
    """`run.py` beside this file, as a module (its functions, not its main)."""
    spec = importlib.util.spec_from_file_location("evidence_run", HERE / "run.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def report_arg(path):
    root = pathlib.Path(path) if path else DEFAULT_OUT
    if (root / "INDEX.tsv").exists():
        return root
    if not root.exists():
        sys.exit(f"no report under {root} — `latticedb-evidence run` makes one")
    reports = sorted(p for p in root.iterdir() if p.is_dir() and p.name[:3].isdigit())
    if not reports:
        sys.exit(f"no report under {root} — `latticedb-evidence run` makes one")
    return reports[-1]


def resolve_set(report, wanted):
    sets = sorted((report / "sets").iterdir())
    def body(found):
        return found.name.split("-", 3)[-1]  # NNN-level-<package>--<target>
    hits = [
        s
        for s in sets
        if s.name == wanted or wanted == s.name[:3] or wanted == body(s) or (len(wanted) >= 4 and wanted in body(s))
    ]
    if not hits:
        sys.exit(f"no set `{wanted}` in {report.name} — `latticedb-evidence list` names them")
    if len(hits) > 1:
        sys.exit("ambiguous — " + ", ".join(s.name for s in hits))
    return hits[0]


def rows_of(report):
    lines = (report / "INDEX.tsv").read_text().splitlines()
    return lines[0].split("\t"), [line.split("\t") for line in lines[1:]]


def table(header, rows):
    widths = [len(cell) for cell in header]
    for row in rows:
        for at, cell in enumerate(row):
            widths[at] = max(widths[at], len(cell))
    line = lambda cells: "  ".join(cell.ljust(widths[at]) for at, cell in enumerate(cells))
    print(line(header))
    print(line(["-" * w for w in widths]))
    for row in rows:
        print(line(row))


def totals_of(report):
    """The README's `## Totals` section, as written."""
    text = (report / "README.md").read_text()
    match = re.search(r"^## Totals\n(.*?)(?=^## )", text, re.S | re.M)
    return match.group(1).strip() if match else "(the README has no totals)"


# ---- the commands ------------------------------------------------------------


def cmd_summary(args):
    report = report_arg(args.report)
    print(report)
    print()
    print(totals_of(report))


def cmd_run(args):
    sys.argv = ["run.py", *args.rest]
    runner().main()


def cmd_list(args):
    report = report_arg(args.report)
    header, rows = rows_of(report)
    picks = [0, 1, 2, 3, 4, 5, 6, 8, 9, 10]
    if args.level:
        rows = [row for row in rows if row[1] == args.level]
    print(f"{report.name}: {len(rows)} sets")
    table([header[at] for at in picks], [[row[at] for at in picks] for row in rows])


def cmd_show(args):
    report = report_arg(args.report)
    found = resolve_set(report, args.set)
    if args.test:
        logs = sorted((found / "tests").glob("*.log"))
        hits = [path for path in logs if args.test in path.name]
        if not hits:
            sys.exit(f"no test `{args.test}` in {found.name}")
        for path in hits:
            print(path.read_text())
        return
    print((found / "README.md").read_text())


def cmd_pair(args):
    report = report_arg(args.report)
    found = resolve_set(report, args.set)
    pair_file = found / "pair.json"
    if not pair_file.exists():
        sys.exit(f"{found.name} launches no product binary — it has no pair")
    pairs = json.loads(pair_file.read_text())
    hits = [
        pair
        for pair in pairs
        if args.case in pair["case"] and (args.step is None or pair["step"] == args.step)
    ]
    if not hits:
        sys.exit(f"no launch of `{args.case}` (step {args.step}) in {found.name}")
    for pair in hits[: (args.limit or len(hits))]:
        print("=" * 78)
        print(f"{pair['case']}  step {pair['step']}  exit {pair['exit']}  pid {pair['pid']}   {pair['verdict']}")
        print(f"command : {' '.join(pair['argv'])}")
        print(f"window  : {pair['start']} .. {pair['end']}")
        window = pair["window"]
        print(
            f"time    : {window['inside_start_end']} of {window['log_lines_with_timestamp']} log lines "
            f"inside the window"
        )
        print(f"events  : {' '.join(pair['events_in_order']) or '(the product logged nothing)'}")
        if pair["expected_events"]:
            print(
                f"expected: {' '.join(pair['expected_events'])}"
                + (f"   MISSING: {' '.join(pair['events_missing'])}" if pair["events_missing"] else "   met")
            )
        for check in pair["id_checks"]:
            print(
                f"id      : {check['key']} answered {check['answered']} logged {check['logged']} "
                f"-> {'match' if check['match'] else 'MISMATCH'}"
            )
        case_dir = found / "evidence" / pair["case"]
        print("-" * 78)
        print("the test's record (test.jsonl):")
        for line in (case_dir / "test.jsonl").read_text().splitlines():
            record = json.loads(line)
            if record["step"] == pair["step"]:
                print(json.dumps(record, indent=1))
        print("-" * 78)
        print(f"the application's own log ({pair['app_log']}):")
        log = case_dir / pair["app_log"]
        if log.exists() and log.read_text():
            for number, line in enumerate(log.read_text().splitlines(), 1):
                print(f"{number:3}  {line}")
        else:
            print("   (empty)")
    if args.limit and len(hits) > args.limit:
        print(f"... {len(hits) - args.limit} more — give a STEP, or raise --limit")


GAP_HEADING = re.compile(r"^## Known gaps\n(.*?)(?=^## |\Z)", re.S | re.M)


def cmd_gaps(args):
    report = report_arg(args.report)
    notes = {}
    for found in sorted((report / "sets").iterdir()):
        match = GAP_HEADING.search((found / "README.md").read_text())
        if not match:
            continue
        for line in match.group(1).splitlines():
            if line.startswith("- "):
                notes.setdefault(line[2:].strip(), []).append(found.name)
    print(f"{report.name}: {len(notes)} distinct gap notes\n")
    if args.all:
        for found in sorted((report / "sets").iterdir()):
            match = GAP_HEADING.search((found / "README.md").read_text())
            if match and "None recorded" not in match.group(1):
                print(found.name)
                for line in match.group(1).splitlines():
                    if line.startswith("- "):
                        print("   " + line[2:].strip())
                print()
        return
    for note, sets in sorted(notes.items(), key=lambda item: -len(item[1])):
        print(f"[{len(sets):3} set{'s' if len(sets) != 1 else ''}] {note}")
        if args.names:
            for name in sets:
                print(f"          {name}")
    print("\n(`--all` prints each set's own section; `--names` lists the sets of every note)")


def cmd_check(args):
    report = report_arg(args.report)
    problems = []
    header, rows = rows_of(report)
    scan = runner().scan_secrets
    pairs_total = 0
    for row in rows:
        name = row[0]
        found = report / "sets" / name
        tests, launches, unpaired = int(row[4]), int(row[8]), int(row[9])
        if not found.is_dir():
            problems.append(f"{name}: the set's directory is missing")
            continue
        if not (found / "README.md").exists():
            problems.append(f"{name}: no README")
        logs = len(list((found / "tests").glob("*.log")))
        if logs != tests:
            problems.append(f"{name}: {tests} tests in INDEX.tsv, {logs} logs")
        if launches:
            pair_file = found / "pair.json"
            if not pair_file.exists():
                problems.append(f"{name}: {launches} launches, no pair.json")
            else:
                pairs = json.loads(pair_file.read_text())
                pairs_total += len(pairs)
                if len(pairs) != launches:
                    problems.append(f"{name}: {launches} launches in INDEX.tsv, {len(pairs)} pairs")
                found_unpaired = sum(1 for pair in pairs if pair["verdict"].startswith("UNPAIRED"))
                if found_unpaired != unpaired:
                    problems.append(f"{name}: {unpaired} unpaired in INDEX.tsv, {found_unpaired} in pair.json")
                bad = [pair for pair in pairs if not (found / "evidence" / pair["case"] / pair["app_log"]).exists()]
                if bad:
                    problems.append(f"{name}: {len(bad)} pairs name a log file that is not there")
        for hit in scan(found):
            problems.append(f"{name}: a `{hit['shape']}` shape in {hit['file']}")
    for name in ("README.md", "INDEX.tsv"):
        if not (report / name).exists():
            problems.append(f"the report has no {name}")
    progress = report / "progress.status"
    if not progress.exists() or "finished" not in progress.read_text():
        problems.append("the run did not finish (progress.status has no `finished`)")
    print(f"{report.name}: {len(rows)} sets, {sum(int(r[4]) for r in rows)} tests, {pairs_total} pairs")
    if problems:
        print(f"NOT WHOLE — {len(problems)} problem(s):")
        for problem in problems:
            print("  - " + problem)
        sys.exit(1)
    print("whole: every set has its README and one log per test, every pair is counted and its log is there,")
    print("       no secret shape in any log, and the run finished.")


def main():
    parser = argparse.ArgumentParser(
        prog="latticedb-evidence",
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    commands = parser.add_subparsers(dest="command")
    summary = commands.add_parser("summary", help="the latest report and its totals (the default)")
    summary.add_argument("report", nargs="?")
    run = commands.add_parser("run", help="produce a report (run.py's options)")
    run.add_argument("rest", nargs=argparse.REMAINDER)
    listing = commands.add_parser("list", help="the sets on one table")
    listing.add_argument("report", nargs="?")
    listing.add_argument("--level", choices=["unit", "integration", "e2e", "smoke", "fuzz"])
    show = commands.add_parser("show", help="a set's README, or one test's log")
    show.add_argument("set")
    show.add_argument("report", nargs="?")
    show.add_argument("--test")
    pair = commands.add_parser("pair", help="one launch: the test's record beside the application's log")
    pair.add_argument("set")
    pair.add_argument("case")
    pair.add_argument("step", nargs="?", type=int)
    pair.add_argument("--report", help="the report directory (default: the newest)")
    pair.add_argument("--limit", type=int, help="print at most this many launches")
    gaps = commands.add_parser("gaps", help="every gap of every set")
    gaps.add_argument("report", nargs="?")
    gaps.add_argument("--all", action="store_true", help="each set's own section")
    gaps.add_argument("--names", action="store_true", help="the sets every note applies to")
    check = commands.add_parser("check", help="is the report whole?")
    check.add_argument("report", nargs="?")
    # `run` takes run.py's own options: handed over before argparse reads any.
    if len(sys.argv) > 1 and sys.argv[1] == "run":
        cmd_run(argparse.Namespace(rest=sys.argv[2:]))
        return
    args = parser.parse_args()
    if args.command is None:
        cmd_summary(argparse.Namespace(report=None))
    elif args.command == "summary":
        cmd_summary(args)
    elif args.command == "run":
        cmd_run(args)
    elif args.command == "list":
        cmd_list(args)
    elif args.command == "show":
        cmd_show(args)
    elif args.command == "pair":
        cmd_pair(args)
    elif args.command == "gaps":
        cmd_gaps(args)
    elif args.command == "check":
        cmd_check(args)


if __name__ == "__main__":
    main()
