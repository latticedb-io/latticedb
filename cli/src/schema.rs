//! Schema (SPEC-01 §16–§17): `schema plan <file>`, `schema apply <file>`,
//! `schema bundle install <name>`, `schema bundle list`, `schema dump`.
//!
//! A schema file is ONE op per line — one line per §16 registry op — and
//! `apply` is one schema txn (atomic: a rejected op applies nothing). It
//! has no control flow: the non-goal "no migration DSL" (MANIFEST §4) binds
//! the file too. `plan` is the dry run (SGT-16.3): per-op accept / reject
//! with R13 rule ids and live-reference paths, nothing committed.
//!
//! ```text
//! graph create pm "Project management"
//! key-type create ordinal dense ordinal
//! attr create title string --required
//! set create task_meta scalar title
//! model create task_flow finalizing --initial open open running done@success failed@failure
//! transition add start --model task_flow --from open --to running --require has_title --actor human
//! node-type create task "Task" --model task_flow --key-type ordinal --set task_meta
//! rule create has_title attr_present(title)
//! ```

use crate::app::CliError;
use crate::session::{Session, parse_key, parse_u64, unknown};
use lattice_core::value::Value;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::{OpResult, SchemaOp};
use lattice_tx::{Command, Reply};
use latticedb::bundles::shipped;
use latticedb_cli::args::{ArgError, Args};
use latticedb_cli::output::{Dual, Out};
use latticedb_cli::syntax::split_script;
use latticedb_cli::value::{self, split_top_level};
use serde_json::Value as Json;

fn arg(e: ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

const SUBS: &str =
    "schema takes: plan <file> | apply <file> | bundle install <name> | bundle list | dump";

pub fn dispatch(
    session: &mut Session<'_>,
    words: &[String],
    out: &mut Out,
) -> Result<(), CliError> {
    let Some((sub, rest)) = words.split_first() else {
        return Err(usage(SUBS));
    };
    match sub.as_str() {
        "plan" => {
            let args = Args::parse(rest, &[], &[]).map_err(arg)?;
            let path = args.one_positional("schema file").map_err(arg)?;
            let (ops, _lines) = read_ops(session, path)?;
            let results = session.kernel.schema_plan(&ops);
            plan_table(&results, out);
            if results.iter().any(|r| !r.accepted) {
                return Err(CliError::Failed(format!(
                    "{} of {} op(s) would be rejected; nothing was committed",
                    results.iter().filter(|r| !r.accepted).count(),
                    results.len()
                )));
            }
            Ok(())
        }
        "apply" => {
            let args = Args::parse(rest, &[], &[]).map_err(arg)?;
            let path = args.one_positional("schema file").map_err(arg)?;
            let (ops, count) = read_ops(session, path)?;
            let reply = session.execute(Command::SchemaTxn { ops })?;
            let Reply::Schema { epoch } = reply else {
                return Err(CliError::Internal(
                    "SCHEMA_TXN answered another kind".into(),
                ));
            };
            out.record(&[
                ("ops", Json::from(count)),
                ("schema_epoch", Json::from(epoch)),
            ]);
            Ok(())
        }
        "bundle" => bundle(session, rest, out),
        "dump" => {
            Args::parse(rest, &[], &[])
                .map_err(arg)?
                .no_positionals()
                .map_err(arg)?;
            dump(session, out);
            Ok(())
        }
        other => Err(usage(format!(
            "unknown schema subcommand `{other}`; {SUBS}"
        ))),
    }
}

// -- files ------------------------------------------------------------------

/// Parse a schema file: one op per line; an error names its line. Types
/// resolve against the catalog AS THE FILE BUILDS IT — a predicate may name
/// an attribute the line above declared, and a default is parsed as the
/// type it is declared with.
fn read_ops(session: &Session<'_>, path: &str) -> Result<(Vec<SchemaOp>, usize), CliError> {
    let text = if path == "-" {
        use std::io::Read;
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| CliError::Internal(format!("stdin: {e}")))?;
        text
    } else {
        std::fs::read_to_string(path).map_err(|e| CliError::Usage(format!("{path}: {e}")))?
    };
    let lines = split_script(&text).map_err(|e| CliError::Usage(format!("{path}: {e}")))?;
    let mut staged = session.catalog().clone();
    let mut ops = Vec::with_capacity(lines.len());
    for (line_no, words) in lines {
        let (entity, rest) = words
            .split_first()
            .ok_or_else(|| usage(format!("{path}: line {line_no}: no op")))?;
        let (verb, rest) = rest
            .split_first()
            .ok_or_else(|| usage(format!("{path}: line {line_no}: `{entity}` needs a verb")))?;
        let op = parse_op(&staged, entity, verb, rest).map_err(|e| at(path, line_no, e))?;
        stage(&mut staged, &op);
        ops.push(op);
    }
    let count = ops.len();
    Ok((ops, count))
}

