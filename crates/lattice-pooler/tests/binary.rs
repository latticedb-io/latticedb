//! `lattice-pooler` as a process: what it says when started wrong, and that
//! started right it listens where the file says, logs, and stops cleanly on
//! `SIGTERM` — the socket file gone with it.

use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use latticedb_tests::evidence;

const BIN: &str = env!("CARGO_BIN_EXE_lattice-pooler");

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "lattice-pooler-binary-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn text(&self, name: &str) -> String {
        self.path(name).display().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> (i32, String) {
    // Through the evidence recorder (TASKS.md T-509).
    let mut argv = vec![BIN.to_string()];
    argv.extend(args.iter().map(|arg| (*arg).to_string()));
    let out = evidence::output(&argv, |command| command.output()).expect("the binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

/// A PKI in files: the pooler's certificate and key, and the CA.
fn write_pki(dir: &Dir) {
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
    let ca_key = KeyPair::generate().expect("a CA key");
    let mut ca = CertificateParams::new(Vec::<String>::new()).expect("CA params");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca.self_signed(&ca_key).expect("the CA");
    let key = KeyPair::generate().expect("a key");
    let mut params = CertificateParams::new(vec!["db.internal".to_string()]).expect("params");
    params
        .extended_key_usages
        .push(ExtendedKeyUsagePurpose::ServerAuth);
    params
        .extended_key_usages
        .push(ExtendedKeyUsagePurpose::ClientAuth);
    let cert = params
        .signed_by(&key, &ca, &ca_key)
        .expect("the certificate");
    std::fs::write(dir.path("ca.pem"), ca.pem()).expect("the CA file");
    std::fs::write(dir.path("cert.pem"), cert.pem()).expect("the certificate file");
    std::fs::write(dir.path("key.pem"), key.serialize_pem()).expect("the key file");
}

fn upstream_section(dir: &Dir, ca: &str, cert: &str, key: &str) -> String {
    format!(
        "[upstream]\naddress = \"127.0.0.1:1\"\nserver_name = \"db.internal\"\nca_file = \"{ca}\"\ncert_file = \"{cert}\"\nkey_file = \"{key}\"\n",
        ca = dir.text(ca),
        cert = dir.text(cert),
        key = dir.text(key),
    )
}

#[test]
fn started_wrong_it_says_how() {
    let (code, text) = run(&[]);
    assert_eq!(code, 2);
    assert!(
        text.contains("usage: lattice-pooler --config <file.toml>"),
        "{text}"
    );
    let (code, text) = run(&["--help"]);
    assert_eq!(code, 2, "--help is not a run");
    assert!(text.contains("usage:"), "{text}");
    let (code, text) = run(&["--config"]);
    assert_eq!(code, 2);
    assert!(text.contains("usage:"), "{text}");
    let dir = Dir::new("wrong");
    let file = dir.path("pooler.toml");
    std::fs::write(&file, "[listen]\nuds = \"/tmp/x.sock\"\nbogus = 1\n").expect("a file");
    let (code, text) = run(&["--config", &file.display().to_string()]);
    assert_eq!(code, 2);
    assert!(text.contains("bogus"), "the key is named: {text}");
    let missing = dir.path("no-such-file.toml");
    let (code, text) = run(&["--config", &missing.display().to_string()]);
    assert_eq!(code, 2);
    assert!(text.contains("no-such-file.toml"), "{text}");
}

#[test]
fn started_right_it_listens_and_stops_cleanly() {
    let dir = Dir::new("right");
    write_pki(&dir);
    // Port 1 is nobody's: the pooler connects per client, so it starts all
    // the same, and nothing here needs an upstream.
    assert!(
        std::net::TcpListener::bind("127.0.0.1:1").is_err(),
        "port 1 is nobody's on this machine"
    );
    let sock = dir.path("pool.sock");
    let file = dir.path("pooler.toml");
    std::fs::write(
        &file,
        format!(
            "[listen]\nuds = \"{}\"\n{}[limits]\nmax_clients = 7\n",
            sock.display(),
            upstream_section(&dir, "ca.pem", "cert.pem", "key.pem")
        ),
    )
    .expect("the file");
    let argv = [
        BIN.to_string(),
        "--config".to_string(),
        file.to_string_lossy().into_owned(),
    ];
    let mut child = evidence::start(&argv, |command| {
        command
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .expect("the binary starts");
    nonblocking(child.stdout.as_ref().expect("stdout"));
    nonblocking(child.stderr.as_ref().expect("stderr"));
    let mut said = String::new();
    let by = Instant::now() + Duration::from_secs(10);
    while !said.contains("pooler.listening") {
        assert!(Instant::now() < by, "it logs that it listens: {said}");
        assert!(
            child.try_wait().expect("the child").is_none(),
            "it stays up: {said}"
        );
        read_more(&mut child, &mut said);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(sock.exists(), "the socket file is where the file says");
    assert!(said.contains("pooler.started"), "{said}");
    std::os::unix::net::UnixStream::connect(&sock).expect("the pooler accepts a connection");

    // SIGTERM: it stops, cleanly, and takes the socket file with it.
    let stopped = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(stopped.success());
    let by = Instant::now() + Duration::from_secs(10);
    let status = loop {
        read_more(&mut child, &mut said);
        match child.try_wait().expect("the child") {
            Some(status) => break status,
            None => {
                assert!(Instant::now() < by, "it stops: {said}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    assert!(status.success(), "{status}: {said}");
    assert!(said.contains("pooler.stopping"), "{said}");
    assert!(!sock.exists(), "the socket file went with it");
    // The pipes were this test's to drain: the evidence record takes the log
    // it collected (TASKS.md T-509).
    child.settle(Some(status), said.as_bytes());
}

/// Both pipes non-blocking, so a poll of them never waits.
fn nonblocking(stream: &impl AsRawFd) {
    // SAFETY: `fcntl` reads, then sets a flag on a descriptor this process
    // owns; it fails only on a bad descriptor.
    unsafe {
        let fd = stream.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        assert!(flags >= 0, "the pipe's flags");
        assert!(
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0,
            "the pipe stays blocking"
        );
    }
}

/// What a pipe has now, and no more.
fn drained(stream: &mut impl Read, said: &mut String) {
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => said.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => panic!("the child's output: {e}"),
        }
    }
}

fn read_more(child: &mut Child, said: &mut String) {
    drained(child.stdout.as_mut().expect("stdout"), said);
    drained(child.stderr.as_mut().expect("stderr"), said);
}

#[test]
fn a_certificate_that_does_not_read_is_refused_before_listening() {
    let dir = Dir::new("no-cert");
    let file = dir.path("pooler.toml");
    std::fs::write(
        &file,
        format!(
            "[listen]\nuds = \"{}\"\n{}",
            dir.path("pool.sock").display(),
            upstream_section(&dir, "no-ca.pem", "no-cert.pem", "no-key.pem")
        ),
    )
    .expect("the file");
    let (code, text) = run(&["--config", &file.display().to_string()]);
    assert_eq!(code, 2);
    assert!(
        text.contains("upstream") && text.contains("no-cert.pem"),
        "by key and by file: {text}"
    );
    assert!(
        !std::path::Path::new(&dir.path("pool.sock")).exists(),
        "nothing was started"
    );
}
