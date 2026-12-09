//! The connection string (SPEC-02 §12.43 — DEC-43; TASKS.md T-513): the two
//! forms PostgreSQL has, and nothing invented.
//!
//! ```text
//! latticedb://[user[:password]@][host][:port][/dbname][?key=value&key=value…]
//! key=value[key=value…]
//! ```
//!
//! Keys: `host`, `port`, `dbname`, `user`, `tls`, `tls_ca`, `tls_cert`,
//! `tls_key`, `connect_timeout_ms` — and `password`, which the library
//! accepts and the tool does not take from its command line. The userinfo
//! is the user alone (R6, verbatim): the password has one place, the
//! `password` key, in either form's query-like part. A Unix socket is
//! `host=<socket path>`; in the URL form that key goes in the query, the
//! authority then empty — PostgreSQL's own way. No port has a default (no
//! number is invented); a string that names no host means the layout's
//! socket (DEC-49 D8). `tls` is `disable`, `require`, `verify_ca` or
//! `verify_full` — no `prefer`: a silent fallback is a silent default
//! (SPEC-02 §10). Every malformed string is refused by name.

use std::fmt;
use std::path::{Path, PathBuf};

/// The scheme of the URL form.
pub const SCHEME: &str = "latticedb";

/// The keys a connection string takes, in the order the keyword form prints
/// them.
pub const KEYS: [&str; 10] = [
    "host",
    "port",
    "dbname",
    "user",
    "password",
    "tls",
    "tls_ca",
    "tls_cert",
    "tls_key",
    "connect_timeout_ms",
];

/// Where to connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Host {
    /// No host was named: the layout's socket (DEC-49 D8).
    Layout,
    /// A Unix socket, by its path.
    Socket(PathBuf),
    /// TCP, by host name or address and an optional port — never a default.
    Tcp { host: String, port: Option<u16> },
}

/// The TLS state the client asks for — a choice, never a fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tls {
    Disable,
    Require,
    VerifyCa,
    VerifyFull,
}

impl Tls {
    /// The key's spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Require => "require",
            Self::VerifyCa => "verify_ca",
            Self::VerifyFull => "verify_full",
        }
    }

    fn parse(text: &str) -> Result<Self, ConnectError> {
        match text {
            "disable" => Ok(Self::Disable),
            "require" => Ok(Self::Require),
            "verify_ca" => Ok(Self::VerifyCa),
            "verify_full" => Ok(Self::VerifyFull),
            "prefer" => Err(ConnectError::Tls(
                "`prefer` is no TLS state: it falls back in silence — disable, require, verify_ca or verify_full".into(),
            )),
            other => Err(ConnectError::Tls(format!(
                "`{other}` is no TLS state: disable, require, verify_ca or verify_full"
            ))),
        }
    }
}

/// A secret: never printed, compared, or serialized in the clear.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// The secret itself, for the one call that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// A connection string, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub user: Option<String>,
    /// Taken by the library; the tool never takes it from its command line.
    pub password: Option<Secret>,
    pub host: Host,
    pub dbname: Option<String>,
    pub tls: Tls,
    pub tls_ca: Option<PathBuf>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub connect_timeout_ms: Option<u64>,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            user: None,
            password: None,
            host: Host::Layout,
            dbname: None,
            tls: Tls::Disable,
            tls_ca: None,
            tls_cert: None,
            tls_key: None,
            connect_timeout_ms: None,
        }
    }
}

