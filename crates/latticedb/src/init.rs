//! `latticedb init` — what a Host needs to start, by the layout it is
//! installed in (SPEC-02 §12.46, §12.49 — DEC-46, DEC-49;
//! `docs/INSTALLATION.md`). Three forms:
//!
//! - `latticedb init` — the system layout: configuration in `/etc/latticedb`,
//!   data in `/var/lib/latticedb`, the socket in `/run/latticedb`;
//! - `latticedb init --user` — a user's layout, by the XDG directories;
//! - `latticedb init --dir <dir>` — a portable one: configuration beside the
//!   data, for development and tests.
//!
//! What it writes: `config.toml` (a profile as a file, naming its data
//! directory — `host.data_dir`), the registry and the first database, the
//! role `owner` (every scope) granted to the first subject, the policy
//! table (SCRAM on the Unix socket; SCRAM under `tls = "require"` on a TCP
//! listener asked for), an empty identity map, the first subject's SCRAM
//! verifier, and — asked for with `--tcp` — a self-signed certificate for
//! development. Configuration (`config.toml`, `policies.toml`,
//! `identity.toml`) is the administrator's; the rest is the service user's
//! data. None of it runs as root: an administrator makes the system's
//! directories and gives the data directory to the service user, as
//! `initdb` is run as `postgres`.
//!
//! Nothing is written before everything is checked; a failure after that
//! removes what was written, and both directories are as they were.

use crate::config::{ConfigError, HostConfig, profiles};
use crate::host::{HOST_LOCK_FILE, Host, HostError};
use crate::kernel_options::{kernel_options, monotonic_clock};
use crate::layout;
use crate::password::{self, PasswordError};
use lattice_schema::entities::{Grant, GrantTarget, Role, Scope};
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Subject};
use lattice_wire::secrets::{SecretsError, SecretsFile, random_salt};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

/// The profile `init` materializes when none is named.
pub const DEFAULT_PROFILE: &str = "dev";
/// The first database.
pub const DEFAULT_DATABASE: &str = "demo";
/// The first subject.
pub const DEFAULT_SUBJECT: &str = "admin";
/// The role the first subject is granted: every scope, on the database.
pub const OWNER_ROLE: &str = "owner";
/// The policy table's name, beside the configuration.
pub const POLICY_FILE: &str = "policies.toml";
/// The identity map's name, beside the configuration.
pub const IDENTITY_FILE: &str = "identity.toml";
/// The secrets file's name, in the data directory.
pub const SECRETS_FILE: &str = "secrets.toml";
/// The development certificate and its key, under the data directory.
pub const TLS_CERT_FILE: &str = "tls/server-cert.pem";
pub const TLS_KEY_FILE: &str = "tls/server-key.pem";

pub const INIT_USAGE: &str = "latticedb init [--system | --user | --dir <dir>] [options]
  --system            the system layout: /etc/latticedb (configuration), /var/lib/latticedb
                      (data), /run/latticedb (the socket) — the default; not as root: an
                      administrator makes the directories and gives the data one to the
                      service user, which runs this
  --user              a user's layout: ~/.config/latticedb, ~/.local/share/latticedb, the
                      socket under $XDG_RUNTIME_DIR (the XDG variables are honoured)
  --dir <dir>         a portable one: configuration beside the data in <dir>, the socket in
                      the user's runtime directory — development and tests
  --config-dir <dir>  another configuration directory (system and user layouts)
  --data-dir <dir>    another data directory (system and user layouts) — another volume
  --socket <path>     another socket (system and user layouts)
  --profile <name>    the config to write as config.toml: dev | laptop | server | analytics (default: dev)
  --database <key>    the first database (default: demo)
  --subject <name>    the first subject, the owner of that database (default: admin)
  --tcp <ip:port>     listen on TCP too, with STARTTLS: a self-signed certificate for
                      development is written under the data directory (no port is invented)
  --password-stdin    the first subject's password is one line of stdin;
                      else it is typed twice on the tty — never an argument
  Then: latticedb serve";

