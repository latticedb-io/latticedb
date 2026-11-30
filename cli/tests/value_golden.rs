//! The CLI's value literals, pinned (SPEC-02 §12.16; BACKLOG SQ-55). Every
//! literal parses to the cell it names, everything rendered parses back, and
//! every wrong literal says what is wrong — in its type's terms.

use lattice_core::value::Value;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::{AttrType, ElemType, EnumType, RecordType, ScalarType};
use lattice_schema::key::Key;
use latticedb_cli::syntax::split_line;
use latticedb_cli::value::{parse, render, to_json};

fn key(s: &str) -> Key {
    Key::parse(s).expect("key")
}

fn catalog() -> Catalog {
    let mut catalog = Catalog::fresh();
    catalog.enums.insert(
        key("prio"),
        EnumType::new(key("prio"), vec![key("low"), key("high")]).expect("enum"),
    );
    catalog.records.insert(
        key("evidence"),
        RecordType::new(
            key("evidence"),
            vec![
                (key("amount"), ElemType::Scalar(ScalarType::I64)),
                (key("note"), ElemType::Scalar(ScalarType::String)),
                (key("level"), ElemType::Enum(key("prio"))),
            ],
        )
        .expect("record"),
    );
    catalog
}

fn scalar(t: ScalarType) -> AttrType {
    AttrType::Scalar(t)
}

/// Parse, render, tokenize the rendering, parse again: the same cell.
fn roundtrip(literal: &str, ty: &AttrType, catalog: &Catalog) -> Value {
    let value = parse(literal, ty, catalog).unwrap_or_else(|e| panic!("{literal:?}: {e}"));
    let printed = render(&value, Some(ty), catalog);
    let words = split_line(1, &printed).expect("renders as one word");
    assert_eq!(words.len(), 1, "{printed:?} is one word");
    let again = parse(&words[0], ty, catalog).unwrap_or_else(|e| panic!("{printed:?}: {e}"));
    assert_eq!(again, value, "{literal:?} → {printed:?}");
    value
}

#[test]
fn every_scalar_literal_parses_and_renders_back() {
    let catalog = catalog();
    let dec = scalar(ScalarType::Decimal {
        precision: 10,
        scale: 2,
    });
    let ts = scalar(ScalarType::Timestamp);
    let dur = scalar(ScalarType::Duration);

    assert_eq!(
        roundtrip("true", &scalar(ScalarType::Bool), &catalog),
        Value::Bool(true)
    );
    assert_eq!(
        roundtrip("-42", &scalar(ScalarType::I64), &catalog),
        Value::I64(-42)
    );
    assert_eq!(
        roundtrip("1.5", &scalar(ScalarType::F64), &catalog),
        Value::F64(1.5)
    );
    assert_eq!(
        parse("1e3", &scalar(ScalarType::F64), &catalog).expect("float syntax"),
        Value::F64(1000.0)
    );
    assert_eq!(roundtrip("12.34", &dec, &catalog).decimal_unscaled(), 1234);
    assert_eq!(roundtrip("-0.05", &dec, &catalog).decimal_unscaled(), -5);
    assert_eq!(
        render(
            &parse("5", &dec, &catalog).expect("dec"),
            Some(&dec),
            &catalog
        ),
        "5.00",
        "a decimal renders at its scale"
    );
    assert_eq!(
        roundtrip("2023-11-14T22:13:20Z", &ts, &catalog),
        Value::Timestamp(1_700_000_000_000_000)
    );
    assert_eq!(
        roundtrip("2023-11-14T22:13:20.123456Z", &ts, &catalog),
        Value::Timestamp(1_700_000_000_123_456)
    );
    assert_eq!(
        parse("2023-11-14T23:13:20+01:00", &ts, &catalog).expect("offset"),
        Value::Timestamp(1_700_000_000_000_000),
        "an offset names the same instant"
    );
    assert_eq!(
        roundtrip("1h30m", &dur, &catalog),
        Value::Duration(5_400_000_000)
    );
    assert_eq!(roundtrip("300ms", &dur, &catalog), Value::Duration(300_000));
    assert_eq!(
        roundtrip("1500", &dur, &catalog),
        Value::Duration(1500),
        "a bare integer is µs"
    );
    assert_eq!(
        roundtrip("node:7", &scalar(ScalarType::NodeRef), &catalog),
        Value::NodeRef(lattice_core::ids::NodeId(7))
    );
    assert_eq!(
        roundtrip("0x00ff10", &scalar(ScalarType::Bytes), &catalog),
        Value::bytes(vec![0, 255, 16]).expect("bytes")
    );
}

