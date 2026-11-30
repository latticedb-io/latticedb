//! Value literals (SPEC-02 §12.16; BACKLOG SQ-55) — type-directed: a word is
//! parsed against the attribute's DECLARED type, so `42` is an i64, a decimal
//! or a timestamp only once the attribute is known.
//!
//! | type | literal |
//! |---|---|
//! | bool | `true` · `false` |
//! | i64 | decimal |
//! | f64 | float syntax |
//! | decimal(p, s) | `12.34` — at most `s` fractional digits, scaled |
//! | string | the word as written (quotes are the tokenizer's) |
//! | bytes | `0x` + hex |
//! | timestamp | RFC 3339 → microseconds since the epoch |
//! | duration | `1h30m` · `300ms` · `5s` · a bare integer (µs) |
//! | node_ref | `node:<id>` |
//! | enum | the VALUE key, through the attribute's `EnumType` |
//! | record | `{ f0 = 1, f1 = "x" }` — a TOML inline table; omitted fields absent |
//!
//! [`render`] is the inverse: what the CLI prints for a cell is a literal
//! that parses back to that cell.

use lattice_core::value::{Decimal, RecordValue, Value};
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::{AttrType, ElemType, ScalarType};
use lattice_schema::key::Key;
use std::fmt;

/// A literal that does not denote a value of the given type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueError(pub String);

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValueError {}

fn bad(literal: &str, what: &str, reason: impl fmt::Display) -> ValueError {
    ValueError(format!("`{literal}` is not {what}: {reason}"))
}

/// Parse a cell of an attribute — scalar, enum, record, or a vector's element.
pub fn parse(literal: &str, ty: &AttrType, catalog: &Catalog) -> Result<Value, ValueError> {
    match ty {
        AttrType::Vector { elem } => parse_elem(literal, elem, catalog),
        AttrType::Scalar(scalar) => parse_scalar(literal, *scalar),
        AttrType::Enum(enum_key) => parse_enum(literal, enum_key, catalog),
        AttrType::Record(record_key) => parse_record(literal, record_key, catalog),
    }
}

/// Parse a vector element.
pub fn parse_elem(literal: &str, elem: &ElemType, catalog: &Catalog) -> Result<Value, ValueError> {
    match elem {
        ElemType::Scalar(scalar) => parse_scalar(literal, *scalar),
        ElemType::Enum(enum_key) => parse_enum(literal, enum_key, catalog),
    }
}

fn parse_scalar(literal: &str, scalar: ScalarType) -> Result<Value, ValueError> {
    Ok(match scalar {
        ScalarType::Bool => match literal {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            other => {
                return Err(bad(other, "a bool", "true or false"));
            }
        },
        ScalarType::I64 => Value::I64(
            literal
                .parse::<i64>()
                .map_err(|_| bad(literal, "an i64", "a decimal integer"))?,
        ),
        ScalarType::F64 => Value::F64(
            literal
                .parse::<f64>()
                .map_err(|_| bad(literal, "an f64", "float syntax"))?,
        ),
        ScalarType::Decimal { precision, scale } => {
            let unscaled = parse_decimal(literal, precision, scale)?;
            Value::Decimal(
                Decimal::new(unscaled, precision, scale)
                    .map_err(|e| bad(literal, "a decimal", e))?,
            )
        }
        ScalarType::String => Value::str(literal).map_err(|e| bad(literal, "a string", e))?,
        ScalarType::Bytes => {
            Value::bytes(parse_bytes(literal)?).map_err(|e| bad(literal, "bytes", e))?
        }
        ScalarType::Timestamp => Value::Timestamp(parse_timestamp(literal)?),
        ScalarType::Duration => Value::Duration(parse_duration(literal)?),
        ScalarType::NodeRef => {
            let Some(id) = literal.strip_prefix("node:") else {
                return Err(bad(literal, "a node_ref", "node:<id>"));
            };
            let id = id
                .parse::<u32>()
                .map_err(|_| bad(literal, "a node_ref", "node:<id> with a u32 id"))?;
            Value::NodeRef(lattice_core::ids::NodeId(id))
        }
    })
}