/// One failure to parse a connection string; the message names the part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// The string is empty or whitespace.
    Empty,
    /// Something else than `latticedb://` sits before `://`.
    Scheme(String),
    /// The authority (user, host, port) does not parse.
    Authority(String),
    /// `port` is not a port: not a number, 0, or above 65535.
    Port(String),
    /// A percent-escape that is not one.
    Escape(String),
    /// Text that is not UTF-8 once decoded.
    Encoding(String),
    /// A key no connection string takes.
    UnknownKey(String),
    /// A key given twice.
    DuplicateKey(String),
    /// A key's value is missing, empty, or wrong.
    Value { key: String, reason: String },
    /// `prefer`, or a word that is no TLS state.
    Tls(String),
    /// `verify_ca`/`verify_full` without `tls_ca`; one of `tls_cert`,
    /// `tls_key` without the other.
    TlsFiles(String),
    /// A key with no `=`, or the keyword form's shape is wrong.
    Shape(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "the connection string is empty"),
            Self::Scheme(found) => write!(
                f,
                "unknown scheme `{found}`: `{SCHEME}://…` or `key=value …`"
            ),
            Self::Authority(why) => write!(f, "the authority does not parse: {why}"),
            Self::Port(why) => write!(f, "port: {why}"),
            Self::Escape(why) => write!(f, "percent-encoding: {why}"),
            Self::Encoding(why) => write!(f, "encoding: {why}"),
            Self::UnknownKey(key) => write!(
                f,
                "unknown key `{key}`; a connection string takes: {}",
                KEYS.join(", ")
            ),
            Self::DuplicateKey(key) => {
                write!(f, "key `{key}` is given twice")
            }
            Self::Value { key, reason } => write!(f, "{key}: {reason}"),
            Self::Tls(why) => write!(f, "tls: {why}"),
            Self::TlsFiles(why) => write!(f, "{why}"),
            Self::Shape(why) => write!(f, "the connection string does not parse: {why}"),
        }
    }
}

impl std::error::Error for ConnectError {}

fn value_err(key: &str, reason: impl Into<String>) -> ConnectError {
    ConnectError::Value {
        key: key.to_string(),
        reason: reason.into(),
    }
}

/// Parse a connection string: the URL form when it starts with the scheme,
/// else the keyword form.
pub fn parse(text: &str) -> Result<Connection, ConnectError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ConnectError::Empty);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with(&format!("{SCHEME}://")) {
        let rest = &trimmed[SCHEME.len() + 3..];
        if rest.contains('#') {
            return Err(ConnectError::Shape(
                "a connection string has no `#` fragment".into(),
            ));
        }
        if rest.chars().any(char::is_whitespace) {
            return Err(ConnectError::Shape(
                "whitespace in the URL form is percent-encoded (`%20`)".into(),
            ));
        }
        parse_url(rest)
    } else if let Some((scheme, _)) = trimmed.split_once("://") {
        Err(ConnectError::Scheme(scheme.to_string()))
    } else if looks_like_a_scheme(trimmed) {
        let scheme = trimmed.split(':').next().unwrap_or("");
        Err(ConnectError::Shape(format!(
            "`{trimmed}` is no URL form: after the scheme `{scheme}` comes `://` \
             (`{SCHEME}://…`), or the string is `key=value` words"
        )))
    } else {
        parse_keywords(trimmed)
    }
}

/// `scheme:` at the start, with ASCII letters, digits, `+`, `-`, `.` — a
/// URL form whose `//` is missing, not a `key=value` word (a key has none
/// of these characters but letters, digits and `_`).
fn looks_like_a_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once(':') else {
        return false;
    };
    scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
}

