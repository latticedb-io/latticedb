//! TLS at origin (SPEC-02 §3, §12.25 — DEC-25; T-402): the listener's TLS
//! material from the host's files, the server configuration built from it,
//! and the identity a client certificate offers the policy table. And the
//! stream itself, both ways (T-405): [`TlsStream::accept`] is the listener's
//! side, [`TlsStream::connect`] the pooler's towards its upstream, where it
//! is the TLS client.
//!
//! The library is **rustls** — no system OpenSSL — over the `ring` crypto
//! provider, named here rather than installed as a process default: two
//! listeners in one process share nothing global. TLS 1.2 is the floor and
//! 1.3 is preferred, as §3 says.
//!
//! The client certificate is optional at the TLS layer (`client_cert` is a
//! policy method, §4, and a connection may carry SCRAM over the same
//! listener): a certificate the client presents is verified against the
//! host CA, and a chain that does not verify fails the handshake.

use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::auth::{PolicyTable, TlsState};
use rustls::SupportedProtocolVersion;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{RootCertStore, ServerConfig};

/// The crypto provider behind the listener's TLS.
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The protocol versions the listener speaks: TLS 1.2 minimum, 1.3
/// preferred (§3) — the provider's safe defaults, in its order.
pub fn protocol_versions() -> [&'static SupportedProtocolVersion; 2] {
    [&rustls::version::TLS13, &rustls::version::TLS12]
}

#[derive(Debug)]
pub enum TlsError {
    /// A file named by a configuration key could not be read or parsed.
    File {
        key: &'static str,
        path: String,
        reason: String,
    },
    /// The keys do not make a configuration: the first key named is the
    /// one to fix — never a fall-back to a weaker state.
    Config { key: &'static str, reason: String },
    /// The TLS library refused the material or the configuration.
    Tls(String),
    /// A handshake did not complete: it stalled past its budget, the
    /// connection ended, or the library refused it.
    Handshake(String),
    /// The socket under the TLS connection failed.
    Io(String),
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { key, path, reason } => write!(f, "{key}: `{path}`: {reason}"),
            Self::Config { key, reason } => write!(f, "{key}: {reason}"),
            Self::Tls(reason) => write!(f, "tls: {reason}"),
            Self::Handshake(reason) => write!(f, "the TLS handshake: {reason}"),
            Self::Io(reason) => write!(f, "the connection under TLS: {reason}"),
        }
    }
}

impl std::error::Error for TlsError {}

/// What a server asks of its clients' certificates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientAuth {
    /// A client may present nothing; what it presents is verified.
    Optional,
    /// No certificate, no connection.
    Mandatory,
}

/// A server's TLS material: its certificate chain and key, and the CAs
/// whose client certificates are verified when a client presents one.
#[derive(Debug)]
pub struct TlsMaterial {
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
    /// Empty: client certificates are not verified, so no connection can
    /// stand above `TlsState::Require`.
    pub client_roots: Vec<CertificateDer<'static>>,
}

impl Clone for TlsMaterial {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            client_roots: self.client_roots.clone(),
        }
    }
}

impl TlsMaterial {
    /// No TLS: the listener carries no certificate and grants no STARTTLS.
    pub fn none() -> Self {
        Self {
            chain: Vec::new(),
            key: PrivateKeyDer::Pkcs8(Vec::new().into()),
            client_roots: Vec::new(),
        }
    }

    /// Whether a certificate is configured at all.
    pub fn present(&self) -> bool {
        !self.chain.is_empty()
    }

    /// Whether any client CA is loaded.
    pub fn verifies_clients(&self) -> bool {
        !self.client_roots.is_empty()
    }

    /// The configuration of a server that terminates TLS on the data
    /// plane. `alpn` is what the listener answers — nothing on the data
    /// plane (§12.25).
    pub fn server_config(&self, alpn: &[&str]) -> Result<Arc<ServerConfig>, TlsError> {
        self.server_config_with(alpn, ClientAuth::Optional)
    }

    /// The configuration of the admin listener (SPEC-02 §11, §12.41): TLS
    /// at origin, `h2` negotiated, and a client certificate mandatory — no
    /// connection stands without one. A missing client CA file is an error
    /// naming the key, never a fall-back to a weaker state.
    pub fn admin_server_config(&self) -> Result<Arc<ServerConfig>, TlsError> {
        if !self.present() {
            return Err(TlsError::Config {
                key: "auth.tls_cert_file",
                reason: "the admin listener is TLS at origin: a certificate is required".into(),
            });
        }
        if self.client_roots.is_empty() {
            return Err(TlsError::Config {
                key: "auth.tls_ca_file",
                reason: "the admin listener verifies client certificates: the client CA file is required"
                    .into(),
            });
        }
        self.server_config_with(&["h2"], ClientAuth::Mandatory)
    }

    fn server_config_with(
        &self,
        alpn: &[&str],
        client_auth: ClientAuth,
    ) -> Result<Arc<ServerConfig>, TlsError> {
        if !self.present() {
            return Err(TlsError::Config {
                key: "auth.tls_cert_file",
                reason: "no certificate is configured".into(),
            });
        }
        let builder = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&protocol_versions())
            .map_err(|e| TlsError::Tls(e.to_string()))?;
        let builder = if self.client_roots.is_empty() {
            builder.with_no_client_auth()
        } else {
            let mut roots = RootCertStore::empty();
            for cert in &self.client_roots {
                roots.add(cert.clone()).map_err(|e| TlsError::Config {
                    key: "auth.tls_ca_file",
                    reason: format!("not a usable CA certificate: {e}"),
                })?;
            }
            // A client may present nothing (`client_cert` is a policy
            // method); what it presents is verified. Only the admin
            // listener asks for a certificate outright.
            let mut verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider(),
            );
            if client_auth == ClientAuth::Optional {
                verifier = verifier.allow_unauthenticated();
            }
            let verifier = verifier.build().map_err(|e| TlsError::Config {
                key: "auth.tls_ca_file",
                reason: format!("the client CA file does not make a verifier: {e}"),
            })?;
            builder.with_client_cert_verifier(verifier)
        };
        let mut config = builder
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            .map_err(|e| TlsError::Tls(e.to_string()))?;
        config.alpn_protocols = alpn.iter().map(|p| p.as_bytes().to_vec()).collect();
        Ok(Arc::new(config))
    }

    /// §12.25: a policy table with a rule under `verify_ca` or `verify_full`
    /// takes client CAs — a missing `auth.tls_ca_file` is a startup error
    /// naming the key, never a fall-back to a weaker state.
    pub fn check_policy(&self, policy: &PolicyTable) -> Result<(), TlsError> {
        if self.verifies_clients() {
            return Ok(());
        }
        policy
            .rules
            .iter()
            .find(|rule| matches!(rule.tls_state, TlsState::VerifyCa | TlsState::VerifyFull))
            .map_or(Ok(()), |rule| {
                Err(TlsError::Config {
                    key: "auth.tls_ca_file",
                    reason: format!(
                        "the policy rule for listener `{}`, subject `{}`, method `{}` is under \
                         {}, which needs a client CA file",
                        rule.listener,
                        rule.subject_pattern,
                        rule.method_names(),
                        rule.tls_state.name(),
                    ),
                })
            })
    }

    /// Read the three files §10 names — `auth.tls_cert_file`,
    /// `auth.tls_key_file` and `auth.tls_ca_file`; an empty path is "none".
    pub fn load(cert_file: &Path, key_file: &Path, ca_file: &Path) -> Result<Self, TlsError> {
        let cert_set = !cert_file.as_os_str().is_empty();
        let key_set = !key_file.as_os_str().is_empty();
        let ca_set = !ca_file.as_os_str().is_empty();
        let (true, true) = (cert_set, key_set) else {
            if !cert_set && !key_set {
                if ca_set {
                    return Err(TlsError::Config {
                        key: "auth.tls_ca_file",
                        reason: "client CAs are named but no certificate is configured — \
                                 auth.tls_cert_file and auth.tls_key_file"
                            .into(),
                    });
                }
                return Ok(Self::none());
            }
            return Err(TlsError::Config {
                key: if cert_set {
                    "auth.tls_key_file"
                } else {
                    "auth.tls_cert_file"
                },
                reason: "a certificate and its key are named together".into(),
            });
        };
        let chain = read_certs("auth.tls_cert_file", cert_file)?;
        if chain.is_empty() {
            return Err(TlsError::File {
                key: "auth.tls_cert_file",
                path: cert_file.display().to_string(),
                reason: "no certificate in the file".into(),
            });
        }
        let key = read_key("auth.tls_key_file", key_file)?;
        let client_roots = if ca_set {
            let roots = read_certs("auth.tls_ca_file", ca_file)?;
            if roots.is_empty() {
                return Err(TlsError::File {
                    key: "auth.tls_ca_file",
                    path: ca_file.display().to_string(),
                    reason: "no certificate in the file".into(),
                });
            }
            roots
        } else {
            Vec::new()
        };
        Ok(Self {
            chain,
            key,
            client_roots,
        })
    }
}

