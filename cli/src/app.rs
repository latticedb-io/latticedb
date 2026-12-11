//! The CLI's verbs (SPEC-02 §12.16): global flags first, then one command.
//!
//! A database is addressed by KEY under a Host directory (`--host <dir>
//! --db <key>`; ARCHITECTURE §4). The host config is explicit — a profile or
//! a file — because every kernel tunable comes from it (SPEC-03 §9.13) and a
//! default profile would be a silent default.

use lattice_storage::manifest::{self, ManifestError};
use lattice_tx::KernelError;
use latticedb::config::HostConfig;
use latticedb::host::Host;
use latticedb::kernel_options::{kernel_options, monotonic_clock};
use latticedb_cli::args::Args;
use latticedb_cli::output::{Dual, Format, FormatError, Out};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
latticedb-cli — drives a LatticeDB database in library mode (SPEC-02 §12.16)

USAGE:
    latticedb-cli [GLOBAL] <command> [flags] [args]        one command, one process
    latticedb-cli [GLOBAL] script <file> | script -        many commands, one session
    latticedb-cli [GLOBAL] shell                           interactive session

DATABASES (ARCHITECTURE §4)          SUBJECTS (SPEC-02 §12.15)
    database create <key>                 user create <name> [--password-stdin]
    database list                         user passwd <name> [--password-stdin]
    database status <key>                 user drop <name> --db <key>
    database drop <key>                   user list
    database export <key> --to <dir>
    database import <key> --from <dir>

BACKUP AND AUDIT (SPEC-02 §12.28, §12.42)
    audit export --log <file>… --to <file>   the security channel's events of a JSON log
    audit verify <file>                       an audit export: count and digest

WRITES (SPEC-02 §7)                 READS (SPEC-02 §8)
    create-node --graph g --type t         snapshot [--graph g] [--subtree id]
             [--parent id] [attr=v …]               [--at-epoch lsn]
    delete-node <id> [--cascade]           read-node <id>
    link <src> <dst> --kind k               cursor --attr a [sel] [filter] [--kernel k]
          [--aux n] [--guard s,t[,lag=ms][,predicate=<key>]]  [--max-rows n]
    unlink <edge>                            cursor --key-type kt[--attrs a,b]
    set-attr <id> <attr> <value>                   [--scope all|node:id|subtree:id]
    append-rows <id> --set s                       [--where a=min..max] …
             --rows \"a=1,b=2;skip=1,a=3\"   blockers <id>
    append-cells <id> <attr> [k=]v …       history <id> [--from lsn] [--to lsn]
    action <id> <transition>              watch [--since lsn] [--kinds state,attr,…]
            [--actor human|agent]                 [--subtree id]
            [--payload <record>]
    grant | revoke --role r --subject s --target graph:<key>|node:<id>

SCHEMA (SPEC-01 §16–§17)           OPS
    schema plan <file>                     checkpoint
    schema apply <file>                    reindex
    schema bundle install <name>           advance-time <to_us>
    schema bundle list                     status
                                            verify
    schema dump

SCRIPT / SHELL (one process = one session)
    txn begin | txn commit | txn rollback
    cursor open <flags> · cursor fetch <id> [--rows n] [--bytes n] · cursor close <id>
    watch sub [--since lsn] [--kinds …] [--subtree id] · watch unsub <id> · watch list   (shell)
    .help · .format [text|json] · .watches · .quit | .exit                                (shell)