/// Carry what an op CREATES into the staged catalog, so later lines can
/// name it. Validation stays the kernel's (the dry run and the txn).
fn stage(catalog: &mut Catalog, op: &SchemaOp) {
    match op {
        SchemaOp::CreateAttribute(def) => {
            catalog.attributes.insert(def.key.clone(), def.clone());
        }
        SchemaOp::RemoveAttribute { attr_key } => {
            catalog.attributes.remove(attr_key);
        }
        SchemaOp::AlterNodeType {
            type_key,
            add_sets,
            remove_sets,
        } => {
            if let Some(nt) = catalog.node_types.get_mut(type_key) {
                for set in add_sets {
                    if !nt.attribute_sets.contains(set) {
                        nt.attribute_sets.push(set.clone());
                    }
                }
                nt.attribute_sets.retain(|s| !remove_sets.contains(s));
            }
        }
        SchemaOp::CreateEnum(entry) => {
            catalog.enums.insert(entry.key.clone(), entry.clone());
        }
        SchemaOp::CreateRecord(record) => {
            catalog.records.insert(record.key.clone(), record.clone());
        }
        SchemaOp::AddEnumValue { enum_key, value } => {
            if let Some(entry) = catalog.enums.get_mut(enum_key) {
                entry.values.push(value.clone());
            }
        }
        SchemaOp::AddRecordField {
            record_key,
            name,
            elem,
        } => {
            if let Some(record) = catalog.records.get_mut(record_key) {
                record.fields.push((name.clone(), elem.clone()));
            }
        }
        _ => {}
    }
}

/// A declared attribute's type in the staged catalog — the same refusal and
/// hint the session gives for a live one.
fn attr_type(catalog: &Catalog, attr: &str) -> Result<(Key, AttrType), CliError> {
    let key = parse_key(attr)?;
    match catalog.attributes.get(&key) {
        Some(def) => Ok((key, def.attr_type.clone())),
        None => Err(unknown(
            "attribute",
            attr,
            catalog.attributes.keys().map(|k| k.as_str().to_string()),
        )),
    }
}

fn at(path: &str, line_no: usize, e: CliError) -> CliError {
    match e {
        CliError::Usage(message) => CliError::Usage(format!("{path}: line {line_no}: {message}")),
        other => other,
    }
}

fn plan_table(results: &[OpResult], out: &mut Out) {
    let rows: Vec<Vec<Dual>> = results
        .iter()
        .map(|r| {
            vec![
                r.op_index.into(),
                if r.accepted {
                    Json::Bool(true).into()
                } else {
                    Json::Bool(false).into()
                },
                r.error
                    .as_ref()
                    .map(|e| Json::String(e.to_string()))
                    .unwrap_or(Json::Null)
                    .into(),
                r.r13
                    .as_ref()
                    .map(|v| Json::String(v.to_string()))
                    .unwrap_or(Json::Null)
                    .into(),
            ]
        })
        .collect();
    out.table(&["op", "accepted", "error", "r13"], &rows);
}

// -- the op grammar -----------------------------------------------------------

fn key(text: &str) -> Result<Key, CliError> {
    parse_key(text)
}

fn u8_(text: &str, what: &str) -> Result<u8, CliError> {
    u8::try_from(parse_u64(text, what)?).map_err(|_| usage(format!("`{text}` is over u8")))
}

/// An element type: `bool i64 f64 string bytes timestamp duration node_ref
/// decimal(<p>,<s>) enum:<key>`.
fn elem_type(text: &str) -> Result<ElemType, CliError> {
    let scalar = |name: &str| -> Option<ScalarType> {
        Some(match name {
            "bool" => ScalarType::Bool,
            "i64" => ScalarType::I64,
            "f64" => ScalarType::F64,
            "string" => ScalarType::String,
            "bytes" => ScalarType::Bytes,
            "timestamp" => ScalarType::Timestamp,
            "duration" => ScalarType::Duration,
            "node_ref" => ScalarType::NodeRef,
            _ => return None,
        })
    };
    if let Some(rest) = text
        .strip_prefix("decimal(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let (p, s) = rest
            .split_once(',')
            .ok_or_else(|| usage(format!("`{text}` is not a type: decimal(<p>,<s>)")))?;
        return Ok(ElemType::Scalar(ScalarType::Decimal {
            precision: u8_(p, "a decimal precision")?,
            scale: u8_(s, "a decimal scale")?,
        }));
    }
    if let Some(enum_key) = text.strip_prefix("enum:") {
        return Ok(ElemType::Enum(key(enum_key)?));
    }
    Ok(match scalar(text) {
        Some(scalar) => ElemType::Scalar(scalar),
        None => {
            return Err(usage(format!(
                "`{text}` is not a type: bool, i64, f64, string, bytes, timestamp, duration, node_ref, decimal(<p>,<s>), enum:<key>"
            )));
        }
    })
}

fn parse_attr_type(text: &str) -> Result<AttrType, CliError> {
    match text
        .strip_prefix("vector<")
        .and_then(|t| t.strip_suffix('>'))
    {
        Some(elem) => Ok(AttrType::Vector {
            elem: elem_type(elem)?,
        }),
        None => Ok(match elem_type(text)? {
            ElemType::Scalar(scalar) => AttrType::Scalar(scalar),
            ElemType::Enum(enum_key) => AttrType::Enum(enum_key),
        }),
    }
}

fn attr_type_name(ty: &AttrType) -> String {
    match ty {
        AttrType::Scalar(scalar) => scalar_name(scalar).to_string(),
        AttrType::Enum(k) => format!("enum:{k}"),
        AttrType::Record(k) => format!("record:{k}"),
        AttrType::Vector { elem } => format!("vector<{}>", elem_name(elem)),
    }
}

fn elem_name(elem: &ElemType) -> String {
    match elem {
        ElemType::Scalar(scalar) => scalar_name(scalar).to_string(),
        ElemType::Enum(k) => format!("enum:{k}"),
    }
}

fn scalar_name(scalar: &ScalarType) -> &str {
    match scalar {
        ScalarType::Bool => "bool",
        ScalarType::I64 => "i64",
        ScalarType::F64 => "f64",
        ScalarType::String => "string",
        ScalarType::Bytes => "bytes",
        ScalarType::Timestamp => "timestamp",
        ScalarType::Duration => "duration",
        ScalarType::NodeRef => "node_ref",
        ScalarType::Decimal { .. } => "decimal",
    }
}

