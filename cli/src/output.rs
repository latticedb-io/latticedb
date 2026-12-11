//! Output (SPEC-02 §12.16): aligned text for humans and JSON Lines for
//! machines — one object per record with the same fields in both. Data is
//! buffered here and written to stdout by `main`; diagnostics never mix in.

use serde_json::Value;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

impl Format {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// A bad `--format` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError(pub String);

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown format `{}`; --format takes text or json",
            self.0
        )
    }
}

impl std::error::Error for FormatError {}

/// A table cell with two faces: the value a machine reads and the text a
/// human reads. Built from a JSON value alone (its JSON spelling is its
/// text, a string bare), or from both — a cell's text is the literal that
/// parses back to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Dual(pub Value, pub String);

impl From<Value> for Dual {
    fn from(value: Value) -> Self {
        let text = match &value {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        Dual(value, text)
    }
}

impl From<&str> for Dual {
    fn from(text: &str) -> Self {
        Dual(Value::String(text.to_string()), text.to_string())
    }
}

impl From<String> for Dual {
    fn from(text: String) -> Self {
        Dual(Value::String(text.clone()), text)
    }
}

impl From<u64> for Dual {
    fn from(n: u64) -> Self {
        Value::from(n).into()
    }
}

impl From<u32> for Dual {
    fn from(n: u32) -> Self {
        Value::from(n).into()
    }
}

impl From<u8> for Dual {
    fn from(n: u8) -> Self {
        Value::from(n).into()
    }
}

impl From<u16> for Dual {
    fn from(n: u16) -> Self {
        Value::from(n).into()
    }
}

impl From<usize> for Dual {
    fn from(n: usize) -> Self {
        Value::from(n).into()
    }
}

impl From<i64> for Dual {
    fn from(n: i64) -> Self {
        Value::from(n).into()
    }
}

impl From<bool> for Dual {
    fn from(b: bool) -> Self {
        Value::from(b).into()
    }
}

/// A null that reads as an empty cell — an absent cell in a key-aligned row.
pub fn absent() -> Dual {
    Dual(Value::Null, String::new())
}

/// One output stream.
#[derive(Debug, Default)]
pub struct Out {
    pub format: Option<Format>,
    text: String,
}

impl Out {
    pub fn new(format: Format) -> Self {
        Self {
            format: Some(format),
            text: String::new(),
        }
    }

    /// Whether this stream is JSON Lines.
    pub fn is_json(&self) -> bool {
        self.format == Some(Format::Json)
    }

    /// Current output format.
    pub fn format(&self) -> Format {
        self.format.unwrap_or(Format::Text)
    }

    /// Switch the output format live (used by `.format` in the interactive shell).
    pub fn set_format(&mut self, format: Format) {
        self.format = Some(format);
    }

    /// One record: an object line, or `field  value` lines.
    pub fn record(&mut self, fields: &[(&str, Value)]) {
        match self.format {
            Some(Format::Json) => {
                let object = serde_json::Map::from_iter(
                    fields
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.clone())),
                );
                self.json_object(object);
            }
            _ => {
                let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
                for (key, value) in fields {
                    self.text
                        .push_str(&format!("{key:width$}  {}\n", cell_text(value)));
                }
            }
        }
    }

    /// Many records of one shape: object lines, or an aligned table whose
    /// header is the field names. Each cell's machine face is its value,
    /// its human face its text.
    pub fn table(&mut self, columns: &[&str], rows: &[Vec<Dual>]) {
        if rows.is_empty() {
            return;
        }
        match self.format {
            Some(Format::Json) => {
                for row in rows {
                    let object = serde_json::Map::from_iter(
                        columns
                            .iter()
                            .zip(row)
                            .map(|(key, cell)| (key.to_string(), cell.0.clone())),
                    );
                    self.json_object(object);
                }
            }
            _ => {
                let cells: Vec<Vec<String>> =
                    std::iter::once(columns.iter().map(|c| c.to_string()).collect::<Vec<_>>())
                        .chain(
                            rows.iter()
                                .map(|row| row.iter().map(|c| c.1.clone()).collect::<Vec<_>>()),
                        )
                        .collect();
                let width = columns.len();
                let mut widths = vec![0usize; width];
                for row in &cells {
                    for (col, text) in row.iter().enumerate() {
                        widths[col] = widths[col].max(text.chars().count());
                    }
                }
                for row in &cells {
                    let mut line = String::new();
                    for (col, text) in row.iter().enumerate() {
                        if col > 0 {
                            line.push_str("  ");
                        }
                        let pad = widths[col].saturating_sub(text.chars().count());
                        line.push_str(text);
                        if col + 1 < width {
                            line.extend(std::iter::repeat_n(' ', pad));
                        }
                    }
                    self.text.push_str(&line);
                    self.text.push('\n');
                }
            }
        }
    }

    /// Text for humans only — a machine consumer gets nothing for it.
    pub fn note(&mut self, text: &str) {
        if !self.is_json() {
            self.text.push_str(text);
            self.text.push('\n');
        }
    }

    fn json_object(&mut self, object: serde_json::Map<String, Value>) {
        match serde_json::to_string(&Value::Object(object)) {
            Ok(line) => {
                self.text.push_str(&line);
                self.text.push('\n');
            }
            // Maps of strings and finite JSON values always serialize; the
            // one thing that does not is a non-finite f64.
            Err(e) => self.text.push_str(&format!("{{\"error\":\"{e}\"}}\n")),
        }
    }

    /// Drain everything buffered so far into `writer` and flush it.
    pub fn flush_to(&mut self, writer: &mut dyn std::io::Write) -> std::io::Result<()> {
        if !self.text.is_empty() {
            writer.write_all(self.text.as_bytes())?;
            self.text.clear();
            writer.flush()?;
        }
        Ok(())
    }

    /// Everything written so far.
    pub fn finish(self) -> String {
        self.text
    }
}

/// A record's value as a human reads it: a string bare, null empty,
/// anything else in JSON's spelling (`1`, `1.5`, `true`).
fn cell_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}
