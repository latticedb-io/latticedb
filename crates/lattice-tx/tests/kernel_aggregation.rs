//! T-318, the half that does not wait on the access-control decision —
//! aggregation and cross-graph edges. `children_state` (SPEC-01 §13) was
//! evaluated and never re-read: nothing looked at a parent again when a child
//! moved, was created or was deleted, so a guard blocked by an aggregation
//! never fired when the block cleared (DEC-10) and the parent's `Enabled`
//! flips were never announced. And a child created with a foreign graph was
//! accepted — journaled in one graph, held in another (SPEC-01 §15).

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, EventKind, Kernel, Read, ReadReply, Reply, codes};

type Refusal = Result<Reply, lattice_tx::KernelError>;

fn key_of(k: &str) -> Key {
    key(k)
}

fn create(kernel: &mut Kernel, graph: &str, node_type: &str, parent: Option<NodeId>) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key_of(graph),
                node_type: key_of(node_type),
                parent,
                attrs: vec![],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

fn action(kernel: &mut Kernel, node: NodeId, transition: &str) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Action {
            node,
            transition: key_of(transition),
            actor: ActorClass::Human,
            payload: None,
        },
    )
}

fn set(kernel: &mut Kernel, node: NodeId, attr: &str, value: Value) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node,
                attr: key_of(attr),
                value,
            },
        )
        .expect("attr set");
}

fn state_of(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("state")
        .to_string()
}

/// The aggregation rule and a human `archive` on a project that needs it.
fn archive_ops() -> Vec<SchemaOp> {
    let mut ops = schema_ops();
    ops.push(SchemaOp::CreateRule(NamedRule {
        key: key_of("all_children_done"),
        form: PredicateForm::ChildrenState {
            success: true,
            expect_all: true,
        },
    }));
    ops.push(SchemaOp::CreateRule(NamedRule {
        key: key_of("any_child_done"),
        form: PredicateForm::ChildrenState {
            success: true,
            expect_all: false,
        },
    }));
    for (name, actors) in [
        ("archive", vec![ActorClass::Human]),
        ("auto_archive", Vec::new()),
    ] {
        ops.push(SchemaOp::AddTransition(
            Transition::new(
                key_of(name),
                key_of("task_flow"),
                key_of("open"),
                key_of("running"),
                vec![key_of("all_children_done")],
                actors,
                None,
                TransitionTiming::default(),
                Vec::new(),
            )
            .expect("shape"),
        ));
    }
    ops.push(SchemaOp::AddTransition(
        Transition::new(
            key_of("any_archive"),
            key_of("task_flow"),
            key_of("open"),
            key_of("running"),
            vec![key_of("any_child_done")],
            vec![ActorClass::Human],
            None,
            TransitionTiming::default(),
            Vec::new(),
        )
        .expect("shape"),
    ));
    ops
}

fn open(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: archive_ops() })
        .expect("schema");
    (dir, kernel)
}

/// A titled, funded task under `parent`, started (in `running`).
fn running_task(kernel: &mut Kernel, parent: NodeId, title: &str) -> NodeId {
    let task = create(kernel, "pm", "task", Some(parent));
    set(kernel, task, "title", Value::str(title).expect("title"));
    set(kernel, task, "amount", Value::I64(20));
    action(kernel, task, "start").expect("start");
    task
}

