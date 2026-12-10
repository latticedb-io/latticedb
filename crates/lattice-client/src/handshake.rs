//! The handshake as a client runs it (SPEC-02 §3, §4, §12.25): HELLO →
//! PARAMS → STARTTLS → (RESUME) → AUTH → READY, or an ERROR.

use crate::error::ClientError;
use crate::frame::{read_frame, send_frame};
use crate::scram::Scram;
use crate::transport::{Tls, Transport};
use lattice_wire::control::operator_tags as op;
use lattice_wire::control::tags as c;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::handshake::WIRE_PROTOCOL_VERSION;
use lattice_wire::tlv::TlvMap;
use std::time::Duration;

/// What PARAMS says.
#[derive(Debug, Clone)]
pub struct Params {
    pub protocol_version: u32,
    pub capabilities: u64,
    /// The host's clamp: the largest frame it takes.
    pub max_frame: u64,
    pub resume_ttl_s: Option<u64>,
    /// The product's version the host runs (SPEC-02 §12.54, DEC-44) — the
    /// one version the workspace carries; what a client's `status` prints
    /// as `version`. `None` from a host of the minor before the tag.
    pub server_version: Option<String>,
    /// PARAMS whole, for what a caller reads beyond these.
    pub raw: TlvMap,
}

impl Params {
    /// PARAMS' payload, read.
    pub fn of_payload(payload: &[u8]) -> Result<Self, ClientError> {
        let t = TlvMap::decode(payload)?;
        Ok(Self {
            protocol_version: u32_of("PARAMS", &t, c::PROTOCOL_VERSION)?,
            capabilities: t
                .get_u64(c::CAPABILITIES)
                .ok_or_else(|| field("PARAMS", "capabilities"))?,
            max_frame: t
                .get_u64(c::MAX_FRAME)
                .ok_or_else(|| field("PARAMS", "max_frame"))?,
            resume_ttl_s: t.get_u64(c::RESUME_TTL),
            server_version: t.get_str(op::SERVER_VERSION).map(str::to_string),
            raw: t,
        })
    }

    /// The protocol's major the host runs.
    pub fn major(&self) -> u16 {
        (self.protocol_version >> 16) as u16
    }

    /// The protocol's minor the host runs — what says which frames it has
    /// (SPEC-02 §12.54, DEC-44).
    pub fn minor(&self) -> u16 {
        self.protocol_version as u16
    }
}

/// PARAMS of a host of this crate's own version — what a session over a
/// scripted transport is told.
#[cfg(test)]
pub(crate) fn own_params() -> Params {
    let mut t = TlvMap::new();
    t.put(
        c::PROTOCOL_VERSION,
        WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
    );
    t.put_u64(c::CAPABILITIES, 0);
    t.put_u64(c::MAX_FRAME, 64 * 1024);
    t.put_str(op::SERVER_VERSION, "0.0.0-test");
    Params::of_payload(&t.encode()).expect("PARAMS")
}

/// How AUTH ended: a READY's payload, or the server's refusal.
pub enum AuthEnd {
    Ready(TlvMap),
    Refused(ClientError),
}

fn field(frame: &'static str, name: &'static str) -> ClientError {
    ClientError::Field { frame, field: name }
}

fn u32_of(frame: &'static str, t: &TlvMap, tag: u16) -> Result<u32, ClientError> {
    t.get(tag)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| field(frame, "a 32-bit field"))
}

fn name(frame: &Frame) -> String {
    format!("{:?}", frame.frame_type)
}

/// The frame as the server's refusal.
pub fn refused(frame: &Frame) -> Result<ClientError, ClientError> {
    let t = TlvMap::decode(&frame.payload)?;
    let code = t
        .get(c::ERROR_CODE)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| field("ERROR", "code"))?;
    Ok(ClientError::Refused {
        code,
        hint: t.get_str(c::ERROR_HINT).unwrap_or("").to_string(),
        detail: t.get_str(c::ERROR_DETAIL).unwrap_or("").to_string(),
    })
}

