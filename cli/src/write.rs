//! The SPEC-02 §7 write commands, one verb each: `create-node`, `delete-node`,
//! `link`, `unlink`, `set-attr`, `append-rows`, `append-cells`, `action`,
//! `grant`, `revoke`. Each builds the typed command every surface shares
//! (`lattice_tx::Command`) and prints its reply as a record.
//!
//! `attr=value` words are parsed against the attribute's declared type
//! ([`crate::value`]). Rows are `;`-separated, their cells `,`-separated, and
//! a row may open with `skip=<n>` (the `k_skip` hole).

use crate::app::CliError;
use crate::session::{Session, parse_key, parse_node, parse_u64, unknown};
use lattice_core::value::Value;
use lattice_engine::algebra::GuardParams;
use lattice_engine::dispatch::kinds;
use lattice_schema::entities::{ActorClass, AttrType, Grant, GrantTarget};
use lattice_schema::key::Key;
use lattice_tx::{Command, Reply, Row};
use latticedb_cli::args::{ArgError, Args};
use latticedb_cli::output::Out;
use latticedb_cli::value::{self, split_top_level};
use serde_json::Value as Json;

fn arg(e: ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

fn text(value: impl Into<String>) -> Json {
    Json::String(value.into())
}

/// The write verbs; `verb` is the first word after the globals.
pub fn dispatch(
    session: &mut Session<'_>,
    verb: &str,
    words: &[String],
    out: &mut Out,
) -> Result<(), CliError> {
    let reply = match verb {
        "create-node" => create_node(session, words)?,
        "delete-node" => {
            let args = Args::parse(words, &[], &["cascade"]).map_err(arg)?;
            let node = node_arg(&args)?;
            session.execute(Command::DeleteNode {
                node,
                cascade: args.has("cascade"),
            })?
        }
        "link" => link(session, words)?,
        "unlink" => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let edge = one(&args, "edge id")?;
            session.execute(Command::Unlink {
                edge: parse_u64(edge, "an edge id")?,
            })?
        }
        "set-attr" => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let [node, attr, literal] = positionals::<3>(&args, ["node id", "attribute", "value"])?;
            let (_, ty) = session.attr_type(attr)?;
            let value =
                value::parse(literal, &ty, session.catalog()).map_err(|e| usage(e.to_string()))?;
            session.execute(Command::AttrSet {
                node: parse_node(node)?,
                attr: parse_key(attr)?,
                value,
            })?
        }
        "append-rows" => append_rows(session, words)?,
        "append-cells" => append_cells(session, words)?,
        "action" => action(session, words)?,
        "grant" => {
            let args = Args::parse(words, &["role", "subject", "target"], &[]).map_err(arg)?;
            session.execute(Command::Grant {
                grant: grant(&args)?,
            })?
        }
        "revoke" => {
            let args = Args::parse(words, &["role", "subject", "target"], &[]).map_err(arg)?;
            let grant = grant(&args)?;
            session.execute(Command::Revoke {
                role: grant.role,
                subject: grant.subject,
                target: grant.target,
            })?
        }
        // Journal time (SPEC-03 §9.12): absolute, µs, forward only. The
        // Host moves it on its own interval; this verb moves it by hand.
        "advance-time" => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let to_us = one(&args, "to_us (journal time, µs)")?;
            session.execute(Command::AdvanceTime {
                to_us: parse_u64(to_us, "journal time in µs")?,
            })?
        }
        other => return Err(usage(format!("unknown command `{other}`; try --help"))),
    };
    reply_record(&reply, out);
    Ok(())
}

fn node_arg(args: &Args) -> Result<lattice_core::ids::NodeId, CliError> {
    parse_node(one(args, "node id")?)
}

fn one<'a>(args: &'a Args, what: &str) -> Result<&'a str, CliError> {
    args.one_positional(what).map_err(arg)
}

fn positionals<'a, const N: usize>(
    args: &'a Args,
    what: [&str; N],
) -> Result<[&'a str; N], CliError> {
    let got = args.positional();
    if got.len() != N {
        return Err(usage(format!(
            "expected {}, got {}",
            what.join(", "),
            got.len()
        )));
    }
    Ok(std::array::from_fn(|i| got[i].as_str()))
}

