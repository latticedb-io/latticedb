//! The inline value codec (SPEC-02 §12.22, §12.32): `[type byte][bytes]`,
//! little-endian — ONE codec for the wire crate and the listener. The type
//! bytes are the registry's:
//!
//! | byte | value | bytes |
//! |---|---|---|
//! | `1` | bool | one (`0` false, anything else true) |
//! | `2` | i64 | eight |
//! | `3` | f64 | eight |
//! | `4` | decimal(p, s) | `u8 p`, `u8 s`, then the i128 unscaled value |
//! | `5` | string | utf8, the rest of the value |
//! | `6` | timestamp | i64, microseconds since the Unix epoch, UTC |
//! | `7` | duration | i64, microseconds |
//! | `8` | bytes | raw, the rest of the value |
//! | `9` | node_ref | `u32` |
//! | `10` | enum | `u8`: the index into the enum type's values in declaration order — the attribute's type names the enum |
//! | `11` | record | `u8` declared field count, `u64` presence bits, then each present field in position order |
//!
//! A field inside a record has the same layout, except that a string, a
//! byte string or a nested record carries a `u32` length after its type
//! byte — more fields follow it.
//!
//! Every other byte, an empty value, a short fixed field and non-utf8 are a
//! refusal — never a default.

use lattice_core::value::{Decimal, RecordValue, Value};
use std::fmt;

pub const BOOL: u8 = 1;
pub const I64: u8 = 2;
pub const F64: u8 = 3;
pub const DECIMAL: u8 = 4;
pub const STRING: u8 = 5;
pub const TIMESTAMP: u8 = 6;
pub const DURATION: u8 = 7;
pub const BYTES: u8 = 8;
pub const NODE_REF: u8 = 9;
pub const ENUM: u8 = 10;
pub const RECORD: u8 = 11;

/// Every type byte of the registry, in order.
pub const TYPE_BYTES: [u8; 11] = [
    BOOL, I64, F64, DECIMAL, STRING, TIMESTAMP, DURATION, BYTES, NODE_REF, ENUM, RECORD,
];

