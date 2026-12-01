# Access control — the grant model

> **Status: DECIDED 2026-12-01 (owner: "Approved" on D1–D9).** Written on the
> T-317 → T-318 re-read (BACKLOG SQ-57, SQ-21) as a proposal; §9's nine decisions are
> now SPEC-01 §19 DEC-16–18, SPEC-02 §12.18 and SPEC-03 §9.12a, and the reading is in
> `docs/MODEL.md` §6a. §5 is the model as decided; §6 is its case table, every row a
> test of T-318's authorization half. Contract: SPEC-01 §11, §14; SPEC-02 §4, §7, §8,
> §9; MANIFEST P9; ARCHITECTURE §9.

The owner's ask (2026-11-30): "something similar with grant on graph / subgraph (like
grant on table) … it should be simple but care about every case", because the
database is a composition forest and other entities.

## 1. What the contract already pins [S]

- A **Role** `{key, scopes}` is a named set of the five kernel scopes — `read_subtree`,
  `write_structure`, `write_attribute`, `invoke_action`, `administer` (SPEC-01 §14).
- A **Grant** `{role, subject, target}` binds a role to a host-level subject at a
  target that is a graph key or a node reference. It is journaled, and "every
  allow/deny decision lands in the journal next to the operation" (SPEC-01 §14, P9).
- The host policy table gives a session its **scope ceiling**, once per connection at
  the AUTH step; catalog grants are checked by R11 in-transaction on every operation
  (SPEC-02 §4).
- An attribute's `write_scope` names one of the five scopes as an extra requirement
  to write it (SPEC-01 §19 DEC-06).
- Tests that bind the shape: **SGT-14.1** a read-only subject invoking an action is
  `FORBIDDEN` and the journal holds the deny; **SGT-14.2** a grant scoped to subtree S
  lets writes inside S through and rejects a sibling subtree; **SGT-14.3** a revoke
  applies to the next command while one in flight completes; **WPT-7.5** grant →
  allow → revoke → deny, both journal entries carrying subject and decision.
- The hint law (SPEC-02 §7) and the registry discipline (SPEC-02 §12.17): one code per
  kind of failure, the hint carries the reason.

**Confirmed by the owner (2026-11-30):** a grant on a node covers everything below it.

## 2. What the code has (verified 2026-11-30)

- `Role { key, scopes }`, `Grant { role, subject, target }`, `GrantTarget::{Graph(Key),
  Node(NodeId)}`; `Command::Grant` / `Command::Revoke` journaled as record kinds 11 and
  12; the catalog holds `roles` and `grants`; `CreateRole` is a schema op. GRANT of an
  undeclared role and REVOKE of an unknown grant are refused.
- **No enforcement against a target.** `Kernel::execute(session, subject, cmd)` takes a
  `Subject { id, scopes }`; `r11_scope(subject_scopes, required)` checks a flat list;
  nothing compares a grant's target with the node a command touches. Reads take no
  subject at all (`Kernel::read(session, &Read)`).
- `Subject::trusted(id)` carries all five scopes — the library-mode host. The CLI's
  `--subject` names the author on `ACTION` records; it is this trusted subject.
- `write_scope` is validated by name at schema commit (T-317) and never enforced.
- Facts the model can lean on: **no command moves a node between parents** (the
  registry has create, delete, link, unlink, attribute writes, action); **node ids are
  never reused** (a deleted node keeps its slot — BACKLOG ED-05); a cascade delete
  removes the subtree's edges in both directions and is refused while a node outside
  holds a `node_ref` into it (SQ-28, SPEC-02 §12.10); dependency edges may cross graphs
  (R3 is database-global).
- **The journal carries the subject on `ACTION` records only.** No other write record
  names a subject, and no record type holds a decision. So P9's "every allow/deny
  decision lands in the journal" cannot ride on what exists (SQ-21).

## 3. The shape of the problem

A Database holds Graphs. Every node belongs to exactly one graph and has at most one
parent; roots have none. So the resources form a tree with two kinds of level:

```
Database ─ Graph G ─ node ─ node ─ node …
          └ Graph H ─ node …
```

