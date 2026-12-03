//! T-410 — an event's references over live sockets (SPEC-02 §9, §12.34;
//! SPEC-04 §6's shapes; DEC-34: pinned where the event is emitted). What a
//! watch delivers names what it refers to — the motion and who made it, the
//! attribute, a structure event's type and parent and other endpoint, the
//! rules a disabled action misses — and nothing is looked up afterwards.
//! MCT-6.1's wire half: the enabled-action loop as a socket sees it.

#![allow(dead_code)] // the shared harness serves several test binaries

#[path = "../../lattice-tx/tests/common/mod.rs"]
mod common;

include!("support/harness.rs");

use lattice_wire::control::tags::EDGE_ID;
use lattice_wire::watches::watch_tags::{EVENT_ENABLED, SUBTREE};
use lattice_wire::watches::{EventReferences, event_tags, references_of};

use common::{options_with, test_clock};

const KIND_ENABLED: u8 = 4;
const GUARD_SIGMA: u16 = 0x0035;
const GUARD_TAU: u16 = 0x0036;
const KIND_GUARD_EDGE: u8 = 4;
const KIND_MIRROR_EDGE: u8 = 7;

/// Two requirements on one string attribute: both hold for `ready`, neither
/// for anything else.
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
        SchemaOp::AddTransition(
            Transition::new(
                key("begin_work"),
                key("task_flow"),
                key("open"),
                key("running"),
                vec![key("named_ready"), key("title_short")],
                vec![ActorClass::Human],
                None,
                TransitionTiming::default(),
                Vec::new(),
            )
            .expect("shape"),
        ),
    ]
}

/// A deadline on `running`: past a second, `expire` fires in `linger`'s
/// place.
fn deadline_ops() -> Vec<SchemaOp> {
    let timed = |k: &str, to: &str, actors: Vec<ActorClass>, timing: TransitionTiming| {
        SchemaOp::AddTransition(
            Transition::new(
                key(k),
                key("task_flow"),
                key("running"),
                key(to),
                Vec::new(),
                actors,
                None,
                timing,
                Vec::new(),
            )
            .expect("shape"),
        )
    };
    vec![
        timed(
            "linger",
            "done",
            vec![ActorClass::Human],
            TransitionTiming {
                lag_ms: None,
                deadline_ms: Some(1_000),
                on_deadline: Some(key("expire")),
            },
        ),
        timed("expire", "failed", Vec::new(), TransitionTiming::default()),
    ]
}

/// One delivered event, as the client reads it.
#[derive(Debug, Clone)]
struct Seen {
    kind: u8,
    node: u32,
    transition: Option<String>,
    enabled: Option<bool>,
    refs: EventReferences,
}

fn kind_of(e: &TlvMap) -> u8 {
    e.get(EVENT_KIND)
        .and_then(|b| b.first().copied())
        .expect("a kind")
}

/// This watch's events, in delivery order.
fn seen(events: &[TlvMap], watch: u64) -> Vec<Seen> {
    events
        .iter()
        .filter(|e| e.get_u64(WATCH_ID) == Some(watch))
        .map(|e| Seen {
            kind: kind_of(e),
            node: get_u32(e, EVENT_NODE).expect("a node"),
            transition: e.get_str(EVENT_TRANSITION).map(str::to_string),
            enabled: e
                .get(EVENT_ENABLED)
                .and_then(|b| b.first().map(|b| *b != 0)),
            refs: references_of(e).expect("the references decode"),
        })
        .collect()
}

fn show(s: &Seen) -> String {
    format!(
        "{:?} node={} transition={:?} enabled={:?} {:?}",
        s.kind, s.node, s.transition, s.enabled, s.refs
    )
}

/// The one event of `kind` on `node` with `what`.
fn one<'a>(events: &'a [Seen], kind: u8, node: u32, what: Option<&str>) -> &'a Seen {
    let found: Vec<&Seen> = events
        .iter()
        .filter(|s| s.kind == kind && s.node == node && s.refs.what.as_deref() == what)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one kind-{kind} on node {node} ({what:?}), of:\n{}",
        events.iter().map(show).collect::<Vec<_>>().join("\n")
    );
    found[0]
}

