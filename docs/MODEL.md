# LatticeDB — the model (the one reading of the contract)

> **Purpose.** One exact reading of the frozen contract, so that no session re-derives
> it — or guesses it — from names. Non-normative: MANIFEST, ARCHITECTURE and SPEC-01…04
> win on any conflict. If this file and the contract disagree, the contract is right and
> this file has a bug — fix the file, and raise a BACKLOG SQ if the contract text itself
> is ambiguous.
>
> **Labels on every statement:**
> **[S]** stated in the contract (citation) · **[D]** derived — a necessary implication,
> with the reasoning · **[O]** open — the contract does not pin it; a BACKLOG SQ owns it.
>
> **Law. A NAME IS NOT A DEFINITION.** If a concept is not in this file, or is marked
> [O], it is a question, not an implementation choice. Ask (BACKLOG SQ) — never infer
> from the name. Guesses made so far are listed in §11.
>
> **Law. RELATIONAL TERMS ARE ANALOGIES, NOT THE MODEL.** "Table", "row", "column",
> "primary key" appear in the contract only to explain `k` by comparison with
> traditional databases (SPEC-01 §18.1). A node is a node. It is not a table. Where this
> file needs the idea it says "aligned cells" and names the attribute.

## 1. Hierarchy and identity [S]

`Host → Database → Graph schema (namespace) → composition forest (many roots) → node`
(MANIFEST P6, ARCH §4).

| Identifier | Scope | Meaning |
|---|---|---|
| `node_id` u32 | Database | ONE id space across all graphs; monotone, never reused |
| `graph_id` u16 | Database | which graph schema (namespace) a node belongs to |
| `attr_id` u16 | Catalog (lineage) | stable across schema epochs; retired ids are never reused |
| `k` u64 | **node** | the node's key value — see §3 |
| `epoch` u64 | node | per-node change counter |
| `LSN` u64 | Database journal | total order of everything committed |
| `schema_epoch` u64 | Database | +1 per committed schema txn |

A Database is an isolated storage domain: own catalog, journal, node-id space. No
cross-Database references.

**The Host level [S]** (ARCH §4, DEC 2026-11-29): a Host directory is one database
directory per key plus `databases.toml` — the registry that assigns `database_id` from a
counter that never reissues. The registry is a HOST file; inside a database the MANIFEST
is still the only mutable file. **One writer per database [S]:** the kernel holds an
exclusive lock on `<db_dir>/LOCK` from open to close, because two writers on one journal
interleave frames with duplicate LSNs and a corrupt journal is refused, never healed
(SPEC-03 §8).

## 2. Two axes [S]

- **Composition** (parent → children, a forest): inside ONE graph schema; which children
  a node has. Containment follows the type forest: a node under parent `p` has the type
  that `type(p)` declares as its child type (SPEC-01 §11).
- **Dependency** edges (8 kinds: AND, OR, KOFN, GUARD, INHIBIT, XOR, MIRROR, WEIGHTED):
  a DAG per Database, may cross graph schemas (SPEC-01 §10, §15).
- Composition and dependency are different things. A node with children or live
  dependency edges cannot be deleted (`HAS_DEPENDENTS`, SPEC-01 §3).

## 3. Nodes, scalar and vector attributes — one key axis per node [S]

A node has two kinds of attributes, **scalar** and **vector**. Both are stored through
one internal representation: a scalar is the single cell at `k = 0` of its attribute
(`S[0] = value`); a vector has cells along the node's key axis. That unification is an
internal representation choice (SPEC-03 §9.1: "one storage path for all attributes") —
it does not make a scalar a vector conceptually.

What the contract states about the key:

- SPEC-01 §18.1: "**Single key axis per node** … `k` is that key; composition of data =
  a new node type, **never a second axis**."
- SPEC-01 §6: "**One key axis per node.** A NodeType declares exactly one KeyType; every
  vector attribute of nodes of that type is indexed by that axis."
- MANIFEST glossary: "**KeyType** — named axis definition (dense/sparse,
  ordinal/temporal) for vector attributes."

| Term | Meaning | Label |
|---|---|---|
| KeyType | a schema entity `{key, kind: dense \| sparse, axis: ordinal \| temporal}`; every NodeType declares exactly one | [S] SPEC-01 §6, §11 |
| `k` | the node's key value. Dense (default): a **per-node** monotone counter — offsets locate cells, no per-key index. Sparse: explicit ks. `temporal` = k means time; `ordinal` = k is a sequence (this selects semantics and a default codec, not a second storage path) | [S] SPEC-01 §6, §18.2 |
| scalar attribute | `scalar / enum / record` attribute: conceptually ONE value. Internally the attribute's single cell at **k = 0**, stored through the same path as a vector | [S] SPEC-03 §9.1, SPEC-01 §7 |
| vector attribute | `Vector<T>`: cells along the node's key axis, one cell per `k` | [S] MANIFEST P5, SPEC-01 §7 |
| cell | the value of one attribute at `(node, k)`; every cell has a k — a scalar's only cell has k = 0 | [S] SPEC-03 §4 |
| aligned cells | the cells of several of a node's vectors AT THE SAME `k`; where a vector has no cell there, the place is **absent**. (Not `RecordType` — that is a record-typed scalar attribute.) | [D] from "one axis per node" + SPEC-01 §6 |
| `table_set` | an AttributeSet whose members are all vectors — the target of row-append commands; a named group of a node's vectors | [S] SPEC-01 §7, §18.3 |
| `scalar_set` | an AttributeSet of scalar/enum/record attributes — the node's metadata | [S] SPEC-01 §7 |
| row append | `ROW_APPEND {node, table_set, rows}`: "k increments once and the addressed vector attributes receive a cell at that k; unaddressed attributes of the set get an absent cell"; a row may omit attributes; `k_skip` leaves holes | [S] SPEC-01 §6, §18.3; SPEC-02 §7 |
| point append | `CELLS_APPEND`: `k = next` for the attribute, or explicit `k > current_max`; `k` below current max → `NOT_APPENDABLE` | [S] SPEC-01 §6 |

**What follows from "one axis per node" [D]:**

1. All vectors of ONE node share ONE key axis, whatever table sets group them. A node
   type may declare several table sets and several types may share a set; they are all
   groupings of the same node's vectors. **The next `k` is one past the greatest `k` of
   ANY of the node's vectors.** (T-313 kept one counter per table set; fixed — ED-29.)
2. Vectors of one node are ALIGNED on their common key: `log[k]` and `reading[k]` are
   cells at the same `k` (SPEC-01 test SGT-6.1).
3. An absent cell is not stored. Reading a vector at a k where it has no cell yields
   absence.
4. `k` is append-only (corrections = a re-run instance).

**Pinned by decision (2026-11-28):** a vector's first cell has `k = 0` — the first
element of its axis, the same rule as a scalar's single cell (DEC-03; SPEC-03 §9.1). A
point append at exactly `k == current_max` is refused `NOT_APPENDABLE` (DEC-04). A record
field's position is its DECLARATION order in the record type, never its key text (DEC-02;
T-202 had derived it from the key's trailing digits — fixed).
**[O] → decided in principle, implementation T-317/318 (DEC-06):** what `required` and
`default` on an AttributeDef enforce; the `write_scope` vocabulary; action `payload_type`.

## 4. Attribute storage: parts [S]

- Attribute data lives in immutable **columnar parts, one per `(graph, attribute)`**,
  cells sorted by `(node_id, k)`, with CSR node-run offsets (SPEC-03 §4, D-10.1). "Our
  key order `(node_id, k)` IS the key; dense keys make offsets arithmetic, not searches."
- So each attribute's cells are stored separately from every other attribute's. Cells of
  different vectors that share a `k` are not stored together: they are assembled by
  ALIGNING the attributes on the key `(node_id, k)`.
- A scalar attribute is stored through the same scheme with the single k = 0.
- Zone maps per run; a codec chain per type; merge = the greatest LSN wins per
  `(node, k)`; parts are immutable and rebuildable; the journal is the only authority.
- Writes go to the journal and to a staging tail; a checkpoint writes staged cells into
  parts (ARCH §8). An attribute read is `parts ⊕ staging`.
- **When a checkpoint runs [S]** (SPEC-03 §9.13): on request (`checkpoint`), or when the
  journal has grown by `storage.checkpoint_journal_bytes` since the last one — evaluated
  after each committed unit, synchronous on the sequencer, never on a timer (identical
  work ⇒ identical checkpoint LSNs). In v1 a checkpoint IS the merge: one part per
  `(graph, attribute)`, every column rewritten, so it is O(live cells); incremental
  parts are M5.
