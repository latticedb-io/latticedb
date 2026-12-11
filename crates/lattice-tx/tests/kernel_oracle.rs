//! T-502 — the full determinism oracle (SPEC-03 §1 D1–D4; SFT-1.1 across
//! 1000 randomized logs). The storage-level oracle (`lattice-storage`
//! `determinism_oracle`) proves the codecs and the journal; this one drives
//! the ASSEMBLED KERNEL: a seeded random log of commands — structure, edges
//! with guards and lags, cells, actions, journal time, explicit txns with a
//! racing session, checkpoints, schema txns, grants — run twice from the
//! same seed in two fresh databases must leave the same everything:
//!
//! - D2: every reply and every refusal identical; the state digest after the
//!   run and after a reopen identical to each other's;
//! - D4: every file of the database byte-for-byte identical — no wall-clock,
//!   PID or random value entered a stored byte;
//! - D3: after a checkpoint the snapshot and every part byte-identical.
//!
//! The seed is the log's number: a failure names it, and that one log can be
//! rerun on its own.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Kernel, KernelError, Read, Reply, Row, Subject, codes};
use lattice_validate::RequiredScope;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The number of logs the spec row names. `LATTICEDB_ORACLE_LOGS` overrides
/// it — for a quick local run, or for a longer nightly one.
const LOGS: usize = 1000;
/// Commands per log.
const COMMANDS: usize = 40;
/// The session that holds the explicit txn, the one that races it, and a
/// grant-less second subject whose refused reads and commands interleave
/// with open transactions (DEC-55, ED-95).
const TXN_SESSION: u64 = 0;
const RACER: u64 = 7;
const STRANGER: u64 = 8;

