//! T-407 — the audit export (SPEC-02 §12.28, §12.42; DEC-42; ARCHITECTURE
//! §12.1): the `security` channel's events of a JSON log as one file. Its
//! form is pinned by a literal golden; the import verifies count and digest
//! (against a digest this file computes on its own); every damage and every
//! secret-named field is refused by name; a real log — the subscriber's own
//! lines — exports.

use lattice_wire::auth::{AuthEngine, AuthMethod, PolicyRule, PolicyTable, TlsState};
use latticedb::audit::{self, AUDIT_CHANNEL, AUDIT_FORMAT, AuditError, SECRET_FIELDS};
use latticedb::logging::{LogDest, LogFormat, LoggingConfig, Rotation};
use serde_json::Value;
use std::fs;
use std::time::{Duration, Instant};

/// A scratch directory (TASKS.md T-525): never a name that exists,
/// removed when the test that owns it passes, kept when it fails.
fn tmpdir(name: &str) -> latticedb_tests::scratch::Scratch {
    latticedb_tests::scratch::Scratch::new(&format!("audit-{name}"))
}

/// Seven lines of a Host log as the subscriber writes them (JSON, the event
/// flattened): one kernel line, four `security` events, a session line, one
/// more `security` event.
const LOG: &str = r#"{"timestamp":"2026-12-03T20:59:36.100000000Z","level":"INFO","target":"latticedb::kernel","event":"kernel.opened","database_id":1,"message":"kernel.opened"}
{"timestamp":"2026-12-03T20:59:36.200000000Z","level":"WARN","target":"latticedb::security","event":"security.auth_failed","source":"10.9.9.9:5","method":"scram_sha_256","consecutive_failures":1,"message":"security.auth_failed"}
{"timestamp":"2026-12-03T20:59:36.300000000Z","level":"WARN","target":"latticedb::security","event":"security.auth_failed","source":"10.9.9.9:5","method":"scram_sha_256","consecutive_failures":2,"message":"security.auth_failed"}
{"timestamp":"2026-12-03T20:59:36.400000000Z","level":"WARN","target":"latticedb::security","event":"security.cooldown_active","source":"10.9.9.9:5","message":"security.cooldown_active"}
{"timestamp":"2026-12-03T20:59:37.000000000Z","level":"INFO","target":"latticedb::session","event":"session.opened","session":7,"message":"session.opened"}
{"timestamp":"2026-12-03T20:59:38.500000000Z","level":"INFO","target":"latticedb::security","event":"security.auth_succeeded","source":"10.9.9.9:6","subject":"alice","method":"scram_sha_256_plus","message":"security.auth_succeeded"}
{"timestamp":"2026-12-03T20:59:39.000000000Z","level":"INFO","target":"latticedb::security","event":"security.subject_created","subject":"bob","path":"/data/latticedb/auth/secrets.toml","message":"security.subject_created"}
"#;

const FIRST: &str = "2026-12-03T20:59:36.200000000Z";
const LAST: &str = "2026-12-03T20:59:39.000000000Z";

/// The export of `LOG`: its header line and its five records — byte for
/// byte, the form pinned (§12.42).
const GOLDEN_HEAD: &str = r#"{"channel":"latticedb::security","digest":"sha256:9216ac6844c5c689a5a13ffde1742dfc8763b001d64454869bcffa57551c80cf","first":"2026-12-03T20:59:36.200000000Z","format":"latticedb.audit","last":"2026-12-03T20:59:39.000000000Z","records":5,"version":1}"#;

const RECORDS: [&str; 5] = [
    r#"{"consecutive_failures":1,"event":"security.auth_failed","level":"WARN","method":"scram_sha_256","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.200000000Z"}"#,
    r#"{"consecutive_failures":2,"event":"security.auth_failed","level":"WARN","method":"scram_sha_256","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.300000000Z"}"#,
    r#"{"event":"security.cooldown_active","level":"WARN","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.400000000Z"}"#,
    r#"{"event":"security.auth_succeeded","level":"INFO","method":"scram_sha_256_plus","source":"10.9.9.9:6","subject":"alice","timestamp":"2026-12-03T20:59:38.500000000Z"}"#,
    r#"{"event":"security.subject_created","level":"INFO","path":"/data/latticedb/auth/secrets.toml","subject":"bob","timestamp":"2026-12-03T20:59:39.000000000Z"}"#,
];