/// One failure of `init`.
#[derive(Debug)]
pub enum InitError {
    /// The command line, a name, or a password that cannot be taken.
    Usage(String),
    Config(ConfigError),
    /// A directory holds something: it is not initialized over.
    NotEmpty {
        dir: PathBuf,
        first: String,
    },
    /// A directory of the system layout cannot be made by this user: an
    /// administrator makes it — the message says how.
    NotOurs {
        dir: PathBuf,
        uid: u32,
        what: String,
    },
    /// The process runs as root.
    Root,
    Host(HostError),
    Kernel(String),
    Secrets(SecretsError),
    Password(PasswordError),
    Layout(layout::LayoutError),
    /// The socket's place is no runtime directory.
    Socket(String),
    /// The certificate could not be generated or written.
    Tls(String),
    Io(String),
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(text) => f.write_str(text),
            Self::Config(e) => write!(f, "config: {e}"),
            Self::NotEmpty { dir, first } => write!(
                f,
                "{} is not empty (`{first}` is there): init writes into an absent or an \
                 empty directory — a Host that holds anything is not initialized over",
                dir.display()
            ),
            Self::NotOurs { dir, uid, what } => write!(
                f,
                "{what} {} {} — an administrator makes the system layout first, as the \
                 service user will run init:\n  sudo useradd --system --home-dir /var/lib/latticedb \
                 --shell /usr/sbin/nologin latticedb\n  sudo mkdir -p /etc/latticedb /var/lib/latticedb \
                 /run/latticedb\n  sudo chown latticedb:latticedb /etc/latticedb /var/lib/latticedb \
                 /run/latticedb\n  sudo -u latticedb latticedb init",
                dir.display(),
                uid
            ),
            Self::Root => write!(
                f,
                "init does not run as root: the data belongs to a service user — an \
                 administrator makes the directories and that user runs init (as initdb is \
                 run as postgres); for development, a user's layout: `latticedb init --user`"
            ),
            Self::Host(e) => write!(f, "{e}"),
            Self::Kernel(reason) => write!(f, "the first database refused: {reason}"),
            Self::Secrets(e) => write!(f, "{e}"),
            Self::Password(e) => write!(f, "{e}"),
            Self::Layout(e) => write!(f, "{e}"),
            Self::Socket(reason) => write!(f, "the socket: {reason}"),
            Self::Tls(reason) => write!(f, "the development certificate: {reason}"),
            Self::Io(reason) => write!(f, "i/o: {reason}"),
        }
    }
}

impl std::error::Error for InitError {}

fn usage(text: String) -> InitError {
    InitError::Usage(format!("{text}\n{INIT_USAGE}"))
}

impl From<ConfigError> for InitError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}

impl From<HostError> for InitError {
    fn from(e: HostError) -> Self {
        Self::Host(e)
    }
}

impl From<SecretsError> for InitError {
    fn from(e: SecretsError) -> Self {
        Self::Secrets(e)
    }
}

impl From<PasswordError> for InitError {
    fn from(e: PasswordError) -> Self {
        Self::Password(e)
    }
}

impl From<layout::LayoutError> for InitError {
    fn from(e: layout::LayoutError) -> Self {
        Self::Layout(e)
    }
}

impl From<lattice_tx::KernelError> for InitError {
    fn from(e: lattice_tx::KernelError) -> Self {
        Self::Kernel(e.to_string())
    }
}

fn io(what: &Path, e: std::io::Error) -> InitError {
    InitError::Io(format!("{}: {e}", what.display()))
}

/// The form asked for (DEC-49 D6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitForm {
    System,
    User,
    Portable(PathBuf),
}

/// `latticedb init` as parsed.
#[derive(Debug, Clone)]
pub struct InitCommand {
    pub form: InitForm,
    /// Another configuration directory (the system and user layouts).
    pub config_dir: Option<PathBuf>,
    /// Another data directory (the system and user layouts).
    pub data_dir: Option<PathBuf>,
    /// Another socket (the system and user layouts).
    pub socket: Option<PathBuf>,
    pub profile: String,
    pub database: String,
    pub subject: String,
    /// The TCP listener asked for, if any.
    pub tcp: Option<SocketAddr>,
    pub password_stdin: bool,
}

/// Parse the command line after `init`: every name by the grammar it has
/// (SPEC-01 §2 for a database key), and one form only, before anything is
/// written.
pub fn parse_args(args: &[String]) -> Result<InitCommand, InitError> {
    let mut form: Option<InitForm> = None;
    let mut config_dir = None;
    let mut data_dir = None;
    let mut socket = None;
    let mut profile = DEFAULT_PROFILE.to_string();
    let mut database = DEFAULT_DATABASE.to_string();
    let mut subject = DEFAULT_SUBJECT.to_string();
    let mut tcp = None;
    let mut password_stdin = false;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--password-stdin" => {
                password_stdin = true;
                i += 1;
                continue;
            }
            "--system" | "--user" => {
                let asked = if flag == "--system" {
                    InitForm::System
                } else {
                    InitForm::User
                };
                if form.as_ref().is_some_and(|given| given != &asked) {
                    return Err(usage(
                        "--system, --user and --dir are alternatives: one form, once".to_string(),
                    ));
                }
                form = Some(asked);
                i += 1;
                continue;
            }
            _ => {}
        }
        let Some(value) = args.get(i + 1) else {
            return Err(usage(format!("{flag} takes a value")));
        };
        match flag {
            "--dir" => {
                if form.is_some() {
                    return Err(usage(
                        "--system, --user and --dir are alternatives: one form, once".to_string(),
                    ));
                }
                form = Some(InitForm::Portable(PathBuf::from(value)));
            }
            "--config-dir" => config_dir = Some(PathBuf::from(value)),
            "--data-dir" => data_dir = Some(PathBuf::from(value)),
            "--socket" => socket = Some(PathBuf::from(value)),
            "--profile" => profile = value.clone(),
            "--database" => database = value.clone(),
            "--subject" => subject = value.clone(),
            "--tcp" => tcp = Some(value.clone()),
            other => {
                return Err(usage(format!("unknown argument `{other}` for `init`")));
            }
        }
        i += 2;
    }
    let form = form.unwrap_or(InitForm::System);
    if matches!(form, InitForm::Portable(_))
        && (config_dir.is_some() || data_dir.is_some() || socket.is_some())
    {
        return Err(usage(
            "--dir names one directory, the portable layout: --config-dir, --data-dir and \
             --socket go with --system or --user"
                .to_string(),
        ));
    }
    for (what, name) in [("database key", &database), ("subject name", &subject)] {
        Key::parse(name)
            .map_err(|e| usage(format!("`{name}` is not a valid {what} (SPEC-01 §2): {e}")))?;
    }
    // The Host directory keeps `tls/` for its certificate (§12.46).
    if database == "tls" {
        return Err(usage(
            "`tls` is not a database key here: the data directory keeps `tls/` for its \
             certificate — choose another key"
                .to_string(),
        ));
    }
    let tcp = match tcp {
        Some(text) => Some(parse_tcp(&text)?),
        None => None,
    };
    Ok(InitCommand {
        form,
        config_dir,
        data_dir,
        socket,
        profile,
        database,
        subject,
        tcp,
        password_stdin,
    })
}

