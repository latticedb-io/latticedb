//! One client at every reach distance (ARCHITECTURE §3): a connection
//! string, credentials, a budget — and a session.

use crate::connect::{Connection, Host, Tls as TlsState};
use crate::error::ClientError;
use crate::handshake::{self, AuthEnd};
use crate::scram::Scram;
use crate::session::Session;
use crate::transport::{Stream, Tls};
use lattice_wire::handshake::Capabilities;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// What the caller decides; nothing here has a default.
pub struct Options {
    /// The capabilities asked of the host.
    pub capabilities: u64,
    /// The largest frame the client takes.
    pub client_max_frame: u64,
    /// The budget of every blocking call.
    pub budget: Duration,
    /// A token a session of this host issued: the session resumes by it.
    pub resume: Option<Vec<u8>>,
    /// The layout's sockets — the system's and the user's — for a string
    /// that names no host (DEC-49 D8).
    pub layout_sockets: Option<(PathBuf, PathBuf)>,
}

/// How the client proves who it is.
pub enum Credentials<'a> {
    /// A Unix socket: the kernel's credentials of the peer.
    Peer,
    /// SCRAM-SHA-256. `binding`: what the caller requires of channel
    /// binding (DEC-52) — a policy, never a guess; unsaid is the default.
    Password {
        username: &'a str,
        password: &'a str,
        binding: Option<Binding>,
    },
    /// The certificate presented under TLS.
    Certificate,
}

/// Connect and authenticate; the session is established.
/// What the caller requires of channel binding (DEC-52 D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// A host that will not run the bound exchange is not used.
    Require,
    /// The bound exchange is never offered.
    Disable,
}

/// How the session's exchange stands to its TLS channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelBinding {
    /// `SCRAM-SHA-256-PLUS`: the exchange is bound to the channel.
    Bound,
    /// TLS, and an exchange not bound to it.
    NotBound,
    /// No TLS channel, or not a password's exchange.
    NotApplicable,
}

/// What one connection established.
enum Established {
    Session(Session<Stream>),
    /// The host refused the bound exchange by name (DEC-52 D3).
    BindingRefused(ClientError),
}

/// Connect and authenticate; the session is established. Channel binding
/// follows DEC-52: under TLS, unless the caller disabled it, the bound
/// exchange is offered first; a host that refuses it by name gets one plain
/// attempt on a new connection when the caller did not require binding and
/// the TLS peer was verified — otherwise the refusal is the answer.
pub fn open(
    connection: &Connection,
    credentials: &Credentials<'_>,
    options: &Options,
) -> Result<Session<Stream>, ClientError> {
    let binding = match credentials {
        Credentials::Password { binding, .. } => *binding,
        _ => None,
    };
    let verified = matches!(connection.tls, TlsState::VerifyCa | TlsState::VerifyFull);
    let mut offer = tls_on(connection) && binding != Some(Binding::Disable);
    let mut fallbacks = 0;
    loop {
        match establish(connection, credentials, options, offer)? {
            Established::Session(session) => return Ok(session),
            Established::BindingRefused(error) => {
                if !retry_plain(binding, verified) || fallbacks == 1 {
                    return Err(error);
                }
                fallbacks += 1;
                offer = false;
            }
        }
    }
}

/// Whether one plain attempt may follow the host's refusal of the bound
/// exchange: not under `require`, and only when the TLS peer was verified.
/// Under `tls = require` the one who refused could be anyone terminating
/// TLS — the relay that channel binding exists to stop.
pub(crate) fn retry_plain(binding: Option<Binding>, verified: bool) -> bool {
    binding != Some(Binding::Require) && verified
}

fn tls_on(connection: &Connection) -> bool {
    connection.tls != TlsState::Disable && matches!(connection.host, Host::Tcp { .. })
}

/// The host's refusal of the bound exchange, by name (D3).
fn is_binding_refusal(error: &ClientError) -> bool {
    match error {
        ClientError::Refused { code, hint, .. } => {
            *code == lattice_wire::commands::codes::CAPABILITY_MISMATCH
                && hint.contains("SCRAM-SHA-256-PLUS")
        }
        _ => false,
    }
}

