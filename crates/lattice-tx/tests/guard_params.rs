//! T-325 — a GUARD edge's params (SPEC-01 §10 as read by §19 DEC-13): the
//! predicate is evaluated on the SOURCE; the edge's lag counts from arming,
//! disarms when the condition stops holding, and its elapsing is an
//! evaluation point; every edge on a pair is evaluated (ED-40); τ's own lag
//! gates too (DEC-12). The two worked examples of BACKLOG SQ-61 are the first
//! tests: an invoice over the limit is not auto-paid, and a project starts
//! three days after the signing whichever of the two existed first.

mod common;

use common::*;
use lattice_core::ids::NodeId;
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::*;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Kernel, Read, ReadReply, Reply, codes};
use std::path::PathBuf;

/// One day, in µs — the unit of `ADVANCE_TIME`.
const DAY: u64 = 86_400_000_000;
/// One day, in ms — the unit of a lag.
const DAY_MS: u64 = 86_400_000;

fn st(k: &str, name: &str, success: bool, failure: bool) -> State {
    State {
        key: key(k),
        name: name.into(),
        success_terminal: success,
        failure_terminal: failure,
    }
}

fn no_timing() -> TransitionTiming {
    TransitionTiming::default()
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

fn ntype(k: &str, model: &str, sets: &[&str]) -> SchemaOp {
    SchemaOp::CreateNodeType(NodeType {
        key: key(k),
        display_name: k.into(),
        parent_type: None,
        state_model: key(model),
        attribute_sets: sets.iter().map(|s| key(s)).collect(),
        key_type: key("ordinal"),
        state_locks: Vec::new(),
    })
}

fn scalar(k: &str, monotonicity: Monotonicity) -> SchemaOp {
    SchemaOp::CreateAttribute(AttributeDef {
        key: key(k),
        attr_type: AttrType::Scalar(ScalarType::I64),
        required: false,
        default: None,
        codec_override: None,
        monotonicity,
        write_scope: None,
    })
}

/// Expense reports and payments; contracts and projects; a sensor that can
/// go active and back (an endless model — the only kind that may move back).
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
        scalar("amount", Monotonicity::Increasing),
        scalar("budget", Monotonicity::Decreasing),
        SchemaOp::CreateAttribute(AttributeDef {
            key: key("owner"),
            attr_type: AttrType::Scalar(ScalarType::NodeRef),
            required: false,
            default: None,
            codec_override: None,
            monotonicity: Monotonicity::None,
            write_scope: None,
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("amount_lte_1000"),
            form: PredicateForm::AttrCmp {
                attr: key("amount"),
                op: CmpOp::Lte,
                value: Value::I64(1000),
            },
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("budget_gte_1000"),
            form: PredicateForm::AttrCmp {
                attr: key("budget"),
                op: CmpOp::Gte,
                value: Value::I64(1000),
            },
        }),
        SchemaOp::CreateRule(NamedRule {
            key: key("has_owner"),
            form: PredicateForm::AttrPresent { attr: key("owner") },
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("report_meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("amount")],
            write_scope: None,
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("contract_meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("budget")],
            write_scope: None,
        }),
        SchemaOp::CreateAttributeSet(AttributeSet {
            key: key("sensor_meta"),
            kind: SetKind::ScalarSet,
            members: vec![key("owner")],
            write_scope: None,
        }),
        // Example 1: the report and its payment.
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("report_flow"),
                ModelClass::Finalizing,
                vec![
                    st("submitted", "Submitted", false, false),
                    st("approved", "Approved", true, false),
                    st("rejected", "Rejected", false, true),
                ],
                key("submitted"),
            )
            .unwrap(),
        ),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("payment_flow"),
                ModelClass::Finalizing,
                vec![
                    st("waiting", "Waiting", false, false),
                    st("paid", "Paid", true, false),
                    st("cancelled", "Cancelled", false, true),
                ],
                key("waiting"),
            )
            .unwrap(),
        ),
        tr(
            "approve",
            "report_flow",
            "submitted",
            "approved",
            human(),
            no_timing(),
        ),
        tr(
            "reject",
            "report_flow",
            "submitted",
            "rejected",
            human(),
            no_timing(),
        ),
        tr(
            "auto_pay",
            "payment_flow",
            "waiting",
            "paid",
            Vec::new(),
            no_timing(),
        ),
        tr(
            "pay",
            "payment_flow",
            "waiting",
            "paid",
            human(),
            no_timing(),
        ),
        tr(
            "cancel",
            "payment_flow",
            "waiting",
            "cancelled",
            human(),
            no_timing(),
        ),
        // Example 2: the contract and the project.
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("contract_flow"),
                ModelClass::Finalizing,
                vec![
                    st("draft", "Draft", false, false),
                    st("signed", "Signed", true, false),
                    st("void", "Void", false, true),
                ],
                key("draft"),
            )
            .unwrap(),
        ),
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("project_flow"),
                ModelClass::Finalizing,
                vec![
                    st("planned", "Planned", false, false),
                    st("running", "Running", true, false),
                    st("dropped", "Dropped", false, true),
                ],
                key("planned"),
            )
            .unwrap(),
        ),
        // Its own model line for the catch-then-wait route (SGT-8.4).
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("project_cool_flow"),
                ModelClass::Finalizing,
                vec![
                    st("planned", "Planned", false, false),
                    st("cooling", "Cooling", false, false),
                    st("running", "Running", true, false),
                    st("dropped", "Dropped", false, true),
                ],
                key("planned"),
            )
            .unwrap(),
        ),
        tr(
            "sign",
            "contract_flow",
            "draft",
            "signed",
            human(),
            no_timing(),
        ),
        tr(
            "void_contract",
            "contract_flow",
            "draft",
            "void",
            human(),
            no_timing(),
        ),
        tr(
            "kickoff",
            "project_flow",
            "planned",
            "running",
            Vec::new(),
            no_timing(),
        ),
        tr(
            "drop_project",
            "project_flow",
            "planned",
            "dropped",
            human(),
            no_timing(),
        ),
        tr(
            "enter_cooling",
            "project_cool_flow",
            "planned",
            "cooling",
            Vec::new(),
            no_timing(),
        ),
        tr(
            "kickoff_after_cooling",
            "project_cool_flow",
            "cooling",
            "running",
            Vec::new(),
            no_timing(),
        ),
        tr(
            "drop_cooling",
            "project_cool_flow",
            "cooling",
            "dropped",
            human(),
            no_timing(),
        ),
        // A source that can leave σ and come back.
        SchemaOp::CreateStateModel(
            StateModel::new(
                key("sensor_flow"),
                ModelClass::Endless,
                vec![
                    st("idle", "Idle", false, false),
                    st("active", "Active", false, false),
                ],
                key("idle"),
            )
            .unwrap(),
        ),
        tr(
            "activate",
            "sensor_flow",
            "idle",
            "active",
            human(),
            no_timing(),
        ),
        tr(
            "deactivate",
            "sensor_flow",
            "active",
            "idle",
            human(),
            no_timing(),
        ),
        ntype("report", "report_flow", &["report_meta"]),
        ntype("payment", "payment_flow", &[]),
        ntype("contract", "contract_flow", &["contract_meta"]),
        ntype("project", "project_flow", &[]),
        ntype("project_cool", "project_cool_flow", &[]),
        ntype("sensor", "sensor_flow", &["sensor_meta"]),
    ]
}

