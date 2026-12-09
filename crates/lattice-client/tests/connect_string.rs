//! SPEC-02 §12.43 (DEC-43) — the connection string, functional: every
//! setting is read from both forms, both forms print a string that reads
//! back to the same connection, a Unix socket is the `host` key and the URL
//! has then no authority, no port is invented, a string that names no host
//! means the layout's socket (DEC-49 D8), TLS is a choice and never a
//! fallback, every malformed string is refused by name, and the password
//! the library takes never reaches a print.

use lattice_client::connect::{self, ConnectError, Connection, Host, Tls, choose_socket, parse};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lattice-connect-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Every setting, as `latticedb://bob@db.example.com:5432/demo?…` reads it.
fn full() -> Connection {
    Connection {
        user: Some("bob".into()),
        password: None,
        host: Host::Tcp {
            host: "db.example.com".into(),
            port: Some(5432),
        },
        dbname: Some("demo".into()),
        tls: Tls::VerifyFull,
        tls_ca: Some(PathBuf::from("/etc/latticedb/ca.pem")),
        tls_cert: Some(PathBuf::from("/etc/latticedb/client.pem")),
        tls_key: Some(PathBuf::from("/etc/latticedb/client.key")),
        connect_timeout_ms: Some(2500),
    }
}

fn tcp(host: &str, port: Option<u16>) -> Host {
    Host::Tcp {
        host: host.into(),
        port,
    }
}

#[test]
fn the_url_form_reads_every_setting() {
    let c = parse(
        "latticedb://bob@db.example.com:5432/demo?tls=verify_full&tls_ca=/etc/latticedb/ca.pem&tls_cert=/etc/latticedb/client.pem&tls_key=/etc/latticedb/client.key&connect_timeout_ms=2500",
    )
    .expect("a well-formed URL form");
    assert_eq!(c, full());
    // The keys may come in any order.
    let shuffled = parse(
        "latticedb://bob@db.example.com:5432/demo?connect_timeout_ms=2500&tls_key=/etc/latticedb/client.key&tls_cert=/etc/latticedb/client.pem&tls_ca=/etc/latticedb/ca.pem&tls=verify_full",
    )
    .expect("a well-formed URL form");
    assert_eq!(shuffled, full());
    // The scheme is a scheme: its case is not a setting.
    let upper =
        parse("LATTICEDB://bob@db.example.com:5432/demo?tls=require").expect("a scheme in caps");
    assert_eq!(upper.user.as_deref(), Some("bob"));
    assert_eq!(upper.host, tcp("db.example.com", Some(5432)));
    // Values are percent-decoded.
    let decoded = parse("latticedb://b%20ob@[::1]:5432/d%2Femo?tls=require").expect("decoded");
    assert_eq!(decoded.user.as_deref(), Some("b ob"));
    assert_eq!(decoded.dbname.as_deref(), Some("d/emo"));
    assert_eq!(decoded.host, tcp("::1", Some(5432)));
    // The last `@` separates the userinfo from the host; a second raw one is
    // refused by name.
    for text in [
        "latticedb://bob@ss@db.example.com/demo",
        "latticedb://bob@host@other/demo",
    ] {
        let refused = parse(text).expect_err(text);
        assert!(
            matches!(&refused, ConnectError::Authority(m) if m.contains("a second `@`")),
            "{text}: {refused}"
        );
    }
    // The userinfo is the user alone: a password has one place, the
    // `password` key (R6, verbatim) — in the URL form that is the query.
    for text in [
        "latticedb://bob:pw@db.example.com/demo",
        "latticedb://bob:p%40ss@db.example.com/demo",
        "latticedb://:pw@db.example.com/demo",
    ] {
        let refused = parse(text).expect_err(text);
        assert!(
            matches!(&refused, ConnectError::Authority(m) if m.contains("the `password` key")),
            "{text}: {refused}"
        );
    }
    let encoded = parse("latticedb://bob@db.example.com/demo?password=p%40ss&tls=require")
        .expect("an encoded `@`");
    assert_eq!(
        encoded.password.clone().map(|p| p.expose().to_string()),
        Some("p@ss".into())
    );
    assert_eq!(encoded.host, tcp("db.example.com", None));
    assert_eq!(parse(&encoded.to_url()).expect("reads back"), encoded);
}

