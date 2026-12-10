"""T-515 step 2 mutants (TASKS.md T-515): the operator block over the wire
(SPEC-02 §12.54–§12.55, DEC-44 and DEC-45).

S — `latticedb::serve`: STATUS says what the kernel holds and the session's
    own; CHECKPOINT and REINDEX ask the kernel's gate for the session's
    subject; the reports; ADVANCE_TIME on the write path; PARAMS' version;
    the ACKs' additive fields; the lifecycle frames refused by name.
K — `lattice_tx`: ADVANCE_TIME asks `administer`; `authorize_admin` journals a
    deny and nothing on an allow; `cursors_of` is the session's own.
H, C — the Host clock follows an operator's word (ED-91).
L — `lattice-client`: the minor's guard, the frames, the fields read.
W — `lattice_wire`: the codec, both halves.

Not mutated, and why:
  - STATUS's `checkpoint_failures` and `Txn::Open` beside the two that are:
    a failed checkpoint has no test that can induce it here, and the
    three-valued txn is read through its ends (Ended, None);
  - the kernel thread's answer to a session that is gone (`AUTH_FAILED`,
    "no session"): every session the tests open is alive when it asks.
"""
OB = ['cargo', 'test', '-p', 'latticedb', '--test', 'operator_block']
HS = ['cargo', 'test', '-p', 'latticedb', '--test', 'host_serve', 'an_operators']
KA = ['cargo', 'test', '-p', 'lattice-tx', '--test', 'kernel_authz']
CL = ['cargo', 'test', '-p', 'lattice-client', '--lib']
CW = ['cargo', 'test', '-p', 'lattice-wire', '--lib']
CK = ['cargo', 'test', '-p', 'latticedb', '--lib', 'clock']

