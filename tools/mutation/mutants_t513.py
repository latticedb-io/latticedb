"""T-513 mutants: the connection string (SPEC-02 §12.43, DEC-43).

P — the parser (`lattice_client::connect`): the URL form, the keyword form,
    the refusals by name, TLS as a choice, the socket of the layout;
S — what is printed (the round trip, the secret's prints);
C — the tool's door (`cli/src/connect.rs`): the password refused, the
    variable, the pending answer;
A — the tool's wiring (`cli/src/app.rs`): the flag, its place, the help.

Retired as equivalent, 2026-12-08: a `/` left as itself in a database's
place in the URL path (`latticedb://host/d/b` reads the database `d/b`
either way); `old.or(new)` against `new.or(old)` in the port-given-first
arm (the placeholder always holds a port, the new host never one there);
`if !any` in the keyword form (a trimmed non-empty string has a word); a
`_` arm under a `Some(text)` arm in `given` (never reached — the flag-wins
mutant replaces the arm instead). Removed as redundant code, found by two
surviving mutants: the URL form's own `dbname`/`user` twice-checks —
`set_key` refuses both by its `seen` table.
"""

LIB = ["cargo", "test", "-p", "lattice-client", "--test", "connect_string"]
CLI = ["cargo", "test", "-p", "latticedb-cli", "--test", "connect"]

P = "crates/lattice-client/src/connect.rs"
C = "cli/src/connect.rs"
A = "cli/src/app.rs"