#[test]
fn the_keyword_form_reads_every_setting() {
    let c = parse(
        "host=db.example.com port=5432 dbname=demo user=bob tls=verify_full tls_ca=/etc/latticedb/ca.pem tls_cert=/etc/latticedb/client.pem tls_key=/etc/latticedb/client.key connect_timeout_ms=2500",
    )
    .expect("a well-formed keyword form");
    assert_eq!(c, full());
    // Any run of whitespace separates the words.
    let tabs =
        parse("host=db.example.com\t port=5432\n  dbname=demo user=bob tls=require").expect("tabs");
    assert_eq!(tabs.user.as_deref(), Some("bob"));
    assert_eq!(tabs.dbname.as_deref(), Some("demo"));
    // A port before its host: the order of the words is not a setting.
    let late = parse("port=5432 host=db.example.com tls=require").expect("port first");
    assert_eq!(late.host, tcp("db.example.com", Some(5432)));
    assert_eq!(late.tls, Tls::Require);
    // A port given twice is refused whichever way it comes.
    for text in [
        "port=5432 host=db.example.com:6000",
        "host=db.example.com port=1 port=2",
    ] {
        assert_eq!(
            parse(text).expect_err(text),
            ConnectError::DuplicateKey("port".into()),
            "{text}"
        );
    }
    // A host given twice is refused as that, before its second port is read.
    assert_eq!(
        parse("host=db.example.com:1 host=db.example.com port=2").expect_err("host twice"),
        ConnectError::DuplicateKey("host".into())
    );
    assert_eq!(
        parse("host=db.example.com port=1 host=other.example.com:2").expect_err("host twice"),
        ConnectError::DuplicateKey("host".into())
    );
}

#[test]
fn the_round_trip_through_both_forms_is_the_identity() {
    // A connection with no setting has only the URL form: the keyword form
    // of nothing is the empty string, which is refused on reading.
    let nothing = parse("latticedb://").expect("nothing");
    assert_eq!(nothing.to_url(), "latticedb://");
    assert_eq!(nothing.to_keywords(), "");
    assert_eq!(parse("").expect_err("empty"), ConnectError::Empty);
    let strings = [
        "latticedb:///demo",
        "latticedb://bob@/demo",
        "latticedb://bob@db.example.com:5432/demo?password=p%40ss%3Aword&tls=require",
        "latticedb://[::1]:5432/demo?tls=require",
        "latticedb://[2001:db8::1]/demo?tls=require",
        "latticedb:///my%20db?host=/run/latticedb/latticedb.sock",
        "latticedb://bob@db.example.com/d%2Fb?tls=require&connect_timeout_ms=0",
        "latticedb://b%20ob@/demo",
        "latticedb:///demo?tls=disable",
        "host=db.example.com dbname=a%26b%3Dc user=u%40x tls=verify_ca tls_ca=/etc/ca.pem",
        "dbname=%C3%A9t%C3%A9 user=%2B host=example.com tls=disable",
    ];
    for text in strings {
        let c = parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        for printed in [c.to_url(), c.to_keywords()] {
            let back =
                parse(&printed).unwrap_or_else(|e| panic!("{text} printed as {printed}: {e}"));
            assert_eq!(back, c, "{text} → {printed}");
        }
    }
    // What is printed is one canonical spelling: printing twice is a
    // fixpoint, and the two forms of one connection say the same things.
    for text in strings {
        let c = parse(text).expect("well-formed");
        assert_eq!(parse(&c.to_url()).expect("reads back"), c, "{text}");
        assert_eq!(parse(&c.to_keywords()).expect("reads back"), c, "{text}");
    }
    let c = parse(strings[2]).expect("a well-formed URL form");
    assert_eq!(
        c.to_url(),
        "latticedb://bob@db.example.com:5432/demo?password=p%40ss%3Aword&tls=require"
    );
    let both = parse("dbname=x host=/tmp/s.sock user=bob connect_timeout_ms=7").expect("socket");
    assert_eq!(
        both.to_url(),
        "latticedb://bob@/x?host=/tmp/s.sock&connect_timeout_ms=7"
    );
    let verifying =
        parse("tls=verify_ca tls_ca=/etc/ca.pem host=db.example.com dbname=d user=u").expect("kw");
    assert_eq!(
        verifying.to_keywords(),
        "host=db.example.com dbname=d user=u tls=verify_ca tls_ca=/etc/ca.pem"
    );
    // The keyword form prints a value with a space encoded, and it reads back.
    let spaced = parse("dbname=a%20b user=u").expect("a space");
    assert_eq!(spaced.to_keywords(), "dbname=a%20b user=u");
    assert_eq!(parse(&spaced.to_keywords()).expect("reads back"), spaced);
}

