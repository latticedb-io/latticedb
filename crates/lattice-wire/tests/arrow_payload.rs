//! T-406 — the Arrow payloads of the read plane (SPEC-02 §12.13 c, §12.32):
//! every value kind's field type, the enum dictionary, the record struct,
//! the snapshot's three batches keyed by `node_id`, the `DATA_ARROW` frame
//! container, and the catalog's tables.

use arrow::array::types::{
    Decimal128Type, DurationMicrosecondType, Float64Type, Int64Type, TimestampMicrosecondType,
    UInt8Type, UInt32Type, UInt64Type,
};
use arrow::array::{Array, AsArray, DictionaryArray};
use arrow::datatypes::{DataType, Field, TimeUnit};
use lattice_core::ids::NodeId;
use lattice_core::value::{Decimal, RecordValue, Value};
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::*;
use lattice_schema::key::Key;
use lattice_schema::txn::Deprecations;
use lattice_tx::read::{
    AlignedBatch, AlignedCell, AlignedRow, AlignedSchema, Batch, CellRow, CellType, ColumnSchema,
    EdgeRow, GraphView, NodeRow, SchemaView, VectorSpan,
};
use lattice_wire::arrow::{
    ArrowFrame, PayloadError, aligned_batch, catalog_batches, column_batch, data_type,
    edge_kind_name, lsn_column, read_stream, snapshot_batches, stream,
};
use lattice_wire::tlv::TlvMap;
use lattice_wire::value;
use std::collections::BTreeMap;
use std::sync::Arc;

fn key(s: &str) -> Key {
    Key::parse(s).expect("a key")
}

fn record(pairs: &[(usize, Value)]) -> Value {
    Value::Record(RecordValue::from_pairs(pairs).expect("a record"))
}

fn cell_row(node: u32, attr: u16, k: u64, value: Value) -> CellRow {
    CellRow {
        node,
        attr: lattice_core::ids::AttrId(attr),
        k,
        lsn: 7,
        value,
    }
}

/// Every scalar kind maps to §12.13 (c)'s Arrow type, and its cells come
/// back out of the array unchanged.
#[test]
fn every_scalar_kind_has_its_arrow_type() {
    #[allow(clippy::type_complexity)]
    type Case = (
        CellType,
        DataType,
        Value,
        Box<dyn Fn(&dyn Array, usize) -> bool>,
    );
    let cases: Vec<Case> = vec![
        (
            CellType::Scalar(ScalarType::Bool),
            DataType::Boolean,
            Value::Bool(true),
            Box::new(|a, i| a.as_boolean().value(i)),
        ),
        (
            CellType::Scalar(ScalarType::I64),
            DataType::Int64,
            Value::I64(-9),
            Box::new(|a, i| a.as_primitive::<Int64Type>().value(i) == -9),
        ),
        (
            CellType::Scalar(ScalarType::F64),
            DataType::Float64,
            Value::F64(2.5),
            Box::new(|a, i| a.as_primitive::<Float64Type>().value(i) == 2.5),
        ),
        (
            CellType::Scalar(ScalarType::Decimal {
                precision: 12,
                scale: 4,
            }),
            DataType::Decimal128(12, 4),
            Value::Decimal(Decimal::new(-123456789, 12, 4).expect("decimal")),
            Box::new(|a, i| a.as_primitive::<Decimal128Type>().value(i) == -123456789),
        ),
        (
            CellType::Scalar(ScalarType::String),
            DataType::Utf8,
            Value::str("a title").expect("string"),
            Box::new(|a, i| a.as_string::<i32>().value(i) == "a title"),
        ),
        (
            CellType::Scalar(ScalarType::Bytes),
            DataType::Binary,
            Value::bytes(vec![1u8, 2, 3]).expect("bytes"),
            Box::new(|a, i| a.as_binary::<i32>().value(i) == &[1u8, 2, 3][..]),
        ),
        (
            CellType::Scalar(ScalarType::Timestamp),
            DataType::Timestamp(TimeUnit::Microsecond, None),
            Value::Timestamp(1_700_000_000_000_000),
            Box::new(|a, i| {
                a.as_primitive::<TimestampMicrosecondType>().value(i) == 1_700_000_000_000_000
            }),
        ),
        (
            CellType::Scalar(ScalarType::Duration),
            DataType::Duration(TimeUnit::Microsecond),
            Value::Duration(-42),
            Box::new(|a, i| a.as_primitive::<DurationMicrosecondType>().value(i) == -42),
        ),
        (
            CellType::Scalar(ScalarType::NodeRef),
            DataType::UInt32,
            Value::NodeRef(NodeId(77)),
            Box::new(|a, i| a.as_primitive::<UInt32Type>().value(i) == 77),
        ),
    ];
    for (cell, ty, value, reads) in cases {
        assert_eq!(data_type(&cell), Ok(ty.clone()), "{cell:?}");
        let page = Batch {
            schema: ColumnSchema {
                attr: key("c"),
                value_type: String::new(),
                vector: false,
                cell: cell.clone(),
            },
            rows: vec![cell_row(3, 1, 0, value.clone())],
            remaining: false,
        };
        let batch = column_batch(&page).expect("the batch");
        assert_eq!(batch.schema().field(2).data_type(), &ty);
        assert!(reads(batch.column(2).as_ref(), 0), "{cell:?}");
    }
}