fn parse_enum(literal: &str, enum_key: &Key, catalog: &Catalog) -> Result<Value, ValueError> {
    let value = Key::parse(literal).map_err(|_| bad(literal, "an enum value key", "a key"))?;
    let entry = catalog.enums.get(enum_key).ok_or_else(|| {
        ValueError(format!(
            "enum type `{enum_key}` is not declared — the catalog is inconsistent"
        ))
    })?;
    let index = entry
        .values
        .iter()
        .position(|candidate| *candidate == value)
        .ok_or_else(|| {
            let known: Vec<String> = entry
                .values
                .iter()
                .map(Key::as_str)
                .map(str::to_string)
                .collect();
            bad(
                literal,
                &format!("a value of enum `{enum_key}`"),
                format!("known values: {}", known.join(", ")),
            )
        })?;
    let index = u8::try_from(index).map_err(|_| bad(literal, "an enum value", "index over 255"))?;
    Ok(Value::Enum(index))
}

fn parse_record(literal: &str, record_key: &Key, catalog: &Catalog) -> Result<Value, ValueError> {
    let Some(inner) = literal
        .trim()
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
    else {
        return Err(bad(literal, "a record", "`{ field = value, … }`"));
    };
    let entry = catalog.records.get(record_key).ok_or_else(|| {
        ValueError(format!(
            "record type `{record_key}` is not declared — the catalog is inconsistent"
        ))
    })?;
    let mut pairs = Vec::new();
    for item in split_top_level(inner, ',')? {
        if item.trim().is_empty() {
            continue;
        }
        let Some((field, value)) = item.split_once('=') else {
            return Err(bad(item.trim(), "a record field", "`field = value`"));
        };
        let field =
            Key::parse(field.trim()).map_err(|_| bad(field.trim(), "a field key", "a key"))?;
        let (position, elem) = entry
            .fields
            .iter()
            .enumerate()
            .find(|(_, (key, _))| *key == field)
            .map(|(position, (_, elem))| (position, elem))
            .ok_or_else(|| {
                let known: Vec<String> = entry
                    .fields
                    .iter()
                    .map(|(key, _)| key.as_str().to_string())
                    .collect();
                bad(
                    field.as_str(),
                    &format!("a field of record `{record_key}`"),
                    format!("declared fields: {}", known.join(", ")),
                )
            })?;
        let value = value.trim();
        // A field's value is not tokenized on its own inside the table: a
        // quoted string is unquoted here, by the tokenizer's own rules.
        let value = unquote(value)?;
        pairs.push((position, parse_elem(&value, elem, catalog)?));
    }
    let record = RecordValue::from_pairs(&pairs).map_err(|e| bad(literal, "a record", e))?;
    Ok(Value::Record(record))
}

/// A quoted word as the tokenizer would read it; anything else as written.
pub fn unquote(text: &str) -> Result<String, ValueError> {
    if text.starts_with(['"', '\'']) {
        let words = crate::syntax::split_line(1, text)
            .map_err(|e| ValueError(format!("`{text}` is not a quoted string: {e}")))?;
        return words
            .into_iter()
            .next()
            .ok_or_else(|| ValueError(format!("`{text}` is not a quoted string")));
    }
    Ok(text.to_string())
}

/// `12.34` for a `decimal(p, s)`: at most `s` fractional digits; the digits
/// are scaled by 10^s.
fn parse_decimal(literal: &str, precision: u8, scale: u8) -> Result<i128, ValueError> {
    let negative = literal.starts_with('-');
    let unsigned = literal.strip_prefix('-').unwrap_or(literal);
    let (whole, frac) = match unsigned.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (unsigned, ""),
    };
    if whole.is_empty() && frac.is_empty() {
        return Err(bad(literal, "a decimal", "digits"));
    }
    if frac.len() > usize::from(scale) {
        return Err(bad(
            literal,
            &format!("a decimal({precision}, {scale})"),
            format!("more than {scale} fractional digits"),
        ));
    }
    if !whole
        .bytes()
        .chain(frac.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return Err(bad(literal, "a decimal", "digits and one `.`"));
    }
    let whole = if whole.is_empty() { "0" } else { whole };
    let mut digits = String::with_capacity(whole.len() + usize::from(scale));
    digits.push_str(whole);
    digits.push_str(frac);
    digits.extend(std::iter::repeat_n('0', usize::from(scale) - frac.len()));
    let unscaled: i128 = digits
        .parse()
        .map_err(|_| bad(literal, "a decimal", "out of range"))?;
    Ok(if negative { -unscaled } else { unscaled })
}

