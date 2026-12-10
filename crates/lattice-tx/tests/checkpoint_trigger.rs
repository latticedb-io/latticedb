//! T-316 acceptance, kernel half — the automatic checkpoint (SPEC-03 §9.13;
//! BACKLOG SQ-26). After a committed unit, when journal bytes appended since
//! the last checkpoint exceed `checkpoint_journal_bytes`, the kernel
//! checkpoints synchronously before the next unit is admitted:
//!
//! - it fires at the configured size and never with 0;
//! - identical workloads checkpoint at identical LSNs, and the placement
//!   changes the storage layout, never the state — across triggers and
//!   across restarts (replay identity, SPEC-03 §1 D2);
//! - the measure survives a restart (the journal the last checkpoint left);
//! - a failing automatic checkpoint never fails the command that triggered
//!   it: it is logged, counted, and retried by the next unit.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_schema::entities::ActorClass;
use lattice_tx::{Command, Kernel, KernelOptions, Read, Reply, Row};
use std::path::Path;

fn options_with_trigger(bytes: u64) -> KernelOptions {
    let mut options = options();
    options.limits.checkpoint_journal_bytes = bytes;
    options
}

fn fresh(dir: &Path, trigger: u64) -> Kernel {
    let mut kernel =
        Kernel::create(dir, 1, options_with_trigger(trigger)).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("install schema");
    kernel
}

fn title(text: impl AsRef<str>) -> Value {
    Value::str(text.as_ref()).expect("title")
}

