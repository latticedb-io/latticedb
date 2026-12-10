//! T-410, kernel level — an event's references, pinned where the event is
//! emitted (SPEC-02 §12.34, DEC-34): what SPEC-04 §6's shapes name, read at
//! the emission point from the unit's own records and the state there, and
//! never looked up afterwards. References, never values (SPEC-04 §9 (6)).

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_storage::journal::{self, RecordKind};
use lattice_tx::{
    Cause, Command, EngineState, Event, EventKind, Kernel, Record, RecordData, References, Reply,
    StructKind,
};

type Refusal = Result<Reply, lattice_tx::KernelError>;

const WHO: &str = "test-subject";

fn open(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    schema(&mut kernel, schema_ops()).expect("fixture schema");
    (dir, kernel)
}

fn schema(kernel: &mut Kernel, ops: Vec<SchemaOp>) -> Refusal {
    kernel.execute(0, &subject(), &Command::SchemaTxn { ops })
}

fn create(
    kernel: &mut Kernel,
    node_type: &str,
    parent: Option<NodeId>,
    attrs: Vec<(&str, Value)>,
) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key(node_type),
                parent,
                attrs: attrs.into_iter().map(|(k, v)| (key(k), v)).collect(),
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn set(kernel: &mut Kernel, node: NodeId, attr: &str, value: Value) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::AttrSet {
            node,
            attr: key(attr),
            value,
        },
    )
}

fn action(kernel: &mut Kernel, node: NodeId, transition: &str) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Action {
            node,
            transition: key(transition),
            actor: ActorClass::Human,
            payload: None,
        },
    )
}

fn string(text: &str) -> Value {
    Value::str(text).expect("str")
}

fn link(kernel: &mut Kernel, src: NodeId, dst: NodeId, kind: u8) -> u64 {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src,
                dst,
                kind,
                aux: 0,
                guard: None,
            },
        )
        .expect("the link")
    {
        Reply::Edge(edge) => edge,
        other => panic!("expected an edge id, got {other:?}"),
    }
}

fn link_guard(kernel: &mut Kernel, src: NodeId, dst: NodeId, sigma: &str, tau: &str) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Link {
            src,
            dst,
            kind: kinds::GUARD,
            aux: 0,
            guard: Some(GuardParams::new(key(sigma), key(tau))),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn timed_op(
    k: &str,
    model: &str,
    from: &str,
    to: &str,
    requirements: Vec<&str>,
    actors: Vec<ActorClass>,
    timing: TransitionTiming,
    effects: Vec<Effect>,
) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key(k),
            key(model),
            key(from),
            key(to),
            requirements.into_iter().map(key).collect(),
            actors,
            None,
            timing,
            effects,
        )
        .expect("shape"),
    )
}

fn deadline_ops() -> Vec<SchemaOp> {
    vec![
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("wait_flow"),
                ModelClass::Finalizing,
                vec![
                    state("idle", "Idle", false, false),
                    state("pending", "Pending", false, false),
                    state("ready", "Ready", true, false),
                    state("lost", "Lost", false, true),
                ],
                key("idle"),
            )
            .unwrap(),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("wait"),
            display_name: "Wait".into(),
            parent_type: None,
            state_model: key("wait_flow"),
            attribute_sets: vec![key("task_meta")],
            key_type: key("ordinal"),
            state_locks: vec![],
        }),
        timed_op(
            "begin",
            "wait_flow",
            "idle",
            "pending",
            vec![],
            vec![ActorClass::Human],
            TransitionTiming::default(),
            vec![],
        ),
        // Armed on entering `pending`; a second later, `give_up` fires.
        timed_op(
            "finish",
            "wait_flow",
            "pending",
            "ready",
            vec![],
            vec![ActorClass::Human],
            TransitionTiming {
                lag_ms: None,
                deadline_ms: Some(1_000),
                on_deadline: Some(key("give_up")),
            },
            vec![],
        ),
        timed_op(
            "give_up",
            "wait_flow",
            "pending",
            "lost",
            vec![],
            vec![],
            TransitionTiming::default(),
            vec![],
        ),
    ]
}

