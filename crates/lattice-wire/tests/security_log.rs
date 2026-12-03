//! ARCHITECTURE §12.1 — the `security` audit channel. Authentication failures
//! and the cooldown they trigger are structured events carrying the source and
//! the outcome — and never anything that could authenticate anyone.

use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt;

fn capture(run: impl FnOnce()) -> String {
    struct Sink(Arc<Mutex<String>>);
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let mut out = self
                .0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?;
            out.push_str(&String::from_utf8_lossy(buf));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buffer = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&buffer);
    let layer = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_target(true)
        .with_writer(move || Sink(Arc::clone(&sink)));
    tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
        // Callsite interest is cached PROCESS-wide — rebuild for this subscriber.
        tracing::callsite::rebuild_interest_cache();
        run();
    });
    buffer.lock().map(|out| out.clone()).unwrap_or_default()
}

/// Five wrong proofs from one source → five `security.auth_failed` events, then
/// `security.cooldown_active`; the refused sixth attempt is
/// `security.auth_refused_cooldown`. Every line is on the security channel and
/// no line carries the password or the proof.
#[test]
fn auth_failures_and_cooldown_are_audited_without_secrets() {
    let policy = PolicyTable {
        rules: vec![PolicyRule {
            listener: "tcp".into(),
            database: "any".into(),
            subject_pattern: "*".into(),
            source: "any".into(),
            tls_state: TlsState::Any,
            methods: vec![AuthMethod::ScramSha256],
            scope_bound: vec![],
        }],
    };
    let mut engine = AuthEngine::new(policy);
    engine.set_verifier("alice", "correct-horse-battery");
    let source = "10.9.9.9:5";
    let password = "correct-horse-battery";
    let proof = "QlVHVV9OT1QtQS1LRVk=";

    let log = capture(|| {
        for i in 0..5 {
            let (_, server) = engine
                .authenticate_scram(
                    "tcp",
                    "db",
                    source,
                    TlsState::Any,
                    &format!("n,,n=alice,r=c{i}"),
                    None,
                )
                .expect("step 1");
            let err = engine
                .complete_scram(
                    "tcp",
                    "db",
                    source,
                    TlsState::Any,
                    &server,
                    &format!("c=biws,r=c{i},p={proof}"),
                )
                .expect_err("wrong proof");
            // Any failure counts — a wrong nonce or a wrong proof alike.
            assert!(
                !matches!(err, lattice_wire::auth::AuthError::CooldownActive),
                "attempt {i}: {err:?}"
            );
        }
        let refused = engine
            .authenticate_scram("tcp", "db", source, TlsState::Any, "n,,n=alice,r=c9", None)
            .expect_err("cooldown");
        assert_eq!(refused, lattice_wire::auth::AuthError::CooldownActive);
    });

    let count = |event: &str| log.matches(event).count();
    assert_eq!(count("\"event\":\"security.auth_failed\""), 5, "{log}");
    assert_eq!(count("\"event\":\"security.cooldown_active\""), 1, "{log}");
    assert_eq!(
        count("\"event\":\"security.auth_refused_cooldown\""),
        1,
        "{log}"
    );
    assert_eq!(log.lines().count(), 7, "nothing else is logged: {log}");
    assert!(
        log.lines()
            .all(|l| l.contains("\"target\":\"latticedb::security\"") && l.starts_with('{')),
        "{log}"
    );
    assert!(log.contains("\"source\":\"10.9.9.9:5\""), "{log}");
    assert!(log.contains("\"consecutive_failures\":5"), "{log}");
    // The no-secrets law.
    for secret in [password, proof, "ClientKey", "StoredKey", "biws"] {
        assert!(!log.contains(secret), "a secret reached the log: {secret}");
    }
}
