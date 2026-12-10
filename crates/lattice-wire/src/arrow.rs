//! Arrow payloads (SPEC-02 §2, §12.13 c, §12.32): the read plane's bulk
//! answers.
//!
//! A `DATA_ARROW` frame is `[u32 header_len][header TLV][[u32 len][IPC
//! stream]...]`: a TLV header — the reply's control fields — then Arrow IPC
//! streams in the stream format, each with ONE schema. A snapshot carries
//! five from protocol 1.1, in order: nodes, edges, scalars, `cell_lsns`,
//! `vector_spans` (SPEC-02 §12.55, DEC-45) — the first three as §12.32 (e)
//! shapes them. A cursor page carries one. A schema read carries one per
//! catalog table, each named in its schema's metadata (`latticedb.table`).
//!
//! The fields follow §12.13 (c): `node_id` UInt32 and `k` UInt64, never
//! null; Bool → Boolean · I64 → Int64 · F64 → Float64 · Decimal(p, s) →
//! Decimal128(p, s) · String → Utf8 · Bytes → Binary · Timestamp →
//! Timestamp(Microsecond, no timezone) · Duration → Duration(Microsecond) ·
//! NodeRef → UInt32 · an enum → Dictionary<UInt8, Utf8> whose dictionary is
//! the enum type's values in declaration order (a cell stores the index) ·
//! a record → Struct of its fields in declaration order, each with its own
//! validity. A column batch is `node_id`, `k`, the attribute's field, `lsn`.
//! An aligned batch is `node_id`, `k`, then for each selected attribute in
//! the cursor's column order its field and its `lsn` (`<attr>.lsn`; absent =
//! null). A snapshot's scalars batch is `node_id` and one typed field per
//! attribute, one row per node of the nodes batch, in its order — null
//! where the node has no cell; `cell_lsns` is the long form of the LSN that
//! wrote each of those cells; `vector_spans` lists every vector a node holds
//! cells of, with how many and on which keys.

use arrow::array::{
    ArrayRef, BinaryArray, BooleanArray, Decimal128Array, DictionaryArray,
    DurationMicrosecondArray, Float64Array, Int64Array, ListArray, StringArray, StructArray,
    TimestampMicrosecondArray, UInt8Array, UInt32Array, UInt64Array,
};
use arrow::buffer::{BooleanBuffer, NullBuffer, OffsetBuffer};
use arrow::datatypes::{DataType, Field, Fields, Schema, TimeUnit};
use arrow::ipc::reader::StreamReader;
use arrow::ipc::writer::StreamWriter;
use arrow::record_batch::RecordBatch;
use lattice_core::value::Value;
use lattice_schema::catalog::EDGE_KINDS;
use lattice_schema::entities::{NamedRule, PredicateForm, ScalarType};
use lattice_schema::key::Key;
use lattice_tx::read::{AlignedBatch, AlignedCell, Batch, CellType, GraphView, SchemaView};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::tlv::{TlvError, TlvMap};
use crate::value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadError {
    /// A cell does not hold what its column says it holds.
    Mismatch {
        column: String,
        cell: String,
        declared: String,
    },
    /// The bytes are not a DATA_ARROW frame.
    Frame(&'static str),
    Tlv(TlvError),
    Arrow(String),
}

impl fmt::Display for PayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch {
                column,
                cell,
                declared,
            } => write!(
                f,
                "a cell of column `{column}` holds {cell}; the column is declared {declared}"
            ),
            Self::Frame(what) => write!(f, "not a DATA_ARROW frame: {what}"),
            Self::Tlv(e) => write!(f, "the frame's header: {e}"),
            Self::Arrow(e) => write!(f, "arrow: {e}"),
        }
    }
}

impl std::error::Error for PayloadError {}

fn arrow(e: impl fmt::Display) -> PayloadError {
    PayloadError::Arrow(e.to_string())
}

/// What kind of value a cell holds, for the refusal that names it.
fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "a bool",
        Value::I64(_) => "an i64",
        Value::F64(_) => "an f64",
        Value::Decimal(_) => "a decimal",
        Value::Str(_) => "a string",
        Value::Bytes(_) => "bytes",
        Value::Timestamp(_) => "a timestamp",
        Value::Duration(_) => "a duration",
        Value::NodeRef(_) => "a node_ref",
        Value::Enum(_) => "an enum index",
        Value::Record(_) => "a record",
    }
}

/// The name of what a column's cells hold.
pub fn describe(cell: &CellType) -> String {
    match cell {
        CellType::Scalar(t) => match t {
            ScalarType::Bool => "bool".into(),
            ScalarType::I64 => "i64".into(),
            ScalarType::F64 => "f64".into(),
            ScalarType::String => "string".into(),
            ScalarType::Bytes => "bytes".into(),
            ScalarType::Timestamp => "timestamp".into(),
            ScalarType::Duration => "duration".into(),
            ScalarType::NodeRef => "node_ref".into(),
            ScalarType::Decimal { precision, scale } => {
                format!("decimal({precision},{scale})")
            }
        },
        CellType::Enum(_) => "an enum".into(),
        CellType::Record(_) => "a record".into(),
    }
}