// ---- helpers: everything below is built here, on its own ------------------

fn export_lines(lines: &[String]) -> Result<audit::AuditExport, AuditError> {
    audit::export(
        lines.iter().enumerate().map(|(at, text)| {
            Ok((at + 1, text.clone())) as Result<(usize, String), std::io::Error>
        }),
        "latticedb.log",
    )
}

fn export_one(line: &str) -> Result<audit::AuditExport, AuditError> {
    export_lines(std::slice::from_ref(&line.to_string()))
}

fn export_of(log: &str) -> audit::AuditExport {
    export_lines(&log.lines().map(String::from).collect::<Vec<_>>()).expect("the log exports")
}

/// The digest of an export's records — computed here.
fn digest(records: &[&str]) -> String {
    let mut bytes = Vec::new();
    for record in records {
        bytes.extend_from_slice(record.as_bytes());
        bytes.push(b'\n');
    }
    let mut hex = String::new();
    for byte in lattice_wire::crypto::sha256(&bytes) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("sha256:{hex}")
}

fn as_refs(records: &[String]) -> Vec<&str> {
    records.iter().map(String::as_str).collect()
}

fn timestamp(record: &str) -> String {
    serde_json::from_str::<Value>(record).expect("a record")["timestamp"]
        .as_str()
        .expect("a timestamp")
        .to_string()
}

/// The header line of an export holding `records` — built here.
fn header(records: &[&str]) -> String {
    serde_json::to_string(&serde_json::json!({
        "channel": AUDIT_CHANNEL,
        "digest": digest(records),
        "first": records.first().map(|record| timestamp(record)),
        "last": records.last().map(|record| timestamp(record)),
        "format": AUDIT_FORMAT,
        "records": records.len(),
        "version": 1,
    }))
    .expect("the header serializes")
}

fn file_of(header: &str, records: &[&str]) -> String {
    let mut text = format!("{header}\n");
    for record in records {
        text.push_str(record);
        text.push('\n');
    }
    text
}

/// An export file of `records` with the header they honestly make.
fn resealed(records: &[String]) -> String {
    file_of(&header(&as_refs(records)), &as_refs(records))
}

/// The header with one fact gone.
fn without_fact(head: &str, key: &str) -> String {
    let Value::Object(mut fields) = serde_json::from_str::<Value>(head).expect("the header") else {
        panic!("the header is an object")
    };
    assert!(fields.remove(key).is_some(), "{key} was there");
    serde_json::to_string(&Value::Object(fields)).expect("serializes")
}

fn golden() -> String {
    format!("{GOLDEN_HEAD}\n{}\n", RECORDS.join("\n"))
}

// ---- the form --------------------------------------------------------------

/// §12.42: the export of `LOG`, byte for byte — and the test's own header
/// and digest are the module's.
#[test]
fn the_export_form_is_pinned_by_a_golden() {
    let exported = export_of(LOG);
    assert_eq!(
        exported.text().expect("text"),
        golden(),
        "the file, byte for byte"
    );
    assert_eq!(exported.records(), RECORDS);
    assert_eq!(
        (exported.lines, exported.skipped, exported.records().len()),
        (7, 2, 5),
        "seven lines read, two other channels' passed over, five records"
    );
    let read = audit::import(&golden()).expect("the golden reads back");
    assert_eq!(read.records, RECORDS);
    assert_eq!(
        (read.header.records, read.header.digest.as_str()),
        (5, digest(&RECORDS).as_str())
    );
    assert_eq!(
        (read.header.first.as_deref(), read.header.last.as_deref()),
        (Some(FIRST), Some(LAST))
    );
    assert_eq!(read.header.to_line().expect("line"), header(&RECORDS));
    assert_eq!(read.header.to_line().expect("line"), GOLDEN_HEAD);
}