fn logs() -> usize {
    std::env::var("LATTICEDB_ORACLE_LOGS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LOGS)
}

/// xorshift64* — the storage oracle's generator, so both oracles speak of
/// seeds the same way.
/// What one log leaves: what the kernel answered, the live digest, the
/// digest after a reopen, and every file of the database directory.
type LogOutcome = (Vec<String>, String, String, Vec<(PathBuf, Vec<u8>)>);

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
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
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let index = self.below(items.len() as u64) as usize;
        &items[index]
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn key_of(k: &str) -> Key {
    key(k)
}

fn tr(
    k: &str,
    model: &str,
    from: &str,
    to: &str,
    actors: Vec<ActorClass>,
    timing: TransitionTiming,
) -> SchemaOp {
    SchemaOp::AddTransition(
        Transition::new(
            key_of(k),
            key_of(model),
            key_of(from),
            key_of(to),
            Vec::new(),
            actors,
            None,
            timing,
            Vec::new(),
        )
        .expect("shape"),
    )
}

/// The fixture plus what time, guards and grants need: a deadline on
/// `lapse`, an engine-armed spawn a guard can fire, an endless model a
/// source can leave and re-enter, a role to grant.
fn oracle_schema() -> Vec<SchemaOp> {
    let mut ops = schema_ops();
    ops.push(tr(
        "lapse",
        "task_flow",
        "open",
        "running",
        vec![ActorClass::Human],
        TransitionTiming {
            lag_ms: None,
            deadline_ms: Some(50),
            on_deadline: Some(key_of("auto_lapse")),
        },
    ));
    ops.push(tr(
        "auto_lapse",
        "task_flow",
        "open",
        "running",
        Vec::new(),
        TransitionTiming::default(),
    ));
    ops.push(SchemaOp::AddTransition(
        Transition::new(
            key_of("spawn_review"),
            key_of("task_flow"),
            key_of("open"),
            key_of("running"),
            Vec::new(),
            Vec::new(),
            None,
            TransitionTiming::default(),
            vec![Effect::Spawn {
                instance_of: key_of("subtask"),
            }],
        )
        .expect("shape"),
    ));
    ops.push(SchemaOp::CreateStateModel(
        StateModel::new(
            key_of("sensor_flow"),
            ModelClass::Endless,
            vec![
                State {
                    key: key_of("idle"),
                    name: "Idle".into(),
                    success_terminal: false,
                    failure_terminal: false,
                },
                State {
                    key: key_of("active"),
                    name: "Active".into(),
                    success_terminal: false,
                    failure_terminal: false,
                },
            ],
            key_of("idle"),
        )
        .expect("model"),
    ));
    ops.push(tr(
        "activate",
        "sensor_flow",
        "idle",
        "active",
        vec![ActorClass::Human],
        TransitionTiming::default(),
    ));
    ops.push(tr(
        "deactivate",
        "sensor_flow",
        "active",
        "idle",
        vec![ActorClass::Human],
        TransitionTiming::default(),
    ));
    ops.push(SchemaOp::CreateNodeType(NodeType {
        key: key_of("sensor"),
        display_name: "Sensor".into(),
        parent_type: None,
        state_model: key_of("sensor_flow"),
        attribute_sets: vec![key_of("task_meta")],
        key_type: key_of("ordinal"),
        state_locks: vec![],
    }));
    ops.push(SchemaOp::CreateRole(Role {
        key: key_of("reader"),
        scopes: vec![Scope::ReadSubtree],
    }));
    ops
}

/// A transcript line: what the kernel answered.
fn answer(result: &Result<Reply, KernelError>) -> String {
    match result {
        Ok(reply) => format!("ok {reply:?}"),
        Err(e) => format!("err {} {}", e.code, e.detail),
    }
}

/// Every file under `dir` by relative path with its bytes — the whole
/// database as it lies on disk. The writer's `LOCK` is not database content.
fn tree_bytes(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if path.file_name().is_some_and(|n| n != "LOCK") {
                out.push((
                    path.strip_prefix(base)
                        .expect("under the base")
                        .to_path_buf(),
                    std::fs::read(&path).expect("read"),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// What the generator knows about the database — only what it made itself;
/// the kernel stays the judge of every command.
struct World {
    nodes: Vec<NodeId>,
    edges: Vec<u64>,
    clock: u64,
    txn_left: usize,
}

impl World {
    fn node(&self, rng: &mut Rng) -> Option<NodeId> {
        (!self.nodes.is_empty()).then(|| self.nodes[rng.below(self.nodes.len() as u64) as usize])
    }
    fn two_nodes(&self, rng: &mut Rng) -> Option<(NodeId, NodeId)> {
        let a = self.node(rng)?;
        let b = self.node(rng)?;
        (a != b).then_some((a, b))
    }
}

const ALL_TYPES: [&str; 4] = ["project", "task", "subtask", "sensor"];
const SIGMAS: [&str; 4] = ["open", "running", "done", "failed"];
const TAUS: [&str; 3] = ["auto_done", "lapse", "spawn_review"];
const PREDICATES: [&str; 3] = ["has_title", "amount_gte_10", "owner_set"];
const ATTRS: [&str; 4] = ["title", "amount", "owner", "prio"];
const TIMED: [&str; 2] = ["lapse", "start"];
/// What a node of `task_flow` may be asked to do — `auto_done`, `auto_lapse`
/// and `spawn_review` are the engine's, never a user's.
const TASK_TRANSITIONS: [&str; 7] = [
    "start",
    "agent_start",
    "complete",
    "fail",
    "close",
    "spawn_sub",
    "lapse",
];

fn step(world: &World, rng: &mut Rng) -> u64 {
    world.clock + 1 + rng.below(120_000)
}

fn a_title(rng: &mut Rng) -> Value {
    Value::str(format!("t{}", rng.below(1000))).expect("a title")
}

/// The log's commands, driven against the kernel; the kernel is the judge of
/// each — refusals are part of the transcript.
fn run_log(dir: &Path, seed: u64, commands: usize) -> LogOutcome {
    let mut rng = Rng::new(seed);
    let mut kernel = Kernel::create(dir, 1, options()).expect("create database");
    kernel
        .execute(
            TXN_SESSION,
            &Subject::trusted("oracle"),
            &Command::SchemaTxn {
                ops: oracle_schema(),
            },
        )
        .expect("schema");
    let subject = Subject::trusted("oracle");
    let stranger = Subject::scoped(
        "stranger",
        vec![
            RequiredScope::ReadSubtree,
            RequiredScope::WriteStructure,
            RequiredScope::WriteAttribute,
            RequiredScope::InvokeAction,
            RequiredScope::Administer,
        ],
    );
    let mut stranger_rng = Rng::new(seed ^ 0x5EED_D311);
    let mut transcript = Vec::new();
    let mut world = World {
        nodes: Vec::new(),
        edges: Vec::new(),
        clock: 0,
        txn_left: 0,
    };
    let live_types = |kernel: &Kernel, ty: &str| -> Vec<NodeId> {
        let code = kernel.state().machine().node_type_code(&key_of(ty));
        (0..kernel.state().arrays().len() as u32)
            .map(NodeId)
            .filter(|n| kernel.state().arrays().is_alive(*n))
            .filter(|n| code.is_some_and(|c| kernel.state().arrays().type_of(*n) == c))
            .collect()
    };
    let live_edges = |kernel: &Kernel| -> Vec<u64> {
        (0..kernel.state().arrays().edge_slots() as u64)
            .filter(|e| {
                u32::try_from(*e)
                    .ok()
                    .and_then(|i| kernel.state().arrays().edge(lattice_core::ids::EdgeId(i)))
                    .is_some_and(|r| r.alive)
            })
            .collect()
    };

    for _ in 0..commands {
        // An explicit txn: begin, a few commands join it, then commit or
        // roll back. The kernel ends it itself when a command fails.
        if world.txn_left == 0 && !kernel.in_txn(TXN_SESSION) && rng.chance(6) {
            let r = kernel.begin_txn(TXN_SESSION);
            transcript.push(format!("TXN_BEGIN => {}", answer(&r.map(|()| Reply::Ok))));
            world.txn_left = 1 + rng.below(3) as usize;
        }
        let in_txn = kernel.in_txn(TXN_SESSION);
        // DEC-55 / ED-95: a second subject holding no grant sends refused
        // reads and refused commands — inside open txns and outside them.
        // Its denials land in the journal, must never drop TXN_SESSION's open
        // txn, and must never advance the conflict clock.
        if (in_txn && stranger_rng.chance(45)) || (!in_txn && stranger_rng.chance(10)) {
            if stranger_rng.chance(50) {
                let read = match world.node(&mut stranger_rng) {
                    Some(node) => Read::NodeRead { node },
                    None => Read::Snapshot {
                        graph: Some(key_of("pm")),
                        subtree: None,
                        at_epoch: None,
                    },
                };
                let denied = kernel.read_as(STRANGER, &stranger, &read);
                let err = denied.expect_err("stranger holds no read grant");
                assert_eq!(err.code, codes::FORBIDDEN, "{err}");
                transcript.push(format!("STRANGER read => err {} {}", err.code, err.detail));
            } else {
                let cmd = match world.node(&mut stranger_rng) {
                    Some(node) => Command::AttrSet {
                        node,
                        attr: key_of("title"),
                        value: a_title(&mut stranger_rng),
                    },
                    None => Command::CreateNode {
                        graph: key_of("pm"),
                        node_type: key_of("project"),
                        parent: None,
                        attrs: Vec::new(),
                    },
                };
                let denied = kernel.execute(STRANGER, &stranger, &cmd);
                let err = denied.expect_err("stranger holds no write grant");
                assert_eq!(err.code, codes::FORBIDDEN, "{err}");
                transcript.push(format!("STRANGER cmd => err {} {}", err.code, err.detail));
            }
            if in_txn {
                assert!(
                    kernel.in_txn(TXN_SESSION),
                    "ED-95: stranger's denial must not drop TXN_SESSION's open txn"
                );
            }
        }
        // The racing session either moves time (DEC-56: quiet ticks do not
        // conflict; timer-popping ticks do) or writes a real fact (always
        // ORDER_CONFLICT on commit).
        let racing = in_txn && rng.chance(50);
        let result = if racing {
            if rng.chance(50) {
                kernel.advance_time(RACER, &subject, step(&world, &mut rng))
            } else {
                let cmd = match world.node(&mut rng) {
                    Some(node) if kernel.state().arrays().is_alive(node) => Command::AttrSet {
                        node,
                        attr: key_of("title"),
                        value: a_title(&mut rng),
                    },
                    _ => Command::CreateNode {
                        graph: key_of("pm"),
                        node_type: key_of("project"),
                        parent: None,
                        attrs: Vec::new(),
                    },
                };
                let r = kernel.execute(RACER, &subject, &cmd);
                if let Ok(Reply::Created(id)) = &r {
                    world.nodes.push(*id);
                }
                r
            }
        } else {
            // A client that knows the rule (DEC-53) asks for time from
            // outside its txn: an ADVANCE_TIME inside it is refused, and the
            // refusal ends the txn. One time in a hundred that is done on
            // purpose — the refusal, the latch and the rollback below are
            // walked. Otherwise it is not sent, and the txn's turn passes
            // as it passed when the kernel refused it and kept the txn.
            let cmd = command(&mut rng, &mut world, &kernel);
            let inside = in_txn && matches!(cmd, Command::AdvanceTime { .. });
            let on_purpose = inside && rng.chance(1);
            let result = if inside && !on_purpose {
                transcript.push("ADVANCE_TIME inside the txn: not sent".to_string());
                Err(KernelError::new(
                    lattice_tx::codes::INVALID_KEY,
                    "",
                    "not sent: a client asks for time from outside its txn",
                ))
            } else {
                let result = kernel.execute(TXN_SESSION, &subject, &cmd);
                transcript.push(format!("{cmd:?} => {}", answer(&result)));
                if on_purpose {
                    transcript.push("ADVANCE_TIME inside the txn, on purpose".to_string());
                }
                result
            };
            match (&result, &cmd) {
                (Ok(Reply::Created(id)), _) => world.nodes.push(*id),
                (Ok(Reply::Edge(id)), _) => world.edges.push(*id),
                (Ok(Reply::Advanced { to_us, .. }), _) => world.clock = *to_us,
                (Ok(_), Command::DeleteNode { .. }) | (Ok(_), Command::Unlink { .. }) => {
                    // A cascade takes children and edges with it.
                    world.nodes = live_types(&kernel, "project");
                    let mut rest: Vec<NodeId> = ALL_TYPES
                        .iter()
                        .flat_map(|t| live_types(&kernel, t))
                        .collect();
                    world.nodes.append(&mut rest);
                    world.edges = live_edges(&kernel);
                }
                _ => {}
            }
            result
        };
        if racing {
            transcript.push(format!("RACER advance_time => {}", answer(&result)));
            if let Ok(Reply::Advanced { to_us, .. }) = result {
                world.clock = to_us;
            }
        }
        if in_txn {
            world.txn_left = world.txn_left.saturating_sub(1);
            if world.txn_left == 0 && kernel.in_txn(TXN_SESSION) {
                let commit = rng.chance(75);
                let r = if commit {
                    kernel.commit_txn(TXN_SESSION).map(|lsns| lsns.last)
                } else {
                    kernel.rollback_txn(TXN_SESSION).map(|()| 0)
                };
                transcript.push(format!(
                    "TXN_{} => {}",
                    if commit { "COMMIT" } else { "ROLLBACK" },
                    match &r {
                        Ok(last) => format!("ok {last}"),
                        Err(e) => format!("err {} {}", e.code, e.detail),
                    }
                ));
            }
        } else {
            world.txn_left = 0;
        }
        // A failed command inside the txn ended it, and it stays ended
        // until the session ends it by name (DEC-53): the client rolls
        // back, as it must before any other command.
        if in_txn && !kernel.in_txn(TXN_SESSION) {
            transcript.push("TXN_ABORTED (a command failed)".to_string());
            world.txn_left = 0;
            if kernel.txn_ended(TXN_SESSION).is_some() {
                let r = kernel.rollback_txn(TXN_SESSION);
                transcript.push(format!(
                    "TXN_ROLLBACK(after a failure) => {}",
                    answer(&r.map(|()| Reply::Ok))
                ));
            }
        }
        // The world is what is LIVE: a rolled-back creation never existed, a
        // cascade took more than its root, a committed txn's nodes did land.
        world.nodes.retain(|n| kernel.state().arrays().is_alive(*n));
        world.edges.retain(|e| {
            u32::try_from(*e)
                .ok()
                .and_then(|i| kernel.state().arrays().edge(lattice_core::ids::EdgeId(i)))
                .is_some_and(|r| r.alive)
        });
    }
    if kernel.in_txn(TXN_SESSION) {
        let r = kernel.rollback_txn(TXN_SESSION);
        transcript.push(format!(
            "TXN_ROLLBACK(final) => {}",
            answer(&r.map(|()| Reply::Ok))
        ));
    }
    kernel.checkpoint().expect("checkpoint");
    let live = digest(kernel.state());
    kernel.close().expect("close");
    let bytes = tree_bytes(dir);
    let (reopened, _) = Kernel::open(dir, options()).expect("reopen");
    let after = digest(reopened.state());
    reopened.close().expect("close");
    (transcript, live, after, bytes)
}

/// One seeded command. Parents are chosen by the live types so that
/// creations mostly succeed; everything else is offered as is.
fn command(rng: &mut Rng, world: &mut World, kernel: &Kernel) -> Command {
    fn typed(kernel: &Kernel, ty: &str) -> Vec<NodeId> {
        let code = kernel.state().machine().node_type_code(&key_of(ty));
        (0..kernel.state().arrays().len() as u32)
            .map(NodeId)
            .filter(|n| kernel.state().arrays().is_alive(*n))
            .filter(|n| code.is_some_and(|c| kernel.state().arrays().type_of(*n) == c))
            .collect()
    }
    fn of_type(kernel: &Kernel, ty: &str, rng: &mut Rng) -> Option<NodeId> {
        let mut v = typed(kernel, ty);
        (!v.is_empty()).then(|| v.swap_remove(rng.below(v.len() as u64) as usize))
    }
    match rng.below(100) {
        0..=19 => {
            let (node_type, parent) = match rng.below(4) {
                0 => ("project", None),
                1 => ("task", of_type(kernel, "project", rng)),
                2 => ("subtask", of_type(kernel, "task", rng)),
                _ => ("sensor", None),
            };
            let needs_parent = matches!(node_type, "task" | "subtask");
            match (needs_parent, parent) {
                (true, None) => Command::AdvanceTime {
                    to_us: step(world, rng),
                },
                (false, _) | (true, Some(_)) => Command::CreateNode {
                    graph: key_of("pm"),
                    node_type: key_of(node_type),
                    parent,
                    attrs: if rng.chance(60) {
                        vec![(key_of("title"), a_title(rng))]
                    } else {
                        Vec::new()
                    },
                },
            }
        }
        20..=24 => match world.node(rng).or_else(|| of_type(kernel, "project", rng)) {
            Some(n) if kernel.state().arrays().is_alive(n) => Command::DeleteNode {
                node: n,
                cascade: rng.chance(70),
            },
            _ => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        25..=34 => match world.two_nodes(rng).or_else(|| {
            let a = typed(kernel, "project").first().copied()?;
            let b = typed(kernel, "task").first().copied()?;
            Some((a, b))
        }) {
            Some((src, dst)) => {
                let kind = *rng.pick(&[1u8, 2, 3, 4, 5, 6, 7, 8]);
                Command::Link {
                    src,
                    dst,
                    kind,
                    aux: u32::try_from(rng.below(5)).unwrap_or(0),
                    guard: (kind == kinds::GUARD).then(|| GuardParams {
                        sigma: key_of(rng.pick(&SIGMAS)),
                        tau: key_of(rng.pick(&TAUS)),
                        lag_ms: rng.chance(40).then(|| rng.below(300)),
                        predicate: rng.chance(40).then(|| key_of(rng.pick(&PREDICATES))),
                    }),
                }
            }
            None => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        35..=39 => match world
            .edges
            .get(rng.below(world.edges.len().max(1) as u64) as usize)
        {
            Some(e) if !world.edges.is_empty() => Command::Unlink { edge: *e },
            _ => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        40..=54 => match world.node(rng) {
            Some(n) => {
                let attr = *rng.pick(&ATTRS);
                let value = match attr {
                    "title" => a_title(rng),
                    "amount" => Value::I64(rng.below(1_000_000) as i64),
                    "owner" => Value::NodeRef(NodeId(rng.below(50) as u32)),
                    _ => Value::Enum(0),
                };
                Command::AttrSet {
                    node: n,
                    attr: key_of(attr),
                    value,
                }
            }
            None => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        55..=64 => match of_type(kernel, "task", rng) {
            Some(n) => Command::RowAppend {
                node: n,
                set: key_of("task_table"),
                rows: (0..1 + rng.below(4))
                    .map(|_| Row {
                        k_skip: u32::try_from(rng.below(2)).unwrap_or(0),
                        cells: vec![
                            (key_of("log"), Value::I64(rng.below(1000) as i64)),
                            (key_of("reading"), Value::F64(rng.below(1000) as f64 / 4.0)),
                        ],
                    })
                    .collect(),
            },
            None => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        65..=69 => match of_type(kernel, "task", rng) {
            Some(n) => Command::CellsAppend {
                node: n,
                attr: key_of("score"),
                cells: (0..1 + rng.below(3))
                    .map(|_| (rng.below(10_000), Value::I64(rng.below(100) as i64)))
                    .collect(),
            },
            None => Command::AdvanceTime {
                to_us: step(world, rng),
            },
        },
        70..=84 => {
            // An action on a node, with a transition its own model declares —
            // so motions really happen and the derived state follows.
            let node = world.node(rng).or_else(|| of_type(kernel, "task", rng));
            match node
                .filter(|n| kernel.state().arrays().is_alive(*n))
                .and_then(|n| {
                    kernel
                        .state()
                        .machine()
                        .node_type_key(kernel.state().arrays().type_of(n))
                        .cloned()
                        .map(|nt| (n, nt))
                }) {
                Some((node, node_type)) => {
                    let transitions: &[&str] = match node_type.as_str() {
                        "project" | "task" => &TASK_TRANSITIONS,
                        "sensor" => &["activate", "deactivate"],
                        _ => &[],
                    };
                    if transitions.is_empty() {
                        Command::AdvanceTime {
                            to_us: step(world, rng),
                        }
                    } else {
                        // A task in `open` is asked to spawn a third of the
                        // time: spawns are rare otherwise.
                        let spawnable = node_type.as_str() == "task"
                            && kernel
                                .state()
                                .machine()
                                .state_key_of(node)
                                .is_ok_and(|s| s == key_of("open"));
                        let transition = if spawnable && rng.chance(34) {
                            "spawn_sub"
                        } else {
                            rng.pick(transitions)
                        };
                        Command::Action {
                            node,
                            transition: key_of(transition),
                            actor: if rng.chance(70) {
                                ActorClass::Human
                            } else {
                                ActorClass::Agent
                            },
                            payload: None,
                        }
                    }
                }
                None => Command::AdvanceTime {
                    to_us: step(world, rng),
                },
            }
        }
        85..=92 => Command::AdvanceTime {
            to_us: step(world, rng),
        },
        93..=95 => Command::SchemaTxn {
            ops: vec![match rng.below(3) {
                0 => SchemaOp::CreateRule(NamedRule {
                    key: key_of(&format!("rule_{}", rng.below(50))),
                    form: PredicateForm::AttrPresent {
                        attr: key_of("title"),
                    },
                }),
                1 => SchemaOp::AlterTransitionTiming {
                    transition_key: key_of(rng.pick(&TIMED)),
                    timing: TransitionTiming {
                        lag_ms: rng.chance(50).then(|| rng.below(200)),
                        deadline_ms: rng.chance(50).then(|| 50 + rng.below(200)),
                        on_deadline: rng.chance(50).then(|| key_of("auto_lapse")),
                    },
                },
                _ => SchemaOp::DeprecateEnumValue {
                    enum_key: key_of("prio"),
                    value: key_of(rng.pick(&["low", "high"])),
                },
            }],
        },
        96..=98 => Command::Grant {
            grant: Grant {
                role: key_of("reader"),
                subject: format!("s{}", rng.below(3)),
                target: GrantTarget::Graph(key_of("pm")),
            },
        },
        _ => Command::Revoke {
            role: key_of("reader"),
            subject: format!("s{}", rng.below(3)),
            target: GrantTarget::Graph(key_of("pm")),
        },
    }
}

fn scratch(name: &str) -> latticedb_tests::scratch::Scratch {
    test_dir(&format!("oracle-{name}"))
}

/// SFT-1.1 across 1000 randomized logs: the same seed, two fresh databases,
/// one reality.
#[test]
fn sft_1_1_across_1000_randomized_logs_the_kernel_is_deterministic() {
    let mut coverage = Coverage::default();
    for seed in 0..logs() {
        let a = scratch(&format!("a-{seed}"));
        let b = scratch(&format!("b-{seed}"));
        let (ta, live_a, after_a, bytes_a) = run_log(&a, seed as u64, COMMANDS);
        let (tb, live_b, after_b, bytes_b) = run_log(&b, seed as u64, COMMANDS);
        assert_eq!(ta, tb, "seed {seed}: the transcripts differ");
        assert_eq!(live_a, live_b, "seed {seed}: the live digests differ");
        assert_eq!(after_a, after_b, "seed {seed}: the reopened digests differ");
        assert_eq!(live_a, after_a, "seed {seed}: replay is not identity (D2)");
        assert_eq!(
            bytes_a, bytes_b,
            "seed {seed}: the databases differ on disk (D4)"
        );
        coverage.note(&ta);
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
    // The oracle checks itself: a generator whose commands only get refused
    // would pass trivially. These floors say the logs really exercise the
    // kernel — a drop below one is a generator regression, not a kernel one.
    coverage.assert_exercised();
}

/// D4 against the clock (CI, 2026-12-01): the files a log leaves must not
/// depend on how long the log took. The reader grace here is zero, so the
/// generation nobody needs goes at once — in a run that took a moment and in
/// one that crossed a second boundary between two checkpoints alike — while
/// the one `MANIFEST.prev` names stays as the fallback (SPEC-03 §8, §9.12c).
#[test]
fn the_files_a_log_leaves_do_not_depend_on_how_long_it_took() {
    fn run(dir: &Path, pause: Option<Duration>) -> Vec<(PathBuf, Vec<u8>)> {
        let mut kernel = Kernel::create(dir, 1, options()).expect("create database");
        kernel
            .execute(
                TXN_SESSION,
                &Subject::trusted("oracle"),
                &Command::SchemaTxn {
                    ops: oracle_schema(),
                },
            )
            .expect("schema");
        kernel
            .execute(
                TXN_SESSION,
                &Subject::trusted("oracle"),
                &Command::CreateNode {
                    graph: key_of("pm"),
                    node_type: key_of("project"),
                    parent: None,
                    attrs: Vec::new(),
                },
            )
            .expect("create");
        kernel.checkpoint().expect("checkpoint");
        // The first snapshot was written at creation; a slow runner gets a
        // second boundary in before the checkpoint that retires it.
        if let Some(pause) = pause {
            std::thread::sleep(pause);
        }
        kernel.checkpoint().expect("checkpoint");
        kernel.close().expect("close");
        tree_bytes(dir)
    }
    let quick = scratch("clock-quick");
    let slow = scratch("clock-slow");
    let files_quick = run(&quick, None);
    let files_slow = run(&slow, Some(Duration::from_millis(1_200)));
    assert_eq!(files_quick, files_slow, "one reality, whatever the clock");
    let names = |files: &[(PathBuf, Vec<u8>)]| -> Vec<String> {
        files
            .iter()
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .collect()
    };
    assert!(
        !names(&files_quick).iter().any(|n| n == "snapshot.v1"),
        "the oldest generation is gone in both: {:?}",
        names(&files_quick)
    );
    assert!(
        names(&files_quick).iter().any(|n| n == "snapshot.v2"),
        "the previous generation stays, whole, as the fallback: {:?}",
        names(&files_quick)
    );
    let _ = std::fs::remove_dir_all(&quick);
    let _ = std::fs::remove_dir_all(&slow);
}

/// The one log a failure names, rerun alone — the oracle's own tool.
#[test]
fn one_log_reruns_alone() {
    let a = scratch("one-a");
    let b = scratch("one-b");
    let ra = run_log(&a, 0x5EED_0001, COMMANDS);
    let rb = run_log(&b, 0x5EED_0001, COMMANDS);
    assert_eq!(ra, rb);
    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

/// What the logs put the kernel through.
#[derive(Debug, Default)]
struct Coverage {
    created: usize,
    actions: usize,
    /// Deadline units that fired at least one `on_deadline`.
    deadline_firings: usize,
    /// Actions whose spawn landed.
    spawns: usize,
    txn_commits: usize,
    /// Commits refused `ORDER_CONFLICT` — the racer got there first.
    order_conflicts: usize,
    /// An ADVANCE_TIME asked inside the client's own txn, on purpose: the
    /// refusal ends the txn, which then stays ended until the rollback
    /// (DEC-53).
    ended_by_advance: usize,
    /// Refused reads and commands from the grant-less second subject (DEC-55).
    stranger_denied_reads: usize,
    stranger_denied_commands: usize,
    refusals: std::collections::BTreeSet<u16>,
    logs: usize,
}

impl Coverage {
    fn note(&mut self, transcript: &[String]) {
        self.logs += 1;
        for line in transcript {
            if line.contains("=> ok Created") {
                self.created += 1;
            }
            if line.contains("=> ok Action {") {
                self.actions += 1;
                if line.contains("spawned: [NodeId(") {
                    self.spawns += 1;
                }
            }
            if line.contains("=> ok Advanced {") && line.contains("fired: [(NodeId(") {
                self.deadline_firings += 1;
            }
            if line.starts_with("TXN_COMMIT => ok") {
                self.txn_commits += 1;
            }
            // ORDER_CONFLICT is 0x0312.
            if line.starts_with("TXN_COMMIT => err 786") {
                self.order_conflicts += 1;
            }
            if line.starts_with("ADVANCE_TIME inside the txn, on purpose") {
                self.ended_by_advance += 1;
            }
            if line.starts_with("STRANGER read => err ") {
                self.stranger_denied_reads += 1;
            }
            if line.starts_with("STRANGER cmd => err ") {
                self.stranger_denied_commands += 1;
            }
            if let Some(code) = line
                .split("=> err ")
                .nth(1)
                .and_then(|t| t.split(' ').next())
                && let Ok(code) = code.parse::<u16>()
            {
                self.refusals.insert(code);
            }
        }
    }

    fn assert_exercised(&self) {
        // The floors are per 1000 logs, set with margin under what the
        // generator measures today (created ≈ 4 850, actions ≈ 820, deadline
        // firings ≈ 1 240, spawns ≈ 36, commits ≈ 550, conflicts ≈ 880); a
        // shorter run (the env override) scales them down, never below one.
        let scale = |floor: usize| (floor / (LOGS / self.logs.max(1)).max(1)).max(1);
        assert!(
            self.created >= scale(4000),
            "nodes created: {}",
            self.created
        );
        assert!(
            self.actions >= scale(600),
            "actions landed: {}",
            self.actions
        );
        assert!(
            self.deadline_firings >= scale(800),
            "deadline firings: {}",
            self.deadline_firings
        );
        assert!(self.spawns >= scale(20), "spawns: {}", self.spawns);
        assert!(
            self.txn_commits >= scale(400),
            "txn commits: {}",
            self.txn_commits
        );
        assert!(
            self.order_conflicts >= scale(500),
            "ORDER_CONFLICT commits: {}",
            self.order_conflicts
        );
        assert!(
            self.ended_by_advance >= scale(5),
            "ADVANCE_TIME inside the client's own txn, ended and rolled back: {}",
            self.ended_by_advance
        );
        assert!(
            self.stranger_denied_reads >= scale(500),
            "stranger denied reads: {}",
            self.stranger_denied_reads
        );
        assert!(
            self.stranger_denied_commands >= scale(500),
            "stranger denied commands: {}",
            self.stranger_denied_commands
        );
        assert!(
            self.refusals.contains(&codes::FORBIDDEN),
            "FORBIDDEN refusal exercised: {:?}",
            self.refusals
        );
        assert!(
            self.refusals.len() >= 8,
            "distinct refusal codes: {} ({:?})",
            self.refusals.len(),
            self.refusals
        );
    }
}