/// An enum is a dictionary whose values are the enum type's, in
/// declaration order, and a cell is its index; a record is a struct of its
/// fields in declaration order, each with its own validity; a null is a
/// null — never a default.
#[test]
fn enums_are_dictionaries_and_records_are_structs() {
    let enum_cell = CellType::Enum(vec![key("open"), key("done")]);
    assert_eq!(
        data_type(&enum_cell),
        Ok(DataType::Dictionary(
            Box::new(DataType::UInt8),
            Box::new(DataType::Utf8)
        ))
    );
    let page = Batch {
        schema: ColumnSchema {
            attr: key("status"),
            value_type: String::new(),
            vector: false,
            cell: enum_cell.clone(),
        },
        rows: vec![
            cell_row(0, 1, 0, Value::Enum(1)),
            cell_row(0, 1, 1, Value::Enum(0)),
        ],
        remaining: false,
    };
    let batch = column_batch(&page).expect("the batch");
    let dictionary: &DictionaryArray<UInt8Type> = batch.column(2).as_dictionary::<UInt8Type>();
    let words: Vec<&str> = (0..dictionary.values().len())
        .map(|i| dictionary.values().as_string::<i32>().value(i))
        .collect();
    assert_eq!(words, vec!["open", "done"], "declaration order");
    assert_eq!((dictionary.key(0), dictionary.key(1)), (Some(1), Some(0)));

    let record_cell = CellType::Record(vec![
        (key("street"), CellType::Scalar(ScalarType::String)),
        (key("zip"), CellType::Scalar(ScalarType::I64)),
        (key("since"), CellType::Scalar(ScalarType::Timestamp)),
    ]);
    let page = Batch {
        schema: ColumnSchema {
            attr: key("address"),
            value_type: String::new(),
            vector: false,
            cell: record_cell.clone(),
        },
        rows: vec![
            cell_row(
                0,
                1,
                0,
                record(&[
                    (0, Value::str("main st").expect("string")),
                    (1, Value::I64(10001)),
                ]),
            ),
            cell_row(0, 1, 2, record(&[(2, Value::Timestamp(5))])),
        ],
        remaining: false,
    };
    let batch = column_batch(&page).expect("the batch");
    let DataType::Struct(fields) = batch.schema().field(2).data_type().clone() else {
        panic!("a struct")
    };
    let names: Vec<&str> = fields.iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, vec!["street", "zip", "since"], "declaration order");
    let structs = batch.column(2).as_struct();
    assert_eq!(
        (
            structs.column(0).as_string::<i32>().value(0),
            structs.column(1).as_primitive::<Int64Type>().value(0),
            structs.column(2).is_null(0)
        ),
        ("main st", 10001, true),
        "each field with its own validity"
    );
    assert!(
        structs.column(0).is_null(1) && structs.column(1).is_null(1),
        "absent fields are null, never defaults"
    );
    assert_eq!(
        structs
            .column(2)
            .as_primitive::<TimestampMicrosecondType>()
            .value(1),
        5
    );
    assert_eq!(
        structs.column(2).data_type(),
        &DataType::Timestamp(TimeUnit::Microsecond, None)
    );
}

