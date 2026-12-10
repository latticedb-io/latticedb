//! T-315 acceptance, part 1 — IndexDef views (SPEC-01 §12; MANIFEST P14)
//! over a real database directory:
//!
//! - SGT-12.1 — 100 nodes in mixed states: a `by_state` query from the index
//!   equals the manual filter exactly, and an index drop + rebuild reproduces
//!   the identical result.
//! - "Index == scan" for every IndexDef kind, on both sides of a declaration:
//!   the same selectors answered from a view and by scan give the same nodes,
//!   and the kernel's counters say which path answered.
//! - The views follow every mutation path — user actions, a GUARD-derived
//!   motion, an engine-authored spawn, an explicit txn's commit and rollback,
//!   a cascade delete — and a forced full rebuild never changes them.
//! - `set_presence` counts a set a type INHERITS (SPEC-01 §11).
//! - Replay identity extended to the views: reopen rebuilds them from the
//!   journal and the state digest (which now includes them) is unchanged —
//!   after a seeded random command log too.
//!
//! SGT-12.2's corrupt-bytes half is NOT here: v1 persists no index bytes
//! (BACKLOG ED-32, SQ-53). Its rebuild half is — in every test that reopens
//! or drops and recreates an index.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_schema::entities::{ActorClass, IndexDef, IndexKind};
use lattice_schema::txn::SchemaOp;
use lattice_tx::{
    Command, IndexStats, Kernel, Read, ReadReply, Reply, Row, Selection, Selector, codes,
    select_nodes_from,
};
use std::collections::{BTreeMap, BTreeSet};

const ANY_BYTES: usize = usize::MAX;
const TASK_STATES: [&str; 4] = ["open", "running", "done", "failed"];

fn create(
    kernel: &mut Kernel,
    node_type: &str,
    parent: Option<u32>,
    attrs: Vec<(&str, Value)>,
) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent: parent.map(NodeId),
                attrs: attrs.into_iter().map(|(k, v)| (key(k), v)).collect(),
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn set(kernel: &mut Kernel, node: NodeId, attr: &str, value: Value) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node,
                attr: key(attr),
                value,
            },
        )
        .expect("attr set");
}

fn action(kernel: &mut Kernel, node: NodeId, transition: &str) -> Reply {
    kernel
        .execute(
            0,
            &subject(),
            &Command::Action {
                node,
                transition: key(transition),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .unwrap_or_else(|e| panic!("action `{transition}` on {}: {e}", node.0))
}

fn title(text: &str) -> Vec<(&'static str, Value)> {
    vec![("title", Value::str(text).unwrap())]
}

fn by_state(name: &str, node_type: &str) -> SchemaOp {
    SchemaOp::CreateIndex(IndexDef {
        key: key(name),
        kind: IndexKind::ByState {
            type_key: key(node_type),
        },
    })
}

fn attr_presence(name: &str, attr: &str) -> SchemaOp {
    SchemaOp::CreateIndex(IndexDef {
        key: key(name),
        kind: IndexKind::AttrPresence { attr: key(attr) },
    })
}

fn set_presence(name: &str, set: &str) -> SchemaOp {
    SchemaOp::CreateIndex(IndexDef {
        key: key(name),
        kind: IndexKind::SetPresence { set_key: key(set) },
    })
}

/// Every IndexDef this suite declares.
fn index_ops() -> Vec<SchemaOp> {
    vec![
        by_state("idx_task_state", "task"),
        by_state("idx_subtask_state", "subtask"),
        attr_presence("idx_title", "title"),
        attr_presence("idx_amount", "amount"),
        attr_presence("idx_log", "log"),
        set_presence("idx_task_meta", "task_meta"),
        set_presence("idx_task_table", "task_table"),
        set_presence("idx_scores", "scores"),
    ]
}

fn schema(kernel: &mut Kernel, ops: Vec<SchemaOp>) {
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("schema txn");
}

/// A fresh database with the fixture catalog — and, optionally, the indices.
/// The directory comes back with the kernel (TASKS.md T-525): a guard
/// dropped here would take it from under the kernel.
fn fresh(name: &str, with_indices: bool) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    if with_indices {
        ops.extend(index_ops());
    }
    schema(&mut kernel, ops);
    (dir, kernel)
}

/// A fresh database with the fixture catalog, the indices, a project and
/// `tasks` tasks titled `task {i}`.
fn populated(
    name: &str,
    tasks: usize,
) -> (
    latticedb_tests::scratch::Scratch,
    Kernel,
    NodeId,
    Vec<NodeId>,
) {
    let (dir, mut kernel) = fresh(name, true);
    let project = create(&mut kernel, "project", None, vec![]);
    let nodes = (0..tasks)
        .map(|i| {
            create(
                &mut kernel,
                "task",
                Some(project.0),
                title(&format!("task {i}")),
            )
        })
        .collect();
    (dir, kernel, project, nodes)
}

// -- manual filters: the oracle, read straight off the base data ------------

fn roster_task(kernel: &mut Kernel, project: NodeId) -> NodeId {
    create(kernel, "task", Some(project.0), title("t"))
}

fn single_roster(project: NodeId, task: NodeId) -> Roster {
    let mut roster = Roster::default();
    roster.add("project", project);
    roster.add("task", task);
    roster
}

fn attr_id(kernel: &Kernel, attr: &str) -> u16 {
    kernel.state().machine().compiled_ref().attr_ids[&key(attr)].0
}

/// Every live node of a type in a state — by walking the structural arrays.
fn manual_by_state(kernel: &Kernel, node_type: &str, state: &str) -> BTreeSet<u32> {
    let arrays = kernel.state().arrays();
    let machine = kernel.state().machine();
    (0..arrays.len() as u32)
        .filter(|n| {
            let id = NodeId(*n);
            arrays.is_alive(id)
                && machine.node_type_key(arrays.type_of(id)) == Some(&key(node_type))
                && machine.state_key_of(id).is_ok_and(|s| s == key(state))
        })
        .collect()
}

/// Every live node holding a cell of an attribute — by walking the cell store.
fn manual_presence(kernel: &Kernel, attr: &str) -> BTreeSet<u32> {
    let want = lattice_core::ids::AttrId(attr_id(kernel, attr));
    let alive = |node: u32| kernel.state().arrays().is_alive(NodeId(node));
    kernel
        .state()
        .machine()
        .cells()
        .filter(|((node, a, _), _)| *a == want && alive(node.0))
        .map(|((node, _, _), _)| node.0)
        .collect()
}

/// Which attribute sets a node type effectively has — OWN plus INHERITED up
/// the type forest (SPEC-01 §11). Written out by hand: this is the test's
/// statement of what `set_presence` must mean, not the implementation's.
fn effective_sets(node_type: &str) -> &'static [&'static str] {
    match node_type {
        "project" => &["task_meta"],
        "task" => &["task_meta", "task_table", "scores"],
        // Own `task_meta`, plus everything `task` has — inherited.
        "subtask" => &["task_meta", "task_table", "scores"],
        "feed" => &["scores"],
        // Nothing of its own; `scores` inherited from `feed`.
        "entry" => &["scores"],
        other => panic!("no hand-written sets for type `{other}`"),
    }
}