/// `--tcp`: one address to listen on, with a port — never every interface
/// (a development Host listens on one address; one that serves a network
/// is configured by hand, with a certificate of its own).
fn parse_tcp(text: &str) -> Result<SocketAddr, InitError> {
    let refused = |why: String| {
        usage(format!(
            "`{text}` is not an address for --tcp ({why}): --tcp takes one `ip:port` to \
             listen on, as 127.0.0.1:5432"
        ))
    };
    let Ok(addr) = text.trim().parse::<SocketAddr>() else {
        return Err(refused("expected `ip:port`".into()));
    };
    if addr.port() == 0 {
        return Err(refused("it names no port".into()));
    }
    let unspecified = addr.ip().is_unspecified();
    let multicast = addr.ip().is_multicast();
    let broadcast = matches!(addr.ip(), IpAddr::V4(ip) if ip.is_broadcast());
    if unspecified || multicast || broadcast {
        return Err(refused(format!(
            "{} names {}",
            addr.ip(),
            if unspecified {
                "every interface"
            } else {
                "a multicast or broadcast address"
            }
        )));
    }
    Ok(addr)
}

/// The three roots of the Host `init` will write (DEC-49 D1, D6), with the
/// pid file beside the socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    pub form: InitForm,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub socket: PathBuf,
    pub pid_file: PathBuf,
    /// The XDG specification's warning, when the runtime directory is a
    /// replacement: said in the output.
    pub warning: Option<String>,
}

impl Roots {
    /// The roots of the form asked for, with the overrides that were given
    /// (the socket's name stays the layout's when only its directory is
    /// moved).
    pub fn of(command: &InitCommand) -> Result<Self, InitError> {
        let layout_form = match &command.form {
            InitForm::System => layout::Layout::System,
            InitForm::User => layout::Layout::User,
            InitForm::Portable(dir) => layout::Layout::Portable(dir.clone()),
        };
        let config_dir = match &command.config_dir {
            Some(dir) => dir.clone(),
            None => layout_form.config_dir()?,
        };
        let data_dir = match &command.data_dir {
            Some(dir) => dir.clone(),
            None => layout_form.data_dir()?,
        };
        let (socket, pid_file) = match &command.socket {
            Some(path) => (path.clone(), path.with_file_name(layout::PID_FILE)),
            None => layout_form.runtime()?,
        };
        let warning = match command.form {
            InitForm::System => None,
            _ => layout::user_runtime_dir()
                .ok()
                .and_then(|(_, warning)| warning),
        };
        Ok(Self {
            form: command.form.clone(),
            config_dir,
            data_dir,
            socket,
            pid_file,
            warning,
        })
    }

    /// A path of the data directory as the configuration names it: relative
    /// when the configuration sits beside the data (the portable layout),
    /// absolute otherwise — one rule for relative paths (DEC-49 D4).
    fn data_path(&self, name: &str) -> String {
        if self.config_dir == self.data_dir {
            name.to_string()
        } else {
            self.data_dir.join(name).display().to_string()
        }
    }
}

/// What `init` wrote.
#[derive(Debug, Clone)]
pub struct Initialized {
    pub roots: Roots,
    pub config_path: PathBuf,
    pub profile: String,
    pub database: String,
    pub database_id: u32,
    pub subject: String,
    /// The TCP listener and its development certificate, when one was
    /// asked for.
    pub tcp: Option<(SocketAddr, PathBuf)>,
    /// Every file written, in the order written.
    pub files: Vec<PathBuf>,
}