GLOBAL:
    --dir <dir>         the Host's data directory, instead of the one the configuration
                        names (host.data_dir); --host is its older name
    --db <key>          the database to act on
    --profile <name>    a shipped config profile: dev | laptop | server | analytics
    --config <file>     a host config file
    --format <f>        text (default) | json — JSON Lines, one object per record
    --subject <name>    the author named in ACTION records (default: host): a label, not a login
    --secrets <file>    the secrets file (default: the config's auth.verifier_path)
    --connect \"<s>\"     the client mode (SPEC-02 §12.43 — DEC-43): the connection string
                        latticedb://[user@][host][:port][/database][?key=value…] or
                        key=value words; LATTICEDB_URL when the flag is absent. A password
                        in the string is refused: a prompt, LATTICEDB_PASSWORD, a password
                        file. A TCP host has its tls said — disable, require, verify_ca,
                        verify_full — or the string is refused: there is no default
    --password-file <f> file holding the client-mode SCRAM password (or LATTICEDB_PASSWORD_FILE)
    --help              this text

THE CONFIGURATION AND THE DATA. Every command that creates or opens a database —
and every `user` command, which is audited — needs a host config; the config
names the data directory (host.data_dir), and --dir overrides it. The config is
found by the search order, the first found taken: --config <file>, then
LATTICEDB_CONFIG, then /etc/latticedb/config.toml, then
~/.config/latticedb/config.toml. A relative path in a config file is relative
to the directory of that file. `latticedb init` writes a config and everything
a Host needs: `latticedb init` (system: /etc/latticedb, /var/lib/latticedb,
/run/latticedb), `--user` (under ~/.config, ~/.local/share), or `--dir <dir>`
(a portable one, configuration beside data). A file of your own starts from
`latticedb config show <profile>`; an annotated example ships with the source:
examples/audit-log.toml.

This mode trusts the operating-system user. The tool works on the database's
files directly, with the rights of the user running it: it asks for no password
and checks no grant — what that user may do to the directory, the tool does.
`--subject` only names the author of an action. `user` and `grant` define
subjects and rights that act on network sessions (`latticedb serve`), not here.

`--guard …,predicate=<key>` takes a rule's key: a rule declared once in a
schema file (`rule create <key> <predicate>`), never a predicate call —
`--guard` separates its parts with commas.

`snapshot --at-epoch <lsn>` reads the past back to the last checkpoint; an
older epoch is refused and names the oldest one still readable.

A password is read from the tty, or from stdin with --password-stdin; never
from an argument. Exit status: 0 ok · 1 refused · 2 usage · 3 i/o or internal.

Values are parsed against the attribute's declared type: `true` · `42` ·
`1.5` · `12.34` (decimal, at its scale) · text as written · `0x…` (bytes) ·
an RFC 3339 timestamp · `1h30m` / `300ms` (a duration) · `node:<id>` · an
enum value key · `{ f0 = 1, f1 = \"x\" }` (a record, quoted as one word).";

/// One failure of a verb; reported on stderr with its exit status.
#[derive(Debug)]
pub enum CliError {
    /// The command line or a script line does not parse.
    Usage(String),
    /// A host config that does not load — a startup error naming the key.
    Config(latticedb::config::ConfigError),
    /// The database refused the command: `CODE: hint — detail`.
    Refused(KernelError),
    /// The Host refused (unknown key, open elsewhere…), or the kernel failed.
    Host(Box<latticedb::host::HostError>),
    Kernel(lattice_tx::TxError),
    /// The secrets file refused (malformed, too open…).
    Secrets(Box<lattice_wire::secrets::SecretsError>),
    /// The command ran and its answer is no: a verification failed, a plan
    /// has rejected ops. Exit 1.
    Failed(String),
    /// I/O, or something the CLI did not expect.
    Internal(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => f.write_str(message),
            Self::Config(e) => write!(f, "config: {e}"),
            Self::Refused(e) => match (e.hint.is_empty(), e.detail.is_empty()) {
                (false, false) => write!(f, "{}: {} — {}", e.code_name(), e.hint, e.detail),
                (true, false) => write!(f, "{}: {}", e.code_name(), e.detail),
                _ => write!(f, "{}: {}", e.code_name(), e.hint),
            },
            Self::Host(e) => write!(f, "{e}"),
            Self::Kernel(e) => write!(f, "{e}"),
            Self::Secrets(e) => write!(f, "{e}"),
            Self::Failed(message) => f.write_str(message),
            Self::Internal(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CliError {}

impl CliError {
    /// 0 ok · 1 refused · 2 usage · 3 i/o or internal (the 0 is the caller's).
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Config(_) => 2,
            Self::Refused(_) | Self::Host(_) | Self::Kernel(_) | Self::Failed(_) => 1,
            Self::Secrets(e) => match e.as_ref() {
                lattice_wire::secrets::SecretsError::Io { .. }
                | lattice_wire::secrets::SecretsError::Random { .. } => 3,
                _ => 1,
            },
            Self::Internal(_) => 3,
        }
    }
}

impl From<latticedb::host::HostError> for CliError {
    fn from(e: latticedb::host::HostError) -> Self {
        // A key outside the grammar is a malformed argument, not a refusal.
        match e {
            latticedb::host::HostError::InvalidKey { .. } => Self::Usage(e.to_string()),
            other => Self::Host(Box::new(other)),
        }
    }
}

impl From<lattice_tx::TxError> for CliError {
    fn from(e: lattice_tx::TxError) -> Self {
        Self::Kernel(e)
    }
}

impl From<KernelError> for CliError {
    fn from(e: KernelError) -> Self {
        Self::Refused(e)
    }
}

impl From<latticedb::config::ConfigError> for CliError {
    fn from(e: latticedb::config::ConfigError) -> Self {
        Self::Config(e)
    }
}

impl From<ManifestError> for CliError {
    fn from(e: ManifestError) -> Self {
        Self::Internal(format!("MANIFEST: {e}"))
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::Internal(format!("i/o: {e}"))
    }
}

/// The usage text, with the version `--version` prints.
fn usage_text() -> String {
    USAGE.replacen(
        "latticedb-cli — drives",
        &format!("latticedb-cli {} — drives", env!("CARGO_PKG_VERSION")),
        1,
    )
}

/// The global flags, resolved. The configuration and the data directory
/// are found together, once, by the search order (SPEC-02 §12.49 — DEC-49
/// D3–D5; `latticedb::locate`): a command that needs neither (`audit`)
/// never looks.
#[derive(Debug, Clone)]
pub struct Global {
    db: Option<String>,
    subject: Option<String>,
    secrets: Option<PathBuf>,
    /// Whether `host.config` was logged: once per process.
    said: std::cell::Cell<bool>,
    request: latticedb::locate::Request,
    /// Taken once: the configuration and the data directory it names.
    located: std::cell::OnceCell<Result<latticedb::locate::Located, String>>,
}

impl Global {
    /// The configuration taken by the search order, and the data directory
    /// it names (`--dir` overrides it).
    pub fn located(&self) -> Result<&latticedb::locate::Located, CliError> {
        let taken = self
            .located
            .get_or_init(|| latticedb::locate::locate(&self.request).map_err(|e| e.to_string()));
        match taken {
            Ok(located) => Ok(located),
            Err(message) => Err(CliError::Usage(message.clone())),
        }
    }

    /// The Host's data directory: `--dir <dir>` when it was given — the
    /// registry's commands then need no configuration — else the one the
    /// configuration names.
    pub fn data_dir(&self) -> Result<&Path, CliError> {
        match &self.request.dir {
            Some(dir) => Ok(dir.as_path()),
            None => Ok(&self.located()?.data_dir),
        }
    }

    /// A path from the configuration, by the one rule (DEC-49 D4).
    pub fn resolve(&self, path: &str) -> Result<PathBuf, CliError> {
        Ok(self.located()?.resolve(path))
    }

    /// `--db <key>`, when given.
    pub fn database(&self) -> Option<&str> {
        self.db.as_deref()
    }

    /// `--subject <name>`; `host` when not given — a constant, never a value
    /// derived from the environment (SPEC-02 §12.15).
    pub fn subject(&self) -> &str {
        self.subject.as_deref().unwrap_or("host")
    }

    /// `--secrets <file>`, when given.
    pub fn secrets(&self) -> Option<PathBuf> {
        self.secrets.clone()
    }

    /// The host config — and, the first time it is asked for in this
    /// process, the log subscriber it fixes (ARCHITECTURE §12.1), so the
    /// kernel and audit events of the command go somewhere, and the line
    /// that says which configuration was taken and where the data is.
    pub fn config(&self) -> Result<HostConfig, CliError> {
        let located = self.located()?;
        let config = located.config().clone();
        match latticedb::logging::init(&config.logging_config()?) {
            Ok(()) | Err(latticedb::logging::LoggingError::AlreadyInitialized) => {}
            Err(e) => return Err(CliError::Internal(format!("logging: {e}"))),
        }
        if !self.said.get() {
            self.said.set(true);
            tracing::info!(
                target: "latticedb::host",
                event = "host.config",
                source = %located.source(),
                data = %located.data_dir.display(),
                data_from = match located.data_source {
                    latticedb::locate::DataSource::Config => "host.data_dir",
                    latticedb::locate::DataSource::Flag => "--dir",
                }
            );
        }
        Ok(config)
    }
}

/// The whole CLI: parse, run, write stdout, report on stderr — and write
/// the log out before the process ends (ARCHITECTURE §12.1: the file writer
/// is non-blocking, and a one-shot command would take its last lines with it).
pub fn run(argv: Vec<String>) -> u8 {
    let mut stdout = std::io::stdout();
    let code = match dispatch(&argv, &mut stdout) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("latticedb-cli: {}", e);
            e.exit_code()
        }
    };
    if let Err(e) = latticedb::logging::flush() {
        eprintln!("latticedb-cli: {e}");
        return 3;
    }
    code
}

