//! T-507 — `machine.v<N>`, the sidecar beside a snapshot (SPEC-03 §9.12b).
//! Journal time, every GUARD edge's arming moment and the timer wheel live
//! only in memory; a checkpoint writes them beside the snapshot and a reopen
//! reads them back — so timers survive a restart, the journal is read from
//! the checkpoint's rotation on, and a damaged prefix is never read. The
//! sidecar is derived state: the same work gives the same bytes, and no
//! digest sees it.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_schema::entities::*;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Kernel, Reply};

fn st(k: &str, name: &str, success: bool, failure: bool) -> State {
    State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    }
}

fn timed_op(
    k: &str,
    model: &str,
    from: &str,
    to: &str,
    actors: Vec<ActorClass>,
    timing: TransitionTiming,
) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key(k),
            key(model),
            key(from),
            key(to),
            Vec::new(),
            actors,
            None,
            timing,
            Vec::new(),
        )
        .expect("shape"),
    )
}

/// `order_flow`: `approve` within 100 ms of `pending`, else `expire`.
fn schema() -> Vec<SchemaOp> {
    let human = || vec![ActorClass::Human];
    vec![
        SchemaOp::CreateGraph(GraphSchema {
            key: key("g"),
            display_name: "G".into(),
            created_at_us: 0,
        }),
        SchemaOp::CreateKeyType(KeyTypeDef {
            key: key("ordinal"),
            density: Density::Dense,
            axis: AxisKind::Ordinal,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("order_flow"),
                ModelClass::Finalizing,
                vec![
                    st("pending", "Pending", false, false),
                    st("approved", "Approved", true, false),
                    st("expired", "Expired", false, true),
                ],
                key("pending"),
            )
            .unwrap(),
        ),
        timed_op(
            "approve",
            "order_flow",
            "pending",
            "approved",
            human(),
            TransitionTiming {
                lag_ms: None,
                deadline_ms: Some(100),
                on_deadline: Some(key("expire")),
            },
        ),
        timed_op(
            "expire",
            "order_flow",
            "pending",
            "expired",
            Vec::new(),
            TransitionTiming::default(),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("order"),
            display_name: "Order".into(),
            parent_type: None,
            state_model: key("order_flow"),
            attribute_sets: vec![],
            key_type: key("ordinal"),
            state_locks: vec![],
        }),
    ]
}

fn open(name: &str) -> (latticedb_tests::scratch::Scratch, Kernel, NodeId) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema() })
        .expect("schema");
    let order = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("g"),
                node_type: key("order"),
                parent: None,
                attrs: vec![],
            },
        )
        .expect("create order")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    };
    (dir, kernel, order)
}

fn advance(kernel: &mut Kernel, to_us: u64) {
    kernel
        .execute(0, &subject(), &Command::AdvanceTime { to_us })
        .expect("advance");
}

fn state_of(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("state")
        .to_string()
}

/// The same work in two databases gives the same sidecar bytes — derived
/// state, a deterministic function of the journal (D3); a reopen's digest is
/// the live one's; nothing of the sidecar is in any digest.
#[test]
fn the_sidecar_is_derived_state_and_the_work_is_reproducible() {
    let run = |name: &str| -> (latticedb_tests::scratch::Scratch, Vec<u8>, String) {
        let (dir, mut kernel, order) = open(name);
        advance(&mut kernel, 40_000);
        kernel.checkpoint().expect("checkpoint");
        let live = digest(kernel.state());
        kernel.close().expect("close");
        let bytes = std::fs::read(dir.join("machine.v2")).expect("the sidecar");
        let (reopened, _) = Kernel::open(&dir, options()).expect("reopen");
        assert_eq!(digest(reopened.state()), live, "reopen: identity");
        assert_eq!(
            reopened.logical_us(),
            40_000,
            "journal time comes back from the sidecar"
        );
        assert_eq!(state_of(&reopened, order), "pending");
        reopened.close().expect("close");
        (dir, bytes, live)
    };
    let (_a, bytes_a, live_a) = run("sidecar-a");
    let (_b, bytes_b, live_b) = run("sidecar-b");
    assert_eq!(bytes_a, bytes_b, "the same work, the same sidecar");
    assert_eq!(live_a, live_b);
    assert!(bytes_a.starts_with(b"LDBM"), "the magic");
}

/// A deadline armed before a close survives the reopen — with a checkpoint
/// in between and without one — and fires at its true time.
#[test]
fn a_deadline_survives_a_restart() {
    for checkpoint in [false, true] {
        let (dir, mut kernel, order) = open(if checkpoint {
            "sidecar-cp"
        } else {
            "sidecar-nocp"
        });
        advance(&mut kernel, 50_000);
        if checkpoint {
            kernel.checkpoint().expect("checkpoint");
        }
        kernel.close().expect("close");
        let (mut reopened, _) = Kernel::open(&dir, options()).expect("reopen");
        advance(&mut reopened, 99_000);
        assert_eq!(
            state_of(&reopened, order),
            "pending",
            "not early (checkpoint {checkpoint})"
        );
        advance(&mut reopened, 100_000);
        assert_eq!(
            state_of(&reopened, order),
            "expired",
            "the deadline fired at its true time (checkpoint {checkpoint})"
        );
        reopened.close().expect("close");
    }
}

/// Without a sidecar — a snapshot written before §9.12b — open falls back
/// to the journal scan: everything the scan can rebuild is rebuilt, and the
/// journal is read whole again.
#[test]
fn a_missing_sidecar_falls_back_to_the_scan() {
    let (dir, mut kernel, order) = open("sidecar-fallback");
    advance(&mut kernel, 70_000);
    kernel.checkpoint().expect("checkpoint");
    let live = digest(kernel.state());
    kernel.close().expect("close");
    std::fs::remove_file(dir.join("machine.v2")).expect("no sidecar");
    let reopened = Kernel::open(&dir, options())
        .expect("the scan still opens it")
        .0;
    assert_eq!(digest(reopened.state()), live);
    assert_eq!(reopened.logical_us(), 70_000);
    assert_eq!(state_of(&reopened, order), "pending");
    reopened.close().expect("close");
}

/// A damaged sidecar is refused by name — never silently ignored in favour
/// of a scan that may not be possible.
#[test]
fn a_damaged_sidecar_refuses_the_open() {
    let (dir, mut kernel, _order) = open("sidecar-damaged");
    kernel.checkpoint().expect("checkpoint");
    kernel.close().expect("close");
    let path = dir.join("machine.v2");
    let mut bytes = std::fs::read(&path).expect("the sidecar");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    std::fs::write(&path, &bytes).expect("the damaged sidecar");
    match Kernel::open(&dir, options()) {
        Ok((kernel, _)) => {
            kernel.close().expect("close");
            panic!("a damaged sidecar must refuse the open")
        }
        Err(err) => assert!(err.to_string().contains("machine facts corrupt"), "{err}"),
    }
}

/// The current generation's sidecar and the previous one's are kept — the
/// previous generation stays whole as the fallback (SPEC-03 §8, §9.12c) —
/// and older ones go with their snapshots.
#[test]
fn old_sidecars_go_with_their_snapshots() {
    let (dir, mut kernel, _order) = open("sidecar-gc");
    kernel.checkpoint().expect("checkpoint");
    kernel.checkpoint().expect("checkpoint");
    let mut kept: Vec<String> = std::fs::read_dir(&dir)
        .expect("dir")
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.starts_with("machine.v"))
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        vec![String::from("machine.v2"), String::from("machine.v3")],
        "the current one and the previous generation's; the oldest is gone"
    );
    kernel.close().expect("close");
}