fn file_error(key: &'static str, path: &Path, reason: &str) -> TlsError {
    TlsError::File {
        key,
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

/// The PEM certificates of a file, leaf first as the file lists them.
fn read_certs(key: &'static str, path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let text = std::fs::read_to_string(path).map_err(|e| file_error(key, path, &e.to_string()))?;
    let mut reader = BufReader::new(text.as_bytes());
    rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| file_error(key, path, &e.to_string()))
}

/// The one private key of a PEM file.
fn read_key(key: &'static str, path: &Path) -> Result<PrivateKeyDer<'static>, TlsError> {
    let text = std::fs::read_to_string(path).map_err(|e| file_error(key, path, &e.to_string()))?;
    let mut reader = BufReader::new(text.as_bytes());
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| file_error(key, path, &e.to_string()))?
        .ok_or_else(|| file_error(key, path, "no private key in the file"))
}

/// The identity reader's refusal: the bytes are not a certificate it can
/// walk — `part` is where it stopped, `what` is what it found instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertNameError {
    part: &'static str,
    what: &'static str,
}

impl fmt::Display for CertNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not a readable certificate: {}: {}",
            self.part, self.what
        )
    }
}

impl std::error::Error for CertNameError {}

fn bad(part: &'static str, what: &'static str) -> CertNameError {
    CertNameError { part, what }
}

fn is(ok: bool, part: &'static str, what: &'static str) -> Result<(), CertNameError> {
    if ok { Ok(()) } else { Err(bad(part, what)) }
}

const TBS: &str = "tbsCertificate";
const NAME: &str = "the subject name";
const EXT: &str = "an extension";
const SAN: &str = "subjectAltName";

/// The identities a certificate offers the policy table — §4's "CN or SAN
/// URI": the subject's common names, then the SAN extension's URIs, each
/// in certificate order. The identity map decides which names a subject
/// (the first it knows, in this order).
pub fn identities(cert: &CertificateDer<'_>) -> Result<Vec<String>, CertNameError> {
    let mut top = Der::new(cert.as_ref());
    let (tag, mut certificate) = top
        .tlv()
        .ok_or(bad("the certificate", "not a tag-length-value"))?;
    is(tag == 0x30, "the certificate", "not a SEQUENCE")?;
    is(top.done(), "the certificate", "bytes after it")?;
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm,
    // signatureValue } — only the first is read.
    let (tag, mut body) = certificate
        .tlv()
        .ok_or(bad("the certificate", "no tbsCertificate"))?;
    is(
        tag == 0x30,
        "the certificate",
        "the tbsCertificate is not a SEQUENCE",
    )?;
    // TBSCertificate ::= SEQUENCE {
    //   [0] EXPLICIT version OPTIONAL, serialNumber, signature, issuer,
    //   validity, subject, subjectPublicKeyInfo, [1]?, [2]?, [3] extensions }
    let (tag, _) = body
        .tlv()
        .ok_or(bad(TBS, "the version or the serial number"))?;
    let start = if tag == 0xA0 {
        body.tlv().ok_or(bad(TBS, "the serial number"))?.0
    } else {
        tag
    };
    is(start == 0x02, TBS, "the serial number is not an INTEGER")?;
    for what in ["the signature algorithm", "the issuer", "the validity"] {
        let (tag, _) = body.tlv().ok_or(bad(TBS, what))?;
        is(tag == 0x30, TBS, what)?;
    }
    let (tag, subject) = body.tlv().ok_or(bad(TBS, "the subject"))?;
    is(tag == 0x30, TBS, "the subject is not a SEQUENCE")?;
    let (tag, _) = body.tlv().ok_or(bad(TBS, "the subject public key info"))?;
    is(
        tag == 0x30,
        TBS,
        "the subject public key info is not a SEQUENCE",
    )?;
    let mut out = Vec::new();
    common_names(subject, &mut out)?;
    while !body.done() {
        let (tag, field) = body.tlv().ok_or(bad(TBS, "a trailing field"))?;
        match tag {
            0xA1 | 0xA2 => {}
            0xA3 => {
                extension_uris(field, &mut out)?;
                is(body.done(), TBS, "bytes after the extensions")?;
                break;
            }
            _ => return Err(bad(TBS, "an unknown trailing field")),
        }
    }
    Ok(out)
}