/// The rules BLOCKERS names as unmet on a node.
fn unmet(kernel: &mut Kernel, node: NodeId) -> Vec<String> {
    match kernel.read(0, &Read::Blockers { node }).expect("blockers") {
        ReadReply::Blockers(list) => list
            .into_iter()
            .filter(|b| b.kind == "unmet_rule")
            .filter_map(|b| b.transition.map(|k| k.to_string()))
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// `Enabled` events on `node` since `lsn`: `(transition, enabled)`.
fn enabled_flips(kernel: &mut Kernel, node: NodeId, lsn: u64) -> Vec<(String, bool)> {
    kernel
        .watch_events_since(lsn, 10_000)
        .iter()
        .filter(|w| w.event.node == node && w.event.kind == EventKind::Enabled)
        .map(|w| {
            (
                w.event.transition.as_ref().map(|k| k.as_str().to_string()),
                w.event.enabled,
            )
        })
        .filter_map(|(t, e)| Some((t?, e?)))
        .collect()
}

/// SGT-13.4: `children_state(success, all)` over three children flips
/// false → true exactly when the third reaches the success terminal — and
/// back when a child is created, and forth when one is deleted.
#[test]
fn sgt_13_4_children_state_flips_exactly_when_the_third_child_succeeds() {
    let (_dir, mut kernel) = open("aggregation");
    let project = create(&mut kernel, "pm", "project", None);
    // No children: not "all".
    let err = action(&mut kernel, project, "archive").expect_err("no children");
    assert_eq!(err.code, codes::REQUIREMENTS_UNMET, "{err}");
    let tasks: Vec<NodeId> = ["a", "b", "c"]
        .into_iter()
        .map(|t| running_task(&mut kernel, project, t))
        .collect();
    for (i, &task) in tasks.iter().enumerate() {
        action(&mut kernel, task, "complete").expect("done");
        if i < 2 {
            let lsn = kernel.last_lsn();
            let err = action(&mut kernel, project, "archive").expect_err("not all yet");
            assert_eq!(err.code, codes::REQUIREMENTS_UNMET, "{err}");
            assert!(format!("{err}").contains("all_children_done"), "{err}");
            assert!(
                enabled_flips(&mut kernel, project, lsn).is_empty(),
                "nothing enabled on the parent yet"
            );
        }
    }
    // BLOCKERS agrees on both sides of the flip.
    assert!(
        !unmet(&mut kernel, project).contains(&"archive".to_string()),
        "the third child's success cleared it"
    );
    action(&mut kernel, project, "archive").expect("all three done");

    // `any` flips with the first child.
    let (_dir, mut kernel) = open("aggregation-any");
    let project = create(&mut kernel, "pm", "project", None);
    let first = running_task(&mut kernel, project, "a");
    let _second = running_task(&mut kernel, project, "b");
    let err = action(&mut kernel, project, "any_archive").expect_err("none yet");
    assert_eq!(err.code, codes::REQUIREMENTS_UNMET, "{err}");
    action(&mut kernel, first, "complete").expect("done");
    action(&mut kernel, project, "any_archive").expect("one is enough");

    // A new child flips `all` back to false.
    let (_dir, mut kernel) = open("aggregation-new-child");
    let project = create(&mut kernel, "pm", "project", None);
    for t in ["a", "b"] {
        let task = running_task(&mut kernel, project, t);
        action(&mut kernel, task, "complete").expect("done");
    }
    let third = running_task(&mut kernel, project, "c");
    let err = action(&mut kernel, project, "archive").expect_err("three children, one open");
    assert_eq!(err.code, codes::REQUIREMENTS_UNMET, "{err}");
    // Deleting the open one leaves two done children: `all` again.
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: third,
                cascade: true,
            },
        )
        .expect("delete the open child");
    action(&mut kernel, project, "archive").expect("two children, both done");
    kernel.close().expect("close");
}

/// A guard blocked by an aggregation fires the moment the block clears
/// (DEC-10) — with no command on the guarded node at all.
#[test]
fn a_guard_blocked_by_an_aggregation_fires_when_the_last_child_succeeds() {
    let (dir, mut kernel) = open("aggregation-guard");
    let project = create(&mut kernel, "pm", "project", None);
    let tasks: Vec<NodeId> = ["a", "b", "c"]
        .into_iter()
        .map(|t| running_task(&mut kernel, project, t))
        .collect();
    // The source reaches σ first. It is a project of its own — a child of
    // the guarded one would itself count in the aggregation.
    let source = create(&mut kernel, "pm", "project", None);
    set(
        &mut kernel,
        source,
        "title",
        Value::str("s").expect("title"),
    );
    action(&mut kernel, source, "start").expect("running");
    action(&mut kernel, source, "fail").expect("failed — σ");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: source,
                dst: project,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(GuardParams::new(key_of("failed"), key_of("auto_archive"))),
            },
        )
        .expect("the link: armed, blocked by the aggregation");
    assert_eq!(state_of(&kernel, project), "open", "armed, blocked");
    for (i, task) in tasks.iter().copied().enumerate() {
        let lsn = kernel.last_lsn();
        action(&mut kernel, task, "complete").expect("done");
        if i < 2 {
            assert_eq!(state_of(&kernel, project), "open", "still blocked");
        } else {
            assert_eq!(
                state_of(&kernel, project),
                "running",
                "the third child's success fired it — at that unit"
            );
            // The flips are exactly those of moving `open` → `running` — the
            // guarded transition itself never shows up as "enabled": it fired.
            assert_eq!(
                enabled_flips(&mut kernel, project, lsn),
                vec![
                    ("fail".to_string(), true),
                    ("any_archive".to_string(), false),
                    ("spawn_sub".to_string(), false),
                ]
            );
        }
    }
    let live = digest(kernel.state());
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(
        digest(reopened.state()),
        live,
        "replay derives the same firing"
    );
    reopened.close().expect("close");

    // The other way the block clears: a child is deleted. Two done and one
    // open; deleting the open one leaves "all done".
    let (_dir, mut kernel) = open("aggregation-guard-delete");
    let project = create(&mut kernel, "pm", "project", None);
    let a = running_task(&mut kernel, project, "a");
    let b = running_task(&mut kernel, project, "b");
    let open_child = create(&mut kernel, "pm", "task", Some(project));
    action(&mut kernel, a, "complete").expect("done");
    action(&mut kernel, b, "complete").expect("done");
    let source = create(&mut kernel, "pm", "project", None);
    set(
        &mut kernel,
        source,
        "title",
        Value::str("s").expect("title"),
    );
    action(&mut kernel, source, "start").expect("running");
    action(&mut kernel, source, "fail").expect("failed — σ");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: source,
                dst: project,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(GuardParams::new(key_of("failed"), key_of("auto_archive"))),
            },
        )
        .expect("the link: armed, blocked");
    assert_eq!(state_of(&kernel, project), "open");
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: open_child,
                cascade: true,
            },
        )
        .expect("delete the open child");
    assert_eq!(
        state_of(&kernel, project),
        "running",
        "the deletion cleared the block: the guard fired"
    );
    kernel.close().expect("close");
}