/// The part after `latticedb://`.
fn parse_url(rest: &str) -> Result<Connection, ConnectError> {
    let (before_query, query) = match rest.find('?') {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let (authority, path) = match before_query.find('/') {
        Some(at) => (&before_query[..at], Some(&before_query[at..])),
        None => (before_query, None),
    };
    let mut connection = Connection::default();
    let mut tls_said = false;
    let hostport = match authority.rfind('@') {
        Some(at) => {
            let userinfo = &authority[..at];
            if userinfo.contains('@') {
                return Err(ConnectError::Authority(
                    "a second `@` in the user or the password: it is percent-encoded (`%40`)"
                        .into(),
                ));
            }
            if let Some(colon) = userinfo.find(':') {
                return Err(ConnectError::Authority(format!(
                    "`{}`: the userinfo is the user alone — the password is the `password` key",
                    &userinfo[..colon]
                )));
            }
            let user = decode(userinfo)?;
            if user.is_empty() {
                return Err(value_err("user", "the user is empty"));
            }
            connection.user = Some(user);
            &authority[at + 1..]
        }
        None => authority,
    };
    connection.host = parse_hostport(hostport)?;
    if let Some(path) = path {
        let dbname = decode(path.strip_prefix('/').unwrap_or(path))?;
        if dbname.is_empty() {
            return Err(value_err("dbname", "the database is empty"));
        }
        connection.dbname = Some(dbname);
    }
    if let Some(query) = query {
        if query.is_empty() {
            return Err(ConnectError::Shape("the query is empty after `?`".into()));
        }
        for pair in query.split('&') {
            // A key the URL's own parts already set (`dbname` by the path,
            // `user` by the userinfo) is refused as given twice, by `set_key`.
            let (key, raw) = split_key_value(pair)?;
            let decoded = decode(raw)?;
            set_key(&mut connection, &mut tls_said, key, &decoded)?;
        }
    }
    check(&mut connection, tls_said)?;
    Ok(connection)
}

/// `host[:port]`, `[v6][:port]`, or empty (the layout's socket).
fn parse_hostport(text: &str) -> Result<Host, ConnectError> {
    if text.is_empty() {
        return Ok(Host::Layout);
    }
    if let Some(rest) = text.strip_prefix('[') {
        let end = rest.find(']').ok_or_else(|| {
            ConnectError::Authority("an IPv6 address opens with `[` and never closes".into())
        })?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = port_after(after)?;
        if host.is_empty() {
            return Err(ConnectError::Authority(
                "the address in `[…]` is empty".into(),
            ));
        }
        return Ok(Host::Tcp {
            host: host.to_string(),
            port,
        });
    }
    let colon = text.rfind(':');
    let host = match colon {
        Some(at) => &text[..at],
        None => text,
    };
    if host.is_empty() {
        return Err(ConnectError::Authority(
            "a port with no host before it".into(),
        ));
    }
    if host.contains(':') {
        return Err(ConnectError::Authority(format!(
            "`{text}`: an IPv6 address is written in brackets, [::1]"
        )));
    }
    match colon {
        Some(at) => {
            let port = parse_port(&text[at + 1..])?;
            Ok(Host::Tcp {
                host: host.to_string(),
                port: Some(port),
            })
        }
        None => Ok(Host::Tcp {
            host: text.to_string(),
            port: None,
        }),
    }
}

fn port_after(text: &str) -> Result<Option<u16>, ConnectError> {
    match text.strip_prefix(':') {
        Some(digits) => Ok(Some(parse_port(digits)?)),
        None if text.is_empty() => Ok(None),
        None => Err(ConnectError::Authority(format!(
            "`{text}` follows the address"
        ))),
    }
}

fn parse_port(digits: &str) -> Result<u16, ConnectError> {
    if digits.is_empty() {
        return Err(ConnectError::Port("the port is empty".into()));
    }
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(ConnectError::Port(format!(
            "`{digits}` is not a port (a number)"
        )));
    }
    match digits.parse::<u32>() {
        Ok(0) => Err(ConnectError::Port("0 names no port (1–65535)".into())),
        Ok(n) if n <= 65535 => {
            u16::try_from(n).map_err(|_| ConnectError::Port(format!("{n} is above 65535")))
        }
        Ok(n) => Err(ConnectError::Port(format!("{n} is above 65535"))),
        Err(_) => Err(ConnectError::Port(format!("`{digits}` is above 65535"))),
    }
}

/// The keyword form: `key=value` words separated by whitespace.
fn parse_keywords(text: &str) -> Result<Connection, ConnectError> {
    let mut connection = Connection::default();
    let mut tls_said = false;
    let mut any = false;
    for word in text.split_whitespace() {
        let (key, raw) = split_key_value(word)?;
        let decoded = decode(raw)?;
        set_key(&mut connection, &mut tls_said, key, &decoded)?;
        any = true;
    }
    if !any {
        return Err(ConnectError::Empty);
    }
    check(&mut connection, tls_said)?;
    Ok(connection)
}

/// One `key=value`; a word with no `=` is refused, as is an empty key.
fn split_key_value(pair: &str) -> Result<(&str, &str), ConnectError> {
    pair.split_once('=')
        .ok_or_else(|| ConnectError::Shape(format!("`{pair}` is no `key=value`")))
        .and_then(|(key, value)| {
            if key.is_empty() {
                Err(ConnectError::Shape(format!(
                    "`{pair}` has a key that is empty"
                )))
            } else {
                Ok((key, value))
            }
        })
}