/// The Arrow type of what a column's cells hold (§12.13 c).
pub fn data_type(cell: &CellType) -> Result<DataType, PayloadError> {
    Ok(match cell {
        CellType::Scalar(ScalarType::Bool) => DataType::Boolean,
        CellType::Scalar(ScalarType::I64) => DataType::Int64,
        CellType::Scalar(ScalarType::F64) => DataType::Float64,
        CellType::Scalar(ScalarType::String) => DataType::Utf8,
        CellType::Scalar(ScalarType::Bytes) => DataType::Binary,
        CellType::Scalar(ScalarType::Timestamp) => DataType::Timestamp(TimeUnit::Microsecond, None),
        CellType::Scalar(ScalarType::Duration) => DataType::Duration(TimeUnit::Microsecond),
        CellType::Scalar(ScalarType::NodeRef) => DataType::UInt32,
        CellType::Scalar(ScalarType::Decimal { precision, scale }) => DataType::Decimal128(
            *precision,
            i8::try_from(*scale).map_err(|_| arrow("a decimal scale over 127"))?,
        ),
        CellType::Enum(_) => {
            DataType::Dictionary(Box::new(DataType::UInt8), Box::new(DataType::Utf8))
        }
        CellType::Record(fields) => DataType::Struct(record_fields(fields)?),
    })
}

fn record_fields(fields: &[(Key, CellType)]) -> Result<Fields, PayloadError> {
    fields
        .iter()
        .map(|(name, cell)| Ok(Arc::new(Field::new(name.as_str(), data_type(cell)?, true))))
        .collect()
}

fn mismatch(column: &str, cell: &CellType, value: &Value) -> PayloadError {
    PayloadError::Mismatch {
        column: column.to_string(),
        cell: kind_of(value).to_string(),
        declared: describe(cell),
    }
}

/// Every present value as `f` reads it — or the refusal that names the one
/// `f` cannot.
fn gather<'a, T>(
    column: &str,
    cell: &CellType,
    values: &[Option<&'a Value>],
    f: impl Fn(&'a Value) -> Option<T>,
) -> Result<Vec<Option<T>>, PayloadError> {
    values
        .iter()
        .map(|value| match value {
            None => Ok(None),
            Some(value) => f(value)
                .map(Some)
                .ok_or_else(|| mismatch(column, cell, value)),
        })
        .collect()
}

/// One column of cells.
fn value_array(
    column: &str,
    cell: &CellType,
    values: &[Option<&Value>],
) -> Result<ArrayRef, PayloadError> {
    use ScalarType::*;
    Ok(match cell {
        CellType::Scalar(Bool) => Arc::new(BooleanArray::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::Bool(b) => Some(*b),
                _ => None,
            },
        )?)),
        CellType::Scalar(I64) => Arc::new(Int64Array::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::I64(x) => Some(*x),
                _ => None,
            },
        )?)),
        CellType::Scalar(F64) => {
            Arc::new(Float64Array::from(gather(
                column,
                cell,
                values,
                |v| match v {
                    Value::F64(x) => Some(*x),
                    _ => None,
                },
            )?))
        }
        CellType::Scalar(String) => Arc::new(StringArray::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::Str(s) => Some(s.as_ref()),
                _ => None,
            },
        )?)),
        CellType::Scalar(Bytes) => Arc::new(BinaryArray::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::Bytes(b) => Some(b.as_ref()),
                _ => None,
            },
        )?)),
        CellType::Scalar(Timestamp) => Arc::new(TimestampMicrosecondArray::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::Timestamp(x) => Some(*x),
                _ => None,
            },
        )?)),
        CellType::Scalar(Duration) => Arc::new(DurationMicrosecondArray::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::Duration(x) => Some(*x),
                _ => None,
            },
        )?)),
        CellType::Scalar(NodeRef) => Arc::new(UInt32Array::from(gather(
            column,
            cell,
            values,
            |v| match v {
                Value::NodeRef(n) => Some(n.0),
                _ => None,
            },
        )?)),
        CellType::Scalar(Decimal { precision, scale }) => {
            let unscaled = gather(column, cell, values, |v| match v {
                Value::Decimal(d) => Some(d.unscaled),
                _ => None,
            })?;
            let array = Decimal128Array::from(unscaled)
                .with_precision_and_scale(
                    *precision,
                    i8::try_from(*scale).map_err(|_| arrow("a decimal scale over 127"))?,
                )
                .map_err(arrow)?;
            Arc::new(array)
        }
        CellType::Enum(names) => {
            let keys = UInt8Array::from(gather(column, cell, values, |v| match v {
                Value::Enum(i) => Some(*i),
                _ => None,
            })?);
            let dictionary =
                StringArray::from(names.iter().map(|k| k.as_str()).collect::<Vec<_>>());
            Arc::new(DictionaryArray::new(keys, Arc::new(dictionary)))
        }
        CellType::Record(fields) => {
            let present: Vec<Option<&lattice_core::value::RecordValue>> =
                gather(column, cell, values, |v| match v {
                    Value::Record(r) => Some(r),
                    _ => None,
                })?;
            let mut children = Vec::with_capacity(fields.len());
            for (position, (_, field_cell)) in fields.iter().enumerate() {
                let cells: Vec<Option<&Value>> = present
                    .iter()
                    .map(|r| r.and_then(|r| r.get(position)))
                    .collect();
                let field_column = format!("{column}.{}", fields[position].0);
                children.push(value_array(&field_column, field_cell, &cells)?);
            }
            let nulls: Vec<bool> = present.iter().map(|r| r.is_some()).collect();
            Arc::new(StructArray::new(
                record_fields(fields)?,
                children,
                Some(NullBuffer::new(BooleanBuffer::from(nulls))),
            ))
        }
    })
}

