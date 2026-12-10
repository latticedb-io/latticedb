//! The SPEC-02 §8 reads and the §9 watch, in their library form: `snapshot`,
//! `read-node`, `cursor`, `blockers`, `history`, `watch`.
//!
//! Every cursor kind is one ascending `(node_id, k)` sequence over every
//! graph (SPEC-02 §12.13). A one-shot `cursor` opens, drains every page and
//! closes (`--max-rows` bounds it); in a script `cursor open|fetch|close`
//! pages by id. `watch` in library mode drains the retained event buffer from
//! an LSN — the long-running subscription is the wire's.

use crate::app::CliError;
use crate::session::{Session, parse_key, parse_node, parse_u64};
use lattice_core::ids::{AttrId, NodeId};
use lattice_core::value::Value;
use lattice_schema::entities::AttrType;
use lattice_schema::key::Key;
use lattice_tx::read::{AlignedBatch, AlignedFilter, Batch, Budget, KeyScope};
use lattice_tx::{CellRow, CursorFilter, EventKind, GraphView, Read, ReadReply, Selector};
use latticedb_cli::args::{ArgError, Args};
use latticedb_cli::output::{Dual, Out, absent};
use latticedb_cli::value::{self, to_json};
use serde_json::Value as Json;
use std::collections::BTreeMap;

fn arg(e: ArgError) -> CliError {
    CliError::Usage(e.to_string())
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

fn internal(what: &str) -> CliError {
    CliError::Internal(format!("{what} answered with another reply kind"))
}

/// `None` is a JSON null — an empty cell in text.
fn nullable(text: Option<impl Into<Json>>) -> Json {
    text.map(Into::into).unwrap_or(Json::Null)
}

/// The type of an attribute by key, for rendering enum cells by value.
fn ty_of(session: &Session<'_>, attr: &Key) -> Option<AttrType> {
    session
        .catalog()
        .attributes
        .get(attr)
        .map(|def| def.attr_type.clone())
}

pub fn dispatch(
    session: &mut Session<'_>,
    verb: &str,
    words: &[String],
    out: &mut Out,
) -> Result<(), CliError> {
    match verb {
        "snapshot" => snapshot(session, words, out),
        "read-node" => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let node = parse_node(args.one_positional("node id").map_err(arg)?)?;
            node_read(session, node, out)
        }
        "cursor" => cursor(session, words, out),
        "blockers" => {
            let args = Args::parse(words, &[], &[]).map_err(arg)?;
            let node = parse_node(args.one_positional("node id").map_err(arg)?)?;
            let ReadReply::Blockers(entries) = session.read(&Read::Blockers { node })? else {
                return Err(internal("BLOCKERS"));
            };
            let rows: Vec<Vec<Dual>> = entries
                .iter()
                .map(|b| {
                    vec![
                        b.kind.to_string().into(),
                        nullable(b.transition.as_ref().map(|t| t.as_str().to_string())).into(),
                        b.detail.clone().into(),
                    ]
                })
                .collect();
            out.table(&["kind", "transition", "detail"], &rows);
            Ok(())
        }
        "history" => {
            let args = Args::parse(words, &["from", "to"], &[]).map_err(arg)?;
            let node = parse_node(args.one_positional("node id").map_err(arg)?)?;
            let range = match (args.flag("from"), args.flag("to")) {
                (None, None) => None,
                (from, to) => Some((
                    from.map(|v| parse_u64(v, "an LSN"))
                        .transpose()?
                        .unwrap_or(0),
                    to.map(|v| parse_u64(v, "an LSN"))
                        .transpose()?
                        .unwrap_or(u64::MAX),
                )),
            };
            let ReadReply::History(events) = session.read(&Read::History { node, range })? else {
                return Err(internal("HISTORY"));
            };
            let rows: Vec<Vec<Dual>> = events
                .iter()
                .map(|e| {
                    vec![
                        e.lsn.into(),
                        e.kind.to_string().into(),
                        e.detail.clone().into(),
                        nullable(e.author.clone()).into(),
                    ]
                })
                .collect();
            out.table(&["lsn", "kind", "detail", "author"], &rows);
            Ok(())
        }
        "watch" => watch(session, words, out),
        other => Err(usage(format!("unknown command `{other}`; try --help"))),
    }
}