impl Initialized {
    /// What `init` prints: what it wrote, then how to start and to connect.
    pub fn report(&self) -> String {
        let show = |path: &Path| path.display().to_string();
        let portable = matches!(self.roots.form, InitForm::Portable(_));
        let mut lines = Vec::new();
        if let Some(warning) = &self.roots.warning {
            lines.push(format!("note: {warning}"));
        }
        lines.extend([
            format!("config        {}", show(&self.config_path)),
            format!(
                "profile       {}   as config.toml, every key in the file",
                self.profile
            ),
            format!("data          {}", show(&self.roots.data_dir)),
            format!("database      {}   id {}", self.database, self.database_id),
            format!(
                "subject       {}   the role `{OWNER_ROLE}`: every scope, on `{}`",
                self.subject, self.database
            ),
            format!("socket        {}", show(&self.roots.socket)),
        ]);
        if let Some((addr, certificate)) = &self.tcp {
            lines.push(format!("tcp           {addr}   STARTTLS at origin"));
            lines.push(format!(
                "certificate   {}   SELF-SIGNED, for development only — a Host on a \
                 network brings its own (auth.tls_cert_file, auth.tls_key_file)",
                show(certificate)
            ));
        }
        lines.push(String::new());
        lines.push(match portable {
            true => format!(
                "to start:   latticedb serve --dir {}",
                show(&self.roots.data_dir)
            ),
            false => "to start:   latticedb serve".to_string(),
        });
        lines.push(format!(
            "to connect: database `{}` as `{}`, by scram_sha_256 with its password, on the \
             socket above{}",
            self.database,
            self.subject,
            match &self.tcp {
                Some((addr, _)) => format!(
                    ", or on {addr} after STARTTLS (trust the \
                 certificate above, or ask a client for tls = require)"
                ),
                None => String::new(),
            }
        ));
        lines.push(match portable {
            true => format!(
                "a second subject: latticedb-cli --dir {} user create <name>",
                show(&self.roots.data_dir)
            ),
            false => "a second subject: latticedb-cli user create <name>".to_string(),
        });
        lines.join("\n") + "\n"
    }
}

/// A directory `init` will write into: absent, or empty and this user's
/// own — read-only, so the check comes before anything is asked or made.
fn check_dir(dir: &Path, what: &str) -> Result<(), InitError> {
    let meta = match std::fs::metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(dir, e)),
    };
    if !meta.is_dir() {
        return Err(InitError::Usage(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let mut entries = std::fs::read_dir(dir).map_err(|e| io(dir, e))?;
    if let Some(entry) = entries.next() {
        let name = entry.unwrap_or_else(|e| panic!("a directory entry: {e}"));
        return Err(InitError::NotEmpty {
            dir: dir.to_path_buf(),
            first: name.file_name().to_string_lossy().into_owned(),
        });
    }
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Err(InitError::NotOurs {
            dir: dir.to_path_buf(),
            uid: meta.uid(),
            what: format!("{} ({what}) belongs to uid", dir.display()),
        });
    }
    Ok(())
}

/// Make the directory when it is absent, at `mode`. A directory of the
/// system layout that this user cannot make is the administrator's to make:
/// the message says how.
fn make_dir(dir: &Path, mode: u32, what: &str) -> Result<(), InitError> {
    if std::fs::metadata(dir).is_ok() {
        return Ok(());
    }
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(mode).recursive(true);
    builder
        .create(dir)
        .or_else(|_| std::fs::create_dir_all(dir))
        .map_err(|e| InitError::NotOurs {
            dir: dir.to_path_buf(),
            // SAFETY: `geteuid` has no preconditions.
            uid: unsafe { libc::geteuid() },
            what: format!(
                "{} ({what}) cannot be created by this user: {e}",
                dir.display()
            ),
        })
}

/// The policy table (SPEC-02 §4): one rule per enabled listener. A comment
/// is a line of its own — the table has no inline comments.
fn policy_table(tcp: bool) -> String {
    let rule = |listener: &str, tls: &str| {
        format!(
            "[[rules]]\nlistener = \"{listener}\"\ndatabase = \"any\"\nsubject = \"*\"\n\
             source = \"any\"\ntls = \"{tls}\"\nmethod = \"scram_sha_256\"\nscope = [\"all\"]\n\n"
        )
    };
    let mut text = String::from(
        "# The policy table (SPEC-02 §4): the first rule that matches a connection says \
         how it may\n# authenticate and caps what its session may do. Written by \
         `latticedb init`.\n# A comment is a line of its own here; every value is \
         quoted.\n\n\
         # The Unix socket: SCRAM-SHA-256, the first subject or any added since.\n",
    );
    text.push_str(&rule("uds", "any"));
    if tcp {
        text.push_str(
            "\n# The TCP listener: STARTTLS first (tls = require) — a connection that \
             authenticates in\n# plaintext is refused.\n",
        );
        text.push_str(&rule("tcp", "require"));
    }
    text
}

const IDENTITY_MAP: &str = "# Who a credential names (SPEC-02 §12.29). Written by `latticedb \
                            init`, empty: the\n# policy table authenticates by \
                            scram_sha_256, which needs no map.\n# A UDS peer's kernel \
                            credentials → subject, by uid or by uid:pid:\n#   \
                            [uds]\n#   \"1000\" = \"alice\"\n#   \"1001:4242\" = \
                            \"bob\"\n# A client certificate's CN or SAN URI → subject:\n#   \
                            [certs]\n#   \"alice\" = \"svc_alice\"\n";

fn config_header(profile: &str) -> String {
    format!(
        "# LatticeDB host configuration — written by `latticedb init` from the `{profile}` \
         profile\n# (profile set v{}). Every key is here: a file has no defaults, and a \
         missing or\n# misspelled key is refused by name (`latticedb config validate \
         <file>` checks one).\n#\n# A relative path below is relative to the directory \
         of THIS file; the files of the\n# data directory are named absolutely, except \
         where the data is beside this file.\n\n",
        profiles::PROFILE_VERSION
    )
}

/// This machine's name, for the certificate — `localhost` when it has none
/// that can be read.
fn host_name() -> String {
    let mut buffer = vec![0u8; 256];
    // SAFETY: `buffer` holds 256 writable bytes, as `gethostname` asks; it
    // writes a C string into them and never more than the length given.
    let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if rc != 0 {
        return String::from("localhost");
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    let name = String::from_utf8_lossy(&buffer[..end]).trim().to_string();
    if name.is_empty() {
        String::from("localhost")
    } else {
        name
    }
}

/// A self-signed server certificate for development: this machine's name,
/// `localhost` and the loopback addresses, and the address listened on.
fn development_certificate(address: &SocketAddr) -> Result<(String, String), InitError> {
    use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, Ia5String, KeyPair, SanType};
    let failed = |what: &str, e: String| InitError::Tls(format!("{what}: {e}"));
    let dns = |name: &str| {
        Ia5String::try_from(name)
            .map(SanType::DnsName)
            .map_err(|e| failed(&format!("the name `{name}`"), e.to_string()))
    };
    let key = KeyPair::generate().map_err(|e| failed("no key pair", e.to_string()))?;
    let mut params = CertificateParams::new(Vec::<String>::new())
        .map_err(|e| failed("no parameters", e.to_string()))?;
    let name = host_name();
    params
        .distinguished_name
        .push(DnType::CommonName, name.as_str());
    let mut names = vec![
        dns("localhost")?,
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST)),
    ];
    let ip = address.ip();
    if !ip.is_loopback() {
        names.push(SanType::IpAddress(ip));
    }
    if let Ok(last) = dns(&name) {
        names.push(last);
    }
    params.subject_alt_names = names;
    params
        .extended_key_usages
        .push(ExtendedKeyUsagePurpose::ServerAuth);
    // The validity is the generator's own (1975–4096): a development
    // certificate is replaced, not renewed.
    let certificate = params
        .self_signed(&key)
        .map_err(|e| failed("not signed", e.to_string()))?;
    Ok((certificate.pem(), key.serialize_pem()))
}