/// The nodes the test created, per type.
#[derive(Default)]
struct Roster(BTreeMap<&'static str, Vec<NodeId>>);

impl Roster {
    fn add(&mut self, node_type: &'static str, node: NodeId) -> NodeId {
        self.0.entry(node_type).or_default().push(node);
        node
    }

    fn live<'a>(&'a self, kernel: &'a Kernel) -> impl Iterator<Item = (&'static str, NodeId)> + 'a {
        self.0
            .iter()
            .flat_map(|(t, nodes)| nodes.iter().map(move |n| (*t, *n)))
            .filter(|(_, n)| kernel.state().arrays().is_alive(*n))
    }

    /// The live nodes whose type effectively has the set.
    fn in_set(&self, kernel: &Kernel, set: &str) -> BTreeSet<u32> {
        self.live(kernel)
            .filter(|(t, _)| effective_sets(t).contains(&set))
            .map(|(_, n)| n.0)
            .collect()
    }
}

/// Where an index-kind selector was answered from, and with which nodes.
fn selection(kernel: &Kernel, selector: Selector) -> Selection {
    select_nodes_from(kernel.state(), &selector).expect("selector resolves")
}

/// What an index-kind selector picks (a set — never `EveryLive`).
fn select(kernel: &Kernel, selector: Selector) -> BTreeSet<u32> {
    match selection(kernel, selector) {
        Selection::EveryLive => panic!("not an index-kind selector"),
        Selection::Index(set) | Selection::Scan(set) => set,
    }
}

fn by_task_state(kernel: &Kernel, state: &str) -> BTreeSet<u32> {
    select(
        kernel,
        Selector::ByState {
            node_type: key("task"),
            state: key(state),
        },
    )
}

/// Every view's contents as text.
fn views(kernel: &Kernel) -> String {
    kernel.state().indices().render()
}

/// Every index-kind selector must equal its manual filter — every state of
/// the task model, the attributes and the sets this suite declares.
fn assert_views_equal_the_manual_filters(kernel: &Kernel, roster: &Roster) {
    for state in TASK_STATES {
        for node_type in ["task", "project"] {
            assert_eq!(
                select(
                    kernel,
                    Selector::ByState {
                        node_type: key(node_type),
                        state: key(state),
                    }
                ),
                manual_by_state(kernel, node_type, state),
                "by_state {node_type}/{state}"
            );
        }
    }
    assert_eq!(
        select(
            kernel,
            Selector::ByState {
                node_type: key("subtask"),
                state: key("live"),
            }
        ),
        manual_by_state(kernel, "subtask", "live")
    );
    for attr in ["title", "amount", "log"] {
        assert_eq!(
            select(kernel, Selector::AttrPresence { attr: key(attr) }),
            manual_presence(kernel, attr),
            "attr_presence {attr}"
        );
    }
    for set in ["task_meta", "task_table", "scores"] {
        assert_eq!(
            select(kernel, Selector::SetPresence { set: key(set) }),
            roster.in_set(kernel, set),
            "set_presence {set}"
        );
    }
}

/// A forced full rebuild changes nothing: the incrementally maintained views
/// ARE the rebuilt ones.
fn assert_rebuild_is_identity(kernel: &mut Kernel) {
    let before = views(kernel);
    let rebuilds = kernel.index_rebuilds();
    kernel.rebuild_indices().expect("rebuild");
    assert_eq!(kernel.index_rebuilds(), rebuilds + 1, "one more rebuild");
    assert_eq!(views(kernel), before, "a rebuild reproduces the views");
}

// -- SGT-12.1 --------------------------------------------------------------------