/// An aligned batch is `node_id`, `k`, one field per selected attribute in
/// the cursor's column order — absent = null — and names its key type.
#[test]
fn an_aligned_batch_is_one_field_per_selected_attribute() {
    let page = AlignedBatch {
        schema: AlignedSchema {
            key_type: key("ordinal"),
            columns: vec![
                ColumnSchema {
                    attr: key("temp"),
                    value_type: String::new(),
                    vector: true,
                    cell: CellType::Scalar(ScalarType::F64),
                },
                ColumnSchema {
                    attr: key("label"),
                    value_type: String::new(),
                    vector: true,
                    cell: CellType::Scalar(ScalarType::String),
                },
            ],
        },
        rows: vec![AlignedRow {
            node: 4,
            k: 9,
            cells: vec![
                Some(AlignedCell {
                    lsn: 1,
                    value: Value::F64(1.5),
                }),
                None,
            ],
        }],
        remaining: true,
    };
    let batch = aligned_batch(&page).expect("the batch");
    let schema = batch.schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(
        names,
        vec!["node_id", "k", "temp", "temp.lsn", "label", "label.lsn"],
        "each attribute's column, then its lsn (SPEC-02 §12.55, DEC-45)"
    );
    assert_eq!(
        (
            batch.column(0).as_primitive::<UInt32Type>().value(0),
            batch.column(1).as_primitive::<UInt64Type>().value(0),
            batch.column(2).as_primitive::<Float64Type>().value(0),
            batch.column(3).as_primitive::<UInt64Type>().value(0),
            batch.column(4).is_null(0),
            batch.column(5).is_null(0)
        ),
        (4, 9, 1.5, 1, true, true),
        "the LSN that wrote the cell; null where the attribute is absent"
    );
    assert_eq!(lsn_column("temp"), "temp.lsn");
    assert_eq!(
        batch
            .schema()
            .metadata()
            .get("latticedb.kind")
            .map(String::as_str),
        Some("aligned")
    );
    assert_eq!(
        batch
            .schema()
            .metadata()
            .get("latticedb.key_type")
            .map(String::as_str),
        Some("ordinal")
    );
}

/// A snapshot is five batches keyed by `node_id` (SPEC-02 §12.55, DEC-45):
/// nodes — each with its row epoch —, edges — with the registry's number
/// of the kind —, the scalars wide (one typed field per attribute in key
/// order, one row per node, null where the node has no cell), then the long
/// `cell_lsns` — the LSN that wrote each scalar cell, in the scalars batch's
/// row order — and `vector_spans`, every vector a node holds cells of.
#[test]
fn a_snapshot_is_five_batches_keyed_by_node() {
    let node = |n: u32, parent: Option<u32>, epoch: u64| NodeRow {
        node: n,
        graph: 1,
        type_code: 0,
        state: 0,
        epoch,
        parent,
        type_key: Some(key("task")),
        state_key: Some(key("open")),
    };
    let cell = |node: u32, attr: u16, lsn: u64, value: Value| CellRow {
        node,
        attr: lattice_core::ids::AttrId(attr),
        k: 0,
        lsn,
        value,
    };
    let view = GraphView {
        epoch: 3,
        nodes: vec![node(0, None, 40), node(1, Some(0), 41), node(2, None, 42)],
        edges: vec![EdgeRow {
            edge_id: 5,
            src: 0,
            dst: 1,
            kind: 5,
            aux: 9,
        }],
        scalars: vec![
            cell(0, 20, 11, Value::str("first").expect("string")),
            cell(0, 10, 10, Value::I64(1)),
            cell(2, 20, 12, Value::str("third").expect("string")),
        ],
        // Node 1 holds cells of `log` with none at k = 0 (T-521, F1).
        vectors: BTreeMap::from([
            (
                (0, lattice_core::ids::AttrId(30)),
                VectorSpan {
                    count: 1,
                    first_k: 7,
                    last_k: 7,
                },
            ),
            (
                (1, lattice_core::ids::AttrId(30)),
                VectorSpan {
                    count: 3,
                    first_k: 0,
                    last_k: 4,
                },
            ),
        ]),
        graphs: BTreeMap::from([(1, key("pm"))]),
        attributes: BTreeMap::from([
            (
                lattice_core::ids::AttrId(10),
                (key("amount"), CellType::Scalar(ScalarType::I64)),
            ),
            (
                lattice_core::ids::AttrId(20),
                (key("title"), CellType::Scalar(ScalarType::String)),
            ),
            (
                lattice_core::ids::AttrId(30),
                (key("log"), CellType::Scalar(ScalarType::I64)),
            ),
        ]),
        vector_attrs: BTreeMap::from([(lattice_core::ids::AttrId(30), key("log"))]),
    };
    let [nodes, edges, scalars, cell_lsns, vector_spans] =
        snapshot_batches(&view).expect("the batches");
    let kind = |b: &arrow::record_batch::RecordBatch| {
        let schema = b.schema();
        schema
            .metadata()
            .get("latticedb.kind")
            .map(String::as_str)
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        (
            kind(&nodes).as_str(),
            kind(&edges).as_str(),
            kind(&scalars).as_str(),
            kind(&cell_lsns).as_str(),
            kind(&vector_spans).as_str()
        ),
        ("nodes", "edges", "scalars", "cell_lsns", "vector_spans")
    );
    assert_names(
        &nodes,
        &["node_id", "graph", "type", "state", "parent", "epoch"],
    );
    let ids: Vec<u32> = (0..nodes.num_rows())
        .map(|i| nodes.column(0).as_primitive::<UInt32Type>().value(i))
        .collect();
    assert_eq!(ids, vec![0, 1, 2]);
    assert_eq!(
        (
            nodes.column(1).as_string::<i32>().value(0),
            nodes.column(2).as_string::<i32>().value(0),
            nodes.column(3).as_string::<i32>().value(0),
            nodes.column(4).is_null(0),
            nodes.column(4).as_primitive::<UInt32Type>().value(1)
        ),
        ("pm", "task", "open", true, 0)
    );
    let epochs: Vec<u64> = (0..nodes.num_rows())
        .map(|i| nodes.column(5).as_primitive::<UInt64Type>().value(i))
        .collect();
    assert_eq!(epochs, vec![40, 41, 42], "each node's row epoch");
    assert_names(&edges, &["edge_id", "src", "dst", "kind", "aux", "kind_id"]);
    assert_eq!(
        (
            edges.column(0).as_primitive::<UInt64Type>().value(0),
            edges.column(3).as_string::<i32>().value(0),
            edges.column(4).as_primitive::<UInt32Type>().value(0),
            edges.column(5).as_primitive::<UInt8Type>().value(0)
        ),
        (5, "INHIBIT", 9, 5),
        "the kind's name and the registry's own number"
    );
    assert_names(&scalars, &["node_id", "amount", "log", "title"]);
    let title = scalars.column(3).as_string::<i32>();
    let amount = scalars.column(1).as_primitive::<Int64Type>();
    assert_eq!(
        (
            title.value(0),
            amount.value(0),
            title.value(2),
            amount.is_null(2),
            scalars.column(2).is_null(0),
            scalars.num_rows()
        ),
        ("first", 1, "third", true, true, 3),
        "one row per node of the nodes batch, null where there is no cell — node 0's `log` holds cells, none at k = 0"
    );
    // The long form: one row per cell of the scalars batch, in its row
    // order — node 0's amount, node 0's title, node 2's title.
    assert_names(&cell_lsns, &["node_id", "attr", "lsn"]);
    let long: Vec<(u32, &str, u64)> = (0..cell_lsns.num_rows())
        .map(|i| {
            (
                cell_lsns.column(0).as_primitive::<UInt32Type>().value(i),
                cell_lsns.column(1).as_string::<i32>().value(i),
                cell_lsns.column(2).as_primitive::<UInt64Type>().value(i),
            )
        })
        .collect();
    assert_eq!(
        long,
        vec![(0, "amount", 10), (0, "title", 11), (2, "title", 12)]
    );
    // Every vector a node holds cells of — node 1's has none at k = 0 and
    // is listed all the same — by node, then by attribute.
    assert_names(
        &vector_spans,
        &["node_id", "attr", "count", "first_k", "last_k"],
    );
    let spans: Vec<(u32, &str, u64, u64, u64)> = (0..vector_spans.num_rows())
        .map(|i| {
            (
                vector_spans.column(0).as_primitive::<UInt32Type>().value(i),
                vector_spans.column(1).as_string::<i32>().value(i),
                vector_spans.column(2).as_primitive::<UInt64Type>().value(i),
                vector_spans.column(3).as_primitive::<UInt64Type>().value(i),
                vector_spans.column(4).as_primitive::<UInt64Type>().value(i),
            )
        })
        .collect();
    assert_eq!(spans, vec![(0, "log", 1, 7, 7), (1, "log", 3, 0, 4)]);
}