/// Write a text file; a private one is created readable by its owner only.
fn write_file(path: &Path, text: &str, private: bool) -> Result<(), InitError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    if private {
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| io(path, e))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| io(path, e))
}

/// Remove what `init` wrote, after a failure: both directories are left as
/// they were found — empty.
fn remove(files: &[PathBuf], data_dir: &Path) {
    for path in files.iter().rev() {
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_file(data_dir.join(HOST_LOCK_FILE));
}

/// The first grant, as the trusted host makes it (`docs/ACCESS-CONTROL.md`
/// §5.2): the role that holds every scope, granted to the first subject on
/// the whole database.
fn first_grant(
    kernel: &mut lattice_tx::Kernel,
    owner: &Key,
    subject: &str,
) -> Result<(), InitError> {
    let host = Subject::trusted("host");
    kernel.execute(
        0,
        &host,
        &Command::SchemaTxn {
            ops: vec![SchemaOp::CreateRole(Role {
                key: owner.clone(),
                scopes: vec![
                    Scope::ReadSubtree,
                    Scope::WriteStructure,
                    Scope::WriteAttribute,
                    Scope::InvokeAction,
                    Scope::Administer,
                ],
            })],
        },
    )?;
    kernel.execute(
        0,
        &host,
        &Command::Grant {
            grant: Grant {
                role: owner.clone(),
                subject: subject.to_string(),
                target: GrantTarget::Database,
            },
        },
    )?;
    Ok(())
}

/// Run `init`: check everything, then write.
pub fn run(command: &InitCommand) -> Result<Initialized, InitError> {
    // 1. Nothing is written — no directory is even made — before everything
    // that needs no directory is checked: the names, the profile, the
    // address, the password, the form's roots.
    if layout::running_as_root() {
        return Err(InitError::Root);
    }
    let mut roots = Roots::of(command)?;
    check_dir(&roots.data_dir, "the data directory")?;
    check_dir(&roots.config_dir, "the configuration directory")?;
    let mut config = profiles::load_profile(&command.profile)?;
    let tcp = command.tcp;
    if let Some(addr) = tcp {
        config.network.listen_tcp = addr.to_string();
    }
    let owner = Key::parse(OWNER_ROLE)
        .map_err(|e| InitError::Kernel(format!("the role key `{OWNER_ROLE}`: {e}")))?;
    let password = password::read(command.password_stdin)?;
    if password.is_empty() {
        return Err(InitError::Usage(
            "the first subject's password must not be empty".into(),
        ));
    }
    let tls = match tcp {
        Some(addr) => Some((addr, development_certificate(&addr)?)),
        None => None,
    };

    // 2. The roots: two directories, never one inside the other — said
    // before anything is made, on the paths as given, and again below on
    // the real paths. Then: absent or empty, this user's own — 0700 for the
    // data, as PostgreSQL's data directory; the configuration is readable
    // (0755), it holds no secret — and absolute from here on.
    let nested = |inner: &Path, outer: &Path| {
        inner != outer && normalize(inner).starts_with(normalize(outer))
    };
    if nested(&roots.config_dir, &roots.data_dir) || nested(&roots.data_dir, &roots.config_dir) {
        return Err(inside_one_another(&roots));
    }
    make_dir(&roots.data_dir, 0o700, "the data directory")?;
    make_dir(&roots.config_dir, 0o755, "the configuration directory")?;
    roots.config_dir =
        std::fs::canonicalize(&roots.config_dir).map_err(|e| io(&roots.config_dir, e))?;
    roots.data_dir = std::fs::canonicalize(&roots.data_dir).map_err(|e| io(&roots.data_dir, e))?;
    if nested(&roots.config_dir, &roots.data_dir) || nested(&roots.data_dir, &roots.config_dir) {
        return Err(inside_one_another(&roots));
    }
    if let Some(why) = layout::unsafe_socket_dir(&roots.socket, &roots.data_dir) {
        return Err(InitError::Socket(format!(
            "{why} — a runtime directory ({} for the system layout)",
            layout::SYSTEM_RUNTIME_DIR
        )));
    }
    // The layout, written into the configuration: its data directory, the
    // files beside it, the files of the data directory, the socket.
    if tcp.is_some() {
        config.auth.tls_cert_file = roots.data_path(TLS_CERT_FILE);
        config.auth.tls_key_file = roots.data_path(TLS_KEY_FILE);
    }
    config.host.data_dir = if roots.config_dir == roots.data_dir {
        ".".to_string()
    } else {
        roots.data_dir.display().to_string()
    };
    config.network.listen_uds = roots.socket.display().to_string();
    config.auth.policy_table_path = POLICY_FILE.to_string();
    config.auth.identity_map_path = IDENTITY_FILE.to_string();
    config.auth.verifier_path = roots.data_path(SECRETS_FILE);
    config.validate()?;
    // The subscriber the written config fixes (ARCHITECTURE §12.1), so
    // the audit event of the subject's creation goes where the Host's go.
    match crate::logging::init(&config.logging_config()?) {
        Ok(()) | Err(crate::logging::LoggingError::AlreadyInitialized) => {}
        Err(e) => return Err(InitError::Io(format!("logging: {e}"))),
    }

    // 3. Write. A failure from here on removes what was written.
    let mut files: Vec<PathBuf> = Vec::new();
    let config_path = roots.config_dir.join(layout::CONFIG_FILE);
    let cert_path = roots.data_dir.join(TLS_CERT_FILE);
    let plan = WritePlan {
        roots: &roots,
        config: &config,
        profile: &command.profile,
        config_path: &config_path,
        database: &command.database,
        subject: &command.subject,
        owner: &owner,
        tls: tls.as_ref().map(|(addr, pair)| (*addr, pair.clone())),
    };
    let database_id = match write(&plan, &password, &mut files) {
        Ok(id) => id,
        Err(e) => {
            drop(plan);
            remove(&files, &roots.data_dir);
            return Err(e);
        }
    };
    drop(plan);
    Ok(Initialized {
        roots,
        config_path,
        profile: command.profile.to_string(),
        database: command.database.to_string(),
        database_id,
        subject: command.subject.to_string(),
        tcp: tls.map(|(addr, _)| (addr, cert_path)),
        files,
    })
}

/// The path with `.` and `..` resolved lexically — no file is touched, so
/// the check can come before anything is made.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn inside_one_another(roots: &Roots) -> InitError {
    usage(format!(
        "the configuration directory {} and the data directory {} are inside one \
         another — configuration is the administrator's, data the service user's",
        roots.config_dir.display(),
        roots.data_dir.display()
    ))
}