/// The parent's `Enabled` flips are announced exactly when they happen, and
/// against what the parent really had: enabled when the last child succeeds,
/// disabled when a child is created, enabled again when that child is
/// deleted. After a reopen the index is warm: no phantom flips.
#[test]
fn the_parent_s_enabled_flips_are_announced_exactly_then() {
    let (_dir, mut kernel) = open("aggregation-enabled");
    let project = create(&mut kernel, "pm", "project", None);
    let a = running_task(&mut kernel, project, "a");
    let b = running_task(&mut kernel, project, "b");
    action(&mut kernel, a, "complete").expect("done");
    let lsn = kernel.last_lsn();
    action(&mut kernel, b, "complete").expect("done");
    assert_eq!(
        enabled_flips(&mut kernel, project, lsn),
        vec![("archive".to_string(), true)],
        "enabled with the last child's success"
    );
    // A new child: `all` is false again.
    let lsn = kernel.last_lsn();
    let c = running_task(&mut kernel, project, "c");
    assert_eq!(
        enabled_flips(&mut kernel, project, lsn),
        vec![("archive".to_string(), false)],
        "disabled while a child is not done"
    );
    // A child's own motion is not the parent's flip: starting `c` again
    // (already running) is refused; completing it flips the parent forth.
    let lsn = kernel.last_lsn();
    action(&mut kernel, c, "complete").expect("done");
    assert_eq!(
        enabled_flips(&mut kernel, project, lsn),
        vec![("archive".to_string(), true)]
    );
    // A fresh database, two done and one open: deleting the open one flips it.
    let (dir, mut kernel) = open("aggregation-enabled-delete");
    let project = create(&mut kernel, "pm", "project", None);
    let a = running_task(&mut kernel, project, "a");
    let b = running_task(&mut kernel, project, "b");
    let open_child = create(&mut kernel, "pm", "task", Some(project));
    action(&mut kernel, a, "complete").expect("done");
    action(&mut kernel, b, "complete").expect("done");
    let lsn = kernel.last_lsn();
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: open_child,
                cascade: true,
            },
        )
        .expect("delete the open child");
    assert_eq!(
        enabled_flips(&mut kernel, project, lsn),
        vec![("archive".to_string(), true)],
        "enabled when the last non-done child is gone"
    );
    // Warm at open: after a reopen a write no rule of the parent reads
    // announces nothing. (`title` IS read — by `start` — so it is set
    // before the reopen.)
    set(
        &mut kernel,
        project,
        "title",
        Value::str("p").expect("title"),
    );
    kernel.close().expect("close");
    let mut reopened = Kernel::open(&dir, options()).expect("reopen").0;
    let lsn = reopened.last_lsn();
    set(&mut reopened, project, "owner", Value::NodeRef(project));
    assert!(
        enabled_flips(&mut reopened, project, lsn).is_empty(),
        "no phantom flip after a reopen"
    );
    reopened.close().expect("close");
}

