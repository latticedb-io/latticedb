"""T-515 step 4 mutants (TASKS.md T-515): the embedded tool against the wire,
field for field (SPEC-02 §12.55, "Tests").

T — `latticedb-cli`: what the tool prints for each field the parity test
    reads back through `lattice-client` — the graph by its key (ED-92), a
    node's epoch, the kind's number, a cell's LSN, a vector's count, the
    standing's fields, the reports, the ACKs of the writes.
K — the fix of ED-93: the view names every vector its spans refer to.
"""
PW = ['cargo', 'test', '-p', 'latticedb-cli', '--test', 'wire_parity']
RS = ['cargo', 'test', '-p', 'latticedb', '--test', 'reads']

MUTANTS = [
    ('T01', 'cli/src/read.rs', '            nullable(view.graph.as_ref().map(|k| k.as_str().to_string())),', '            Json::from(n.graph),', PW),
    ('T02', 'cli/src/read.rs', '                nullable(view.graphs.get(&n.graph).map(|k| k.as_str().to_string())).into(),', '                n.graph.into(),', PW),
    ('T03', 'cli/src/read.rs', '        ("epoch", Json::from(n.epoch)),', '        ("epoch", Json::from(0)),', PW),
    ('T04', 'cli/src/read.rs', '                n.epoch.into(),', '                0u64.into(),', PW),
    ('T05', 'cli/src/read.rs', '                e.kind.into(),', '                0u8.into(),', PW),
    ('T06', 'cli/src/read.rs', '                ("lsn", cell.map_or(Json::Null, |c| Json::from(c.lsn))),', '                ("lsn", Json::Null),', PW),
    ('T07', 'cli/src/read.rs', '                    ("count", Json::from(s.count)),', '                    ("count", Json::from(0u64)),', PW),
    ('T08', 'cli/src/read.rs', '                row.lsn.into(),', '                0u64.into(),', PW),
    ('T09', 'cli/src/read.rs', '                                "lsn": aligned.lsn,', '                                "lsn": 0,', PW),
    ('T10', 'cli/src/ops.rs', '        ("schema_epoch", Json::from(schema_epoch)),', '        ("schema_epoch", Json::from(0u64)),', PW),
    ('T11', 'cli/src/ops.rs', '        ("logical_us", Json::from(kernel.logical_us())),', '        ("logical_us", Json::from(0)),', PW),
    ('T12', 'cli/src/ops.rs', '        ("cursors_open", Json::from(cursors)),', '        ("cursors_open", Json::from(1usize)),', PW),
    ('T13', 'cli/src/ops.rs', '                ("cells", Json::from(report.cells)),', '                ("cells", Json::from(0u64)),', PW),
    ('T14', 'cli/src/ops.rs', '                ("views", Json::from(indices.views().len())),', '                ("views", Json::from(0usize)),', PW),
    ('T15', 'cli/src/write.rs', '            ("first_k", Json::from(*first_k)),', '            ("first_k", Json::from(0u64)),', PW),
    ('T16', 'cli/src/write.rs', '                Json::Array(spawned.iter().map(|n| Json::from(n.0)).collect()),', '                Json::Array(Vec::new()),', PW),
    ('T17', 'cli/src/write.rs', '            ("cancelled", Json::from(cancelled.len())),', '            ("cancelled", Json::from(0usize)),', PW),
    ('T18', 'cli/src/write.rs', '            ("fired", Json::from(fired.len())),', '            ("fired", Json::from(0usize)),', PW),
    ('K01', 'crates/lattice-tx/src/read.rs', '    for attr in counts\n        .keys()\n        .map(|(_, attr)| *attr)\n        .collect::<BTreeSet<_>>()\n    {', '    for attr in BTreeSet::new()\n    {', RS),
    ('K02', 'crates/lattice-wire/src/arrow.rs', '        let key = view.vector_attrs.get(attr).ok_or(PayloadError::Frame(', '        let key = view.attributes.get(attr).map(|(key, _)| key).ok_or(PayloadError::Frame(', RS),
]
