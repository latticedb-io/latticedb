//! The inline value codec (SPEC-02 §12.22): `[type byte][bytes]`,
//! little-endian — ONE decoder for the wire crate and the listener. The
//! type bytes are the registry's: `1` bool (one byte), `2` i64 (eight),
//! `3` f64 (eight), `5` string (utf8, the rest). `10` is reserved for enum
//! values (ED-18 decides their shape); every other byte is a refusal —
//! never a default.

use lattice_core::value::Value;
use std::fmt;

pub const BOOL: u8 = 1;
pub const I64: u8 = 2;
pub const F64: u8 = 3;
pub const STRING: u8 = 5;
/// Reserved for enum values; no shape is carried yet.
pub const ENUM: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueError {
    Empty,
    /// A reserved type byte (enum, until ED-18).
    Reserved(u8),
    UnknownType(u8),
    Short {
        ty: u8,
        expected: usize,
        got: usize,
    },
    NotUtf8,
    /// The engine refused the decoded value (a string over its bound).
    Cell(String),
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty: a type byte, then the bytes"),
            Self::Reserved(ty) => write!(f, "type byte {ty} is reserved (enum); not carried"),
            Self::UnknownType(ty) => {
                write!(f, "unknown type byte {ty}: 1 bool, 2 i64, 3 f64, 5 string")
            }
            Self::Short { ty, expected, got } => {
                write!(f, "type byte {ty} takes {expected} bytes, got {got}")
            }
            Self::NotUtf8 => write!(f, "string: the bytes are not utf8"),
            Self::Cell(reason) => write!(f, "{reason}"),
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
        STRING => {
            let text = std::str::from_utf8(body).map_err(|_| ValueError::NotUtf8)?;
            Value::str(text).map_err(|e| ValueError::Cell(e.to_string()))
        }
        ENUM => Err(ValueError::Reserved(ty)),
        _ => Err(ValueError::UnknownType(ty)),
    }
}