- **A part's codec chain [S]** (SPEC-03 §5, §9.14, read 2026-11-29 [D]): the VALUE stage
  follows the attribute's type — Timestamp / Duration → delta-of-delta, f64 → Gorilla,
  enum / string → dictionary, bool → bit-pack, the rest → identity. The FRAME stage is
  zstd for every chain but bit-pack, and is applied only when the value-stage bytes
  exceed `storage.zstd_min_part_bytes`; it is decided after encoding and recorded in the
  header, which is all a decoder needs. It is BLOCK level (§5's "zstd (block)"): the data
  section's 64 KiB blocks, one zstd frame each. The level (`storage.zstd_level`) is a
  codec parameter (D3): same configuration ⇒ same bytes. An `AttributeDef` codec override
  (by §5 name) pins the whole chain — that value codec, no frame.

## 5. The read model: cursors compose kernels [S]

- **Closed kernel set** (D-10.4, MANIFEST P14, ARCH §5.2): `scan`, `filter`
  (whitelisted forms), `aggregate` (sum/avg/min/max/count/first/latest),
  `merge-join-on-key`, `latest-per-node`, `top-k` — fixed vectorized operators over
  batches. **No planner; cursors compose kernels.** Fetch frames carry Arrow IPC.
- **Cursor index kinds** (SPEC-02 §8; SPEC-04 §4 adds `set_presence`):
  `by_state | attr_presence | set_presence | shared_key | type_scan`.

| Kind | What it selects | Label |
|---|---|---|
| `type_scan` | the nodes of one node type | [D] P14 index list, SPEC-01 §12 |
| `by_state` | nodes of one type in one state — IndexDef `{type_key}` | [S] SPEC-01 §12 |
| `attr_presence` | nodes holding at least one cell of an attribute — IndexDef `{attr}` | [S] SPEC-01 §12 |
| `set_presence` | nodes whose types reference an attribute set — IndexDef `{set_key}`. A type references the sets it declares AND the sets it inherits up the type forest: §11 gives a node the parent type's sets too, and the index answers "all nodes with name/description/author" — a child node has those attributes | [S] SPEC-01 §12; inheritance [D] from SPEC-01 §11 |
| **`shared_key`** | **not a node set — the KEY.** The vectors that share a key: all vectors of a node (one axis), and across nodes the vectors of nodes whose types declare the same KeyType | [D] SPEC-01 §6, P14 / D-10.4; confirmed by the owner 2026-11-28 |

**An IndexDef view is derived state, like every other view [S].** "Declared, rebuildable
derived views (never journaled) … Drop/recreate is safe anytime; rebuild source = journal"
(SPEC-01 §12); MANIFEST §5 groups "secondary indices and compiled masks = derived views".
In the kernel [D]: a declared IndexDef is materialized as a node set, refreshed by the
one mutation path for the nodes a unit touched, rebuilt in full at open (after the cells
are loaded) and after every schema txn — so a view rebuilt from the journal equals the
live one by construction. It is not persisted in v1 (ED-32, the ED-10 precedent; DEC-09):
there are no index bytes to corrupt, and each rebuild of the live views is one
`kernel.index_rebuilt` event. A `by_state` / `attr_presence` / `set_presence` selector is
answered from the view of a declared IndexDef when there is one and by scan otherwise —
the scan is the definition, the view its materialization, and both are one answer.

**The `shared_key` cursor returns key-aligned cells [D].** It is the `merge-join-on-key`
kernel applied to the vectors that share a key: it aligns those vectors on
`(node_id, k)` and yields, for each `k`, the cells of all of them —
`(node, k) → {attribute: value}`, absent where an attribute has no cell — for one node,
or for several nodes that share the KeyType, combined in `(node_id, k)` order.

**What the `shared_key` cursor concretely is [S] SPEC-02 §12.12, with [D] readings:**

- Parameters [S]: `key_type`, an optional attribute list, a node scope, a filter, and
  `order` — `asc` by `(node_id, k)` only in v1. Several nodes sharing a KeyType,
  including a chain of sibling segments, are combined in `(node_id, k)` order.
- Nodes [S]: `key_type` selects every live node whose type declares it. The scope
  (`node` | `subtree` | every node of the key type) NARROWS that set, never widens it
  [D]: a subtree member of another key type is not selected, and a `node` scope naming a
  node of another key type is a refusal, not an empty answer.
- Columns [D]: an explicit list is taken as given and must name vector attributes — the
  cursor aligns vectors; scalars sit at k = 0 and are read by `NODE_READ` / `SNAPSHOT`.
  The default list is the union of the vector attributes EFFECTIVE over the selected
  nodes' types, in attribute-key order — one batch schema for every node (WPT-8.3 "schema
  stable across batches"), so an attribute a node's type lacks is simply absent in its
  rows.
- Rows [D]: every `k` at which at least one selected vector of the node has a cell; a
  vector with no cell there reads ABSENT (§3 "aligned cells"). A `k_skip` hole has no
  row. LSNs come with the cells.
- Filter [D]: "a filter" has no form of its own in the DEC; the kernel's cursor filter
  is T-314's (an inclusive `k` range; an inclusive value range) and with several columns
  the value range is named per attribute. A row matches when its `k` is in range and
  every filtered attribute has a cell in range at that `k`. With one attribute this is
  exactly the single-attribute cursor — its one-column case.
- Order [S]: one ascending `(node_id, k)` sequence over every node in scope, whatever
  graphs they live in.

The other kernels [D]: `latest-per-node` = the cell with the greatest `k` of an
attribute, per node; `top-k` = the greatest/least `k` cells; `aggregate` = over one
attribute's cells; `merge-join-on-key` also aligns vectors of DIFFERENT nodes on equal
`k` (nodes sharing a KeyType).

**[S] The three folds (SPEC-02 §12.14; T-321).** A column cursor takes an optional
`kernel` (`Read::CursorOpen {…, kernel}`); omitted, it lists the cells. With one, each
node's cells — the cells the cursor would return, after its selector and its filter —
are folded per node, and the pages carry the results in `(node, k)` order:
- `latest_per_node` — the cell with the greatest `k`; a node without cells yields
  nothing.
- `top_k {k, direction}` — **[D] by KEY**: the `k` cells with the greatest keys (the
  LAST `k` — "give me the latest N", SQ-54) or the least (the first `k`); a node with
  fewer cells keeps them all; `k ≥ 1`. `cells_head` is this with a preview size.
- `aggregate {fn}` — one value per node: `count`, `first`, `latest`, `min`, `max`,
  `sum`, `avg`. `first` and `latest` ARE cells (their own `k` and `lsn`); every other
  aggregate row carries the node's greatest `k` and `lsn` — what it was computed over.
  `sum` needs a number, `avg` a number that is never a decimal, `min`/`max` an order;
  anything else is refused at open (`INVALID_KIND_PARAMS`, naming what applies). A sum
  that does not fit its type is refused (`LIMIT_EXCEEDED`) — the cursor stays usable.
  `avg` of integers is an `f64`.
- One node is paged at a time, whole: never more than one node's cells in memory,
  whatever the vector (MCT-4.3).

**Decided:** the `shared_key` cursor's parameters (SQ-13 → SPEC-02 §12.12); that no index
image is persisted in v1 (SQ-53 → DEC-09, SPEC-01 §19); the read shapes (SQ-33 → SPEC-02
§12.13): every cursor kind returns ONE ascending `(node_id, k)` sequence over every graph,
v1 has no `order` field, `window` is the largest page a cursor returns and `budget` the
per-fetch allowance, and the Arrow fields follow `read::type_name` (enum → dictionary,
record → struct, absent → null). The kernel set's request surface is an optional `kernel`
parameter on `CURSOR_OPEN` and MCP `query` (SQ-54 → SPEC-02 §12.14; implementation T-321).

**[S] The read plane over the wire** (SPEC-02 §12.27, §12.32; T-406): the tags, the
`DATA_ARROW` frame (`[u32 header_len][TLV][[u32 len][IPC stream]…]`), the Arrow shapes and
the fetch rules are DEC-32's. What the kernel adds for it: `CellType` — what a column's
cells hold, the attribute's declared shape or a fold's result (`count` an i64, `avg` an
f64) — on every `ColumnSchema`; a snapshot's `graphs` (by id) and `attributes` (by id:
the key and the shape), so a wire lays the scalars out by type without the catalog;
`NodeView.graph`; `Read::SchemaRead {at_epoch}` → the catalog as of an epoch, narrowed to
the graphs the subject holds a grant for and the grants on them (`Authorizer::readable_graphs`;
no grant at all is `FORBIDDEN`); and the server's ownership of the cursors' life —
`forget_cursors(session)` when a session ends, `gc_cursors()` past the idle TTL (§8's
"server-side GC" was never swept before T-406).