fn write_text(sink: &mut dyn std::io::Write, text: &str) -> Result<(), CliError> {
    sink.write_all(text.as_bytes())
        .and_then(|()| sink.flush())
        .map_err(|e| CliError::Internal(format!("stdout: {e}")))
}

fn dispatch(argv: &[String], sink: &mut dyn std::io::Write) -> Result<(), CliError> {
    let leading = Args::parse(&global_words(argv)?, &GLOBAL_VALUES, &["help", "version"])
        .map_err(|e| CliError::Usage(e.to_string()))?;
    if leading.has("version") {
        return write_text(
            sink,
            &format!("latticedb-cli {}\n", env!("CARGO_PKG_VERSION")),
        );
    }
    if leading.has("help") {
        return write_text(sink, &usage_text());
    }
    let format = match leading.flag("format") {
        None => Format::Text,
        Some(text) => Format::parse(text)
            .ok_or_else(|| CliError::Usage(FormatError(text.into()).to_string()))?,
    };
    if leading.has("dir") && leading.has("host") {
        return Err(CliError::Usage(
            "--dir and --host are one flag: name the data directory once".into(),
        ));
    }
    if leading.flag("profile").is_some() && leading.flag("config").is_some() {
        return Err(CliError::Usage(
            "--profile and --config are alternatives, not a pair".into(),
        ));
    }
    // The client mode's door (SPEC-02 §12.43 — DEC-43): the connection
    // string is read first; a password in it never reaches a command.
    if let Some(text) = crate::connect::given(leading.flag("connect")) {
        return client_mode(&text, &leading, format, argv, sink);
    }
    if leading.has("password-file") {
        return Err(CliError::Usage(
            "--password-file is for the client mode (--connect / LATTICEDB_URL)".into(),
        ));
    }
    let dir = leading
        .flag("dir")
        .or(leading.flag("host"))
        .map(PathBuf::from);
    let global = Global {
        db: leading.flag("db").map(str::to_string),
        subject: leading.flag("subject").map(str::to_string),
        secrets: leading.flag("secrets").map(PathBuf::from),
        said: std::cell::Cell::new(false),
        located: std::cell::OnceCell::new(),
        request: latticedb::locate::Request {
            config: leading.flag("config").map(PathBuf::from),
            profile: leading.flag("profile").map(str::to_string),
            dir,
        },
    };
    if let Some(subject) = leading.flag("subject") {
        // `--subject` names a subject, and a subject's name is a key.
        crate::session::parse_subject(subject)?;
    }
    if !leading.positional().is_empty() {
        return Err(CliError::Usage(format!(
            "unexpected argument `{}` before the command",
            leading.positional()[0]
        )));
    }
    let command = &argv[global_len(argv)..];
    let Some((verb, rest)) = command.split_first() else {
        return Err(CliError::Usage(format!("no command; try --help\n{USAGE}")));
    };
    if verb == "help" {
        return write_text(sink, &usage_text());
    }
    let mut stream = Out::new(format);
    let result = match verb.as_str() {
        "database" => database(&global, rest, &mut stream),
        "audit" => crate::audit::run(rest, &mut stream),
        "user" => crate::user::run(&global, rest, &mut stream),
        "script" => crate::script::run(&global, rest, &mut stream, sink),
        "shell" => crate::shell::run(&global, rest, &mut stream, sink),
        "verify" => {
            Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            crate::ops::verify(&global, &mut stream)
        }
        // Every data command: opened for the command, closed with it.
        _ => crate::session::Session::once_embedded(&global, |session| {
            crate::command::dispatch(session, crate::command::Mode::OneShot, command, &mut stream)
        }),
    };
    // What ran is printed whatever happens to the rest: e.g. `schema plan`
    // prints its rejection table before returning exit 1.
    let flushed = stream
        .flush_to(sink)
        .map_err(|e| CliError::Internal(format!("stdout: {e}")));
    result?;
    flushed
}