fn monotonicity(text: &str) -> Result<Monotonicity, CliError> {
    Ok(match text {
        "none" => Monotonicity::None,
        "increasing" => Monotonicity::Increasing,
        "decreasing" => Monotonicity::Decreasing,
        other => {
            return Err(usage(format!(
                "`{other}` is not a monotonicity: none | increasing | decreasing"
            )));
        }
    })
}

fn actor(text: &str) -> Result<ActorClass, CliError> {
    Ok(match text {
        "human" => ActorClass::Human,
        "agent" => ActorClass::Agent,
        "system" => ActorClass::System,
        "timer" => ActorClass::Timer,
        "guard" => ActorClass::Guard,
        other => {
            return Err(usage(format!(
                "`{other}` is not an actor class: human | agent | system | timer | guard"
            )));
        }
    })
}

fn scope(text: &str) -> Result<Scope, CliError> {
    Ok(match text {
        "read-subtree" => Scope::ReadSubtree,
        "write-structure" => Scope::WriteStructure,
        "write-attribute" => Scope::WriteAttribute,
        "invoke-action" => Scope::InvokeAction,
        "administer" => Scope::Administer,
        other => {
            return Err(usage(format!(
                "`{other}` is not a kernel scope: read-subtree, write-structure, write-attribute, invoke-action, administer"
            )));
        }
    })
}

fn class(text: &str) -> Result<ModelClass, CliError> {
    Ok(match text {
        "finalizing" => ModelClass::Finalizing,
        "endless" => ModelClass::Endless,
        other => {
            return Err(usage(format!(
                "`{other}` is not a model class: finalizing | endless"
            )));
        }
    })
}

fn one<'a>(words: &'a [String], what: &str) -> Result<&'a str, CliError> {
    match words {
        [one] => Ok(one.as_str()),
        [] => Err(usage(format!("expected {what}"))),
        many => Err(usage(format!("expected one {what}, got {}", many.len()))),
    }
}