/// The URIs of every `subjectAltName` extension in an `[3]` extensions
/// field: `Extensions ::= SEQUENCE OF Extension`, and
/// `Extension ::= SEQUENCE { extnID OID, critical BOOLEAN DEFAULT FALSE,
/// extnValue OCTET STRING }`.
fn extension_uris(mut field: Der<'_>, out: &mut Vec<String>) -> Result<(), CertNameError> {
    let (tag, mut list) = field.tlv().ok_or(bad(TBS, "the extensions"))?;
    is(tag == 0x30, TBS, "the extensions are not a SEQUENCE")?;
    is(field.done(), TBS, "bytes after the extensions")?;
    while !list.done() {
        let (tag, mut extension) = list.tlv().ok_or(bad(EXT, "not a tag-length-value"))?;
        is(tag == 0x30, EXT, "not a SEQUENCE")?;
        let (tag, oid) = extension.tlv().ok_or(bad(EXT, "the extnID"))?;
        is(tag == 0x06, EXT, "the extnID is not an OID")?;
        let (tag, body) = extension.tlv().ok_or(bad(EXT, "the extnValue"))?;
        let value = if tag == 0x01 {
            // `critical`, DEFAULT FALSE: absent when false.
            extension.tlv().ok_or(bad(EXT, "the extnValue"))?
        } else {
            (tag, body)
        };
        is(value.0 == 0x04, EXT, "the extnValue is not an OCTET STRING")?;
        is(extension.done(), EXT, "bytes after the extnValue")?;
        // id-ce-subjectAltName (2.5.29.17).
        if oid.bytes == [0x55, 0x1D, 0x11] {
            let mut names = value.1;
            let (tag, mut general_names) = names.tlv().ok_or(bad(SAN, "not a tag-length-value"))?;
            is(tag == 0x30, SAN, "GeneralNames is not a SEQUENCE")?;
            is(names.done(), SAN, "bytes after GeneralNames")?;
            while !general_names.done() {
                // uniformResourceIdentifier [6] IMPLICIT IA5String.
                let (tag, uri) = general_names.tlv().ok_or(bad(SAN, "a GeneralName"))?;
                if tag == 0x86 {
                    out.push(directory_string(0x16, uri.bytes)?);
                }
            }
        }
    }
    Ok(())
}

/// The subject's common names (2.5.4.3), in order: `Name ::= SEQUENCE OF
/// SET OF SEQUENCE { type OID, value ANY }`.
fn common_names(name: Der<'_>, out: &mut Vec<String>) -> Result<(), CertNameError> {
    let mut rdns = name;
    while !rdns.done() {
        let (tag, mut rdn) = rdns.tlv().ok_or(bad(NAME, "a RelativeDistinguishedName"))?;
        is(
            tag == 0x31,
            NAME,
            "a RelativeDistinguishedName is not a SET",
        )?;
        while !rdn.done() {
            let (tag, mut atv) = rdn.tlv().ok_or(bad(NAME, "an AttributeTypeAndValue"))?;
            is(
                tag == 0x30,
                NAME,
                "an AttributeTypeAndValue is not a SEQUENCE",
            )?;
            let (tag, oid) = atv.tlv().ok_or(bad(NAME, "an attribute type"))?;
            is(tag == 0x06, NAME, "an attribute type is not an OID")?;
            let (tag, value) = atv.tlv().ok_or(bad(NAME, "an attribute value"))?;
            is(atv.done(), NAME, "bytes after an attribute value")?;
            if oid.bytes == [0x55, 0x04, 0x03] {
                out.push(directory_string(tag, value.bytes)?);
            }
        }
    }
    Ok(())
}

/// The value of a string type the reader carries: UTF8String (0x0C),
/// PrintableString (0x13), IA5String (0x16) or BMPString (0x1E, UTF-16-BE).
fn directory_string(tag: u8, bytes: &[u8]) -> Result<String, CertNameError> {
    let not_utf8 = || bad(NAME, "a name is not valid UTF-8");
    match tag {
        0x0C | 0x13 | 0x16 => String::from_utf8(bytes.to_vec()).map_err(|_| not_utf8()),
        0x1E => {
            if !bytes.len().is_multiple_of(2) {
                return Err(bad(NAME, "a BMPString has an odd length"));
            }
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect::<Vec<_>>();
            String::from_utf16(&units).map_err(|_| bad(NAME, "a BMPString is not valid UTF-16"))
        }
        _ => Err(bad(
            NAME,
            "a name is of a string type the reader does not carry",
        )),
    }
}

/// A DER tag-length-value reader over one object's contents: every read is
/// bounds-checked, and the caller decides when the object is consumed.
#[derive(Clone, Copy)]
struct Der<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Der<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn done(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let out = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(out)
    }

    /// The next tag and its contents: a single-byte tag, a definite length
    /// of at most four bytes.
    fn tlv(&mut self) -> Option<(u8, Der<'a>)> {
        let tag = self.take(1)?[0];
        if tag & 0x1F == 0x1F {
            return None;
        }
        let first = self.take(1)?[0];
        let len = if first & 0x80 == 0 {
            usize::from(first)
        } else {
            let n = usize::from(first & 0x7F);
            if n == 0 || n > 4 {
                return None;
            }
            self.take(n)?
                .iter()
                .try_fold(0usize, |len, b| (len << 8).checked_add(usize::from(*b)))?
        };
        Some((tag, Der::new(self.take(len)?)))
    }
}

/// One socket read under TLS: a TLS record carries at most 16 KiB of
/// plaintext, so one read takes a record whole where the kernel has it.
const TLS_CHUNK: usize = 17 * 1024;

/// A client's TLS material (the pooler's towards its upstream, §12.28): the
/// CAs whose server certificates it verifies, and — for mutual TLS — the
/// certificate and key it presents.
#[derive(Debug)]
pub struct ClientMaterial {
    /// The CA certificates a server's chain is verified against. Required:
    /// a connection is never made without saying to whom it is made.
    pub roots: Vec<CertificateDer<'static>>,
    /// What the client presents; empty: it presents nothing.
    pub chain: Vec<CertificateDer<'static>>,
    /// The key of the first certificate of `chain`.
    pub key: Option<PrivateKeyDer<'static>>,
}

impl Clone for ClientMaterial {
    fn clone(&self) -> Self {
        Self {
            roots: self.roots.clone(),
            chain: self.chain.clone(),
            key: self.key.as_ref().map(|key| key.clone_key()),
        }
    }
}

impl ClientMaterial {
    /// The configuration of a TLS client. Who the server's certificate must
    /// name is said at the connection ([`TlsStream::connect`]).
    pub fn client_config(&self) -> Result<Arc<rustls::ClientConfig>, TlsError> {
        if self.roots.is_empty() {
            return Err(TlsError::Config {
                key: "tls.ca_file",
                reason: "a TLS client verifies its server against a CA: the file is required"
                    .into(),
            });
        }
        let mut roots = RootCertStore::empty();
        for cert in &self.roots {
            roots.add(cert.clone()).map_err(|e| TlsError::Config {
                key: "tls.ca_file",
                reason: format!("a CA certificate does not load: {e}"),
            })?;
        }
        let builder = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| TlsError::Tls(e.to_string()))?
            .with_root_certificates(roots);
        let config = match (&self.chain.is_empty(), &self.key) {
            (false, Some(key)) => builder
                .with_client_auth_cert(self.chain.clone(), key.clone_key())
                .map_err(|e| TlsError::Config {
                    key: "tls.cert_file",
                    reason: format!("the client's certificate and key do not load: {e}"),
                })?,
            (true, None) => builder.with_no_client_auth(),
            _ => {
                return Err(TlsError::Config {
                    key: "tls.key_file",
                    reason: "a client certificate and its key come together".into(),
                });
            }
        };
        Ok(Arc::new(config))
    }
}