/// HELLO, then PARAMS — refused by name, or wrong, as an error.
pub fn hello(
    t: &mut impl Transport,
    database: &str,
    capabilities: u64,
    client_max_frame: u64,
    budget: Duration,
) -> Result<Params, ClientError> {
    let mut map = TlvMap::new();
    map.request_id(1);
    map.put_str(c::DATABASE, database);
    map.put(
        c::PROTOCOL_VERSION,
        WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
    );
    map.put_u64(c::CAPABILITIES, capabilities);
    map.put_u64(c::MAX_FRAME, client_max_frame);
    send_frame(t, &Frame::new(FrameType::Hello, map.encode()), budget)?;
    let frame = read_frame(t, client_max_frame, budget)?;
    match frame.frame_type {
        FrameType::Params => {}
        FrameType::Error => return Err(refused(&frame)?),
        _ => {
            return Err(ClientError::Unexpected {
                wanted: "PARAMS after HELLO",
                got: name(&frame),
            });
        }
    }
    Params::of_payload(&frame.payload)
}

/// STARTTLS: the frame, then the handshake on the same stream.
pub fn start_tls(t: &mut impl Transport, tls: &Tls, budget: Duration) -> Result<(), ClientError> {
    let mut map = TlvMap::new();
    map.request_id(2);
    send_frame(t, &Frame::new(FrameType::StartTls, map.encode()), budget)?;
    t.upgrade_tls(tls, budget)
}

/// RESUME with a token the host issued; AUTH follows it.
pub fn resume(t: &mut impl Transport, token: &[u8], budget: Duration) -> Result<(), ClientError> {
    let mut map = TlvMap::new();
    map.request_id(2);
    map.put(c::RESUME_TOKEN, token.to_vec());
    send_frame(t, &Frame::new(FrameType::Resume, map.encode()), budget)
}

fn auth_frame(method: &str, step: u8, data: &[u8]) -> Frame {
    let mut map = TlvMap::new();
    map.request_id(3);
    map.put_str(c::AUTH_METHOD, method);
    map.put(c::AUTH_STEP, vec![step]);
    map.put(c::AUTH_DATA, data.to_vec());
    Frame::new(FrameType::Auth, map.encode())
}

/// What follows the client's last handshake frame: READY, an ERROR (a
/// refusal, or `RESUME_EXPIRED` and then a fresh READY).
fn after_auth(
    t: &mut impl Transport,
    max_frame: u64,
    budget: Duration,
) -> Result<AuthEnd, ClientError> {
    let frame = read_frame(t, max_frame, budget)?;
    match frame.frame_type {
        FrameType::Ready => Ok(AuthEnd::Ready(TlvMap::decode(&frame.payload)?)),
        FrameType::Error => {
            let error = refused(&frame)?;
            if !error.is_refused(lattice_wire::commands::codes::RESUME_EXPIRED) {
                return Ok(AuthEnd::Refused(error));
            }
            let fresh = read_frame(t, max_frame, budget)?;
            match fresh.frame_type {
                FrameType::Ready => Ok(AuthEnd::Ready(TlvMap::decode(&fresh.payload)?)),
                _ => Err(ClientError::Unexpected {
                    wanted: "a fresh READY after RESUME_EXPIRED",
                    got: name(&fresh),
                }),
            }
        }
        _ => Err(ClientError::Unexpected {
            wanted: "READY or ERROR after AUTH",
            got: name(&frame),
        }),
    }
}

/// `uds_peer`: the kernel's credentials of the socket's peer are the proof;
/// nothing is sent.
pub fn auth_peer(
    t: &mut impl Transport,
    max_frame: u64,
    budget: Duration,
) -> Result<AuthEnd, ClientError> {
    send_frame(t, &auth_frame("uds_peer", 1, b""), budget)?;
    after_auth(t, max_frame, budget)
}

/// `client_cert`: the certificate presented under TLS is the proof.
pub fn auth_certificate(
    t: &mut impl Transport,
    max_frame: u64,
    budget: Duration,
) -> Result<AuthEnd, ClientError> {
    send_frame(t, &auth_frame("client_cert", 1, b""), budget)?;
    after_auth(t, max_frame, budget)
}

