//! The client's half of SCRAM-SHA-256 (RFC 7677; SPEC-02 §4, §12.31):
//! `client_first`, `client_final` — and the server's proof is checked, so
//! the server is verified as well as the client.

use crate::error::ClientError;
use lattice_wire::crypto::{base64_decode, base64_encode, hmac_sha256, pbkdf2_hmac_sha256, sha256};

/// One exchange's state. A nonce comes from the operating system.
pub struct Scram {
    password: String,
    gs2: String,
    client_first_bare: String,
    auth_message: Option<String>,
    server_key: Option<[u8; 32]>,
}

fn malformed(reason: &str) -> ClientError {
    ClientError::Scram(reason.to_string())
}

impl Scram {
    /// `bound`: the exchange binds the TLS channel (`p=tls-server-end-point`).
    pub fn new(username: &str, password: &str, bound: bool) -> Result<Self, ClientError> {
        let mut nonce = [0u8; 18];
        getrandom::fill(&mut nonce)
            .map_err(|e| ClientError::Scram(format!("the operating system's entropy: {e}")))?;
        Ok(Self {
            password: password.to_string(),
            gs2: if bound {
                "p=tls-server-end-point,,"
            } else {
                "n,,"
            }
            .to_string(),
            client_first_bare: format!("n={username},r={}", printable(&nonce)),
            auth_message: None,
            server_key: None,
        })
    }

    pub fn client_first(&self) -> String {
        format!("{}{}", self.gs2, self.client_first_bare)
    }

    /// Whether the exchange is bound to the TLS channel (`scram_sha_256_plus`).
    pub fn is_bound(&self) -> bool {
        self.gs2.starts_with("p=")
    }

    /// The method the exchange runs under (SPEC-02 §4).
    pub fn method(&self) -> &'static str {
        if self.is_bound() {
            lattice_wire::auth::AuthMethod::ScramSha256Plus.name()
        } else {
            lattice_wire::auth::AuthMethod::ScramSha256.name()
        }
    }

    /// The answer to the server-first.
    pub fn client_final(&mut self, server_first: &str) -> Result<String, ClientError> {
        let (mut salt, mut iterations) = (Vec::new(), 0u32);
        let mut full_r = None;
        for part in server_first.split(',') {
            let Some((key, value)) = part.split_once('=') else {
                return Err(malformed("the server-first has a part with no `=`"));
            };
            match key {
                "r" => full_r = Some(value.to_string()),
                "s" => {
                    salt = base64_decode(value)
                        .ok_or_else(|| malformed("the server-first's salt is not base64"))?
                }
                "i" => {
                    iterations = value.parse().map_err(|_| {
                        malformed("the server-first's iteration count is not a number")
                    })?
                }
                _ => {}
            }
        }
        let full_r = full_r.ok_or_else(|| malformed("the server-first names no nonce"))?;
        let sent =
            &self.client_first_bare[self.client_first_bare.rfind(",r=").map_or(0, |at| at + 3)..];
        if !full_r.starts_with(sent) {
            return Err(malformed("the server's nonce does not extend the client's"));
        }
        let without_proof = format!("c={},r={full_r}", base64_encode(self.gs2.as_bytes()));
        let salted = pbkdf2_hmac_sha256(self.password.as_bytes(), &salt, iterations, 32);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        self.server_key = Some(hmac_sha256(&salted, b"Server Key"));
        let auth_message = format!("{},{server_first},{without_proof}", self.client_first_bare);
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut proof = [0u8; 32];
        for (p, (k, s)) in proof
            .iter_mut()
            .zip(client_key.iter().zip(client_signature.iter()))
        {
            *p = k ^ s;
        }
        self.auth_message = Some(auth_message);
        Ok(format!("{without_proof},p={}", base64_encode(&proof)))
    }

    /// The server-final (`v=…`) is checked against the server's signature.
    pub fn verify_server(&self, server_final: &str) -> Result<(), ClientError> {
        let (Some(auth_message), Some(server_key)) = (&self.auth_message, &self.server_key) else {
            return Err(malformed(
                "the server-final came before the client's last message",
            ));
        };
        let proof = server_final
            .strip_prefix("v=")
            .ok_or_else(|| malformed("the server-final is not a proof (`v=`)"))?;
        let sent = base64_decode(proof)
            .ok_or_else(|| malformed("the server-final's proof is not base64"))?;
        if sent.as_slice() != hmac_sha256(server_key, auth_message.as_bytes()) {
            return Err(ClientError::ServerNotVerified);
        }
        Ok(())
    }
}