/// Two requirements on one string attribute: both hold for `ready`, and
/// neither for anything else — so one write can unmet two rules at once.
fn gated_ops() -> Vec<SchemaOp> {
    vec![
        SchemaOp::CreateRule(NamedRule {
            key: key("named_ready"),
            form: PredicateForm::StrEq {
                attr: key("title"),
                value: "ready".into(),
            },
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("title_short"),
            form: PredicateForm::StrPrefix {
                attr: key("title"),
                value: "rea".into(),
            },
        }),
        timed_op(
            "begin_work",
            "task_flow",
            "open",
            "running",
            vec!["named_ready", "title_short"],
            vec![ActorClass::Human],
            TransitionTiming::default(),
            vec![],
        ),
    ]
}

/// The events of the units after `since`, in journal order.
fn since(kernel: &Kernel, after: u64) -> Vec<Event> {
    kernel
        .watch_events_since(after, 100_000)
        .into_iter()
        .map(|w| w.event)
        .collect()
}

/// An event as a line: what the assertions below name, failure or not.
fn show(e: &Event) -> String {
    let r = &e.refs;
    let word = |k: &Option<Key>| {
        k.as_ref()
            .map(|k| k.as_str().to_string())
            .unwrap_or_default()
    };
    format!(
        "{:?} node={} transition={} enabled={:?} from={} to={} subject={:?} actor={:?} cause={:?} attr={} type={} parent={} what={:?} other={} missing=[{}] on_deadline={} armed={} cancelled=[{}]",
        e.kind,
        e.node.0,
        word(&e.transition),
        e.enabled,
        word(&r.from),
        word(&r.to),
        r.subject,
        r.actor,
        r.cause,
        word(&r.attr),
        word(&r.node_type),
        r.parent
            .map(|p| p.0)
            .map_or_else(|| "-".into(), |p| p.to_string()),
        r.what,
        r.other
            .map(|o| o.0)
            .map_or_else(|| "-".into(), |o| o.to_string()),
        r.missing
            .iter()
            .map(|k| k.as_str())
            .collect::<Vec<_>>()
            .join(","),
        word(&r.on_deadline),
        word(&r.armed),
        r.cancelled
            .iter()
            .map(|n| n.0.to_string())
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// The one event of `kind` on `node`.
fn one(events: &[Event], kind: EventKind, node: NodeId) -> &Event {
    let found: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == kind && e.node == node)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one {kind:?} on node {}, of:\n{}",
        node.0,
        events.iter().map(show).collect::<Vec<_>>().join("\n")
    );
    found[0]
}

/// The events of `kind` on `node`, in order.
fn all(events: &[Event], kind: EventKind, node: NodeId) -> Vec<&Event> {
    events
        .iter()
        .filter(|e| e.kind == kind && e.node == node)
        .collect()
}

fn k(s: &str) -> Option<Key> {
    Some(key(s))
}

/// §12.34, an ACTION record: the state event carries the motion and who
/// made it — read off the record — and the action event the actor.
#[test]
fn an_actions_events_carry_the_motion_and_who_made_it() {
    let (_dir, mut kernel) = open("refs-action");
    let project = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let before = kernel.last_lsn();
    action(&mut kernel, project, "start").expect("running");
    let events = since(&kernel, before);
    let state = one(&events, EventKind::State, project);
    assert_eq!(
        state.refs,
        References {
            from: k("open"),
            to: k("running"),
            subject: Some(WHO.into()),
            actor: Some(ActorClass::Human),
            cause: Some(Cause::Action),
            node_type: k("project"),
            ..Default::default()
        },
        "{}",
        show(state)
    );
    let fired = one(&events, EventKind::Action, project);
    assert_eq!(fired.transition, k("start"));
    assert_eq!(
        fired.refs,
        References {
            subject: Some(WHO.into()),
            actor: Some(ActorClass::Human),
            ..Default::default()
        },
        "{}",
        show(fired)
    );
    kernel.close().expect("close");
}