/// The one `enabled` flip of `node`'s `transition`.
fn flip<'a>(events: &'a [Seen], node: u32, transition: &str) -> &'a Seen {
    let found: Vec<&Seen> = events
        .iter()
        .filter(|s| {
            s.kind == KIND_ENABLED && s.node == node && s.transition.as_deref() == Some(transition)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one flip of {transition} on node {node}, of:\n{}",
        events.iter().map(show).collect::<Vec<_>>().join("\n")
    );
    found[0]
}

fn refs_of(seen: &Seen) -> EventReferences {
    seen.refs.clone()
}

fn r(s: &str) -> Option<String> {
    Some(s.to_string())
}

/// A schema txn over the wire, acknowledged.
fn apply_schema(s: &mut Session, ops: Vec<SchemaOp>) {
    let reply = s.read(FrameType::SchemaTxn, ops_frame(&ops));
    let Answer::Ack(_) = reply else {
        panic!("SCHEMA_TXN: {}", answer_describe(&reply))
    };
}

/// MCT-6.1, the wire half: the requirements of three nodes are satisfied —
/// three `action_enabled` events name the transition and carry nothing to
/// miss; one node falls back — `action_disabled` names every rule it
/// misses; another acts — `state_changed` with the motion and who made it,
/// `action_fired`, and the action closed. A transition disabled from a
/// node's birth is no flip, and no event.
#[test]
fn mct_6_1_wire_the_enabled_action_loop_as_a_socket_sees_it() {
    let fx = database("refs-loop");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    apply_schema(&mut b, gated_ops());
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(a.ping().frame_type, FrameType::Pong);

    let project = node_of(&b.create("project", None));
    let tasks: Vec<u32> = (0..3)
        .map(|_| node_of(&b.create("task", Some(project))))
        .collect();
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let born = seen(&a.events(), watch);
    assert!(
        born.iter()
            .all(|s| s.transition.as_deref() != Some("begin_work")),
        "disabled from birth is no flip: {}",
        born.iter().map(show).collect::<Vec<_>>().join("\n")
    );

    // Satisfied: three `action_enabled`, one a node, nothing to miss.
    for task in &tasks {
        assert_eq!(b.set_title(*task, "ready").frame_type, FrameType::Ack);
    }
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let delivered = a.events();
    let enabled = seen(&delivered, watch);
    let opened: Vec<&Seen> = enabled
        .iter()
        .filter(|s| s.kind == KIND_ENABLED && s.transition.as_deref() == Some("begin_work"))
        .collect();
    assert_eq!(opened.len(), 3, "three nodes, three `action_enabled`");
    let mut nodes: Vec<u32> = opened.iter().map(|s| s.node).collect();
    nodes.sort();
    assert_eq!(nodes, tasks, "one a node");
    for s in &opened {
        assert_eq!(s.enabled, Some(true));
        assert!(
            s.refs.missing.is_empty(),
            "an enabled action has nothing to miss: {}",
            show(s)
        );
    }
    // Absent, not empty: an enabled action's frame carries no `missing`
    // tag at all (§12.34 — an absent tag is the answer).
    for e in &delivered {
        if kind_of(e) == KIND_ENABLED && e.get_str(EVENT_TRANSITION) == Some("begin_work") {
            assert!(
                e.get(event_tags::MISSING).is_none(),
                "no `missing` tag on an enabled flip: {e:?}"
            );
        }
    }

    // One falls back: `action_disabled` names every rule it misses.
    assert_eq!(b.set_title(tasks[0], "later").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let fell = seen(&a.events(), watch);
    let disabled = flip(&fell, tasks[0], "begin_work");
    assert_eq!(disabled.enabled, Some(false));
    assert_eq!(
        refs_of(disabled).missing,
        vec!["named_ready".to_string(), "title_short".to_string()],
        "{}",
        show(disabled)
    );

    // Another acts: the motion and who made it, the firing, the closing.
    assert_eq!(b.action(tasks[1], "begin_work").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let fired = seen(&a.events(), watch);
    let state = one(&fired, KIND_STATE, tasks[1], None);
    assert_eq!(
        refs_of(state),
        EventReferences {
            from: r("open"),
            to: r("running"),
            by_subject: r("alice"),
            actor_class: r("human"),
            cause: r("action"),
            node_type: r("task"),
            ..Default::default()
        },
        "{}",
        show(state)
    );
    let action = one(&fired, KIND_ACTION, tasks[1], None);
    assert_eq!(action.transition, r("begin_work"));
    assert_eq!(
        refs_of(action),
        EventReferences {
            by_subject: r("alice"),
            actor_class: r("human"),
            ..Default::default()
        },
        "{}",
        show(action)
    );
    let closed = flip(&fired, tasks[1], "begin_work");
    assert_eq!(closed.enabled, Some(false), "no longer offered");
    assert!(
        closed.refs.missing.is_empty(),
        "closed by the state, not by a rule: {}",
        show(closed)
    );
    handle.shutdown().expect("kernel back");
}

/// Structure and attribute events carry what they refer to: `node_added`
/// with the type and the parent (absent for a root), `attr_updated` with
/// the attribute, `edge_linked`/`edge_unlinked` with the other endpoint,
/// `node_removed` with what the node was — read before it died.
#[test]
fn structure_and_attribute_events_carry_what_they_refer_to() {
    let fx = database("refs-structure-wire");
    let tune = Tune::default();
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(a.ping().frame_type, FrameType::Pong);

    let project = node_of(&b.create("project", None));
    let task = node_of(&b.create("task", Some(project)));
    assert_eq!(b.set_title(task, "t").frame_type, FrameType::Ack);
    let linked = b.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(project)),
            (w::DST, u32le(task)),
            (w::KIND, vec![1]),
        ]),
    );
    assert_eq!(linked.frame_type, FrameType::Ack, "{}", describe(&linked));
    let edge = decode(&linked).get_u64(EDGE_ID).expect("an edge id");
    assert_eq!(
        b.request(FrameType::Unlink, tlv(&[(w::EDGE_ID, u64le(edge))]))
            .frame_type,
        FrameType::Ack
    );
    let removed = b.request(
        FrameType::DeleteNode,
        tlv(&[(w::NODE, u32le(task)), (w::CASCADE, vec![0])]),
    );
    assert_eq!(removed.frame_type, FrameType::Ack, "{}", describe(&removed));
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let events = seen(&a.events(), watch);

    let root = one(&events, KIND_STRUCT, project, Some("node_added"));
    assert_eq!(
        refs_of(root),
        EventReferences {
            node_type: r("project"),
            what: r("node_added"),
            ..Default::default()
        },
        "a root has no parent: {}",
        show(root)
    );
    let child = one(&events, KIND_STRUCT, task, Some("node_added"));
    assert_eq!(refs_of(child).parent, Some(project), "{}", show(child));
    assert_eq!(refs_of(child).node_type, r("task"));
    let attr = one(&events, KIND_ATTR, task, None);
    assert_eq!(
        refs_of(attr),
        EventReferences {
            attr: r("title"),
            ..Default::default()
        },
        "{}",
        show(attr)
    );
    let edge = one(&events, KIND_STRUCT, project, Some("edge_linked"));
    assert_eq!(
        refs_of(edge),
        EventReferences {
            node_type: r("project"),
            what: r("edge_linked"),
            other: Some(task),
            ..Default::default()
        },
        "{}",
        show(edge)
    );
    let unlinked = one(&events, KIND_STRUCT, project, Some("edge_unlinked"));
    assert_eq!(refs_of(unlinked).other, Some(task), "{}", show(unlinked));
    let gone = one(&events, KIND_STRUCT, task, Some("node_removed"));
    assert_eq!(
        refs_of(gone),
        EventReferences {
            node_type: r("task"),
            parent: Some(project),
            what: r("node_removed"),
            ..Default::default()
        },
        "{}",
        show(gone)
    );
    handle.shutdown().expect("kernel back");
}