/// SCRAM-SHA-256, plain or bound to the TLS channel (`scram_sha_256_plus`).
/// The server's proof is checked before READY is taken. With a resume token
/// offered, the host may answer READY at once: authenticated by the token,
/// there is no exchange to prove.
pub fn auth_scram(
    t: &mut impl Transport,
    scram: &mut Scram,
    method: &str,
    resume_offered: bool,
    max_frame: u64,
    budget: Duration,
) -> Result<AuthEnd, ClientError> {
    send_frame(
        t,
        &auth_frame(method, 1, scram.client_first().as_bytes()),
        budget,
    )?;
    let mut verified = false;
    loop {
        let frame = read_frame(t, max_frame, budget)?;
        match frame.frame_type {
            FrameType::Auth => {
                let step = TlvMap::decode(&frame.payload)?;
                let data = step.get_str(c::AUTH_DATA).unwrap_or("");
                let step = step
                    .get(c::AUTH_STEP)
                    .and_then(|b| b.first())
                    .copied()
                    .ok_or_else(|| field("AUTH", "step"))?;
                match step {
                    2 => {
                        let last = scram.client_final(data)?;
                        send_frame(t, &auth_frame(method, 2, last.as_bytes()), budget)?;
                    }
                    3 => {
                        scram.verify_server(data)?;
                        verified = true;
                    }
                    other => {
                        return Err(ClientError::Scram(format!(
                            "AUTH step {other} is not the client's to receive"
                        )));
                    }
                }
            }
            FrameType::Ready => {
                if !verified && !resume_offered {
                    return Err(ClientError::ServerNotVerified);
                }
                return Ok(AuthEnd::Ready(TlvMap::decode(&frame.payload)?));
            }
            FrameType::Error => {
                let error = refused(&frame)?;
                if !error.is_refused(lattice_wire::commands::codes::RESUME_EXPIRED) {
                    return Ok(AuthEnd::Refused(error));
                }
                let fresh = read_frame(t, max_frame, budget)?;
                return match fresh.frame_type {
                    FrameType::Ready => Ok(AuthEnd::Ready(TlvMap::decode(&fresh.payload)?)),
                    _ => Err(ClientError::Unexpected {
                        wanted: "a fresh READY after RESUME_EXPIRED",
                        got: name(&fresh),
                    }),
                };
            }
            _ => {
                return Err(ClientError::Unexpected {
                    wanted: "an AUTH step, READY or ERROR",
                    got: name(&frame),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::Scripted;
    use lattice_wire::crypto::base64_encode;

    fn auth(step: u8, data: &str) -> Frame {
        let mut map = TlvMap::new();
        map.put(c::AUTH_STEP, vec![step]);
        map.put_str(c::AUTH_DATA, data);
        Frame::new(FrameType::Auth, map.encode())
    }

    /// A READY with the fields a session needs, bound to nobody.
    fn ready() -> Frame {
        let mut map = TlvMap::new();
        map.put_u64(c::SESSION_ID, 7);
        map.put(c::SESSION_SECRET, vec![9; 32]);
        map.put(c::CREDIT, 64u32.to_le_bytes().to_vec());
        Frame::new(FrameType::Ready, map.encode())
    }

    /// The server's first message extends whatever nonce the client sent.
    fn server_first(client_first: &str) -> String {
        let nonce = client_first.rsplit(",r=").next().unwrap_or("").to_string();
        format!("r={nonce}server,s=c2FsdHNhbHQ=,i=4096")
    }

    /// What the client last sent, as (frame type, payload).
    fn last_of(queue: &mut Scripted) -> Option<(FrameType, Vec<u8>)> {
        let n = queue.sent.len();
        (n > 0).then(|| {
            let frame = &queue.sent[n - 1];
            (frame.frame_type, frame.payload.clone())
        })
    }

    /// Without the server's proof the exchange is not completed: a READY
    /// that follows no server-final, or one that is not the server's.
    #[test]
    fn without_the_servers_proof_there_is_no_session() {
        for proof in [None, Some("v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")] {
            let state = std::cell::RefCell::new((proof, String::new()));
            let mut wire = Scripted::with_hook(move |queue: &mut Scripted| {
                let Some((frame_type, payload)) = last_of(queue) else {
                    return;
                };
                if frame_type != FrameType::Auth {
                    return;
                }
                let t = TlvMap::decode(&payload).expect("TLV");
                let (proof, first) = &mut *state.borrow_mut();
                match t.get(c::AUTH_STEP).and_then(|s| s.first()).copied() {
                    Some(1) => {
                        let sent = t.get_str(c::AUTH_DATA).unwrap_or("").to_string();
                        first.clone_from(&server_first(&sent));
                        queue.push(&auth(2, first));
                    }
                    Some(2) => {
                        // The server answers the client's last message with
                        // whatever proof it has — or none — and a READY.
                        if let Some(proof) = proof {
                            queue.push(&auth(3, proof));
                        }
                        queue.push(&ready());
                    }
                    _ => {}
                }
            });
            let mut scram = Scram::new("alice", "pw", false).expect("the client");
            let refused = auth_scram(
                &mut wire,
                &mut scram,
                "scram_sha_256",
                false,
                64 * 1024,
                Duration::from_secs(5),
            )
            .err()
            .unwrap_or_else(|| panic!("a session without the server's proof: {proof:?}"));
            assert!(
                matches!(refused, ClientError::ServerNotVerified),
                "{refused}"
            );
        }
    }

    /// With the server's proof the exchange completes — the proof is made
    /// from the same password the client holds.
    #[test]
    fn with_the_servers_proof_the_exchange_completes() {
        use lattice_wire::crypto::{base64_decode, hmac_sha256, pbkdf2_hmac_sha256};
        let state = std::cell::RefCell::new((String::new(), String::new(), String::new()));
        let mut wire = Scripted::with_hook(move |queue: &mut Scripted| {
            let Some((frame_type, payload)) = last_of(queue) else {
                return;
            };
            let (bare, first, last) = &mut *state.borrow_mut();
            if frame_type == FrameType::Auth {
                {
                    let t = TlvMap::decode(&payload).expect("TLV");
                    match t.get(c::AUTH_STEP).and_then(|s| s.first()).copied() {
                        Some(1) => {
                            let sent = t.get_str(c::AUTH_DATA).unwrap_or("").to_string();
                            *bare = sent.splitn(3, ',').nth(2).unwrap_or("").to_string();
                            first.clone_from(&server_first(&sent));
                            queue.push(&auth(2, first));
                        }
                        Some(2) => {
                            *last = t
                                .get_str(c::AUTH_DATA)
                                .unwrap_or("")
                                .split(",p=")
                                .next()
                                .unwrap_or("")
                                .to_string();
                            let salt = base64_decode("c2FsdHNhbHQ=").expect("the salt");
                            let salted = pbkdf2_hmac_sha256(b"pw", &salt, 4096, 32);
                            let server_key = hmac_sha256(&salted, b"Server Key");
                            let auth_message = format!("{bare},{first},{last}");
                            queue.push(&auth(
                                3,
                                &format!(
                                    "v={}",
                                    base64_encode(&hmac_sha256(
                                        &server_key,
                                        auth_message.as_bytes()
                                    ))
                                ),
                            ));
                            queue.push(&ready());
                        }
                        _ => {}
                    }
                }
            }
        });
        let mut scram = Scram::new("alice", "pw", false).expect("the client");
        let end = auth_scram(
            &mut wire,
            &mut scram,
            "scram_sha_256",
            false,
            64 * 1024,
            Duration::from_secs(5),
        )
        .expect("the exchange completes");
        assert!(matches!(end, AuthEnd::Ready(_)));
    }

    /// PARAMS says the protocol's major and minor, and — from the minor of
    /// the operator block — the product's version the host runs (DEC-44); a
    /// host of an older minor says none. A PARAMS without the version of
    /// the protocol is not PARAMS.
    #[test]
    fn params_are_read_whole_or_without_the_product_s_version() {
        let mut t = TlvMap::new();
        t.put(
            c::PROTOCOL_VERSION,
            WIRE_PROTOCOL_VERSION.to_le_bytes().to_vec(),
        );
        t.put_u64(c::CAPABILITIES, 7);
        t.put_u64(c::MAX_FRAME, 4096);
        let bare = Params::of_payload(&t.encode()).expect("PARAMS");
        assert_eq!((bare.major(), bare.minor()), (1, 1));
        assert_eq!(bare.server_version, None);
        assert_eq!((bare.capabilities, bare.max_frame), (7, 4096));
        t.put_str(op::SERVER_VERSION, "0.1.0-alpha.1");
        t.put_u64(c::RESUME_TTL, 300);
        let said = Params::of_payload(&t.encode()).expect("PARAMS");
        assert_eq!(said.server_version.as_deref(), Some("0.1.0-alpha.1"));
        assert_eq!(said.resume_ttl_s, Some(300));
        assert_eq!(
            said.raw.get_str(op::SERVER_VERSION),
            Some("0.1.0-alpha.1"),
            "PARAMS whole is kept"
        );
        assert!(matches!(
            Params::of_payload(&TlvMap::new().encode()),
            Err(ClientError::Field {
                frame: "PARAMS",
                ..
            })
        ));
    }
}
