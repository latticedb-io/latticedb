//! Authentication facade (SPEC-02 §4): the policy table (pg_hba pattern —
//! ordered rules, first match), the four v1 auth methods, and the source
//! cooldown (5 consecutive failures ⇒ refused without DB roundtrip).
//!
//! Authn failures → security log (counters here; the log stream is M4).
//! Allow/deny decisions for in-DB operations land in the journal (R11) —
//! NOT here; this crate is connection-auth only.

use crate::scram::{DEFAULT_ITERATIONS, ScramError, ScramServer, ScramVerifier};
use std::collections::BTreeMap;
use std::fmt;

/// Auth methods (SPEC-02 §4 registry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    ScramSha256,
    ScramSha256Plus,
    ClientCert,
    UdsPeer,
    /// Library mode only — never on wire listeners.
    Trust,
    /// A pooler's resumption credential (§12.38, BL-04): the host's own
    /// signed statement that a subject authenticated, bound to the
    /// certificate of the proxy that presents it.
    PoolerToken,
}

impl AuthMethod {
    /// Parse a method name from the policy TOML (not std FromStr — the
    /// Option return distinguishes unknown names).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "scram_sha_256" => Self::ScramSha256,
            "scram_sha_256_plus" => Self::ScramSha256Plus,
            "client_cert" => Self::ClientCert,
            "uds_peer" => Self::UdsPeer,
            "trust" => Self::Trust,
            "pooler_token" => Self::PoolerToken,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ScramSha256 => "scram_sha_256",
            Self::ScramSha256Plus => "scram_sha_256_plus",
            Self::ClientCert => "client_cert",
            Self::UdsPeer => "uds_peer",
            Self::Trust => "trust",
            Self::PoolerToken => "pooler_token",
        }
    }
}

/// TLS state requirement for a rule (§4 policy fields), and — on a
/// connection — the state the connection actually carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsState {
    /// No condition on the connection's state.
    Any,
    /// On a rule: plaintext only. On a connection: no TLS.
    None,
    /// On a rule: TLS or better — a connection that carries more (a client
    /// certificate) satisfies it (§12.25). On a connection: STARTTLS done,
    /// no client certificate presented.
    Require,
    /// On a rule: a verified client certificate or better. On a connection:
    /// the client certificate verified against the host CA, its identity
    /// not asserted.
    VerifyCa,
    /// On a rule and on a connection: the client certificate's identity is
    /// the session's (`client_cert` auth, §4).
    VerifyFull,
}

impl TlsState {
    /// The policy table's name for the state (§4).
    pub fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::None => "none",
            Self::Require => "require",
            Self::VerifyCa => "verify_ca",
            Self::VerifyFull => "verify_full",
        }
    }

    /// Where the state stands among `None < Require < VerifyCa < VerifyFull`;
    /// `Any` stands nowhere.
    fn level(self) -> u8 {
        match self {
            Self::Any => 0,
            Self::None => 0,
            Self::Require => 1,
            Self::VerifyCa => 2,
            Self::VerifyFull => 3,
        }
    }

    /// Whether a connection in state `self` satisfies a rule's `requirement`
    /// (§12.25): `any` asks nothing; `none` asks for plaintext; the rest are
    /// minimums — a connection that carries more than asked satisfies them.
    fn satisfies(self, requirement: TlsState) -> bool {
        match requirement {
            Self::Any => true,
            Self::None => self == Self::None,
            _ => self.level() >= requirement.level(),
        }
    }
}

/// One ordered policy rule (SPEC-02 §4):
/// `(listener, database, subject_pattern, source, tls_state) → (methods, scope_bound)`.
///
/// A rule names the methods its connection class may authenticate by — one,
/// as `method = "scram_sha_256"`, or several, as
/// `method = ["scram_sha_256", "pooler_token"]` (§12.40): the rule's scope
/// bound applies to each. A list is never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRule {
    pub listener: String,
    pub database: String,
    pub subject_pattern: String,
    pub source: String,
    pub tls_state: TlsState,
    pub methods: Vec<AuthMethod>,
    pub scope_bound: Vec<String>,
}

