//! T-318, the authorization half — SPEC-01 §14 and §19 DEC-16–18, SPEC-02
//! §12.18, SPEC-03 §9.12a; the case table of `docs/ACCESS-CONTROL.md` §6,
//! every row a test. A grant covers its target and everything below it; a
//! trusted subject is never checked; a grant-checked one is, before anything
//! is planned; every decision is journaled.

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
use lattice_tx::read::{AlignedFilter, KeyScope, Selector};
use lattice_tx::{
    Budget, Command, CursorFilter, Kernel, KernelError, OpKind, Read, ReadReply, Record,
    RecordData, Reply, Row, Subject, codes,
};
use lattice_validate::RequiredScope as S;
use std::collections::BTreeSet;

type Refusal = Result<Reply, KernelError>;

const ALL: [S; 5] = [
    S::ReadSubtree,
    S::WriteStructure,
    S::WriteAttribute,
    S::InvokeAction,
    S::Administer,
];

fn key_of(k: &str) -> Key {
    key(k)
}

/// The fixture plus an attribute with a `write_scope` and four roles.
fn roles() -> Vec<SchemaOp> {
    let role = |k: &str, scopes: &[Scope]| {
        SchemaOp::CreateRole(Role {
            key: key_of(k),
            scopes: scopes.to_vec(),
        })
    };
    vec![
        SchemaOp::CreateAttribute(AttributeDef {
            key: key_of("secret"),
            attr_type: AttrType::Scalar(ScalarType::String),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            // DEC-06: a second scope on the same node.
            write_scope: Some(String::from("administer")),
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key_of("task_secret"),
            kind: SetKind::ScalarSet,
            members: vec![key_of("secret")],
            write_scope: None,
        }),
        SchemaOp::AlterNodeType {
            type_key: key_of("task"),
            add_sets: vec![key_of("task_secret")],
            remove_sets: vec![],
        },
        role("reader", &[Scope::ReadSubtree]),
        role(
            "writer",
            &[
                Scope::WriteStructure,
                Scope::WriteAttribute,
                Scope::ReadSubtree,
            ],
        ),
        role("actor", &[Scope::InvokeAction]),
        role("admin", &[Scope::Administer]),
        role("chief", &[Scope::WriteAttribute, Scope::Administer]),
    ]
}

fn open(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    let mut ops = schema_ops();
    ops.extend(roles());
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops })
        .expect("schema");
    (dir, kernel)
}

fn create(kernel: &mut Kernel, node_type: &str, parent: Option<NodeId>, title: &str) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key_of("pm"),
                node_type: key_of(node_type),
                parent,
                attrs: vec![(key_of("title"), Value::str(title).expect("title"))],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

/// A project `P` with a task `t` under it, and a sibling project `Q` with a
/// task `u`: two subtrees, one graph.
fn two_subtrees(kernel: &mut Kernel) -> [NodeId; 4] {
    let p = create(kernel, "project", None, "P");
    let t = create(kernel, "task", Some(p), "t");
    let q = create(kernel, "project", None, "Q");
    let u = create(kernel, "task", Some(q), "u");
    [p, t, q, u]
}

fn grant(kernel: &mut Kernel, role: &str, who: &str, target: GrantTarget) -> Refusal {
    kernel.execute(
        0,
        &subject(),
        &Command::Grant {
            grant: Grant {
                role: key_of(role),
                subject: who.to_string(),
                target,
            },
        },
    )
}

fn grant_cmd(role: &str, who: &str, target: GrantTarget) -> Command {
    Command::Grant {
        grant: Grant {
            role: key_of(role),
            subject: who.to_string(),
            target,
        },
    }
}

fn scoped(id: &str, ceiling: &[S]) -> Subject {
    Subject::scoped(id, ceiling.to_vec())
}

fn as_(kernel: &mut Kernel, who: &Subject, cmd: &Command) -> Refusal {
    kernel.execute(0, who, cmd)
}

fn action(node: NodeId, transition: &str) -> Command {
    Command::Action {
        node,
        transition: key_of(transition),
        actor: ActorClass::Human,
        payload: None,
    }
}

fn set_title(node: NodeId, text: &str) -> Command {
    Command::AttrSet {
        node,
        attr: key_of("title"),
        value: Value::str(text).expect("title"),
    }
}

fn create_cmd(node_type: &str, parent: Option<NodeId>) -> Command {
    Command::CreateNode {
        graph: key_of("pm"),
        node_type: key_of(node_type),
        parent,
        attrs: vec![],
    }
}

/// A refusal with its code, and the message saying each needle.
fn refused(result: Refusal, code: u16, needles: &[&str]) -> KernelError {
    let err = result.expect_err("refused");
    assert_eq!(err.code, code, "{err}");
    for needle in needles {
        assert!(
            format!("{} {}", err.hint, err.detail).contains(needle),
            "the message says {needle:?}: {err}"
        );
    }
    err
}

/// Committed txns of a database directory: the decoded records of each.
fn journal_units(dir: &std::path::Path) -> Vec<Vec<RecordData>> {
    let mut out = Vec::new();
    journal::recover(&dir.join("journal"), |txn| {
        out.push(
            txn.records
                .iter()
                .filter(|r| r.kind != RecordKind::Commit)
                .map(|r| Record::decode(r.kind, &r.payload).expect("decodes").data)
                .collect(),
        );
    })
    .expect("journal recovers");
    out
}

fn kinds(unit: &[RecordData]) -> Vec<RecordKind> {
    unit.iter().map(|d| Record::new(d.clone()).kind()).collect()
}

fn state_of(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("state")
        .to_string()
}

/// SGT-14.1: a read-only subject invoking an action inside its own subtree
/// is `FORBIDDEN`, and the journal holds the deny — one unit of one record.
#[test]
fn sgt_14_1_a_read_only_subject_cannot_act_and_the_journal_holds_the_deny() {
    let (dir, mut kernel) = open("authz-14-1");
    let [p, t, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "reader", "bob", GrantTarget::Node(p)).expect("grant");
    let bob = scoped("bob", &ALL);
    let lsn = kernel.last_lsn();
    refused(
        as_(&mut kernel, &bob, &action(t, "start")),
        codes::FORBIDDEN,
        &["subject `bob` may not `invoke_action`: node"],
    );
    let units = journal_units(&dir);
    let last = units.last().expect("the deny unit");
    assert_eq!(
        kinds(last),
        [RecordKind::Authz],
        "a deny is a unit of one record"
    );
    let RecordData::Authz {
        subject,
        allow,
        command,
        scopes,
        targets,
        missing,
    } = &last[0]
    else {
        panic!("{last:?}")
    };
    assert_eq!(subject, "bob");
    assert!(!*allow);
    assert_eq!(command, "ACTION");
    assert_eq!(scopes, &vec!["invoke_action".to_string()]);
    assert_eq!(targets, &vec![format!("node {}", t.0)]);
    assert_eq!(missing.as_deref(), Some("invoke_action"));
    // The unit is BEGIN + AUTHZ + COMMIT: three frames, no fact.
    assert_eq!(kernel.last_lsn(), lsn + 3);
    assert_eq!(state_of(&kernel, t), "open", "nothing moved");
}

