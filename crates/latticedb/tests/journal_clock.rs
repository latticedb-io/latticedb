//! T-317 — the Host clock over journal time (SPEC-03 §9.12). Journal time
//! follows the Host's monotonic clock, one `ADVANCE_TIME` per timer-wheel
//! tick; a reopen restores the time from the journal and the clock continues
//! from there — a fresh process never moves time back. Driven through the
//! assembled kernel with the config's own tick.

use lattice_core::ids::NodeId;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Kernel, Reply, Subject};
use latticedb::clock::{ClockError, JournalClock};
use latticedb::config::{HostConfig, parse_config, profiles::DEV_TOML};
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-journal-clock-{name}-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn key(s: &str) -> Key {
    Key::parse(s).expect("fixture key")
}

fn subject() -> Subject {
    Subject::trusted("host-test")
}

/// A 5 ms timer-wheel tick — a legal `engine.timer_wheel_tick_ms`.
fn config() -> HostConfig {
    let mut cfg = parse_config(DEV_TOML).expect("dev profile");
    cfg.engine.timer_wheel_tick_ms = 5;
    cfg.validate().expect("a legal config");
    cfg
}

fn state(k: &str, name: &str, success: bool, failure: bool) -> State {
    State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    }
}

fn transition(
    k: &str,
    from: &str,
    to: &str,
    actors: Vec<ActorClass>,
    timing: TransitionTiming,
) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key(k),
            key("order_flow"),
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

/// `approve` within 20 ms of `pending`, else the engine fires `expire`.
fn schema() -> Vec<SchemaOp> {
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
                    state("pending", "Pending", false, false),
                    state("approved", "Approved", true, false),
                    state("expired", "Expired", false, true),
                ],
                key("pending"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateNodeType(NodeType {
            key: key("order"),
            display_name: "Order".into(),
            parent_type: None,
            state_model: key("order_flow"),
            attribute_sets: Vec::new(),
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
        transition(
            "approve",
            "pending",
            "approved",
            vec![ActorClass::Human],
            TransitionTiming {
                lag_ms: None,
                deadline_ms: Some(20),
                on_deadline: Some(key("expire")),
            },
        ),
        transition(
            "expire",
            "pending",
            "expired",
            Vec::new(),
            TransitionTiming::default(),
        ),
    ]
}

fn create_order(kernel: &mut Kernel) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("g"),
                node_type: key("order"),
                parent: None,
                attrs: Vec::new(),
            },
        )
        .expect("create order")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn state_key(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("the node has a state")
        .to_string()
}

/// The Host loop: every due tick is one `ADVANCE_TIME` unit — never refused
/// — until `until` says stop (bounded in wall time: a stuck loop fails the
/// test instead of hanging it).
fn run_clock(
    kernel: &mut Kernel,
    clock: &mut JournalClock,
    mut until: impl FnMut(&Reply) -> bool,
) -> Option<Reply> {
    let limit = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(to_us) = clock.next_tick() {
            let reply = kernel
                .advance_time(0, &subject(), to_us)
                .unwrap_or_else(|e| panic!("a Host tick is never refused: {e}"));
            assert!(
                kernel.logical_us() >= to_us,
                "journal time is never behind the clock"
            );
            if until(&reply) {
                return Some(reply);
            }
        }
        assert!(Instant::now() < limit, "the Host clock ran for 10 s");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ticks(count: u64) -> impl FnMut(&Reply) -> bool {
    let mut seen = 0u64;
    move |_| {
        seen += 1;
        seen >= count
    }
}

#[test]
fn a_zero_tick_is_refused_and_a_fresh_clock_waits_for_its_interval() {
    assert_eq!(JournalClock::new(0, 0).err(), Some(ClockError::ZeroTick));
    let mut clock = JournalClock::new(7_500_000, 60_000).expect("clock");
    assert!(clock.now_us() >= 7_500_000, "never below the restored time");
    assert!(clock.now_us() < 7_600_000, "and barely past it");
    assert_eq!(
        clock.next_tick(),
        None,
        "a 60 s interval is not due at once"
    );
}

#[test]
fn one_unit_per_tick_and_a_full_interval_of_quiet_after_a_stall() {
    let mut clock = JournalClock::new(1_000, 20).expect("clock");
    std::thread::sleep(Duration::from_millis(90));
    let first = clock
        .next_tick()
        .expect("due after 90 ms of a 20 ms interval");
    assert!(
        first >= 1_000 + 90_000,
        "to_us is the restored time plus the elapsed time: {first}"
    );
    assert_eq!(
        clock.next_tick(),
        None,
        "no burst: the ticks missed during the stall are not replayed"
    );
    std::thread::sleep(Duration::from_millis(60));
    let second = clock.next_tick().expect("due again");
    assert!(
        second >= first + 20_000,
        "at least an interval apart: {first} → {second}"
    );
}

#[test]
fn a_deadline_fires_under_the_host_clock_and_a_restart_continues_where_time_stopped() {
    let dir = test_dir("deadline");
    let config = config();
    let mut kernel =
        Kernel::create(&dir, 1, kernel_options(&config, monotonic_clock())).expect("create");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema() })
        .expect("schema");
    let order = create_order(&mut kernel);
    assert_eq!(kernel.logical_us(), 0);
    // The tick interval IS the configured timer-wheel granularity.
    let mut clock =
        JournalClock::new(kernel.logical_us(), config.engine.timer_wheel_tick_ms).expect("clock");
    let mut fired = None;
    run_clock(&mut kernel, &mut clock, |reply| match reply {
        Reply::Advanced { to_us, fired: list } => {
            if list.is_empty() {
                false
            } else {
                fired = Some((*to_us, list.clone()));
                true
            }
        }
        other => panic!("expected an Advanced reply, got {other:?}"),
    })
    .expect("the deadline fires");
    let (at, list) = fired.expect("a firing");
    assert_eq!(list, vec![(order, key("expire"))]);
    assert!(at >= 20_000, "not before the 20 ms deadline: {at}");
    assert_eq!(state_key(&kernel, order), "expired");
    let stopped = kernel.logical_us();
    kernel.close().expect("close");

    // A fresh process: a fresh monotonic origin, the restored journal time.
    let (mut reopened, _) =
        Kernel::open(&dir, kernel_options(&config, monotonic_clock())).expect("reopen");
    assert_eq!(reopened.logical_us(), stopped, "restored from the journal");
    assert_eq!(state_key(&reopened, order), "expired", "replay agrees");
    let mut clock =
        JournalClock::new(reopened.logical_us(), config.engine.timer_wheel_tick_ms).expect("clock");
    run_clock(&mut reopened, &mut clock, ticks(6)).expect("six ticks");
    assert!(
        reopened.logical_us() >= stopped,
        "a restart never moves journal time back"
    );
    assert!(
        clock.now_us() < stopped + 2_000_000,
        "the loop did not spin: {} µs in six ticks",
        clock.now_us() - stopped
    );
    reopened.close().expect("close");
}