impl PolicyRule {
    /// Whether this rule admits `method`.
    pub fn admits(&self, method: AuthMethod) -> bool {
        self.methods.contains(&method)
    }

    /// The first method the rule names: what a refusal names.
    pub fn primary(&self) -> Option<AuthMethod> {
        self.methods.first().copied()
    }

    /// Whether the rule's five keys match a connection: listener, database,
    /// subject (exact, or a trailing-`*` prefix), source, and a TLS state the
    /// connection's satisfies.
    fn covers(
        &self,
        listener: &str,
        database: &str,
        subject: &str,
        source: &str,
        tls_state: TlsState,
    ) -> bool {
        let subject_matches = |pattern: &str| -> bool {
            match pattern.strip_suffix('*') {
                Some(prefix) => subject.starts_with(prefix),
                None => pattern == subject,
            }
        };
        (self.listener == "any" || self.listener == listener)
            && (self.database == "any" || self.database == database)
            && (self.subject_pattern == "*" || subject_matches(&self.subject_pattern))
            && (self.source == "any" || self.source == source)
            && tls_state.satisfies(self.tls_state)
    }

    /// The methods as the policy writes them, joined.
    pub fn method_names(&self) -> String {
        self.methods
            .iter()
            .map(|m| m.name())
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

/// The admin plane's listener in the policy table (SPEC-02 §4: `listener:
/// uds|tcp|admin`). Its connections authenticate by client certificate only.
pub const ADMIN_LISTENER: &str = "admin";

/// The policy table: ordered rules, FIRST MATCH wins (pg_hba discipline).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicyTable {
    pub rules: Vec<PolicyRule>,
}

/// A resolved auth decision: the subject + scope ceiling for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthDecision {
    pub subject: String,
    pub method: AuthMethod,
    pub scope_ceiling: Vec<String>,
    /// Cooldown active for this source (refused without DB roundtrip).
    pub cooldown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// The policy table has no matching rule.
    NoMatchingRule,
    /// Authn failure: IDENTICAL text for wrong-password and unknown-user
    /// (WPT-4.5 no-user-oracle law).
    AuthFailed,
    /// Source is in failure cooldown.
    CooldownActive,
    /// Method mismatch: the rule requires client_cert but the client
    /// attempted SCRAM, etc.
    MethodMismatch {
        required: AuthMethod,
        attempted: AuthMethod,
    },
    /// The client named a method this listener does not carry — `trust`
    /// on a wire listener, or a method of a later slice (TLS-bound ones).
    UnsupportedMethod {
        method: String,
    },
    /// The client's channel-binding flag does not fit the connection or the
    /// rule (§4, §12.25): a `scram_sha_256_plus` rule met without
    /// `p=tls-server-end-point`, or a `p=` flag on a connection without TLS.
    ChannelBinding,
    Scram(ScramError),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::NoMatchingRule => write!(f, "no matching policy rule"),
            AuthError::AuthFailed => write!(f, "AUTH_FAILED"),
            AuthError::CooldownActive => write!(f, "connection source in failure cooldown"),
            AuthError::MethodMismatch {
                required,
                attempted,
            } => {
                write!(
                    f,
                    "method mismatch: policy requires {required:?}, client attempted {attempted:?}"
                )
            }
            AuthError::UnsupportedMethod { method } => {
                write!(f, "method `{method}` is not offered on this listener")
            }
            AuthError::ChannelBinding => {
                write!(f, "channel binding does not fit the connection or the rule")
            }
            AuthError::Scram(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// A rule's `method` value: one name, or a list of them —
/// `["scram_sha_256", "pooler_token"]` (§12.40). Every name is known, and
/// the list is never empty.
fn parse_methods(value: &str) -> Result<Vec<AuthMethod>, String> {
    let names: Vec<&str> = if let Some(inner) = value.trim().strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or_else(|| {
            format!("policy: `method = {value}` opens a list and never closes it")
        })?;
        inner
            .split(',')
            .map(|name| name.trim().trim_matches('"'))
            .filter(|name| !name.is_empty())
            .collect()
    } else {
        vec![value.trim().trim_matches('"')]
    };
    let names: Vec<&str> = names.into_iter().filter(|name| !name.is_empty()).collect();
    if names.is_empty() {
        return Err(format!("policy: `method = {value}` names no method"));
    }
    names
        .into_iter()
        .map(|name| {
            AuthMethod::from_str(name).ok_or_else(|| format!("policy: unknown method `{name}`"))
        })
        .collect()
}

impl PolicyTable {
    /// Parse from TOML ([[rules]] array). Strict: unknown keys named.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let mut rules = Vec::new();
        let mut in_rules = false;
        let mut current: Option<PolicyRule> = None;
        let mut set_fields: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line == "[[rules]]" {
                if let Some(r) = current.take() {
                    rules.push(r);
                }
                in_rules = true;
                set_fields.clear();
                continue;
            }
            if !in_rules {
                return Err(format!("policy: line outside [[rules]]: `{line}`"));
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("policy: `{line}` is not key = value"));
            };
            let key = key.trim();
            let value = value.trim().trim_matches('"');
            let mut set = |r: &mut PolicyRule| {
                set_fields.insert(key.to_string());
                match key {
                    "listener" => {
                        r.listener = value.to_string();
                        if !matches!(r.listener.as_str(), "uds" | "tcp" | ADMIN_LISTENER | "any") {
                            return Err(format!(
                                "policy: listener must be uds, tcp, admin or any, not `{}`",
                                r.listener
                            ));
                        }
                    }
                    "database" => r.database = value.to_string(),
                    "subject" => r.subject_pattern = value.to_string(),
                    "source" => r.source = value.to_string(),
                    "tls" => {
                        r.tls_state = match value {
                            "any" => TlsState::Any,
                            "none" => TlsState::None,
                            "require" => TlsState::Require,
                            "verify_ca" => TlsState::VerifyCa,
                            "verify_full" => TlsState::VerifyFull,
                            other => return Err(format!("policy: unknown tls `{other}`")),
                        }
                    }
                    "method" => {
                        // One name, or a list of them (§12.40).
                        r.methods = parse_methods(value)?;
                    }
                    "scope" => {
                        let inner = value
                            .trim_start_matches('[')
                            .trim_end_matches(']')
                            .split(',')
                            .map(|s| s.trim().trim_matches('"').to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        r.scope_bound = inner;
                    }
                    other => return Err(format!("policy: unknown key `{other}`")),
                }
                Ok(())
            };
            if let Some(ref mut r) = current {
                set(r)?;
            } else {
                let mut r = PolicyRule {
                    listener: "tcp".into(),
                    database: "any".into(),
                    subject_pattern: "*".into(),
                    source: "any".into(),
                    tls_state: TlsState::Any,
                    methods: vec![AuthMethod::ScramSha256],
                    scope_bound: Vec::new(),
                };
                set(&mut r)?;
                current = Some(r);
            }
        }
        if let Some(r) = current.take() {
            rules.push(r);
        }
        // The admin listener (§11) authenticates a connection, not a database,
        // and by one method: a rule naming it is checked here, at load —
        // never left to match nothing.
        for r in &rules {
            if r.listener != ADMIN_LISTENER {
                continue;
            }
            if r.database != "any" {
                return Err(format!(
                    "policy: a rule on listener `admin` names no database — database must be \
                     `any`, not `{}`",
                    r.database
                ));
            }
            if r.methods != [AuthMethod::ClientCert] {
                return Err(
                    "policy: a rule on listener `admin` authenticates by client certificate \
                     only — method must be `client_cert`"
                        .into(),
                );
            }
        }
        // A pooler's credential is bound to a verified client certificate
        // (§12.38): a rule that admits the method asks for at least that.
        for r in &rules {
            if r.admits(AuthMethod::PoolerToken)
                && !matches!(r.tls_state, TlsState::VerifyCa | TlsState::VerifyFull)
            {
                return Err(format!(
                    "policy: method `pooler_token` binds its credential to a verified client \
                     certificate: tls must be verify_ca or verify_full, not `{}`",
                    r.tls_state.name()
                ));
            }
        }
        Ok(Self { rules })
    }

    /// First-match lookup by the five keys (pg_hba discipline).
    pub fn match_rule(
        &self,
        listener: &str,
        database: &str,
        subject: &str,
        source: &str,
        tls_state: TlsState,
    ) -> Option<&PolicyRule> {
        self.rules
            .iter()
            .find(|r| r.covers(listener, database, subject, source, tls_state))
    }

    /// The rule that admits one of `attempted` on this connection, with its
    /// scope ceiling (§12.40). First match stands, taken among the rules that
    /// match the connection's five keys: the first of them that admits an
    /// attempted method wins; the others are passed over, not a refusal. No
    /// rule matching the connection is `NoMatchingRule`; rules matching but
    /// none admitting is `MethodMismatch`, naming the first rule's method.
    pub fn resolve_scopes(
        &self,
        listener: &str,
        database: &str,
        subject: &str,
        source: &str,
        tls: TlsState,
        attempted: &[AuthMethod],
    ) -> Result<(&PolicyRule, Vec<String>), AuthError> {
        let mut first: Option<&PolicyRule> = None;
        for rule in self
            .rules
            .iter()
            .filter(|r| r.covers(listener, database, subject, source, tls))
        {
            if first.is_none() {
                first = Some(rule);
            }
            if attempted.iter().any(|method| rule.admits(*method)) {
                return Ok((rule, rule.scope_bound.clone()));
            }
        }
        Err(match first {
            None => AuthError::NoMatchingRule,
            Some(rule) => AuthError::MethodMismatch {
                required: rule.primary().unwrap_or(attempted[0]),
                attempted: attempted[0],
            },
        })
    }
}