fn parse_bytes(literal: &str) -> Result<Vec<u8>, ValueError> {
    let Some(hex) = literal.strip_prefix("0x") else {
        return Err(bad(literal, "bytes", "`0x` followed by hex digits"));
    };
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad(literal, "bytes", "an even number of hex digits"));
    }
    Ok((0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0))
        .collect())
}

/// RFC 3339 → microseconds since the Unix epoch:
/// `YYYY-MM-DD[T ]HH:MM:SS[.fraction][Z | ±HH:MM | ±HHMM]`.
pub fn parse_timestamp(literal: &str) -> Result<i64, ValueError> {
    let text = literal.trim();
    let err = |reason: &str| bad(literal, "an RFC 3339 timestamp", reason);
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !(bytes[10] == b'T' || bytes[10] == b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(err("YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]"));
    }
    let num = |from: usize, to: usize| -> Result<i64, ValueError> {
        text.get(from..to)
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| err("digits where a date part should be"))
    };
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute, second) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(err("a date part is out of range"));
    }
    let mut rest = &text[19..];
    let mut micros = 0i64;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits: String = fraction.chars().take_while(char::is_ascii_digit).collect();
        rest = &fraction[digits.len()..];
        if digits.is_empty() {
            return Err(err("digits after `.`"));
        }
        let mut scaled = String::from(digits.get(..6).unwrap_or(&digits));
        if scaled.len() < 6 {
            scaled.extend(std::iter::repeat_n('0', 6 - scaled.len()));
        }
        micros = scaled.parse().map_err(|_| err("a fraction out of range"))?;
    }
    let offset_seconds = match rest {
        "Z" | "z" | "" => 0,
        other if other.starts_with(['+', '-']) => {
            let sign = if other.starts_with('-') { -1 } else { 1 };
            let zone = &other[1..];
            let (zh, zm) = match zone.len() {
                5 if zone.as_bytes()[2] == b':' => (&zone[..2], &zone[3..]),
                4 => (&zone[..2], &zone[2..]),
                _ => return Err(err("a zone offset `Z` or `±HH:MM`")),
            };
            let zh: i64 = zh.parse().map_err(|_| err("zone hours"))?;
            let zm: i64 = zm.parse().map_err(|_| err("zone minutes"))?;
            if zh > 23 || zm > 59 {
                return Err(err("a zone offset out of range"));
            }
            sign * (zh * 3600 + zm * 60)
        }
        _ => return Err(err("a zone offset `Z` or `±HH:MM`")),
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    seconds
        .checked_mul(1_000_000)
        .and_then(|s| s.checked_add(micros))
        .ok_or_else(|| err("out of range"))
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `1h30m`, `300ms`, `5s`, `500us`, or a bare integer (microseconds) → µs.
pub fn parse_duration(literal: &str) -> Result<i64, ValueError> {
    let text = literal.trim();
    let units: [(&str, i64); 5] = [
        ("us", 1),
        ("ms", 1_000),
        ("s", 1_000_000),
        ("m", 60_000_000),
        ("h", 3_600_000_000),
    ];
    if let Ok(bare) = text.parse::<i64>() {
        return Ok(bare);
    }
    if text.is_empty() {
        return Err(bad(literal, "a duration", "a number with a unit"));
    }
    let mut total = 0i64;
    let mut rest = text;
    let mut pieces = 0;
    while !rest.is_empty() {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            return Err(bad(literal, "a duration", "a number before every unit"));
        }
        let (number, tail) = rest.split_at(digits);
        let number: i64 = number
            .parse()
            .map_err(|_| bad(literal, "a duration", "out of range"))?;
        let Some((unit, micros)) = units.iter().find(|(unit, _)| tail.starts_with(unit)) else {
            return Err(bad(literal, "a duration", "units are h, m, s, ms, us"));
        };
        let tail = &tail[unit.len()..];
        total = number
            .checked_mul(*micros)
            .and_then(|t| t.checked_add(total))
            .ok_or_else(|| bad(literal, "a duration", "out of range"))?;
        rest = tail;
        pieces += 1;
    }
    if pieces == 0 {
        return Err(bad(literal, "a duration", "a number with a unit"));
    }
    Ok(total)
}

