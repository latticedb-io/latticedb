"""T-509 mutants: the evidence recorder (tests/src/evidence.rs)."""
L = ["cargo", "test", "-p", "latticedb-tests", "--lib"]
EV = "tests/src/evidence.rs"
MUTANTS = [
    ("E01", EV, '    command.env("NO_COLOR", "1");\n', "", L),
    ("E02", EV, "        *next += 1;\n", "        *next += 2;\n", L),
    ("E03", EV, "        start: SystemTime::now(),\n", "        start: UNIX_EPOCH,\n", L),
    ("E04", EV, "            pending.pid = Some(pid);\n", "            pending.pid = None;\n", L),
    ("E05", EV, '''    bytes.iter().filter(|b| **b == b'\\n').count()''', "    bytes.len()", L),
    ("E06", EV, '            Self::Pipe => "pipe",\n', '            Self::Pipe => "test",\n', L),
    ("E09", EV, "            end(pending, status.as_ref(), &[], drained, Source::Test);\n", "            end(pending, status.as_ref(), &[], drained, Source::Pipe);\n", L),
    ("E10", EV, "            end(pending, status.as_ref(), &[], drained, Source::Test);\n", "            end(pending, status.as_ref(), drained, &[], Source::Test);\n", L),
    ("E12", EV, "    let z = days as i64 + 719_468;\n", "    let z = days as i64 + 719_467;\n", L),
    ("E13", EV, "    u128::from(secs) * 1_000_000_000 + u128::from(nanos)\n", "    u128::from(secs) * 1_000_000_000 + u128::from(nanos) * 2\n", L),
    ("E16", EV, "    command.args(argv.iter().skip(1));\n", "    command.args(argv.iter().skip(2));\n", L),
    ("E18", EV, "        start: SystemTime::now(),\n        pid: None,\n", "        start: SystemTime::now(),\n        pid: Some(1),\n", L),
    ("E19", EV, '        "app_log_source": source.name(),\n', '        "app_log_source": "none",\n', L),
    ("E20", EV, '        "app_log_complete": source.complete(),\n', '        "app_log_complete": true,\n', L),
]