MUTANTS = [
    # -- the parser: the URL form -------------------------------------------------
    ("P01", P, '    if lower.starts_with(&format!("{SCHEME}://")) {', '    if trimmed.starts_with(&format!("{SCHEME}://")) {', LIB),
    ("P02", P, "        Some(at) => (&rest[..at], Some(&rest[at + 1..])),", "        Some(at) => (&rest[..at], Some(&rest[at..])),", LIB),
    ("P03", P, "    let hostport = match authority.rfind('@') {", "    let hostport = match authority.find('@') {", LIB),
    ("P04", P, "            if let Some(colon) = userinfo.find(':') {", "            if let Some(colon) = userinfo.find('X') {", LIB),
    ("P05", P, "            if user.is_empty() {", "            if false && user.is_empty() {", LIB),
    ("P06", P, "    connection.host = parse_hostport(hostport)?;", "    connection.host = Host::Layout;", LIB),
    ("P07", P, "        let dbname = decode(path.strip_prefix('/').unwrap_or(path))?;", "        let dbname = decode(path)?;", LIB),
    ("P08", P, "        if query.is_empty() {", "        if false && query.is_empty() {", LIB),
    ("P09", P, "        if dbname.is_empty() {", "        if false && dbname.is_empty() {", LIB),
    ("P10", P, "        if rest.contains('#') {", "        if false && rest.contains('#') {", LIB),
    ("P11", P, "        if rest.chars().any(char::is_whitespace) {", "        if false && rest.chars().any(char::is_whitespace) {", LIB),
    ("P12", P, "            let user = decode(userinfo)?;", "            let user = userinfo.to_string();", LIB),
    ("P13", P, "            if userinfo.contains('@') {", "            if false && userinfo.contains('@') {", LIB),
    ("P14", P, "    } else if looks_like_a_scheme(trimmed) {", "    } else if false && looks_like_a_scheme(trimmed) {", LIB),
    # -- the parser: the authority and the port ------------------------------------
    ("P15", P, "    if text.is_empty() {\n        return Ok(Host::Layout);\n    }\n    if let Some(rest) = text.strip_prefix('[') {", "    if text.is_empty() {\n        return Ok(Host::Tcp { host: String::new(), port: None });\n    }\n    if let Some(rest) = text.strip_prefix('[') {", LIB),
    ("P16", P, "    if let Some(rest) = text.strip_prefix('[') {", "    if let Some(rest) = None::<&str>.or_else(|| text.strip_prefix('[')).filter(|_| false) {", LIB),
    ("P17", P, "    if host.is_empty() {\n        return Err(ConnectError::Authority(\n            \"a port with no host before it\".into(),", "    if false && host.is_empty() {\n        return Err(ConnectError::Authority(\n            \"a port with no host before it\".into(),", LIB),
    ("P18", P, "    if host.contains(':') {\n        return Err(ConnectError::Authority(format!(", "    if false && host.contains(':') {\n        return Err(ConnectError::Authority(format!(", LIB),
    ("P19", P, '        Ok(0) => Err(ConnectError::Port("0 names no port (1–65535)".into())),', "        Ok(0) => Ok(0),", LIB),
    ("P20", P, "        Ok(n) if n <= 65535 => {", "        Ok(n) if n <= 65534 => {", LIB),
    ("P21", P, "    if !digits.chars().all(|c| c.is_ascii_digit()) {", "    if false && !digits.chars().all(|c| c.is_ascii_digit()) {", LIB),
    ("P22", P, "    if matches!(&connection.host, Host::Tcp { host, .. } if host.is_empty()) {", "    if false && matches!(&connection.host, Host::Tcp { host, .. } if host.is_empty()) {", LIB),
    ("P23", P, "                    connection.host = Host::Tcp {\n                        host: String::new(),\n                        port: Some(port),\n                    };", "                    connection.host = Host::Tcp {\n                        host: String::new(),\n                        port: None,\n                    };", LIB),
    ("P24", P, '                        "a port goes with a TCP host, not with a socket",', '                        "a port goes with a TCP host",', LIB),
    ("P25", P, "                    (_, Some(_), Some(_)) => {\n                        return Err(ConnectError::DuplicateKey(\"port\".into()));\n                    }", "                    (_, Some(_), Some(_)) => {}", LIB),
    # -- the parser: the keyword form and the keys ---------------------------------
    ("P26", P, "    for word in text.split_whitespace() {", "    for word in text.split(' ') {", LIB),
    ("P27", P, "    if !KEYS.contains(&key) {", "    if false && !KEYS.contains(&key) {", LIB),
    ("P28", P, "    if seen {\n        return Err(ConnectError::DuplicateKey(key.to_string()));", "    if false && seen {\n        return Err(ConnectError::DuplicateKey(key.to_string()));", LIB),
    ("P29", P, '        "password" => connection.password.is_some(),', '        "password" => false,', LIB),
    ("P30", P, '        "tls" => *tls_said,', '        "tls" => false,', LIB),
    ("P31", P, "            matches!(connection.host, Host::Socket(_))", "            false", LIB),
    ("P32", P, "                || matches!(&connection.host, Host::Tcp { host, .. } if !host.is_empty())", "                || false", LIB),
    ("P33", P, "    if value.is_empty() {\n        return Err(value_err(key, \"the value is empty\"));", "    if false && value.is_empty() {\n        return Err(value_err(key, \"the value is empty\"));", LIB),
    ("P34", P, "            let named = if value.contains('/') {", "            let named = if false && value.contains('/') {", LIB),
    ("P35", P, "            if !value.chars().all(|c| c.is_ascii_digit()) {", "            if false && !value.chars().all(|c| c.is_ascii_digit()) {", LIB),
    # -- the parser: TLS as a choice -----------------------------------------------
    ("P36", P, '            "verify_ca" => Ok(Self::VerifyCa),', '            "verify_ca" => Ok(Self::Require),', LIB),
    ("P37", P, '            Self::VerifyCa => "verify_ca",', '            Self::VerifyCa => "verify",', LIB),
    ("P38", P, '            "prefer" => Err(ConnectError::Tls(', '            "preferX" => Err(ConnectError::Tls(', LIB),
    ("P39", P, "            *tls_said = true;", "            *tls_said = false;", LIB),
    ("P40", P, "    let effective = if tcp && !tls_said {", "    let effective = if false && tcp && !tls_said {", LIB),
    ("P41", P, "        if effective != Tls::Disable {", "        if false && effective != Tls::Disable {", LIB),
    ("P42", P, "    } else if effective == Tls::Require && connection.tls_ca.is_some() {", "    } else if effective == Tls::Require && false {", LIB),
    ("P43", P, "    if matches!(effective, Tls::VerifyCa | Tls::VerifyFull) && connection.tls_ca.is_none() {", "    if matches!(effective, Tls::VerifyCa | Tls::VerifyFull) && false {", LIB),
    ("P44", P, "        (Some(_), None) | (None, Some(_)) => {", "        (Some(_), None) => {", LIB),
    # -- the parser: decoding, and the socket of the layout ------------------------
    ("P45", P, "        if bytes[i] == b'%' {", "        if false && bytes[i] == b'%' {", LIB),
    ("P46", P, "            let byte = u8::from_str_radix(digits, 16).map_err(|_| {", "            let byte = u8::from_str_radix(digits, 36).map_err(|_| {", LIB),
    ("P47", P, "    String::from_utf8(out)\n        .map_err(|_| ConnectError::Encoding(\"not UTF-8 once percent-decoded\".into()))", "    Ok(String::from_utf8_lossy(&out).into_owned())", LIB),
    ("P48", P, "    if system.exists() {\n        Some(system.to_path_buf())", "    if false && system.exists() {\n        Some(system.to_path_buf())", LIB),
    ("P49", P, "    } else if user.exists() {", "    } else if false && user.exists() {", LIB),
    # -- what is printed -----------------------------------------------------------
    ("S01", P, '            .filter(|(key, _)| *key != "dbname" && *key != "user")', '            .filter(|(key, _)| *key != "dbname")', LIB),
    ("S02", P, "                !matches!(&self.host, Host::Tcp { .. }) || (*key != \"host\" && *key != \"port\")", "                true", LIB),
    ("S03", P, "            out.push_str(&encode(user, false));", "            out.push_str(user);", LIB),
    ("S04", P, "                let printed = if host.contains(':') {", "                let printed = if false && host.contains(':') {", LIB),
    ("S05", P, "        if matches!(self.host, Host::Tcp { .. }) || self.tls != Tls::Disable {", "        if self.tls != Tls::Disable {", LIB),
    ("S06", P, '        f.write_str("Secret(***)")', "        f.write_str(&self.0)", LIB),
    ("S07", P, '        f.write_str("***")', "        f.write_str(&self.0)", LIB),
    # -- the tool's door -----------------------------------------------------------
    ("C01", C, "    if connection.password.is_some() {", "    if false && connection.password.is_some() {", CLI),
    ("C02", C, "        return Err(Refusal::Password);", "        return Err(Refusal::Malformed(connect::ConnectError::Empty));", CLI),
    ("C03", C, "    let connection = connect::parse(text).map_err(Refusal::Malformed)?;", "    let connection = connect::parse(text).map_err(|_| Refusal::Password)?;", CLI),
    ("C04", C, "        Some(text) => Some(text.to_string()),", '        _ => std::env::var("LATTICEDB_URL").ok().filter(|text| !text.trim().is_empty()),', CLI),
    ("C05", C, "            .filter(|text| !text.trim().is_empty()),", "            .filter(|_| true),", CLI),
    ("C06", C, '    "answer the prompt, set LATTICEDB_PASSWORD, or name a password file";', '    "answer the prompt, or name a password file";', CLI),
    ("C07", C, '        said.push_str(&format!("user {user}"));', '        said.push_str(&format!("usr {user}"));', CLI),
    ("C08", C, "        Host::Layout => \"the layout's socket (/run/latticedb/latticedb.sock, else \\", "        Host::Layout => \"the layout's socket (/run/latticedb/other.sock, else \\", CLI),
    ("C09", C, '        Host::Socket(path) => format!("the socket {}", path.display()),', '        Host::Socket(path) => format!("a socket {}", path.display()),', CLI),
    ("C10", C, '            Some(port) => format!("{host}:{port} over TCP"),', '            Some(port) => format!("{host} over TCP"),', CLI),
    ("C11", C, '            None => format!("{host} over TCP, the port left to the configuration"),', '            None => format!("{host} over TCP"),', CLI),
    ("C12", C, "    if connection.tls != connect::Tls::Disable {", "    if false && connection.tls != connect::Tls::Disable {", CLI),
    ("C13", C, '        "the client mode is not in this build yet (T-516); the connection string is \\', '        "the client mode is not in this build (T-516); the connection string is \\', CLI),
    # -- the tool's wiring ---------------------------------------------------------
    ("A01", A, '    "dir", "host", "db", "profile", "config", "format", "subject", "secrets", "connect",', '    "dir", "host", "db", "profile", "config", "format", "subject", "secrets", "connec7",', CLI),
    ("A02", A, '    if let Some(text) = crate::connect::given(leading.flag("connect")) {', "    if let Some(text) = crate::connect::given(None) {", CLI),
    ("A03", A, "            Ok(connection) => Err(CliError::Usage(crate::connect::pending(&connection))),", "            Ok(_) => Err(CliError::Usage(String::new())),", CLI),
    ("A04", A, "key=value words; LATTICEDB_URL when the flag is absent. A password", "key=value words; LATTICEDBURL when the flag is absent. A password", CLI),
    ("A05", A, "in the string is refused: a prompt, LATTICEDB_PASSWORD, a password", "in the string is declined: a prompt, LATTICEDB_PASSWORD, a password", CLI),
]