fn create_node(session: &mut Session<'_>, words: &[String]) -> Result<Reply, CliError> {
    let args = Args::parse(words, &["graph", "type", "parent"], &[]).map_err(arg)?;
    let required = |name: &str| -> Result<String, CliError> {
        args.flag(name)
            .map(str::to_string)
            .ok_or_else(|| usage(format!("create-node needs --{name}")))
    };
    let parent = match args.flag("parent") {
        Some(parent) => Some(parse_node(parent)?),
        None => None,
    };
    let mut attrs = Vec::new();
    for word in args.positional() {
        attrs.push(attr_value(session, word)?);
    }
    session.execute(Command::CreateNode {
        graph: parse_key(&required("graph")?)?,
        node_type: parse_key(&required("type")?)?,
        parent,
        attrs,
    })
}

/// `attr=value` — the value parsed against the attribute's declared type.
fn attr_value(session: &Session<'_>, word: &str) -> Result<(Key, Value), CliError> {
    let Some((attr, literal)) = word.split_once('=') else {
        return Err(usage(format!(
            "`{word}` is not an attribute: expected attr=value"
        )));
    };
    let (key, ty) = session.attr_type(attr)?;
    // A cell of a row is not tokenized on its own: a quoted string is
    // unquoted here, by the tokenizer's own rules.
    let literal = match &ty {
        AttrType::Scalar(lattice_schema::entities::ScalarType::String)
        | AttrType::Vector {
            elem:
                lattice_schema::entities::ElemType::Scalar(lattice_schema::entities::ScalarType::String),
        } => value::unquote(literal).map_err(|e| usage(e.to_string()))?,
        _ => literal.to_string(),
    };
    let value = value::parse(&literal, &ty, session.catalog()).map_err(|e| usage(e.to_string()))?;
    Ok((key, value))
}

/// `--guard <sigma>,<tau>[,lag=<ms>][,predicate=<key>]` — a GUARD edge's
/// params (SPEC-01 §19 DEC-13): σ first, τ second, then the named ones in
/// any order. `predicate` is the key of a rule declared in the schema —
/// never a predicate call, which would be schema defined on a command line
/// (P3); a call is refused with the way out (`rule create`).
fn guard_params(spec: &str) -> Result<GuardParams, CliError> {
    let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
    let mut sigma = None;
    let mut tau = None;
    let mut lag_ms = None;
    let mut predicate = None;
    let mut index = 0;
    while let Some(part) = parts.get(index) {
        if let Some(value) = part.strip_prefix("lag=") {
            if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) {
                lag_ms = Some(parse_u64(value, "a lag in ms")?);
            } else {
                return Err(usage(format!("`{part}` is not a lag: `lag=<ms>`")));
            }
        } else if let Some(value) = part.strip_prefix("predicate=") {
            // A call — `attr_cmp(amount,gte,5)` — is cut by the very commas
            // this grammar separates its parts with: gather it back whole.
            if value.contains('(') {
                let end = parts[index..]
                    .iter()
                    .position(|later| later.contains(')'))
                    .map_or(parts.len() - 1, |at| index + at);
                let call = parts[index..=end].join(",");
                return Err(predicate_call(
                    call.strip_prefix("predicate=").unwrap_or(&call),
                ));
            }
            predicate = Some(parse_key(value)?);
        } else if sigma.is_none() {
            sigma = Some(parse_key(part)?);
        } else if tau.is_none() {
            tau = Some(parse_key(part)?);
        } else {
            return Err(usage(format!(
                "`{part}` is neither `lag=<ms>` nor `predicate=<key>` — --guard takes `<sigma>,<tau>[,lag=<ms>][,predicate=<key>]`"
            )));
        }
        index += 1;
    }
    match (sigma, tau) {
        (Some(sigma), Some(tau)) => Ok(GuardParams {
            sigma,
            tau,
            lag_ms,
            predicate,
        }),
        _ => Err(usage(
            "--guard takes `<sigma>,<tau>` — a state key and a transition key",
        )),
    }
}

/// The refusal of a predicate written where a rule's key goes: it names the
/// call, says why it cannot be taken, and the way out.
fn predicate_call(call: &str) -> CliError {
    usage(format!(
        "`--guard …,predicate=` takes a rule's key, not a predicate call: `{call}`. \
         A predicate is declared once, in a schema file — `rule create <key> {call}` — \
         applied with `schema apply`; the link then names it: \
         `--guard <sigma>,<tau>[,lag=<ms>][,predicate=<key>]`. \
         (`--guard` separates its parts with commas, and splits a call by them.)"
    ))
}