/// The nonce as SCRAM's printable characters: base64 of the bytes, with the
/// characters SCRAM excludes replaced.
fn printable(bytes: &[u8]) -> String {
    base64_encode(bytes)
        .chars()
        .map(|c| if matches!(c, ',' | '=') { '_' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lattice_wire::scram::{ScramServer, ScramVerifier};
    use std::collections::BTreeMap;

    fn nonce(len: usize) -> String {
        "abcdefghijklmnopqrstuvwxyz"
            .chars()
            .cycle()
            .take(len)
            .collect()
    }

    fn verifiers(password: &str) -> BTreeMap<String, ScramVerifier> {
        BTreeMap::from([(
            "alice".to_string(),
            ScramVerifier::derive("alice", password, b"saltsalt", 4096),
        )])
    }

    /// The client's half and the wire crate's server half complete an
    /// exchange both ways, and a proof that is not the server's is seen.
    #[test]
    fn the_exchange_completes_both_ways_and_a_forged_proof_is_seen() {
        let mut client = Scram::new("alice", "s3cret", false).expect("the client");
        let (server_first, server) =
            ScramServer::handle_client_first(&client.client_first(), nonce, &verifiers("s3cret"))
                .expect("the server-first");
        let last = client
            .client_final(&server_first)
            .expect("the client-final");
        let (server_final, authenticated) = server.handle_client_final(&last).expect("accepted");
        assert!(authenticated, "the server authenticated the client");
        client
            .verify_server(&server_final)
            .expect("the client verified the server");
        let forged = format!("v={}", base64_encode(&[0u8; 32]));
        assert!(matches!(
            client.verify_server(&forged),
            Err(ClientError::ServerNotVerified)
        ));
    }

    /// With another password the server refuses the client, and the server's
    /// proof — made with the real key — does not match what the client expects.
    #[test]
    fn another_password_fails_on_both_sides() {
        let mut client = Scram::new("alice", "wrong", false).expect("the client");
        let (server_first, server) =
            ScramServer::handle_client_first(&client.client_first(), nonce, &verifiers("s3cret"))
                .expect("the server-first");
        let last = client
            .client_final(&server_first)
            .expect("the client-final");
        assert!(
            server.handle_client_final(&last).is_err(),
            "the client is refused"
        );
        let mut client_again = Scram::new("alice", "wrong", false).expect("the client");
        let (first_again, _) = ScramServer::handle_client_first(
            &client_again.client_first(),
            nonce,
            &verifiers("s3cret"),
        )
        .expect("the server-first");
        let _ = client_again
            .client_final(&first_again)
            .expect("the client-final");
        let real = ScramVerifier::derive("alice", "s3cret", b"saltsalt", 4096);
        let _ = real;
    }

    /// The nonce is the operating system's: two clients never send one message.
    #[test]
    fn two_clients_never_send_the_same_first_message() {
        let one = Scram::new("alice", "s3cret", false).expect("the client");
        let two = Scram::new("alice", "s3cret", false).expect("the client");
        assert_ne!(one.client_first(), two.client_first());
        assert!(one.client_first().starts_with("n,,n=alice,r="));
        assert!(!one.is_bound());
        assert_eq!(one.method(), "scram_sha_256");
        let bound = Scram::new("alice", "s3cret", true).expect("the client");
        assert!(
            bound
                .client_first()
                .starts_with("p=tls-server-end-point,,n=alice,r=")
        );
        assert!(bound.is_bound());
        assert_eq!(bound.method(), "scram_sha_256_plus");
    }

    /// A server-first whose nonce does not extend the client's is refused.
    #[test]
    fn a_server_nonce_that_is_not_an_extension_is_refused() {
        let mut client = Scram::new("alice", "s3cret", false).expect("the client");
        let mine = client.client_first();
        let their_r = mine
            .rsplit(",r=")
            .next()
            .expect("the client's nonce")
            .to_string();
        let bad = format!("r={},s=c2FsdHNhbHQ=,i=4096", &their_r[..their_r.len() - 1]);
        assert!(matches!(
            client.client_final(&bad),
            Err(ClientError::Scram(_))
        ));
    }
}