fn open(name: &str) -> (Kernel, PathBuf) {
    let dir = test_dir(name);
    let mut kernel = Kernel::create(&dir, 1, options()).expect("create database");
    kernel
        .execute(0, &subject(), &Command::SchemaTxn { ops: schema() })
        .expect("schema");
    (kernel, dir)
}

fn node(kernel: &mut Kernel, node_type: &str, attrs: Vec<(&str, Value)>) -> NodeId {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::CreateNode {
                graph: key("g"),
                node_type: key(node_type),
                parent: None,
                attrs: attrs.into_iter().map(|(k, v)| (key(k), v)).collect(),
            },
        )
        .expect("create node")
    {
        Reply::Created(id) => id,
        other => panic!("{other:?}"),
    }
}

fn act(kernel: &mut Kernel, node: NodeId, transition: &str) -> Reply {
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
        .unwrap_or_else(|e| panic!("`{transition}` on {}: {e}", node.0))
}

fn guard(kernel: &mut Kernel, src: NodeId, dst: NodeId, params: GuardParams) -> u64 {
    match kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src,
                dst,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(params),
            },
        )
        .expect("link the guard")
    {
        Reply::Edge(edge) => edge,
        other => panic!("{other:?}"),
    }
}

fn guard_of(sigma: &str, tau: &str) -> GuardParams {
    GuardParams::new(key(sigma), key(tau))
}

