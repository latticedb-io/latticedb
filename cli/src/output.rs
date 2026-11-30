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

    /// One record: an object line, or `field  value` lines.
    pub fn record(&mut self, fields: &[(&str, Value)]) {
        match self.format {
            Some(Format::Json) => self.json_line(fields),
            _ => {
                let width = fields.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
                for (key, value) in fields {
                    self.text
                        .push_str(&format!("{key:width$}  {}\n", cell(value)));
                }
            }
        }
    }

    /// Many records of one shape: object lines, or an aligned table whose
    /// header is the field names.
    pub fn table(&mut self, columns: &[&str], rows: &[Vec<Value>]) {
        if rows.is_empty() {
            return;
        }
        match self.format {
            Some(Format::Json) => {
                for row in rows {
                    let fields: Vec<(&str, &Value)> =
                        columns.iter().zip(row).map(|(k, v)| (*k, v)).collect();
                    let owned: Vec<(&str, Value)> =
                        fields.into_iter().map(|(k, v)| (k, v.clone())).collect();
                    self.json_line(&owned);
                }
            }
            _ => {
                let cells: Vec<Vec<String>> =
                    std::iter::once(columns.iter().map(|c| c.to_string()).collect::<Vec<_>>())
                        .chain(
                            rows.iter()
                                .map(|row| row.iter().map(cell).collect::<Vec<_>>()),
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
        if self.format != Some(Format::Json) {
            self.text.push_str(text);
            self.text.push('\n');
        }
    }

    fn json_line(&mut self, fields: &[(&str, Value)]) {
        let object = serde_json::Map::from_iter(
            fields
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone())),
        );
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

    /// Everything written so far.
    pub fn finish(self) -> String {
        self.text
    }
}

/// A value as a human reads it: a string bare, anything else in JSON's
/// spelling (`1`, `1.5`, `true`, `null`).
fn cell(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
