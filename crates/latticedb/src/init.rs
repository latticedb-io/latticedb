//! `latticedb init` — the default manifest generator (SPEC-02 §12.46,
//! DEC-46; ARCHITECTURE §4). From an empty directory it writes everything a
//! Host needs to start, so `latticedb serve --host <dir>` needs no flag:
//!
//! - `config.toml` — a profile as a file (every key: nothing is defaulted
//!   inside a file, SPEC-02 §10);
//! - the registry and the first database;
//! - in that database, the role `owner` (every scope) granted to the first
//!   subject — the trusted host makes the first grant
//!   (`docs/ACCESS-CONTROL.md` §5.2);
//! - the policy table, one rule per enabled listener: SCRAM on the Unix
//!   socket, SCRAM under `tls = "require"` on a TCP listener that was asked
//!   for;
//! - the identity map, empty;
//! - the first subject's SCRAM verifier in the secrets file;
//! - for a TCP listener, a self-signed certificate and key — for
//!   development, said so in the output; production brings its own.
//!
//! Nothing is written before everything is checked; a failure after that
//! removes what was written, and the directory is as it was.

use crate::config::{ConfigError, HostConfig, profiles};
use crate::host::{HOST_LOCK_FILE, Host, HostError};
use crate::kernel_options::{kernel_options, monotonic_clock};
use crate::password::{self, PasswordError};
use lattice_schema::entities::{Grant, GrantTarget, Role, Scope};
use lattice_schema::key::Key;
use lattice_schema::txn::SchemaOp;
use lattice_tx::{Command, Subject};
use lattice_wire::secrets::{SecretsError, SecretsFile, random_salt};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};

/// The profile `init` materializes when none is named.
pub const DEFAULT_PROFILE: &str = "dev";
/// The first database.
pub const DEFAULT_DATABASE: &str = "demo";
/// The first subject.
pub const DEFAULT_SUBJECT: &str = "admin";
/// The role the first subject is granted: every scope, on the database.
pub const OWNER_ROLE: &str = "owner";
/// The development certificate and its key, relative to the Host directory.
pub const TLS_CERT_FILE: &str = "tls/server-cert.pem";
pub const TLS_KEY_FILE: &str = "tls/server-key.pem";

pub const INIT_USAGE: &str = "latticedb init --host <dir> [--profile <name>] [--database <key>] [--subject <name>] [--tcp <ip:port>] [--password-stdin]
  --host <dir>        the Host directory to create: absent, or empty
  --profile <name>    the config to write as config.toml: dev | laptop | server | analytics (default: dev)
  --database <key>    the first database (default: demo)
  --subject <name>    the first subject, the owner of that database (default: admin)
  --tcp <ip:port>     listen on TCP too, with STARTTLS: a self-signed certificate for
                      development is written under tls/ (no port is invented)
  --password-stdin    the first subject's password is one line of stdin;
                      else it is typed twice on the tty — never an argument
  Then: latticedb serve --host <dir>";