/// Derived motion and the timer's say what moved the node: a GUARD's firing
/// — `cause: guard`, the actor `guard` — a MIRROR's copy — `cause: mirror`,
/// the state the target left — and a deadline — the actor `timer`, with the
/// transition that fired in the armed one's place.
#[test]
fn a_guard_a_mirror_and_a_deadline_say_what_moved_the_node() {
    let mut tune = Tune {
        clock: test_clock(),
        ..Tune::default()
    };
    tune.cursor_window_bytes = 1 << 20;
    let fx = database_with("refs-derived-wire", options_with(Arc::clone(&tune.clock)));
    let handle = start(&fx, tune.clone(), uds_peer_engine(), false);
    let mut a = Session::connect_uds(&fx, &tune, 1);
    let mut b = Session::connect_uds(&fx, &tune, 2);
    let sub = decode(&a.request(FrameType::WatchSub, TlvMap::new()));
    let watch = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(a.ping().frame_type, FrameType::Pong);

    // The guard's condition holds as it is asserted: τ fires at once.
    let project = node_of(&b.create("project", None));
    let task = node_of(&b.create("task", Some(project)));
    assert_eq!(b.set_title(project, "P").frame_type, FrameType::Ack);
    assert_eq!(b.set_title(task, "T").frame_type, FrameType::Ack);
    assert_eq!(b.action(project, "start").frame_type, FrameType::Ack);
    assert_eq!(b.action(project, "fail").frame_type, FrameType::Ack);
    assert_eq!(b.action(task, "start").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        a.events()
            .iter()
            .all(|e| e.get_u64(WATCH_ID) == Some(watch))
    );
    let guard = b.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(project)),
            (w::DST, u32le(task)),
            (w::KIND, vec![KIND_GUARD_EDGE]),
            (GUARD_SIGMA, b"failed".to_vec()),
            (GUARD_TAU, b"auto_done".to_vec()),
        ]),
    );
    assert_eq!(guard.frame_type, FrameType::Ack, "{}", describe(&guard));
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let fired = seen(&a.events(), watch);
    let moved = one(&fired, KIND_STATE, task, None);
    assert_eq!(
        refs_of(moved),
        EventReferences {
            from: r("running"),
            to: r("done"),
            by_subject: r("guard"),
            actor_class: r("guard"),
            cause: r("guard"),
            node_type: r("task"),
            ..Default::default()
        },
        "{}",
        show(moved)
    );
    let tau = one(&fired, KIND_ACTION, task, None);
    assert_eq!(tau.transition, r("auto_done"));
    assert_eq!(refs_of(tau).actor_class, r("guard"));
    assert!(
        tau.refs.cancel_siblings.is_empty(),
        "nothing was cancelled: {}",
        show(tau)
    );

    // A mirror copies the source's state: the target leaves what it had.
    let left = node_of(&b.create("project", None));
    let right = node_of(&b.create("project", None));
    assert_eq!(b.set_title(right, "R").frame_type, FrameType::Ack);
    assert_eq!(b.action(right, "start").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        a.events()
            .iter()
            .all(|e| e.get_u64(WATCH_ID) == Some(watch))
    );
    let mirror = b.request(
        FrameType::Link,
        tlv(&[
            (w::SRC, u32le(left)),
            (w::DST, u32le(right)),
            (w::KIND, vec![KIND_MIRROR_EDGE]),
        ]),
    );
    assert_eq!(mirror.frame_type, FrameType::Ack, "{}", describe(&mirror));
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let copied = seen(&a.events(), watch);
    let target = one(&copied, KIND_STATE, right, None);
    assert_eq!(
        refs_of(target),
        EventReferences {
            from: r("running"),
            to: r("open"),
            cause: r("mirror"),
            node_type: r("project"),
            ..Default::default()
        },
        "a copy is the mirror's doing, by no one: {}",
        show(target)
    );

    // A deadline: the timer's action, the transition that fired in the
    // armed one's place — after journal time passes it.
    apply_schema(&mut b, deadline_ops());
    let late_project = node_of(&b.create("project", None));
    let late_task = node_of(&b.create("task", Some(late_project)));
    assert_eq!(b.set_title(late_task, "L").frame_type, FrameType::Ack);
    // Entering `running` arms `linger`: its deadline is a second away.
    assert_eq!(b.action(late_task, "start").frame_type, FrameType::Ack);
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    assert!(
        a.events()
            .iter()
            .all(|e| e.get_u64(WATCH_ID) == Some(watch))
    );
    handle
        .advance_time("db", 2_000_000)
        .expect("journal time passes");
    assert_eq!(a.ping().frame_type, FrameType::Pong);
    let expired = seen(&a.events(), watch);
    let fired = one(&expired, KIND_ACTION, late_task, None);
    assert_eq!(
        refs_of(fired),
        EventReferences {
            by_subject: r("timer"),
            actor_class: r("timer"),
            on_deadline: r("expire"),
            // The journal's record says in whose place it fired (SPEC-03
            // §9.15) — `transition` to the gateway's `deadline_fired`.
            armed: r("linger"),
            ..Default::default()
        },
        "{}",
        show(fired)
    );
    assert_eq!(fired.transition, r("expire"), "the one that fired");
    let swept = one(&expired, KIND_STATE, late_task, None);
    assert_eq!(
        refs_of(swept),
        EventReferences {
            from: r("running"),
            to: r("failed"),
            by_subject: r("timer"),
            actor_class: r("timer"),
            cause: r("timer"),
            node_type: r("task"),
            ..Default::default()
        },
        "{}",
        show(swept)
    );
    handle.shutdown().expect("kernel back");
}