fn with_lag(mut g: GuardParams, ms: u64) -> GuardParams {
    g.lag_ms = Some(ms);
    g
}

fn with_rule(mut g: GuardParams, rule: &str) -> GuardParams {
    g.predicate = Some(key(rule));
    g
}

fn advance(kernel: &mut Kernel, to_us: u64) {
    kernel
        .execute(0, &subject(), &Command::AdvanceTime { to_us })
        .unwrap_or_else(|e| panic!("advance to {to_us}: {e}"));
}

fn days(d: u64) -> u64 {
    d * DAY
}

fn state_of(kernel: &Kernel, node: NodeId) -> String {
    kernel
        .state()
        .machine()
        .state_key_of(node)
        .expect("state")
        .to_string()
}

/// The blockers of a node by kind: `(kind, detail)`.
fn blockers(kernel: &mut Kernel, node: NodeId) -> Vec<(String, String)> {
    match kernel.read(0, &Read::Blockers { node }).expect("blockers") {
        ReadReply::Blockers(list) => list
            .into_iter()
            .map(|b| (b.kind.to_string(), b.detail))
            .collect(),
        other => panic!("{other:?}"),
    }
}

// -- Example 1: auto-pay the small reports ------------------------------------

/// SQ-61's first example, with the NATURAL model (one `approved` state): the
/// predicate keeps the €12,000 report's payment waiting for a human.
#[test]
fn dec_13_the_predicate_is_evaluated_on_the_source() {
    let (mut kernel, dir) = open("guard-predicate");
    let small = node(&mut kernel, "report", vec![("amount", Value::I64(500))]);
    let large = node(&mut kernel, "report", vec![("amount", Value::I64(12_000))]);
    let pay_small = node(&mut kernel, "payment", vec![]);
    let pay_large = node(&mut kernel, "payment", vec![]);
    let rule = with_rule(guard_of("approved", "auto_pay"), "amount_lte_1000");
    guard(&mut kernel, small, pay_small, rule.clone());
    guard(&mut kernel, large, pay_large, rule);

    act(&mut kernel, small, "approve");
    act(&mut kernel, large, "approve");
    assert_eq!(state_of(&kernel, pay_small), "paid", "500 ≤ 1000");
    assert_eq!(state_of(&kernel, pay_large), "waiting", "12 000 > 1000");
    // BLOCKERS says why it waits.
    let waiting = blockers(&mut kernel, pay_large);
    assert_eq!(
        waiting,
        vec![(
            String::from("pending_guard"),
            format!(
                "guard pending for `auto_pay`: rule `amount_lte_1000` does not hold on source {large}"
            )
        )],
        "{waiting:?}"
    );
    // The human pays it; nothing the guard could do about that.
    act(&mut kernel, pay_large, "pay");
    assert_eq!(state_of(&kernel, pay_large), "paid");

    // Replay agrees — the predicate is part of the edge.
    kernel.close().expect("close");
    let reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(state_of(&reopened, pay_small), "paid");
    assert_eq!(state_of(&reopened, pay_large), "paid");
    reopened.close().expect("close");
}

/// The predicate is re-read when a cell it reads is written on the source:
/// false → true arms the guard (and it fires, with no lag); true → false
/// disarms it.
#[test]
fn dec_13_a_predicate_is_re_read_when_its_cell_is_written() {
    let (mut kernel, _dir) = open("guard-predicate-flip");
    let sensor = node(&mut kernel, "sensor", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    // `activate` is how σ is reached; `owner` is what the predicate reads.
    let g = with_rule(guard_of("active", "kickoff"), "has_owner");
    guard(&mut kernel, sensor, project, g);
    act(&mut kernel, sensor, "activate");
    assert_eq!(state_of(&kernel, project), "planned", "no owner: not armed");
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: sensor,
                attr: key("owner"),
                value: Value::NodeRef(project),
            },
        )
        .expect("set owner");
    assert_eq!(
        state_of(&kernel, project),
        "running",
        "the predicate turned true"
    );
}