/// The bytes a fixed-width type takes after its type byte; `None` for the
/// three that vary.
fn width(ty: u8) -> Option<usize> {
    match ty {
        BOOL | ENUM => Some(1),
        NODE_REF => Some(4),
        I64 | F64 | TIMESTAMP | DURATION => Some(8),
        DECIMAL => Some(18),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueError {
    Empty,
    UnknownType(u8),
    Short {
        ty: u8,
        expected: usize,
        got: usize,
    },
    NotUtf8,
    /// The engine refused the decoded value (a string over its bound, a
    /// decimal out of its declared range, a record too wide).
    Cell(String),
    /// A record's bytes do not describe its fields.
    Record(&'static str),
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty: a type byte, then the bytes"),
            Self::UnknownType(ty) => write!(
                f,
                "unknown type byte {ty}: 1 bool, 2 i64, 3 f64, 4 decimal, 5 string, \
                 6 timestamp, 7 duration, 8 bytes, 9 node_ref, 10 enum, 11 record"
            ),
            Self::Short { ty, expected, got } => {
                write!(f, "type byte {ty} takes {expected} bytes, got {got}")
            }
            Self::NotUtf8 => write!(f, "string: the bytes are not utf8"),
            Self::Cell(reason) => write!(f, "{reason}"),
            Self::Record(what) => write!(f, "record: {what}"),
        }
    }
}

impl std::error::Error for ValueError {}

fn fixed<const N: usize>(ty: u8, body: &[u8]) -> Result<[u8; N], ValueError> {
    body.try_into().map_err(|_| ValueError::Short {
        ty,
        expected: N,
        got: body.len(),
    })
}

fn cell(e: impl std::fmt::Display) -> ValueError {
    ValueError::Cell(e.to_string())
}

/// Decode one inline value.
pub fn decode_inline(bytes: &[u8]) -> Result<Value, ValueError> {
    let Some((&ty, body)) = bytes.split_first() else {
        return Err(ValueError::Empty);
    };
    match ty {
        BOOL => body
            .first()
            .map(|b| Value::Bool(*b != 0))
            .ok_or(ValueError::Short {
                ty,
                expected: 1,
                got: 0,
            }),
        I64 => Ok(Value::I64(i64::from_le_bytes(fixed::<8>(ty, body)?))),
        F64 => Ok(Value::F64(f64::from_le_bytes(fixed::<8>(ty, body)?))),
        DECIMAL => {
            let short = |got| ValueError::Short {
                ty,
                expected: 18,
                got,
            };
            let [precision, scale, unscaled @ ..] =
                body.first_chunk::<18>().ok_or(short(body.len()))?;
            let unscaled: [u8; 16] = *unscaled;
            Decimal::new(i128::from_le_bytes(unscaled), *precision, *scale)
                .map(Value::Decimal)
                .map_err(cell)
        }
        STRING => {
            let text = std::str::from_utf8(body).map_err(|_| ValueError::NotUtf8)?;
            Value::str(text).map_err(cell)
        }
        TIMESTAMP => Ok(Value::Timestamp(i64::from_le_bytes(fixed::<8>(ty, body)?))),
        DURATION => Ok(Value::Duration(i64::from_le_bytes(fixed::<8>(ty, body)?))),
        BYTES => Value::bytes(body).map_err(cell),
        NODE_REF => Ok(Value::NodeRef(lattice_core::ids::NodeId(
            u32::from_le_bytes(fixed::<4>(ty, body)?),
        ))),
        ENUM => body
            .first()
            .map(|i| Value::Enum(*i))
            .ok_or(ValueError::Short {
                ty,
                expected: 1,
                got: 0,
            }),
        RECORD => decode_record(body),
        _ => Err(ValueError::UnknownType(ty)),
    }
}

/// A record's body: the declared width, the presence bits, the present
/// fields in position order — and nothing after them.
fn decode_record(body: &[u8]) -> Result<Value, ValueError> {
    let declared = *body
        .first()
        .ok_or(ValueError::Record("no declared field count"))?;
    let presence = body
        .get(1..9)
        .and_then(|b| <[u8; 8]>::try_from(b).ok())
        .map(u64::from_le_bytes)
        .ok_or(ValueError::Record("no presence bits"))?;
    let declared = usize::from(declared);
    if declared > lattice_core::value::MAX_RECORD_FIELDS {
        return Err(cell(format!(
            "a record declares at most {} fields, this one {declared}",
            lattice_core::value::MAX_RECORD_FIELDS
        )));
    }
    if presence >> declared != 0 {
        return Err(ValueError::Record(
            "the presence bits name fields beyond the declared width",
        ));
    }
    let mut rest = &body[9..];
    let mut pairs = Vec::new();
    for position in 0..declared {
        if (presence >> position) & 1 == 1 {
            let (value, after) = decode_field(rest)?;
            pairs.push((position, value));
            rest = after;
        }
    }
    if !rest.is_empty() {
        return Err(ValueError::Record("bytes after the last present field"));
    }
    RecordValue::from_pairs(&pairs)
        .and_then(|record| record.with_width(declared))
        .map(Value::Record)
        .map_err(cell)
}

/// Decode one field of a record at the start of `bytes`: the value, and
/// what follows it.
fn decode_field(bytes: &[u8]) -> Result<(Value, &[u8]), ValueError> {
    let (&ty, body) = bytes.split_first().ok_or(ValueError::Empty)?;
    if let Some(width) = width(ty) {
        let end = 1 + width;
        let value = decode_inline(bytes.get(..end).ok_or(ValueError::Short {
            ty,
            expected: width,
            got: body.len(),
        })?)?;
        return Ok((value, &bytes[end..]));
    }
    match ty {
        STRING | BYTES | RECORD => {
            let len = body
                .first_chunk::<4>()
                .map(|b| u32::from_le_bytes(*b))
                .ok_or(ValueError::Short {
                    ty,
                    expected: 4,
                    got: body.len(),
                })? as usize;
            let data = body.get(4..4 + len).ok_or(ValueError::Short {
                ty,
                expected: 4 + len,
                got: body.len(),
            })?;
            let mut one = Vec::with_capacity(1 + len);
            one.push(ty);
            one.extend_from_slice(data);
            Ok((decode_inline(&one)?, &body[4 + len..]))
        }
        _ => Err(ValueError::UnknownType(ty)),
    }
}

/// Encode one inline value.
pub fn encode_inline(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Bool(b) => {
            out.push(BOOL);
            out.push(u8::from(*b));
        }
        Value::I64(v) => {
            out.push(I64);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::F64(v) => {
            out.push(F64);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Decimal(d) => {
            out.push(DECIMAL);
            out.push(d.precision);
            out.push(d.scale);
            out.extend_from_slice(&d.unscaled.to_le_bytes());
        }
        Value::Str(s) => {
            out.push(STRING);
            out.extend_from_slice(s.as_bytes());
        }
        Value::Timestamp(v) => {
            out.push(TIMESTAMP);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Duration(v) => {
            out.push(DURATION);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Bytes(b) => {
            out.push(BYTES);
            out.extend_from_slice(b);
        }
        Value::NodeRef(n) => {
            out.push(NODE_REF);
            out.extend_from_slice(&n.0.to_le_bytes());
        }
        Value::Enum(i) => {
            out.push(ENUM);
            out.push(*i);
        }
        Value::Record(r) => {
            out.push(RECORD);
            encode_record(r, out);
        }
    }
}

/// A record's body.
fn encode_record(record: &RecordValue, out: &mut Vec<u8>) {
    let declared = record.field_count();
    out.push(u8::try_from(declared).unwrap_or(u8::MAX));
    out.extend_from_slice(&record.presence_mask().to_le_bytes());
    for position in 0..declared {
        if let Some(value) = record.get(position) {
            encode_field(value, out);
        }
    }
}

/// One field of a record: the value's layout, a varying one length-prefixed.
fn encode_field(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Str(s) => {
            out.push(STRING);
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Value::Bytes(b) => {
            out.push(BYTES);
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        Value::Record(r) => {
            out.push(RECORD);
            let mut body = Vec::new();
            encode_record(r, &mut body);
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        other => encode_inline(other, out),
    }
}

/// One encoded inline value.
pub fn inline(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    encode_inline(value, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lattice_core::ids::NodeId;

    fn round_trip(value: Value) {
        let bytes = inline(&value);
        assert_eq!(decode_inline(&bytes), Ok(value.clone()), "{bytes:02x?}");
    }

    fn record(pairs: &[(usize, Value)]) -> Value {
        Value::Record(RecordValue::from_pairs(pairs).expect("a record"))
    }

    /// Every kind of value crosses and comes back identical.
    #[test]
    fn every_value_round_trips() {
        round_trip(Value::Bool(false));
        round_trip(Value::Bool(true));
        round_trip(Value::I64(-5));
        round_trip(Value::F64(1.5));
        round_trip(Value::Decimal(
            Decimal::new(-12345, 10, 2).expect("decimal"),
        ));
        round_trip(Value::str("hello").expect("string"));
        round_trip(Value::str("").expect("an empty string is a value"));
        round_trip(Value::Timestamp(1_700_000_000_000_123));
        round_trip(Value::Duration(-7));
        round_trip(Value::bytes(vec![0, 255, 7]).expect("bytes"));
        round_trip(Value::NodeRef(NodeId(42)));
        round_trip(Value::Enum(0));
        round_trip(Value::Enum(255));
    }

    /// A record keeps its declared width, its absent fields and its order:
    /// a sparse record, one with a string and a byte string inside, one
    /// with a nested record, and one with nothing present.
    #[test]
    fn records_round_trip_with_their_shape() {
        round_trip(record(&[
            (0, Value::I64(1)),
            (2, Value::str("third").expect("string")),
        ]));
        let sparse = record(&[(1, Value::Bool(true))]);
        let Value::Record(r) = sparse.clone() else {
            unreachable!()
        };
        assert_eq!(r.field_count(), 2);
        assert_eq!(r.get(0), None);
        assert_eq!(r.get(1), Some(&Value::Bool(true)));
        round_trip(sparse);

        round_trip(record(&[
            (0, Value::str("a string inside").expect("string")),
            (1, Value::bytes(vec![9; 40]).expect("bytes")),
            (
                2,
                record(&[(0, Value::Decimal(Decimal::new(7, 5, 2).expect("decimal")))]),
            ),
            (3, Value::Enum(3)),
            (4, Value::NodeRef(NodeId(1))),
        ]));
        let inner = record(&[(0, record(&[]))]);
        round_trip(record(&[(3, inner)]));
        round_trip(record(&[]));
    }

    /// The bytes are the registry's: what each type byte starts.
    #[test]
    fn the_type_bytes_are_the_registry() {
        let values = [
            Value::Bool(true),
            Value::I64(1),
            Value::F64(1.0),
            Value::Decimal(Decimal::new(1, 3, 0).expect("decimal")),
            Value::str("s").expect("string"),
            Value::Timestamp(1),
            Value::Duration(1),
            Value::bytes([1]).expect("bytes"),
            Value::NodeRef(NodeId(1)),
            Value::Enum(1),
            record(&[]),
        ];
        for (value, ty) in values.iter().zip(TYPE_BYTES) {
            assert_eq!(inline(value)[0], ty, "{value:?}");
        }
        // A decimal is its precision, its scale and sixteen bytes.
        let decimal = inline(&Value::Decimal(Decimal::new(-1, 12, 4).expect("decimal")));
        assert_eq!(decimal.len(), 19);
        assert_eq!(&decimal[1..3], &[12, 4]);
    }

    /// Everything that is not a value is refused by name.
    #[test]
    fn what_is_not_a_value_is_refused() {
        assert_eq!(decode_inline(&[]), Err(ValueError::Empty));
        for ty in [0u8, 12, 100, 255] {
            assert_eq!(decode_inline(&[ty, 0]), Err(ValueError::UnknownType(ty)));
        }
        assert_eq!(
            decode_inline(&[I64, 1, 2]),
            Err(ValueError::Short {
                ty: I64,
                expected: 8,
                got: 2
            })
        );
        assert_eq!(
            decode_inline(&[DECIMAL, 10, 2, 1]),
            Err(ValueError::Short {
                ty: DECIMAL,
                expected: 18,
                got: 3
            })
        );
        assert_eq!(decode_inline(&[STRING, 0xFF]), Err(ValueError::NotUtf8));
        // A decimal the engine would refuse.
        assert!(matches!(
            decode_inline(&[
                DECIMAL, 39, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
            ]),
            Err(ValueError::Cell(_))
        ));
        // A record without its header, with bits past its width, with
        // trailing bytes, or with a field that is not a value.
        assert!(matches!(
            decode_inline(&[RECORD]),
            Err(ValueError::Record(_))
        ));
        assert_eq!(
            decode_inline(&[RECORD, 1, 0xFF, 0, 0, 0, 0, 0, 0, 0]),
            Err(ValueError::Record(
                "the presence bits name fields beyond the declared width"
            ))
        );
        assert_eq!(
            decode_inline(&[RECORD, 1, 1, 0, 0, 0, 0, 0, 0, 0, BOOL, 1, 0]),
            Err(ValueError::Record("bytes after the last present field"))
        );
        assert_eq!(
            decode_inline(&[RECORD, 1, 1, 0, 0, 0, 0, 0, 0, 0, 99]),
            Err(ValueError::UnknownType(99))
        );
        assert_eq!(
            decode_inline(&[RECORD, 1, 1, 0, 0, 0, 0, 0, 0, 0, STRING, 5, 0, 0, 0, b'a']),
            Err(ValueError::Short {
                ty: STRING,
                expected: 9,
                got: 5
            })
        );
    }
}
