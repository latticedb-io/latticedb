# STATE — session handoff (volatile; durable rules live in AGENTS.md)

> Updated: 2026-12-12 (**ALL client/server plan tasks T-521..T-523 are DONE and in `review`!** T-520 `t520-streaming-script` → T-519 `t519-interactive-shell` → T-518 `t518-docker-image` → T-522 `t522-release-evidence` → **T-523** `t523-second-audit-kit`; second audit kit ready and verified at `~/dev/isolated/latticedb-reports/006-2026-12-12-second-audit-kit`; awaiting the owner's second external audit / M5 direction) · Read this first after any restart: the first entry is where to start.

> **READ FIRST — ENGLISH ONLY (AGENTS.md rule 8, owner-mandated, strict, whole project).**
> Every reply to the owner is in English, ALWAYS — even when the owner writes in Russian.
> The previous session broke this four times in a row by mirroring the owner's language and
> was restarted for it. Check the language of every reply before sending it. No exceptions,
> no "for this session": the rule is binding on every agent and every session.

## Where we are

- **START HERE: The entire client/server plan (T-521 → … → T-523) is COMPLETE
  and in `review` (2026-12-12 — tag `t523-second-audit-kit`). Ready for the
  second external audit and the owner's direction on M5 / next stage.**
  - What T-523 shipped:
    - Cleaned all internal document citations (`SPEC-0*`, `ARCHITECTURE`,
      `DEC-*`) from `latticedb-cli --help` (`cli/src/app.rs`) and interactive
      `SHELL_HELP` (`cli/src/shell.rs`), pinned by `cli/tests/connect.rs`
      (closes T-512 (3)–(4)).
    - Updated `tools/test-evidence/kit/{README.md,examples/quickstart.sh,examples/tour.txt,docker/*}`
      and `tools/test-evidence/audit-kit.py` to package BOTH release binaries
      (`latticedb` + `latticedb-cli`), require a `release` evidence report,
      bundle all 14 client-facing release test sets (97 tests, 859 launches),
      capture `examples/quickstart.out` against the kit binaries, enforce zero
      internal vocabulary across all kit docs and `--help`, write `SHA256SUMS`,
      and run `--verify-docker` directly against the assembled kit.
    - Fresh release evidence report:
      `~/dev/isolated/latticedb-reports/005-2026-12-11-release-full-00a6ddf`
      — **929/929 tests passed in 124 sets, 879 pairs (0 unpaired, 0 unmet,
      0 mismatched, 0 secret hits), all 4 CI gates exit 0, whole**.
    - Second external audit kit:
      `~/dev/isolated/latticedb-reports/006-2026-12-12-second-audit-kit`
      — verified **from the kit alone**: 1,925 files checked by
      `sha256sum -c SHA256SUMS`, `examples/quickstart.out` green, zero internal
      vocabulary, and all 8 live Docker Compose stages (launch, non-root PID 1,
      separate client container over TCP+STARTTLS `require` & `verify_full`,
      guide sequence, streaming `script -`, interactive `shell`, wire `database
      create`, and volume persistence across `down && up`) green!
  - **Decisions made under AGENTS rule 14 to report to the owner:**
    1. **T-520:** `script -` streams line-by-line and flushes stdout after each
       command in both modes, while `script <file>` retains whole-file
       tokenization so a malformed file never half-applies.
    2. **T-519:** Zero external line-editing crate dependency (MANIFEST P11):
       OS canonical editing with stderr prompts on ttys, zero prompts on pipes,
       and a stdin-reader thread + 25 ms client `poll_live` loop so pushed
       watches and keepalives work over UDS, TCP, and TCP+TLS. Fixed **ED-97**
       (`lattice_client::frame::read_frame_if_ready`, client half of ED-50).
    3. **T-518:** Switched Docker base image from `debian:bookworm-slim`
       (glibc 2.36) to `debian:trixie-slim` (glibc 2.41) because release
       `latticedb` references weak `GLIBC_2.39` symbols; entrypoint refuses an
       empty volume without `LATTICEDB_INIT_PASSWORD` / `_FILE` (no default
       password), binds `0.0.0.0:<port>` after `init --tcp` for restart IP
       stability while keeping `hostname: latticedb` in the cert SAN, and
       unsets the password before `exec latticedb serve`.

- **Prior milestone entry (2026-12-11, T-522 — tag `t522-release-evidence`):**
    - `tools/test-evidence/run.py`: `--release` mode, updated `E2E_FILES` (17
      sets), accurate `expected_events` for client mode / `init` / `warn`
      profiles (`server`, `analytics`) / `--config`, immutable-id checking on
      `script`/`shell`, and product-output secret scanning (no false positive
      from negative CLI password-refusal `test.jsonl`).
    - `cli/tests/client_server_e2e.rs` (3 tests, debug + release): all four
      profiles (`dev`, `laptop`, `server`, `analytics`) with `config show`,
      `config validate`, `--config`, `init`, `serve`, and `--connect`; full
      zero-hand-written-files client/server e2e (`init --tcp` → `serve` with
      JSON file log → `latticedb-cli --connect` over UDS SCRAM and TCP+STARTTLS
      `verify_full`, `script -`, live pushed `shell` watch across two CLI
      processes, wire `database create`, `AUTH_FAILED`, `SIGTERM`, `audit
      export` + `audit verify` on the server binary's own log); `user` +
      backup/restore under `--config`.
    - `tools/test-evidence/gaps.toml` and `docs/TEST-EVIDENCE.md` updated;
      BACKLOG ED-80 closed.
    - Release evidence report: `~/dev/isolated/latticedb-reports/004-2026-12-11-release-full-3eaf1a2`
      — **929/929 tests passed in 124 sets, 879 pairs (0 unpaired, 0 unmet
      event expectations, 128 id checks / 0 mismatched, 0 secret hits), all 4
      CI gates exit 0, `latticedb-evidence check` whole**.

- **Prior milestone entry (2026-12-11, T-518 — tag `t518-docker-image`):**
    - `tools/test-evidence/kit/docker/{Dockerfile,entrypoint.sh,docker-compose.yml}`
      and `.dockerignore`: `debian:trixie-slim` (glibc 2.41 matching release
      `latticedb`'s weak `GLIBC_2.39` symbols), FHS layout (`/etc/latticedb`,
      `/var/lib/latticedb` 0700, `/run/latticedb`), non-root `USER latticedb`,
      both `/usr/bin/latticedb` and `/usr/bin/latticedb-cli`, socket+pid
      `HEALTHCHECK`, fail-closed entrypoint requiring `LATTICEDB_INIT_PASSWORD`
      or `LATTICEDB_INIT_PASSWORD_FILE` on empty volumes, `hostname: latticedb`
      SAN for `tls=verify_full`, `listen_tcp = 0.0.0.0:<port>` across restarts,
      password unset before `exec /usr/bin/latticedb serve`, separate `client`
      compose service (`profiles: [client]`).
    - `tools/test-evidence/verify-docker.sh`: full 8-stage live Docker Compose
      acceptance (all 8 stages green against Docker 29.9.3 / Compose v5.7.1,
      zero containers/volumes/images leaked).
    - `crates/latticedb/tests/ci_workflow.rs`: added
      `the_docker_kit_files_are_valid_and_follow_fhs_layout`.

- **Prior milestone entry (2026-12-11, T-519 — tag `t519-interactive-shell`):**
    - `cli/src/shell.rs`: `latticedb-cli [GLOBAL] shell` in both client
      (`--connect`) and embedded (`--dir`) modes. Rule-14 line-editing
      decision: zero external line-editing dependency (MANIFEST P11); OS
      canonical editing with stderr prompts (`latticedb(<db>)> `, `*`/`!` for
      open/aborted txn) only when stdin & stderr are ttys, and a stdin-reader
      thread paired with a 25 ms client `poll_live` loop so server-pushed
      `EVENT`s, `NOTICE`s (`WATCH_PAUSED` auto-renewing credit), and keepalive
      `PING`s run while idle over UDS, TCP, and TCP+TLS.
    - Dot-commands: `.help`, `.format [text|json]`, `.watches`, `.quit`/`.exit`.
    - Live watches: `watch sub [--since lsn] [--kinds …] [--subtree id]`,
      `watch unsub <id>`, `watch list` (refused outside `shell`); one-shot
      `watch` preserves events belonging to active live watches; embedded mode
      supports live watches across own writes.
    - Transactions span lines (DEC-53 errors print on stderr and keep the shell
      alive); `cursor open|fetch|close` pages row-by-row (`(end of cursor)` in
      text mode); `database list|status|create|drop` work in client shell.
    - **Found and fixed (ED-97):** `lattice_client::frame::read_frame_if_ready`
      waits for byte 0 under the short poll slice (`Ok(None)` iff 0 bytes) and
      completes begun frames under the full session budget, closing the client
      half of ED-50.
    - Tests: `cli/tests/shell.rs` (4) +
      `lattice_client::frame::tests::poll_read_never_drops_a_partial_frame` (1).
      **925 green ×3 (3/3 stress, zero `/tmp` leak); fmt + clippy clean;
      18/18 mutants killed** (`tools/mutation/mutants_t519.py`).
    - Closed BACKLOG ED-77 (audit F5) and recorded/fixed ED-97.

- **Prior milestone entry (2026-12-11, T-520 — tag `t520-streaming-script`):**
    - `cli/src/output.rs`: `Out::flush_to(&mut self, writer: &mut dyn Write)`
      writes buffered bytes, clears the buffer, and flushes `writer`.
    - `cli/src/app.rs`: `run` / `dispatch` / `client_mode` stream through
      `&mut dyn Write`, flushing `stream` even on error (e.g., `schema plan`
      rejection tables).
    - `cli/src/script.rs`: `script -` reads and executes line-by-line from
      locked stdin (`BufRead::read_line`), flushing each command's output
      immediately before reading the next line in both embedded and client
      modes; stops immediately on refusal/syntax/non-UTF-8 errors without
      waiting for stdin EOF while keeping prior commits and rolling back any
      open txn; refuses `schema plan/apply -` inside `script -` (exit 2).
      `script <file>` retains whole-file tokenization so a broken file never
      half-applies while flushing per line during execution.
    - Tests: `cli/tests/script_stream.rs` (6 tests covering embedded & client
      streaming before EOF, multi-line txns, immediate stop on failure/syntax/
      non-UTF-8, file-vs-stdin contrast, `schema plan/apply -` conflict,
      `schema plan` rejection flush, CRLF + text streaming + uncommitted txn at
      EOF) + `grammar_golden::out_flush_to_writes_clears_and_flushes_the_sink`
      (1). **920 green ×3 (3/3 stress, zero `/tmp` scratch leak); fmt + clippy
      clean; 12/12 mutants killed** (`tools/mutation/mutants_t520.py`; 1
      retired equivalent).

- **Prior milestone entry (2026-12-11, T-516 — tag `t516-client-cli`):**
  - `lattice-wire::arrow`: `decode_cell` (all 11 Arrow cell types back to
    `Value`) and `decode_catalog` (all 14 `SCHEMA_READ` Arrow tables + all 4
    deprecation sets back to `(Catalog, Deprecations)`).
  - `serve.rs` + `lattice-client`: `ACTION` tag `0x0052` (`PAYLOAD`) decoded
    by the listener and carried by `Request::Action { payload }` (closing
    MODEL §8a's `[O]`); `lattice-client` gained typed `schema_plan`,
    `schema_read`, `blockers`, `history`, `cursor_open`, `shared_cursor_open`,
    `cursor_fetch` (stitching `more == 1` multi-frame fetches), `cursor_close`,
    `watch_sub`, `watch_unsub`, `decode_watch_event`, and `Snapshot::decode`.
  - `latticedb-cli`: unified `Session` over `Backend::{Embedded, Client}` so
    every command module (`write`, `read`, `schema`, `ops`, `command`,
    `script`) runs identically in both modes without touching a kernel.
    `--connect` / `LATTICEDB_URL` + `--password-file` /
    `LATTICEDB_PASSWORD_FILE` / `LATTICEDB_PASSWORD` / single tty prompt
    (`latticedb::password::prompt_once`) / `client_cert` / `uds_peer` / layout
    socket (DEC-49 D8). Refuses embedded-only flags and file-only verbs
    (`verify`, `user *`, `audit *`, `database export|import|rebuild-from-snapshot`)
    by name (exit 2). Wire `database create` prints `served: "at once"` (T-527).
  - Tests: `cli/tests/client_mode.rs` (3 tests: full dual-mode acceptance
    SGT-17.1–17.3, SGT-16.3, WPT-7.1/7.3/7.4, WPT-8.2, cursors, ops, watch,
    scripts, `action --payload` verified in journal, plus 15 read commands
    byte-for-byte identical in text & JSON on the SAME database; lifecycle over
    the wire with `served: "at once"`, `IN_USE`, `FORBIDDEN`; `--password-file`,
    `LATTICEDB_PASSWORD_FILE`, `LATTICEDB_URL` + `--db`, layout socket, TCP +
    STARTTLS `verify_full`, `AUTH_FAILED` without leaking secret), updated
    `cli/tests/connect.rs` (5), `lattice-wire` `arrow_payload` (+1 + 4
    deprecations), `lattice-client` lib (+1).
  - **913 green ×3 (3/3 stress pass); fmt + clippy clean (`-D warnings`);
    20/20 mutants killed** (`tools/mutation/mutants_t516.py`).
  - **Note on replies to the owner:** keep replies in plain paragraphs with no
    list markers (`-`, `1.`), as the owner's terminal renderer truncated list
    items previously.

- **Prior milestone entry (2026-12-11, T-527–T-529):** T-527, T-528 and T-529
  are DONE and in `review` (tags `t527-ed52-mitigation`, `t528-dec55`,
  `t529-dec56`).
  All three owner-confirmed decisions of 2026-12-11 are recorded and implemented:
  1. **T-527 (`t527-ed52-mitigation`, BACKLOG ED-52 option 1B):** embedded
     `database create` and `database import` carry `served: "when the Host next
     starts"` in text and JSON (wire `DATABASE_CREATE` in T-516 will carry
     `served: "at once"`). On `HELLO` for a registered database the running Host
     does not serve, `serve.rs` refuses `NOT_FOUND` by name (`registered, not
     served; restart the Host to serve it` or `its directory is missing`) and
     logs `host.database_unserved` (`present: true|false`). Deferred target 1B
     (registry atomic write as trigger, DEC at implementation) recorded in
     BACKLOG ED-52 and TASKS T-527. Tests: `database_cli`, `export_import_cli`,
     `host_serve::t527_wire_create_serves_at_once_while_embedded_registration_waits_for_restart`.
     10/10 mutants killed (`tools/mutation/mutants_t527.py`).
  2. **T-528 (`t528-dec55`, DEC-55, SPEC-02 §12.57, SPEC-03 §9.12a, BACKLOG
     SQ-83 + ED-95 + SQ-84):** one rule by record kind, live and replay alike —
     an `AUTHZ`-only unit does not advance `write_seq` (P9, §9.12a, D6, WPT-7.5,
     SGT-14.1, SGT-14.3 unchanged). Shipped with it: ED-95 (P2) fix — removed
     unconditional `self.txn = None` in `Verdict::Deny` and guarded
     `end_failed_txn` by `self.in_txn(session)`. Deferred 2B recorded as M5
     question **SQ-84** ("should a refused attempt cost a journal unit?").
     Tests: `kernel_authz` +4 (P1–P4, own refused reads/operator verbs, SGT-14.3
     REVOKE, replay digest + `write_seq`), `kernel_oracle` extended with
     grant-less `STRANGER` refused reads and commands across 1000 logs. 9/9
     mutants killed (`tools/mutation/mutants_t528.py`).
  3. **T-529 (`t529-dec56`, DEC-56, SPEC-02 §12.58, SPEC-03 §9.12, BACKLOG
     SQ-82 + ED-96):** quiet `ADVANCE_TIME` units (`due_timers == 0`, no fact
     record other than `ADVANCE_TIME` / optional `AUTHZ`) do not advance
     `write_seq`, live and replay alike; any tick firing a deadline or popping
     any timer (deadline, transition lag, guard lag) still conflicts. Untouched
     open scratch (`open.records.is_empty()`) follows `logical_us`; once staged,
     scratch keeps its planning instant so two commands in one atomic txn can
     never falsely pass `lag_ok`/`EpochGte` and poison on commit. Removed the
     SQ-82 200-retry loop from `workload.rs` and closed its `gaps.toml` note.
     **Bonus find by `kernel_oracle` and fixed (ED-96):** `plan_create_node`
     indexed `arrays.graph_of(p)` before `type_key_of(p)?` — an out-of-range
     parent id panicked the kernel thread instead of returning `NOT_FOUND`.
     Tests: `kernel_semantics` (+2 + updated `advance_time_never_joins_an_explicit_txn`),
     `kernel_write_path` (+1 ED-96), `kernel_oracle` (RACER mixes `advance_time`
     + real writes across 1000 logs), `host_serve::dec_56_explicit_txn_commits_without_retry_under_server_1ms_clock`
     (10 multi-RT txns under 1 ms `server` clock, 0 retries).
     **908 green ×3 (3/3 stress pass); fmt + clippy clean; 9/9 mutants killed**
     (`tools/mutation/mutants_t529.py`).
  **Next up:** **T-516** (the tool as a network client — `latticedb-cli --connect`;
  note `ED-90` touches T-516/T-503, and T-516 prints `served: "at once"` on wire
  `database create`).
  **Note on replies to the owner:** keep replies in plain paragraphs with no
  list markers (`-`, `1.`), as the owner's terminal renderer truncated list
  items previously.

- **Prior milestone entry (2026-12-11, T-515):** T-514, T-515, T-525 and T-526
  are in `review` — T-515 is WHOLE since 2026-12-11 (tag `t515f-host-arms`). The last step in one
  paragraph: **DEC-54** (SPEC-02 §12.56) decided, before any code, what
  DEC-44 had left open — the number `0x01AD`, `path` = the registry's, a
  code for "in use" (`IN_USE 0x031C`), a database created over the wire
  BORN OWNED (the role `owner`, every scope, granted to the creating
  session's subject — `init`'s first grant, now `host::first_grant`) and
  SERVED AT ONCE under its own clock loop, DROP that closes what the Host
  serves and is REFUSED UNDER A SESSION (a session cannot drop the database
  it is connected to), a registered entry with no directory unregisters
  (ED-94), a registry-less listener refusing `INTERNAL` after the gate —
  and **a `u32` of the block is FOUR bytes**: T-515's own first steps wrote
  eight (MODEL §11 has the six guesses). Code: `serve.rs`'s served
  databases are a shared map behind `Live` (`attach`, `retire`,
  `advance_time` typing `Away`), `Request::{Authorize, Retire}`,
  `Db::retired`, the `Lifecycle` trait (`ServeOptions::lifecycle`) and its
  arm; `host_serve::Registry` + `Clocks` by key (`RunningHost::clock_loops`);
  `HostError::SessionsOpen`, `refusal()`, `relative_path`,
  `create_database_owned`; the wire's codecs and the client's four calls.
  Tests: `host_serve` +6 over a real Host, `host_registry` +2, `serve` +2,
  `operator_block` rewritten, the wire's and the client's unit tests.
  **899 green ×3 (120 s a run); fmt and clippy clean; 62/62 mutants**
  (`tools/mutation/mutants_t515f.py` — two first survived and one was
  BROKEN; the tests followed).
  **Tell the owner (rule 14): DEC-54 is the lead agent's — six delegated
  decisions in one entry; the two a client would feel are the born-owned
  grant (a subject holding `administer` at one database creates another and
  owns it) and `IN_USE` on a database with a session open on it (the
  embedded `drop`'s refusal of a database under a writer, kept for
  sessions; a session cannot drop its own database).** Also found: a
  denied READ inside an explicit txn moves `write_seq` and refuses the
  session's own commit — SQ-82's class, noted in its row.
  **WAITING FOR THE OWNER: three confirmations, the discussion to reopen
  after a restart (2026-12-11, after T-515's report).** The owner asked
  for an analysis of two proposals of theirs, "with options and
  recommendations per each problem", to then "confirm the best
  decisions". It was delivered; a copy lay in
  `/tmp/opencode/analysis-ed52-refusal.txt` (scratch). Everything needed
  is below. The owner then found their display cutting every reply:
  **list items (`-` and `1.`) reached them cut after a few characters,
  paragraphs rendered whole** — so on the restart, re-present the two
  problems and the recommendations in plain paragraphs with short lines
  and NO list markers, and write what they must read to a file; the
  stored messages were whole (checked read-only in opencode's store).
  Then take their confirmation.

  **Problem 1 — ED-52's remainder.** A database the embedded tool
  registers under a running Host is not served until a restart. Facts:
  the wire's `DATABASE_CREATE` attaches at once (DEC-54); the tool's
  `database create` and `database import` write the registry and stop,
  the Host is not told; a client then gets `NOT_FOUND` "unknown
  database", which is false (registered, unserved); the Host leaves no
  sure marker for the tool (a pid file beside the socket; a Host that
  died leaves it). The owner: "Accept as a deferred admin-plane task";
  do now, cheaply: (a) name the gap in the tool's result and "log the
  same on the host"; (b) pin the asymmetry with a test; (c) write the
  target into the task — registration makes a database served
  immediately, one rule for both channels, "not re-read the registry,
  but a single admin-plane operation to attach a database to a running
  host", its own DEC when implemented; (d) a one-line record. My
  analysis: (a) agreed, as a FIELD `served`, in text and JSON — the
  tool says "when the Host next starts" (true with or without a running
  Host), the wire's CREATE says "at once" in the same field; the Host
  cannot log at registration (not told) but can answer BY NAME and log
  when a client asks for a registered-but-unserved database (through the
  `Lifecycle` hook: `status(key)` is Ok, so `NOT_FOUND` with "registered,
  not served; restart the Host to serve it") — recommended, since today's
  answer is false. (b) agreed with a caution (a test asserting a defect
  can make it law — the ADVANCE_TIME scar in MODEL §11): assert what
  must stay true — wire-created served at once, the tool-registered one
  refused BY NAME, served after a restart — and carry the task id in the
  "until restart" half's name. (c) the goal is right, the mechanism has
  a gap: the embedded tool cannot call an admin-plane operation (mTLS
  client certificate it does not have), so for the tool channel the
  target needs (i) a credential for the tool, (ii) the tool refusing to
  register under a running Host ("create over the wire, or stop the
  Host"), or (iii) two steps. The other mechanism: the registry's own
  atomic write as the trigger — the Host watches its registry file and
  attaches what appeared; every producer covered (create, import,
  init); no credential; implicit. **My recommendation is that one**,
  though the owner wrote "not re-read the registry" (a reload re-reads
  on a timer or on demand; this is one event). (d) proposed wording:
  "ED-52: deferred to the admin-plane task. Correctness intact,
  observability lacking. Mitigations: the tool's result names it, the
  Host's refusal names it, a test pins it. Target: a database is served
  at once through both channels. DEC at implementation." Size: half a
  session for (a), (b), (d) and the honest refusal.

  **Problem 2 — a refusal inside an explicit transaction (SQ-82's
  family).** The owner's root cause: the kernel journals its own
  refusals, so a refused read advances the LSN (22 → 25) and the
  session's COMMIT fails with ORDER_CONFLICT. Proposed rule: "the LSN
  moves only on state transitions. A refusal is not a state transition
  and must not move the LSN". Decision point: why refusals reach the
  journal at all — derivable from state: no journal entry (the clean
  option); dependent on non-replayable input: keep them as attributed
  non-records, excluded from the check; "pick one, not both". Do not
  patch the check with per-session adjustments, nor ship the behavior
  with documentation. Record a separate SQ entry referencing SQ-82; the
  target rule in its own DEC (DEC-53's principle); tests: refusal inside
  a txn then COMMIT succeeds; refusal, rollback, a clean new txn;
  deterministic replay of refusal paths; every in-transaction refusal.
  My analysis, two corrections. (1) The LSN is the journal's position
  and stays gap-free: refusals are journaled ON PURPOSE — pillar P9
  ("every allow/deny journaled"), SPEC-03 §9.12a / D6 (2026-12-01, the
  owner's: a deny is a unit of one), and WPT-7.5, SGT-14.1 assert it.
  What must not move is the CONFLICT CLOCK: `write_seq`, compared with
  `base_seq` at COMMIT, bumped once per unit in `commit_unit` and at
  replay (kernel.rs:1828, :3074) — it counts a deny unit although a
  deny changes no state (replay already says "a decision, not a fact").
  (2) The hole is wider. **Found by a kernel probe (a temporary test in
  `kernel_authz`, removed again; the tree is clean).** P1: another
  session's refused READ while I hold a txn — LSN 22 → 25, my COMMIT
  fails ORDER_CONFLICT. **P2: another session's refused COMMAND while I
  hold a txn — LSN 25 → 28, MY TXN IS SILENTLY DROPPED (`in_txn` false,
  and not "ended" by DEC-53: no `txns_ended` entry), my next write
  AUTO-COMMITS (LSN 28 → 31), my COMMIT then says NO_OPEN_TXN.** It
  breaks DEC-53 and WPT-5.2, and it is abusable by a subject with no
  grant. Cause: `execute_inner`'s deny arm does `self.txn = None`
  unconditionally, whichever session owns the txn (the wrapper's
  `end_failed_txn` already handles the refusing session's own). P3: my
  own refused operator verb inside my txn — COMMIT fails ORDER_CONFLICT.
  P4: refused read, ROLLBACK, a new txn — commits clean. The LSN rule
  would not fix P2. On the decision point: the verdict is derivable
  from state given the request, the ATTEMPT is not (a refused request
  leaves no fact; replay never sees it again) — the deny record holds
  exactly the part that cannot be recomputed, so by the owner's own
  criterion it is the "keep" branch.
  The options. **2A, recommended:** the deny stays in the journal; one
  rule by record kind, no per-session logic in the check — the conflict
  clock counts only units that change state, live and replay alike;
  plus the P2 correction (a refusal ends only the refusing session's own
  txn: one line removed, to do AT ONCE — a defect against a standing
  DEC). Unchanged: P9, §9.12a, WPT-7.5, SGT-14.1; SGT-14.3 still holds
  (a REVOKE changes state). Not fixed by it: a refused attempt still
  costs a journal unit and a sync, so a grant-less subject can grow the
  journal by flooding refusals — an M5 hardening question. Tests as the
  owner listed, plus the P2 regression, replay identity on a journal
  with denials inside txns, and the oracle gaining refused reads and
  commands from a second subject (it has none today). Half a session
  with the DEC and mutants. **2B:** the clean option — a refusal
  journals nothing and denials go to the `security` log, which `audit
  export` reads. It amends P9, SPEC-01 §14, §9.12a, WPT-7.5 and
  SGT-14.1; the kernel emits no security event for an authorization
  denial today (verified: no such `security.*` anywhere); the file log
  is lossy at capacity (ED-82); and it does not fix P2. Its gain: no
  unit and no sync per refusal. Recommended "not now": a question for
  M5. **2C**, per-session adjustments in the check: agreed, not taken.
  **SQ-82 stays a separate decision** (a clock tick changes state:
  journal time); its recommendation (1) stands, the task after.

  **On confirmation, record:** BACKLOG **ED-95** (P2 — another
  session's refused command silently drops the open txn and the
  victim's next writes auto-commit; fix: one line); BACKLOG **SQ-83**
  referencing SQ-82 (a refusal inside a txn and the conflict clock; P1
  to P4; target DEC-55, "a decision is not a writer"); TASKS **T-527**
  (ED-52's remainder: step 1 now — the `served` field, the honest
  refusal, the test, the record; the target written in; the trigger by
  its DEC) and **T-528** (a refusal is not a writer: the P2 fix first,
  then the clock rule, the tests, the DEC) — both before T-516. None of
  these numbers is taken yet (checked). **To confirm:** ED-52 as
  analyzed, and the trigger; 2A with the P2 fix at once; SQ-82 option
  (1).
  The owner's standing instruction (2026-12-09): *go on with the
  rest, auto-approving minor decisions where the option is clear, until
  faced with a real decision; do not stop for any other reason.* The plan
  is TASKS.md §"The client/server plan (2026-12-08)": T-521 ✓ → T-517 ✓ →
  T-513 ✓ (`review`) → T-524 ✓ (`review`) → **T-514 ✓ (`review`)** →
  **T-525 ✓ (`review`)** → **T-526 ✓ (`review`, 2026-12-10 — SQ-81 →
  DEC-53, opened and done between T-525 and T-515)** → **T-515 ✓ (`review`,
  2026-12-11)** → T-516 →
  T-520 → T-519 → T-518 → T-522 → T-523.
  **T-526 (2026-12-10; tag `t526-dec53`) is whole:** SQ-81 → **DEC-53**
  (SPEC-02 §12.53; §12.30 revised; §5 carries the pointer; MODEL §8a and
  §11) on the owner's "WPT-1.1 - first option approved!": a failed explicit
  txn stays ended IN THE KERNEL until the session's `rollback_txn` or
  `commit_txn` — one rule at every reach distance. The kernel: `txns_ended`
  (per session), `txn_ended(session)`, `fail_txn(session, what)`,
  `ended_refusal(session)`, `TXN_ABORTED`; any refusal while the session's
  txn is open ends it — including a command that never joins one, which
  used to leave it open. The listener keeps only the failing request's
  number for the wire's hint. Tests: `lattice-tx` `txn_ended` 7,
  `kernel_authz` +, `kernel_semantics` one changed, `wpt_sockets` +1,
  WPT-1.1's library leg now sends the wire legs' own sequence. **863 green
  ×3 (and once more after the last test); 20/20 mutants**
  (`tools/mutation/mutants_t526.py`).
  **T-514 (2026-12-09; tags `t514a-dec50` … `t514h-binary-and-cancel`)** is
  whole: the crate `lattice-client` — `connect`, `error`, `transport`,
  `frame`, `scram`, `handshake`, `session` (`reply` / `reply_frame`, `poll`,
  `transport`, `set_credit`, `reply_waiting`, `cancel`, `cancel_here`),
  `request` (every write class of §7, the transaction's three frames,
  `ack_of`), `read` (`Read::Snapshot`, `Read::Node`, `arrow_of`),
  `client::open`; DEC-50, DEC-52; the test harness speaks on the crate.
  WPT-1.1 in its full form: the workload of every command class — 22 journal
  units pinned unit by unit — and a node and a snapshot read back typed,
  equal from library calls, a Unix socket and TCP with TLS; CANCEL driven
  both ways; and the shipped BINARY driven by the crate
  (`init_serve`'s `the_server_binary_is_driven_by_the_client_crate`).
  **T-525 (2026-12-10; tags `t525a-scratch-helper`, `t525-scratch`)** is
  whole: `latticedb_tests::scratch` — a name never met
  (`latticedb-<label>-<seq>-<run>`), removed when the test passes and kept
  when it fails, a removal that fails naming what holds the directory; 50
  copies gone; a whole-suite run leaves no `latticedb-*` entry under `/tmp`.
  **The workspace: 863 green ×3.** Mutants for the three tasks: 42 + 10 +
  20, all killed (`tools/mutation/mutants_t514{f,g,h}.py`, `mutants_t525.py`,
  `mutants_t526.py`).
  **T-515's first four steps (2026-12-10; step 1 `12bbc8d` / `t515a-dec44-45`; step 2
  `t515b-operator-block`) — history, each tagged; the fifth closed it (above).** Step 1: DEC-44 (SPEC-02 §12.54)
  and DEC-45 (§12.55) — the numbers, the registry golden. Step 2: the
  operator block end to end. Two findings from the re-read, fixed first:
  (1) the kernel refused EVERY grant-checked `ADVANCE_TIME` ("journal time
  is the Host's to move") against DEC-44 — now `administer` at the
  database through the command's own gate (`state.rs`; MODEL §11);
  (2) the Host's clock loop stopped on ANY tick error at debug level — an
  operator's word ahead of the clock would have frozen journal time —
  now a tick refused `NOT_MONOTONE` re-anchors it (`TickRefused::Behind`,
  `JournalClock::re_anchor`; ED-91; fails in 10 s without it). Then:
  `Kernel::authorize_admin`, `cursors_of`; the wire codecs
  (`lattice_wire::operator`, `::ack`); the server's arms (STATUS,
  ADVANCE_TIME on the write path, CHECKPOINT, REINDEX, the ACKs' additive
  fields, PARAMS' `server_version`; the lifecycle frames refused by name);
  the client (`Operator`, `Request::AdvanceTime`, `Ack`'s new fields,
  `Params::server_version`, `Session::from_ready` now takes PARAMS, the
  minor's guard `ClientError::Minor`). DEC-45 corrected on the evidence of
  a test: ACTION's `cancelled` entries are `{node, reason}` (the tag is
  `REASON`, `0x009B`), ROW_APPEND's `count` is rows. Tests:
  `latticedb::operator_block` 9, `host_serve` 1, `kernel_authz` 16, the
  clock, the client. **883 green ×3; 66/66 mutants**
  (`tools/mutation/mutants_t515b.py`).
  **Step 3 (`t515c-arrow-additions`) is whole:** the Arrow additions and
  NODE_READ's `epoch` (DEC-45 (3)–(6)) — `lattice_wire::arrow`
  (`column_batch` + `lsn`; `aligned_batch` + `<attr>.lsn`; nodes +
  `epoch`; edges + `kind_id`; `snapshot_batches` → five streams:
  `cell_lsns`, `vector_spans`), the client's `read.rs` (five streams, the
  epoch typed); WPT-1.1's facts carry the new fields at every distance.
  **885 green ×3; 18/18 mutants** (`mutants_t515c.py`).
  **Step 3b (`841c8b0`, `t515d-snapshot-vectors`): ED-93** — a snapshot was
  REFUSED over the wire when a vector attribute had no cell at `k = 0` on
  any node (`GraphView::attributes` names the scalar cells' attributes
  only; the long `vector_spans` looked its key up there). Fixed:
  `GraphView::vector_attrs`; a regression test written first.
  **Step 4 (`t515e-tool-parity`): the tool against the wire, field for
  field** — `cli/tests/wire_parity.rs`: the REAL tool (one script = one
  open) against `lattice-client`; the writes' ACKs on two copies, the reads
  on ONE database (wire while served, tool after the listener stopped).
  ED-92 fixed on the way (the tool printed a node's graph as an internal
  id). **886 green ×3; 20/20 mutants** (`mutants_t515e.py`).
  **T-515's last piece is done (2026-12-11 — the first entry has it).** What
  the re-read had listed as needed — a shared mutable database map, a way to
  add a kernel thread and a clock loop to a running listener and to end a
  database's sessions on DROP, a hook the connection thread calls after the
  kernel's gate — became `Live`, `Request::Retire` and `Lifecycle`; what it
  had not seen — that the Host is the writer the embedded drop refuses, that
  a created database had no grant, that the block's `u32`s were eight bytes —
  is DEC-54 and MODEL §11.
  **Decided by the owner and done:** SQ-81 → DEC-53 (T-526, above).
  **Open for the owner — each in BACKLOG with options and a
  recommendation; neither is done here:**
  - **SQ-82** — the Host's clock tick inside an open explicit txn refuses
    its commit `ORDER_CONFLICT` (every tick commits an `ADVANCE_TIME` unit
    and `commit_txn` refuses when `write_seq` moved): about one run in two
    at `dev`'s 10 ms, nearly every multi-round-trip txn at `server`'s
    1 ms. Library calls never saw it. **Rec. (1):** an `ADVANCE_TIME` that
    fired nothing is not a write — a small task before T-516. The workload
    retries the commit, bounded, until then.
  - **ED-90** — the product's own scratch under `/tmp` (`latticedb-cli`'s
    `verify` and `database import`, the kernel's prefix check) is named
    by a pid that comes round with the removal's error dropped. Nothing
    leaked (0 of each kind measured). For T-516 / T-503: whether the
    product keeps one at all.
  **Lessons of T-526.** (1) A rule moves, and what leaned on the old one
  shows: the determinism oracle's filler command was `ADVANCE_TIME` — the
  old kernel refused it and KEPT the txn, so its txns still committed; under
  the rule each ended, and commits per 1000 logs fell from 554 to 334. The
  oracle's client now asks for time from outside its txn, and one time in
  a hundred does so on purpose (counted, ≥ 5). Measure a baseline before
  recalibrating a floor: a throwaway `git worktree` at HEAD, its floor
  raised so the test prints what it measures. (2) A stand-in command is not
  a harmless filler: any real command can fail for its own reason. (3) A
  mutant that survives can be the ASSERTION's fault — K13 lived because
  my check read only the prefix both wordings share; say the message in
  full. (4) When the kernel takes a rule from the listener, keep the wire's
  observable text byte for byte — the request's number is the listener's
  to add — and refuse a frame behind the failure BEFORE reading it, as the
  listener used to. (5) Writing a file with the message cut mid-thought
  lands a broken file: read the tail of what was written before trusting
  it.
  **Also for the owner to know.** The old names' backlog is still under
  `/tmp`: 38 138 `latticedb-*` entries on 2026-12-10, plus what red runs
  kept since (the largest:
  `latticedb-kernel-wpt-*`, 5 593). A green run adds none now; the backlog
  stays until someone sweeps it — not done here, as decided ("a sweep by
  the run scripts: not taken"). Fixed on the way: ED-88 (the host's ACK of
  a transaction frame echoed no request id), ED-89 (`gaps.toml` did not
  parse). ARCHITECTURE §3 says what `lattice-client` depends on (core,
  schema, wire).
  **Lessons of T-525 (the ones that bite).** (1) A `let`'s bindings drop
  in reverse and a tuple's fields in order: what a scratch made is bound
  AFTER it — `let (dir, kernel) = …`, never `let (kernel, dir) = …`, never
  a whole tuple held as a temporary. The helper's release refuses a
  directory this process still holds open, so the wrong order fails the
  test by name: 54 failed at once when the helpers returned the scratch
  second. Helpers return the scratch FIRST; a struct that holds both takes
  it as its LAST field. (2) An inline temporary (`Kernel::create(&test_dir(
  "x"), …)`) is right only when nothing made in it outlives the call; a
  kernel, a Host or a log writer that does needs the scratch bound beside
  it. Three tests ran on removed directories for months that way. (3) A
  scratch's name can be a socket's path, and `UnixListener::bind` needs it
  shorter than 108 bytes: keep labels short; the pid left the name for
  that. (4) A process mid-`execve` cannot have `/proc/<pid>/fd` listed even
  by its parent; one that ended mid-scan answers `ESRCH`, not `NotFound`.
  (5) Adding a dev-dependency can make old code ambiguous
  (`serde_json`'s `u64 == Value` against an empty `vec![]`). (6) A
  transformers' exact-shape match is worth writing once (15 copies in one
  pass) — but every site it cannot match is by hand, and the audit for
  "claims a scratch, returns something else" is the list to walk.
  **Reported to the owner on T-526:** one thing the approved option's line
  did not spell out, decided inside it and written into DEC-53: a command
  that never joins a txn (`SCHEMA_TXN`, `ADVANCE_TIME`) asked inside one
  now ENDS it, where the kernel used to leave it open — because on the
  wire every refusal already did, and the rule is one.
  **Next: T-516 — the tool as a network client (R5).** Re-read first (rule
  10): TASKS.md's row and its plan text, including the note T-515 left for it
  (the embedded `database list | status | create` print two different
  `path`s; the wire carries the registry's; the embedded create makes no
  grant where the wire's is born owned — DEC-54 (2), (5)); SPEC-02 §12.16,
  §12.43, §12.30, §12.53; `docs/CLI.md`. SQ-82 is the owner's and touches
  T-516's `txn` over the wire (a tick inside an explicit txn refuses its
  commit `ORDER_CONFLICT`; the workload retries, bounded, until decided) —
  ask for it in the report, do not wait on it for the rest of T-516. ED-90
  (the product's own scratch under `/tmp`) is T-516's and T-503's to
  decide too. In client mode every verb's text and JSON must equal the
  embedded mode's: the parity file to grow is `cli/tests/wire_parity.rs`.
  **Lessons of T-515's last step.** (1) A green run before the last edit is
  no gate: a full suite passed, then one assertion added afterwards failed
  in the copy's baseline — run what changed after every change. (2) A
  mutant that survives is the TEST's: one fixture's fields were all zero
  (a fresh MANIFEST), one guard was already passed by `Session::request`
  (say what a non-ACK reply does), one was BROKEN by a closure whose error
  type could not be inferred (a mutant must compile). (3) `tools/mutation`
  has no filter: a re-run is a selection file — and it needs the copy
  synced and the baselines green first, every time. (4) Mutation runs keep
  what killed them: sweep `/tmp/latticedb-*` newer than the run's start by
  hand (today's red and mutation runs left about 390, swept; the old
  backlog of 38 644 stays, as decided). (5) A pattern matched against a file `cargo fmt` has reflowed
  fails: read the lines, then slice by anchors. (6) In zsh a stray word
  before a command runs as one (`/home fmt:`): read a composite line before
  it goes. (7) **Loop a new concurrency test ALONE** (`--exact`, and under
  `--test-threads 8`): the late connection's refusal passed three whole
  suites and six mutation baselines, and failed 32 of 60 alone — one fact
  (the kernel thread gone) has two failure paths, `send` and `recv`, and
  only one was answered by name (MODEL §11). (8) After a fix to a path a
  mutant covers, the gate is run again whole: baselines, 62 mutants, the
  suite ×3 — a verdict on an earlier tree is a verdict on that tree.
  **Rules the owner set this session, beyond AGENTS.md:** a problem is
  brought as options with pros and cons and one recommendation, one problem
  at a time; the TODO list is kept current; a stop needs a real decision.
  **Working notes.** Write a mutant file from the TREE (a heredoc written
  with the tool's workdir on the copy lands there and the next sync deletes
  it). In zsh an unmatched glob aborts the whole command line: `setopt
  nonomatch`, or `find -name`. A suite that leaves nothing behind is an
  assertion like any other: count `latticedb-*` under `/tmp` before and
  after `cargo test --workspace` (38 138 and 38 138 on 2026-12-10). A
  failing test's scratch is KEPT: after a red run sweep what it left by
  hand (`find /tmp -maxdepth 1 -name 'latticedb-*' -newer <a mark file>`).
  The harness's reader maps a reset to EOF: use `ends_cleanly` / `try_write`
  / `try_write_socket` to say what TCP says. After any ERROR the host
  closes the connection (DEC-51). `lattice_wire::tls::TlsStream::read`
  answers `WouldBlock` when a record carries no plaintext. Tests that fork
  for real go in a binary of their own (`lattice-tx`'s `forked_child`). A
  test that launches a binary takes `alone()` in every test of its binary
  (`tests/src/alone.rs`). `cargo fmt` touches neither the harness nor
  `tests/support/*.rs`: a patch script must read the text as it is.
- **2026-12-09 — SQ-80 → DEC-52: channel binding is negotiated by the offer.** The
  owner's direction, with my three corrections accepted (the host cannot choose
  plain inside a bound exchange; the refusal of a binding is named apart from a
  failed password; the plain attempt follows only under a verified TLS peer).
  Server: `refused_binding` in `serve.rs` (CAPABILITY_MISMATCH, hint
  `SCRAM-SHA-256-PLUS`), the decision and the AUTH frames name the bound variant
  (`ScramServer::is_channel_bound`), a bound decision asks the rule for either
  variant. Client: `Binding::{Require, Disable}` as an `Option` on the password
  credentials; `open` offers the bound exchange under TLS unless disabled, and
  on the named refusal aborts or makes one plain attempt on a NEW connection
  (the host closes after an ERROR — DEC-51 — so a restart cannot stay on it);
  `Session::channel_binding()` says Bound / NotBound / NotApplicable.
  Two tests followed the change: `tls` (two refusals are CAPABILITY_MISMATCH
  now) and `auth_wpt4` (the decision says the bound variant). 827 green ×3;
  8/8 mutants (`mutants_dec52.py`).
- **2026-12-09 — T-514: the harness speaks on the crate.** The harness's
  `Conn` implements `lattice_client::Transport` (send, receive_exact,
  upgrade_tls in place through a second descriptor), and the harness's
  `hello` is `lattice_client::handshake::hello` (PARAMS now carries `raw`).
  Every harness session's HELLO → PARAMS runs through the crate; 826 green
  ×3; 15/15 mutants (H03: the capabilities sent as 0).
  **Next, concretely:** the harness's `scram()` (it returns the frames the
  tests inspect — the crate's `auth_scram` returns only the end), then
  `Session::request/reply_of/consumed/renew` on the crate's `Session`;
  typed reads (SNAPSHOT, NODE_READ — the reply decoders are
  `lattice_wire::reads`); CANCEL needs a request long enough to cancel.
- **2026-12-09 — T-514: what was written is driven.** `wpt11_client` grew
  from 2 to 8: RESUME (the same id by a token; an unknown token → `RESUME_EXPIRED`
  and a fresh session), the three TLS states by address (the certificate names
  `localhost`: `verify_full` refuses, `verify_ca` takes the chain alone,
  `require` needs no CA — `tls_for` asked a CA for `require` at first, and
  DEC-43 refuses one with it), a chain to another CA refused under `verify_ca`,
  `poll` answering the keepalive (it returns how many frames came), channel
  binding over the wire, the grant renewed over 200 PINGs, a refused typed
  request as the refusal. Unit tests: the handshake without the server's proof
  (READY straight after the client's last message → `ServerNotVerified`; a
  wrong proof → the same) and with it, on a scripted transport
  (`transport::scripted`); the frame bound. 826 green; 14/14 mutants
  (`mutants_t514b.py`).
  **Lessons.** (1) A heredoc written with the tool's workdir set to the COPY
  lands in the copy, and the next sync deletes it — write mutant files from the
  tree. (2) `tls=require` must not demand a CA: the parser's own rule said so.
- **2026-12-09 — T-514: the crate's core, WPT-1.1 in its full form.** The owner
  said: go on with the rest, minor decisions auto-approved when the option is
  clear (after asking why I had stopped: I had stopped for my own context
  budget, which is not a reason). `lattice-client`: `error` (ClientError),
  `transport` (the `Transport` trait — `send`, `receive_exact`, `upgrade_tls`
  — and `Stream`: UDS, TCP, TLS through `lattice_wire::tls::TlsStream`),
  `frame`, `scram` (the server's proof IS checked — the harness's never did),
  `handshake` (hello, start_tls, resume, auth_peer/certificate/scram,
  RESUME_EXPIRED → a fresh READY), `session` (request ids, early events and
  notices, credit renewed under the floor by the grant READY gave, PING
  answered, `poll`, `ping`, `bye`, `cancel`), `request` (CreateNode, AttrSet,
  Action), `client::open` (Connection + Credentials + Options → Session; no
  default anywhere; a name resolves to several addresses and each is tried).
  Tests: `lattice-client` lib 13 (4 SCRAM against the wire crate's server
  half); `latticedb` `wpt11_client` 2 — the same journal at three distances,
  and the refusals as values. The harness's `ScramClient` is the crate's now
  (`lattice-pooler` dev-depends on `lattice-client` for it).
  **Found on the way:** `lattice_wire::tls::TlsStream::read` answers
  `WouldBlock` when a record carries no plaintext (a session ticket after the
  handshake) — the crate's reader reads on until the budget ends.
  **Decisions made (rule 14):** the budget is always the caller's; `channel_binding`
  is the caller's word (SQ-80); `Host::Layout` needs `Options.layout_sockets`
  (the layout's rule stays in `latticedb::layout`).
  **Still open in T-514** (see its row): the harness's Conn/Session/reads/
  RESUME/STARTTLS are not yet the crate's; RESUME, verify_ca, require, channel
  binding, CANCEL, poll not driven; typed reads not written.
- **2026-12-09 — T-514 step 0, DEC-50: the kernel's process check and the
  holder in `LOCK`.** `lattice_tx::process::Process` (pid + `/proc/self/stat`
  field 22, read without the heap); `Kernel::check_owner` / `owner_or_internal`
  first at every entry that can reach the journal or the lock (nine + `close`);
  `TxError::ForeignProcess`, `TxError::Process`, `DatabaseLocked { dir,
  held_by }`, `HostError::InUse { key, path, held_by }`, `lattice_tx::holder_of`.
  `read` delegates to `read_as` (checked once). Tests: `forked_child` — ONE
  test in its own binary (a forked child of a process whose other threads sit
  in an allocator can wait for a lock never released); everything the child
  needs is made before the fork; nine probes + `close`. 811 green ×3; 15/15
  mutants (`mutants_t514a.py`).
  **Step 1 done:** `lattice-client` is in the layout fence (`skeleton.rs`) and
  in the async-free fence (`KERNEL_CRATES`, seven now).
  **Steps 2–5 — where to start:** read `crates/latticedb/tests/support/harness.rs`
  (about 1 900 lines: `Conn`, `Session`, the reads, `ScramClient`, `reconnect`,
  `tls_conn`, `TlsClient`) and the T-514 row's list; then decide, with the
  harness in view, the crate's modules (transport, frame I/O with a budget,
  handshake, credentials — peer / password / certificate —, session with typed
  requests and replies, credit and windows, keepalive, NOTICE, CANCEL, RESUME)
  and its error type. Blocking calls only (the async-free fence). The harness
  then uses the crate and its duplicated client code goes; WPT-1.1 in its full
  form is the exit. Size: two to three sessions.
- **2026-12-09 — T-524, a fault close is graceful (DEC-51): `review`.** The
  connection thread closes gracefully when the last frame it sent was an ERROR
  (`send` marks it in a thread-local; the mark is the trigger): half-close —
  `TlsStream::close_write` says `close_notify` first under TLS — then read and
  discard until the peer closes or the keepalive budget ends.
  `serve_connection` takes the stream by `&mut` now, and STARTTLS replaces it in
  place (a second descriptor of the same socket). Tests: `tls` 20 (`wpt_3_3`
  forty times with `ends_cleanly`, a pipelined fault, a peer that never closes
  over TCP and over TLS), `serve::tests` 3, `lattice-wire` 1; **807 green, 3/3 whole-suite runs; 10
  mutants, 10 killed** (two retired as equivalent: the mark on every frame; the
  poll arm's break — the loop's own condition holds the budget).
  **Lesson.** A test that reads "the end" through the harness cannot see a
  reset: the harness maps one to EOF. `ends_cleanly`, `try_write` and
  `try_write_socket` were added to say what TCP itself says.
- **2026-12-09 — the owner confirmed DEC-43's four readings, one changed: a TCP
  host has no default `tls`** — refused by name, the four states in the message (was:
  `require`). The parser, both test files, DEC-43 (e), MODEL §8b, `docs/CLI.md`, the
  tool's usage and the CHANGELOG follow; 800 green, 74 mutants killed; tag
  `t513b-tls-said`.
- **2026-12-09 — T-513, the connection string (DEC-43): `review`.** SPEC-02
  §12.43 is the record: R6 verbatim, and the readings R6 left open decided by
  the lead agent under rule 14 — **tell the owner**: the userinfo is the user
  alone (a password is the `password` key); a Unix socket carries no TLS; TCP
  the string said no `tls` for is `require`, fail-closed; `tls_ca` with
  `require` is refused; no host named = the layout's socket (D8). Code: the
  crate `crates/lattice-client` with `connect` (the parser, the refusals by
  name, `to_url`/`to_keywords`, `Secret`, `choose_socket`); `cli/src/connect.rs`
  (`--connect`, else `LATTICEDB_URL`; a password refused, the three ways named;
  a well-formed string answered with what it names until T-516). Tests: 9 + 5;
  800 in the workspace; 74 mutants, 74 killed (`mutants_t513.py`).
  **The gate, honestly.** 3 × 800 green after the fix below; before it, one
  suite run in three failed in `host_serve` — root cause ED-85 (fork inherits
  the open lock descriptor until exec; proved with a std-only probe in
  `/tmp/opencode/flockprobe/`); fixed by `latticedb_tests::alone` in the six
  binaries that both open databases and launch processes (31 tests take the
  guard). One run in nine failed in `tls::wpt_3_3` — ED-86, a pre-existing RST
  race, recorded, not fixed.
  **The session paused overnight** (the owner: opencode asked for `/proc`
  access at 2026-12-08 20:04; resumed 2026-12-09 12:2x). What I read as
  "today's failed run" was yesterday's log. Found stale: three `latticedb
  serve` children leaked by the 2026-12-08 mutation runs (ED-87 — the runner
  now kills the whole session), killed; 40 379 scratch dirs (4.6 GB) removed
  from `/tmp`.
  **Lessons.** (1) Check the clock and the log's own timestamps before
  reading a failure as recent. (2) A flake is found with a probe at the lowest
  layer that shows it (std alone), not by reasoning over the product. (3)
  Patterns matched against a file `cargo fmt` has reflowed fail: edit by line,
  write each file as soon as its block is done. (4) A test binary that forks
  and locks needs `alone()`: every new test of such a binary takes it.
- **2026-12-08 — T-517 reworked: where LatticeDB lives (SQ-79 → DEC-49, the owner's
  "Approved! Go ahead!" on D1–D8): `review`.** SPEC-02 §12.49 is the record; DEC-46 and
  DEC-47 (4) carry "revised by DEC-49". Code: `latticedb::layout` (the three roots, the
  XDG bases, the runtime directory, the socket's name and its two refusals, the root
  refusal), `latticedb::locate` (the search order: a flag, `LATTICEDB_CONFIG`,
  `/etc/latticedb/config.toml`, the user's file; `--dir` alone takes the file beside the
  data; the data from `host.data_dir` or `--dir`), `HostConfig.host.data_dir` (the 65th
  key; profiles v2 carry the system layout's absolute paths — a profile IS the system
  layout's configuration), `ConfigFile::resolve` (one rule: relative to the file),
  `latticedb init [--system | --user | --dir]` (+ `--config-dir`, `--data-dir`,
  `--socket`; never root; two roots checked before made; a stray file in either refuses
  and the other is not made; cleanup across both), `serve` (the socket's directory
  made, a pid file beside the socket, root refused, `host.config` logged), the tool
  (`--dir`, `--host` as the older name, the search order, `--dir` alone enough for the
  registry's verbs). Tests: init_serve 9 (each layout on the real binaries), lib 13,
  host_serve/tls/config_wpt10/host_registry updated, `latticedb-cli` layout 4; **786
  green, fmt and clippy clean; 31 mutants, 31 killed.**
  **Tell the owner — an accident outside the repository:** while checking a refusal by
  hand I ran `latticedb init --system --user` in my own shell; the forms then overrode
  each other (fixed: alternatives, one form once) and it created `~/.config/latticedb`
  and `~/.local/share/latticedb` on this machine. Both held only that run's files
  (timestamps 19:09:49–50) and I removed both at once; nothing else was touched.
  **Lessons.** (1) A test that expects a refusal from a server must wait BOUNDED —
  under a mutant the server started and the test hung until the runner's cap
  (`serve_refused`). (2) Unit tests must not mutate the environment: two tests raced on
  `XDG_RUNTIME_DIR` — the helpers take their inputs as parameters now. (3) A mutant can
  be a no-op by `PathBuf`'s own semantics (`join` with an absolute path): retire it as
  equivalent, say why. (4) Two predicates for one law (`root_refusal`, `running_as_root`)
  let a mutant survive: one function.
- **2026-12-08 — SQ-78 → DEC-48 (a subject's name is a key): done.** The owner's decision
  ("of course we need it for each subject … based on already defined common rules and
  principals"): the SPEC-01 §2 key grammar for every subject, no new rule. SPEC-02
  §12.48 is the record. Enforced where a name is born: `user create|passwd|drop` and
  `--subject` (usage error, before any file is touched), `init` (already), the secrets
  file's writer and parser (`lattice-wire`, by name), the identity map (by table and
  value), the kernel's `GRANT`/`REVOKE` (`INVALID_KEY`, nothing planned). **BREAKING for
  an alpha secrets file** holding a subject outside the grammar. Tests: `lattice-wire`
  secrets_file (the quoted-names test became `a_subject_s_name_is_a_key`),
  `lattice-tx` kernel_authz +1, `latticedb` config_wpt10 extended, `latticedb-cli`
  user_cli +1. **ED-84 is superseded by SQ-79**: its two rules were the symptom of one
  directory holding everything.
- **2026-12-08 — T-517 (the default manifest generator): `review`.** DEC-46 (SPEC-02
  §12.46) is the record, delegated under AGENTS rule 14 — **the owner is told in the
  report.** `latticedb init --host <dir> [--profile <name>] [--database <key>]
  [--subject <name>] [--tcp <ip:port>] [--password-stdin]` writes into an absent or an
  empty directory: `config.toml` (the profile as a file, `dev` by default), the registry
  and the first database (`demo`), the role `owner` (every scope) granted to the first
  subject (`admin`) on it, the policy table (SCRAM on UDS; SCRAM under `tls = "require"`
  with `--tcp`), an empty identity map, the secrets file, and with `--tcp` a self-signed
  development certificate under `tls/` (`rcgen` moved from a dev-dependency to one).
  Nothing is written before everything is checked; a failure removes what was written
  and nothing else. `serve --host <dir>` reads `<dir>/config.toml`; a flag overrides it
  explicitly (`host.config` is logged). **Acceptance:** the real `init`, the real `serve`
  with no flag, and the repository's wire client (the socket tests' harness, `include!`d
  in `init_serve.rs`) over the real socket — SCRAM as the first subject, a schema txn, a
  write and a read, on UDS and over STARTTLS. **The re-read's finding (a), decided and
  recorded in TASKS.md:** the row's "the tool connects" is T-516's — the tool has no
  client mode before it, by the owner's order. **Found, open:** ED-84 — the tool
  resolves a config's relative paths against the WORKING directory, `serve` against the
  Host directory (init's output names `--secrets <dir>/secrets.toml` for a second
  subject; one rule is T-516's); SQ-78 — a subject name's grammar is written nowhere
  (init takes the key grammar). **For T-516:** `init`'s `to connect` line becomes the
  connection string; the tool should read `<dir>/config.toml` as `serve` does.
  Tests: `latticedb` init_serve (6 — all failed before: there was no `init`), lib init
  (5, among them an in-memory TLS handshake for the certificate's names), host_registry
  extended; **769 in the workspace, green; fmt and clippy clean.** Mutations: **27 — 27
  killed, 0 survived, 0 broken** (`tools/mutation/mutants_t517.py`).
  **Lessons.** (1) A failure's cleanup is tested by holding the process on stdin
  (`/proc/<pid>/task/<pid>/wchan` says `pipe_wait…`): between `init`'s checks and its
  first write there is exactly one such window — the password. (2) `Host::open` had to
  learn the Host's own `config.toml`: init writes the registry first, but a directory
  may legitimately hold the config alone. (3) The serve binary's log is coloured on a
  pipe unless `NO_COLOR=1` is set on the child (T-509's lesson again). (4) A hint the
  product prints must be RUN from another directory before it is written: `init`'s
  first `to connect` line would have written a second `secrets.toml` into the working
  directory (ED-84).
  **Next:** T-513.
- **2026-12-08 — T-521 (the auditor's defects): `review`.** DEC-47 (SPEC-02 §12.47) is
  the record, delegated under AGENTS rule 14 — **the owner is told in the report.**
  BACKLOG ED-73…ED-79 are closed. F1: `GraphView.vectors` (`count`, `first_k`,
  `last_k` per node and vector attribute; filtered by grants like the rows); the tool's
  vector row is `kind: "vector"`, in text `10 (the first cell of a vector of 4, k 0…3)`,
  and a vector with no cell at `k = 0` is listed where it had no row. F2:
  `latticedb config show <profile>`; `examples/audit-log.toml` ships (the kit builder
  copies it; the guide's §7 runs it in `quickstart.sh`); an error names the place of its
  key; `--help` names the way. F3: the grammar is unchanged (a rule's key); a call is
  refused naming `rule create`. F4 and F6 are said in `--help`, `docs/CLI.md` and the
  kit's guide; MODEL §7 carries the bound. F7: reasons name no code — in
  `lattice-validate` and the engine's `ParamError`; the mechanism had doubled
  `CONTAINMENT` and a GUARD's `SCHEMA` reference too; a containment reason is now what
  was found, the hint what is required.
  **Found on the way (tell the owner):** **ED-81, fixed** — with a log FILE a one-shot
  command's last lines were lost with it (16 of 20 `user create` left the day's file
  empty): the writer is non-blocking and its guard sat in a static; `latticedb::logging::flush`
  now runs after every tool command and after the Host's stop. **ED-82, open** — the
  file log is lossy at capacity (`tracing_appender`'s default; 128 lines) on the
  `security` channel too: backpressure or a dropped-line counter is the architect pair's
  call, proposed for T-503. **ED-83, open** — the host config's 64 keys have no reference
  a client reads (the docs said 66; the inventory is 64); proposed beside T-517's
  generated set. **Tooling** (`tools/mutation`): `stress.sh` wrote `finished` below
  `running`, where `wait_on.sh` never looked; each runner now leaves a pid file and the
  wait reads it.
  Tests: `latticedb-cli` audit_findings (15 — 11 failed before the fixes),
  `lattice-tx` kernel_read_path +1 and kernel_authz +1, `latticedb` config_wpt10 +3 and
  logging extended, `lattice-validate` rules_r1_r13 +1, `lattice-engine`
  algebra_sgt10 +1; **758 in the workspace, green; fmt and clippy clean.** Mutations:
  **41 — 41 killed, 0 survived, 0 broken** (`tools/mutation/mutants_t521.py`).
  **Lessons.** (1) A flush is proved by its JOIN, not by a race: without it a one-shot
  command lost its last line 16 of 20 times in a shell loop and 60 of 60 under a harness
  — and still one mutant run in thirteen saw the tool-level test pass. The logging test
  counts the worker's thread (`/proc/self/task`) before and after `flush`, with a
  bounded wait; the tool-level kills (A01, L02) are by schedule and are marked so.
  (2) `mutsync.sh`
  syncs the tree IT LIVES IN: run the repository's copy by absolute path — run from the
  copy it synced the copy to itself, and two mutants "survived" against a stale tree.
  (3) `mutate2.py`'s third argument is not a mutant filter: it runs the whole file.
  (4) A row's `k` is written by the row builder, so a mutant on the k = 0 filter
  (`<= 1`) hid behind it: assert the row LIST, not a set. (5) `Lab`-style fixtures that
  prepend the binary must not be handed an argv that already has it.
  (T-517 followed — the entry above.)
  **Before the first line of code of a task, read:** that plan section — the order, the
  six decisions R1–R6 made under AGENTS rule 14 (tell the owner in the next report), the
  surveyed facts (do not re-derive them), the steps per task; MANIFEST §10
  "Client/server re-cut (2026-12-08)"; and the task's own spec refs.
  **The owner's standing instructions (2026-12-08):** minor decisions are the lead agent's;
  a major, unobvious or ambiguous one is REPORTED — description, options, recommendation —
  and waits. No SDK before V1 is complete and the second audit has passed. The SQL-like
  query surface is a later grand stage, research first (BACKLOG BL-06). `~/dev/isolated/`
  holds the first audit's kit and report: read, never written.
  **Tooling, all in the repository:** the evidence `tools/test-evidence/run.py` and its
  command `latticedb-evidence` (`~/.local/bin`; `tools/test-evidence/install.sh`); the
  external kit `tools/test-evidence/audit-kit.py` with its templates in `kit/`; the
  mutation and stress runners `tools/mutation/` (AGENTS rule 15; a `README.md` there;
  scratch under `/tmp/opencode`). The whole suite: `tools/mutation/stress.sh 1`, detached,
  then `tools/mutation/wait_on.sh stress 60`.
  **Lessons that bite** (the 2026-12-07/08 entries below have the stories): `pkill -f` with
  a plain pattern kills the shell that runs it; an `&&` chain skips its own commit message
  when an earlier step fails — write the message first, read `git log` after; a test that
  launches its own test binary needs a product-mode guard, or one mutant makes it a fork
  bomb; a patch script aimed at rustfmt'd text keeps missing — read, then use the edit
  tool; a guide's examples are run before they are written down.
  **Open for the owner, not blocking:** whether M5's hardening precedes the second audit in
  full; the audit's items 5–6 (point-in-time restore, a crash and performance baseline) are
  proposals, not scheduled tasks.
- **2026-12-07 — resumed after the power-off.** The machine lost power on 2026-12-04 at
  22:06 (`journalctl --list-boots`: boot -2 ends there) and twice more on the 5th. Nothing
  of the repository was lost: the last session had ended on the 3rd at 20:59:51 (its last
  message is the T-401 report), no tracked file is newer than that, HEAD `f230ea3` is
  `origin/main`, `t401-admin-plane` is on the remote, `git fsck` is clean, all 240 tracked
  files hash to HEAD, 706 tests green (1m13s). **Lost with `/tmp`:** the mutation runner
  (`/tmp/opencode/mutate2.py`, `mutsync.sh`, `wait_on.sh` — AGENTS rule 15 names them);
  it is rebuilt before T-407's mutation run. The session's history was read back from
  opencode's own store (`~/.local/share/opencode/opencode.db`, read-only) to prove
  nothing was in flight. **Recovery checklist after any power loss:** `git status`,
  `git fsck`, `git ls-remote origin` (branch and tags), hash every tracked file against
  `ls-tree` (stat data survives a crash; content may not), the whole workspace suite.
- **2026-12-08 — the external audit kit: `review`** (owner request, the second reading: the DATABASE
  CLI tool and a working database for an external, black-box audit — no source, no internal tools,
  no word about the inside). `~/dev/isolated/latticedb-reports/003-2026-12-08-external-audit-kit/`:
  `latticedb-cli` 0.1.0-alpha.2 (release build), `docker/` (Dockerfile, entrypoint, compose — the
  database on a volume), `examples/` (schema, tour, the guide's whole sequence with its real
  output), `tests/` (the 23 tests that drove the tool as a client does: 23 logs, 252 launches
  with the command line beside the tool's own output), `README.md` — the guide (401 lines, every
  example run against this build), `SHA256SUMS`. Built by `tools/test-evidence/audit-kit.py` from
  `tools/test-evidence/kit/`. Checked from the kit alone: 564 files match, the image builds, the
  guide's commands run, data persists across containers. Only the client's vocabulary appears in
  its documents (scanned).
  **The owner's plan, checked with the two binaries and nothing else — T-512, proposed:** the
  tool cannot connect to a running server (it works on the database directory directly); the
  server does not start out of the box (`policies.toml`); `--help` cites internal document
  numbers; a record-typed attribute cannot be declared from the CLI. The kit therefore audits the
  database embedded in the tool (Docker gives it a persistent directory), not the network surface.
  **Lessons:** a `pkill -f` pattern killed the tool's shell again (write `[r]elease/latticedb`);
  a guide's examples must be RUN before they are written down — four of mine were wrong (node ids
  start at 0; an export restores under its own key only; a list attribute takes `append-*`; a
  script re-running earlier writes). The kit builder runs the whole sequence and keeps the output.
- **2026-12-08 — T-509 (test evidence reports): `review`.** Owner request; `docs/TEST-EVIDENCE.md`
  is the reference. `latticedb_tests::evidence` (a passthrough unless `LATTICEDB_EVIDENCE_DIR` is
  set) records one launch as one pair — the test's record and the application's own log; the nine
  spawn sites go through it; `tools/test-evidence/run.py` + `gaps.toml` write
  `~/dev/isolated/latticedb-reports/<NNN>-<date>-full-suite-<commit>/`: 108 numbered, named sets,
  a README and an INDEX, and per set the tests' logs, `pair.json`, `evidence/`, known gaps.
  Report `001-2026-12-08-full-suite-3d8daf6`: 737 tests passed alone and as CI runs them; 321
  pairs, 0 unpaired; 90 id checks, 0 mismatched; no secret shape in any log. The skill
  `test-evidence-report` and the command `/test-evidence-report` (`~/.config/opencode/`) carry
  the procedure to other projects — opencode must be restarted to load them.
  **The compliance answer:** the tests did NOT meet the goal — nothing that launched the product
  kept its log, or recorded one correlation attribute; fixed for every real-binary test. Open, as
  **T-510 (proposed)**: the in-process kernel and listener tests emit their log events to no
  subscriber, so they have no application log to pair.
  **The command (owner request, for the audit session):** `latticedb-evidence` — `~/.local/bin`, installed
  by `tools/test-evidence/install.sh`, running `tools/test-evidence/cli.py`: `summary`, `run`, `list`,
  `show`, `pair`, `gaps`, `check`. Report `002-2026-12-08-audit-session-d9c2a54` was produced and
  checked with it (737 passed, 321 pairs, 0 unpaired, whole). **T-510 and T-511 are described in
  TASKS.md with their steps** (the owner asked for descriptions, not one-liners): T-510, in-process
  test logs — one subscriber in place of three private captures, six steps; T-511, a fuzz campaign
  over the decoders — seven steps. Both wait for the owner's word. `gaps.toml` now quotes what
  `fuzz/README.md` records (a determinism target adds little; malformed input is the untested law).
  **Lessons of the day — the hard ones.** (1) A test that launches its OWN test binary as a
  product must make a lost-argument launch harmless: under mutant E16 the binary re-ran its tests
  recursively (65 000 processes). A depth counter did not suffice; a `…SELF_TEST_PRODUCT`
  environment under which every test returns at once does — proved by hand under the mutant
  before the runner ran again. (2) `pkill -f <pattern>` kills the shell running it when the
  pattern matches its own command line — write `[m]utate2\.py`. (3) An `&&` chain whose first
  step fails skips the rest in silence: the commit-message file was never rewritten and two local
  commits took the previous task's message (folded with `reset --soft`; nothing had been pushed).
  Write the message first, commit last, read `git log` after. (4) A test must not compute its
  expectation with the function under test — a mutant survived on that tautology. (5) A patch
  script aimed at rustfmt'd text keeps missing: read, then edit with the edit tool.
  **Next:** the owner's call on T-510, the M4 close and the Kotlin track (the T-407 entry below).

  Supervisor sign-off.** DEC-42 (SPEC-02 §12.42) is the record; MODEL §8a the reading.
  (a) `Kernel::export` — one checkpoint, then the live file set beside `EXPORT` (their
  lengths and CRC32Cs; `lattice-storage::backup`, a literal golden); a destination is
  refused BEFORE the checkpoint. `Host::import_database` — the export verified whole,
  copied, opened under SPEC-03 §8, registered only then, under the export's own id; the
  CLI's `database export|import` (the restore replayed twice, `verify`'s check).
  (b) `latticedb::audit` — the `security` channel of a JSON log as canonical JSON Lines,
  a versioned header with the record count and a SHA-256 over the records; `audit
  export|verify`; a secret-named field refuses the export and the import alike. SFT-6.3's
  export's half is green at the integration level (on the real binary); its retention
  half is T-503's with ED-16 (M5, as the owner placed it). Tests: backup_export 9,
  audit_export 7, host_import 5, export_import_cli 3, audit_cli 3 — 27 new, 733 in the
  workspace. Mutations: 86 — 85 killed in a clean run, 1 retired as equivalent (the
  explicit key sort, beside a serde_json that iterates sorted). Delegated under AGENTS
  rule 14 — the owner is told in the report.
  **Lessons of the day.** (1) A patch script that dies on an escaped quote writes
  nothing, and the module edits in the same script die with it: module edits and test
  edits go in separate scripts, and text with quotes goes through the edit tool, not a
  heredoc. (2) A fixture lies quietly: a helper that built each export in a FRESH Host
  made "database 2" id 1 — read the ids the fixture really issued before asserting on
  them. (3) A mutant that does not compile is BROKEN, never a kill (ED-65 again, B11).
  (4) B17 survived — a CRC in upper case in a file line was accepted: a form check no
  test had made; written. (5) **The mutation copy must not preserve mtimes (ED-71):**
  `rsync -a` after a run put the tree's old mtimes back over artifacts cargo had built
  from mutants, and the copy kept the last two mutants' binaries — two UNMUTATED
  baselines failed until the sources were touched. Run every target unmutated in the
  copy before a run's verdicts count; the runner's first tally was wrong too (an append
  under the wrong branch) — read the per-mutant lines, then the summary.
  **The mutation runner is rebuilt** — `/tmp/opencode/mutsync.sh` (checksum mode, no
  mtimes), `mutate2.py` (`--check` for the patterns; KILLED / SURVIVED / BROKEN /
  TIMEOUT / SKIP), `wait_on.sh`; a task's mutants live beside it (`mutants_t407.py`).
  AGENTS rule 15's paths hold again. ED-71 asks for a home in the repository.
  **Next:** the M4 close is the owner's call — the Rust track is done to its review
  (ARCH §13's exit criteria for M4 name the gateway matrix, the MCP demo and the
  pooler's identity translation, which belong to the Kotlin track: T-311 → T-312 →
  T-408 → T-403 → T-404, after the Rust track by the owner's sequence). Then the Kotlin
  track and the Supervisor's review of `t405b-policy-methods..t407-audit-export-seed`.
- **2026-12-03 — T-401 (the admin plane): `review`, awaiting Supervisor sign-off.** All
  three steps done: (1/3) the kernel's metrics registry (`15fb2ff`, `c362b78`); (2/3) the
  admin listener over mTLS, gRPC `Health` + `Metrics`, `GET /metrics`, WPT-1.2 with
  `WRONG_PLANE 0x031B`, the tokio dependency fence (`fd8201c`); (3/3) `SchemaAdmin`
  (`PlanSchemaTxn` = the wire's dry run, R11 with the catalog's grant; `ReloadPolicyTable`;
  `ListSubjects`) and `Storage.TriggerCompaction`. DEC-41 (SPEC-02 §12.41) is the record;
  MODEL.md §8a the reading. 706 tests x3 green, 238 mutations killed. Delegated under
  AGENTS rule 14 (SQ-35) — the owner is told in the report. **Next:** Supervisor review of
  `t405b-policy-methods..t401-admin-plane`; then T-407 (audit export seed) → M4 close.
  Lessons of the day are in MODEL.md §11 (the peeked byte read twice; TLS 1.3's client-side
  handshake success; a process-wide log cannot be counted across parallel tests; the admin
  rule's bound is a ceiling, not the right).
- **T-313, T-314, T-315 — `review`**, committed and PUSHED (origin/main was 10 behind;
  pushed 2026-11-30 with the DEC commit).
- **T-316 rule-10 re-read — done** (BACKLOG SQ-07/22/25/26/31/55 researched; ED-36/37
  recorded). Owner decided all six 2026-11-29: DECs in SPEC-03 §9.13–14, SPEC-02
  §12.15–16, ARCH §4 + §12.1, MANIFEST §10, `docs/MODEL.md`; T-322 opened.
- **T-322 Host database registry — `review`**: kernel single-writer lock
  (`<db_dir>/LOCK`, ED-37), `latticedb::host` (`databases.toml`, ids never reissued,
  Host lock), `latticedb-cli` skeleton + `database create|list|drop|status`
  (`docs/CLI.md`). Tests: `single_writer` (4), `host_registry` (9), `database_cli` (4),
  `grammar_golden` (9).
- **T-317 kernel semantics I — `review`** (2026-11-30): live-data R13, deprecation
  semantics, DEC-07/08 ops, DEC-06 in the kernel, ED-17/ED-19, journal time (SPEC-03
  §9.12: `ADVANCE_TIME` kind 14, timer-authored `ACTION`s, recovery of `logical_us` +
  `written_us`, Host clock `latticedb::clock`), engine timer-path fixes (ED-38), the
  guard-lag path (DEC-12, ED-39: a lag-blocked guard is armed, the lag elapsing is an
  evaluation point). Tests: `lattice-tx` kernel_semantics 31, records_golden 8,
  guard_arming 6; `lattice-schema` opslog_dec 2; `latticedb` journal_clock 3; CLI
  acceptance 13. Decided 2026-11-30: SQ-60 → DEC-11 (T-324 proposed), SQ-61 → DEC-13
  SQ-59 → DEC-14, SQ-58 → DEC-15 (a schema update never deletes data — AGENTS rule
  12), SQ-10 → SPEC-02 §12.17; order T-318 → T-325 → T-324 → T-321; versioning in
  force (AGENTS rule 13; the release command and tag check in T-319), SQ-62 → (b), one
  repository per non-Rust SDK (ARCHITECTURE §3).
- **T-316 full CLI — `review`** (`docs/CLI.md`, SPEC-02 §12.16): the command
  registry (writes, reads, cursors, watch, schema plan/apply/bundle/dump, ops, script
  mode + txn), the config completion it is the first consumer of (53 parameters), the
  automatic checkpoint (SPEC-03 §9.13), the codec default chain with zstd on
  (SPEC-03 §9.14; ED-09 closed), the secrets file + `user` verbs (SPEC-02 §12.15),
  Host binary `config validate|autodetect`. Tests: `acceptance` (11 — SGT-17.1–17.3,
  SGT-16.3, WPT-7.1/7.3/7.4, WPT-8.2, replay identity), `checkpoint_trigger` (5),
  `codec_chain` (5), `part_zstd_frame` (7), `secrets_file` (9), `value_golden` (10),
  `grammar_golden` (10), `user_cli` (6), `database_cli` (4), `kernel_options` (3).
- **Versions** (owner request 2026-11-30): `docs/VERSIONING.md` is the strategy —
  spec generation "v1" ≠ product version; stages `0.1.0-alpha.N → -beta.N → -rc.N →
  1.0.0`; `main` carries the NEXT version in `Cargo.toml`; `CHANGELOG.md` per cut; README
  badges. **Tag `v0.1.0-alpha.1`** = the first cut (this commit's parent). Its §8 lists
  what still needs the owner's word (naming line, when beta starts, crates.io, an AGENTS
  rule, the dogfooding project).
- Workspace: **408 tests green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets -- -D warnings` clean.**
- **Version:** tag `v0.1.0-alpha.1` cut 2026-11-30; `main` carries `0.1.0-alpha.2`.
- Workspace at the T-322 commit: **333 tests green, `cargo fmt --check` clean,
  `cargo clippy --workspace --all-targets -- -D warnings` clean.**

**Session lessons (2026-11-29, the hard way).** `timeout` takes SECONDS — never give a
check more than it needs, and never pipe a long run through `rg | head` (nothing shows
until the end). Every test drain loop is bounded now (a regression fails, it does not
hang). A mutation that hangs a test IS a caught mutation — record it, do not re-run it.
Gate a commit on clippy's exit status explicitly (`; rc=$?; if …`), not on a pipeline.

**Session lessons (2026-11-30).** COMMIT a finished unit before mutating it for a
mutation check — `git checkout <file>` as the "restore" wiped the uncommitted lock
implementation once (re-applied). A concurrency test that passes once proves nothing:
loop it (the `Host::open` races showed 4 in 20) — run the test BINARY in a loop, it is
seconds. Never chain a manual CLI check after a build with `&&` and then rely on shell
variables set in that chain: a failed build leaves them empty (`rm -rf $H` with an empty
`H`). Guard: `rm -rf "${H:?}"`.

## Decided this session (2026-11-28)

- **T-311 toolchain (owner):** Gradle Kotlin DSL · JDK 21 LTS · coroutines-first ·
  JUnit 5 + kotlin-test. Valid whenever the SDK (now M4) is scheduled.
- **Working rule (owner):** re-read MANIFEST / ARCHITECTURE / specs before every task
  and refine the live docs → AGENTS.md rule 10.
- **Sequence (owner):** workable DB core + full CLI first → listeners → external
  surfaces last (SDK, MCP, gRPC admin, REST/WS, SPA, pooler).

## Decisions — the queue (BACKLOG "Spec questions")

The owner gave a blanket go-ahead on the decision queue (2026-11-28). Rows 1–8, 12–15, 24
(logging half), 30 are DECIDED and recorded as DECs: SPEC-01 §19 DEC-02…DEC-06, SPEC-03
§9.10–9.11, SPEC-02 §12.10–12.11. Implemented and tested: SQ-17, SQ-23, SQ-24 (defects);
logging (ARCHITECTURE §12.1). Decided but NOT yet implemented: DEC-06 (`required`,
`default`, `write_scope`, `payload_type` → T-317/T-318).
Decided since (owner's go-ahead on items 1–4): SQ-01 (DEC-07), SQ-02 (DEC-08),
SQ-09/27 (SPEC-03 §9.12 — `ADVANCE_TIME` + timer actions), SQ-13 (SPEC-02 §12.12 —
`shared_key` spans several nodes). SQ-43 DECIDED (owner): the numbers stand, as config with defaults. Cuts are allowed on the composition axis only (SQ-46, decided). Six RESEARCH tasks before M6 — R-1..R-6 in `docs/SHARDING.md` §7.2 — each must end as an options paper + recommendation; the owner wants researched recommendations, not open questions.
Sharding: research + plan in `docs/SHARDING.md` (M6 planned, not scheduled; new
SQ-44…SQ-52; readiness seams listed in its §6 — none is a feature).
Still open: SQ-53 (new, T-315 — where persisted index bytes would live; recommendation:
nowhere in v1, ED-32), SQ-33's Arrow half (field types, `window` — the kernel shapes are
pinned), SQ-43 numbers, SQ-12 (memory model), SQ-26, SQ-25, SQ-22, SQ-21 (AUTHZ
record), SQ-31, SQ-07, SQ-32–33, SQ-04/05/10, and the M4/M5 rows.
The next session reads the queue top-down and keeps deciding; every DEC goes into its SQ
entry + the owning spec + `docs/MODEL.md`.

## Next (in order = TASKS.md M3 ID order, two exceptions)

1. **T-323 access-control research** — paper written 2026-11-30
   (`docs/ACCESS-CONTROL.md`, in review): subtree-covering grants over
   Database / Graph / Node, roles union, ceiling ∩ grants, `AUTHZ` record (D6),
   nine decisions D1–D9 for the owner. T-318's authorization half waits on them;
   its other halves, T-325, T-324 and T-321 do not. Then **T-318**
   (`children_state` aggregation; cross-graph dependency edges), **T-318's
  authorization half** (done 2026-12-01 on the owner's approval of D1–D9), **T-324**
   (DEC-11: effects on engine-fired transitions — proposed row, placement to confirm).
   **T-325 GUARD edge params — `review`** (2026-11-30, ran before T-318: DEC-13 was
   decided and nothing in it waits on T-318): `GuardParams` on `Command::Link`, record
   layout 3 (flags byte; old records decode), the engine's `GuardState` +
   `evaluate_guard` per edge (ED-40 fixed), a `GuardLag` wheel marker keyed on the
   source, `BLOCKERS` with the rule and the edge lag, the CLI grammar. Interim ED-15
   rule: after a checkpoint-reopen a restored edge's lag counts from the open. Tests:
   `lattice-tx` guard_params 9, records_golden 8, guard_arming 6; `lattice-engine`
   timer_sgt9 7; CLI acceptance 14. 15 mutations killed.
- **T-324 effects on engine-fired transitions — `review`** (2026-11-30, ran before
   T-318): `fire_engine` = the invocation's check minus the actor gate + the same
  apply; timer spawns journaled, guard spawns derived (same ids at replay);
  `select_branch` needs an invoker (compiler rule); ED-17 at the link for a guard's τ
  and as a refused time unit for a deadline. Tests: kernel_semantics 34. Ten mutations
  killed. Order note: T-324 and T-325 ran before T-318 — both were decided and neither
  waits on it.
- **T-318 kernel semantics II — in progress** (2026-11-30): the half that waits on
  nothing landed — `children_state` re-read on a child's motion / creation / deletion
  (ED-42), the enabled-action index kept between units and warmed at open, composition
  never crossing a graph (SGT-15.2), SGT-13.4 / 15.1 / 15.3 tested. Tests:
  `lattice-tx` kernel_aggregation 6; six mutations killed. The authorization half
  (R11 + grants, SGT-14.x, WPT-7.5) waits on `docs/ACCESS-CONTROL.md` §9 (D1–D9).
- **T-321 cursor kernels — `review`** (2026-11-30): `Read::CursorOpen { kernel }` —
  `latest_per_node`, `top_k` (by key), `aggregate` (one node at a time; refusals at
  open; an overflowing sum refused, the cursor kept); CLI `--kernel`. Found and fixed
  ED-43: a quadratic merge in the column reader (100 000 cells: 52 s → 2.6 s). Tests:
  `lattice-tx` cursor_kernels 7; CLI acceptance 15. Twelve mutations killed.
- **T-319's release check — landed early** (2026-11-30): `latticedb::release` +
  `latticedb release [--cut [--push]] [--verify-tag v…] [--stage …] [--gates-confirmed]`,
  CI job `release-tag` on every `v…` tag; VERSIONING §9 in force. Tests:
  `latticedb` release_check 11; nine mutations killed. The listeners themselves wait
  on SQ-04 / SQ-05 / SQ-30 / SQ-32 (owner decisions).
- **T-502 full oracle — `review`** (2026-11-30, ran early; depends only on T-208):
  `lattice-tx` kernel_oracle, 1000 seeded logs through the assembled kernel, twice
  each — transcripts, digests (live + reopened) and every file on disk identical;
  self-checked coverage; two mutations killed. ~27 s.
- **T-506 corruption and self-healing — `review`** (2026-11-30; SPEC-03 §8): part
  self-heal at open (full rebuild from the journal), active-segment corruption
  refuses (was silently truncated), `open_rebuild_from_snapshot` + CLI verb with
  quarantine and a lost-LSN report, MANIFEST fallback (`MANIFEST.prev` kept at
  swap). Refused, not guessed: a damaged prefix (SQ-63). Tests: corruption_sft8 6,
  database_cli 5; eight mutations killed.
- **T-318 authorization half — `review`** (2026-12-01): `lattice_tx::authz`, the
  ancestor walk, trusted vs grant-checked subjects, writes checked before planning,
  reads refused by name or filtered, `AUTHZ` kind 15 (an allow closes the unit;
  a deny is a unit of one; trusted none). Tests: kernel_authz 12, records_golden 9;
  fifteen mutations killed.
- **T-507 the machine-facts sidecar — `review`** (2026-12-01): `machine.v<N>`
  at every checkpoint; open restores journal time, GUARD arming moments and
  the wheel, reads the journal from the rotation on; a damaged prefix is unread
  with a sidecar. Tests: machine_sidecar 5, corruption_sft8 6, guard_params 9;
  seven mutations killed. 499 workspace tests green.
- **Stopped here (2026-12-01)**: everything decided is done — T-317, T-318, T-321,
  T-323, T-324, T-325, T-502, T-506 (all in review), T-319's release check.
  DECIDED 2026-12-01: SQ-04 → SPEC-02 §12.19 (the control-plane contract),
  SQ-05 → §12.20 (PROXY v2 upstream byte order — parser FIXED, `lattice-wire`
  71 tests), SQ-30 → §12.21 (credit-bounded subscriber queues), SQ-63 → SPEC-03
  §9.12b (a `machine.v<N>` sidecar — T-507, opened). Still the owner's: SQ-32.
  Next: T-319 (its contract is decided). 493 workspace tests green. Also
  pending (T-318 follow-up): the override NAME validated at schema commit (today:
  refused when a part is written — ED-09).
- **T-319 listener, first slice (2026-12-01)**: `crates/latticedb/src/serve.rs`
  (`latticedb::serve`), tests `latticedb` serve 20 over real sockets, 21
  mutations killed; the kernel thread owns the database, one thread per
  connection; `SO_PEERCRED` (libc) for `uds_peer`. Engine fix: the SCRAM policy
  match takes the connection's TLS state (`authenticate_scram`/`complete_scram`
  gained a `tls` argument). New owner questions: SQ-64 (unpinned control TLVs,
  RESUME's place, `NO_OPEN_TXN`), SQ-65 (threads vs async session tasks);
  ED-44–ED-47 recorded. Next: the Host `serve` command + clock loop, then
  T-402. 520 workspace tests green.
- **T-319, second slice (2026-12-01) — the owner's decisions applied:** SQ-32 (c),
  SQ-64 (a + reservations, RESUME (b)), SQ-65 (a) → SPEC-02 §12.22, §12.23, §12.24
  (amending §12.8); ARCH §3/§8, MANIFEST §10, MODEL §8a/§11 updated. Code: the
  registries live in `lattice-wire` (`control`, `value`, `watch_tags`,
  `commands::tags`) and are pinned by `registry_golden`; `read_codes`/`watch_codes`
  retired; `NO_OPEN_TXN`; RESUME in `serve.rs` (resumable table in the kernel thread,
  `Delivery` tracks what a connection sent, Renew is a round trip); §12.21 corrected
  to stall + `Kernel::watch_cache_floor`. Tests: serve 28, registry_golden 5; 41
  mutations killed, a kernel test of the cache floor; 534 workspace tests green.
  Next: the Host `serve` command, the
  clock loop, the event wakeup (§12.24); then T-402. The session-target numbers for
  the profiles are the owner's to set (the SQ-65 trigger).
   Then **T-323 access-control research** (owner request 2026-11-30; BACKLOG SQ-57 has
   the questions and a first-pass recommendation; paper in `docs/ACCESS-CONTROL.md`;
   the owner's decisions become DECs for SPEC-01 §14) BEFORE T-318's authorization half.
2. **T-321 cursor kernels** (SPEC-02 §12.14) → **T-319 listeners** (wire re-pointed
   onto the kernel: `Selection`, `AlignedBatch`, `window` / `budget` per §12.13;
   `database` in HELLO resolves through the T-322 registry) → **T-320 WPT pass**.
3. Later: T-406 Arrow payloads per §12.13; T-501 the per-op IndexDef rebuild with
   evidence and the background assembler (gives `merge_*` / `part_target_bytes` their
   readers — ED-36); BL-03 (a persisted index image) only if its trigger fires.

Confirmed by the owner 2026-11-30 (no longer open): the §9.14 readings, `schema plan`'s
failure status on rejections (SQ-56), the explicit config, the `host` default author,
`verify` as replay identity on two copies.

## T-313 notes (for whoever reviews or continues)

**Law of the assembly:** one mutation primitive. `EngineState::plan(command) → records`
validates read-only; `EngineState::apply(record, lsn)` serves BOTH live execution and
journal replay. Write path in `Kernel::commit_unit`: plan → journal (`BEGIN` + records +
`COMMIT` in one `JournalWriter::write_txn`) → apply each record with its own LSN →
quiesce → publish events → sync. Any failure after the journal write poisons the kernel.

**Explicit txn (SPEC-02 §5):** `begin_txn(session)` clones the engine state into a
scratch; the session's commands are planned+applied on the scratch and buffered; a
failing command aborts the txn (WPT-5.2); `commit_txn` journals + applies the buffered
records on live, refused `ORDER_CONFLICT` if live moved meanwhile. One per database (ED-25).

**Record payloads:** `lattice_tx::records` (golden-tested in `records_golden.rs`);
types/attrs/transitions/graphs by KEY; engine-authored spawn vertices follow the ACTION
as `ADD_VERTEX{author=engine}`.

**Where things live:** `crates/lattice-tx/src/{error,records,command,state,kernel,handle,lock}.rs`.
The legacy in-memory fact path (`gate.rs`, `sequencer.rs`, `writer.rs`) is deleted.
Tests: `crates/lattice-tx/tests/{kernel_write_path,kernel_recovery,records_golden,
parallel_confluence}.rs` + `tests/common/mod.rs` (fixture catalog, `digest(state)`).
Seam tests: engine `kernel_seams.rs`, validate `type_conformance.rs`, schema `lineage.rs`,
storage `storage_seams.rs` + `part_default_chains.rs`, core `value_codec.rs` unit tests.

**Defects fixed in earlier crates (details in BACKLOG):** ED-14 lineage of ids/codes,
ED-21 core value codec, ED-22 part LSN column, ED-23 empty op-log replay, ED-24 lock
table poison handling.

**Known gaps, decided not absorbed:** timer path (SQ-09); guard params rebuilt from the
journal at open because the snapshot format cannot hold them (ED-15); journal horizon
never advances (ED-16); wire command layer still placeholder-grade until T-319 (ED-18).

## Environment facts

- Repo `/home/sergey/dev/latticedb`, remote `origin` = SSH
  `git@github.com:latticedb-io/latticedb.git`. The owner's standing instruction
  (2026-11-30): commit each finished unit AND push — tags at milestones (rule 9).
- `~/dev/sdk-kotlin` does not exist; `gh` is logged out (the owner creates remotes).
- JDK 21 + 25 installed; Gradle 9.9.2 cached in `~/.gradle/wrapper/dists`; no
  `gradle`/`mvn`/`kotlinc` on PATH.
- Roles: owner + lead agent = architect pair; lead agent = engineer + QA; Supervisor =
  separate sessions, review-only (deferred to the V1 gate so far).

## DoD reminder (per AGENTS.md)

spec refs cited → acceptance tests green → Supervisor sign-off → TASKS.md updated →
no unplanned features. Every test is functional (data/state assertions), never "exit 0".

- **The owner's working mode (2026-12-01):** finish everything in M3/M4 except the
  Kotlin SDK, without breaks in the middle; then the admin plane too (its plan is the
  architect pair's — delegated); the Kotlin track and the Supervisor sign-off after all
  of it. Options inside a task that are not major architectural changes are decided and
  recorded by the lead agent (AGENTS rule 14). M5's questions wait for M5 (T-508).
  Decisions recorded: SPEC-02 §12.25 (TLS), §12.26 (session targets), §12.27
  (`SCHEMA_READ`), §12.28 (backup, audit export, the pooler's v1); BACKLOG BL-04
  (pooler token, v1.x), BL-05 (Kotlin DSL, v1.x); T-408, T-508 opened.

- **T-319 done to its TLS-free scope (2026-12-01) — review.** `latticedb::host_serve`
  (`latticedb serve --host <dir> --profile <name>`): registry → one kernel per
  database, auth files, a clock loop per database, signals; the kernel thread fans
  events out after a clock tick that fired deadlines (the test found it missing).
  Tests: host_serve 5 (incl. the binary under SIGTERM), serve 33 (WPT-5.6), 53
  mutations in all. Tag `t319-listeners`. CI lessons of the day, binding: the whole
  workspace suite before every push (ED-49's fix broke SFT-8.3 when only the
  touched test files were run); commit messages through a file (backticks in `-m`
  ran a shell command and ate a word). Next: T-320 (the WPT pass over live
  sockets), then the M3 tag, then T-402.

- **T-320 done (2026-12-01) — review.** `crates/latticedb/tests/wpt_sockets.rs` (11) over the
  shared harness (`tests/support/harness.rs`, `include!`d — no visibility edits).
  Listener changes on the way: a failed command's txn stays ended until
  COMMIT/ROLLBACK (SPEC-02 §12.30); `HotOptions` + `ServeHandle::reload` (the
  hot class: keepalive, credit for new sessions); the fan-out reads a unit
  whole (page grows on a boundary — a real loss found by WPT-6.2). 59 mutations
  killed in all; 567 workspace tests green, three runs under 3x contention.
  ED-51 (WATCH_PAUSED notice → T-406), ED-52 (no reload trigger → T-401).
  Next: the M3 exit check and tag, then T-402.

- **M3 closed (2026-12-01)** — tag `m3-kernel-cli-wire`: every M3 task done or in review;
  the WPT IDs gated on TLS/Arrow close in M4's T-402/T-406 (ARCH §13's own mapping).

- **T-402 done (2026-12-02) — review.** TLS at origin: rustls/`ring` on the blocking
  sockets; STARTTLS after PARAMS by capability `STARTTLS(7)`; client certs optional;
  `client_cert` by CN then SAN URI; channel binding enforced; `tls_state` a minimum;
  PROXY v2 live + the footgun guard. Host keys `auth.tls_*`, `network.proxy_protocol`.
  Three real TLS-stream faults found by the live tests (ED-56) and fixed.
  85 mutations killed; 589 workspace tests x3 under contention. DEC-31 (delegated);
  SQ-68 to the owner (STARTTLS's place: confirm or veto). MANIFEST §6 sketch + SPEC-02 §3
  drawing now carry the pointer. Next: T-406 (live reads; Arrow payloads).

- **T-406 done (2026-12-02) — review.** The read plane over live sockets: Arrow payloads
  (`lattice_wire::arrow`), the read codec (`lattice_wire::reads`), the inline value codec
  whole (eleven type bytes), ROW_APPEND/CELLS_APPEND, the pull-shaped fetch (credit-bounded
  pages), CANCEL's target + the control connection, NOTICE 0x0E, SCHEMA_READ (+ kernel:
  CellType, GraphView.graphs/attributes, Read::SchemaRead, readable_graphs,
  authorize_watch, forget/gc cursors). DEC-32 pins it all; SQ-69 to the owner (7 readings).
  Found/fixed: ED-58..ED-62; proposed T-409 (ED-57+ED-63) and T-410 (ED-46 re-scoped).
  119 mutations killed; 623 workspace tests x3 under contention.
  Harness lessons: `Session.request` renews credit on consumption (`auto_renew = false` to
  pin it), answers PINGs, keeps NOTICE frames in `session.notices`; `Session::{read, fetch,
  open_column}` + `raw_frames` (events, notices); edits to test files by line anchors
  (rustfmt rewraps multi-line anchors every time).
  Next: T-409/T-410 are proposals for the owner; by the owner's sequence the next Rust-track
  task is T-405 (pooler as a churn absorber), then T-401, T-407.

- T-409 (2026-12-02, review): the schema plane over the wire — `lattice_wire::schema`
  (31 kinds, 69 fields, `PlanRow`), `commands::{link_tags, decode_guard}`, kernel
  `schema_plan` folding + `schema_plan_as`, listener `Request::SchemaPlan`, `PlanAnswer`.
  DEC-33, DEC-34 (the owner's emission-time law, for T-410), SQ-70, ED-57/63/64 closed.
  Tests: schema_ops 5, registry_golden 7, schema_plane 3, read_plane_kernel 6; 633 x3;
  132 mutations (ED-65: three were false kills — compile failures; the script now says BROKEN,
  and a line with `tests run: 0` is never a kill; always grep the full log for it). Harness: `lattice_schema::entities::*` is imported once, in the harness —
  a test that glob-imports it too makes the harness's look unused to clippy.
  Next: T-410 (design approved), then T-405, T-401, T-407.
- ED-66 (2026-12-02): the owner ran `serve` during a 3x stress run and hit a keepalive-budget
  flake in a test. Stress runs saturate CPU and disk on the owner's own machine: a session left
  silent for its budget is closed by design, so a test that measures a tick must not leave
  setup latency between a session's last frame and the frame it begins. Tell the owner when a
  stress run is in flight; keep budgets wide where the tick, not the budget, is under test.

- T-410 (2026-12-02, review): the event references — `lattice_tx::References` on `Event`,
  `Cause`/`StructKind`, `EngineState::{mark_state(node, refs), node_refs, disabled_by}`;
  engine `Derivation::GuardFired{from,to,subject}`, `Mirrored{from}`,
  `EngineFact::CancelSibling{from,to}`, `propagation::Cancelled`; wire
  `watches::{event_tags, EventReferences, put_references, references_of}` (0x0180–0x018C);
  listener `drain_events` writes them. Tests: lattice-tx event_references 8, latticedb
  event_references 5 (MCT-6.1/6.2 wire halves), registry_golden 8; 647; 154 mutations (M171
  pins the watch feed's grant filter, which had none). DEC-35, SPEC-04 §9 (8),
  SQ-71 (confirm/veto), ED-46 closed, ED-67. Harness: `ops_frame`/`OPS` now live in the
  harness. A kernel test that needs `one(&since(..))` must bind the Vec first (E0716).
  Next: T-405 (pooler), T-401, T-407; M4 close.
- ED-68/ED-69 (2026-12-02, after T-410): the owner's CI run failed WPT-5.6. The listener had
  no arm for a client's PONG (ERROR "unexpected frame" -> stale reply desync) and never set
  TCP_NODELAY (40.9 ms per back-to-back pair; a fresh connection hides it - quickack).
  Fixed: Pong arm, set_nodelay at accept, harness Conn::tcp sets it too. DEC-36.
  Tests cannot see Nagle on a fresh connection: warm up 40 round trips first.
- Mutation runs live in a COPY from now on: `/tmp/opencode/mutsync.sh` (rsync of the tree to
  /tmp/opencode/mutcopy), then `cd /tmp/opencode/mutcopy && CARGO_TARGET_DIR=/tmp/opencode/mut-target
  python3 /tmp/opencode/mutate2.py`. Why: a run killed with its process group (the tool call's
  foreground script failed) left M1 applied in the tree, hidden inside a file already modified
  on purpose; only the hardened script's SKIP and a `git diff` read caught it. Never run it in
  the tree; never share a call between starting it and a command that can fail; before any
  commit, read `git diff` of every file the script touches.
- The name filter is a prefix: `M1` runs M1 and every M1xx.
- SQ-71 closed (2026-12-02): `RecordData::Action { armed: Option<Key> }` - a tagged tail
  `[1][key]` after `to` (SPEC-03 §9.15); legal only for the timer (RecordError::NotTheTimer);
  `References.armed`, wire `event_tags::ARMED = 0x018D`. Every constructor of Action names it.
- T-405 step 1 (2026-12-02): `lattice_wire::tls` (TlsMaterial, ClientMaterial, TlsStream both
  ways; handshake budget by a timed read). SQ-72 asked: the pooler cannot AUTH the fresh upstream
  connection - options (a) trusted-proxy RESUME without AUTH (recommended), (b) BL-04 now,
  (c) the client resumes itself. (a) WITHDRAWN on the owner's critique (a carve-out in §12.23,
  the proxy made an authority, vouching for a subject it does not own); now recommended: (b)
  BL-04 in v1 as a Host-issued, proxy-bound resumption credential; (c) stays as its fallback.
  SQ-74: ARCH §13's M4 exit criteria name identity translation, BL-04 says v1.x.
  Until decided: build the decision-independent half (verbatim
  proxy, one upstream per client, refusals: uds_peer / scram_plus / STARTTLS; the client's own
  RESUME through the pooler).

- T-405 DONE (2026-12-02, review): the pooler - `crates/lattice-pooler` (config, link, proxy,
  main; `docs/POOLER.md`). DEC-38 (host side: `pooler_token`, credential `0x0026`), DEC-39
  (pooler side: four edits, STARTTLS on the upstream leg, two addresses, the silent-client
  rule, the sent-is-written limit). SQ-72/74 closed, BL-04 done, SQ-75 open (a rule with
  several methods - ergonomics). Tests: tls.rs 4 (host), lattice-wire pooler 7 + tls 6,
  lattice-pooler 8 + binary 3; 678 x3; 191 mutations. Retired as equivalent: M207.
  Loop law (learned four times): only the side with bytes is pulled; a whole frame in hand
  is taken before the socket is read; a begun frame is not pending; the client's offered
  token is its own until READY. Tests: read what arrives before `closes_within`; a loaded
  handshake needs a keepalive budget wider than 40 ms x 3.
  Next by the owner's sequence: T-401 (admin gRPC, delegated plan), T-407 (audit export
  seed), then M4 close; then the Kotlin track.
- Owner's instruction (2026-12-02): long runs must show progress and remaining time.
  Done: `mutate2.py` prints `[i/N] verdict - XmYs elapsed, ~Zm remaining` per mutant,
  unbuffered, and writes `/tmp/opencode/mutate.status`; `/tmp/opencode/wait_on.sh` polls
  it in short slices (exit 3 = still running, 0 = finished) for `mutate` and `stress`.
  Rule 15 in AGENTS.md. Always start runs detached; always wait in slices.

- T-401 started (2026-12-02): rule-10 re-read done. Facts: `crates/lattice-admin` is a 3-line
  skeleton; no op counters exist in the kernel (a metrics registry is part of the task);
  `protoc` absent on this machine, network reachable (tonic/prost fetchable; tokio 1.54.1 and
  hyper 1.12.0 already in the cargo cache). Plan: DEC-41 with the implementation; SQ-76
  (vendored protoc) decided. Order inside T-401: metrics registry in the kernel (with WPT-11.1's
  truth test) -> the proto and the tonic server over mTLS -> SchemaAdmin (dry run by
  `schema_plan_as`, policy reload, subjects) and Storage (checkpoint trigger/status) -> WPT-11.2.
- 2026-12-02: SQ-68, SQ-69, SQ-75 presented to the owner (description, options,
  recommendation each) and all confirmed the same day: SQ-68 with the sketch corrected
  (SPEC-02 §3, §12.31 (c)); SQ-69 as written; SQ-75 -> T-405b (DEC-40). To-do: T-401 (in
  progress) -> T-407 -> M4 close; then the Kotlin track.
- T-405b done (2026-12-02, review): `PolicyRule.methods: Vec<AuthMethod>`, `covers()`,
  `resolve_scopes(…, attempted)`; the pooler's default resume address applied in
  `connect_upstream` (it lived only in the TOML loader - found by the one-address test).
  Tests: auth_wpt4 +3, pooler +1; 682 x3; 199 mutations (M16/M17/M188-M192 re-pointed). Lesson:
  a brace repair cut three unit tests off the credential's module; caught only by a mutant that
  ran no test - then a HEAD-vs-tree count of every `#[test]` proved nothing else was lost.
  Lesson: a bulk regex removal of debug
  lines over-matched and ate code in two uncommitted files; restored from HEAD and
  re-applied. Remove debug lines by exact text, never by a regex that can span lines.

