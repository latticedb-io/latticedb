//! The one textual grammar of the CLI (SPEC-02 §12.16; BACKLOG SQ-55):
//! words separated by whitespace, `"…"` with backslash escapes, `'…'`
//! literal, `#` starting a comment where a word would start. A script line
//! is tokenized here; a command line arrives already split and takes its
//! words as they are — so a script and a shell spell a command the same way
//! once the words are given.
//!
//! The grammar is code-owned: this module is its only implementation, and
//! `tests/grammar_golden.rs` pins it.

use std::fmt;

/// A line that does not tokenize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxError {
    /// A quote was opened and never closed.
    UnterminatedQuote {
        line: usize,
        column: usize,
        quote: char,
    },
    /// A backslash escape the grammar does not define.
    UnknownEscape {
        line: usize,
        column: usize,
        escape: char,
    },
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedQuote {
                line,
                column,
                quote,
            } => write!(f, "line {line}, column {column}: {quote} is never closed"),
            Self::UnknownEscape {
                line,
                column,
                escape,
            } => write!(
                f,
                "line {line}, column {column}: unknown escape \\{escape} (defined: \\\" \\\\ \\n \\t \\r)"
            ),
        }
    }
}

impl std::error::Error for SyntaxError {}

/// Split one line into words. `line_no` is 1-based, for messages.
pub fn split_line(line_no: usize, text: &str) -> Result<Vec<String>, SyntaxError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let column = at + 1;
        if ch == '#' && !in_word {
            break;
        }
        match ch {
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        None => {
                            return Err(SyntaxError::UnterminatedQuote {
                                line: line_no,
                                column,
                                quote: '"',
                            });
                        }
                        Some((_, '"')) => break,
                        Some((escape_at, '\\')) => match chars.next() {
                            Some((_, '"')) => word.push('"'),
                            Some((_, '\\')) => word.push('\\'),
                            Some((_, 'n')) => word.push('\n'),
                            Some((_, 't')) => word.push('\t'),
                            Some((_, 'r')) => word.push('\r'),
                            Some((_, other)) => {
                                return Err(SyntaxError::UnknownEscape {
                                    line: line_no,
                                    column: escape_at + 1,
                                    escape: other,
                                });
                            }
                            None => {
                                return Err(SyntaxError::UnterminatedQuote {
                                    line: line_no,
                                    column,
                                    quote: '"',
                                });
                            }
                        },
                        Some((_, plain)) => word.push(plain),
                    }
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        None => {
                            return Err(SyntaxError::UnterminatedQuote {
                                line: line_no,
                                column,
                                quote: '\'',
                            });
                        }
                        Some((_, '\'')) => break,
                        Some((_, plain)) => word.push(plain),
                    }
                }
            }
            ch if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            plain => {
                in_word = true;
                word.push(plain);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// Every non-empty, non-comment line of a script, tokenized, with its number.
pub fn split_script(text: &str) -> Result<Vec<(usize, Vec<String>)>, SyntaxError> {
    let mut out = Vec::new();
    for (offset, line) in text.lines().enumerate() {
        let words = split_line(offset + 1, line)?;
        if !words.is_empty() {
            out.push((offset + 1, words));
        }
    }
    Ok(out)
}