A **subtree** is a node plus everything below it. Because nothing moves, a subtree can
only grow by creation inside it and shrink by deletion inside it — and a node created
under a node of a subtree is in that subtree. That is what makes "a grant covers
everything below its target" safe without any bookkeeping.

## 4. Options

| | **A. Subtree-covering grants** | **B. Flat ACL entries** | **C. Relations (Zanzibar-style)** |
|---|---|---|---|
| Shape | a grant names a resource on the tree (database, graph, node) and a role; it covers the resource and everything below | an entry is `(subject, scope, resource, allow/deny)` on an exactly named resource, with flags for descendants and conditions | tuples `object#relation@subject`, usersets rewritten by union / intersection / exclusion, a `check` call per question |
| Inheritance | structural: below the target | only by flags and wildcards | by relation rewriting |
| Deny | none in v1 (default deny, union of allows) | first-class | by exclusion |
| Cost per check | an ancestor walk: O(depth × grants) | O(entries) with ordering rules | a tuple traversal, usually cached |
| Fits our forest | directly — the walk IS the containment forest | needs a flag to recover A | expressible, but the forest already lives in the kernel |
| Simple to explain | yes: "a grant on a node is a grant on its subtree" | yes per entry, no in the whole | no |
| Where it is used | PostgreSQL (roles, object grants), MongoDB | Kafka ACLs, AWS IAM | Google Drive-style sharing; SpiceDB / OpenFGA |

**A is recommended.** The owner's ask is "simple but every case"; the database's own
structure is the hierarchy, so inheritance costs nothing to store. B's one thing A
lacks — an explicit deny — is a later addition that does not change A's shape (an
`allow/deny` flag on the grant and "deny wins"). C solves a problem we do not have
(cross-organisation sharing at a scale that needs a dedicated service).

## 5. The recommended model, precisely

### 5.1 Resources and inheritance

A grant's target is one of **`Database`**, **`Graph(key)`**, **`Node(id)`**. A grant
covers its target and everything structurally below it:

| Target | Covers |
|---|---|
| `Node(n)` | `n` and every descendant of `n` — in whatever state, of whatever type |
| `Graph(g)` | every node of graph `g` — all its roots and their descendants — and the right to create roots in `g` |
| `Database` | everything — and the only target at which `administer` means anything (§5.3) |

`Database` is not in today's `GrantTarget` — it is decision **D1**.

### 5.2 Subjects: trusted and grant-checked

- **Trusted** — the library-mode host (`trust` is a library-mode-only method, SPEC-02
  §4). It holds every scope in its ceiling database-wide and is never checked against
  grants. The CLI runs as this subject; through it the first grants are made, as
  `initdb` makes the first superuser.
- **Grant-checked** — every wire session. For a resource `r` and a scope `s`:

  `allowed(subject, s, r)` = `s ∈ ceiling` **and** some grant `(role, subject, t)` has
  `s ∈ role.scopes` and `r` is `t` or below `t`.

  The ceiling is an upper bound the host puts on the connection (AWS IAM's
  *permissions boundary*); the grants are what the database says. Default deny.

### 5.3 What each scope allows

| Scope | Allows, on a covered node | Does not allow |
|---|---|---|
| `read_subtree` | `NODE_READ`, `SNAPSHOT`, cursors, `BLOCKERS`, `HISTORY`, `WATCH` — for the covered nodes | any write |
| `write_structure` | `CREATE_NODE` under a covered parent (or a root in a covered graph), `DELETE_NODE`, `LINK`, `UNLINK` (§5.4 c) | attribute writes |
| `write_attribute` | `ATTR_SET`, `ROW_APPEND`, `CELLS_APPEND`, and the initial attributes of a `CREATE_NODE` | structure |
| `invoke_action` | `ACTION` on a covered node — with everything the engine derives from it (§5.4 d, e) | direct structure or attribute writes |
| `administer` | `SCHEMA_TXN`, `SCHEMA_PLAN`, `GRANT`, `REVOKE`, reading the catalog — **at the `Database` target only** | data, unless a role also carries a data scope |