trait Unscaled {
    fn decimal_unscaled(&self) -> i128;
}
impl Unscaled for Value {
    fn decimal_unscaled(&self) -> i128 {
        match self {
            Value::Decimal(d) => d.unscaled,
            other => panic!("expected a decimal, got {other:?}"),
        }
    }
}

#[test]
fn a_string_renders_as_the_word_that_is_it() {
    let catalog = catalog();
    let text = scalar(ScalarType::String);
    assert_eq!(
        roundtrip("plain", &text, &catalog),
        Value::str("plain").expect("str")
    );
    for tricky in ["say \"hi\"", "back\\slash", "line\nbreak\ttab\r"] {
        let value = Value::str(tricky).expect("str");
        let printed = render(&value, Some(&text), &catalog);
        let words = split_line(1, &printed).expect("one word");
        assert_eq!(words.len(), 1, "{printed:?}");
        assert_eq!(
            parse(&words[0], &text, &catalog).expect("parses back"),
            value,
            "{printed:?}"
        );
    }
    assert_eq!(
        render(&Value::str("").expect(""), Some(&text), &catalog),
        "\"\""
    );
}

#[test]
fn decimals_keep_their_scale_and_precision() {
    let catalog = catalog();
    let dec = scalar(ScalarType::Decimal {
        precision: 4,
        scale: 2,
    });
    let err = parse("12.345", &dec, &catalog).unwrap_err();
    assert_eq!(
        err.to_string(),
        "`12.345` is not a decimal(4, 2): more than 2 fractional digits"
    );
    let err = parse("123.45", &dec, &catalog).unwrap_err().to_string();
    assert!(err.starts_with("`123.45` is not a decimal: "), "{err}");
    assert_eq!(
        parse(".5", &dec, &catalog)
            .expect("leading dot")
            .decimal_unscaled(),
        50
    );
    assert_eq!(
        parse("5.", &dec, &catalog)
            .expect("trailing dot")
            .decimal_unscaled(),
        500
    );
    assert!(parse("1,5", &dec, &catalog).is_err());
    assert!(parse("abc", &dec, &catalog).is_err());
    let whole = scalar(ScalarType::Decimal {
        precision: 9,
        scale: 0,
    });
    assert_eq!(roundtrip("-7", &whole, &catalog).decimal_unscaled(), -7);
}

#[test]
fn enum_literals_resolve_through_the_type() {
    let catalog = catalog();
    let prio = AttrType::Enum(key("prio"));
    assert_eq!(roundtrip("high", &prio, &catalog), Value::Enum(1));
    let err = parse("nope", &prio, &catalog).unwrap_err();
    assert_eq!(
        err.to_string(),
        "`nope` is not a value of enum `prio`: known values: low, high"
    );
    assert_eq!(
        render(&Value::Enum(1), None, &catalog),
        "1",
        "without the type an enum is its index"
    );
    assert_eq!(
        to_json(&Value::Enum(1), Some(&prio), &catalog),
        serde_json::json!("high")
    );
    assert_eq!(
        to_json(&Value::Enum(1), None, &catalog),
        serde_json::json!(1)
    );
}