#[test]
fn a_unix_socket_is_the_host_key_and_the_url_has_no_authority() {
    let from_query = parse("latticedb:///demo?host=/run/latticedb/latticedb.sock").expect("socket");
    let from_keywords = parse("host=/run/latticedb/latticedb.sock dbname=demo").expect("socket");
    assert_eq!(
        from_query,
        Connection {
            host: Host::Socket(PathBuf::from("/run/latticedb/latticedb.sock")),
            dbname: Some("demo".into()),
            ..Connection::default()
        }
    );
    assert_eq!(from_query, from_keywords);
    assert_eq!(
        from_query.to_url(),
        "latticedb:///demo?host=/run/latticedb/latticedb.sock"
    );
    let with_user = parse("latticedb://bob@/demo?host=/tmp/latticedb.sock").expect("socket + user");
    assert_eq!(with_user.user.as_deref(), Some("bob"));
    assert_eq!(
        with_user.host,
        Host::Socket(PathBuf::from("/tmp/latticedb.sock"))
    );
    // The socket answers `socket` with itself, whichever layout files exist.
    let none = Path::new("/nonexistent/system.sock");
    assert_eq!(
        from_query.socket(none, none).expect("the named socket"),
        PathBuf::from("/run/latticedb/latticedb.sock")
    );
}