fn establish(
    connection: &Connection,
    credentials: &Credentials<'_>,
    options: &Options,
    offer_binding: bool,
) -> Result<Established, ClientError> {
    let database = connection
        .dbname
        .as_deref()
        .ok_or_else(|| ClientError::Config("the string names no database".into()))?;
    let budget = options.budget;
    let (mut stream, host_name) = match &connection.host {
        Host::Layout => {
            // DEC-49 D8: the layout's socket — the system's, else the user's.
            // The places are the layout's to say (`latticedb::layout`), not
            // this crate's to guess.
            let (system, user) = options.layout_sockets.as_ref().ok_or_else(|| {
                ClientError::Config(
                    "the string names no host, and the layout's sockets are not given".into(),
                )
            })?;
            let socket = connection
                .socket(system, user)
                .map_err(|e| ClientError::Config(e.to_string()))?;
            (Stream::connect_unix(&socket)?, String::new())
        }
        Host::Socket(path) => (Stream::connect_unix(path)?, String::new()),
        Host::Tcp {
            host,
            port: Some(port),
        } => (connect_tcp(host, *port, budget)?, host.clone()),
        Host::Tcp { host, port: None } => {
            return Err(ClientError::Config(format!(
                "the TCP host `{host}` names no port, and none is invented"
            )));
        }
    };
    let tls = if host_name.is_empty() || connection.tls == TlsState::Disable {
        None
    } else {
        Some(tls_for(connection, &host_name)?)
    };
    let mut capabilities = options.capabilities;
    if tls.is_some() {
        capabilities |= Capabilities::STARTTLS;
    }
    if options.resume.is_some() {
        capabilities |= Capabilities::RESUME;
    }
    let params = handshake::hello(
        &mut stream,
        database,
        capabilities,
        options.client_max_frame,
        budget,
    )?;
    if let Some(tls) = &tls {
        handshake::start_tls(&mut stream, tls, budget)?;
    }
    if let Some(token) = &options.resume {
        handshake::resume(&mut stream, token, budget)?;
    }
    let max_frame = params.max_frame.min(options.client_max_frame);
    let end = match credentials {
        Credentials::Peer => handshake::auth_peer(&mut stream, max_frame, budget)?,
        Credentials::Certificate => handshake::auth_certificate(&mut stream, max_frame, budget)?,
        Credentials::Password {
            username,
            password,
            binding: _,
        } => {
            let mut scram = Scram::new(username, password, offer_binding)?;
            handshake::auth_scram(
                &mut stream,
                &mut scram,
                if offer_binding {
                    "scram_sha_256_plus"
                } else {
                    "scram_sha_256"
                },
                options.resume.is_some(),
                max_frame,
                budget,
            )?
        }
    };
    match end {
        AuthEnd::Ready(ready) => {
            let mut session = Session::from_ready(stream, &ready, &params, max_frame, budget)?;
            session.set_channel_binding(match credentials {
                Credentials::Password { .. } if offer_binding => ChannelBinding::Bound,
                Credentials::Password { .. } if tls_on(connection) => ChannelBinding::NotBound,
                _ => ChannelBinding::NotApplicable,
            });
            Ok(Established::Session(session))
        }
        AuthEnd::Refused(error) if offer_binding && is_binding_refusal(&error) => {
            Ok(Established::BindingRefused(error))
        }
        AuthEnd::Refused(error) => Err(error),
    }
}

/// The first address of `host` that takes the connection — a name may
/// resolve to several (IPv6 and IPv4), and a listener may sit on one.
fn connect_tcp(host: &str, port: u16, budget: Duration) -> Result<Stream, ClientError> {
    use std::net::ToSocketAddrs;
    let addresses: Vec<std::net::SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| ClientError::Io(std::io::Error::other(format!("`{host}`: {e}"))))?
        .collect();
    let Some(first) = addresses.first() else {
        return Err(ClientError::Config(format!("`{host}` names no address")));
    };
    let mut last = None;
    for addr in &addresses {
        match Stream::connect_tcp(*addr, budget) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = Some((addr, e)),
        }
    }
    Err(match last {
        Some((addr, ClientError::Io(e))) => ClientError::Io(std::io::Error::other(format!(
            "none of {} addresses takes the connection, {addr} last: {e}",
            addresses.len()
        ))),
        Some((_, e)) => e,
        None => ClientError::Config(format!("`{host}` names no address: {first}")),
    })
}

mod verify {
    //! The two TLS states that verify less than the name and the chain
    //! (SPEC-02 §12.43, DEC-43): the chain alone (`verify_ca`), nothing
    //! (`require`). The handshake's signatures are checked in both.
    use rustls::client::WebPkiServerVerifier;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
    use std::sync::Arc;

    type Algorithms = &'static [&'static dyn rustls::pki_types::SignatureVerificationAlgorithm];

    /// The chain is checked against the roots; the name is not.
    #[derive(Debug)]
    pub struct ChainOnly {
        pub signatures: Arc<WebPkiServerVerifier>,
        pub roots: Arc<RootCertStore>,
        pub supported: Algorithms,
    }

    /// `require`: the certificate is not verified. The signatures of the
    /// handshake still are, with whatever key the certificate carries.
    #[derive(Debug)]
    pub struct Unverified {
        pub provider: Arc<rustls::crypto::CryptoProvider>,
    }

    impl ServerCertVerifier for ChainOnly {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            // The parsed certificate's type is not exported by name; the
            // call below fixes it.
            let parsed = <_ as TryFrom<&CertificateDer<'_>>>::try_from(end_entity)?;
            rustls::client::verify_server_cert_signed_by_trust_anchor(
                &parsed,
                &self.roots,
                intermediates,
                now,
                self.supported,
            )?;
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            self.signatures.verify_tls12_signature(message, cert, dss)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            self.signatures.verify_tls13_signature(message, cert, dss)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.signatures.supported_verify_schemes()
        }
    }

    impl ServerCertVerifier for Unverified {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        }
    }
}

