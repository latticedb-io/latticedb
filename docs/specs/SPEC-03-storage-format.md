# SPEC-03 — Storage Format Specification

> LatticeDB v1 · Emergenta · 2026-11-26 · Status: **FROZEN v1.0 — contract**
> All micro-decisions owner-confirmed (§9). Post-freeze changes go through the
> decision-entry flow (architect pair), never silently.
> Constitution: MANIFEST v0.3 + ARCHITECTURE.md. Sibling: SPEC-01 Schema Graph (frozen),
> SPEC-02 Wire Protocol (frozen).
> Normative keywords MUST / MUST NOT / SHOULD / MAY per RFC 2119.
> Byte order: little-endian everywhere. All multi-byte integers are fixed-width.

---

## 1. Scope and determinism requirements

Per-Database storage domain (containment: Host → Database; each Database owns a complete,
independently back-upable file set):

```
<db_dir>/
├── MANIFEST                  atomic pointer: snapshot + parts + journal offset
├── snapshot.v<N>             immutable structural arrays + catalog (mmap-able)
├── journal/
│   ├── 000000000001.log      append-only segments (length + CRC + records)
│   └── 000000000002.log
└── parts/
    ├── 000000000042.lpart    immutable columnar parts (numeric generation naming)
    └── ...
```

**Determinism requirements (the contract this format serves):**
- D1: `encode(decode(x)) == x` for every codec (deterministic encodings).
- D2: replay(journal) on any machine, any process restart ⇒ **bit-identical** state
  (snapshot bytes + catalog bytes + part logical contents).
- D3: merge(parts) is a deterministic function of its input part set (same inputs ⇒ same
  output bytes, given identical codec parameters).