/// A monotonic clock in milliseconds, as the engine's cooldown reads it.
pub type ClockMs = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

/// The process's own monotonic clock: milliseconds since the first engine.
fn process_clock_ms() -> ClockMs {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now);
    std::sync::Arc::new(|| {
        START.get().map_or(0, |start| {
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    })
}

/// The authentication runtime: verifiers, identity maps, cooldowns.
pub struct AuthEngine {
    pub policy: PolicyTable,
    /// SCRAM verifiers: username → verifier (host-managed secrets file).
    pub scram_verifiers: BTreeMap<String, ScramVerifier>,
    /// client-cert identity map: cert CN/SAN URI → subject (pg_ident).
    pub cert_map: BTreeMap<String, String>,
    /// UDS peer map: "uid:pid" → subject.
    pub uds_map: BTreeMap<String, String>,
    /// Per-source consecutive failures.
    failures: BTreeMap<String, u32>,
    /// Sources in cooldown, and until when on the engine's clock.
    cooldowns: BTreeMap<String, u64>,
    /// Failures before a cooldown (`auth.failure_threshold`; §4 says 5).
    pub failure_threshold: u32,
    /// How long a cooldown lasts (`auth.failure_cooldown_ms`; §4 says 10 s).
    /// A cooldown that never ended froze a source for the process's life
    /// (ED-44); it ends on the engine's clock, and the source starts over.
    pub failure_cooldown_ms: u64,
    /// The engine's monotonic clock in milliseconds — the cooldown's time
    /// source (the process's own by default; tests move one by hand), and
    /// the resumption credential's.
    pub now_ms: ClockMs,
    /// The key the resumption credentials are signed with (§12.38): random
    /// per engine the first time one is issued, so no credential outlives
    /// the process that issued it; tests set one.
    pub(crate) pooler_key: Option<[u8; 32]>,
    /// Injected server nonce fn (deterministic tests; host RNG in prod).
    pub nonce_fn: crate::scram::NonceFn,
}

impl AuthEngine {
    pub fn new(policy: PolicyTable) -> Self {
        Self {
            policy,
            scram_verifiers: BTreeMap::new(),
            cert_map: BTreeMap::new(),
            uds_map: BTreeMap::new(),
            failures: BTreeMap::new(),
            cooldowns: BTreeMap::new(),
            failure_threshold: 5,
            failure_cooldown_ms: 10_000,
            now_ms: process_clock_ms(),
            nonce_fn: default_nonce,
            pooler_key: None,
        }
    }

    /// Set a SCRAM verifier (CREATE USER path — password derived once).
    pub fn set_verifier(&mut self, username: &str, password: &str) -> &mut Self {
        // Salt: deterministic in tests (host RNG in prod — injected via
        // nonce_fn discipline; D4: salt lives in the secrets file, not the
        // journal).
        let salt = vec![0x42; 16];
        let verifier = ScramVerifier::derive(username, password, &salt, DEFAULT_ITERATIONS);
        self.scram_verifiers.insert(username.to_string(), verifier);
        self
    }

    fn source_key(source: &str) -> String {
        source.to_string()
    }

    /// Cooldown check: refused WITHOUT attempting authn (no DB roundtrip)
    /// until `failure_cooldown_ms` have passed on the engine's clock — then
    /// the source starts over (its failure count with it).
    pub(crate) fn cooldown_active(&mut self, source: &str) -> bool {
        let key = Self::source_key(source);
        match self.cooldowns.get(&key) {
            Some(until) if (self.now_ms)() < *until => true,
            Some(_) => {
                self.cooldowns.remove(&key);
                self.failures.remove(&key);
                false
            }
            None => false,
        }
    }

    pub(crate) fn record_failure(&mut self, source: &str, method: AuthMethod) {
        let counter = self.failures.entry(Self::source_key(source)).or_insert(0);
        *counter += 1;
        // Audit channel (ARCHITECTURE §12.1): outcome, method and source —
        // never a proof, a verifier or anything that could authenticate, and
        // never the subject that was attempted (no user oracle, WPT-4.5).
        tracing::warn!(
            target: "latticedb::security",
            event = "security.auth_failed",
            source,
            method = method.name(),
            consecutive_failures = *counter
        );
        if *counter >= self.failure_threshold {
            self.cooldowns.insert(
                Self::source_key(source),
                (self.now_ms)() + self.failure_cooldown_ms,
            );
            tracing::warn!(
                target: "latticedb::security",
                event = "security.cooldown_active",
                source
            );
        }
    }

    pub(crate) fn record_success(&mut self, source: &str, subject: &str, method: AuthMethod) {
        // Audit channel (ARCHITECTURE §12.1): subject, source, method, outcome.
        tracing::info!(
            target: "latticedb::security",
            event = "security.auth_succeeded",
            source,
            subject,
            method = method.name()
        );
        self.failures.remove(&Self::source_key(source));
        self.cooldowns.remove(&Self::source_key(source));
    }

    /// SCRAM-SHA-256 step 1: process client-first, return (server-first
    /// message, server state). The caller relays the message and collects
    /// the client-final, then calls [`AuthEngine::complete_scram`]. `tls` is
    /// the connection's own TLS state — part of the policy match (§4), so a
    /// `require` rule admits no plaintext connection.
    pub fn authenticate_scram(
        &mut self,
        listener: &str,
        database: &str,
        source: &str,
        tls: TlsState,
        client_first: &str,
        nonce_fn: Option<crate::scram::NonceFn>,
    ) -> Result<(String, ScramServer), AuthError> {
        if self.cooldown_active(source) {
            tracing::warn!(
                target: "latticedb::security",
                event = "security.auth_refused_cooldown",
                source
            );
            return Err(AuthError::CooldownActive);
        }
        // Policy first-match: resolve the method for this connection shape.
        // The subject rides in client-first; the policy resolves per-subject.
        let subject = client_first
            .split_once(",n=")
            .and_then(|(_, r)| r.split_once(",r=").map(|(u, _)| u.to_string()))
            .unwrap_or_default();
        // Either SCRAM variant is admitted by the rule the five keys and the
        // pair resolve to (§12.40); which one this client attempts — whether
        // it binds — is checked just below.
        let (rule, _scopes) = self.policy.resolve_scopes(
            listener,
            database,
            &subject,
            source,
            tls,
            &[AuthMethod::ScramSha256, AuthMethod::ScramSha256Plus],
        )?;
        // Channel binding (§4, §12.25): the gs2 flag says whether the client
        // binds the exchange to the connection's TLS channel
        // (`p=tls-server-end-point`, RFC 5929). A `scram_sha_256_plus` rule
        // takes nothing else; and on a connection without TLS there is no
        // channel to bind, so a `p=` flag is refused whatever the rule. The
        // server-final of step 2 checks the flag again inside the proof.
        let offers_binding = client_first.starts_with("p=");
        // A rule naming only the bound variant takes nothing else; one naming
        // both leaves the choice to the client's flag.
        let bound =
            rule.admits(AuthMethod::ScramSha256Plus) && !rule.admits(AuthMethod::ScramSha256);
        if (bound && !offers_binding) || (offers_binding && tls == TlsState::None) {
            return Err(AuthError::ChannelBinding);
        }
        let nonce_fn = nonce_fn.unwrap_or(self.nonce_fn);
        ScramServer::handle_client_first(client_first, nonce_fn, &self.scram_verifiers).map_err(
            |e| {
                self.record_failure(source, AuthMethod::ScramSha256);
                AuthError::Scram(e)
            },
        )
    }

    /// Complete SCRAM: client_final in → verify → decision (or failure).
    /// Returns (server-final message, decision).
    pub fn complete_scram(
        &mut self,
        listener: &str,
        database: &str,
        source: &str,
        tls: TlsState,
        server: &ScramServer,
        client_final: &str,
    ) -> Result<(String, AuthDecision), AuthError> {
        match server.handle_client_final(client_final) {
            Ok((server_final, _known_user)) => {
                // The username rides in client-first (validated by proof).
                let subject = server.username().to_string();
                let (_, scopes) = self.policy.resolve_scopes(
                    listener,
                    database,
                    &subject,
                    source,
                    tls,
                    &[AuthMethod::ScramSha256, AuthMethod::ScramSha256Plus],
                )?;
                self.record_success(source, &subject, AuthMethod::ScramSha256);
                Ok((
                    server_final,
                    AuthDecision {
                        subject,
                        // DEC-52 (D6): the bound variant for an exchange the
                        // client bound to the TLS channel.
                        method: if server.is_channel_bound() {
                            AuthMethod::ScramSha256Plus
                        } else {
                            AuthMethod::ScramSha256
                        },
                        scope_ceiling: scopes,
                        cooldown: false,
                    },
                ))
            }
            Err(e) => {
                self.record_failure(source, AuthMethod::ScramSha256);
                Err(match e {
                    ScramError::AuthFailed => AuthError::AuthFailed,
                    other => AuthError::Scram(other),
                })
            }
        }
    }

    /// client-cert auth: the TLS layer presents the cert identity (CN or
    /// SAN URI) → subject via the identity map (pg_ident pattern).
    pub fn authenticate_cert(
        &mut self,
        listener: &str,
        database: &str,
        source: &str,
        cert_identity: &str,
    ) -> Result<AuthDecision, AuthError> {
        if self.cooldown_active(source) {
            return Err(AuthError::CooldownActive);
        }
        // cert identity → subject via the identity map (pg_ident), THEN
        // policy lookup for the mapped subject.
        let Some(subject) = self.cert_map.get(cert_identity).cloned() else {
            // Oracle resistance: same error as wrong password.
            self.record_failure(source, AuthMethod::ClientCert);
            return Err(AuthError::AuthFailed);
        };
        let (_rule, scopes) = self.policy.resolve_scopes(
            listener,
            database,
            &subject,
            source,
            TlsState::VerifyFull,
            &[AuthMethod::ClientCert],
        )?;
        self.record_success(source, &subject, AuthMethod::ClientCert);
        Ok(AuthDecision {
            subject,
            method: AuthMethod::ClientCert,
            scope_ceiling: scopes,
            cooldown: false,
        })
    }

    /// The admin listener's authentication (SPEC-02 §4, §11): a verified
    /// client certificate → subject through the identity map, admitted only
    /// by a rule that names listener `admin` — a rule on `any` listener
    /// never reaches the admin plane. The connection stands at `verify_full`
    /// (cert auth implies it), and names no database: the rule's is `any`.
    pub fn authenticate_admin(
        &mut self,
        cert_identity: &str,
        source: &str,
    ) -> Result<AuthDecision, AuthError> {
        if self.cooldown_active(source) {
            return Err(AuthError::CooldownActive);
        }
        let Some(subject) = self.cert_map.get(cert_identity).cloned() else {
            // Oracle resistance: the data plane's one generic answer.
            self.record_failure(source, AuthMethod::ClientCert);
            return Err(AuthError::AuthFailed);
        };
        let rule = self
            .policy
            .rules
            .iter()
            .find(|r| {
                r.listener == ADMIN_LISTENER
                    && r.admits(AuthMethod::ClientCert)
                    && r.covers(
                        ADMIN_LISTENER,
                        "any",
                        &subject,
                        source,
                        TlsState::VerifyFull,
                    )
            })
            .ok_or(AuthError::NoMatchingRule)?;
        let scope_ceiling = rule.scope_bound.clone();
        self.record_success(source, &subject, AuthMethod::ClientCert);
        Ok(AuthDecision {
            subject,
            method: AuthMethod::ClientCert,
            scope_ceiling,
            cooldown: false,
        })
    }

    /// UDS peer auth: (uid, pid) from SCM_CREDENTIALS → subject via map.
    pub fn authenticate_uds(
        &mut self,
        listener: &str,
        database: &str,
        source: &str,
        uid: u32,
        pid: u32,
    ) -> Result<AuthDecision, AuthError> {
        if self.cooldown_active(source) {
            tracing::warn!(
                target: "latticedb::security",
                event = "security.auth_refused_cooldown",
                source
            );
            return Err(AuthError::CooldownActive);
        }
        let peer_key = format!("{uid}:{pid}");
        // (uid,pid) → subject via the UDS map, THEN policy lookup. The exact
        // process (`uid:pid`) wins; an entry by `uid` alone names every
        // process of that user.
        let Some(subject) = self
            .uds_map
            .get(&peer_key)
            .or_else(|| self.uds_map.get(&uid.to_string()))
            .cloned()
        else {
            self.record_failure(source, AuthMethod::UdsPeer);
            return Err(AuthError::AuthFailed);
        };
        let (_rule, scopes) = self.policy.resolve_scopes(
            listener,
            database,
            &subject,
            source,
            TlsState::None,
            &[AuthMethod::UdsPeer],
        )?;
        self.record_success(source, &subject, AuthMethod::UdsPeer);
        Ok(AuthDecision {
            subject,
            method: AuthMethod::UdsPeer,
            scope_ceiling: scopes,
            cooldown: false,
        })
    }
}

/// Default nonce: 24 alphanumerics from a simple LCG (host RNG injection
/// point — tests override with a deterministic fn).
fn default_nonce(_len: usize) -> String {
    // v1 core: constant-ish nonce from the process address entropy is NOT
    // deterministic — use a fixed base + caller-supplied variety. Real RNG
    // lands with the host runtime (T-304); tests inject.
    "serverservenonce".to_string()
}
