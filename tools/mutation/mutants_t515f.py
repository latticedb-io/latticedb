"""T-515's last step (TASKS.md T-515): the Host's arms of the database lifecycle (SPEC-02 §12.54, §12.56 — DEC-44, DEC-54).

W, A — the wire codec: a `u32` is four bytes, a flag is 0 or 1, and each reply is read
    as it was written (`lattice-wire` unit tests).
G    — `IN_USE 0x031C` is the registry's number.
H    — the registry's refusals: each with its code and the embedded text; the absent
    entry; a database born owned; the count in a refusal.
S    — the Host's arms: served at once, under a clock; not under a session; what a
    refused drop leaves.
L    — the listener's arm: the kernel's gate, the frame's own fault, the session
    check, the database put back, the late connection, the stop.
C    — the client: the minor's guard, an ACK, the database named, the key sent.
"""
WL = ['cargo', 'test', '-p', 'lattice-wire', '--lib']
G = ['cargo', 'test', '-p', 'lattice-wire', '--test', 'registry_golden']
HR = ['cargo', 'test', '-p', 'latticedb', '--test', 'host_registry']
HS = ['cargo', 'test', '-p', 'latticedb', '--test', 'host_serve']
OB = ['cargo', 'test', '-p', 'latticedb', '--test', 'operator_block']
LIB = ['cargo', 'test', '-p', 'latticedb', '--test', 'serve']
CL = ['cargo', 'test', '-p', 'lattice-client', '--lib']

