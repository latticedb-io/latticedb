//! DEC-10 (SPEC-01 §19) — a GUARD is evaluated whenever an input of its truth
//! changes, exactly as a transition's requirement gate is (BACKLOG ED-34,
//! found T-315): derived recomputation is order-insensitive (P15), so the
//! motion of a source, the assertion of the edge that watches it, and the
//! requirements of its τ must not depend on their order.
//!
//! - An edge asserted while its condition already holds is evaluated at once
//!   (a guard on a source already in σ, a mirror whose states differ).
//! - A guard blocked at arming fires when the block clears: its τ's
//!   requirements are met, or the target reaches τ's from-state.
//! - `BLOCKERS` (level-triggered) agrees with the firing path.
//! - Both orders reach the same state, and a restart replays it.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::{ActorClass, Transition, TransitionTiming};
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Kernel, Read, ReadReply, Reply, codes};
use std::collections::BTreeSet;

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<u32>, title: &str) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent: parent.map(NodeId),
                attrs: vec![(key("title"), Value::str(title).unwrap())],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

fn action(kernel: &mut Kernel, node: NodeId, transition: &str) {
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
        .unwrap_or_else(|e| panic!("action `{transition}` on {}: {e}", node.0));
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

fn link(kernel: &mut Kernel, src: NodeId, dst: NodeId, kind: u8, guard: Option<(&str, &str)>) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src,
                dst,
                kind,
                aux: 0,
                guard: guard.map(|(sigma, tau)| GuardParams::new(key(sigma), key(tau))),
            },
        )
        .expect("link");
}

fn state_of(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("state")
        .as_str()
        .to_string()
}