/// A record is the event — its time, level, name and named fields with their
/// values as the log wrote them — and never the log line's `target` or
/// `message`; its keys are sorted whatever order the log wrote them in.
#[test]
fn a_record_is_the_event_and_never_the_line_s_clutter() {
    let security_lines = LOG
        .lines()
        .filter(|line| line.contains("\"target\":\"latticedb::security\""))
        .collect::<Vec<&str>>();
    assert_eq!(security_lines.len(), RECORDS.len());
    for (record, log_line) in RECORDS.iter().zip(security_lines) {
        let Value::Object(written) = serde_json::from_str::<Value>(log_line).expect("a log line")
        else {
            panic!("a log line is an object")
        };
        let value: Value = serde_json::from_str(record).expect("a record");
        assert!(
            !record.contains("\"target\"") && !record.contains("\"message\""),
            "{record}"
        );
        assert!(
            !record.contains(' '),
            "no whitespace, not even in a value: {record}"
        );
        for (name, meant) in value.as_object().expect("a record is an object") {
            if name == "target" || name == "message" {
                continue;
            }
            assert_eq!(Some(meant), written.get(name), "{name} as the log wrote it");
        }
        assert_eq!(value.as_object().expect("object").len(), written.len() - 2);
        let names: Vec<&String> = value.as_object().expect("object").keys().collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "keys sorted");
    }
    // The canonical form sorts its own keys whatever the JSON library does;
    // this build's serde_json iterates a map sorted (no `preserve_order`), so
    // that is said here once — a build that changes it changes this line.
    assert_eq!(
        serde_json::to_string(&serde_json::json!({"b": 1, "a": 2})).expect("serializes"),
        r#"{"a":2,"b":1}"#
    );
    // The order of the log's keys is not the export's business.
    let forward = LOG.lines().nth(1).expect("a log line");
    let Value::Object(fields) = serde_json::from_str::<Value>(forward).expect("JSON") else {
        panic!("a log line is an object")
    };
    let mut names: Vec<&String> = fields.keys().collect();
    names.sort_by(|a, b| b.cmp(a));
    let backward = format!(
        "{{{}}}",
        names
            .iter()
            .map(|name| {
                format!(
                    "{}:{}",
                    serde_json::to_string(name).expect("key"),
                    serde_json::to_string(&fields[*name]).expect("value")
                )
            })
            .collect::<Vec<String>>()
            .join(",")
    );
    assert_ne!(forward, backward);
    let records = |line: &str| export_one(line).expect("exports").records().to_vec();
    assert_eq!(records(forward), records(&backward));
    assert_eq!(records(&backward)[0], RECORDS[0]);
}

// ---- the import ------------------------------------------------------------