- D4: no wall-clock, hostname, PID, or random values may enter any stored byte (timestamps
  enter only as journal fact fields written by the engine's clock discipline).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-1.1 | replay identity | randomized txn log → replay on 3 fresh machines | SHA-256 of snapshot + logical part contents identical across all | fuzz |
| SFT-1.2 | codec determinism | encode 10k random cells per type | identical input ⇒ identical encoded bytes; decode ⇒ original | unit |
| SFT-1.3 | merge determinism | same 5-part input set merged twice | identical output bytes (D3) | unit |

## 2. MANIFEST — the only mutable file

Content (TOML-serialized, ≤ 4 KiB): `{generation: u64, snapshot_id: u64, parts: [part_id],
journal_segment: u32, journal_offset: u64, schema_epoch: u64, created_lsn: u64}`.

- Swap protocol: write `MANIFEST.tmp.<gen>` → fsync file → fsync directory → atomic
  rename over `MANIFEST` → fsync directory. Readers open MANIFEST before every open/reopen
  and treat it as immutable thereafter (epoch marker).
- Kill-crash at any point leaves either old or new MANIFEST fully valid (never torn);
  stale `MANIFEST.tmp.*` files are garbage-collected at open.
- Part files listed in MANIFEST are alive; parts absent from MANIFEST and older than the
  reader-grace window are deletable.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-2.1 | swap atomicity | kill -9 between write/fsync/rename (1000 loops) | MANIFEST always parses; DB opens at generation N or N+1, zero torn state | integration |
| SFT-2.2 | tmp GC | crash mid-swap → reopen | stale tmp files removed; live set untouched | unit |

## 3. Snapshot format

```
snapshot.v<N> := header | structural_arrays | catalog_blob | part_index | footer
header        := magic "LTSNAP01" | format_version u32 | database_id u32
                 V u64 (nodes) | E u64 (edges) | schema_epoch u64 | created_lsn u64
structural_arrays := SoA blocks per ARCHITECTURE §4/§5:
                 parent[u32·V] | graph_id[u16·V] | node_type[u16·V]
                 state[u8·V] | epoch[u64·V] | attr_count[u16·V]
                 child CSR (offsets u64·(V+1), targets u32)          — composition
                 dep_out CSR (offsets u64·(V+1), edge ids u32)       — I depend on
                 dep_in CSR (offsets u64·(V+1), edge ids u32)        — imposed on me
                 edge table: (src u32, dst u32, kind u8, aux u32)[E]
catalog_blob  := schema-graph serialization (SPEC-01 §16 op-log equivalent, deterministic
                 order), length-prefixed, followed by compiled-mask blob (rebuildable;
                 kept for open speed, ignored if CRC fails → recompile)
part_index    := [part_id u64, graph u16, attr u16, row_count u64, min_node u32, max_node u32]
footer        := CRC32C per 64 KiB block table | total CRC32C | magic tail
```

- Snapshots are **immutable**; a new one appears only at checkpoint (compaction) as
  `snapshot.v<N+1>`; MANIFEST swap flips the pointer; the old file is unlinked after the
  reader-grace window (mmap keeps live readers safe — LMDB discipline).
- Attribute **cell data is not in the snapshot** — it lives exclusively in parts (§4).
  Scalar attributes are columns with fixed `k = 0` (§4.1), so snapshot = structure +
  catalog, parts = all attribute values, journal = all history. Three clean layers.
- Catalog blob validity: if CRC fails, the engine MUST recompile it from journal replay
  (never trust partially); structural array CRC failure ⇒ snapshot unusable ⇒ full rebuild
  from earliest valid backup + journal (§8).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-3.1 | three-layer truth | write workload → checkpoint → reopen | structure from snapshot, values from parts, history from journal; no duplication across layers | integration |
| SFT-3.2 | catalog self-heal | corrupt catalog_blob bytes only | open succeeds; catalog recompiled from journal; compiled masks byte-identical to healthy run | integration |
| SFT-3.3 | structure fatal | corrupt structural array block | open refuses with `SNAPSHOT_CORRUPT` + rebuild instructions; never half-opens | unit |

## 4. Parts — columnar attribute storage

**Part = the unit of attribute truth.** Immutable file per `(graph, attr_id, generation)`:

```
.lpart := header | run_directory | data_blocks | footer
header := magic "LPART01" | version u32 | graph u16 | attr_id u16 | gen u64
          | key_type_ref | codec_chain | cell_count u64 | row_group u32
run_directory := CSR per node-run: (node_id u32, first_k u64, cell_count u32,
                 data_offset u64, presence_offset u64)[runs]
data_blocks   := encoded cells, 64 KiB blocks, CRC32C per block
presence      := per-record-field presence bitmasks (SPEC-01 §5), packed
footer        := zone_maps per run-group (min/max/null_count) | block CRC table
                | part CRC32C | magic tail
```

- **Ordering:** cells strictly sorted by `(node_id, k)`. Dense keys: `k = first_k + i`
  within a run — offsets are arithmetic; sparse keys: explicit `k` array per run.
- **Absence:** per-cell validity bitmap (absent = bit 0) at run level for all types;
  record cells additionally carry the field-presence bitmask (SPEC-01 §5.9).
- **Zone maps** per run-group: min/max (comparable types), null_count — cursor filters
  push down through them (SPEC-02 §8).
- **Scalar = column with fixed k=0** (unification law): scalar overwrite = new cell in a
  newer part; **merge keeps the cell with the greatest journal LSN** per (node, k).
  Tombstones (deletions) are LSN-stamped and suppress older cells until purge.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-4.1 | ordering invariant | fuzz-random appends across 1000 nodes | part cells strictly (node_id, k)-sorted; binary-search lookup exact for every cell | fuzz |
| SFT-4.2 | scalar overwrite resolution | 3 overwrites of one scalar across 3 parts | read = newest LSN value; merge of all 3 ⇒ same single cell | integration |
| SFT-4.3 | zone pushdown | filter query over 1M-cell part | blocks outside zone maps never decoded (assert via block-decode counter); results exact | integration |
| SFT-4.4 | presence survival | record with absent field → merge → read | absence preserved exactly; no phantom defaults materialized | unit |

## 5. Codec registry

| id | Codec | Applies to | Notes |
|---|---|---|---|
| 0x00 | identity | all | fallback, deterministic |
| 0x01 | RLE | low-cardinality | run (count, value) |
| 0x02 | dictionary | enum, string, tag | dict + indices |
| 0x03 | delta | i64, timestamp, u64 ordinals | zig-zag deltas |
| 0x04 | delta-of-delta | temporal keys, timestamps | Influx/Timescale pattern |
| 0x05 | Gorilla | f64 series | float control-bit stream |
| 0x06 | bitpack | bool, small ints | LSB-first packing |
| 0x07 | zstd (block) | any, block level | last stage only |

Codec chain per part: `[value_codec, (frame_codec zstd)?]`, auto-selected by scalar type,
overridable per AttributeDef (SPEC-01 §3/§5). **Default chain:** temporal → delta-of-delta
+ zstd; f64 series → Gorilla + zstd; enums → dictionary + zstd; bool → bitpack; default →
identity unless part bytes > threshold, then zstd. Chains are recorded in the part header;
decoders MUST honor the header, never assume defaults.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-5.1 | chain round trip | every codec × every compatible type, random + edge inputs | decode(encode(x)) == x byte-exact (D1) | fuzz |
| SFT-5.2 | override honored | AttributeDef pins codec identity | part header shows identity; decode uses it even when zstd would be smaller | unit |
| SFT-5.3 | ratio sanity | 1M monotone timestamps | delta-of-delta+zstd ≤ 2 bytes/cell average (sanity bound, informational) | integration |

## 6. Journal segments

```
segment := [record]*
record  := [u32 len][u32 crc32c][body]
body    := [u8 type][u64 lsn][txn_id u64][payload]
types   := BEGIN_TXN | ADD_VERTEX | DEL_VERTEX | ADD_EDGE | DEL_EDGE | SET_ATTR
         | APPEND_CELLS {node, attr, [(k?, val)]} | ROW_APPEND_BATCH {set, rows}
         | ACTION {node, transition, actor, subject, payload?, from, to, armed?}
         | SCHEMA_TXN {ops} | GRANT | REVOKE | COMMIT
```

- **LSN:** u64, assigned by the sequencer at journal append, gap-free per Database;
  `COMMIT` carries the txn's `[first_lsn, last_lsn]`. A txn is valid iff its COMMIT is
  present and CRC-valid (no torn txns applied).
- **Rotation:** new segment at `journal.max_segment_bytes` (config, default 256 MiB) or
  on checkpoint; segments never rewritten; truncation of the *active* segment only at
  open (partial trailing record after crash = dropped with warning; committed prefix
  stands).
- **Archival:** segments below the checkpoint horizon MAY be archived (audit export,
  phase v1.x); never silently deleted when `audit_retain = true` (config).
- Recovery scan: open last segment, walk records CRC-validating backwards to the last
  valid COMMIT; everything after is discarded (partial-record tail).

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-6.1 | torn txn | kill -9 mid-append, 500 loops | open applies only CRC-valid committed txns; partial tail discarded; subsequent writes continue gap-free LSNs | integration |
| SFT-6.2 | rotation | force segment rotation every 100 txns | reopen stitches segments seamlessly; LSN continuity verified | integration |
| SFT-6.3 | archive retention | checkpoint with audit_retain=true | archived segments present and importable; with false → removed at horizon | integration |
| SFT-6.4 | append-after-crash | reopen after torn tail → write | new LSNs continue without gaps or reuse | integration |

## 7. Compaction and merges

- **Triggers (config):** parts-per-(graph,attr) > `merge.max_parts`, or staging bytes >
  `merge.staging_bytes`, or manual (admin plane).
- **Merge = deterministic k-way sort-merge** over inputs sorted by (node_id, k);
  resolution: greatest LSN wins per cell; tombstones purge older cells; orphaned record
  fields (post-drain) and dropped enum dict entries removed (SPEC-01 §5/§16); absent-cell
  runs collapse.
- Output: one part per (graph, attr) per merge, written to `parts/` → fsync → MANIFEST
  swap (add new, drop inputs) → input unlink after reader-grace. Merge failures leave
  inputs alive (crash-safe by construction — nothing is deleted before the swap).
- Checkpoint: merge-all + snapshot.v<N+1> build + MANIFEST swap + journal horizon advance.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-7.1 | merge equivalence | 100 random parts → merge | logical read-set identical pre/post merge for every (node,k); D3 determinism | fuzz |
| SFT-7.2 | crash mid-merge | kill -9 during merge, 200 loops | inputs intact or swap complete — never half; open always consistent | integration |
| SFT-7.3 | purge correctness | deleted-node cells / drained enum values | gone after merge; journal history still replays them (audit intact) | integration |
| SFT-7.4 | concurrent readers | merge under active cursor | reader results unchanged (epoch snapshot); cursor completes on old parts | integration |

## 8. Corruption and self-healing

| Corruption | Detection | Action |
|---|---|---|
| part block CRC fail | open/fetch | rebuild part from journal (§3 layers); transparent; log `PART_REBUILT` |
| journal block CRC fail in committed txn | open | **refuse start** (`JOURNAL_CORRUPT`) — journal is the authority; operator override `--rebuild-from-snapshot` rebuilds parts/catalog from last good snapshot, losing only post-snapshot txns (explicit, logged) |
| snapshot structural CRC fail | open | refuse + guided full rebuild from archived journal (§3) |
| MANIFEST unparseable | open | fall back to `MANIFEST.tmp` scan or previous generation file if present; else refuse |

**Principle:** the journal is sacred — hardware may corrupt derived structures, and we
heal them; corruption inside the journal itself is never auto-healed silently.

### Tests

| ID | Purpose | Principal target | Expected outcome | Level |
|---|---|---|---|---|
| SFT-8.1 | part self-heal | flip bytes in a part block | open logs PART_REBUILT; all reads correct; rebuilt bytes differ only in block CRC region | integration |
| SFT-8.2 | journal sanctity | flip byte inside committed txn | refuse start; `--rebuild-from-snapshot` path works and reports the lossy LSN range explicitly | integration |
| SFT-8.3 | manifest fallback | truncate MANIFEST mid-swap loop | previous generation recovers; no data beyond last COMMIT lost | integration |

## 9. Micro-decisions (owner-confirmed 2026-11-26)

1. **Scalar = column with fixed k=0** — CONFIRMED. A scalar *is* a vector of one element;
   one storage path for all attributes; overwrites resolve by LSN at merge. The
   scalar/vector distinction lives in the **AttributeSet kind** (`scalar_set` |
   `table_set`, SPEC-01 §7) — homogeneous sets, no mixed sets.
2. **Parts keyed per (graph, attr_id)** — CONFIRMED. Finalized hierarchy:
   `(graph_schema → attr_set → Set<attr_id> → columns)`; attr_set is the first-class
   logical entity (SPEC-01 §7 as amended), parts remain physical per attribute column.
3. **LSN per journal record; COMMIT carries txn range** — CONFIRMED.
4. **Journal CRC failure = refuse start (never silent heal)** — APPROVED.
5. **Default zstd stage ON** for parts above size threshold — CONFIRMED.
6. **Torn-tail policy: drop partial trailing record at open, warn** — CONFIRMED.
7. **File naming** — RESOLVED by pattern research: the established convention across
   RocksDB (`000023.sst`), InfluxDB TSM (`000001.tsm`), and PostgreSQL WAL (fixed-width
   numeric segments) is **bare generation numbers, semantics in file headers**. Adopted:
   `parts/000000000042.lpart`, `journal/000000000007.log` (12-digit zero-padded decimal,
   generation = MANIFEST-listed). Graph/attr/gen ride in the part header (already
   specified §4) — never in the filename. Old proposal (`p.<graph>-<attr>-<gen>.lpart`)
   superseded: no escaping/length hazards, sort-order = age order.
8. **Journal I/O boundary: buffered writes + sync at the group-commit boundary;
   O_DIRECT out of v1** — CONFIRMED (2026-11-27, owner). Segment appends are buffered
   sequential writes; durability = sync of the active segment per group-commit window
   via `storage.sync_method` (§10): default `fdatasync` on Linux — the PostgreSQL
   default choice (file size counts as data-required metadata, so fdatasync is
   crash-safe for appends and cheaper than fsync); `fsync` / `open_datasync` /
   `open_sync` selectable. Reads stay mmap + kernel page cache (LMDB discipline, §3) —
   one cache, no double-buffering. O_DIRECT / io_uring AIO rejected for v1: it pays off
   for engines that own the entire stack and bypass the page cache (TigerBeetle model);
   we deliberately share it. Seam documented: `storage.io = direct` future value,
   revisited at M5 only with latency evidence. MANIFEST swap durability per §2
   (unchanged).

- **§9.10 — Journal record limit enforced on write** — DEC (2026-11-28, architect pair — proposed on the decision queue (BACKLOG), owner's go-ahead).** A record is at most
    64 MiB (a format constant: recovery treats a longer frame as damage, so the writer
    refuses it before any byte reaches the segment — `FRAME_TOO_LARGE` at the journal,
    `LIMIT_EXCEEDED` at the command). A host may configure a lower limit, never higher.
- **§9.11 — Identifier lineage** — DEC (2026-11-28, architect pair — proposed on the decision queue (BACKLOG), owner's go-ahead).** Node-type codes, graph ids and attribute ids are
    indexes of FIRST APPEARANCE in the committed schema-op history: append-only, never
    reused, rebuildable from the op-log — so snapshots (codes per node) and parts
    (attr ids) restore exactly (§3, §4). Supersedes nothing; pins what T-313 implements.
- **§9.12 — Logical time is journaled** — DEC (2026-11-28, architect pair — owner's go-ahead on queue items 1–4).** One more record kind,
    `ADVANCE_TIME {to_us}` (monotone; never backwards). Timer-fired transitions enter
    the same write path as `ACTION` records with actor `timer`. Replay reproduces
    `logical_us`, so lag gates, deadlines and `epoch_gte` read the same time after a
    restart (SQ-09, SQ-27). The Host advances journal time from its monotonic clock on a
    configured interval. By DEC-56 (SPEC-02 §12.58), a quiet `ADVANCE_TIME`
    unit that fires nothing and pops zero timers from the wheel does not
    advance the conflict clock (`write_seq`), live and replay alike; a tick
    that fires a deadline or elapses any timer still conflicts open explicit
    transactions.
- **§9.12a — The authorization decision is journaled — DEC (2026-12-01, architect pair — `docs/ACCESS-CONTROL.md` §5.6 and §9 D6; BACKLOG SQ-21).** One more record kind, `AUTHZ = 15` (after `ADVANCE_TIME = 14`): `{subject, decision: allow|deny, command, scopes, targets, missing?}` — the registry command, the scopes it required, the nodes and graph keys it was checked on (capped), and for a deny the scope that was missing. An ALLOW rides in the unit it authorized: one `AUTHZ` per authorized command, written with that command's records (an explicit txn buffers each command's record with its records and journals them at commit). A DENY is a unit of one `AUTHZ`: it consumes an LSN and is synced like any unit. A TRUSTED subject writes none — no decision is made for it, so every journal written before this decision is unchanged. Replay decodes `AUTHZ` and skips it: it changes no state, and the determinism oracle and the state digest ignore it (SPEC-01 §14, MANIFEST P9: "every allow/deny decision lands in the journal next to the operation"). By DEC-55 (SPEC-02 §12.57), a unit made of `AUTHZ` decision records alone does not advance the conflict clock (`write_seq`), live and replay alike.
- **§9.12b — The machine-local facts get a sidecar — DEC (2026-12-01, architect pair — BACKLOG SQ-63 with ED-15; the owner's approval of option (b), to be re-studied on the M5 evidence).** Journal time, every GUARD edge's arming moment and the timer wheel's entries live only in `Machine` memory and were rebuilt at open by scanning the whole journal from LSN 1 (ED-15) — which needs that journal complete (ED-16), so a damaged journal PREFIX left the operator's rebuild from the snapshot nothing to restore them from (SQ-63). From this decision a checkpoint also writes `machine.v<N>` beside `snapshot.v<N>`: `{logical_us, guards: [(edge, aux, armed_us)], wheel: [(node, transition, kind, armed_us, fire_at)]}` — derived state, recomputable from the journal, swapped atomically with the snapshot and the MANIFEST. At open the sidecar is used when it exists and the full-journal scan is the fallback; a damaged prefix is then tolerated (quarantined like the tail, reported) because nothing is rebuilt from it. The journal stays the authority from LSN 1; letting it start above LSN 1 (ED-16) is left for M5, on the compaction evidence. Implementation: T-507.
- **§9.13 — Checkpoint and merge policy** — DEC (2026-11-29, architect pair — researched on the T-316 re-read (BACKLOG SQ-26), owner's go-ahead).** (a) *Triggers.* A checkpoint is
    EXPLICIT (`checkpoint` — the CLI, the admin plane) or automatic on ONE condition:
    journal bytes appended since the last checkpoint exceed
    `storage.checkpoint_journal_bytes` (0 = never). The condition is evaluated after
    every committed unit and the checkpoint runs synchronously on the sequencer before
    the next unit is admitted; a unit is acked after its journal write and apply, as
    always. The measure is journal bytes, never a timer: it is the durable size of
    everything staged and the bound on open's replay time, and it is a function of the
    journal alone — identical workloads checkpoint at identical LSNs (P8; D2 and D4 are
    untouched, a checkpoint writing no new fact). (b) *Merges.* In v1 a checkpoint IS
    the merge of §7 — merge-all, one part per `(graph, attribute)` — and is O(live
    cells: every column is rewritten). The size-tiered triggers of §7
    (`merge.max_parts`, `merge.staging_bytes`) belong to the background assembler and
    are inert until it exists (M5). (c) *Kernel limits are host configuration*
    (SPEC-02 §10) in the six existing groups; `journal.*` and `merge.*` in this spec
    name parameters, not groups: `storage.journal_max_segment_bytes` (§6),
    `storage.journal_max_record_bytes` (§9.10), `storage.checkpoint_journal_bytes`,
    `storage.reader_grace_s` (§2), `engine.watch_buffer_events`,
    `engine.node_read_preview_cells`; `network.cursor_idle_ttl_s` is the cursor idle
    ttl. The journal horizon does not advance in v1 (segments are never retired —
    BACKLOG ED-16), so the trigger shortens replay, not disk use.
- **§9.14 — Default chain and zstd** — DEC (2026-11-29, architect pair — researched on the T-316 re-read (BACKLOG SQ-25, ED-09), owner's go-ahead).** §5 and §9.5 stand as written and
    are implemented at T-316. *Reading [D] of §5 with §9.5:* "+ zstd" in §5 names the
    FRAME stage of a default chain, and §9.5's threshold says when that frame is
    applied. So per part: a Timestamp or Duration attribute (scalar or vector element —
    the §5 table's "temporal keys, timestamps") → delta-of-delta; f64 → Gorilla; enum
    and string → dictionary; bool → bit-pack, with no frame stage; everything else →
    identity. The frame stage is zstd at BLOCK level — the §5 table's "zstd (block)":
    the data section's 64 KiB blocks, each a complete zstd frame, so a run is read by
    inflating at most two blocks and run-directory offsets stay in uncompressed
    coordinates. It is applied when the data section exceeds `storage.zstd_min_part_bytes`
    (0 = always) — decided AFTER the value stage is encoded, recorded in the header like
    every chain, and honored by the decoder from the header alone (a zstd frame needs
    no parameter to decode; a framed part's footer carries each block's stored length
    and CRC ahead of the part CRC, an unframed part's footer is unchanged). The level is
    `storage.zstd_level`: a codec parameter in the sense of D3 — same configuration ⇒
    same bytes, with the libzstd version pinned by the build — and never a code literal
    (SPEC-02 §10). An `AttributeDef` codec override (§5, SFT-5.2) wins over the
    default. The build enables zstd by default (ED-09's deferral ends).

- **§9.12c — The previous generation is kept whole — DEC (2026-12-01, architect pair — delegated under AGENTS rule 14; found by CI: ED-49's fix against SFT-8.3).** §3 unlinks a superseded snapshot "after the reader-grace window"; §8 falls back to `MANIFEST.prev` "if present". Read apart, the fallback's life was a clock accident: the previous snapshot was unlinked by an mtime age truncated to whole seconds, so it served a fast run and not a slow one (ED-49). Read together: **the generation `MANIFEST.prev` names — its snapshot, its `machine.v<N>` sidecar, every part it lists — stays on disk for exactly as long as that file is the fallback, i.e. until the next swap replaces it**; anything older than the previous generation goes after the reader-grace window, a zero grace meaning at once (P8: with no window the file set never depends on the clock). `read_manifest_from` trusts a fallback only when every file it names exists (unchanged); `gc_snapshots`, `gc_machine` and the orphan-part GC at open honor the retained set (`manifest::retained_generations`). SFT-8.3 holds by design, and the oracle's D4 holds with it: a database on disk is the live generation, the previous one, and the journal.

- **§9.15 — The timer's record names the transition it was armed for — DEC (2026-12-02, the owner's direction on BACKLOG SQ-71; architect pair).** §9.12 routes a deadline's firing through the `ACTION` write path with actor `timer`, and the record carried one transition — `on_deadline`, the one that fired. The transition that was *armed* (whose deadline elapsed) was known to the planner alone: by the time the record applies, the wheel has dropped it, so neither the record nor a reader of it could say why the action happened, and by SPEC-02 DEC-34 it could not reach an event. *Decided:* `ACTION` gains one optional field, `armed`, the transition the timer was armed for. It is written only where carried, as a tagged tail after `to` — `[u8 1][key]` — so a record that ends at `to` is one written before this decision and decodes with `armed: None`; **no byte sequence written before changes** (`records_golden`: a subject's record and a timer's record from before are identical, and the new record is the old one and ten bytes more). `armed` is legal only on the timer's record: a record that names an armed transition for any other actor is refused by name (`NotTheTimer`), as is an unknown tail section (`BadTag {field: armed}`); a cut tail is `Truncated`. Replay ignores it for state — the record's `transition` is what applied then and applies now — and the events raised at the record's application carry it (SPEC-02 §12.37). *Rejected:* reading it off the wheel at application (implicit, coupled to record order, dependent on sidecar-restored state: the record would not be self-describing); a context record before the ACTION (two records a firing, an ordering coupling, against §6's "the record says what happened"); a record kind of its own for deadline firings (contradicts §9.12). *Compatibility:* the format has no version byte; a binary from before this decision refuses a journal written after it at the first deadline's record (`Trailing`) — never silently — as it refuses a record kind it does not know (§9.12, §9.12a). Before 1.0.0 that is accepted, as it was then. Implementation: T-410 (SQ-71's closure).

- **§8 — A database belongs to the process that opened it: the writer lock and `fork` — DEC-50 (2026-12-09, the owner's decision on BACKLOG ED-85: "B + D - approved!"; found on T-513's gate; implementation: TASKS.md T-514, step 1).** *Why.* §8's one writer is `flock` on `<db_dir>/LOCK`, held by the descriptor the kernel keeps from open to close. A forked child receives a copy of that descriptor and keeps it until it execs or exits, so (a) the thread that just closed a database and opens it again can be refused as "another writer" while a child of its process is between its fork and its exec, and (b) a child that never execs holds the lock for as long as it lives, and holds a copy of the Kernel object too, with nothing that stops it from writing. The product's own processes fork nothing while a database is open (`latticedb serve`, the tool, the pooler, the admin plane), so the exposure is the library inside a host application — the one reach distance whose process we do not own — and any fork we add ourselves later. *The rule.* A database belongs to the process that opened it; a process that embeds LatticeDB does not fork while a database is open. *What the kernel does — (B) the process check.* The Kernel records the identity of the process that opened it — its pid and that process's start time, so a reused pid is never mistaken for the owner — and every entry point refuses, with an error of its own type that names both processes, to read or to write from any other process. A forked child therefore inherits neither the right to write nor a way to the journal. *What the kernel does — (D) the holder is named.* After the lock is taken the kernel writes its pid into `LOCK`; when an open is refused, the message says which process last took the lock ("last held by": after a crash a reused pid can name an innocent process). *What stays, and is said.* The copy of the descriptor in a forked child cannot be removed from the forking side: while a child that has not exec'd lives, the parent's reopen after a close is refused — truthfully, the child holds it; for a fork followed by an exec the refusal can last the microseconds of the exec. A bounded wait before refusing was considered and is not taken: no tunable is invented before a need is shown (SPEC-02 §10). *The test.* A real `fork` in a test proves the child is refused and the parent's journal is unchanged.
  *As implemented (2026-12-09, T-514 step 0).* The identity is read from `/proc/self/stat`: the pid, and field 22 — the process's start time in clock ticks since boot — without the heap, because a forked child calls there before it is refused. The refusals are `TxError::ForeignProcess { owner, current }` where a `TxError` is returned (`open`, `create`, `open_rebuild_from_snapshot`, `close`, `checkpoint`, `export`) and `INTERNAL` with both processes in its detail where a `KernelError` is (`execute`, `begin_txn`, `commit_txn`, `rollback_txn`, `read`, `read_as`, `schema_plan_as`, `authorize_watch`, `rebuild_indices`); a `TxError::Process` says when the identity cannot be read. Every entry that can reach the journal or the lock checks first; the accessors that return a reference, and the methods that return no result, touch the memory the caller already holds and cannot refuse. `LOCK` holds the holder's pid and a newline once the lock is taken (`lattice_tx::holder_of` reads it), and stays as "last taken by" after the lock is let go; `TxError::DatabaseLocked { dir, held_by }` and the Host's `InUse { key, path, held_by }` carry it, and the message says "last taken by process N" — or that the last holder is not named. *The test* (`lattice-tx`'s `forked_child`, one test in its own binary: a forked child of a process whose other threads are in an allocator can wait for a lock that is never released) forks for real at nine entries — `execute`, `read`, `begin_txn`, `rollback_txn`, `commit_txn`, `schema_plan_as`, `rebuild_indices`, `checkpoint`, `export` — and at `close`: each child is refused by name, the parent's journal does not move, and the parent's next write moves it by exactly one command.