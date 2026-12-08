//! One open database — what every data command runs against. One-shot: opened
//! for a command and closed with it. Script: opened once, the session of every
//! line (SPEC-02 §5: one process is one session).

use crate::app::{CliError, Global};
use lattice_core::ids::NodeId;
use lattice_schema::catalog::Catalog;
use lattice_schema::entities::AttrType;
use lattice_schema::key::Key;
use lattice_tx::error::HINT_LIMIT;
use lattice_tx::{Budget, Command, Kernel, Read, ReadReply, Reply, Subject};
use latticedb::kernel_options::{kernel_options, monotonic_clock};

pub struct Session<'a> {
    pub global: &'a Global,
    pub kernel: Kernel,
    /// The largest page a cursor returns (`network.cursor_window_*`).
    pub window: Budget,
}

impl<'a> Session<'a> {
    /// Open `--db <key>` under `--host <dir>` with the config's limits.
    pub fn open(global: &'a Global) -> Result<Self, CliError> {
        let Some(key) = global.database() else {
            return Err(CliError::Usage(
                "this command acts on a database and needs --db <key>".into(),
            ));
        };
        let config = global.config()?;
        let host = latticedb::host::Host::open(global.data_dir()?)?;
        let (kernel, _) = host.open_database(key, kernel_options(&config, monotonic_clock()))?;
        let network = &config.network;
        let window = Budget {
            rows: if network.cursor_window_rows == 0 {
                usize::MAX
            } else {
                network.cursor_window_rows as usize
            },
            bytes: usize::try_from(network.cursor_window_bytes).unwrap_or(usize::MAX),
        };
        Ok(Self {
            global,
            kernel,
            window,
        })
    }

    /// Open, run, close — a one-shot command.
    pub fn once<T>(
        global: &Global,
        body: impl FnOnce(&mut Session<'_>) -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        let mut session = Session::open(global)?;
        let out = body(&mut session)?;
        session.kernel.close()?;
        Ok(out)
    }

    /// The trusted host subject (library mode is `trust`, SPEC-02 §4);
    /// `--subject` only names the author.
    pub fn subject(&self) -> Subject {
        Subject::trusted(self.global.subject())
    }

    pub fn execute(&mut self, command: Command) -> Result<Reply, CliError> {
        Ok(self.kernel.execute(0, &self.subject(), &command)?)
    }

    pub fn read(&mut self, read: &Read) -> Result<ReadReply, CliError> {
        Ok(self.kernel.read(0, read)?)
    }

    pub fn catalog(&self) -> &Catalog {
        &self.kernel.state().schema.catalog
    }

    /// The next `k` of a node's vector: one past its greatest, `0` when it
    /// holds none (SPEC-01 DEC-03: the first cell is `k = 0`).
    pub fn next_k(&mut self, node: NodeId, attr: &Key) -> Result<u64, CliError> {
        match self.read(&Read::NodeRead { node })? {
            ReadReply::Node(view) => Ok(view
                .vectors
                .iter()
                .find(|vector| &vector.attr == attr)
                .and_then(|vector| vector.last_k)
                .map_or(0, |last| last + 1)),
            other => Err(CliError::Internal(format!("NODE_READ answered {other:?}"))),
        }
    }

    /// A declared attribute's type. An unknown key is refused with the known
    /// keys in the hint (the SPEC-02 §7 hint law, capped).
    pub fn attr_type(&self, attr: &str) -> Result<(Key, AttrType), CliError> {
        let key = parse_key(attr)?;
        match self.catalog().attributes.get(&key) {
            Some(def) => Ok((key, def.attr_type.clone())),
            None => Err(unknown(
                "attribute",
                attr,
                self.catalog()
                    .attributes
                    .keys()
                    .map(|k| k.as_str().to_string()),
            )),
        }
    }
}

/// A key outside the grammar is a malformed argument.
pub fn parse_key(text: &str) -> Result<Key, CliError> {
    Key::parse(text).map_err(|e| CliError::Usage(format!("`{text}` is not a key: {e}")))
}

/// A subject's name is a key (SPEC-01 §2; SPEC-02 §12.48): `--subject`,
/// `user create|passwd|drop <name>` and a grant's `--subject` all take one.
pub fn parse_subject(text: &str) -> Result<Key, CliError> {
    Key::parse(text).map_err(|e| {
        CliError::Usage(format!(
            "`{text}` is not a valid subject name — a subject's name is a key (a lowercase \
             letter, then lowercase letters, digits or `_`, up to 64): {e}"
        ))
    })
}

/// A node id.
pub fn parse_node(text: &str) -> Result<NodeId, CliError> {
    text.parse::<u32>()
        .map(NodeId)
        .map_err(|_| CliError::Usage(format!("`{text}` is not a node id (a u32)")))
}

/// An unsigned number.
pub fn parse_u64(text: &str, what: &str) -> Result<u64, CliError> {
    text.parse::<u64>()
        .map_err(|_| CliError::Usage(format!("`{text}` is not {what} (an unsigned number)")))
}

/// `NOT_FOUND` for an unknown name, with the known ones in the hint.
pub fn unknown(what: &str, name: &str, known: impl Iterator<Item = String>) -> CliError {
    let mut hints: Vec<String> = known.take(HINT_LIMIT).collect();
    hints.sort();
    CliError::Refused(lattice_tx::KernelError::new(
        lattice_tx::codes::NOT_FOUND,
        format!("unknown {what} `{name}`"),
        if hints.is_empty() {
            "none declared".to_string()
        } else {
            format!("known: {}", hints.join(", "))
        },
    ))
}