/// `entity verb …` → one registry op. Flags are parsed per op; a flag an op
/// does not take is an error that names it.
fn parse_op(
    catalog: &Catalog,
    entity: &str,
    verb: &str,
    words: &[String],
) -> Result<SchemaOp, CliError> {
    Ok(match (entity, verb) {
        ("graph", "create") => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let [k, name] = two(args.positional(), "a key", "a display name")?;
            SchemaOp::CreateGraph(GraphSchema {
                key: key(k)?,
                display_name: name.to_string(),
                // Journal time is the engine's (D4): a file never stamps a clock.
                created_at_us: 0,
            })
        }
        ("graph", "drop") => SchemaOp::DropGraph {
            key: key(one(words, "a key")?)?,
        },
        ("enum", "create") => {
            let (k, values) = words
                .split_first()
                .ok_or_else(|| usage("enum create takes a key and its values"))?;
            SchemaOp::CreateEnum(
                EnumType::new(
                    key(k)?,
                    values.iter().map(|v| key(v)).collect::<Result<_, _>>()?,
                )
                .map_err(|e| usage(e.to_string()))?,
            )
        }
        ("enum", "add") | ("enum", "deprecate") | ("enum", "remove") => {
            let [e, v] = two(words, "an enum key", "a value")?;
            let (enum_key, value) = (key(e)?, key(v)?);
            match verb {
                "add" => SchemaOp::AddEnumValue { enum_key, value },
                "deprecate" => SchemaOp::DeprecateEnumValue { enum_key, value },
                _ => SchemaOp::RemoveEnumValue { enum_key, value },
            }
        }
        ("record", "create") => {
            let (k, fields) = words
                .split_first()
                .ok_or_else(|| usage("record create takes a key and field:type pairs"))?;
            SchemaOp::CreateRecord(
                RecordType::new(
                    key(k)?,
                    fields.iter().map(|f| field(f)).collect::<Result<_, _>>()?,
                )
                .map_err(|e| usage(e.to_string()))?,
            )
        }
        ("record", "add-field") => {
            let (r, f) = words
                .split_first()
                .ok_or_else(|| usage("record add-field takes a record and field:type"))?;
            let (name, elem) = field(&f[0])?;
            SchemaOp::AddRecordField {
                record_key: key(r)?,
                name,
                elem,
            }
        }
        ("record", "remove-field") => {
            let [r, f] = two(words, "a record key", "a field")?;
            SchemaOp::RemoveRecordField {
                record_key: key(r)?,
                field: key(f)?,
            }
        }
        ("key-type", "create") => {
            let [k, density, axis] = three(words, "a key", "dense | sparse", "ordinal | temporal")?;
            SchemaOp::CreateKeyType(KeyTypeDef {
                key: key(k)?,
                density: match density {
                    "dense" => Density::Dense,
                    "sparse" => Density::Sparse,
                    other => {
                        return Err(usage(format!("`{other}` is not a density: dense | sparse")));
                    }
                },
                axis: match axis {
                    "ordinal" => AxisKind::Ordinal,
                    "temporal" => AxisKind::Temporal,
                    other => {
                        return Err(usage(format!(
                            "`{other}` is not an axis: ordinal | temporal"
                        )));
                    }
                },
            })
        }
        ("attr", "create") => {
            let args = Args::parse(words, &["default", "codec", "monotonicity"], &["required"])
                .map_err(arg)?;
            let [k, ty] = two(args.positional(), "a key", "a type")?;
            let ty = parse_attr_type(ty)?;
            let default = match args.flag("default") {
                Some(literal) => Some(
                    value::parse(literal, &ty, catalog)
                        .map_err(|e| usage(format!("--default: {e}")))?,
                ),
                None => None,
            };
            SchemaOp::CreateAttribute(AttributeDef {
                key: key(k)?,
                attr_type: ty,
                required: args.has("required"),
                default,
                codec_override: args.flag("codec").map(str::to_string),
                monotonicity: match args.flag("monotonicity") {
                    Some(text) => monotonicity(text)?,
                    None => Monotonicity::None,
                },
                write_scope: None,
            })
        }
        ("attr", "deprecate") => SchemaOp::DeprecateAttribute {
            attr_key: key(one(words, "an attribute")?)?,
        },
        ("attr", "remove") => SchemaOp::RemoveAttribute {
            attr_key: key(one(words, "an attribute")?)?,
        },
        ("attr", "alter-codec") => {
            let [a, codec] = two(words, "an attribute", "a codec")?;
            SchemaOp::AlterAttributeCodec {
                attr_key: key(a)?,
                codec: codec.to_string(),
            }
        }
        ("set", "create") => {
            let (k, rest) = words
                .split_first()
                .ok_or_else(|| usage("set create takes a key, a kind and members"))?;
            let (kind, members) = rest
                .split_first()
                .ok_or_else(|| usage("set create takes a key, a kind and members"))?;
            SchemaOp::CreateAttributeSet(AttributeSet {
                key: key(k)?,
                kind: match kind.as_str() {
                    "scalar" => SetKind::ScalarSet,
                    "table" => SetKind::TableSet,
                    other => {
                        return Err(usage(format!(
                            "`{other}` is not a set kind: scalar | table"
                        )));
                    }
                },
                members: members.iter().map(|m| key(m)).collect::<Result<_, _>>()?,
                write_scope: None,
            })
        }
        ("model", "create") => {
            let args = Args::parse(words, &["initial"], &[]).map_err(arg)?;
            let initial = args
                .flag("initial")
                .ok_or_else(|| usage("model create needs --initial <state>"))?;
            let [k, cls, states @ ..] = args.positional() else {
                return Err(usage("model create takes a key and finalizing | endless"));
            };
            let states = states
                .iter()
                .map(|word| {
                    let (state, terminal) = match word.rsplit_once('@') {
                        Some((state, "success")) => (state, Some(true)),
                        Some((state, "failure")) => (state, Some(false)),
                        _ => (word.as_str(), None),
                    };
                    Ok(State {
                        key: key(state)?,
                        name: state.to_string(),
                        success_terminal: terminal == Some(true),
                        failure_terminal: terminal == Some(false),
                    })
                })
                .collect::<Result<Vec<State>, CliError>>()?;
            SchemaOp::CreateStateModel(
                StateModel::new(key(k)?, class(cls)?, states, key(initial)?)
                    .map_err(|e| usage(e.to_string()))?,
            )
        }
        ("state", "add") => {
            let args = Args::parse(words, &[], &["success", "failure"]).map_err(arg)?;
            let [m, s, name @ ..] = args.positional() else {
                return Err(usage(
                    "state add takes a model, a state and its display name",
                ));
            };
            SchemaOp::AddState {
                model_key: key(m)?,
                state: State {
                    key: key(s)?,
                    name: name.join(" "),
                    success_terminal: args.has("success"),
                    failure_terminal: args.has("failure"),
                },
            }
        }
        ("state", "deprecate") | ("state", "remove") => {
            let [m, s] = two(words, "a model", "a state")?;
            let (model_key, state_key) = (key(m)?, key(s)?);
            if verb == "deprecate" {
                SchemaOp::DeprecateState {
                    model_key,
                    state_key,
                }
            } else {
                SchemaOp::RemoveState {
                    model_key,
                    state_key,
                }
            }
        }
        ("transition", "add") => {
            let args = Args::parse_with(
                words,
                &[
                    "model",
                    "from",
                    "to",
                    "payload",
                    "lag",
                    "deadline",
                    "on-deadline",
                ],
                &[],
                &["require", "actor", "effect"],
            )
            .map_err(arg)?;
            let k = key(args.one_positional("a transition key").map_err(arg)?)?;
            let needed = |name: &str| -> Result<Key, CliError> {
                args.flag(name)
                    .map(key)
                    .transpose()?
                    .ok_or_else(|| usage(format!("transition add needs --{name}")))
            };
            let timing = timing(&args)?;
            SchemaOp::AddTransition(
                Transition::new(
                    k,
                    needed("model")?,
                    needed("from")?,
                    needed("to")?,
                    args.all("require")
                        .iter()
                        .map(|r| key(r))
                        .collect::<Result<_, _>>()?,
                    args.all("actor")
                        .iter()
                        .map(|a| actor(a))
                        .collect::<Result<_, _>>()?,
                    args.flag("payload").map(key).transpose()?,
                    timing,
                    args.all("effect")
                        .iter()
                        .map(|e| effect(e))
                        .collect::<Result<_, _>>()?,
                )
                .map_err(|e| usage(e.to_string()))?,
            )
        }
        ("transition", "alter-timing") => {
            let args = Args::parse(words, &["lag", "deadline", "on-deadline"], &[]).map_err(arg)?;
            let k = key(args.one_positional("a transition key").map_err(arg)?)?;
            SchemaOp::AlterTransitionTiming {
                transition_key: k,
                timing: timing(&args)?,
            }
        }
        ("node-type", "create") => {
            let args = Args::parse_with(
                words,
                &["model", "key-type", "parent"],
                &[],
                &["set", "lock"],
            )
            .map_err(arg)?;
            let [k, name] = two(args.positional(), "a key", "a display name")?;
            let needed = |name: &str| -> Result<Key, CliError> {
                args.flag(name)
                    .map(key)
                    .transpose()?
                    .ok_or_else(|| usage(format!("node-type create needs --{name}")))
            };
            let mut locks = Vec::new();
            for lock in args.all("lock") {
                let (state, sets) = lock.split_once('=').ok_or_else(|| {
                    usage(format!("`{lock}` is not a lock: state=<set>[,<set>…]"))
                })?;
                locks.push(StateLock {
                    state: key(state)?,
                    writable_sets: sets.split(',').map(key).collect::<Result<_, _>>()?,
                });
            }
            SchemaOp::CreateNodeType(NodeType {
                key: key(k)?,
                display_name: name.to_string(),
                parent_type: args.flag("parent").map(key).transpose()?,
                state_model: needed("model")?,
                attribute_sets: args
                    .all("set")
                    .iter()
                    .map(|s| key(s))
                    .collect::<Result<_, _>>()?,
                key_type: needed("key-type")?,
                state_locks: locks,
            })
        }
        ("node-type", "alter") => {
            let args =
                Args::parse_with(words, &[], &[], &["add-set", "remove-set"]).map_err(arg)?;
            let k = key(args.one_positional("a type").map_err(arg)?)?;
            SchemaOp::AlterNodeType {
                type_key: k,
                add_sets: args
                    .all("add-set")
                    .iter()
                    .map(|s| key(s))
                    .collect::<Result<_, _>>()?,
                remove_sets: args
                    .all("remove-set")
                    .iter()
                    .map(|s| key(s))
                    .collect::<Result<_, _>>()?,
            }
        }
        ("node-type", "deprecate") => SchemaOp::DeprecateNodeType {
            type_key: key(one(words, "a type")?)?,
        },
        ("index", "create") => {
            let args = Args::parse(words, &["type", "attr", "set"], &[]).map_err(arg)?;
            let [k, kind] = two(
                args.positional(),
                "a key",
                "by-state | attr-presence | set-presence",
            )?;
            let needed = |name: &str| -> Result<Key, CliError> {
                args.flag(name)
                    .map(key)
                    .transpose()?
                    .ok_or_else(|| usage(format!("{kind} needs --{name}")))
            };
            SchemaOp::CreateIndex(IndexDef {
                key: key(k)?,
                kind: match kind {
                    "by-state" => IndexKind::ByState {
                        type_key: needed("type")?,
                    },
                    "attr-presence" => IndexKind::AttrPresence {
                        attr: needed("attr")?,
                    },
                    "set-presence" => IndexKind::SetPresence {
                        set_key: needed("set")?,
                    },
                    other => {
                        return Err(usage(format!(
                            "`{other}` is not an index kind: by-state | attr-presence | set-presence"
                        )));
                    }
                },
            })
        }
        ("index", "drop") => SchemaOp::DropIndex {
            index_key: key(one(words, "an index")?)?,
        },
        ("rule", "create") => {
            let [k, form] = two(words, "a key", "a predicate")?;
            SchemaOp::CreateRule(NamedRule {
                key: key(k)?,
                form: predicate(catalog, form)?,
            })
        }
        ("rule", "remove") => SchemaOp::RemoveRule {
            rule_key: key(one(words, "a rule")?)?,
        },
        ("role", "create") => {
            let (k, scopes) = words
                .split_first()
                .ok_or_else(|| usage("role create takes a key and its scopes"))?;
            if scopes.is_empty() {
                return Err(usage("role create takes at least one scope"));
            }
            SchemaOp::CreateRole(Role {
                key: key(k)?,
                scopes: scopes.iter().map(|s| scope(s)).collect::<Result<_, _>>()?,
            })
        }
        ("grant", _) | ("revoke", _) => {
            let args = Args::parse(words, &["role", "subject", "target"], &[]).map_err(arg)?;
            let grant = crate::write::grant(&args)?;
            if verb == "grant" {
                SchemaOp::GrantOp(grant)
            } else {
                SchemaOp::Revoke {
                    role: grant.role,
                    subject: grant.subject,
                    target: grant.target,
                }
            }
        }
        _ => {
            return Err(usage(format!(
                "`{entity} {verb}` is not a schema op (SPEC-01 §16)"
            )));
        }
    })
}