Why `administer` is database-wide only: the catalog is one thing. A schema txn or a
grant changes the whole database, so "administer graph G" could only mislead.

Catalog reads (`SCHEMA_READ`, `schema dump`) need any grant at all: the catalog is
metadata, and an authenticated subject with no grant sees nothing of it.

### 5.4 The boundary rules

a. **A write is checked on the node it touches.** One node for attribute writes and
   actions; the parent (or the graph) for a creation; the root of the subtree for a
   delete — everything a cascade removes is below that root, so one check covers it.
b. **Creating under a parent outside every grant is refused**, even if the child would
   have been inside nothing else: the parent gains a child, so the parent is written.
c. **An edge is written at both ends.** `LINK` and `UNLINK` need `write_structure`
   on the source **and** on the target. Reason: a GUARD or MIRROR is a standing
   instruction about the target, and a subject with rights only on the source could
   otherwise make the engine move a node they may not touch.
d. **Derived effects are the engine's.** Once an edge exists, what it makes happen is
   the schema's declared behaviour, authorized where it was defined — at the link, on
   both ends — and never re-checked per firing. A subject who acts on the source
   within their rights is not "reaching into" the target, exactly as a user who
   updates a table does not need rights on the tables its trigger touches.
e. **A spawn is the engine's too** (SPEC-01 §19 DEC-11: engine-applied structure ops
   are authored by the engine). `invoke_action` on the acting node is enough; the
   child lands under it, inside the same subtree.
f. **A cascade may remove edges whose other end is outside the grant** — they die with
   the node (SQ-28) — but never a node, a cell or an edge *of* an outside node beyond
   that.
g. **Revoke in flight** (SGT-14.3): a check is made when a command is sequenced. A
   revoke that commits after that does not undo it; the next command is denied. An
   explicit txn is already refused `ORDER_CONFLICT` when any other unit — a revoke
   included — reaches the live state after it began.
h. **Who grants.** `GRANT` and `REVOKE` need `administer` at the `Database` target.
   There is no GRANT OPTION in v1: an administer holder may grant any declared role to
   any subject, themselves included. Their own actions stay bounded by their ceiling
   (§5.2), so a "schema admin" whose ceiling has no data scope can grant a data role
   without being able to read data.
i. **An attribute's `write_scope`** (DEC-06) is a second scope on the same node:
   writing `a` on `n` needs `write_attribute` on `n` and, if `a.write_scope = s`, `s`
   on `n`. There are **no attribute-level grants** in v1 — a target is on the tree,
   and an attribute is not (decision **D5**).
j. **Naming an uncovered node is `FORBIDDEN`, not "nothing"** — for `NODE_READ`,
   `BLOCKERS`, `HISTORY`, a `--scope node:X` / `subtree:X`, a cursor selector, a watch
   on a subtree. The hint names the node and the scope that is missing. This is an
   existence oracle on an integer id; it is accepted (decision **D4**): ids are
   sequential, and `node_ref` values inside any grant already name nodes outside it.
k. **Cursors and snapshots are filtered, not refused**: a cursor's node set is the
   nodes covered by the subject's `read_subtree`; a graph-scoped read needs the graph
   (or the database) covered; an unscoped read is the union of everything covered and
   may be empty. A subtree-scoped read needs the subtree's root covered — and then the
   whole subtree is, by inheritance.
l. **Watches** are filtered the same way at subscription (SPEC-02 §9: filters are
   server-side): events for uncovered nodes are never delivered.
m. **Time travel** is authorized with today's grants. A read at an old epoch shows what
   the subject may see now, not what they may have seen then.
n. **A grant on a deleted node stays in the journal and is inert.** Node ids are never
   reused, so it can never become live again. Listing grants shows it with its target
   marked deleted; nothing is rewritten.

### 5.5 Several grants, denies, escalation

Roles **union**. There is no explicit deny in v1 (decision **D3**): default deny, and
a second grant can only add. An administer holder can grant themselves anything —
bounded by their ceiling — which is the meaning of administer.

### 5.6 The journal (SQ-21)

P9 is binding and cannot be met by what exists (§2). Proposal — decision **D6**, a
record kind for SPEC-03 §6:

- **`AUTHZ {subject, decision, command, scopes, targets, missing?}`** — decision
  allow or deny; `command` the registry command; `scopes` what it required;
  `targets` the nodes (and graph keys) it was checked on, capped; `missing` the scope
  a deny lacked.
- **An allow rides in the unit it authorized**: one `AUTHZ` record per authorized
  command, written with that command's records. In an explicit txn each command's
  `AUTHZ` is buffered with its records and journaled at commit.
- **A deny is a unit of one `AUTHZ` record**: it consumes an LSN and is synced like
  any unit.
- **Trusted subjects write none**: no decision is made for them, so every existing
  journal and every existing test stays byte-identical.
- **Replay decodes and skips it.** It changes no state, so the determinism oracle and
  the state digest are untouched.
- Cost: one short record per authorized command; one LSN per denied command.

### 5.7 Cost at the sequencing point

"Is node `n` at or below target `t`" is a walk up `n`'s parent chain: O(depth), with
the forest's depth small. Per command that is at most a few nodes (§5.4 a, c) times
the subject's grants — single-digit microseconds. Cursors test each node they emit the
same way. A derived "nodes reachable from grant `g`" view, maintained like an
IndexDef view (T-315), is the step if a profile ever shows this walk; it is not
needed for v1 (decision **D7**).

## 6. The case table

`R` is a grant's covered set. "Covered" = `allowed` (§5.2) with the named scope on
the named resource. Every row is a test in T-318.

| Operation | Needs | Inside R | On the boundary | Outside R |
|---|---|---|---|---|
| `CREATE_NODE`, parent `p` | `write_structure` on `p`; `write_attribute` on it too if `initial_attrs` is non-empty | allowed; the node is in R | `p` outside R — refused, even for a role with every scope | `FORBIDDEN` |
| `CREATE_NODE`, root in graph `g` | `write_structure` on `g` or `Database` | allowed | a grant on a node of `g` does **not** allow roots: refused | `FORBIDDEN` |
| `DELETE_NODE`, node `n`, no cascade | `write_structure` on `n` | allowed (or `HAS_DEPENDENTS` — not an authorization matter) | — | `FORBIDDEN` |
| `DELETE_NODE`, cascade | `write_structure` on `n` | the whole subtree goes; its edges go in both directions, ends outside R included (f) | a node outside R holding a `node_ref` into the subtree: `HAS_DEPENDENTS` (SQ-28), unchanged | `FORBIDDEN` |
| `LINK src → dst` | `write_structure` on `src` **and** `dst` (c) | allowed | `src` in R, `dst` outside: refused; `dst` in R, `src` outside: refused | `FORBIDDEN` |
| `UNLINK edge e (s → d)` | `write_structure` on `s` **and** `d` | allowed | one end outside R: refused | `FORBIDDEN` |
| `ATTR_SET` / `ROW_APPEND` / `CELLS_APPEND` on `n`, attribute `a` | `write_attribute` on `n`; plus `a.write_scope` on `n` if declared (i) | allowed | `a.write_scope = administer`: refused for a non-administer role | `FORBIDDEN` |
| `ACTION` on `n` | `invoke_action` on `n` | allowed; a spawn lands under `n` (e); state motions it triggers through guards are the engine's (d) | `n` in R, a GUARD from `n` to a node outside R: allowed — the guard fires outside R; the edge was authorized at its link | `FORBIDDEN` |
| A guard from outside R lands on a node inside R | nothing — the engine's (d) | the subject's action on the outside source is checked on the source only | — | — |
| `SCHEMA_TXN`, `SCHEMA_PLAN` | `administer` at `Database` | allowed | `administer` at a graph or node target: refused — the catalog is one thing | `FORBIDDEN` |
| `GRANT`, `REVOKE` | `administer` at `Database` (h) | allowed; may grant a role whose scopes the grantor lacks | a grant to the grantor themselves: allowed | `FORBIDDEN` |
| `NODE_READ n` | `read_subtree` on `n` | allowed | — | `FORBIDDEN` + hint (j) |
| `SNAPSHOT` / cursors, graph-scoped | `read_subtree` on the graph or `Database` | every node of the graph | a node-grant inside the graph does not widen a graph-scoped read | `FORBIDDEN` |
| `SNAPSHOT` / cursors, `subtree:X` | `read_subtree` on `X` | all of X's subtree | — | `FORBIDDEN` (never an empty answer for a named scope) |
| Cursors, unscoped | — | the union of everything covered, and nothing else (k) | a node-grant covers exactly its subtree in the stream | empty, not an error |
| `BLOCKERS n`, `HISTORY n` | `read_subtree` on `n` | allowed; a pending guard's source outside R is named (it is `n`'s blocker) | — | `FORBIDDEN` |
| `WATCH`, `subtree:X` | `read_subtree` on `X` | events of X's subtree only (l) | a derived motion inside X caused from outside: delivered — it is X's event | `FORBIDDEN` |
| `WATCH`, unscoped | — | events of covered nodes only | a spawn into R from an action in R: delivered | nothing |
| A read at an old epoch | today's grants (m) | allowed | a grant made after that epoch: allowed; one revoked since: refused | `FORBIDDEN` |
| Revoke between two commands | — | first allowed, second `FORBIDDEN`; both journaled (g) | a command sequenced before the revoke completes | — |
| A grant on `n`, then `n` deleted | — | the grant is inert; a new node never gets `n`'s id (n) | — | — |
| Two grants, one role each | union (§5.5) | `read_subtree` from one and `write_attribute` from the other compose on their intersection | — | — |