/// A TCP stream under TLS (§12.25): the connection rustls keeps and the
/// socket under it — the listener's side ([`TlsStream::accept`]) or a
/// client's ([`TlsStream::connect`]). Each `read` takes at most one socket
/// read, so the caller's poll gates every one of them as it does a
/// plaintext frame's; a record that holds no plaintext for us (the
/// handshake's end, a key update, an alert) reads as "nothing yet".
pub struct TlsStream {
    conn: rustls::Connection,
    sock: TcpStream,
    /// Plaintext the connection holds for us, and whether the peer has
    /// sent its close_notify — what the last `process_new_packets` said.
    plaintext: usize,
    closed: bool,
}

impl TlsStream {
    /// The server side of the handshake on `sock`, inside `budget`.
    pub fn accept(
        sock: TcpStream,
        config: Arc<rustls::ServerConfig>,
        budget: Duration,
    ) -> Result<Self, TlsError> {
        let conn =
            rustls::ServerConnection::new(config).map_err(|e| TlsError::Tls(e.to_string()))?;
        let mut stream = Self {
            conn: rustls::Connection::Server(conn),
            sock,
            plaintext: 0,
            closed: false,
        };
        stream.handshake(budget)?;
        Ok(stream)
    }

    /// The client side: the handshake on `sock` with `server_name`, inside
    /// `budget`.
    pub fn connect(
        sock: TcpStream,
        config: Arc<rustls::ClientConfig>,
        server_name: &str,
        budget: Duration,
    ) -> Result<Self, TlsError> {
        let name = rustls::pki_types::ServerName::try_from(server_name.to_string())
            .map_err(|e| TlsError::Config {
                key: "tls.server_name",
                reason: format!("{server_name:?} is not a server name: {e}"),
            })?
            .to_owned();
        let conn = rustls::ClientConnection::new(config, name)
            .map_err(|e| TlsError::Tls(e.to_string()))?;
        let mut stream = Self {
            conn: rustls::Connection::Client(conn),
            sock,
            plaintext: 0,
            closed: false,
        };
        stream.handshake(budget)?;
        Ok(stream)
    }

    /// The socket under the connection: its descriptor, its options.
    pub fn socket(&self) -> &TcpStream {
        &self.sock
    }

    /// The socket's descriptor — what a caller polls (Unix).
    #[cfg(unix)]
    pub fn fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        self.sock.as_raw_fd()
    }

    /// Whether the connection already holds plaintext for us, or has
    /// ended: `poll(2)` on the socket cannot say so, so a caller waits on
    /// the socket only when this is `false`.
    pub fn buffered(&self) -> bool {
        self.plaintext > 0 || self.closed
    }

    /// The handshake, to completion, inside `budget`. What the connection
    /// wants to send goes out first (a client's hello, a server's reply);
    /// then a read feeds it until it is done. The socket is blocking
    /// afterwards: whoever reads polls first, as the session loop does.
    fn handshake(&mut self, budget: Duration) -> Result<(), TlsError> {
        let deadline = Instant::now() + budget;
        let mut chunk = [0u8; TLS_CHUNK];
        self.pump().map_err(|e| TlsError::Io(e.to_string()))?;
        while self.conn.is_handshaking() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(TlsError::Handshake(
                    "it did not complete in the keepalive budget".into(),
                ));
            }
            self.sock
                .set_read_timeout(Some(remaining))
                .map_err(|e| TlsError::Io(e.to_string()))?;
            let n = match self.sock.read(&mut chunk) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(TlsError::Handshake(
                        "it did not complete in the keepalive budget".into(),
                    ));
                }
                Err(e) => return Err(TlsError::Io(e.to_string())),
            };
            if n == 0 {
                return Err(TlsError::Handshake("the connection ended".into()));
            }
            self.feed(&chunk[..n])?;
        }
        self.sock
            .set_read_timeout(None)
            .map_err(|e| TlsError::Io(e.to_string()))?;
        self.pump().map_err(|e| TlsError::Io(e.to_string()))
    }

    /// One socket read's worth of ciphertext through the connection. The
    /// connection takes what its buffer holds at a time (reading advances
    /// `rest` itself); what is left is fed after it, and what the
    /// connection then wants to send goes out at once: its flights, its
    /// alerts.
    fn feed(&mut self, ciphertext: &[u8]) -> Result<(), TlsError> {
        let mut rest = ciphertext;
        while !rest.is_empty() {
            let taken = self
                .conn
                .read_tls(&mut rest)
                .map_err(|e| TlsError::Tls(e.to_string()))?;
            let state = match self.conn.process_new_packets() {
                Ok(state) => state,
                Err(e) => {
                    // A fatal fault: the alert the connection queued goes
                    // out, then the connection ends.
                    let _ = self.pump();
                    self.plaintext = 0;
                    self.closed = true;
                    return Err(TlsError::Tls(e.to_string()));
                }
            };
            self.plaintext = state.plaintext_bytes_to_read();
            self.closed = state.peer_has_closed();
            self.pump().map_err(|e| TlsError::Io(e.to_string()))?;
            if taken == 0 {
                return Err(TlsError::Tls(
                    "the connection stopped taking ciphertext".into(),
                ));
            }
        }
        Ok(())
    }

    /// Write out everything the connection has queued.
    fn pump(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.sock)?;
        }
        Ok(())
    }

    /// Say the end of the TLS stream and stop writing (RFC 8446 §6.1,
    /// `close_notify`, then the socket's writing side closed): the first
    /// half of a fault close (SPEC-02 §4, DEC-51) — the peer reads what it
    /// was sent last, then the end of the stream. The reading side stays
    /// open until the owner of the stream is done with it.
    pub fn close_write(&mut self) -> io::Result<()> {
        if !self.closed && !self.conn.is_handshaking() {
            self.conn.send_close_notify();
            self.pump()?;
        }
        self.sock.shutdown(std::net::Shutdown::Write)
    }

    /// The peer's certificate, when it presented one — on the listener's
    /// side, a client certificate the host CA verified.
    pub fn peer_certificate(&self) -> Option<CertificateDer<'static>> {
        self.conn.peer_certificates()?.first().cloned()
    }
}