#[test]
fn a_string_that_names_no_host_means_the_layouts_socket() {
    for text in [
        "latticedb://",
        "latticedb:///demo",
        "latticedb://bob@/demo",
        "dbname=demo",
        "user=bob",
    ] {
        assert_eq!(parse(text).expect("no host").host, Host::Layout, "{text}");
    }
    let dir = scratch("layout");
    let system = dir.join("system.sock");
    let user = dir.join("user.sock");
    let c = parse("dbname=demo").expect("no host");
    // Neither is there: refused by name, both paths said.
    let refused = c
        .socket(&system, &user)
        .expect_err("no socket of the layout");
    assert!(
        matches!(&refused, ConnectError::Value { key, reason } if key == "host"
            && reason.contains("system.sock") && reason.contains("user.sock")),
        "{refused}"
    );
    assert!(refused.to_string().contains("latticedb init"), "{refused}");
    // The system's, when it is there.
    std::fs::write(&system, b"").expect("system socket file");
    assert_eq!(choose_socket(&system, &user), Some(system.clone()));
    assert_eq!(c.socket(&system, &user).expect("the system's"), system);
    // Else the user's.
    std::fs::write(&user, b"").expect("user socket file");
    assert_eq!(
        c.socket(&system, &user).expect("the system's first"),
        system
    );
    std::fs::remove_file(&system).expect("remove");
    assert_eq!(choose_socket(&system, &user), Some(user.clone()));
    assert_eq!(c.socket(&system, &user).expect("the user's"), user);
    // A TCP host is not a socket.
    let tcp_host = parse("host=db.example.com tls=require").expect("tcp");
    assert!(matches!(
        tcp_host.socket(&system, &user),
        Err(ConnectError::Value { ref key, .. }) if key == "host"
    ));
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn no_port_is_invented() {
    let c = parse("latticedb://db.example.com/demo?tls=require").expect("no port");
    assert_eq!(c.host, tcp("db.example.com", None));
    assert_eq!(c.to_url(), "latticedb://db.example.com/demo?tls=require");
    for (text, host) in [
        (
            "latticedb://db.example.com:1/demo?tls=require",
            tcp("db.example.com", Some(1)),
        ),
        (
            "latticedb://db.example.com:65535/demo?tls=require",
            tcp("db.example.com", Some(65535)),
        ),
        (
            "latticedb://[::1]:5432/demo?tls=require",
            tcp("::1", Some(5432)),
        ),
        (
            "host=db.example.com port=1 tls=require",
            tcp("db.example.com", Some(1)),
        ),
        ("host=[::1] port=1 tls=require", tcp("::1", Some(1))),
    ] {
        assert_eq!(parse(text).expect("a port").host, host, "{text}");
    }
    for text in [
        "latticedb://db.example.com:0/demo",
        "latticedb://db.example.com:65536/demo",
        "latticedb://db.example.com:-1/demo",
        "latticedb://db.example.com:abc/demo",
        "latticedb://db.example.com:/demo",
        "host=db.example.com port=0",
        "host=db.example.com port=70000",
    ] {
        assert!(matches!(parse(text), Err(ConnectError::Port(_))), "{text}");
    }
    // A socket has no port: said by name.
    assert_eq!(
        parse("host=/run/latticedb/latticedb.sock port=5432").expect_err("a socket has no port"),
        ConnectError::Value {
            key: "port".into(),
            reason: "a port goes with a TCP host, not with a socket".into()
        }
    );
    assert_eq!(
        parse("port=5432")
            .expect_err("a port with no host")
            .to_string(),
        "port: a port with no host: name `host=<name>`"
    );
    // A port that is not a number is said to be that, not "above 65535".
    for (text, word) in [
        (
            "latticedb://db.example.com:abc/demo",
            "not a port (a number)",
        ),
        (
            "latticedb://db.example.com:-1/demo",
            "not a port (a number)",
        ),
        ("latticedb://db.example.com:65536/demo", "above 65535"),
        ("latticedb://db.example.com:0/demo", "0 names no port"),
    ] {
        let message = parse(text).expect_err(text).to_string();
        assert!(message.contains(word), "{text}: {message}");
    }
    // An empty port is refused as a value, by name.
    assert!(matches!(
        parse("host=db.example.com port="),
        Err(ConnectError::Value { ref key, .. }) if key == "port"
    ));
}

#[test]
fn tls_is_a_choice_never_a_fallback() {
    for (word, tls) in [("disable", Tls::Disable), ("require", Tls::Require)] {
        let text = format!("host=db.example.com tls={word}");
        assert_eq!(parse(&text).expect("a TLS state").tls, tls, "{word}");
        assert_eq!(parse(&text).expect("a TLS state").to_keywords(), text);
    }
    for (word, tls) in [
        ("verify_ca", Tls::VerifyCa),
        ("verify_full", Tls::VerifyFull),
    ] {
        let text = format!("host=db.example.com tls={word} tls_ca=/etc/ca.pem");
        assert_eq!(parse(&text).expect("a TLS state").tls, tls, "{word}");
        assert_eq!(parse(&text).expect("a TLS state").to_keywords(), text);
    }
    // A TCP host has no default TLS state: a string that names one and says
    // none is refused by name, and the message names the four states.
    for text in [
        "host=db.example.com",
        "host=db.example.com port=5432",
        "latticedb://db.example.com:5432/demo",
        "latticedb://[::1]/demo?connect_timeout_ms=5",
        "host=db.example.com tls_ca=/etc/ca.pem",
        "host=db.example.com tls_cert=/etc/c.pem tls_key=/etc/k.key",
    ] {
        let refused = parse(text).expect_err(text);
        let message = refused.to_string();
        assert!(
            matches!(&refused, ConnectError::Tls(_)),
            "{text}: {refused}"
        );
        for word in [
            "disable",
            "require",
            "verify_ca",
            "verify_full",
            "no default",
        ] {
            assert!(message.contains(word), "{text}: {message} lacks {word}");
        }
    }
    // `prefer` is refused by name, as the silent fallback it is.
    let prefer = parse("host=db.example.com tls=prefer").expect_err("prefer");
    assert!(
        matches!(&prefer, ConnectError::Tls(m) if m.contains("prefer") && m.contains("falls back")),
        "{prefer}"
    );
    assert!(matches!(parse("host=a tls=on"), Err(ConnectError::Tls(_))));
    // A Unix socket carries no TLS: the states are refused by name, and the
    // files too — for the socket named, and for the layout's.
    for text in [
        "host=/run/latticedb/latticedb.sock tls=require",
        "tls=verify_ca tls_ca=/etc/ca.pem dbname=demo",
        "latticedb:///demo?tls=disable&tls_ca=/etc/ca.pem",
        "host=/run/latticedb/latticedb.sock tls_cert=/etc/c.pem tls_key=/etc/k.key",
    ] {
        let refused = parse(text).expect_err(text);
        assert!(
            matches!(&refused, ConnectError::Tls(m) | ConnectError::TlsFiles(m) if m.contains("Unix socket")),
            "{text}: {refused}"
        );
    }
    assert_eq!(
        parse("latticedb:///demo?tls=disable").expect("said").tls,
        Tls::Disable
    );
    // A verifying state needs the CAs to verify against.
    for word in ["verify_ca", "verify_full"] {
        let text = format!("host=db.example.com tls={word}");
        assert!(
            matches!(parse(&text), Err(ConnectError::TlsFiles(ref m)) if m.contains("tls_ca") && m.contains(word)),
            "{word}"
        );
        assert_eq!(
            parse(&format!("{text} tls_ca=/etc/ca.pem"))
                .expect("with the CAs")
                .tls
                .name(),
            word
        );
    }
    // A client certificate and its key are named together.
    for text in [
        "host=db.example.com tls=require tls_cert=/etc/c.pem",
        "host=db.example.com tls=require tls_key=/etc/k.key",
    ] {
        assert!(
            matches!(parse(text), Err(ConnectError::TlsFiles(ref m)) if m.contains("together")),
            "{text}"
        );
    }
    let pair = parse("host=db.example.com tls=require tls_cert=/etc/c.pem tls_key=/etc/k.key")
        .expect("a pair");
    assert_eq!(pair.tls_cert.as_deref(), Some(Path::new("/etc/c.pem")));
    assert_eq!(pair.tls_key.as_deref(), Some(Path::new("/etc/k.key")));
    // `require` encrypts and verifies nothing: a CA named with it is refused,
    // not ignored — as are files with `disable`.
    assert!(matches!(
        parse("host=db.example.com tls=require tls_ca=/etc/ca.pem"),
        Err(ConnectError::TlsFiles(ref m)) if m.contains("verifies nothing")
    ));
    assert!(matches!(
        parse("host=db.example.com tls=disable tls_ca=/etc/ca.pem"),
        Err(ConnectError::TlsFiles(ref m)) if m.contains("disable")
    ));
}

#[test]
fn every_malformed_string_is_refused_by_name() {
    let cases: &[(&str, ConnectError, &str)] = &[
        ("", ConnectError::Empty, "empty"),
        ("   ", ConnectError::Empty, "empty"),
        (
            "postgres://bob@host/demo",
            ConnectError::Scheme("postgres".into()),
            "postgres",
        ),
        ("latticedb:/demo", ConnectError::Shape(String::new()), "://"),
        ("latticedb:demo", ConnectError::Shape(String::new()), "://"),
        (
            "postgres:dbname=demo",
            ConnectError::Shape(String::new()),
            "://",
        ),
        (
            "latticedb://[::1/demo",
            ConnectError::Authority(String::new()),
            "closes",
        ),
        (
            "latticedb://[]/demo",
            ConnectError::Authority(String::new()),
            "empty",
        ),
        (
            "latticedb://:5432/demo",
            ConnectError::Authority(String::new()),
            "no host",
        ),
        (
            "latticedb://[::1]x/demo",
            ConnectError::Authority(String::new()),
            "follows",
        ),
        (
            "latticedb://::1/demo",
            ConnectError::Authority(String::new()),
            "brackets",
        ),
        (
            "host=::1",
            ConnectError::Authority(String::new()),
            "brackets",
        ),
        (
            "latticedb://bob@/",
            ConnectError::Value {
                key: "dbname".into(),
                reason: String::new(),
            },
            "empty",
        ),
        (
            "latticedb:///db?",
            ConnectError::Shape(String::new()),
            "empty",
        ),
        (
            "latticedb:///db?tls",
            ConnectError::Shape(String::new()),
            "key=value",
        ),
        (
            "latticedb:///db?=x",
            ConnectError::Shape(String::new()),
            "key",
        ),
        (
            "latticedb:///db?tls=",
            ConnectError::Value {
                key: "tls".into(),
                reason: String::new(),
            },
            "empty",
        ),
        (
            "latticedb:///db?foo=1",
            ConnectError::UnknownKey("foo".into()),
            "foo",
        ),
        (
            "latticedb:///db?database=x",
            ConnectError::UnknownKey("database".into()),
            "dbname",
        ),
        (
            "latticedb:///db?TLS=require",
            ConnectError::UnknownKey("TLS".into()),
            "TLS",
        ),
        (
            "latticedb://db.example.com/db?tls=require&tls=disable",
            ConnectError::DuplicateKey("tls".into()),
            "twice",
        ),
        (
            "latticedb:///demo?dbname=x",
            ConnectError::DuplicateKey("dbname".into()),
            "twice",
        ),
        (
            "latticedb://bob@/db?user=alice",
            ConnectError::DuplicateKey("user".into()),
            "twice",
        ),
        (
            "latticedb:///demo?tls=disable&tls=disable",
            ConnectError::DuplicateKey("tls".into()),
            "twice",
        ),
        (
            "latticedb://bob@/db?password=a&password=b",
            ConnectError::DuplicateKey("password".into()),
            "twice",
        ),
        (
            "host=a host=b",
            ConnectError::DuplicateKey("host".into()),
            "twice",
        ),
        (
            "host=/tmp/a.sock host=/tmp/b.sock",
            ConnectError::DuplicateKey("host".into()),
            "twice",
        ),
        (
            "latticedb:///db?host=%2Ftmp%2Fa.sock&host=%2Ftmp%2Fb.sock",
            ConnectError::DuplicateKey("host".into()),
            "twice",
        ),
        (
            "latticedb://a/db?host=b",
            ConnectError::DuplicateKey("host".into()),
            "twice",
        ),
        (
            "latticedb:///db#frag",
            ConnectError::Shape(String::new()),
            "fragment",
        ),
        (
            "latticedb:///my db",
            ConnectError::Shape(String::new()),
            "percent-encoded",
        ),
        ("dbname=a%zz", ConnectError::Escape(String::new()), "escape"),
        ("dbname=a%", ConnectError::Escape(String::new()), "bare"),
        ("dbname=%ff", ConnectError::Encoding(String::new()), "UTF-8"),
        ("dbname", ConnectError::Shape(String::new()), "key=value"),
        (
            "dbname=d host",
            ConnectError::Shape(String::new()),
            "key=value",
        ),
        ("=x", ConnectError::Shape(String::new()), "key"),
        (
            "dbname=",
            ConnectError::Value {
                key: "dbname".into(),
                reason: String::new(),
            },
            "empty",
        ),
        (
            "host=",
            ConnectError::Value {
                key: "host".into(),
                reason: String::new(),
            },
            "empty",
        ),
        (
            "port=5432",
            ConnectError::Value {
                key: "port".into(),
                reason: String::new(),
            },
            "no host",
        ),
        (
            "connect_timeout_ms=-1",
            ConnectError::Value {
                key: "connect_timeout_ms".into(),
                reason: String::new(),
            },
            "milliseconds",
        ),
        (
            "connect_timeout_ms=soon",
            ConnectError::Value {
                key: "connect_timeout_ms".into(),
                reason: String::new(),
            },
            "milliseconds",
        ),
        (
            "latticedb://bob@/db?connect_timeout_ms=99999999999999999999999",
            ConnectError::Value {
                key: "connect_timeout_ms".into(),
                reason: String::new(),
            },
            "too large",
        ),
        (
            "latticedb://:pw@host/db",
            ConnectError::Authority(String::new()),
            "password",
        ),
        (
            "latticedb://@host/db",
            ConnectError::Value {
                key: "user".into(),
                reason: String::new(),
            },
            "user",
        ),
    ];
    for (text, expected, word) in cases {
        let refused = parse(text).expect_err(text);
        // Carrying variants are compared whole; the others carry the
        // message, which the word below checks.
        if let (ConnectError::Value { key: found, .. }, ConnectError::Value { key: wanted, .. }) =
            (&refused, expected)
        {
            assert_eq!(found, wanted, "{text}: {refused}");
        } else if matches!(
            expected,
            ConnectError::Empty
                | ConnectError::Scheme(_)
                | ConnectError::UnknownKey(_)
                | ConnectError::DuplicateKey(_)
        ) {
            assert_eq!(refused, *expected, "{text}");
        } else {
            assert_eq!(
                std::mem::discriminant(&refused),
                std::mem::discriminant(expected),
                "{text}: {refused}"
            );
        }
        assert!(
            refused.to_string().contains(word),
            "{text}: `{refused}` does not say `{word}`"
        );
    }
    // The message of an unknown key names the keys there are.
    let message = parse("latticedb:///db?foo=1").expect_err("foo").to_string();
    for key in connect::KEYS {
        assert!(message.contains(key), "{message} lacks {key}");
    }
    // Zero is a timeout: none at all, said.
    assert_eq!(
        parse("host=a tls=require connect_timeout_ms=0")
            .expect("zero")
            .connect_timeout_ms,
        Some(0)
    );
    assert_eq!(
        parse("host=a tls=require connect_timeout_ms=18446744073709551615")
            .expect("the largest")
            .connect_timeout_ms,
        Some(u64::MAX)
    );
}

#[test]
fn the_library_takes_a_password_and_keeps_it_out_of_its_prints() {
    let c = parse("latticedb://bob@db.example.com/demo?password=sec%72et&tls=require")
        .expect("a password");
    let password = c.password.clone().expect("the password");
    assert_eq!(password.expose(), "secret");
    assert_eq!(password.to_string(), "***");
    assert!(!format!("{c:?}").contains("secret"), "{c:?}");
    assert!(format!("{c:?}").contains("Secret(***)"));
    // The URL form prints the password as the key it is, in the query; the
    // keyword form too; both read back to the same connection.
    assert_eq!(
        c.to_url(),
        "latticedb://bob@db.example.com/demo?password=secret&tls=require"
    );
    assert_eq!(
        c.to_keywords(),
        "host=db.example.com dbname=demo user=bob password=secret tls=require"
    );
    assert_eq!(parse(&c.to_url()).expect("reads back"), c);
    assert_eq!(parse(&c.to_keywords()).expect("reads back"), c);
    let odd = parse("user=bob password=p%40ss%3Aword dbname=d").expect("odd characters");
    assert_eq!(
        odd.password.clone().map(|p| p.expose().to_string()),
        Some("p@ss:word".into())
    );
    assert_eq!(
        parse(&odd.to_keywords()).expect("reads back").password,
        odd.password
    );
    // A password given twice is refused.
    assert_eq!(
        parse("user=bob password=a password=b").expect_err("twice"),
        ConnectError::DuplicateKey("password".into())
    );
}