/// SGT-12.1: 100 tasks in four states. The `by_state` query, answered from
/// the declared index, equals the manual filter exactly for every state; an
/// index drop + rebuild (one schema txn) reproduces the identical result and
/// the identical view; with the index dropped the scan answers the same.
#[test]
fn sgt_12_1_by_state_index_equals_the_manual_filter_and_drop_rebuild_is_identical() {
    let (_dir, mut kernel, _project, tasks) = populated("sgt_12_1", 100);
    let mut expected: BTreeMap<&str, BTreeSet<u32>> = BTreeMap::new();
    for (i, task) in tasks.iter().enumerate() {
        let state = match i % 4 {
            1 => {
                action(&mut kernel, *task, "start");
                "running"
            }
            2 => {
                action(&mut kernel, *task, "start");
                action(&mut kernel, *task, "fail");
                "failed"
            }
            3 => {
                set(&mut kernel, *task, "amount", Value::I64(20));
                action(&mut kernel, *task, "start");
                action(&mut kernel, *task, "complete");
                "done"
            }
            _ => "open",
        };
        expected.entry(state).or_default().insert(task.0);
    }
    assert_eq!(expected.len(), 4, "the 100 nodes sit in four states");
    for set in expected.values() {
        assert_eq!(set.len(), 25, "mixed: 25 nodes per state");
    }

    let query = |kernel: &Kernel| -> Vec<BTreeSet<u32>> {
        TASK_STATES
            .iter()
            .map(|s| by_task_state(kernel, s))
            .collect()
    };

    // From the index — and every lookup says so.
    let from_index = query(&kernel);
    for (i, state) in TASK_STATES.iter().enumerate() {
        assert_eq!(
            from_index[i], expected[*state],
            "index query, state {state}"
        );
        assert_eq!(
            from_index[i],
            manual_by_state(&kernel, "task", state),
            "index == manual filter, state {state}"
        );
        assert!(
            matches!(
                selection(
                    &kernel,
                    Selector::ByState {
                        node_type: key("task"),
                        state: key(state)
                    }
                ),
                Selection::Index(_)
            ),
            "state {state} was answered from the view"
        );
    }
    // The same query through a cursor moves the kernel's counter.
    let open_by_state = |kernel: &mut Kernel| {
        kernel
            .read(
                0,
                &Read::CursorOpen {
                    attr: key("title"),
                    selector: Selector::ByState {
                        node_type: key("task"),
                        state: key("open"),
                    },
                    filter: Default::default(),
                    kernel: None,
                },
            )
            .expect("open a by_state cursor")
    };
    assert_eq!(kernel.index_stats().from_index, 0);
    open_by_state(&mut kernel);
    assert_eq!(
        kernel.index_stats(),
        IndexStats {
            from_index: 1,
            by_scan: 0
        },
        "the cursor's node set came from the view"
    );
    let before = views(&kernel);
    assert_eq!(
        kernel.index_rebuilds(),
        1,
        "built by the schema txn that declared it"
    );

    // Drop + rebuild in ONE schema txn: "drop/recreate is safe anytime".
    schema(
        &mut kernel,
        vec![
            SchemaOp::DropIndex {
                index_key: key("idx_task_state"),
            },
            by_state("idx_task_state", "task"),
        ],
    );
    assert_eq!(
        kernel.index_rebuilds(),
        2,
        "the schema txn rebuilt the views"
    );
    assert_eq!(query(&kernel), from_index, "identical after drop+rebuild");
    assert_eq!(
        views(&kernel),
        before,
        "the rebuilt view is the identical one"
    );

    // Drop only: the scan takes over and answers the same.
    schema(
        &mut kernel,
        vec![SchemaOp::DropIndex {
            index_key: key("idx_task_state"),
        }],
    );
    assert_eq!(kernel.index_rebuilds(), 3);
    assert!(!views(&kernel).contains("idx_task_state"));
    assert_eq!(query(&kernel), from_index, "the scan equals the index");
    assert!(
        matches!(
            selection(
                &kernel,
                Selector::ByState {
                    node_type: key("task"),
                    state: key("open")
                }
            ),
            Selection::Scan(_)
        ),
        "no view declared: answered by scan"
    );
    open_by_state(&mut kernel);
    assert_eq!(
        kernel.index_stats(),
        IndexStats {
            from_index: 1,
            by_scan: 1
        },
        "the kernel's counters tell the two paths apart"
    );

    // Recreate on the populated database: built from the data, identical.
    schema(&mut kernel, vec![by_state("idx_task_state", "task")]);
    assert_eq!(query(&kernel), from_index);
    assert_eq!(views(&kernel), before);
    assert_eq!(kernel.index_rebuilds(), 4, "one rebuild per schema txn");

    // The index keeps up with further motion and a delete.
    let running: Vec<NodeId> = expected["running"].iter().map(|n| NodeId(*n)).collect();
    action(&mut kernel, running[0], "fail");
    set(&mut kernel, running[1], "amount", Value::I64(20));
    action(&mut kernel, running[1], "complete");
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: running[2],
                cascade: true,
            },
        )
        .expect("delete a running task");
    for state in TASK_STATES {
        assert_eq!(
            by_task_state(&kernel, state),
            manual_by_state(&kernel, "task", state),
            "after motion and delete, state {state}"
        );
    }
    assert_eq!(by_task_state(&kernel, "failed").len(), 26);
    assert_eq!(by_task_state(&kernel, "done").len(), 26);
    assert_eq!(by_task_state(&kernel, "running").len(), 22);
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}

// -- index == scan ----------------------------------------------------------------

