//! An established session (SPEC-02 §5–§9): requests and replies by request
//! id, the credit window, the server's keepalive, events and notices, BYE,
//! CANCEL.

use crate::error::ClientError;
use crate::frame::{read_frame, read_frame_if_ready, send_frame};
use crate::handshake::refused;
use crate::transport::Transport;
use lattice_wire::control::tags as c;
use lattice_wire::frame::{Frame, FrameType};
use lattice_wire::tlv::TlvMap;
use std::collections::VecDeque;
use std::time::Duration;

pub struct Session<T> {
    transport: T,
    session_id: u64,
    secret: Vec<u8>,
    token: Vec<u8>,
    next_request_id: u64,
    /// EVENT frames that came ahead of a reply.
    events: Vec<TlvMap>,
    notices: Vec<TlvMap>,
    /// Replies that came while nothing was asked (a `poll`).
    pending: VecDeque<Frame>,
    /// The grant READY gave, and what is left of it (§6).
    grant_frames: u32,
    grant_bytes: u64,
    credit: u32,
    credit_floor: u32,
    auto_renew: bool,
    max_frame: u64,
    budget: Duration,
    binding: crate::client::ChannelBinding,
    /// What PARAMS said of the host — boxed: a session is held by value,
    /// and PARAMS whole is not small.
    params: Box<crate::handshake::Params>,
}