fn metadata(pairs: &[(&'static str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (format!("latticedb.{k}"), v.to_string()))
        .collect()
}

fn key_field() -> Vec<Arc<Field>> {
    vec![
        Arc::new(Field::new("node_id", DataType::UInt32, false)),
        Arc::new(Field::new("k", DataType::UInt64, false)),
    ]
}

fn record_batch(
    fields: Vec<Arc<Field>>,
    columns: Vec<ArrayRef>,
    meta: &[(&'static str, &str)],
) -> Result<RecordBatch, PayloadError> {
    let schema = Schema::new_with_metadata(fields, metadata(meta));
    RecordBatch::try_new(Arc::new(schema), columns).map_err(arrow)
}

/// `lsn` (UInt64): the LSN that wrote a cell.
fn lsn_field() -> Arc<Field> {
    Arc::new(Field::new("lsn", DataType::UInt64, false))
}

/// The name of a selected attribute's `lsn` column in a key-aligned page
/// (SPEC-02 §12.55, DEC-45): `<attr>.lsn` — a dot, which no attribute key
/// can carry (SPEC-01 §2), so the name is never another attribute's.
pub fn lsn_column(attr: &str) -> String {
    format!("{attr}.lsn")
}

/// One page of a column cursor: `node_id`, `k`, the attribute's field, and
/// the LSN that wrote each cell.
pub fn column_batch(page: &Batch) -> Result<RecordBatch, PayloadError> {
    let attribute = page.schema.attr.as_str();
    let mut fields = key_field();
    fields.push(Arc::new(Field::new(
        attribute,
        data_type(&page.schema.cell)?,
        true,
    )));
    fields.push(lsn_field());
    let nodes = UInt32Array::from(page.rows.iter().map(|r| r.node).collect::<Vec<_>>());
    let ks = UInt64Array::from(page.rows.iter().map(|r| r.k).collect::<Vec<_>>());
    let values: Vec<Option<&Value>> = page.rows.iter().map(|r| Some(&r.value)).collect();
    let column = value_array(attribute, &page.schema.cell, &values)?;
    let lsns = UInt64Array::from(page.rows.iter().map(|r| r.lsn).collect::<Vec<_>>());
    record_batch(
        fields,
        vec![Arc::new(nodes), Arc::new(ks), column, Arc::new(lsns)],
        &[("kind", "column"), ("attr", attribute)],
    )
}

/// One page of a key-aligned cursor: `node_id`, `k`, then for each selected
/// attribute in the cursor's column order its field and its `lsn` — absent
/// = null in both.
pub fn aligned_batch(page: &AlignedBatch) -> Result<RecordBatch, PayloadError> {
    let mut fields = key_field();
    let mut columns: Vec<ArrayRef> = vec![
        Arc::new(UInt32Array::from(
            page.rows.iter().map(|r| r.node).collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            page.rows.iter().map(|r| r.k).collect::<Vec<_>>(),
        )),
    ];
    for (index, column) in page.schema.columns.iter().enumerate() {
        let cells: Vec<Option<&AlignedCell>> = page
            .rows
            .iter()
            .map(|r| r.cells.get(index).and_then(|c| c.as_ref()))
            .collect();
        let values: Vec<Option<&Value>> = cells.iter().map(|c| c.map(|c| &c.value)).collect();
        fields.push(Arc::new(Field::new(
            column.attr.as_str(),
            data_type(&column.cell)?,
            true,
        )));
        columns.push(value_array(column.attr.as_str(), &column.cell, &values)?);
        // The LSN that wrote each cell, null where the attribute is absent.
        fields.push(Arc::new(Field::new(
            lsn_column(column.attr.as_str()),
            DataType::UInt64,
            true,
        )));
        columns.push(Arc::new(UInt64Array::from(
            cells.iter().map(|c| c.map(|c| c.lsn)).collect::<Vec<_>>(),
        )));
    }
    let key_type = page.schema.key_type.as_str();
    record_batch(
        fields,
        columns,
        &[("kind", "aligned"), ("key_type", key_type)],
    )
}

/// A snapshot's five batches, in order — nodes, edges, scalars (§12.32 (e)),
/// then the long `cell_lsns` and `vector_spans` (DEC-45) — keyed by `node_id`.
pub fn snapshot_batches(view: &GraphView) -> Result<[RecordBatch; 5], PayloadError> {
    let graph_of = |id: u16| -> Result<&Key, PayloadError> {
        view.graphs.get(&id).ok_or(PayloadError::Frame(
            "a node of a graph the view does not name",
        ))
    };
    let nodes = record_batch(
        vec![
            Arc::new(Field::new("node_id", DataType::UInt32, false)),
            Arc::new(Field::new("graph", DataType::Utf8, false)),
            Arc::new(Field::new("type", DataType::Utf8, true)),
            Arc::new(Field::new("state", DataType::Utf8, true)),
            Arc::new(Field::new("parent", DataType::UInt32, true)),
            Arc::new(Field::new("epoch", DataType::UInt64, false)),
        ],
        vec![
            Arc::new(UInt32Array::from(
                view.nodes.iter().map(|n| n.node).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                view.nodes
                    .iter()
                    .map(|n| graph_of(n.graph).map(|k| k.as_str()))
                    .collect::<Result<Vec<_>, _>>()?,
            )),
            Arc::new(StringArray::from(
                view.nodes
                    .iter()
                    .map(|n| n.type_key.as_ref().map(|k| k.as_str()))
                    .collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                view.nodes
                    .iter()
                    .map(|n| n.state_key.as_ref().map(|k| k.as_str()))
                    .collect::<Vec<_>>(),
            )),
            Arc::new(UInt32Array::from(
                view.nodes.iter().map(|n| n.parent).collect::<Vec<_>>(),
            )),
            Arc::new(UInt64Array::from(
                view.nodes.iter().map(|n| n.epoch).collect::<Vec<_>>(),
            )),
        ],
        &[("kind", "nodes")],
    )?;

    let edge_kinds: Vec<&str> = view
        .edges
        .iter()
        .map(|e| edge_kind_name(e.kind))
        .collect::<Result<_, _>>()?;
    let edges = record_batch(
        vec![
            Arc::new(Field::new("edge_id", DataType::UInt64, false)),
            Arc::new(Field::new("src", DataType::UInt32, false)),
            Arc::new(Field::new("dst", DataType::UInt32, false)),
            Arc::new(Field::new("kind", DataType::Utf8, false)),
            Arc::new(Field::new("aux", DataType::UInt32, false)),
            Arc::new(Field::new("kind_id", DataType::UInt8, false)),
        ],
        vec![
            Arc::new(UInt64Array::from(
                view.edges.iter().map(|e| e.edge_id).collect::<Vec<_>>(),
            )),
            Arc::new(UInt32Array::from(
                view.edges.iter().map(|e| e.src).collect::<Vec<_>>(),
            )),
            Arc::new(UInt32Array::from(
                view.edges.iter().map(|e| e.dst).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(edge_kinds)),
            Arc::new(UInt32Array::from(
                view.edges.iter().map(|e| e.aux).collect::<Vec<_>>(),
            )),
            Arc::new(UInt8Array::from(
                view.edges.iter().map(|e| e.kind).collect::<Vec<_>>(),
            )),
        ],
        &[("kind", "edges")],
    )?;

    // The scalars, wide: one field per attribute in key order, one row per
    // node of the nodes batch.
    let mut attributes: Vec<(&Key, &CellType)> = view
        .attributes
        .values()
        .map(|(key, cell)| (key, cell))
        .collect();
    attributes.sort_by(|a, b| a.0.cmp(b.0));
    let column_of: HashMap<u16, usize> = view
        .attributes
        .iter()
        .filter_map(|(id, (key, _))| {
            attributes
                .iter()
                .position(|(k, _)| *k == key)
                .map(|position| (id.0, position))
        })
        .collect();
    let mut cells: Vec<Vec<Option<(&Value, u64)>>> = vec![Vec::new(); attributes.len()];
    for column in &mut cells {
        *column = vec![None; view.nodes.len()];
    }
    let row_of: HashMap<u32, usize> = view
        .nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.node, position))
        .collect();
    for cell in &view.scalars {
        let Some(column) = column_of.get(&cell.attr.0) else {
            return Err(PayloadError::Frame(
                "a scalar cell of an attribute the view does not name",
            ));
        };
        let Some(row) = row_of.get(&cell.node) else {
            return Err(PayloadError::Frame(
                "a scalar cell of a node the view does not list",
            ));
        };
        cells[*column][*row] = Some((&cell.value, cell.lsn));
    }
    let mut fields = vec![Arc::new(Field::new("node_id", DataType::UInt32, false))];
    let mut columns: Vec<ArrayRef> = vec![Arc::new(UInt32Array::from(
        view.nodes.iter().map(|n| n.node).collect::<Vec<_>>(),
    ))];
    for ((key, cell), values) in attributes.iter().zip(&cells) {
        fields.push(Arc::new(Field::new(key.as_str(), data_type(cell)?, true)));
        let values: Vec<Option<&Value>> = values
            .iter()
            .map(|cell| cell.map(|(value, _)| value))
            .collect();
        columns.push(value_array(key.as_str(), cell, &values)?);
    }
    let scalars = record_batch(fields, columns, &[("kind", "scalars")])?;

    // The long form of what wrote each scalar cell (DEC-45): one row per
    // cell of the scalars batch, in its row order.
    let mut ids = Vec::new();
    let mut attrs = Vec::new();
    let mut lsns = Vec::new();
    for (row, node) in view.nodes.iter().enumerate() {
        for ((key, _), column) in attributes.iter().zip(&cells) {
            if let Some((_, lsn)) = column[row] {
                ids.push(node.node);
                attrs.push(key.as_str());
                lsns.push(lsn);
            }
        }
    }
    let cell_lsns = record_batch(
        vec![
            Arc::new(Field::new("node_id", DataType::UInt32, false)),
            Arc::new(Field::new("attr", DataType::Utf8, false)),
            lsn_field(),
        ],
        vec![
            Arc::new(UInt32Array::from(ids)),
            Arc::new(StringArray::from(attrs)),
            Arc::new(UInt64Array::from(lsns)),
        ],
        &[("kind", "cell_lsns")],
    )?;

    // Every vector a node holds cells of (DEC-45), in the order the embedded
    // tool lists them: by node, then by attribute.
    let mut ids = Vec::new();
    let mut attrs = Vec::new();
    let mut counts = Vec::new();
    let mut firsts = Vec::new();
    let mut lasts = Vec::new();
    for ((node, attr), span) in &view.vectors {
        // By the view's own naming: a vector no node holds at `k = 0` is in
        // no scalar cell, and is named for its span all the same.
        let key = view.vector_attrs.get(attr).ok_or(PayloadError::Frame(
            "a vector of an attribute the view does not name",
        ))?;
        ids.push(*node);
        attrs.push(key.as_str());
        counts.push(span.count);
        firsts.push(span.first_k);
        lasts.push(span.last_k);
    }
    let vector_spans = record_batch(
        vec![
            Arc::new(Field::new("node_id", DataType::UInt32, false)),
            Arc::new(Field::new("attr", DataType::Utf8, false)),
            Arc::new(Field::new("count", DataType::UInt64, false)),
            Arc::new(Field::new("first_k", DataType::UInt64, false)),
            Arc::new(Field::new("last_k", DataType::UInt64, false)),
        ],
        vec![
            Arc::new(UInt32Array::from(ids)),
            Arc::new(StringArray::from(attrs)),
            Arc::new(UInt64Array::from(counts)),
            Arc::new(UInt64Array::from(firsts)),
            Arc::new(UInt64Array::from(lasts)),
        ],
        &[("kind", "vector_spans")],
    )?;
    Ok([nodes, edges, scalars, cell_lsns, vector_spans])
}

/// The registry's name of an edge kind. The engine's kind bytes are the
/// registry's own, 1-based (`lattice_engine::dispatch::kinds`):
/// `EDGE_KINDS[kind - 1]`. Anything else is refused — never named.
pub fn edge_kind_name(kind: u8) -> Result<&'static str, PayloadError> {
    EDGE_KINDS
        .get(usize::from(kind.checked_sub(1).ok_or(
            PayloadError::Frame("an edge of kind 0: the registry's kinds start at 1"),
        )?))
        .copied()
        .ok_or(PayloadError::Frame(
            "an edge of a kind outside the registry",
        ))
}

/// A record batch as one Arrow IPC stream: its schema, its rows, the end.
pub fn stream(batch: &RecordBatch) -> Result<Vec<u8>, PayloadError> {
    let mut bytes = Vec::new();
    {
        let mut writer =
            StreamWriter::try_new(&mut bytes, batch.schema().as_ref()).map_err(arrow)?;
        writer.write(batch).map_err(arrow)?;
        writer.finish().map_err(arrow)?;
    }
    Ok(bytes)
}

/// Every record batch of one Arrow IPC stream, in order.
pub fn read_stream(bytes: &[u8]) -> Result<Vec<RecordBatch>, PayloadError> {
    let reader = StreamReader::try_new(bytes, None).map_err(arrow)?;
    reader.collect::<Result<Vec<_>, _>>().map_err(arrow)
}

/// One `DATA_ARROW` frame: a TLV header, then Arrow IPC streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrowFrame {
    pub header: TlvMap,
    /// Each a complete IPC stream with one schema.
    pub streams: Vec<Vec<u8>>,
}

impl ArrowFrame {
    /// A frame of one stream.
    pub fn one(header: TlvMap, stream: Vec<u8>) -> Self {
        Self {
            header,
            streams: vec![stream],
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let header = self.header.encode();
        let mut out = Vec::with_capacity(header.len() + 8 * self.streams.len());
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&header);
        for stream in &self.streams {
            out.extend_from_slice(&(stream.len() as u32).to_le_bytes());
            out.extend_from_slice(stream);
        }
        out
    }

    /// The header and the streams of an encoded frame.
    pub fn decode(bytes: &[u8]) -> Result<(TlvMap, Vec<&[u8]>), PayloadError> {
        fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], PayloadError> {
            let (head, rest) = bytes
                .split_at_checked(n)
                .ok_or(PayloadError::Frame("truncated"))?;
            *bytes = rest;
            Ok(head)
        }
        let mut rest = bytes;
        let header_len = u32::from_le_bytes(
            take(&mut rest, 4)?
                .try_into()
                .map_err(|_| PayloadError::Frame("truncated"))?,
        ) as usize;
        let header = TlvMap::decode(take(&mut rest, header_len)?).map_err(PayloadError::Tlv)?;
        let mut streams = Vec::new();
        while !rest.is_empty() {
            let len = u32::from_le_bytes(
                take(&mut rest, 4)?
                    .try_into()
                    .map_err(|_| PayloadError::Frame("truncated"))?,
            ) as usize;
            streams.push(take(&mut rest, len)?);
        }
        Ok((header, streams))
    }
}

