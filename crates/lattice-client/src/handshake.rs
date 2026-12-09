//! The handshake as a client runs it (SPEC-02 §3, §4, §12.25): HELLO →
//! PARAMS → STARTTLS → (RESUME) → AUTH → READY, or an ERROR.

use crate::error::ClientError;
use crate::frame::{read_frame, send_frame};
use crate::scram::Scram;
use crate::transport::{Tls, Transport};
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
    let t = TlvMap::decode(&frame.payload)?;
    Ok(Params {
        protocol_version: u32_of("PARAMS", &t, c::PROTOCOL_VERSION)?,
        capabilities: t
            .get_u64(c::CAPABILITIES)
            .ok_or_else(|| field("PARAMS", "capabilities"))?,
        max_frame: t
            .get_u64(c::MAX_FRAME)
            .ok_or_else(|| field("PARAMS", "max_frame"))?,
        resume_ttl_s: t.get_u64(c::RESUME_TTL),
    })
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