/// Set one key: an unknown key is refused with the keys there are; a key
/// met twice is refused.
fn set_key(
    connection: &mut Connection,
    tls_said: &mut bool,
    key: &str,
    value: &str,
) -> Result<(), ConnectError> {
    if !KEYS.contains(&key) {
        return Err(ConnectError::UnknownKey(key.to_string()));
    }
    let seen = match key {
        "host" => {
            matches!(connection.host, Host::Socket(_))
                || matches!(&connection.host, Host::Tcp { host, .. } if !host.is_empty())
        }
        "port" => matches!(connection.host, Host::Tcp { port: Some(_), .. }),
        "dbname" => connection.dbname.is_some(),
        "user" => connection.user.is_some(),
        "password" => connection.password.is_some(),
        "tls" => *tls_said,
        "tls_ca" => connection.tls_ca.is_some(),
        "tls_cert" => connection.tls_cert.is_some(),
        "tls_key" => connection.tls_key.is_some(),
        "connect_timeout_ms" => connection.connect_timeout_ms.is_some(),
        _ => false,
    };
    if seen {
        return Err(ConnectError::DuplicateKey(key.to_string()));
    }
    if value.is_empty() {
        return Err(value_err(key, "the value is empty"));
    }
    match key {
        "host" => {
            let named = if value.contains('/') {
                Host::Socket(PathBuf::from(value))
            } else {
                parse_hostport(value)?
            };
            // The order of the words is not a setting: a port given before
            // its host (an empty host holding it) is kept.
            if let (
                Host::Tcp {
                    host: old_host,
                    port: old_port,
                },
                Host::Tcp {
                    host: new_host,
                    port: new_port,
                },
            ) = (&mut connection.host, &named)
            {
                match (old_host.is_empty(), *old_port, *new_port) {
                    (_, Some(_), Some(_)) => {
                        return Err(ConnectError::DuplicateKey("port".into()));
                    }
                    (true, old, new) => {
                        *old_host = new_host.clone();
                        *old_port = old.or(new);
                        return Ok(());
                    }
                    _ => {}
                }
            }
            connection.host = named;
        }
        "port" => {
            let port = parse_port(value)?;
            match &mut connection.host {
                Host::Tcp { port: slot, .. } => *slot = Some(port),
                Host::Layout => {
                    connection.host = Host::Tcp {
                        host: String::new(),
                        port: Some(port),
                    };
                }
                Host::Socket(_) => {
                    return Err(value_err(
                        "port",
                        "a port goes with a TCP host, not with a socket",
                    ));
                }
            }
        }
        "dbname" => connection.dbname = Some(value.to_string()),
        "user" => connection.user = Some(value.to_string()),
        "password" => connection.password = Some(Secret::new(value.to_string())),
        "tls" => {
            connection.tls = Tls::parse(value)?;
            *tls_said = true;
        }
        "tls_ca" => connection.tls_ca = Some(PathBuf::from(value)),
        "tls_cert" => connection.tls_cert = Some(PathBuf::from(value)),
        "tls_key" => connection.tls_key = Some(PathBuf::from(value)),
        "connect_timeout_ms" => {
            if !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(value_err(
                    key,
                    format!("`{value}` is not a number of milliseconds"),
                ));
            }
            connection.connect_timeout_ms = Some(
                value
                    .parse()
                    .map_err(|_| value_err(key, format!("`{value}` is too large")))?,
            );
        }
        _ => {}
    }
    Ok(())
}