/// A directional predicate on a DECREASING attribute can turn false: the
/// guard disarms and forgets its arming; when σ is reached again the lag
/// starts over.
#[test]
fn dec_13_leaving_sigma_inside_the_lag_disarms_and_forgets() {
    let (mut kernel, _dir) = open("guard-disarm");
    let sensor = node(&mut kernel, "sensor", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    guard(
        &mut kernel,
        sensor,
        project,
        with_lag(guard_of("active", "kickoff"), 3 * DAY_MS),
    );
    advance(&mut kernel, days(1));
    act(&mut kernel, sensor, "activate"); // armed at day 1; fires at day 4
    advance(&mut kernel, days(2));
    act(&mut kernel, sensor, "deactivate"); // day 2: disarmed
    assert!(
        blockers(&mut kernel, project)
            .iter()
            .any(|(kind, detail)| kind == "pending_guard" && detail.contains("must reach `active`")),
        "BLOCKERS: back to waiting for σ"
    );
    advance(&mut kernel, days(3));
    act(&mut kernel, sensor, "activate"); // armed afresh at day 3; fires at day 6
    assert_eq!(
        blockers(&mut kernel, project),
        vec![(
            String::from("lag_pending"),
            format!(
                "guard lag for `kickoff`: source {sensor} is in `active`, {}ms remaining",
                3 * DAY_MS
            )
        )],
        "a fresh lag from the new arming"
    );
    advance(&mut kernel, days(6) - 1);
    assert_eq!(state_of(&kernel, project), "planned", "not before day 6");
    advance(&mut kernel, days(6));
    assert_eq!(state_of(&kernel, project), "running", "day 6, not day 4");

    // A predicate that turns false inside the lag disarms too.
    let (mut kernel, _dir) = open("guard-disarm-rule");
    let contract = node(&mut kernel, "contract", vec![("budget", Value::I64(5_000))]);
    let project = node(&mut kernel, "project", vec![]);
    let g = with_rule(
        with_lag(guard_of("signed", "kickoff"), 3 * DAY_MS),
        "budget_gte_1000",
    );
    guard(&mut kernel, contract, project, g);
    advance(&mut kernel, days(1));
    act(&mut kernel, contract, "sign"); // armed at day 1
    advance(&mut kernel, days(2));
    kernel
        .execute(
            0,
            &subject(),
            &Command::AttrSet {
                node: contract,
                attr: key("budget"),
                value: Value::I64(100),
            },
        )
        .expect("lower the budget (decreasing)");
    advance(&mut kernel, days(10));
    assert_eq!(
        state_of(&kernel, project),
        "planned",
        "the predicate turned false on day 2: the guard is not armed"
    );
    assert!(
        blockers(&mut kernel, project)
            .iter()
            .any(|(kind, detail)| kind == "pending_guard" && detail.contains("budget_gte_1000"))
    );
}

// -- Example 2: three days after the signing ----------------------------------

/// SQ-61's second example, in BOTH orders: the project that waited first
/// (order A — the order that skipped the cooling-off before DEC-13) and the
/// project created after the signing (order C). One guard, the lag on the
/// edge; τ carries no timing at all.
#[test]
fn dec_13_the_edge_lag_counts_from_arming_in_both_orders() {
    const LAG: u64 = 3 * DAY_MS;
    // Order A.
    let (mut kernel, _dir) = open("guard-lag-a");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project", vec![]); // `planned` from day 0
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff"), LAG),
    );
    advance(&mut kernel, days(10));
    assert!(
        blockers(&mut kernel, project)
            .iter()
            .any(|(kind, _)| kind == "pending_guard")
    );
    act(&mut kernel, contract, "sign"); // armed at day 10
    assert_eq!(state_of(&kernel, project), "planned", "not at the signing");
    assert_eq!(
        blockers(&mut kernel, project),
        vec![(
            String::from("lag_pending"),
            format!("guard lag for `kickoff`: source {contract} is in `signed`, {LAG}ms remaining")
        )],
        "BLOCKERS names the edge's lag and what remains"
    );
    advance(&mut kernel, days(13) - 1);
    assert_eq!(state_of(&kernel, project), "planned");
    advance(&mut kernel, days(13));
    assert_eq!(
        state_of(&kernel, project),
        "running",
        "three days after the signing"
    );
    assert!(
        blockers(&mut kernel, project).is_empty(),
        "nothing is pending once fired"
    );

    // Order C.
    let (mut kernel, _dir) = open("guard-lag-c");
    let contract = node(&mut kernel, "contract", vec![]);
    advance(&mut kernel, days(10));
    act(&mut kernel, contract, "sign");
    let project = node(&mut kernel, "project", vec![]); // `planned` from day 10
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff"), LAG),
    );
    assert_eq!(
        state_of(&kernel, project),
        "planned",
        "armed at the link, not fired"
    );
    advance(&mut kernel, days(13) - 1);
    assert_eq!(state_of(&kernel, project), "planned");
    advance(&mut kernel, days(13));
    assert_eq!(
        state_of(&kernel, project),
        "running",
        "day 13 in this order too"
    );
}

