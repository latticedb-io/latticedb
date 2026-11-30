//! T-316 acceptance, config half — the kernel limits ARE host configuration
//! (SPEC-03 §9.13; BACKLOG SQ-26, ED-36). Before T-316 no code read a
//! `HostConfig` value: the kernel took literals. Now one function derives
//! `KernelOptions` from the config, and the WPT-10.3 law holds through the
//! kernel — every kernel tunable at either legal extreme changes COST
//! (segments, retained events, preview length), never RESULTS (LSNs, cells).

use lattice_core::value::Value;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Clock, Command, Kernel, Read, ReadReply, Reply, Subject};
use latticedb::config::{HostConfig, parse_config, profiles::DEV_TOML};
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "latticedb-kernel-options-{name}-{}-{}",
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

/// A clock that never moves — no cursor expires, nothing is time-dependent.
fn fixed_clock() -> Clock {
    Arc::new(|| 1_000)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extreme {
    Min,
    Max,
}

/// The `dev` profile with its five kernel limits at one clamp extreme —
/// every one a legal configuration (validated).
fn config(at: Extreme) -> HostConfig {
    let mut cfg = parse_config(DEV_TOML).expect("dev profile");
    let (segment, record, grace, watch, preview) = match at {
        Extreme::Min => (1_048_576, 65_536, 0, 16, 1),
        Extreme::Max => (
            64 * 1024 * 1024 * 1024,
            67_108_864,
            86_400,
            16_777_216,
            1024,
        ),
    };
    cfg.storage.journal_max_segment_bytes = segment;
    cfg.storage.journal_max_record_bytes = record;
    cfg.storage.reader_grace_s = grace;
    cfg.engine.watch_buffer_events = watch;
    cfg.engine.node_read_preview_cells = preview;
    cfg.validate().expect("a legal extreme");
    cfg
}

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
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("name"),
            attr_type: AttrType::Scalar(ScalarType::String),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("log"),
            attr_type: AttrType::Vector {
                elem: ElemType::Scalar(ScalarType::I64),
            },
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("note"),
            attr_type: AttrType::Vector {
                elem: ElemType::Scalar(ScalarType::String),
            },
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("m"),
                ModelClass::Endless,
                vec![State {
                    key: key("live"),
                    name: "Live".into(),
                    success_terminal: false,
                    failure_terminal: false,
                }],
                key("live"),
            )
            .expect("model"),
        ),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("name")],
            write_scope: None,
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("tbl"),
            kind: SetKind::TableSet,
            members: vec![key("log"), key("note")],
            write_scope: None,
        }),
        SchemaOp::CreateNodeType(NodeType {
            key: key("thing"),
            display_name: "Thing".into(),
            parent_type: None,
            state_model: key("m"),
            attribute_sets: vec![key("meta"), key("tbl")],
            key_type: key("ordinal"),
            state_locks: Vec::new(),
        }),
    ]
}

/// What the workload produced, as comparable facts: the last LSN and every
/// cell of every live node with the LSN that wrote it.
struct Outcome {
    last_lsn: u64,
    segments: usize,
    events_dropped: u64,
    preview_head_len: usize,
    cells: Vec<String>,
}

/// 40 nodes; each gets a 4-row append of 8 KiB notes (≈ 33 KiB per command —
/// under the 64 KiB record minimum, over the 1 MiB segment minimum after
/// 40 commands).
fn workload(dir: &PathBuf, at: Extreme) -> Outcome {
    let mut kernel =
        Kernel::create(dir, 1, kernel_options(&config(at), fixed_clock())).expect("create");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema() })
        .expect("schema");
    let note = "n".repeat(8192);
    let first = match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("g"),
                node_type: key("thing"),
                parent: None,
                attrs: vec![(
                    key("name"),
                    Value::str("node 0".repeat(10)).expect("name"),
                )],
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    for i in 0..40u64 {
        kernel
            .execute(
                0,
                &subject(),
                &Command::RowAppend {
                    node: first,
                    set: key("tbl"),
                    rows: (0..4)
                        .map(|r| lattice_tx::Row {
                            k_skip: 0,
                            cells: vec![
                                (key("log"), Value::I64((i * 4 + r) as i64)),
                                (
                                    key("note"),
                                    Value::str(note.clone()).expect("note"),
                                ),
                            ],
                        })
                        .collect(),
                },
            )
            .unwrap_or_else(|e| panic!("row append {i}: {e}"));
    }
    // 40 more units: enough events to overflow the smallest watch buffer.
    for i in 1..40u64 {
        kernel
            .execute(
                0,
                &subject(),
                &Command::CreateNode {
                    graph: key("g"),
                    node_type: key("thing"),
                    parent: None,
                    attrs: vec![(key("name"), Value::str(format!("node {i}")).expect("name"))],
                },
            )
            .expect("create node");
    }

    let state = kernel.state();
    let lineage = state.schema.attr_id_lineage();
    let mut cells: Vec<String> = state
        .machine()
        .cells()
        .map(|((node, attr, k), cell)| {
            format!(
                "{}:{}:{}={:?}@{}",
                node.0,
                lineage
                    .get(&attr_key_of(&lineage, attr.0))
                    .map_or("?", Key::as_str),
                k.0,
                cell.value,
                cell.lsn.0
            )
        })
        .collect();
    cells.sort();
    let last_lsn = kernel.last_lsn();
    let events_dropped = kernel.watch_events_dropped();
    let preview_head_len = match kernel
        .read(0, &Read::NodeRead { node: first })
        .expect("node read")
    {
        ReadReply::Node(view) => view
            .vectors
            .iter()
            .find(|v| v.attr == key("log"))
            .expect("log preview")
            .head
            .len(),
        other => panic!("expected a node view, got {other:?}"),
    };
    kernel.close().expect("close");
    Outcome {
        last_lsn,
        segments: segment_count(dir),
        events_dropped,
        preview_head_len,
        cells,
    }
}