/// A child moved by the ENGINE — a guard firing inside an `ADVANCE_TIME`
/// unit, where no record names the child — flips the parent's enabled set
/// just the same: the unit's records alone would not reach the parent.
#[test]
fn a_child_s_derived_motion_flips_the_parent_s_enabled_set() {
    let (_dir, mut kernel) = open("aggregation-derived");
    let project = create(&mut kernel, "pm", "project", None);
    let a = running_task(&mut kernel, project, "a");
    let b = running_task(&mut kernel, project, "b");
    let c = running_task(&mut kernel, project, "c");
    action(&mut kernel, a, "complete").expect("done");
    action(&mut kernel, b, "complete").expect("done");
    let source = create(&mut kernel, "pm", "project", None);
    set(
        &mut kernel,
        source,
        "title",
        Value::str("s").expect("title"),
    );
    action(&mut kernel, source, "start").expect("running");
    action(&mut kernel, source, "fail").expect("failed — σ");
    let mut guard = GuardParams::new(key_of("failed"), key_of("auto_done"));
    guard.lag_ms = Some(86_400_000);
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: source,
                dst: c,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(guard),
            },
        )
        .expect("armed at the link, blocked by the lag");
    assert_eq!(state_of(&kernel, c), "running");
    // The unit that moves `c` holds one record — the time record.
    let lsn = kernel.last_lsn();
    kernel
        .execute(
            0,
            &subject(),
            &Command::AdvanceTime {
                to_us: 86_400_000_000,
            },
        )
        .expect("a day passes");
    assert_eq!(state_of(&kernel, c), "done", "the guard fired `auto_done`");
    assert_eq!(
        enabled_flips(&mut kernel, project, lsn),
        vec![("archive".to_string(), true)],
        "the parent's flip is announced from the time unit"
    );
}

/// SGT-15.1 and SGT-15.3: a dependency edge may cross graphs; acyclicity is
/// database-global, and the second edge of a cross-graph cycle is refused
/// with the path.
#[test]
fn sgt_15_1_a_dependency_edge_crosses_graphs_and_acyclicity_is_global() {
    let dir = test_dir("cross-graph");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    ops.push(SchemaOp::CreateGraph(GraphSchema {
        key: key_of("hr"),
        display_name: "HR".into(),
        created_at_us: 0,
    }));
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("schema");
    let pm_project = create(&mut kernel, "pm", "project", None);
    let hr_project = create(&mut kernel, "hr", "project", None);
    let link = |kernel: &mut Kernel, src: NodeId, dst: NodeId| {
        kernel.execute(
            0,
            &subject(),
            &Command::Link {
                src,
                dst,
                kind: kinds::AND,
                aux: 0,
                guard: None,
            },
        )
    };
    link(&mut kernel, pm_project, hr_project).expect("pm → hr: accepted");
    let err = link(&mut kernel, hr_project, pm_project).expect_err("hr → pm closes a cycle");
    assert_eq!(err.code, codes::CYCLE, "{err}");
    assert!(
        err.hint.contains("offending path") && err.hint.contains("→"),
        "the path: {err}"
    );
    // The two graphs are distinct — that is what made the cycle cross-graph.
    let graphs = kernel.state().arrays();
    assert_ne!(graphs.graph_of(pm_project).0, graphs.graph_of(hr_project).0);
    kernel.close().expect("close");
}

/// SGT-15.2: composition stays inside a graph. A child created under a parent
/// of another graph is refused `CONTAINMENT` — before, it was accepted and
/// journaled in one graph while held in another.
#[test]
fn sgt_15_2_composition_never_crosses_graphs() {
    let dir = test_dir("cross-graph-composition");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    ops.push(SchemaOp::CreateGraph(GraphSchema {
        key: key_of("hr"),
        display_name: "HR".into(),
        created_at_us: 0,
    }));
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("schema");
    let pm_project = create(&mut kernel, "pm", "project", None);
    let lsn = kernel.last_lsn();
    let err = kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key_of("hr"),
                node_type: key_of("task"),
                parent: Some(pm_project),
                attrs: vec![],
            },
        )
        .expect_err("a child of a `pm` node is a `pm` node");
    assert_eq!(err.code, codes::CONTAINMENT, "{err}");
    assert!(
        err.hint
            .contains("a child belongs to its parent's graph `pm`"),
        "{err}"
    );
    assert_eq!(kernel.last_lsn(), lsn, "nothing journaled");
    // The same node in its parent's graph is fine.
    create(&mut kernel, "pm", "task", Some(pm_project));
    kernel.close().expect("close");
}