/// Without a declared IndexDef the selectors scan; with one they read the
/// view — and both give the same nodes. A selector with a declared view is
/// never answered by scan. Unknown names are refusals with the hint law.
#[test]
fn selectors_fall_back_to_the_scan_only_while_no_index_is_declared() {
    let dir = test_dir("fallback");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops());
    let project = create(&mut kernel, "project", None, vec![]);
    let mut tasks = Vec::new();
    for i in 0..6 {
        let attrs = if i % 2 == 0 { title("even") } else { vec![] };
        tasks.push(create(&mut kernel, "task", Some(project.0), attrs));
    }
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: tasks[1],
                set: key("task_table"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(1))],
                }],
            },
        )
        .expect("row append");
    let selectors = [
        Selector::ByState {
            node_type: key("task"),
            state: key("open"),
        },
        Selector::AttrPresence { attr: key("title") },
        Selector::AttrPresence { attr: key("log") },
        Selector::SetPresence {
            set: key("task_table"),
        },
    ];
    let by_scan: Vec<BTreeSet<u32>> = selectors
        .iter()
        .map(|s| select(&kernel, s.clone()))
        .collect();
    let paths = |kernel: &Kernel| -> Vec<bool> {
        selectors
            .iter()
            .map(|s| matches!(selection(kernel, s.clone()), Selection::Index(_)))
            .collect()
    };
    let every_task: BTreeSet<u32> = tasks.iter().map(|t| t.0).collect();
    let with_title: BTreeSet<u32> = tasks
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 2 == 0)
        .map(|(_, t)| t.0)
        .collect();
    assert_eq!(by_scan[0], every_task, "every task is `open`");
    assert_eq!(by_scan[1], with_title, "the even tasks carry a title");
    assert_eq!(by_scan[2], BTreeSet::from([tasks[1].0]));
    assert_eq!(
        by_scan[3], every_task,
        "every task type references task_table"
    );
    assert_eq!(
        paths(&kernel),
        [false; 4],
        "no IndexDef declared: every selector scans"
    );
    assert!(views(&kernel).is_empty());

    // Declare just the by_state index: that one is served, the rest still scan.
    schema(&mut kernel, vec![by_state("idx_task_state", "task")]);
    for (i, selector) in selectors.iter().enumerate() {
        assert_eq!(
            select(&kernel, selector.clone()),
            by_scan[i],
            "unchanged answer"
        );
    }
    assert_eq!(
        paths(&kernel),
        [true, false, false, false],
        "one from the view, three by scan"
    );

    // Declare the rest: nothing scans any more.
    schema(
        &mut kernel,
        vec![
            attr_presence("idx_title", "title"),
            attr_presence("idx_log", "log"),
            set_presence("idx_task_table", "task_table"),
        ],
    );
    for (i, selector) in selectors.iter().enumerate() {
        assert_eq!(
            select(&kernel, selector.clone()),
            by_scan[i],
            "unchanged answer"
        );
    }
    assert_eq!(paths(&kernel), [true; 4], "all four from views now");

    // A column cursor goes through the same selector and moves the kernel's
    // counters: its rows come from the view whenever one is declared.
    let id = match kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key("title"),
                selector: Selector::AttrPresence { attr: key("title") },
                filter: Default::default(),
                kernel: None,
            },
        )
        .expect("open cursor")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    match kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor: id,
                budget: lattice_tx::Budget {
                    rows: 100,
                    bytes: ANY_BYTES,
                },
            },
        )
        .expect("fetch")
    {
        ReadReply::Batch(batch) => {
            assert!(!batch.remaining);
            assert_eq!(
                batch.rows.iter().map(|r| r.node).collect::<BTreeSet<u32>>(),
                with_title
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        kernel.index_stats(),
        IndexStats {
            from_index: 1,
            by_scan: 0
        }
    );
    // Without a view the kernel counts a scan — same rows.
    schema(
        &mut kernel,
        vec![SchemaOp::DropIndex {
            index_key: key("idx_title"),
        }],
    );
    let id = match kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key("title"),
                selector: Selector::AttrPresence { attr: key("title") },
                filter: Default::default(),
                kernel: None,
            },
        )
        .expect("open cursor")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    match kernel
        .read(
            0,
            &Read::CursorFetch {
                cursor: id,
                budget: lattice_tx::Budget {
                    rows: 100,
                    bytes: ANY_BYTES,
                },
            },
        )
        .expect("fetch")
    {
        ReadReply::Batch(batch) => {
            assert_eq!(
                batch.rows.iter().map(|r| r.node).collect::<BTreeSet<u32>>(),
                with_title
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        kernel.index_stats(),
        IndexStats {
            from_index: 1,
            by_scan: 1
        }
    );

    // Refusals keep the hint law.
    let err = kernel
        .read(
            0,
            &Read::CursorOpen {
                attr: key("title"),
                selector: Selector::SetPresence {
                    set: key("no_such_set"),
                },
                filter: Default::default(),
                kernel: None,
            },
        )
        .expect_err("unknown set");
    assert_eq!(err.code, codes::NOT_FOUND);
    assert!(err.hint.contains("known attribute sets:"), "{err}");
    assert!(
        err.hint.contains("task_meta") && err.hint.contains("scores"),
        "{err}"
    );
    assert_eq!(
        kernel.index_stats().by_scan,
        1,
        "a refused selector is not a lookup"
    );
    kernel.close().expect("close");
}

// -- every mutation path -----------------------------------------------------------

/// The views follow every way a node can change — creation, cell writes, a
/// user action, a GUARD-derived motion that no record names, an
/// engine-authored spawn, an explicit txn (its scratch sees its own writes;
/// rollback leaves the live views alone; commit moves them), a cascade
/// delete — and a forced full rebuild is always the identity on them.
#[test]
fn index_views_follow_every_mutation_path() {
    let (_dir, mut kernel) = fresh("mutation_paths", true);
    let mut roster = Roster::default();
    assert!(
        kernel
            .state()
            .indices()
            .views()
            .values()
            .all(lattice_tx::IndexView::is_empty),
        "an empty database indexes nothing: {}",
        views(&kernel)
    );
    assert_rebuild_is_identity(&mut kernel);

    let project = roster.add("project", create(&mut kernel, "project", None, vec![]));
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    let first = roster.add(
        "task",
        create(&mut kernel, "task", Some(project.0), title("first")),
    );
    let second = roster.add(
        "task",
        create(&mut kernel, "task", Some(project.0), title("second")),
    );
    let bare = roster.add("task", create(&mut kernel, "task", Some(project.0), vec![]));
    assert_eq!(
        select(&kernel, Selector::AttrPresence { attr: key("title") }),
        BTreeSet::from([first.0, second.0]),
        "creation wrote a title on two tasks"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // Cell writes: a scalar, a row append, a point append.
    set(&mut kernel, bare, "amount", Value::I64(1));
    assert_eq!(
        select(
            &kernel,
            Selector::AttrPresence {
                attr: key("amount")
            }
        ),
        BTreeSet::from([bare.0])
    );
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: first,
                set: key("task_table"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(1))],
                }],
            },
        )
        .expect("row append");
    assert_eq!(
        select(&kernel, Selector::AttrPresence { attr: key("log") }),
        BTreeSet::from([first.0])
    );
    kernel
        .execute(
            0,
            &subject(),
            &Command::CellsAppend {
                node: first,
                attr: key("reading"),
                cells: vec![(0, Value::F64(0.5))],
            },
        )
        .expect("point append");
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // A user action moves one node.
    action(&mut kernel, first, "start");
    assert_eq!(by_task_state(&kernel, "running"), BTreeSet::from([first.0]));
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // A GUARD-derived motion: arm the guard while `second` is still
    // `running` (σ = `failed` not reached), then let it fail — the edge
    // fires `auto_done` on the running `first`, and no ACTION record names
    // `first`. (The other order — armed on a source already in σ — fires at
    // the link; DEC-10, `guard_arming.rs`.)
    action(&mut kernel, second, "start");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: second,
                dst: first,
                kind: lattice_engine::dispatch::kinds::GUARD,
                aux: 0,
                guard: Some(GuardParams::new(key("failed"), key("auto_done"))),
            },
        )
        .expect("guard edge");
    assert_eq!(
        by_task_state(&kernel, "running"),
        BTreeSet::from([first.0, second.0])
    );
    action(&mut kernel, second, "fail");
    assert_eq!(
        kernel.state().machine().state_key_of(first).unwrap(),
        key("done"),
        "the derived motion happened"
    );
    assert_eq!(
        by_task_state(&kernel, "done"),
        BTreeSet::from([first.0]),
        "and the view saw it"
    );
    assert!(by_task_state(&kernel, "running").is_empty());
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // A MIRROR-derived motion: `echo` copies the state of the task it
    // mirrors — a state change the unit's records never name for `echo`. The
    // edge is asserted while the states already differ, so the first copy is
    // the link itself (DEC-10); the second comes with `third`'s motion.
    let echo = roster.add("project", create(&mut kernel, "project", None, vec![]));
    let third = roster.add(
        "task",
        create(&mut kernel, "task", Some(project.0), title("third")),
    );
    action(&mut kernel, third, "start");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: third,
                dst: echo,
                kind: lattice_engine::dispatch::kinds::MIRROR,
                aux: 0,
                guard: None,
            },
        )
        .expect("mirror edge");
    assert_eq!(
        kernel.state().machine().state_key_of(echo).unwrap(),
        key("running"),
        "copied at the link"
    );
    assert_eq!(
        manual_by_state(&kernel, "project", "open"),
        BTreeSet::from([project.0])
    );
    assert_eq!(
        select(
            &kernel,
            Selector::ByState {
                node_type: key("project"),
                state: key("running")
            }
        ),
        BTreeSet::from([echo.0]),
        "and the view saw the copy at the link"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);
    action(&mut kernel, third, "fail");
    assert_eq!(
        kernel.state().machine().state_key_of(echo).unwrap(),
        key("failed"),
        "the mirror copied the state"
    );
    assert_eq!(
        select(
            &kernel,
            Selector::ByState {
                node_type: key("project"),
                state: key("failed")
            }
        ),
        BTreeSet::from([echo.0]),
        "and the view saw it"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // An engine-authored spawn: the child enters every view it belongs to.
    kernel
        .execute(
            0,
            &subject(),
            &Command::Action {
                node: bare,
                transition: key("spawn_sub"),
                actor: ActorClass::Human,
                payload: None,
            },
        )
        .expect("spawn");
    let child = kernel.state().arrays().children_of(bare)[0];
    roster.add("subtask", child);
    assert_eq!(
        select(
            &kernel,
            Selector::ByState {
                node_type: key("subtask"),
                state: key("live")
            }
        ),
        BTreeSet::from([child.0]),
        "a spawned node is indexed at once"
    );
    assert_eq!(
        select(
            &kernel,
            Selector::SetPresence {
                set: key("task_table")
            }
        ),
        BTreeSet::from([first.0, second.0, bare.0, third.0, child.0]),
        "the subtask inherits `task`'s sets (SGT-11.2)"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // An explicit txn. The scratch's views follow the scratch's writes —
    // what the session itself selects — while the live views stand still.
    let live_before = views(&kernel);
    let scratch_views = |kernel: &mut Kernel| kernel.read_state(5).indices().render();
    let amount_holders = |kernel: &mut Kernel, session: u64| {
        select_nodes_from(
            kernel.read_state(session),
            &Selector::AttrPresence {
                attr: key("amount"),
            },
        )
        .expect("select")
        .nodes()
        .expect("a set")
    };
    kernel.begin_txn(5).expect("begin");
    assert_eq!(
        scratch_views(&mut kernel),
        live_before,
        "a fresh scratch mirrors the live views"
    );
    assert_eq!(amount_holders(&mut kernel, 5), BTreeSet::from([bare.0]));
    kernel
        .execute(
            5,
            &subject(),
            &Command::AttrSet {
                node: project,
                attr: key("amount"),
                value: Value::I64(5),
            },
        )
        .expect("in txn");
    assert_ne!(
        scratch_views(&mut kernel),
        live_before,
        "the scratch's view followed the scratch's write"
    );
    assert_eq!(
        amount_holders(&mut kernel, 5),
        BTreeSet::from([bare.0, project.0]),
        "the session reads its own write through the view"
    );
    assert_eq!(
        amount_holders(&mut kernel, 0),
        BTreeSet::from([bare.0]),
        "the live state does not see it yet"
    );
    kernel.rollback_txn(5).expect("rollback");
    assert_eq!(
        views(&kernel),
        live_before,
        "rollback leaves the live views alone"
    );

    kernel.begin_txn(5).expect("begin");
    kernel
        .execute(
            5,
            &subject(),
            &Command::AttrSet {
                node: project,
                attr: key("amount"),
                value: Value::I64(5),
            },
        )
        .expect("in txn");
    kernel.commit_txn(5).expect("commit");
    assert_eq!(
        select(
            &kernel,
            Selector::AttrPresence {
                attr: key("amount")
            }
        ),
        BTreeSet::from([bare.0, project.0]),
        "commit moved the live view"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);

    // A cascade delete: the task and its spawned child leave every view.
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: bare,
                cascade: true,
            },
        )
        .expect("cascade delete");
    assert!(
        !kernel.state().arrays().is_alive(child),
        "the spawned child went with its parent"
    );
    assert!(
        select(
            &kernel,
            Selector::ByState {
                node_type: key("subtask"),
                state: key("live")
            }
        )
        .is_empty(),
        "the child left the view"
    );
    assert_eq!(
        select(
            &kernel,
            Selector::AttrPresence {
                attr: key("amount")
            }
        ),
        BTreeSet::from([project.0]),
        "the task left the view; the project, which never left, stays"
    );
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}