#[test]
fn record_literals_are_inline_tables() {
    let catalog = catalog();
    let evidence = AttrType::Record(key("evidence"));
    let value = roundtrip("{ amount = 7, level = high }", &evidence, &catalog);
    let Value::Record(record) = &value else {
        panic!("expected a record");
    };
    assert_eq!(record.get(0), Some(&Value::I64(7)));
    assert_eq!(record.get(1), None, "an omitted field is absent");
    assert_eq!(record.get(2), Some(&Value::Enum(1)));
    assert_eq!(
        render(&value, Some(&evidence), &catalog),
        "\"{amount = 7, level = high}\""
    );

    let with_text = roundtrip(
        "{ note = \"a, comma and } brace\", amount = -1 }",
        &evidence,
        &catalog,
    );
    let Value::Record(record) = &with_text else {
        panic!("expected a record");
    };
    assert_eq!(
        record.get(1),
        Some(&Value::str("a, comma and } brace").expect("str")),
        "commas and braces inside a string do not split the table"
    );
    assert_eq!(
        render(&with_text, Some(&evidence), &catalog),
        "\"{amount = -1, note = \\\"a, comma and } brace\\\"}\"",
        "fields render in declaration order, as one quoted word"
    );

    let err = parse("{ colour = 1 }", &evidence, &catalog).unwrap_err();
    assert_eq!(
        err.to_string(),
        "`colour` is not a field of record `evidence`: declared fields: amount, note, level"
    );
    assert!(parse("{ amount }", &evidence, &catalog).is_err());
    assert!(
        parse("amount = 1", &evidence, &catalog).is_err(),
        "braces are required"
    );
    assert_eq!(
        to_json(&value, Some(&evidence), &catalog),
        serde_json::json!({"amount": 7, "level": "high"})
    );
}

#[test]
fn vector_elements_parse_by_their_element_type() {
    let catalog = catalog();
    let logs = AttrType::Vector {
        elem: ElemType::Scalar(ScalarType::I64),
    };
    assert_eq!(parse("5", &logs, &catalog).expect("elem"), Value::I64(5));
    assert!(parse("five", &logs, &catalog).is_err());
}

#[test]
fn json_shapes_follow_the_read_shapes() {
    let catalog = catalog();
    let text = scalar(ScalarType::String);
    let bytes = scalar(ScalarType::Bytes);
    let dec = scalar(ScalarType::Decimal {
        precision: 10,
        scale: 3,
    });
    let ts = scalar(ScalarType::Timestamp);
    let dur = scalar(ScalarType::Duration);
    let node = scalar(ScalarType::NodeRef);
    assert_eq!(
        to_json(&Value::I64(-1), None, &catalog),
        serde_json::json!(-1)
    );
    assert_eq!(
        to_json(&Value::F64(1.5), None, &catalog),
        serde_json::json!(1.5)
    );
    assert_eq!(
        to_json(&Value::F64(f64::NAN), None, &catalog),
        serde_json::Value::Null,
        "JSON has no NaN"
    );
    assert_eq!(
        to_json(
            &parse("0x00ff", &bytes, &catalog).expect("bytes"),
            Some(&bytes),
            &catalog
        ),
        serde_json::json!("0x00ff")
    );
    assert_eq!(
        to_json(
            &parse("1.5", &dec, &catalog).expect("dec"),
            Some(&dec),
            &catalog
        ),
        serde_json::json!("1.500")
    );
    assert_eq!(
        to_json(
            &parse("1970-01-01T00:00:01Z", &ts, &catalog).expect("ts"),
            Some(&ts),
            &catalog
        ),
        serde_json::json!(1_000_000)
    );
    assert_eq!(
        to_json(
            &parse("3s", &dur, &catalog).expect("dur"),
            Some(&dur),
            &catalog
        ),
        serde_json::json!(3_000_000)
    );
    assert_eq!(
        to_json(
            &parse("node:9", &node, &catalog).expect("node"),
            Some(&node),
            &catalog
        ),
        serde_json::json!(9)
    );
    assert_eq!(
        to_json(&Value::str("x").expect(""), Some(&text), &catalog),
        serde_json::json!("x")
    );
}