/// `attr_updated {node, attr}`; `node_added/removed {node, type, parent}`,
/// the parent absent for a root and read before a node dies;
/// `edge_linked/unlinked {node, other}` — the source's event, the other
/// endpoint named.
#[test]
fn an_attribute_event_names_the_attribute_and_structure_events_say_what_happened() {
    let (_dir, mut kernel) = open("refs-structure");
    let before = kernel.last_lsn();
    let project = create(&mut kernel, "project", None, vec![]);
    let task = create(&mut kernel, "task", Some(project), vec![]);
    let added = since(&kernel, before);
    assert_eq!(
        one(&added, EventKind::Struct, project).refs,
        References {
            node_type: k("project"),
            what: Some(StructKind::NodeAdded),
            ..Default::default()
        },
        "a root: no parent"
    );
    assert_eq!(
        one(&added, EventKind::Struct, task).refs,
        References {
            node_type: k("task"),
            parent: Some(project),
            what: Some(StructKind::NodeAdded),
            ..Default::default()
        },
        "a child: its parent"
    );

    let before = kernel.last_lsn();
    set(&mut kernel, task, "amount", Value::I64(5)).expect("amount");
    let written = since(&kernel, before);
    let attr = one(&written, EventKind::Attr, task);
    assert_eq!(attr.refs.attr, k("amount"), "{}", show(attr));
    assert_eq!(
        attr.transition, None,
        "an attribute event names no transition"
    );

    let before = kernel.last_lsn();
    let edge = link(&mut kernel, project, task, kinds::AND);
    let linked_events = since(&kernel, before);
    let linked = one(&linked_events, EventKind::Struct, project);
    assert_eq!(
        linked.refs,
        References {
            node_type: k("project"),
            what: Some(StructKind::EdgeLinked),
            other: Some(task),
            ..Default::default()
        },
        "{}",
        show(linked)
    );

    let before = kernel.last_lsn();
    kernel
        .execute(0, &subject(), &Command::Unlink { edge })
        .expect("unlink");
    let unlinked_events = since(&kernel, before);
    let unlinked = one(&unlinked_events, EventKind::Struct, project);
    assert_eq!(unlinked.refs.what, Some(StructKind::EdgeUnlinked));
    assert_eq!(unlinked.refs.other, Some(task), "the other endpoint again");

    let before = kernel.last_lsn();
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: task,
                cascade: false,
            },
        )
        .expect("delete");
    let removed_events = since(&kernel, before);
    let removed = one(&removed_events, EventKind::Struct, task);
    assert_eq!(
        removed.refs,
        References {
            node_type: k("task"),
            parent: Some(project),
            what: Some(StructKind::NodeRemoved),
            ..Default::default()
        },
        "read before the node died: {}",
        show(removed)
    );
    kernel.close().expect("close");
}

/// Derived motion says what moved the node: a GUARD's firing — `cause:
/// guard`, the actor `guard` — and a MIRROR's copy — `cause: mirror`, with
/// the state the target left.
#[test]
fn a_guards_firing_and_a_mirrors_copy_say_what_moved_the_node() {
    let (_dir, mut kernel) = open("refs-derived");
    let project = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("T"))],
    );
    action(&mut kernel, project, "start").expect("running");
    action(&mut kernel, project, "fail").expect("failed: sigma");
    action(&mut kernel, task, "start").expect("running");

    // The guard's condition holds as it is asserted: τ fires at once.
    let before = kernel.last_lsn();
    link_guard(&mut kernel, project, task, "failed", "auto_done").expect("the link");
    let fired = since(&kernel, before);
    assert_eq!(
        one(&fired, EventKind::State, task).refs,
        References {
            from: k("running"),
            to: k("done"),
            subject: Some("guard".into()),
            actor: Some(ActorClass::Guard),
            cause: Some(Cause::Guard),
            node_type: k("task"),
            ..Default::default()
        },
        "{}",
        show(one(&fired, EventKind::State, task))
    );
    let guard = one(&fired, EventKind::Action, task);
    assert_eq!(guard.transition, k("auto_done"), "τ");
    assert_eq!(guard.refs.actor, Some(ActorClass::Guard));
    assert_eq!(guard.refs.subject.as_deref(), Some("guard"));
    assert_eq!(guard.refs.cancelled, Vec::new(), "nothing was cancelled");

    // A mirror copies the source's state: the target leaves what it had.
    let left = create(&mut kernel, "project", None, vec![("title", string("L"))]);
    let right = create(&mut kernel, "project", None, vec![("title", string("R"))]);
    action(&mut kernel, right, "start").expect("running");
    let before = kernel.last_lsn();
    link(&mut kernel, left, right, kinds::MIRROR);
    let copied = since(&kernel, before);
    assert_eq!(
        one(&copied, EventKind::State, right).refs,
        References {
            from: k("running"),
            to: k("open"),
            cause: Some(Cause::Mirror),
            node_type: k("project"),
            ..Default::default()
        },
        "{}",
        show(one(&copied, EventKind::State, right))
    );
    assert!(
        all(&copied, EventKind::Action, right).is_empty(),
        "a copy is no action"
    );
    kernel.close().expect("close");
}

