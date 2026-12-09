#!/usr/bin/env python3
"""Mutation runner (AGENTS rule 15) — runs in a COPY of the tree.

    tools/mutation/mutsync.sh                    # tree -> /tmp/opencode/mutcopy
    setsid nohup python3 tools/mutation/mutate2.py tools/mutation/mutants_tNNN.py &
    tools/mutation/wait_on.sh mutate 60           # the wait, in slices

The scripts live in the repository (they died in /tmp with the power-off of
2026-12-04 — BACKLOG ED-71); the copy, the build directory, the status file and
the log stay under /tmp/opencode, which is scratch.

Each mutant is (id, path in the copy, old, new, command). `old` must occur
EXACTLY once in the file, or the mutant is SKIPped (never applied blind).
A verdict is one of:

  KILLED    a test ran and failed
  SURVIVED  every test ran and passed — the code has no test for that line
  BROKEN    nothing ran (a compile error is not a kill — BACKLOG ED-65)
  TIMEOUT   the run hung: a caught mutation (STATE.md: never re-run it)
  SKIP      the pattern does not occur exactly once

Progress: one unbuffered line per mutant with elapsed and remaining time,
mirrored into /tmp/opencode/mutate.status (`running` / `finished` on line 1)
for /tmp/opencode/wait_on.sh. `--check` only reports the patterns.
"""

import importlib.util
import os
import pathlib
import re
import signal
import subprocess
import sys
import time

COPY = pathlib.Path("/tmp/opencode/mutcopy")
TARGET = "/tmp/opencode/mut-target"
STATUS = pathlib.Path("/tmp/opencode/mutate.status")
LOG = pathlib.Path("/tmp/opencode/mutate.log")
# This process's pid: wait_on.sh tells a run in flight by it, not by a name.
PID = pathlib.Path("/tmp/opencode/mutate.pid")


def clock(seconds: float) -> str:
    seconds = int(seconds)
    return f"{seconds // 60}m{seconds % 60:02d}"


def kill_group(process: subprocess.Popen) -> None:
    """Kill a test and everything it started: its whole session (it was
    started with `start_new_session`, so its pid is its group's)."""
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=30)
    except subprocess.TimeoutExpired:
        print(f"the session {process.pid} did not die", flush=True)


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    spec = importlib.util.spec_from_file_location("mutants", sys.argv[1])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    mutants = module.MUTANTS
    check_only = "--check" in sys.argv[2:]
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET)

    if not check_only:
        PID.write_text(f"{os.getpid()}\n")
        STATUS.write_text("running\n")
        LOG.write_text("")
        started = time.time()

    tally = {"KILLED": [], "SURVIVED": [], "BROKEN": [], "TIMEOUT": [], "SKIP": []}
    total = len(mutants)
    for index, (ident, rel, old, new, command) in enumerate(mutants, 1):
        path = COPY / rel
        original = path.read_text()
        seen = original.count(old)
        if seen != 1:
            verdict = "SKIP"
            detail = f"pattern occurs {seen} times"
        elif check_only:
            print(f"[{index}/{total}] {ident} pattern ok")
            continue
        else:
            path.write_text(original.replace(old, new, 1))
            began = time.time()
            # The test runs in a session of its own: a run that hangs is
            # killed WHOLE — a test's own children (a `latticedb serve` it
            # started) die with it. On 2026-12-08 three servers outlived the
            # cap that killed their tests, and held their locks for a day.
            process = subprocess.Popen(
                command,
                cwd=COPY,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
            )
            try:
                stdout, stderr = process.communicate(timeout=300)
                output = stdout + stderr
                results = re.findall(r"test result: (\w+)", output)
                if not results:
                    verdict, detail = "BROKEN", "no test ran"
                elif "FAILED" in results:
                    verdict, detail = "KILLED", f"{results.count('FAILED')} of {len(results)} test binaries failed"
                elif process.returncode != 0:
                    verdict, detail = "BROKEN", f"exit {process.returncode} with every binary green"
                else:
                    verdict, detail = "SURVIVED", "every test passed"
            except subprocess.TimeoutExpired:
                kill_group(process)
                verdict, detail = "TIMEOUT", "the run hung under the mutant"
            finally:
                if process.poll() is None:
                    kill_group(process)
                path.write_text(original)
            took = time.time() - began
            elapsed = time.time() - started
            remaining = elapsed / index * (total - index)
            line = (
                f"[{index}/{total}] {ident} {verdict} - {clock(took)}, "
                f"{clock(elapsed)} elapsed, ~{clock(remaining)} remaining ({detail})"
            )
            print(line, flush=True)
            LOG.open("a").write(line + "\n")
            with STATUS.open("a") as status:
                status.write(line + "\n")
        if check_only:
            print(f"[{index}/{total}] {ident} SKIP: {detail}")
            continue
        tally[verdict].append(ident)

    if check_only:
        print("patterns ok:", total - len(tally["SKIP"]), "skip:", len(tally["SKIP"]))
        return 0

    summary = (
        f"finished: {len(tally['KILLED'])} killed, {len(tally['SURVIVED'])} survived "
        f"({', '.join(tally['SURVIVED']) or '-'}), {len(tally['BROKEN'])} broken "
        f"({', '.join(tally['BROKEN']) or '-'}), {len(tally['TIMEOUT'])} timed out, "
        f"{len(tally['SKIP'])} skipped ({', '.join(tally['SKIP']) or '-'})"
    )
    lines = STATUS.read_text().splitlines()[1:]
    STATUS.write_text("finished\n" + "\n".join(lines) + "\n" + summary + "\n")
    LOG.open("a").write(summary + "\n")
    PID.unlink(missing_ok=True)
    print(summary, flush=True)
    return 1 if tally["SURVIVED"] or tally["BROKEN"] or tally["SKIP"] else 0


if __name__ == "__main__":
    sys.exit(main())