/// MCT-6.2, the wire half: a subject granted one subtree hears nothing from
/// outside it — across five hundred mutations elsewhere — whether its watch
/// names the subtree or asks for everything. The filter is the server's
/// (§9: pre-dispatch), by the subject's grants.
#[test]
fn mct_6_2_wire_a_granted_subtree_hears_nothing_from_outside_it() {
    let fx = database("mct-6-2");
    let tune = Tune {
        session_cap: 16,
        ..Tune::default()
    };
    let handle = start(
        &fx,
        tune.clone(),
        scram_engine(&[("alice", "a"), ("bob", "b")], TlsState::Any),
        false,
    );
    let mut alice = scram_session(&fx, "alice", "a", 1);
    let mut bob = scram_session(&fx, "bob", "b", 2);
    let project = node_of(&alice.create("project", None));
    let inside = node_of(&alice.create("task", Some(project)));
    let elsewhere = node_of(&alice.create("project", None));
    let outside = node_of(&alice.create("task", Some(elsewhere)));
    let granted = alice.request(
        FrameType::Grant,
        tlv(&[
            (ROLE, b"reader".to_vec()),
            (GRANT_SUBJECT, b"bob".to_vec()),
            (GRANT_TARGET, format!("node:{project}").into_bytes()),
        ]),
    );
    assert_eq!(granted.frame_type, FrameType::Ack, "{}", describe(&granted));

    // One watch names the subtree; one asks for everything it may read.
    let sub = decode(&bob.request(FrameType::WatchSub, tlv(&[(SUBTREE, u32le(project))])));
    let scoped = sub.get_u64(WATCH_ID).expect("watch id");
    let sub = decode(&bob.request(FrameType::WatchSub, TlvMap::new()));
    let all = sub.get_u64(WATCH_ID).expect("watch id");
    assert_eq!(bob.ping().frame_type, FrameType::Pong);
    assert!(
        bob.events().is_empty(),
        "a watch without min_epoch starts at the current epoch"
    );

    // Five hundred mutations outside the grant.
    for i in 0..500 {
        let reply = alice.set_title(outside, &format!("elsewhere {i}"));
        assert_eq!(reply.frame_type, FrameType::Ack, "{}", describe(&reply));
    }
    assert_eq!(bob.ping().frame_type, FrameType::Pong);
    let delivered = bob.events();
    assert!(
        delivered.is_empty(),
        "nothing from outside the subtree: {}",
        delivered.len()
    );

    // The stream is alive: one mutation inside arrives on both watches —
    // and everything either delivers is that node's.
    assert_eq!(alice.set_title(inside, "inside").frame_type, FrameType::Ack);
    assert_eq!(bob.ping().frame_type, FrameType::Pong);
    let delivered = bob.events();
    let mut heard: Vec<u64> = delivered
        .iter()
        .map(|e| e.get_u64(WATCH_ID).expect("watch"))
        .collect();
    heard.sort();
    heard.dedup();
    let mut both = vec![all, scoped];
    both.sort();
    assert_eq!(heard, both, "both watches heard the inside");
    for watch in both {
        let mine: Vec<&TlvMap> = delivered
            .iter()
            .filter(|e| e.get_u64(WATCH_ID) == Some(watch))
            .collect();
        assert!(
            mine.iter().all(|e| get_u32(e, EVENT_NODE) == Some(inside)),
            "nothing but the subtree's node on watch {watch}"
        );
        let attrs: Vec<&&TlvMap> = mine.iter().filter(|e| kind_of(e) == KIND_ATTR).collect();
        assert_eq!(attrs.len(), 1, "one attribute event on watch {watch}");
        assert_eq!(
            references_of(attrs[0]).expect("decodes").attr.as_deref(),
            Some("title")
        );
        assert!(
            mine.iter()
                .all(|e| matches!(kind_of(e), KIND_ATTR | KIND_ENABLED)),
            "the write, and the actions it enabled: {mine:?}"
        );
    }
    let kernel = handle.shutdown().expect("kernel back");
    assert_eq!(nodes(&kernel), 4, "every mutation was committed");
}