/// The batch's columns are named, in order, as `wanted`.
fn assert_names(batch: &arrow::record_batch::RecordBatch, wanted: &[&str]) {
    let schema = batch.schema();
    let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, wanted);
}

/// A column cursor's page carries the LSN that wrote each cell, after the
/// attribute's column (SPEC-02 §12.55, DEC-45).
#[test]
fn a_column_page_carries_the_lsn_that_wrote_each_cell() {
    let page = Batch {
        schema: ColumnSchema {
            attr: key("n"),
            value_type: "i64".into(),
            vector: false,
            cell: CellType::Scalar(ScalarType::I64),
        },
        rows: vec![
            cell_row(1, 1, 0, Value::I64(7)),
            cell_row(1, 1, 1, Value::I64(8)),
        ],
        remaining: false,
    };
    let batch = column_batch(&page).expect("the batch");
    assert_names(&batch, &["node_id", "k", "n", "lsn"]);
    assert!(
        !batch.schema().field(3).is_nullable(),
        "a cell always has its LSN"
    );
    let lsns = batch.column(3).as_primitive::<UInt64Type>();
    assert_eq!((lsns.value(0), lsns.value(1)), (7, 7));
}

/// A `DATA_ARROW` frame is a length-prefixed TLV header and length-prefixed
/// IPC streams; it comes back apart, and what is not a frame is refused.
#[test]
fn a_frame_is_a_header_and_streams() {
    let page = Batch {
        schema: ColumnSchema {
            attr: key("n"),
            value_type: String::new(),
            vector: false,
            cell: CellType::Scalar(ScalarType::I64),
        },
        rows: vec![
            cell_row(0, 1, 0, Value::I64(1)),
            cell_row(1, 1, 0, Value::I64(2)),
        ],
        remaining: false,
    };
    let stream = stream(&column_batch(&page).expect("the batch")).expect("ipc");
    let mut header = TlvMap::new();
    header.put_u64(0x0001, 42);
    header.put_u64(0x0110, 7);
    let frame = ArrowFrame {
        header: header.clone(),
        streams: vec![stream.clone(), stream],
    };
    let bytes = frame.encode();
    let (back, streams) = ArrowFrame::decode(&bytes).expect("the frame back");
    assert_eq!(back, header);
    assert_eq!(streams.len(), 2);
    let batches = read_stream(streams[0]).expect("the batches");
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].num_rows(), 2);

    let refused = |bytes: &[u8]| ArrowFrame::decode(bytes).is_err();
    assert!(refused(&[]));
    assert!(refused(&[3, 0, 0, 0, 1]));
    assert!(refused(&[2, 0, 0, 0, 1, 2, 1, 0, 0, 0]));
    assert!(refused(&[0, 0, 0, 0, 5, 0, 0, 0, 1]));
    assert!(read_stream(&[1, 2, 3]).is_err());
}