/// A set a type INHERITS counts for `set_presence` (SPEC-01 §11: effective
/// attributes include the parent chain's sets): a type with its own sets
/// only, and a child inheriting them, are indexed by exactly those.
#[test]
fn set_presence_counts_the_sets_a_type_inherits() {
    let (_dir, mut kernel) = fresh("set_presence", true);
    let node_type = |key_name: &str, parent: Option<&str>, sets: Vec<&str>| {
        SchemaOp::CreateNodeType(lattice_schema::entities::NodeType {
            key: key(key_name),
            display_name: key_name.to_string(),
            parent_type: parent.map(key),
            state_model: key("sub_flow"),
            attribute_sets: sets.into_iter().map(key).collect(),
            key_type: key("ordinal"),
            state_locks: vec![],
        })
    };
    schema(
        &mut kernel,
        vec![
            node_type("feed", None, vec!["scores"]),
            node_type("entry", Some("feed"), vec![]),
        ],
    );
    let mut roster = Roster::default();
    let project = roster.add("project", create(&mut kernel, "project", None, vec![]));
    let task = roster.add(
        "task",
        create(&mut kernel, "task", Some(project.0), title("t")),
    );
    let feed = roster.add("feed", create(&mut kernel, "feed", None, vec![]));
    let entry = roster.add("entry", create(&mut kernel, "entry", Some(feed.0), vec![]));

    let members =
        |kernel: &Kernel, set: &str| select(kernel, Selector::SetPresence { set: key(set) });
    // By the hand-written table: `scores` is own for task and feed, and
    // inherited by entry; nothing of the feed family has task_meta.
    assert_eq!(
        members(&kernel, "scores"),
        BTreeSet::from([task.0, feed.0, entry.0])
    );
    assert_eq!(
        members(&kernel, "task_meta"),
        BTreeSet::from([project.0, task.0])
    );
    assert_eq!(members(&kernel, "task_table"), BTreeSet::from([task.0]));
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}

