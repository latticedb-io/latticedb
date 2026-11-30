//! Flags of one command: `--name value`, `--name=value`, a switch `--name`,
//! `--` ends the flags. A flag the command does not define is a usage error
//! that names it and lists what the command takes — nothing is silently
//! ignored (SPEC-02 §12.13 states it for `order`; it holds for every word).
//! A flag the verb declares repeatable may be given many times ([`Args::all`]).

use std::collections::{BTreeMap, BTreeSet};

/// A command line that does not parse against its verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgError {
    pub message: String,
}

impl std::fmt::Display for ArgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ArgError {}

fn err(message: impl Into<String>) -> ArgError {
    ArgError {
        message: message.into(),
    }
}

/// The words of one command, split into flags and positionals.
#[derive(Debug, Clone, Default)]
pub struct Args {
    values: BTreeMap<String, Vec<String>>,
    switches: BTreeSet<String>,
    positional: Vec<String>,
}

impl Args {
    /// `takes_value` / `is_switch` are the flags the verb defines; a `--flag`
    /// outside them is an error.
    pub fn parse(
        words: &[String],
        takes_value: &[&str],
        is_switch: &[&str],
    ) -> Result<Self, ArgError> {
        Self::parse_with(words, takes_value, is_switch, &[])
    }

    /// As [`Args::parse`], with value flags that may be repeated (they are
    /// value flags in their own right — they need not be listed twice).
    pub fn parse_with(
        words: &[String],
        takes_value: &[&str],
        is_switch: &[&str],
        repeatable: &[&str],
    ) -> Result<Self, ArgError> {
        let mut args = Self::default();
        let mut index = 0;
        while let Some(word) = words.get(index) {
            if word == "--" {
                args.positional.extend(words[index + 1..].iter().cloned());
                break;
            }
            let Some(rest) = word.strip_prefix("--") else {
                args.positional.push(word.clone());
                index += 1;
                continue;
            };
            let (name, inline) = match rest.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (rest.to_string(), None),
            };
            let repeats = repeatable.contains(&name.as_str());
            let takes = takes_value.contains(&name.as_str()) || repeats;
            if !takes && !is_switch.contains(&name.as_str()) {
                let mut known: Vec<String> =
                    takes_value.iter().map(|f| format!("--{f} <v>")).collect();
                known.extend(repeatable.iter().map(|f| format!("--{f} <v> …")));
                known.extend(is_switch.iter().map(|f| format!("--{f}")));
                return Err(err(format!(
                    "unknown flag `--{name}`; this command takes: {}",
                    if known.is_empty() {
                        "no flags".to_string()
                    } else {
                        known.join(", ")
                    }
                )));
            }
            if takes {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        match words.get(index) {
                            Some(value) if !value.starts_with("--") => value.clone(),
                            Some(value) => {
                                return Err(err(format!(
                                    "flag `--{name}` needs a value, not `{value}`"
                                )));
                            }
                            None => return Err(err(format!("flag `--{name}` needs a value"))),
                        }
                    }
                };
                let given = args.values.entry(name.clone()).or_default();
                if !given.is_empty() && !repeats {
                    return Err(err(format!("flag `--{name}` is given twice")));
                }
                given.push(value);
            } else {
                if inline.is_some() {
                    return Err(err(format!("flag `--{name}` takes no value")));
                }
                if !args.switches.insert(name.clone()) {
                    return Err(err(format!("flag `--{name}` is given twice")));
                }
            }
            index += 1;
        }
        Ok(args)
    }

    /// The value of `--name`, when given — the first of a repeatable one.
    pub fn flag(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|given| given.first())
            .map(String::as_str)
    }

    /// Every value of a repeatable `--name`.
    pub fn all(&self, name: &str) -> &[String] {
        self.values.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether the switch `--name` (or the value flag) is present.
    pub fn has(&self, name: &str) -> bool {
        self.switches.contains(name) || self.values.contains_key(name)
    }

    pub fn positional(&self) -> &[String] {
        &self.positional
    }

    /// Exactly one positional, or a usage error naming what was expected.
    pub fn one_positional(&self, what: &str) -> Result<&str, ArgError> {
        match self.positional.as_slice() {
            [one] => Ok(one.as_str()),
            [] => Err(err(format!("missing {what}"))),
            many => Err(err(format!("expected one {what}, got {}", many.len()))),
        }
    }

    pub fn no_positionals(&self) -> Result<(), ArgError> {
        if self.positional.is_empty() {
            Ok(())
        } else {
            Err(err(format!("unexpected argument `{}`", self.positional[0])))
        }
    }
}