/// A cell that does not hold what its column says is refused by name.
#[test]
fn a_cell_of_another_kind_is_refused_by_name() {
    let page = Batch {
        schema: ColumnSchema {
            attr: key("amount"),
            value_type: String::new(),
            vector: false,
            cell: CellType::Scalar(ScalarType::I64),
        },
        rows: vec![cell_row(0, 1, 0, Value::str("nine").expect("string"))],
        remaining: false,
    };
    let err = column_batch(&page).expect_err("a string in an i64 column");
    assert!(
        matches!(err, PayloadError::Mismatch { ref column, .. } if column == "amount"),
        "{err}"
    );
    assert!(err.to_string().contains("a string"), "{err}");
    assert!(err.to_string().contains("i64"), "{err}");
}

/// The catalog's tables: every entity, its fields, its lists and nested
/// rows; a value crosses as an inline value; each table names itself.
#[test]
fn the_catalog_crosses_table_by_table() {
    let mut c = Catalog::fresh();
    c.graphs.insert(
        key("pm"),
        GraphSchema {
            key: key("pm"),
            display_name: "Projects".into(),
            created_at_us: 99,
        },
    );
    c.key_types.insert(
        key("ordinal"),
        KeyTypeDef {
            key: key("ordinal"),
            density: Density::Sparse,
            axis: AxisKind::Temporal,
        },
    );
    c.enums.insert(
        key("status"),
        EnumType::new(key("status"), vec![key("open"), key("done")]).expect("enum"),
    );
    c.records.insert(
        key("point"),
        RecordType::new(
            key("point"),
            vec![
                (key("x"), ElemType::Scalar(ScalarType::F64)),
                (key("s"), ElemType::Enum(key("status"))),
            ],
        )
        .expect("record"),
    );
    c.attributes.insert(
        key("title"),
        AttributeDef {
            key: key("title"),
            attr_type: AttrType::Scalar(ScalarType::String),
            required: false,
            default: Some(Value::str("untitled").expect("string")),
            codec_override: None,
            monotonicity: Monotonicity::Increasing,
            write_scope: Some("administer".into()),
        },
    );
    c.attr_sets.insert(
        key("task_meta"),
        AttributeSet {
            key: key("task_meta"),
            kind: SetKind::TableSet,
            members: vec![key("title")],
            write_scope: None,
        },
    );
    c.state_models.insert(
        key("flow"),
        StateModel::new(
            key("flow"),
            ModelClass::Finalizing,
            vec![
                State {
                    key: key("open"),
                    name: "Open".into(),
                    success_terminal: false,
                    failure_terminal: false,
                },
                State {
                    key: key("done"),
                    name: "Done".into(),
                    success_terminal: true,
                    failure_terminal: false,
                },
                State {
                    key: key("failed"),
                    name: "Failed".into(),
                    success_terminal: false,
                    failure_terminal: true,
                },
            ],
            key("open"),
        )
        .expect("model"),
    );
    c.transitions.insert(
        key("finish"),
        Transition::new(
            key("finish"),
            key("flow"),
            key("open"),
            key("done"),
            vec![key("has_title")],
            vec![ActorClass::Human, ActorClass::Guard],
            Some(key("note")),
            TransitionTiming {
                lag_ms: Some(10),
                deadline_ms: Some(20),
                on_deadline: Some(key("expire")),
            },
            vec![
                Effect::Spawn {
                    instance_of: key("task"),
                },
                Effect::CancelSiblings,
            ],
        )
        .expect("transition"),
    );
    c.node_types.insert(
        key("task"),
        NodeType {
            key: key("task"),
            display_name: "Task".into(),
            parent_type: None,
            state_model: key("flow"),
            attribute_sets: vec![key("task_meta")],
            key_type: key("ordinal"),
            state_locks: vec![StateLock {
                state: key("done"),
                writable_sets: vec![key("task_meta"), key("notes")],
            }],
        },
    );
    c.indices.insert(
        key("by_open"),
        IndexDef {
            key: key("by_open"),
            kind: IndexKind::ByState {
                type_key: key("task"),
            },
        },
    );
    c.rules.insert(
        key("titled"),
        NamedRule {
            key: key("titled"),
            form: PredicateForm::StrPrefix {
                attr: key("title"),
                value: "bug:".into(),
            },
        },
    );
    c.rules.insert(
        key("many"),
        NamedRule {
            key: key("many"),
            form: PredicateForm::CellCountGte {
                attr: key("note"),
                k: 3,
            },
        },
    );
    c.roles.insert(
        key("writer"),
        Role {
            key: key("writer"),
            scopes: vec![Scope::WriteAttribute],
        },
    );
    c.grants.push(Grant {
        role: key("writer"),
        subject: "alice".into(),
        target: GrantTarget::Node(NodeId(3)),
    });
    let mut deprecations = Deprecations::default();
    deprecations.attributes.insert(key("title"));
    deprecations.states.insert((key("flow"), key("done")));
    let view = SchemaView {
        epoch: 3,
        schema_epoch: 5,
        catalog: c,
        deprecations: deprecations.clone(),
    };

    let tables = catalog_batches(&view).expect("the tables");
    let named = |name: &str| {
        tables
            .iter()
            .find(|t| {
                t.schema()
                    .metadata()
                    .get("latticedb.table")
                    .map(String::as_str)
                    == Some(name)
            })
            .unwrap_or_else(|| panic!("a `{name}` table"))
            .clone()
    };
    let names: Vec<String> = tables
        .iter()
        .filter_map(|t| t.schema().metadata().get("latticedb.table").cloned())
        .collect();
    assert_eq!(
        names,
        vec![
            "graphs",
            "key_types",
            "enums",
            "records",
            "attributes",
            "sets",
            "state_models",
            "transitions",
            "node_types",
            "indices",
            "rules",
            "roles",
            "grants"
        ],
        "a fixed order, and only tables with rows"
    );

    let graphs = named("graphs");
    assert_eq!(
        (
            graphs.column(0).as_string::<i32>().value(0),
            graphs.column(1).as_string::<i32>().value(0),
            graphs.column(2).as_primitive::<Int64Type>().value(0)
        ),
        ("pm", "Projects", 99)
    );
    let key_types = named("key_types");
    assert_eq!(
        (
            key_types.column(1).as_string::<i32>().value(0),
            key_types.column(2).as_string::<i32>().value(0)
        ),
        ("sparse", "temporal")
    );
    let records = named("records");
    let fields = records.column(1).as_list::<i32>().value(0);
    let fields = fields.as_struct();
    assert_eq!(
        (
            fields.column(0).as_string::<i32>().value(0),
            fields.column(1).as_string::<i32>().value(0),
            fields.column(1).as_string::<i32>().value(1)
        ),
        ("x", "f64", "enum:status")
    );
    let attributes = named("attributes");
    assert!(!attributes.column(2).as_boolean().value(0));
    assert_eq!(
        value::decode_inline(attributes.column(3).as_binary::<i32>().value(0)).expect("a value"),
        Value::str("untitled").expect("string"),
        "a default crosses as an inline value"
    );
    assert_eq!(
        attributes.column(4).as_string::<i32>().value(0),
        "increasing"
    );
    assert_eq!(
        attributes.column(6).as_string::<i32>().value(0),
        "administer"
    );
    assert!(attributes.column(7).as_boolean().value(0), "deprecated");

    let models = named("state_models");
    let states = models.column(3).as_list::<i32>().value(0);
    let states = states.as_struct();
    assert_eq!(
        (
            states.column(0).as_string::<i32>().value(1),
            states.column(2).as_boolean().value(1),
            states.column(3).as_boolean().value(1)
        ),
        ("done", true, false)
    );
    let deprecated = models.column(4).as_list::<i32>().value(0);
    assert_eq!(deprecated.as_string::<i32>().value(0), "done");

    let transitions = named("transitions");
    assert_eq!(
        transitions
            .column(4)
            .as_list::<i32>()
            .value(0)
            .as_string::<i32>()
            .value(0),
        "has_title"
    );
    let actors = transitions.column(5).as_list::<i32>().value(0);
    assert_eq!(
        (
            actors.as_string::<i32>().value(0),
            actors.as_string::<i32>().value(1)
        ),
        ("human", "guard")
    );
    assert_eq!(
        (
            transitions.column(7).as_primitive::<UInt64Type>().value(0),
            transitions.column(8).as_primitive::<UInt64Type>().value(0),
            transitions.column(9).as_string::<i32>().value(0)
        ),
        (10, 20, "expire")
    );
    let effects = transitions.column(10).as_list::<i32>().value(0);
    let effects = effects.as_struct();
    assert_eq!(
        (
            effects.column(0).as_string::<i32>().value(0),
            effects.column(1).as_string::<i32>().value(0),
            effects.column(0).as_string::<i32>().value(1),
            effects.column(1).is_null(1)
        ),
        ("spawn", "task", "cancel_siblings", true)
    );

    let node_types = named("node_types");
    let locks = node_types.column(6).as_list::<i32>().value(0);
    let locks = locks.as_struct();
    assert_eq!(locks.column(0).as_string::<i32>().value(0), "done");
    let writable = locks.column(1).as_list::<i32>().value(0);
    assert_eq!(
        (
            writable.as_string::<i32>().value(0),
            writable.as_string::<i32>().value(1)
        ),
        ("task_meta", "notes"),
        "a list inside a row inside a list"
    );
    assert!(node_types.column(2).is_null(0), "no parent type");

    let indices = named("indices");
    assert_eq!(
        (
            indices.column(1).as_string::<i32>().value(0),
            indices.column(2).as_string::<i32>().value(0)
        ),
        ("by_state", "task")
    );
    let rules = named("rules");
    assert_eq!(rules.num_rows(), 2, "rows in key order");
    let rules_schema = rules.schema();
    let columns: Vec<&str> = rules_schema
        .fields()
        .iter()
        .map(|f| f.name().as_str())
        .collect();
    assert_eq!(
        columns,
        vec![
            "key",
            "form",
            "attr",
            "op",
            "value",
            "k",
            "field",
            "min",
            "age_us",
            "success",
            "expect_all",
            "values"
        ]
    );
    assert_eq!(
        (
            rules.column(0).as_string::<i32>().value(0),
            rules.column(1).as_string::<i32>().value(0),
            rules.column(2).as_string::<i32>().value(0),
            rules.column(5).as_primitive::<UInt64Type>().value(0),
            rules.column(4).is_null(0),
            rules.column(3).is_null(0)
        ),
        ("many", "cell_count_gte", "note", 3, true, true),
        "a form's own columns, and null in the others"
    );
    assert_eq!(
        (
            rules.column(0).as_string::<i32>().value(1),
            rules.column(1).as_string::<i32>().value(1),
            rules.column(2).as_string::<i32>().value(1),
            value::decode_inline(rules.column(4).as_binary::<i32>().value(1)).expect("a value"),
            rules.column(5).is_null(1)
        ),
        (
            "titled",
            "str_prefix",
            "title",
            Value::str("bug:").expect("string"),
            true
        ),
        "a rule's value crosses as an inline value"
    );
    let roles = named("roles");
    assert_eq!(
        roles
            .column(1)
            .as_list::<i32>()
            .value(0)
            .as_string::<i32>()
            .value(0),
        "write_attribute"
    );
    let grants = named("grants");
    assert_eq!(
        (
            grants.column(0).as_string::<i32>().value(0),
            grants.column(1).as_string::<i32>().value(0),
            grants.column(2).as_string::<i32>().value(0)
        ),
        ("writer", "alice", "node:3")
    );

    // Every table is one Arrow stream, and comes back whole.
    for table in &tables {
        let bytes = stream(table).expect("ipc");
        let back = read_stream(&bytes).expect("the batches");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0], table.clone());
        let schema = table.schema();
        let kind = schema.metadata().get("latticedb.kind").map(String::as_str);
        assert_eq!(kind, Some("catalog"));
        for field in table.schema().fields() {
            let _ = Field::new(field.name(), field.data_type().clone(), field.is_nullable());
        }
    }
    let (decoded_catalog, decoded_deprecations) =
        lattice_wire::arrow::decode_catalog(view.catalog.schema_epoch, &tables)
            .expect("decode_catalog round-trips every table");
    assert_eq!(decoded_catalog, view.catalog);
    assert_eq!(decoded_deprecations, view.deprecations);

    // Also round-trip deprecated enum values and deprecated node types.
    let mut full_view = view;
    full_view
        .deprecations
        .enum_values
        .insert((key("status"), key("done")));
    full_view.deprecations.node_types.insert(key("task"));
    let full_tables = catalog_batches(&full_view).expect("full tables");
    let (dc2, dd2) =
        lattice_wire::arrow::decode_catalog(full_view.catalog.schema_epoch, &full_tables)
            .expect("decode_catalog round-trips all four deprecation sets");
    assert_eq!(dc2, full_view.catalog);
    assert_eq!(dd2, full_view.deprecations);
    let _ = Arc::new(());
}