MUTANTS = [
    ('S01', 'crates/latticedb/src/serve.rs', '        operator::Txn::Ended', '        operator::Txn::None', OB),
    ('S02', 'crates/latticedb/src/serve.rs', '            cursors_open: u32::try_from(kernel.cursors_of(session)).unwrap_or(u32::MAX),', '            cursors_open: 0,', OB),
    ('S03', 'crates/latticedb/src/serve.rs', '            index_hits: stats.from_index,', '            index_hits: stats.by_scan,', OB),
    ('S04', 'crates/latticedb/src/serve.rs', '            logical_us: kernel.logical_us(),', '            logical_us: 0,', OB),
    ('S05', 'crates/latticedb/src/serve.rs', '            journal_bytes_since_checkpoint: kernel.journal_bytes_since_checkpoint(),', '            journal_bytes_since_checkpoint: 0,', OB),
    ('S06', 'crates/latticedb/src/serve.rs', '            auto_checkpoints,', '            auto_checkpoints: 0,', OB),
    ('S07', 'crates/latticedb/src/serve.rs', '            schema_epoch: kernel.state().schema.catalog.schema_epoch,', '            schema_epoch: 0,', OB),
    ('S08', 'crates/latticedb/src/serve.rs', '            database_id: kernel.database_id(),', '            database_id: 0,', OB),
    ('S09', 'crates/latticedb/src/serve.rs', '            last_lsn: kernel.last_lsn(),', '            last_lsn: 0,', OB),
    ('S10', 'crates/latticedb/src/serve.rs', '            generation: manifest.generation,', '            generation: 0,', OB),
    ('S11', 'crates/latticedb/src/serve.rs', '            snapshot_id: manifest.snapshot_id,', '            snapshot_id: 0,', OB),
    ('S12', 'crates/latticedb/src/serve.rs', '                    OperatorVerb::Status => Ok(status_standing(&kernel, session)),', '                    OperatorVerb::Status => Ok(status_standing(&kernel, 0)),', OB),
    ('S13', 'crates/latticedb/src/serve.rs', '                        .authorize_admin(&subject, "CHECKPOINT")', '                        .authorize_admin(&Subject::trusted("checkpoint"), "CHECKPOINT")', OB),
    ('S14', 'crates/latticedb/src/serve.rs', '                        .authorize_admin(&subject, "REINDEX")', '                        .authorize_admin(&Subject::trusted("reindex"), "REINDEX")', OB),
    ('S15', 'crates/latticedb/src/serve.rs', '                                    generation: report.generation,', '                                    generation: 0,', OB),
    ('S16', 'crates/latticedb/src/serve.rs', '                                    parts: report.parts as u64,', '                                    parts: 0,', OB),
    ('S17', 'crates/latticedb/src/serve.rs', '                                    cells: report.cells,', '                                    cells: 0,', OB),
    ('S18', 'crates/latticedb/src/serve.rs', '                                    created_lsn: report.created_lsn,', '                                    created_lsn: 0,', OB),
    ('S19', 'crates/latticedb/src/serve.rs', '                                    views: indices.views().len() as u64,', '                                    views: 0,', OB),
    ('S20', 'crates/latticedb/src/serve.rs', '                                    rebuilds: indices.rebuilds(),', '                                    rebuilds: 0,', OB),
    ('S21', 'crates/latticedb/src/serve.rs', '        FrameType::AdvanceTime => Command::AdvanceTime {\n            to_us: t\n                .get_u64(op::TO_US)\n                .ok_or_else(|| invalid("ADVANCE_TIME", "to_us (u64, µs)"))?,\n        },', '        FrameType::AdvanceTime => Command::AdvanceTime {\n            to_us: t\n                .get_u64(op::KEY)\n                .ok_or_else(|| invalid("ADVANCE_TIME", "to_us (u64, µs)"))?,\n        },', OB),
    ('S22', 'crates/latticedb/src/serve.rs', '            | FrameType::SchemaTxn\n            | FrameType::AdvanceTime', '            | FrameType::SchemaTxn', OB),
    ('S23', 'crates/latticedb/src/serve.rs', '    params.put_str(op::SERVER_VERSION, env!("CARGO_PKG_VERSION"));', '    params.put_str(op::SERVER_VERSION, "");', OB),
    ('S24', 'crates/latticedb/src/serve.rs', '                    first_k: *first_k,', '                    first_k: 0,', OB),
    ('S25', 'crates/latticedb/src/serve.rs', '                    count: *count,', '                    count: 0,', OB),
    ('S26', 'crates/latticedb/src/serve.rs', '                    from: from.as_str().to_string(),', '                    from: String::new(),', OB),
    ('S27', 'crates/latticedb/src/serve.rs', '                    spawned: spawned.iter().map(|node| node.0).collect(),', '                    spawned: Vec::new(),', OB),
    ('S28', 'crates/latticedb/src/serve.rs', '                    cancelled: cancelled\n                        .iter()\n                        .map(|(node, transition)| (node.0, transition.as_str().to_string()))\n                        .collect(),', '                    cancelled: cancelled\n                        .iter()\n                        .map(|(node, _)| (node.0, String::new()))\n                        .collect(),', OB),
    ('S29', 'crates/latticedb/src/serve.rs', '                to_us: *to_us,', '                to_us: 0,', OB),
    ('S30', 'crates/latticedb/src/serve.rs', '                fired: fired\n                    .iter()\n                    .map(|(node, transition)| (node.0, transition.as_str().to_string()))', '                fired: fired\n                    .iter()\n                    .map(|(node, _)| (node.0, String::new()))', OB),
    ('S31', 'crates/latticedb/src/serve.rs', '                    "not served over the wire by this listener yet",', '                    "served",', OB),
    ('S32', 'crates/latticedb/src/serve.rs', '            | FrameType::DatabaseDrop => Frame::new(\n                FrameType::Error,', '            | FrameType::DatabaseDrop => Frame::new(\n                FrameType::Ack,', OB),
    ('S33', 'crates/latticedb/src/serve.rs', '                    FrameType::Checkpoint => OperatorVerb::Checkpoint,', '                    FrameType::Checkpoint => OperatorVerb::Status,', OB),
    ('S34', 'crates/latticedb/src/serve.rs', '                    FrameType::Reindex => OperatorVerb::Reindex,', '                    FrameType::Reindex => OperatorVerb::Status,', OB),
    ('K01', 'crates/lattice-tx/src/state.rs', '        if to_us <= now {', '        if to_us < now {', KA),
    ('K02', 'crates/lattice-tx/src/state.rs', '                let verdict = check(\n                    &auth,\n                    subject,\n                    &mut checked,\n                    S::Administer,\n                    Resource::Database,', '                let verdict = check(\n                    &auth,\n                    subject,\n                    &mut checked,\n                    S::ReadSubtree,\n                    Resource::Database,', KA),
    ('K03', 'crates/lattice-tx/src/state.rs', '                let verdict = check(\n                    &auth,\n                    subject,\n                    &mut checked,\n                    S::Administer,\n                    Resource::Database,\n                );\n                (checked, verdict)', '                let verdict = check(\n                    &auth,\n                    subject,\n                    &mut checked,\n                    S::Administer,\n                    Resource::Database,\n                );\n                (checked, Ok(()))', KA),
    ('K04', 'crates/lattice-tx/src/kernel.rs', '                    scopes: vec!["administer"],\n                    targets: vec![crate::authz::Resource::Database.describe()],\n                },\n                Some("administer"),\n            );\n            self.commit_unit(vec![record])', '                    scopes: vec!["administer"],\n                    targets: vec![crate::authz::Resource::Database.describe()],\n                },\n                Some("administer"),\n            );\n            self.commit_unit(Vec::new())', KA),
    ('K05', 'crates/lattice-tx/src/kernel.rs', '            RequiredScope::Administer,', '            RequiredScope::InvokeAction,', KA),
    ('K06', 'crates/lattice-tx/src/kernel.rs', '                    scopes: vec!["administer"],\n                    targets: vec![crate::authz::Resource::Database.describe()],\n                },\n                Some("administer"),\n            );\n            self.commit_unit(vec![record])\n                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;\n            return Err(err);', '                    scopes: vec!["administer"],\n                    targets: vec![crate::authz::Resource::Database.describe()],\n                },\n                Some("administer"),\n            );\n            self.commit_unit(vec![record])\n                .map_err(|e| KernelError::new(codes::INTERNAL, "", e.to_string()))?;\n            return Ok(());', KA),
    ('K07', 'crates/lattice-tx/src/kernel.rs', '            .filter(|cursor| cursor.session == session)', '            .filter(|_cursor| true)', KA),
    ('K08', 'crates/lattice-tx/src/kernel.rs', '            .filter(|cursor| cursor.session == session)', '            .filter(|cursor| cursor.session != session)', KA),
    ('H01', 'crates/latticedb/src/host_serve.rs', '                    clock.re_anchor(now_us);', '                    break;', HS),
    ('H02', 'crates/latticedb/src/host_serve.rs', '                    clock.re_anchor(now_us);', '                    clock.re_anchor(now_us.saturating_sub(1_000_000));', HS),
    ('H03', 'crates/latticedb/src/serve.rs', '                    if e.code == codes::NOT_MONOTONE {', '                    if false {', HS),
    ('H04', 'crates/latticedb/src/serve.rs', '                            now_us: kernel.logical_us(),', '                            now_us: 0,', HS),
    ('C01', 'crates/latticedb/src/clock.rs', '        self.start_us = logical_us;', '        self.start_us = 0;', CK),
    ('C02', 'crates/latticedb/src/clock.rs', '        self.next_due = self.interval;', '        self.next_due = Duration::ZERO;', CK),
    ('C03', 'crates/latticedb/src/clock.rs', '        self.origin = Instant::now();', '        self.origin = self.origin;', CK),
    ('L01', 'crates/lattice-client/src/operator.rs', '    if host >= lattice_wire::handshake::WIRE_PROTOCOL_MINOR {', '    if host >= 0 {', CL),
    ('L02', 'crates/lattice-client/src/operator.rs', '        need: lattice_wire::handshake::WIRE_PROTOCOL_MINOR,', '        need: 0,', CL),
    ('L03', 'crates/lattice-client/src/operator.rs', '        need_minor(session, self.name())?;', '        if false {\n            need_minor(session, self.name())?;\n        }', CL),
    ('L04', 'crates/lattice-client/src/operator.rs', '        let reply = session.request(self.frame_type(), TlvMap::new())?;', '        let reply = session.request(FrameType::Ping, TlvMap::new())?;', CL),
    ('L05', 'crates/lattice-client/src/request.rs', '        if let Request::AdvanceTime { .. } = self {', '        if false {', CL),
    ('L06', 'crates/lattice-client/src/request.rs', '                map.put_u64(op::TO_US, to_us);', '                map.put_u64(op::TO_US, 0);', CL),
    ('L07', 'crates/lattice-client/src/request.rs', '        appended: ack::decode_appended(&t)?,', '        appended: None,', CL),
    ('L08', 'crates/lattice-client/src/request.rs', '        acted: ack::decode_acted(&t)?,', '        acted: None,', CL),
    ('L09', 'crates/lattice-client/src/request.rs', '                fired: lattice_wire::operator::decode_fired(&t)?,', '                fired: Vec::new(),', CL),
    ('L10', 'crates/lattice-client/src/request.rs', '        advanced: match t.get_u64(op::TO_US) {', '        advanced: match t.get_u64(op::KEY) {', CL),
    ('L11', 'crates/lattice-client/src/handshake.rs', '            server_version: t.get_str(op::SERVER_VERSION).map(str::to_string),', '            server_version: None,', CL),
    ('L12', 'crates/lattice-client/src/handshake.rs', '        self.protocol_version as u16', '        (self.protocol_version >> 16) as u16', CL),
    ('W01', 'crates/lattice-wire/src/operator.rs', '    t.put_u64(op::GENERATION, standing.generation);\n    t.put_u64(op::SNAPSHOT_ID, standing.snapshot_id);', '    t.put_u64(op::GENERATION, standing.snapshot_id);\n    t.put_u64(op::SNAPSHOT_ID, standing.generation);', CW),
    ('W02', 'crates/lattice-wire/src/operator.rs', '    t.put_u64(op::LOGICAL_US, standing.logical_us);', '    t.put_u64(op::LOGICAL_US, 0);', CW),
    ('W03', 'crates/lattice-wire/src/operator.rs', 'pub fn decode_standing(payload: &[u8]) -> Result<Standing, CommandError> {\n    let t = TlvMap::decode(payload)\n        .map_err(|e| malformed("STATUS", format!("the payload does not decode as TLV: {e}")))?;\n    Ok(Standing {\n        database_id: need_u32(&t, op::DATABASE_ID, "database_id")?,\n        generation: need_u64(&t, op::GENERATION, "generation")?,\n        snapshot_id: need_u64(&t, op::SNAPSHOT_ID, "snapshot_id")?,\n        schema_epoch: need_u64(&t, op::SCHEMA_EPOCH, "schema_epoch")?,', 'pub fn decode_standing(payload: &[u8]) -> Result<Standing, CommandError> {\n    let t = TlvMap::decode(payload)\n        .map_err(|e| malformed("STATUS", format!("the payload does not decode as TLV: {e}")))?;\n    Ok(Standing {\n        database_id: need_u32(&t, op::DATABASE_ID, "database_id")?,\n        generation: need_u64(&t, op::SNAPSHOT_ID, "generation")?,\n        snapshot_id: need_u64(&t, op::SNAPSHOT_ID, "snapshot_id")?,\n        schema_epoch: need_u64(&t, op::SCHEMA_EPOCH, "schema_epoch")?,', CW),
    ('W04', 'crates/lattice-wire/src/ack.rs', '    t.put_u64(c::FIRST_K, appended.first_k);', '    t.put_u64(c::FIRST_K, 0);', CW),
    ('W05', 'crates/lattice-wire/src/ack.rs', '            one.put_str(c::REASON, reason);', '            one.put_str(c::REASON, "");', CW),
]