/// The client mode (SPEC-02 §12.43, R5; TASKS.md T-516): one connection, one
/// session, the same verbs as the embedded mode — through `lattice-client`.
/// The verbs that stay local (the server's files: `verify`, export/import,
/// `user *`, `audit *`, `rebuild-from-snapshot`) refuse by name and say so.
fn client_mode(
    text: &str,
    leading: &Args,
    format: Format,
    argv: &[String],
    sink: &mut dyn std::io::Write,
) -> Result<(), CliError> {
    let mut connection =
        crate::connect::read(text).map_err(|refusal| CliError::Usage(refusal.to_string()))?;
    if leading.has("dir") || leading.has("host") {
        return Err(CliError::Usage(
            "--dir/--host name the embedded mode's data directory; --connect is the client \
             mode: one of them"
                .into(),
        ));
    }
    for (flag, why) in [
        ("profile", "a host profile applies to embedded mode only"),
        ("config", "a host config file applies to embedded mode only"),
        (
            "secrets",
            "a local secrets file applies to embedded mode only",
        ),
        (
            "subject",
            "in client mode the subject comes from authentication (`user=<name>` or certificate), not --subject",
        ),
    ] {
        if leading.has(flag) {
            return Err(CliError::Usage(format!(
                "--{flag} cannot be used with --connect: {why}"
            )));
        }
    }
    let password_file = leading.flag("password-file").map(PathBuf::from);
    if let Some(db) = leading.flag("db") {
        match &connection.dbname {
            Some(existing) if existing != db => {
                return Err(CliError::Usage(format!(
                    "the connection string names database `{existing}` and --db names `{db}`: name it once"
                )));
            }
            None => connection.dbname = Some(db.to_string()),
            Some(_) => {}
        }
    }
    if !leading.positional().is_empty() {
        return Err(CliError::Usage(format!(
            "unexpected argument `{}` before the command",
            leading.positional()[0]
        )));
    }
    let command = &argv[global_len(argv)..];
    let Some((verb, rest)) = command.split_first() else {
        return Err(CliError::Usage(format!("no command; try --help\n{USAGE}")));
    };
    if verb == "help" {
        return write_text(sink, &usage_text());
    }
    if let Some(what) = local_only(verb) {
        return Err(CliError::Usage(format!(
            "`{verb}` works on the server's files and is not a client-mode command: {what}"
        )));
    }
    let target = crate::connect::ClientTarget {
        connection,
        password_file,
    };
    let mut stream = Out::new(format);
    let result = match verb.as_str() {
        "script" => crate::script::run_client(&target, rest, &mut stream, sink),
        "shell" => crate::shell::run_client(&target, rest, &mut stream, sink),
        "database" => {
            if rest.first().is_some_and(|sub| {
                matches!(sub.as_str(), "export" | "import" | "rebuild-from-snapshot")
            }) {
                return Err(CliError::Usage(
                    "`database export|import|rebuild-from-snapshot` work on the server's files \
                     and are not client-mode commands: run them on the Host"
                        .into(),
                ));
            }
            let mut client = crate::connect::open(&target)?;
            let outcome = database_client(&mut client, rest, &mut stream);
            let closed = client.bye().map_err(crate::connect::client_error);
            outcome.and(closed)
        }
        _ => crate::session::Session::once_client(&target, |session| {
            crate::command::dispatch(session, crate::command::Mode::OneShot, command, &mut stream)
        }),
    };
    let flushed = stream
        .flush_to(sink)
        .map_err(|e| CliError::Internal(format!("stdout: {e}")));
    result?;
    flushed
}