/// An effect's doing: a spawned node is `node_added` under its parent, and
/// its initial state is the effect's — not an action's.
#[test]
fn a_spawned_node_is_added_by_an_effect() {
    let (_dir, mut kernel) = open("refs-spawn");
    let project = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let task = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("T"))],
    );
    let before = kernel.last_lsn();
    action(&mut kernel, task, "spawn_sub").expect("running, a subtask spawned");
    let events = since(&kernel, before);
    let spawned = events
        .iter()
        .find(|e| e.kind == EventKind::Struct && e.node != task)
        .expect("the spawned node's event");
    let added = spawned.node;
    assert_eq!(
        spawned.refs,
        References {
            node_type: k("subtask"),
            parent: Some(task),
            what: Some(StructKind::NodeAdded),
            ..Default::default()
        },
        "{}",
        show(spawned)
    );
    assert_eq!(
        one(&events, EventKind::State, added).refs,
        References {
            to: k("live"),
            cause: Some(Cause::Effect),
            node_type: k("subtask"),
            ..Default::default()
        },
        "no state to leave: {}",
        show(one(&events, EventKind::State, added))
    );
    assert_eq!(
        one(&events, EventKind::State, task).refs.cause,
        Some(Cause::Action),
        "the action's own motion is an action's"
    );
    kernel.close().expect("close");
}

/// DEC-11: a guard fires on one XOR branch and cancels the other. The
/// firing's action event names the siblings it cancelled; a cancelled
/// sibling's motion is the effect's, and the action that cancelled it is
/// its own.
#[test]
fn a_cancelled_sibling_is_said_with_its_motion() {
    let (_dir, mut kernel) = open("refs-cancel");
    schema(
        &mut kernel,
        vec![timed_op(
            "auto_win",
            "task_flow",
            "running",
            "done",
            vec![],
            vec![],
            TransitionTiming::default(),
            vec![Effect::CancelSiblings],
        )],
    )
    .expect("an engine-armed winner");
    let project = create(&mut kernel, "project", None, vec![]);
    let first = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("a"))],
    );
    let second = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("b"))],
    );
    action(&mut kernel, first, "start").expect("running");
    action(&mut kernel, second, "start").expect("running");
    for branch in [first, second] {
        link(&mut kernel, project, branch, kinds::XOR);
    }
    let before = kernel.last_lsn();
    link_guard(&mut kernel, project, first, "open", "auto_win").expect("the link");
    let events = since(&kernel, before);
    let winner = one(&events, EventKind::Action, first);
    assert_eq!(winner.transition, k("auto_win"));
    assert_eq!(
        winner.refs.cancelled,
        vec![second],
        "the firing names the sibling it cancelled: {}",
        show(winner)
    );
    assert_eq!(
        one(&events, EventKind::State, second).refs,
        References {
            from: k("running"),
            to: k("failed"),
            subject: Some("guard".into()),
            actor: Some(ActorClass::Guard),
            cause: Some(Cause::Effect),
            node_type: k("task"),
            ..Default::default()
        },
        "{}",
        show(one(&events, EventKind::State, second))
    );
    let cancelled = one(&events, EventKind::Action, second);
    assert_eq!(
        cancelled.transition,
        k("auto_win"),
        "the action that cancelled it"
    );
    assert_eq!(cancelled.refs.actor, Some(ActorClass::Guard));
    kernel.close().expect("close");
}