// -- replay identity -----------------------------------------------------------------

/// Open rebuilds the views from the journal and they come back identical in
/// every layer state (tail only, parts only, parts + tail) — the state digest
/// includes them.
#[test]
fn index_views_rebuild_identically_from_the_journal_after_a_restart() {
    let dir = test_dir("index_replay");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    ops.extend(index_ops());
    schema(&mut kernel, ops);
    assert_eq!(kernel.index_rebuilds(), 1, "the schema txn built them once");
    let project = create(&mut kernel, "project", None, vec![]);
    let mut roster = Roster::default();
    roster.add("project", project);
    for i in 0..5 {
        let task = roster.add(
            "task",
            create(
                &mut kernel,
                "task",
                Some(project.0),
                title(&format!("t{i}")),
            ),
        );
        if i % 2 == 0 {
            action(&mut kernel, task, "start");
        }
    }
    let tail_only = digest(kernel.state());
    assert!(
        tail_only.contains("idx_task_state"),
        "the digest covers the views"
    );

    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(
        kernel.index_rebuilds(),
        2,
        "one rebuild at open, one more when the pre-checkpoint schema txn replays"
    );
    assert_eq!(
        digest(kernel.state()),
        tail_only,
        "tail only: replay identity"
    );

    kernel.checkpoint().expect("checkpoint");
    let parts_only = digest(kernel.state());
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(digest(kernel.state()), parts_only, "parts only");
    assert_eq!(
        kernel.index_rebuilds(),
        1,
        "the schema txn is in the snapshot now: one rebuild, at open"
    );

    let more = roster.add(
        "task",
        create(&mut kernel, "task", Some(project.0), title("late")),
    );
    action(&mut kernel, more, "spawn_sub");
    roster.add("subtask", kernel.state().arrays().children_of(more)[0]);
    let both = digest(kernel.state());
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(digest(kernel.state()), both, "parts + tail");
    assert_views_equal_the_manual_filters(&kernel, &roster);
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}