MUTANTS = [
    ('W01', 'crates/lattice-wire/src/operator.rs', '    t.put(tag, v.to_le_bytes().to_vec());', '    t.put(tag, u64::from(v).to_le_bytes().to_vec());', WL),
    ('W02', 'crates/lattice-wire/src/operator.rs', '        Some(&[1]) => Ok(true),', '        Some(_) => Ok(true),', WL),
    ('W03', 'crates/lattice-wire/src/operator.rs', '                (op::PRESENT, vec![u8::from(listed.present)]),', '                (op::PRESENT, vec![1]),', WL),
    ('W04', 'crates/lattice-wire/src/operator.rs', '                (op::LISTED_KEY, listed.key.as_bytes().to_vec()),', '                (op::PATH, listed.key.as_bytes().to_vec()),', WL),
    ('W05', 'crates/lattice-wire/src/operator.rs', '            present: need_flag(&one, op::PRESENT, "a listed database\'s present")?,', '            present: true,', WL),
    ('W06', 'crates/lattice-wire/src/operator.rs', '    t.put(op::PRESENT, vec![u8::from(status.present())]);', '    t.put(op::PRESENT, vec![1]);', WL),
    ('W07', 'crates/lattice-wire/src/operator.rs', '    if let Some(manifest) = &status.manifest {', '    if let Some(manifest) = status.manifest.as_ref().filter(|_| false) {', WL),
    ('W08', 'crates/lattice-wire/src/operator.rs', '        if let Some(tag) = said {', '        if let Some(tag) = said.filter(|_| false) {', WL),
    ('W09', 'crates/lattice-wire/src/operator.rs', '    if !need_flag(&t, op::DROPPED, "dropped")? {', '    if false {', WL),
    ('W10', 'crates/lattice-wire/src/operator.rs', '            journal_offset: need_u64(&t, op::JOURNAL_OFFSET, "journal_offset")?,', '            journal_offset: need_u64(&t, op::PARTS, "journal_offset")?,', WL),
    ('W11', 'crates/lattice-wire/src/operator.rs', '    put_u32(t, op::DATABASE_ID, created.database_id);', '    put_u32(t, op::DATABASE_ID, 0);', WL),
    ('W12', 'crates/lattice-wire/src/operator.rs', '    put_u32(t, op::DATABASE_ID, standing.database_id);', '    t.put(op::DATABASE_ID, u64::from(standing.database_id).to_le_bytes().to_vec());', WL),
    ('W13', 'crates/lattice-wire/src/operator.rs', '                (op::NODE, node.to_le_bytes().to_vec()),', '                (op::NODE, u64::from(*node).to_le_bytes().to_vec()),', WL),
    ('W14', 'crates/lattice-wire/src/operator.rs', '            key: need_string(&one, op::LISTED_KEY, "a listed database\'s key")?,', '            key: String::new(),', WL),
    ('A01', 'crates/lattice-wire/src/ack.rs', '    t.put(c::COUNT, appended.count.to_le_bytes().to_vec());', '    t.put(c::COUNT, u64::from(appended.count).to_le_bytes().to_vec());', WL),
    ('A02', 'crates/lattice-wire/src/ack.rs', '        .map(|node| node.to_le_bytes().to_vec())', '        .map(|node| u64::from(*node).to_le_bytes().to_vec())', WL),
    ('A03', 'crates/lattice-wire/src/ack.rs', '        (None, Some(_)) => return Err(malformed("`first_k` is missing beside `count`")),', '        (None, Some(_)) => return Ok(None),', WL),
    ('G01', 'crates/lattice-tx/src/error.rs', '    pub const IN_USE: u16 = 0x031C;', '    pub const IN_USE: u16 = 0x031D;', G),
    ('H01', 'crates/latticedb/src/host.rs', '            Self::InUse { .. } | Self::SessionsOpen { .. } => (codes::IN_USE, String::new()),', '            Self::InUse { .. } | Self::SessionsOpen { .. } => (codes::INTERNAL, String::new()),', HS),
    ('H02', 'crates/latticedb/src/host.rs', '                KernelError::name_hint("database", known.iter().cloned()),', '                String::new(),', HS),
    ('H03', 'crates/latticedb/src/host.rs', '                (codes::ALREADY_EXISTS, String::new())', '                (codes::NOT_FOUND, String::new())', HS),
    ('H04', 'crates/latticedb/src/host.rs', '            Self::InvalidKey { .. } => (codes::INVALID_KEY, String::new()),', '            Self::InvalidKey { .. } => (codes::INTERNAL, String::new()),', HS),
    ('H05', 'crates/latticedb/src/host.rs', '            if !path.exists() {', '            if false {', HR),
    ('H06', 'crates/latticedb/src/host.rs', '                    Scope::Administer,', '                    Scope::ReadSubtree,', HR),
    ('H07', 'crates/latticedb/src/host.rs', '                subject: subject.to_string(),', '                subject: HOST_SUBJECT.to_string(),', HR),
    ('H08', 'crates/latticedb/src/host.rs', '        self.create_database_with(key, options, Some(owner))', '        self.create_database_with(key, options, None)', HR),
    ('H09', 'crates/latticedb/src/host.rs', '                if *own {', '                if false {', HS),
    ('H10', 'crates/latticedb/src/host.rs', '                if *own {', '                if true {', HS),
    ('H11', 'crates/latticedb/src/host.rs', '        "1 session".into()', '        "one session".into()', HS),
    ('S01', 'crates/latticedb/src/host_serve.rs', '        if let Err(e) = self.serve(live, key) {', '        if let Err(e) = self.clocks.start(live, key, 0, self.tick_ms).map_err(|e| HostError::Kernel { key: key.into(), reason: e.to_string() }) {', HS),
    ('S02', 'crates/latticedb/src/host_serve.rs', '                    own: key == from,', '                    own: false,', HS),
    ('S03', 'crates/latticedb/src/host_serve.rs', '                present: database.present,', '                present: true,', HS),
    ('S04', 'crates/latticedb/src/host_serve.rs', '                path: database.path.display().to_string(),', '                path: String::new(),', HS),
    ('S05', 'crates/latticedb/src/host_serve.rs', '        let created = host.create_database_owned(key, &self.options, owner)?;', '        let created = host.create_database(key, &self.options)?;', HS),
    ('S06', 'crates/latticedb/src/host_serve.rs', '                let registered = served_here && host.resolve(key).is_ok();', '                let registered = served_here;', HS),
    ('S07', 'crates/latticedb/src/host_serve.rs', '                if registered && let Err(again) = self.serve(live, key) {', '                if true && let Err(again) = self.serve(live, key) {', HS),
    ('S08', 'crates/latticedb/src/host_serve.rs', '                journal_offset: manifest.journal_offset,', '                journal_offset: 0,', HS),
    ('S09', 'crates/latticedb/src/host_serve.rs', '                parts: manifest.parts.len() as u64,', '                parts: 0,', HS),
    ('S10', 'crates/latticedb/src/host_serve.rs', '            Ok(Retired::Closed) => {\n                self.clocks.stop(key);\n                true\n            }', '            Ok(Retired::Closed) => {\n                true\n            }', HS),
    ('S11', 'crates/latticedb/src/host_serve.rs', '        locked(&self.loops).insert(key.to_string(), (stop, thread));', '        let _ = (stop, thread);', HS),
    ('L01', 'crates/latticedb/src/serve.rs', '    let owner = kernel_authorize(&line.db, line.session, request_id, verb.name())?;', '    let owner = String::new();', HS),
    ('L02', 'crates/latticedb/src/serve.rs', '    if verb != LifecycleVerb::List\n        && let Err(refused) = name_of()\n    {', '    if false\n        && let Err(refused) = name_of()\n    {', OB),
    ('L03', 'crates/latticedb/src/serve.rs', '            codes::INTERNAL,\n            verb.name(),\n            "this listener was started without a Host\'s registry', '            codes::FORBIDDEN,\n            verb.name(),\n            "this listener was started without a Host\'s registry', OB),
    ('L04', 'crates/latticedb/src/serve.rs', '        .map_err(|_| KernelError::new(codes::INTERNAL, verb, "no reply"))?\n        .map_err(|p| error_of(&p))', '        .map_err(|_| KernelError::new(codes::INTERNAL, verb, "no reply"))?\n        .map_or_else(|p| Ok(error_of(&p).detail), Ok)', HS),
    ('L05', 'crates/latticedb/src/serve.rs', 'Some(state) => match kernel.authorize_admin(&state.subject, verb) {', 'Some(state) => match kernel.authorize_admin(&state.subject, verb).or_else(|_| -> Result<(), KernelError> { Ok(()) }) {', HS),
    ('L06', 'crates/latticedb/src/serve.rs', 'Some(state) => match kernel.authorize_admin(&state.subject, verb) {', 'Some(state) => match kernel.authorize_admin(&state.subject, "CHECKPOINT") {', HS),
    ('L07', 'crates/latticedb/src/serve.rs', '                if !sessions.is_empty() {', '                if false {', HS),
    ('L08', 'crates/latticedb/src/serve.rs', 'let held = u32::try_from(sessions.len()).unwrap_or(u32::MAX);', 'let held = u32::try_from(sessions.len() + 1).unwrap_or(u32::MAX);', HS),
    ('L09', 'crates/latticedb/src/serve.rs', '                exclusive(&self.databases).insert(key.into(), Arc::clone(&db));', '                let _ = &db;', HS),
    ('L10', 'crates/latticedb/src/serve.rs', '        db.retired.store(true, Ordering::SeqCst);', '        db.retired.store(false, Ordering::SeqCst);', LIB),
    ('L11', 'crates/latticedb/src/serve.rs', '            error_payload(0, codes::NOT_FOUND, "unknown database", &detail),', '            error_payload(0, codes::INTERNAL, "unknown database", &detail),', LIB),
    ('L12', 'crates/latticedb/src/serve.rs', '            if map.contains_key(&key) {', '            if false {', LIB),
    ('L13', 'crates/latticedb/src/serve.rs', '            if self.stopping.load(Ordering::SeqCst) {\n                return Err(ServeError::Kernel("the listener is stopping".into()));\n            }\n            if map.contains_key(&key) {', '            if false {\n                return Err(ServeError::Kernel("the listener is stopping".into()));\n            }\n            if map.contains_key(&key) {', LIB),
    ('L14', 'crates/latticedb/src/serve.rs', '            if self.stopping.load(Ordering::SeqCst) {\n                return Err(ServeError::Kernel("the listener is stopping".into()));\n            }\n            let Some(db) = map.remove(key) else {', '            if false {\n                return Err(ServeError::Kernel("the listener is stopping".into()));\n            }\n            let Some(db) = map.remove(key) else {', LIB),
    ('S12', 'crates/latticedb/src/host_serve.rs', '        let manifest = if path.join("MANIFEST").exists() {', '        let manifest = if true {', HS),
    ('L15', 'crates/latticedb/src/serve.rs', '        let db = self.database(database).ok_or_else(|| ServeError::Away {\n            database: database.into(),\n        })?;', '        let db = self.database(database).ok_or_else(|| ServeError::Kernel(database.into()))?;', LIB),
    ('L16', 'crates/latticedb/src/serve.rs', '            host.drop_database(listener, name_of()?, &line.db.key)', '            host.drop_database(listener, name_of()?, "")', HS),
    ('L17', 'crates/latticedb/src/serve.rs', '                lifecycle(shared, line, request_id, verb, key, max_frame)\n                    .unwrap_or_else(|e| Frame::new(FrameType::Error, error_from(request_id, &e)))', '                lifecycle(shared, line, request_id, verb, key, max_frame)\n                    .unwrap_or_else(|e| Frame::new(FrameType::Error, error_from(0, &e)))', OB),
    ('C01', 'crates/lattice-client/src/operator.rs', '    need_minor(session, "DATABASE_LIST")?;', '    let _ = need_minor(session, "DATABASE_LIST");', CL),
    ('C02', 'crates/lattice-client/src/operator.rs', '    acknowledged(&reply, "DATABASE_LIST\'s ACK")?;', '    let _ = &reply;', CL),
    ('C03', 'crates/lattice-client/src/operator.rs', '    of_the_database(&created.key, key, "DATABASE_CREATE\'s ACK")?;', '    let _ = (&created.key, key);', CL),
    ('C04', 'crates/lattice-client/src/operator.rs', '    map.put_str(op::KEY, key);', '    map.put_str(op::KEY, "");', CL),
]