/// The import verifies the count, the digest, the form of every line, the
/// bounds — and names what failed. The files are built here, their digests
/// computed here.
#[test]
fn import_verifies_count_digest_form_and_bounds() {
    let (head, records) = {
        let text = golden();
        let mut lines = text.lines();
        (
            lines.next().expect("the header").to_string(),
            lines.map(str::to_string).collect::<Vec<_>>(),
        )
    };
    let refs = as_refs(&records);
    assert_eq!(head, header(&refs));
    let read = audit::import(&file_of(&head, &refs)).expect("whole: reads back");
    assert_eq!(read.records, records);

    // One record gone, one too many, the header's count lying.
    assert_eq!(
        audit::import(&file_of(&head, &as_refs(&records[..4]))),
        Err(AuditError::Count {
            expected: 5,
            found: 4
        })
    );
    let mut more = records.clone();
    more.push(records[4].clone());
    assert_eq!(
        audit::import(&file_of(&head, &as_refs(&more))),
        Err(AuditError::Count {
            expected: 5,
            found: 6
        })
    );
    assert_eq!(
        audit::import(&file_of(
            &head.replace("\"records\":5", "\"records\":4"),
            &refs
        )),
        Err(AuditError::Count {
            expected: 4,
            found: 5
        })
    );

    // A subject rewritten; two records swapped. The same rewrite under an
    // honest header is an export of other events, and reads back.
    let rewritten: Vec<String> = records
        .iter()
        .enumerate()
        .map(|(at, record)| {
            if at == 3 {
                record.replace("\"alice\"", "\"carol\"")
            } else {
                record.clone()
            }
        })
        .collect();
    assert_eq!(
        audit::import(&file_of(&head, &as_refs(&rewritten))),
        Err(AuditError::Digest {
            expected: digest(&refs),
            found: digest(&as_refs(&rewritten))
        })
    );
    let mut swapped = records.clone();
    swapped.swap(0, 1);
    assert_eq!(
        audit::import(&file_of(&head, &as_refs(&swapped))),
        Err(AuditError::Digest {
            expected: digest(&refs),
            found: digest(&as_refs(&swapped))
        })
    );
    audit::import(&resealed(&rewritten)).expect("an honest export of other events");

    // The header's digest, and its bounds.
    let zeroed = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    assert_eq!(
        audit::import(&file_of(&head.replace(&digest(&refs), zeroed), &refs)),
        Err(AuditError::Digest {
            expected: zeroed.to_string(),
            found: digest(&refs)
        })
    );
    let late = head.replace(FIRST, "2026-12-03T20:59:36.201000000Z");
    assert_eq!(
        audit::import(&file_of(&late, &refs)),
        Err(AuditError::Bounds {
            reason: format!(
                "`first` and `last` say Some(\"2026-12-03T20:59:36.201000000Z\") and \
                 Some(\"{LAST}\"); the records start at Some(\"{FIRST}\") and end at \
                 Some(\"{LAST}\")"
            )
        })
    );
    let gone = head.replace(&format!("\"last\":\"{LAST}\""), "\"last\":null");
    assert_eq!(
        audit::import(&file_of(&gone, &refs)),
        Err(AuditError::Bounds {
            reason: format!(
                "`first` and `last` say Some(\"{FIRST}\") and None; the records start at \
                 Some(\"{FIRST}\") and end at Some(\"{LAST}\")"
            )
        })
    );

    // The form of a record: keys out of order, not an object, not a
    // `security.*` event — each under an honest header, so the form is what
    // refuses — and a last line without its LF.
    let change = |at: usize, to: String| -> Vec<String> {
        let mut changed = records.clone();
        changed[at] = to;
        changed
    };
    let unsorted = change(
        2,
        r#"{"level":"WARN","event":"security.cooldown_active","source":"10.9.9.9:5","timestamp":"2026-12-03T20:59:36.400000000Z"}"#
            .to_string(),
    );
    assert_eq!(
        audit::import(&resealed(&unsorted)),
        Err(AuditError::Record {
            line: 4,
            reason: "not in the form (sorted keys, no whitespace)".into()
        })
    );
    assert_eq!(
        audit::import(&resealed(&change(1, "[1,2]".to_string()))),
        Err(AuditError::Record {
            line: 3,
            reason: "not a JSON object".into()
        })
    );
    assert_eq!(
        audit::import(&resealed(&change(
            0,
            records[0].replace("security.auth_failed", "kernel.opened")
        ))),
        Err(AuditError::Record {
            line: 2,
            reason: "no `event` named `security.*`".into()
        })
    );
    // Not JSON at all: under the honest header of the records it replaced.
    assert_eq!(
        audit::import(&file_of(&head, &as_refs(&change(4, "{".to_string())))),
        Err(AuditError::Record {
            line: 6,
            reason: "not JSON (EOF while parsing an object at line 1 column 1)".into()
        })
    );
    let mut whole = file_of(&head, &refs);
    whole.pop();
    assert_eq!(
        audit::import(&whole),
        Err(AuditError::Record {
            line: 6,
            reason: "the last record has no LF".into()
        })
    );

    // The header: another version, another format, not the form, a fact
    // missing, another channel, nothing at all.
    assert_eq!(
        audit::import(&file_of(
            &head.replace("\"version\":1", "\"version\":2"),
            &refs
        )),
        Err(AuditError::Version { found: "2".into() })
    );
    assert_eq!(
        audit::import(&file_of(&head.replace(AUDIT_FORMAT, "other.audit"), &refs)),
        Err(AuditError::NotAnExport {
            reason: "the first line's `format` is `other.audit`, not `latticedb.audit`".into()
        })
    );
    let Value::Object(fields) = serde_json::from_str::<Value>(&head).expect("the header") else {
        panic!("the header is an object")
    };
    let mut names: Vec<&String> = fields.keys().collect();
    names.reverse();
    let reordered = format!(
        "{{{}}}",
        names
            .iter()
            .map(|name| {
                format!(
                    "{}:{}",
                    serde_json::to_string(name).expect("key"),
                    serde_json::to_string(&fields[*name]).expect("value")
                )
            })
            .collect::<Vec<String>>()
            .join(",")
    );
    assert_eq!(
        audit::import(&file_of(&reordered, &refs)),
        Err(AuditError::NotAnExport {
            reason: "the header is not in the form (sorted keys, no whitespace)".into()
        })
    );
    for (key, why) in [
        ("digest", "the header has no `digest`"),
        ("records", "the header has no `records`"),
        ("version", "the header has no `version`"),
    ] {
        assert_eq!(
            audit::import(&file_of(&without_fact(&head, key), &refs)),
            Err(AuditError::NotAnExport { reason: why.into() }),
            "{key}"
        );
    }
    assert_eq!(
        audit::import(&file_of(
            &head.replace(AUDIT_CHANNEL, "latticedb::kernel"),
            &refs
        )),
        Err(AuditError::NotAnExport {
            reason: "the header's `channel` is `latticedb::kernel`, not `latticedb::security`"
                .into()
        })
    );
    for (text, reason) in [
        ("", "no header line"),
        (
            "hello\n",
            "the first line is not JSON (expected value at line 1 column 1)",
        ),
        ("[1,2]\n", "the first line is not a JSON object"),
    ] {
        assert_eq!(
            audit::import(text),
            Err(AuditError::NotAnExport {
                reason: reason.into()
            })
        );
    }
}