/// SGT-14.2: a grant scoped to subtree S — writes inside S land (with their
/// allow record in the unit), the sibling subtree is rejected, a creation
/// needs a covered parent, and a root needs the graph.
#[test]
fn sgt_14_2_a_subtree_grant_lets_writes_inside_and_rejects_the_sibling() {
    let (dir, mut kernel) = open("authz-14-2");
    let [p, t, q, _u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    let w = scoped("w", &ALL);
    as_(&mut kernel, &w, &set_title(t, "inside")).expect("inside S");
    refused(
        as_(
            &mut kernel,
            &w,
            &Command::AttrSet {
                node: q,
                attr: key_of("title"),
                value: Value::str("outside").expect("str"),
            },
        ),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
    as_(&mut kernel, &w, &create_cmd("subtask", Some(t))).expect("under a parent in S");
    refused(
        as_(&mut kernel, &w, &create_cmd("task", Some(q))),
        codes::FORBIDDEN,
        &["write_structure"],
    );
    // A node grant does not allow roots: that is the graph's.
    refused(
        as_(&mut kernel, &w, &create_cmd("project", None)),
        codes::FORBIDDEN,
        &["graph `pm`"],
    );
    // The unit of an allowed write carries its allow, closing the unit.
    let units = journal_units(&dir);
    let unit = units
        .iter()
        .rev()
        .find(|u| u.iter().any(|d| matches!(d, RecordData::AddVertex { .. })))
        .expect("the creation's unit");
    assert_eq!(
        kinds(unit),
        [RecordKind::AddVertex, RecordKind::Authz],
        "the allow record rides with the command's records, closing the unit"
    );
    assert!(matches!(
        unit.last().expect("the allow"),
        RecordData::Authz {
            allow: true,
            command,
            ..
        } if command == "CREATE_NODE"
    ));
}

/// The case table's boundaries: a crossing edge needs both ends; the
/// engine's derived effects are authorized where they were defined; a
/// spawn is the engine's; a cascade may take an outside edge, never an
/// outside node.
#[test]
fn the_boundaries_crossing_edges_derived_effects_and_cascades() {
    let (_dir, mut kernel) = open("authz-boundaries");
    let [p, t, q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    grant(&mut kernel, "actor", "w", GrantTarget::Node(p)).expect("grant");
    grant(&mut kernel, "writer", "w2", GrantTarget::Node(q)).expect("grant");
    let (w, w2) = (scoped("w", &ALL), scoped("w2", &ALL));
    // Crossing, either way.
    for (who, src, dst) in [(&w, t, u), (&w2, u, t)] {
        refused(
            as_(
                &mut kernel,
                who,
                &Command::Link {
                    src,
                    dst,
                    kind: kinds::AND,
                    aux: 0,
                    guard: None,
                },
            ),
            codes::FORBIDDEN,
            &["write_structure"],
        );
    }
    // Inside: fine; UNLINK needs both ends — both inside.
    as_(
        &mut kernel,
        &w,
        &Command::Link {
            src: p,
            dst: t,
            kind: kinds::AND,
            aux: 0,
            guard: None,
        },
    )
    .expect("inside S");
    let edge = (kernel.state().arrays().edge_slots() - 1) as u64;
    as_(&mut kernel, &w, &Command::Unlink { edge }).expect("both inside");
    // A guard from inside S onto the outside, linked by the trusted host:
    // the subject's action on its node inside S makes the engine fire
    // outside — the engine's, authorized at the link.
    kernel
        .execute(0, &subject(), &action(u, "start"))
        .expect("the host starts the outside node");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: t,
                dst: u,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(GuardParams::new(key_of("running"), key_of("auto_done"))),
            },
        )
        .expect("the host links the guard");
    as_(&mut kernel, &w, &action(t, "start")).expect("inside S");
    assert_eq!(state_of(&kernel, u), "done", "the engine fired outside S");
    // A spawn is the engine's too.
    let inside_task = create(&mut kernel, "task", Some(p), "t2");
    as_(&mut kernel, &w, &action(inside_task, "spawn_sub")).expect("the spawn lands under it");
    // A cascade: delete `p` — the subtree goes, and with it the edges to
    // `u`; `u` itself is untouched.
    as_(
        &mut kernel,
        &w,
        &Command::DeleteNode {
            node: p,
            cascade: true,
        },
    )
    .expect("the cascade inside S");
    assert!(
        kernel.state().arrays().is_alive(u),
        "the outside node stays"
    );
}

/// `write_scope` is a second scope on the same node; `administer` is
/// database-wide only; journal time is moved by a subject that holds
/// `administer` at the database — a client's `ADVANCE_TIME` (SPEC-02
/// §12.54, DEC-44) — and by no one else: the refusal is a denied one's,
/// the allow's record rides with the time record.
#[test]
fn write_scope_administer_and_journal_time() {
    let (dir, mut kernel) = open("authz-scopes");
    let [p, t, q, _u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    grant(&mut kernel, "admin", "boss", GrantTarget::Database).expect("grant");
    grant(&mut kernel, "chief", "chief", GrantTarget::Database).expect("grant");
    let (w, boss, chief) = (
        scoped("w", &ALL),
        scoped("boss", &ALL),
        scoped("chief", &ALL),
    );
    let secret = Command::AttrSet {
        node: t,
        attr: key_of("secret"),
        value: Value::str("x").expect("str"),
    };
    refused(
        as_(&mut kernel, &w, &secret),
        codes::FORBIDDEN,
        &["administer"],
    );
    // `write_attribute` AND `administer`: the admin role alone is refused.
    refused(
        as_(&mut kernel, &boss, &secret),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
    as_(&mut kernel, &chief, &secret).expect("both scopes on the node");
    // administer at a node target is refused when used (DEC-17).
    grant(&mut kernel, "admin", "nobody", GrantTarget::Node(q)).expect("grant");
    let nobody = scoped("nobody", &ALL);
    refused(
        as_(&mut kernel, &nobody, &Command::SchemaTxn { ops: vec![] }),
        codes::FORBIDDEN,
        &["administer"],
    );
    // Journal time: `nobody` holds `administer` in its ceiling, but its
    // grant stands at a node — none for the database (DEC-17). Refused, and
    // the refusal is journaled as a denied read's is: one unit, one record.
    refused(
        as_(&mut kernel, &nobody, &Command::AdvanceTime { to_us: 1 }),
        codes::FORBIDDEN,
        &["may not `administer`: the database"],
    );
    assert_eq!(kernel.logical_us(), 0, "a refused word moves nothing");
    let units = journal_units(&dir);
    let last = units.last().expect("the deny unit");
    assert_eq!(kinds(last), [RecordKind::Authz]);
    let RecordData::Authz {
        subject,
        allow,
        command,
        scopes,
        targets,
        missing,
    } = &last[0]
    else {
        panic!("{last:?}")
    };
    assert_eq!(subject, "nobody");
    assert!(!*allow);
    assert_eq!(command, "ADVANCE_TIME");
    assert_eq!(scopes, &vec!["administer".to_string()]);
    assert_eq!(targets, &vec!["the database".to_string()]);
    assert_eq!(missing.as_deref(), Some("administer"));

    // `boss`: `administer` in the ceiling AND the `admin` role at the
    // database. It moves journal time, to the word's own µs.
    let reply = as_(&mut kernel, &boss, &Command::AdvanceTime { to_us: 1_000 })
        .expect("an operator holding administer moves journal time");
    assert_eq!(
        reply,
        Reply::Advanced {
            to_us: 1_000,
            fired: vec![],
        }
    );
    assert_eq!(kernel.logical_us(), 1_000);
    // One unit: the time record first — under an operator it keeps the LSN a
    // trusted subject's word would have had — and the allow's record closes
    // it (SPEC-03 §9.12a).
    let units = journal_units(&dir);
    let last = units.last().expect("the operator's unit");
    assert_eq!(kinds(last), [RecordKind::AdvanceTime, RecordKind::Authz]);
    let RecordData::AdvanceTime { to_us } = last[0] else {
        panic!("{last:?}")
    };
    assert_eq!(to_us, 1_000);
    let RecordData::Authz {
        subject,
        allow,
        command,
        scopes,
        targets,
        missing,
    } = &last[1]
    else {
        panic!("{last:?}")
    };
    assert_eq!(subject, "boss");
    assert!(*allow);
    assert_eq!(command, "ADVANCE_TIME");
    assert_eq!(scopes, &vec!["administer".to_string()]);
    assert_eq!(targets, &vec!["the database".to_string()]);
    assert_eq!(missing, &None);

    // Monotone for an operator too: at or before now is refused, and nothing
    // is appended — not even the allow's record.
    let units_before = journal_units(&dir).len();
    refused(
        as_(&mut kernel, &boss, &Command::AdvanceTime { to_us: 1_000 }),
        codes::NOT_MONOTONE,
        &[
            "journal time never goes backwards",
            "now 1000 µs, asked 1000 µs",
        ],
    );
    assert_eq!(journal_units(&dir).len(), units_before);
    assert_eq!(kernel.logical_us(), 1_000);

    // The grant without the ceiling is not the right (DEC-41).
    let capped = Subject::scoped("boss", vec![S::ReadSubtree]);
    refused(
        as_(&mut kernel, &capped, &Command::AdvanceTime { to_us: 2_000 }),
        codes::FORBIDDEN,
        &["administer", "the session's ceiling does not hold it"],
    );
    assert_eq!(kernel.logical_us(), 1_000, "still the operator's word");

    // The operator's word is a journaled one: a reopen restores the time it
    // reached, as it does the Host's own.
    drop(kernel);
    let reopened = reopen(&dir);
    assert_eq!(reopened.logical_us(), 1_000);
    // The Host's own subject is never checked.
    drop(reopened);
    let mut kernel = reopen(&dir);
    kernel
        .execute(
            0,
            &common::subject(),
            &Command::AdvanceTime { to_us: 5_000 },
        )
        .expect("the host moves it");
    assert_eq!(kernel.logical_us(), 5_000);
}

/// SGT-14.3: a revoke applies to the next command; one already sequenced
/// completed with its allow record; an explicit txn begun before the revoke
/// is `ORDER_CONFLICT` at commit.
#[test]
fn sgt_14_3_a_revoke_applies_to_the_next_command() {
    let (dir, mut kernel) = open("authz-14-3");
    let [p, t, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    let w = scoped("w", &ALL);
    as_(&mut kernel, &w, &set_title(t, "one")).expect("allowed");
    let units = journal_units(&dir);
    assert!(matches!(
        units.last().expect("the unit").last().expect("the allow"),
        RecordData::Authz { allow: true, .. }
    ));
    kernel
        .execute(
            0,
            &subject(),
            &Command::Revoke {
                role: key_of("writer"),
                subject: String::from("w"),
                target: GrantTarget::Node(p),
            },
        )
        .expect("revoke");
    refused(
        as_(&mut kernel, &w, &set_title(t, "two")),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
    // The explicit txn begun before another unit cannot commit after it.
    kernel.close().expect("close");
    let mut again = Kernel::open(&dir, options()).expect("reopen").0;
    grant(&mut again, "writer", "w", GrantTarget::Node(p)).expect("grant");
    again.begin_txn(0).expect("begin");
    as_(&mut again, &w, &set_title(t, "three")).expect("on the scratch");
    // Another session's unit reaches the live state.
    again
        .execute(
            7,
            &subject(),
            &grant_cmd("reader", "w", GrantTarget::Node(p)),
        )
        .expect("a unit reaches the live state");
    assert_eq!(
        again.commit_txn(0).expect_err("ORDER_CONFLICT").code,
        codes::ORDER_CONFLICT
    );
    again.close().expect("close");
}

/// WPT-7.5 (kernel form): grant → allow → revoke → deny; two `AUTHZ`
/// records in the journal, each with the subject and the decision. And a
/// ceiling: a granted scope the session's ceiling lacks is still refused.
#[test]
fn wpt_7_5_the_grant_round_trip_leaves_two_decisions_in_the_journal() {
    let (dir, mut kernel) = open("authz-7-5");
    let [p, t, ..] = two_subtrees(&mut kernel);
    let w = scoped("w", &ALL);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    as_(&mut kernel, &w, &set_title(t, "x")).expect("allow");
    kernel
        .execute(
            0,
            &subject(),
            &Command::Revoke {
                role: key_of("writer"),
                subject: String::from("w"),
                target: GrantTarget::Node(p),
            },
        )
        .expect("revoke");
    refused(
        as_(&mut kernel, &w, &set_title(t, "y")),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
    let decisions: Vec<RecordData> = journal_units(&dir)
        .into_iter()
        .flatten()
        .filter(|d| matches!(d, RecordData::Authz { .. }))
        .collect();
    assert_eq!(decisions.len(), 2, "allow and deny, nothing else");
    for d in &decisions {
        let RecordData::Authz { subject, .. } = d else {
            unreachable!()
        };
        assert_eq!(subject, "w");
    }
    assert!(matches!(
        &decisions[0],
        RecordData::Authz { allow: true, .. }
    ));
    assert!(matches!(
        &decisions[1],
        RecordData::Authz { allow: false, .. }
    ));

    // The ceiling bounds everything (SPEC-02 §4).
    grant(&mut kernel, "writer", "low", GrantTarget::Node(p)).expect("grant");
    refused(
        as_(
            &mut kernel,
            &scoped("low", &[S::ReadSubtree]),
            &set_title(t, "z"),
        ),
        codes::FORBIDDEN,
        &["ceiling does not hold it"],
    );
}

/// Grants of grants (DEC-17): an administer holder may grant a role whose
/// scopes it does not hold; nobody else may grant.
#[test]
fn who_may_grant() {
    let (_dir, mut kernel) = open("authz-grants");
    let [p, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "admin", "boss", GrantTarget::Database).expect("grant");
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    let (boss, w) = (scoped("boss", &[S::Administer]), scoped("w", &ALL));
    let give = |who: &str| Command::Grant {
        grant: Grant {
            role: key_of("writer"),
            subject: who.to_string(),
            target: GrantTarget::Node(p),
        },
    };
    as_(&mut kernel, &boss, &give("x"))
        .expect("an administer holder grants a role it does not hold");
    as_(&mut kernel, &w, &give("y")).expect_err("a writer may not grant");
}

/// Reads (SPEC-02 §12.18 b): a node outside every grant is `FORBIDDEN` by
/// name; cursors and snapshots are filtered; a graph-scoped read needs the
/// graph.
#[test]
fn reads_are_refused_by_name_or_filtered() {
    let (_dir, mut kernel) = open("authz-reads");
    let [p, t, q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "reader", "r", GrantTarget::Node(p)).expect("grant");
    let r = scoped("r", &ALL);
    // By name.
    let err = kernel
        .read_as(0, &r, &Read::NodeRead { node: u })
        .expect_err("outside");
    assert_eq!(err.code, codes::FORBIDDEN, "{err}");
    assert!(err.hint.contains("may not `read_subtree`"), "{err}");
    kernel
        .read_as(0, &r, &Read::NodeRead { node: t })
        .expect("inside");
    let err = kernel
        .read_as(0, &r, &Read::Blockers { node: u })
        .expect_err("outside");
    assert_eq!(err.code, codes::FORBIDDEN);
    // A cursor over every node: only the covered ones — `p` and `t`.
    let cursor = match kernel
        .read_as(
            0,
            &r,
            &Read::CursorOpen {
                attr: key_of("title"),
                selector: Selector::All,
                filter: CursorFilter::default(),
                kernel: None,
            },
        )
        .expect("open")
    {
        ReadReply::Cursor(id) => id,
        other => panic!("{other:?}"),
    };
    let mut nodes = BTreeSet::new();
    loop {
        let ReadReply::Batch(batch) = kernel
            .read_as(
                0,
                &r,
                &Read::CursorFetch {
                    cursor,
                    budget: Budget {
                        rows: 16,
                        bytes: usize::MAX,
                    },
                },
            )
            .expect("fetch")
        else {
            panic!("a batch")
        };
        let left = batch.remaining;
        nodes.extend(batch.rows.iter().map(|row| row.node));
        if !left {
            break;
        }
    }
    assert_eq!(nodes, BTreeSet::from([p.0, t.0]), "filtered to the subtree");
    // The other subtree, named: refused.
    let err = kernel
        .read_as(
            0,
            &r,
            &Read::Snapshot {
                graph: None,
                subtree: Some(q),
                at_epoch: None,
            },
        )
        .expect_err("the other subtree");
    assert_eq!(err.code, codes::FORBIDDEN);
    // A graph-scoped read needs the graph: the node grant is not enough.
    let err = kernel
        .read_as(
            0,
            &r,
            &Read::Snapshot {
                graph: Some(key_of("pm")),
                subtree: None,
                at_epoch: None,
            },
        )
        .expect_err("the graph");
    assert_eq!(err.code, codes::FORBIDDEN);
    // Unscoped: filtered — only the subtree's nodes, never an error.
    let ReadReply::Snapshot(view) = kernel
        .read_as(
            0,
            &r,
            &Read::Snapshot {
                graph: None,
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("filtered")
    else {
        panic!("a snapshot")
    };
    let seen: BTreeSet<u32> = view.nodes.iter().map(|n| n.node).collect();
    assert_eq!(seen, BTreeSet::from([p.0, t.0]));
    // The watch feed is filtered the same way.
    let all = kernel.watch_events_since(0, 10_000).len();
    let mine = kernel.watch_events_since_as(0, 10_000, &r).len();
    assert!(mine < all && mine > 0, "a subset: {mine} of {all}");

    // With the graph granted, the graph-scoped read lands.
    grant(&mut kernel, "reader", "r", GrantTarget::Graph(key_of("pm"))).expect("grant");
    kernel
        .read_as(
            0,
            &r,
            &Read::Snapshot {
                graph: Some(key_of("pm")),
                subtree: None,
                at_epoch: None,
            },
        )
        .expect("the graph is granted");
}

/// T-521: the cell counts a snapshot carries are filtered like its rows — a
/// grant-checked subject learns nothing of a vector on a node outside its
/// grants, while the trusted host sees every one.
#[test]
fn a_filtered_snapshot_counts_no_vector_outside_the_grant() {
    let (_dir, mut kernel) = open("authz-vector-counts");
    let [p, t, _q, u] = two_subtrees(&mut kernel);
    let rows = |node: NodeId, values: &[i64]| Command::RowAppend {
        node,
        set: key_of("task_table"),
        rows: values
            .iter()
            .map(|v| Row {
                k_skip: 0,
                cells: vec![(key_of("log"), Value::I64(*v))],
            })
            .collect(),
    };
    kernel
        .execute(0, &subject(), &rows(t, &[1, 2]))
        .expect("rows on the granted task");
    kernel
        .execute(0, &subject(), &rows(u, &[3]))
        .expect("rows on the other task");
    grant(&mut kernel, "reader", "r", GrantTarget::Node(p)).expect("grant");
    let r = scoped("r", &ALL);
    let unscoped = Read::Snapshot {
        graph: None,
        subtree: None,
        at_epoch: None,
    };
    let ReadReply::Snapshot(view) = kernel.read_as(0, &r, &unscoped).expect("filtered") else {
        panic!("a snapshot");
    };
    let counted: BTreeSet<u32> = view.vectors.keys().map(|(node, _)| *node).collect();
    assert_eq!(
        counted,
        BTreeSet::from([t.0]),
        "only the granted subtree's task is counted"
    );
    let ReadReply::Snapshot(all) = kernel.read(0, &unscoped).expect("trusted") else {
        panic!("a snapshot");
    };
    let counted: BTreeSet<u32> = all.vectors.keys().map(|(node, _)| *node).collect();
    assert_eq!(
        counted,
        BTreeSet::from([t.0, u.0]),
        "the trusted host sees both"
    );
}

/// A trusted subject writes no `AUTHZ`; the same work under a trusted and a
/// grant-checked subject digests the same state (D2), and the digest
/// ignores `AUTHZ` records.
#[test]
fn the_trusted_subject_leaves_no_decision_and_the_digest_ignores_them() {
    let (dir_a, mut trusted) = open("authz-trusted-a");
    let [p, t, ..] = two_subtrees(&mut trusted);
    // The same work, grant included — the host makes the grant in both.
    grant(&mut trusted, "writer", "w", GrantTarget::Node(p)).expect("grant");
    trusted
        .execute(0, &subject(), &set_title(t, "same"))
        .expect("trusted");
    let digest_a = digest(trusted.state());
    trusted.close().expect("close");
    assert!(
        journal_units(&dir_a)
            .iter()
            .all(|u| !u.iter().any(|d| matches!(d, RecordData::Authz { .. }))),
        "a trusted subject writes no decision"
    );

    let (dir_b, mut kernel) = open("authz-trusted-b");
    let [p2, t2, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p2)).expect("grant");
    let w = scoped("w", &ALL);
    kernel
        .execute(0, &w, &set_title(t2, "same"))
        .expect("allowed");
    assert_eq!(digest(kernel.state()), digest_a, "one state, two subjects");
    kernel.close().expect("close");
    let (reopened, _) = Kernel::open(&dir_b, options()).expect("reopen");
    assert_eq!(digest(reopened.state()), digest_a, "replay skips AUTHZ");
    reopened.close().expect("close");
}

/// A grant on a deleted node is inert: node ids are never reused, so it can
/// never cover a new node.
#[test]
fn a_grant_on_a_deleted_node_is_inert() {
    let (_dir, mut kernel) = open("authz-dead-grant");
    let [p, t, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(t)).expect("grant");
    let w = scoped("w", &ALL);
    as_(&mut kernel, &w, &set_title(t, "x")).expect("covered");
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: t,
                cascade: true,
            },
        )
        .expect("delete");
    let fresh = create(&mut kernel, "task", Some(p), "new");
    refused(
        as_(&mut kernel, &w, &set_title(fresh, "y")),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
}

/// Two grants compose: `write_attribute` from one role, `read_subtree` from
/// another, on their intersection.
#[test]
fn two_grants_union_their_roles() {
    let (_dir, mut kernel) = open("authz-union");
    let [p, t, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "reader", "w", GrantTarget::Node(p)).expect("grant");
    grant(&mut kernel, "actor", "w", GrantTarget::Node(p)).expect("grant");
    let w = scoped("w", &ALL);
    kernel
        .read_as(0, &w, &Read::NodeRead { node: t })
        .expect("read_subtree from the reader grant");
    as_(&mut kernel, &w, &action(t, "start")).expect("invoke_action from the actor grant");
}

/// A denied command inside an explicit txn aborts it, as any failing
/// command does.
#[test]
fn a_denial_inside_a_txn_aborts_it() {
    let (_dir, mut kernel) = open("authz-txn");
    let [p, t, ..] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant");
    let w = scoped("w", &ALL);
    kernel.begin_txn(0).expect("begin");
    as_(&mut kernel, &w, &set_title(t, "x")).expect("allowed on the scratch");
    assert!(kernel.in_txn(0));
    refused(
        as_(&mut kernel, &scoped("stranger", &ALL), &set_title(t, "x")),
        codes::FORBIDDEN,
        &["write_attribute"],
    );
    assert!(!kernel.in_txn(0), "aborted like any failing command");
    // …and it stays ended until the session ends it by name (DEC-53): the
    // write allowed on the scratch a moment ago is refused now, and the
    // rollback ends it.
    assert_eq!(kernel.txn_ended(0), Some("a failed attr_set"));
    refused(
        as_(&mut kernel, &w, &set_title(t, "x")),
        codes::NO_OPEN_TXN,
        &[lattice_tx::TXN_ABORTED, "a failed attr_set"],
    );
    kernel.rollback_txn(0).expect("acknowledged");
    assert_eq!(kernel.txn_ended(0), None);
}

/// SPEC-02 §12.48 (DEC-48): a subject's name is a key (SPEC-01 §2). A
/// grant to any other name is refused before anything is planned, a revoke
/// of one the same way, and a refusal journals nothing.
#[test]
fn a_grant_names_its_subject_by_a_key() {
    let (_dir, mut kernel) = open("authz-subject-key");
    let [p, ..] = two_subtrees(&mut kernel);
    let before = kernel.last_lsn();
    for name in ["agent-7", "Alice", "svc.alice", "bob@example", "7even", ""] {
        let err = grant(&mut kernel, "reader", name, GrantTarget::Node(p))
            .expect_err("refused by the grammar");
        assert_eq!(err.code, codes::INVALID_KEY, "{name:?}: {err}");
        assert!(
            err.detail.contains(&format!("`{name}` is not a key"))
                && err.hint.contains("a subject's name is a key"),
            "{name:?}: {err}"
        );
    }
    let err = kernel
        .execute(
            0,
            &subject(),
            &Command::Revoke {
                role: key("reader"),
                subject: "agent-7".into(),
                target: GrantTarget::Node(p),
            },
        )
        .expect_err("refused by the grammar");
    assert_eq!(err.code, codes::INVALID_KEY, "{err}");
    assert_eq!(kernel.last_lsn(), before, "a refusal journals nothing");
    assert!(
        kernel
            .state()
            .catalog()
            .grants
            .iter()
            .all(|g| g.subject != "agent-7"),
        "no grant for a name that cannot exist"
    );
    grant(&mut kernel, "reader", "agent_7", GrantTarget::Node(p)).expect("a key is granted");
}

/// An operator's verb that is no command — `CHECKPOINT`, `REINDEX` over the
/// wire (SPEC-02 §12.54, DEC-44) — asks `administer` at the database: the
/// ceiling is not the right. An allow writes nothing, not one record; a
/// refusal is `FORBIDDEN`, naming the scope, and is journaled as a denied
/// read's is — one unit, one record.
#[test]
fn an_operators_verb_asks_administer_and_a_refusal_is_journaled() {
    let (dir, mut kernel) = open("authz-operator");
    let [_p, _t, _q, _u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "admin", "boss", GrantTarget::Database).expect("grant");
    let boss = scoped("boss", &ALL);
    let nobody = scoped("nobody", &ALL);
    let capped = Subject::scoped("boss", vec![S::ReadSubtree]);
    let units_before = journal_units(&dir).len();
    let lsn = kernel.last_lsn();

    // An allow writes nothing — under a grant or under the Host's subject.
    kernel
        .authorize_admin(&boss, "CHECKPOINT")
        .expect("boss holds administer at the database");
    kernel.authorize_admin(&boss, "REINDEX").expect("the same");
    kernel
        .authorize_admin(&subject(), "CHECKPOINT")
        .expect("a trusted subject is never checked");
    assert_eq!(kernel.last_lsn(), lsn, "an allow takes no LSN");
    assert_eq!(
        journal_units(&dir).len(),
        units_before,
        "an allow is not journaled"
    );

    // A refusal names the scope and the one refused, and is journaled.
    let err = kernel
        .authorize_admin(&nobody, "CHECKPOINT")
        .expect_err("no grant at the database");
    assert_eq!(err.code, codes::FORBIDDEN, "{err}");
    assert!(
        format!("{} {}", err.hint, err.detail).contains("`administer`: the database"),
        "the refusal names administer: {err}"
    );
    let units = journal_units(&dir);
    assert_eq!(units.len(), units_before + 1, "the deny is one unit");
    let last = units.last().expect("the deny unit");
    assert_eq!(
        kinds(last),
        [RecordKind::Authz],
        "a deny is a unit of one record"
    );
    let RecordData::Authz {
        subject,
        allow,
        command,
        scopes,
        targets,
        missing,
    } = &last[0]
    else {
        panic!("{last:?}")
    };
    assert_eq!(subject, "nobody");
    assert!(!*allow);
    assert_eq!(command, "CHECKPOINT");
    assert_eq!(scopes, &vec!["administer".to_string()]);
    assert_eq!(targets, &vec!["the database".to_string()]);
    assert_eq!(missing.as_deref(), Some("administer"));

    // The ceiling is not the right (DEC-41): the grant without it is refused.
    let err = kernel
        .authorize_admin(&capped, "REINDEX")
        .expect_err("the ceiling holds no administer");
    assert_eq!(err.code, codes::FORBIDDEN, "{err}");
    assert!(
        err.detail
            .contains("the session's ceiling does not hold it"),
        "the refusal says whose lack it is: {err}"
    );
    let last = journal_units(&dir).last().expect("the deny unit").clone();
    let RecordData::Authz {
        subject, command, ..
    } = &last[0]
    else {
        panic!("{last:?}")
    };
    assert_eq!((subject.as_str(), command.as_str()), ("boss", "REINDEX"));
}

/// STATUS's `cursors_open` (SPEC-02 §12.54, DEC-44) is the asking session's
/// own: a cursor is its opener's, it leaves the count when it closes or the
/// session ends, and another session's is never counted.
#[test]
fn a_sessions_open_cursors_are_counted_for_its_status() {
    let (_dir, mut kernel) = open("authz-cursors");
    let [_p, t, _q, _u] = two_subtrees(&mut kernel);
    kernel
        .execute(
            0,
            &subject(),
            &Command::RowAppend {
                node: t,
                set: key("task_table"),
                rows: vec![Row {
                    k_skip: 0,
                    cells: vec![(key("log"), Value::I64(7))],
                }],
            },
        )
        .expect("a cell to read");
    let open_cursor = |kernel: &mut Kernel, session: u64| match kernel.read(
        session,
        &Read::CursorOpen {
            attr: key("log"),
            selector: Selector::All,
            filter: CursorFilter {
                k: None,
                value: None,
            },
            kernel: None,
        },
    ) {
        Ok(ReadReply::Cursor(id)) => id,
        other => panic!("{other:?}"),
    };
    assert_eq!(kernel.cursors_of(7), 0, "nothing opened");
    let a = open_cursor(&mut kernel, 7);
    let _b = open_cursor(&mut kernel, 7);
    let c = open_cursor(&mut kernel, 9);
    assert_eq!(kernel.cursors_of(7), 2);
    assert_eq!(kernel.cursors_of(9), 1);
    assert_eq!(kernel.cursors_of(0), 0, "a session with none");

    kernel
        .read(7, &Read::CursorClose { cursor: a })
        .expect("close");
    assert_eq!(kernel.cursors_of(7), 1, "a closed cursor is not open");

    // With the session go its cursors (§8) — and only its.
    assert_eq!(kernel.forget_cursors(7), 1);
    assert_eq!(kernel.cursors_of(7), 0);
    assert_eq!(kernel.cursors_of(9), 1, "the other session's cursor stays");
    assert_eq!(kernel.open_cursors(), vec![c]);
}

/// DEC-55 (SPEC-02 §12.57, SPEC-03 §9.12a; T-528): own refused reads inside
/// an explicit txn journal their `AUTHZ` deny units (P9, D6 unchanged) but do
/// not advance the conflict clock (`write_seq`), so COMMIT succeeds.
#[test]
fn dec_55_refused_reads_inside_own_txn_do_not_conflict_and_commit_succeeds() {
    let (dir, mut kernel) = open("dec55-own-reads");
    let [p, t, q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant writer on p");
    let w = scoped("w", &ALL);

    let lsn_before = kernel.last_lsn();
    let seq_before = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin");
    kernel
        .execute(1, &w, &set_title(t, "committed-after-refused-reads"))
        .expect("staged write");

    let denied_reads = [
        Read::NodeRead { node: u },
        Read::Blockers { node: u },
        Read::History {
            node: u,
            range: None,
        },
        Read::Snapshot {
            graph: None,
            subtree: Some(q),
            at_epoch: None,
        },
        Read::CursorOpen {
            attr: key_of("title"),
            selector: Selector::Subtree(q),
            filter: CursorFilter::default(),
            kernel: None,
        },
        Read::SharedCursorOpen {
            key_type: key_of("ordinal"),
            attrs: None,
            scope: KeyScope::KeyType,
            filter: AlignedFilter::default(),
        },
    ];
    for read in &denied_reads {
        let err = kernel
            .read_as(1, &w, read)
            .expect_err("uncovered read is refused");
        assert_eq!(err.code, codes::FORBIDDEN, "{read:?}: {err}");
    }
    let watch_err = kernel
        .authorize_watch(&w, q)
        .expect_err("uncovered watch is refused");
    assert_eq!(watch_err.code, codes::FORBIDDEN, "{watch_err}");

    assert!(
        kernel.last_lsn() > lsn_before,
        "each denial was journaled (P9, §9.12a)"
    );
    assert_eq!(
        kernel.state().write_seq,
        seq_before,
        "decision-only units never advance the conflict clock"
    );
    assert!(kernel.in_txn(1), "reads never end the open txn");

    kernel
        .commit_txn(1)
        .expect("COMMIT succeeds after own refused reads");
    assert_eq!(
        kernel.state().write_seq,
        seq_before + 1,
        "the committed txn advances the conflict clock once"
    );
    let ReadReply::Node(view) = kernel
        .read_as(1, &w, &Read::NodeRead { node: t })
        .expect("read back")
    else {
        panic!("expected Node");
    };
    assert!(
        view.scalars.iter().any(|(a, v)| *a == key_of("title")
            && *v == Value::str("committed-after-refused-reads").expect("str")),
        "staged write landed: {:?}",
        view.scalars
    );

    let denies: usize = journal_units(&dir)
        .into_iter()
        .filter(|u| {
            u.len() == 1 && matches!(u.first(), Some(RecordData::Authz { allow: false, .. }))
        })
        .count();
    assert_eq!(
        denies,
        denied_reads.len() + 1,
        "every refusal landed as a unit of one AUTHZ"
    );
}

/// DEC-55 + ED-95 (P1 and P2 regression; T-528): another session's refused
/// read OR refused command while session 1 holds an explicit txn journals the
/// denial, leaves session 1's txn intact (never dropped, no auto-commit), and
/// leaves the conflict clock unmoved so session 1's COMMIT succeeds. By
/// contrast, session 1's OWN refused command inside its own txn still ends it
/// (DEC-53) and counts its staged op as rolled back.
#[test]
fn dec_55_and_ed_95_another_sessions_refusal_leaves_open_txn_intact_and_commits() {
    let (dir, mut kernel) = open("dec55-ed95-other-session");
    let [p, t, _q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant w on p");
    let w = scoped("w", &ALL);
    let stranger = scoped("stranger", &ALL);

    let seq_before = kernel.state().write_seq;
    kernel.begin_txn(1).expect("session 1 begins");
    kernel
        .execute(1, &w, &set_title(t, "staged-1"))
        .expect("session 1 stages first write");

    // P1: another session's refused READ.
    let err = kernel
        .read_as(2, &stranger, &Read::NodeRead { node: t })
        .expect_err("stranger cannot read t");
    assert_eq!(err.code, codes::FORBIDDEN);
    assert!(kernel.in_txn(1), "P1: session 1 still holds its txn");
    assert_eq!(kernel.state().write_seq, seq_before);

    // P2 (ED-95): another session's refused COMMAND.
    let err = kernel
        .execute(2, &stranger, &set_title(t, "intruder"))
        .expect_err("stranger cannot write t");
    assert_eq!(err.code, codes::FORBIDDEN);
    assert!(
        kernel.in_txn(1),
        "ED-95: another session's refused command must NOT drop session 1's txn"
    );
    assert_eq!(
        kernel.txn_ended(1),
        None,
        "ED-95: session 1's txn is still open, not ended"
    );
    assert_eq!(kernel.txn_ended(2), None, "session 2 had no open txn");
    assert_eq!(kernel.state().write_seq, seq_before);

    // Session 1's next write MUST still join the txn — NOT auto-commit.
    let lsn_before_second_write = kernel.last_lsn();
    kernel
        .execute(1, &w, &set_title(t, "staged-2"))
        .expect("session 1 stages second write inside same txn");
    assert_eq!(
        kernel.last_lsn(),
        lsn_before_second_write,
        "ED-95: second write joined the txn and did NOT auto-commit"
    );
    let ReadReply::Node(scratch_before_commit) = kernel
        .read_as(1, &w, &Read::NodeRead { node: t })
        .expect("session 1 reads its own scratch")
    else {
        panic!("expected Node");
    };
    assert!(
        scratch_before_commit
            .scalars
            .iter()
            .any(|(a, v)| *a == key_of("title") && *v == Value::str("staged-2").expect("str")),
        "session 1 reads its own staged write: {:?}",
        scratch_before_commit.scalars
    );
    let ReadReply::Node(live_before_commit) = kernel
        .read(0, &Read::NodeRead { node: t })
        .expect("read live committed state before commit")
    else {
        panic!("expected Node");
    };
    assert!(
        live_before_commit
            .scalars
            .iter()
            .any(|(a, v)| *a == key_of("title") && *v == Value::str("t").expect("str")),
        "nothing staged is live before COMMIT (still initial title `t`): {:?}",
        live_before_commit.scalars
    );

    kernel
        .commit_txn(1)
        .expect("COMMIT succeeds after another session's refused read and command");
    assert_eq!(kernel.state().write_seq, seq_before + 1);
    let ReadReply::Node(after) = kernel
        .read_as(1, &w, &Read::NodeRead { node: t })
        .expect("read after commit")
    else {
        panic!("expected Node");
    };
    assert!(
        after
            .scalars
            .iter()
            .any(|(a, v)| *a == key_of("title") && *v == Value::str("staged-2").expect("str")),
        "committed value landed: {:?}",
        after.scalars
    );

    // Both denials from session 2 landed in the journal.
    let stranger_denies: usize = journal_units(&dir)
        .into_iter()
        .filter(|unit| {
            unit.len() == 1
                && matches!(
                    unit.first(),
                    Some(RecordData::Authz {
                        subject,
                        allow: false,
                        ..
                    }) if subject == "stranger"
                )
        })
        .count();
    assert_eq!(stranger_denies, 2, "stranger's read and command denials");

    // DEC-53 still holds for the owning session's OWN refused command, and its
    // staged op is counted as rolled back.
    let rolled_before = kernel
        .metrics()
        .ops
        .iter()
        .find(|(k, _)| *k == OpKind::AttrSet)
        .expect("AttrSet metric")
        .1
        .rolled_back;
    kernel.begin_txn(1).expect("begin");
    kernel
        .execute(1, &w, &set_title(t, "will-roll-back"))
        .expect("staged");
    let own_deny = kernel
        .execute(1, &w, &set_title(u, "outside"))
        .expect_err("own denied command");
    assert_eq!(own_deny.code, codes::FORBIDDEN);
    assert!(
        !kernel.in_txn(1),
        "DEC-53: own refusal ended session 1's txn"
    );
    assert_eq!(kernel.txn_ended(1), Some("a failed attr_set"));
    let rolled_after = kernel
        .metrics()
        .ops
        .iter()
        .find(|(k, _)| *k == OpKind::AttrSet)
        .expect("AttrSet metric")
        .1
        .rolled_back;
    assert_eq!(
        rolled_after,
        rolled_before + 1,
        "staged op counted as rolled back when own deny ended the txn"
    );
    kernel.rollback_txn(1).expect("clear ended txn");
}

/// DEC-55 (P3, P4, and SGT-14.3 unchanged; T-528): refused operator verbs
/// (`authorize_admin`, `schema_plan_as`) inside a txn do not conflict; a
/// refused read followed by ROLLBACK leaves a clean new txn; a REVOKE from
/// another session changes state and still causes ORDER_CONFLICT.
#[test]
fn dec_55_refused_operator_verbs_commit_rollback_is_clean_and_revoke_still_conflicts() {
    let (_dir, mut kernel) = open("dec55-p3-p4-sgt143");
    let [p, t, _q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant w");
    grant(&mut kernel, "admin", "boss", GrantTarget::Database).expect("grant boss");
    let w = scoped("w", &ALL);
    let boss = scoped("boss", &ALL);

    // P3: own refused operator verbs inside an open txn -> COMMIT succeeds.
    let seq_before = kernel.state().write_seq;
    kernel.begin_txn(1).expect("begin");
    kernel
        .execute(1, &w, &set_title(t, "after-operator-denies"))
        .expect("staged");
    for verb in ["CHECKPOINT", "REINDEX", "DATABASE_CREATE", "DATABASE_DROP"] {
        let err = kernel
            .authorize_admin(&w, verb)
            .expect_err("writer lacks administer");
        assert_eq!(err.code, codes::FORBIDDEN, "{verb}: {err}");
    }
    let plan_err = kernel
        .schema_plan_as(&w, &[])
        .expect_err("writer lacks administer for schema_plan");
    assert_eq!(plan_err.code, codes::FORBIDDEN);
    assert_eq!(kernel.state().write_seq, seq_before);
    kernel
        .commit_txn(1)
        .expect("COMMIT succeeds after refused operator verbs");
    assert_eq!(kernel.state().write_seq, seq_before + 1);

    // P4: refused read inside a txn -> ROLLBACK -> new txn commits cleanly.
    kernel.begin_txn(1).expect("begin");
    kernel
        .execute(1, &w, &set_title(t, "rolled-back"))
        .expect("staged");
    let err = kernel
        .read_as(1, &w, &Read::NodeRead { node: u })
        .expect_err("refused read");
    assert_eq!(err.code, codes::FORBIDDEN);
    kernel.rollback_txn(1).expect("rollback after refused read");
    kernel.begin_txn(1).expect("clean new txn");
    kernel
        .execute(1, &w, &set_title(t, "fresh-commit"))
        .expect("staged");
    kernel.commit_txn(1).expect("fresh txn commits");

    // SGT-14.3 unchanged: REVOKE changes state and still conflicts.
    kernel.begin_txn(1).expect("begin");
    kernel
        .execute(1, &w, &set_title(t, "raced-by-revoke"))
        .expect("staged");
    let seq_before_revoke = kernel.state().write_seq;
    kernel
        .execute(
            2,
            &boss,
            &Command::Revoke {
                role: key_of("writer"),
                subject: String::from("w"),
                target: GrantTarget::Node(p),
            },
        )
        .expect("boss revokes w");
    assert_eq!(
        kernel.state().write_seq,
        seq_before_revoke + 1,
        "REVOKE changes state and advances the conflict clock"
    );
    let conflict = kernel
        .commit_txn(1)
        .expect_err("REVOKE during open txn conflicts");
    assert_eq!(conflict.code, codes::ORDER_CONFLICT, "{conflict}");
}

/// DEC-55 replay identity (SPEC-03 D2; T-528): live execution and replay apply
/// the exact same conflict-clock rule on a journal carrying denials inside
/// explicit transactions — state digest, `last_lsn` and `write_seq` all match
/// on reopen.
#[test]
fn dec_55_replay_identity_with_denials_inside_txns() {
    let (dir, mut kernel) = open("dec55-replay");
    let [p, t, _q, u] = two_subtrees(&mut kernel);
    grant(&mut kernel, "writer", "w", GrantTarget::Node(p)).expect("grant w");
    let w = scoped("w", &ALL);
    let stranger = scoped("stranger", &ALL);

    // Interleave denials (own read, other session read & command, operator
    // verb) inside explicit txns, then commit and roll back.
    kernel.begin_txn(1).expect("begin 1");
    kernel.execute(1, &w, &set_title(t, "v1")).expect("stage 1");
    assert!(kernel.read_as(1, &w, &Read::NodeRead { node: u }).is_err());
    assert!(
        kernel
            .execute(2, &stranger, &set_title(t, "denied"))
            .is_err()
    );
    assert!(kernel.authorize_admin(&w, "CHECKPOINT").is_err());
    kernel.commit_txn(1).expect("commit 1");

    kernel.begin_txn(1).expect("begin 2");
    kernel.execute(1, &w, &set_title(t, "v2")).expect("stage 2");
    assert!(
        kernel
            .read_as(2, &stranger, &Read::NodeRead { node: t })
            .is_err()
    );
    kernel.rollback_txn(1).expect("rollback 2");

    kernel.begin_txn(1).expect("begin 3");
    kernel.execute(1, &w, &set_title(t, "v3")).expect("stage 3");
    assert!(kernel.schema_plan_as(&stranger, &[]).is_err());
    kernel.commit_txn(1).expect("commit 3");

    let live_digest = digest(kernel.state());
    let live_lsn = kernel.last_lsn();
    let live_seq = kernel.state().write_seq;
    kernel.close().expect("close");

    let (mut reopened, _) = Kernel::open(&dir, options()).expect("reopen");
    assert_eq!(digest(reopened.state()), live_digest, "D2 digest identity");
    assert_eq!(reopened.last_lsn(), live_lsn, "LSN identity");
    assert_eq!(
        reopened.state().write_seq,
        live_seq,
        "live and replay compute the exact same conflict clock"
    );

    // Post-reopen: a new txn interleaved with denials still commits cleanly.
    reopened.begin_txn(1).expect("post-reopen begin");
    reopened
        .execute(1, &w, &set_title(t, "v4"))
        .expect("post-reopen stage");
    assert!(
        reopened
            .execute(2, &stranger, &set_title(t, "denied-after-reopen"))
            .is_err()
    );
    reopened
        .commit_txn(1)
        .expect("post-reopen commit after denial");
    assert_eq!(reopened.state().write_seq, live_seq + 1);
    reopened.close().expect("close reopened");
}
