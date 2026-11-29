
Не прочитано
Я
sharding types
Алиса
Шардирование (sharding) — это техника распределения данных или нагрузки между несколькими частями (шардами) для масштабирования системы. В зависимости от контекста (базы данных, распределённые системы, блокчейн) выделяют разные виды шардирования. 
yandex.cloud +3

В базах данных
Здесь шардирование чаще всего делят на два основных типа:

Горизонтальное (по строкам). Таблица разделяется на части, каждая из которых содержит подмножество строк, но ту же структуру (столбцы). Распределение обычно происходит по ключу шардирования (shard key), например, по диапазону ID пользователей или хешу ключа. Это помогает равномерно распределить нагрузку на запись и чтение. 
yandex.cloud +3
Вертикальное (по столбцам). Данные разделяются на части по группам столбцов, и каждая часть содержит все строки для этих столбцов. Такой подход полезен, когда одни столбцы используются чаще других, и позволяет оптимизировать запросы, загружая только нужные данные. 
yandex.cloud +1
Также существуют более специализированные подходы:

Доменное. Разделение по бизнес-областям: например, данные о пользователях, заказах и платежах хранятся в отдельных базах данных или системах.
Динамическое. Автоматическое перераспределение данных при изменении нагрузки или объёма.
Виртуальное. Использование виртуальных шардов для гибкого добавления узлов без изменения логики приложения.
Консистентное. Распределение данных с помощью хеширования для равномерной нагрузки.
 

В распределённых системах и блокчейне
В этих областях шардирование решает другие задачи:

Сетевое (network sharding). Определяет, как узлы системы группируются в шарды. Это оптимизирует коммуникацию внутри шарда, так как обмен сообщениями между узлами внутри шарда происходит быстрее, чем по всей сети.
Транзакционное (transaction sharding). Задаёт правило, по которому транзакции направляются в конкретные шарды для обработки. Например, в системе на основе аккаунтов транзакции могут распределяться по шардам на основе адреса отправителя.
Шардирование состояния (state sharding). Каждый шард хранит лишь часть общего состояния системы (например, в блокчейне — только транзакции, относящиеся к определённым аккаунтам). Если транзакция затрагивает аккаунты из разных шардов, её выполнение потребует обновления состояния в обоих шардах и обмена сообщениями между их узлами.
 

В распределённых системах (например, Akka)
Здесь шардирование используется для распределения акторов (сущностей с состоянием) по узлам кластера. Ключевая идея — обеспечить прозрачность местоположения: приложение взаимодействует с актором по его логическому идентификатору, не зная его физического расположения, которое может меняться. 
getakka.net +2

Выбор подхода
При выборе вида шардирования важно учитывать:

Масштабируемость. Насколько быстро можно добавлять новые шарды при росте нагрузки?
Сложность запросов. Как шардирование влияет на операции объединения данных (JOIN)?
Отказоустойчивость. Как обеспечивается репликация данных внутри каждого шарда?
Безопасность. Как распределяются ключи шардирования и как защищается метаданные?
Если вы выбираете шардирование для конкретной задачи, напишите детали — я помогу подобрать оптимальный подход.

Я
I.m in implementation of graph db. So I should implement replication, and multiple sharding strategies. One case is when some graph from forest mapped to different host. Another case is subtrees distributed within a set of different hosts. So: primary/replica + sharding: trees/subtrees
Алиса
Good setup — this is essentially the same problem Redis Cluster, CockroachDB and Neo4j causal clustering solve, so their patterns transfer well. Here's a design that supports both of your cases under one scheme.

Core idea: two sharding levels
Decouple logical shards from physical hosts:

Logical shards (partition units). Fix their number upfront (e.g. 4096 "buckets"). A shard is either:
Graph-level shard — one whole graph/tree from the forest maps to one shard. Your case 1.
Subtree shard — for oversized or hot graphs, a graph is split into several shards by subtree. Your case 2.
Physical placement. Each shard is assigned to a host; hosts own many shards. Moving data between hosts = reassigning shard, no re-shashing of individual nodes.
This is the "fixed number of buckets" approach (like Redis hash slots). It makes rebalancing trivial: migrating a host's load means moving shard ownership, not recomputing every mapping. Pure consistent hashing by node id works too, but it fights you badly when you need subtree-level splits.

