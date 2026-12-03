//! The pooler's resumption credential (SPEC-02 §4, §12.38 — BL-04; T-405).
//!
//! A pooler terminates its clients' TLS and binds each of them to one
//! upstream connection. When that connection is lost the pooler opens a
//! fresh one and has to authenticate it — with nothing of the client's
//! (§12.28: no credential lives in the pooler). It authenticates with the
//! host's own statement instead: *subject S authenticated, until T*,
//! signed by the host and bound to the certificate of the proxy that
//! presents it. The pooler asserts nothing; it relays the host's assertion,
//! and the policy table admits the method like any other.
//!
//! Format (version 1), base64 for the AUTH frame:
//! `[1 version][8 expires_ms][2 subject_len][subject][32 binder][16 nonce][32 tag]`
//! with `tag = HMAC-SHA-256(host_key, everything before it)`. `expires_ms`
//! is on the auth engine's clock. `binder` is SHA-256 of the DER of the
//! leaf certificate the connection presented when the credential was
//! issued, and must equal the presenting connection's: a credential
//! presented from any other certificate is refused, so one that leaks from
//! a pooler is worthless without the pooler's key.

use crate::auth::{AuthDecision, AuthEngine, AuthError, AuthMethod, TlsState};
use crate::crypto::{hmac_sha256, sha256};
use rustls::pki_types::CertificateDer;

/// The credential format's version.
pub const VERSION: u8 = 1;
const EXPIRES_LEN: usize = 8;
const SUBJECT_LEN_PREFIX: usize = 2;
const BINDER_LEN: usize = 32;
const NONCE_LEN: usize = 16;
const TAG_LEN: usize = 32;
/// The shortest a well-formed credential is: an empty subject.
pub const MIN_LEN: usize = 1 + EXPIRES_LEN + SUBJECT_LEN_PREFIX + BINDER_LEN + NONCE_LEN + TAG_LEN;
/// The longest subject a credential names.
pub const MAX_SUBJECT_LEN: usize = 1024;

/// Why a credential could not be issued: the host has no entropy, or the
/// subject does not fit. Never a half credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    Entropy(String),
    SubjectTooLong { len: usize },
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Entropy(reason) => write!(f, "the host's entropy: {reason}"),
            Self::SubjectTooLong { len } => {
                write!(f, "a subject of {len} bytes: at most {MAX_SUBJECT_LEN}")
            }
        }
    }
}

impl std::error::Error for CredentialError {}

/// What a credential says, once its signature is verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub subject: String,
    pub expires_ms: u64,
}

/// The binder of a certificate: SHA-256 of its DER.
pub fn binder_of(cert: &CertificateDer<'_>) -> [u8; BINDER_LEN] {
    sha256(cert.as_ref())
}

/// Two tags compared in time independent of where they differ.
fn tags_agree(a: &[u8], b: &[u8]) -> bool {
    sha256(a) == sha256(b)
}

impl AuthEngine {
    /// Sign credentials with `key` instead of a random one per engine — for
    /// a test, or two engines that must honour each other's credentials.
    pub fn set_pooler_key(&mut self, key: [u8; 32]) -> &mut Self {
        self.pooler_key = Some(key);
        self
    }

    /// Whether any rule admits `pooler_token` on `listener`: a credential
    /// is issued on a connection only when it does — off unless configured.
    pub fn admits_pooler_token(&self, listener: &str) -> bool {
        self.policy.rules.iter().any(|rule| {
            rule.admits(AuthMethod::PoolerToken)
                && (rule.listener == "any" || rule.listener == listener)
        })
    }

    fn signing_key(&mut self) -> Result<[u8; 32], CredentialError> {
        if let Some(key) = self.pooler_key {
            return Ok(key);
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| CredentialError::Entropy(e.to_string()))?;
        self.pooler_key = Some(key);
        Ok(key)
    }