#[test]
fn timestamps_are_exact_microseconds() {
    let catalog = catalog();
    let ts = scalar(ScalarType::Timestamp);
    for (text, micros) in [
        ("1970-01-01T00:00:00Z", 0),
        ("2000-02-29T12:00:00Z", 951_825_600_000_000),
        ("2024-01-01T00:00:00-05:00", 1_704_085_200_000_000),
        ("2024-01-01T05:00:00Z", 1_704_085_200_000_000),
        ("1969-12-31T23:59:59Z", -1_000_000),
        ("2023-11-14T22:13:20.5Z", 1_700_000_000_500_000),
    ] {
        assert_eq!(
            parse(text, &ts, &catalog).expect(text),
            Value::Timestamp(micros),
            "{text}"
        );
    }
    assert_eq!(
        render(&Value::Timestamp(951_825_600_000_000), None, &catalog),
        "2000-02-29T12:00:00Z"
    );
    assert_eq!(
        render(&Value::Timestamp(1_700_000_000_500_000), None, &catalog),
        "2023-11-14T22:13:20.5Z",
        "a fraction prints trimmed"
    );
    assert_eq!(
        render(&Value::Timestamp(1), None, &catalog),
        "1970-01-01T00:00:00.000001Z"
    );
}

#[test]
fn durations_render_in_whole_units() {
    let catalog = catalog();
    let dur = scalar(ScalarType::Duration);
    for (text, rendered) in [
        ("1h30m", "1h30m"),
        ("90m", "1h30m"),
        ("3600000000", "1h"),
        ("0", "0us"),
        ("1001", "1ms1us"),
        ("-90000000", "-1m30s"),
    ] {
        let value = parse(text, &dur, &catalog).expect(text);
        assert_eq!(render(&value, Some(&dur), &catalog), rendered, "{text}");
    }
    assert_eq!(
        parse("5x", &dur, &catalog).unwrap_err().to_string(),
        "`5x` is not a duration: units are h, m, s, ms, us"
    );
    assert_eq!(
        parse("h", &dur, &catalog).unwrap_err().to_string(),
        "`h` is not a duration: a number before every unit"
    );
}

#[test]
fn a_wrong_literal_names_its_type() {
    let catalog = catalog();
    let cases = [
        (
            "maybe",
            scalar(ScalarType::Bool),
            "`maybe` is not a bool: true or false",
        ),
        (
            "abc",
            scalar(ScalarType::I64),
            "`abc` is not an i64: a decimal integer",
        ),
        (
            "1.5",
            scalar(ScalarType::I64),
            "`1.5` is not an i64: a decimal integer",
        ),
        (
            "x",
            scalar(ScalarType::F64),
            "`x` is not an f64: float syntax",
        ),
        (
            "0x1",
            scalar(ScalarType::Bytes),
            "`0x1` is not bytes: an even number of hex digits",
        ),
        (
            "ff",
            scalar(ScalarType::Bytes),
            "`ff` is not bytes: `0x` followed by hex digits",
        ),
        (
            "7",
            scalar(ScalarType::NodeRef),
            "`7` is not a node_ref: node:<id>",
        ),
        (
            "node:x",
            scalar(ScalarType::NodeRef),
            "`node:x` is not a node_ref: node:<id> with a u32 id",
        ),
        (
            "2023-13-01T00:00:00Z",
            scalar(ScalarType::Timestamp),
            "`2023-13-01T00:00:00Z` is not an RFC 3339 timestamp: a date part is out of range",
        ),
        (
            "yesterday",
            scalar(ScalarType::Timestamp),
            "`yesterday` is not an RFC 3339 timestamp: YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]",
        ),
        (
            "2023-11-14T22:13:20+25:00",
            scalar(ScalarType::Timestamp),
            "`2023-11-14T22:13:20+25:00` is not an RFC 3339 timestamp: a zone offset out of range",
        ),
    ];
    for (literal, ty, want) in cases {
        let err = parse(literal, &ty, &catalog).unwrap_err().to_string();
        assert_eq!(err, want);
    }
}