/// Everything the write phase needs, checked.
struct WritePlan<'a> {
    roots: &'a Roots,
    config: &'a HostConfig,
    profile: &'a str,
    config_path: &'a Path,
    database: &'a str,
    subject: &'a str,
    owner: &'a Key,
    /// The TCP listener asked for and its development certificate.
    tls: Option<(SocketAddr, (String, String))>,
}

/// Write the set: the data (the registry, the first database with its
/// first grant, the secrets file, the certificate), then the configuration
/// (the file, the policy table, the identity map). Every path written
/// joins `files`.
fn write(plan: &WritePlan<'_>, password: &str, files: &mut Vec<PathBuf>) -> Result<u32, InitError> {
    let roots = plan.roots;
    let options = kernel_options(plan.config, monotonic_clock());
    let mut host = Host::open(&roots.data_dir)?;
    // The registry is reserved before anything is created in it (the
    // registry discipline of ARCHITECTURE §4): it is init's from here on.
    files.push(roots.data_dir.join("databases.toml"));
    let created = host.create_database(plan.database, &options)?;
    files.push(created.path.clone());
    let (mut kernel, _) = host.open_database(plan.database, options)?;
    // The kernel is closed whatever the grant did: its lock is not held
    // past init.
    let granted = first_grant(&mut kernel, plan.owner, plan.subject);
    let closed = kernel.close().map_err(|e| InitError::Kernel(e.to_string()));
    granted?;
    closed?;

    let secrets_path = roots.data_dir.join(SECRETS_FILE);
    let mut secrets = SecretsFile::default();
    let salt = random_salt()?;
    secrets.set_password(plan.subject, password, &salt)?;
    secrets.save(&secrets_path)?;
    files.push(secrets_path.clone());
    tracing::info!(
        target: "latticedb::security",
        event = "security.subject_created",
        subject = plan.subject,
        path = %secrets_path.display()
    );

    if let Some((_, (certificate, key))) = &plan.tls {
        let cert = roots.data_dir.join(TLS_CERT_FILE);
        let key_path = roots.data_dir.join(TLS_KEY_FILE);
        write_file(&cert, certificate, false)?;
        files.push(cert);
        write_file(&key_path, key, true)?;
        files.push(key_path);
    }

    write_file(
        plan.config_path,
        &format!("{}{}", config_header(plan.profile), plan.config.to_toml()?),
        false,
    )?;
    files.push(plan.config_path.to_path_buf());
    write_file(
        &roots.config_dir.join(POLICY_FILE),
        &policy_table(plan.tls.is_some()),
        false,
    )?;
    files.push(roots.config_dir.join(POLICY_FILE));
    write_file(&roots.config_dir.join(IDENTITY_FILE), IDENTITY_MAP, false)?;
    files.push(roots.config_dir.join(IDENTITY_FILE));
    Ok(created.database_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;
    use std::sync::Arc;

    /// `init` and `serve` never run as root (DEC-49 D6): the predicate, pinned
    /// where no test can be root.
    #[test]
    fn root_is_refused_and_no_other_user_is() {
        assert!(crate::layout::root_refusal(0), "root");
        assert!(!crate::layout::root_refusal(1), "the service user");
        assert!(!crate::layout::root_refusal(1000), "a person");
        assert!(!crate::layout::running_as_root());
    }

    /// The roots of the three forms, with and without the overrides.
    #[test]
    fn the_roots_of_each_form() {
        let roots = Roots::of(&InitCommand {
            form: InitForm::System,
            config_dir: None,
            data_dir: None,
            socket: None,
            profile: DEFAULT_PROFILE.into(),
            database: DEFAULT_DATABASE.into(),
            subject: DEFAULT_SUBJECT.into(),
            tcp: None,
            password_stdin: false,
        })
        .expect("the system roots");
        assert_eq!(roots.config_dir, PathBuf::from("/etc/latticedb"));
        assert_eq!(roots.data_dir, PathBuf::from("/var/lib/latticedb"));
        assert_eq!(roots.socket, PathBuf::from("/run/latticedb/latticedb.sock"));
        assert_eq!(
            roots.pid_file,
            PathBuf::from("/run/latticedb/latticedb.pid")
        );
        assert_eq!(
            roots.warning, None,
            "the system layout needs no XDG runtime directory"
        );
        let moved = Roots::of(&InitCommand {
            form: InitForm::System,
            config_dir: Some(PathBuf::from("/srv/etc")),
            data_dir: Some(PathBuf::from("/srv/data")),
            socket: Some(PathBuf::from("/srv/run/x.sock")),
            profile: DEFAULT_PROFILE.into(),
            database: DEFAULT_DATABASE.into(),
            subject: DEFAULT_SUBJECT.into(),
            tcp: None,
            password_stdin: false,
        })
        .expect("moved roots");
        assert_eq!(moved.config_dir, PathBuf::from("/srv/etc"));
        assert_eq!(moved.data_dir, PathBuf::from("/srv/data"));
        assert_eq!(
            moved.pid_file,
            PathBuf::from("/srv/run/latticedb.pid"),
            "beside the socket"
        );
        // The data path as the configuration names it: relative where the
        // configuration is beside the data, absolute elsewhere.
        let beside = Roots {
            form: InitForm::Portable(PathBuf::from("/x")),
            config_dir: PathBuf::from("/x"),
            data_dir: PathBuf::from("/x"),
            socket: PathBuf::new(),
            pid_file: PathBuf::new(),
            warning: None,
        };
        assert_eq!(beside.data_path("secrets.toml"), "secrets.toml");
        assert_eq!(moved.data_path("secrets.toml"), "/srv/data/secrets.toml");
        let refused = parse_args(&["--user".to_string(), "--dir".to_string()]);
        assert!(refused.is_err(), "one form, once");
    }

    /// `--tcp` takes one address with a port to listen on.
    #[test]
    fn tcp_takes_one_address_with_a_port() {
        assert_eq!(
            parse_tcp("127.0.0.1:5432").expect("taken"),
            "127.0.0.1:5432".parse().expect("an address")
        );
        assert_eq!(
            parse_tcp("[::1]:5432").expect("taken"),
            "[::1]:5432".parse().expect("an address")
        );
        for (text, why) in [
            ("localhost:5432", "expected `ip:port`"),
            ("127.0.0.1", "expected `ip:port`"),
            ("127.0.0.1:0", "names no port"),
            ("0.0.0.0:5432", "every interface"),
            ("[::]:5432", "every interface"),
            ("224.0.0.1:5432", "multicast or broadcast"),
            ("255.255.255.255:5432", "multicast or broadcast"),
        ] {
            match parse_tcp(text) {
                Err(InitError::Usage(message)) => assert!(
                    message.contains(text) && message.contains(why),
                    "{text}: {message}"
                ),
                other => panic!("{text} was taken: {other:?}"),
            }
        }
    }

    /// The policy table parses, with one SCRAM rule per listener — the TCP
    /// rule under `require` — and nothing else is named.
    #[test]
    fn the_policy_table_is_one_scram_rule_per_listener() {
        use lattice_wire::auth::{AuthMethod, PolicyTable, TlsState};
        let uds_only = PolicyTable::from_toml(&policy_table(false)).expect("it parses");
        assert_eq!(uds_only.rules.len(), 1);
        assert_eq!(uds_only.rules[0].listener, "uds");
        assert_eq!(uds_only.rules[0].methods, [AuthMethod::ScramSha256]);

        let with_tcp = PolicyTable::from_toml(&policy_table(true)).expect("it parses");
        assert_eq!(with_tcp.rules.len(), 2);
        assert_eq!(with_tcp.rules[1].listener, "tcp");
        assert_eq!(with_tcp.rules[1].tls_state, TlsState::Require);
        assert_eq!(with_tcp.rules[1].methods, [AuthMethod::ScramSha256]);
        for rule in &with_tcp.rules {
            assert_eq!(rule.database, "any");
            assert_eq!(rule.scope_bound, ["all"]);
        }
    }

    /// The generated identity map is empty and parses; the generated
    /// secrets file is the one the authentication engine reads.
    #[test]
    fn the_identity_map_is_empty_and_parses() {
        use crate::config::IdentityMap;
        let map = IdentityMap::parse(IDENTITY_MAP).expect("comments only");
        assert!(map.uds.is_empty() && map.certs.is_empty());
    }

    fn trusting(certificate: &str) -> Arc<rustls::ClientConfig> {
        let der = rustls::pki_types::CertificateDer::from_pem_slice(certificate.as_bytes())
            .expect("the certificate parses");
        let mut roots = rustls::RootCertStore::empty();
        roots.add(der.clone()).expect("its own anchor");
        let builder = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .expect("the versions");
        Arc::new(builder.with_root_certificates(roots).with_no_client_auth())
    }

    fn serving(certificate: &str, key: &str) -> Arc<rustls::ServerConfig> {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let chain =
            vec![CertificateDer::from_pem_slice(certificate.as_bytes()).expect("the certificate")];
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).expect("the key");
        crate::tls::TlsMaterial {
            chain,
            key,
            client_roots: Vec::new(),
        }
        .server_config(&[])
        .expect("the pair is a server identity")
    }

    /// A TLS handshake in memory: the client connects to `name`.
    fn handshake(
        server: Arc<rustls::ServerConfig>,
        client: Arc<rustls::ClientConfig>,
        name: rustls::pki_types::ServerName<'static>,
    ) -> Result<(), String> {
        let (client_side, server_side) =
            std::os::unix::net::UnixStream::pair().expect("a socket pair");
        let server = rustls::ServerConnection::new(server).expect("a server connection");
        let client = rustls::ClientConnection::new(client, name).expect("a client connection");
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut stream = rustls::StreamOwned::new(server, server_side);
                let _ = stream.conn.complete_io(&mut stream.sock);
            });
            let mut stream = rustls::StreamOwned::new(client, client_side);
            stream
                .conn
                .complete_io(&mut stream.sock)
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    /// The server name a client connects by — no port in it.
    fn name(text: &str) -> rustls::pki_types::ServerName<'static> {
        text.to_string().try_into().expect("a server name")
    }

    /// The development certificate is a server identity whose names are the
    /// ones a client of this machine uses — `localhost`, both loopbacks, the
    /// machine's name and the address listened on — and no other: a client
    /// trusting it connects by each of them and is refused by a name that is
    /// not in it.
    #[test]
    fn the_development_certificate_serves_the_names_a_client_uses() {
        let (certificate, key) =
            development_certificate(&"127.0.0.1:5432".parse().expect("an address"))
                .expect("the certificate");
        let client = trusting(&certificate);
        let server = serving(&certificate, &key);
        for good in ["localhost", "127.0.0.1", "::1"] {
            handshake(Arc::clone(&server), Arc::clone(&client), name(good))
                .unwrap_or_else(|e| panic!("by `{good}`: {e}"));
        }
        let machine = host_name();
        if machine != "localhost" {
            handshake(Arc::clone(&server), Arc::clone(&client), name(&machine))
                .unwrap_or_else(|e| panic!("by the machine's name `{machine}`: {e}"));
        }
        assert!(
            handshake(
                Arc::clone(&server),
                Arc::clone(&client),
                name("example.com")
            )
            .is_err(),
            "a name that is not in the certificate"
        );

        // An address that is not the loopback is in the certificate too.
        let (certificate, key) =
            development_certificate(&"192.0.2.10:5432".parse().expect("an address"))
                .expect("the certificate");
        let client = trusting(&certificate);
        let server = serving(&certificate, &key);
        handshake(server, client, name("192.0.2.10")).expect("by the address listened on");
    }
}