// -- snapshot ---------------------------------------------------------------

const NODE_COLUMNS: [&str; 7] = ["kind", "node", "graph", "type", "state", "epoch", "parent"];
const EDGE_COLUMNS: [&str; 6] = ["kind", "edge", "src", "dst", "kind_id", "aux"];
const SCALAR_COLUMNS: [&str; 6] = ["kind", "node", "attr", "k", "lsn", "value"];

fn snapshot(session: &mut Session<'_>, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let args = Args::parse(words, &["graph", "subtree", "at-epoch"], &[]).map_err(arg)?;
    args.no_positionals().map_err(arg)?;
    let graph = args.flag("graph").map(parse_key).transpose()?;
    let subtree = args.flag("subtree").map(parse_node).transpose()?;
    let at_epoch = args
        .flag("at-epoch")
        .map(|v| parse_u64(v, "an epoch (a COMMIT LSN)"))
        .transpose()?;
    let ReadReply::Snapshot(view) = session.read(&Read::Snapshot {
        graph,
        subtree,
        at_epoch,
    })?
    else {
        return Err(internal("SNAPSHOT"));
    };
    let lineage = session.kernel.state().schema.attr_id_lineage();
    out.record(&[
        ("kind", Json::String("snapshot".into())),
        ("epoch", Json::from(view.epoch)),
    ]);
    let nodes: Vec<Vec<Dual>> = view
        .nodes
        .iter()
        .map(|n| {
            vec![
                "node".into(),
                n.node.into(),
                // The graph by its key — what the wire carries (SPEC-02
                // §12.32; ED-92: it was printed as an internal id).
                nullable(view.graphs.get(&n.graph).map(|k| k.as_str().to_string())).into(),
                nullable(n.type_key.as_ref().map(|k| k.as_str().to_string())).into(),
                nullable(n.state_key.as_ref().map(|k| k.as_str().to_string())).into(),
                n.epoch.into(),
                nullable(n.parent).into(),
            ]
        })
        .collect();
    let edges: Vec<Vec<Dual>> = view
        .edges
        .iter()
        .map(|e| {
            vec![
                "edge".into(),
                e.edge_id.into(),
                e.src.into(),
                e.dst.into(),
                e.kind.into(),
                e.aux.into(),
            ]
        })
        .collect();
    section(out, "nodes", &NODE_COLUMNS, &nodes);
    section(out, "edges", &EDGE_COLUMNS, &edges);
    cells(session, out, &view, &lineage);
    Ok(())
}