Replication: one Raft group per shard
Each logical shard is an independent replication group: 1 primary (Raft leader) + 2 replicas, quorum commit (N=3, W=2).
Primary handles writes and linearizable reads; replicas serve reads (eventual/timestamp-bounded) and take over via leader election on failure.
Placement of primaries/replicas of the same shard must be on different failure domains (racks/AZs).
All writes go through WAL on the primary; replicas replay.
The metadata (which host is primary/replica of which shard, which graph belongs to which shard) lives in a small strongly-consistent store — etcd/ZooKeeper, or its own Raft cluster. Every node caches it with a lease/epoch to tolerate brief unavailability.

Subtree sharding: how to cut
Three strategies, pick per graph size:

Strategy	How	Pros	Cons
Subtree cut (edge-cut, by root)	Each child subtree of some level becomes a shard; the cut nodes are replicated into each adjacent shard	Traversals stay local; simple recursive split	Unbalanced if subtree sizes differ; cut nodes are hot
Vertex-cut of high-degree nodes	A hub node's edges are split across shards, node itself replicated	Balances load for star-like/skewed trees	Cross-shard updates to one node need coordination
Hash on node id within graph	Flat partition, like standard key sharding	Perfect balance	Kills locality for traversals — every hop is remote
For tree-shaped data, subtree cut is usually right: it maps naturally to your domain, and splitting is recursive — a hot subtree shard can itself be split by the same rule. Store the partition as a directory:

text
// placement record
Shard {
  id
  graph_id            // which graph it belongs to
  coverage            // subtree root(s) + version, or full-graph marker
  state               // ACTIVE / SPLITTING / MIGRATING
  primary: HostId
  replicas: [HostId]
}
Routing a node: graph_id → is it fully-owned by one shard? yes → that shard; no → walk the partition tree for that graph to find the owning subtree shard. Cache the resolved node→shard map on clients with epoch invalidation.

Cross-shard traversal (the hard part)
Any subtree split means queries will hop shard boundaries. Plan for it:

Border nodes. A node whose children live on another shard keeps "shortcut" pointers to those remote shards. Traversal at the border becomes a scatter to remote shards (RPC or internal queue) instead of a lookup miss.
Scatter-gather queries. k-hop queries across N shards are inherently fan-out. Bound them: per-query hop budget, deadline, and result-size caps. Consider materializing aggregates or maintaining local indexes for frequent global patterns.
Boundary mirroring. Copying cut nodes into adjacent shards (read-only replicas of them) removes a round trip on every border crossing; invalidation piggybacks on the Raft log of the owning shard.
Resharding and failover flow
Splitting/moving a shard while serving traffic:

Mark shard SPLITTING in the directory; pick split point (subtree root) or target host.
New shard replicas stream a snapshot from the old primary; meanwhile writes go to both (dual-write or Raft membership change / joint consensus if you're building it properly).
After catch-up, cut over: directory flips epoch, old primary rejects stale writes, clients refresh routing.
Cleanup: shrink old shard, delete mirrored borders that are no longer borders.
Failover is per-shard: if a host dies, every Raft group that had a replica there elects a new leader; the placement service reassigns orphaned replicas to healthy hosts. Shard-level granularity means blast radius is small and recovery is parallel.

What I'd change depending on scale
If graphs in your forest are mostly small/medium — keep graph-level sharding only, add subtree splitting later as an explicit policy per graph (graph > threshold → split). Don't build the general machinery day one.
If your workload is read-heavy with analytical traversals — add async read replicas and accept stale reads for them; keep primaries purely for writes.
If you need multi-graph transactions (a write touching two shards) — that's 2PC/coordinator territory; consider avoiding it in the data model if you can, because it will define your latency ceiling.
The main risk to watch: routing staleness during splits — a client with an old placement table can write to a shard that just migrated. Epochs on every placement record + server-side rejection of stale epochs is the standard fix.

If you tell me which storage you're building on (custom engine, RocksDB, Neo4j, etc.) and expected graph sizes, I can sketch the split policy and the Raft wiring more concretely.

Я
If graphs in your forest are mostly small/medium — keep graph-level sharding only, add subtree splitting later as an explicit policy per graph -> there is a single divergence between graph e.g. tree in the forest and subgraph in that the geaph root node doesn't have a parent node. In other words implementing graph sharding we simultaniousy will implement a subraph sharding as well.
Алиса
Exactly — and that's a nice unification. If a shard is just defined by a cut through the graph, then "a whole graph" is the degenerate case where the cut has no parents above it. There's no separate mechanism to build; there's only one partition model and two policies on top of it.

What the unified model looks like
Define a shard by its cut set: a set of edges whose "lower" endpoint becomes the root of a shard with no incoming edges. Then:

Graph shard = cut above the graph root (or equivalently: the graph root has no parent → it's trivially a shard root).
Subtree shard = cut at some edge deeper in the tree.
A node belongs to the shard of the deepest cut below the root on its path from the graph root. Routing becomes one uniform rule instead of two code paths:

text
route(node) =
  walk up from node until you hit a node that is a shard root
  (for a graph-level shard, that walk immediately terminates at the graph root)
In practice you don't walk — you cache node_id → shard_id, but the invariant is the same in both cases, which is what matters for correctness: any node has exactly one owning shard, determined by ancestry.

What this buys you
Recursive splitting for free. A subtree shard can be split again by the same rule. A graph shard can be split into subtree shards. One operation, split(shard, edge), covers every transition.
Merging for free (and this is the real win). If a subtree that was split out shrinks below a threshold, merge(shard) just removes the cut and reparents the shard to its parent's shard. With two separate sharding schemes, migrating a subtree back into a graph shard would be an ad-hoc data migration; in the unified model it's the inverse of the same operation. This keeps the cluster from accumulating tiny shards over time.
Same replication machinery. Each shard is a Raft group regardless of what it covers. A whole-graph shard is just a group whose coverage is "root and everything below"; nothing changes in the consensus layer.
Same metadata schema. The placement record I sketched earlier collapses to one type — coverage is always a subtree root (with the graph root as the trivial top-level case), plus a parent pointer for merges.
The things that still differ (worth keeping explicit)
The graph root is special semantically. It's the entry point: every traversal of that graph starts there, so a graph-root shard (even a small one) tends to be a hotspot. When you split a graph, make sure the root shard doesn't retain all read traffic — the routing cache and border pointers handle this, but it's the one place where "subtree" and "graph" behave differently in practice.

Cut policy, not cut mechanism. What remains genuinely different is when you cut: whole-graph placement is chosen at graph creation based on expected size; subtree splits trigger on measured size/heat. Keep these as two policies over one mechanism — e.g. graph.max_shard_bytes and shard.split_threshold.

Transactions and uniqueness. Within one shard (whatever its coverage) you have local transactions. Cross-cut operations — "insert a child under a node whose shard differs from its parent's" — need the same scatter/coordinator logic in both cases. The unified model doesn't remove cross-shard writes; it just means you implement the handling once.

Roots with high fan-in. If your data model ever allows non-tree edges (cross-links between subtrees, not just parent-child), the pure "no parent = shard root" criterion breaks — cuts must then be chosen on the spanning tree, and cross-edges become border pointers. Worth deciding now whether edges outside the spanning tree are allowed, because it's much cheaper to design the partition table for it than to retrofit.

One practical suggestion: since everything is a subtree shard, model even the graph-level case explicitly in metadata — a graph always has exactly one root shard at creation, which may later be split or merged. Don't special-case "monolithic graph" as a separate shard type in the schema; represent it as a root shard with no cuts below. That keeps splitting, merging, rebalancing and failover driven by a single state machine.

Want me to sketch the split/merge state machine and its interaction with Raft membership changes? That's the next piece where the unified model pays off — both operations become transitions of the same shard lifecycle rather than separate flows.

Я
Recursive splitting for free-> and this is interesting! Let me know is there any equivalent such as subsharding already implemented in some DB? In othe words is there any DB which supports hieracical sharding?
Алиса
Short answer: full recursive subsharding — where the shard tree is kept in metadata and shards can split and merge back up the hierarchy — is rare. Most systems have the mechanics (recursive split processes), but flatten the hierarchy in their directory. Here's the prior art landscape:

Closest to what you're building
Google Spanner is the strongest precedent. Its data model is explicitly hierarchical: directories can have subdirectories, and the unit of splitting and moving is the fragment — "Spanner will shard a directory into multiple fragments if it grows too large… Movedir actually moves fragments, and not whole directories, between groups". That's structurally your "subtree shard" idea: a subtree (directory) can be split into fragments, and the hierarchy in metadata is what makes co-placement and moves coherent. Spanner never merges back automatically, though — the hierarchy is a data-model device, not a rebalancing one. 

CockroachDB has recursion in two places, and it's instructive to see which:

Splitting is genuinely recursive — a range splits when it exceeds the size limit, and the resulting ranges split again independently. But each split replaces the parent: the resulting structure is a flat list of ranges, not a kept tree. 
Routing metadata is hierarchical — meta1 points to meta2, which points to data ranges; the meta range itself splits recursively with a fixed root. So they solved "hierarchy for routing" but not "hierarchy for placement." 
The common pattern: flat split/merge with recursive process
HBase, Bigtable, TiDB, YugabyteDB, FoundationDB, YDB all do the same thing: shards split when too big and (some of them) merge when too small, repeatedly. YugabyteDB's tablet splitting is representative — presplit, auto-split, split of a previously split tablet. The process is unbounded recursion, but the metadata is a flat mapping, because merge-on-shrink doesn't need the tree: merging adjacent ranges is a local operation on the sort order. Your merge is fundamentally different — you merge by ancestry, not by key adjacency — which is exactly why you need the tree in the directory and they don't. 

Static two-level partitioning
MySQL subpartitioning (RANGE + HASH nested) is literally named that way, but it's a DDL-time scheme with no runtime splitting — two fixed levels, chosen upfront. Useful as prior art only for the metadata vocabulary.

Graph-specific systems
Neo4j Fabric, NebulaGraph, TigerGraph — none implement dynamic recursive sharding. NebulaGraph partitions by hash on vertex id (your "hash on node id" anti-pattern), Fabric is user-managed co-location. So in graph databases this is essentially greenfield; the nearest intellectual neighbor is Spanner, not any graph DB.

What this means for your design
System	Recursive split	Merge back	Hierarchy kept in metadata
Spanner	yes (fragments)	no	yes (directories)
CockroachDB	yes	yes (adjacent)	no (flat), meta only
HBase / TiDB / YugabyteDB / YDB	yes	yes (adjacent)	no (flat)
MySQL subpartitioning	no	no	static, 2 levels
Two takeaways for you:

You're in mostly uncharted territory for the merge-by-ancestry part. Everyone solved "split until fits"; almost nobody solved "put the subtree back into its parent shard." Your unified model has a real design justification beyond aesthetics: without the tree, load that shrinks permanently fragments the cluster into tiny shards with no way to consolidate semantically — only adjacent-range merging exists, which is meaningless for graph coverage.
Spanner's fragment model is the one to study closely — particularly how it handles concurrent writes to a directory being split, since that's structurally your SPLITTING state on a subtree with live traffic. The original Spanner paper (OSDI 2012, section 2.2 on directories) and the PostgreSQL wiki's scaleout notes are the best write-ups of it.
If you want, I can dig into how Spanner handles movedir splits under concurrent transactions — that's the trickiest concurrency problem your split/merge state machine will inherit.

Я
The graph root is special semantically -> in latticeDB (mine) we have non distructive log or write ahead log. The gdaph itself is a state machine. Every node hos not just attributes but also the state. Assumed the wal is a single point of true. With the wal and persistent storage of facts we could reconstruct any three without any losses - so it is kind of lostless recovery or reconstruction of ant tree/subtree with states exactrly with it's replicas.
Алиса
That design is stronger than you might realize in the sharding context — it means replication, splitting, and recovery stop being separate subsystems. If the graph is a state machine and the log is the source of truth, then a lot of the hard problems I described earlier collapse into "record an event in the log." But it also introduces constraints that aren't free. Let me go through both sides.

What the log-first model buys you
1. Replication and sharding become the same mechanism. If a shard is a deterministic state machine over a log, then a shard's Raft group is your WAL distribution. There's no separate "replication layer" and "write-ahead log" — the Raft log is the WAL, replicas are just state machines replaying it. Recovery of a failed replica = replay from the last checkpoint. Your "lossless reconstruction" statement is exactly the Raft consistency guarantee, so you get replication semantics almost for free.

2. Split/merge becomes a log event, not a data migration. This is where your earlier question about recursive subsharding gets a clean answer:

A subtree's log slice starts at the cut epoch — the log position where the split was recorded.
Reconstruction of the new shard = snapshot at cut epoch + replay of that subtree's operations onward.
Merge back = the inverse: parent shard absorbs the subtree's log tail after a cutoff epoch.
So the "tree in metadata" I talked about before isn't just a placement directory — every cut is timestamped in the log itself, which makes the hierarchy self-describing and auditable. A split is reproducible, replayable, and verifiable: replay both shards' logs and you must get back exactly the pre-split state (a great property to build an invariant test around).

3. Determinism is your correctness argument. Because state is a pure function of the log, replicas and reconstructions are byte-identical. That's the same property Raft relies on, and it means you can reconstruct any tree/subtree with its state exactly — which is what you said — but also lets you verify shards by replaying them (used aggressively by FoundationDB and CockroachDB as a testing strategy).

The constraints you're signing up for
1. Transitions must be deterministic. No wall-clock reads, no RNG, no concurrent side effects inside the state machine. Timestamps, random ids, and external-system effects have to be captured in the log entry before applying, not read during application. This is the #1 practical bug source in these systems — subtle nondeterminism that only shows up on replica divergence.

2. One WAL or many? "The WAL is the single point of truth" can mean two very different things:

A single global log (FaunaDB's old model, Datomic's transactor): total ordering, elegant, but it's a serialization bottleneck — and it reintroduces the root-hotspot problem you wanted to escape with sharding. It also makes split/merge trivial but throughput bounded.
A log per shard (Spanner, CockroachDB, most modern systems): ordering is local per shard; cross-shard ordering needs something extra (hybrid timestamps, per-transaction epochs).
Given your goals, per-shard WAL is almost certainly right — but that means you should design the cross-shard story now, because with subtree splits, an operation touching a parent and a child shard needs defined semantics. The cleanest framing: the log guarantees within-shard serial order; cross-shard consistency is a separate mechanism (2PC-style epoch agreement, or — in your favor — since your structures are trees, most updates are naturally single-shard and only boundary crosses need coordination).

3. The log grows forever — that's the tax on "non-destructive." Snapshotting the state is just checkpointing; the log itself keeps accumulating. You need a tiering and GC policy:

hot log on local disks (Raft group, recent tail),
cold log segments on cheap storage (object store),
a decision about logical GC: since the log is your audit/versioning asset, decide whether you truncate ever, or just move cold segments off the write path. Truncation is safe for correctness (snapshots are sufficient) but you lose time-travel depth — that's a product decision, not a technical one.
This mirrors what Datomic does (immutable facts, transactor log, GC of old segments as a separate deliberate process) — worth reading its architecture docs, it's the closest prior art to "non-destructive log of facts + derived state."

4. Reconstruction cost. Full replay of a hot shard's entire log is expensive as shards age. The standard pattern: periodic snapshots at epoch boundaries, reconstruction = nearest snapshot + tail replay. But here's the subtlety specific to your design: a subtree split needs a snapshot of the subtree at the cut epoch, not just of the whole shard. If you only take whole-shard snapshots, splitting a hot graph requires replaying a lot. So make snapshot granularity = subtree, not shard — which is another argument for keeping the cut-tree in metadata.

One semantic nuance to settle early
You said every node carries state, not just attributes. That's a stronger claim than typical property graphs — it makes nodes little state machines themselves. Then the shard-level state machine is (approximately) the composition of node state machines, and node-local invariants can be checked independently. That's a big win for split correctness: verifying that a subtree split was lossless can be done per-node (did every node's state transition history survive the cut?), rather than only at whole-graph level. But it also raises a design question: are node states updated only by operations on that node, or do transitions on a parent mutate children implicitly? The former keeps your replay-per-node story clean; the latter means a single log entry fans out state changes across the cut boundary — and that's exactly the place where split/merge gets tricky.

If you tell me which of those two it is — node transitions isolated or parent-driven — I can sketch how the cut epoch and snapshot format should look so that splits stay cheap and verifiable. That's the piece where your log-first design either shines or turns painful.

Я
or do transitions on a parent mutate children implicitly? - I would say inversed story: the graph itself is a composition of: forest where parend graph state depends on children states; and DAG on nodes even on different treest when sone nodes state depende on another node state.
Алиса
That inversion changes the picture in an important way: your forest isn't a top-down hierarchy where parents push state down — it's a fold: parent state is derived from children, and the DAG adds sideways dependencies across trees. So what you're really building is a distributed incremental dataflow graph with two kinds of edges, and the sharding story needs to respect both directions. Let me work through the consequences.

Two dependency regimes, one physical graph
Forest edges (bottom-up): parent state = some function of children states. Updates flow upward.
DAG edges (cross-tree): node X in tree A depends on node Y in tree B. Updates flow sideways, then possibly up again in B.
The good news: it's a DAG. If the union of forest edges and cross edges is genuinely acyclic, you have a global topological order — that single property lets you use version-based invalidation instead of convergence protocols, and it's worth protecting as a formal invariant (more on the risk below).

Sharding under bottom-up state flow
The subtree-cut model still works, but the meaning of a cut changes. A cut edge is now the point where a remote dependency is born: when you split subtree S out of its parent shard, the parent's fold stops seeing S locally and starts depending on S's shard. So the parent shard must maintain S's contribution to its state as a remote partial aggregate.

Practical shape:

Each shard computes its own partial fold and publishes deltas upward, tagged with a version/epoch. The parent shard combines partials instead of raw children states.
A leaf update now costs O(depth) cross-shard delta messages in the worst case (up the ancestor chain). Batching deltas per epoch is what keeps this affordable — aggregate per Raft-log batch, not per operation.
Note where your root hotspot went: it didn't disappear, it transformed. It's no longer read traffic through the root node — it's the fan-in of aggregate updates at ancestors of hot subtrees. Partial aggregates per shard plus delta batching is the standard mitigation.
This is where the strongest prior art lives: Noria (partial-state dataflow — materialized views where upstream writes propagate incrementally through a DAG of operators) and differential dataflow / Materialize. Also incremental view maintenance literature generally. Your system is essentially "Noria where the dataflow operators are graph nodes and the partition units are subtrees."

The DAG edges across shards
This is the part with no off-the-shelf answer, so design it deliberately:

Cut selection should minimize cross-shard DAG edges. You now have a genuine graph-partitioning objective, not just tree balance: a cut that separates X from Y (X depends on Y) turns a local read into an async invalidation forever. Worth scoring candidate cut points by both subtree size and severed DAG weight — even a simple greedy score beats a pure size heuristic.
Invalidation via versions, not pull. When Y's shard commits a transition, it publishes Y@v+1 to subscribers (X's shard). X recomputes lazily or eagerly. Because the graph is acyclic, versions converge — no livelock. This is exactly how build systems (Bazel, Nix) handle dependency graphs, and it's a good mental model for the whole DAG layer.
Read consistency: a read of X's state should return a value tagged with the versions it was computed from. Callers who need stronger guarantees (e.g. "X consistent with Y@v") check the watermark. Trying to make every cross-shard read synchronously consistent will crush latency at the DAG edges.
Two things to settle before you build
1. Is the union truly acyclic? A depends on B, and somewhere up B's tree an ancestor depends on A — the tree edges plus cross edges can form a cycle even if each layer alone is fine. If cycles are possible in your domain, you need either a validation rule at insert time ("reject edges that close a cycle") or convergence-style handling (CRDT-like commutative merges). This is the single most consequential invariant in the design — decide it explicitly, don't let it emerge.

2. Is the fold deterministic and order-insensitive? If parent state is a fold (sum, min, set-union, merge), deltas are easy: partials commute, async is safe, merges are trivial. If fold order matters (e.g. last-writer semantics, sequence-dependent accumulation), you need per-child ordering across shards — much heavier machinery. If your fold is commutative and associative, you can even rebuild any ancestor state from its children's snapshots alone, which makes split/merge nearly free: split = snapshot S's partial fold, hand it to the parent; merge = hand it back.

Split/merge in this model
The cut epoch now has a precise definition: the point where the parent switches from local fold over S to remote dependency on S's shard. For a lossless split, the snapshot at the cut epoch must include S's partial fold value at that epoch, not just S's node states — otherwise the parent's materialized state loses S's contribution until the next full delta. Same in reverse for merge: the parent consumes S's final partial, switches back to local folding, and the shard retires.

Materialize vs derive is another choice per level: computing parent state lazily on read makes writes cheap and reads expensive; materializing makes writes fan out and reads O(1). Your log model suggests materialized-with-deltas, since the log already records everything needed to recompute — but lazy folding along hot paths is a legitimate escape hatch for shallow trees.

So, to sketch the cut/snapshot format and the delta protocol concretely, the two questions I'd need answered: is the global dependency graph (forest + cross edges) guaranteed acyclic by your domain — and is the parent fold commutative/order-insensitive, or does state depend on the sequence of children transitions?