impl<T: Transport> Session<T> {
    /// The session READY made: its id, its secret, its token, its grant —
    /// over a host PARAMS described.
    pub fn from_ready(
        transport: T,
        ready: &TlvMap,
        params: &crate::handshake::Params,
        max_frame: u64,
        budget: Duration,
    ) -> Result<Self, ClientError> {
        let missing = |name: &'static str| ClientError::Field {
            frame: "READY",
            field: name,
        };
        let session_id = ready
            .get_u64(c::SESSION_ID)
            .ok_or_else(|| missing("session_id"))?;
        let secret = ready
            .get(c::SESSION_SECRET)
            .ok_or_else(|| missing("session_secret"))?;
        if secret.len() != 32 {
            return Err(ClientError::Frame(
                "READY: the session secret is not 32 bytes".into(),
            ));
        }
        let token = ready.get(c::RESUME_TOKEN).unwrap_or(&[]).to_vec();
        if !token.is_empty() && token.len() != 32 {
            return Err(ClientError::Frame(
                "READY: the resume token is not 32 bytes".into(),
            ));
        }
        let grant_frames = ready
            .get(c::CREDIT)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_le_bytes)
            .ok_or_else(|| missing("credit"))?;
        let grant_bytes = ready.get_u64(c::CREDIT_BYTES).unwrap_or(0);
        Ok(Self {
            transport,
            session_id,
            secret: secret.to_vec(),
            token,
            next_request_id: 1,
            events: Vec::new(),
            notices: Vec::new(),
            pending: VecDeque::new(),
            grant_frames,
            grant_bytes,
            credit: grant_frames,
            credit_floor: grant_frames / 2,
            auto_renew: true,
            max_frame,
            budget,
            binding: crate::client::ChannelBinding::NotApplicable,
            params: Box::new(params.clone()),
        })
    }

    /// The next request id, reserved for a frame built elsewhere.
    pub(crate) fn reserve_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    /// A frame built elsewhere, already carrying its request id: sent, and
    /// its reply read.
    pub(crate) fn send_built(
        &mut self,
        frame_type: FrameType,
        map: TlvMap,
    ) -> Result<Frame, ClientError> {
        send_frame(
            &mut self.transport,
            &Frame::new(frame_type, map.encode()),
            self.budget,
        )?;
        self.reply()
    }

    /// How the exchange was bound to the session's TLS channel (DEC-52).
    pub fn channel_binding(&self) -> crate::client::ChannelBinding {
        self.binding
    }

    pub(crate) fn set_channel_binding(&mut self, binding: crate::client::ChannelBinding) {
        self.binding = binding;
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// What PARAMS said of the host: its protocol version, its frame
    /// clamp, the product's version it runs (SPEC-02 §12.54, DEC-44).
    pub fn params(&self) -> &crate::handshake::Params {
        &self.params
    }

    /// The host's protocol minor — what says which frames it has (DEC-44).
    pub(crate) fn host_minor(&self) -> u16 {
        self.params.minor()
    }

    /// The database's standing — STATUS, any session's to ask (SPEC-02
    /// §12.54, DEC-44).
    pub fn status(&mut self) -> Result<lattice_wire::operator::Standing, ClientError> {
        crate::operator::status(self)
    }

    /// One checkpoint (CHECKPOINT), and its report — `administer`.
    pub fn checkpoint(&mut self) -> Result<lattice_wire::operator::Checkpoint, ClientError> {
        crate::operator::checkpoint(self)
    }

    /// The declared indices' views rebuilt (REINDEX) — `administer`.
    pub fn reindex(&mut self) -> Result<lattice_wire::operator::Reindexed, ClientError> {
        crate::operator::reindex(self)
    }

    /// An operator's word on journal time (ADVANCE_TIME): the time reached
    /// and every deadline that fired on the way — `administer`.
    pub fn advance_time(
        &mut self,
        to_us: u64,
    ) -> Result<lattice_wire::operator::Advanced, ClientError> {
        crate::operator::advance_time(self, to_us)
    }

    /// The registry as the Host holds it (DATABASE_LIST), every database in
    /// key order — `administer` (SPEC-02 §12.54, §12.56).
    pub fn database_list(&mut self) -> Result<Vec<lattice_wire::operator::Listed>, ClientError> {
        crate::operator::database_list(self)
    }

    /// One database as the registry holds it (DATABASE_STATUS) — `administer`.
    pub fn database_status(
        &mut self,
        key: &str,
    ) -> Result<lattice_wire::operator::DatabaseStatus, ClientError> {
        crate::operator::database_status(self, key)
    }

    /// Make a database, born owned by this session's subject, served by the
    /// Host at once (DATABASE_CREATE) — `administer`.
    pub fn database_create(
        &mut self,
        key: &str,
    ) -> Result<lattice_wire::operator::Created, ClientError> {
        crate::operator::database_create(self, key)
    }

    /// Remove a database (DATABASE_DROP) — `administer`; `IN_USE` while a
    /// session is open on it.
    pub fn database_drop(
        &mut self,
        key: &str,
    ) -> Result<lattice_wire::operator::Dropped, ClientError> {
        crate::operator::database_drop(self, key)
    }

    /// Dry-run schema operations (`SCHEMA_PLAN`, SPEC-02 §12.33).
    pub fn schema_plan(
        &mut self,
        ops: Vec<lattice_schema::txn::SchemaOp>,
    ) -> Result<(Vec<lattice_wire::schema::PlanRow>, u64), ClientError> {
        let reply = crate::request::Request::SchemaPlan { ops }.send_with(self)?;
        crate::request::plan_of(&reply)
    }

    /// Read and decode the catalog (`SCHEMA_READ`, SPEC-02 §12.27, §12.32).
    pub fn schema_read(
        &mut self,
        at_epoch: Option<u64>,
    ) -> Result<crate::read::SchemaRead, ClientError> {
        crate::read::schema_read(self, at_epoch)
    }

    /// Read a node's blockers (`BLOCKERS`, SPEC-02 §12.32 c).
    pub fn blockers(&mut self, node: u32) -> Result<Vec<crate::read::Blocker>, ClientError> {
        crate::read::blockers(self, node)
    }

    /// Read a node's journal-derived history (`HISTORY`, SPEC-02 §12.32 c).
    pub fn history(
        &mut self,
        node: u32,
        range: Option<(u64, u64)>,
    ) -> Result<Vec<crate::read::HistoryEntry>, ClientError> {
        crate::read::history(self, node, range)
    }

    /// Open a single-attribute column cursor (`CURSOR_OPEN`).
    pub fn cursor_open(
        &mut self,
        open: &crate::read::ColumnCursorOpen,
    ) -> Result<crate::read::OpenedCursor, ClientError> {
        crate::read::cursor_open(self, open)
    }

    /// Open a key-aligned (`shared_key`) cursor (`CURSOR_OPEN`).
    pub fn shared_cursor_open(
        &mut self,
        open: &crate::read::SharedCursorOpen,
    ) -> Result<crate::read::OpenedCursor, ClientError> {
        crate::read::shared_cursor_open(self, open)
    }

    /// Fetch one page from an open cursor (`CURSOR_FETCH`).
    pub fn cursor_fetch(
        &mut self,
        cursor_id: u64,
        budget: crate::read::CursorSize,
    ) -> Result<crate::read::CursorPage, ClientError> {
        crate::read::cursor_fetch(self, cursor_id, budget)
    }

    /// Close an open cursor (`CURSOR_CLOSE`).
    pub fn cursor_close(&mut self, cursor_id: u64) -> Result<(), ClientError> {
        crate::read::cursor_close(self, cursor_id)
    }

    /// Subscribe to mutation events (`WATCH_SUB`).
    pub fn watch_sub(
        &mut self,
        kinds_mask: u64,
        min_epoch: Option<u64>,
        subtree: Option<u32>,
    ) -> Result<crate::read::WatchSub, ClientError> {
        crate::read::watch_sub(self, kinds_mask, min_epoch, subtree)
    }

    /// Unsubscribe from a watch (`WATCH_UNSUB`).
    pub fn watch_unsub(&mut self, watch_id: u64) -> Result<(), ClientError> {
        crate::read::watch_unsub(self, watch_id)
    }

    /// The secret CANCEL proves a right with.
    pub fn secret(&self) -> &[u8] {
        &self.secret
    }

    /// The token the session resumes by; empty when none was issued.
    pub fn token(&self) -> &[u8] {
        &self.token
    }

    /// Whether the client renews its grant by itself under the floor.
    pub fn set_auto_renew(&mut self, on: bool) {
        self.auto_renew = on;
    }

    /// Flow control by hand (§6): `remaining` is what the host may still
    /// send under the client's grant, as the session counts it — set it
    /// after a WINDOW_UPDATE sent outside the session — and `floor` the
    /// level under which the session renews by itself (READY's grant,
    /// halved, until said).
    pub fn set_credit(&mut self, remaining: u32, floor: u32) {
        self.credit = remaining;
        self.credit_floor = floor;
    }

    /// What the host may still send under the client's grant, as the
    /// session counts it.
    pub fn credit(&self) -> u32 {
        self.credit
    }

    /// The wire the session speaks on. What goes through it is the
    /// caller's own: a frame sent or read here is not a frame of the grant
    /// as the session counts it, and none of its events or notices are
    /// kept.
    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Whether a reply is waiting — one that came while nothing was asked
    /// ([`Session::poll`]); the next [`Session::reply`] answers with it.
    pub fn reply_waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Send now, read later: the request's id (pipelining).
    pub fn send(&mut self, frame_type: FrameType, map: &mut TlvMap) -> Result<u64, ClientError> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        map.request_id(id);
        send_frame(
            &mut self.transport,
            &Frame::new(frame_type, map.encode()),
            self.budget,
        )?;
        Ok(id)
    }

    /// A typed request ([`crate::Request`]) and the server's frame.
    pub fn call(&mut self, request: crate::request::Request) -> Result<Frame, ClientError> {
        request.send_with(self)
    }

    /// A typed read ([`crate::Read`]) and its answer, decoded.
    pub fn read(&mut self, read: crate::read::Read) -> Result<crate::read::Answer, ClientError> {
        read.send_with(self)
    }

    /// A request and its reply.
    pub fn request(
        &mut self,
        frame_type: FrameType,
        mut map: TlvMap,
    ) -> Result<Frame, ClientError> {
        self.send(frame_type, &mut map)?;
        self.reply()
    }

    /// A reply, or the server's refusal as the error.
    pub fn reply(&mut self) -> Result<Frame, ClientError> {
        let frame = self.reply_frame()?;
        if frame.frame_type == FrameType::Error {
            return Err(refused(&frame)?);
        }
        Ok(frame)
    }

    /// Frames until the next reply, as it came: EVENT and NOTICE are kept,
    /// the server's PING is answered at once — and an ERROR frame is
    /// returned, not made an error: for a caller that reads the refusal
    /// itself, its request id included. [`Session::reply`] is this with the
    /// refusal made the error.
    pub fn reply_frame(&mut self) -> Result<Frame, ClientError> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        loop {
            if let Some(frame) = self.take()? {
                return Ok(frame);
            }
        }
    }

    /// Read what arrives within `within` while nothing is asked: events and
    /// notices are kept, a PING is answered, a reply is held for the next
    /// `reply`. How many frames came is the answer — `0`: nothing arrived.
    ///
    /// A short `within` applies only while waiting for a frame to begin;
    /// once a frame's first byte arrives, it gets the full session budget
    /// (`read_frame_if_ready`, ED-97).
    pub fn poll(&mut self, within: Duration) -> Result<usize, ClientError> {
        let deadline = std::time::Instant::now() + within;
        let mut handled = 0;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(handled);
            }
            let Some(frame) =
                read_frame_if_ready(&mut self.transport, self.max_frame, left, self.budget)?
            else {
                return Ok(handled);
            };
            match self.handle_frame(frame)? {
                None => handled += 1,
                Some(reply) => {
                    self.pending.push_back(reply);
                    return Ok(handled);
                }
            }
        }
    }

    /// One frame, handled if it is not a reply.
    fn take(&mut self) -> Result<Option<Frame>, ClientError> {
        let frame = read_frame(&mut self.transport, self.max_frame, self.budget)?;
        self.handle_frame(frame)
    }

    fn handle_frame(&mut self, frame: Frame) -> Result<Option<Frame>, ClientError> {
        self.spent()?;
        match frame.frame_type {
            FrameType::Event => self.events.push(TlvMap::decode(&frame.payload)?),
            FrameType::Notice => self.notices.push(TlvMap::decode(&frame.payload)?),
            FrameType::Ping => {
                let nonce = TlvMap::decode(&frame.payload)?
                    .get_u64(c::NONCE)
                    .unwrap_or(0);
                let mut pong = TlvMap::new();
                pong.request_id(0);
                pong.put_u64(c::NONCE, nonce);
                send_frame(
                    &mut self.transport,
                    &Frame::new(FrameType::Pong, pong.encode()),
                    self.budget,
                )?;
            }
            _ => return Ok(Some(frame)),
        }
        Ok(None)
    }

    /// The EVENT payloads that came ahead of replies.
    pub fn events(&mut self) -> Vec<TlvMap> {
        std::mem::take(&mut self.events)
    }

    /// The NOTICE payloads that came ahead of replies.
    pub fn notices(&mut self) -> Vec<TlvMap> {
        std::mem::take(&mut self.notices)
    }

    /// A frame read is a frame of the grant spent; under the floor, the
    /// grant is renewed before the next one is read.
    fn spent(&mut self) -> Result<(), ClientError> {
        self.credit = self.credit.saturating_sub(1);
        if self.auto_renew && self.credit <= self.credit_floor {
            self.renew()?;
            self.credit = self.credit.saturating_add(self.grant_frames);
        }
        Ok(())
    }

    /// Renew the grant: frames, and bytes when READY granted them.
    pub fn renew(&mut self) -> Result<(), ClientError> {
        let mut map = TlvMap::new();
        map.request_id(0);
        map.put(c::CREDIT, self.grant_frames.to_le_bytes().to_vec());
        if self.grant_bytes > 0 {
            map.put_u64(c::CREDIT_BYTES, self.grant_bytes);
        }
        send_frame(
            &mut self.transport,
            &Frame::new(FrameType::WindowUpdate, map.encode()),
            self.budget,
        )
    }

    /// The server's keepalive asked by the client: PING, then its PONG.
    pub fn ping(&mut self) -> Result<u64, ClientError> {
        let nonce = self.next_request_id;
        let mut map = TlvMap::new();
        map.put_u64(c::NONCE, nonce);
        self.send(FrameType::Ping, &mut map)?;
        let pong = self.reply()?;
        if pong.frame_type != FrameType::Pong {
            return Err(ClientError::Unexpected {
                wanted: "PONG for a PING",
                got: format!("{:?}", pong.frame_type),
            });
        }
        if TlvMap::decode(&pong.payload)?.get_u64(c::NONCE) != Some(nonce) {
            return Err(ClientError::Unexpected {
                wanted: "the PING's nonce in the PONG",
                got: "another".into(),
            });
        }
        Ok(nonce)
    }

    /// End the session; no reply is owed.
    pub fn bye(self) -> Result<(), ClientError> {
        let mut map = TlvMap::new();
        map.request_id(self.next_request_id);
        let mut transport = self.transport;
        send_frame(
            &mut transport,
            &Frame::new(FrameType::Bye, map.encode()),
            self.budget,
        )
    }

    /// Cancel a request of this session on a connection of its own (§5,
    /// §12.32 h): named by id, the session named and proved by its secret.
    /// The CANCEL is the control connection's first frame; its ACK is read
    /// here. A CANCEL with another session's secret is never answered —
    /// the host closes the connection, and that end is the error.
    pub fn cancel(
        &self,
        control: &mut impl Transport,
        request_id: u64,
        budget: Duration,
    ) -> Result<(), ClientError> {
        let mut map = TlvMap::new();
        map.request_id(0);
        map.put_u64(c::SESSION_ID, self.session_id);
        map.put(c::SESSION_SECRET, self.secret.clone());
        map.put_u64(c::TARGET_REQUEST_ID, request_id);
        send_frame(
            control,
            &Frame::new(FrameType::Cancel, map.encode()),
            budget,
        )?;
        match read_frame(control, self.max_frame, budget)? {
            frame if frame.frame_type == FrameType::Ack => {
                let echoed = TlvMap::decode(&frame.payload)?.request_id_value();
                if echoed == Some(0) {
                    Ok(())
                } else {
                    Err(ClientError::Unexpected {
                        wanted: "the CANCEL's own ACK",
                        got: format!("an ACK of request {echoed:?}"),
                    })
                }
            }
            frame if frame.frame_type == FrameType::Error => Err(refused(&frame)?),
            frame => Err(ClientError::Unexpected {
                wanted: "the CANCEL's ACK",
                got: format!("{:?}", frame.frame_type),
            }),
        }
    }

    /// Cancel a request of this session on the session's own connection
    /// (§5): the target is answered first — `CANCELLED` — then the CANCEL
    /// itself, whose ACK waits for credit like any reply. The CANCEL's
    /// request id is the answer: the id its ACK echoes.
    pub fn cancel_here(&mut self, request_id: u64) -> Result<u64, ClientError> {
        let id = self.reserve_id();
        let mut map = TlvMap::new();
        map.request_id(id);
        map.put(c::SESSION_SECRET, self.secret.clone());
        map.put_u64(c::TARGET_REQUEST_ID, request_id);
        send_frame(
            &mut self.transport,
            &Frame::new(FrameType::Cancel, map.encode()),
            self.budget,
        )?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::scripted::Scripted;
    use lattice_wire::commands::codes;

    const BUDGET: Duration = Duration::from_secs(5);

    /// READY's payload: a session, its grant of 64 frames.
    fn ready() -> TlvMap {
        let mut ready = TlvMap::new();
        ready.put_u64(c::SESSION_ID, 7);
        ready.put(c::SESSION_SECRET, vec![9; 32]);
        ready.put(c::CREDIT, 64u32.to_le_bytes().to_vec());
        ready
    }

    /// A session over a script.
    fn session() -> Session<Scripted> {
        over(Scripted::default())
    }

    fn over(wire: Scripted) -> Session<Scripted> {
        Session::from_ready(
            wire,
            &ready(),
            &crate::handshake::own_params(),
            64 * 1024,
            BUDGET,
        )
        .expect("the session")
    }

    fn event() -> Frame {
        let mut map = TlvMap::new();
        map.put_u64(lattice_wire::watches::watch_tags::WATCH_ID, 1);
        Frame::new(FrameType::Event, map.encode())
    }

    /// A refusal is the frame for a caller that reads it itself — its
    /// request id included — and the error for one that calls `reply`.
    #[test]
    fn a_refusal_is_the_frame_or_the_error() {
        let mut error = TlvMap::new();
        error.request_id(41);
        error.put(c::ERROR_CODE, codes::NOT_FOUND.to_le_bytes().to_vec());
        error.put_str(c::ERROR_HINT, "no such node");
        error.put_str(c::ERROR_DETAIL, "node 9");
        let refused_frame = Frame::new(FrameType::Error, error.encode());

        let mut wire = Scripted::default();
        wire.push(&refused_frame);
        let mut s = over(wire);
        let frame = s.reply_frame().expect("the frame");
        assert_eq!(frame.frame_type, FrameType::Error);
        assert_eq!(
            TlvMap::decode(&frame.payload)
                .expect("TLV")
                .request_id_value(),
            Some(41)
        );

        let mut wire = Scripted::default();
        wire.push(&refused_frame);
        let mut s = over(wire);
        match s.reply().expect_err("the refusal") {
            ClientError::Refused { code, hint, detail } => {
                assert_eq!(code, codes::NOT_FOUND);
                assert_eq!(hint, "no such node");
                assert_eq!(detail, "node 9");
            }
            other => panic!("{other}"),
        }
    }

    /// The wire is the caller's: a frame sent through it goes out, and the
    /// session counts none of it.
    #[test]
    fn the_wire_is_the_callers() {
        let mut s = session();
        let before = s.credit();
        let frame = Frame::new(FrameType::Ping, TlvMap::new().encode());
        Transport::send(s.transport(), &frame.encode(), BUDGET).expect("sent");
        assert_eq!(s.transport().sent, vec![frame]);
        assert_eq!(s.credit(), before, "nothing of the grant was spent");
    }

    /// A reply that came while nothing was asked waits for the next reply.
    #[test]
    fn a_reply_that_came_unasked_waits() {
        let mut s = session();
        let mut pong = TlvMap::new();
        pong.request_id(3);
        pong.put_u64(c::NONCE, 3);
        s.transport()
            .push(&Frame::new(FrameType::Pong, pong.encode()));
        assert!(!s.reply_waiting());
        assert_eq!(s.poll(Duration::from_millis(10)).expect("poll"), 0);
        assert!(s.reply_waiting(), "a reply is held");
        assert_eq!(
            s.reply_frame().expect("the held reply").frame_type,
            FrameType::Pong
        );
        assert!(!s.reply_waiting());
    }

    /// The floor is the caller's, either way from READY's half: said lower,
    /// a frame read above it renews nothing; said higher, one frame read
    /// under it renews — with what was left, and the grant.
    #[test]
    fn the_floor_is_the_callers() {
        let mut s = session();
        s.set_credit(3, 0);
        assert_eq!(s.credit(), 3, "what the caller said was left");
        s.transport().push(&event());
        s.poll(Duration::from_millis(10)).expect("poll");
        assert!(
            s.transport().sent.is_empty(),
            "above the floor: nothing renewed"
        );
        assert_eq!(s.credit(), 2, "one frame spent");

        let mut s = session();
        s.set_credit(40, 39);
        s.transport().push(&event());
        s.poll(Duration::from_millis(10)).expect("poll");
        let renewed = s
            .transport()
            .sent
            .iter()
            .filter(|f| f.frame_type == FrameType::WindowUpdate)
            .count();
        assert_eq!(renewed, 1, "under the floor the caller set: renewed once");
        assert_eq!(s.credit(), 39 + 64, "what was left, and the grant");
        assert_eq!(s.events().len(), 1, "the event is kept");
    }

    /// Unsaid, the floor is READY's grant halved: a frame read well above
    /// it renews nothing.
    #[test]
    fn unsaid_the_floor_is_the_grants_half() {
        let mut s = session();
        s.transport().push(&event());
        s.poll(Duration::from_millis(10)).expect("poll");
        assert_eq!(s.credit(), 63);
        assert!(s.transport().sent.is_empty(), "nothing was renewed");
    }

    /// A CANCEL on a control connection names the session, proves the right
    /// with its secret and names its target; only its own ACK — echoing the
    /// id it was sent with — acknowledges it.
    #[test]
    fn a_cancel_on_a_control_connection_is_acknowledged_by_its_own_ack_only() {
        let session = session();
        let mut wire = Scripted::default();
        let mut ack = TlvMap::new();
        ack.request_id(0);
        wire.push(&Frame::new(FrameType::Ack, ack.encode()));
        session.cancel(&mut wire, 41, BUDGET).expect("acknowledged");
        let sent = &wire.sent;
        assert_eq!(sent.len(), 1, "the CANCEL is the connection's first frame");
        assert_eq!(sent[0].frame_type, FrameType::Cancel);
        let cancel = TlvMap::decode(&sent[0].payload).expect("TLV");
        assert_eq!(cancel.request_id_value(), Some(0));
        assert_eq!(cancel.get_u64(c::SESSION_ID), Some(7));
        assert_eq!(cancel.get(c::SESSION_SECRET), Some(&[9u8; 32][..]));
        assert_eq!(cancel.get_u64(c::TARGET_REQUEST_ID), Some(41));

        let mut wire = Scripted::default();
        let mut other = TlvMap::new();
        other.request_id(9);
        wire.push(&Frame::new(FrameType::Ack, other.encode()));
        assert!(matches!(
            session.cancel(&mut wire, 41, BUDGET),
            Err(ClientError::Unexpected {
                wanted: "the CANCEL's own ACK",
                ..
            })
        ));

        let mut wire = Scripted::default();
        let mut error = TlvMap::new();
        error.request_id(0);
        error.put(c::ERROR_CODE, codes::NOT_FOUND.to_le_bytes().to_vec());
        wire.push(&Frame::new(FrameType::Error, error.encode()));
        assert!(matches!(
            session.cancel(&mut wire, 41, BUDGET),
            Err(ClientError::Refused {
                code,
                ..
            }) if code == codes::NOT_FOUND
        ));
    }

    /// A CANCEL on the session's own connection carries the session's
    /// secret and the target, under an id of its own — one the session
    /// never hands out twice.
    #[test]
    fn a_cancel_on_the_session_has_an_id_of_its_own() {
        let mut s = session();
        let id = s.cancel_here(41).expect("sent");
        assert_eq!(id, 1, "the session's first request id");
        let sent = &s.transport().sent;
        let cancel = TlvMap::decode(&sent[0].payload).expect("TLV");
        assert_eq!(cancel.request_id_value(), Some(1));
        assert_eq!(cancel.get(c::SESSION_SECRET), Some(&[9u8; 32][..]));
        assert_eq!(cancel.get_u64(c::TARGET_REQUEST_ID), Some(41));
        assert!(
            cancel.get(c::SESSION_ID).is_none(),
            "the connection is the session's"
        );
        let next = s.cancel_here(42).expect("sent");
        assert_eq!(next, 2, "never the same id twice");
    }

    /// A peer that ended is an error, never silence — and what came before
    /// its end is kept.
    #[test]
    fn the_peers_end_is_an_error_and_what_came_before_it_is_kept() {
        let mut s = session();
        s.transport().close();
        assert!(matches!(
            s.poll(Duration::from_millis(10)),
            Err(ClientError::Eof)
        ));

        let mut s = session();
        s.transport().push(&event());
        s.transport().close();
        assert!(matches!(
            s.poll(Duration::from_millis(10)),
            Err(ClientError::Eof)
        ));
        assert_eq!(s.events().len(), 1);
    }
}