**[S] A snapshot says what a vector holds** (SPEC-02 §12.47 (2); T-521 — the first
audit's F1): `GraphView.vectors`, by `(node, attr)`, carries `count`, `first_k` and
`last_k` beside `scalars` (the cells at `k = 0`) — as of the epoch read, inside the
scope asked, filtered by grants like the rows. **[D]** A vector with no cell at
`k = 0` (a row append opened with `skip=<n>`, explicit keys) is in `vectors` and in no
row of `scalars`: a reader that listed `scalars` alone showed nothing of it. The tool
prints a vector's row as `kind: "vector"` with the three fields; the wire carries
none of them yet (DEC-45's, T-515).

**[S] The schema plane over the wire** (SPEC-02 §7, §12.33; T-409): `SCHEMA_PLAN` and
`SCHEMA_TXN` carry ops as typed entries — `kind` (SPEC-01 §16's registry order, `0..=30`)
and the op's fields; a field number has ONE meaning whatever op it sits on
(`0x0200–0x0244`), and every choice is a token the catalog's tables carry by name. The
write side mirrors the read side: an attribute's `type` is the string `read::type_name`
writes. Strict by name — a field the kind does not read, a missing one, a token outside
its set: `INVALID_KEY` naming the op, the field and what is wrong. `LINK`'s GUARD
parameters are `0x0035`/`0x0036` (required on a GUARD edge) and `0x0037`/`0x0038`
(optional); on any other edge kind the kernel refuses them `INVALID_KIND_PARAMS`.

**[S] A dry run says what the commit would** (SPEC-02 §12.33; ED-64): it runs the
catalog's plan *and* the kernel's own checks — `EngineState::fold_kernel_refusals`: a live
reference (R13), a declared default that does not conform (R6) — so an op it accepts
commits, and one it refuses is refused by the commit with the same `rule` and `path`.
`Kernel::schema_plan_as(subject, ops)` authorizes as a `SCHEMA_TXN` does (administer; a
denial is journaled) and writes nothing: the epoch it answers is unchanged.

**[S] The schema-file DSL is not a wire format** (SQ-70, the owner 2026-12-02): the CLI
compiles the file client-side into typed ops and shows its errors locally.

**[D] A fetch is pull-shaped** (SPEC-02 §6, §12.13 b, §12.32 g): the listener asks the
kernel for one frame's worth at a time, each page's byte bound the least of the frame
clamp, what the fetch has left and the credit's bytes — the kernel's byte estimate is at
least the Arrow encoding's, so a page so bounded always leaves. Nothing is made that cannot
go: the window bounds what is buffered (WPT-6.1), and a CANCEL drops nothing the client was
owed. Fetches are served one at a time, in request order.

**[S] A watch on a subtree is a named node** (§12.18 b): no grant covering the root is
`FORBIDDEN` by name and journaled (`Kernel::authorize_watch`) — never an empty watch.

**[S] Notices are control** (§6, §12.32 i): `WATCH_PAUSED` reaches a subscriber with no
credit, once per stall; `WATCH_RESUMED` when the renewal comes. A CANCEL's ERROR is control
too; its ACK is data.

**[S] The inline value codec is whole** (§12.22, §12.32 e): eleven type bytes; an enum is
its index, a record its declared width, its presence bits and its present fields; so
`ROW_APPEND` and `CELLS_APPEND` cross the wire (DEC-32 j) and every kind `read::type_name`
names has a field.

**One lazy reader per cursor [D].** A cursor keeps, per (column, graph), where its reader
stopped — the part it read, the next run, the first staging key not yet examined — and a
fetch continues from there; nothing is re-read from the start of a column. The reader
object borrows the part and the staging tail, which the kernel mutates between fetches,
so its STATE lives in the cursor and is re-attached per fetch; only a part replaced by a
checkpoint makes a stream seek again.

## 6. Write classes and state [S]

- The write domain is exactly three classes: **Δstructure · Δattributes · εactions**
  (MANIFEST P2). Plus schema transactions and grants, which are their own journaled ops.
- **State is derived, never written.** The only state-moving input is an action on a
  transition. There is no state-write API. A new node starts in its model's `initial`
  state (that is creation, not a write).
- A transition: `from → to`, requirement rules, actor classes, effects (spawn,
  select_branch, cancel_siblings), timing. Actors {human, agent} make it an invokable
  action; {system, timer, guard} are engine-internal. Terminal states are absorbing.
- **A GUARD is evaluated whenever an input of its truth changes [S]** (DEC-10, SPEC-01
  §19): when the edge is asserted, when the source moves, and when a cell that σ's
  predicate or τ's requirements read is written — on the source or on the target. So an
  edge asserted while its condition already holds is evaluated at once, a guard blocked
  at arming fires when the block clears, and lag counts from arming. **[S]** A guard
  blocked by its τ's own lag is armed, not an error (DEC-12): the lag elapsing is an
  evaluation point. A MIRROR copies when
  the edge is asserted and when the source moves. `BLOCKERS` and the firing path are the
  same level-triggered rule — never one pending and the other silent.
- Validation happens at the sequencing point and is node-local; propagation is confluent
  (ARCH §5.1, P15).
- **[S] `children_state {success, expect_all}` reads a node's children** (SPEC-01 §13):
  `all` — every child is in the named terminal class, `false` with no child; `any` — at
  least one. **[D] It is re-read whenever its inputs change** (DEC-10's rule applied to
  the form): a child's motion, a child's creation, a child's deletion put the parent on
  the worklist — a guard on the parent blocked by the aggregation fires the moment the
  block clears — and the parent's enabled set is re-derived.
- **[S] The enabled-action index is kept between units** (SPEC-01 §9): every live node's
  enabled transitions, so an `Enabled` event is a real flip against what the node had —
  whoever caused it: the node, a cell it reads, a child that moved, a guard firing. It
  is derived state: rebuilt for every live node at open, dropped for a dead node.
- **[S] Composition stays inside a graph** (SPEC-01 §15): a child belongs to its
  parent's graph; `CREATE_NODE` naming another graph under that parent is `CONTAINMENT`.
  Dependency edges may cross graphs; acyclicity is database-wide.
- **[D] A derived spawn's node id** (DEC-11) is the next id at the moment the
  propagation creates it. The propagation runs at the same points live and at replay —
  after every unit — over the same records in the same order, so it creates the same
  ids; the state digest carries every node's id, parent and state, which is how the
  kernel tests check it (two runs, and a reopen). An explicit txn's commit re-applies
  its records on the live state and propagates again: the same ids again.
- **Deprecate → drain → remove [S]** (SPEC-01 §16). What the first step does is
  read `[D]` (2026-11-30): deprecation refuses NEW use — a cell holding a
  deprecated enum value or attribute, an action entering a deprecated state, a
  node of a deprecated type, a rule reading a deprecated attribute — and
  touches nothing that exists. That IS the drain: what exists may leave (a node
  still moves out of a deprecated state), nothing new arrives. Removal is
  refused `R13_IN_USE` while anything live still holds the thing: a cell, a
  node, a rule, an index, a set (SQ-58 → DEC-15: with no op to edit a set, a set
  member is held for v1).
- **A schema update never deletes data [S]** (SPEC-01 §19 DEC-15; AGENTS.md
  rule 12). Definitions may be added, deprecated, tightened, restructured and
  removed — a removal is refused while live data depends on it, and a
  definition nothing holds is the only thing a schema op removes. Data dies only
  with an explicit data command (`DELETE_NODE`, `UNLINK`). Audited at T-317: no
  op in the registry deletes a cell, a node or an edge.
- **[S] One code per kind of failure; the hint carries the reason** (SPEC-02
  §12.17): a state-locked write is `FORBIDDEN` + "state lock: …", never a
  near-synonym code.

## 6a. Authorization [S]

- **[S] A subject's name is a key** (SPEC-02 §12.48 — DEC-48; SPEC-01 §2):
  every subject — one created with a password, a mapped identity, a grant's
  grantee, the author `--subject` names — is named in the key grammar. The
  rule is enforced where a name is born (the `user` verbs, `init`, the
  secrets file's writer and parser, the identity map, the kernel's
  `GRANT`/`REVOKE`) and nowhere guessed; SCRAM never escapes such a name.

- **A grant covers everything below its target** (SPEC-01 §19 DEC-16): the target is
  `Database`, `Graph(key)` or `Node(id)`; a node's grant covers the node and every
  descendant, a graph's every node of the graph and the right to create roots there.
- **Trusted and grant-checked subjects** (SPEC-02 §12.18): the library-mode host is
  trusted — every scope, never checked against grants; a wire session is grant-checked:
  allowed iff the scope is in its ceiling AND a grant covering the resource carries it.
  Default deny; roles union; no explicit deny in v1 (DEC-18).
- **What each scope allows** — on a covered node: `read_subtree` reads; `write_structure`
  creates, deletes, links, unlinks; `write_attribute` writes cells; `invoke_action`
  acts; `administer` — at the `Database` target only — changes the schema and grants
  (DEC-17). An attribute's `write_scope` is a second scope on the same node.
- **The boundaries** (`docs/ACCESS-CONTROL.md` §5.4, DEC-18): an edge is written at
  both ends; derived effects and spawns are the engine's — authorized where they were
  defined, never re-checked per firing; a cascade may take edges touching the outside,
  never an outside node's own data; a revoke applies to the next sequenced command.
- **Naming an uncovered node is `FORBIDDEN` + hint, never an empty answer**; cursors,
  snapshots and watches are filtered to the covered nodes; time travel is authorized
  with today's grants.
- **Every decision is journaled** (SPEC-03 §9.12a): an `AUTHZ` record per authorized
  command — CLOSING the unit, so the facts keep the LSNs they would have had under
  a trusted subject and the state digest is the same either way; a deny as a unit
  of one; none for a trusted subject; replay skips it. A refused read is journaled
  too; an allowed read (no unit) is not.

## 7. Time and epochs [S]

- The **timer wheel is the only clock**; wall-clock never enters a predicate or a stored
  byte (P8, SPEC-03 D4).
- **Journal time is journaled** (SPEC-03 §9.12, DEC 2026-11-28). `ADVANCE_TIME {to_us}`
  is monotone: at or before now is `NOT_MONOTONE` and appends nothing. One unit holds the
  time record and every deadline it fired, as timer-authored `ACTION` records (actor
  `timer`, subject `"timer"`, no payload); a deadline whose node left the from-state or
  lacks its requirements is dropped, as the engine always dropped it. `ADVANCE_TIME`
  never joins an explicit txn — time is a global fact — and a time unit that reaches the
  live state makes an open txn's commit `ORDER_CONFLICT`. Asked on the session's OWN
  connection inside its txn it is refused, and that refusal ends the txn as any does
  (DEC-53, §8a). **[S]** Who may send it (SPEC-02 §12.54, DEC-44): the Host, under its
  trusted subject — never checked; and a client holding `administer` at the database,
  through the command's own gate (`state.authorize`): a refusal is `FORBIDDEN`, a
  journaled deny of its own; an allow's record closes the word's unit, after the time
  record and its firings, as for every command (SPEC-03 §9.12a). Until 2026-12-10 the
  kernel refused every grant-checked subject — "journal time is the Host's to move";
  §11 has it.
- **[D] The engine fires `on_deadline` by its own authority**, whatever actors that
  transition declares (SPEC-01 §9: "the engine fires the `on_deadline` transition"); the
  actor gate is for invocations.
- **[S] Effects apply to every firing** — user-invoked, timer-fired, guard-fired
  (SPEC-01 §19 DEC-11; T-324). A timer-fired `spawn` is journaled as an
  engine-authored `ADD_VERTEX` after the `ACTION`; a guard-fired transition's effects
  are derived state, recreated by replay's propagation.
  **[D] `select_branch` needs an invoker** — it reads the chosen branch from a payload —
  so the compiler refuses it on an engine-only transition and on an `on_deadline`
  target. **[D] ED-17 where the engine fires:** a guard fires τ with its effects, so
  `LINK` refuses a τ whose spawn the target's type can never host; a deadline whose
  spawn its node cannot host refuses the `ADVANCE_TIME` unit (`CONTAINMENT`, naming
  the node) — loud, never a poison.
- **[S] A GUARD edge carries `{sigma, tau, lag_ms?, predicate?}`** (SPEC-01 §19
  DEC-13): the predicate is evaluated on the SOURCE; the edge's lag counts from arming
  and the guard disarms if its condition stops holding; `deadline_ms` is gone from the
  edge (a deadline belongs to a transition and names what to fire); τ's own lag also
  gates a guard (DEC-12); every matching edge on a pair is evaluated (ED-40 fixed).
  **[D] The arming moment** is the journal time of the first evaluation that finds the
  condition holding — the source reaching σ, the link while it already holds, or the
  predicate turning true on a cell write. **[D] The lag's elapsing is an evaluation
  point**: the edge keeps a marker on the wheel, keyed on the SOURCE and on the edge
  (`TimerKind::GuardLag`), which dies with the edge and with the source. **[D] After a
  checkpoint and a reopen** the moment is gone (ED-15: it is machine-local state the
  snapshot does not carry), and the lag counts from the open — never earlier than the
  truth; a restart may lengthen a cooling-off, never shorten it. Without a checkpoint
  the whole journal replays and the moment is exact.
- **[D] The Host clock**: journal time follows the Host's monotonic clock, one
  `ADVANCE_TIME` per timer-wheel tick (`engine.timer_wheel_tick_ms` is the configured
  interval; no new parameter). `to_us` = journal time at the clock's origin + monotonic
  elapsed, so a reopen continues from the restored time and never moves back
  (`latticedb::clock::JournalClock`; the loop that runs it is T-319's `serve`).
  **[D]** When an operator's `ADVANCE_TIME` moves journal time ahead of the clock, the
  Host's next tick lands behind the journal: the kernel refuses it `NOT_MONOTONE` and
  the kernel thread tells the clock where time is (`TickRefused::Behind { now_us }`);
  the clock re-anchors there (`JournalClock::re_anchor`) and continues — a full
  interval of quiet first, the next tick ahead of the operator's word. Before T-515 any
  error from a tick ended the loop, at debug level (ED-91, §11).
- **[D] Recovery rebuilds time from the journal**: `logical_us` is the last
  `ADVANCE_TIME` at or before the read epoch — before the checkpoint too, since the
  journal is never truncated (ED-15/ED-16) — and a restored cell's `written_us` is the
  time of the last `ADVANCE_TIME` before its LSN. `epoch_gte`, lag gates and deadlines
  therefore read the same time after a restart. The wheel itself is still empty at open
  (ED-15: timers armed before a restart are lost — only when the snapshot has no
  sidecar; see below).
- **[S] The machine-local facts have a durable home (SPEC-03 §9.12b):** every
  checkpoint writes `machine.v<N>` beside the snapshot — journal time, the
  `ADVANCE_TIME` table, every GUARD edge's params and arming moment, the timer
  wheel. A reopen reads it back and reads the journal only from the
  checkpoint's rotation on: timers and arming moments survive a restart exactly,
  and a damaged journal prefix is never read. Derived state: recomputable from
  the journal, the same work gives the same bytes, no digest sees it. A snapshot
  without a sidecar (older) falls back to the full-journal scan and the rules
  above. The journal stays the authority from LSN 1 (ED-16 is M5's, on the
  compaction evidence).
- **[D] A deleted node's timers die with it**: a timer lives from entering a state, and
  a dead node is in no state. `DEL_VERTEX` cancels them; a timer found on a dead node is
  an invariant violation, never fired and never skipped.
- One transition may carry **both** a lag and a deadline; the wheel indexes them apart.
- "Epoch" means two things (ARCH §4): the **per-node** change counter, and the **global
  snapshot marker** used by consistent / time-travel reads.
- **[S] pinned:** the global marker is the COMMIT LSN of the last committed txn a read
  saw (SPEC-02 §12.10).
- **[D] Time travel's bound is the retained snapshot's** (the kernel's `state_at`;
  SPEC-02 §12.47): `at_epoch` reads from the MANIFEST's `created_lsn` — the LSN of the
  last checkpoint, explicit or automatic — to the current epoch. Older is `NOT_FOUND`,
  the hint naming the oldest readable epoch; later is `INVALID_KEY`. A fresh database
  stands at its first, empty snapshot (`created_lsn = 0`): without a checkpoint every
  epoch is readable, and the journal is never truncated in v1 — the bound moves with
  checkpoints, not with time.

## 8. Journal and transactions [S]

- The journal is the only authority; LSNs are gap-free per Database; `COMMIT` carries the
  txn's `[first_lsn, last_lsn]`; a txn is valid iff its COMMIT is present and CRC-valid
  (SPEC-03 §6). Replay is bit-identical (SPEC-03 §1 D2).
- Commands auto-commit by default; `TXN_BEGIN … TXN_COMMIT` joins commands into one
  journal txn (one LSN range); `TXN_ROLLBACK` discards queued commands — "the server
  never holds unvalidated state"; nested begin → `TXN_NESTED` (SPEC-02 §5).
- **Corruption (SPEC-03 §8; T-506). [S] The journal is sacred; derived structures are
  healed.** A part whose bytes do not verify is rebuilt from the journal at open —
  the whole state from LSN 1, a fresh generation at once, `storage.part_rebuilt` per
  part — and every read is correct. A MANIFEST that does not parse falls back to the
  newest complete `MANIFEST.tmp.*`, then to `MANIFEST.prev` (kept at every swap), each
  trusted only when the files it lists exist. **[D] A crash truncates; corruption does
  not:** in the active segment a bad frame with an intact frame behind it refuses to
  start (before T-506 it was silently dropped as a tail); a bad frame with nothing
  intact behind it is a crash tail and is dropped. **[D] The operator's override**
  (`Kernel::open_rebuild_from_snapshot`, `database rebuild-from-snapshot --yes`): the
  state is the last good snapshot's, everything after it is lost, the journal segments
  from the rotation on are quarantined under `journal/quarantine/` — nothing deleted —
  and the report names the lost LSN range. **[S] Damage BEFORE the snapshot is not
  read when the snapshot has its sidecar (§9.12b); without one it is refused, not
  guessed** — the prefix is then all there is for the machine-local facts (ED-15,
  ED-16).

**The writer lock and the process — DEC-50 (SPEC-03 §8).**

- **[S]** A database belongs to the process that opened it. A process that
  embeds LatticeDB does not fork while a database is open.
- **[S]** The kernel records its process's identity at open (the pid and that
  process's start time) and refuses, with an error of its own type naming both
  processes, to read or write from any other process. A forked child inherits
  neither the right to write nor a way to the journal.
- **[S]** After the lock is taken the kernel writes its pid into `LOCK`; a
  refused open says which process last took it.
- **[S]** A forked child keeps its copy of the lock descriptor until it execs
  or exits: while such a child lives, the parent's reopen after a close is
  refused. There is no bounded wait before refusing (no tunable before a need).
- **[S]** Every kernel entry that can reach the journal or the lock checks the
  process first; the accessors that return a reference, and the methods that
  return no result, cannot refuse — they touch the memory the caller holds.
  `LOCK` names the holder's pid once the lock is taken, and says "last taken
  by" after it is let go.

## 8a. The wire session — the listener (T-319) [S]

- **[S] The layout** (SPEC-02 §12.49 — DEC-49, the owner's D1–D8;
  `docs/INSTALLATION.md`): a Host has three roots — **configuration** (`config.toml`,
  the policy table, the identity map), **data** (the registry, the databases, the
  secrets file, the TLS files) and **runtime** (the socket, the pid file). System:
  `/etc/latticedb`, `/var/lib/latticedb`, `/run/latticedb`; a user's: the XDG
  directories; portable: configuration beside the data, the socket in the user's
  runtime directory. **[S] The configuration names the data** (`host.data_dir`);
  **[S] one rule for relative paths** — relative to the directory of the
  configuration file; **[S] the search order** — a flag, `LATTICEDB_CONFIG`, the
  system file, the user's file, the first found; `--dir` (`--host`) overrides the data
  explicitly and is logged. **[D] The socket is never inside the data directory and
  never directly in `/tmp`**: anyone could create one there and be taken for the
  server. **[S] `init` and `serve` never run as root.** **[S] The generated Host**
  (SPEC-02 §12.46 — DEC-46, revised by DEC-49): `latticedb init` (system), `--user`,
  `--dir <dir>` (portable) writes what a Host needs to start — the configuration, the
  registry and the first database with the role `owner` (every scope) granted to the
  first subject, the policy table (SCRAM on the UDS listener; SCRAM under
  `tls = "require"` on a TCP listener that was asked for), an empty identity map, the
  first subject's verifier, and for TCP a self-signed development certificate. Nothing
  is written before everything is checked, and a failure removes what was written,
  from both roots, and nothing else.
- **[S] `trust` never crosses a wire** (SPEC-02 §4): the UDS method is `uds_peer`
  — the kernel's credentials for the peer (`SO_PEERCRED` on Linux: the
  `(pid, uid, gid)` the spec names as SCM_CREDENTIALS), mapped by the host's
  `uid:pid → subject` table. A rule's `tls_state` is the
  connection's minimum (§12.31): a `require` rule refuses a plaintext
  connection before any exchange and is satisfied by a connection that
  carries a client certificate.
- **[D] The policy table's `source`** is the UDS socket's path for a local
  connection and the peer's IP (no port) for TCP — the address a rule can name;
  the cooldown is per source — and it ends: `auth.failure_cooldown_ms` after
  `auth.failure_threshold` consecutive failures, then the source starts over.
- **[S] The identity map** (SPEC-02 §12.29): `[uds]` keys are a uid (every
  process of that user) or a `uid:pid` (that process; it wins), `[certs]`
  keys a certificate's CN or SAN URI; values are subjects.
- **[S] STARTTLS** (§12.25, §12.31): after PARAMS, only on a TCP listener
  that granted the capability `STARTTLS(7)`, only to a client that asked
  for it in HELLO; never on UDS, never twice, never after AUTH — each
  refusal is `CAPABILITY_MISMATCH`. The server answers nothing; the TLS
  handshake follows the frame. A client that asked and was not granted
  closes instead of authenticating in plaintext.
- **[S] Channel binding** (§4, §12.31): `scram_sha_256_plus` takes only a
  client whose gs2 flag is `p=tls-server-end-point`, on a connection under
  STARTTLS; without TLS the flag is refused under any rule.
- **[S] PROXY v2 before HELLO** (§12.20, §12.31): with
  `network.proxy_protocol` the header is the TCP connection's first bytes
  and the address it names (no port) is the source — for the policy table
  and the cooldown; without it the listener peeks the first bytes and
  closes at once on the signature, logging `PROXY_V2_UNEXPECTED`.
- **[D] TLS on blocking sockets** (T-402): the connection takes one socket
  read's worth at a time — rustls consumes 4 096 bytes per `read_tls`, the
  rest of the read is fed after it; what the connection holds (decrypted
  plaintext, the peer's close) is read without polling the socket; every
  write is pumped to the socket at once (`write_all` does not flush); the
  handshake has the keepalive budget; a completed session ends with
  `close_notify`. A client certificate's identities are its common names,
  then its SAN URIs — the first the identity map knows names the subject.
- **[D] The frame bound is checked on the header**: an over-bound frame is
  refused `FRAME_TOO_LARGE` without reading its body; a truncated body ends the
  connection, and the journal keeps exactly what was committed before.
- **[S] The registries (SPEC-02 §12.22–§12.23):** every wire tag, code and the
  inline value codec's type byte is the spec's, pinned by one golden test;
  journal byte layouts are code-owned with golden files. Tag numbers are scoped
  per frame type; outside §12.19's seven shares no two families share a number.
  `0x0100` and up are reserved pools for the features named in §12.23.
- **[S] Credit (§6, §12.19, §12.23)**: READY grants `{credit (u32), credit_bytes
  (u64)}` — both required wherever credit is granted or renewed; every frame the
  server sends — replies, events, its own PINGs — consumes it; a reply that does
  not fit waits in order and the command behind it is committed all the same;
  WINDOW_UPDATE adds to it.
- **[S] CANCEL** with another session's secret is ignored and logged on the
  security channel (no reply, no secret in the log); with the right secret it is
  acknowledged — nothing of this slice is in flight beyond the frame being
  answered.
- **[S] Watches (§9, §12.21)**: the kernel thread fills each subscriber's own
  queue after every committed unit, at subscription, at a renewal and at a
  resume — whole units, in order. The queue's room is the subscriber's credit: a
  unit that does not fit STALLS the watch (its place is kept, nothing dropped)
  until credit comes; only when the kernel's cache no longer holds that place
  (`Kernel::watch_cache_floor`) is the subscriber told `RESUME_EXPIRED`, the
  watch named. `WATCH_SUB` without `min_epoch` starts at the current epoch
  (history is not news); with `min_epoch = e` it redelivers everything strictly
  after `e` from the cache, at once — an `e` below the floor is refused. `kinds`
  is a u64 bitmask (`1 << kind`, 0 = every kind); the events of one unit share
  its epoch. `EVENT` carries `{watch_id, epoch, kind, node, transition?,
  enabled?}` and its references (SPEC-02 §12.34, DEC-34 and DEC-35; T-410): flat optional
  tags `0x0180–0x018C` — `from`/`to`/`by_subject`/`actor_class`/`cause` on a state event,
  `attr` on an attribute event, `what`/`type`/`parent`/`other` on a structure event,
  `missing` on a disabling, `on_deadline` and `armed` on a deadline's action,
  `cancel_siblings` on a guard's firing. **Pinned where the event is emitted** (the owner's law, DEC-34): what the
  emission point knows — the unit's own records and the state there — is carried, what it
  does not know is absent, and a later lookup is never equivalent. A node's initial state
  carries no cause (it is the creation, which the unit's `node_added` says); an event is a
  real flip, so a transition disabled from a node's birth is no event. `delta` (`0x0078`)
  stays reserved, never written.
- **[S] The TLS stream is the wire crate's, both ways** (§3, §12.25; T-402 in `latticedb`,
  moved for T-405): `lattice_wire::tls::{TlsMaterial, ClientMaterial, TlsStream}` —
  `TlsStream::accept` is the listener's side, `TlsStream::connect` the pooler's towards
  its upstream; the handshake completes inside its budget (a timed read under it), the
  socket is blocking after it, and a record with no plaintext for us reads as "nothing
  yet". `latticedb::tls` re-exports it.
- **[S] The pooler's resumption credential** (§4, §12.38, DEC-38 — BL-04 in v1; T-405):
  `pooler_token` is an auth method like any other. The credential is the **host's** signed
  statement that a subject authenticated until T, bound (SHA-256 of its DER) to the
  certificate of the proxy that presents it; the pooler asserts nothing and relays it. It
  is issued in READY (`0x0026`) only against a verified client certificate and only where
  a policy rule admits the method; every fault of it is the one `AUTH_FAILED`, counted
  towards the cooldown. RESUME is unchanged — after AUTH, by the session's subject — and
  the subject *did* authenticate: by the host's own statement. The policy never keys on
  the method attempted, so a listener serving clients and poolers tells them apart by
  source (the pooler's address). A resume the server refuses ends the client's connection.
- **[S] A policy rule admits methods, a list** (§4, §12.40 — DEC-40; T-405b): `method` is one
  name or several; the rule's scope bound applies to each. First match stands **within a
  method**: among the rules matching a connection's five keys, the first that admits the
  method the client attempts wins; the rest are passed over, not a refusal. Each method's
  own proof still runs, so a subject gets only what it can prove. One-method rules are as
  before. This is why a pooler needs one address (the two of §12.39 remain valid).
- **[S] The pooler's connection** (§12.28, §12.38, §12.39; T-405): one thread polls both
  sockets and forwards every frame verbatim with four edits — PARAMS loses `STARTTLS`,
  AUTH lets `scram_sha_256` cross and refuses the rest by name, READY's credential is
  kept, RESUME and CANCEL are rewritten once the Host's token and secret have moved
  past the client's. The upstream leg speaks the wire as a client does: HELLO in
  plaintext, PARAMS, STARTTLS — there is no implicit TLS on the Host's listener. Two
  addresses (before §12.40): the Host's policy admitted one method a connection class,
  so the pooler's own resume connections came from `upstream.resume_local_address` and
  every other from the clients' address; since §12.40 one address with a rule admitting
  both methods is the way, and `resume_local_address` is optional. A lost upstream is replaced at once; a client with two
  keepalives unanswered is not resumed (one in flight is not silence); a refused
  resume ends the client's connection. **A frame already in hand is taken before the
  socket is read for more, and a frame only begun is not pending** — the loop's one
  law, learned twice (§11).
- **[S] `TCP_NODELAY`, both ends** (§5, DEC-36; ED-69): a reply and the frames behind
  it go out back to back — Nagle would hold the second for the client's delayed ACK, 40.9 ms
  a pair, measured. The listener sets it on every TCP connection it accepts (the same
  socket carries STARTTLS); a client sets it on every connection it opens.
- **[S] A client's PONG is taken** (§5: PING/PONG both directions; ED-68): answered with
  nothing. The keepalive measures silence — any frame from the client clears the misses;
  the server does not check the nonce.
- **[S] RESUME (§5, §12.23):** a connection that ends without BYE leaves its
  session resumable by its token for the TTL — its watches, its open txn, its
  place under the cap. The reconnect sends `RESUME {token}` between PARAMS and
  AUTH; the server evaluates it after AUTH: the token must be one it still
  holds, offered by its own subject over the same transport. Then the session is
  reattached — the same id, a fresh secret, a fresh single-use token, the
  watches rewound to what the connection SENT (a unit that was cut comes again,
  whole) — or, for any other offer, the same `RESUME_EXPIRED` byte for byte and
  a fresh session. Without the RESUME capability no token is issued.
- **[D] A node reference on the wire is `u32` LE**; `LINK`'s kind is one byte;
  an edge id is `u64`; the inline value codec is `1` bool, `2` i64, `3` f64,
  `5` string (`10` reserved for enum) — anything else is `INVALID_KEY`.
- **[S] Session tasks are threads** until a profile's session target or QUIC
  requires a runtime — then the model is a value of the host configuration
  (SPEC-02 §12.24, amending §12.8). The kernel thread wakes an idle
  connection's pipe the moment it pushes events for it: no request of the
  client's and no keepalive tick is needed for delivery.
- **[D] A frame, once begun, is never cut by a keepalive tick.** It has the
  keepalive budget — interval × misses — to complete; past it the connection
  ends and nothing else was sent. The wake is heeded at frame boundaries only.
  (The first slice dropped a partial read at the tick and read the rest as a
  new frame — a desync for any client that paused inside a frame; ED-50.)
- **[S] The Host serves several databases** — one kernel thread each, its
  journal, its sequencer, its sessions — and HELLO's key picks one (ARCH §4);
  the policy table and the session cap are the Host's.
- **[S] A failed command ends the explicit txn, and it stays ended until the
  session ends it by name** (SPEC-02 §12.30, revised by DEC-53): the rule is
  the KERNEL's — one rule at every reach distance. Any refusal while the
  session's txn is open — a denied command, a failed plan, the record limit,
  a command that never joins one — ends it; the session's next command, a
  `begin_txn` and a `commit_txn` are refused `NO_OPEN_TXN` (the commit's
  refusal ends it: "nothing was committed"); `rollback_txn` is acknowledged
  and ends it; another session is untouched, and two sessions may each hold
  a failed txn ended at once. On the wire the listener adds the request's
  number to the hint, and a frame the kernel never reads ends the txn
  through `Kernel::fail_txn`. Nothing of the refused commands reaches the
  journal.
- **[S] A decision is not a writer** (SPEC-02 §12.57, DEC-55; SPEC-03 §9.12a):
  a denial stays journaled as a unit of one `AUTHZ` (P9, D6, WPT-7.5 and
  SGT-14.1 unchanged), keeping the LSN gap-free, while the **conflict clock**
  (`write_seq`) counts only units that change state — a unit made of `AUTHZ`
  records alone does not advance it, live and replay alike, with no
  per-session logic in the check. A refusal ends only the refusing session's
  own txn (ED-95 / DEC-53); `REVOKE` changes state and still conflicts
  (SGT-14.3).
- **[S] The hot-reloadable class** (§10, WPT-10.6) — keepalive interval and
  misses, the credit a new session's READY grants — applies at once through
  `ServeHandle::reload`; `max_frame` and the rest wait for a restart. The
  Host process has no trigger for it yet (ED-52: the admin plane's).
- **[D] The Host clock's call** (`ServeHandle::advance_time`) crosses the
  database's own queue; journal time moves under the Host's subject `host`,
  and a tick that fired deadlines is a committed unit like any other — its
  events reach the watches at once. `latticedb serve` runs one clock loop per
  database on `engine.timer_wheel_tick_ms`; SIGINT or SIGTERM stop it
  cleanly. **The Host is a journal author** (found 2026-12-09, on T-514's
  binary distance): every tick commits an `ADVANCE_TIME` unit, three LSNs
  a one, so a running Host's LSNs are not a library caller's for the same
  commands — WPT-1.1's LSN identity is the command units', each moved by
  what the Host's own took (`init_serve`, `workload::same_commands`). By
  DEC-56 (SPEC-02 §12.58; SQ-82), a quiet `ADVANCE_TIME` tick that pops zero
  timers from the wheel does not advance the conflict clock (`write_seq`),
  live and replay alike (moving an untouched open scratch's `logical_us`
  with the live one, while a scratch with staged records keeps its planning
  instant so `apply_journaled` can never poison at commit); a tick that
  fires a deadline or elapses any timer still conflicts (`ORDER_CONFLICT`).
  The Host directory must be a Host before the auth files go into it
  (the registry's law, §4); their relative paths resolve against it.
- **[S] The admin plane's listener** (§11, §12.41 — DEC-41; T-401):
  `network.listen_admin` — empty in every profile, so none; an address starts
  one TCP listener, TLS at origin with a client certificate mandatory (the
  data plane's own `auth.tls_*` material), HTTP/2 only, on
  `resources.admin_threads` tokio workers inside `lattice-admin`. Tokio lives
  there and in the tests that drive it, in no kernel crate: a workspace test
  walks every kernel crate's dependencies and fails on a runtime.
- **[S] The admin rule** (§4, §12.41): a policy rule on listener `admin` names
  `database = "any"` and `client_cert` only — refused at load otherwise, as is
  a rule whose `listener` is not `uds`, `tcp`, `admin` or `any`. A verified
  certificate names a subject through the identity map and is admitted only by
  a rule that names listener `admin`: a rule on `any` listener stays on the
  data plane. The connection stands at `verify_full`; the rule's scope bound
  travels with it. A TLS 1.3 client's handshake completes from its own side
  before the listener's verdict — the refusal is an alert at its first byte,
  and no call of it is served.
- **[D] Every admin call crosses the kernel thread's queue** (`Request::Admin`),
  as a wire request does; the standing and the counters are read in the kernel
  thread itself. A full queue or a thread that does not answer in the
  listener's keepalive budget is `UNAVAILABLE`, by name.
- **[D] What `Health` reports** (§12.41): the last LSN; the compaction state is
  the MANIFEST's standing — generation, snapshot id, parts, the last LSN the
  checkpoint folded in (a fresh database stands at its first, empty snapshot:
  no LSN folded in, no parts) — and the automatic checkpoints run and failed
  since open; the journal lag is the journal beyond the last checkpoint, in
  bytes and in LSNs: what a recovery would replay.
- **[S] The wrong plane** (WPT-1.2 — `WRONG_PLANE 0x031B`, DEC-41): the HTTP/2
  client preface on a data-plane listener is answered by the wire's ERROR with
  that code, and the connection ends before any AUTH could be read; a wire
  HELLO on the admin listener gets the same frame on that listener's TLS,
  echoing the request's id, and nothing of it reaches HTTP/2. No execution
  crosses either way.
- **[D] Metrics over the admin plane** (§11, §12.41): `Metrics.Scrape` and a
  plain `GET /metrics` serve the same Prometheus text, every sample labeled
  `database="<key>"`; one database failing fails a scrape whole. Memory arenas
  are exposed nowhere until the allocator is wired (ED-70) — no number is
  invented; lock contention reads zero on the wire path, whose only executor
  is the kernel thread (the lock table is the library handle's).
- **[S] `SchemaAdmin.PlanSchemaTxn` is the wire's dry run, checks included**
  (§4, §8, §12.18, §12.33, §12.41): `ops` as `SCHEMA_TXN` carries them, the
  wire's own decoder, the kernel's `schema_plan_as`. The admin rule's `scope`
  bound is a **ceiling** like any session's; the catalog's grant of
  `administer` at the database is the **right** — an operator grants it out
  of band, as for any subject. A subject the rule admits without the grant is
  refused by the kernel (`PERMISSION_DENIED`), and the refusal is journaled:
  an `Authz` record with `administer` missing. The allowed dry run writes
  nothing; its answer equals the wire's `SCHEMA_PLAN`, per op and epoch.
- **[D] The two control actions are the Host's** (§12.41):
  `ReloadPolicyTable` and `Storage.TriggerCompaction` need `administer` in
  the admin rule's bound — checked by the Host, never by the kernel — and a
  refused caller runs nothing. A policy table that does not load is refused
  by its text and the one in force stays; a loaded one reaches new
  connections only. `ListSubjects` names the maps' values (password,
    certificate, peer credentials). Every call is logged on the `admin`
    channel, allowed and denied alike.
- **[S] A backup is an export directory** (§12.28, §12.42 — DEC-42; T-407):
  one checkpoint, then the database's live file set — the MANIFEST, the
  snapshot with its sidecar, every part the MANIFEST lists, every journal
  segment — beside `EXPORT`, their lengths and CRC32Cs. `Kernel::export` is
  the database's one writer's; a destination that holds anything is refused
  **before** the checkpoint. Nothing else leaves: not `LOCK`,
  `MANIFEST.prev`, a superseded file, `journal/quarantine/`.
- **[S] A restore proves the export before the Host knows it** (§12.42):
  `Host::import_database` verifies it whole — the list's CRC, every file,
  nothing unlisted — copies it, opens the copy once under SPEC-03 §8 and
  finds it to be what `EXPORT` says, and registers it **only then**. The
  database keeps the export's own id. A key registered with another id, an
  id another key holds, a key whose directory is there: each refused — a
  restore never replaces a database. The CLI then replays the restored
  database twice, as `verify` does.
- **[D] SFT-6.3 has two halves** (§12.42 (5)): the export's — the segments
  the checkpoints sealed, present and importable; the restore verified —
  is T-407's; the retention's — the kernel retiring sealed segments at a
  checkpoint by `audit_retain` — needs ED-16's horizon and is T-503's.
- **[S] An audit export is the `security` channel as JSON Lines** (§12.28,
  §12.42; ARCHITECTURE §12.1): a versioned header carrying the record count
  and a SHA-256 over the canonical record lines, then one canonical line per
  event — `timestamp`, `level`, `event` and the event's fields; never
  `target`, never `message`. The source is the Host's JSON log as files,
  oldest first; a line that is not a JSON object refuses the export by file
  and line. `audit export` writes one, to a destination that does not
  exist; `audit verify` reads one back — count, digest, form, bounds.
- **[D] The no-secrets law is structural at an audit export** (§12.42 (4)):
  a record with a field named as ARCHITECTURE §12.1's secrets are is
  refused — at the export and at the import alike — by event and field. The
  names are `audit::SECRET_FIELDS`; a name added is a decision.

**Channel binding is negotiated by the offer — DEC-52 (SPEC-02 §4).**

- **[S]** Nothing advertises `scram_plus`. Under TLS, unless the caller disabled
  binding, the client offers `scram_sha_256_plus` (`p=tls-server-end-point`);
  without TLS, or disabled, `scram_sha_256`.
- **[S]** The host completes the exchange offered or refuses it by name:
  `CAPABILITY_MISMATCH` with the hint `SCRAM-SHA-256-PLUS`, apart from
  `AUTH_FAILED`. A plain-only rule takes a bound exchange; a bound-only rule
  takes nothing else. The host cannot choose plain inside a bound exchange.
- **[S]** `require` aborts on that refusal. Otherwise one plain attempt follows
  on a new connection, under a verified TLS peer only; under `tls = require`
  the client aborts. The session says whether it is bound.
- **[S]** The caller states a policy — `require`, `disable`, or nothing — never
  a guess. The host's decision and AUTH frames name the variant that ran.

**A fault close is graceful — DEC-51 (SPEC-02 §4).**

- **[S]** After an ERROR that ends the session the listener half-closes its
  writing side — under TLS `close_notify` first — and reads and discards
  whatever the peer still sends, until the peer closes or the keepalive budget
  (`keepalive_interval_ms` × `keepalive_misses`) ends.
- **[S]** A peer that reads always reads the ERROR that ended its session,
  then the end of the stream: never a reset first — neither for a frame
  refused from its header alone nor for commands pipelined behind a fault.
- **[S]** The silent close of a PROXY v2 header on a listener without the
  flag closes at once: nothing was sent, there is nothing to protect.
- **[S]** No parameter was added: the budget is the keepalive's.

**The operator verbs and the database lifecycle over the wire — DEC-44 (SPEC-02 §12.54).**

- **[S]** One family, the operator block `0x60–0x6F`: `STATUS · CHECKPOINT ·
  ADVANCE_TIME · REINDEX · DATABASE_LIST · DATABASE_STATUS · DATABASE_CREATE ·
  DATABASE_DROP`, each a request with `request_id`, answered by ACK or ERROR.
  Their tags are one block, `0x0190–0x01AE`, scoped per frame type; PARAMS
  gains `server_version`. Additive types come by a minor version: the
  protocol is **1.1** — a host takes a lower or an equal minor only.
- **[S]** `status`: any authenticated session. The rest: `administer` in the
  session's ceiling AND the catalog's grant at its database — the ceiling is
  not the right. A refusal is `FORBIDDEN`, naming `administer`, and is
  journaled as a denied read is (an `AUTHZ` unit of one); an allow writes
  nothing.
- **[D]** The four kernel verbs go through the database's kernel queue.
  STATUS asks no scope. CHECKPOINT and REINDEX are no command:
  `Kernel::authorize_admin` is their gate. ADVANCE_TIME is `Command::AdvanceTime`
  and passes `execute`'s own gate for commands — the same check, `administer` at the
  database — journaled as every command is: a deny as a unit of its own, an allow's
  record closing the word's unit (SPEC-03 §9.12a). *Status (2026-12-10, T-515):*
  STATUS, ADVANCE_TIME, CHECKPOINT and REINDEX answer over the wire.
- **[S] The lifecycle verbs are the Host's — DEC-54 (SPEC-02 §12.56), done
  2026-12-11 (T-515's last step).** Authorized through the session's
  database, at the kernel's own gate — `administer` in the ceiling AND the
  catalog's grant; a deny is journaled as a denied read's, an allow writes
  nothing — and then run by the Host the listener was started with
  (`Lifecycle`); a listener without one refuses them `INTERNAL`, by name,
  after the gate. A request without the `key` its frame carries is refused
  `INVALID_KEY` before any gate.
  - **[S]** `path` is the registry's: relative to the Host directory, in
    LIST, STATUS and CREATE alike.
  - **[S] CREATE makes a database born owned**: the Host, as the trusted
    host, makes the first grant — the role `owner` with every scope,
    granted to the creating session's subject on the whole database —
    between the create and the register (the two units `init` writes). It
    is served at once, whatever `--database` narrowed at start: a kernel
    thread, and a clock loop with it. The embedded `database create` makes
    no grant — the tool is the trusted host itself — and embedded `create`
    and `import` report `served: "when the Host next starts"`. When a client
    asks `HELLO` for a registered database the running Host is not serving,
    the Host refuses `NOT_FOUND` by name (`registered, not served; restart
    the Host to serve it`, or `its directory is missing` when absent) and
    logs `host.database_unserved` (T-527; BACKLOG ED-52 — target 1B, the
    registry's atomic write as the trigger, deferred to the admin-plane
    reload task).
  - **[S] DROP of a database the Host serves**: the Host is its writer and
    steps aside — the kernel is closed first, the writer lock with it, its
    clock loop ended — and the embedded `database drop` runs as it is. Not
    under a session: a database with a connected session open on it is
    refused `IN_USE` (`0x031C`) naming how many — the asking session's own
    database, always. A session whose connection ended holds nothing. A
    registered entry with no directory unregisters. A drop refused after
    the kernel closed (another writer in the instant it was unlocked)
    serves the database again; one that unregisters and cannot remove the
    directory leaves what the embedded leaves — the entry gone, the
    directory there, visible.
  - **[D]** The session check and the end are one step on the kernel
    thread: no session opens between them. A connection that picked the
    database just before is answered `NOT_FOUND` by name, never closed
    without a word.
  - **[S] A `u32` of the block — and of DEC-45's tags — is four bytes**,
    as every `u32` tag on the wire; eight do not decode (§11 has the
    guess). `present` and `dropped` are 0 or 1.
- **[S]** A client sends an operator frame only to a host whose PARAMS say minor 1
  or later: `lattice-client` refuses it before a frame leaves
  (`ClientError::Minor`).
- **[O]** Not over the wire, by design: `verify`, export/import,
  `rebuild-from-snapshot`, `user *`, `audit *` — files'.

**The reply fields the wire did not carry — DEC-45 (SPEC-02 §12.55).**

- **[S]** Additive tags at the end of ACKs: ROW_APPEND's `first_k` and
  `count` (`0x0095`, `0x0096`) — the first key written and how many rows,
  the kernel's own `Reply::Rows`; ACTION's `from`, `spawned`, `cancelled`
  (`0x0097–0x0099`) — a cancelled entry is `{node, reason}`, the engine's
  own string (`0x009B` is `reason`: corrected 2026-12-10 on the evidence
  of the first listener test, §11); NODE_READ's `epoch` (`0x00BC`). A
  reader that does not know a tag never reads it; one of a pair alone is
  malformed, never "none".
- **[S]** Arrow, additive at the END: a snapshot's nodes batch gains
  `epoch`, its edges batch `kind_id`; a column page gains `lsn`; a
  `shared_key` page gains one `lsn` column per selected attribute
  (`<attr>.lsn`: a dot no attribute key can carry); a snapshot's frame
  carries five streams from 1.1 — the three of §12.32 (e), then `cell_lsns`
  and `vector_spans` (long, keyed by `node_id`).
- **[S]** `ACTION`'s `payload` (SPEC-02 §12.22 tag `0x0052`, inline value
  codec) crosses the wire and is decoded by `serve.rs`, carried by
  `lattice-client` (`Request::Action { payload }`) and sent by
  `latticedb-cli --connect … action --payload …` (T-516).

## 8b. The client's door — the connection string (T-513) [S]

Every statement here is SPEC-02 §12.43 (DEC-43), restated; the readings R6 of
TASKS.md left open were decided by the lead agent under AGENTS rule 14 and are
reported to the owner — they are not guesses left in code.

- **[S]** One string names a database: `latticedb://[user@][host][:port][/database][?key=value…]`
  or `key=value` words. The keys: `host`, `port`, `dbname`, `user`, `tls`,
  `tls_ca`, `tls_cert`, `tls_key`, `connect_timeout_ms`, and `password` — the
  library's; the tool takes no password from its command line.
- **[S]** The userinfo is the user alone; a password is the `password` key.
- **[S]** A Unix socket is `host=<path>`; a host with no `/` is TCP. No port has
  a default. No host named means the layout's socket (DEC-49 D8).
- **[S]** `tls` is `disable`, `require`, `verify_ca` or `verify_full` — no
  `prefer`. A Unix socket carries no TLS. A TCP host has no default `tls`: a
  string that names one and says none is refused by name.
- **[S]** Every malformed string is refused by name; a connection prints back
  canonically and reads back to itself.
- **[S]** `--connect`, else `LATTICEDB_URL`, is read before any command; a
  password in the string is refused and the three other places are named.
  In client mode (T-516), `latticedb-cli` connects through `lattice-client`
  using `--password-file` / `LATTICEDB_PASSWORD_FILE` / `LATTICEDB_PASSWORD`
  / tty prompt (SCRAM / SCRAM-PLUS), `tls_cert`+`tls_key` (`client_cert`),
  or Unix peer credentials (`uds_peer`), refuses embedded-only flags and
  file-only verbs (`verify`, `user *`, `audit *`, `database
  export|import|rebuild-from-snapshot`) by name, and runs every wire verb
  with text and JSON parity.

## 9. Words with exactly one meaning

key axis (= KeyType axis, the node's single `k`) · cell · aligned cells (several vectors
at one `k`) · row append · point append · absent cell · table_set · scalar_set · part
(one attribute's cells) · run (one node's cells within a part) · cursor (a composed
kernel pipeline over batches) · kernel (one operator of the closed set) · index kind (how
a cursor picks what it reads) · epoch (per-node counter OR global marker — say which) ·
LSN · staging (cells written since the last checkpoint).

**Not model terms:** table, row, column, primary key — analogies for `k` only; `record`
means a RecordType attribute, never "several values together".

## 10. Open concepts — never implement these as settled

The decision queue at the top of BACKLOG's "Spec questions" section lists every open
decision with its status. Rows marked DECIDED are law from their decision date on, even
where the implementation is still scheduled (DEC-06: `required` / `default` /
`write_scope` / `payload_type` — T-317, T-318).

Decided 2026-11-29 with the T-316 re-read, implementation T-316 / T-322: the checkpoint
policy and the config home of the kernel limits (SPEC-03 §9.13); the default codec chain
with zstd on (SPEC-03 §9.14); who creates subjects and the secrets-file form (SPEC-02
§12.15); the CLI's verbs, script mode and output forms — its textual grammar is
code-owned, golden-tested (SPEC-02 §12.16; BACKLOG SQ-55).

## 10a. Sharding vocabulary (M6, planned — `docs/SHARDING.md`)

Not in v1; words only, so they are not guessed later. **Shard** = a cut in the
composition forest (a whole graph is the cut above its root). **Shard group** = one
journal + sequencer + replica set. **Segment** = one node of a chain of sibling nodes of
the same type that share a KeyType; a logical sequence split because a node has one key
axis and never a second. **Horizontal sharding** = segments on several shard groups.
**Vertical sharding** = attribute groups (attribute sets, or co-keyed node types) on
several shard groups. **Domain sharding** = a graph placed on a shard group by role
(OLTP graph vs a derived OLAP graph).

## 11. Guess audit — so it is not repeated

Concepts implemented or described from their NAME instead of from the contract:

| Where | The guess | Why it was wrong | Corrected |
|---|---|---|---|
| T-313 row append | next `k` computed per **table set** | the counter is per **node** — one axis (§3) | fixed; test `one_key_axis_per_node_spans_every_table_set`; ED-29 |
| T-314 selector | `shared_key` = "nodes whose scalar attribute equals a value" | `shared_key` selects the vectors sharing a node key (§5) | removed from the kernel; SQ-13 rewritten; delivered by T-315 as `Read::SharedCursorOpen` (parameters SPEC-02 §12.12) |
| T-314 model doc | described the node as "a table" | the contract uses the relational words only as an analogy for `k` (§3) | wording corrected 2026-11-28 (owner) |
| T-308 wire codec | `SharedKey { key: String }` — a node-set selector with one string | same misreading, one layer up | ED-30; T-319 re-points the wire onto the kernel |
| T-202 engine | a record field's position = the digits at the end of its key | the spec: position = declaration order | SQ-17 |
| T-313 vectors | first vector `k` = 0, chosen silently | not pinned by the contract | pinned as the right value: DEC-03 |
| T-314 queue | advised first vector `k` = 1 | SPEC-03 §9.1 puts a vector's first element at k = 0 | corrected before any code followed it |
| T-205 engine | an `on_deadline` transition was fired through the derived path's ACTOR gate — only engine-armed transitions could be its target | SPEC-01 §9: the engine fires the `on_deadline` transition, whatever its actors | fixed in T-317: `Machine::apply_journaled` routes engine authors to `fire_engine` (no gate); test `the_engine_fires_an_on_deadline_transition_whatever_actors_it_declares`; ED-38 |
| T-205 engine | `advance_time` fired the deadlines of deleted nodes too (nothing cancelled a node's timers) | a timer lives from entering a state; a dead node is in no state (§9) | fixed in T-317: `DEL_VERTEX` cancels the node's timers; test `a_deleted_node_s_timers_die_with_it`; ED-38 |
| T-205 wheel | one index slot per (node, transition) — a transition with BOTH a lag and a deadline could not arm the second | SPEC-01 §9: `timing: {lag_ms?, deadline_ms?, on_deadline?}` — both may be present | fixed in T-317: `TimerClass` in the index; test `a_transition_may_carry_both_a_lag_and_a_deadline`; ED-38 |
| T-204/T-205 engine | an engine-fired transition executes no effects — state motion only | never written down: SPEC-01 §9 defines effects on the transition, not on who fires it | DEC-11: effects apply to every firing; fixed in T-324 (`fire_engine` = the invocation's check minus the actor gate + the same apply); tests `dec_11_*` |
| T-315 propagation | a guard on a τ whose lag had not elapsed was raised as a propagation error — a kernel invariant, so the link poisoned the database | DEC-10: an armed guard blocked at arming waits; the lag is one more block, and its elapsing is an evaluation point | fixed in T-317 (DEC-12, ED-39); test `a_guard_fired_transition_respects_its_lag_and_fires_when_the_lag_elapses` |
| T-514 WPT-1.1 | "the same journal LSN sequence" read as holding against a running Host | the Host is a journal author: its clock commits an `ADVANCE_TIME` unit every tick (SPEC-03 §9.12), three LSNs a one | `init_serve`'s `the_server_binary_is_driven_by_the_client_crate` asserts the exact relation — the same units, each moved by the Host's own; MODEL §8a says it |
| T-319 listener | `trust` as the UDS method — "the host vouches for its subject" | SPEC-02 §4: `trust` is library mode only; UDS is `uds_peer` | fixed before the slice landed; `SO_PEERCRED` → the host map |
| T-319 listener | a CANCEL with a wrong secret answered `AUTH_FAILED` | §5: another session's secret is ignored + security log | fixed; `security.cancel_secret_mismatch`, no reply |
| T-319 listener | node ids read as `u64`; `min_epoch = 0` read as "from the journal's start"; "strictly epoch-ordered" read as strictly increasing LSNs | the wire crate reads `u32`; absent means now; a unit's events share its epoch | fixed; one test pins each |
| T-319 listener | a watch registered behind the current epoch got its backlog at the next commit | §12.21: the cache serves `min_epoch` at subscription | fixed; fan-out runs at subscribe |
| T-303 engine | the SCRAM path matched the policy with `TlsState::Any` | §4: `tls_state` is part of the rule | fixed in T-319: the engine takes the connection's state |
| T-319 listener | SQ-65 built threads without re-reading §12.8 (tokio, confirmed 2026-11-27) | rule 10: the contract is re-read before every task | surfaced to the owner; §12.24 amends §12.8 |
| T-319 listener | the listener defined its own watch tags, AUTH/reply/grant tags overlapping other families; `read_codes` / `watch_codes` were a second error registry colliding on six numbers | one registry per kind (§7, §12.19); §12.11/§12.18: no code outside the registry | fixed: §12.22–§12.23, `registry_golden` |
| T-319 listener | a full window read as "fallen behind" — the subscriber was told `RESUME_EXPIRED` at once | §12.21: it stalls, told only when the cache no longer holds its place | fixed; `Kernel::watch_cache_floor` decides |
| T-319 listener | "behind the cache" tested as `cursor + 1 < oldest held` | LSN gaps between units are normal (AUTHZ records take LSNs) — every fresh watch was "lost" | fixed: the cache floor |
| T-319 listener | a resumed watch rewound only what had been sent; one that sent nothing kept its queued cursor | nothing sent means nothing delivered | fixed: rewind to the watch's start |
| T-319 listener | the delivery record was dropped on an error exit; the Renew was fire-and-forget | a crash is the case resume exists for; the connection drained before the kernel released the stalled units | fixed (found by mutations); Renew is a round trip |
| T-319 listener | the RESUME frame's place after AUTH would have made the server wait for it | READY follows AUTH directly; the only placement is between PARAMS and AUTH, evaluated after AUTH | §12.23 |
| CI | the workflow file was written and never parsed — the tag job's YAML scalar was invalid for two days, every push red | rule 2 applies to the workflow as to any code | fixed: `latticedb` ci_workflow parses it and `sh -n`s every `run` (ED-48) |
| T-109 manifest | "unlinked after the reader-grace window" with a window of zero read as "after a whole second" — a file's presence depended on how long a run took | P8: with no window nothing on disk may depend on the clock; a timed grace is wall-clock by design | fixed: `past_grace` (ED-49) |
| T-506 fallback | `MANIFEST.prev` was kept as the fallback, but the previous snapshot's life was the clock accident above — the fallback served a fast run and not a slow one, and its sidecar went at once | SPEC-03 §3 and §8 read together: the generation `MANIFEST.prev` names is kept whole until the next swap | fixed: `manifest::retained_generations` (§9.12c) — found when ED-49's fix broke SFT-8.3 in CI |
| process | a fix was pushed after running only the two test files it touched; CI found the break it caused in a third (SFT-8.3) | the testing law: the whole suite before every push, the more so for a fix in a shared path | the whole workspace suite runs before each commit from here on |
| T-319 listener | a read that timed out mid-frame dropped the partial bytes and the next read took the rest as a new frame — a desync for a client that paused inside a frame past the keepalive interval | a begun frame is not an idle connection; the keepalive measures time between frames | fixed: a begun frame gets the keepalive budget, a tick never cuts it (ED-50); found by the wakeup's own test |
| T-319 fan-out | a unit the 64-event page cut in two was advanced past on its first half; the rest of its events were skipped forever | a committed unit is read whole or not at all | fixed in T-320's WPT-6.2: the page grows until the unit is whole |
| T-320 tests | three socket tests failed under load and looked like server faults | all three were the tests': subscribers racing the writers' first commits, a foreground client that never renewed its credit (64 frames = READY's grant, the law), a fixed session number under concurrency | fixed in the harness: subscribe before writing, renew as consumed, no fixed ids; the fan-out bug above was the one real fault |
| T-302 wire doc | STARTTLS drawn between HELLO and PARAMS, from §3's sketch | DEC-25 (approved 2026-12-01) places it after PARAMS, granted by a capability; §3's drawing and MANIFEST §6 were stale | DEC-31 (a), confirmed by the owner 2026-12-02; the drawing now shows the order (§12.31 (c)); `STARTTLS(7)` |
| T-303 engine | a rule's `tls_state` matched the connection's exactly | a stricter connection failed a weaker rule: `require` refused a client with a certificate | DEC-31 (b): `any` asks nothing, `none` is plaintext only, the rest are minimums |
| T-402 listener | fed rustls one socket read per `read_tls` and dropped the rest; polled the socket before reading plaintext the connection already held; relied on `write_all` to flush | rustls takes 4 096 bytes at a time; decrypted plaintext lives in the connection, not on the socket; `write_all` never flushes | found by the live tests (8 KiB stalled to the keepalive, 20 KiB ended `BadRecordMac`, 48 KiB answered by a PING); fixed; MODEL §8a |
| T-402 tests | a PROXY v2 header read as its 12-byte signature | the v2 header is 16 bytes: the signature, the version/command, the family, the length | WPT-3.4 live refused every header; fixed |
| T-402 listener | `LINK`'s `aux` read as a `u64` | §12.22 pins it a `u32`: a conforming client's params read as 0, silently | read as the `u32` it is, a wrong width `INVALID_KEY` (ED-58) |
| T-319 listener | `WATCH_SUB`'s ACK carried no `request_id` | §12.19: every reply does | the ACK carries it (ED-59) |
| T-319 listener | a watch on a subtree was registered without a grant check | §12.18 b: an uncovered root is `FORBIDDEN` by name — delivery was filtered, the refusal was missing | `Kernel::authorize_watch`, journaled (ED-60) |
| T-406 arrow | edge kinds named by the byte's index into the registry list | the engine's kind bytes are 1-based (`AND = 1`): every name was one off | `edge_kind_name`: `EDGE_KINDS[kind - 1]`, pinned by a test |
| T-406 listener | a fetch read one page ahead into a pending frame; a CANCEL dropped it and the cursor had moved past rows the client never saw | a page must be sized to the credit there is, before it is made | the pull loop bounds each page by the credit's bytes (MODEL §5) |
| T-409 kernel | a dry run ran the catalog's plan alone | an op with a live reference (R13) or a non-conforming default (R6) was accepted by the plan and refused by the commit — the dry run did not say what the commit would | `fold_kernel_refusals` folds the kernel's checks into the plan's rows (ED-64, SPEC-02 §12.33) |
| T-409 listener | every `LINK` built without its GUARD parameters | the kernel refused each GUARD link `INVALID_KIND_PARAMS` — over the wire no guard edge could be made at all, not one without parameters (ED-57's first wording) | four tags `0x0035–0x0038` decoded into `Command::Link {guard}` |
| T-410 kernel | `action_disabled` read as "a transition whose rules do not hold" | an event is a real flip against what the node had (§6): a transition disabled from a node's birth is no event | `missing` is computed at the flip; `a_disabled_transition_names_the_rules_it_misses` says so |
| T-410 kernel | a node spawned by an action's effect had a state event and no `node_added`; the guard path had both | SPEC-04 §6: `node_added {node, type, parent}` for every creation | emitted at the engine-authored `ADD_VERTEX` record (ED-67) |
| T-410 kernel | a rewrite of the guard-firing loop dropped the cancelled sibling's action event | DEC-11: the cancellation is one action event naming the transition | restored before merge — `dec_11_a_guard_fired_transition_cancels_siblings_as_derived_state` caught it |
| T-410 tests | a deadline drawn `open → failed` in a test schema | the catalog ranks states: with that edge `fail` (`running → failed`) goes backward — refused by name | the deadline sits on `running`, beside its alternatives |
| T-410 spec | `deadline_fired {node, transition, on_deadline}` read with one transition on the wire: the armed one "is not in the record, so not on the wire" (SQ-71 as first written) | the shape names two; the owner's answer: a record carries what happened and why — the armed transition is the timer's record's field (SPEC-03 §9.15), and the event's reference `armed` | `ACTION {…, armed?}`, a tagged tail; wire `0x018D armed` |
| T-405 pooler | TLS at the origin read as implicit TLS on connect | the Host's TCP listener speaks the wire in plaintext and upgrades with STARTTLS after PARAMS (§3, §12.31): the pooler's first upstream connection got `corrupt message of type InvalidContentType` | the upstream leg does what a client does: HELLO, PARAMS, STARTTLS (§12.39) |
| T-405 pooler | a loop that marked both sides ready when either held buffered bytes | a pull is a blocking socket read: it blocked on the client's silent socket while the upstream held data | only the side with bytes is pulled |
| T-405 pooler | `pending()` counted any five buffered bytes — a frame only begun | the loop skipped `poll` for a begun frame that never completed, and the client starved behind it | pending means a whole frame is in hand |
| T-405 pooler | `pull` read the socket before extracting a frame already in the buffer | RESUME and AUTH arrive in one read; the second call waited on the socket for bytes already held | `take()` first, the socket only for what is not in hand |
| T-405 pooler | READY forgot the mapping by `client_token`, which on a fresh connection is empty | the client's offered token was never stored on the session | the offered token is the client's own until the READY makes it the Host's |
| T-405 design | one source address for the pooler | §4 admits one method a connection class: the client's SCRAM over the pooler's connection and the pooler's own `pooler_token` cannot both be admitted from one address | two addresses (§12.39); SQ-75 asks whether a rule may admit several methods |
| T-405 tests | `closes_within` used to prove a silent client's connection ended | the keepalive PINGs come first: the check is true only when the first byte is EOF | read what arrives, then the end |
| T-405 tests | a silent client's handshake cut by 40 ms × 3 of keepalive | a loaded machine's handshake needs a wider budget (WPT-5.6's own note) | 25 misses, as that test has |
| T-319 listener | a client's PONG fell to the session loop's last arm: `ERROR "unexpected frame"` | §5: PING/PONG both directions — a client answering a keepalive got a frame it never asked for, and one pairing replies in order got that ERROR as its next reply | taken, answered with nothing (ED-68); `a_pong_answering_the_keepalive_is_taken_and_leaves_nothing_on_the_stream` |
| T-319 listener | Nagle left on every accepted TCP connection | a reply and its unit's events are two small segments; the second waits for a delayed ACK — 40.9 ms a pair, measured on loopback | `TCP_NODELAY` at accept, on both ends by DEC-36 (ED-69) |
| T-410 tests | MCT-6.2's wire half was believed covered: the kernel filters the feed by grants, and a socket test showed only a refusal | the binding row says zero events from outside a granted subtree across 500 mutations — nothing showed it over a socket, and no mutant pinned the feed's filter | `mct_6_2_wire_a_granted_subtree_hears_nothing_from_outside_it`; M171 |
| T-410 mutations | a mutant on the engine's reported `to` of a cancelled sibling survived | it equals the state the node is left in, which the emission reads anyway; only `from` is the engine's alone | retired as equivalent; the mutant asks for `from` |
| T-409 mutations | three mutants (M22, M22b, M26) counted as killed while failing to compile | a compile failure is not a kill: no test ran, so three of §5's resume behaviors were uncovered — and one truly was (a watch that sent nothing) | re-pointed, a test written (ED-65); the script reports `BROKEN`, never `killed`, when no test ran |
| T-409 spec draft | DEC-33's field table written from memory: choices as `u8` codes, `form` as a `u16` | the codec carries a choice as its token (`dense`, `finalizing`, `by_state`…) and `form` as a `u64` index; `created_at_us`/`age_us` are the only wide scalars beside the counts | the table re-derived from the codec before the entry landed — a name is not a definition (AGENTS rule 11) |
| T-314 kernel | cursors were removed only by a fetch of their own session: a session that ended with cursors open kept them forever | §8: "idle cursor TTL 60 s, server-side GC" | `forget_cursors` at session end, `gc_cursors` past the TTL |
| T-401 listener | "compaction state" and "journal lag" taken as names to fill later | defined nowhere in the contract; a name is not a definition (rule 11) | DEC-41 defines both from the MANIFEST and the checkpoint counters; written here in §8a |
| T-401 listener | mTLS tested as "the client's handshake fails" — and it passes: in TLS 1.3 the client completes before the server's verdict on its certificate | the refusal is the server's alert, met at the client's first byte | the tests assert the first byte or the call; the unit test says why (DEC-41 (2)) |
| T-401 listener | the first byte was read to classify a connection and re-prepended for HTTP/2 — and the wire refusal read that copy back as part of the header: a 15 KiB wait that never ended; the WPT-1.2 test hung for the run's whole cap | one byte, two readers | the wire refusal reads the raw stream (`refuse_wire`); WPT-1.2's reads are bounded |
| T-401 tests | "no refused connection authenticated" asserted on a count over the process-wide log | tests in one binary share one process and one log; the count moved under other tests, and the admin's own certificate is an authentication too | dropped for the structural fact: each refused connection ended before AUTH (closed after the ERROR frame) |
| T-401 spec | §7's closed code list lacked `NO_OPEN_TXN 0x031A` | §12.19 and §12.23 added it to the registry; the list never followed | the list names it, and `WRONG_PLANE 0x031B` (DEC-41) |
| T-401 admin | the admin rule's `administer` taken for the right to plan a schema txn — the kernel answered `may not administer` | §4/§12.18: the rule's bound is a ceiling; an in-Database check is R11 against the catalog's grants, on every path | stated in DEC-41 and §8a: the grant is made out of band; the test makes it as an operator would |
| T-407 row | "audit export seed" read from its title as one thing | DEC-28 makes it two: the backup ("segment export → reimport verify", SFT-6.3 in its reading) and the audit export (the `security` channel as JSON Lines); `docs/MODEL.md` carried neither | DEC-42; both readings in §8a — found on the rule-10 re-read, before any code |
| T-407 row | SFT-6.3 taken as closed since T-109 | the binding row's level is integration and its target is "checkpoint with audit_retain": a storage function's unit test is not that, and the kernel never calls the function | T-407 closes the export's half at integration level; the retention half is ED-16's, T-503's (DEC-42 (5)) |
| T-407 kernel | the export's destination was checked inside the copy — after the checkpoint | a refused export had spent a checkpoint: the generation moved for nothing | `backup::check_destination` before `run_checkpoint`; `the_export_is_the_one_writer_s_…` — found by the test |
| T-407 tests | serde_json's own wording for "not JSON" pinned as an exact string | it is the library's, and it moves with the input ("expected value" for `hello`, "trailing characters" for a timestamped text line) | the file, the line and the law are pinned; the library's wording by its ends |
| T-521 F7 | "a code printed twice" read as one validator's reason (R7's `NOT_MONOTONE:`) | the mechanism is a lower layer's text carrying the code its `KernelError` names — and it doubled `CONTAINMENT` (R2) and a GUARD's unresolved reference (`ParamError`) the same way | a reason names no code, pinned per layer (`lattice-validate`, `lattice-engine`); SPEC-02 §12.47 (5) |
| T-521 F2 | the example configuration's test found an empty log and was read as a race in the test | the file writer is non-blocking and its guard sat in a static, which is never dropped: a one-shot process ended before its lines were written — 16 of 20 audit logs came out empty | `logging::flush` before a process ends; SPEC-02 §12.47 (4) |
| T-521 F1 | a vector's `k = 0` row taken as "a scalar with a hidden tail" | a vector with no cell at `k = 0` (`skip=<n>`, explicit keys) had no row at all | `GraphView.vectors` lists every vector that holds cells, §5 above |
| T-322/T-320 kernel | a failed command's txn ended in the kernel and stayed ended only by the listener's latch: through library calls the session's next command ran as auto-commit, and WPT-1.1's "identical command semantics" was read as met | the same sequence must mean the same at every reach distance (WPT-1.1); §12.30's rule was the listener's because a client pipelines, but the hazard — a write meant to be transactional running as auto-commit after an ignored error — is a library caller's too | found by T-514's three-distance comparison; DEC-53 (SPEC-02 §12.53): the kernel holds the rule (T-526) |
| T-515 kernel | "ADVANCE_TIME is already authorized with `administer` by planning" — read off the arm's `checked.scopes.push("administer")` | the arm refused EVERY grant-checked subject ("journal time is the Host's to move"): a refusal dressed as a scope, and a test pinned it — a client's ADVANCE_TIME would have been refused always, against DEC-44 | DEC-44's law in the arm itself (`state.authorize`: `administer` at the database; the Host's trusted subject is never checked); `kernel_authz::write_scope_administer_and_journal_time`; DEC-44's wording made precise |
| T-515 Host clock | the clock loop's "any error from a tick = the kernel thread is gone" read as harmless: the Host's own clock never lands behind the journal | an operator's ADVANCE_TIME ahead of the clock makes the Host's next tick `NOT_MONOTONE`: the loop STOPPED, at debug level — journal time would have stood still for the rest of the Host's life | `TickRefused::Behind { now_us }` → `JournalClock::re_anchor`; `host_serve::an_operators_advance_time_moves_journal_time_and_the_host_clock_follows` (fails in 10 s without it); ED-91 |
| T-515 wire | `GraphView::attributes` read as naming every attribute the view has | it names what the SCALAR cells hold; `vectors` counts every cell at any key — a vector with no cell at `k = 0` anywhere is in the one list's reach and not the other's | `GraphView::vector_attrs` (`lattice_tx::read`), read by `arrow::snapshot_batches`; ED-93; the regression test in `latticedb` `reads` |
| T-515 wire | ACTION's `cancelled` entries written in DEC-45 as `{node, transition}` — read off the tool's field name | the kernel answers `(node, reason)`: the engine's own string, `cancel_siblings: superseded by NodeId(3)`; the embedded tool prints only the count, so nothing had ever read an entry | the tag is `reason` (`control::tags::REASON`, `0x009B`); DEC-45 (2) corrected the same day, before release; `operator_block::an_actions_ack_carries_where_it_came_from_what_it_spawned_and_what_it_cancelled` |
| T-515 wire | the operator block's and DEC-45's `u32` fields written in EIGHT bytes and read in eight — `u64::from(x).to_le_bytes()`, the convenience of `put_u64` | DEC-44 and DEC-45 declare `(u32)`, and every other `u32` tag on the wire is four bytes (`CREDIT`, a command's `node`): a private agreement of the two halves, which a client written from the spec could not have joined — a STATUS's `database_id` was unreadable to it | four bytes both ways (`operator::put_u32`, `need_u32`), the eight-byte form refused by name; pinned by `lattice-wire`'s unit tests; SPEC-02 §12.56 (11) |
| T-515 spec | DEC-44's reply list read as right as it was written | it gave `0x01AE` to `journal_offset` AND to `dropped`; two tags cannot share a number — the registry had `0x01AD` for `journal_offset` and the golden pinned it | the text corrected, the registry's number stands; §12.56 (1) |
| T-515 listener | "DATABASE_DROP removes one by the embedded `database drop`'s own rules" read as "call it as it is" | on a served database the HOST is the writer that rule refuses: every wire DROP would have said "open in another writer" and named the Host's own pid | the Host steps aside — closes the kernel first — and the rule that stays is the one it was for: not under a session, `IN_USE`; §12.56 (6) |
| T-515 Host | "served at once" read as "attached to the listener" | a created database's catalog is empty — no role, no grant — so nobody but the trusted tool could have used it over the wire: a trap dressed as a database | born owned: the first grant to the creating session's subject, as `init`'s; §12.56 (5); `host::first_grant` |
| T-515 wire | "a database's path on the Host" read as the embedded tool's joined path | that path is wherever the tool was started from (`--dir` may be relative); the registry's is one value | the registry's path, relative to the Host directory; §12.56 (2) |
| T-322 host | `database drop` of a registered database with no directory — never read | `LOCK` was opened with `create` in a directory that is not there: an I/O error, and the entry went away by hand only | unregisters and answers dropped; ED-94; §12.56 (7) |
| T-515 listener | a connection opening on a database being dropped: the reply's ABSENCE was answered by name (`NOT_FOUND`), and read as the only way the thread is gone | one fact has two failure paths: the `send` fails once the kernel thread has dropped its receiver, the `recv` before — the send's failure closed the stream without a word, and three whole suites passed while 32 of 60 isolated runs failed | both paths through `unheard`; `serve::a_database_joins_a_running_listener_and_leaves_it`, looped alone |
| T-322/T-526 kernel | `execute_inner`'s `Verdict::Deny` arm cleared `self.txn = None` unconditionally — written assuming only the txn's owner could deny | another session's refused command silently dropped the victim's open explicit txn without entering `txns_ended` (breaking DEC-53 and WPT-5.2), causing the victim's next write to auto-commit; and `commit_unit` + replay bumped `write_seq` on `AUTHZ`-only deny units, turning any refused read or operator verb into `ORDER_CONFLICT` | removed `self.txn = None` in `Verdict::Deny`, guarded `end_failed_txn` by `self.in_txn(session)`, and skipped `write_seq` on `AUTHZ`-only units live and at replay (ED-95, SQ-83, DEC-55, T-528) |
| T-313/T-529 kernel | `plan_create_node` read `self.arrays().graph_of(p)` before `self.type_key_of(p)?` (assuming `p` was alive), and SQ-82's draft assumed every open scratch should advance `logical_us` on a quiet tick | an out-of-range parent id panicked the kernel thread (`index out of bounds`) instead of returning `NOT_FOUND` (ED-96, found by `kernel_oracle`); and advancing a staged scratch's `logical_us` while earlier commands kept `written_us`/`armed_us` at the old time would pass planning on a lag/`EpochGte` action and poison the kernel at `commit_unit` | moved `type_key_of(p)?` before `graph_of(p)` (ED-96); advance `open.scratch.logical_us` only when `open.records.is_empty()` (DEC-56, T-529) |
| T-514/T-519 client | `lattice_client::Session::poll(within)` temporarily replaced `self.budget` with the short poll slice `within` and swallowed `ClientError::Idle` as "nothing arrived" | if a frame's first byte arrived just before `within` expired, `receive_exact` timed out mid-header or mid-payload and threw away the partial bytes while `poll` returned `Ok(0)` — permanently desynchronizing the stream (the client half of ED-50; BACKLOG ED-97) | `read_frame_if_ready`: waits for byte 0 under `within` (returning `Ok(None)` iff zero bytes arrived), then reads header[1..] and payload under the full `self.budget` and propagates any mid-frame stall as `Err(Idle)` (`frame::tests::poll_read_never_drops_a_partial_frame`, T-519) |