/// A deadline is the timer's doing: its record names the transition that
/// fired and the one it was armed for (SPEC-03 §9.15) — its action event
/// carries the actor `timer`, `on_deadline`, and `armed` — and the state
/// event says `cause: timer`.
#[test]
fn a_deadline_fires_as_the_timer() {
    let (wait_dir, mut kernel) = open("refs-deadline");
    schema(&mut kernel, deadline_ops()).expect("a deadline");
    let wait = create(&mut kernel, "wait", None, vec![]);
    action(&mut kernel, wait, "begin").expect("pending: `finish` is armed");
    let before = kernel.last_lsn();
    match kernel
        .execute(0, &subject(), &Command::AdvanceTime { to_us: 2_000_000 })
        .expect("advance")
    {
        Reply::Advanced { fired, .. } => assert_eq!(fired, vec![(wait, key("give_up"))]),
        other => panic!("expected an Advanced reply, got {other:?}"),
    }
    let events = since(&kernel, before);
    let fired = one(&events, EventKind::Action, wait);
    assert_eq!(fired.transition, k("give_up"));
    assert_eq!(
        fired.refs,
        References {
            subject: Some("timer".into()),
            actor: Some(ActorClass::Timer),
            on_deadline: k("give_up"),
            armed: k("finish"),
            ..Default::default()
        },
        "{}",
        show(fired)
    );
    // The journal says why: the record carries the armed transition, and
    // replay reads it back.
    let mut said = Vec::new();
    journal::recover(&wait_dir.join("journal"), |txn| {
        for rec in &txn.records {
            if rec.kind == RecordKind::Action {
                let RecordData::Action { armed, .. } = Record::decode(rec.kind, &rec.payload)
                    .expect("decodes")
                    .data
                else {
                    panic!("an ACTION record");
                };
                said.push(armed.map(|k| k.as_str().to_string()));
            }
        }
    })
    .expect("the journal recovers");
    assert_eq!(
        said,
        vec![None, Some("finish".to_string())],
        "a subject's record carries none; the timer's carries the armed one"
    );
    assert_eq!(
        one(&events, EventKind::State, wait).refs,
        References {
            from: k("pending"),
            to: k("lost"),
            subject: Some("timer".into()),
            actor: Some(ActorClass::Timer),
            cause: Some(Cause::Timer),
            node_type: k("wait"),
            ..Default::default()
        },
        "{}",
        show(one(&events, EventKind::State, wait))
    );
    kernel.close().expect("close");
}