/// A verb that stays local in the client mode, and the way out.
fn local_only(verb: &str) -> Option<&'static str> {
    match verb {
        "verify" => Some("it opens the database's files as no writer — run it on the Host"),
        "user" => {
            Some("subjects are made out of band, on the Host — `latticedb-cli --dir <dir> user …`")
        }
        "audit" => Some("an audit export reads the Host's log files — run it on the Host"),
        _ => None,
    }
}

/// `database …` over the wire: the operator block's lifecycle frames
/// (SPEC-02 §12.54, §12.56 — DEC-44, DEC-54); the file-only subcommands
/// refuse by name.
pub(crate) fn database_client(
    client: &mut lattice_client::Session<lattice_client::Stream>,
    words: &[String],
    o: &mut Out,
) -> Result<(), CliError> {
    const LOCAL: &str = "`database export|import|rebuild-from-snapshot` work on the server's \
                         files and are not client-mode commands: run them on the Host";
    let Some((sub, rest)) = words.split_first() else {
        return Err(CliError::Usage(
            "database takes: create <key> | list | drop <key> | status <key>".into(),
        ));
    };
    let client = &mut *client;
    match sub.as_str() {
        "list" => {
            Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let listed = client
                .database_list()
                .map_err(crate::connect::client_error)?;
            let rows: Vec<Vec<Dual>> = listed
                .iter()
                .map(|d| {
                    vec![
                        s(d.key.clone()).into(),
                        n(u64::from(d.database_id)).into(),
                        s(d.path.clone()).into(),
                        Value::Bool(d.present).into(),
                    ]
                })
                .collect();
            o.table(&["key", "database_id", "path", "present"], &rows);
        }
        "status" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let status = client
                .database_status(key)
                .map_err(crate::connect::client_error)?;
            let mut fields = vec![
                ("key", s(status.key.clone())),
                ("database_id", n(u64::from(status.database_id))),
                ("path", s(status.path.clone())),
            ];
            match status.manifest {
                Some(m) => {
                    fields.push(("generation", n(m.generation)));
                    fields.push(("snapshot_id", n(m.snapshot_id)));
                    fields.push(("schema_epoch", n(m.schema_epoch)));
                    fields.push(("journal_offset", n(m.journal_offset)));
                    fields.push(("parts", n(m.parts)));
                }
                None if !status.present() => fields.push(("present", Value::Bool(false))),
                None => {}
            }
            o.record(&fields);
        }
        "create" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let created = client
                .database_create(key)
                .map_err(crate::connect::client_error)?;
            o.record(&[
                ("key", s(created.key.clone())),
                ("database_id", n(u64::from(created.database_id))),
                ("path", s(created.path.clone())),
                ("served", s("at once")),
            ]);
        }
        "drop" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let dropped = client
                .database_drop(key)
                .map_err(crate::connect::client_error)?;
            o.record(&[
                ("key", s(dropped.key.clone())),
                ("database_id", n(u64::from(dropped.database_id))),
                ("dropped", Value::Bool(true)),
            ]);
        }
        "export" | "import" | "rebuild-from-snapshot" => return Err(CliError::Usage(LOCAL.into())),
        other => {
            return Err(CliError::Usage(format!(
                "unknown database subcommand `{other}`; create <key> | list | drop <key> | status <key>"
            )));
        }
    }
    Ok(())
}