/// The `scalars` section: every cell at `k = 0`, each as the attribute's
/// one value — or, for a vector, as the first of the cells it holds, with
/// their count; a vector with no cell at `k = 0` is listed by its count
/// alone (T-521, the audit's F1: a vector's row read as one value). In JSON
/// a vector's row is `kind: "vector"` and carries `count`, `first_k` and
/// `last_k`; a scalar's row is unchanged.
fn cells(session: &Session<'_>, out: &mut Out, view: &GraphView, lineage: &BTreeMap<Key, AttrId>) {
    let mut by_key: BTreeMap<(u32, AttrId), Option<&CellRow>> = BTreeMap::new();
    for cell in &view.scalars {
        by_key.insert((cell.node, cell.attr), Some(cell));
    }
    for key in view.vectors.keys() {
        by_key.entry(*key).or_insert(None);
    }
    let mut rows: Vec<Vec<Dual>> = Vec::new();
    for ((node, attr), cell) in by_key {
        let key = lineage
            .iter()
            .find(|(_, known)| **known == attr)
            .map(|(key, _)| key.clone());
        let ty = key.as_ref().and_then(|k| ty_of(session, k));
        let span = view.vectors.get(&(node, attr)).copied();
        let (kind, marker) = match (span, cell) {
            (Some(s), Some(_)) => (
                "vector",
                Some(format!(
                    "the first cell of a vector of {}, k {}…{}",
                    s.count, s.first_k, s.last_k
                )),
            ),
            (Some(s), None) => (
                "vector",
                Some(format!(
                    "a vector of {}, k {}…{} — none at k = 0",
                    count_text(s.count),
                    s.first_k,
                    s.last_k
                )),
            ),
            (None, _) => ("scalar", None),
        };
        let shown = cell.map(|c| {
            let literal = value::render(&c.value, ty.as_ref(), session.catalog());
            Dual(
                to_json(&c.value, ty.as_ref(), session.catalog()),
                match &marker {
                    Some(marker) => format!("{literal} ({marker})"),
                    None => literal,
                },
            )
        });
        if out.is_json() {
            let mut fields: Vec<(&str, Json)> = vec![
                ("kind", Json::String(kind.into())),
                ("node", Json::from(node)),
                (
                    "attr",
                    nullable(key.map(|k| Json::String(k.as_str().to_string()))),
                ),
                ("k", cell.map_or(Json::Null, |c| Json::from(c.k))),
                ("lsn", cell.map_or(Json::Null, |c| Json::from(c.lsn))),
                ("value", shown.as_ref().map_or(Json::Null, |v| v.0.clone())),
            ];
            if let Some(s) = span {
                fields.extend([
                    ("count", Json::from(s.count)),
                    ("first_k", Json::from(s.first_k)),
                    ("last_k", Json::from(s.last_k)),
                ]);
            }
            out.record(&fields);
        } else {
            rows.push(vec![
                kind.into(),
                node.into(),
                nullable(key.map(|k| Json::String(k.as_str().to_string()))).into(),
                cell.map_or_else(absent, |c| c.k.into()),
                cell.map_or_else(absent, |c| c.lsn.into()),
                shown.unwrap_or_else(|| {
                    marker.map_or_else(absent, |m| Dual(Json::Null, format!("({m})")))
                }),
            ]);
        }
    }
    if !rows.is_empty() {
        out.note("scalars:");
        out.table(&SCALAR_COLUMNS, &rows);
    }
}

/// `2 cells`, `1 cell`.
fn count_text(count: u64) -> String {
    match count {
        1 => "1 cell".to_string(),
        n => format!("{n} cells"),
    }
}

/// A section of one shape: a heading line in text, nothing in JSON (the
/// `kind` field already says it).
fn section(out: &mut Out, title: &str, columns: &[&str], rows: &[Vec<Dual>]) {
    if rows.is_empty() {
        return;
    }
    out.note(&format!("{title}:"));
    out.table(columns, rows);
}

// -- read-node --------------------------------------------------------------