impl Drop for TlsStream {
    fn drop(&mut self) {
        // The peer is told the connection ends (RFC 8446 §6.1): the
        // close_notify goes out before the socket closes, best effort — a
        // connection that ended otherwise (a fault, a handshake that never
        // completed) has nothing to say.
        if !self.closed && !self.conn.is_handshaking() {
            self.conn.send_close_notify();
            let _ = self.pump();
        }
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.plaintext == 0 {
            if self.closed {
                // The peer's close_notify: the TLS connection's end.
                return Ok(0);
            }
            let mut chunk = [0u8; TLS_CHUNK];
            let n = self.sock.read(&mut chunk)?;
            if n == 0 {
                return Ok(0);
            }
            self.feed(&chunk[..n]).map_err(io::Error::other)?;
            if self.plaintext == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "no plaintext in this record",
                ));
            }
        }
        let n = self.conn.reader().read(buf)?;
        self.plaintext = self.plaintext.saturating_sub(n);
        Ok(n)
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.conn.writer().write(buf)?;
        // What the connection encrypted leaves at once: `write_all` does
        // not flush, and a frame must not wait in the connection.
        self.pump().map_err(io::Error::other)?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pump().map_err(io::Error::other)?;
        self.sock.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthMethod, PolicyRule};
    use rcgen::{
        BasicConstraints, Certificate, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa,
        KeyPair, SanType,
    };
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Authority {
        cert: Certificate,
        key: KeyPair,
    }

    fn authority() -> Authority {
        let key = KeyPair::generate().expect("a CA key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "test-ca");
        let cert = params.self_signed(&key).expect("a CA certificate");
        Authority { cert, key }
    }

    /// A leaf `ca` signed, with the common names and SAN URIs named.
    fn leaf(
        ca: &Authority,
        common_name: Option<&str>,
        uris: &[&str],
        client_auth: bool,
    ) -> Certificate {
        let key = KeyPair::generate().expect("a leaf key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("leaf params");
        // rcgen's default subject carries a common name: the test names its own.
        params.distinguished_name = rcgen::DistinguishedName::new();
        if let Some(cn) = common_name {
            params.distinguished_name.push(DnType::CommonName, cn);
        } else {
            params
                .distinguished_name
                .push(DnType::OrganizationName, "latticedb");
        }
        params.subject_alt_names = uris
            .iter()
            .map(|u| SanType::URI((*u).try_into().expect("a URI")))
            .collect();
        if client_auth {
            params
                .extended_key_usages
                .push(ExtendedKeyUsagePurpose::ClientAuth);
        }
        params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("a leaf certificate")
    }

    fn material(ca: &Authority) -> (TlsMaterial, rcgen::KeyPair) {
        let key = KeyPair::generate().expect("a server key");
        let mut params = CertificateParams::new(vec!["localhost".to_string()]).expect("params");
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ServerAuth);
        let server = params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("a server certificate");
        (
            TlsMaterial {
                chain: vec![server.der().clone()],
                key: PrivateKeyDer::Pkcs8(key.serialize_der().into()),
                client_roots: vec![ca.cert.der().clone()],
            },
            key,
        )
    }

    /// §3: TLS 1.2 is the floor and 1.3 comes first.
    #[test]
    fn the_floor_is_tls_1_2_and_1_3_is_preferred() {
        let versions = protocol_versions();
        let names = versions.iter().map(|v| v.version).collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                rustls::ProtocolVersion::TLSv1_3,
                rustls::ProtocolVersion::TLSv1_2
            ]
        );
    }

    /// §12.25: a rule under `verify_ca` or `verify_full` takes a client CA
    /// file at start — the error names the key and the rule.
    #[test]
    fn a_verifying_policy_rule_requires_the_ca_file() {
        let rule = |tls_state: TlsState| PolicyRule {
            listener: "tcp".into(),
            database: "any".into(),
            subject_pattern: "svc_*".into(),
            source: "any".into(),
            tls_state,
            methods: vec![AuthMethod::ClientCert],
            scope_bound: vec![],
        };
        let table = |rules: Vec<PolicyRule>| PolicyTable { rules };
        let (without_ca, _) = material(&authority());
        let without_ca = TlsMaterial {
            client_roots: Vec::new(),
            ..without_ca
        };
        for state in [TlsState::VerifyCa, TlsState::VerifyFull] {
            let err = without_ca
                .check_policy(&table(vec![rule(state)]))
                .expect_err("no client CA file");
            assert!(
                matches!(
                    err,
                    TlsError::Config {
                        key: "auth.tls_ca_file",
                        ..
                    }
                ),
                "{err:?}"
            );
            let text = err.to_string();
            assert!(text.contains("svc_*"), "{text}");
            assert!(text.contains(state.name()), "{text}");
        }
        assert!(
            without_ca
                .check_policy(&table(vec![rule(TlsState::Require)]))
                .is_ok()
        );
        let (with_ca, _) = material(&authority());
        assert!(
            with_ca
                .check_policy(&table(vec![rule(TlsState::VerifyFull)]))
                .is_ok()
        );
    }

    /// §4: the identities are the common names, then the SAN URIs, in
    /// certificate order; other names carry none.
    #[test]
    fn identities_are_the_common_name_then_the_san_uris() {
        let ca = authority();
        let only_cn = leaf(&ca, Some("alice"), &[], true);
        assert_eq!(
            identities(only_cn.der()),
            Ok(vec!["alice".to_string()]),
            "a common name alone"
        );
        let both = leaf(
            &ca,
            Some("alice"),
            &[
                "spiffe://latticedb/sa/alice",
                "spiffe://latticedb/sa/backup",
            ],
            true,
        );
        assert_eq!(
            identities(both.der()),
            Ok(vec![
                "alice".to_string(),
                "spiffe://latticedb/sa/alice".to_string(),
                "spiffe://latticedb/sa/backup".to_string()
            ]),
            "the common name first, then the URIs in order"
        );
        let only_uris = leaf(&ca, None, &["spiffe://latticedb/sa/worker"], true);
        assert_eq!(
            identities(only_uris.der()),
            Ok(vec!["spiffe://latticedb/sa/worker".to_string()]),
            "no common name: the URIs alone"
        );
        let mut dns_params = CertificateParams::new(vec!["localhost".to_string()]).expect("params");
        dns_params.distinguished_name = rcgen::DistinguishedName::new();
        let dns_only = dns_params
            .self_signed(&KeyPair::generate().expect("a key"))
            .expect("a certificate");
        assert_eq!(
            identities(dns_only.der()),
            Ok(vec![]),
            "a DNS SAN is not an identity"
        );
    }

    /// Every way the bytes are not a certificate the reader can walk ends
    /// in `CertNameError` — at every cut, never a panic or a read past the
    /// end.
    #[test]
    fn unreadable_certificates_are_refused() {
        let ca = authority();
        let good = leaf(&ca, Some("alice"), &["spiffe://latticedb/sa/alice"], true)
            .der()
            .to_vec();
        assert!(!identities(&CertificateDer::from(good.clone())).is_err());
        for cut in 0..good.len() {
            let der = CertificateDer::from(good[..cut].to_vec());
            assert!(
                identities(&der).is_err(),
                "a certificate cut at {cut} of {} reads as one",
                good.len()
            );
        }
        for bytes in [
            &b""[..],
            &[0x30],
            &[0x30, 0x03, 0x30, 0x01, 0x00],
            &[0x31, 0x00],
            &[0x30, 0x84, 0xFF, 0xFF, 0xFF, 0xFF, 0x00],
            &[0x1F, 0x01, 0x00, 0x00],
            &[0x30, 0x80],
            &[0x30, 0x89, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        ] {
            assert!(identities(&CertificateDer::from(bytes.to_vec())).is_err());
        }
        // A length in more bytes than DER's four is refused even around a
        // body that is a certificate.
        let body = &good[4..];
        let mut long = vec![
            0x30,
            0x85,
            0,
            0,
            0,
            (body.len() >> 8) as u8,
            body.len() as u8,
        ];
        long.extend_from_slice(body);
        assert!(identities(&CertificateDer::from(long)).is_err());
    }

    /// A subject with two common names and another attribute between them,
    /// from a name rcgen cannot write: both are read, in order.
    #[test]
    fn every_common_name_of_a_subject_is_read() {
        // AttributeTypeAndValue ::= SEQUENCE { type OID, value DirectoryString }.
        let atv = |oid: &[u8], string_tag: u8, value: &[u8]| -> Vec<u8> {
            let mut body = vec![0x06, oid.len() as u8];
            body.extend_from_slice(oid);
            body.push(string_tag);
            body.push(value.len() as u8);
            body.extend_from_slice(value);
            let mut out = vec![0x30, body.len() as u8];
            out.extend_from_slice(&body);
            out
        };
        // RelativeDistinguishedName ::= SET OF AttributeTypeAndValue.
        let rdn = |atvs: &[Vec<u8>]| -> Vec<u8> {
            let body = atvs.concat();
            let mut out = vec![0x31, body.len() as u8];
            out.extend_from_slice(&body);
            out
        };
        let cn = [0x55, 0x04, 0x03];
        let ou = [0x55, 0x04, 0x0B];
        let rdns = [
            rdn(&[atv(&ou, 0x0C, b"eng")]),
            rdn(&[atv(&cn, 0x0C, b"first")]),
            rdn(&[atv(&cn, 0x0C, b"second")]),
        ]
        .concat();
        // What `identities` hands over: the Name SEQUENCE's contents.
        let mut out = Vec::new();
        common_names(Der::new(&rdns), &mut out).expect("a readable name");
        assert_eq!(out, vec!["first", "second"]);

        // A BMPString common name (UTF-16-BE) is carried too, and a
        // PrintableString one as well.
        let names = [
            rdn(&[atv(&cn, 0x1E, &[0x00, 0x41, 0x00, 0x42])]),
            rdn(&[atv(&cn, 0x13, b"third")]),
        ]
        .concat();
        let mut out = Vec::new();
        common_names(Der::new(&names), &mut out).expect("a readable name");
        assert_eq!(out, vec!["AB", "third"]);

        // A string type the reader does not carry, and an odd BMPString,
        // are refused by name.
        for (string_tag, value) in [(0x1E, &[0x00, 0x41, 0x00][..]), (0x05, &b"x"[..])] {
            let names = rdn(&[atv(&cn, string_tag, value)]);
            let mut out = Vec::new();
            let err = common_names(Der::new(&names), &mut out).expect_err("refused");
            assert_eq!(err.part, NAME, "{string_tag:#04x}");
            assert!(out.is_empty());
        }
    }

    /// §10: the three PEM files load into a working configuration, and a
    /// key named without its partner is refused by name.
    #[test]
    fn material_loads_from_pem_files_and_names_the_key_at_fault() {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "latticedb-tls-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let ca = authority();
        let key = KeyPair::generate().expect("a server key");
        let mut params = CertificateParams::new(vec!["localhost".to_string()]).expect("params");
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ServerAuth);
        let server = params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("a server certificate");
        let built = TlsMaterial {
            chain: vec![server.der().clone()],
            key: PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            client_roots: Vec::new(),
        };
        let write = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).expect("write the file");
            path
        };
        let cert = write("cert.pem", &server.pem());
        let key_file = write("key.pem", &key.serialize_pem());
        let ca_file = write("ca.pem", &ca.cert.pem());

        let loaded = TlsMaterial::load(&cert, &key_file, &ca_file).expect("the material");
        assert!(loaded.present() && loaded.verifies_clients());
        loaded.server_config(&[]).expect("a configuration");
        assert_eq!(loaded.chain, built.chain);

        let empty = Path::new("");
        let plain = TlsMaterial::load(&cert, &key_file, empty).expect("no client CA");
        assert!(plain.present() && !plain.verifies_clients());
        assert!(
            !TlsMaterial::load(empty, empty, empty)
                .expect("none")
                .present()
        );

        let no_key = TlsMaterial::load(&cert, empty, empty).expect_err("a key is due");
        assert!(
            matches!(
                no_key,
                TlsError::Config {
                    key: "auth.tls_key_file",
                    ..
                }
            ),
            "{no_key}"
        );
        let no_cert = TlsMaterial::load(empty, &key_file, empty).expect_err("a certificate is due");
        assert!(
            matches!(
                no_cert,
                TlsError::Config {
                    key: "auth.tls_cert_file",
                    ..
                }
            ),
            "{no_cert}"
        );
        let ca_alone = TlsMaterial::load(empty, empty, &ca_file).expect_err("a CA alone");
        assert!(
            matches!(
                ca_alone,
                TlsError::Config {
                    key: "auth.tls_ca_file",
                    ..
                }
            ),
            "{ca_alone}"
        );
        let missing =
            TlsMaterial::load(&dir.join("absent.pem"), &key_file, empty).expect_err("no such file");
        assert!(
            matches!(
                missing,
                TlsError::File {
                    key: "auth.tls_cert_file",
                    ..
                }
            ),
            "{missing}"
        );
        let not_a_key = write("not-a-key.pem", "hello");
        let wrong = TlsMaterial::load(&cert, &not_a_key, empty).expect_err("not a key");
        assert!(
            matches!(
                wrong,
                TlsError::File {
                    key: "auth.tls_key_file",
                    ..
                }
            ),
            "{wrong}"
        );
        let not_pem = write("not-pem.pem", "hello");
        let wrong = TlsMaterial::load(&not_pem, &key_file, empty).expect_err("not a certificate");
        assert!(
            matches!(
                wrong,
                TlsError::File {
                    key: "auth.tls_cert_file",
                    ..
                }
            ),
            "{wrong}"
        );
        let no_config = TlsMaterial::none().server_config(&[]);
        assert!(
            matches!(
                no_config,
                Err(TlsError::Config {
                    key: "auth.tls_cert_file",
                    ..
                })
            ),
            "{no_config:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// One byte through a stream: a record that holds no plaintext for us
    /// reads as "nothing yet" (WouldBlock), and is read past.
    fn a_byte(stream: &mut TlsStream) -> io::Result<u8> {
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return Ok(0),
                Ok(_) => return Ok(byte[0]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// One byte, or the end, within `within`: the deadline is its own error.
    fn a_byte_within(stream: &mut TlsStream, within: Duration) -> io::Result<u8> {
        let deadline = std::time::Instant::now() + within;
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return Ok(0),
                Ok(_) => return Ok(byte[0]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "no byte within the budget",
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// A line through a stream, its newline left out; `None` at the end.
    fn a_line(stream: &mut TlsStream) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        loop {
            match a_byte(stream)? {
                0 if line.is_empty() => return Ok(None),
                0 => return Ok(Some(line)),
                b'\n' => return Ok(Some(line)),
                b => line.push(b),
            }
        }
    }

    /// A client's certificate, signed by `ca`, with the client-auth usage.
    fn client_leaf(ca: &Authority) -> (Certificate, KeyPair) {
        let key = KeyPair::generate().expect("a client key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("client params");
        params
            .extended_key_usages
            .push(ExtendedKeyUsagePurpose::ClientAuth);
        let cert = params
            .signed_by(&key, &ca.cert, &ca.key)
            .expect("a client certificate");
        (cert, key)
    }

    fn client_material(ca: &Authority, present: bool) -> ClientMaterial {
        let (cert, key) = client_leaf(ca);
        ClientMaterial {
            roots: vec![ca.cert.der().clone()],
            chain: if present {
                vec![cert.der().clone()]
            } else {
                Vec::new()
            },
            key: if present {
                Some(PrivateKeyDer::Pkcs8(key.serialize_der().into()))
            } else {
                None
            },
        }
    }

    /// T-405: one stream, both ways. The listener's side accepts, a client
    /// connects; the client's certificate is verified, the server's name is
    /// what it was told; plaintext crosses both ways and the client's
    /// close_notify reads as the end.
    #[test]
    fn a_tls_stream_carries_plaintext_both_ways() {
        let ca = authority();
        let (server, _) = material(&ca);
        let config = server.server_config(&[]).expect("a server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            let mut stream =
                TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake");
            let presented = stream
                .peer_certificate()
                .expect("the client presented its certificate");
            assert!(stream.socket().read_timeout().expect("a timeout").is_none());
            let line = a_line(&mut stream).expect("a line").expect("a whole line");
            stream.write_all(&line).expect("the echo");
            stream.write_all(b"\n").expect("a newline");
            stream.flush().expect("flushed");
            assert_eq!(a_byte(&mut stream).expect("close_notify"), 0, "the end");
            presented
        });

        let config = client_material(&ca, true)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        sock.set_nodelay(true).expect("TCP_NODELAY");
        let mut stream = TlsStream::connect(sock, config, "localhost", Duration::from_secs(5))
            .expect("the client's handshake");
        assert!(
            stream.peer_certificate().is_some(),
            "the server's certificate"
        );
        stream.write_all(b"hello over tls\n").expect("a line");
        stream.flush().expect("flushed");
        let echoed = a_line(&mut stream)
            .expect("the echo")
            .expect("a whole line");
        assert_eq!(echoed, b"hello over tls");
        drop(stream);
        accepted.join().expect("the listener's side");
    }

    /// The first half of a fault close (SPEC-02 §4, DEC-51): `close_write`
    /// says the end of the TLS stream and stops writing while the stream is
    /// still alive, and the reading side still takes what the peer had in
    /// flight.
    #[test]
    fn close_write_ends_the_stream_and_keeps_the_reading_side() {
        let ca = authority();
        let (server, _) = material(&ca);
        let config = server.server_config(&[]).expect("a server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let (said, the_end_is_out) = std::sync::mpsc::channel();
        let (the_end_is_in, seen) = std::sync::mpsc::channel();
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            let mut stream =
                TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake");
            stream.close_write().expect("the end is said");
            said.send(()).expect("said");
            // The stream stays alive until the client has seen the end: the
            // end came from `close_write`, not from the stream being dropped.
            seen.recv().expect("seen");
            a_line(&mut stream).expect("a line").expect("a whole line")
        });

        let config = client_material(&ca, true)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        sock.set_nodelay(true).expect("TCP_NODELAY");
        let mut stream = TlsStream::connect(sock, config, "localhost", Duration::from_secs(5))
            .expect("the client's handshake");
        the_end_is_out.recv().expect("the end is out");
        assert_eq!(a_byte(&mut stream).expect("close_notify"), 0, "the end");
        // The end came as the TLS record of the end (RFC 8446 §6.1), which a
        // TLS stack stricter than this one insists on — not as a bare end
        // of the socket.
        assert!(
            stream.closed,
            "the end came as a close_notify, not as a bare end of the socket"
        );
        // The socket's writing side closed after it: the FIN, while the
        // server's stream is still alive.
        stream
            .sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("the timeout");
        let mut fin = [0u8; 1];
        assert_eq!(
            std::io::Read::read(&mut stream.sock, &mut fin).expect("the FIN"),
            0
        );
        the_end_is_in.send(()).expect("seen");
        stream.write_all(b"still in flight\n").expect("a line");
        stream.flush().expect("flushed");
        assert_eq!(
            accepted.join().expect("the listener's side"),
            b"still in flight"
        );
        drop(stream);
    }

    /// A client without a certificate is admitted when the server verifies
    /// none is required, and presents nothing.
    #[test]
    fn a_client_may_present_nothing() {
        let ca = authority();
        let (server, _) = material(&ca);
        let config = server.server_config(&[]).expect("a server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            let mut stream =
                TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake");
            assert!(stream.peer_certificate().is_none(), "nothing was presented");
            assert_eq!(a_byte(&mut stream).expect("the end"), 0);
        });
        let config = client_material(&ca, false)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        let stream = TlsStream::connect(sock, config, "localhost", Duration::from_secs(5))
            .expect("the client's handshake");
        drop(stream);
        accepted.join().expect("the listener's side");
    }

    /// The admin listener (SPEC-02 §11, §12.41): no connection stands
    /// without a client certificate — the listener refuses, and the client
    /// (TLS 1.3: its handshake stands until it reads) meets the alert at its
    /// first byte — while one the CA signed is admitted; `h2` is what the
    /// listener offers. A missing certificate or client CA file is an error
    /// naming its key.
    #[test]
    fn the_admin_listener_demands_a_client_certificate() {
        let ca = authority();
        let none = TlsMaterial::none()
            .admin_server_config()
            .expect_err("no certificate is configured");
        assert!(none.to_string().contains("auth.tls_cert_file"), "{none}");
        let (bare, _) = material(&ca);
        let mut bare = bare;
        bare.client_roots.clear();
        let no_ca = bare
            .admin_server_config()
            .expect_err("no client CA is configured");
        assert!(no_ca.to_string().contains("auth.tls_ca_file"), "{no_ca}");
        assert!(
            bare.server_config(&[]).is_ok(),
            "the data plane takes the same material as it stands"
        );

        let (server, _) = material(&ca);
        let config = server
            .admin_server_config()
            .expect("an admin server config");
        assert_eq!(config.alpn_protocols, vec![b"h2".to_vec()]);

        // Without a certificate: the listener refuses, and the client meets
        // the alert — no byte of application data crosses.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            TlsStream::accept(sock, config, Duration::from_secs(5))
        });
        let config = client_material(&ca, false)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        let mut stream = TlsStream::connect(sock, config, "localhost", Duration::from_secs(5))
            .expect("TLS 1.3: the client learns the refusal when it reads");
        // A refusal comes at once or not at all: the socket's own read
        // timeout is what makes "not at all" an answer.
        stream
            .socket()
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("a read timeout");
        let met = a_byte_within(&mut stream, Duration::from_secs(5))
            .expect_err("no byte of application data comes back");
        assert_ne!(
            met.kind(),
            io::ErrorKind::TimedOut,
            "the listener refused — it did not just stay silent"
        );
        let refused = accepted
            .join()
            .expect("the listener's side")
            .err()
            .expect("the listener refuses");
        assert!(matches!(refused, TlsError::Tls(_)), "{refused}");

        // With one the CA signed: admitted, and the listener sees it.
        let config = server
            .admin_server_config()
            .expect("an admin server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            let mut stream =
                TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake");
            assert!(
                stream.peer_certificate().is_some(),
                "the client's certificate"
            );
            assert_eq!(a_byte(&mut stream).expect("the end"), 0);
        });
        let config = client_material(&ca, true)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        let stream = TlsStream::connect(sock, config, "localhost", Duration::from_secs(5))
            .expect("the client's handshake");
        drop(stream);
        accepted.join().expect("the listener's side");
    }

    /// The server's name is checked: a certificate for another name is
    /// refused by the client, and the listener's side sees the alert.
    #[test]
    fn a_server_of_another_name_is_refused() {
        let ca = authority();
        let (server, _) = material(&ca);
        let config = server.server_config(&[]).expect("a server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            TlsStream::accept(sock, config, Duration::from_secs(5))
        });
        let config = client_material(&ca, false)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        let refused = TlsStream::connect(sock, config, "elsewhere.invalid", Duration::from_secs(5))
            .err()
            .expect("another name");
        assert!(matches!(refused, TlsError::Tls(_)), "{refused}");
        let refused = accepted
            .join()
            .expect("the listener's side")
            .err()
            .expect("the client's alert");
        assert!(
            matches!(refused, TlsError::Tls(_) | TlsError::Handshake(_)),
            "{refused}"
        );
    }

    /// A handshake that never starts ends in its budget — both sides.
    #[test]
    fn a_silent_handshake_ends_in_its_budget() {
        let ca = authority();
        let (server, _) = material(&ca);
        let config = server.server_config(&[]).expect("a server config");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let accepted = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("a client");
            let started = Instant::now();
            let refused = TlsStream::accept(sock, config, Duration::from_millis(200))
                .err()
                .expect("nothing was said");
            assert!(matches!(refused, TlsError::Handshake(_)), "{refused}");
            started.elapsed()
        });
        // Says nothing for longer than the budget.
        let _silent = TcpStream::connect(addr).expect("connect");
        let elapsed = accepted.join().expect("the listener's side");
        assert!(elapsed >= Duration::from_millis(190), "{elapsed:?}");

        // The client's side: a listener that says nothing.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("an address");
        let silent = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("a client");
            let mut byte = [0u8; 1];
            let _ = sock.read(&mut byte);
            // Silent past the client's budget, then gone.
            std::thread::sleep(Duration::from_millis(400));
        });
        let config = client_material(&ca, false)
            .client_config()
            .expect("a client config");
        let sock = TcpStream::connect(addr).expect("connect");
        let refused = TlsStream::connect(sock, config, "localhost", Duration::from_millis(200))
            .err()
            .expect("nothing came back");
        assert!(matches!(refused, TlsError::Handshake(_)), "{refused}");
        silent.join().expect("the silent listener");
    }

    /// A TLS client verifies its server against a CA: none configured is
    /// refused by name, never a fall-back to trusting anyone.
    #[test]
    fn a_client_without_a_ca_is_refused() {
        let refused = ClientMaterial {
            roots: Vec::new(),
            chain: Vec::new(),
            key: None,
        }
        .client_config()
        .expect_err("no CA");
        assert!(matches!(
            refused,
            TlsError::Config {
                key: "tls.ca_file",
                ..
            }
        ));
        let (ca_cert, _) = client_leaf(&authority());
        let refused = ClientMaterial {
            roots: vec![ca_cert.der().clone()],
            chain: vec![ca_cert.der().clone()],
            key: None,
        }
        .client_config()
        .expect_err("a certificate without its key");
        assert!(matches!(
            refused,
            TlsError::Config {
                key: "tls.key_file",
                ..
            }
        ));
    }
    /// `buf` whole out of `stream` before `by`: "nothing yet" is polled
    /// past; past `by` it is `TimedOut`.
    fn read_exact_by(stream: &mut TlsStream, buf: &mut [u8], by: Instant) -> io::Result<()> {
        let mut filled = 0;
        while filled < buf.len() {
            if !stream.buffered() {
                if Instant::now() >= by {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "no more came"));
                }
                let mut fds = [libc::pollfd {
                    fd: stream.fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }];
                // SAFETY: one initialized pollfd, and the count says so.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 50) };
                if ready <= 0 {
                    continue;
                }
            }
            match stream.read(&mut buf[filled..]) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the end")),
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The frames waiting on `stream` until `by`, each exactly as sent.
    fn frames_until(stream: &mut TlsStream, by: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let mut header = [0u8; 5];
            match read_exact_by(stream, &mut header, by) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return out,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => panic!("a header: {e}"),
            }
            let mut body =
                vec![0u8; u32::from_le_bytes(header[1..].try_into().expect("4 bytes")) as usize];
            read_exact_by(stream, &mut body, by).expect("a body");
            out.push(vec![header[0], body[0]]);
        }
    }

    /// T-405: a stream delivers each frame exactly once, whichever side
    /// reads — several frames in separate writes, read between and after
    /// them, with "nothing yet" in between.
    #[test]
    fn every_frame_is_delivered_once_on_both_sides() {
        for client_reads in [true, false] {
            let ca = authority();
            let (server, _) = material(&ca);
            let config = server.server_config(&[]).expect("a server config");
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("an address");
            let config_client = client_material(&ca, false)
                .client_config()
                .expect("a client config");
            let (mut writer, mut reader) = if client_reads {
                let writer = std::thread::spawn(move || {
                    let (sock, _) = listener.accept().expect("a client");
                    TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake")
                });
                let sock = TcpStream::connect(addr).expect("connect");
                let reader =
                    TlsStream::connect(sock, config_client, "localhost", Duration::from_secs(5))
                        .expect("the client's handshake");
                (writer.join().expect("the server"), reader)
            } else {
                let reader = std::thread::spawn(move || {
                    let (sock, _) = listener.accept().expect("a client");
                    TlsStream::accept(sock, config, Duration::from_secs(5)).expect("the handshake")
                });
                let sock = TcpStream::connect(addr).expect("connect");
                let writer =
                    TlsStream::connect(sock, config_client, "localhost", Duration::from_secs(5))
                        .expect("the client's handshake");
                (writer, reader.join().expect("the server"))
            };
            for i in 0..5u8 {
                writer.write_all(&[0x06, 1, 0, 0, 0, i]).expect("a frame");
                writer.flush().expect("flushed");
                std::thread::sleep(Duration::from_millis(30));
            }
            let by = Instant::now() + Duration::from_millis(700);
            let frames = frames_until(&mut reader, by);
            assert_eq!(
                frames,
                (0..5u8).map(|i| vec![0x06, i]).collect::<Vec<_>>(),
                "each exactly once (client reads: {client_reads})"
            );
        }
    }
}