/// `action_disabled {node, transition, missing}`: the requirement rules
/// that did not hold, read at the flip. An event is a real flip (SPEC-01
/// §9): a transition disabled from the node's birth is no event, and an
/// enabled transition — or one a state change alone closed — carries none.
#[test]
fn a_disabled_transition_names_the_rules_it_misses() {
    let (_dir, mut kernel) = open("refs-missing");
    schema(&mut kernel, gated_ops()).expect("a gate on the title");
    let gate = key("begin_work");
    let flips = |kernel: &Kernel, before: u64, node: NodeId| -> Vec<(bool, Vec<String>)> {
        since(kernel, before)
            .into_iter()
            .filter(|e| {
                e.kind == EventKind::Enabled && e.node == node && e.transition == Some(gate.clone())
            })
            .map(|e| {
                (
                    e.enabled.expect("an Enabled event says which way"),
                    e.refs
                        .missing
                        .iter()
                        .map(|k| k.as_str().to_string())
                        .collect(),
                )
            })
            .collect()
    };
    let before = kernel.last_lsn();
    let project = create(&mut kernel, "project", None, vec![]);
    assert_eq!(
        flips(&kernel, before, project),
        Vec::<(bool, Vec<String>)>::new(),
        "disabled from birth: no flip, no event"
    );

    let before = kernel.last_lsn();
    set(&mut kernel, project, "title", string("ready")).expect("ready");
    assert_eq!(
        flips(&kernel, before, project),
        vec![(true, Vec::new())],
        "enabled: nothing to miss"
    );

    let before = kernel.last_lsn();
    set(&mut kernel, project, "title", string("later")).expect("renamed");
    assert_eq!(
        flips(&kernel, before, project),
        vec![(false, vec!["named_ready".to_string(), "title_short".into()])],
        "every rule it misses, in order"
    );

    // A state change closes what the old state offered: no rule is unmet
    // that was met — the transition is simply no longer declared from here.
    let titled = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let before = kernel.last_lsn();
    action(&mut kernel, titled, "start").expect("running");
    let moved = since(&kernel, before);
    let closed: Vec<&Event> = moved
        .iter()
        .filter(|e| {
            e.kind == EventKind::Enabled
                && e.node == titled
                && e.transition.as_ref().is_some_and(|t| t.as_str() == "start")
        })
        .collect();
    assert_eq!(
        closed.len(),
        1,
        "`start` was enabled, and is no longer offered"
    );
    assert_eq!(
        (closed[0].enabled, closed[0].refs.missing.clone()),
        (Some(false), Vec::new())
    );
    kernel.close().expect("close");
}

/// The same records applied again — what replay does — emit the same
/// references, event for event: nothing in a reference is read from
/// anywhere but the record and the state at its own application.
#[test]
fn replay_emits_the_same_references_event_for_event() {
    let (dir, mut kernel) = open("refs-replay");
    schema(&mut kernel, deadline_ops()).expect("a deadline");
    schema(
        &mut kernel,
        vec![timed_op(
            "auto_win",
            "task_flow",
            "running",
            "done",
            vec![],
            vec![],
            TransitionTiming::default(),
            vec![Effect::CancelSiblings],
        )],
    )
    .expect("a winner");
    let project = create(&mut kernel, "project", None, vec![("title", string("P"))]);
    let first = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("a"))],
    );
    let second = create(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", string("b"))],
    );
    action(&mut kernel, first, "spawn_sub").expect("a spawn");
    action(&mut kernel, second, "start").expect("running");
    link(&mut kernel, project, first, kinds::XOR);
    link(&mut kernel, project, second, kinds::XOR);
    link_guard(&mut kernel, project, second, "running", "auto_win").expect("the guard fires");
    let wait = create(&mut kernel, "wait", None, vec![]);
    action(&mut kernel, wait, "begin").expect("pending");
    kernel
        .execute(0, &subject(), &Command::AdvanceTime { to_us: 2_000_000 })
        .expect("the deadline fires");
    set(&mut kernel, project, "amount", Value::I64(3)).expect("an attribute");
    let left = create(&mut kernel, "project", None, vec![("title", string("L"))]);
    link(&mut kernel, left, project, kinds::MIRROR);

    let live: Vec<(u64, Event)> = kernel
        .watch_events_since(0, 1_000_000)
        .into_iter()
        .map(|w| (w.lsn, w.event))
        .collect();
    assert!(live.len() > 20, "the work above is events: {}", live.len());
    kernel.close().expect("close");

    let mut state = EngineState::fresh(fresh_schema()).expect("a fresh state");
    let mut replayed: Vec<(u64, Event)> = Vec::new();
    journal::recover(&dir.join("journal"), |txn| {
        for rec in &txn.records {
            if rec.kind == RecordKind::Commit {
                continue;
            }
            let decoded = Record::decode(rec.kind, &rec.payload).expect("record decodes");
            state.apply(&decoded, rec.lsn).expect("replay applies");
        }
        state.quiesce().expect("replay quiesces");
        state.end_unit().expect("replay ends the unit");
        replayed.extend(
            state
                .take_events()
                .into_iter()
                .map(|event| (txn.last_lsn, event)),
        );
    })
    .expect("the journal recovers");
    assert_eq!(
        replayed, live,
        "replay emits what live did, event for event"
    );
}