// ---- the log ---------------------------------------------------------------

/// The log is read strictly: a line that is not a JSON object, or a
/// `security` line without its event or its time, refuses the export — by
/// file and line — and nothing is skipped as unreadable.
#[test]
fn the_log_is_read_strictly_by_file_and_line() {
    let at = 4; // the fourth line of LOG: the cooldown event
    let original = LOG.lines().nth(at - 1).expect("the line");
    for (replacement, why) in [
        ("not json", "not a JSON log line"),
        ("[1,2,3]", "a JSON line that is not an object"),
        (
            r#"{"timestamp":"2026-12-03T20:59:36.400000000Z","level":"WARN","target":"latticedb::security","source":"10.9.9.9:5","message":"security.cooldown_active"}"#,
            "on the security channel without an `event` named `security.*`",
        ),
        (
            r#"{"timestamp":"2026-12-03T20:59:36.400000000Z","level":"WARN","target":"latticedb::security","event":"kernel.opened","message":"kernel.opened"}"#,
            "on the security channel without an `event` named `security.*`",
        ),
        (
            r#"{"level":"WARN","target":"latticedb::security","event":"security.cooldown_active","source":"10.9.9.9:5","message":"security.cooldown_active"}"#,
            "without `timestamp` or `level`",
        ),
        (
            r#"{"timestamp":"2026-12-03T20:59:36.400000000Z","target":"latticedb::security","event":"security.cooldown_active","source":"10.9.9.9:5","message":"security.cooldown_active"}"#,
            "without `timestamp` or `level`",
        ),
    ] {
        let text = LOG.replacen(original, replacement, 1);
        let found = export_lines(&text.lines().map(String::from).collect::<Vec<_>>());
        match &found {
            Err(AuditError::LogLine {
                source,
                line,
                reason,
            }) => {
                assert_eq!(
                    (source.as_str(), *line),
                    ("latticedb.log", at),
                    "{replacement:?}"
                );
                if why.starts_with("not a JSON") {
                    // serde_json's own wording for what is not JSON is not
                    // this module's to pin; the file, the line and the law are.
                    assert!(
                        reason.starts_with("not a JSON log line (")
                            && reason.ends_with("); an export reads the JSON log format"),
                        "{replacement:?}: {reason}"
                    );
                } else {
                    assert_eq!(reason, why, "{replacement:?}");
                }
            }
            other => panic!("{replacement:?}: {other:?}"),
        }
    }

    // An empty log is an export of nothing.
    let empty = export_of("");
    assert_eq!(empty.records(), &[] as &[String]);
    let header = empty.header().expect("header");
    assert_eq!(header.records, 0);
    assert_eq!(header.digest, digest(&[]));
    assert_eq!((&header.first, &header.last), (&None, &None));
    assert_eq!(
        empty.text().unwrap(),
        format!("{}\n", header.to_line().unwrap())
    );
    audit::import(&empty.text().unwrap()).expect("an export of nothing reads back");

    // A file's own lines name the file.
    let dir = tmpdir("per-file");
    fs::create_dir_all(&dir).unwrap();
    let first = dir.join("a.log");
    let second = dir.join("b.log");
    fs::write(&first, LOG).unwrap();
    fs::write(
        &second,
        "{\"timestamp\":\"2026-12-04T10:00:00.000000000Z\",\"level\":\"INFO\",\"target\":\"latticedb::kernel\",\"event\":\"kernel.checkpoint\"}\nnot json\n",
    )
    .unwrap();
    assert_eq!(
        audit::export_files(&[first.clone(), second.clone()]),
        Err(AuditError::LogLine {
            source: second.display().to_string(),
            line: 2,
            reason: "not a JSON log line (expected ident at line 1 column 2); an export \
                     reads the JSON log format"
                .into()
        })
    );
}