// -- the catalog -----------------------------------------------------------------

/// A cell of a catalog table.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cell {
    Null,
    Str(String),
    Bool(bool),
    I64(i64),
    U64(u64),
    List(Vec<Cell>),
    Struct(Vec<Cell>),
    Bytes(Vec<u8>),
}

fn str(key: &Key) -> Cell {
    Cell::Str(key.as_str().to_string())
}

fn keys(list: &[Key]) -> Cell {
    Cell::List(list.iter().map(str).collect())
}

/// One catalog table, built column by column from its declared fields.
struct Table {
    name: &'static str,
    fields: Vec<Arc<Field>>,
    rows: Vec<Vec<Cell>>,
}

fn utf8(name: &str, nullable: bool) -> Arc<Field> {
    Arc::new(Field::new(name, DataType::Utf8, nullable))
}

fn list_of(name: &str, inner: Arc<Field>) -> Arc<Field> {
    Arc::new(Field::new(
        name,
        DataType::List(Arc::new(Field::new_list_field(
            inner.data_type().clone(),
            true,
        ))),
        true,
    ))
}

fn build(field: &Field, cells: &[Cell]) -> Result<ArrayRef, PayloadError> {
    let wrong = || PayloadError::Frame("a catalog cell of another type than its column");
    Ok(match field.data_type() {
        DataType::Utf8 => {
            let out = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => Ok(None),
                    Cell::Str(s) => Ok(Some(s.as_str())),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Arc::new(StringArray::from(out))
        }
        DataType::Boolean => {
            let out = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => Ok(None),
                    Cell::Bool(b) => Ok(Some(*b)),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Arc::new(BooleanArray::from(out))
        }
        DataType::Int64 => {
            let out = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => Ok(None),
                    Cell::I64(v) => Ok(Some(*v)),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Arc::new(Int64Array::from(out))
        }
        DataType::UInt64 => {
            let out = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => Ok(None),
                    Cell::U64(v) => Ok(Some(*v)),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Arc::new(UInt64Array::from(out))
        }
        DataType::Binary => {
            let out = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => Ok(None),
                    Cell::Bytes(b) => Ok(Some(b.as_slice())),
                    _ => Err(wrong()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Arc::new(BinaryArray::from(out))
        }
        DataType::List(inner) => {
            let item = Arc::new(Field::new_list_field(inner.data_type().clone(), true));
            let mut flat = Vec::new();
            let mut lengths = Vec::with_capacity(cells.len());
            let mut nulls = Vec::with_capacity(cells.len());
            for cell in cells {
                match cell {
                    Cell::Null => {
                        nulls.push(false);
                        lengths.push(0);
                    }
                    Cell::List(items) => {
                        nulls.push(true);
                        lengths.push(items.len());
                        flat.extend(items.iter().cloned());
                    }
                    _ => return Err(wrong()),
                }
            }
            let values = build(&item, &flat)?;
            Arc::new(ListArray::new(
                item,
                OffsetBuffer::from_lengths(lengths),
                values,
                Some(NullBuffer::new(BooleanBuffer::from(nulls))),
            ))
        }
        DataType::Struct(fields) => {
            let mut nulls = Vec::with_capacity(cells.len());
            let mut per_field: Vec<Vec<Cell>> = vec![Vec::new(); fields.len()];
            for cell in cells {
                match cell {
                    Cell::Null => {
                        nulls.push(false);
                        for column in &mut per_field {
                            column.push(Cell::Null);
                        }
                    }
                    Cell::Struct(values) if values.len() == fields.len() => {
                        nulls.push(true);
                        for (column, value) in per_field.iter_mut().zip(values) {
                            column.push(value.clone());
                        }
                    }
                    _ => return Err(wrong()),
                }
            }
            let mut children = Vec::with_capacity(fields.len());
            for (field, column) in fields.iter().zip(per_field) {
                children.push(build(field, &column)?);
            }
            Arc::new(StructArray::new(
                fields.clone(),
                children,
                Some(NullBuffer::new(BooleanBuffer::from(nulls))),
            ))
        }
        _ => {
            return Err(PayloadError::Frame(
                "a catalog column of an unsupported type",
            ));
        }
    })
}

fn finish(table: Table) -> Result<RecordBatch, PayloadError> {
    let width = table.fields.len();
    let mut columns = Vec::with_capacity(width);
    for (position, field) in table.fields.iter().enumerate() {
        let cells: Vec<Cell> = table
            .rows
            .iter()
            .map(|row| {
                row.get(position)
                    .cloned()
                    .ok_or(PayloadError::Frame("a catalog row shorter than its table"))
            })
            .collect::<Result<_, _>>()?;
        columns.push(build(field, &cells)?);
    }
    record_batch(
        table.fields.clone(),
        columns,
        &[("kind", "catalog"), ("table", table.name)],
    )
}

/// The catalog's tables, in a fixed order; each names itself in its
/// schema's metadata (§12.32).
pub fn catalog_batches(view: &SchemaView) -> Result<Vec<RecordBatch>, PayloadError> {
    use lattice_schema::entities::*;
    let c = &view.catalog;
    let mut out = Vec::new();
    let push = |out: &mut Vec<RecordBatch>, table: Table| -> Result<(), PayloadError> {
        if !table.rows.is_empty() {
            out.push(finish(table)?);
        }
        Ok(())
    };

    push(
        &mut out,
        Table {
            name: "graphs",
            fields: vec![
                utf8("key", false),
                utf8("display_name", false),
                Arc::new(Field::new("created_at_us", DataType::Int64, false)),
            ],
            rows: c
                .graphs
                .values()
                .map(|g| {
                    vec![
                        str(&g.key),
                        Cell::Str(g.display_name.clone()),
                        Cell::I64(g.created_at_us),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "key_types",
            fields: vec![
                utf8("key", false),
                utf8("density", false),
                utf8("axis", false),
            ],
            rows: c
                .key_types
                .values()
                .map(|k| {
                    vec![
                        str(&k.key),
                        Cell::Str(k.density.name().into()),
                        Cell::Str(k.axis.name().into()),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "enums",
            fields: vec![
                utf8("key", false),
                list_of("values", utf8("value", false)),
                list_of("deprecated_values", utf8("value", false)),
            ],
            rows: c
                .enums
                .values()
                .map(|e| {
                    vec![
                        str(&e.key),
                        keys(&e.values),
                        Cell::List(
                            e.values
                                .iter()
                                .filter(|v| {
                                    view.deprecations
                                        .enum_values
                                        .contains(&(e.key.clone(), (*v).clone()))
                                })
                                .map(str)
                                .collect(),
                        ),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "records",
            fields: vec![
                utf8("key", false),
                list_of(
                    "fields",
                    Arc::new(Field::new(
                        "field",
                        DataType::Struct(Fields::from(vec![
                            utf8("name", false),
                            utf8("type", false),
                        ])),
                        true,
                    )),
                ),
            ],
            rows: c
                .records
                .values()
                .map(|r| {
                    vec![
                        str(&r.key),
                        Cell::List(
                            r.fields
                                .iter()
                                .map(|(name, elem)| {
                                    Cell::Struct(vec![
                                        str(name),
                                        Cell::Str(lattice_tx::read::elem_name(elem)),
                                    ])
                                })
                                .collect(),
                        ),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "attributes",
            fields: vec![
                utf8("key", false),
                utf8("type", false),
                Arc::new(Field::new("required", DataType::Boolean, false)),
                Arc::new(Field::new("default", DataType::Binary, true)),
                utf8("monotonicity", false),
                utf8("codec", true),
                utf8("write_scope", true),
                Arc::new(Field::new("deprecated", DataType::Boolean, false)),
            ],
            rows: c
                .attributes
                .values()
                .map(|a| {
                    vec![
                        str(&a.key),
                        Cell::Str(lattice_tx::read::type_name(&a.attr_type)),
                        Cell::Bool(a.required),
                        a.default
                            .as_ref()
                            .map(|d| Cell::Bytes(value::inline(d)))
                            .unwrap_or(Cell::Null),
                        Cell::Str(a.monotonicity.name().into()),
                        a.codec_override
                            .clone()
                            .map(Cell::Str)
                            .unwrap_or(Cell::Null),
                        a.write_scope.clone().map(Cell::Str).unwrap_or(Cell::Null),
                        Cell::Bool(view.deprecations.attributes.contains(&a.key)),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "sets",
            fields: vec![
                utf8("key", false),
                utf8("kind", false),
                list_of("members", utf8("member", false)),
                utf8("write_scope", true),
            ],
            rows: c
                .attr_sets
                .values()
                .map(|s| {
                    vec![
                        str(&s.key),
                        Cell::Str(s.kind.name().into()),
                        keys(&s.members),
                        s.write_scope.clone().map(Cell::Str).unwrap_or(Cell::Null),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "groups",
            fields: vec![
                utf8("key", false),
                utf8("display_name", false),
                list_of("members", utf8("member", false)),
            ],
            rows: c
                .attr_groups
                .values()
                .map(|g| {
                    vec![
                        str(&g.key),
                        Cell::Str(g.display_name.clone()),
                        keys(&g.members),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "state_models",
            fields: vec![
                utf8("key", false),
                utf8("class", false),
                utf8("initial", false),
                list_of(
                    "states",
                    Arc::new(Field::new(
                        "state",
                        DataType::Struct(Fields::from(vec![
                            utf8("key", false),
                            utf8("name", false),
                            Arc::new(Field::new("success_terminal", DataType::Boolean, false)),
                            Arc::new(Field::new("failure_terminal", DataType::Boolean, false)),
                        ])),
                        true,
                    )),
                ),
                list_of("deprecated_states", utf8("state", false)),
            ],
            rows: c
                .state_models
                .values()
                .map(|m| {
                    vec![
                        str(&m.key),
                        Cell::Str(m.class.name().into()),
                        str(&m.initial),
                        Cell::List(
                            m.states
                                .iter()
                                .map(|s| {
                                    Cell::Struct(vec![
                                        str(&s.key),
                                        Cell::Str(s.name.clone()),
                                        Cell::Bool(s.success_terminal),
                                        Cell::Bool(s.failure_terminal),
                                    ])
                                })
                                .collect(),
                        ),
                        Cell::List(
                            m.states
                                .iter()
                                .filter(|s| {
                                    view.deprecations
                                        .states
                                        .contains(&(m.key.clone(), s.key.clone()))
                                })
                                .map(|s| str(&s.key))
                                .collect(),
                        ),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "transitions",
            fields: vec![
                utf8("key", false),
                utf8("model", false),
                utf8("from", false),
                utf8("to", false),
                list_of("requirements", utf8("rule", false)),
                list_of("actors", utf8("actor", false)),
                utf8("payload_type", true),
                Arc::new(Field::new("lag_ms", DataType::UInt64, true)),
                Arc::new(Field::new("deadline_ms", DataType::UInt64, true)),
                utf8("on_deadline", true),
                list_of(
                    "effects",
                    Arc::new(Field::new(
                        "effect",
                        DataType::Struct(Fields::from(vec![
                            utf8("effect", false),
                            utf8("instance_of", true),
                        ])),
                        true,
                    )),
                ),
            ],
            rows: c
                .transitions
                .values()
                .map(|t| {
                    vec![
                        str(&t.key),
                        str(&t.model),
                        str(&t.from),
                        str(&t.to),
                        keys(&t.requirements),
                        Cell::List(
                            t.actors
                                .iter()
                                .map(|a| Cell::Str(a.name().into()))
                                .collect(),
                        ),
                        t.payload_type.as_ref().map(str).unwrap_or(Cell::Null),
                        t.timing.lag_ms.map(Cell::U64).unwrap_or(Cell::Null),
                        t.timing.deadline_ms.map(Cell::U64).unwrap_or(Cell::Null),
                        t.timing.on_deadline.as_ref().map(str).unwrap_or(Cell::Null),
                        Cell::List(
                            t.effects
                                .iter()
                                .map(|e| {
                                    Cell::Struct(vec![
                                        Cell::Str(e.name().into()),
                                        e.instance_of().map(str).unwrap_or(Cell::Null),
                                    ])
                                })
                                .collect(),
                        ),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "node_types",
            fields: vec![
                utf8("key", false),
                utf8("display_name", false),
                utf8("parent_type", true),
                utf8("state_model", false),
                utf8("key_type", false),
                list_of("attribute_sets", utf8("set", false)),
                list_of(
                    "state_locks",
                    Arc::new(Field::new(
                        "state_lock",
                        DataType::Struct(Fields::from(vec![
                            utf8("state", false),
                            list_of("writable_sets", utf8("set", false)),
                        ])),
                        true,
                    )),
                ),
                Arc::new(Field::new("deprecated", DataType::Boolean, false)),
            ],
            rows: c
                .node_types
                .values()
                .map(|n| {
                    vec![
                        str(&n.key),
                        Cell::Str(n.display_name.clone()),
                        n.parent_type.as_ref().map(str).unwrap_or(Cell::Null),
                        str(&n.state_model),
                        str(&n.key_type),
                        keys(&n.attribute_sets),
                        Cell::List(
                            n.state_locks
                                .iter()
                                .map(|l| Cell::Struct(vec![str(&l.state), keys(&l.writable_sets)]))
                                .collect(),
                        ),
                        Cell::Bool(view.deprecations.node_types.contains(&n.key)),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "indices",
            fields: vec![utf8("key", false), utf8("kind", false), utf8("on", false)],
            rows: c
                .indices
                .values()
                .map(|i| {
                    vec![
                        str(&i.key),
                        Cell::Str(i.kind.name().into()),
                        str(i.kind.on()),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "rules",
            fields: vec![
                utf8("key", false),
                utf8("form", false),
                utf8("attr", true),
                utf8("op", true),
                Arc::new(Field::new("value", DataType::Binary, true)),
                Arc::new(Field::new("k", DataType::UInt64, true)),
                utf8("field", true),
                Arc::new(Field::new("min", DataType::UInt64, true)),
                Arc::new(Field::new("age_us", DataType::Int64, true)),
                Arc::new(Field::new("success", DataType::Boolean, true)),
                Arc::new(Field::new("expect_all", DataType::Boolean, true)),
                Arc::new(Field::new(
                    "values",
                    DataType::List(Arc::new(Field::new_list_field(DataType::Binary, true))),
                    true,
                )),
            ],
            rows: c.rules.values().map(rule_row).collect::<Result<_, _>>()?,
        },
    )?;
    push(
        &mut out,
        Table {
            name: "roles",
            fields: vec![utf8("key", false), list_of("scopes", utf8("scope", false))],
            rows: c
                .roles
                .values()
                .map(|r| {
                    vec![
                        str(&r.key),
                        Cell::List(
                            r.scopes
                                .iter()
                                .map(|s| Cell::Str(s.name().into()))
                                .collect(),
                        ),
                    ]
                })
                .collect(),
        },
    )?;
    push(
        &mut out,
        Table {
            name: "grants",
            fields: vec![
                utf8("role", false),
                utf8("subject", false),
                utf8("target", false),
            ],
            rows: c
                .grants
                .iter()
                .map(|g| {
                    let target = match &g.target {
                        GrantTarget::Database => "database".to_string(),
                        GrantTarget::Graph(k) => format!("graph:{k}"),
                        GrantTarget::Node(n) => format!("node:{}", n.0),
                    };
                    vec![
                        str(&g.role),
                        Cell::Str(g.subject.clone()),
                        Cell::Str(target),
                    ]
                })
                .collect(),
        },
    )?;
    Ok(out)
}

/// One row of the `rules` table: the form's name, and its fields in the
/// columns that are not null for it. A rule's text values cross as inline
/// string values, like every other value.
fn rule_row(rule: &NamedRule) -> Result<Vec<Cell>, PayloadError> {
    let f = &rule.form;
    // key, form, attr, op, value, k, field, min, age_us, success, expect_all, values
    let mut row = vec![
        str(&rule.key),
        Cell::Str(f.name().into()),
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
    ];
    let inline = |v: &Value| Cell::Bytes(value::inline(v));
    let text = |s: &str| -> Result<Cell, PayloadError> {
        let value = Value::str(s)
            .map_err(|_| PayloadError::Frame("a rule's text value does not fit a string"))?;
        Ok(Cell::Bytes(value::inline(&value)))
    };
    match f {
        PredicateForm::AttrCmp {
            attr: a,
            op,
            value: v,
        } => {
            row[2] = str(a);
            row[3] = Cell::Str(op.name().into());
            row[4] = inline(v);
        }
        PredicateForm::AttrPresent { attr: a } => row[2] = str(a),
        PredicateForm::CellCountGte { attr: a, k } => {
            row[2] = str(a);
            row[5] = Cell::U64(*k);
        }
        PredicateForm::CellFieldCountGte {
            attr: a,
            field,
            value: v,
            min,
        } => {
            row[2] = str(a);
            row[4] = inline(v);
            row[6] = str(field);
            row[7] = Cell::U64(*min);
        }
        PredicateForm::LatestCmp {
            attr: a,
            op,
            value: v,
        } => {
            row[2] = str(a);
            row[3] = Cell::Str(op.name().into());
            row[4] = inline(v);
        }
        PredicateForm::EpochGte { attr: a, age_us } => {
            row[2] = str(a);
            row[8] = Cell::I64(*age_us);
        }
        PredicateForm::ChildrenState {
            success,
            expect_all,
        } => {
            row[9] = Cell::Bool(*success);
            row[10] = Cell::Bool(*expect_all);
        }
        PredicateForm::SetMember { attr: a, values } => {
            row[2] = str(a);
            row[11] = Cell::List(values.iter().map(inline).collect());
        }
        PredicateForm::StrEq { attr: a, value: v } => {
            row[2] = str(a);
            row[3] = Cell::Str("eq".into());
            row[4] = text(v)?;
        }
        PredicateForm::StrPrefix { attr: a, value: v } => {
            row[2] = str(a);
            row[4] = text(v)?;
        }
    }
    Ok(row)
}