/// A seeded random command log with indices declared, dropped and rebuilt in
/// the middle of it: the state the live process reached equals what three
/// fresh opens replay from the journal — views included.
#[test]
fn a_random_log_with_indices_replays_identically() {
    struct Lcg(u64);
    impl Lcg {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }
    let dir = test_dir("index_random_log");
    let mut rng = Lcg(0x5EED_D315);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops());
    let project = create(&mut kernel, "project", None, vec![]);
    let mut live: Vec<NodeId> = Vec::new();
    let mut amounts: BTreeMap<u32, i64> = BTreeMap::new();
    for step in 0..600u64 {
        match step {
            150 => schema(&mut kernel, index_ops()),
            400 => schema(
                &mut kernel,
                vec![
                    SchemaOp::DropIndex {
                        index_key: key("idx_title"),
                    },
                    SchemaOp::DropIndex {
                        index_key: key("idx_task_state"),
                    },
                    by_state("idx_task_state", "task"),
                    attr_presence("idx_title", "title"),
                ],
            ),
            _ => {}
        }
        if live.is_empty() {
            live.push(create(&mut kernel, "task", Some(project.0), title("seed")));
            continue;
        }
        let node = live[rng.below(live.len() as u64) as usize];
        let try_action = |kernel: &mut Kernel, transition: &str| {
            let _ = kernel.execute(
                0,
                &subject(),
                &Command::Action {
                    node,
                    transition: key(transition),
                    actor: ActorClass::Human,
                    payload: None,
                },
            );
        };
        match rng.below(9) {
            0 => {
                let next = amounts.get(&node.0).copied().unwrap_or(0) + 1;
                amounts.insert(node.0, next);
                kernel
                    .execute(
                        0,
                        &subject(),
                        &Command::AttrSet {
                            node,
                            attr: key("amount"),
                            value: Value::I64(next),
                        },
                    )
                    .expect("amount");
            }
            1 => {
                kernel
                    .execute(
                        0,
                        &subject(),
                        &Command::RowAppend {
                            node,
                            set: key("task_table"),
                            rows: vec![Row {
                                k_skip: u32::try_from(rng.below(2)).expect("small"),
                                cells: vec![
                                    (key("log"), Value::I64(rng.below(1000) as i64)),
                                    (key("reading"), Value::F64(0.5)),
                                ],
                            }],
                        },
                    )
                    .expect("row append");
            }
            2 => {
                kernel
                    .execute(
                        0,
                        &subject(),
                        &Command::RowAppend {
                            node,
                            set: key("scores"),
                            rows: vec![Row {
                                k_skip: 0,
                                cells: vec![(key("score"), Value::I64(rng.below(100) as i64))],
                            }],
                        },
                    )
                    .expect("score row");
            }
            3 => {
                kernel
                    .execute(
                        0,
                        &subject(),
                        &Command::AttrSet {
                            node,
                            attr: key("title"),
                            value: Value::str(format!("t{}", rng.below(50))).unwrap(),
                        },
                    )
                    .expect("title");
            }
            4 | 5 => {
                // State motions — refused when the node is not in the from-state.
                try_action(&mut kernel, "start");
                try_action(&mut kernel, "fail");
            }
            6 => {
                let parent = live[rng.below(live.len() as u64) as usize];
                if kernel.state().machine().state_key_of(parent).unwrap() == key("open")
                    && let Reply::Action { spawned, .. } = action(&mut kernel, parent, "spawn_sub")
                {
                    live.extend(spawned);
                }
            }
            7 => {
                // A leaf leaves; refused with dependents otherwise.
                let removed = kernel
                    .execute(
                        0,
                        &subject(),
                        &Command::DeleteNode {
                            node,
                            cascade: false,
                        },
                    )
                    .is_ok();
                if removed {
                    live.retain(|n| *n != node);
                }
            }
            _ => live.push(create(
                &mut kernel,
                "task",
                Some(project.0),
                title(&format!("t{}", step)),
            )),
        }
        if step % 100 == 99 {
            assert_rebuild_is_identity(&mut kernel);
        }
    }
    assert!(
        !live.is_empty(),
        "the log kept a live world: {} nodes",
        live.len()
    );
    for state in TASK_STATES {
        assert_eq!(
            by_task_state(&kernel, state),
            manual_by_state(&kernel, "task", state),
            "live: state {state}"
        );
    }
    for attr in ["title", "amount", "log"] {
        assert_eq!(
            select(&kernel, Selector::AttrPresence { attr: key(attr) }),
            manual_presence(&kernel, attr),
            "live: {attr}"
        );
    }
    let live_digest = digest(kernel.state());
    kernel.close().expect("close");

    for copy in 0..3 {
        let (mut reopened, report) = Kernel::open(&dir, options()).expect("reopen");
        assert!(
            report.txns_replayed > 0,
            "copy {copy}: the journal had work to do"
        );
        assert_eq!(digest(reopened.state()), live_digest, "fresh copy {copy}");
        assert_rebuild_is_identity(&mut reopened);
        reopened.close().expect("close");
    }
}

// -- SGT-12.2 (DEC-09) -------------------------------------------------------------