/// `--lag`, `--deadline`, `--on-deadline` of a transition.
fn timing(args: &Args) -> Result<TransitionTiming, CliError> {
    Ok(TransitionTiming {
        lag_ms: args
            .flag("lag")
            .map(|v| parse_u64(v, "a lag in ms"))
            .transpose()?,
        deadline_ms: args
            .flag("deadline")
            .map(|v| parse_u64(v, "a deadline in ms"))
            .transpose()?,
        on_deadline: args.flag("on-deadline").map(key).transpose()?,
    })
}

fn effect(text: &str) -> Result<Effect, CliError> {
    Ok(match text {
        "select_branch" => Effect::SelectBranch,
        "cancel_siblings" => Effect::CancelSiblings,
        other => match other.strip_prefix("spawn:") {
            Some(instance_of) => Effect::Spawn {
                instance_of: key(instance_of)?,
            },
            None => {
                return Err(usage(format!(
                    "`{other}` is not an effect: spawn:<type> | select_branch | cancel_siblings"
                )));
            }
        },
    })
}

/// A predicate in call form — one word, the SPEC-01 §13 whitelist spelled by
/// its forms: `attr_present(title)`, `attr_cmp(amount,gte,10)`,
/// `cell_count_gte(log,3)`, `children_state(success,all)`, `set_member(prio,low,high)`.
fn predicate(catalog: &Catalog, text: &str) -> Result<PredicateForm, CliError> {
    let not_a = || usage(format!("`{text}` is not a predicate: form(arg,…)"));
    let open = text.find('(').ok_or_else(not_a)?;
    if !text.ends_with(')') {
        return Err(not_a());
    }
    let (form, body) = (&text[..open], &text[open + 1..text.len() - 1]);
    let args: Vec<String> = if body.trim().is_empty() {
        Vec::new()
    } else {
        split_top_level(body, ',')
            .map_err(|e| usage(e.to_string()))?
            .iter()
            .map(|a| a.trim().to_string())
            .collect()
    };
    let typed = |attr: &str, literal: &str| -> Result<Value, CliError> {
        let (_, ty) = attr_type(catalog, attr)?;
        value::parse(literal, &ty, catalog).map_err(|e| usage(format!("`{literal}`: {e}")))
    };
    let op = |text: &str| -> Result<CmpOp, CliError> {
        Ok(match text {
            "eq" => CmpOp::Eq,
            "ne" => CmpOp::Ne,
            "gt" => CmpOp::Gt,
            "gte" => CmpOp::Gte,
            "lt" => CmpOp::Lt,
            "lte" => CmpOp::Lte,
            other => {
                return Err(usage(format!(
                    "`{other}` is not a comparison: eq | ne | gt | gte | lt | lte"
                )));
            }
        })
    };
    let arity = |n: usize| -> Result<(), CliError> {
        if args.len() == n {
            Ok(())
        } else {
            Err(usage(format!(
                "`{form}` takes {n} argument(s), got {}",
                args.len()
            )))
        }
    };
    Ok(match form {
        "attr_present" => {
            arity(1)?;
            PredicateForm::AttrPresent {
                attr: key(&args[0])?,
            }
        }
        "attr_cmp" => {
            arity(3)?;
            PredicateForm::AttrCmp {
                attr: key(&args[0])?,
                op: op(&args[1])?,
                value: typed(&args[0], &args[2])?,
            }
        }
        "cell_count_gte" => {
            arity(2)?;
            PredicateForm::CellCountGte {
                attr: key(&args[0])?,
                k: parse_u64(&args[1], "a key `k`")?,
            }
        }
        "cell_field_count_gte" => {
            arity(4)?;
            PredicateForm::CellFieldCountGte {
                attr: key(&args[0])?,
                field: key(&args[1])?,
                value: typed(&args[0], &args[2])?,
                min: parse_u64(&args[3], "a count")?,
            }
        }
        "latest_cmp" => {
            arity(3)?;
            PredicateForm::LatestCmp {
                attr: key(&args[0])?,
                op: op(&args[1])?,
                value: typed(&args[0], &args[2])?,
            }
        }
        "epoch_gte" => {
            arity(2)?;
            PredicateForm::EpochGte {
                attr: key(&args[0])?,
                age_us: parse_u64(&args[1], "an age in µs")? as i64,
            }
        }
        "children_state" => {
            arity(2)?;
            PredicateForm::ChildrenState {
                success: match args[0].as_str() {
                    "success" => true,
                    "failure" => false,
                    other => {
                        return Err(usage(format!(
                            "`{other}` is not a terminal class: success | failure"
                        )));
                    }
                },
                expect_all: match args[1].as_str() {
                    "all" => true,
                    "any" => false,
                    other => {
                        return Err(usage(format!("`{other}` is not a quantifier: all | any")));
                    }
                },
            }
        }
        "set_member" => {
            if args.len() < 2 {
                return Err(usage(
                    "`set_member` takes an attribute and at least one value",
                ));
            }
            let attr = key(&args[0])?;
            let values = args[1..]
                .iter()
                .map(|v| typed(&args[0], v))
                .collect::<Result<_, _>>()?;
            PredicateForm::SetMember { attr, values }
        }
        "str_eq" => {
            arity(2)?;
            PredicateForm::StrEq {
                attr: key(&args[0])?,
                value: args[1].clone(),
            }
        }
        "str_prefix" => {
            arity(2)?;
            PredicateForm::StrPrefix {
                attr: key(&args[0])?,
                value: args[1].clone(),
            }
        }
        other => {
            let known = "attr_present, attr_cmp, cell_count_gte, cell_field_count_gte, latest_cmp, epoch_gte, children_state, set_member, str_eq, str_prefix";
            return Err(usage(format!(
                "`{other}` is not a whitelisted predicate form (SPEC-01 §13): {known}"
            )));
        }
    })
}