/// The no-secrets law (ARCHITECTURE §12.1), structurally: a record with a
/// field named as a secret refuses the export and the import alike — by
/// event and field. A name that is not a secret's is not refused.
#[test]
fn a_secret_named_field_refuses_the_export_and_the_import() {
    let line = |field: &str| {
        format!(
            r#"{{"timestamp":"2026-12-03T20:59:38.500000000Z","level":"INFO","target":"latticedb::security","event":"security.auth_succeeded","source":"10.9.9.9:6","subject":"alice",{field},"message":"security.auth_succeeded"}}"#
        )
    };
    for name in SECRET_FIELDS {
        for spelled in [name.to_string(), name.to_uppercase(), format!(" {name} ")] {
            let quoted = serde_json::to_string(&spelled).expect("a JSON string");
            assert_eq!(
                export_one(&line(&format!("{quoted}:\"x\""))).err(),
                Some(AuditError::Secret {
                    event: "security.auth_succeeded".into(),
                    field: spelled.clone()
                }),
                "{spelled:?}"
            );
        }
    }
    // The law's vocabulary, pinned by name (ARCHITECTURE §12.1: passwords,
    // proofs, verifiers, nonces, session secrets, resume tokens — and the
    // credentials and keys they are made of).
    for name in [
        "password",
        "passwd",
        "proof",
        "verifier",
        "nonce",
        "salt",
        "secret",
        "session_secret",
        "resume_token",
        "token",
        "pooler_token",
        "auth_data",
        "credential",
        "private_key",
        "client_key",
        "stored_key",
        "server_key",
    ] {
        assert!(SECRET_FIELDS.contains(&name), "{name} is the law's");
    }
    assert_eq!(
        SECRET_FIELDS.len(),
        17,
        "a name added is a decision (DEC-42)"
    );
    // A name that is not a secret's: the record is taken, the field kept.
    for (field, kept) in [
        ("\"subject\":\"alice\"", "alice"),
        ("\"source\":\"10.9.9.9:6\"", "10.9.9.9:6"),
        ("\"path\":\"/data/secrets.toml\"", "/data/secrets.toml"),
        ("\"session\":7", "7"),
        ("\"tokens\":12", "12"),
        ("\"database\":\"pm\"", "pm"),
    ] {
        let records = export_one(&line(field))
            .unwrap_or_else(|e| panic!("{field} is not a secret's name: {e}"))
            .records()
            .to_vec();
        assert_eq!(records.len(), 1, "{field}");
        assert!(records[0].contains(kept), "{field}: {}", records[0]);
    }

    // On the import too: an export built honestly around such a record.
    let record = r#"{"event":"security.auth_succeeded","level":"INFO","resume_token":"abc","source":"10.9.9.9:6","subject":"alice","timestamp":"2026-12-03T20:59:38.500000000Z"}"#;
    assert_eq!(
        audit::import(&file_of(&header(&[record]), &[record])),
        Err(AuditError::Secret {
            event: "security.auth_succeeded".into(),
            field: "resume_token".into()
        })
    );
}