fn link(session: &mut Session<'_>, words: &[String]) -> Result<Reply, CliError> {
    let args = Args::parse(words, &["kind", "aux", "guard"], &[]).map_err(arg)?;
    let [src, dst] = positionals::<2>(&args, ["source node id", "target node id"])?;
    let kind = match args.flag("kind") {
        Some("and") => kinds::AND,
        Some("or") => kinds::OR,
        Some("kofn") => kinds::KOFN,
        Some("guard") => kinds::GUARD,
        Some("inhibit") => kinds::INHIBIT,
        Some("xor") => kinds::XOR,
        Some("mirror") => kinds::MIRROR,
        Some("weighted") => kinds::WEIGHTED,
        Some(other) => {
            return Err(usage(format!(
                "`{other}` is not an edge kind: and | or | kofn | guard | inhibit | xor | mirror | weighted"
            )));
        }
        None => return Err(usage("link needs --kind")),
    };
    let aux = match args.flag("aux") {
        Some(aux) => u32::try_from(parse_u64(aux, "an edge parameter")?)
            .map_err(|_| usage("`aux` is over u32"))?,
        None => 0,
    };
    let guard = match args.flag("guard") {
        Some(spec) => Some(guard_params(spec)?),
        None => None,
    };
    session.execute(Command::Link {
        src: parse_node(src)?,
        dst: parse_node(dst)?,
        kind,
        aux,
        guard,
    })
}

fn append_rows(session: &mut Session<'_>, words: &[String]) -> Result<Reply, CliError> {
    let args = Args::parse(words, &["set", "rows"], &[]).map_err(arg)?;
    let node = node_arg(&args)?;
    let set = parse_key(
        args.flag("set")
            .ok_or_else(|| usage("append-rows needs --set <table_set>"))?,
    )?;
    let rows_text = args
        .flag("rows")
        .ok_or_else(|| usage("append-rows needs --rows `<cells>[;<cells>…]`"))?;
    let mut rows = Vec::new();
    for row in split_top_level(rows_text, ';').map_err(|e| usage(e.to_string()))? {
        if row.trim().is_empty() {
            continue;
        }
        let mut k_skip = 0u32;
        let mut cells = Vec::new();
        for cell in split_top_level(row, ',').map_err(|e| usage(e.to_string()))? {
            let cell = cell.trim();
            if let Some(skip) = cell.strip_prefix("skip=") {
                k_skip = u32::try_from(parse_u64(skip, "a k_skip")?)
                    .map_err(|_| usage("`skip` is over u32"))?;
            } else {
                cells.push(attr_value(session, cell)?);
            }
        }
        rows.push(Row { k_skip, cells });
    }
    if rows.is_empty() {
        return Err(usage("--rows names no row"));
    }
    session.execute(Command::RowAppend { node, set, rows })
}

/// `append-cells <id> <attr> [k=]value …`: a bare value takes the next `k`
/// (one past the attribute's greatest), `k=value` names it.
fn append_cells(session: &mut Session<'_>, words: &[String]) -> Result<Reply, CliError> {
    let args = Args::parse(words, &[], &[]).map_err(arg)?;
    let positionals = args.positional();
    if positionals.len() < 3 {
        return Err(usage(
            "append-cells takes <node id> <attribute> and at least one [k=]value",
        ));
    }
    let node = parse_node(&positionals[0])?;
    let (attr, ty) = session.attr_type(&positionals[1])?;
    let AttrType::Vector { elem } = &ty else {
        return Err(CliError::Refused(lattice_tx::KernelError::new(
            lattice_tx::codes::NOT_APPENDABLE,
            format!("attribute `{attr}` is not a vector"),
            "append-cells appends to a vector attribute".to_string(),
        )));
    };
    let mut next = session.next_k(node, &attr)?;
    let mut cells = Vec::new();
    for word in &positionals[2..] {
        let (k, literal) = match word.split_once('=') {
            Some((k, literal)) => (parse_u64(k, "a key `k`")?, literal),
            None => {
                let k = next;
                next += 1;
                (k, word.as_str())
            }
        };
        let value = value::parse_elem(literal, elem, session.catalog())
            .map_err(|e| usage(e.to_string()))?;
        cells.push((k, value));
    }
    session.execute(Command::CellsAppend { node, attr, cells })
}