fn two<'a>(words: &'a [String], a: &str, b: &str) -> Result<[&'a str; 2], CliError> {
    match words {
        [a_, b_] => Ok([a_.as_str(), b_.as_str()]),
        many => Err(usage(format!("expected {a} and {b}, got {}", many.len()))),
    }
}

fn three<'a>(words: &'a [String], a: &str, b: &str, c: &str) -> Result<[&'a str; 3], CliError> {
    match words {
        [a_, b_, c_] => Ok([a_.as_str(), b_.as_str(), c_.as_str()]),
        many => Err(usage(format!(
            "expected {a}, {b} and {c}, got {}",
            many.len()
        ))),
    }
}

/// `field:type`
fn field(text: &str) -> Result<(Key, ElemType), CliError> {
    let (name, ty) = text
        .split_once(':')
        .ok_or_else(|| usage(format!("`{text}` is not a field: field:type")))?;
    Ok((key(name)?, elem_type(ty)?))
}

// -- bundles -----------------------------------------------------------------

fn bundle(session: &mut Session<'_>, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let Some((sub, rest)) = words.split_first() else {
        return Err(usage("schema bundle takes: install <name> | list"));
    };
    match sub.as_str() {
        "install" => {
            let args = Args::parse(rest, &[], &[]).map_err(arg)?;
            let name = args.one_positional("a bundle name").map_err(arg)?;
            let bundle = shipped()
                .into_iter()
                .find(|b| b.name == name)
                .ok_or_else(|| {
                    unknown("bundle", name, shipped().iter().map(|b| b.name.to_string()))
                })?;
            // Idempotence (SGT-17.2): what the catalog already satisfies is
            // skipped; the rest is ONE schema txn.
            let pending = latticedb::bundles::pending_ops(&session.kernel.state().schema, &bundle);
            let skipped = bundle.ops.len() - pending.len();
            let (applied, epoch) = if pending.is_empty() {
                (0, session.catalog().schema_epoch)
            } else {
                let count = pending.len();
                match session.execute(Command::SchemaTxn { ops: pending })? {
                    Reply::Schema { epoch } => (count, epoch),
                    other => {
                        return Err(CliError::Internal(format!("SCHEMA_TXN answered {other:?}")));
                    }
                }
            };
            out.record(&[
                ("bundle", Json::String(bundle.name.to_string())),
                ("version", Json::from(bundle.version)),
                ("applied", Json::from(applied)),
                ("skipped", Json::from(skipped)),
                ("schema_epoch", Json::from(epoch)),
                ("installed", Json::Bool(applied > 0)),
            ]);
            Ok(())
        }
        "list" => {
            Args::parse(rest, &[], &[])
                .map_err(arg)?
                .no_positionals()
                .map_err(arg)?;
            let rows: Vec<Vec<Dual>> = shipped()
                .iter()
                .map(|b| {
                    let pending =
                        latticedb::bundles::pending_ops(&session.kernel.state().schema, b).len();
                    vec![
                        b.name.into(),
                        b.version.into(),
                        b.ops.len().into(),
                        Json::Bool(pending == 0).into(),
                    ]
                })
                .collect();
            out.table(&["bundle", "version", "ops", "installed"], &rows);
            Ok(())
        }
        other => Err(usage(format!(
            "unknown schema bundle subcommand `{other}`; install <name> | list"
        ))),
    }
}