/// Files are read in the order given (CRLF endings included); the export is
/// written whole — to a destination that did not exist — and nothing
/// temporary is left.
#[test]
fn files_are_read_in_the_order_given_and_written_whole() {
    let dir = tmpdir("files");
    fs::create_dir_all(&dir).unwrap();
    let first = dir.join("latticedb.log.2026-12-03");
    let second = dir.join("latticedb.log.2026-12-04");
    let line = |at: usize| LOG.lines().nth(at).expect("a log line");
    // The first day: a kernel line, a security event, another channel's —
    // CRLF, as a log shipped from elsewhere may be.
    fs::write(
        &first,
        format!("{}\r\n{}\r\n{}\r\n", line(0), line(5), line(1)),
    )
    .unwrap();
    // The second: one security event.
    fs::write(&second, format!("{}\n", line(6))).unwrap();
    let order = audit::export_files(&[first.clone(), second.clone()]).expect("exports");
    assert_eq!(
        order.records(),
        &[RECORDS[3], RECORDS[0], RECORDS[4]],
        "the first file's two, in its order, then the second's"
    );
    assert_eq!(
        (order.lines, order.skipped),
        (4, 1),
        "the kernel's line alone is passed over"
    );
    let reversed = audit::export_files(&[second.clone(), first.clone()]).expect("exports");
    assert_eq!(
        reversed.records(),
        &[RECORDS[4], RECORDS[3], RECORDS[0]],
        "the order is the operator's"
    );

    let to = dir.join("audit.jsonl");
    let written = audit::export_files_to(&[first, second], &to).expect("written");
    assert_eq!(written, order);
    assert_eq!(fs::read_to_string(&to).unwrap(), order.text().unwrap());
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        3,
        "no temporary is left"
    );
    assert_eq!(
        audit::write(&to, &order),
        Err(AuditError::Exists { path: to.clone() })
    );
    assert_eq!(
        fs::read_to_string(&to).unwrap(),
        order.text().unwrap(),
        "untouched"
    );
    let read = audit::import_file(&to).expect("reads back");
    assert_eq!(read.records, order.records());
    assert_eq!(
        read.header.digest,
        digest(&[RECORDS[3], RECORDS[0], RECORDS[4]])
    );

    let missing = dir.join("absent.log");
    assert!(matches!(
        audit::export_files(std::slice::from_ref(&missing)),
        Err(AuditError::Io(reason)) if reason.starts_with(&missing.display().to_string())
    ));
}