/// Replay reproduces the arming moment: a restart WITHOUT a checkpoint
/// (the whole journal replays) fires at the same time. After a checkpoint the
/// moment is machine-local state the snapshot does not carry (ED-15): the lag
/// then counts from the open — the side that never fires early.
#[test]
fn dec_13_the_arming_moment_is_replayed_and_after_a_checkpoint_counts_from_the_open() {
    const LAG: u64 = 3 * DAY_MS;
    // Plain replay.
    let (mut kernel, dir) = open("guard-lag-replay");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff"), LAG),
    );
    advance(&mut kernel, days(10));
    act(&mut kernel, contract, "sign");
    kernel.close().expect("close");
    let mut reopened = Kernel::open(&dir, options()).expect("reopen").0;
    assert_eq!(reopened.logical_us(), days(10));
    assert_eq!(state_of(&reopened, project), "planned");
    advance(&mut reopened, days(13) - 1);
    assert_eq!(
        state_of(&reopened, project),
        "planned",
        "still inside the lag"
    );
    advance(&mut reopened, days(13));
    assert_eq!(
        state_of(&reopened, project),
        "running",
        "the same day as live"
    );

    // After a checkpoint, reopened while the lag runs.
    let (mut kernel, dir) = open("guard-lag-checkpoint");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff"), LAG),
    );
    advance(&mut kernel, days(10));
    act(&mut kernel, contract, "sign"); // armed at day 10
    advance(&mut kernel, days(12));
    kernel.checkpoint().expect("checkpoint");
    kernel.close().expect("close");
    let mut reopened = Kernel::open(&dir, options()).expect("reopen").0;
    // Live it would fire at day 13; the restored edge counts from the open
    // (day 12) — day 15. Never earlier than the truth.
    advance(&mut reopened, days(13));
    assert_eq!(state_of(&reopened, project), "planned", "not early");
    advance(&mut reopened, days(15));
    assert_eq!(
        state_of(&reopened, project),
        "running",
        "three days after the open"
    );
    reopened.close().expect("close");
}

/// Both gates hold (DEC-12 and DEC-13): τ's own lag from the target's state
/// entry, and the edge's from arming — the later one decides.
#[test]
fn dec_13_the_edge_lag_and_the_transition_s_own_lag_both_hold() {
    let (mut kernel, _dir) = open("guard-both-lags");
    kernel
        .execute(
            0,
            &subject(),
            &Command::SchemaTxn {
                ops: vec![tr(
                    "kickoff_slow",
                    "project_flow",
                    "planned",
                    "running",
                    Vec::new(),
                    TransitionTiming {
                        lag_ms: Some(4 * DAY_MS),
                        deadline_ms: None,
                        on_deadline: None,
                    },
                )],
            },
        )
        .expect("a second engine-armed kickoff with its own lag");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project", vec![]); // `planned` from day 0
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff_slow"), DAY_MS),
    );
    advance(&mut kernel, days(1));
    act(&mut kernel, contract, "sign"); // edge lag: day 1 → day 2; τ's lag: day 0 → day 4
    advance(&mut kernel, days(3));
    assert_eq!(
        state_of(&kernel, project),
        "planned",
        "τ's own lag still holds it"
    );
    advance(&mut kernel, days(4));
    assert_eq!(
        state_of(&kernel, project),
        "running",
        "the later of the two"
    );
}

// -- ED-40: every edge on a pair ----------------------------------------------