fn tls_for(connection: &Connection, server_name: &str) -> Result<Tls, ClientError> {
    use lattice_wire::tls::ClientMaterial;
    // `require` verifies nothing, so it needs no CA (DEC-43 refuses one with it).
    let roots = if connection.tls == TlsState::Require {
        Vec::new()
    } else {
        let ca = connection.tls_ca.as_deref().ok_or_else(|| {
            ClientError::Config("tls_ca names the CA a server is verified against".into())
        })?;
        certificates(ca)?
    };
    let (chain, key) = match (&connection.tls_cert, &connection.tls_key) {
        (Some(cert), Some(key)) => (certificates(cert)?, Some(private_key(key)?)),
        _ => (Vec::new(), None),
    };
    let material = ClientMaterial { roots, chain, key };
    let config = match connection.tls {
        TlsState::VerifyFull => material.client_config()?,
        TlsState::VerifyCa | TlsState::Require => {
            let provider = lattice_wire::tls::provider();
            // The chain alone: the roots, and a verifier that stops there.
            // Nothing: no roots at all, and the handshake's signatures.
            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if connection.tls == TlsState::VerifyCa {
                    let mut store = rustls::RootCertStore::empty();
                    for cert in &material.roots {
                        store
                            .add(cert.clone())
                            .map_err(|e| ClientError::Tls(format!("the CA does not load: {e}")))?;
                    }
                    let store = Arc::new(store);
                    let signatures = rustls::client::WebPkiServerVerifier::builder_with_provider(
                        Arc::clone(&store),
                        Arc::clone(&provider),
                    )
                    .allow_unknown_revocation_status()
                    .build()
                    .map_err(|e| ClientError::Tls(e.to_string()))?;
                    Arc::new(verify::ChainOnly {
                        signatures,
                        roots: store,
                        supported: provider.signature_verification_algorithms.all,
                    })
                } else {
                    Arc::new(verify::Unverified {
                        provider: Arc::clone(&provider),
                    })
                };
            let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .map_err(|e| ClientError::Tls(e.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(verifier);
            let config = match (&material.chain, &material.key) {
                (chain, Some(key)) if !chain.is_empty() => builder
                    .with_client_auth_cert(chain.clone(), key.clone_key())
                    .map_err(|e| ClientError::Tls(format!("the client's certificate: {e}")))?,
                _ => builder.with_no_client_auth(),
            };
            Arc::new(config)
        }
        TlsState::Disable => {
            return Err(ClientError::Config("tls = disable asks for no TLS".into()));
        }
    };
    Ok(Tls {
        config,
        server_name: server_name.to_string(),
    })
}

fn certificates(
    path: &std::path::Path,
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, ClientError> {
    let file = std::fs::File::open(path)
        .map_err(|e| ClientError::Config(format!("{}: {e}", path.display())))?;
    let mut reader = std::io::BufReader::new(file);
    rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ClientError::Config(format!("{}: {e}", path.display())))
}

fn private_key(
    path: &std::path::Path,
) -> Result<rustls::pki_types::PrivateKeyDer<'static>, ClientError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ClientError::Config(format!("{}: {e}", path.display())))?;
    rustls_pemfile::private_key(&mut text.as_bytes())
        .map_err(|e| ClientError::Config(format!("{}: {e}", path.display())))?
        .ok_or_else(|| ClientError::Config(format!("{}: no private key", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plain attempt after a refused bound exchange (DEC-52 D4): never
    /// under `require`, never when the TLS peer was not verified.
    #[test]
    fn the_plain_attempt_follows_the_policy_and_the_verification() {
        assert!(
            retry_plain(None, true),
            "unsaid, verified: one plain attempt"
        );
        assert!(!retry_plain(None, false), "unsaid, tls = require: abort");
        assert!(!retry_plain(Some(Binding::Require), true));
        assert!(!retry_plain(Some(Binding::Require), false));
        assert!(
            retry_plain(Some(Binding::Disable), true),
            "said plainly: the bound exchange was never offered"
        );
    }

    /// Only the named refusal of the bound exchange is one.
    #[test]
    fn the_refusal_is_known_by_its_code_and_its_name() {
        let named = ClientError::Refused {
            code: lattice_wire::commands::codes::CAPABILITY_MISMATCH,
            hint: "SCRAM-SHA-256-PLUS".into(),
            detail: String::new(),
        };
        assert!(is_binding_refusal(&named));
        let starttls = ClientError::Refused {
            code: lattice_wire::commands::codes::CAPABILITY_MISMATCH,
            hint: "STARTTLS".into(),
            detail: String::new(),
        };
        assert!(!is_binding_refusal(&starttls));
        let password = ClientError::Refused {
            code: lattice_wire::commands::codes::AUTH_FAILED,
            hint: "SCRAM-SHA-256-PLUS".into(),
            detail: String::new(),
        };
        assert!(
            !is_binding_refusal(&password),
            "a failed password is never a refused binding"
        );
    }
}