/// The lines the process subscriber really writes — a real authentication
/// engine failing five times, cooling down, refusing — export. This file's
/// one `logging::init` (one subscriber per process).
#[test]
fn z_a_real_log_exports() {
    let dir = tmpdir("real");
    fs::create_dir_all(&dir).unwrap();
    let config = LoggingConfig {
        level: tracing::Level::INFO,
        format: LogFormat::Json,
        dest: LogDest::File {
            directory: dir.to_path_buf(),
            file_name: "latticedb.log".into(),
            rotation: Rotation::Never,
        },
    };
    latticedb::logging::init(&config).expect("the one init");
    let log = dir.join("latticedb.log");

    let policy = PolicyTable {
        rules: vec![PolicyRule {
            listener: "tcp".into(),
            database: "any".into(),
            subject_pattern: "*".into(),
            source: "any".into(),
            tls_state: TlsState::Any,
            methods: vec![AuthMethod::ScramSha256],
            scope_bound: vec![],
        }],
    };
    let mut engine = AuthEngine::new(policy);
    let (password, proof, source) = (
        "correct-horse-battery",
        "QlVHVV9OT1QtQS1LRVk=",
        "10.9.9.9:5",
    );
    engine.set_verifier("alice", password);
    for i in 0..5 {
        let (_, server) = engine
            .authenticate_scram(
                "tcp",
                "db",
                source,
                TlsState::Any,
                &format!("n,,n=alice,r=c{i}"),
                None,
            )
            .expect("step 1");
        engine
            .complete_scram(
                "tcp",
                "db",
                source,
                TlsState::Any,
                &server,
                &format!("c=biws,r=c{i},p={proof}"),
            )
            .expect_err("a wrong proof");
    }
    assert_eq!(
        engine
            .authenticate_scram("tcp", "db", source, TlsState::Any, "n,,n=alice,r=c9", None)
            .expect_err("cooldown"),
        lattice_wire::auth::AuthError::CooldownActive
    );
    tracing::info!(target: "latticedb::kernel", event = "kernel.test", answer = 42);

    // The non-blocking writer flushes shortly after each event: wait for
    // the lines instead of sleeping a fixed time.
    let deadline = Instant::now() + Duration::from_secs(30);
    let text = loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.lines().count() >= 8 || Instant::now() > deadline {
            break text;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(text.lines().count(), 8, "{text}");

    let exported = audit::export_files(&[log]).expect("the real log exports");
    let events: Vec<String> = exported
        .records()
        .iter()
        .map(|record| {
            serde_json::from_str::<Value>(record).expect("JSON")["event"]
                .as_str()
                .expect("an event")
                .to_string()
        })
        .collect();
    assert_eq!(
        events,
        [
            "security.auth_failed",
            "security.auth_failed",
            "security.auth_failed",
            "security.auth_failed",
            "security.auth_failed",
            "security.cooldown_active",
            "security.auth_refused_cooldown",
        ]
    );
    assert_eq!(exported.skipped, 1, "the kernel's line is passed over");
    let records: Vec<Value> = exported
        .records()
        .iter()
        .map(|record| serde_json::from_str(record).expect("JSON"))
        .collect();
    for record in &records {
        assert_eq!(record["source"], "10.9.9.9:5");
        assert!(record["timestamp"].as_str().expect("a time").ends_with('Z'));
        assert!(record.get("target").is_none() && record.get("message").is_none());
    }
    assert_eq!(records[0]["consecutive_failures"], 1);
    assert_eq!(records[4]["consecutive_failures"], 5);
    assert_eq!(records[0]["method"], "scram_sha_256");
    // The no-secrets law, on what really was logged.
    for record in exported.records() {
        for secret in [password, proof, "biws", "ClientKey", "StoredKey"] {
            assert!(
                !record.contains(secret),
                "{secret} reached the export: {record}"
            );
        }
    }
    // And the digest the file computes is the header's.
    let read = audit::import(&exported.text().unwrap()).expect("the real export reads back");
    assert_eq!(read.header.digest, digest(&as_refs(&read.records)));
    // The process-wide writer holds this log until the process ends: the
    // directory is handed over, and swept then (TASKS.md T-525).
    latticedb_tests::scratch::outlives(dir);
}