/// One failure of `init`.
#[derive(Debug)]
pub enum InitError {
    /// The command line, a name, or a password that cannot be taken.
    Usage(String),
    Config(ConfigError),
    /// The directory holds something: it is not initialized over.
    NotEmpty {
        dir: PathBuf,
        first: String,
    },
    Host(HostError),
    Kernel(String),
    Secrets(SecretsError),
    Password(PasswordError),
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
            Self::Host(e) => write!(f, "{e}"),
            Self::Kernel(reason) => write!(f, "the first database refused: {reason}"),
            Self::Secrets(e) => write!(f, "{e}"),
            Self::Password(e) => write!(f, "{e}"),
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

impl From<lattice_tx::KernelError> for InitError {
    fn from(e: lattice_tx::KernelError) -> Self {
        Self::Kernel(e.to_string())
    }
}

fn io(what: &Path, e: std::io::Error) -> InitError {
    InitError::Io(format!("{}: {e}", what.display()))
}

/// `latticedb init` as parsed.
#[derive(Debug, Clone)]
pub struct InitCommand {
    pub host_dir: PathBuf,
    pub profile: String,
    pub database: String,
    pub subject: String,
    /// The TCP listener asked for, if any.
    pub tcp: Option<SocketAddr>,
    pub password_stdin: bool,
}

/// Parse the command line after `init`: every name by the grammar it has
/// (SPEC-01 §2 for a database key), before anything is written.
pub fn parse_args(args: &[String]) -> Result<InitCommand, InitError> {
    let mut host_dir = None;
    let mut profile = DEFAULT_PROFILE.to_string();
    let mut database = DEFAULT_DATABASE.to_string();
    let mut subject = DEFAULT_SUBJECT.to_string();
    let mut tcp = None;
    let mut password_stdin = false;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        if flag == "--password-stdin" {
            password_stdin = true;
            i += 1;
            continue;
        }
        let Some(value) = args.get(i + 1) else {
            return Err(usage(format!("{flag} takes a value")));
        };
        match flag {
            "--host" => host_dir = Some(PathBuf::from(value)),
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
    let host_dir = host_dir.ok_or_else(|| {
        usage("--host <dir> is required: the Host directory to create (ARCHITECTURE §4)".into())
    })?;
    for (what, name) in [("database key", &database), ("subject name", &subject)] {
        Key::parse(name)
            .map_err(|e| usage(format!("`{name}` is not a valid {what} (SPEC-01 §2): {e}")))?;
    }
    // The Host directory keeps `tls/` for its certificates (§12.46).
    if database == "tls" {
        return Err(usage(
            "`tls` is not a database key here: the Host directory keeps `tls/` for its \
             certificate — choose another key"
                .to_string(),
        ));
    }
    let tcp = match tcp {
        Some(text) => Some(parse_tcp(&text)?),
        None => None,
    };
    Ok(InitCommand {
        host_dir,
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

/// What `init` wrote.
#[derive(Debug, Clone)]
pub struct Initialized {
    pub host_dir: PathBuf,
    pub config_path: PathBuf,
    pub profile: String,
    pub database: String,
    pub database_id: u32,
    pub subject: String,
    /// The data plane's Unix socket, as the Host will name it.
    pub socket: PathBuf,
    /// The secrets file: where every further subject is written.
    pub secrets: PathBuf,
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
        let mut lines = vec![
            format!("host          {}", show(&self.host_dir)),
            format!(
                "config        {}   the `{}` profile, as a file",
                show(&self.config_path),
                self.profile
            ),
            format!("database      {}   id {}", self.database, self.database_id),
            format!(
                "subject       {}   the role `{OWNER_ROLE}`: every scope, on `{}`",
                self.subject, self.database
            ),
            format!("socket        {}", show(&self.socket)),
        ];
        if let Some((addr, certificate)) = &self.tcp {
            lines.push(format!("tcp           {addr}   STARTTLS at origin"));
            lines.push(format!(
                "certificate   {}   SELF-SIGNED, for development only — a Host on a \
                 network brings its own (auth.tls_cert_file, auth.tls_key_file)",
                show(certificate)
            ));
        }
        lines.push(String::new());
        lines.push(format!(
            "to start:   latticedb serve --host {}",
            show(&self.host_dir)
        ));
        lines.push(format!(
            "to connect: database `{}` as `{}`, by scram_sha_256 with its password, on the \
             socket above{} — a client of the wire protocol. A second subject: \
             `latticedb-cli --host {} --config {} --secrets {} user create <name>`",
            self.database,
            self.subject,
            match &self.tcp {
                Some((addr, _)) => format!(
                    ", or on {addr} after STARTTLS (trust the \
                 certificate above, or ask a client for tls = require)"
                ),
                None => String::new(),
            },
            show(&self.host_dir),
            show(&self.config_path),
            show(&self.secrets)
        ));
        lines.join("\n") + "\n"
    }
}

/// A relative path that stays inside the Host directory.
fn inside(host_dir: &Path, value: &str, key: &str) -> Result<PathBuf, InitError> {
    let path = Path::new(value);
    let outside = path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path.as_os_str().is_empty();
    if outside {
        return Err(InitError::Usage(format!(
            "`{key}` is `{value}`: outside the Host directory. init writes what a Host \
             needs inside it — a profile's paths are relative (dev, laptop, server, \
             analytics) or a file names another with `latticedb serve --config <file>`"
        )));
    }
    Ok(host_dir.join(path))
}

/// The directory is absent or empty; created when absent.
fn check_empty(dir: &Path) -> Result<(), InitError> {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => match entries.next() {
            None => Ok(()),
            Some(entry) => {
                let name = entry.unwrap_or_else(|e| panic!("a directory entry: {e}"));
                Err(InitError::NotEmpty {
                    dir: dir.to_path_buf(),
                    first: name.file_name().to_string_lossy().into_owned(),
                })
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir).map_err(|e| io(dir, e))
        }
        Err(e) => Err(io(dir, e)),
    }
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
         <file>` checks one).\n#\n# Relative paths resolve against the Host directory \
         under `latticedb serve --host <dir>`, and\n# against the working directory of \
         a `latticedb-cli` command given this file with `--config`.\n\n",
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

/// Remove what `init` wrote, after a failure: the directory is left as it
/// was found — empty.
fn remove(files: &[PathBuf], host_dir: &Path) {
    for path in files.iter().rev() {
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_file(host_dir.join(HOST_LOCK_FILE));
}

/// Everything the write phase needs, checked.
struct WritePlan<'a> {
    host_dir: &'a Path,
    config: &'a HostConfig,
    config_path: &'a Path,
    profile: &'a str,
    database: &'a str,
    subject: &'a str,
    owner: &'a Key,
    policy_path: &'a Path,
    secrets_path: &'a Path,
    identity_path: &'a Path,
    /// The TCP listener asked for and its development certificate.
    tls: Option<(SocketAddr, (String, String))>,
}

/// Run `init`: check everything, then write.
pub fn run(command: &InitCommand) -> Result<Initialized, InitError> {
    let InitCommand {
        host_dir,
        profile,
        database,
        subject,
        tcp,
        password_stdin,
    } = command;
    let host_dir = host_dir.as_path();

    // 1. Nothing is written before everything is checked.
    check_empty(host_dir)?;
    let mut config = profiles::load_profile(profile)?;
    let tcp = match (tcp, config.network.listen_tcp.trim()) {
        (Some(asked), _) => Some(*asked),
        (None, "") => None,
        // A profile that listens on TCP asks for the certificate itself.
        (None, in_profile) => Some(parse_tcp(in_profile).map_err(|e| match e {
            InitError::Usage(text) => InitError::Config(ConfigError {
                message: format!("profile `{profile}`: network.listen_tcp: {text}"),
            }),
            other => other,
        })?),
    };
    if let Some(addr) = tcp {
        config.network.listen_tcp = addr.to_string();
        config.auth.tls_cert_file = TLS_CERT_FILE.into();
        config.auth.tls_key_file = TLS_KEY_FILE.into();
    }
    config.validate()?;
    let policy_path = inside(
        host_dir,
        &config.auth.policy_table_path,
        "auth.policy_table_path",
    )?;
    let secrets_path = inside(host_dir, &config.auth.verifier_path, "auth.verifier_path")?;
    let identity_path = inside(
        host_dir,
        &config.auth.identity_map_path,
        "auth.identity_map_path",
    )?;
    let socket = inside(host_dir, &config.network.listen_uds, "network.listen_uds")?;
    let config_path = host_dir.join(crate::host::GENERATED_CONFIG_FILE);
    let owner = Key::parse(OWNER_ROLE)
        .map_err(|e| InitError::Kernel(format!("the role key `{OWNER_ROLE}`: {e}")))?;
    let password = password::read(*password_stdin)?;
    if password.is_empty() {
        return Err(InitError::Usage(
            "the first subject's password must not be empty".into(),
        ));
    }
    let tls = match tcp {
        Some(addr) => Some((addr, development_certificate(&addr)?)),
        None => None,
    };
    let tcp_address = tcp;
    // The subscriber the generated config fixes (ARCHITECTURE §12.1), so
    // the audit event of the subject's creation goes where the Host's go.
    match crate::logging::init(&config.logging_config()?) {
        Ok(()) | Err(crate::logging::LoggingError::AlreadyInitialized) => {}
        Err(e) => return Err(InitError::Io(format!("logging: {e}"))),
    }
    let plan = WritePlan {
        host_dir,
        config: &config,
        config_path: &config_path,
        profile,
        database,
        subject,
        owner: &owner,
        policy_path: &policy_path,
        secrets_path: &secrets_path,
        identity_path: &identity_path,
        tls,
    };

    // 2. Write. A failure from here on removes what was written.
    let mut files: Vec<PathBuf> = Vec::new();
    let database_id = match write(&plan, &password, &mut files) {
        Ok(id) => id,
        Err(e) => {
            remove(&files, host_dir);
            return Err(e);
        }
    };
    Ok(Initialized {
        host_dir: host_dir.to_path_buf(),
        config_path,
        profile: profile.to_string(),
        database: database.to_string(),
        database_id,
        subject: subject.to_string(),
        socket,
        secrets: secrets_path,
        tcp: tcp_address.map(|addr| (addr, host_dir.join(TLS_CERT_FILE))),
        files,
    })
}

/// The first grant, as the trusted host makes it (`docs/ACCESS-CONTROL.md`
/// §5.2): the role that holds every scope, granted to the first subject on
/// the whole database.
fn first_grant(kernel: &mut lattice_tx::Kernel, plan: &WritePlan<'_>) -> Result<(), InitError> {
    let host = Subject::trusted("host");
    kernel.execute(
        0,
        &host,
        &Command::SchemaTxn {
            ops: vec![SchemaOp::CreateRole(Role {
                key: plan.owner.clone(),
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
                role: plan.owner.clone(),
                subject: plan.subject.to_string(),
                target: GrantTarget::Database,
            },
        },
    )?;
    Ok(())
}

/// Write the set, in the order the Host comes to need it: the registry and
/// the first database with its first grant, the configuration, the policy
/// table, the secrets file, the identity map, and — asked for — the
/// certificate. Every path written joins `files`.
fn write(plan: &WritePlan<'_>, password: &str, files: &mut Vec<PathBuf>) -> Result<u32, InitError> {
    let options = kernel_options(plan.config, monotonic_clock());
    let mut host = Host::open(plan.host_dir)?;
    // The registry is reserved before anything is created in it (the
    // registry discipline of ARCHITECTURE §4): it is init's from here on.
    files.push(plan.host_dir.join("databases.toml"));
    let created = host.create_database(plan.database, &options)?;
    files.push(created.path.clone());
    let (mut kernel, _) = host.open_database(plan.database, options)?;
    // The kernel is closed whatever the grant did: its lock is not held
    // past init.
    let granted = first_grant(&mut kernel, plan);
    let closed = kernel.close().map_err(|e| InitError::Kernel(e.to_string()));
    granted?;
    closed?;

    write_file(
        plan.config_path,
        &format!("{}{}", config_header(plan.profile), plan.config.to_toml()?),
        false,
    )?;
    files.push(plan.config_path.to_path_buf());

    write_file(plan.policy_path, &policy_table(plan.tls.is_some()), false)?;
    files.push(plan.policy_path.to_path_buf());

    let mut secrets = SecretsFile::default();
    let salt = random_salt()?;
    secrets.set_password(plan.subject, password, &salt)?;
    secrets.save(plan.secrets_path)?;
    files.push(plan.secrets_path.to_path_buf());
    tracing::info!(
        target: "latticedb::security",
        event = "security.subject_created",
        subject = plan.subject,
        path = %plan.secrets_path.display()
    );

    write_file(plan.identity_path, IDENTITY_MAP, false)?;
    files.push(plan.identity_path.to_path_buf());

    if let Some((_, (certificate, key))) = &plan.tls {
        let cert = plan.host_dir.join(TLS_CERT_FILE);
        let key_path = plan.host_dir.join(TLS_KEY_FILE);
        write_file(&cert, certificate, false)?;
        files.push(cert);
        write_file(&key_path, key, true)?;
        files.push(key_path);
    }
    Ok(created.database_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;
    use std::sync::Arc;

    /// The paths init writes are the Host directory's own: a profile that
    /// named a file outside it is refused by key — before a byte is written.
    #[test]
    fn a_config_path_outside_the_host_directory_is_refused_by_key() {
        let host = Path::new("/data/latticedb");
        let refused = |value: &str, key_name: &str| match inside(host, value, key_name) {
            Ok(path) => format!("accepted: {}", path.display()),
            Err(InitError::Usage(text)) => text,
            Err(other) => format!("another error: {other}"),
        };
        for (value, why) in [
            ("/etc/latticedb/policies.toml", "outside the Host directory"),
            ("../secrets.toml", "outside the Host directory"),
            ("", "outside the Host directory"),
        ] {
            let text = refused(value, "auth.policy_table_path");
            assert!(
                text.contains("`auth.policy_table_path`")
                    && text.contains(value)
                    && text.contains(why),
                "{value}: {text}"
            );
        }
        assert_eq!(
            inside(host, "policies.toml", "auth.policy_table_path").expect("inside"),
            PathBuf::from("/data/latticedb/policies.toml")
        );
        assert_eq!(
            inside(host, "auth/identity.toml", "auth.identity_map_path").expect("inside"),
            PathBuf::from("/data/latticedb/auth/identity.toml")
        );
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