/// The global flags that take a value.
pub const GLOBAL_VALUES: [&str; 10] = [
    "dir",
    "host",
    "db",
    "profile",
    "config",
    "format",
    "subject",
    "secrets",
    "connect",
    "password-file",
];

/// How many leading words of `argv` are global flags (with their values).
fn global_len(argv: &[String]) -> usize {
    let mut index = 0;
    while let Some(word) = argv.get(index) {
        if !word.starts_with("--") {
            break;
        }
        let name = word.trim_start_matches('-').split('=').next().unwrap_or("");
        index += 1;
        if GLOBAL_VALUES.contains(&name) && !word.contains('=') {
            index += 1;
        }
    }
    index
}

/// The leading global flags, each value flag followed by its value. A value
/// flag without a value — or with another flag where its value should be —
/// is a usage error.
fn global_words(argv: &[String]) -> Result<Vec<String>, CliError> {
    let end = global_len(argv);
    let mut words = Vec::new();
    let mut index = 0;
    while index < end {
        let word = &argv[index];
        let name = word.trim_start_matches('-').split('=').next().unwrap_or("");
        if GLOBAL_VALUES.contains(&name) && !word.contains('=') {
            match argv.get(index + 1) {
                Some(value) if !value.starts_with("--") => {
                    words.push(word.clone());
                    words.push(value.clone());
                }
                Some(value) => {
                    return Err(CliError::Usage(format!(
                        "flag `{word}` needs a value, not `{value}`"
                    )));
                }
                None => return Err(CliError::Usage(format!("flag `{word}` needs a value"))),
            }
            index += 2;
        } else {
            words.push(word.clone());
            index += 1;
        }
    }
    Ok(words)
}