fn node(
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

/// xorshift64* — the seeded generator (SPEC-03 D4 keeps it out of stored bytes).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// What one run of the log ended with.
struct Run {
    digest: String,
    last_lsn: u64,
    generation: u64,
    snapshot_id: u64,
    /// The COMMIT LSN after which each automatic checkpoint ran — the ones
    /// the schema install itself triggered are counted in `setup`, not here.
    fired: Vec<u64>,
    setup: u64,
    auto: u64,
    failures: u64,
}

/// A deterministic command log: tasks, monotone attribute writes, row
/// appends and actions. A refused command (an action from a state it cannot
/// leave) is part of the log's shape and commits nothing.
fn run(dir: &Path, trigger: u64, units: usize) -> Run {
    let mut kernel = fresh(dir, trigger);
    let setup = kernel.auto_checkpoints().0;
    let project = node(&mut kernel, "project", None, vec![("title", title("P"))]);
    let mut tasks: Vec<NodeId> = Vec::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut fired: Vec<u64> = Vec::new();
    for i in 1..=units {
        let before = kernel.auto_checkpoints().0;
        let step = rng.below(4);
        let mut pick = || tasks[rng.below(tasks.len() as u64) as usize];
        let outcome = match (step, tasks.is_empty()) {
            (0, _) | (_, true) if tasks.len() < 40 => kernel
                .execute(
                    0,
                    &subject(),
                    &Command::CreateNode {
                        graph: key("pm"),
                        node_type: key("task"),
                        parent: Some(project),
                        attrs: vec![
                            (key("title"), title(format!("task {i}"))),
                            (key("amount"), Value::I64(i as i64)),
                        ],
                    },
                )
                .inspect(|reply| {
                    if let Reply::Created(id) = reply {
                        tasks.push(*id);
                    }
                }),
            (1, false) => kernel.execute(
                0,
                &subject(),
                &Command::AttrSet {
                    node: pick(),
                    attr: key("amount"),
                    value: Value::I64(i as i64),
                },
            ),
            (2, false) => kernel.execute(
                0,
                &subject(),
                &Command::RowAppend {
                    node: pick(),
                    set: key("task_table"),
                    rows: (0..3)
                        .map(|r| Row {
                            k_skip: 0,
                            cells: vec![
                                (key("log"), Value::I64(i as i64 * 3 + r)),
                                (key("reading"), Value::F64(i as f64 / 7.0 + r as f64)),
                            ],
                        })
                        .collect(),
                },
            ),
            _ => kernel.execute(
                0,
                &subject(),
                &Command::Action {
                    node: pick(),
                    transition: key("fail"),
                    actor: ActorClass::Human,
                    payload: None,
                },
            ),
        };
        // Only a state-machine refusal is expected in this log.
        if let Err(e) = &outcome {
            assert!(
                matches!(
                    e.code,
                    lattice_tx::codes::REQUIREMENTS_UNMET
                        | lattice_tx::codes::TERMINAL
                        | lattice_tx::codes::ORDER_CONFLICT
                ),
                "only a state-machine refusal is expected: {e}"
            );
        } else {
            assert!(
                trigger == 0 || kernel.journal_bytes_since_checkpoint() <= trigger,
                "at every acked command the measure is back under the trigger"
            );
        }
        if kernel.auto_checkpoints().0 > before {
            fired.push(kernel.last_lsn());
        }
    }
    Run {
        digest: digest(kernel.state()),
        last_lsn: kernel.last_lsn(),
        generation: kernel.manifest().generation,
        snapshot_id: kernel.manifest().snapshot_id,
        fired,
        setup,
        auto: kernel.auto_checkpoints().0,
        failures: kernel.auto_checkpoints().1,
    }
}

/// Bytes of the journal segments numbered `from` or higher, from the files.
fn on_disk_bytes_since(dir: &Path, from: u32) -> u64 {
    std::fs::read_dir(dir.join("journal"))
        .expect("journal dir")
        .map(|e| e.expect("entry"))
        .filter(|e| {
            let path = e.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            stem.len() == 12 && stem.parse::<u32>().is_ok_and(|n| n >= from)
        })
        .map(|e| e.metadata().expect("meta").len())
        .sum()
}

/// With no trigger there is no automatic checkpoint; with one it fires, and
/// each firing is one generation and one snapshot.
#[test]
fn the_trigger_fires_at_the_configured_size_and_never_with_zero() {
    let off = run(&test_dir("trigger-off"), 0, 300);
    assert_eq!((off.auto, off.failures), (0, 0), "0 = explicit only");
    assert_eq!((off.generation, off.snapshot_id), (1, 1), "nothing moved");
    assert!(off.fired.is_empty());

    let on = run(&test_dir("trigger-on"), 1_500, 300);
    assert!(
        on.auto >= 2,
        "300 units over a 1500-byte trigger checkpoint repeatedly"
    );
    assert_eq!(on.failures, 0);
    assert_eq!(
        on.fired.len() as u64 + on.setup,
        on.auto,
        "one recorded LSN per checkpoint of the log, plus the schema install's own"
    );
    assert!(
        on.fired.windows(2).all(|w| w[1] > w[0]),
        "checkpoints are recorded in journal order: {:?}",
        on.fired
    );
    assert_eq!(on.generation, 1 + on.auto, "one MANIFEST generation each");
    assert_eq!(on.snapshot_id, 1 + on.auto, "one snapshot each");
}

/// SPEC-03 §9.13: the measure is a function of the journal alone — two fresh
/// copies of one workload checkpoint at identical LSNs.
#[test]
fn identical_workloads_checkpoint_at_identical_lsns() {
    let a = run(&test_dir("same-a"), 1_500, 400);
    let b = run(&test_dir("same-b"), 1_500, 400);
    assert!(
        !a.fired.is_empty() && a.auto >= 3,
        "the log checkpoints more than once under this trigger"
    );
    assert_eq!(a.fired, b.fired, "the same placement");
    assert_eq!(a.digest, b.digest, "the same state");
    assert_eq!(a.last_lsn, b.last_lsn);
    assert!(
        a.fired.iter().all(|lsn| *lsn <= a.last_lsn),
        "every checkpoint sits inside the journal it measured"
    );
}

/// SPEC-03 D2: where checkpoints fall is storage layout. Three triggers,
/// one state — before and after a restart.
#[test]
fn checkpoint_placement_changes_the_layout_never_the_state() {
    let dirs = [
        test_dir("place-0"),
        test_dir("place-small"),
        test_dir("place-large"),
    ];
    let runs = [
        run(&dirs[0], 0, 400),
        run(&dirs[1], 1_200, 400),
        run(&dirs[2], 60_000, 400),
    ];
    assert_eq!(runs[0].digest, runs[1].digest, "no trigger vs. eager");
    assert_eq!(runs[1].digest, runs[2].digest, "eager vs. sparse");
    let lsns: Vec<u64> = runs.iter().map(|r| r.last_lsn).collect();
    assert_eq!(lsns[0], lsns[1], "one LSN sequence whatever the placement");
    assert_eq!(lsns[1], lsns[2]);
    assert_eq!(
        (runs[0].auto, runs[2].auto),
        (0, 0),
        "400 units never reach 60 KiB"
    );
    assert!(runs[1].auto >= 2);

    for (dir, run) in dirs.iter().zip(&runs) {
        let reopened = Kernel::open(dir, options()).expect("reopen").0;
        assert_eq!(
            digest(reopened.state()),
            run.digest,
            "replay from this placement reproduces the state exactly"
        );
        assert_eq!(reopened.last_lsn(), run.last_lsn);
        assert_eq!(reopened.manifest().generation, run.generation);
        reopened.close().expect("close");
    }
}

/// SPEC-03 §9.13: the measure is the journal the last checkpoint left — so
/// it is rebuilt at open from the segments, and it is right again after a
/// checkpoint and another restart.
#[test]
fn the_measure_is_rebuilt_from_the_journal_at_open() {
    let dir = test_dir("measure");
    let mut kernel = fresh(&dir, 10_000);
    let project = node(&mut kernel, "project", None, vec![]);
    let mut tasks = Vec::new();
    for i in 0..500 {
        tasks.push(node(
            &mut kernel,
            "task",
            Some(project),
            vec![("title", title(format!("t{i}")))],
        ));
        if kernel.journal_bytes_since_checkpoint() > 4_000 {
            break;
        }
    }
    let before_close = kernel.journal_bytes_since_checkpoint();
    let segment = kernel.manifest().journal_segment;
    assert!(
        (4_000..10_000).contains(&before_close),
        "past 4000, under the trigger: {before_close}"
    );
    assert_eq!(kernel.auto_checkpoints().0, 0, "not yet");
    kernel.close().expect("close");

    let mut reopened = Kernel::open(&dir, options_with_trigger(10_000))
        .expect("reopen")
        .0;
    assert_eq!(
        reopened.journal_bytes_since_checkpoint(),
        on_disk_bytes_since(&dir, segment),
        "at open the measure is the bytes of the segments the last checkpoint left"
    );
    assert_eq!(reopened.journal_bytes_since_checkpoint(), before_close);

    let mut fired_at = None;
    // Bounded: a trigger that never fires fails the `expect`, it does not spin
    // forever (a hung test is not a caught mutation).
    for i in 0..1_000 {
        node(
            &mut reopened,
            "task",
            Some(project),
            vec![("title", title(format!("more {i}")))],
        );
        if reopened.auto_checkpoints().0 == 1 {
            fired_at = Some(reopened.last_lsn());
            break;
        }
    }
    let fired_at = fired_at.expect("the trigger fires once the journal grows past it");
    assert_eq!(
        reopened.journal_bytes_since_checkpoint(),
        0,
        "a checkpoint resets the measure"
    );
    let segment_after = reopened.manifest().journal_segment;
    assert!(segment_after > segment, "a checkpoint starts a new segment");
    reopened.close().expect("close");

    let again = Kernel::open(&dir, options_with_trigger(10_000))
        .expect("reopen")
        .0;
    assert_eq!(
        again.journal_bytes_since_checkpoint(),
        on_disk_bytes_since(&dir, segment_after),
        "and after a checkpoint + restart it is the new segment's bytes"
    );
    assert_eq!(again.last_lsn(), fired_at);
    again.close().expect("close");
}

/// The unit that triggers a checkpoint is committed whatever the checkpoint
/// does: a failure is counted and logged, the kernel is not poisoned, and
/// the next unit retries it.
#[test]
fn a_failing_automatic_checkpoint_never_fails_the_command() {
    // A root process writes through read-only directory permissions.
    if std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
    {
        eprintln!("skipped: running as root, directory permissions do not apply");
        return;
    }
    // A trigger the fixture's schema txn provably does not reach, so the
    // first checkpoint that is due happens with `parts` already read-only.
    // The directory outlives the kernel made in it (TASKS.md T-525): a
    // guard dropped here took it away, and the measure below read nothing.
    let probe_dir = test_dir("trigger-probe");
    let probe = fresh(&probe_dir, 0);
    let schema_bytes = probe.journal_bytes_since_checkpoint();
    probe.close().expect("close");
    drop(probe_dir);
    let trigger = schema_bytes + 600;

    let dir = test_dir("trigger-failure");
    let mut kernel = Kernel::create(&dir, 1, options_with_trigger(trigger)).expect("create");
    let parts = dir.join("parts");
    let original = std::fs::metadata(&parts).expect("parts dir").permissions();
    let mut locked = original.clone();
    locked.set_readonly(true);
    std::fs::set_permissions(&parts, locked).expect("make parts read-only");

    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema_ops() })
        .expect("the schema command is acked");
    assert_eq!(
        kernel.auto_checkpoints(),
        (0, 0),
        "the schema txn is under the trigger"
    );
    let project = node(&mut kernel, "project", None, vec![]);

    let mut wrote = 1;
    while kernel.auto_checkpoints().1 < 3 && wrote < 200 {
        node(
            &mut kernel,
            "task",
            Some(project),
            vec![("title", title(format!("task {wrote}")))],
        );
        wrote += 1;
    }
    assert_eq!(
        kernel.auto_checkpoints(),
        (0, 3),
        "three checkpoints were due, three failed — and every command was acked"
    );
    assert!(
        kernel.journal_bytes_since_checkpoint() > trigger,
        "the measure still exceeds the trigger"
    );
    assert!(
        kernel
            .read(
                0,
                &Read::Snapshot {
                    graph: None,
                    subtree: None,
                    at_epoch: None
                }
            )
            .is_ok(),
        "not poisoned"
    );
    assert_eq!(kernel.manifest().generation, 1, "no checkpoint landed");

    std::fs::set_permissions(&parts, original).expect("make parts writable again");

    node(
        &mut kernel,
        "task",
        Some(project),
        vec![("title", title("after the repair"))],
    );
    assert_eq!(
        kernel.auto_checkpoints(),
        (1, 3),
        "the next unit retried the checkpoint and it succeeded"
    );
    assert_eq!(kernel.journal_bytes_since_checkpoint(), 0);
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options_with_trigger(trigger))
        .expect("reopen")
        .0;
    assert_eq!(
        reopened.manifest().generation,
        2,
        "the checkpoint landed on disk"
    );
    reopened.close().expect("close");
}