/// §12.34: what an event does not carry is absent, not defaulted — and a
/// client reads an absent tag as the answer. A malformed reference is
/// refused by name; so is a token outside its set.
#[test]
fn an_absent_reference_is_absent_and_a_malformed_one_is_refused() {
    let absent = references_of(&TlvMap::new()).expect("no references is none");
    assert_eq!(absent, EventReferences::default());

    let mut t = TlvMap::new();
    t.put_str(event_tags::CAUSE, "later");
    let err = references_of(&t).expect_err("not a cause");
    assert_eq!(err.code, codes::INVALID_KEY);
    assert_eq!(
        err.hint,
        format!(
            "EVENT {:#06x}: is \"later\": one of action | timer | guard | mirror | effect",
            event_tags::CAUSE
        )
    );

    let mut t = TlvMap::new();
    t.put_str(event_tags::ACTOR_CLASS, "robot");
    let err = references_of(&t).expect_err("not an actor class");
    assert_eq!(err.code, codes::INVALID_KEY);
    assert!(
        err.hint
            .starts_with(&format!("EVENT {:#06x}", event_tags::ACTOR_CLASS))
    );

    let mut t = TlvMap::new();
    t.put(event_tags::PARENT, vec![1, 2]);
    let err = references_of(&t).expect_err("a cut node id");
    assert_eq!(err.code, codes::INVALID_KEY);
    assert!(
        err.hint.ends_with("is not a 4-byte node id"),
        "{}",
        err.hint
    );

    let mut t = TlvMap::new();
    t.put(
        event_tags::CANCEL_SIBLINGS,
        lattice_wire::tlv::encode_list(&[vec![7, 8]]),
    );
    let err = references_of(&t).expect_err("a cut node id in a list");
    assert_eq!(err.code, codes::INVALID_KEY);

    // Written only where carried: what is not carried is no tag at all —
    // not an empty one, which a reader could not tell from "none".
    let mut bare = TlvMap::new();
    lattice_wire::watches::put_references(
        &mut bare,
        &lattice_tx::References {
            to: Some(key("running")),
            ..Default::default()
        },
    );
    assert_eq!(bare.keys(), vec![event_tags::TO], "one reference, one tag");
    assert_eq!(bare.get(event_tags::MISSING), None);
    assert_eq!(bare.get(event_tags::CANCEL_SIBLINGS), None);

    // Written only where carried: an empty list is no tag at all.
    let mut t = TlvMap::new();
    lattice_wire::watches::put_references(
        &mut t,
        &lattice_tx::References {
            to: Some(key("running")),
            missing: vec![key("b"), key("a")],
            cancelled: vec![lattice_core::ids::NodeId(9)],
            ..Default::default()
        },
    );
    assert_eq!(
        t.keys(),
        vec![
            event_tags::TO,
            event_tags::MISSING,
            event_tags::CANCEL_SIBLINGS
        ],
        "three references, three tags — nothing else written"
    );
    let read = references_of(&t).expect("decodes");
    assert_eq!(read.to.as_deref(), Some("running"));
    assert_eq!(
        read.missing,
        vec!["b".to_string(), "a".to_string()],
        "as written, in the event's order"
    );
    assert_eq!(read.cancel_siblings, vec![9]);
    assert_eq!(read.from, None, "what was not carried is absent");
}