    /// Issue the credential a pooler presents on a fresh connection: the
    /// host's statement that `subject` authenticated, for `ttl_ms` on the
    /// engine's clock, presented only from the certificate `binder` names.
    pub fn issue_credential(
        &mut self,
        subject: &str,
        binder: &[u8; BINDER_LEN],
        ttl_ms: u64,
    ) -> Result<Vec<u8>, CredentialError> {
        let key = self.signing_key()?;
        if subject.len() > MAX_SUBJECT_LEN {
            return Err(CredentialError::SubjectTooLong { len: subject.len() });
        }
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| CredentialError::Entropy(e.to_string()))?;
        let mut out = Vec::with_capacity(MIN_LEN + subject.len());
        out.push(VERSION);
        out.extend_from_slice(&((self.now_ms)().saturating_add(ttl_ms)).to_le_bytes());
        out.extend_from_slice(
            &u16::try_from(subject.len())
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(subject.as_bytes());
        out.extend_from_slice(binder);
        out.extend_from_slice(&nonce);
        let tag = hmac_sha256(&key, &out);
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// The credential's statement, if it is the host's, unexpired, and
    /// presented from the certificate it is bound to. Anything else is
    /// `AuthFailed` — the same answer for every fault, so the frame gives
    /// no oracle (WPT-4.5).
    fn open_credential(
        &self,
        credential: &[u8],
        binder: &[u8; BINDER_LEN],
    ) -> Result<Statement, AuthError> {
        let refused = || AuthError::AuthFailed;
        let Some(key) = self.pooler_key else {
            // This host never issued one.
            return Err(refused());
        };
        let (body, tag) = credential
            .split_at_checked(credential.len().saturating_sub(TAG_LEN))
            .ok_or_else(refused)?;
        if body.len() < MIN_LEN - TAG_LEN || body[0] != VERSION {
            return Err(refused());
        }
        if !tags_agree(tag, &hmac_sha256(&key, body)) {
            return Err(refused());
        }
        let subject_len = usize::from(u16::from_le_bytes([
            body[1 + EXPIRES_LEN],
            body[1 + EXPIRES_LEN + 1],
        ]));
        if body.len() != MIN_LEN - TAG_LEN + subject_len || subject_len > MAX_SUBJECT_LEN {
            return Err(refused());
        }
        let expires_ms = u64::from_le_bytes(
            body[1..1 + EXPIRES_LEN]
                .try_into()
                .unwrap_or([0; EXPIRES_LEN]),
        );
        if (self.now_ms)() >= expires_ms {
            return Err(refused());
        }
        let binder_at = 1 + EXPIRES_LEN + SUBJECT_LEN_PREFIX + subject_len;
        if body[binder_at..binder_at + BINDER_LEN] != binder[..] {
            return Err(refused());
        }
        let subject = std::str::from_utf8(&body[1 + EXPIRES_LEN + SUBJECT_LEN_PREFIX..binder_at])
            .map_err(|_| refused())?
            .to_string();
        Ok(Statement {
            subject,
            expires_ms,
        })
    }

    /// AUTH `pooler_token` (§12.38): one frame, the credential base64 in
    /// `auth_data`, on a connection whose verified client certificate is
    /// `binder`. The subject is the credential's; the policy decides as for
    /// any method, and the rule must be one that admits this method.
    pub fn authenticate_pooler_token(
        &mut self,
        listener: &str,
        database: &str,
        source: &str,
        tls: TlsState,
        credential: &[u8],
        binder: &[u8; BINDER_LEN],
    ) -> Result<AuthDecision, AuthError> {
        if self.cooldown_active(source) {
            tracing::warn!(
                target: "latticedb::security",
                event = "security.auth_refused_cooldown",
                source
            );
            return Err(AuthError::CooldownActive);
        }
        // Every fault of the credential itself is one answer, and counts
        // towards the source's cooldown like any failed authentication.
        let statement = match self.open_credential(credential, binder) {
            Ok(statement) => statement,
            Err(e) => {
                self.record_failure(source, AuthMethod::PoolerToken);
                return Err(e);
            }
        };
        let (_rule, scopes) = self.policy.resolve_scopes(
            listener,
            database,
            &statement.subject,
            source,
            tls,
            &[AuthMethod::PoolerToken],
        )?;
        self.record_success(source, &statement.subject, AuthMethod::PoolerToken);
        Ok(AuthDecision {
            subject: statement.subject,
            method: AuthMethod::PoolerToken,
            scope_ceiling: scopes,
            cooldown: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{PolicyRule, PolicyTable};
    use crate::crypto::{base64_decode, base64_encode};
    use std::sync::Arc;

    fn policy() -> PolicyTable {
        PolicyTable {
            rules: vec![PolicyRule {
                listener: "tcp".into(),
                database: "any".into(),
                subject_pattern: "svc_*".into(),
                source: "any".into(),
                tls_state: TlsState::VerifyCa,
                methods: vec![AuthMethod::PoolerToken],
                scope_bound: vec!["read_subtree".into()],
            }],
        }
    }

    /// An engine with a known key and a clock the test moves.
    fn an_engine() -> (AuthEngine, Arc<std::sync::atomic::AtomicU64>) {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
        let mut engine = AuthEngine::new(policy());
        engine.set_pooler_key([7u8; 32]);
        let clock = Arc::clone(&now);
        engine.now_ms = Arc::new(move || clock.load(std::sync::atomic::Ordering::SeqCst));
        (engine, now)
    }

    #[test]
    fn a_credential_is_the_hosts_statement_bound_to_one_certificate() {
        let (mut engine, _) = an_engine();
        assert!(engine.admits_pooler_token("tcp"));
        assert!(
            !engine.admits_pooler_token("uds"),
            "the rule names its listener"
        );
        let pooler = [1u8; 32];
        let credential = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        assert_eq!(credential.len(), MIN_LEN + "svc_pool".len());
        // Across the wire: base64 in the AUTH frame, and back.
        let decoded = base64_decode(&base64_encode(&credential)).expect("round trips");
        let decision = engine
            .authenticate_pooler_token(
                "tcp",
                "db",
                "10.0.0.9",
                TlsState::VerifyCa,
                &decoded,
                &pooler,
            )
            .expect("the host's own statement");
        assert_eq!(decision.subject, "svc_pool");
        assert_eq!(decision.method, AuthMethod::PoolerToken);
        assert_eq!(decision.scope_ceiling, vec!["read_subtree".to_string()]);
    }

    #[test]
    fn two_credentials_for_one_subject_differ() {
        let (mut engine, _) = an_engine();
        let pooler = [1u8; 32];
        let a = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        let b = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        assert_ne!(a, b, "a nonce tells them apart");
    }

    #[test]
    fn everything_wrong_with_a_credential_is_one_answer() {
        let (mut engine, now) = an_engine();
        // Many faults in a row: the cooldown is another test's.
        engine.failure_threshold = u32::MAX;
        let pooler = [1u8; 32];
        let credential = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        let authenticate = |engine: &mut AuthEngine, bytes: &[u8], binder: &[u8; 32]| {
            engine.authenticate_pooler_token(
                "tcp",
                "db",
                "10.0.0.9",
                TlsState::VerifyCa,
                bytes,
                binder,
            )
        };
        // Another certificate: the binder is the point.
        assert_eq!(
            authenticate(&mut engine, &credential, &[2u8; 32]).err(),
            Some(AuthError::AuthFailed)
        );
        // Past its TTL.
        now.store(61_001, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            authenticate(&mut engine, &credential, &pooler).err(),
            Some(AuthError::AuthFailed)
        );
        now.store(1_000, std::sync::atomic::Ordering::SeqCst);
        // A flipped bit anywhere — in the statement, and in the tag.
        for at in [0usize, 9, MIN_LEN - 1, credential.len() - 1] {
            let mut tampered = credential.clone();
            tampered[at] ^= 1;
            assert_eq!(
                authenticate(&mut engine, &tampered, &pooler).err(),
                Some(AuthError::AuthFailed),
                "byte {at}"
            );
        }
        // Signed by another host.
        let (mut other, _) = an_engine();
        other.set_pooler_key([9u8; 32]);
        let theirs = other
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        assert_eq!(
            authenticate(&mut engine, &theirs, &pooler).err(),
            Some(AuthError::AuthFailed)
        );
        // Not a credential at all.
        for junk in [
            Vec::new(),
            vec![0; MIN_LEN - 1],
            vec![0; MIN_LEN],
            vec![255; 200],
        ] {
            assert_eq!(
                authenticate(&mut engine, &junk, &pooler).err(),
                Some(AuthError::AuthFailed)
            );
        }
    }

    #[test]
    fn the_policy_decides_as_for_any_method() {
        let (mut engine, _) = an_engine();
        let pooler = [1u8; 32];
        // A subject the rule's pattern does not cover.
        let theirs = engine
            .issue_credential("alice", &pooler, 60_000)
            .expect("issued");
        assert_eq!(
            engine
                .authenticate_pooler_token(
                    "tcp",
                    "db",
                    "10.0.0.9",
                    TlsState::VerifyCa,
                    &theirs,
                    &pooler
                )
                .err(),
            Some(AuthError::NoMatchingRule)
        );
        // Another listener: no rule.
        let mine = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        assert_eq!(
            engine
                .authenticate_pooler_token("uds", "db", "10.0.0.9", TlsState::None, &mine, &pooler)
                .err(),
            Some(AuthError::NoMatchingRule)
        );
        // A SCRAM-only rule in front of the `svc_*` one: for the credential
        // it is passed over to the rule that admits it (§12.40) — the first
        // match stands within a method, not across methods.
        engine.policy.rules.insert(
            0,
            PolicyRule {
                listener: "tcp".into(),
                database: "db".into(),
                subject_pattern: "svc_other".into(),
                source: "any".into(),
                tls_state: TlsState::Any,
                methods: vec![AuthMethod::ScramSha256],
                scope_bound: Vec::new(),
            },
        );
        let other_subject = engine
            .issue_credential("svc_other", &pooler, 60_000)
            .expect("issued");
        let passed_over = engine
            .authenticate_pooler_token(
                "tcp",
                "db",
                "10.0.0.9",
                TlsState::VerifyCa,
                &other_subject,
                &pooler,
            )
            .expect("passed over to the `svc_*` rule");
        assert_eq!(passed_over.scope_ceiling, vec!["read_subtree"]);

        // A connection whose covering rules admit another method only:
        // the refusal names it.
        engine.policy.rules.insert(
            0,
            PolicyRule {
                listener: "tcp".into(),
                database: "db".into(),
                subject_pattern: "plain".into(),
                source: "any".into(),
                tls_state: TlsState::Any,
                methods: vec![AuthMethod::ScramSha256],
                scope_bound: Vec::new(),
            },
        );
        let plain = engine
            .issue_credential("plain", &pooler, 60_000)
            .expect("issued");
        assert!(matches!(
            engine
                .authenticate_pooler_token(
                    "tcp",
                    "db",
                    "10.0.0.9",
                    TlsState::VerifyCa,
                    &plain,
                    &pooler
                )
                .err(),
            Some(AuthError::MethodMismatch {
                required: AuthMethod::ScramSha256,
                attempted: AuthMethod::PoolerToken
            })
        ));
    }

    #[test]
    fn failures_count_towards_the_cooldown() {
        let (mut engine, _) = an_engine();
        let pooler = [1u8; 32];
        for _ in 0..5 {
            let _ = engine.authenticate_pooler_token(
                "tcp",
                "db",
                "10.0.0.9",
                TlsState::VerifyCa,
                &[0; 40],
                &pooler,
            );
        }
        let credential = engine
            .issue_credential("svc_pool", &pooler, 60_000)
            .expect("issued");
        assert_eq!(
            engine
                .authenticate_pooler_token(
                    "tcp",
                    "db",
                    "10.0.0.9",
                    TlsState::VerifyCa,
                    &credential,
                    &pooler
                )
                .err(),
            Some(AuthError::CooldownActive),
            "the sixth attempt is refused before the credential is read"
        );
    }

    #[test]
    fn the_policy_names_what_a_pooler_rule_must_ask() {
        let ok = PolicyTable::from_toml(
            "[[rules]]\nlistener = \"tcp\"\nmethod = \"pooler_token\"\ntls = \"verify_ca\"\n",
        )
        .expect("a certificate is required");
        assert_eq!(ok.rules[0].methods, vec![AuthMethod::PoolerToken]);
        let refused = PolicyTable::from_toml(
            "[[rules]]\nlistener = \"tcp\"\nmethod = \"pooler_token\"\ntls = \"require\"\n",
        )
        .expect_err("no binder without a verified certificate");
        assert!(refused.contains("verify_ca or verify_full"), "{refused}");
        assert_eq!(
            AuthMethod::from_str("pooler_token").map(|m| m.name()),
            Some("pooler_token")
        );
    }

    #[test]
    fn a_host_without_the_method_issues_nothing_by_policy_and_a_long_subject_is_refused() {
        let (mut engine, _) = an_engine();
        assert!(!engine.admits_pooler_token("admin"));
        let pooler = [1u8; 32];
        let long = "x".repeat(MAX_SUBJECT_LEN + 1);
        assert_eq!(
            engine.issue_credential(&long, &pooler, 1).err(),
            Some(CredentialError::SubjectTooLong {
                len: MAX_SUBJECT_LEN + 1
            })
        );
        let fits = "x".repeat(MAX_SUBJECT_LEN);
        let credential = engine.issue_credential(&fits, &pooler, 1).expect("issued");
        // Its own policy does not cover it: the statement is the host's all the same.
        assert_eq!(
            engine
                .authenticate_pooler_token(
                    "tcp",
                    "db",
                    "10.0.0.9",
                    TlsState::VerifyCa,
                    &credential,
                    &pooler
                )
                .err(),
            Some(AuthError::NoMatchingRule)
        );
    }
}
