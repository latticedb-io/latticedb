//! TLS at origin (SPEC-02 §3, §12.25 — DEC-25; T-402): the listener's TLS
//! material from the host's files, the server configuration built from it,
//! and the identity a client certificate offers the policy table.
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
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use lattice_wire::auth::{PolicyTable, TlsState};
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
}

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { key, path, reason } => write!(f, "{key}: `{path}`: {reason}"),
            Self::Config { key, reason } => write!(f, "{key}: {reason}"),
            Self::Tls(reason) => write!(f, "tls: {reason}"),
        }
    }
}

impl std::error::Error for TlsError {}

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
    /// plane. `alpn` is what the listener answers — `h2` on the admin
    /// listener only, nothing on the data plane (§12.25).
    pub fn server_config(&self, alpn: &[&str]) -> Result<Arc<ServerConfig>, TlsError> {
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
            // method); what it presents is verified.
            let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots))
                .allow_unauthenticated()
                .build()
                .map_err(|e| TlsError::Config {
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
                        rule.method.name(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use lattice_wire::auth::{AuthMethod, PolicyRule};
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
            method: AuthMethod::ClientCert,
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
}