// -- dump --------------------------------------------------------------------

/// The catalog as the CLI can read it back: every entity in a section, a
/// `kind` per line — the SGT-17.1 catalog dump.
fn dump(session: &Session<'_>, out: &mut Out) {
    let catalog = session.catalog();
    out.record(&[
        ("kind", Json::String("catalog".into())),
        ("schema_epoch", Json::from(catalog.schema_epoch)),
    ]);
    let row = |kind: &str, cells: Vec<String>| -> Vec<Dual> {
        std::iter::once(kind.to_string().into())
            .chain(cells.into_iter().map(Dual::from))
            .collect()
    };
    let section = |out: &mut Out, title: &str, columns: &[&str], rows: Vec<Vec<Dual>>| {
        if !rows.is_empty() {
            out.note(&format!("{title}:"));
            out.table(columns, &rows);
        }
    };
    section(
        out,
        "graphs",
        &["kind", "key", "display_name"],
        catalog
            .graphs
            .values()
            .map(|g| row("graph", vec![g.key.as_str().into(), g.display_name.clone()]))
            .collect(),
    );
    section(
        out,
        "key_types",
        &["kind", "key", "density", "axis"],
        catalog
            .key_types
            .values()
            .map(|k| {
                row(
                    "key_type",
                    vec![
                        k.key.as_str().into(),
                        match k.density {
                            Density::Dense => "dense",
                            Density::Sparse => "sparse",
                        }
                        .into(),
                        match k.axis {
                            AxisKind::Ordinal => "ordinal",
                            AxisKind::Temporal => "temporal",
                        }
                        .into(),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "enums",
        &["kind", "key", "values"],
        catalog
            .enums
            .values()
            .map(|e| {
                row(
                    "enum",
                    vec![
                        e.key.as_str().into(),
                        e.values
                            .iter()
                            .map(|v| v.as_str().to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "records",
        &["kind", "key", "fields"],
        catalog
            .records
            .values()
            .map(|r| {
                row(
                    "record",
                    vec![
                        r.key.as_str().into(),
                        r.fields
                            .iter()
                            .map(|(k, elem)| format!("{k}:{}", elem_name(elem)))
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "attributes",
        &[
            "kind",
            "key",
            "type",
            "required",
            "monotonicity",
            "codec",
            "deprecated",
        ],
        catalog
            .attributes
            .values()
            .map(|a| {
                let deprecated = session
                    .kernel
                    .state()
                    .schema
                    .deprecations
                    .attributes
                    .contains(&a.key);
                vec![
                    "attribute".into(),
                    a.key.as_str().into(),
                    attr_type_name(&a.attr_type).into(),
                    Json::Bool(a.required).into(),
                    match a.monotonicity {
                        Monotonicity::None => "none",
                        Monotonicity::Increasing => "increasing",
                        Monotonicity::Decreasing => "decreasing",
                    }
                    .to_string()
                    .into(),
                    a.codec_override.clone().unwrap_or_default().into(),
                    Json::Bool(deprecated).into(),
                ]
            })
            .collect(),
    );
    section(
        out,
        "sets",
        &["kind", "key", "kind_of_set", "members"],
        catalog
            .attr_sets
            .values()
            .map(|s| {
                row(
                    "set",
                    vec![
                        s.key.as_str().into(),
                        match s.kind {
                            SetKind::ScalarSet => "scalar",
                            SetKind::TableSet => "table",
                        }
                        .into(),
                        s.members
                            .iter()
                            .map(|m| m.as_str().to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "state_models",
        &["kind", "key", "class", "initial", "states"],
        catalog
            .state_models
            .values()
            .map(|m| {
                row(
                    "state_model",
                    vec![
                        m.key.as_str().into(),
                        match m.class {
                            ModelClass::Finalizing => "finalizing",
                            ModelClass::Endless => "endless",
                        }
                        .into(),
                        m.initial.as_str().into(),
                        m.states
                            .iter()
                            .map(|s| {
                                let terminal = if s.success_terminal {
                                    "@success"
                                } else if s.failure_terminal {
                                    "@failure"
                                } else {
                                    ""
                                };
                                format!("{}{terminal}", s.key)
                            })
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "transitions",
        &[
            "kind", "key", "model", "from", "to", "requires", "actors", "payload", "timing",
            "effects",
        ],
        catalog
            .transitions
            .values()
            .map(|t| {
                let timing = match (t.timing.lag_ms, t.timing.deadline_ms) {
                    (None, None) => String::new(),
                    (lag, deadline) => format!(
                        "lag={:?},deadline={:?}",
                        lag.unwrap_or(0),
                        deadline.unwrap_or(0)
                    ),
                };
                row(
                    "transition",
                    vec![
                        t.key.as_str().into(),
                        t.model.as_str().into(),
                        t.from.as_str().into(),
                        t.to.as_str().into(),
                        t.requirements
                            .iter()
                            .map(|r| r.as_str().to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                        t.actors
                            .iter()
                            .map(actor_name)
                            .collect::<Vec<_>>()
                            .join(","),
                        t.payload_type
                            .as_ref()
                            .map(|k| k.as_str().to_string())
                            .unwrap_or_default(),
                        timing,
                        t.effects
                            .iter()
                            .map(effect_name)
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "node_types",
        &[
            "kind",
            "key",
            "display_name",
            "parent",
            "model",
            "key_type",
            "sets",
            "locks",
        ],
        catalog
            .node_types
            .values()
            .map(|n| {
                row(
                    "node_type",
                    vec![
                        n.key.as_str().into(),
                        n.display_name.clone(),
                        n.parent_type
                            .as_ref()
                            .map(|k| k.as_str().to_string())
                            .unwrap_or_default(),
                        n.state_model.as_str().into(),
                        n.key_type.as_str().into(),
                        n.attribute_sets
                            .iter()
                            .map(|s| s.as_str().to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                        n.state_locks
                            .iter()
                            .map(|l| {
                                format!(
                                    "{}={}",
                                    l.state,
                                    l.writable_sets
                                        .iter()
                                        .map(|s| s.as_str().to_string())
                                        .collect::<Vec<_>>()
                                        .join("+")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    section(
        out,
        "indices",
        &["kind_", "key", "on"],
        catalog
            .indices
            .values()
            .map(|i| {
                let (kind, on) = match &i.kind {
                    IndexKind::ByState { type_key } => ("by_state", type_key.as_str().to_string()),
                    IndexKind::AttrPresence { attr } => {
                        ("attr_presence", attr.as_str().to_string())
                    }
                    IndexKind::SetPresence { set_key } => {
                        ("set_presence", set_key.as_str().to_string())
                    }
                };
                row("index", vec![i.key.as_str().into(), format!("{kind}:{on}")])
            })
            .collect(),
    );
    section(
        out,
        "rules",
        &["kind", "key", "form"],
        catalog
            .rules
            .values()
            .map(|r| row("rule", vec![r.key.as_str().into(), format!("{:?}", r.form)]))
            .collect(),
    );
    section(
        out,
        "roles",
        &["kind", "key", "scopes"],
        catalog
            .roles
            .values()
            .map(|r| {
                row(
                    "role",
                    vec![
                        r.key.as_str().into(),
                        r.scopes
                            .iter()
                            .map(scope_name)
                            .collect::<Vec<_>>()
                            .join(","),
                    ],
                )
            })
            .collect(),
    );
    let grants: Vec<Vec<Dual>> = catalog
        .grants
        .iter()
        .map(|g| {
            let target = match &g.target {
                GrantTarget::Database => String::from("database"),
                GrantTarget::Graph(k) => format!("graph:{k}"),
                GrantTarget::Node(n) => format!("node:{}", n.0),
            };
            row(
                "grant",
                vec![g.role.as_str().into(), g.subject.clone(), target],
            )
        })
        .collect();
    section(
        out,
        "grants",
        &["kind", "role", "subject", "target"],
        grants,
    );
}

fn actor_name(actor: &ActorClass) -> &'static str {
    match actor {
        ActorClass::Human => "human",
        ActorClass::Agent => "agent",
        ActorClass::System => "system",
        ActorClass::Timer => "timer",
        ActorClass::Guard => "guard",
    }
}

fn effect_name(effect: &Effect) -> String {
    match effect {
        Effect::Spawn { instance_of } => format!("spawn:{instance_of}"),
        Effect::SelectBranch => "select_branch".to_string(),
        Effect::CancelSiblings => "cancel_siblings".to_string(),
    }
}

fn scope_name(scope: &Scope) -> &'static str {
    match scope {
        Scope::ReadSubtree => "read-subtree",
        Scope::WriteStructure => "write-structure",
        Scope::WriteAttribute => "write-attribute",
        Scope::InvokeAction => "invoke-action",
        Scope::Administer => "administer",
    }
}