fn action(session: &mut Session<'_>, words: &[String]) -> Result<Reply, CliError> {
    let args = Args::parse(words, &["actor", "payload"], &[]).map_err(arg)?;
    let [node, transition] = positionals::<2>(&args, ["node id", "transition key"])?;
    let actor = match args.flag("actor") {
        None => ActorClass::Human,
        Some("human") => ActorClass::Human,
        Some("agent") => ActorClass::Agent,
        Some(other) => {
            return Err(usage(format!(
                "`{other}` is not an actor: human | agent (the engine's actors are not invoked)"
            )));
        }
    };
    let transition = parse_key(transition)?;
    let payload = match args.flag("payload") {
        None => None,
        Some(literal) => {
            let declared = session
                .catalog()
                .transitions
                .get(&transition)
                .ok_or_else(|| {
                    unknown(
                        "transition",
                        transition.as_str(),
                        session
                            .catalog()
                            .transitions
                            .keys()
                            .map(|k| k.as_str().to_string()),
                    )
                })?
                .payload_type
                .clone();
            // A payload on a transition that declares none is taken as a
            // string; whether it is admitted is the kernel's decision.
            let ty = match declared {
                Some(record) => AttrType::Record(record),
                None => AttrType::Scalar(lattice_schema::entities::ScalarType::String),
            };
            Some(value::parse(literal, &ty, session.catalog()).map_err(|e| usage(e.to_string()))?)
        }
    };
    session.execute(Command::Action {
        node: parse_node(node)?,
        transition,
        actor,
        payload,
    })
}

/// `--role`, `--subject`, `--target` — shared by the verbs and schema files.
pub fn grant(args: &Args) -> Result<Grant, CliError> {
    let required = |name: &str| -> Result<&str, CliError> {
        args.flag(name)
            .ok_or_else(|| usage(format!("this command needs --{name}")))
    };
    let target = match required("target")? {
        "database" => GrantTarget::Database,
        other => match other.split_once(':') {
            Some(("graph", key)) => GrantTarget::Graph(parse_key(key)?),
            Some(("node", id)) => GrantTarget::Node(parse_node(id)?),
            _ => {
                return Err(usage(
                    "--target takes `database`, `graph:<key>` or `node:<id>`",
                ));
            }
        },
    };
    Ok(Grant {
        role: parse_key(required("role")?)?,
        subject: required("subject")?.to_string(),
        target,
    })
}

/// A reply as a record — the same fields in text and JSON.
fn reply_record(reply: &Reply, out: &mut Out) {
    let fields: Vec<(&str, Json)> = match reply {
        Reply::Created(node) => vec![("node", Json::from(node.0))],
        Reply::Edge(edge) => vec![("edge", Json::from(*edge))],
        Reply::Attr { node } => vec![("node", Json::from(node.0)), ("set", Json::Bool(true))],
        Reply::Rows {
            node,
            first_k,
            count,
        } => vec![
            ("node", Json::from(node.0)),
            ("first_k", Json::from(*first_k)),
            ("count", Json::from(*count)),
        ],
        Reply::Action {
            node,
            from,
            to,
            spawned,
            cancelled,
        } => vec![
            ("node", Json::from(node.0)),
            ("from", text(from.as_str())),
            ("to", text(to.as_str())),
            (
                "spawned",
                Json::Array(spawned.iter().map(|n| Json::from(n.0)).collect()),
            ),
            ("cancelled", Json::from(cancelled.len())),
        ],
        Reply::Schema { epoch } => vec![("schema_epoch", Json::from(*epoch))],
        Reply::Advanced { to_us, fired } => vec![
            ("to_us", Json::from(*to_us)),
            ("fired", Json::from(fired.len())),
            (
                "firings",
                Json::Array(
                    fired
                        .iter()
                        .map(|(node, transition)| {
                            Json::String(format!("{}:{}", node.0, transition.as_str()))
                        })
                        .collect(),
                ),
            ),
        ],
        Reply::Ok => vec![("ok", Json::Bool(true))],
    };
    out.record(&fields);
}