/// Split on `sep` outside quotes and braces — the inline-table and the
/// row-list grammar.
pub fn split_top_level(text: &str, sep: char) -> Result<Vec<&str>, ValueError> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' && q == '"' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                parts.push(&text[start..index]);
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(ValueError(format!("`{text}` has an unclosed quote")));
    }
    parts.push(&text[start..]);
    Ok(parts)
}

/// A value in JSON Lines (SPEC-02 §12.13 (c)): numbers for i64, f64,
/// timestamp and duration (µs), node_ref and the enum index when the type
/// is unknown; strings for decimal, bytes (`0x…`), enum (the value key when
/// the type is known) and string; an object for a record.
pub fn to_json(value: &Value, ty: Option<&AttrType>, catalog: &Catalog) -> serde_json::Value {
    use serde_json::Value as Json;
    match value {
        Value::Bool(b) => Json::Bool(*b),
        Value::I64(x) => Json::from(*x),
        Value::F64(x) => serde_json::Number::from_f64(*x)
            .map(Json::Number)
            .unwrap_or(Json::Null),
        Value::Decimal(d) => Json::String(render_decimal(d)),
        Value::Str(s) => Json::String(s.to_string()),
        Value::Bytes(b) => Json::String(format!("0x{}", hex(b))),
        Value::Timestamp(us) => Json::from(*us),
        Value::Duration(us) => Json::from(*us),
        Value::NodeRef(id) => Json::from(id.0),
        Value::Enum(index) => match ty.and_then(|ty| match ty {
            AttrType::Enum(key)
            | AttrType::Vector {
                elem: ElemType::Enum(key),
            } => Some(key),
            _ => None,
        }) {
            Some(enum_key) => match catalog
                .enums
                .get(enum_key)
                .and_then(|e| e.values.get(usize::from(*index)))
            {
                Some(value) => Json::String(value.as_str().to_string()),
                None => Json::from(*index),
            },
            None => Json::from(*index),
        },
        Value::Record(record) => {
            let fields = ty
                .and_then(|ty| match ty {
                    AttrType::Record(key) => Some(key),
                    _ => None,
                })
                .and_then(|key| catalog.records.get(key));
            let mut object = serde_json::Map::new();
            for position in present_positions(record) {
                let value = record.get(position);
                let name = fields
                    .and_then(|r| r.fields.get(position))
                    .map(|(key, _)| key.as_str().to_string())
                    .unwrap_or_else(|| format!("f{position}"));
                // A field renders by ITS type: an enum field by its value key.
                let field_ty = fields
                    .and_then(|r| r.fields.get(position))
                    .map(|(_, elem)| attr_type_of(elem));
                object.insert(
                    name,
                    value
                        .map(|value| to_json(value, field_ty.as_ref(), catalog))
                        .unwrap_or(Json::Null),
                );
            }
            Json::Object(object)
        }
    }
}