/// What a parsed string must satisfy beyond its parts (DEC-43): a Unix
/// socket carries no TLS; a TCP host has no default TLS state — the string
/// says one or it is refused by name. `prefer` is refused; a default is
/// never chosen for the user.
fn check(connection: &mut Connection, tls_said: bool) -> Result<(), ConnectError> {
    if matches!(&connection.host, Host::Tcp { host, .. } if host.is_empty()) {
        return Err(value_err("port", "a port with no host: name `host=<name>`"));
    }
    let tcp = matches!(connection.host, Host::Tcp { .. });
    // A TCP host has no default TLS state (DEC-43 (e), confirmed by the
    // owner): the string says one, or it is refused by name.
    if tcp && !tls_said {
        return Err(ConnectError::Tls(
            "a TCP host names no TLS state — say one: tls = disable, tls = require, \
             tls = verify_ca or tls = verify_full (there is no default)"
                .into(),
        ));
    }
    let effective = connection.tls;
    let files = connection.tls_ca.is_some()
        || connection.tls_cert.is_some()
        || connection.tls_key.is_some();
    if !tcp {
        if effective != Tls::Disable {
            return Err(ConnectError::Tls(format!(
                "tls = {} goes with a TCP host: a Unix socket carries no TLS",
                connection.tls.name()
            )));
        }
        if files {
            return Err(ConnectError::TlsFiles(
                "tls_ca, tls_cert and tls_key go with a TCP host: a Unix socket carries no TLS"
                    .into(),
            ));
        }
    } else if effective == Tls::Require && connection.tls_ca.is_some() {
        return Err(ConnectError::TlsFiles(
            "tls_ca verifies the server's certificate — say tls = verify_ca or tls = \
             verify_full; require encrypts and verifies nothing"
                .into(),
        ));
    }
    if matches!(effective, Tls::VerifyCa | Tls::VerifyFull) && connection.tls_ca.is_none() {
        return Err(ConnectError::TlsFiles(format!(
            "tls = {} needs tls_ca, the file of the CAs a certificate is verified against",
            effective.name()
        )));
    }
    match (&connection.tls_cert, &connection.tls_key) {
        (Some(_), None) | (None, Some(_)) => {
            return Err(ConnectError::TlsFiles(
                "tls_cert and tls_key are named together — a client certificate and its key".into(),
            ));
        }
        _ => {}
    }
    if effective == Tls::Disable && files {
        return Err(ConnectError::TlsFiles(
            "tls_ca, tls_cert and tls_key go with a TLS state, not with tls = disable".into(),
        ));
    }
    connection.tls = effective;
    Ok(())
}

/// Percent-decoding: `%` and two hex digits are a byte; the rest is itself.
/// `+` is a plus. Not UTF-8 once decoded, or an escape that is not one, is
/// refused.
fn decode(text: &str) -> Result<String, ConnectError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let tail = std::str::from_utf8(&bytes[i..]).unwrap_or_else(|_| {
                unreachable!("a `%` is ASCII, so the suffix starts on a char boundary")
            });
            let hex = bytes
                .get(i + 1..i + 3)
                .filter(|h| h.len() == 2)
                .ok_or_else(|| ConnectError::Escape(format!("`{tail}` ends in a bare `%`")))?;
            let digits = std::str::from_utf8(hex).unwrap_or_else(|_| {
                unreachable!("two ASCII-range bytes cut from a UTF-8 string are UTF-8")
            });
            let byte = u8::from_str_radix(digits, 16).map_err(|_| {
                ConnectError::Escape(format!(
                    "`{tail}` is not a percent-escape: two hex digits follow `%`"
                ))
            })?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| ConnectError::Encoding("not UTF-8 once percent-decoded".into()))
}

/// Percent-encode what a part cannot hold as itself: the characters that
/// split a connection string (`% @ : ? # & = [ ]`), whitespace, and anything
/// outside printable ASCII — and, in a database's place in the URL path,
/// `/`. A path's own `/` is left alone elsewhere.
fn encode(text: &str, slash: bool) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let split = matches!(
            byte,
            b'%' | b'@' | b':' | b'?' | b'#' | b'&' | b'=' | b'[' | b']'
        ) || byte.is_ascii_whitespace()
            || (byte == b'/' && slash);
        if split || !(0x21..=0x7E).contains(&byte) {
            out.push_str(&format!("%{byte:02X}"));
        } else {
            out.push(byte as char);
        }
    }
    out
}