/// Two guards with one σ on a pair are two guards: the first catches (no
/// lag), the second waits three days. Before ED-40's fix the second was never
/// looked at and the project stayed in `cooling` forever.
#[test]
fn ed_40_two_guards_on_one_pair_are_both_evaluated() {
    let (mut kernel, _dir) = open("guard-parallel");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project_cool", vec![]);
    guard(
        &mut kernel,
        contract,
        project,
        guard_of("signed", "enter_cooling"),
    );
    guard(
        &mut kernel,
        contract,
        project,
        with_lag(guard_of("signed", "kickoff_after_cooling"), 3 * DAY_MS),
    );
    advance(&mut kernel, days(10));
    act(&mut kernel, contract, "sign");
    assert_eq!(state_of(&kernel, project), "cooling", "caught by the first");
    advance(&mut kernel, days(13) - 1);
    assert_eq!(state_of(&kernel, project), "cooling", "the second waits");
    advance(&mut kernel, days(13));
    assert_eq!(state_of(&kernel, project), "running", "and fires on time");
}

/// The marker dies with its edge and with its source: an unlinked guard and
/// a deleted source (in no state, ED-38) leave nothing on the wheel, and
/// nothing fires later — nor fails.
#[test]
fn the_lag_marker_dies_with_its_edge_and_with_its_source() {
    // Unlinked while the lag runs.
    let (mut kernel, _dir) = open("guard-unlinked");
    let sensor = node(&mut kernel, "sensor", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    let edge = guard(
        &mut kernel,
        sensor,
        project,
        with_lag(guard_of("active", "kickoff"), DAY_MS),
    );
    act(&mut kernel, sensor, "activate");
    assert_eq!(kernel.state().machine().wheel.len(), 1, "one lag marker");
    kernel
        .execute(0, &subject(), &Command::Unlink { edge })
        .expect("unlink");
    assert!(
        kernel.state().machine().wheel.is_empty(),
        "the unlinked edge's marker is gone"
    );
    advance(&mut kernel, days(5));
    assert_eq!(
        state_of(&kernel, project),
        "planned",
        "nothing fires without the edge"
    );

    // Deleted while the lag runs.
    let (mut kernel, _dir) = open("guard-dead-source");
    let sensor = node(&mut kernel, "sensor", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    guard(
        &mut kernel,
        sensor,
        project,
        with_lag(guard_of("active", "kickoff"), DAY_MS),
    );
    act(&mut kernel, sensor, "activate");
    kernel
        .execute(
            0,
            &subject(),
            &Command::DeleteNode {
                node: sensor,
                cascade: true,
            },
        )
        .expect("delete the source");
    assert!(
        kernel.state().machine().wheel.is_empty(),
        "no timer of the deleted source is left"
    );
    advance(&mut kernel, days(5));
    assert_eq!(
        state_of(&kernel, project),
        "planned",
        "nothing fires for a dead source"
    );
}

// -- validation ---------------------------------------------------------------

#[test]
fn an_unresolved_predicate_is_refused_at_the_link() {
    let (mut kernel, _dir) = open("guard-validation");
    let contract = node(&mut kernel, "contract", vec![]);
    let project = node(&mut kernel, "project", vec![]);
    let err = kernel
        .execute(
            0,
            &subject(),
            &Command::Link {
                src: contract,
                dst: project,
                kind: kinds::GUARD,
                aux: 0,
                guard: Some(with_rule(guard_of("signed", "kickoff"), "no_such_rule")),
            },
        )
        .expect_err("the rule does not exist");
    assert_eq!(err.code, codes::SCHEMA, "{err}");
    assert!(
        format!("{} {}", err.hint, err.detail).contains("predicate=no_such_rule"),
        "{err}"
    );
    // The refused link landed nothing.
    assert_eq!(kernel.state().arrays().edge_slots(), 0, "no edge");
    let ok = with_rule(guard_of("signed", "kickoff"), "budget_gte_1000");
    let edge = guard(&mut kernel, contract, project, ok);
    let index = u32::try_from(edge).expect("an edge id");
    let arrays = kernel.state().arrays();
    assert!(
        arrays
            .edge(lattice_core::ids::EdgeId(index))
            .is_some_and(|r| r.alive),
        "the valid link landed"
    );
}