/// A value as a literal that parses back to it.
pub fn render(value: &Value, ty: Option<&AttrType>, catalog: &Catalog) -> String {
    match value {
        Value::Bool(b) => b.to_string(),
        Value::I64(x) => x.to_string(),
        Value::F64(x) => x.to_string(),
        Value::Decimal(d) => render_decimal(d),
        Value::Str(s) => quote(s),
        Value::Bytes(b) => format!("0x{}", hex(b)),
        Value::Timestamp(us) => render_timestamp(*us),
        Value::Duration(us) => render_duration(*us),
        Value::NodeRef(id) => format!("node:{}", id.0),
        Value::Enum(index) => match ty.and_then(|ty| match ty {
            AttrType::Enum(key)
            | AttrType::Vector {
                elem: ElemType::Enum(key),
            } => Some(key),
            _ => None,
        }) {
            Some(enum_key) => match catalog
                .enums
                .get(enum_key)
                .and_then(|e| e.values.get(usize::from(*index)))
            {
                Some(value) => value.as_str().to_string(),
                None => index.to_string(),
            },
            None => index.to_string(),
        },
        Value::Record(record) => {
            let fields = ty
                .and_then(|ty| match ty {
                    AttrType::Record(key) => Some(key),
                    _ => None,
                })
                .and_then(|key| catalog.records.get(key));
            let parts: Vec<String> = present_positions(record)
                .into_iter()
                .map(|position| {
                    let value = record.get(position).unwrap_or(&Value::Bool(false));
                    let name = fields
                        .and_then(|r| r.fields.get(position))
                        .map(|(key, _)| key.as_str().to_string())
                        .unwrap_or_else(|| format!("f{position}"));
                    let field_ty = fields
                        .and_then(|r| r.fields.get(position))
                        .map(|(_, elem)| attr_type_of(elem));
                    format!("{name} = {}", render(value, field_ty.as_ref(), catalog))
                })
                .collect();
            // One word: the inline table is quoted, its own quotes escaped,
            // so the rendering tokenizes as a single literal.
            let body = parts.join(", ").replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{{{body}}}\"")
        }
    }
}

/// The attribute type a record field's element denotes.
fn attr_type_of(elem: &ElemType) -> AttrType {
    match elem {
        ElemType::Scalar(scalar) => AttrType::Scalar(*scalar),
        ElemType::Enum(key) => AttrType::Enum(key.clone()),
    }
}

/// The declared positions a record cell holds.
fn present_positions(record: &RecordValue) -> Vec<usize> {
    (0..record.field_count())
        .filter(|position| record.get(*position).is_some())
        .collect()
}

fn render_decimal(d: &Decimal) -> String {
    let sign = if d.unscaled < 0 { "-" } else { "" };
    let digits = d.unscaled.unsigned_abs().to_string();
    let scale = usize::from(d.scale);
    let (whole, frac) = if digits.len() > scale {
        let split = digits.len() - scale;
        (digits[..split].to_string(), digits[split..].to_string())
    } else {
        (
            "0".to_string(),
            format!("{:0>width$}", digits, width = scale),
        )
    };
    if scale == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{frac}")
    }
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Microseconds since the epoch as RFC 3339 UTC, to the microsecond when
/// it has one.
pub fn render_timestamp(us: i64) -> String {
    let (seconds, micros) = (us.div_euclid(1_000_000), us.rem_euclid(1_000_000));
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let fraction = if micros == 0 {
        String::new()
    } else {
        let text = format!("{micros:06}");
        let trimmed = text.trim_end_matches('0');
        format!(".{trimmed}")
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{fraction}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// `civil_from_days` — the inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Microseconds in the largest whole units, smallest last: `1h30m`, `300ms`.
pub fn render_duration(us: i64) -> String {
    if us == 0 {
        return "0us".to_string();
    }
    let sign = if us < 0 { "-" } else { "" };
    let mut rest = us.unsigned_abs();
    let mut out = String::new();
    for (unit, size) in [
        ("h", 3_600_000_000u64),
        ("m", 60_000_000),
        ("s", 1_000_000),
        ("ms", 1_000),
        ("us", 1),
    ] {
        let count = rest / size;
        rest %= size;
        if count > 0 {
            out.push_str(&format!("{count}{unit}"));
        }
    }
    format!("{sign}{out}")
}
