# Mutation and stress runners (AGENTS.md rule 15)

Test tooling, kept in the repository because `/tmp` did not survive the
power-off of 2026-12-04 (BACKLOG ED-71). Scratch — the copy of the tree, the
build directory, the status files — stays under `/tmp/opencode`.

| File | What it does |
|---|---|
| `mutsync.sh` | copies the tree to `/tmp/opencode/mutcopy` by checksum, never preserving mtimes |
| `mutate2.py <mutants.py>` | applies one mutant at a time in the copy, runs the tests each names, and reports `KILLED`, `SURVIVED`, `BROKEN` (nothing ran — not a kill), `TIMEOUT`, `SKIP` (the pattern is not found exactly once); `--check` only checks the patterns |
| `wait_on.sh <mutate\|stress> <seconds>` | waits in slices and prints the progress line (exit 0 finished, 3 still running, 1 gone without finishing); a run in flight is the live process behind the runner's pid file (`mutate.pid`, `stress.pid`) — a name match missed a running `cargo test` once and the wait gave up early |
| `stress.sh <runs>` | the whole workspace suite N times, with a progress line every 15 s; `finished` replaces `running` on line 1 of `stress.status` when the runs end (it was appended below it, where the wait never looked) |
| `mutants_tNNN.py` | the mutants of one task: `(id, path in the copy, old, new, command)` |

```
tools/mutation/mutsync.sh
python3 tools/mutation/mutate2.py tools/mutation/mutants_tNNN.py --check
(setsid nohup python3 tools/mutation/mutate2.py tools/mutation/mutants_tNNN.py > /tmp/opencode/mutate.out 2>&1 &)
tools/mutation/wait_on.sh mutate 60
```

Laws learned the hard way (STATE.md has the stories): run every target
unmutated in the copy before a run's verdicts count; never stop a run with
`pkill -f <pattern>` written plainly — it kills the shell that runs it (write
`[m]utate2\.py`); a test that launches its own test binary must carry a
product-mode guard, or one mutant turns it into a fork bomb.