/// SGT-12.2: an IndexDef view is derived state and never the authority.
/// Dropped and recreated, reopened after a restart, rebuilt on request —
/// every selector answers identically before and after, and each rebuild of
/// the live views is one `kernel.index_rebuilt` event (at open the count
/// rides on `kernel.opened`).
#[test]
fn sgt_12_2_an_index_is_a_derived_view_and_every_rebuild_is_logged() {
    const DB: u32 = 3_152;
    install_capture_subscriber();
    let dir = test_dir("sgt_12_2");
    let mut kernel = Kernel::create(&dir, DB, options()).expect("create database");
    let mut ops = schema_ops();
    ops.extend(index_ops());
    schema(&mut kernel, ops);
    let project = create(&mut kernel, "project", None, vec![]);
    let mut tasks = Vec::new();
    for i in 0..6 {
        let task = create(
            &mut kernel,
            "task",
            Some(project.0),
            title(&format!("t{i}")),
        );
        if i % 2 == 0 {
            action(&mut kernel, task, "start");
        }
        tasks.push(task);
    }
    let selectors = [
        Selector::ByState {
            node_type: key("task"),
            state: key("open"),
        },
        Selector::ByState {
            node_type: key("task"),
            state: key("running"),
        },
        Selector::AttrPresence { attr: key("title") },
        Selector::SetPresence {
            set: key("task_table"),
        },
    ];
    let answers = |kernel: &Kernel| -> Vec<BTreeSet<u32>> {
        selectors
            .iter()
            .map(|s| select(kernel, s.clone()))
            .collect()
    };
    let marker = format!("\"database_id\":{DB}");
    let lines = |event: &str| -> Vec<String> {
        captured_lines(&marker)
            .into_iter()
            .filter(|l| l.contains(&format!("\"event\":\"{event}\"")))
            .collect()
    };

    let want = answers(&kernel);
    assert_eq!(want[0].len(), 3, "three tasks sit `open`, three `running`");
    assert_eq!(want[3].len(), 6, "every task type references task_table");
    // The schema txn that declared the indices built them: one event.
    let rebuilt = lines("kernel.index_rebuilt");
    assert_eq!(rebuilt.len(), 1, "{rebuilt:#?}");
    assert!(
        rebuilt[0].contains("\"reason\":\"schema_txn\""),
        "{}",
        rebuilt[0]
    );

    // Dropped and recreated — one more event, identical answers.
    schema(
        &mut kernel,
        vec![
            SchemaOp::DropIndex {
                index_key: key("idx_task_state"),
            },
            by_state("idx_task_state", "task"),
        ],
    );
    assert_eq!(answers(&kernel), want);
    let rebuilt = lines("kernel.index_rebuilt");
    assert_eq!(rebuilt.len(), 2, "{rebuilt:#?}");
    assert!(
        rebuilt[1].contains("\"reason\":\"schema_txn\""),
        "{}",
        rebuilt[1]
    );
    assert!(rebuilt[1].contains("\"views\":8"), "{}", rebuilt[1]);

    // Rebuilt on request — one more event, identical answers.
    kernel.rebuild_indices().expect("rebuild");
    assert_eq!(answers(&kernel), want);
    let rebuilt = lines("kernel.index_rebuilt");
    assert_eq!(rebuilt.len(), 3, "{rebuilt:#?}");
    assert!(
        rebuilt[2].contains("\"reason\":\"explicit\""),
        "{}",
        rebuilt[2]
    );

    // Reopened: the views are rebuilt from the journal, not trusted — the
    // count is on the open event (open, plus the replayed pre-checkpoint
    // schema txns).
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(answers(&kernel), want);
    let opened = lines("kernel.opened");
    assert_eq!(opened.len(), 1, "{opened:#?}");
    assert!(opened[0].contains("\"index_rebuilds\":3"), "{}", opened[0]);

    kernel.checkpoint().expect("checkpoint");
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen from parts");
    assert_eq!(answers(&kernel), want);
    let opened = lines("kernel.opened");
    assert_eq!(opened.len(), 2, "{opened:#?}");
    assert!(
        opened[1].contains("\"index_rebuilds\":1"),
        "the checkpoint holds the schema txns now: {}",
        opened[1]
    );
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}

/// ED-35: a grant changes nothing an IndexDef view reads, so a txn of grants
/// alone leaves the views exactly as they were — no rebuild, no rebuild
/// event. Any other schema txn still rebuilds (an op kind not known to be
/// view-irrelevant always does).
#[test]
fn grants_do_not_rebuild_the_index_views() {
    const DB: u32 = 3_155;
    install_capture_subscriber();
    let dir = test_dir("ed35_grants");
    let mut kernel = Kernel::create(&dir, DB, options()).expect("create database");
    let mut ops = schema_ops();
    ops.extend(index_ops());
    schema(&mut kernel, ops);
    let project = create(&mut kernel, "project", None, vec![]);
    let task = roster_task(&mut kernel, project);
    let views_before = views(&kernel);
    let marker = format!("\"database_id\":{DB}");
    let rebuild_events = || {
        captured_lines(&marker)
            .into_iter()
            .filter(|l| l.contains("\"event\":\"kernel.index_rebuilt\""))
            .count()
    };

    schema(
        &mut kernel,
        vec![lattice_schema::entities::Role {
            key: key("reader"),
            scopes: vec![lattice_schema::entities::Scope::ReadSubtree],
        }]
        .into_iter()
        .map(SchemaOp::CreateRole)
        .collect(),
    );
    let after_role = (kernel.index_rebuilds(), rebuild_events());
    let views_after_role = views(&kernel);

    let grant = lattice_schema::entities::Grant {
        role: key("reader"),
        subject: "agent_7".into(),
        target: lattice_schema::entities::GrantTarget::Graph(key("pm")),
    };
    for _ in 0..3 {
        kernel
            .execute(
                0,
                &subject(),
                &Command::Grant {
                    grant: grant.clone(),
                },
            )
            .expect("grant");
    }
    kernel
        .execute(
            0,
            &subject(),
            &Command::Revoke {
                role: key("reader"),
                subject: "agent_7".into(),
                target: lattice_schema::entities::GrantTarget::Graph(key("pm")),
            },
        )
        .expect("revoke");
    assert_eq!(
        kernel.index_rebuilds(),
        after_role.0,
        "no grant rebuilt the views"
    );
    assert_eq!(rebuild_events(), after_role.1, "no grant logged a rebuild");
    assert_eq!(views(&kernel), views_after_role, "the views are untouched");
    assert_eq!(
        views_after_role, views_before,
        "… and a role did not change them either"
    );

    // A txn that carries a grant AND a real op rebuilds — once.
    schema(
        &mut kernel,
        vec![
            SchemaOp::GrantOp(grant),
            by_state("idx_project_state", "project"),
        ],
    );
    assert_eq!(kernel.index_rebuilds(), after_role.0 + 1);
    assert_eq!(rebuild_events(), after_role.1 + 1);
    assert_views_equal_the_manual_filters(&kernel, &single_roster(project, task));
    assert_rebuild_is_identity(&mut kernel);
    kernel.close().expect("close");
}