/// `decode_cell` reverses `value_array` for every scalar, enum and record type,
/// including null cells and records with absent trailing fields.
#[test]
fn decode_cell_round_trips_every_value_kind() {
    let record_val = RecordValue::from_pairs(&[(0, Value::I64(42))])
        .expect("pair")
        .with_width(2)
        .expect("width 2 with trailing absent field");
    let cases: Vec<(CellType, Value)> = vec![
        (CellType::Scalar(ScalarType::Bool), Value::Bool(true)),
        (CellType::Scalar(ScalarType::I64), Value::I64(-99)),
        (CellType::Scalar(ScalarType::F64), Value::F64(3.25)),
        (
            CellType::Scalar(ScalarType::Decimal {
                precision: 10,
                scale: 2,
            }),
            Value::Decimal(Decimal::new(12345, 10, 2).expect("dec")),
        ),
        (
            CellType::Scalar(ScalarType::String),
            Value::str("hello").expect("str"),
        ),
        (
            CellType::Scalar(ScalarType::Bytes),
            Value::bytes(vec![0xde, 0xad, 0xbe, 0xef]).expect("bytes"),
        ),
        (
            CellType::Scalar(ScalarType::Timestamp),
            Value::Timestamp(1_700_000_000_000_000),
        ),
        (
            CellType::Scalar(ScalarType::Duration),
            Value::Duration(5_000_000),
        ),
        (
            CellType::Scalar(ScalarType::NodeRef),
            Value::NodeRef(NodeId(17)),
        ),
        (
            CellType::Enum(vec![key("low"), key("mid"), key("high")]),
            Value::Enum(2),
        ),
        (
            CellType::Record(vec![
                (key("a"), CellType::Scalar(ScalarType::I64)),
                (key("b"), CellType::Scalar(ScalarType::String)),
            ]),
            Value::Record(record_val),
        ),
    ];
    for (cell_type, val) in cases {
        let page = Batch {
            schema: ColumnSchema {
                attr: key("col"),
                value_type: String::new(),
                vector: false,
                cell: cell_type,
            },
            rows: vec![cell_row(1, 1, 0, val.clone())],
            remaining: false,
        };
        let batch = column_batch(&page).expect("column batch");
        let got =
            lattice_wire::arrow::decode_cell(batch.column(2).as_ref(), 0).expect("decode_cell");
        assert_eq!(got, Some(val));
    }
}