fn node_read(session: &mut Session<'_>, node: NodeId, out: &mut Out) -> Result<(), CliError> {
    let ReadReply::Node(view) = session.read(&Read::NodeRead { node })? else {
        return Err(internal("NODE_READ"));
    };
    let n = &view.node;
    let ty_of = |key: &Key| ty_of(session, key);
    let mut fields: Vec<(&str, Json)> = vec![
        ("node", Json::from(n.node)),
        (
            "graph",
            nullable(view.graph.as_ref().map(|k| k.as_str().to_string())),
        ),
        (
            "type",
            nullable(n.type_key.as_ref().map(|k| k.as_str().to_string())),
        ),
        (
            "state",
            nullable(n.state_key.as_ref().map(|k| k.as_str().to_string())),
        ),
        ("epoch", Json::from(n.epoch)),
        ("parent", nullable(n.parent)),
    ];
    if out.is_json() {
        let scalars: serde_json::Map<String, Json> = view
            .scalars
            .iter()
            .map(|(key, value)| {
                (
                    key.as_str().to_string(),
                    to_json(value, ty_of(key).as_ref(), session.catalog()),
                )
            })
            .collect();
        let vectors: Vec<Json> = view
            .vectors
            .iter()
            .map(|v| {
                let pair = |(k, value): &(u64, Value)| {
                    serde_json::json!([
                        k,
                        to_json(value, ty_of(&v.attr).as_ref(), session.catalog())
                    ])
                };
                serde_json::json!({
                    "attr": v.attr.as_str(),
                    "count": v.count,
                    "first_k": v.first_k,
                    "last_k": v.last_k,
                    "head": v.head.iter().map(pair).collect::<Vec<_>>(),
                    "tail": v.tail.iter().map(pair).collect::<Vec<_>>(),
                })
            })
            .collect();
        fields.push(("scalars", Json::Object(scalars)));
        fields.push(("vectors", Json::Array(vectors)));
        out.record(&fields);
        return Ok(());
    }
    out.record(&fields);
    let scalars: Vec<Vec<Dual>> = view
        .scalars
        .iter()
        .map(|(key, value)| {
            let literal = value::render(value, ty_of(key).as_ref(), session.catalog());
            vec![key.as_str().into(), Dual(Json::Null, literal)]
        })
        .collect();
    section(out, "scalars", &["attr", "value"], &scalars);
    let vectors: Vec<Vec<Dual>> = view
        .vectors
        .iter()
        .map(|v| {
            let list = |cells: &[(u64, Value)]| -> String {
                cells
                    .iter()
                    .map(|(k, value)| {
                        format!(
                            "{k}:{}",
                            value::render(value, ty_of(&v.attr).as_ref(), session.catalog())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let (head, tail) = (list(&v.head), list(&v.tail));
            vec![
                v.attr.as_str().into(),
                v.count.into(),
                nullable(v.first_k).into(),
                nullable(v.last_k).into(),
                Dual(Json::String(head.clone()), head),
                Dual(Json::String(tail.clone()), tail),
            ]
        })
        .collect();
    section(
        out,
        "vectors",
        &["attr", "count", "first_k", "last_k", "head", "tail"],
        &vectors,
    );
    Ok(())
}

// -- cursors ----------------------------------------------------------------

const CURSOR_FLAGS: [&str; 17] = [
    "attr",
    "kernel",
    "key-type",
    "attrs",
    "scope",
    "where",
    "max-rows",
    "subtree",
    "graph",
    "type",
    "state",
    "attr-presence",
    "set",
    "k-min",
    "k-max",
    "v-min",
    "v-max",
];
const FETCH_FLAGS: [&str; 2] = ["rows", "bytes"];

fn cursor(session: &mut Session<'_>, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let (first, rest) = words.split_first().ok_or_else(|| {
        usage("cursor takes: <flags> (one-shot) | open <flags> | fetch <id> | close <id>")
    })?;
    let rest: Vec<String> = rest.to_vec();
    match first.as_str() {
        "fetch" => {
            let args = Args::parse(&rest, &FETCH_FLAGS, &[]).map_err(arg)?;
            let id = parse_u64(
                args.one_positional("cursor id").map_err(arg)?,
                "a cursor id",
            )?;
            fetch(session, id, budget(&args, session.window)?, None, out)?;
            Ok(())
        }
        "close" => {
            let args = Args::parse(&rest, &[], &[]).map_err(arg)?;
            let id = parse_u64(
                args.one_positional("cursor id").map_err(arg)?,
                "a cursor id",
            )?;
            let ReadReply::Closed = session.read(&Read::CursorClose { cursor: id })? else {
                return Err(internal("CURSOR_CLOSE"));
            };
            out.record(&[("cursor", Json::from(id)), ("closed", Json::Bool(true))]);
            Ok(())
        }
        "open" => {
            let (read, _) = open_read(session, &rest)?;
            let ReadReply::Cursor(id) = session.read(&read)? else {
                return Err(internal("CURSOR_OPEN"));
            };
            out.record(&[("cursor", Json::from(id))]);
            Ok(())
        }
        // One-shot: open, drain every page, close.
        _ => {
            let words: Vec<String> = std::iter::once(first.clone()).chain(rest).collect();
            let (read, max_rows) = open_read(session, &words)?;
            let ReadReply::Cursor(id) = session.read(&read)? else {
                return Err(internal("CURSOR_OPEN"));
            };
            let mut printed = 0usize;
            loop {
                let left = max_rows.map(|max| max.saturating_sub(printed));
                let page = fetch(session, id, session.window, left, out)?;
                printed += page;
                if page == 0 || max_rows.is_some_and(|max| printed >= max) {
                    break;
                }
            }
            let ReadReply::Closed = session.read(&Read::CursorClose { cursor: id })? else {
                return Err(internal("CURSOR_CLOSE"));
            };
            Ok(())
        }
    }
}

/// `--kernel latest | top:<k>:<greatest|least> | agg:<sum|avg|min|max|count|first|latest>`
/// — the per-node fold over a column cursor's cells (SPEC-02 §12.14).
fn kernel(args: &Args) -> Result<Option<lattice_tx::read::Kernel>, CliError> {
    let Some(spec) = args.flag("kernel") else {
        return Ok(None);
    };
    let fns = "sum|avg|min|max|count|first|latest";
    let parsed = match spec.split_once(':') {
        None if spec == "latest" => lattice_tx::read::Kernel::LatestPerNode,
        Some(("top", rest)) => {
            let (k, direction) = rest
                .split_once(':')
                .ok_or_else(|| usage("--kernel top takes `top:<k>:<greatest|least>`"))?;
            if !k.chars().all(|c| c.is_ascii_digit()) || k.is_empty() {
                return Err(usage(format!(
                    "`{k}` is not a count: --kernel top:<k>:<greatest|least>"
                )));
            }
            let direction = lattice_tx::read::Direction::parse(direction)
                .ok_or_else(|| usage("--kernel top takes `top:<k>:<greatest|least>`"))?;
            let k =
                u32::try_from(parse_u64(k, "a count")?).map_err(|_| usage("`k` is over u32"))?;
            lattice_tx::read::Kernel::TopK { k, direction }
        }
        Some(("agg", f)) => lattice_tx::read::Kernel::Aggregate {
            f: lattice_tx::read::AggFn::parse(f)
                .ok_or_else(|| usage(format!("`{f}` is not an aggregate: {fns}")))?,
        },
        _ => {
            return Err(usage(format!(
                "`{spec}` is not a kernel: latest | top:<k>:<greatest|least> | agg:<{fns}>"
            )));
        }
    };
    Ok(Some(parsed))
}

/// The open request from `--attr …` (a column cursor) or `--key-type …`
/// (the key-aligned cursor), and the row cap if any.
fn open_read(session: &Session<'_>, words: &[String]) -> Result<(Read, Option<usize>), CliError> {
    let args = Args::parse_with(words, &CURSOR_FLAGS, &[], &["where"]).map_err(arg)?;
    args.no_positionals().map_err(arg)?;
    let max_rows = match args.flag("max-rows") {
        Some(rows) => Some(
            usize::try_from(parse_u64(rows, "a row count")?)
                .map_err(|_| usage("`max-rows` is too large"))?,
        ),
        None => None,
    };
    let read = match (args.flag("attr"), args.flag("key-type")) {
        (Some(attr), None) => {
            let (attr, ty) = session.attr_type(attr)?;
            Read::CursorOpen {
                attr,
                selector: selector(&args)?,
                filter: filter(session, &args, &ty)?,
                kernel: kernel(&args)?,
            }
        }
        (None, Some(key_type)) => {
            if args.has("v-min") || args.has("v-max") {
                return Err(usage(
                    "a key-aligned cursor filters per attribute: --where attr=min..max",
                ));
            }
            if args.flag("kernel").is_some() {
                return Err(usage(
                    "--kernel folds one attribute's cells: it goes with --attr, not --key-type",
                ));
            }
            let attrs = match args.flag("attrs") {
                Some(list) => Some(
                    list.split(',')
                        .map(parse_key)
                        .collect::<Result<Vec<Key>, CliError>>()?,
                ),
                None => None,
            };
            let scope = match args.flag("scope") {
                None | Some("all") => KeyScope::KeyType,
                Some(scope) => match scope.split_once(':') {
                    Some(("node", id)) => KeyScope::Node(parse_node(id)?),
                    Some(("subtree", id)) => KeyScope::Subtree(parse_node(id)?),
                    _ => {
                        return Err(usage("--scope takes `all`, `node:<id>` or `subtree:<id>`"));
                    }
                },
            };
            let mut aligned = AlignedFilter::default();
            if args.has("k-min") || args.has("k-max") {
                aligned.k = Some((
                    args.flag("k-min")
                        .map(|v| parse_u64(v, "a key"))
                        .transpose()?
                        .unwrap_or(0),
                    args.flag("k-max")
                        .map(|v| parse_u64(v, "a key"))
                        .transpose()?
                        .unwrap_or(u64::MAX),
                ));
            }
            for clause in args.all("where") {
                let Some((attr, bounds)) = clause.split_once('=') else {
                    return Err(usage(format!("`{clause}` is not a filter: attr=min..max")));
                };
                let (attr, ty) = session.attr_type(attr)?;
                let (lo, hi) = bounds
                    .split_once("..")
                    .ok_or_else(|| usage(format!("`{clause}` takes attr=min..max")))?;
                let parse = |literal: &str| -> Result<Value, CliError> {
                    value::parse(literal, &ty, session.catalog())
                        .map_err(|e| usage(format!("`{clause}`: {e}")))
                };
                aligned.values.insert(attr, (parse(lo)?, parse(hi)?));
            }
            Read::SharedCursorOpen {
                key_type: parse_key(key_type)?,
                attrs,
                scope,
                filter: aligned,
            }
        }
        (Some(_), Some(_)) => {
            return Err(usage(
                "a cursor reads one attribute (--attr) or a key type (--key-type), not both",
            ));
        }
        (None, None) => return Err(usage("a cursor needs --attr <key> or --key-type <key>")),
    };
    Ok((read, max_rows))
}

/// The node selector flags — one at a time.
fn selector(args: &Args) -> Result<Selector, CliError> {
    let mut chosen = Vec::new();
    if let Some(s) = args.flag("subtree") {
        chosen.push(Selector::Subtree(parse_node(s)?));
    }
    if let Some(g) = args.flag("graph") {
        chosen.push(Selector::Graph(parse_key(g)?));
    }
    if let Some(t) = args.flag("type") {
        chosen.push(Selector::TypeScan {
            node_type: parse_key(t)?,
        });
    }
    if let Some(s) = args.flag("state") {
        let (node_type, state) = s
            .split_once(',')
            .ok_or_else(|| usage("--state takes `<type>,<state>`"))?;
        chosen.push(Selector::ByState {
            node_type: parse_key(node_type)?,
            state: parse_key(state)?,
        });
    }
    if let Some(a) = args.flag("attr-presence") {
        chosen.push(Selector::AttrPresence {
            attr: parse_key(a)?,
        });
    }
    if let Some(s) = args.flag("set") {
        chosen.push(Selector::SetPresence { set: parse_key(s)? });
    }
    match chosen.len() {
        0 => Ok(Selector::All),
        1 => Ok(chosen.pop().unwrap_or(Selector::All)),
        _ => Err(usage(
            "a cursor takes one selector: --subtree, --graph, --type, --state, --attr-presence or --set",
        )),
    }
}

/// `--k-min/--k-max` is the key range; a value range needs BOTH `--v-min`
/// and `--v-max`, parsed like the column's cells.
fn filter(session: &Session<'_>, args: &Args, ty: &AttrType) -> Result<CursorFilter, CliError> {
    let mut filter = CursorFilter::default();
    if args.has("k-min") || args.has("k-max") {
        filter.k = Some((
            args.flag("k-min")
                .map(|v| parse_u64(v, "a key"))
                .transpose()?
                .unwrap_or(0),
            args.flag("k-max")
                .map(|v| parse_u64(v, "a key"))
                .transpose()?
                .unwrap_or(u64::MAX),
        ));
    }
    match (args.flag("v-min"), args.flag("v-max")) {
        (None, None) => {}
        (Some(lo), Some(hi)) => {
            let parse = |literal: &str, name: &str| -> Result<Value, CliError> {
                value::parse(literal, ty, session.catalog())
                    .map_err(|e| usage(format!("--{name}: {e}")))
            };
            filter.value = Some((parse(lo, "v-min")?, parse(hi, "v-max")?));
        }
        _ => return Err(usage("a value range needs both --v-min and --v-max")),
    }
    Ok(filter)
}

/// A fetch's budget: the flags, else the profile's cursor window.
fn budget(args: &Args, window: Budget) -> Result<Budget, CliError> {
    let count = |name: &str, what: &str| -> Result<Option<usize>, CliError> {
        match args.flag(name) {
            Some(text) => usize::try_from(parse_u64(text, what)?)
                .map(Some)
                .map_err(|_| usage(format!("`{name}` is too large"))),
            None => Ok(None),
        }
    };
    Ok(Budget {
        rows: count("rows", "a row count")?.unwrap_or(window.rows),
        bytes: count("bytes", "a byte count")?.unwrap_or(window.bytes),
    })
}

/// One page of a cursor; the rows it printed.
/// `limit` caps the rows printed from this page (a one-shot `--max-rows`).
fn fetch(
    session: &mut Session<'_>,
    id: u64,
    budget: Budget,
    limit: Option<usize>,
    out: &mut Out,
) -> Result<usize, CliError> {
    match session.read(&Read::CursorFetch { cursor: id, budget })? {
        ReadReply::Batch(batch) => {
            column_rows(session, &batch, limit, out);
            Ok(limit.unwrap_or(usize::MAX).min(batch.rows.len()))
        }
        ReadReply::AlignedBatch(batch) => {
            aligned_rows(session, &batch, limit, out);
            Ok(limit.unwrap_or(usize::MAX).min(batch.rows.len()))
        }
        _ => Err(internal("CURSOR_FETCH")),
    }
}

/// A column batch rendered through its column's type.
fn column_rows(session: &Session<'_>, batch: &Batch, limit: Option<usize>, out: &mut Out) {
    let ty = ty_of(session, &batch.schema.attr);
    let rows: Vec<Vec<Dual>> = batch
        .rows
        .iter()
        .take(limit.unwrap_or(usize::MAX))
        .map(|row| {
            let literal = value::render(&row.value, ty.as_ref(), session.catalog());
            vec![
                row.node.into(),
                row.k.into(),
                row.lsn.into(),
                Dual(to_json(&row.value, ty.as_ref(), session.catalog()), literal),
            ]
        })
        .collect();
    out.table(&["node", "k", "lsn", "value"], &rows);
}

/// A key-aligned batch: `node`, `k`, then one column per attribute in the
/// cursor's order; an absent cell is empty (text) or null (JSON). A present
/// cell carries its LSN — `value@lsn` in text, `{"lsn","value"}` in JSON.
fn aligned_rows(session: &Session<'_>, batch: &AlignedBatch, limit: Option<usize>, out: &mut Out) {
    let mut columns: Vec<&str> = vec!["node", "k"];
    columns.extend(batch.schema.columns.iter().map(|c| c.attr.as_str()));
    let rows: Vec<Vec<Dual>> = batch
        .rows
        .iter()
        .take(limit.unwrap_or(usize::MAX))
        .map(|row| {
            let mut cells: Vec<Dual> = vec![row.node.into(), row.k.into()];
            for (column, present) in batch.schema.columns.iter().zip(&row.cells) {
                let ty = ty_of(session, &column.attr);
                match present {
                    Some(aligned) => {
                        let literal = value::render(&aligned.value, ty.as_ref(), session.catalog());
                        cells.push(Dual(
                            serde_json::json!({
                                "lsn": aligned.lsn,
                                "value": to_json(&aligned.value, ty.as_ref(), session.catalog()),
                            }),
                            format!("{literal}@{}", aligned.lsn),
                        ));
                    }
                    None => cells.push(absent()),
                }
            }
            cells
        })
        .collect();
    out.table(&columns, &rows);
}

// -- watch --------------------------------------------------------------

fn watch(session: &mut Session<'_>, words: &[String], out: &mut Out) -> Result<(), CliError> {
    let args = Args::parse(words, &["since", "kinds", "subtree", "max"], &[]).map_err(arg)?;
    args.no_positionals().map_err(arg)?;
    let since = args
        .flag("since")
        .map(|v| parse_u64(v, "an LSN"))
        .transpose()?
        .unwrap_or(0);
    let max = args
        .flag("max")
        .map(|v| parse_u64(v, "an event count"))
        .transpose()?
        .and_then(|max| usize::try_from(max).ok());
    let kinds: Vec<EventKind> = match args.flag("kinds") {
        Some(list) => list.split(',').map(event_kind).collect::<Result<_, _>>()?,
        None => Vec::new(),
    };
    let subtree = args.flag("subtree").map(parse_node).transpose()?;
    let events = session
        .kernel
        .watch_events_since(since, max.unwrap_or(usize::MAX));
    let dropped = session.kernel.watch_events_dropped();
    out.record(&[
        ("kind", Json::String("watch".into())),
        ("since", Json::from(since)),
        ("events", Json::from(events.len())),
        ("dropped", Json::from(dropped)),
    ]);
    let rows: Vec<Vec<Dual>> = events
        .iter()
        .filter(|e| kinds.is_empty() || kinds.contains(&e.event.kind))
        .filter(|e| subtree.is_none_or(|root| session.kernel.in_subtree(e.event.node, root)))
        .map(|e| {
            vec![
                e.lsn.into(),
                event_name(e.event.kind).into(),
                e.event.node.0.into(),
                nullable(e.event.transition.as_ref().map(|t| t.as_str().to_string())).into(),
                nullable(e.event.enabled.map(|b| b.to_string())).into(),
            ]
        })
        .collect();
    out.table(&["lsn", "kind", "node", "transition", "enabled"], &rows);
    Ok(())
}

fn event_name(kind: EventKind) -> &'static str {
    match kind {
        EventKind::State => "state",
        EventKind::Attr => "attr",
        EventKind::Struct => "struct",
        EventKind::Action => "action",
        EventKind::Enabled => "enabled",
    }
}

fn event_kind(name: &str) -> Result<EventKind, CliError> {
    Ok(match name {
        "state" => EventKind::State,
        "attr" => EventKind::Attr,
        "struct" => EventKind::Struct,
        "action" => EventKind::Action,
        "enabled" => EventKind::Enabled,
        other => {
            return Err(usage(format!(
                "`{other}` is not an event kind: state, attr, struct, action, enabled"
            )));
        }
    })
}
