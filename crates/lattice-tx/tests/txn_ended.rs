//! DEC-53 (SPEC-02 §12.30 revised, §12.53; TASKS.md T-526): a session's
//! explicit txn that a failing command ended stays ended — in the kernel,
//! so at every reach distance — until that session's `rollback_txn` or
//! `commit_txn`. Nothing runs behind the failure as auto-commit, and
//! nothing of what is refused reaches the journal or the state.

mod common;

use common::{digest, kernel, key, subject};
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_tx::{Command, Kernel, KernelError, Read, ReadReply, Reply, TXN_ABORTED, codes};
use std::path::Path;

const SESSION: u64 = 0;
const OTHER: u64 = 1;

fn project(kernel: &mut Kernel) -> u32 {
    match kernel
        .execute(
            SESSION,
            &subject(),
            &Command::CreateNode {
                graph: key("pm"),
                node_type: key("project"),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("a project")
    {
        Reply::Created(id) => id.0,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn set_title(node: u32, text: &str) -> Command {
    Command::AttrSet {
        node: NodeId(node),
        attr: key("title"),
        value: Value::str(text).expect("a string"),
    }
}

/// A command that cannot succeed: a node of a type the catalog does not
/// have. Returns its refusal.
fn unknown_type() -> Command {
    Command::CreateNode {
        graph: key("pm"),
        node_type: key("no_such_type"),
        parent: None,
        attrs: vec![],
    }
}

fn shown(text: &str) -> String {
    format!("{:?}", Value::str(text).expect("a string"))
}

/// What the state holds as `node`'s title.
fn the_title(kernel: &mut Kernel, node: u32) -> String {
    match kernel
        .read(SESSION, &Read::NodeRead { node: NodeId(node) })
        .expect("the node is read")
    {
        ReadReply::Node(view) => view
            .scalars
            .iter()
            .find(|(attr, _)| *attr == key("title"))
            .map_or_else(|| "<none>".into(), |(_, value)| format!("{value:?}")),
        other => panic!("expected a node, got {other:?}"),
    }
}

/// Fail in `session`: the unknown type, refused `NOT_FOUND`.
fn failing(kernel: &mut Kernel, session: u64) {
    let err = kernel
        .execute(session, &subject(), &unknown_type())
        .expect_err("a type the catalog does not have");
    assert_eq!(err.code, codes::NOT_FOUND, "{err:?}");
}

/// The refusal a command of a session whose txn stays ended gets.
fn ended<T: std::fmt::Debug>(result: Result<T, KernelError>, what: &str) -> KernelError {
    let err = result.expect_err("refused: the txn stays ended");
    assert_eq!(err.code, codes::NO_OPEN_TXN, "{err:?}");
    assert_eq!(err.hint, TXN_ABORTED, "{err:?}");
    assert!(err.detail.starts_with(what), "{err:?}");
    err
}

/// Begin a txn on `SESSION`, write on its scratch, and fail in it.
fn begin_and_fail(kernel: &mut Kernel, node: u32) {
    kernel.begin_txn(SESSION).expect("begin");
    kernel
        .execute(SESSION, &subject(), &set_title(node, "on the scratch"))
        .expect("allowed on the scratch");
    failing(kernel, SESSION);
}

/// The journal of `dir`: the LSN of each unit's last record.
fn units(dir: &Path) -> Vec<u64> {
    let mut out = Vec::new();
    lattice_storage::journal::recover(&dir.join("journal"), |txn| {
        if let Some(last) = txn.records.last() {
            out.push(last.lsn);
        }
    })
    .expect("the journal recovers");
    out
}

#[test]
fn a_failed_txn_stays_ended_until_the_session_ends_it_by_name() {
    let (scratch, mut kernel) = kernel("dec53-stays-ended");
    let dir = scratch.path().to_path_buf();
    let root = project(&mut kernel);
    let before = kernel.last_lsn();
    let units_before = units(&dir).len();
    let live = digest(kernel.state());

    begin_and_fail(&mut kernel, root);
    assert!(
        !kernel.in_txn(SESSION),
        "nothing is held: the failure ended it"
    );
    assert_eq!(kernel.txn_ended(SESSION), Some("a failed create_node"));

    // Nothing runs behind the failure — not a command, not a BEGIN — and
    // nothing of it reaches the journal or the state.
    ended(
        kernel.execute(SESSION, &subject(), &set_title(root, "behind")),
        "a failed create_node",
    );
    ended(kernel.begin_txn(SESSION), "a failed create_node");
    // What a host that answers before it reads the command hands back is
    // the refusal the command would get — said in full, and asking is not
    // ending.
    let handed = kernel
        .ended_refusal(SESSION)
        .expect("the refusal a command of this session gets");
    assert_eq!(handed.code, codes::NO_OPEN_TXN, "{handed:?}");
    assert_eq!(handed.hint, TXN_ABORTED);
    assert_eq!(
        handed.detail,
        "a failed create_node aborted this session's txn; nothing of it was applied — TXN_ROLLBACK or TXN_COMMIT ends it before any other command"
    );
    assert_eq!(kernel.last_lsn(), before, "no LSN of it");
    assert_eq!(digest(kernel.state()), live, "the state did not move");
    assert_eq!(
        the_title(&mut kernel, root),
        "<none>",
        "neither the scratch's write nor the refused one landed"
    );

    // A COMMIT of it commits nothing — and ends it.
    let commit = ended(
        kernel.commit_txn(SESSION).map(|lsns| lsns.last),
        "a failed create_node",
    );
    assert!(
        commit.detail.ends_with("nothing was committed"),
        "{commit:?}"
    );
    assert_eq!(kernel.txn_ended(SESSION), None, "ended by name");

    // After it, the session transacts as usual: auto-commit, and a txn.
    kernel
        .execute(SESSION, &subject(), &set_title(root, "after"))
        .expect("auto-commit again");
    assert_eq!(the_title(&mut kernel, root), shown("after"));
    kernel.begin_txn(SESSION).expect("begin");
    kernel
        .execute(SESSION, &subject(), &set_title(root, "committed"))
        .expect("on the scratch");
    kernel.commit_txn(SESSION).expect("commit");
    assert_eq!(the_title(&mut kernel, root), shown("committed"));
    kernel.close().expect("close");

    // On disk: two units more — the auto-commit and the committed txn.
    assert_eq!(units(&dir).len(), units_before + 2, "{:?}", units(&dir));
}

#[test]
fn a_rollback_ends_a_failed_txn_and_is_acknowledged() {
    let (scratch, mut kernel) = kernel("dec53-rollback");
    let dir = scratch.path().to_path_buf();
    let root = project(&mut kernel);
    let before = units(&dir).len();

    begin_and_fail(&mut kernel, root);
    kernel
        .rollback_txn(SESSION)
        .expect("acknowledged: nothing was applied");
    assert_eq!(kernel.txn_ended(SESSION), None, "ended by name");
    assert!(!kernel.in_txn(SESSION));

    // With nothing ended and nothing open, a rollback is refused as it
    // always was — by another message than the rule's.
    let err = kernel
        .rollback_txn(SESSION)
        .expect_err("nothing to roll back");
    assert_eq!(err.code, codes::NO_OPEN_TXN, "{err:?}");
    assert_ne!(err.hint, TXN_ABORTED, "{err:?}");

    kernel
        .execute(SESSION, &subject(), &set_title(root, "auto-commit"))
        .expect("auto-commit");
    assert_eq!(the_title(&mut kernel, root), shown("auto-commit"));
    kernel.close().expect("close");

    // The failed txn, the refusal and the rollback left no unit: one for
    // the write that ran after.
    assert_eq!(units(&dir).len(), before + 1, "{:?}", units(&dir));
}

#[test]
fn a_failure_outside_a_txn_ends_nothing() {
    let (_scratch, mut kernel) = kernel("dec53-outside");
    let root = project(&mut kernel);
    failing(&mut kernel, SESSION);
    assert_eq!(
        kernel.txn_ended(SESSION),
        None,
        "no txn, nothing to keep ended"
    );
    kernel
        .execute(SESSION, &subject(), &set_title(root, "auto-commit"))
        .expect("the next command runs as auto-commit");
    assert_eq!(the_title(&mut kernel, root), shown("auto-commit"));
    kernel.begin_txn(SESSION).expect("begin");
    assert!(kernel.in_txn(SESSION));
    kernel.rollback_txn(SESSION).expect("rollback");
}

#[test]
fn the_failed_txn_is_the_session_s_own() {
    let (_scratch, mut kernel) = kernel("dec53-sessions");
    let root = project(&mut kernel);

    begin_and_fail(&mut kernel, root);
    // Another session writes, and holds the database's explicit txn, as
    // usual.
    kernel
        .execute(OTHER, &subject(), &set_title(root, "another session"))
        .expect("auto-commit from another session");
    kernel.begin_txn(OTHER).expect("the other session begins");
    kernel
        .execute(OTHER, &subject(), &set_title(root, "its scratch"))
        .expect("on its scratch");

    // The failed session is still refused.
    ended(
        kernel.execute(SESSION, &subject(), &set_title(root, "behind")),
        "a failed create_node",
    );
    // Its rollback ends its failed txn and touches no other's.
    kernel.rollback_txn(SESSION).expect("acknowledged");
    assert_eq!(kernel.txn_ended(SESSION), None);
    assert!(
        kernel.in_txn(OTHER),
        "the other session's txn is still open"
    );
    kernel
        .execute(OTHER, &subject(), &set_title(root, "still its scratch"))
        .expect("still on its scratch");
    kernel.commit_txn(OTHER).expect("the other session commits");
    assert_eq!(the_title(&mut kernel, root), shown("still its scratch"));
}

#[test]
fn two_sessions_may_each_hold_a_failed_txn() {
    let (_scratch, mut kernel) = kernel("dec53-two");
    let root = project(&mut kernel);

    kernel.begin_txn(SESSION).expect("begin");
    failing(&mut kernel, SESSION);
    // The database's one explicit txn is free: the other session begins —
    // and fails too.
    kernel.begin_txn(OTHER).expect("begin");
    failing(&mut kernel, OTHER);
    assert_eq!(kernel.txn_ended(SESSION), Some("a failed create_node"));
    assert_eq!(kernel.txn_ended(OTHER), Some("a failed create_node"));
    ended(
        kernel.execute(SESSION, &subject(), &set_title(root, "a")),
        "a failed create_node",
    );
    ended(
        kernel.execute(OTHER, &subject(), &set_title(root, "b")),
        "a failed create_node",
    );

    // Each ends its own: a rollback here, a commit there.
    kernel.rollback_txn(SESSION).expect("acknowledged");
    assert_eq!(kernel.txn_ended(SESSION), None);
    assert_eq!(kernel.txn_ended(OTHER), Some("a failed create_node"));
    ended(
        kernel.execute(OTHER, &subject(), &set_title(root, "b")),
        "a failed create_node",
    );
    ended(
        kernel.commit_txn(OTHER).map(|lsns| lsns.last),
        "a failed create_node",
    );
    assert_eq!(kernel.txn_ended(OTHER), None);
    kernel
        .execute(OTHER, &subject(), &set_title(root, "b"))
        .expect("auto-commit at last");
    assert_eq!(the_title(&mut kernel, root), shown("b"));
}

#[test]
fn a_command_that_never_joins_a_txn_ends_it() {
    let (_scratch, mut kernel) = kernel("dec53-never-joins");
    let root = project(&mut kernel);
    kernel.begin_txn(SESSION).expect("begin");
    kernel
        .execute(SESSION, &subject(), &set_title(root, "on the scratch"))
        .expect("on the scratch");
    let err = kernel
        .execute(SESSION, &subject(), &Command::SchemaTxn { ops: Vec::new() })
        .expect_err("SCHEMA_TXN never joins an explicit txn");
    assert_eq!(err.code, codes::INVALID_KEY, "{err:?}");
    assert!(
        !kernel.in_txn(SESSION),
        "the refusal ended it: no scratch is held"
    );
    assert_eq!(kernel.txn_ended(SESSION), Some("a failed schema_txn"));
    ended(
        kernel.execute(SESSION, &subject(), &set_title(root, "behind")),
        "a failed schema_txn",
    );
    kernel.rollback_txn(SESSION).expect("acknowledged");
    assert_eq!(
        the_title(&mut kernel, root),
        "<none>",
        "the scratch's write never landed"
    );
}

#[test]
fn a_frame_the_host_could_not_read_ends_the_txn() {
    let (_scratch, mut kernel) = kernel("dec53-unreadable");
    let root = project(&mut kernel);
    let before = kernel.last_lsn();

    // With no txn of the session open, it ends nothing.
    kernel
        .fail_txn(SESSION, "an unreadable frame")
        .expect("nothing to end");
    assert_eq!(kernel.txn_ended(SESSION), None);

    kernel.begin_txn(SESSION).expect("begin");
    kernel
        .fail_txn(SESSION, "a CreateNode frame the host could not read")
        .expect("the txn is ended");
    assert!(!kernel.in_txn(SESSION));
    assert_eq!(
        kernel.txn_ended(SESSION),
        Some("a CreateNode frame the host could not read")
    );
    ended(
        kernel.execute(SESSION, &subject(), &set_title(root, "behind")),
        "a CreateNode frame the host could not read",
    );
    assert_eq!(kernel.last_lsn(), before, "nothing of it was journaled");
    kernel.rollback_txn(SESSION).expect("acknowledged");
}