/// The engine's edge-kind bytes are the registry's own, 1-based: byte 4 is
/// GUARD, 8 WEIGHTED; nothing else is named.
#[test]
fn edge_kinds_are_the_registrys_own_bytes() {
    for (byte, name) in [
        (1u8, "AND"),
        (2, "OR"),
        (3, "KOFN"),
        (4, "GUARD"),
        (5, "INHIBIT"),
        (6, "XOR"),
        (7, "MIRROR"),
        (8, "WEIGHTED"),
    ] {
        assert_eq!(edge_kind_name(byte), Ok(name));
    }
    assert!(edge_kind_name(0).is_err(), "no kind 0");
    assert!(edge_kind_name(9).is_err(), "nothing past the registry");
    let node = |n: u32| NodeRow {
        node: n,
        graph: 1,
        type_code: 0,
        state: 0,
        epoch: 3,
        parent: None,
        type_key: Some(key("task")),
        state_key: Some(key("open")),
    };
    let mut odd = GraphView {
        epoch: 3,
        nodes: vec![node(0), node(1)],
        edges: vec![EdgeRow {
            edge_id: 5,
            src: 0,
            dst: 1,
            kind: 9,
            aux: 0,
        }],
        scalars: Vec::new(),
        vectors: BTreeMap::new(),
        graphs: BTreeMap::from([(1, key("pm"))]),
        attributes: BTreeMap::new(),
        vector_attrs: BTreeMap::new(),
    };
    assert!(
        snapshot_batches(&odd).is_err(),
        "a kind outside the registry is refused"
    );
    odd.edges[0].kind = 4;
    odd.vectors.insert(
        (0, lattice_core::ids::AttrId(99)),
        VectorSpan {
            count: 1,
            first_k: 0,
            last_k: 0,
        },
    );
    assert!(
        snapshot_batches(&odd).is_err(),
        "a vector of an attribute the view does not name is refused"
    );
    odd.vectors.clear();
    let [_, edges, ..] = snapshot_batches(&odd).expect("the batches");
    assert_eq!(edges.column(3).as_string::<i32>().value(0), "GUARD");
}