impl Connection {
    /// The URL form: `latticedb://[user[:password]@][host][:port][/dbname][?…]`.
    /// A Unix socket goes in the query, as `host=<path>` — the authority
    /// is then empty.
    pub fn to_url(&self) -> String {
        let mut out = format!("{SCHEME}://");
        if let Some(user) = &self.user {
            out.push_str(&encode(user, false));
            out.push('@');
        }
        match &self.host {
            Host::Layout => {}
            Host::Socket(_) => {}
            Host::Tcp { host, port } => {
                if host.contains(':') {
                    out.push('[');
                    out.push_str(host);
                    out.push(']');
                } else {
                    out.push_str(host);
                }
                if let Some(port) = port {
                    out.push(':');
                    out.push_str(&port.to_string());
                }
            }
        }
        if let Some(dbname) = &self.dbname {
            out.push('/');
            out.push_str(&encode(dbname, true));
        }
        let query: Vec<String> = self
            .pairs()
            .into_iter()
            .filter(|(key, _)| *key != "dbname" && *key != "user")
            // A TCP host and its port are the authority; a socket is a key.
            .filter(|(key, _)| {
                !matches!(&self.host, Host::Tcp { .. }) || (*key != "host" && *key != "port")
            })
            .map(|(key, value)| format!("{key}={}", encode(&value, false)))
            .collect();
        if !query.is_empty() {
            out.push('?');
            out.push_str(&query.join("&"));
        }
        out
    }

    /// The keyword form: `key=value` words, the keys in [`KEYS`]' order.
    pub fn to_keywords(&self) -> String {
        self.pairs()
            .into_iter()
            .map(|(key, value)| format!("{key}={}", encode(&value, false)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Every setting as `(key, value)`, in [`KEYS`]' order.
    fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        match &self.host {
            Host::Layout => {}
            Host::Socket(path) => {
                out.push(("host", path.display().to_string()));
            }
            Host::Tcp { host, port } => {
                // An IPv6 address is written in brackets, in both forms.
                let printed = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                out.push(("host", printed));
                if let Some(port) = port {
                    out.push(("port", port.to_string()));
                }
            }
        }
        if let Some(dbname) = &self.dbname {
            out.push(("dbname", dbname.clone()));
        }
        if let Some(user) = &self.user {
            out.push(("user", user.clone()));
        }
        if let Some(password) = &self.password {
            out.push(("password", password.expose().to_string()));
        }
        if matches!(self.host, Host::Tcp { .. }) || self.tls != Tls::Disable {
            out.push(("tls", self.tls.name().to_string()));
        }
        if let Some(path) = &self.tls_ca {
            out.push(("tls_ca", path.display().to_string()));
        }
        if let Some(path) = &self.tls_cert {
            out.push(("tls_cert", path.display().to_string()));
        }
        if let Some(path) = &self.tls_key {
            out.push(("tls_key", path.display().to_string()));
        }
        if let Some(ms) = self.connect_timeout_ms {
            out.push(("connect_timeout_ms", ms.to_string()));
        }
        debug_assert!(
            out.windows(2).all(|w| key_rank(w[0].0) <= key_rank(w[1].0)),
            "pairs are built in KEYS' order"
        );
        out
    }

    /// The Unix socket to connect to: the one the string names, or — when
    /// it names no host — the layout's: the system's when it is there, else
    /// the user's (DEC-49 D8). A TCP host is not a socket.
    pub fn socket(&self, system: &Path, user: &Path) -> Result<PathBuf, ConnectError> {
        match &self.host {
            Host::Socket(path) => Ok(path.clone()),
            Host::Layout => choose_socket(system, user).ok_or(ConnectError::Value {
                key: "host".to_string(),
                reason: format!(
                    "no host is named and no socket of the layout is there ({} , {}) — name one, or `latticedb init` makes one",
                    system.display(),
                    user.display()
                ),
            }),
            Host::Tcp { .. } => Err(ConnectError::Value {
                key: "host".to_string(),
                reason: "the host is TCP, not a socket".into(),
            }),
        }
    }
}

fn key_rank(key: &str) -> usize {
    KEYS.iter().position(|k| *k == key).unwrap_or(KEYS.len())
}

/// The layout's socket when a connection string names no host: the system's
/// when it is there, else the user's; `None` when neither is.
pub fn choose_socket(system: &Path, user: &Path) -> Option<PathBuf> {
    if system.exists() {
        Some(system.to_path_buf())
    } else if user.exists() {
        Some(user.to_path_buf())
    } else {
        None
    }
}
