# Test evidence — a report of every test, its log, and the application's own

> Owner request 2026-12-08; TASKS.md T-509. The tooling is
> `tools/test-evidence/` (`run.py`, `gaps.toml`) and
> `latticedb_tests::evidence`. The procedure, written to be reused in other
> projects, is the `test-evidence-report` skill.

A report is a numbered, named directory under `~/dev/isolated/latticedb-reports/`:

```
001-2026-12-08-full-suite-<commit>/
├── README.md      totals by level, the CI gates, the secrets scan, the suite's gaps
├── INDEX.tsv      one line per set
├── logs/          fmt, clippy, `cargo test --workspace`, the doc tests — as CI runs them
└── sets/NNN-<level>-<package>--<target>/
    ├── README.md  what the set covers, its pairs, its KNOWN GAPS
    ├── tests/NN-<test>.log
    ├── pair.json  every pair with its checks
    └── evidence/<test>/test.jsonl, app/<step>.stderr.log, app/<step>.stdout
```

## Producing one

```
python3 tools/test-evidence/run.py                 # the whole workspace (debug), gates included
python3 tools/test-evidence/run.py --release       # the whole workspace against RELEASE binaries (T-522)
python3 tools/test-evidence/run.py --only 'cli--audit_cli' --skip-gates
```

Every test runs **alone in its own process** (`--exact`, `--nocapture`) with
`LATTICEDB_EVIDENCE_DIR` set, so each test's log is its own and each launch
of a product binary is recorded. The run prints one progress line per set
(done, elapsed, remaining); start it detached for a full run — it is a few
minutes.

## The command

`latticedb-evidence` (`~/.local/bin`, which runs `tools/test-evidence/cli.py`)
is the report from a shell — made for an audit session:

```
latticedb-evidence                        # the newest report and its totals
latticedb-evidence run --name audit-session
latticedb-evidence list --level e2e       # the sets on one table
latticedb-evidence show 098               # a set's README: coverage, pairs, gaps
latticedb-evidence show 098 --test sigterm
latticedb-evidence pair 102 export_then_import 2
                                          # one launch: the test's record beside the log
latticedb-evidence gaps                   # every gap, deduplicated (--all: per set)
latticedb-evidence check                  # whole? exit 1 when not
```

## Reading a pair

A test that launches `latticedb-cli`, `latticedb` or `lattice-pooler` goes
through `latticedb_tests::evidence`. One launch is one pair:

- **the test's record** — `test.jsonl`, one line per launch: the case (the
  test's name), a step, the argv, the UTC start and end, the exit status, the
  child's pid, the sizes;
- **the application's own log** — `app/<step>.stderr.log`, the binary's
  stderr exactly as it wrote it (plain: a report run sets `NO_COLOR=1`), and
  its answers in `app/<step>.stdout`.

`pair.json` checks three attributes and records each:

1. **the time window** — every log line's RFC 3339 timestamp lies between
   the launch's start and end;
2. **the event sequence against the argv** — `database create` logs
   `kernel.created`, `database export` logs `kernel.opened` then
   `kernel.checkpoint`, `user create` logs `security.subject_created`…;
3. **the ids** — what the product answered (`database_id`, `generation`,
   `last_lsn`…) against what it logged.

A pair is `paired`, `paired (the product logged nothing)`, `paired (the
test drained the pipes)`, or `UNPAIRED`. A report with an unpaired pair is
not finished: either the test or the matcher is wrong.

## Known gaps

Each set's README ends with its gaps: what the tests do **not** show, and
what closes it — a task ID, a decision, or "no task yet". They come from
two places:

- `tools/test-evidence/gaps.toml` — curated: `[set."<package>.<target>"]`,
  `[level.<level>]`, `[suite]`, `[structural]`. Add a note there when a
  task leaves something untested, and name the task that will close it;
- the test's own source — every `ED-n`/`SQ-n` it names, with its status in
  `BACKLOG.md`, extracted by the runner.

## Adding a test that launches the product

Spawn through the recorder; it is a plain passthrough unless a report run
sets the directory:

```rust
let mut argv = vec![env!("CARGO_BIN_EXE_latticedb-cli").to_string()];
argv.extend(args.iter().map(|arg| (*arg).to_string()));
let output = latticedb_tests::evidence::output(&argv, |command| command.output())?;
```

`argv[0]` is the program. Pipe the child's stderr — a log sent to
`Stdio::null()` is a pair nobody can match, and the report says so. For a
process the test drains itself: `evidence::start(&argv, |command| command
.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn())`, then
`child.settle(Some(status), &drained)`.

## The external audit kit

A report is internal: its gap notes name tasks and decisions. An external,
black-box audit gets a kit instead — both release binaries (`latticedb` and
`latticedb-cli`), the Docker server + client stack, and nothing of the inside:

```
cargo build --release -p latticedb -p latticedb-cli
python3 tools/test-evidence/run.py --release --name release-full
python3 tools/test-evidence/audit-kit.py --name second-audit-kit --verify-docker
```

It writes `~/dev/isolated/latticedb-reports/<NNN>-<date>-<name>/`:
both release binaries (`latticedb` and `latticedb-cli`), `docker/` (the server
on persistent volumes + separate client container), the guide (`kit/README.md`,
rendered), the guide's examples with the output they gave on the build (the
builder runs `examples/quickstart.sh` against the kit binaries and keeps
`quickstart.out`), `SHA256SUMS`, and `tests/` — all 14 client-facing release
test sets (`SETS` in the builder), without internal gap notes.

Rules of the kit, enforced by `audit-kit.py`: the source report must be a
`release` build; every example in the guide runs on the build; all kit docs and
`latticedb-cli --help` are scanned for internal vocabulary; and `--verify-docker`
builds and runs the Docker Compose stack from the kit alone.

## What a report does not claim

It is one run. It does not replace three runs under load, the Supervisor's
sign-off (T-505), or a fuzz campaign; and in-process tests — the kernel and
the listener inside the test process — keep no application log, because
their events reach no subscriber (T-510, proposed).