## 7. Prior art

- **PostgreSQL.** Roles; privileges (`SELECT`, `INSERT`, `UPDATE`, `DELETE`,
  `TRUNCATE`, `REFERENCES`, `TRIGGER`) granted per object — database, schema, table,
  column; `WITH GRANT OPTION` lets a grantee grant onward; owners hold everything;
  superusers bypass checks; default deny; no explicit deny. A grant on a schema does
  **not** cascade to its tables. Row security policies add row-level rules.
  *Borrowed:* roles, default deny, an owner-like trusted subject, hints. *Departed
  from:* we inherit down the tree, because our "rows" (nodes) are the tree.
- **Neo4j.** Roles with privileges on graphs and on sub-graphs — nodes by label,
  relationships by type — with `READ`/`MATCH`, `TRAVERSE`, `WRITE`, `CREATE`,
  `DELETE`, `SET PROPERTY` and explicit `DENY`; built-in roles (reader, editor,
  publisher, admin). *Borrowed:* a scope named after what it lets you do to a
  sub-graph; the idea of an optional deny later (§5.5).
- **MongoDB.** Roles are lists of privileges `{resource: {db, collection | cluster},
  actions}`; built-in and custom roles; grants per database; no deny.
  *Borrowed:* the resource-then-actions split; cluster-wide actions kept apart from
  data actions — our `administer` at `Database`.
- **Apache Kafka.** ACL entries `(resource, principal, host, operation,
  ALLOW|DENY)`; a deny wins; `super.users` bypass; resources by exact or prefixed
  name. *Borrowed:* the super-user bypass is our trusted subject; the deny-wins
  evaluation, if a deny is ever added.
- **AWS IAM.** Identity policies of `Effect` / `Action` / `Resource` statements;
  explicit deny beats allow beats default deny; **permission boundaries** cap what a
  policy may grant. *Borrowed:* the ceiling is a permissions boundary, evaluated
  together with the grants, never replacing them.
- **Zanzibar** (and SpiceDB / OpenFGA). Relation tuples `object#relation@user`, where
  the right side may be another userset; union, intersection and exclusion; `check`
  per question, made consistent with per-object versions. *Borrowed:* the vocabulary
  (a grant is a userset binding); nothing of the machinery — our hierarchy is in the
  kernel's arrays, where a walk is cheaper than a tuple lookup.

## 8. Test plan (T-318, kernel level)

- **SGT-14.1** a subject with `read_subtree` on a subtree invokes an action inside it:
  `FORBIDDEN`, the journal's last unit is one `AUTHZ {deny}`, naming the subject, the
  command, the node and the missing `invoke_action`.