/// The transition keys BLOCKERS names as pending guards.
fn pending_guards(kernel: &mut Kernel, node: NodeId) -> BTreeSet<String> {
    match kernel.read(0, &Read::Blockers { node }).expect("blockers") {
        ReadReply::Blockers(list) => list
            .into_iter()
            .filter(|b| b.kind == "pending_guard")
            .filter_map(|b| b.transition.map(|k| k.as_str().to_string()))
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// The lag-pending blockers of a node: `(transition, detail)`.
fn lag_pending(kernel: &mut Kernel, node: NodeId) -> Vec<(String, String)> {
    match kernel.read(0, &Read::Blockers { node }).expect("blockers") {
        ReadReply::Blockers(list) => list
            .into_iter()
            .filter(|b| b.kind == "lag_pending")
            .map(|b| {
                (
                    b.transition
                        .map(|k| k.as_str().to_string())
                        .unwrap_or_default(),
                    b.detail,
                )
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// A project with `n` titled tasks, all `running`.
fn running_tasks(kernel: &mut Kernel, n: usize) -> (NodeId, Vec<NodeId>) {
    let project = create(kernel, "project", None, "p");
    let tasks = (0..n)
        .map(|i| {
            let task = create(kernel, "task", Some(project.0), &format!("t{i}"));
            action(kernel, task, "start");
            task
        })
        .collect();
    (project, tasks)
}

/// An engine-armed twin of `close` (running → done) gated on two rules.
fn auto_close(kernel: &mut Kernel) {
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![SchemaOp::AddTransition(
                    Transition::new(
                        key("auto_close"),
                        key("task_flow"),
                        key("running"),
                        key("done"),
                        vec![key("amount_gte_10"), key("owner_set")],
                        vec![],
                        None,
                        TransitionTiming::default(),
                        vec![],
                    )
                    .expect("transition"),
                )],
            },
        )
        .expect("engine-armed transition with requirements");
}

fn meet_requirements(kernel: &mut Kernel, target: NodeId, source: NodeId) {
    set(kernel, target, "amount", Value::I64(20));
    set(kernel, target, "owner", Value::NodeRef(source));
}

/// A GUARD on a source that already sits in a TERMINAL σ fires at the link —
/// the only moment it ever could: nothing moves a terminal source again.
/// BLOCKERS agrees: the guard is not pending.
#[test]
fn a_guard_armed_on_a_source_already_in_sigma_fires_at_the_link() {
    let (_dir, mut kernel) = kernel("dec10_link_fire");
    let (project, tasks) = running_tasks(&mut kernel, 2);
    let [source, target] = [tasks[0], tasks[1]];
    action(&mut kernel, source, "fail");
    assert_eq!(state_of(&kernel, source), "failed");

    link(
        &mut kernel,
        source,
        target,
        kinds::GUARD,
        Some(("failed", "auto_done")),
    );
    assert_eq!(
        state_of(&kernel, target),
        "done",
        "fired by the link itself"
    );
    assert!(pending_guards(&mut kernel, target).is_empty());
    assert_eq!(state_of(&kernel, project), "open", "nothing else moved");
}

/// The derived truth of a database: every live node's type, state and parent,
/// and the live edge table — WITHOUT the per-node change counters and LSNs,
/// which record how many changes a node went through and so legitimately
/// differ between two histories (SPEC-01 §8: the re-run pattern keeps history
/// linear; confluence is about the truth, P15).
fn truth(kernel: &mut Kernel) -> String {
    match kernel
        .read(
            0,
            &Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("snapshot")
    {
        ReadReply::Snapshot(view) => {
            let nodes: Vec<String> = view
                .nodes
                .iter()
                .map(|n| {
                    format!(
                        "{} {:?} {:?} {:?}",
                        n.node, n.parent, n.type_key, n.state_key
                    )
                })
                .collect();
            let edges: Vec<String> = view
                .edges
                .iter()
                .map(|e| format!("{}->{} kind={}", e.src, e.dst, e.kind))
                .collect();
            format!("{}\n{}", nodes.join("\n"), edges.join("\n"))
        }
        other => panic!("{other:?}"),
    }
}

/// The two independent writes — the source's motion and the edge's assertion
/// — give ONE outcome in either order: a GUARD, and a MIRROR.
#[test]
fn the_order_of_the_motion_and_the_edge_does_not_matter() {
    let (_dir, mut linked_first) = kernel("dec10_link_first");
    let (_dir, mut moved_first) = kernel("dec10_move_first");
    let mut final_states = Vec::new();
    for (kernel, link_first) in [(&mut linked_first, true), (&mut moved_first, false)] {
        let (_project, tasks) = running_tasks(kernel, 3);
        let [source, target, idle] = [tasks[0], tasks[1], tasks[2]];
        let echo = create(kernel, "project", None, "echo");
        let guard = |kernel: &mut Kernel| {
            link(
                kernel,
                source,
                target,
                kinds::GUARD,
                Some(("failed", "auto_done")),
            );
            link(kernel, source, echo, kinds::MIRROR, None);
        };
        if link_first {
            guard(kernel);
            action(kernel, source, "fail");
        } else {
            action(kernel, source, "fail");
            guard(kernel);
        }
        assert_eq!(state_of(kernel, target), "done", "the guard fired");
        assert_eq!(state_of(kernel, echo), "failed", "the mirror copied");
        assert_eq!(
            state_of(kernel, idle),
            "running",
            "an unguarded task is untouched"
        );
        final_states.push(truth(kernel));
    }
    assert_eq!(
        final_states[0], final_states[1],
        "link-then-move and move-then-link reach the same truth"
    );
}

/// A MIRROR asserted while the states already differ copies at the link.
#[test]
fn a_mirror_linked_while_the_states_already_differ_copies_at_the_link() {
    let (_dir, mut kernel) = kernel("dec10_mirror");
    let (_project, tasks) = running_tasks(&mut kernel, 1);
    let source = tasks[0];
    action(&mut kernel, source, "fail");
    let echo = create(&mut kernel, "project", None, "echo");
    assert_eq!(state_of(&kernel, echo), "open");
    link(&mut kernel, source, echo, kinds::MIRROR, None);
    assert_eq!(
        state_of(&kernel, echo),
        "failed",
        "copied by the link itself"
    );
}

/// A guard blocked at arming — τ's requirements unmet, or the target outside
/// τ's from-state — fires the moment the block clears, and BLOCKERS names the
/// block until then. Either order of "arm" and "clear" ends in the same state.
#[test]
fn a_guard_blocked_at_arming_fires_when_the_block_clears() {
    let (_dir, mut kernel) = kernel("dec10_blocked");
    let (project, tasks) = running_tasks(&mut kernel, 3);
    let [source, target, late] = [tasks[0], tasks[1], tasks[2]];
    auto_close(&mut kernel);
    action(&mut kernel, source, "fail");

    // Blocked by unmet requirements: armed, named, not fired.
    link(
        &mut kernel,
        source,
        target,
        kinds::GUARD,
        Some(("failed", "auto_close")),
    );
    assert_eq!(state_of(&kernel, target), "running");
    assert_eq!(
        pending_guards(&mut kernel, target),
        BTreeSet::new(),
        "σ holds: the guard is armed, not pending"
    );
    set(&mut kernel, target, "amount", Value::I64(20));
    assert_eq!(state_of(&kernel, target), "running", "one rule still unmet");
    set(&mut kernel, target, "owner", Value::NodeRef(source));
    assert_eq!(
        state_of(&kernel, target),
        "done",
        "fired by the write that met the last requirement"
    );

    // Blocked by the from-state: the target is still `open` when the guard is
    // armed; its own `start` carries it into τ's from-state — and τ fires.
    let fresh = create(&mut kernel, "task", Some(project.0), "fresh");
    link(
        &mut kernel,
        source,
        fresh,
        kinds::GUARD,
        Some(("failed", "auto_done")),
    );
    assert_eq!(state_of(&kernel, fresh), "open");
    action(&mut kernel, fresh, "start");
    assert_eq!(
        state_of(&kernel, fresh),
        "done",
        "fired by the motion that reached τ's from-state"
    );

    // The other order — requirements met BEFORE the guard is armed — is the
    // same outcome (the link itself evaluates the guard).
    meet_requirements(&mut kernel, late, source);
    assert_eq!(state_of(&kernel, late), "running");
    link(
        &mut kernel,
        source,
        late,
        kinds::GUARD,
        Some(("failed", "auto_close")),
    );
    assert_eq!(state_of(&kernel, late), "done");
}

/// A guard armed at the link fires on replay too: the effect lives in the
/// journal (the `ADD_EDGE` record), so a restart reproduces it from the tail
/// and from a checkpoint alike.
#[test]
fn a_guard_armed_at_the_link_survives_a_restart() {
    let dir = test_dir("dec10_replay");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    let (_project, tasks) = running_tasks(&mut kernel, 2);
    let [source, target] = [tasks[0], tasks[1]];
    action(&mut kernel, source, "fail");
    link(
        &mut kernel,
        source,
        target,
        kinds::GUARD,
        Some(("failed", "auto_done")),
    );
    let live = digest(kernel.state());
    assert_eq!(state_of(&kernel, target), "done");

    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen from the tail");
    assert_eq!(
        digest(kernel.state()),
        live,
        "replayed from the journal tail"
    );
    assert_eq!(state_of(&kernel, target), "done");

    kernel.checkpoint().expect("checkpoint");
    kernel.close().expect("close");
    let (mut kernel, _) = Kernel::open(&dir, options()).expect("reopen from parts");
    assert_eq!(digest(kernel.state()), live, "restored from the checkpoint");
    assert_eq!(state_of(&kernel, target), "done");
    // The fired guard cannot fire twice.
    set(&mut kernel, source, "title", Value::str("edited").unwrap());
    assert_eq!(state_of(&kernel, target), "done");
    assert!(
        pending_guards(&mut kernel, target).is_empty(),
        "a fired guard is neither pending nor re-armed"
    );
    // The refusal that started all this still holds its code.
    let err = kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: source,
                dst: target,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(GuardParams::new(key("nowhere"), key("auto_done"))),
            },
        )
        .expect_err("σ must be a state of the source's model");
    assert_eq!(err.code, codes::SCHEMA);
    kernel.close().expect("close");
}

/// τ's own lag gates a guard firing too — DEC-10: "`lag_ms` is measured from
/// arming (§9)", and arming is entering the from-state. A guard armed while
/// its τ's lag has not elapsed is armed but blocked; the lag elapsing is an
/// evaluation point ("fires the moment the block clears"), and replay agrees.
#[test]
fn a_guard_fired_transition_respects_its_lag_and_fires_when_the_lag_elapses() {
    let dir = test_dir("guard_lag");
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    // `settle_later`: engine-armed, running → done, a 100 ms lag.
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![SchemaOp::AddTransition(
                    Transition::new(
                        key("settle_later"),
                        key("task_flow"),
                        key("running"),
                        key("done"),
                        Vec::new(),
                        Vec::new(),
                        None,
                        TransitionTiming {
                            lag_ms: Some(100),
                            deadline_ms: None,
                            on_deadline: None,
                        },
                        Vec::new(),
                    )
                    .expect("an engine-armed transition with a lag"),
                )],
            },
        )
        .expect("engine-armed transition with a lag");
    let (project, tasks) = running_tasks(&mut kernel, 1);
    let task = tasks[0];
    let advance = |kernel: &mut Kernel, to_us: u64| {
        kernel
            .execute(0, &subject(), &Command::AdvanceTime { to_us })
            .unwrap_or_else(|e| panic!("advance to {to_us}: {e}"));
    };
    // The source reaches σ (`failed`) at 20 ms: the guard is armed at once
    // and blocked — the target entered `running` at 0, its lag ends at 100 ms.
    advance(&mut kernel, 20_000);
    action(&mut kernel, project, "start");
    action(&mut kernel, project, "fail");
    link(
        &mut kernel,
        project,
        task,
        kinds::GUARD,
        Some(("failed", "settle_later")),
    );
    assert_eq!(
        state_of(&kernel, task),
        "running",
        "armed, blocked by the lag — not an error"
    );
    // BLOCKERS says why it waits: the lag, with what remains of it.
    assert_eq!(
        lag_pending(&mut kernel, task),
        vec![(
            String::from("settle_later"),
            String::from("lag pending for `settle_later`: 80ms remaining")
        )]
    );
    advance(&mut kernel, 99_000);
    assert_eq!(state_of(&kernel, task), "running", "still inside the lag");
    assert_eq!(
        lag_pending(&mut kernel, task).len(),
        1,
        "1 ms left: still pending"
    );
    advance(&mut kernel, 100_000);
    assert_eq!(state_of(&kernel, task), "done", "the lag elapsed: it fires");
    assert!(
        lag_pending(&mut kernel, task).is_empty(),
        "nothing is pending once it fired"
    );

    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(state_of(&reopened, task), "done", "replay agrees");
    reopened.close().expect("close");
}