fn s(text: impl Into<String>) -> Value {
    Value::String(text.into())
}

fn n(value: u64) -> Value {
    Value::from(value)
}

fn database(global: &Global, words: &[String], o: &mut Out) -> Result<(), CliError> {
    const SUBS: &str = "database takes: create <key> | list | drop <key> | status <key> | export <key> --to <dir> | import <key> --from <dir> | rebuild-from-snapshot <key> --yes";
    let Some((sub, rest)) = words.split_first() else {
        return Err(CliError::Usage(SUBS.into()));
    };
    match sub.as_str() {
        "create" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let config = global.config()?;
            let mut host = Host::open(global.data_dir()?)?;
            let created = host.create_database(key, &kernel_options(&config, monotonic_clock()))?;
            o.record(&[
                ("key", s(created.key)),
                ("database_id", n(u64::from(created.database_id))),
                ("path", s(created.path.display().to_string())),
                ("served", s("when the Host next starts")),
            ]);
        }
        "list" => {
            Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let host = Host::open(global.data_dir()?)?;
            let rows: Vec<Vec<Dual>> = host
                .list()
                .into_iter()
                .map(|d| {
                    vec![
                        s(d.key).into(),
                        n(u64::from(d.database_id)).into(),
                        s(d.path.display().to_string()).into(),
                        Value::Bool(d.present).into(),
                    ]
                })
                .collect();
            o.table(&["key", "database_id", "path", "present"], &rows);
        }
        "drop" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let mut host = Host::open(global.data_dir()?)?;
            let dropped = host.drop_database(key)?;
            o.record(&[
                ("key", s(dropped.key)),
                ("database_id", n(u64::from(dropped.database_id))),
                ("dropped", Value::Bool(true)),
            ]);
        }
        // SPEC-03 §8, SFT-8.2: the operator's override when the journal is
        // corrupt. Everything committed after the last good snapshot is
        // LOST; the verb says how much, and refuses without `--yes`.
        "rebuild-from-snapshot" => {
            let args =
                Args::parse(rest, &[], &["yes"]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            if !args.has("yes") {
                return Err(CliError::Usage(
                    "rebuild-from-snapshot LOSES every txn committed after the last good snapshot — repeat with --yes"
                        .into(),
                ));
            }
            let config = global.config()?;
            let host = Host::open(global.data_dir()?)?;
            let (database_id, path) = host.resolve(key)?;
            let (kernel, report) = lattice_tx::Kernel::open_rebuild_from_snapshot(
                &path,
                kernel_options(&config, monotonic_clock()),
            )?;
            kernel.close()?;
            o.record(&[
                ("key", s(key)),
                ("database_id", n(u64::from(database_id))),
                ("snapshot_id", n(report.snapshot_id)),
                ("kept_through_lsn", n(report.kept_through_lsn)),
                ("lost_from_lsn", n(report.lost_from_lsn)),
                (
                    "lost_through_lsn",
                    report.lost_through_lsn.map_or(Value::Null, n),
                ),
                ("quarantined_segments", n(report.quarantined.len() as u64)),
                ("rebuilt", Value::Bool(true)),
            ]);
        }
        // SPEC-02 §12.28, §12.42 (DEC-42): the backup — one checkpoint, then
        // a copy of the live file set with its EXPORT; and the restore — the
        // export verified, copied, opened under SPEC-03 §8, registered, and
        // replayed twice like `verify`.
        "export" => {
            let args =
                Args::parse(rest, &["to"], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let Some(to) = args.flag("to") else {
                return Err(CliError::Usage(
                    "`database export` needs --to <dir>: where the export goes".into(),
                ));
            };
            let config = global.config()?;
            let host = Host::open(global.data_dir()?)?;
            let (mut kernel, _) =
                host.open_database(key, kernel_options(&config, monotonic_clock()))?;
            let report = kernel.export(Path::new(to))?;
            o.record(&[
                ("key", s(key)),
                ("database_id", n(u64::from(report.manifest.database_id))),
                ("generation", n(report.manifest.generation)),
                ("snapshot_id", n(report.manifest.snapshot_id)),
                ("created_lsn", n(report.manifest.created_lsn)),
                ("files", n(report.manifest.files.len() as u64)),
                ("bytes", n(report.manifest.bytes())),
                ("list_crc", s(format!("{:08x}", report.manifest.list_crc()))),
                ("path", s(report.dir.display().to_string())),
            ]);
        }
        "import" => {
            let args =
                Args::parse(rest, &["from"], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let Some(from) = args.flag("from") else {
                return Err(CliError::Usage(
                    "`database import` needs --from <dir>: the export to restore".into(),
                ));
            };
            let config = global.config()?;
            let mut host = Host::open(global.data_dir()?)?;
            let imported = host.import_database(
                key,
                Path::new(from),
                &kernel_options(&config, monotonic_clock()),
            )?;
            // Replay identity (SPEC-03 D2) on the restored database — `verify`'s check.
            let base = std::env::temp_dir().join(format!(
                "latticedb-import-{}-{}",
                std::process::id(),
                imported.database_id
            ));
            let checked = crate::ops::verify_copies(&imported.path, &base, &config);
            let _ = std::fs::remove_dir_all(&base);
            let (last_lsn, tag) = checked.map_err(|e| match e {
                    CliError::Failed(reason) => CliError::Failed(format!(
                        "the database was restored and registered, but two replays of it disagree: {reason}"
                    )),
                    other => other,
                })?;
            o.record(&[
                ("key", s(key)),
                ("database_id", n(u64::from(imported.database_id))),
                ("generation", n(imported.generation)),
                ("snapshot_id", n(imported.snapshot_id)),
                ("created_lsn", n(imported.created_lsn)),
                ("files", n(imported.files as u64)),
                ("bytes", n(imported.bytes)),
                ("last_lsn", n(last_lsn)),
                ("state", s(tag)),
                ("path", s(imported.path.display().to_string())),
                ("verified", Value::Bool(true)),
                ("served", s("when the Host next starts")),
            ]);
        }
        "status" => {
            let args = Args::parse(rest, &[], &[]).map_err(|e| CliError::Usage(e.to_string()))?;
            let key = args
                .one_positional("database key")
                .map_err(|e| CliError::Usage(e.to_string()))?;
            let host = Host::open(global.data_dir()?)?;
            let (database_id, path) = host.resolve(key)?;
            let mut fields = vec![
                ("key", s(key)),
                ("database_id", n(u64::from(database_id))),
                ("path", s(path.display().to_string())),
            ];
            if path.join("MANIFEST").exists() {
                let m = manifest::read_manifest(&path)?;
                fields.push(("generation", n(m.generation)));
                fields.push(("snapshot_id", n(m.snapshot_id)));
                fields.push(("schema_epoch", n(m.schema_epoch)));
                fields.push(("journal_offset", n(m.journal_offset)));
                fields.push(("parts", n(m.parts.len() as u64)));
            } else {
                fields.push(("present", Value::Bool(false)));
            }
            o.record(&fields);
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown database subcommand `{other}`; {SUBS}"
            )));
        }
    }
    Ok(())
}