- **SGT-14.2** a grant on subtree S: `write_attribute` inside S lands; the same write
  on a sibling subtree is `FORBIDDEN`; a creation under a parent in S lands; a
  creation under a parent outside S is refused; a root in the graph is refused.
- **SGT-14.3** grant → a command is sequenced → revoke commits → the command's unit
  holds its `AUTHZ {allow}`; the next command is denied. An explicit txn begun
  before the revoke is `ORDER_CONFLICT` at commit.
- **WPT-7.5** (kernel form) grant → allow → revoke → deny: two `AUTHZ` records in the
  journal, each with subject and decision.
- Every row of §6 as a kernel test; a crossing `LINK` refused from either side; a
  guard crossing out of R fires; a spawn lands; a cascade with an outside edge end;
  `write_scope` as a second scope; cursors filtered and graph-scoped reads refused;
  a time-travel read with today's grants; a grant on a deleted node inert.
- The ceiling: a grant-checked subject with `invoke_action` granted and a ceiling
  without it is denied — and the `AUTHZ {deny}` names the ceiling, not a grant.
- Determinism: the same work under a trusted and under a grant-checked subject
  digests the same state; `AUTHZ` records change no digest.
- Mutation checks: drop the ancestor walk's "or below" (a child grant must stop
  covering grandchildren), drop one end of the `LINK` check, skip the ceiling.

## 9. The decisions — approved 2026-12-01

Each is now a DEC: SPEC-01 §19 DEC-16 (D1), DEC-17 (D2, D9), DEC-18 (D3, D5);
SPEC-02 §12.18 (D4, D7, D8); SPEC-03 §9.12a (D6). The recommendations as approved:

| # | Decision | Recommendation |
|---|---|---|
| **D1** | Targets are `Database`, `Graph`, `Node`; a grant covers its target and everything below it | yes — `Database` is new; without it `administer` has no honest home |
| **D2** | `administer` is database-wide only: schema txns, grants, catalog writes | yes |
| **D3** | No explicit deny in v1; roles union; default deny | yes — a deny is a later flag, "deny wins", without reshaping grants |
| **D4** | Naming an uncovered node is `FORBIDDEN` + hint, never an empty answer | yes — an id-existence oracle is accepted |
| **D5** | No attribute-level grants in v1; `write_scope` is a second scope on the same node | yes |
| **D6** | An `AUTHZ` journal record: allow in the unit, deny as a unit; trusted subjects write none (SQ-21) | yes — P9 cannot be met otherwise |
| **D7** | The ancestor walk at the sequencing point; a derived covering view only if a profile demands it | yes |
| **D8** | Trusted = the library-mode host; every wire session is grant-checked; effective = ceiling ∩ grants | yes — the CLI keeps working, and the first grants are made through it |
| **D9** | Who grants: `administer` at `Database`; no GRANT OPTION; a subject may be granted what the grantor lacks, themselves included | yes for v1 — simpler than the PostgreSQL option, and the ceiling still bounds the grantor |

Open sub-question, not blocking: should an **explicit deny** come in v1.x for the
"everyone but…" case? It does not change A's shape.

## 10. Implementation sketch (T-318, authorization half)

- `Subject` gains a mode — `Trusted` or `GrantChecked { ceiling }`; `trusted()` stays
  for the host.
- An `Authorizer` over the catalog and the arrays: `allowed(subject, scope, node)`,
  `allowed_graph`, `allowed_database` — the ancestor walk of §5.7.
- `EngineState::plan` calls it first for every write command (§5.3); a refusal is
  `FORBIDDEN` with the hint of §5.4 j and plans a deny unit.
- Reads take the subject: a new entry point that threads it to every `Read`, where
  named nodes are checked and node sets are filtered (§5.4 j–l).
- `RecordKind::Authz = 15`, `RecordData::Authz {…}`; `apply` skips it.
- `GrantTarget::Database` — op-log and record layouts grow one tag; a catalog blob
  from an earlier alpha still decodes.
- Replay is untouched: authorization changes which units exist, never what a unit
  does.