fn attr_key_of(lineage: &std::collections::BTreeMap<Key, lattice_core::ids::AttrId>, id: u16) -> Key {
    lineage
        .iter()
        .find(|(_, attr)| attr.0 == id)
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| panic!("attribute id {id} is in the lineage"))
}

fn segment_count(dir: &PathBuf) -> usize {
    std::fs::read_dir(dir.join("journal"))
        .expect("journal dir")
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "log"))
        })
        .count()
}

/// WPT-10.3 (kernel form): the same workload under the smallest and the
/// largest legal kernel limits — identical results, different cost.
#[test]
fn wpt_10_3_kernel_limits_change_cost_not_results() {
    let min = workload(&test_dir("min"), Extreme::Min);
    let max = workload(&test_dir("max"), Extreme::Max);

    assert_eq!(min.last_lsn, max.last_lsn, "one LSN sequence whatever the limits");
    assert_eq!(min.cells.len(), 40 * 4 * 2 + 40 + 160 * 0 + 1, "every written cell is there");
    assert_eq!(min.cells, max.cells, "identical cells, values and LSNs");

    assert!(
        min.segments >= 2,
        "a 1 MiB segment rotates under ≈ 1.3 MiB of journal (got {} segments)",
        min.segments
    );
    assert_eq!(max.segments, 1, "a 64 GiB segment never rotates here");
    assert!(
        min.events_dropped > 0,
        "the 16-event watch buffer drops the oldest"
    );
    assert_eq!(max.events_dropped, 0, "the largest buffer keeps everything");
    assert_eq!(min.preview_head_len, 1, "NODE_READ preview = 1 cell");
    assert_eq!(max.preview_head_len, 4, "NODE_READ preview holds the whole vector (4)");
}

/// The derivation itself: every limit lands on its kernel field, the idle ttl
/// becomes microseconds, and the caller's clock is the kernel's clock.
#[test]
fn every_kernel_limit_comes_from_the_config() {
    let cfg = config(Extreme::Max);
    let options = kernel_options(&cfg, fixed_clock());
    assert_eq!(
        options.limits.journal_max_segment_bytes,
        cfg.storage.journal_max_segment_bytes
    );
    assert_eq!(
        options.limits.journal_max_record_bytes,
        cfg.storage.journal_max_record_bytes
    );
    assert_eq!(options.limits.reader_grace_secs, cfg.storage.reader_grace_s);
    assert_eq!(
        options.limits.watch_buffer_events,
        cfg.engine.watch_buffer_events as usize
    );
    assert_eq!(
        options.limits.node_read_preview_cells,
        cfg.engine.node_read_preview_cells as usize
    );
    assert_eq!(
        options.cursor_idle_ttl_us,
        cfg.network.cursor_idle_ttl_s * 1_000_000,
        "seconds in the config, microseconds in the kernel"
    );
    assert_eq((options.clock)(), 1_000, "the caller's clock is used as given");

    let mut tiny = parse_config(DEV_TOML).expect("dev profile");
    tiny.network.cursor_idle_ttl_s = 1;
    assert_eq!(kernel_options(&tiny, fixed_clock()).cursor_idle_ttl_us, 1_000_000);
}

/// The Host's own clock is monotonic and reads in microseconds.
#[test]
fn the_host_clock_is_monotonic_microseconds() {
    let clock = monotonic_clock();
    let a = clock();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let b = clock();
    assert!(a <= b, "never backwards");
    assert!(
        b - a >= 1_000,
        "microseconds: 2 ms of sleep reads as ≥ 1000 (got {})",
        b - a
    );
}
